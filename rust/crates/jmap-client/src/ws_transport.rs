// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Managed RFC 8887 WebSocket transport sharing one socket for JMAP API
//! requests and push notifications, with transparent HTTP and EventSource
//! fallback, exponential backoff reconnection, `pushState` preservation, and
//! immediate credential refresh propagation.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use jmap_proto::State;
use jmap_proto::push::StateChange;
use jmap_proto::request::Request;
use jmap_proto::response::Response;
use jmap_proto::session::{CAPABILITY_CYRUS_MAIL, CAPABILITY_WEBSOCKET, Session};
use jmap_proto::websocket::WebSocketRequest;

use crate::concurrency::ConcurrencyLimiter;
use crate::error::Error;
use crate::eventsource::{
    EventSourceItem, EventSourceSubscription, EventSourceTimeouts, SharedHeaders, expand_url,
};
use crate::tls::RootCertificates;
use crate::transport::CancelFlag;
use crate::websocket::{
    SendRequestError, WebSocketConnectParams, WebSocketConnection, WebSocketKeepalive,
    WebSocketLimits, WebSocketTimeouts, WsConnectFailure, rebase_websocket_url,
    to_http_equivalent_url,
};

/// Active transport mode for a JMAP client session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransportMode {
    /// Requests and push use the active RFC 8887 WebSocket connection.
    WebSocket,
    /// WebSocket is unavailable or reconnecting; requests use HTTP and push
    /// falls back to EventSource while WebSocket retries with backoff.
    HttpFallback,
    /// Server does not advertise `urn:ietf:params:jmap:websocket` or WebSocket
    /// transport is disabled on this client.
    HttpOnly,
}

/// Tuning parameters for the managed WebSocket transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketTransportConfig {
    /// Connect and per-request timeouts for the WebSocket connection.
    pub timeouts: WebSocketTimeouts,
    /// Frame and message size caps for the WebSocket connection.
    pub limits: WebSocketLimits,
    /// Initial delay before retrying a failed or dropped WebSocket connection.
    pub initial_backoff: Duration,
    /// Maximum delay between WebSocket reconnection attempts.
    pub max_backoff: Duration,
    /// Ping interval in seconds used when falling back to EventSource.
    pub event_source_ping_seconds: u32,
}

impl Default for WebSocketTransportConfig {
    fn default() -> Self {
        Self {
            timeouts: WebSocketTimeouts::default(),
            limits: WebSocketLimits::default(),
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
            event_source_ping_seconds: 30,
        }
    }
}

/// An event produced by [`UnifiedPushSubscription`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum UnifiedPushItem {
    /// A `StateChange` delivered over either the shared WebSocket or the
    /// fallback EventSource stream.
    State(StateChange),
    /// The underlying push transport switched mode or reconnected.
    ModeChanged {
        /// Current transport mode after the transition.
        mode: TransportMode,
        /// Preserved WebSocket `pushState` token, if any.
        push_state: Option<String>,
        /// Total number of successful WebSocket reconnections so far.
        ws_reconnects: u64,
    },
    /// The fallback EventSource stream connected, for the first time or after
    /// a drop. The server sends no event for a change from before this item.
    FallbackConnected,
    /// The server refused the credentials of the client with HTTP 401. The
    /// next item of this kind comes only after
    /// [`crate::Client::set_credentials`] or a connection that worked.
    Unauthorized,
    /// The closure of [`UnifiedPushSubscription::canceller`] cancelled the subscription.
    Cancelled,
}

/// Outcome of attempting one JMAP API request over the managed WebSocket.
pub(crate) enum ApiCallAttempt {
    Response(Response),
    Error(Error),
    FallbackToHttp,
}

#[derive(Clone, Default)]
pub(crate) struct WsSessionInfo {
    session_url: String,
    rebase_origin: Option<String>,
    ws_url: Option<String>,
    supports_push: bool,
    event_source_url: String,
    is_cyrus: bool,
    cyrus_push_blocked: bool,
    max_concurrent_requests: Option<u64>,
    session_state: State,
}

