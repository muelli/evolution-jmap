// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Blocking JMAP client.
//!
//! Talks to a JMAP server over HTTP: session discovery
//! (`/.well-known/jmap`), method batching against the API endpoint, and blob
//! upload and download.
//!
//! The [`Transport`] trait abstracts HTTP request execution.
//! The [`CancelFlag`] type provides cancellation support.
//!
//! [`Transport`]: transport::Transport
//! [`CancelFlag`]: transport::CancelFlag
//!
//! # Minimal Working Example
//!
//! ```rust
//! use std::time::Duration;
//! use jmap_blocking::{Client, Credentials};
//! use jmap_blocking::transport::{HttpRequest, HttpResponse, Transport, TransportError};
//!
//! struct MockTransport;
//!
//! impl Transport for MockTransport {
//!     fn execute(&self, req: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
//!         Ok(HttpResponse {
//!             status: 200,
//!             content_type: Some("application/json".to_string()),
//!             body: br#"{
//!                 "capabilities": {
//!                     "urn:ietf:params:jmap:core": {
//!                         "maxSizeUpload": 50000000,
//!                         "maxConcurrentUpload": 4,
//!                         "maxSizeRequest": 10000000,
//!                         "maxConcurrentRequests": 4,
//!                         "maxCallsInRequest": 16,
//!                         "maxObjectsInGet": 500,
//!                         "maxObjectsInSet": 500,
//!                         "collationAlgorithms": ["i;ascii-numeric", "i;ascii-casemap", "i;octet"]
//!                     }
//!                 },
//!                 "accounts": {
//!                     "acc1": {
//!                         "name": "user@example.com",
//!                         "isPersonal": true,
//!                         "isReadOnly": false,
//!                         "accountCapabilities": {
//!                             "urn:ietf:params:jmap:core": {}
//!                         }
//!                     }
//!                 },
//!                 "primaryAccounts": {
//!                     "urn:ietf:params:jmap:core": "acc1"
//!                 },
//!                 "username": "user@example.com",
//!                 "apiUrl": "https://example.com/api",
//!                 "downloadUrl": "https://example.com/download/{blobId}",
//!                 "uploadUrl": "https://example.com/upload",
//!                 "eventSourceUrl": "https://example.com/events",
//!                 "state": "init-state"
//!             }"#.to_vec(),
//!             final_url: req.url.to_string(),
//!         })
//!     }
//! }
//!
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let client = Client::builder()
//!         .transport(MockTransport)
//!         .timeout(Duration::from_secs(10))
//!         .connect("https://example.com", Credentials::bearer("secret-token"))?;
//!
//!     assert!(!client.is_anonymous());
//!     assert_eq!(client.session().username, "user@example.com");
//!     assert_eq!(
//!         client.primary_account("urn:ietf:params:jmap:core")?.as_str(),
//!         "acc1"
//!     );
//!     Ok(())
//! }
//! ```

mod blob;
mod calendars;
mod changes;
mod client;
mod concurrency;
mod contacts;
mod each;
mod error;
pub mod eventsource;
mod host_lookup;
pub mod limits;
mod listing;
mod mail;
pub mod oauth;
mod participant_roles;
mod principals;
mod query;
mod quota;
mod read_back;
pub mod resolver;
pub(crate) mod set;
pub mod sieve;
mod snooze;
#[cfg(any(feature = "transport-ureq", feature = "websocket"))]
mod suspend;
pub mod tls;
mod transfer;
pub mod transport;
pub mod url;
#[cfg(feature = "websocket")]
pub mod websocket;
#[cfg(feature = "websocket")]
pub mod ws_transport;
#[cfg(feature = "websocket")]
pub use websocket::{
    CloseHandshakeOutcome, DEFAULT_CONNECT_TIMEOUT as DEFAULT_WS_CONNECT_TIMEOUT,
    DEFAULT_MAX_FRAME_SIZE as DEFAULT_WS_MAX_FRAME_SIZE,
    DEFAULT_MAX_MESSAGE_SIZE as DEFAULT_WS_MAX_MESSAGE_SIZE,
    DEFAULT_PING_INTERVAL as DEFAULT_WS_PING_INTERVAL,
    DEFAULT_PING_TIMEOUT as DEFAULT_WS_PING_TIMEOUT,
    DEFAULT_REQUEST_TIMEOUT as DEFAULT_WS_REQUEST_TIMEOUT, InboundFrameAction, WebSocketConnection,
    WebSocketKeepalive, WebSocketLimits, WebSocketPushItem, WebSocketPushSubscription,
    WebSocketPushTimeouts, WebSocketTimeouts, parse_inbound_message, parse_inbound_text,
};
#[cfg(feature = "websocket")]
pub use ws_transport::{
    TransportMode, UnifiedPushItem, UnifiedPushSubscription, WebSocketTransportConfig,
    cyrus_push_is_safe,
};

