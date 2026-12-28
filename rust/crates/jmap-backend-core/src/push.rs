// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Turning a server-pushed `StateChange` into the refresh EDS already runs.
//!
//! A push must "trigger the EXISTING `get_changes_sync` path rather than
//! growing a second sync mechanism", and evolution-ews is the precedent to
//! study. The precedent is short: `ebb_ews_server_notification_cb` decides
//! if a server notification concerns the folder of *this* backend. If it
//! does, it calls `e_book_meta_backend_schedule_refresh` and nothing else.
//! EDS does the rest: `schedule_refresh` does nothing if a refresh already
//! runs or waits to run, so the backend must refresh again after a refresh
//! that a push arrived in. Otherwise it dispatches through
//! `e_book_backend_schedule_custom_operation`, and the refresh gets to
//! `get_changes_sync` with the stored sync tag. Thus a burst of pushes costs
//! one `/changes` round trip, and all of the sync logic stays where it is
//! now, with its tests.
//!
//! [`PushRefresh`] is the Rust half of that callback, without the EDS call.
//! Its pump thread owns a push subscription. The first choice is an
//! [`UnifiedPushSubscription`] on the WebSocket that the JMAP requests of the
//! client also use. Else it is a [`WebSocketPushSubscription`] on a second
//! socket, or an [`EventSourceSubscription`]. It decides which pushes concern the backend,
//! and calls an action that the caller supplies.
//! This injected action makes the module testable: a real `EBookMetaBackend`
//! needs a running `evolution-source-registry`. Thus the tests drive the pump
//! with a counting closure, and the backends pass a closure that calls
//! `e_book_meta_backend_schedule_refresh` through a
//! [`WeakBackend`]. The address book backend is the
//! exception: it queues its own refresh, because the EDS scheduled refresh can
//! deadlock with a manual-query book view.
//!
//! Push makes refreshes faster, but correctness never depends on it. The
//! periodic refresh of EDS still runs if the stream never connects, if the
//! server advertises neither WebSocket push nor `eventSourceUrl`, or if the
//! action does nothing because the backend is gone. Nothing here reports an
//! error, and that is deliberate.
//!
//! ## Lifetime
//!
//! [`PushRefresh::stop`] cancels the subscription and waits until the pump
//! has dropped the action, and `Drop` calls it. Thus, after the `PushRefresh`
//! is gone, the action cannot run. Then `stop` waits at most one second for
//! the subscription to close and joins the thread. A reader in a connect
//! or a DNS lookup cannot wake, so after that time the thread detaches and
//! ends on its own. One case cannot join: the action *itself* drops the
//! last reference to the backend, so the finalize of the backend (and thus
//! this `Drop`) runs on the pump thread. A join there would deadlock on
//! itself, so in that case the thread detaches. This is safe: the thread
//! holds nothing that `Drop` frees, and the cancellation that the thread is
//! about to see is already set.

use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gobject_sys::GObject;
use jmap_client::eventsource::{EventSourceItem, SharedHeaders, expand_url};
use jmap_client::transport::CancelFlag;
use jmap_client::ws_transport::TransportMode;
use jmap_client::{
    Client, EventSourceSubscription, EventSourceTimeouts, UnifiedPushItem, UnifiedPushSubscription,
    WebSocketPushItem, WebSocketPushSubscription, WebSocketPushTimeouts, cyrus_push_is_safe,
};
use jmap_proto::Id;
use jmap_proto::State;
use jmap_proto::push::StateChange;
use jmap_proto::session::{CAPABILITY_CYRUS_MAIL, CAPABILITY_WEBSOCKET, Session};

use crate::weak::WeakBackend;

/// How often the pump of a subscription with its own socket examines the
/// cancellation flag. A stop cannot wake this pump while the subscription connects.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// The longest sleep of the pump on the shared WebSocket. A stop wakes this pump.
const IDLE_WAIT: Duration = Duration::from_secs(60);

/// How often to ask the server for a `ping` event (RFC 8620 §7.3).
///
/// Nothing reads the pings ([`jmap_client::eventsource`] discards them). But
/// they are the only thing that makes an idle stream *write*. A write is how
/// either end learns that the connection silently died (a NAT rebinding, a
/// dropped VPN), instead of an infinite wait on a socket that will never
/// deliver data. Two minutes is safely shorter than the shortest NAT idle
/// timeouts in common use.
const PING_SECONDS: u32 = 120;

/// How long [`PushRefresh::stop`] waits for the subscription to close after
/// the pump has dropped the action.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// The shortest time between two refreshes for a reconnect gap. A stream that
/// connects and drops in a loop then costs one refresh per interval.
const GAP_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

/// One event of a push stream, as the pump sees it.
enum PushEvent {
    State(StateChange),
    /// The stream connected again after a drop.
    Reconnected,
    /// Push is up for the first time. Changes before this moment got no push.
    Connected,
    /// The server refused the credentials of the stream.
    Unauthorized,
}

/// Finds the gaps of a push on the shared WebSocket of a client.
///
/// The subscription reports each change of transport mode and each reconnect.
struct UnifiedGaps {
    reconnects: u64,
    seen_mode: bool,
    /// A gap that the pump did not report yet.
    pending: bool,
    /// A first connection that the pump did not report yet.
    connected: bool,
}

impl UnifiedGaps {
    fn new(reconnects: u64) -> Self {
        Self {
            reconnects,
            seen_mode: false,
            pending: false,
            connected: false,
        }
    }

    /// Records the gap that `item` or a changed `reconnects` shows. The first
    /// mode report is the first connect, not a gap. With WebSocket as its
    /// mode, push is up. The EventSource of the other modes reports its own
    /// connect, and each such connect is a gap.
    fn observe(&mut self, item: Option<&UnifiedPushItem>, reconnects: u64) {
        if let Some(UnifiedPushItem::FallbackConnected) = item {
            self.pending = true;
        }
        if let Some(UnifiedPushItem::ModeChanged { mode, .. }) = item {
            if self.seen_mode {
                self.pending = true;
            } else if *mode == TransportMode::WebSocket {
                self.connected = true;
            }
            self.seen_mode = true;
        }
        if reconnects != self.reconnects {
            self.reconnects = reconnects;
            self.pending = true;
        }
    }

    /// Takes the event that the pump must see next, the first connection
    /// before a gap.
    fn take(&mut self) -> Option<PushEvent> {
        if std::mem::take(&mut self.connected) {
            Some(PushEvent::Connected)
        } else if std::mem::take(&mut self.pending) {
            Some(PushEvent::Reconnected)
        } else {
            None
        }
    }
}

