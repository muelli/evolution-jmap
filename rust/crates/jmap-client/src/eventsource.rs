// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! JMAP Push: a long-lived `EventSource` (SSE) reader (RFC 8620 Section 7.1 and 7.3).
//!
//! Push connections stream responses indefinitely rather than using single request/response cycles.
//! This module reads directly from sockets on a dedicated thread per subscription.
//! It supports plain `http://` and TLS-encrypted `https://` connections.
//!
//! [`expand_url`] resolves `eventSourceUrl` templates (RFC 8620 Section 7.3).
//! [`EventSourceSubscription::start`] connects and processes SSE frames.
//! Parsed `event: state` payloads are forwarded as [`StateChange`] events.
//! A `ping` event tells how long a live stream can be silent. After that time, the reader connects again.
//! Reconnections use exponential backoff until cancelled.
//! Dropping a subscription cancels the loop and shuts down the active socket.

use std::cell::Cell;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(feature = "rustls")]
use rustls::pki_types::ServerName;
#[cfg(feature = "rustls")]
use rustls::{ClientConnection, StreamOwned};

use jmap_proto::push::StateChange;

use crate::host_lookup::{self, LookupError};
use crate::tls::RootCertificates;
use crate::transport::CancelFlag;

const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// The longest line the reader accepts, line terminator included.
const MAX_LINE_BYTES: usize = 1 << 20;

/// The default time limit for the TCP and TLS connect.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The default time limit for the request and the response head.
pub const DEFAULT_READ_HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// The default time limit between two reads of the event stream. The `ping` events of the server can shorten it.
pub const DEFAULT_STREAM_READ_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeouts configured for an [`EventSourceSubscription`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventSourceTimeouts {
    /// Maximum duration allowed for the initial TCP connection.
    pub connect: Duration,
    /// Maximum duration allowed for reading the initial HTTP response head.
    pub read_head: Duration,
    /// Maximum duration allowed between SSE events while streaming.
    /// After a `ping` event, the limit is two times its interval if that is shorter.
    pub stream_read: Duration,
}

impl Default for EventSourceTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            read_head: DEFAULT_READ_HEAD_TIMEOUT,
            stream_read: DEFAULT_STREAM_READ_TIMEOUT,
        }
    }
}

/// Special `types` value requesting all event types (RFC 8620 Section 7.3).
pub const ALL_TYPES: &str = "*";

/// Subscription request headers shared with the reconnect loop.
///
/// Updating headers via [`set`](Self::set) applies them to future reconnect attempts.
/// This avoids tearing down and restarting the subscription.
#[derive(Clone)]
pub struct SharedHeaders(Arc<Mutex<Vec<(String, String)>>>);

impl SharedHeaders {
    /// Start out sending `headers` on every connection attempt.
    pub fn new(headers: Vec<(String, String)>) -> Self {
        Self(Arc::new(Mutex::new(headers)))
    }

    /// Replace headers for future connection attempts.
    ///
    /// Takes effect on the next reconnect attempt. Active connections remain unchanged.
    pub fn set(&self, headers: Vec<(String, String)>) {
        *self.0.lock().expect("shared headers lock poisoned") = headers;
    }

    pub(crate) fn snapshot(&self) -> Vec<(String, String)> {
        self.0.lock().expect("shared headers lock poisoned").clone()
    }
}

impl std::fmt::Debug for SharedHeaders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.0.lock().expect("shared headers lock poisoned").len();
        f.debug_struct("SharedHeaders")
            .field("header_count", &count)
            .finish()
    }
}

/// An item received over an [`EventSourceSubscription`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum EventSourceItem {
    /// A parsed state change event pushed by the server.
    State(StateChange),
    /// The connection dropped and was re-established.
    Reconnected {
        /// The last event ID seen before reconnection, if any.
        last_event_id: Option<String>,
        /// The total number of successful reconnections so far.
        reconnect_count: u64,
    },
    /// The first connection attempt gave a stream. The server sends no event
    /// for a change from before this item.
    Connected,
    /// The server refused the connection with HTTP 401. The next item of this
    /// kind comes only after new headers or a connection that worked.
    Unauthorized,
    /// The closure of [`EventSourceSubscription::canceller`] cancelled the subscription.
    Cancelled,
}

/// The server answered a subscription request with HTTP 401.
#[derive(Debug)]
struct Unauthorized(String);

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "eventsource request failed: {}", self.0)
    }
}

impl std::error::Error for Unauthorized {}

/// A live subscription to one account's `eventSourceUrl`, kept alive on its
/// own thread; see the module doc.
pub struct EventSourceSubscription {
    receiver: Receiver<EventSourceItem>,
    sender: Sender<EventSourceItem>,
    cancel: CancelFlag,
    socket: Arc<Mutex<Option<TcpStream>>>,
    drop_pending: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    headers: SharedHeaders,
    last_event_id: Arc<Mutex<Option<String>>>,
    reconnect_count: Arc<AtomicU64>,
}

impl std::fmt::Debug for EventSourceSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSourceSubscription")
            .field("reconnect_count", &self.reconnect_count())
            .field("last_event_id", &self.last_event_id())
            .finish_non_exhaustive()
    }
}

impl EventSourceSubscription {
    /// Start listening on `url` with explicit timeout configuration.
    pub fn start_with_timeouts(
        url: String,
        headers: SharedHeaders,
        cancel: CancelFlag,
        timeouts: EventSourceTimeouts,
    ) -> Self {
        Self::start_with_roots(url, headers, cancel, timeouts, RootCertificates::default())
    }

    /// Like [`start_with_timeouts`](Self::start_with_timeouts), and trust
    /// the certificate authorities in `roots`.
    pub fn start_with_roots(
        url: String,
        headers: SharedHeaders,
        cancel: CancelFlag,
        timeouts: EventSourceTimeouts,
        roots: RootCertificates,
    ) -> Self {
        Self::start_inner(url, headers, cancel, timeouts, roots, None)
    }

    #[cfg(feature = "websocket")]
    pub(crate) fn start_with_roots_and_wake(
        url: String,
        headers: SharedHeaders,
        cancel: CancelFlag,
        timeouts: EventSourceTimeouts,
        roots: RootCertificates,
        on_item: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::start_inner(url, headers, cancel, timeouts, roots, Some(on_item))
    }

    fn start_inner(
        url: String,
        headers: SharedHeaders,
        cancel: CancelFlag,
        timeouts: EventSourceTimeouts,
        roots: RootCertificates,
        on_item: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let thread_sender = sender.clone();
        let socket = Arc::new(Mutex::new(None));
        let drop_pending = Arc::new(AtomicBool::new(false));
        let last_event_id = Arc::new(Mutex::new(None));
        let reconnect_count = Arc::new(AtomicU64::new(0));
        let handle = {
            let cancel = cancel.clone();
            let headers = headers.clone();
            let ctx = ConnectionContext {
                socket: Arc::clone(&socket),
                drop_pending: Arc::clone(&drop_pending),
                last_id_slot: Arc::clone(&last_event_id),
                reconnect_count: Arc::clone(&reconnect_count),
                stream_start: Cell::new(None),
                roots,
                on_item,
            };
            thread::spawn(move || {
                run(
                    url,
                    headers,
                    cancel,
                    thread_sender,
                    ctx,
                    timeouts,
                    MAX_BACKOFF,
                )
            })
        };
        Self {
            receiver,
            sender,
            cancel,
            socket,
            drop_pending,
            handle: Some(handle),
            headers,
            last_event_id,
            reconnect_count,
        }
    }

    /// Start listening on `url`.
    ///
    /// `url` is an expanded `eventSourceUrl` (see [`expand_url`]).
    /// Ports default from the URL scheme if not specified.
    /// Headers are re-read on every reconnect attempt (see [`set_headers`](Self::set_headers)).
    pub fn start(url: String, headers: SharedHeaders, cancel: CancelFlag) -> Self {
        Self::start_with_timeouts(url, headers, cancel, EventSourceTimeouts::default())
    }