impl WsSessionInfo {
    fn update_from_session(&mut self, session: &Session) {
        self.session_state = session.state.clone();
        self.max_concurrent_requests = session.max_concurrent_requests();
        self.event_source_url = session.event_source_url.clone();
        self.is_cyrus = session.capabilities.contains_key(CAPABILITY_CYRUS_MAIL)
            || session
                .accounts
                .values()
                .any(|acc| acc.account_capabilities.contains_key(CAPABILITY_CYRUS_MAIL));
        self.cyrus_push_blocked = self.is_cyrus && !cyrus_push_is_safe(session);

        let cap = session.capabilities.get(CAPABILITY_WEBSOCKET);
        let raw_url = cap
            .and_then(|v| v.get("url"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());

        self.ws_url = raw_url.map(|raw| match self.rebase_origin.as_deref() {
            Some(origin) => rebase_websocket_url(raw, origin),
            None => raw.to_owned(),
        });
        self.supports_push = cap
            .and_then(|v| v.get("supportsPush"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    }
}

/// The non-standard capability where Cyrus names its product and version.
const CAPABILITY_BACKEND_INFO: &str = "urn:ietf:params:jmap:core:backendInfo";

/// Whether the Cyrus server of `session` releases the lock of the user while
/// a push connection is open. Cyrus before 3.14 holds it, and every other call
/// of that user waits (cyrus-imapd `fc9e1b2e9`).
pub fn cyrus_push_is_safe(session: &Session) -> bool {
    let Some(version) = session
        .capabilities
        .get(CAPABILITY_BACKEND_INFO)
        .and_then(|info| info.pointer("/product/version"))
        .and_then(|version| version.as_str())
    else {
        return false;
    };
    let mut numbers = version.split(['.', '-']).map(str::parse::<u32>);
    match (numbers.next(), numbers.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor) >= (3, 14),
        _ => false,
    }
}

struct ActiveConn {
    id: u64,
    conn: Arc<WebSocketConnection>,
    auth_version: u64,
    push_enabled: bool,
    connected_at: Instant,
}

struct WsConnState {
    active: Option<ActiveConn>,
    next_conn_id: u64,
    backoff: Duration,
    next_retry_at: Option<Instant>,
    ever_connected: bool,
    ws_reconnect_count: u64,
    in_fallback: bool,
    /// `true` after the INFO line for a failed upgrade; the next connect logs the return.
    upgrade_fallback_logged: bool,
    /// HTTP requests that a new connection cancels, so that they go again over it.
    reconnect_waiters: Vec<(u64, CancelFlag)>,
    next_waiter_id: u64,
    /// The number of calls of [`WsTransportInner::wake`].
    wakes: u64,
}

impl WsConnState {
    /// Return `true` while a WebSocket that worked in this session is down and retried.
    fn is_reconnecting(&self, current_auth_version: u64) -> bool {
        let live = self
            .active
            .as_ref()
            .is_some_and(|a| !a.conn.is_closed() && a.auth_version == current_auth_version);
        self.ever_connected && !live
    }
}

struct PushTarget {
    sender: Sender<UnifiedPushItem>,
    data_types: Option<Vec<String>>,
    /// The flag of the subscription that owns this target.
    cancel: CancelFlag,
}

struct WsTransportInner {
    session: RwLock<WsSessionInfo>,
    authorization: RwLock<Option<String>>,
    config: RwLock<WebSocketTransportConfig>,
    keepalive: WebSocketKeepalive,
    roots: RootCertificates,
    request_limiter: Arc<ConcurrencyLimiter>,
    max_size_request: Arc<AtomicU64>,
    connect_lock: Mutex<()>,
    state: Mutex<WsConnState>,
    wakeup: Condvar,
    push_state: Mutex<Option<String>>,
    push_target: Mutex<Option<PushTarget>>,
    auth_version: AtomicU64,
    shutdown: AtomicBool,
}

impl WsTransportInner {
    fn auth_header_for_url(&self, target_http_url: &str) -> Option<String> {
        let session_url = self
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .session_url
            .clone();
        if crate::url::may_carry_push_credentials(&session_url, target_http_url) {
            self.authorization
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        } else {
            None
        }
    }

    fn current_push_state(&self) -> Option<String> {
        self.push_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn current_mode(&self) -> TransportMode {
        let info = self.session.read().unwrap_or_else(PoisonError::into_inner);
        if info.ws_url.is_none() {
            return TransportMode::HttpOnly;
        }
        drop(info);

        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current_ver = self.auth_version.load(Ordering::Acquire);
        if let Some(ref active) = guard.active
            && !active.conn.is_closed()
            && active.auth_version == current_ver
        {
            return TransportMode::WebSocket;
        }
        if guard.in_fallback || guard.next_retry_at.is_some() {
            TransportMode::HttpFallback
        } else {
            TransportMode::WebSocket
        }
    }

    fn will_use_websocket(&self) -> bool {
        self.session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .ws_url
            .is_some()
    }

    /// Make the push supervisor look again. Call this after each change that it must see.
    fn wake(&self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.wakes += 1;
        self.wakeup.notify_all();
    }

    fn wakes(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .wakes
    }

    /// Sleep until a [`wake`](Self::wake) after `seen`, a cancel, or the end of `limit`.
    fn wait_for_wake(&self, cancel: &CancelFlag, seen: u64, limit: Duration) {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.wakeup.wait_timeout_while(guard, limit, |state| {
            state.wakes == seen && !cancel.is_cancelled()
        });
    }

    fn ws_reconnect_count(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ws_reconnect_count
    }

    fn record_failure(&self, failed_conn_id: Option<u64>) {
        let config = *self.config.read().unwrap_or_else(PoisonError::into_inner);
        let (stale_conn, backoff_ms) = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let max_backoff = config.max_backoff.max(config.initial_backoff);
            let removed = match failed_conn_id {
                Some(id) => {
                    if guard.active.as_ref().is_some_and(|a| a.id == id) {
                        guard.active.take()
                    } else {
                        None
                    }
                }
                None => None,
            };
            if removed.as_ref().is_some_and(|a| {
                a.connected_at.elapsed() >= max_backoff || a.conn.has_served_response()
            }) {
                guard.backoff = config.initial_backoff;
            }
            let now = Instant::now();
            let already_scheduled = guard.next_retry_at.is_some_and(|t| t > now);
            let delay_ms = if !already_scheduled {
                let delay = guard.backoff.max(Duration::from_millis(1));
                let jittered = crate::apply_jitter(delay).max(Duration::from_millis(1));
                guard.next_retry_at = Some(now + jittered);
                guard.backoff = crate::next_backoff(delay, max_backoff);
                jittered.as_millis() as u64
            } else {
                guard
                    .next_retry_at
                    .map(|t| t.saturating_duration_since(now).as_millis() as u64)
                    .unwrap_or(0)
            };
            guard.in_fallback = true;
            (removed.map(|a| a.conn), delay_ms)
        };
        tracing::debug!(
            conn_id = failed_conn_id,
            backoff_ms,
            "WebSocket API transport disconnected; falling back to HTTP temporarily"
        );
        if let Some(conn) = stale_conn {
            let _ = conn.close();
        }
        self.wake();
    }

    fn drop_active_connection(&self) {
        let active_id = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .as_ref()
            .map(|a| a.id);
        if let Some(id) = active_id {
            self.record_failure(Some(id));
        }
    }

    fn drop_expired_connection(&self, failed_conn_id: u64) {
        let stale_conn = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if guard
                .active
                .as_ref()
                .is_some_and(|a| a.id == failed_conn_id)
            {
                guard.active.take().map(|a| a.conn)
            } else {
                None
            }
        };
        if let Some(conn) = stale_conn {
            let _ = conn.close();
        }
        self.wake();
    }

    /// A server that refuses or breaks the upgrade, even on the first try this
    /// session, can be mid-restart: retry with backoff instead of giving up.
    fn record_permanent_upgrade_failure(&self, ws_url: &str, reason: &str) {
        let stale_conn = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let config = *self.config.read().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if guard.next_retry_at.is_none_or(|t| t <= now) {
                let delay = guard.backoff.max(Duration::from_millis(1));
                let jittered = crate::apply_jitter(delay).max(Duration::from_millis(1));
                guard.next_retry_at = Some(now + jittered);
                guard.backoff =
                    crate::next_backoff(delay, config.max_backoff.max(config.initial_backoff));
            }
            guard.in_fallback = true;
            if !guard.upgrade_fallback_logged {
                guard.upgrade_fallback_logged = true;
                tracing::info!(
                    url = %crate::url::redact_url(ws_url),
                    reason = %reason,
                    "WebSocket upgrade failed; falling back to HTTP until WebSocket works again"
                );
            }
            guard.active.take().map(|a| a.conn)
        };
        if let Some(conn) = stale_conn {
            let _ = conn.close();
        }
        self.wake();
    }