/// Decides when the refresh for a reconnect gap runs.
///
/// A server need not send again the `StateChange` objects of the time when
/// the stream was down, so each reconnect needs one refresh. A reconnect
/// during the interval waits for its end; it is not lost.
#[derive(Default)]
struct GapRefresh {
    waiting: bool,
    last: Option<Instant>,
}

impl GapRefresh {
    fn reconnected(&mut self) {
        self.waiting = true;
    }

    /// How long the pump can sleep before a refresh is due.
    fn time_left(&self, now: Instant) -> Duration {
        match self.last {
            Some(last) if self.waiting => {
                GAP_REFRESH_INTERVAL.saturating_sub(now.saturating_duration_since(last))
            }
            _ => IDLE_WAIT,
        }
    }

    /// True one time for each interval in which a reconnect waits.
    fn take_due(&mut self, now: Instant) -> bool {
        let too_soon = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < GAP_REFRESH_INTERVAL);
        if !self.waiting || too_soon {
            return false;
        }
        self.waiting = false;
        self.last = Some(now);
        true
    }
}

/// The `Authorization` header that `client` sends now, as push headers.
/// Returns no header for an unauthenticated client.
pub fn authorization_headers(client: &Client) -> Vec<(String, String)> {
    client
        .authorization_header()
        .map(|value| vec![("Authorization".to_owned(), value)])
        .unwrap_or_default()
}

/// Starts to push refreshes at `backend`, preferring the RFC 8887 WebSocket
/// of the requests of `client` when `urn:ietf:params:jmap:websocket`
/// advertises `supportsPush: true` and falling back to `eventSourceUrl` (RFC 8620 §7.3). If neither is available
/// or WebSocket push fails to initialize without an EventSource fallback,
/// returns `None` without an error: on a server without push, the periodic
/// refresh of EDS stays the only trigger. On Cyrus, push uses only the
/// WebSocket, and only from Cyrus 3.14 on: an older Cyrus holds the lock of
/// the user for the whole life of a push connection.
///
/// `schedule_refresh` is the EDS call to make, which is per backend
/// (`e_book_meta_backend_schedule_refresh` and its calendar twin). The call
/// goes through a [`WeakBackend`], so it does not run on a backend that EDS
/// has already released.
///
/// # Safety
///
/// `backend` must be a valid GObject with a strong reference held for the
/// duration of this call. `schedule_refresh` must accept a pointer to the
/// actual type of that object.
pub unsafe fn start_for(
    backend: *mut GObject,
    client: &Client,
    account_id: &Id,
    types: &[&str],
    schedule_refresh: unsafe extern "C" fn(*mut GObject),
) -> Option<PushRefresh> {
    let action = move |object: *mut GObject, _types: &[String]| {
        // SAFETY: `object` is a strong reference to the object of `backend`,
        // under the same contract as the doc of `start_for`. The caller
        // promised that `schedule_refresh` accepts the type of that object.
        unsafe { schedule_refresh(object) };
    };
    // SAFETY: forwarded to `start_for_with`, which has the same contract on
    // `backend`.
    unsafe { start_for_with(backend, client, account_id, types, action) }
}

/// Like [`start_for`], but for a caller whose action must know which of
/// `types` the pushed `StateChange` actually named. A plain `unsafe extern
/// "C" fn(*mut GObject)` cannot carry that, because it must match the fixed
/// signature of a real vtable entry point (the case of `start_for`).
/// `jmap-mail` uses this: a `Mailbox` change and an `Email`/`EmailDelivery`
/// change ask Camel for two different things, and one `StateChange` can name
/// both.
///
/// # Safety
///
/// Same contract as [`start_for`]: `backend` must be a valid GObject with a
/// strong reference held for the duration of this call, and `action` must
/// accept a pointer to the actual type of that object.
pub unsafe fn start_for_with(
    backend: *mut GObject,
    client: &Client,
    account_id: &Id,
    types: &[&str],
    action: impl Fn(*mut GObject, &[String]) + Send + Sync + 'static,
) -> Option<PushRefresh> {
    // SAFETY: `backend` is valid and referenced, by this function's contract.
    let weak = unsafe { WeakBackend::new(backend) };
    PushRefresh::start_for_client(client, account_id, types, move |matched: &[String]| {
        // SAFETY: `with_strong` runs this only while it holds a strong
        // reference to the object that `backend` pointed to, and the
        // caller promised that `action` accepts the type of that object.
        weak.with_strong(|object| action(object, matched));
    })
}

/// Whether `account_id` advertises Cyrus's mail vendor capability in
/// `session`, meaning the server is Cyrus. An unknown account id is not
/// Cyrus.
fn is_cyrus_account(session: &Session, account_id: &Id) -> bool {
    session
        .accounts
        .get(account_id)
        .is_some_and(|account| account.has_capability(CAPABILITY_CYRUS_MAIL))
}

