// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unified RFC 8887 WebSocket transport helpers for [`crate::MailSync`].
//!
//! When the JMAP session advertises `urn:ietf:params:jmap:websocket`,
//! [`crate::MailSync`] sends its JMAP requests and receives push notifications
//! over one shared WebSocket connection owned by its [`jmap_client::Client`],
//! falling back to HTTP and EventSource with exponential backoff reconnection
//! when the socket cannot connect or drops.

pub use jmap_client::{
    TransportMode, UnifiedPushItem, UnifiedPushSubscription, WebSocketTransportConfig,
};

use crate::{MailSync, SyncError};

/// Default JMAP data types relevant to mail folder and message sync.
pub const MAIL_PUSH_TYPES: &[&str] = &["Email", "EmailDelivery", "Mailbox", "ShareNotification"];

impl MailSync {
    /// Return the active transport mode of this sync engine's client.
    pub fn transport_mode(&self) -> TransportMode {
        self.client.transport_mode()
    }

    /// Subscribe to push notifications sharing this sync engine's RFC 8887
    /// WebSocket connection, with automatic EventSource fallback and backoff
    /// reconnection.
    pub fn subscribe_push(&self, types: &[&str]) -> Result<UnifiedPushSubscription, SyncError> {
        self.client.unified_push(types).map_err(SyncError::from)
    }

    /// Like [`MailSync::subscribe_push`], with explicit WebSocket transport
    /// timeouts, limits, and reconnect backoff.
    pub fn subscribe_push_with_config(
        &self,
        types: &[&str],
        config: WebSocketTransportConfig,
    ) -> Result<UnifiedPushSubscription, SyncError> {
        self.client
            .unified_push_with_config(types, config)
            .map_err(SyncError::from)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use jmap_client::{Client, Credentials, WebSocketLimits, WebSocketTimeouts};
    use jmap_mock::MockServer;
    use jmap_proto::State;
    use jmap_proto::push::StateChange;

    use super::{TransportMode, WebSocketTransportConfig};
    use crate::MailSync;

    fn fast_config() -> WebSocketTransportConfig {
        WebSocketTransportConfig {
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(2),
            },
            limits: WebSocketLimits::default(),
            initial_backoff: Duration::from_millis(30),
            max_backoff: Duration::from_millis(120),
            event_source_ping_seconds: 0,
        }
    }

    fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        check()
    }

    #[test]
    fn mail_sync_uses_one_websocket_for_folder_sync_and_push_with_fallback_and_refresh() {
        let server = MockServer::builder()
            .with_websocket()
            .bearer_token("sync-token-1")
            .start();
        server.with_account_mut(server.account_id(), |acc| {
            acc.seed_mailbox("Inbox", Some("inbox"));
        });

        let client = Client::builder()
            .websocket_config(fast_config())
            .connect(server.origin(), Credentials::bearer("sync-token-1"))
            .expect("connect");
        let sync = MailSync::new(client, server.account_id());

        let mut push = sync
            .subscribe_push(&["Email", "Mailbox"])
            .expect("subscribe unified push");
        server.wait_for_websocket_push_subscriber(Duration::from_secs(2));
        assert_eq!(sync.transport_mode(), TransportMode::WebSocket);

        let (_state, tree) = sync.folder_tree().expect("folder_tree over WebSocket");
        assert!(!tree.is_empty());
        assert_eq!(server.api_requests(), 0);
        assert_eq!(server.websocket_requests(), 1);
        assert_eq!(
            server.active_websocket_connections(),
            1,
            "MailSync requests and push must share one WebSocket"
        );

        // Deliver push over the shared socket.
        let change1 = StateChange::new(BTreeMap::from([(
            server.account_id(),
            BTreeMap::from([("Email".to_owned(), State::new("5"))]),
        )]));
        server.push_state_change(&change1);
        let got1 = push
            .recv_timeout(Duration::from_secs(2))
            .expect("push over shared MailSync WebSocket");
        assert_eq!(got1.changed, change1.changed);
        let saved_ps = push.push_state().expect("pushState captured");

        // Drop WS and refuse upgrades: MailSync falls back to HTTP + EventSource.
        server.set_refuse_websocket_upgrade(true);
        server.drop_websocket_connections();
        assert!(wait_until(Duration::from_secs(2), || {
            sync.transport_mode() == TransportMode::HttpFallback
        }));
        let (_state, _tree) = sync.folder_tree().expect("folder_tree via HTTP fallback");
        assert!(server.api_requests() >= 1);

        server.wait_for_event_source_subscriber(Duration::from_secs(2));
        let change2 = StateChange::new(BTreeMap::from([(
            server.account_id(),
            BTreeMap::from([("Mailbox".to_owned(), State::new("6"))]),
        )]));
        server.push_state_change(&change2);
        let got2 = push
            .recv_timeout(Duration::from_secs(2))
            .expect("EventSource fallback delivers push");
        assert_eq!(got2.changed, change2.changed);
        assert_eq!(push.push_state().as_deref(), Some(saved_ps.as_str()));

        // Rotate token and re-enable WebSocket: token refresh reaches socket and
        // preserves pushState.
        server.set_bearer_token("sync-token-2");
        server.set_refuse_websocket_upgrade(false);
        sync.client()
            .set_credentials(Credentials::bearer("sync-token-2"));

        assert!(wait_until(Duration::from_secs(3), || {
            sync.transport_mode() == TransportMode::WebSocket
                && server.last_websocket_authorization().as_deref() == Some("Bearer sync-token-2")
        }));
        // The mode turns to WebSocket before the push loop sends WebSocketPushEnable.
        let sent_saved_state = || {
            server
                .received_websocket_push_states()
                .iter()
                .any(|s| s.as_deref() == Some(saved_ps.as_str()))
        };
        assert!(
            wait_until(Duration::from_secs(3), sent_saved_state),
            "MailSync reconnect must preserve pushState {saved_ps}, saw {:?}",
            server.received_websocket_push_states()
        );
        let http_before = server.api_requests();
        let (_state, _tree) = sync.folder_tree().expect("folder_tree after WS recovery");
        assert_eq!(server.api_requests(), http_before);
        assert!(server.websocket_requests() >= 2);
        assert_eq!(server.active_websocket_connections(), 1);

        push.stop();
    }
}