    /// Return a live `WebSocketConnection` matching the current `auth_version`,
    /// or attempt to establish one if backoff allows.
    fn ensure_connected(
        self: &Arc<Self>,
        cancel: Option<&CancelFlag>,
    ) -> Result<(u64, Arc<WebSocketConnection>), WsConnectFailure> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(WsConnectFailure::transient(Error::Transport(
                "transport shut down".into(),
            )));
        }

        let current_ver = self.auth_version.load(Ordering::Acquire);
        {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(ref active) = guard.active
                && !active.conn.is_closed()
                && active.auth_version == current_ver
            {
                return Ok((active.id, Arc::clone(&active.conn)));
            }
            if let Some(retry_at) = guard.next_retry_at
                && Instant::now() < retry_at
            {
                return Err(WsConnectFailure::transient(Error::Transport(
                    "websocket reconnect backing off".into(),
                )));
            }
        }

        let _connect_guard = self
            .connect_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        // Retry once if credentials rotated mid-handshake.
        for _attempt in 0..2 {
            if self.shutdown.load(Ordering::Acquire) {
                return Err(WsConnectFailure::transient(Error::Transport(
                    "transport shut down".into(),
                )));
            }

            let connect_ver = self.auth_version.load(Ordering::Acquire);
            let (stale_conn, conn_id) = {
                let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(ref active) = guard.active
                    && !active.conn.is_closed()
                    && active.auth_version == connect_ver
                {
                    return Ok((active.id, Arc::clone(&active.conn)));
                }
                if let Some(retry_at) = guard.next_retry_at
                    && Instant::now() < retry_at
                {
                    return Err(WsConnectFailure::transient(Error::Transport(
                        "websocket reconnect backing off".into(),
                    )));
                }
                guard.next_conn_id += 1;
                let id = guard.next_conn_id;
                (guard.active.take().map(|a| a.conn), id)
            };
            if let Some(conn) = stale_conn {
                let _ = conn.close();
            }

            let info = self
                .session
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let Some(ws_url) = info.ws_url else {
                return Err(WsConnectFailure::permanent(
                    "session does not advertise websocket capability".into(),
                    Error::Protocol("session does not advertise websocket capability".into()),
                ));
            };
            let config = *self.config.read().unwrap_or_else(PoisonError::into_inner);
            let http_equiv = to_http_equivalent_url(&ws_url);
            let auth_header = self.auth_header_for_url(&http_equiv);

            let weak_for_state = Arc::downgrade(self);
            let on_state_change = Arc::new(
                move |state_change: StateChange, push_state: Option<String>| {
                    let Some(inner) = weak_for_state.upgrade() else {
                        return;
                    };
                    if let Some(ps) = push_state {
                        *inner
                            .push_state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(ps);
                    }
                    let target = inner
                        .push_target
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(ref target) = *target {
                        let _ = target.sender.send(UnifiedPushItem::State(state_change));
                    }
                },
            );

            let weak_for_close = Arc::downgrade(self);
            let on_close = Arc::new(move || {
                let Some(inner) = weak_for_close.upgrade() else {
                    return;
                };
                if inner.shutdown.load(Ordering::Acquire) {
                    return;
                }
                let config = *inner.config.read().unwrap_or_else(PoisonError::into_inner);
                let mut transitioned = false;
                {
                    let mut guard = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                    // Only schedule fallback/backoff if this exact connection is still
                    // the active one. Connections intentionally retired by credential
                    // rotation, session refresh, or shutdown were already removed from
                    // `guard.active` before `close()` ran.
                    if guard.active.as_ref().is_some_and(|a| a.id == conn_id) {
                        let max_backoff = config.max_backoff.max(config.initial_backoff);
                        if let Some(active) = guard.active.take()
                            && (active.connected_at.elapsed() >= max_backoff
                                || active.conn.has_served_response())
                        {
                            guard.backoff = config.initial_backoff;
                        }
                        let now = Instant::now();
                        if guard.next_retry_at.is_none_or(|t| t <= now) {
                            let delay = guard.backoff.max(Duration::from_millis(1));
                            let jittered = crate::apply_jitter(delay).max(Duration::from_millis(1));
                            guard.next_retry_at = Some(now + jittered);
                            guard.backoff = crate::next_backoff(delay, max_backoff);
                        }
                        guard.in_fallback = true;
                        transitioned = true;
                    }
                }
                if transitioned {
                    inner.wake();
                }
            });

            let conn = match WebSocketConnection::connect_with_params(WebSocketConnectParams {
                url: ws_url.clone(),
                supports_push: info.supports_push,
                auth_header,
                limiter: Arc::clone(&self.request_limiter),
                max_size_request: Arc::clone(&self.max_size_request),
                timeouts: config.timeouts,
                keepalive: self.keepalive,
                limits: config.limits,
                on_state_change: Some(on_state_change),
                on_close: Some(on_close),
                cancel: cancel.cloned(),
                roots: self.roots.clone(),
            }) {
                Ok(conn) => Arc::new(conn),
                Err(WsConnectFailure::Permanent { reason, error }) => {
                    self.record_permanent_upgrade_failure(&ws_url, &reason);
                    return Err(WsConnectFailure::Permanent { reason, error });
                }
                Err(WsConnectFailure::Unauthorized(err)) => {
                    self.record_failure(None);
                    return Err(WsConnectFailure::Unauthorized(err));
                }
                Err(WsConnectFailure::Transient(err)) => {
                    self.record_failure(None);
                    return Err(WsConnectFailure::Transient(err));
                }
                Err(WsConnectFailure::Cancelled) => return Err(WsConnectFailure::Cancelled),
            };

            // If credentials changed mid-handshake, discard this stale socket and
            // reconnect immediately with the newer token.
            if self.auth_version.load(Ordering::Acquire) != connect_ver {
                let _ = conn.close();
                continue;
            }

            self.install(conn_id, &conn, connect_ver, &ws_url)?;

            // If push is already active on this transport, enable push immediately
            // on the newly connected socket so no events are missed.
            self.enable_push_if_needed(conn_id, &conn);
            self.wake();
            return Ok((conn_id, conn));
        }

        Err(WsConnectFailure::transient(Error::Transport(
            "credentials rotated during handshake".into(),
        )))
    }

    /// Makes `conn` the active connection.
    ///
    /// A server or a proxy can close `conn` before this call. Its `on_close` then found no
    /// active connection and scheduled no retry, so this call schedules it.
    fn install(
        &self,
        conn_id: u64,
        conn: &Arc<WebSocketConnection>,
        auth_version: u64,
        ws_url: &str,
    ) -> Result<(), WsConnectFailure> {
        let reconnects = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            // Look under the lock: `on_close` takes it after it marks `conn` as closed.
            if conn.is_closed() {
                drop(guard);
                self.record_failure(None);
                return Err(WsConnectFailure::transient(Error::Transport(
                    "the server closed the websocket at once".into(),
                )));
            }
            if guard.ever_connected {
                guard.ws_reconnect_count += 1;
            } else {
                guard.ever_connected = true;
            }
            let reconnects = guard.ws_reconnect_count;
            if std::mem::take(&mut guard.upgrade_fallback_logged) {
                tracing::info!(
                    url = %crate::url::redact_url(ws_url),
                    "WebSocket works again; requests leave HTTP"
                );
            }
            guard.next_retry_at = None;
            guard.in_fallback = false;
            guard.active = Some(ActiveConn {
                id: conn_id,
                conn: Arc::clone(conn),
                auth_version,
                push_enabled: false,
                connected_at: Instant::now(),
            });
            for (_, flag) in guard.reconnect_waiters.drain(..) {
                flag.cancel();
            }
            reconnects
        };
        tracing::debug!(conn_id, reconnects, "WebSocket API transport connected");
        Ok(())
    }

    fn enable_push_if_needed(&self, conn_id: u64, conn: &WebSocketConnection) -> bool {
        let info = self
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if !info.supports_push || info.cyrus_push_blocked {
            return false;
        }
        let types = {
            let target = self
                .push_target
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match *target {
                Some(ref t) => t.data_types.clone(),
                None => return false,
            }
        };
        let already_enabled = {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .active
                .as_ref()
                .is_some_and(|a| a.id == conn_id && a.push_enabled)
        };
        if already_enabled {
            return true;
        }

        let push_state = self.current_push_state();
        let type_refs: Option<Vec<&str>> = types
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect());
        if conn
            .enable_push(type_refs.as_deref(), push_state.as_deref())
            .is_ok()
        {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(ref mut active) = guard.active
                && active.id == conn_id
            {
                active.push_enabled = true;
            }
            true
        } else {
            self.record_failure(Some(conn_id));
            false
        }
    }
}