/// Whether `session` advertises `urn:ietf:params:jmap:websocket` with
/// `supportsPush: true`.
fn ws_supports_push(session: &Session) -> bool {
    session
        .capabilities
        .get(CAPABILITY_WEBSOCKET)
        .and_then(|capability| capability.get("supportsPush"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// A live JMAP Push subscription that refreshes one backend.
pub struct PushRefresh {
    cancel: CancelFlag,
    /// The pump thread, and the channel on which it reports that it dropped
    /// the action and then the subscription.
    pump: Option<(JoinHandle<()>, Receiver<()>)>,
    headers: SharedHeaders,
    drop_conn: Box<dyn Fn() + Send + Sync>,
    /// Ends the wait of the pump for the next event. This must not close a
    /// socket that also carries the JMAP requests of the client.
    wake_pump: Box<dyn Fn() + Send + Sync>,
    is_websocket: bool,
}

impl PushRefresh {
    /// Subscribes to `url` (an `eventSourceUrl` that
    /// [`jmap_client::eventsource::expand_url`] already expanded). Runs
    /// `refresh` each time a pushed `StateChange` names `account_id` together
    /// with at least one of `types` with a new state string.
    ///
    /// `types` is the same list that the `types` parameter of the URL asks
    /// the server to filter by. This function applies it again for two
    /// reasons. The filter is a courtesy of the server, not an obligation
    /// (RFC 8620 §7.3 lets it push more). Also, a `StateChange` covers each
    /// account that the session can see, not only the account of this
    /// backend.
    ///
    /// An empty `types` accepts any type for the account. This matches the
    /// `*` that [`expand_url`] puts in
    /// the URL for the same input.
    ///
    /// `refresh` receives the subset of `types` that the relevant
    /// `StateChange` named with a new state string (all such types for this
    /// account, if `types` is empty). Most callers ignore it and always
    /// refresh. But a caller that must know which JMAP type changed
    /// (`jmap-mail`, message vs. folder list) needs it.
    ///
    /// `refresh` also runs with all of `types` after the stream connects
    /// again, because the changes of the gap get no push. It also runs one
    /// time when push is up for the first time, because a change after the
    /// last read of the caller got no push. When the server refuses the
    /// credentials of the stream, `refresh` runs one time for these
    /// credentials: the request of the refresh gets a 401 too, and the caller
    /// then gets a new OAuth 2.0 token.
    pub fn start(
        url: String,
        headers: Vec<(String, String)>,
        account_id: Id,
        types: Vec<String>,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Self {
        Self::start_accounts(url, headers, vec![account_id], types, refresh)
    }

    /// Like [`PushRefresh::start`], for a `StateChange` that names any of
    /// `accounts`. Each account keeps its own last state string per type.
    /// `refresh` receives each matched type one time, also when several
    /// accounts name it.
    pub fn start_accounts(
        url: String,
        headers: Vec<(String, String)>,
        accounts: Vec<Id>,
        types: Vec<String>,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Self {
        let cancel = CancelFlag::new();
        let headers = SharedHeaders::new(headers);
        let subscription = EventSourceSubscription::start_with_roots(
            url,
            headers.clone(),
            cancel.clone(),
            EventSourceTimeouts::default(),
            crate::tls::system_roots(),
        );
        let drop_conn = Box::new(subscription.connection_dropper());
        let wake_pump = Box::new(subscription.connection_dropper());
        Self::spawn_pump(
            cancel,
            headers,
            drop_conn,
            wake_pump,
            false,
            accounts,
            types,
            move |wait| match subscription.recv_item_timeout(wait.min(POLL_INTERVAL))? {
                EventSourceItem::State(change) => Some(PushEvent::State(change)),
                EventSourceItem::Reconnected { .. } => Some(PushEvent::Reconnected),
                EventSourceItem::Connected => Some(PushEvent::Connected),
                EventSourceItem::Unauthorized => Some(PushEvent::Unauthorized),
                // An item that a later library version added means nothing here.
                _ => None,
            },
            refresh,
        )
    }

    fn from_websocket(
        subscription: WebSocketPushSubscription,
        accounts: Vec<Id>,
        types: Vec<String>,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Self {
        let cancel = subscription.cancel_flag();
        let headers = subscription.shared_headers();
        let drop_conn = Box::new(subscription.connection_dropper());
        let wake_pump = Box::new(subscription.connection_dropper());
        Self::spawn_pump(
            cancel,
            headers,
            drop_conn,
            wake_pump,
            true,
            accounts,
            types,
            move |wait| match subscription.recv_item_timeout(wait.min(POLL_INTERVAL))? {
                WebSocketPushItem::State { change, .. } => Some(PushEvent::State(change)),
                WebSocketPushItem::Reconnected { .. } => Some(PushEvent::Reconnected),
                WebSocketPushItem::Connected => Some(PushEvent::Connected),
                // An item that a later library version added means nothing here.
                _ => None,
            },
            refresh,
        )
    }

    /// Pumps a subscription on the WebSocket that the requests of the client
    /// also use. A new socket of the client is a gap in the push: the server
    /// does not send again the changes of the time without a socket.
    fn from_unified(
        subscription: UnifiedPushSubscription,
        accounts: Vec<Id>,
        types: Vec<String>,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Self {
        let cancel = subscription.cancel_flag();
        let drop_conn = Box::new(subscription.connection_dropper());
        let wake_pump = Box::new(subscription.canceller());
        let mut gaps = UnifiedGaps::new(subscription.ws_reconnect_count());
        Self::spawn_pump(
            cancel,
            SharedHeaders::new(Vec::new()),
            drop_conn,
            wake_pump,
            true,
            accounts,
            types,
            move |wait| {
                if let Some(event) = gaps.take() {
                    return Some(event);
                }
                let item = subscription.recv_item_timeout(wait);
                gaps.observe(item.as_ref(), subscription.ws_reconnect_count());
                match item {
                    Some(UnifiedPushItem::State(change)) => Some(PushEvent::State(change)),
                    Some(UnifiedPushItem::Unauthorized) => Some(PushEvent::Unauthorized),
                    _ => gaps.take(),
                }
            },
            refresh,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_pump(
        cancel: CancelFlag,
        headers: SharedHeaders,
        drop_conn: Box<dyn Fn() + Send + Sync>,
        wake_pump: Box<dyn Fn() + Send + Sync>,
        is_websocket: bool,
        accounts: Vec<Id>,
        types: Vec<String>,
        mut recv_next: impl FnMut(Duration) -> Option<PushEvent> + Send + 'static,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Self {
        let (phase, phases) = mpsc::channel();
        let pump = {
            let cancel = cancel.clone();
            thread::spawn(move || {
                // The first account names the subscription in the log.
                let account_id = accounts.first().cloned().unwrap_or_else(|| Id::new(""));
                let mut last_state = BTreeMap::new();
                let mut gap = GapRefresh::default();
                while !cancel.is_cancelled() {
                    match recv_next(gap.time_left(Instant::now())) {
                        Some(PushEvent::State(change)) => {
                            let matched = concerns_any(&change, &accounts, &types, &mut last_state);
                            if !matched.is_empty() {
                                tracing::debug!(
                                    account_id = account_id.as_str(),
                                    "a pushed StateChange concerns this backend; scheduling a refresh"
                                );
                                refresh(&matched);
                            }
                        }
                        Some(PushEvent::Reconnected) => gap.reconnected(),
                        Some(PushEvent::Unauthorized) => {
                            tracing::debug!(
                                account_id = account_id.as_str(),
                                "the server refused the credentials of the push; a refresh gets new ones"
                            );
                            gap.reconnected();
                        }
                        Some(PushEvent::Connected) => {
                            tracing::debug!(
                                account_id = account_id.as_str(),
                                "push is up for the first time; scheduling a refresh for the time before"
                            );
                            refresh(&types);
                        }
                        None => {}
                    }
                    if gap.take_due(Instant::now()) {
                        tracing::debug!(
                            account_id = account_id.as_str(),
                            "the push stream had a gap; scheduling a refresh"
                        );
                        refresh(&types);
                    }
                }
                drop(refresh);
                let _ = phase.send(());
                drop(recv_next);
                let _ = phase.send(());
            })
        };
        Self {
            cancel,
            pump: Some((pump, phases)),
            headers,
            drop_conn,
            wake_pump,
            is_websocket,
        }
    }

    /// Subscribes to JMAP push notifications for `client` and `account_id`.
    /// With RFC 8887 `supportsPush: true`, push uses the WebSocket of the
    /// requests of `client`. That subscription falls back to EventSource by
    /// itself. A client without its own WebSocket gets a second socket for
    /// push, and a server without WebSocket push gets EventSource.
    pub fn start_for_client(
        client: &Client,
        account_id: &Id,
        types: &[&str],
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Option<Self> {
        Self::start_for_client_with_timeouts(
            client,
            account_id,
            types,
            WebSocketPushTimeouts::default(),
            refresh,
        )
    }

    /// Like [`PushRefresh::start_for_client`], with explicit WebSocket push
    /// timeouts. Only a second socket for push uses `ws_timeouts`; the
    /// shared socket uses the configuration of `client`.
    pub fn start_for_client_with_timeouts(
        client: &Client,
        account_id: &Id,
        types: &[&str],
        ws_timeouts: WebSocketPushTimeouts,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Option<Self> {
        Self::start_for_client_accounts_with_timeouts(
            client,
            std::slice::from_ref(account_id),
            types,
            ws_timeouts,
            refresh,
        )
    }

    /// Like [`PushRefresh::start_for_client`], for a `StateChange` that names
    /// any of `accounts` (see [`PushRefresh::start_accounts`]). Returns `None`
    /// for an empty `accounts`, and when any of them is on a Cyrus server.
    pub fn start_for_client_accounts(
        client: &Client,
        accounts: &[Id],
        types: &[&str],
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Option<Self> {
        Self::start_for_client_accounts_with_timeouts(
            client,
            accounts,
            types,
            WebSocketPushTimeouts::default(),
            refresh,
        )
    }

    fn start_for_client_accounts_with_timeouts(
        client: &Client,
        accounts: &[Id],
        types: &[&str],
        ws_timeouts: WebSocketPushTimeouts,
        refresh: impl Fn(&[String]) + Send + 'static,
    ) -> Option<Self> {
        let account_id = accounts.first()?;
        let session = client.session();
        let cyrus = accounts
            .iter()
            .any(|account| is_cyrus_account(&session, account));
        if cyrus && !cyrus_push_is_safe(&session) {
            tracing::debug!(
                account_id = account_id.as_str(),
                "the account is on a Cyrus server older than 3.14; push stays off for it"
            );
            return None;
        }
        let type_names: Vec<String> = types.iter().map(|name| (*name).to_owned()).collect();
        if ws_supports_push(&session) {
            match client.unified_push(types) {
                Ok(subscription) => {
                    tracing::debug!(
                        account_id = account_id.as_str(),
                        "subscribing to JMAP push over WebSocket, on the socket of the requests"
                    );
                    return Some(Self::from_unified(
                        subscription,
                        accounts.to_vec(),
                        type_names,
                        refresh,
                    ));
                }
                Err(error) => {
                    tracing::debug!(
                        account_id = account_id.as_str(),
                        %error,
                        "failed to start push on the WebSocket of the requests"
                    );
                }
            }
        }
        if ws_supports_push(&session) {
            match client.websocket_push_with_timeouts(types, ws_timeouts) {
                Ok(subscription) => {
                    tracing::debug!(
                        account_id = account_id.as_str(),
                        "subscribing to JMAP push over WebSocket, on a second socket"
                    );
                    return Some(Self::from_websocket(
                        subscription,
                        accounts.to_vec(),
                        type_names,
                        refresh,
                    ));
                }
                Err(error) => {
                    tracing::debug!(
                        account_id = account_id.as_str(),
                        %error,
                        "failed to start WebSocket push; falling back to EventSource"
                    );
                }
            }
        }
        let template = session.event_source_url.trim();
        if template.is_empty() || cyrus {
            tracing::debug!("the server offers no usable eventSourceUrl; push is unavailable");
            return None;
        }
        let url = expand_url(template, types, false, PING_SECONDS);
        let headers = authorization_headers(client);

        tracing::debug!(
            account_id = account_id.as_str(),
            "subscribing to JMAP push over EventSource"
        );
        Some(Self::start_accounts(
            url,
            headers,
            accounts.to_vec(),
            type_names,
            refresh,
        ))
    }

    /// Whether this subscription uses the RFC 8887 WebSocket transport. The
    /// shared socket also counts while it falls back to EventSource.
    pub fn is_websocket(&self) -> bool {
        self.is_websocket
    }

    /// Drop the active underlying transport socket without cancelling the
    /// subscription.
    pub fn drop_connection(&self) {
        (self.drop_conn)();
    }

    /// Replaces the `Authorization` header that this subscription sends on
    /// future reconnect attempts. A backend calls this immediately after its
    /// own `refresh_credentials` installs a new OAuth 2.0 access token on the
    /// connection. Thus a subscription that the server refused because of a
    /// stale token uses the new token on its next reconnect. It does not
    /// loop on the same failure until the backend itself reconnects (see the
    /// module doc of [`jmap_client::eventsource`]). A subscription on the
    /// shared socket ignores this: it takes the credentials of the client.
    pub fn set_headers(&self, headers: Vec<(String, String)>) {
        self.headers.set(headers);
    }

    /// Stops listening and waits until the pump has dropped the action, so
    /// that no further refresh can start after this returns. Idempotent;
    /// `Drop` calls it.
    pub fn stop(&mut self) {
        self.cancel.cancel();
        (self.wake_pump)();
        let Some((pump, phases)) = self.pump.take() else {
            return;
        };
        if pump.thread().id() == thread::current().id() {
            // This is inside the `refresh` call of the pump: it dropped the
            // last reference to the backend, so finalize (and this `stop`)
            // runs on the pump thread. A join would join this thread itself.
            // Detach is sufficient: the cancellation above is already set, and
            // the pump examines it before it could call `refresh` again.
            tracing::debug!("push refresh stopped from its own pump thread; detaching");
            return;
        }
        // An error on the first receive means that the pump has ended already.
        if phases.recv().is_ok()
            && phases.recv_timeout(CLOSE_WAIT) == Err(RecvTimeoutError::Timeout)
        {
            tracing::debug!("the push subscription does not close; detaching its pump");
            return;
        }
        let _ = pump.join();
    }
}

impl Drop for PushRefresh {
    fn drop(&mut self) {
        self.stop();
    }
}

/// [`concerns`] for each of `accounts`, each with its own last states. A
/// type that several accounts name is in the result one time, in the order of
/// its first match.
fn concerns_any(
    change: &StateChange,
    accounts: &[Id],
    types: &[String],
    last_state: &mut BTreeMap<Id, BTreeMap<String, State>>,
) -> Vec<String> {
    let mut matched: Vec<String> = Vec::new();
    for account in accounts {
        let last = last_state.entry(account.clone()).or_default();
        for name in concerns(change, account, types, last) {
            if !matched.contains(&name) {
                matched.push(name);
            }
        }
    }
    matched
}

/// Which of `types` a pushed `StateChange` names for `account_id` with a
/// state string that is different from the last one seen. Empty if the
/// change does not concern this account, names none of the requested types,
/// or names only types whose state string did not change since the last
/// call. An empty `types` accepts each type that the account has, so each
/// type that the `StateChange` names for it is a candidate.
///
/// The `StateChange` of RFC 8620 §7.1 has a state string per (account,
/// type). This function compares it with `last_state`, and updates
/// `last_state` for each candidate, matched or not. Thus a server that
/// pushes the same state many times causes zero refreshes after the first.
/// The first time a type appears always counts as a change, because
/// `last_state` has no value to compare it with yet.
fn concerns(
    change: &StateChange,
    account_id: &Id,
    types: &[String],
    last_state: &mut BTreeMap<String, State>,
) -> Vec<String> {
    let Some(state) = change.changed.get(account_id) else {
        return Vec::new();
    };
    let candidates: Vec<&String> = if types.is_empty() {
        state.keys().collect()
    } else {
        types
            .iter()
            .filter(|name| state.contains_key(name.as_str()))
            .collect()
    };
    let mut matched = Vec::new();
    for name in candidates {
        let new_state = &state[name];
        let is_change = last_state.get(name) != Some(new_state);
        if is_change {
            matched.push(name.clone());
        }
        last_state.insert(name.clone(), new_state.clone());
    }
    matched
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use jmap_client::eventsource::expand_url;

    use super::*;

    fn change(account: &str, kind: &str) -> StateChange {
        change_with_state(account, kind, "s1")
    }

    fn change_with_state(account: &str, kind: &str, state: &str) -> StateChange {
        let mut types = BTreeMap::new();
        types.insert(kind.to_owned(), State::new(state));
        let mut changed = BTreeMap::new();
        changed.insert(Id::new(account), types);
        StateChange::new(changed)
    }

    fn names(types: &[&str]) -> Vec<String> {
        types.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Cyrus holds its own lock across the whole lifetime of an EventSource
    /// stream, which deadlocks every other JMAP call the session makes
    /// meanwhile. The account must be recognised so that [`start_for_with`]
    /// can skip opening a push subscription against such a server.
    #[test]
    fn a_cyrus_account_is_recognised_by_its_vendor_capability() {
        use jmap_proto::session::{Account, CAPABILITY_CYRUS_MAIL, Session};

        let cyrus_account = Id::new("a1");
        let session = Session::new(
            "user",
            "https://x/api",
            "https://x/dl",
            "https://x/up",
            "s1",
        )
        .with_accounts(BTreeMap::from([(
            cyrus_account.clone(),
            Account::new("Cyrus").with_capability(CAPABILITY_CYRUS_MAIL, serde_json::json!({})),
        )]));

        assert!(is_cyrus_account(&session, &cyrus_account));
    }

    #[test]
    fn an_account_with_no_cyrus_capability_is_not_mistaken_for_one() {
        use jmap_proto::session::{Account, Session};

        let plain_account = Id::new("a1");
        let session = Session::new(
            "user",
            "https://x/api",
            "https://x/dl",
            "https://x/up",
            "s1",
        )
        .with_accounts(BTreeMap::from([(
            plain_account.clone(),
            Account::new("Stalwart"),
        )]));

        assert!(!is_cyrus_account(&session, &plain_account));
    }

    #[test]
    fn an_unknown_account_id_is_not_mistaken_for_cyrus() {
        use jmap_proto::session::Session;

        let session = Session::new(
            "user",
            "https://x/api",
            "https://x/dl",
            "https://x/up",
            "s1",
        );
        assert!(!is_cyrus_account(&session, &Id::new("missing")));
    }

    #[test]
    fn a_change_to_a_watched_type_on_this_account_concerns_us() {
        assert_eq!(
            concerns(
                &change("a1", "ContactCard"),
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut BTreeMap::new()
            ),
            names(&["ContactCard"]),
            "the matched types must name the type that actually changed"
        );
    }

    #[test]
    fn a_change_to_another_account_does_not() {
        assert!(
            concerns(
                &change("a2", "ContactCard"),
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut BTreeMap::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn a_change_to_a_type_we_did_not_ask_about_does_not() {
        assert!(
            concerns(
                &change("a1", "Email"),
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut BTreeMap::new()
            )
            .is_empty()
        );
    }

    #[test]
    fn asking_for_no_types_in_particular_accepts_any_on_this_account() {
        assert_eq!(
            concerns(
                &change("a1", "Email"),
                &Id::new("a1"),
                &[],
                &mut BTreeMap::new()
            ),
            names(&["Email"]),
            "an empty filter matches, and names, whichever type changed"
        );
    }

    #[test]
    fn a_change_naming_two_watched_types_reports_both() {
        let mut types = BTreeMap::new();
        types.insert("Email".to_owned(), State::new("s1"));
        types.insert("Mailbox".to_owned(), State::new("s1"));
        let mut changed = BTreeMap::new();
        changed.insert(Id::new("a1"), types);
        let change = StateChange::new(changed);

        let mut matched = concerns(
            &change,
            &Id::new("a1"),
            &names(&["Email", "Mailbox"]),
            &mut BTreeMap::new(),
        );
        matched.sort();
        assert_eq!(matched, names(&["Email", "Mailbox"]));
    }

    #[test]
    fn a_repeated_state_string_does_not_concern_us_again() {
        let mut last_state = BTreeMap::new();
        let first = change_with_state("a1", "ContactCard", "s1");
        assert_eq!(
            concerns(
                &first,
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut last_state
            ),
            names(&["ContactCard"]),
            "the first sighting of a state string always counts as a change"
        );

        let repeat = change_with_state("a1", "ContactCard", "s1");
        assert!(
            concerns(
                &repeat,
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut last_state
            )
            .is_empty(),
            "the same state string seen again must not concern us a second time"
        );

        let genuinely_new = change_with_state("a1", "ContactCard", "s2");
        assert_eq!(
            concerns(
                &genuinely_new,
                &Id::new("a1"),
                &names(&["ContactCard"]),
                &mut last_state
            ),
            names(&["ContactCard"]),
            "a state string that actually differs from the last one seen must concern us"
        );
    }

    #[test]
    fn each_type_tracks_its_own_last_seen_state_independently() {
        let mut last_state = BTreeMap::new();
        let mut types = BTreeMap::new();
        types.insert("Email".to_owned(), State::new("s1"));
        types.insert("Mailbox".to_owned(), State::new("s1"));
        let mut changed = BTreeMap::new();
        changed.insert(Id::new("a1"), types);
        let first = StateChange::new(changed);
        concerns(
            &first,
            &Id::new("a1"),
            &names(&["Email", "Mailbox"]),
            &mut last_state,
        );

        // Only the state string of Mailbox changed.
        let mut types = BTreeMap::new();
        types.insert("Email".to_owned(), State::new("s1"));
        types.insert("Mailbox".to_owned(), State::new("s2"));
        let mut changed = BTreeMap::new();
        changed.insert(Id::new("a1"), types);
        let second = StateChange::new(changed);
        assert_eq!(
            concerns(
                &second,
                &Id::new("a1"),
                &names(&["Email", "Mailbox"]),
                &mut last_state
            ),
            names(&["Mailbox"]),
            "an unchanged type must not be reported alongside a changed one"
        );
    }

    /// Waits for the one refresh that the first connect of a stream gives.
    fn wait_for_first_connect_refresh(refreshes: &AtomicUsize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the first connect gave no refresh"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The full pump, over a real socket: the mock pushes a `StateChange`,
    /// the reader receives it, and the refresh action runs.
    #[test]
    fn a_pushed_state_change_runs_the_refresh_action() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let _push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        wait_for_first_connect_refresh(&refreshes);
        server.push_state_change(&change("a1", "ContactCard"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "the refresh action never ran");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The negative control for the test above, also over a real socket: a
    /// push that names an account that this backend does not serve must not
    /// refresh it. The `types` filter of the mock cannot catch this case: it
    /// filters by type, and the type here is the requested type.
    #[test]
    fn a_push_for_another_account_does_not_run_the_refresh_action() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let _push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        wait_for_first_connect_refresh(&refreshes);
        server.push_state_change(&change("someone-else", "ContactCard"));
        // Then push one that concerns this backend. This proves that the
        // pump was running and reading all the time, not only slow. Without
        // it, the assertion below would also pass on a broken reader.
        server.push_state_change(&change("a1", "ContactCard"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "the second push never arrived");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            2,
            "only the push naming this backend's account may refresh it"
        );
    }

    /// A collection watches the calendars and address books of several
    /// accounts: its own and each shared one. A push that names any watched
    /// account runs the action, and a push for an account outside the list
    /// does not.
    #[test]
    fn a_push_for_any_watched_account_runs_the_refresh_action() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["Calendar"],
            false,
            0,
        );
        let seen = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let sink = Arc::clone(&seen);
        let _push = PushRefresh::start_accounts(
            url,
            Vec::new(),
            vec![Id::new("a1"), Id::new("shared")],
            names(&["Calendar"]),
            move |types: &[String]| sink.lock().unwrap().push(types.to_vec()),
        );

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the first connect gave no refresh"
            );
            thread::sleep(Duration::from_millis(10));
        }
        server.push_state_change(&change("someone-else", "Calendar"));
        server.push_state_change(&change("shared", "Calendar"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().len() < 2 {
            assert!(
                Instant::now() < deadline,
                "a push for the shared account did not refresh"
            );
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(100));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![names(&["Calendar"]), names(&["Calendar"])],
            "one refresh for the first connect, one for the shared account, none for the other"
        );
    }

    /// Each account has its own last state. The same state string in two
    /// accounts is two changes, not one.
    #[test]
    fn each_watched_account_keeps_its_own_last_state() {
        let accounts = [Id::new("a1"), Id::new("shared")];
        let types = names(&["Calendar"]);
        let mut last = BTreeMap::new();
        assert_eq!(
            concerns_any(&change("a1", "Calendar"), &accounts, &types, &mut last),
            names(&["Calendar"])
        );
        assert_eq!(
            concerns_any(&change("shared", "Calendar"), &accounts, &types, &mut last),
            names(&["Calendar"])
        );
        assert!(concerns_any(&change("a1", "Calendar"), &accounts, &types, &mut last).is_empty());
    }

    /// Two accounts in one `StateChange` that name the same type give that
    /// type one time.
    #[test]
    fn a_type_that_two_accounts_name_is_matched_once() {
        let accounts = [Id::new("a1"), Id::new("shared")];
        let types = names(&["Calendar", "AddressBook"]);
        let mut changed = BTreeMap::new();
        for account in ["a1", "shared"] {
            changed.insert(
                Id::new(account),
                BTreeMap::from([("Calendar".to_owned(), State::new("s1"))]),
            );
        }
        let mut last = BTreeMap::new();
        assert_eq!(
            concerns_any(&StateChange::new(changed), &accounts, &types, &mut last),
            names(&["Calendar"])
        );
    }

    /// The pump-level counterpart of the `concerns` unit tests above: if a
    /// server pushes the same state string two times, exactly one refresh
    /// must occur. A state string that is really different must still cause
    /// its own refresh. The `StateChange` of RFC 8620 §7.1 has a state string
    /// per (account, type), which the pump compares with the last one seen.
    #[test]
    fn a_repeated_push_state_does_not_refresh_twice_but_a_new_one_does() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let _push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        wait_for_first_connect_refresh(&refreshes);
        server.push_state_change(&change_with_state("a1", "ContactCard", "s1"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "the first push never refreshed");
            thread::sleep(Duration::from_millis(10));
        }

        // The same state again must not cause a second refresh. Push a new
        // state immediately after it, and wait for THAT refresh. If the
        // repeat counted incorrectly, the count would be 4, not 3, after the
        // new state arrives.
        server.push_state_change(&change_with_state("a1", "ContactCard", "s1"));
        server.push_state_change(&change_with_state("a1", "ContactCard", "s2"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline, "the new state never refreshed");
            thread::sleep(Duration::from_millis(10));
        }

        // Give an incorrectly counted repeat time to arrive too.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            3,
            "the repeated state must not have produced one more refresh"
        );
    }

    /// The server does not send again a `StateChange` that it sent while the
    /// stream was down (Stalwart does not; RFC 8620 §7.3 does not require
    /// it). Thus a new connection after a drop must run the refresh action
    /// once, for each watched type, with no push at all.
    #[test]
    fn a_reconnect_runs_the_refresh_action_for_the_gap() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard", "AddressBook"],
            false,
            0,
        );
        let seen = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
        let sink = Arc::clone(&seen);
        let push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard", "AddressBook"]),
            move |types: &[String]| sink.lock().unwrap().push(types.to_vec()),
        );
        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        let all = names(&["ContactCard", "AddressBook"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while seen.lock().unwrap().is_empty() {
            assert!(
                Instant::now() < deadline,
                "the first connect gave no refresh"
            );
            thread::sleep(Duration::from_millis(10));
        }

        push.drop_connection();

        let deadline = Instant::now() + Duration::from_secs(10);
        while seen.lock().unwrap().len() < 2 {
            assert!(
                Instant::now() < deadline,
                "the stream connected again, but no refresh ran for the gap"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            *seen.lock().unwrap(),
            vec![all.clone(), all],
            "one refresh for the first connect and one for the gap, each for each watched type"
        );
    }

    fn mode(mode: TransportMode) -> UnifiedPushItem {
        UnifiedPushItem::ModeChanged {
            mode,
            push_state: None,
            ws_reconnects: 0,
        }
    }

    #[test]
    fn the_first_websocket_mode_is_a_first_connection_and_a_later_mode_is_a_gap() {
        let mut gaps = UnifiedGaps::new(0);
        gaps.observe(None, 0);
        assert!(gaps.take().is_none(), "no mode report yet");
        gaps.observe(Some(&mode(TransportMode::WebSocket)), 0);
        assert!(matches!(gaps.take(), Some(PushEvent::Connected)));
        assert!(gaps.take().is_none(), "one event for the first connection");
        gaps.observe(Some(&mode(TransportMode::HttpFallback)), 0);
        assert!(matches!(gaps.take(), Some(PushEvent::Reconnected)));
        gaps.observe(None, 1);
        assert!(matches!(gaps.take(), Some(PushEvent::Reconnected)));
    }

    #[test]
    fn a_first_mode_without_websocket_is_not_a_connection() {
        // The EventSource of the fallback reports its own connect.
        let mut gaps = UnifiedGaps::new(0);
        gaps.observe(Some(&mode(TransportMode::HttpFallback)), 0);
        assert!(gaps.take().is_none());
        gaps.observe(Some(&UnifiedPushItem::FallbackConnected), 0);
        assert!(matches!(gaps.take(), Some(PushEvent::Reconnected)));
        assert!(gaps.take().is_none(), "one event for one connect");
        gaps.observe(Some(&mode(TransportMode::WebSocket)), 0);
        assert!(matches!(gaps.take(), Some(PushEvent::Reconnected)));
    }

    #[test]
    fn the_pump_sleeps_until_the_waiting_gap_refresh_is_due() {
        let start = Instant::now();
        let mut gap = GapRefresh::default();
        assert_eq!(gap.time_left(start), IDLE_WAIT);
        gap.reconnected();
        assert!(gap.take_due(start));
        assert_eq!(gap.time_left(start), IDLE_WAIT, "no reconnect waits");

        gap.reconnected();
        let half = GAP_REFRESH_INTERVAL / 2;
        assert_eq!(gap.time_left(start + half), half);
        assert_eq!(gap.time_left(start + 3 * half), Duration::ZERO);
    }

    #[test]
    fn a_flapping_stream_gets_one_gap_refresh_per_interval() {
        let start = Instant::now();
        let mut gap = GapRefresh::default();
        assert!(!gap.take_due(start), "no reconnect, no refresh");

        gap.reconnected();
        assert!(gap.take_due(start), "the first reconnect refreshes at once");
        assert!(!gap.take_due(start), "one reconnect gives one refresh");

        gap.reconnected();
        gap.reconnected();
        let early = start + GAP_REFRESH_INTERVAL / 2;
        assert!(
            !gap.take_due(early),
            "a second refresh waits for the interval"
        );
        let late = start + GAP_REFRESH_INTERVAL;
        assert!(gap.take_due(late), "the waiting refresh is not lost");
        assert!(
            !gap.take_due(late),
            "two reconnects in the wait give one refresh"
        );
    }

    /// The server refuses a `PushRefresh` that starts with a stale
    /// `Authorization` header until [`PushRefresh::set_headers`] installs the
    /// new header. Then the reconnect loop of the pump (which already retries
    /// with backoff) uses it on its next attempt, and the refresh action
    /// starts to run.
    #[test]
    fn set_headers_lets_a_stalled_subscription_reconnect_and_resume_refreshing() {
        let server = jmap_mock::MockServer::builder()
            .bearer_token("fresh-token")
            .start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let push = PushRefresh::start(
            url,
            vec![("Authorization".to_owned(), "Bearer stale-token".to_owned())],
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while server.unauthorized_responses() == 0 {
            assert!(
                Instant::now() < deadline,
                "the stale token was never refused"
            );
            thread::sleep(Duration::from_millis(10));
        }

        push.set_headers(vec![(
            "Authorization".to_owned(),
            "Bearer fresh-token".to_owned(),
        )]);

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        server.push_state_change(&change("a1", "ContactCard"));

        let deadline = Instant::now() + Duration::from_secs(5);
        while refreshes.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the refresh action never ran");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Sets its flag when the drop is done. The drop is slow, as the close of a socket can be.
    struct SlowClose(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for SlowClose {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(300));
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn stop_returns_after_the_subscription_is_closed() {
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let subscription = SlowClose(Arc::clone(&closed));
        let mut push = PushRefresh::spawn_pump(
            CancelFlag::new(),
            SharedHeaders::new(Vec::new()),
            Box::new(|| {}),
            Box::new(|| {}),
            false,
            vec![Id::new("a1")],
            Vec::new(),
            move |_wait| {
                let _owned = &subscription;
                std::thread::sleep(Duration::from_millis(5));
                None
            },
            |_types: &[String]| {},
        );
        push.stop();
        assert!(
            closed.load(Ordering::SeqCst),
            "stop returned before the subscription was closed"
        );
    }

    /// The second of two reconnects must not wait for the longest sleep of the pump.
    #[test]
    fn the_pump_does_not_sleep_past_a_waiting_gap_refresh() {
        let (waits, waited) = mpsc::channel();
        let mut calls = 0;
        let _push = PushRefresh::spawn_pump(
            CancelFlag::new(),
            SharedHeaders::new(Vec::new()),
            Box::new(|| {}),
            Box::new(|| {}),
            false,
            vec![Id::new("a1")],
            Vec::new(),
            move |wait| {
                calls += 1;
                let _ = waits.send(wait);
                std::thread::sleep(Duration::from_millis(5));
                (calls <= 2).then_some(PushEvent::Reconnected)
            },
            |_types: &[String]| {},
        );
        let next = || waited.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!((next(), next()), (IDLE_WAIT, IDLE_WAIT));
        assert!(next() <= GAP_REFRESH_INTERVAL);
    }

    #[test]
    fn stopping_waits_for_the_pump_and_does_not_block_on_a_live_connection() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let mut push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            Vec::new(),
            |_types: &[String]| {},
        );
        server.wait_for_event_source_subscriber(Duration::from_secs(5));

        let started = Instant::now();
        push.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stopping must not wait out a reconnect backoff"
        );
        // Idempotent: the backends call it from `disconnect_sync` and again
        // from `finalize`.
        push.stop();
    }

    /// A loopback listener whose accept queue is full, so Linux drops each
    /// new SYN and a connect to it waits for its timeout. The fillers keep
    /// the queue full.
    fn listener_that_never_accepts() -> (libc::c_int, u16, Vec<std::net::TcpStream>) {
        // SAFETY: plain socket calls on a new descriptor and local structs.
        let (fd, port) = unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            assert!(fd >= 0, "socket failed");
            let mut addr: libc::sockaddr_in = std::mem::zeroed();
            addr.sin_family = libc::AF_INET as libc::sa_family_t;
            addr.sin_addr.s_addr = u32::from(std::net::Ipv4Addr::LOCALHOST).to_be();
            let len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            assert_eq!(
                libc::bind(fd, (&raw const addr).cast(), len),
                0,
                "bind failed"
            );
            assert_eq!(libc::listen(fd, 0), 0, "listen failed");
            let mut bound: libc::sockaddr_in = std::mem::zeroed();
            let mut bound_len = len;
            assert_eq!(
                libc::getsockname(fd, (&raw mut bound).cast(), &mut bound_len),
                0
            );
            (fd, u16::from_be(bound.sin_port))
        };
        let target = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut fillers = Vec::new();
        for _ in 0..16 {
            match std::net::TcpStream::connect_timeout(&target, Duration::from_millis(300)) {
                Ok(stream) => fillers.push(stream),
                Err(_) => return (fd, port, fillers),
            }
        }
        panic!("the accept queue never filled, so a connect cannot hang here");
    }

    /// Going offline stops the push while its reader can be in a connect to
    /// an unreachable server. EDS runs `disconnect_sync` on the serial
    /// operation queue of the backend, so `stop` must not wait out the
    /// connect timeout.
    #[test]
    fn stopping_does_not_wait_for_a_connect_that_hangs() {
        let (fd, port, _fillers) = listener_that_never_accepts();
        let url = format!("http://127.0.0.1:{port}/eventsource");
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let mut push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            Vec::new(),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );
        // The reader dials at once; give it time to enter the connect.
        thread::sleep(Duration::from_millis(300));

        let started = Instant::now();
        push.stop();
        let waited = started.elapsed();
        // SAFETY: `fd` is the listener that this test opened.
        unsafe { libc::close(fd) };
        assert!(
            waited < Duration::from_secs(3),
            "stop waited {waited:?} for a connect that hangs"
        );
        assert_eq!(refreshes.load(Ordering::SeqCst), 0);
    }

    /// `stop` called from inside the action. This occurs when a `refresh`
    /// drops the last reference to the backend: it runs finalize on the pump
    /// thread, and finalize clears the slot that holds this `PushRefresh`.
    /// A join there would deadlock. The test would then hang, not fail,
    /// which is the honest way to catch it.
    #[test]
    fn stopping_from_inside_the_action_detaches_instead_of_joining_itself() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let slot: Arc<std::sync::Mutex<Option<PushRefresh>>> =
            Arc::new(std::sync::Mutex::new(None));
        let inner = Arc::clone(&slot);
        let stopped = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&stopped);
        let push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            Vec::new(),
            move |_types: &[String]| {
                // Stand-in for finalize: drop the `PushRefresh` from the
                // pump thread itself.
                drop(inner.lock().expect("slot lock").take());
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );
        *slot.lock().expect("slot lock") = Some(push);

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        server.push_state_change(&change("a1", "ContactCard"));

        let deadline = Instant::now() + Duration::from_secs(10);
        while stopped.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the self-drop never completed, so it deadlocked on itself"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// `stop` must actually cancel the pump, not only return quickly: a push
    /// that arrives after `stop` returns must never get to the refresh action.
    #[test]
    fn stopping_prevents_a_later_push_from_running_the_refresh_action() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let mut push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );
        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        wait_for_first_connect_refresh(&refreshes);

        push.stop();
        server.push_state_change(&change("a1", "ContactCard"));

        thread::sleep(Duration::from_millis(500));
        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            1,
            "a push arriving after stop() returned must not run the refresh action"
        );
    }

    /// `Drop` must actually stop the pump, not only return: a push that
    /// arrives after a `PushRefresh` is dropped must never get to the refresh
    /// action.

    #[test]
    fn dropping_a_pushrefresh_stops_the_pump_so_a_later_push_does_not_refresh() {
        let server = jmap_mock::MockServer::builder().start();
        let url = expand_url(
            &format!("{}/eventsource", server.origin()),
            &["ContactCard"],
            false,
            0,
        );
        let refreshes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&refreshes);
        let push = PushRefresh::start(
            url,
            Vec::new(),
            Id::new("a1"),
            names(&["ContactCard"]),
            move |_types: &[String]| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        );
        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        wait_for_first_connect_refresh(&refreshes);

        drop(push);
        server.push_state_change(&change("a1", "ContactCard"));

        thread::sleep(Duration::from_millis(500));
        assert_eq!(
            refreshes.load(Ordering::SeqCst),
            1,
            "a push arriving after the PushRefresh is dropped must not run the refresh action"
        );
    }
}