    /// Block until a [`StateChange`] arrives or `timeout` elapses.
    ///
    /// If a reconnection occurs while waiting, this method continues waiting
    /// for a [`StateChange`] until `timeout` expires. To observe reconnection
    /// notifications directly, use [`recv_item_timeout`](Self::recv_item_timeout)
    /// or inspect [`reconnect_count`](Self::reconnect_count).
    pub fn recv_timeout(&self, timeout: Duration) -> Option<StateChange> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline - now;
            match self.receiver.recv_timeout(remaining).ok()? {
                EventSourceItem::State(change) => return Some(change),
                EventSourceItem::Cancelled => return None,
                EventSourceItem::Reconnected { .. }
                | EventSourceItem::Connected
                | EventSourceItem::Unauthorized => continue,
            }
        }
    }

    /// Block until an [`EventSourceItem`] arrives or `timeout` elapses.
    pub fn recv_item_timeout(&self, timeout: Duration) -> Option<EventSourceItem> {
        self.receiver.recv_timeout(timeout).ok()
    }

    #[cfg(feature = "websocket")]
    pub(crate) fn try_recv_item(&self) -> Option<EventSourceItem> {
        self.receiver.try_recv().ok()
    }

    /// Return a clone of the subscription cancellation flag.
    ///
    /// A cancel of the flag wakes the reader thread, but not a receiver
    /// blocked in [`recv_timeout`](Self::recv_timeout) or
    /// [`recv_item_timeout`](Self::recv_item_timeout). Use
    /// [`canceller`](Self::canceller) for that.
    pub fn cancel_flag(&self) -> CancelFlag {
        self.cancel.clone()
    }

    /// Return a closure that cancels the subscription, shuts down any active
    /// socket, and wakes its receiver, which then gets [`EventSourceItem::Cancelled`].
    /// [`stop`](Self::stop) or a drop ends the reader thread.
    pub fn canceller(&self) -> impl Fn() + Send + Sync + 'static {
        let cancel = self.cancel.clone();
        let socket = Arc::clone(&self.socket);
        let drop_pending = Arc::clone(&self.drop_pending);
        let sender = self.sender.clone();
        move || {
            cancel.cancel();
            drop_pending.store(false, Ordering::SeqCst);
            if let Some(stream) = socket.lock().expect("socket lock poisoned").as_ref() {
                let _ = stream.shutdown(Shutdown::Both);
            }
            let _ = sender.send(EventSourceItem::Cancelled);
        }
    }

    /// Return the last event ID received from the server, if any.
    pub fn last_event_id(&self) -> Option<String> {
        self.last_event_id
            .lock()
            .expect("last event id lock poisoned")
            .clone()
    }

    /// Return the total number of successful reconnections so far.
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count.load(Ordering::SeqCst)
    }

    /// Drop the active TCP connection from the client side by shutting down
    /// the socket, without cancelling the subscription.
    pub fn drop_connection(&self) {
        let sock = self.socket.lock().expect("socket lock poisoned");
        if let Some(stream) = sock.as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        } else {
            self.drop_pending.store(true, Ordering::SeqCst);
        }
    }

    /// Return a closure that shuts down the active TCP socket without
    /// cancelling the subscription.
    pub fn connection_dropper(&self) -> impl Fn() + Send + Sync + 'static {
        let socket = Arc::clone(&self.socket);
        let drop_pending = Arc::clone(&self.drop_pending);
        move || {
            let sock = socket.lock().expect("socket lock poisoned");
            if let Some(stream) = sock.as_ref() {
                let _ = stream.shutdown(Shutdown::Both);
            } else {
                drop_pending.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Replace headers sent on future reconnect attempts.
    ///
    /// Callers can update authentication tokens after credential refreshes.
    /// The next reconnect attempt uses the new headers.
    pub fn set_headers(&self, headers: Vec<(String, String)>) {
        self.headers.set(headers);
    }

    /// Stop listening and join the background thread.
    ///
    /// Cancels subscription, shuts down the active socket, and waits for thread exit.
    /// Idempotent. Also called automatically on [`Drop`].
    pub fn stop(&mut self) {
        self.cancel.cancel();
        self.drop_pending.store(false, Ordering::SeqCst);
        if let Some(stream) = self.socket.lock().expect("socket lock poisoned").take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for EventSourceSubscription {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Internal handles bundled together across reconnect attempts.
struct ConnectionContext {
    socket: Arc<Mutex<Option<TcpStream>>>,
    drop_pending: Arc<AtomicBool>,
    last_id_slot: Arc<Mutex<Option<String>>>,
    reconnect_count: Arc<AtomicU64>,
    /// The time of the response head of the current attempt.
    stream_start: Cell<Option<Instant>>,
    #[cfg_attr(not(feature = "rustls"), allow(dead_code))]
    roots: RootCertificates,
    on_item: Option<Arc<dyn Fn() + Send + Sync>>,
}

fn send_item(
    sender: &Sender<EventSourceItem>,
    on_item: Option<&(dyn Fn() + Send + Sync)>,
    item: EventSourceItem,
) -> bool {
    let ok = sender.send(item).is_ok();
    if ok && let Some(wake) = on_item {
        wake();
    }
    ok
}

/// Reconnect loop: keep opening `url` until `cancel` fires. Reads `headers`
/// fresh on every attempt, so a [`SharedHeaders::set`] reaches the very next
/// one.
fn run(
    url: String,
    headers: SharedHeaders,
    cancel: CancelFlag,
    sender: Sender<EventSourceItem>,
    ctx: ConnectionContext,
    timeouts: EventSourceTimeouts,
    max_backoff: Duration,
) {
    let mut backoff = INITIAL_BACKOFF;
    let mut connection_attempts: u64 = 0;
    // The headers of the last reported 401, and the reconnect count at that time.
    let mut refused = None;
    while !cancel.is_cancelled() {
        let is_reconnect = connection_attempts > 0;
        let sent = headers.snapshot();
        ctx.stream_start.set(None);
        let result =
            connect_and_stream(&url, &sent, &cancel, &sender, &ctx, is_reconnect, timeouts);
        // Only a stream that lived for the longest backoff resets it. A dead stream ends with an error.
        let lived = ctx.stream_start.get().map(|start| start.elapsed());
        if lived.is_some_and(|lived| lived >= max_backoff) {
            backoff = INITIAL_BACKOFF;
        }
        match result {
            Ok(()) => {
                tracing::debug!(url = %crate::url::redact_url(&url), ?lived, "eventsource stream ended")
            }
            Err(error) => {
                tracing::debug!(%error, url = %crate::url::redact_url(&url), "eventsource connection ended");
                if error.get_ref().is_some_and(|e| e.is::<Unauthorized>()) {
                    let refusal = Some((sent, ctx.reconnect_count.load(Ordering::SeqCst)));
                    if refused != refusal {
                        refused = refusal;
                        send_item(
                            &sender,
                            ctx.on_item.as_deref(),
                            EventSourceItem::Unauthorized,
                        );
                    }
                }
            }
        }
        connection_attempts += 1;
        *ctx.socket.lock().expect("socket lock poisoned") = None;
        if cancel.is_cancelled() {
            break;
        }
        sleep_cancellable(crate::apply_jitter(backoff), &cancel);
        backoff = crate::next_backoff(backoff, max_backoff);
    }
}

/// Sleep up to `duration`, waking immediately when `cancel` fires.
fn sleep_cancellable(duration: Duration, cancel: &CancelFlag) {
    let _ = cancel.wait_timeout(duration);
}

/// Dial the first reachable address in `addrs` within a single shared `deadline`.
///
/// Returns `Ok(None)` if `cancel` fired before a connection succeeded.
fn connect_addrs_within<S>(
    addrs: &[SocketAddr],
    deadline: Instant,
    cancel: &CancelFlag,
    mut dial: impl FnMut(&SocketAddr, Duration) -> io::Result<S>,
) -> io::Result<Option<S>> {
    let mut last_error = None;
    for addr in addrs {
        if cancel.is_cancelled() {
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(last_error.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "eventsource connect timed out")
            }));
        }
        match dial(addr, remaining) {
            Ok(stream) => return Ok(Some(stream)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("no addresses resolved for eventsource")))
}

/// One connection attempt: connect, send the request, read the response
/// head, then stream events off a chunked body until it ends or fails.
fn connect_and_stream(
    url: &str,
    headers: &[(String, String)],
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
    ctx: &ConnectionContext,
    is_reconnect: bool,
    timeouts: EventSourceTimeouts,
) -> io::Result<()> {
    let parts = parse_url(url).ok_or_else(|| {
        io::Error::other(format!(
            "eventsource url is not a usable http(s) URL: {:?}",
            crate::url::redact_url(url)
        ))
    })?;
    // Refuse before the dial, as a bad URL is refused: a header that adds
    // request lines must not reach the socket, and a loopback endpoint makes
    // those lines a request to a service on this machine.
    if let Some((name, _)) = headers
        .iter()
        .find(|(name, value)| !safe_header_name(name) || !safe_header_value(value))
    {
        return Err(io::Error::other(format!(
            "eventsource header {name:?} holds a character that is not allowed in a header"
        )));
    }
    let deadline = Instant::now()
        .checked_add(timeouts.connect)
        .unwrap_or_else(|| Instant::now() + DEFAULT_CONNECT_TIMEOUT);
    let addrs = match host_lookup::resolve(&parts.dial, deadline, &|| cancel.is_cancelled()) {
        Ok(addrs) => addrs,
        Err(LookupError::Cancelled) => return Ok(()),
        Err(LookupError::Failed(message)) => return Err(io::Error::other(message)),
    };
    let Some(stream) = connect_addrs_within(&addrs, deadline, cancel, TcpStream::connect_timeout)?
    else {
        return Ok(());
    };

    stream.set_read_timeout(Some(timeouts.read_head))?;
    stream.set_write_timeout(Some(timeouts.connect))?;
    let head_socket = stream.try_clone()?;

    // Store a socket handle before starting the TLS handshake.
    // Calling `shutdown()` on this clone aborts pending I/O operations.
    {
        let mut sock = ctx.socket.lock().expect("socket lock poisoned");
        if ctx.drop_pending.swap(false, Ordering::SeqCst) {
            let _ = stream.shutdown(Shutdown::Both);
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "connection dropped by client",
            ));
        }
        *sock = Some(stream.try_clone()?);
    }
    if cancel.is_cancelled() {
        return Ok(());
    }

    let conn = if parts.tls {
        #[cfg(feature = "rustls")]
        {
            let server_name = ServerName::try_from(parts.host.clone()).map_err(|error| {
                io::Error::other(format!(
                    "not a valid TLS server name: {:?}: {error}",
                    parts.host
                ))
            })?;
            let client = ClientConnection::new(ctx.roots.client_config(), server_name)
                .map_err(|error| io::Error::other(format!("tls setup failed: {error}")))?;
            Conn::Tls(Box::new(StreamOwned::new(client, stream)))
        }
        #[cfg(not(feature = "rustls"))]
        {
            return Err(io::Error::other(
                "an https event source needs the rustls feature",
            ));
        }
    } else {
        Conn::Plain(stream)
    };

    let mut request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\n",
        parts.path_and_query, parts.authority
    );
    let mut sent_last_event_id = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("last-event-id") {
            sent_last_event_id = true;
        }
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    let last_event_id = ctx
        .last_id_slot
        .lock()
        .expect("last id lock poisoned")
        .clone();
    if !sent_last_event_id && let Some(ref id) = last_event_id {
        request.push_str("Last-Event-ID: ");
        request.push_str(id);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let mut conn = HeadDeadline {
        inner: conn,
        socket: head_socket,
        deadline: Some(Instant::now() + timeouts.read_head),
        write_timeout: timeouts.connect,
    };
    conn.write_all(request.as_bytes())?;

    let mut reader = BufReader::new(conn);
    read_response_head(&mut reader)?;
    reader.get_mut().deadline = None;
    let socket = &reader.get_ref().socket;
    socket.set_write_timeout(Some(timeouts.connect))?;
    socket.set_read_timeout(Some(timeouts.stream_read))?;

    ctx.stream_start.set(Some(Instant::now()));
    if is_reconnect {
        let count = ctx.reconnect_count.fetch_add(1, Ordering::SeqCst) + 1;
        let last_id = ctx
            .last_id_slot
            .lock()
            .expect("last id lock poisoned")
            .clone();
        send_item(
            sender,
            ctx.on_item.as_deref(),
            EventSourceItem::Reconnected {
                last_event_id: last_id,
                reconnect_count: count,
            },
        );
    } else {
        send_item(sender, ctx.on_item.as_deref(), EventSourceItem::Connected);
    }

    // The timeout belongs to the socket, so it applies to each clone.
    let ping_socket = socket.try_clone()?;
    let on_ping = |interval: Duration| {
        let silence = interval.saturating_mul(2).min(timeouts.stream_read);
        ping_socket.set_read_timeout(Some(silence))
    };
    let mut body = BufReader::new(ChunkedBody::new(reader));
    read_events(
        &mut body,
        cancel,
        sender,
        &ctx.last_id_slot,
        ctx.on_item.as_deref(),
        on_ping,
    )
}