/// A cancel flag for one HTTP request, cancelled by a new WebSocket connection.
pub(crate) struct ReconnectWatch {
    inner: Arc<WsTransportInner>,
    id: u64,
    cancel: CancelFlag,
}

impl ReconnectWatch {
    /// The flag for the HTTP request.
    pub(crate) fn cancel_flag(&self) -> &CancelFlag {
        &self.cancel
    }

    /// Return `true` when a new WebSocket connection cancelled the request.
    pub(crate) fn reconnected(&self) -> bool {
        self.cancel.is_cancelled_here()
    }
}

impl Drop for ReconnectWatch {
    fn drop(&mut self) {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reconnect_waiters
            .retain(|(id, _)| *id != self.id);
    }
}

/// Manages one shared RFC 8887 WebSocket connection for a [`crate::Client`].
pub(crate) struct WsTransportManager {
    inner: Arc<WsTransportInner>,
}

impl WsSessionInfo {
    /// The state before the first session document.
    pub(crate) fn new(session_url: String, rebase_origin: Option<String>) -> Self {
        Self {
            session_url,
            rebase_origin,
            ..Self::default()
        }
    }
}

impl WsTransportManager {
    pub(crate) fn new(
        info: WsSessionInfo,
        authorization: Option<String>,
        config: WebSocketTransportConfig,
        keepalive: WebSocketKeepalive,
        roots: RootCertificates,
        request_limiter: Arc<ConcurrencyLimiter>,
        max_size_request: Arc<AtomicU64>,
    ) -> Self {
        Self {
            inner: Arc::new(WsTransportInner {
                session: RwLock::new(info),
                authorization: RwLock::new(authorization),
                config: RwLock::new(config),
                keepalive,
                roots,
                request_limiter,
                max_size_request,
                connect_lock: Mutex::new(()),
                state: Mutex::new(WsConnState {
                    active: None,
                    next_conn_id: 0,
                    backoff: config.initial_backoff,
                    next_retry_at: None,
                    ever_connected: false,
                    ws_reconnect_count: 0,
                    in_fallback: false,
                    upgrade_fallback_logged: false,
                    reconnect_waiters: Vec::new(),
                    next_waiter_id: 0,
                    wakes: 0,
                }),
                wakeup: Condvar::new(),
                push_state: Mutex::new(None),
                push_target: Mutex::new(None),
                auth_version: AtomicU64::new(0),
                shutdown: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn on_session_refreshed(&self, session: &Session) {
        let mut info = self
            .inner
            .session
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let old_url = info.ws_url.clone();
        info.update_from_session(session);
        let url_changed = old_url != info.ws_url;
        drop(info);

        if url_changed {
            let stale = {
                let mut guard = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.in_fallback = false;
                guard.next_retry_at = None;
                guard.active.take().map(|a| a.conn)
            };
            if let Some(conn) = stale {
                let _ = conn.close();
            }
        }
        self.inner.wake();
    }

    pub(crate) fn on_credentials_changed(&self, authorization: Option<String>) {
        *self
            .inner
            .authorization
            .write()
            .unwrap_or_else(PoisonError::into_inner) = authorization;
        self.inner.auth_version.fetch_add(1, Ordering::AcqRel);

        let config = *self
            .inner
            .config
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let stale = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.backoff = config.initial_backoff;
            guard.next_retry_at = None;
            guard.active.take().map(|a| a.conn)
        };
        if let Some(conn) = stale {
            let _ = conn.close();
        }
        self.inner.wake();
    }

    pub(crate) fn transport_mode(&self) -> TransportMode {
        self.inner.current_mode()
    }

    pub(crate) fn will_use_websocket(&self) -> bool {
        self.inner.will_use_websocket()
    }

    fn has_ws_url(&self) -> bool {
        self.inner
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .ws_url
            .is_some()
    }

    /// Return `true` while a WebSocket that worked in this session is down and retried.
    pub(crate) fn is_reconnecting(&self) -> bool {
        if !self.has_ws_url() {
            return false;
        }
        let current_ver = self.inner.auth_version.load(Ordering::Acquire);
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_reconnecting(current_ver)
    }

    /// Give a cancel flag for an HTTP request that a new WebSocket cancels.
    ///
    /// Returns `None` when the WebSocket is not reconnecting. The flag is also
    /// cancelled when `parent` is cancelled.
    pub(crate) fn watch_reconnect(&self, parent: Option<&CancelFlag>) -> Option<ReconnectWatch> {
        if !self.has_ws_url() {
            return None;
        }
        let current_ver = self.inner.auth_version.load(Ordering::Acquire);
        let mut guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !guard.is_reconnecting(current_ver) {
            return None;
        }
        guard.next_waiter_id += 1;
        let id = guard.next_waiter_id;
        let cancel = CancelFlag::child_of(parent);
        guard.reconnect_waiters.push((id, cancel.clone()));
        Some(ReconnectWatch {
            inner: Arc::clone(&self.inner),
            id,
            cancel,
        })
    }

    pub(crate) fn try_api_call(
        &self,
        request: &Request,
        is_idempotent: bool,
        cancel: Option<&CancelFlag>,
    ) -> ApiCallAttempt {
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return ApiCallAttempt::Error(Error::Cancelled);
        }
        if !self.inner.will_use_websocket() {
            return ApiCallAttempt::FallbackToHttp;
        }

        let mut ws_request = WebSocketRequest::new(request.using.iter().cloned());
        for inv in &request.method_calls {
            ws_request = ws_request.with_invocation(inv.clone());
        }
        if let Some(ref created_ids) = request.created_ids {
            ws_request = ws_request.with_created_ids(created_ids.clone());
        }

        // Enforce `maxSizeRequest` against the WebSocket JSON frame (including
        // `@type` and `id`) before opening or writing to the socket.
        let size_limit = self.inner.max_size_request.load(Ordering::Acquire);
        if size_limit > 0 {
            let mut probe = ws_request.clone();
            if probe.id.is_none() {
                probe.id = Some("req-1".to_owned());
            }
            if let Ok(encoded) = serde_json::to_vec(&probe)
                && encoded.len() as u64 > size_limit
            {
                return ApiCallAttempt::Error(Error::RequestTooLarge {
                    size: encoded.len() as u64,
                    limit: size_limit,
                });
            }
        }

        let (conn_id, conn) = match self.inner.ensure_connected(cancel) {
            Ok(pair) => pair,
            Err(WsConnectFailure::Unauthorized(err)) => return ApiCallAttempt::Error(*err),
            Err(WsConnectFailure::Cancelled) => return ApiCallAttempt::Error(Error::Cancelled),
            Err(WsConnectFailure::Permanent { .. } | WsConnectFailure::Transient(_)) => {
                return ApiCallAttempt::FallbackToHttp;
            }
        };

        match conn.send_request_detailed(ws_request, cancel) {
            Ok(ws_resp) => {
                let fallback_state = self
                    .inner
                    .session
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .session_state
                    .clone();
                let session_state = ws_resp.session_state.unwrap_or(fallback_state);
                let mut response =
                    Response::new(session_state).with_method_responses(ws_resp.method_responses);
                if let Some(created_ids) = ws_resp.created_ids {
                    response.created_ids = Some(created_ids);
                }
                ApiCallAttempt::Response(response)
            }
            Err(SendRequestError::NotSent(_)) => {
                self.inner.record_failure(Some(conn_id));
                ApiCallAttempt::FallbackToHttp
            }
            Err(SendRequestError::TimedOut(err)) => {
                // The keepalive judges a socket it watches; the other requests on it go on.
                if self.inner.keepalive.ping_interval.is_zero() || conn.is_closed() {
                    self.inner.record_failure(Some(conn_id));
                }
                if is_idempotent {
                    ApiCallAttempt::FallbackToHttp
                } else {
                    ApiCallAttempt::Error(err)
                }
            }
            Err(SendRequestError::AfterSend(err)) => {
                self.inner.record_failure(Some(conn_id));
                if is_idempotent {
                    ApiCallAttempt::FallbackToHttp
                } else {
                    ApiCallAttempt::Error(err)
                }
            }
            Err(SendRequestError::Other(err @ Error::Http { status: 401, .. })) => {
                self.inner.drop_expired_connection(conn_id);
                ApiCallAttempt::Error(err)
            }
            Err(SendRequestError::Other(err)) => ApiCallAttempt::Error(err),
        }
    }

    pub(crate) fn start_unified_push(
        &self,
        types: &[&str],
        config_override: Option<WebSocketTransportConfig>,
    ) -> Result<UnifiedPushSubscription, Error> {
        if let Some(cfg) = config_override {
            *self
                .inner
                .config
                .write()
                .unwrap_or_else(PoisonError::into_inner) = cfg;
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.backoff = cfg.initial_backoff;
            guard.next_retry_at = None;
        }

        let info = self
            .inner
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let has_ws_push = info.ws_url.is_some() && info.supports_push;
        let has_es = !info.event_source_url.trim().is_empty();
        if !has_ws_push && !has_es {
            return Err(Error::Protocol(
                "session advertises neither websocket push nor eventSourceUrl".into(),
            ));
        }

        let data_types: Option<Vec<String>> = if types.is_empty() {
            None
        } else {
            Some(types.iter().map(|t| (*t).to_owned()).collect())
        };

        let (tx, rx) = mpsc::channel();
        let cancel = CancelFlag::new();
        *self
            .inner
            .push_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(PushTarget {
            sender: tx.clone(),
            data_types: data_types.clone(),
            cancel: cancel.clone(),
        });

        // If a live WebSocket is already open (for example from an earlier API
        // call), enable push on that exact same socket immediately.
        let existing = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let current_ver = self.inner.auth_version.load(Ordering::Acquire);
            guard.active.as_mut().and_then(|active| {
                // The types of an earlier subscription can be different.
                active.push_enabled = false;
                (!active.conn.is_closed() && active.auth_version == current_ver)
                    .then(|| (active.id, Arc::clone(&active.conn)))
            })
        };
        if let Some((conn_id, conn)) = existing {
            self.inner.enable_push_if_needed(conn_id, &conn);
        }

        let inner = Arc::clone(&self.inner);
        let thread_cancel = cancel.clone();
        let sender = tx.clone();
        let supervisor = thread::spawn(move || {
            run_push_supervisor(inner, data_types, tx, thread_cancel);
        });

        Ok(UnifiedPushSubscription {
            inner: Arc::clone(&self.inner),
            receiver: rx,
            sender,
            cancel,
            supervisor: Some(supervisor),
        })
    }

    pub(crate) fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        let active = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.active.take().map(|a| a.conn)
        };
        if let Some(conn) = active {
            let _ = conn.close();
        }
        *self
            .inner
            .push_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.inner.wake();
    }
}