pub use changes::ChangeSet;
pub use client::{Client, ClientBuilder, Credentials};
pub use error::Error;
pub use eventsource::{
    EventSourceItem, EventSourceSubscription, EventSourceTimeouts, SharedHeaders, expand_url,
};
pub use jmap_proto as proto;
pub use jmap_proto;
pub use jmap_proto::methods::Comparator;
pub use jmap_proto::{Id, State};
pub use listing::Listing;
pub use mail::SubmittedEmail;
pub use set::{expect_created, expect_destroyed, expect_updated};
pub use sieve::{Activation, SieveSetErrorKind, set_error_kind};
pub use tls::RootCertificates;
pub use transfer::{BlobTransferPath, CrossAccountEmailTransfer, CrossAccountTransferOutcome};
pub use transport::CancelFlag;
pub use url::{origin, origin_of, split_http_scheme};

/// Compiles and runs the examples of the README as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;

/// Starts a rustls client configuration with the `ring` provider. The
/// provider is passed in, so the process-wide default does not matter.
#[cfg(feature = "rustls")]
pub(crate) fn tls_client_config_builder()
-> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
    rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("the ring provider supports the default TLS versions")
}

/// Compute the next exponential backoff delay, doubling `current` and capping
/// the result at `max`.
pub(crate) fn next_backoff(
    current: std::time::Duration,
    max: std::time::Duration,
) -> std::time::Duration {
    current.saturating_mul(2).min(max)
}

/// Draw a uniform random ratio in `[0.0, 1.0)` from OS entropy, with an atomic
/// splitmix64 fallback if the OS random source is unavailable.
fn jitter_ratio() -> f64 {
    use std::sync::atomic::{AtomicU64, Ordering};

    static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

    let mut bytes = [0u8; 8];
    let bits = if getrandom::fill(&mut bytes).is_ok() {
        u64::from_le_bytes(bytes)
    } else {
        let mut z = FALLBACK_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    (bits >> 11) as f64 / ((1u64 << 53) as f64)
}

/// Apply equal jitter to a backoff delay, returning a value in `[base / 2, base]`.
///
/// The result never exceeds `base` (so configured maximum backoffs are strictly
/// respected) and never drops below half of `base` (so exponential growth holds).
pub(crate) fn apply_jitter(base: std::time::Duration) -> std::time::Duration {
    if base.is_zero() {
        return std::time::Duration::ZERO;
    }
    let half = base / 2;
    let span = base.saturating_sub(half);
    let extra = std::time::Duration::from_secs_f64(span.as_secs_f64() * jitter_ratio());
    half.saturating_add(extra).min(base)
}

#[cfg(test)]
mod tests {
    use super::{apply_jitter, next_backoff};
    use std::time::Duration;

    #[test]
    fn apply_jitter_stays_within_half_to_full_base_and_varies() {
        let base = Duration::from_millis(500);
        let mut samples = Vec::with_capacity(32);
        for _ in 0..32 {
            let jittered = apply_jitter(base);
            assert!(
                jittered >= base / 2 && jittered <= base,
                "jittered {jittered:?} out of bounds for {base:?}"
            );
            samples.push(jittered);
        }
        let distinct: std::collections::BTreeSet<_> = samples.into_iter().collect();
        assert!(
            distinct.len() > 1,
            "apply_jitter must produce varied values across calls"
        );
        assert_eq!(apply_jitter(Duration::ZERO), Duration::ZERO);
        let max_j = apply_jitter(Duration::MAX);
        assert!(max_j >= Duration::MAX / 2);
    }

    #[test]
    fn next_backoff_doubles_and_caps_at_max() {
        let max = Duration::from_secs(30);
        let mut backoff = Duration::from_millis(500);
        let expected = [
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            Duration::from_secs(30),
            Duration::from_secs(30),
        ];
        for want in expected {
            backoff = next_backoff(backoff, max);
            assert_eq!(backoff, want);
        }
    }

    #[test]
    fn next_backoff_clamps_values_at_or_above_max() {
        let max = Duration::from_secs(30);
        assert_eq!(next_backoff(Duration::from_secs(30), max), max);
        assert_eq!(next_backoff(Duration::from_secs(45), max), max);
        assert_eq!(
            next_backoff(Duration::from_secs(1), Duration::ZERO),
            Duration::ZERO
        );
    }

    #[test]
    fn next_backoff_keeps_zero_at_zero() {
        assert_eq!(
            next_backoff(Duration::ZERO, Duration::from_secs(30)),
            Duration::ZERO
        );
    }

    #[test]
    fn next_backoff_saturates_without_overflow() {
        let max = Duration::from_secs(30);
        assert_eq!(next_backoff(Duration::MAX, max), max);
        assert_eq!(next_backoff(Duration::MAX, Duration::MAX), Duration::MAX);
    }
}