/// Connection abstraction for plain TCP and TLS streams.
///
/// Dispatches `Read` and `Write` calls to the underlying stream type.
enum Conn {
    Plain(TcpStream),
    #[cfg(feature = "rustls")]
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

impl Read for Conn {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(stream) => stream.read(buf),
            #[cfg(feature = "rustls")]
            Conn::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Conn {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(stream) => stream.write(buf),
            #[cfg(feature = "rustls")]
            Conn::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(stream) => stream.flush(),
            #[cfg(feature = "rustls")]
            Conn::Tls(stream) => stream.flush(),
        }
    }
}

/// Holds the request write and the response head to one deadline, against a server that drips header lines.
struct HeadDeadline<S> {
    inner: S,
    socket: TcpStream,
    deadline: Option<Instant>,
    write_timeout: Duration,
}

impl<S> HeadDeadline<S> {
    fn time_left(&self) -> io::Result<Option<Duration>> {
        let Some(deadline) = self.deadline else {
            return Ok(None);
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "eventsource response head did not arrive in time",
            ));
        }
        Ok(Some(left))
    }
}

impl<S: Read> Read for HeadDeadline<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            self.socket.set_read_timeout(Some(left))?;
        }
        self.inner.read(buf)
    }
}

impl<S: Write> Write for HeadDeadline<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(left) = self.time_left()? {
            // The TLS handshake reads inside this write.
            self.socket.set_read_timeout(Some(left))?;
            self.socket
                .set_write_timeout(Some(left.min(self.write_timeout)))?;
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Parsed URL components for opening an event source connection.
///
/// Includes scheme, dial target, authority, host name, and request path.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct UrlParts {
    pub tls: bool,
    pub authority: String,
    pub dial: String,
    pub host: String,
    pub path_and_query: String,
}

/// Whether `value` can go into a request header without adding a line.
///
/// RFC 9110 Section 5.5 allows a visible character, a space or a horizontal
/// tab. A control character could end the header and add request lines that
/// carry the credentials, as a control character in the URL could.
#[doc(hidden)]
pub fn safe_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (0x20..0x7f).contains(&byte) || byte >= 0x80)
}

/// Whether `name` is a header name, that is a token of RFC 9110 Section 5.6.2.
#[doc(hidden)]
pub fn safe_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// Split an `http(s)://host[:port]/path?query` URL into its parts.
///
/// Returns `None` for another scheme, for a control character or a space anywhere in the URL, and for an authority that is not a plain host and port.
/// A refused character in the request line could add request lines that carry the credentials.
/// A refused character in the authority could make the dialed host differ from the host that `url::is_loopback` reads.
#[doc(hidden)]
pub fn parse_url(url: &str) -> Option<UrlParts> {
    if url.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return None;
    }
    let (tls, rest) = crate::url::split_http_scheme(url)?;
    let slash = rest.find('/').unwrap_or(rest.len());
    let authority = rest[..slash].to_owned();
    let path_and_query = if slash < rest.len() {
        rest[slash..].to_owned()
    } else {
        "/".to_owned()
    };
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (literal, after) = bracketed.split_once(']')?;
            literal.parse::<std::net::Ipv6Addr>().ok()?;
            let port = match after {
                "" => None,
                _ => Some(after.strip_prefix(':')?),
            };
            (literal, port)
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority.as_str(), None),
        },
    };
    let host_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_');
    if host.is_empty() || !(authority.starts_with('[') || host.chars().all(host_char)) {
        return None;
    }
    let port = match port {
        Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
            digits.parse::<u16>().ok()?
        }
        Some(_) => return None,
        // Use the default port of the scheme (RFC 3986). The Host header keeps the authority of the URL.
        None => {
            if tls {
                443
            } else {
                80
            }
        }
    };
    let dial = if authority.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    Some(UrlParts {
        tls,
        authority: authority.clone(),
        dial,
        host: host.to_owned(),
        path_and_query,
    })
}

/// Expand a session object's `eventSourceUrl` (RFC 8620 Section 7.3).
///
/// RFC 8620 Section 7.3 specifies a URI template containing `types`, `closeafter`, and `ping` (RFC 6570).
/// An empty `types` slice requests all event types (`*`).
/// `close_after_state` toggles between `state` and `no`.
/// `ping_seconds` sets the ping interval in seconds (zero disables pings).
///
/// If the template contains none of the three variables, parameters are appended as query arguments.
/// Variable values are percent-encoded except for `,` and `*` (RFC 3986 Section 3.4).
pub fn expand_url(
    template: &str,
    types: &[&str],
    close_after_state: bool,
    ping_seconds: u32,
) -> String {
    // Non-alphanumeric characters allowed unencoded in query values.
    const KEEP: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~')
        .remove(b',')
        .remove(b'*');

    let types = if types.is_empty() {
        ALL_TYPES.to_owned()
    } else {
        types.join(",")
    };
    let types = percent_encoding::utf8_percent_encode(&types, KEEP).to_string();
    let closeafter = if close_after_state { "state" } else { "no" };
    let ping = ping_seconds.to_string();

    let mut expanded = template.to_owned();
    let mut substituted = false;
    for (variable, value) in [
        ("{types}", types.as_str()),
        ("{closeafter}", closeafter),
        ("{ping}", ping.as_str()),
    ] {
        if expanded.contains(variable) {
            expanded = expanded.replace(variable, value);
            substituted = true;
        }
    }
    if !substituted {
        let separator = if expanded.contains('?') { '&' } else { '?' };
        expanded.push(separator);
        expanded.push_str(&format!(
            "types={types}&closeafter={closeafter}&ping={ping}"
        ));
    }
    expanded
}

/// Append one line of at most [`MAX_LINE_BYTES`] bytes to `line`.
///
/// A longer line fails with `InvalidData`, so a server cannot exhaust memory with one endless line.
fn read_bounded_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<usize> {
    let mut bytes = Vec::new();
    let n = reader
        .by_ref()
        .take(MAX_LINE_BYTES as u64)
        .read_until(b'\n', &mut bytes)?;
    if n == MAX_LINE_BYTES && bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("eventsource line longer than {MAX_LINE_BYTES} bytes"),
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    line.push_str(text);
    Ok(n)
}

/// Read the status line and headers.
///
/// Verifies HTTP 200 and chunked transfer encoding.
fn read_response_head(reader: &mut impl BufRead) -> io::Result<()> {
    let mut status_line = String::new();
    read_bounded_line(reader, &mut status_line)?;
    if status_line.split_whitespace().nth(1) == Some("401") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            Unauthorized(status_line.trim_end().to_owned()),
        ));
    }
    if !status_line.contains(" 200 ") {
        return Err(io::Error::other(format!(
            "eventsource request failed: {}",
            status_line.trim_end()
        )));
    }
    let mut chunked = false;
    loop {
        let mut line = String::new();
        let n = read_bounded_line(reader, &mut line)?;
        if n == 0 || line.trim_end_matches(['\r', '\n']).is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    if chunked {
        Ok(())
    } else {
        Err(io::Error::other(
            "eventsource response is not chunked transfer-encoding",
        ))
    }
}