/// Push subscription sharing [`crate::Client`]'s RFC 8887 WebSocket connection
/// and falling back to EventSource while WebSocket reconnects with backoff.
pub struct UnifiedPushSubscription {
    inner: Arc<WsTransportInner>,
    receiver: Receiver<UnifiedPushItem>,
    sender: Sender<UnifiedPushItem>,
    cancel: CancelFlag,
    supervisor: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for UnifiedPushSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UnifiedPushSubscription")
            .field("mode", &self.mode())
            .field("push_state", &self.push_state())
            .field("ws_reconnect_count", &self.ws_reconnect_count())
            .finish_non_exhaustive()
    }
}

impl UnifiedPushSubscription {
    /// Block until a [`StateChange`] arrives or `timeout` elapses.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<StateChange> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            match self.receiver.recv_timeout(deadline - now).ok()? {
                UnifiedPushItem::State(change) => return Some(change),
                UnifiedPushItem::Cancelled => return None,
                UnifiedPushItem::ModeChanged { .. }
                | UnifiedPushItem::FallbackConnected
                | UnifiedPushItem::Unauthorized => continue,
            }
        }
    }

    /// Block until any [`UnifiedPushItem`] arrives or `timeout` elapses.
    pub fn recv_item_timeout(&self, timeout: Duration) -> Option<UnifiedPushItem> {
        self.receiver.recv_timeout(timeout).ok()
    }

    /// Current transport mode (`WebSocket`, `HttpFallback`, or `HttpOnly`).
    pub fn mode(&self) -> TransportMode {
        self.inner.current_mode()
    }

    /// Last WebSocket `pushState` received from the server, preserved across
    /// drops and EventSource fallback periods.
    pub fn push_state(&self) -> Option<String> {
        self.inner.current_push_state()
    }

    /// Total number of successful WebSocket reconnections so far.
    pub fn ws_reconnect_count(&self) -> u64 {
        self.inner.ws_reconnect_count()
    }

    /// Return a clone of the subscription cancellation flag.
    ///
    /// A cancel of the flag wakes no thread. Use [`canceller`](Self::canceller) for that.
    pub fn cancel_flag(&self) -> CancelFlag {
        self.cancel.clone()
    }

    /// Return a closure that cancels the subscription and wakes its receiver,
    /// which then gets [`UnifiedPushItem::Cancelled`].
    /// [`stop`](Self::stop) or a drop ends the supervisor thread.
    pub fn canceller(&self) -> impl Fn() + Send + Sync + 'static {
        let cancel = self.cancel.clone();
        let sender = self.sender.clone();
        let inner = Arc::clone(&self.inner);
        move || {
            cancel.cancel();
            let _ = sender.send(UnifiedPushItem::Cancelled);
            inner.wake();
        }
    }

    /// Drop the active WebSocket connection without cancelling the subscription,
    /// triggering fallback and reconnection while preserving `pushState`.
    pub fn drop_connection(&self) {
        self.inner.drop_active_connection();
    }

    /// Return a closure that drops the active WebSocket connection without
    /// cancelling the subscription.
    pub fn connection_dropper(&self) -> impl Fn() + Send + Sync + 'static {
        let inner = Arc::clone(&self.inner);
        move || inner.drop_active_connection()
    }

    /// Stop push delivery and join the supervisor thread.
    ///
    /// Push stays on if a newer subscription of the same client took over.
    pub fn stop(&mut self) {
        self.cancel.cancel();
        let owns_push = {
            let mut target = self
                .inner
                .push_target
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Each subscription cancels only its own flag.
            target
                .take_if(|target| target.cancel.is_cancelled())
                .is_some()
        };
        self.inner.wake();
        if let Some(handle) = self.supervisor.take() {
            let _ = handle.join();
        }
        if !owns_push {
            return;
        }
        let active = {
            let mut guard = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(ref mut active) = guard.active
                && active.push_enabled
                && !active.conn.is_closed()
            {
                active.push_enabled = false;
                Some(Arc::clone(&active.conn))
            } else {
                None
            }
        };
        if let Some(conn) = active {
            let _ = conn.disable_push();
        }
    }
}