/// The interval in the data of a `ping` event. Zero is no interval.
fn ping_interval(data: &str) -> Option<Duration> {
    let data: serde_json::Value = serde_json::from_str(data).ok()?;
    let seconds = data.get("interval")?.as_u64()?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

/// [`read_events`] for a reader with no timeout.
fn stream_events(
    reader: &mut impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
    last_id_slot: &Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    read_events(reader, cancel, sender, last_id_slot, None, |_| Ok(()))
}

/// Stream SSE frames from the response body (RFC 8620 Section 7.3).
///
/// Forwards parsed `StateChange` records to `sender`, and the interval of each `ping` to `on_ping`.
/// Returns `Ok(())` when reading stops due to end-of-stream or cancellation.
fn read_events(
    reader: &mut impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
    last_id_slot: &Arc<Mutex<Option<String>>>,
    on_item: Option<&(dyn Fn() + Send + Sync)>,
    on_ping: impl Fn(Duration) -> io::Result<()>,
) -> io::Result<()> {
    let mut event = String::new();
    let mut data = String::new();
    let mut frame_id: Option<Option<String>> = None;
    let mut line = String::new();
    loop {
        if cancel.is_cancelled() {
            return Ok(());
        }
        line.clear();
        if read_bounded_line(reader, &mut line)? == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if let Some(maybe_id) = frame_id.take() {
                *last_id_slot.lock().expect("last id lock poisoned") = maybe_id;
            }
            if !event.is_empty() || !data.is_empty() {
                tracing::trace!(event = %event, data = %data, "eventsource frame");
            }
            if event == "state"
                && let Ok(change) = serde_json::from_str::<StateChange>(&data)
                && !send_item(sender, on_item, EventSourceItem::State(change))
            {
                return Ok(());
            }
            if event == "ping"
                && let Some(interval) = ping_interval(&data)
            {
                on_ping(interval)?;
            }
            event.clear();
            data.clear();
            continue;
        }
        if let Some(value) = trimmed.strip_prefix("event:") {
            event = value.trim().to_owned();
        } else if let Some(value) = trimmed.strip_prefix("data:") {
            // The data lines of one frame join with LF (HTML Living Standard, 9.2.6).
            let value = value.strip_prefix(' ').unwrap_or(value);
            if data.len() + value.len() + 1 > MAX_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("eventsource frame data longer than {MAX_LINE_BYTES} bytes"),
                ));
            }
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value);
        } else if let Some(value) = trimmed.strip_prefix("id:") {
            let val = value.trim();
            if val.is_empty() {
                frame_id = Some(None);
            } else if safe_header_value(val) {
                frame_id = Some(Some(val.to_owned()));
            } else {
                // The id goes back in `Last-Event-ID`. A line ends at LF, so
                // a value can still hold a CR. Drop such an id and continue.
                tracing::debug!("eventsource: an event id with a control character is dropped");
            }
        } else if trimmed == "id" {
            frame_id = Some(None);
        }
    }
}

/// Decode an HTTP/1.1 chunked-transfer body on the fly (RFC 9112 Section 7.1).
///
/// Does not assume that individual SSE frames align with chunk boundaries.
struct ChunkedBody<R> {
    inner: R,
    remaining_in_chunk: usize,
    finished: bool,
}

impl<R: BufRead> ChunkedBody<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            remaining_in_chunk: 0,
            finished: false,
        }
    }
}