impl Drop for UnifiedPushSubscription {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The longest sleep of the push supervisor. [`WsTransportInner::wake`] ends it before.
const SUPERVISOR_MAX_WAIT: Duration = Duration::from_secs(60);

fn run_push_supervisor(
    inner: Arc<WsTransportInner>,
    data_types: Option<Vec<String>>,
    sender: Sender<UnifiedPushItem>,
    cancel: CancelFlag,
) {
    let mut fallback_es: Option<EventSourceSubscription> = None;
    let mut es_auth_version = inner.auth_version.load(Ordering::Acquire);
    let mut last_reported_mode: Option<(TransportMode, u64)> = None;
    // The credentials of the last reported 401.
    let mut refused: Option<u64> = None;

    let report_mode = |mode: TransportMode,
                       last: &mut Option<(TransportMode, u64)>,
                       inner: &WsTransportInner,
                       sender: &Sender<UnifiedPushItem>| {
        let ws_reconnects = inner.ws_reconnect_count();
        if *last != Some((mode, ws_reconnects)) {
            *last = Some((mode, ws_reconnects));
            let _ = sender.send(UnifiedPushItem::ModeChanged {
                mode,
                push_state: inner.current_push_state(),
                ws_reconnects,
            });
        }
    };

    while !cancel.is_cancelled() && !inner.shutdown.load(Ordering::Acquire) {
        // Read this first: a change after it ends the next sleep at once.
        let seen = inner.wakes();
        let info = inner
            .session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let current_auth_ver = inner.auth_version.load(Ordering::Acquire);

        if let Some(ref es) = fallback_es
            && es_auth_version != current_auth_ver
        {
            let headers = auth_headers_for(&inner, &info.event_source_url);
            es.set_headers(headers);
            es_auth_version = current_auth_ver;
        }

        if info.ws_url.is_none() || !info.supports_push || info.cyrus_push_blocked {
            if !info.is_cyrus && fallback_es.is_none() {
                fallback_es = start_fallback_eventsource(&inner, &info, data_types.as_deref());
                es_auth_version = current_auth_ver;
            }
            report_mode(
                if info.ws_url.is_none() {
                    TransportMode::HttpOnly
                } else if !info.supports_push && !info.is_cyrus {
                    inner.current_mode()
                } else {
                    TransportMode::HttpFallback
                },
                &mut last_reported_mode,
                &inner,
                &sender,
            );
            drain_fallback_and_wait(
                &inner,
                fallback_es.as_ref().map(|es| (es, es_auth_version)),
                &mut refused,
                &sender,
                &cancel,
                seen,
                SUPERVISOR_MAX_WAIT,
            );
            continue;
        }

        // Check if we already have a live WebSocket with matching auth.
        let live = {
            let guard = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().and_then(|active| {
                (!active.conn.is_closed() && active.auth_version == current_auth_ver)
                    .then(|| (active.id, Arc::clone(&active.conn)))
            })
        };

        if let Some((conn_id, conn)) = live {
            refused = None;
            if let Some(mut es) = fallback_es.take() {
                es.stop();
            }
            if info.supports_push {
                inner.enable_push_if_needed(conn_id, &conn);
            }
            report_mode(
                TransportMode::WebSocket,
                &mut last_reported_mode,
                &inner,
                &sender,
            );

            inner.wait_for_wake(&cancel, seen, SUPERVISOR_MAX_WAIT);
            continue;
        }

        // WebSocket is absent, closed, or has stale credentials.
        let retry_remaining = {
            let guard = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .next_retry_at
                .and_then(|t| t.checked_duration_since(Instant::now()))
        };

        if let Some(remaining) = retry_remaining {
            if fallback_es.is_none() {
                fallback_es = start_fallback_eventsource(&inner, &info, data_types.as_deref());
                es_auth_version = inner.auth_version.load(Ordering::Acquire);
            }
            report_mode(
                TransportMode::HttpFallback,
                &mut last_reported_mode,
                &inner,
                &sender,
            );
            drain_fallback_and_wait(
                &inner,
                fallback_es.as_ref().map(|es| (es, es_auth_version)),
                &mut refused,
                &sender,
                &cancel,
                seen,
                remaining,
            );
        } else {
            match inner.ensure_connected(Some(&cancel)) {
                Ok((conn_id, conn)) => {
                    if let Some(mut es) = fallback_es.take() {
                        es.stop();
                    }
                    if info.supports_push {
                        inner.enable_push_if_needed(conn_id, &conn);
                    }
                    report_mode(
                        TransportMode::WebSocket,
                        &mut last_reported_mode,
                        &inner,
                        &sender,
                    );
                    continue;
                }
                Err(WsConnectFailure::Cancelled) => continue,
                Err(failure) => {
                    if matches!(failure, WsConnectFailure::Unauthorized(_)) {
                        report_refusal(&inner, &sender, current_auth_ver, &mut refused);
                    }
                    if fallback_es.is_none() {
                        fallback_es =
                            start_fallback_eventsource(&inner, &info, data_types.as_deref());
                        es_auth_version = inner.auth_version.load(Ordering::Acquire);
                    }
                    report_mode(
                        TransportMode::HttpFallback,
                        &mut last_reported_mode,
                        &inner,
                        &sender,
                    );
                }
            }
        }
    }

    if let Some(mut es) = fallback_es.take() {
        es.stop();
    }
}

/// Report that the server refused the credentials of `auth_version`, one time
/// for each version. Newer credentials make an old refusal meaningless.
fn report_refusal(
    inner: &WsTransportInner,
    sender: &Sender<UnifiedPushItem>,
    auth_version: u64,
    refused: &mut Option<u64>,
) {
    if *refused != Some(auth_version) && inner.auth_version.load(Ordering::Acquire) == auth_version
    {
        *refused = Some(auth_version);
        let _ = sender.send(UnifiedPushItem::Unauthorized);
    }
}

fn auth_headers_for(inner: &WsTransportInner, url: &str) -> Vec<(String, String)> {
    inner
        .auth_header_for_url(url)
        .map(|val| vec![("Authorization".to_owned(), val)])
        .unwrap_or_default()
}

fn start_fallback_eventsource(
    inner: &Arc<WsTransportInner>,
    info: &WsSessionInfo,
    data_types: Option<&[String]>,
) -> Option<EventSourceSubscription> {
    let template = info.event_source_url.trim();
    if template.is_empty() || info.is_cyrus {
        return None;
    }
    let ping_seconds = inner
        .config
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .event_source_ping_seconds;
    let type_refs: Vec<&str> = data_types
        .map(|list| list.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let url = expand_url(template, &type_refs, false, ping_seconds);
    let headers = SharedHeaders::new(auth_headers_for(inner, &url));
    let wake_inner = Arc::clone(inner);
    let on_item = Arc::new(move || wake_inner.wake());
    Some(EventSourceSubscription::start_with_roots_and_wake(
        url,
        headers,
        CancelFlag::new(),
        EventSourceTimeouts::default(),
        inner.roots.clone(),
        on_item,
    ))
}

fn drain_fallback_and_wait(
    inner: &WsTransportInner,
    fallback_es: Option<(&EventSourceSubscription, u64)>,
    refused: &mut Option<u64>,
    sender: &Sender<UnifiedPushItem>,
    cancel: &CancelFlag,
    seen: u64,
    wait: Duration,
) {
    if let Some((es, auth_version)) = fallback_es {
        let mut forwarded = false;
        while let Some(item) = es.try_recv_item() {
            forwarded = true;
            match item {
                EventSourceItem::State(change) => {
                    let _ = sender.send(UnifiedPushItem::State(change));
                }
                EventSourceItem::Connected | EventSourceItem::Reconnected { .. } => {
                    *refused = None;
                    let _ = sender.send(UnifiedPushItem::FallbackConnected);
                }
                EventSourceItem::Unauthorized => {
                    report_refusal(inner, sender, auth_version, refused);
                }
                EventSourceItem::Cancelled => {}
            }
        }
        if forwarded {
            return;
        }
    }
    inner.wait_for_wake(cancel, seen, wait);
}

#[cfg(test)]
mod tests {
    use super::*;
    use jmap_proto::session::Account;
    use serde_json::json;

    /// Suspend the computer for `time`, during which the path drops the socket. Then create a mailbox.
    fn create_a_mailbox_after_a_suspend(time: Duration) -> (jmap_mock::MockServer, bool) {
        let server = jmap_mock::MockServer::builder().with_websocket().start();
        let client = crate::Client::builder()
            .websocket_config(WebSocketTransportConfig {
                timeouts: WebSocketTimeouts {
                    connect: Duration::from_secs(5),
                    request: Duration::from_secs(2),
                },
                ..WebSocketTransportConfig::default()
            })
            .connect(server.origin(), crate::Credentials::none())
            .expect("connect");
        client.echo(json!({})).expect("the WebSocket opens");
        server.blackhole_websocket_connections();
        {
            let transport = client.ws_transport().expect("a WebSocket client");
            let mut state = transport.inner.state.lock().unwrap();
            let active = state.active.as_mut().expect("the WebSocket is open");
            Arc::get_mut(&mut active.conn)
                .expect("no request runs")
                .pretend_suspend(time);
        }
        let request = Request::new(["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"])
            .call(
                "Mailbox/set",
                &json!({"accountId": server.account_id(), "create": {"n": {"name": "New"}}}),
                "c0",
            )
            .unwrap();
        let saved = client.api_call(&request).is_ok();
        (server, saved)
    }

    #[test]
    fn a_write_after_a_suspend_does_not_use_the_old_websocket() {
        let (server, saved) = create_a_mailbox_after_a_suspend(Duration::from_secs(60));
        assert!(saved, "the write went to the dead socket");
        assert_eq!(server.api_requests(), 1, "the write goes out one time");
    }

    #[test]
    fn a_short_suspend_keeps_the_websocket() {
        let (server, saved) = create_a_mailbox_after_a_suspend(Duration::from_secs(5));
        assert!(!saved, "the request goes to the socket, which is dead here");
        assert_eq!(
            server.api_requests(),
            0,
            "a write that was sent does not repeat"
        );
    }

    #[test]
    fn a_socket_that_closes_before_its_first_use_waits_for_the_next_connection() {
        let server = jmap_mock::MockServer::builder().with_websocket().start();
        let client =
            crate::Client::connect(server.origin(), crate::Credentials::none()).expect("connect");
        client.echo(json!({})).expect("the WebSocket opens");
        let inner = &client.ws_transport().expect("a WebSocket client").inner;
        let conn = {
            let mut state = inner.state.lock().unwrap();
            state.active.take().expect("the WebSocket is open").conn
        };
        conn.close().expect("close");
        let request = client
            .ws_transport()
            .and_then(|ws| ws.watch_reconnect(None))
            .expect("the WebSocket is down");

        assert!(inner.install(99, &conn, 0, "ws://x/ws").is_err());
        assert!(!request.reconnected(), "the HTTP request must go on");
        let state = inner.state.lock().unwrap();
        assert!(state.active.is_none());
        assert!(
            state.next_retry_at.is_some_and(|at| at > Instant::now()),
            "the next connection must wait"
        );
    }

    fn cyrus_session(version: Option<&str>) -> Session {
        let mut session = Session::new("u", "https://x/api", "https://x/dl", "https://x/up", "s1")
            .with_capability(CAPABILITY_CYRUS_MAIL, json!({}))
            .with_account(
                "u",
                Account::new("u").with_capability(CAPABILITY_CYRUS_MAIL, json!({})),
            );
        if let Some(version) = version {
            session = session.with_capability(
                CAPABILITY_BACKEND_INFO,
                json!({"product": {"name": "Cyrus JMAP", "version": version}}),
            );
        }
        session
    }

    #[test]
    fn cyrus_push_is_safe_from_3_14_on() {
        for (version, safe) in [
            ("3.14.0", true),
            ("3.14.0-beta1", true),
            ("3.15.0-alpha0-124-gf6f8c910d", true),
            ("4.0", true),
            ("3.13.8-650-g373ea661b", false),
            ("3.12.5", false),
            ("3", false),
            ("unknown", false),
        ] {
            assert_eq!(
                cyrus_push_is_safe(&cyrus_session(Some(version))),
                safe,
                "{version}"
            );
        }
        assert!(!cyrus_push_is_safe(&cyrus_session(None)));
    }

    #[test]
    fn push_is_blocked_only_on_a_cyrus_that_holds_its_lock() {
        let mut info = WsSessionInfo::default();
        info.update_from_session(&cyrus_session(Some("3.12.5")));
        assert!(info.is_cyrus && info.cyrus_push_blocked);

        info.update_from_session(&cyrus_session(Some("3.14.0")));
        assert!(info.is_cyrus && !info.cyrus_push_blocked);

        let plain = Session::new("u", "https://x/api", "https://x/dl", "https://x/up", "s1");
        info.update_from_session(&plain);
        assert!(!info.is_cyrus && !info.cyrus_push_blocked);
    }
}