impl<R: BufRead> Read for ChunkedBody<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining_in_chunk == 0 {
            let mut size_line = String::new();
            if read_bounded_line(&mut self.inner, &mut size_line)? == 0 {
                self.finished = true;
                return Ok(0);
            }
            let size_str = size_line.trim_end_matches(['\r', '\n']);
            // A chunk-extension (`;name=value`) can follow the size; RFC
            // 9112 §7.1.1 says a recipient MAY ignore it, so this does.
            let size_str = size_str.split(';').next().unwrap_or(size_str).trim();
            let size = usize::from_str_radix(size_str, 16)
                .map_err(|_| io::Error::other(format!("malformed chunk size: {size_str:?}")))?;
            if size == 0 {
                // The terminal chunk: consume the trailer section up to its
                // blank line, then this body is over.
                loop {
                    let mut trailer = String::new();
                    let n = read_bounded_line(&mut self.inner, &mut trailer)?;
                    if n == 0 || trailer.trim_end_matches(['\r', '\n']).is_empty() {
                        break;
                    }
                }
                self.finished = true;
                return Ok(0);
            }
            self.remaining_in_chunk = size;
        }
        let want = buf.len().min(self.remaining_in_chunk);
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 {
            // Connection closed mid-chunk.
            // Surface as EOF so the reconnect loop can retry.
            self.finished = true;
            return Ok(0);
        }
        self.remaining_in_chunk -= n;
        if self.remaining_in_chunk == 0 {
            let mut crlf = [0u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

/// Parse an HTTP response head for an EventSource endpoint.
///
/// Verifies HTTP 200 status and chunked transfer encoding.
#[doc(hidden)]
pub fn parse_response_head(mut reader: impl BufRead) -> io::Result<()> {
    read_response_head(&mut reader)
}

/// Parse a stream of EventSource frames.
///
/// Sends parsed state changes to `sender`.
#[doc(hidden)]
pub fn parse_stream(
    mut reader: impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
) -> io::Result<()> {
    let last_id_slot = Arc::new(Mutex::new(None));
    stream_events(&mut reader, cancel, sender, &last_id_slot)
}

/// Parse a stream of EventSource frames with a tracking slot for the latest event ID.
#[doc(hidden)]
pub fn parse_stream_with_last_id(
    mut reader: impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
    last_id_slot: &Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    stream_events(&mut reader, cancel, sender, last_id_slot)
}

/// Parse a chunked-transfer stream of EventSource frames.
///
/// Decodes chunked encoding and sends parsed state changes to `sender`.
#[doc(hidden)]
pub fn parse_chunked_stream(
    reader: impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
) -> io::Result<()> {
    let mut body = BufReader::new(ChunkedBody::new(reader));
    let last_id_slot = Arc::new(Mutex::new(None));
    stream_events(&mut body, cancel, sender, &last_id_slot)
}

/// Parse a chunked-transfer stream of EventSource frames with a tracking slot for the latest event ID.
#[doc(hidden)]
pub fn parse_chunked_stream_with_last_id(
    reader: impl BufRead,
    cancel: &CancelFlag,
    sender: &Sender<EventSourceItem>,
    last_id_slot: &Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    let mut body = BufReader::new(ChunkedBody::new(reader));
    stream_events(&mut body, cancel, sender, last_id_slot)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::time::Duration;

    use jmap_proto::{Id, State};

    use super::*;

    fn changed(account: &str, kind: &str, state: &str) -> StateChange {
        let mut types = BTreeMap::new();
        types.insert(kind.to_owned(), State::new(state));
        let mut changed = BTreeMap::new();
        changed.insert(Id::new(account), types);
        StateChange::new(changed)
    }

    #[test]
    fn parse_url_separates_authority_host_and_path_and_query() {
        let parts = parse_url("http://127.0.0.1:4242/eventsource?types=*").expect("parses");
        assert!(!parts.tls);
        assert_eq!(parts.authority, "127.0.0.1:4242");
        assert_eq!(parts.host, "127.0.0.1");
        assert_eq!(parts.path_and_query, "/eventsource?types=*");
    }

    #[test]
    fn parse_url_defaults_a_missing_path_to_root() {
        let parts = parse_url("http://127.0.0.1:4242").expect("parses");
        assert_eq!(parts.authority, "127.0.0.1:4242");
        assert_eq!(parts.path_and_query, "/");
    }

    #[test]
    fn parse_url_recognizes_the_https_scheme() {
        let parts = parse_url("https://example.com:443/eventsource").expect("parses");
        assert!(parts.tls);
        assert_eq!(parts.host, "example.com");
        assert_eq!(parts.path_and_query, "/eventsource");
    }

    #[test]
    fn parse_url_recognizes_scheme_case_insensitively() {
        let tls = parse_url("HTTPS://example.com:443/eventsource").expect("parses HTTPS");
        assert!(tls.tls);
        assert_eq!(tls.host, "example.com");
        assert_eq!(tls.path_and_query, "/eventsource");

        let mixed_tls = parse_url("Https://example.com/eventsource").expect("parses Https");
        assert!(mixed_tls.tls);
        assert_eq!(mixed_tls.dial, "example.com:443");

        let plain = parse_url("HTTP://example.com:80/eventsource").expect("parses HTTP");
        assert!(!plain.tls);
        assert_eq!(plain.host, "example.com");

        let mixed_plain = parse_url("Http://example.com/eventsource").expect("parses Http");
        assert!(!mixed_plain.tls);
        assert_eq!(mixed_plain.dial, "example.com:80");
    }

    #[test]
    fn parse_url_rejects_an_unknown_scheme() {
        assert!(parse_url("ftp://example.com/eventsource").is_none());
    }

    #[test]
    fn parse_url_dials_the_scheme_default_port_when_the_url_names_none() {
        let plain = parse_url("http://example.com/eventsource").expect("parses");
        assert_eq!(plain.dial, "example.com:80");
        // The `Host:` header must stay what the URL said, without the port
        // this only added in order to have something to connect to.
        assert_eq!(plain.authority, "example.com");
        assert_eq!(plain.host, "example.com");

        let tls = parse_url("https://api.example.com/jmap/eventsource").expect("parses");
        assert_eq!(tls.dial, "api.example.com:443");
        assert_eq!(tls.authority, "api.example.com");
    }

    #[test]
    fn parse_url_keeps_an_explicit_port_to_dial() {
        let parts = parse_url("https://example.com:8443/eventsource").expect("parses");
        assert_eq!(parts.dial, "example.com:8443");
        assert_eq!(parts.authority, "example.com:8443");
    }

    #[test]
    fn parse_url_refuses_a_control_character_or_a_space() {
        for url in [
            "http://127.0.0.1:6379/x\r\nSET key value",
            "http://127.0.0.1/x\nHost: evil.example",
            "http://127.0.0.1/x HTTP/1.0",
            "http://127.0.0.1/x\ty",
            "http://127.0.0.1/x\0y",
            "http://127.0.0.1/x\u{7f}y",
            "http://127.0.0.1\r\n/x",
        ] {
            assert!(parse_url(url).is_none(), "{url:?} must be refused");
        }
    }

    #[test]
    fn parse_url_refuses_a_host_that_the_loopback_check_reads_differently() {
        for url in [
            "http://localhost?.evil.example/es",
            "http://localhost#.evil.example/es",
            "http://localhost\\.evil.example/es",
            "http://localhost@evil.example/es",
            "http://user:secret@evil.example/es",
            "http://[::1/es",
            "http://[::1]x/es",
            "http://local host/es",
            "http:///es",
            "http://:80/es",
            "http://example.com:/es",
            "http://example.com:http/es",
            "http://example.com:65536/es",
            "http://example.com:+80/es",
            "http://example.com:-80/es",
            "http://example.com: 80/es",
            "http://example.com:80 /es",
            "http://[::1]:/es",
            "http://[::1]:+80/es",
        ] {
            assert!(parse_url(url).is_none(), "{url:?} must be refused");
        }
    }

    #[test]
    fn a_refused_url_is_quoted_without_userinfo_or_query() {
        let ctx = ConnectionContext {
            socket: Arc::new(Mutex::new(None)),
            drop_pending: Arc::new(AtomicBool::new(false)),
            last_id_slot: Arc::new(Mutex::new(None)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
            stream_start: Cell::new(None),
            roots: RootCertificates::default(),
            on_item: None,
        };
        let (sender, _receiver) = std::sync::mpsc::channel();
        let error = connect_and_stream(
            "http://user:s3cret-pw@evil.example/es?token=q-secret",
            &[],
            &CancelFlag::new(),
            &sender,
            &ctx,
            false,
            EventSourceTimeouts::default(),
        )
        .expect_err("userinfo makes the URL unusable");
        let shown = error.to_string();
        assert!(!shown.contains("s3cret-pw"), "{shown}");
        assert!(!shown.contains("q-secret"), "{shown}");
        assert!(shown.contains("evil.example/es"), "{shown}");
    }

    fn connect_to_stalled_host(connect: Duration, cancel: &CancelFlag) -> io::Result<()> {
        let ctx = ConnectionContext {
            socket: Arc::new(Mutex::new(None)),
            drop_pending: Arc::new(AtomicBool::new(false)),
            last_id_slot: Arc::new(Mutex::new(None)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
            stream_start: Cell::new(None),
            roots: RootCertificates::default(),
            on_item: None,
        };
        let (sender, _receiver) = std::sync::mpsc::channel();
        let url = format!("http://{}/es", crate::host_lookup::tests::STALLED_HOST);
        let timeouts = EventSourceTimeouts {
            connect,
            ..EventSourceTimeouts::default()
        };
        connect_and_stream(&url, &[], cancel, &sender, &ctx, false, timeouts)
    }

    #[test]
    fn a_stalled_host_lookup_ends_the_connect_at_the_connect_timeout() {
        let start = Instant::now();
        let result = connect_to_stalled_host(Duration::from_millis(300), &CancelFlag::new());
        let elapsed = start.elapsed();
        let error = result.expect_err("a lookup that does not end must fail the connect");
        assert!(error.to_string().contains("timed out resolving"), "{error}");
        assert!(
            elapsed < Duration::from_secs(1),
            "the connect timeout is 300 ms, the connect took {elapsed:?}"
        );
    }

    #[test]
    fn a_cancel_ends_a_stalled_host_lookup() {
        let flag = CancelFlag::new();
        let canceller = flag.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            canceller.cancel();
        });
        let start = Instant::now();
        let result = connect_to_stalled_host(Duration::from_secs(10), &flag);
        let elapsed = start.elapsed();
        assert!(
            result.is_ok(),
            "a cancel ends the attempt quietly: {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the cancel came at 100 ms, the connect took {elapsed:?}"
        );
    }

    #[test]
    fn parse_url_dials_the_host_that_the_loopback_check_reads() {
        for (url, loopback) in [
            ("http://localhost/es", true),
            ("http://127.0.0.1:4242/es", true),
            ("http://[::1]:4242/es", true),
            ("http://localhost.evil.example/es", false),
            ("https://jmap.example.com/es", false),
        ] {
            let parts = parse_url(url).expect("parses");
            assert_eq!(crate::url::is_loopback(url), loopback, "{url}");
            let dialed = parts.dial.rsplit_once(':').expect("port").0;
            assert_eq!(
                crate::url::is_loopback(&format!("http://{dialed}/")),
                loopback
            );
        }
    }

    #[test]
    fn parse_url_dials_a_bracketed_ipv6_literal() {
        let plain = parse_url("http://[::1]:4242/eventsource").expect("parses");
        assert_eq!(plain.dial, "[::1]:4242");
        assert_eq!(plain.authority, "[::1]:4242");
        assert_eq!(plain.host, "::1");

        let tls = parse_url("https://[::1]/eventsource").expect("parses");
        assert_eq!(tls.dial, "[::1]:443");
        assert_eq!(tls.authority, "[::1]");
        assert_eq!(tls.host, "::1");
    }

    #[test]
    fn a_url_with_an_injected_request_line_is_never_dialed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!(
            "http://{}/x HTTP/1.1\r\nHost: a\r\n\r\nSET key value\r\n",
            listener.local_addr().expect("addr")
        );
        let _subscription = EventSourceSubscription::start(
            url,
            SharedHeaders::new(vec![("Authorization".into(), "Bearer t".into())]),
            CancelFlag::default(),
        );
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok(_) => panic!("the subscription dialed a URL with a CR LF"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        }
    }

    #[test]
    fn safe_header_value_refuses_a_control_character() {
        assert!(safe_header_value("Bearer abc.def-ghi_jkl~"));
        assert!(safe_header_value("Basic dXNlcjpwYXNz"));
        assert!(safe_header_value("token with a space and a \ttab"));
        assert!(safe_header_value(
            "token with latin \u{e9} and emoji \u{1f600}"
        ));
        for value in [
            "Bearer t\r\nSET key value",
            "Bearer t\nX-Evil: 1",
            "Bearer t\rX-Evil: 1",
            "Bearer t\0",
            "Bearer t\u{7f}",
        ] {
            assert!(!safe_header_value(value), "{value:?} must be refused");
        }
    }

    #[test]
    fn safe_header_name_refuses_anything_that_is_not_a_token() {
        assert!(safe_header_name("Authorization"));
        assert!(safe_header_name("Last-Event-ID"));
        assert!(safe_header_name("!#$%&'*+-.^_`|~"));
        for name in [
            "Auth orization",
            "Auth:orization",
            "Auth\r\nX-Evil",
            "",
            "Header@Name",
            "Header[Name]",
            "Header/Name",
            "Header=Name",
            "Header?Name",
        ] {
            assert!(!safe_header_name(name), "{name:?} must be refused");
        }
    }

    #[test]
    fn the_stream_gets_its_timeouts_back_after_the_head() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/es", listener.local_addr().expect("addr"));
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            while reader.read_line(&mut line).expect("request") > 2 {
                line.clear();
            }
            let data = serde_json::to_string(&changed("a1", "Mailbox", "s1")).expect("json");
            let frame = format!("event: state\ndata: {data}\n\n");
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            let body = format!("{:x}\r\n{frame}\r\n", frame.len());
            stream
                .write_all(format!("{head}{body}").as_bytes())
                .expect("write");
            stream
        });
        let timeouts = EventSourceTimeouts {
            connect: Duration::from_secs(7),
            read_head: Duration::from_secs(3),
            stream_read: Duration::from_secs(300),
        };
        let mut subscription = EventSourceSubscription::start_with_timeouts(
            url,
            SharedHeaders::new(Vec::new()),
            CancelFlag::default(),
            timeouts,
        );
        assert!(subscription.recv_timeout(Duration::from_secs(5)).is_some());
        let (read, write) = {
            let socket = subscription.socket.lock().expect("lock");
            let socket = socket.as_ref().expect("connected");
            (socket.read_timeout().ok(), socket.write_timeout().ok())
        };
        subscription.stop();
        drop(server.join());
        assert_eq!(read, Some(Some(timeouts.stream_read)));
        assert_eq!(write, Some(Some(timeouts.connect)));
    }

    /// Accept connections on a new port. Send `frame` on each, then nothing more.
    fn serve_one_frame(frame: &'static str) -> (String, mpsc::Receiver<TcpStream>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let url = format!("http://{}/es", listener.local_addr().expect("addr"));
        let (accepted, connections) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.expect("accept");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut line = String::new();
                while reader.read_line(&mut line).expect("request") > 2 {
                    line.clear();
                }
                let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
                let body = format!("{:x}\r\n{frame}\r\n", frame.len());
                let _ = stream.write_all(format!("{head}{body}").as_bytes());
                if accepted.send(stream).is_err() {
                    return;
                }
            }
        });
        (url, connections)
    }

    #[test]
    fn a_stream_with_no_more_pings_reconnects() {
        let (url, connections) = serve_one_frame("event: ping\ndata: {\"interval\":1}\n\n");
        let subscription = EventSourceSubscription::start(
            url,
            SharedHeaders::new(Vec::new()),
            CancelFlag::default(),
        );
        let _first = connections
            .recv_timeout(Duration::from_secs(10))
            .expect("the first connection");
        let _second = connections
            .recv_timeout(Duration::from_secs(20))
            .expect("the dead stream was not found");
        drop(subscription);
    }

    #[test]
    fn a_long_stream_that_goes_silent_resets_the_backoff() {
        let (url, connections) = serve_one_frame("event: ping\ndata: {\"interval\":1}\n\n");
        let cancel = CancelFlag::default();
        let ctx = ConnectionContext {
            socket: Arc::new(Mutex::new(None)),
            drop_pending: Arc::new(AtomicBool::new(false)),
            last_id_slot: Arc::new(Mutex::new(None)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
            stream_start: Cell::new(None),
            roots: RootCertificates::default(),
            on_item: None,
        };
        let (sender, _receiver) = mpsc::channel();
        let reader = {
            let (headers, cancel) = (SharedHeaders::new(Vec::new()), cancel.clone());
            let timeouts = EventSourceTimeouts::default();
            let max_backoff = Duration::from_secs(2);
            thread::spawn(move || run(url, headers, cancel, sender, ctx, timeouts, max_backoff))
        };
        let accepted: Vec<_> = (0..5)
            .map(|_| {
                let stream = connections.recv_timeout(Duration::from_secs(20));
                (stream.expect("a connection"), Instant::now())
            })
            .collect();
        cancel.cancel();
        drop(
            accepted
                .iter()
                .map(|(s, _)| s.shutdown(Shutdown::Both))
                .collect::<Vec<_>>(),
        );
        reader.join().expect("join");
        // Each stream is silent for 2 s. The first backoff is 0.5 s, the longest is 2 s.
        let gap = |n: usize| accepted[n].1 - accepted[n - 1].1;
        let shortest = gap(3).min(gap(4));
        assert!(shortest < Duration::from_millis(3300), "{shortest:?}");
    }

    #[test]
    fn a_ping_sets_the_longest_silence_of_the_stream() {
        // The state event after the ping shows that the client has read the ping.
        for (ping, silence) in [
            ("{\"interval\":30}", 60),
            ("{\"interval\":200}", 300),
            ("{\"interval\":18446744073709551615}", 300),
            ("{\"interval\":0}", 300),
            ("{\"interval\":-5}", 300),
            ("{}", 300),
            ("no json", 300),
        ] {
            let state = serde_json::to_string(&changed("a1", "Mailbox", "s1")).expect("json");
            let frame = format!("event: ping\ndata: {ping}\n\nevent: state\ndata: {state}\n\n");
            let (url, _connections) = serve_one_frame(frame.leak());
            let subscription = EventSourceSubscription::start(
                url,
                SharedHeaders::new(Vec::new()),
                CancelFlag::default(),
            );
            assert!(subscription.recv_timeout(Duration::from_secs(10)).is_some());
            let read = {
                let socket = subscription.socket.lock().expect("lock");
                let socket = socket.as_ref().expect("connected");
                socket.read_timeout().expect("the timeout")
            };
            assert_eq!(read, Some(Duration::from_secs(silence)), "{ping}");
        }
    }

    /// A hostile server picks the bearer token and the `eventSourceUrl`. With
    /// the loopback exception, a token with CR LF would add request lines for
    /// a service on this machine. The subscription must never dial.
    #[test]
    fn a_header_value_with_an_injected_request_line_is_never_dialed() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let url = format!(
            "http://{}/eventsource",
            listener.local_addr().expect("addr")
        );
        let _subscription = EventSourceSubscription::start(
            url,
            SharedHeaders::new(vec![(
                "Authorization".into(),
                "Bearer t\r\nSET key value\r\n".into(),
            )]),
            CancelFlag::default(),
        );
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            match listener.accept() {
                Ok(_) => panic!("the subscription dialed with a CR LF header value"),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        }
    }

    /// The `id` of a frame goes back to the server in `Last-Event-ID`. A line
    /// ends at LF, so a value can still hold a CR. Such an id is dropped, and
    /// the stream continues.
    #[test]
    fn stream_events_ignores_an_event_id_with_a_carriage_return() {
        let raw = b"id: 42\rX-Evil: 1\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
        let mut reader = BufReader::new(Cursor::new(&raw[..]));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot)
            .expect("no I/O error");

        let received = receiver.try_recv().expect("the state event still arrives");
        assert_eq!(
            received,
            EventSourceItem::State(changed("a1", "Mailbox", "1"))
        );
        assert_eq!(
            *last_id_slot.lock().unwrap(),
            None,
            "an id with a control character must not be remembered"
        );
    }

    #[test]
    fn expand_url_substitutes_the_three_required_template_variables() {
        let expanded = expand_url(
            "https://jmap.example.com/eventsource/\
             ?types={types}&closeafter={closeafter}&ping={ping}",
            &["Mailbox", "Email"],
            false,
            30,
        );
        assert_eq!(
            expanded,
            "https://jmap.example.com/eventsource/\
             ?types=Mailbox,Email&closeafter=no&ping=30"
        );
    }

    #[test]
    fn expand_url_asks_for_every_type_when_given_none() {
        let expanded = expand_url("http://h/es?types={types}", &[], false, 0);
        assert_eq!(expanded, "http://h/es?types=*");
    }

    #[test]
    fn expand_url_says_state_when_the_caller_wants_the_stream_closed() {
        let expanded = expand_url("http://h/es?closeafter={closeafter}", &[], true, 0);
        assert_eq!(expanded, "http://h/es?closeafter=state");
    }

    #[test]
    fn expand_url_percent_encodes_a_value_that_needs_it() {
        // Not a type name any server would send, but the substitution must
        // not be able to smuggle a second query parameter in either way.
        let expanded = expand_url("http://h/es?types={types}", &["a b&ping=9"], false, 0);
        assert_eq!(expanded, "http://h/es?types=a%20b%26ping%3D9");
    }

    #[test]
    fn expand_url_appends_the_parameters_a_server_left_out_of_its_template() {
        // `jmap-mock` advertises exactly this: a bare path, no variables.
        let expanded = expand_url("http://127.0.0.1:4242/eventsource", &["Email"], true, 0);
        assert_eq!(
            expanded,
            "http://127.0.0.1:4242/eventsource?types=Email&closeafter=state&ping=0"
        );
    }

    #[test]
    fn expand_url_appends_with_an_ampersand_to_an_existing_query() {
        let expanded = expand_url("http://h/es?tenant=7", &[], false, 0);
        assert_eq!(
            expanded,
            "http://h/es?tenant=7&types=*&closeafter=no&ping=0"
        );
    }

    #[test]
    fn chunked_body_decodes_one_chunk() {
        let raw = b"5\r\nhello\r\n0\r\n\r\n";
        let mut body = ChunkedBody::new(BufReader::new(Cursor::new(raw)));
        let mut out = String::new();
        body.read_to_string(&mut out).expect("decode");
        assert_eq!(out, "hello");
    }

    #[test]
    fn chunked_body_reassembles_a_line_split_across_two_chunks() {
        // Verify line reassembly when chunk boundaries split a single line.
        let raw = b"6\r\nevent:\r\n7\r\n state\n\r\n0\r\n\r\n";
        let mut reader = BufReader::new(ChunkedBody::new(BufReader::new(Cursor::new(raw))));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read a line");
        assert_eq!(line, "event: state\n");
    }

    #[test]
    fn stream_events_forwards_a_state_event_and_ignores_a_ping() {
        let raw = b"event: ping\ndata: {\"interval\":60}\n\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
        let mut reader = BufReader::new(Cursor::new(&raw[..]));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot)
            .expect("no I/O error");
        let received = receiver.try_recv().expect("one state event forwarded");
        assert_eq!(
            received,
            EventSourceItem::State(changed("a1", "Mailbox", "1"))
        );
        assert!(
            receiver.try_recv().is_err(),
            "the ping must not be forwarded"
        );
    }

    #[test]
    fn stream_events_tracks_and_resets_event_id() {
        let raw = b"id: 42\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n\
                    id:\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"2\"}}}\n\n";
        let mut reader = BufReader::new(Cursor::new(&raw[..]));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot)
            .expect("no I/O error");

        let first = receiver.try_recv().expect("first event");
        assert_eq!(first, EventSourceItem::State(changed("a1", "Mailbox", "1")));

        let second = receiver.try_recv().expect("second event");
        assert_eq!(
            second,
            EventSourceItem::State(changed("a1", "Mailbox", "2"))
        );
        assert_eq!(*last_id_slot.lock().unwrap(), None);
    }

    #[test]
    fn subscribing_receives_a_pushed_state_change() {
        let server = jmap_mock::MockServer::builder().start();
        let url = format!(
            "{}/eventsource?types=*&closeafter=no&ping=0",
            server.origin()
        );
        let subscription =
            EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), CancelFlag::new());

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        let expected = changed("a3123", "Email", "d35ecb040aab");
        server.push_state_change(&expected);

        let received = subscription
            .recv_timeout(Duration::from_secs(5))
            .expect("the pushed StateChange arrives");
        assert_eq!(received, expected);
    }

    #[test]
    fn it_reconnects_after_the_server_ends_the_connection_cleanly() {
        let server = jmap_mock::MockServer::builder().start();
        // `closeafter=state` ends the chunked body right after one push
        // (RFC 8620 §7.3), so the first push forces exactly the clean
        // reconnect this test is after.
        let url = format!(
            "{}/eventsource?types=*&closeafter=state&ping=0",
            server.origin()
        );
        let subscription =
            EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), CancelFlag::new());

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
        let first = changed("a1", "Mailbox", "1");
        server.push_state_change(&first);
        assert_eq!(
            subscription
                .recv_timeout(Duration::from_secs(5))
                .expect("first push arrives"),
            first
        );

        // Dead subscribers are pruned lazily on the next broadcast.
        // Wait for a second subscriber to ensure the reconnect succeeded.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let count = server
                .state()
                .lock()
                .unwrap()
                .event_source
                .subscriber_count();
            if count >= 2 {
                break;
            }
            assert!(Instant::now() < deadline, "no reconnect within 5s");
            thread::sleep(Duration::from_millis(5));
        }
        let second = changed("a1", "Mailbox", "2");
        server.push_state_change(&second);
        assert_eq!(
            subscription
                .recv_timeout(Duration::from_secs(5))
                .expect("second push arrives after reconnecting"),
            second
        );
    }

    #[test]
    fn dropping_the_subscription_does_not_block_on_a_live_connection() {
        let server = jmap_mock::MockServer::builder().start();
        let url = format!(
            "{}/eventsource?types=*&closeafter=no&ping=0",
            server.origin()
        );
        let subscription =
            EventSourceSubscription::start(url, SharedHeaders::new(Vec::new()), CancelFlag::new());
        server.wait_for_event_source_subscriber(Duration::from_secs(5));

        let started = Instant::now();
        drop(subscription);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "dropping a live subscription must not wait out a reconnect backoff"
        );
    }

    #[test]
    fn set_headers_lets_a_stalled_reconnect_succeed_with_a_refreshed_token() {
        let server = jmap_mock::MockServer::builder()
            .bearer_token("fresh-token")
            .start();
        let url = format!(
            "{}/eventsource?types=*&closeafter=no&ping=0",
            server.origin()
        );
        let headers = SharedHeaders::new(vec![(
            "Authorization".to_owned(),
            "Bearer stale-token".to_owned(),
        )]);
        let subscription = EventSourceSubscription::start(url, headers, CancelFlag::new());

        // The stale token is rejected.
        // This confirms the reconnect loop retries with initial headers.
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.unauthorized_responses() == 0 {
            assert!(
                Instant::now() < deadline,
                "the stale token was never refused"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            server
                .state()
                .lock()
                .unwrap()
                .event_source
                .subscriber_count(),
            0,
            "a refused connection attempt must not count as a subscriber"
        );

        subscription.set_headers(vec![(
            "Authorization".to_owned(),
            "Bearer fresh-token".to_owned(),
        )]);

        server.wait_for_event_source_subscriber(Duration::from_secs(5));
    }

    #[cfg(feature = "rustls")]
    /// Minimal one-shot TLS server for testing.
    ///
    /// Accepts a connection, sends a chunked `event: state` frame, and closes.
    fn start_tls_test_server(state_change_frame: &'static str) -> std::net::SocketAddr {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
        use rustls::{ServerConfig, ServerConnection};

        let cert =
            CertificateDer::from(include_bytes!("../tests/fixtures/tls-test-cert.der").as_slice());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            include_bytes!("../tests/fixtures/tls-test-key.der").as_slice(),
        ));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = Arc::new(
            ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(vec![cert], key)
                .expect("test cert/key pair is valid"),
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local_addr");
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _peer)) => break stream,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => return,
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            let server_conn = ServerConnection::new(config).expect("server tls session");
            let mut tls = StreamOwned::new(server_conn, stream);

            // Discard request bytes up to the terminating blank line.
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                if tls.read(&mut byte).expect("read request") == 0 {
                    break;
                }
                request.push(byte[0]);
            }

            let body = format!(
                "{:x}\r\n{state_change_frame}\r\n0\r\n\r\n",
                state_change_frame.len()
            );
            let response = format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{body}");
            tls.write_all(response.as_bytes()).expect("write response");
            tls.conn.send_close_notify();
            let _ = tls.flush();
        });
        addr
    }

    #[cfg(feature = "rustls")]
    #[test]
    fn subscribing_over_https_completes_a_real_tls_handshake() {
        let frame = "event: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
        let addr = start_tls_test_server(frame);
        let url = format!("https://{addr}/eventsource?types=*");

        let subscription = EventSourceSubscription::start_with_roots(
            url,
            SharedHeaders::new(Vec::new()),
            CancelFlag::new(),
            EventSourceTimeouts::default(),
            RootCertificates::from_der([
                include_bytes!("../tests/fixtures/tls-test-cert.der").as_slice()
            ]),
        );
        let received = subscription
            .recv_timeout(Duration::from_secs(5))
            .expect("the pushed StateChange arrives over TLS");
        assert_eq!(received, changed("a1", "Mailbox", "1"));
    }

    #[test]
    fn sleep_cancellable_waits_for_duration_and_wakes_on_cancel() {
        let cancel = CancelFlag::new();
        let start = Instant::now();
        sleep_cancellable(Duration::from_millis(60), &cancel);
        assert!(start.elapsed() >= Duration::from_millis(50));

        let cancel2 = CancelFlag::new();
        cancel2.cancel();
        let start2 = Instant::now();
        sleep_cancellable(Duration::from_secs(5), &cancel2);
        assert!(start2.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn read_response_head_validates_status_and_chunked_encoding() {
        let mut ok_head = Cursor::new(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        assert!(read_response_head(&mut ok_head).is_ok());

        let mut err_status = Cursor::new(
            b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n",
        );
        let err = read_response_head(&mut err_status).unwrap_err();
        assert!(
            err.to_string()
                .contains("eventsource request failed: HTTP/1.1 500")
        );

        let mut refused = Cursor::new(b"HTTP/1.1 401 Unauthorized\r\n\r\n");
        let err = read_response_head(&mut refused).unwrap_err();
        assert_eq!(
            err.to_string(),
            "eventsource request failed: HTTP/1.1 401 Unauthorized"
        );

        let mut not_chunked = Cursor::new(b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n");
        let err = read_response_head(&mut not_chunked).unwrap_err();
        assert!(
            err.to_string()
                .contains("eventsource response is not chunked")
        );

        let mut gzip_chunked = Cursor::new(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n");
        let err = read_response_head(&mut gzip_chunked).unwrap_err();
        assert!(
            err.to_string()
                .contains("eventsource response is not chunked")
        );
    }

    #[test]
    fn stream_events_handles_id_clearing_and_non_state_events() {
        let raw = b"id\nevent: other\ndata: {}\n\nid: 99\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
        let mut reader = BufReader::new(Cursor::new(&raw[..]));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(Some("old-id".to_owned())));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot).expect("no error");
        let event = receiver.try_recv().expect("state event");
        assert_eq!(event, EventSourceItem::State(changed("a1", "Mailbox", "1")));
        assert_eq!(*last_id_slot.lock().unwrap(), Some("99".to_owned()));

        let raw_reset = b"id\nevent: ping\ndata: {}\n\n";
        let mut reader_reset = BufReader::new(Cursor::new(&raw_reset[..]));
        stream_events(
            &mut reader_reset,
            &CancelFlag::new(),
            &sender,
            &last_id_slot,
        )
        .expect("no error");
        assert_eq!(*last_id_slot.lock().unwrap(), None);
    }

    #[test]
    fn chunked_body_handles_extensions_and_trailers() {
        let raw = b"5;ext=foo\r\nhello\r\n0\r\nTrailer-Header: val\r\n\r\nextra";
        let mut inner = BufReader::new(Cursor::new(&raw[..]));
        let mut body = ChunkedBody::new(&mut inner);
        let mut out = String::new();
        body.read_to_string(&mut out).expect("decode");
        assert_eq!(out, "hello");
        assert!(body.finished);

        // Calling read on finished ChunkedBody with non-empty buffer must return 0
        // without consuming from inner reader (kills || replaced with &&).
        let mut extra_buf = [0u8; 10];
        assert_eq!(body.read(&mut extra_buf).unwrap(), 0);

        // All trailer lines including blank line were consumed (kills == with != on trailer loop).
        let mut remaining = String::new();
        inner
            .read_to_string(&mut remaining)
            .expect("read remaining");
        assert_eq!(remaining, "extra");

        let empty = b"";
        let mut empty_body = ChunkedBody::new(BufReader::new(Cursor::new(empty)));
        let mut buf = [0u8; 10];
        assert_eq!(empty_body.read(&mut buf).unwrap(), 0);

        let malformed = b"xyz\r\nhello\r\n";
        let mut malformed_body = ChunkedBody::new(BufReader::new(Cursor::new(malformed)));
        assert!(malformed_body.read(&mut buf).is_err());
    }

    /// `len` bytes of `a`, longer than any line the reader accepts.
    fn overlong(len: usize) -> Vec<u8> {
        vec![b'a'; len]
    }

    fn assert_line_too_long(result: io::Result<()>) {
        let err = result.expect_err("an overlong line must fail the read");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");
        assert!(err.to_string().contains("line longer than"), "{err}");
    }

    #[test]
    fn stream_events_refuses_a_data_line_longer_than_the_cap() {
        let mut raw = b"event: state\ndata: ".to_vec();
        raw.extend(overlong(2 * MAX_LINE_BYTES));
        raw.extend(b"\n\n");
        let mut reader = BufReader::new(Cursor::new(raw));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        assert_line_too_long(stream_events(
            &mut reader,
            &CancelFlag::new(),
            &sender,
            &last_id_slot,
        ));
        assert!(receiver.try_recv().is_err(), "nothing may be forwarded");
    }

    #[test]
    fn stream_events_accepts_a_line_of_exactly_the_cap() {
        let head = b"data: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}";
        let mut raw = b"event: state\n".to_vec();
        raw.extend(head);
        raw.extend(vec![b' '; MAX_LINE_BYTES - head.len() - 1]);
        raw.extend(b"\n\n");
        let mut reader = BufReader::new(Cursor::new(raw));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot)
            .expect("a line of exactly the cap is accepted");
        assert_eq!(
            receiver.try_recv().expect("the state event is forwarded"),
            EventSourceItem::State(changed("a1", "Mailbox", "1"))
        );
    }

    #[test]
    fn read_response_head_refuses_an_overlong_status_line() {
        let mut raw = b"HTTP/1.1 200 OK ".to_vec();
        raw.extend(overlong(2 * MAX_LINE_BYTES));
        raw.extend(b"\r\nTransfer-Encoding: chunked\r\n\r\n");
        assert_line_too_long(read_response_head(&mut Cursor::new(raw)));
    }

    #[test]
    fn read_response_head_refuses_an_overlong_header_line() {
        let mut raw = b"HTTP/1.1 200 OK\r\nX-Pad: ".to_vec();
        raw.extend(overlong(2 * MAX_LINE_BYTES));
        raw.extend(b"\r\nTransfer-Encoding: chunked\r\n\r\n");
        assert_line_too_long(read_response_head(&mut Cursor::new(raw)));
    }

    #[test]
    fn chunked_body_refuses_an_overlong_chunk_size_line() {
        let mut raw = b"5;".to_vec();
        raw.extend(overlong(2 * MAX_LINE_BYTES));
        raw.extend(b"\r\nhello\r\n0\r\n\r\n");
        let mut body = ChunkedBody::new(BufReader::new(Cursor::new(raw)));
        let mut out = Vec::new();
        assert_line_too_long(body.read_to_end(&mut out).map(drop));
    }

    #[test]
    fn chunked_body_refuses_an_overlong_trailer_line() {
        let mut raw = b"5\r\nhello\r\n0\r\nX-Trailer: ".to_vec();
        raw.extend(overlong(2 * MAX_LINE_BYTES));
        raw.extend(b"\r\n\r\n");
        let mut body = ChunkedBody::new(BufReader::new(Cursor::new(raw)));
        let mut out = Vec::new();
        assert_line_too_long(body.read_to_end(&mut out).map(drop));
    }

    #[test]
    fn an_endless_line_ends_the_connection_and_the_next_one_delivers() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("local_addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let (srv_done_tx, srv_done_rx) = mpsc::channel();
        let server_handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut attempt = 0usize;
            while !stop_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let this_attempt = attempt;
                attempt += 1;
                thread::spawn(move || {
                    let mut request = Vec::new();
                    let mut byte = [0u8; 1];
                    while !request.ends_with(b"\r\n\r\n") {
                        if stream.read(&mut byte).unwrap_or(0) == 0 {
                            return;
                        }
                        request.push(byte[0]);
                    }
                    let _ =
                        stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
                    if this_attempt == 0 {
                        // One chunk that never ends a line, then hold the connection open.
                        let _ =
                            stream.write_all(format!("{:x}\r\n", 8 * MAX_LINE_BYTES).as_bytes());
                        let _ = stream.write_all(&overlong(2 * MAX_LINE_BYTES));
                        let _ = stream.read(&mut byte);
                    } else {
                        let frame = "event: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
                        let _ = stream.write_all(
                            format!("{:x}\r\n{frame}\r\n0\r\n\r\n", frame.len()).as_bytes(),
                        );
                    }
                });
            }
            let _ = srv_done_tx.send(());
        });

        let subscription = EventSourceSubscription::start(
            format!("http://{addr}/eventsource"),
            SharedHeaders::new(Vec::new()),
            CancelFlag::new(),
        );
        let received = subscription
            .recv_timeout(Duration::from_secs(10))
            .expect("the reader drops the endless line and reconnects");
        drop(subscription);
        stop.store(true, Ordering::Release);
        srv_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("endless-line test server stopped");
        let _ = server_handle.join();
        assert_eq!(received, changed("a1", "Mailbox", "1"));
    }

    #[test]
    fn stream_events_drops_event_id_with_control_character_and_accepts_empty_id() {
        let raw = b"id: 100\nevent: other\ndata: {}\n\n\
                    id: bad\0id\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n\
                    id:   \nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"2\"}}}\n\n\
                    id\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"3\"}}}\n\n";
        let mut reader = BufReader::new(Cursor::new(&raw[..]));
        let (sender, receiver) = mpsc::channel();
        let last_id_slot = Arc::new(Mutex::new(None));
        stream_events(&mut reader, &CancelFlag::new(), &sender, &last_id_slot)
            .expect("stream events parses without error");

        let first = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("first event");
        assert_eq!(first, EventSourceItem::State(changed("a1", "Mailbox", "1")));
        let second = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("second event");
        assert_eq!(
            second,
            EventSourceItem::State(changed("a1", "Mailbox", "2"))
        );
        let third = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("third event");
        assert_eq!(third, EventSourceItem::State(changed("a1", "Mailbox", "3")));
        assert_eq!(*last_id_slot.lock().unwrap(), None);
    }

    #[test]
    fn read_bounded_line_handles_eof_and_lines_without_newline() {
        let mut empty = Cursor::new(b"");
        let mut line = String::new();
        assert_eq!(read_bounded_line(&mut empty, &mut line).unwrap(), 0);
        assert!(line.is_empty());

        let mut no_newline = Cursor::new(b"hello world");
        assert_eq!(read_bounded_line(&mut no_newline, &mut line).unwrap(), 11);
        assert_eq!(line, "hello world");
    }

    #[test]
    fn parse_response_head_validates_status_and_chunked_transfer() {
        let valid = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        parse_response_head(Cursor::new(&valid[..]))
            .expect("valid 200 chunked response head succeeds");

        let err_status =
            b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n";
        let err = parse_response_head(Cursor::new(&err_status[..]))
            .expect_err("500 response status is rejected");
        assert_eq!(err.kind(), io::ErrorKind::Other);

        let err_not_chunked = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        let err = parse_response_head(Cursor::new(&err_not_chunked[..]))
            .expect_err("missing chunked encoding is rejected");
        assert_eq!(err.kind(), io::ErrorKind::Other);
    }

    #[test]
    fn parse_stream_parses_frames_and_propagates_state_and_errors() {
        let raw = b"event: state\r\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\r\n\r\n";
        let (sender, receiver) = mpsc::channel();
        parse_stream(Cursor::new(&raw[..]), &CancelFlag::new(), &sender)
            .expect("parse_stream parses valid frame");

        let item = receiver.try_recv().expect("received state change item");
        assert_eq!(item, EventSourceItem::State(changed("a1", "Mailbox", "1")));

        let mut overlong = vec![b'x'; MAX_LINE_BYTES + 1];
        overlong.push(b'\n');
        let (sender_err, _) = mpsc::channel();
        let err = parse_stream(Cursor::new(&overlong[..]), &CancelFlag::new(), &sender_err)
            .expect_err("overlong stream line is rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_state_change_over_two_data_lines_is_delivered_whole() {
        let raw = b"event: state\r\ndata: {\"@type\":\"StateChange\",\r\ndata: \"changed\":{\"a1\":{\"Mailbox\":\"3\"}}}\r\n\r\n";
        let (sender, receiver) = mpsc::channel();
        parse_stream(Cursor::new(&raw[..]), &CancelFlag::new(), &sender)
            .expect("parse_stream parses the frame");
        let item = receiver.try_recv().expect("received state change item");
        assert_eq!(item, EventSourceItem::State(changed("a1", "Mailbox", "3")));
    }

    #[test]
    fn the_data_lines_of_one_frame_have_the_line_limit_together() {
        let half = format!("data: {}\n", "x".repeat(MAX_LINE_BYTES / 2));
        let raw = format!("event: state\n{half}{half}{half}\n");
        let (sender, _receiver) = mpsc::channel();
        let err = parse_stream(Cursor::new(raw.as_bytes()), &CancelFlag::new(), &sender)
            .expect_err("a frame past the limit is refused");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn parse_chunked_stream_decodes_chunking_and_delivers_state_and_errors() {
        let frame = "event: state\r\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"2\"}}}\r\n\r\n";
        let chunked = format!("{:x}\r\n{frame}\r\n0\r\n\r\n", frame.len());
        let (sender, receiver) = mpsc::channel();
        parse_chunked_stream(Cursor::new(chunked.as_bytes()), &CancelFlag::new(), &sender)
            .expect("parse_chunked_stream decodes chunked frames");

        let item = receiver.try_recv().expect("received state change item");
        assert_eq!(item, EventSourceItem::State(changed("a1", "Mailbox", "2")));

        let invalid_chunk = b"not-hex-size\r\ndata\r\n";
        let (sender_err, _) = mpsc::channel();
        let err = parse_chunked_stream(
            Cursor::new(&invalid_chunk[..]),
            &CancelFlag::new(),
            &sender_err,
        )
        .expect_err("invalid chunk size is rejected");
        assert_eq!(err.kind(), io::ErrorKind::Other);
    }

    #[test]
    fn connect_addrs_within_shares_one_deadline_across_addresses() {
        let addrs: Vec<SocketAddr> = vec![
            "127.0.0.1:1".parse().unwrap(),
            "127.0.0.1:2".parse().unwrap(),
            "127.0.0.1:3".parse().unwrap(),
        ];
        let budget = Duration::from_millis(80);
        let deadline = Instant::now() + budget;
        let cancel = CancelFlag::new();
        let mut seen_timeouts = Vec::new();
        let res: io::Result<Option<()>> =
            connect_addrs_within(&addrs, deadline, &cancel, |_addr, timeout| {
                seen_timeouts.push(timeout);
                thread::sleep(Duration::from_millis(50));
                Err(io::Error::new(io::ErrorKind::TimedOut, "simulated timeout"))
            });
        assert!(res.is_err());
        assert!(
            seen_timeouts.len() <= 2,
            "must stop once shared connect deadline expires; tried {} addresses: {seen_timeouts:?}",
            seen_timeouts.len()
        );
        if seen_timeouts.len() == 2 {
            assert!(
                seen_timeouts[1] < seen_timeouts[0],
                "second address must receive only the remaining deadline: {seen_timeouts:?}"
            );
        }
    }
}
