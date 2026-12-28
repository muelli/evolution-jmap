// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! RFC 8887 JMAP over WebSocket transport (Batch 68).
//!
//! Provides [`WebSocketConnection`] built from a session's
//! `urn:ietf:params:jmap:websocket` capability advertisement.
//!
//! Handles:
//! - Subprotocol negotiation (`Sec-WebSocket-Protocol: jmap`)
//! - Credential handling matching HTTP transport rules
//! - Multiplexed `Request` and `Response`/`RequestError` correlation by `id`
//! - `maxConcurrentRequests` bounding
//! - Clean close handshake (RFC 6455 §5.5.1)
//!
//! ## Redirect and Proxy Behavior
//!
//! RFC 8887 Section 2.1 specifies that WebSocket connections are established
//! to the endpoint advertised by the JMAP session document.
//!
//! * **Redirects**: During the initial HTTP upgrade handshake, if the server
//!   responds with an HTTP 3xx redirect status code (e.g. 301, 302, 307, 308)
//!   instead of `101 Switching Protocols`, `jmap-client` rejects the connection
//!   with [`Error::Transport`] and does not automatically follow the redirect.
//!   Auto-following redirects on WebSocket upgrades risks forwarding credentials
//!   to unintended third-party hosts or downgrading secure `wss://` connections
//!   to plain `ws://`. When an endpoint location changes, the JMAP server updates
//!   `sessionState`, prompting the client to refetch the session document via
//!   [`Client::refresh_session`] to obtain the canonical URL.
//!
//! * **Proxies**: Connections are established directly to the resolved socket
//!   address of the target authority. Environment proxy variables (`HTTP_PROXY`,
//!   `HTTPS_PROXY`, `ALL_PROXY`) are not automatically intercepted at the TCP
//!   stream layer. Intermediate reverse proxies or ingress gateways must forward
//!   standard WebSocket upgrade headers (`Upgrade: websocket`, `Connection: Upgrade`,
//!   and `Sec-WebSocket-*`) and preserve the `jmap` subprotocol.
//!
//! ## Frame Size Limits and Buffer Bounding
//!
//! * Inbound frame size is bounded to [`DEFAULT_MAX_FRAME_SIZE`] (4 MiB) and
//!   message size to [`DEFAULT_MAX_MESSAGE_SIZE`] (64 MiB), configurable via
//!   [`WebSocketLimits`].
//! * Oversized frames or messages trigger a capacity error in tungstenite,
//!   closing the connection cleanly without unbounded memory allocations.
//! * Unmatched or unexpected inbound frames (such as unknown `@type`, binary
//!   frames, or responses to expired requests) are discarded without accumulation.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};

use jmap_proto::push::StateChange;
use jmap_proto::request::Invocation;
use jmap_proto::websocket::{WebSocketRequest, WebSocketRequestError, WebSocketResponse};

use crate::concurrency::ConcurrencyLimiter;
use crate::eventsource::SharedHeaders;
use crate::host_lookup::{self, LookupError};
use crate::tls::RootCertificates;
use crate::transport::CancelFlag;
use crate::{Client, Error};

#[doc(hidden)]
pub use tungstenite;

/// Default duration allowed for establishing the TCP and WebSocket connection.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// Default duration allowed for awaiting a method response.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum time `WebSocketConnection::close` waits to acquire the socket lock
/// before forcing an immediate TCP shutdown to unblock lock holders.
const CLOSE_LOCK_WAIT: Duration = Duration::from_millis(50);

/// Maximum time `WebSocketConnection::close` allows for writing the close frame.
const CLOSE_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// Maximum WebSocket message size (64 MiB), matching [`crate::limits::MAX_API_RESPONSE_BYTES`].
pub const DEFAULT_MAX_MESSAGE_SIZE: usize = crate::limits::MAX_API_RESPONSE_BYTES as usize;

/// Maximum WebSocket frame size (4 MiB) to prevent unbounded memory allocation on single large frames.
pub const DEFAULT_MAX_FRAME_SIZE: usize = 4 * 1024 * 1024;

/// Frame and message size limits configured for a WebSocket connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketLimits {
    /// Maximum allowed message size in bytes.
    pub max_message_size: usize,
    /// Maximum allowed frame size in bytes.
    pub max_frame_size: usize,
}

impl Default for WebSocketLimits {
    fn default() -> Self {
        Self {
            max_message_size: DEFAULT_MAX_MESSAGE_SIZE,
            max_frame_size: DEFAULT_MAX_FRAME_SIZE,
        }
    }
}

/// Default interval between keep-alive Ping control frames on an idle WebSocket connection.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(30);

/// Default duration to await server activity or Pong after sending a Ping before declaring the connection dead.
pub const DEFAULT_PING_TIMEOUT: Duration = Duration::from_secs(10);

/// Keep-alive ping configuration for a [`WebSocketConnection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketKeepalive {
    /// Interval of inbound silence before sending a WebSocket Ping control frame.
    /// Set to [`Duration::ZERO`] to disable client-initiated pings.
    pub ping_interval: Duration,
    /// Maximum duration to await a Pong or any inbound frame after sending a Ping
    /// before declaring the connection dead.
    pub ping_timeout: Duration,
}

impl Default for WebSocketKeepalive {
    fn default() -> Self {
        Self {
            ping_interval: DEFAULT_PING_INTERVAL,
            ping_timeout: DEFAULT_PING_TIMEOUT,
        }
    }
}

/// Timeouts configured for a [`WebSocketConnection`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketTimeouts {
    /// Maximum duration allowed for the initial TCP connection and TLS/WS handshake.
    pub connect: Duration,
    /// Maximum duration allowed for awaiting a response to a request frame.
    pub request: Duration,
}

impl Default for WebSocketTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            request: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

/// Outcome of an RFC 6455 Section 5.5.1 client-initiated WebSocket close handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CloseHandshakeOutcome {
    /// The server echoed a Close control frame (RFC 6455 Section 5.5.1).
    EchoedClose {
        /// Optional status code from the server's Close frame.
        code: Option<u16>,
        /// Optional close reason string from the server's Close frame.
        reason: Option<String>,
    },
    /// The server closed the TCP stream with a clean EOF without sending a Close frame (Stalwart 1.1.1 does this).
    EofWithoutCloseFrame,
    /// The server reset the TCP connection without sending a Close frame (Stalwart 1.0.1 does this).
    ResetWithoutCloseFrame,
}

/// An action or parsed event resulting from processing an inbound WebSocket message.
#[derive(Debug, Clone, PartialEq)]
#[doc(hidden)]
pub enum InboundFrameAction {
    /// A correlated Response frame for a request.
    Response {
        /// The request id matching the outbound Request.
        id: Option<String>,
        /// The deserialized WebSocket response.
        response: WebSocketResponse,
        /// The raw frame text, for a trace log on the thread awaiting it.
        raw: String,
    },
    /// A correlated RequestError frame for a request.
    RequestError {
        /// The request id matching the outbound Request.
        id: Option<String>,
        /// The deserialized WebSocket request error.
        error: WebSocketRequestError,
    },
    /// A pushed StateChange notification.
    StateChange {
        /// The parsed StateChange notification.
        state_change: StateChange,
        /// The optional pushState token for delta resumption.
        push_state: Option<String>,
        /// The raw frame text, for a trace log where the frame is consumed.
        raw: String,
    },
    /// A Close control frame received from the server.
    Close(Option<String>),
    /// A Ping control frame with payload.
    Ping(Vec<u8>),
    /// A Pong control frame with payload.
    Pong(Vec<u8>),
    /// An ignored frame (e.g. unknown @type, binary frame, unparsable JSON).
    Ignored,
}

/// Parse an inbound WebSocket message into an [`InboundFrameAction`].
#[doc(hidden)]
pub fn parse_inbound_message(msg: &tungstenite::Message) -> InboundFrameAction {
    match msg {
        tungstenite::Message::Text(text) => parse_inbound_text(text),
        tungstenite::Message::Binary(_) | tungstenite::Message::Frame(_) => {
            InboundFrameAction::Ignored
        }
        tungstenite::Message::Ping(payload) => InboundFrameAction::Ping(payload.to_vec()),
        tungstenite::Message::Pong(payload) => InboundFrameAction::Pong(payload.to_vec()),
        tungstenite::Message::Close(frame) => {
            InboundFrameAction::Close(frame.as_ref().map(|f| f.reason.to_string()))
        }
    }
}

/// Parse an inbound text payload into an [`InboundFrameAction`].
#[doc(hidden)]
pub fn parse_inbound_text(text: &str) -> InboundFrameAction {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(text) else {
        return InboundFrameAction::Ignored;
    };
    match val.get("@type").and_then(|v| v.as_str()) {
        Some("Response") => {
            if let Ok(mut resp) = serde_json::from_value::<WebSocketResponse>(val) {
                let req_id = resp.id.clone().or_else(|| {
                    resp.extra
                        .get("requestId")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                });
                if resp.id.is_none() && req_id.is_some() {
                    resp.id = req_id.clone();
                }
                InboundFrameAction::Response {
                    id: req_id,
                    response: resp,
                    raw: text.to_owned(),
                }
            } else {
                InboundFrameAction::Ignored
            }
        }
        Some("RequestError") => {
            if let Ok(mut err) = serde_json::from_value::<WebSocketRequestError>(val) {
                let req_id = err.id.clone().or_else(|| {
                    err.extra
                        .get("requestId")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                });
                if err.id.is_none() && req_id.is_some() {
                    err.id = req_id.clone();
                }
                InboundFrameAction::RequestError {
                    id: req_id,
                    error: err,
                }
            } else {
                InboundFrameAction::Ignored
            }
        }
        Some("StateChange") => {
            let push_state = val
                .get("pushState")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Ok(state_change) = serde_json::from_value::<StateChange>(val) {
                InboundFrameAction::StateChange {
                    state_change,
                    push_state,
                    raw: text.to_owned(),
                }
            } else {
                InboundFrameAction::Ignored
            }
        }
        _ => InboundFrameAction::Ignored,
    }
}

/// Waiting requests by id; `None` marks a sent request whose caller stopped waiting.
type PendingMap = HashMap<String, Option<SyncSender<PendingResponse>>>;

/// The most abandoned request ids kept for one connection.
const MAX_ABANDONED: usize = 64;

enum PendingResponse {
    Success(WebSocketResponse, String),
    RequestError(WebSocketRequestError),
    Error(Error),
}

/// Detailed failure from [`WebSocketConnection::send_request_detailed`],
/// separating pre-send failures (safe to retry over HTTP even for
/// non-idempotent requests) from post-send connection drops.
pub(crate) enum SendRequestError {
    /// Failed before any request bytes were sent on the WebSocket.
    NotSent(Error),
    /// The socket failed after the request frame was written.
    AfterSend(Error),
    /// No answer came within the request timeout; the socket may still be fine.
    TimedOut(Error),
    /// Cancellation, JSON error, or server-returned `RequestError`.
    Other(Error),
}

/// Classification of WebSocket handshake failures for managed transport fallback.
pub(crate) enum WsConnectFailure {
    /// Upgrade rejection that does not name a retry delay (non-401/429 4xx,
    /// proxy 2xx/3xx/501, wrong or missing `Sec-WebSocket-Protocol`, or
    /// handshake protocol error): the managed transport retries with backoff.
    Permanent { reason: String, error: Box<Error> },
    /// HTTP 401 Unauthorized (expired or invalid credentials).
    Unauthorized(Box<Error>),
    /// Transient transport, timeout, or 5xx/429 failure eligible for backoff retry.
    Transient(Box<Error>),
    /// The cancel flag of the caller was set during the connect.
    Cancelled,
}

impl WsConnectFailure {
    pub(crate) fn permanent(reason: String, error: Error) -> Self {
        Self::Permanent {
            reason,
            error: Box::new(error),
        }
    }

    pub(crate) fn unauthorized(error: Error) -> Self {
        Self::Unauthorized(Box::new(error))
    }

    pub(crate) fn transient(error: Error) -> Self {
        Self::Transient(Box::new(error))
    }

    pub(crate) fn into_error(self) -> Error {
        match self {
            Self::Permanent { error, .. } | Self::Unauthorized(error) | Self::Transient(error) => {
                *error
            }
            Self::Cancelled => Error::Cancelled,
        }
    }
}

pub(crate) type StateChangeCallback = Arc<dyn Fn(StateChange, Option<String>) + Send + Sync>;

pub(crate) struct WebSocketConnectParams {
    pub(crate) url: String,
    pub(crate) supports_push: bool,
    pub(crate) auth_header: Option<String>,
    pub(crate) limiter: Arc<ConcurrencyLimiter>,
    pub(crate) max_size_request: Arc<AtomicU64>,
    pub(crate) timeouts: WebSocketTimeouts,
    pub(crate) keepalive: WebSocketKeepalive,
    pub(crate) limits: WebSocketLimits,
    pub(crate) on_state_change: Option<StateChangeCallback>,
    pub(crate) on_close: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(crate) cancel: Option<CancelFlag>,
    pub(crate) roots: RootCertificates,
}

/// A connection abstraction for plain TCP and TLS streams.
pub(crate) enum WsStream {
    Plain(TcpStream),
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
}

/// Wrapper around [`WsStream`] counting bytes accepted by the underlying stream.
///
/// Used to distinguish provably unsent frames (`bytes_written` unchanged) from
/// writes that may have placed bytes on the wire.
pub(crate) struct CountingWsStream {
    inner: WsStream,
    bytes_written: u64,
    bound: Option<IoBound>,
}

/// How often a bounded read or write wakes to check its deadline and cancel flag.
const BOUND_POLL: Duration = Duration::from_millis(50);

/// The read timeout of a push socket, so its thread polls often.
const READER_POLL: Duration = Duration::from_millis(20);

/// The longest sleep of the reader thread. A shutdown of the socket wakes it before.
const READER_MAX_WAIT: Duration = Duration::from_secs(60);

/// The most messages the reader takes for each hold of the socket lock.
const MAX_DRAIN_MESSAGES: usize = 64;

/// The deadline and cancel flag of the handshake or of the write of one request.
struct IoBound {
    deadline: Instant,
    cancel: Option<CancelFlag>,
}

impl CountingWsStream {
    fn new(inner: WsStream) -> Self {
        Self {
            inner,
            bytes_written: 0,
            bound: None,
        }
    }

    /// Run `op` in short slices until it ends, the deadline passes or the cancel is set.
    fn bounded<T>(
        &mut self,
        mut op: impl FnMut(&mut WsStream) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let Some(bound) = &self.bound else {
            return op(&mut self.inner);
        };
        loop {
            if bound.cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                return Err(std::io::Error::other("websocket I/O cancelled"));
            }
            let remaining = bound.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "websocket I/O timed out",
                ));
            }
            let slice = Some(remaining.min(BOUND_POLL));
            let _ = self.inner.set_read_timeout(slice);
            let _ = self.inner.set_write_timeout(slice);
            match op(&mut self.inner) {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                result => return result,
            }
        }
    }

    fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }

    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }
}

impl Read for CountingWsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.bounded(|s| s.read(buf))
    }
}

impl Write for CountingWsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.bounded(|s| s.write(buf))?;
        self.bytes_written = self.bytes_written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.bounded(Write::flush)
    }
}

impl Read for WsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for WsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

impl WsStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.set_read_timeout(timeout),
            Self::Tls(s) => s.get_ref().set_read_timeout(timeout),
        }
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.set_write_timeout(timeout),
            Self::Tls(s) => s.get_ref().set_write_timeout(timeout),
        }
    }

    fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Self::Plain(s) => s.set_nonblocking(nonblocking),
            Self::Tls(s) => s.get_ref().set_nonblocking(nonblocking),
        }
    }
}

/// The longest suspend of the computer that a connection can survive.
///
/// After a longer one, the server or the path often dropped the connection.
const MAX_SUSPEND: Duration = Duration::from_secs(30);

/// Finds a suspend of the computer: on Linux, [`Instant`] does not count that time.
#[derive(Clone, Copy, Debug)]
struct SuspendWatch {
    monotonic: Instant,
    with_suspend: Option<Duration>,
}

impl SuspendWatch {
    fn new() -> Self {
        Self {
            monotonic: Instant::now(),
            with_suspend: time_with_suspend(),
        }
    }

    fn was_suspended(&self) -> bool {
        let (Some(start), Some(now)) = (self.with_suspend, time_with_suspend()) else {
            return false;
        };
        let suspended = now
            .saturating_sub(start)
            .saturating_sub(self.monotonic.elapsed());
        suspended > MAX_SUSPEND
    }
}

/// The time since a fixed moment, with the time of each suspend.
///
/// The system clock can step while a request runs, so Linux uses the time since the boot.
fn time_with_suspend() -> Option<Duration> {
    if cfg!(target_os = "linux") {
        parse_uptime(&std::fs::read_to_string("/proc/uptime").ok()?)
    } else {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
    }
}

/// Read the first field of `/proc/uptime`, in seconds.
fn parse_uptime(text: &str) -> Option<Duration> {
    let seconds = text.split_whitespace().next()?.parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

/// An established RFC 8887 WebSocket connection to a JMAP server.
pub struct WebSocketConnection {
    url: String,
    supports_push: bool,
    timeouts: WebSocketTimeouts,
    ws: Arc<Mutex<tungstenite::WebSocket<CountingWsStream>>>,
    raw_socket: TcpStream,
    pending: Arc<Mutex<PendingMap>>,
    closed: Arc<AtomicBool>,
    limiter: Arc<ConcurrencyLimiter>,
    max_size_request: Arc<AtomicU64>,
    next_request_id: AtomicU64,
    served_response: AtomicBool,
    suspend_watch: SuspendWatch,
    reader_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for WebSocketConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketConnection")
            .field("url", &self.url)
            .field("supports_push", &self.supports_push)
            .field("closed", &self.is_closed())
            .finish()
    }
}

impl WebSocketConnection {
    /// Connect to the WebSocket endpoint advertised by `client`'s session with default timeouts.
    pub fn connect(client: &Client) -> Result<Self, Error> {
        Self::connect_with_limits(
            client,
            WebSocketTimeouts::default(),
            WebSocketLimits::default(),
        )
    }

    /// Connect to the WebSocket endpoint advertised by `client`'s session with explicit timeouts.
    pub fn connect_with_timeouts(
        client: &Client,
        timeouts: WebSocketTimeouts,
    ) -> Result<Self, Error> {
        Self::connect_with_limits(client, timeouts, WebSocketLimits::default())
    }

    /// Connect to the WebSocket endpoint advertised by `client`'s session with explicit timeouts and limits.
    pub fn connect_with_limits(
        client: &Client,
        timeouts: WebSocketTimeouts,
        limits: WebSocketLimits,
    ) -> Result<Self, Error> {
        if client.is_websocket_disabled() {
            return Err(Error::Protocol(
                "websocket transport is disabled on this client".into(),
            ));
        }

        let session = client.session();
        let capability = session
            .capabilities
            .get(jmap_proto::session::CAPABILITY_WEBSOCKET)
            .ok_or_else(|| {
                Error::Protocol("session does not advertise websocket capability".into())
            })?;

        let raw_url = capability
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                Error::Protocol("websocket capability is missing a non-empty url".into())
            })?;

        let supports_push = capability
            .get("supportsPush")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Apply URL rebasing if configured on Client.
        let url = if let Some(origin) = client.rebase_origin() {
            rebase_websocket_url(raw_url, origin)
        } else {
            raw_url.to_owned()
        };

        // Determine if credentials may be attached to the upgrade request.
        let http_equivalent = to_http_equivalent_url(&url);
        let may_carry =
            crate::url::may_carry_push_credentials(client.session_url(), &http_equivalent);

        let auth_header = if may_carry {
            client.authorization_header()
        } else {
            None
        };

        Self::connect_with_params(WebSocketConnectParams {
            url,
            supports_push,
            auth_header,
            limiter: Arc::clone(&client.request_limiter),
            max_size_request: Arc::clone(&client.max_size_request),
            timeouts,
            keepalive: WebSocketKeepalive::default(),
            limits,
            on_state_change: None,
            on_close: None,
            cancel: crate::transport::observed(),
            roots: client.root_certificates().clone(),
        })
        .map_err(WsConnectFailure::into_error)
    }

    pub(crate) fn connect_with_params(
        params: WebSocketConnectParams,
    ) -> Result<Self, WsConnectFailure> {
        let WebSocketConnectParams {
            url,
            supports_push,
            auth_header,
            limiter,
            max_size_request,
            timeouts,
            keepalive,
            limits,
            on_state_change,
            on_close,
            cancel,
            roots,
        } = params;

        let deadline = Instant::now() + timeouts.connect;
        let is_cancelled = || cancel.as_ref().is_some_and(CancelFlag::is_cancelled);
        let parsed = parse_websocket_url(&url).map_err(WsConnectFailure::transient)?;

        let mut connected_stream = None;
        let mut last_error = None;
        let addrs =
            host_lookup::resolve(&parsed.dial, deadline, &is_cancelled).map_err(|e| match e {
                LookupError::Cancelled => WsConnectFailure::Cancelled,
                LookupError::Failed(msg) => WsConnectFailure::transient(Error::Unreachable(msg)),
            })?;
        for addr in addrs {
            if is_cancelled() {
                return Err(WsConnectFailure::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match TcpStream::connect_timeout(&addr, remaining) {
                Ok(s) => {
                    connected_stream = Some(s);
                    break;
                }
                Err(e) => {
                    last_error = Some(e);
                }
            }
        }

        let tcp_stream = connected_stream.ok_or_else(|| {
            let msg = last_error
                .map(|e| e.to_string())
                .unwrap_or_else(|| format!("could not connect to {}", parsed.dial));
            WsConnectFailure::transient(Error::Unreachable(msg))
        })?;

        // Disable Nagle so small JMAP request frames flush immediately.
        let _ = tcp_stream.set_nodelay(true);

        let raw_socket = tcp_stream.try_clone().map_err(|e| {
            WsConnectFailure::transient(Error::Transport(format!(
                "failed to clone websocket socket: {e}"
            )))
        })?;
        let peek_socket = tcp_stream.try_clone().map_err(|e| {
            WsConnectFailure::transient(Error::Transport(format!(
                "failed to clone websocket peek socket: {e}"
            )))
        })?;
        let reader_raw_socket = tcp_stream.try_clone().map_err(|e| {
            WsConnectFailure::transient(Error::Transport(format!(
                "failed to clone websocket reader socket: {e}"
            )))
        })?;

        let ws_stream = if parsed.is_tls {
            let server_name = ServerName::try_from(parsed.host.clone()).map_err(|e| {
                WsConnectFailure::transient(Error::Transport(format!(
                    "invalid TLS server name {}: {e}",
                    parsed.host
                )))
            })?;
            let conn = ClientConnection::new(roots.client_config(), server_name).map_err(|e| {
                WsConnectFailure::transient(Error::Transport(format!("tls setup failed: {e}")))
            })?;
            WsStream::Tls(Box::new(StreamOwned::new(conn, tcp_stream)))
        } else {
            WsStream::Plain(tcp_stream)
        };

        let req_uri = tungstenite::http::Uri::try_from(&url).map_err(|e| {
            WsConnectFailure::transient(Error::Transport(format!("invalid websocket uri: {e}")))
        })?;

        let mut builder = tungstenite::ClientRequestBuilder::new(req_uri)
            .with_sub_protocol(jmap_proto::websocket::SUBPROTOCOL);

        if let Some(auth) = auth_header {
            builder = builder.with_header("Authorization", auth);
        }

        let ws_config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(limits.max_message_size))
            .max_frame_size(Some(limits.max_frame_size));

        let mut stream = CountingWsStream::new(ws_stream);
        stream.bound = Some(IoBound {
            deadline,
            cancel: cancel.clone(),
        });
        let (mut ws, response) =
            tungstenite::client::client_with_config(builder, stream, Some(ws_config)).map_err(
                |e| {
                    if is_cancelled() {
                        WsConnectFailure::Cancelled
                    } else {
                        classify_handshake_error(e)
                    }
                },
            )?;
        ws.get_mut().bound = None;

        // RFC 8887 Section 2.1: the server MUST select the "jmap" subprotocol.
        let negotiated = response
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok())
            .map(str::trim);
        if negotiated != Some(jmap_proto::websocket::SUBPROTOCOL) {
            let got = negotiated.unwrap_or("<none>");
            let _ = ws.close(None);
            let _ = ws.flush();
            let _ = raw_socket.shutdown(std::net::Shutdown::Both);
            let reason = format!("unexpected Sec-WebSocket-Protocol: {got}");
            return Err(WsConnectFailure::permanent(
                reason.clone(),
                Error::Protocol(format!("websocket handshake failed: {reason}")),
            ));
        }

        let _ = raw_socket.set_write_timeout(Some(timeouts.request));

        let ws = Arc::new(Mutex::new(ws));
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));

        let r_ws = Arc::clone(&ws);
        let r_pending = Arc::clone(&pending);
        let r_closed = Arc::clone(&closed);

        let reader_handle = thread::spawn(move || {
            let mut peek_byte = [0u8; 1];
            let mut last_inbound = Instant::now();
            let mut ping_sent_at: Option<Instant> = None;
            let mut ping_seq: u64 = 1;
            let mut capacity_limit: Option<u64> = None;
            // The 101 upgrade read or a capped drain can leave whole frames in `tungstenite`'s buffer.
            let mut maybe_buffered = true;

            'reader: while !r_closed.load(Ordering::Acquire) {
                // Wait for inbound bytes outside `r_ws` so outbound writers
                // never stall behind a reader timeout.
                let peeked = if maybe_buffered {
                    Ok(0)
                } else {
                    let wait = reader_wait(keepalive, last_inbound, ping_sent_at);
                    let _ = peek_socket.set_read_timeout(Some(wait));
                    peek_socket.peek(&mut peek_byte)
                };
                let received = matches!(peeked, Ok(1..));
                match peeked {
                    Ok(_) => {}
                    // Linux gives EINTR to a peek with a timeout after SIGSTOP and SIGCONT.
                    Err(ref e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut
                            || e.kind() == std::io::ErrorKind::Interrupted =>
                    {
                        if !check_keepalive(
                            &r_ws,
                            &reader_raw_socket,
                            &r_closed,
                            keepalive,
                            timeouts.request,
                            last_inbound,
                            &mut ping_sent_at,
                            &mut ping_seq,
                        ) {
                            break 'reader;
                        }
                        continue;
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "websocket peek terminated");
                        r_closed.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                if r_closed.load(Ordering::Acquire) {
                    break;
                }

                let mut drained = Vec::new();
                let mut fatal_err: Option<tungstenite::Error> = None;
                {
                    let mut guard = match r_ws.lock() {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                    if r_closed.load(Ordering::Acquire) {
                        break;
                    }
                    let _ = guard.get_ref().set_nonblocking(true);
                    while drained.len() < MAX_DRAIN_MESSAGES {
                        match guard.read() {
                            Ok(msg) => drained.push(msg),
                            Err(tungstenite::Error::Io(ref e))
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    || e.kind() == std::io::ErrorKind::TimedOut =>
                            {
                                break;
                            }
                            Err(e) => {
                                fatal_err = Some(e);
                                break;
                            }
                        }
                    }
                    let _ = guard.get_ref().set_nonblocking(false);
                }
                maybe_buffered = drained.len() >= MAX_DRAIN_MESSAGES;
                if received && drained.is_empty() {
                    // A part of a large message also shows that the server is there.
                    last_inbound = Instant::now();
                    ping_sent_at = None;
                }

                for msg in drained {
                    match parse_inbound_message(&msg) {
                        InboundFrameAction::Response { id, response, raw } => {
                            last_inbound = Instant::now();
                            ping_sent_at = None;
                            if let Some(id) = id
                                && let Some(Some(sender)) = r_pending.lock().unwrap().remove(&id)
                            {
                                let _ = sender.send(PendingResponse::Success(response, raw));
                            }
                        }
                        InboundFrameAction::RequestError { id, error } => {
                            last_inbound = Instant::now();
                            ping_sent_at = None;
                            let mut map = r_pending.lock().unwrap();
                            let sender = if let Some(ref req_id) = id {
                                map.remove(req_id).flatten()
                            } else if map.len() == 1 {
                                let sole_key = map.keys().next().cloned().unwrap();
                                map.remove(&sole_key).flatten()
                            } else {
                                None
                            };
                            drop(map);
                            if let Some(sender) = sender {
                                let _ = sender.send(PendingResponse::RequestError(error));
                            }
                        }
                        InboundFrameAction::StateChange {
                            state_change,
                            push_state,
                            ..
                        } => {
                            last_inbound = Instant::now();
                            ping_sent_at = None;
                            if let Some(ref cb) = on_state_change {
                                cb(state_change, push_state);
                            }
                        }
                        InboundFrameAction::Close(_) => {
                            r_closed.store(true, Ordering::Relaxed);
                            break 'reader;
                        }
                        InboundFrameAction::Ping(payload) => {
                            last_inbound = Instant::now();
                            ping_sent_at = None;
                            if !r_closed.load(Ordering::Acquire)
                                && let Ok(mut guard) = r_ws.lock()
                            {
                                let _ = guard.send(tungstenite::Message::Pong(payload.into()));
                                let _ = guard.flush();
                            }
                        }
                        InboundFrameAction::Pong(_) => {
                            last_inbound = Instant::now();
                            ping_sent_at = None;
                        }
                        InboundFrameAction::Ignored => {}
                    }
                }

                if let Some(e) = fatal_err {
                    tracing::debug!(error = %e, "websocket connection terminated");
                    if let tungstenite::Error::Capacity(
                        tungstenite::error::CapacityError::MessageTooLong { max_size, .. },
                    ) = e
                    {
                        capacity_limit = Some(max_size as u64);
                    }
                    r_closed.store(true, Ordering::Relaxed);
                    break;
                }

                if !check_keepalive(
                    &r_ws,
                    &reader_raw_socket,
                    &r_closed,
                    keepalive,
                    timeouts.request,
                    last_inbound,
                    &mut ping_sent_at,
                    &mut ping_seq,
                ) {
                    break 'reader;
                }
            }

            r_closed.store(true, Ordering::Relaxed);
            let mut map = r_pending.lock().unwrap();
            for sender in map.drain().filter_map(|(_, sender)| sender) {
                let err = match capacity_limit {
                    Some(limit) => Error::ResponseTooLarge { limit },
                    None => Error::Transport("connection closed".into()),
                };
                let _ = sender.send(PendingResponse::Error(err));
            }
            drop(map);
            if let Some(cb) = on_close {
                cb();
            }
        });

        Ok(Self {
            url,
            supports_push,
            timeouts,
            ws,
            raw_socket,
            pending,
            closed,
            limiter,
            max_size_request,
            next_request_id: AtomicU64::new(1),
            served_response: AtomicBool::new(false),
            suspend_watch: SuspendWatch::new(),
            reader_handle: Some(reader_handle),
        })
    }

    /// The WebSocket URL connected to.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether this server connection supports push notifications.
    pub fn supports_push(&self) -> bool {
        self.supports_push
    }

    /// Move the start of the connection back by `time`, but not for [`Instant`], as a suspend does.
    #[cfg(test)]
    pub(crate) fn pretend_suspend(&mut self, time: Duration) {
        let start = self.suspend_watch.with_suspend.unwrap();
        self.suspend_watch.with_suspend = Some(start.checked_sub(time).expect("a longer uptime"));
    }

    /// Whether the WebSocket connection has been closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Whether at least one JMAP API response completed on this socket.
    pub(crate) fn has_served_response(&self) -> bool {
        self.served_response.load(Ordering::Acquire)
    }

    /// Send a [`WebSocketRequest`] frame and await the matching [`WebSocketResponse`].
    pub fn send_request(&self, request: WebSocketRequest) -> Result<WebSocketResponse, Error> {
        self.send_request_detailed(request, None)
            .map_err(|err| match err {
                SendRequestError::NotSent(e)
                | SendRequestError::AfterSend(e)
                | SendRequestError::TimedOut(e)
                | SendRequestError::Other(e) => e,
            })
    }

    pub(crate) fn send_request_detailed(
        &self,
        mut request: WebSocketRequest,
        extra_cancel: Option<&CancelFlag>,
    ) -> Result<WebSocketResponse, SendRequestError> {
        if self.is_closed() {
            return Err(SendRequestError::NotSent(Error::Transport(
                "connection is closed".into(),
            )));
        }

        let cancel = crate::transport::observed().or_else(|| extra_cancel.cloned());
        if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
            return Err(SendRequestError::Other(Error::Cancelled));
        }

        let _permit = self
            .limiter
            .acquire(cancel.as_ref())
            .map_err(SendRequestError::Other)?;

        let id = match request.id.take() {
            Some(id) => id,
            None => format!(
                "req-{}",
                self.next_request_id.fetch_add(1, Ordering::Relaxed)
            ),
        };
        request.id = Some(id.clone());

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        {
            let mut map = self.pending.lock().unwrap();
            if self.is_closed() {
                return Err(SendRequestError::NotSent(Error::Transport(
                    "connection is closed".into(),
                )));
            }
            map.insert(id.clone(), Some(tx));
        }

        let json = match serde_json::to_string(&request) {
            Ok(json) => json,
            Err(err) => {
                self.pending.lock().unwrap().remove(&id);
                return Err(SendRequestError::Other(Error::Json(err)));
            }
        };
        tracing::trace!(frame = %json, "JMAP WebSocket request frame");
        let size_limit = self.max_size_request.load(Ordering::Acquire);
        if size_limit > 0 && json.len() as u64 > size_limit {
            self.pending.lock().unwrap().remove(&id);
            return Err(SendRequestError::Other(Error::RequestTooLarge {
                size: json.len() as u64,
                limit: size_limit,
            }));
        }
        let start = {
            let mut guard = self.ws.lock().map_err(|_| {
                self.pending.lock().unwrap().remove(&id);
                SendRequestError::NotSent(Error::Transport("websocket lock poisoned".into()))
            })?;
            if !self.is_closed() && self.suspend_watch.was_suspended() {
                tracing::debug!("websocket connection is older than a suspend: closing it");
                self.closed.store(true, Ordering::Release);
                // Wake the reader thread: it ends the other requests of this connection.
                let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
            }
            if self.is_closed() {
                self.pending.lock().unwrap().remove(&id);
                return Err(SendRequestError::NotSent(Error::Transport(
                    "connection is closed".into(),
                )));
            }
            if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                self.pending.lock().unwrap().remove(&id);
                return Err(SendRequestError::Other(Error::Cancelled));
            }
            let start = Instant::now();
            let written_before = guard.get_ref().bytes_written();
            guard.get_mut().bound = Some(IoBound {
                deadline: start + self.timeouts.request,
                cancel: cancel.clone(),
            });
            let sent = guard
                .send(tungstenite::Message::Text(json.into()))
                .and_then(|()| guard.flush());
            guard.get_mut().bound = None;
            let _ = guard
                .get_ref()
                .set_write_timeout(Some(self.timeouts.request));
            if let Err(e) = sent {
                self.pending.lock().unwrap().remove(&id);
                self.closed.store(true, Ordering::Release);
                // Wake the reader thread: it ends the other requests of this connection.
                let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
                // A cancel can also stop the flush after the whole frame went out, so the server can run it.
                if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                    return Err(SendRequestError::Other(Error::Cancelled));
                }
                let written_after = guard.get_ref().bytes_written();
                let err = Error::Transport(format!("failed to send websocket frame: {e}"));
                if written_after == written_before {
                    return Err(SendRequestError::NotSent(err));
                }
                return Err(SendRequestError::AfterSend(err));
            }
            start
        };

        let timeout = self.timeouts.request;
        loop {
            if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                self.abandon(&id);
                return Err(SendRequestError::Other(Error::Cancelled));
            }
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                self.abandon(&id);
                return Err(SendRequestError::TimedOut(Error::Transport(
                    "websocket request timed out".into(),
                )));
            }
            let remaining = (timeout - elapsed).min(Duration::from_millis(50));
            match rx.recv_timeout(remaining) {
                Ok(outcome) => {
                    if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                        return Err(SendRequestError::Other(Error::Cancelled));
                    }
                    match outcome {
                        PendingResponse::Success(resp, raw) => {
                            self.served_response.store(true, Ordering::Release);
                            tracing::trace!(frame = %raw, "JMAP WebSocket response frame");
                            return Ok(resp);
                        }
                        PendingResponse::RequestError(err) => {
                            let mut prob = jmap_proto::error::RequestError::new(err.error_type);
                            if let Some(status) = err.status {
                                prob = prob.with_status(status);
                            }
                            if let Some(detail) = err.detail {
                                prob = prob.with_detail(detail);
                            }
                            prob = prob.with_extra(err.extra);
                            return Err(SendRequestError::Other(Error::Http {
                                status: err.status.unwrap_or(400),
                                problem: Some(prob),
                            }));
                        }
                        PendingResponse::Error(err @ Error::ResponseTooLarge { .. }) => {
                            return Err(SendRequestError::Other(err));
                        }
                        PendingResponse::Error(e) => return Err(SendRequestError::AfterSend(e)),
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    if cancel.as_ref().is_some_and(CancelFlag::is_cancelled) {
                        return Err(SendRequestError::Other(Error::Cancelled));
                    }
                    return Err(SendRequestError::AfterSend(Error::Transport(
                        "connection closed while awaiting response".into(),
                    )));
                }
            }
        }
    }

    /// Invoke JMAP methods using the given capability URIs and await the results.
    pub fn call(
        &self,
        using: impl IntoIterator<Item = impl Into<String>>,
        invocations: impl IntoIterator<Item = Invocation>,
    ) -> Result<Vec<Invocation>, Error> {
        let mut request = WebSocketRequest::new(using);
        for inv in invocations {
            request = request.with_invocation(inv);
        }
        let response = self.send_request(request)?;
        Ok(response.method_responses)
    }

    /// Enable WebSocket push notifications on this connection (RFC 8887 Section 2.3.1).
    pub fn enable_push(
        &self,
        data_types: Option<&[&str]>,
        push_state: Option<&str>,
    ) -> Result<(), Error> {
        let mut enable = serde_json::json!({
            "@type": "WebSocketPushEnable",
        });
        if let Some(types) = data_types {
            enable["dataTypes"] = serde_json::json!(types);
        }
        if let Some(state) = push_state {
            enable["pushState"] = serde_json::json!(state);
        }
        let json = serde_json::to_string(&enable).map_err(Error::Json)?;
        let mut guard = self
            .ws
            .lock()
            .map_err(|_| Error::Transport("websocket lock poisoned".into()))?;
        guard
            .send(tungstenite::Message::Text(json.into()))
            .map_err(|e| Error::Transport(format!("failed to send push enable: {e}")))?;
        let _ = guard.flush();
        Ok(())
    }

    /// Disable WebSocket push notifications on this connection (RFC 8887 Section 2.3.2).
    pub fn disable_push(&self) -> Result<(), Error> {
        let disable = serde_json::json!({
            "@type": "WebSocketPushDisable",
        });
        let json = serde_json::to_string(&disable).map_err(Error::Json)?;
        let mut guard = self
            .ws
            .lock()
            .map_err(|_| Error::Transport("websocket lock poisoned".into()))?;
        guard
            .send(tungstenite::Message::Text(json.into()))
            .map_err(|e| Error::Transport(format!("failed to send push disable: {e}")))?;
        let _ = guard.flush();
        Ok(())
    }

    /// Keeps the id of a sent request whose caller stopped waiting, so a late answer is not misrouted.
    fn abandon(&self, id: &str) {
        let mut map = self.pending.lock().unwrap();
        if map.values().filter(|sender| sender.is_none()).count() >= MAX_ABANDONED {
            map.retain(|_, sender| sender.is_some());
        }
        if let Some(entry) = map.get_mut(id) {
            *entry = None;
        }
    }

    fn drain_pending(&self) {
        let mut map = self.pending.lock().unwrap();
        for sender in map.drain().filter_map(|(_, sender)| sender) {
            let _ = sender.send(PendingResponse::Error(Error::Transport(
                "connection closed".into(),
            )));
        }
    }

    /// Cleanly close the WebSocket connection (RFC 6455 Section 5.5.1).
    pub fn close(&self) -> Result<(), Error> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        self.drain_pending();
        let _ = self.raw_socket.set_write_timeout(Some(CLOSE_WRITE_TIMEOUT));

        let deadline = Instant::now() + CLOSE_LOCK_WAIT;
        loop {
            match self.ws.try_lock() {
                Ok(mut guard) => {
                    if guard.close(Some(normal_close_frame())).is_ok() {
                        let _ = guard.flush();
                    }
                    let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
                    break;
                }
                Err(std::sync::TryLockError::Poisoned(_)) => {
                    let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
                    break;
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
            }
        }
        self.drain_pending();
        Ok(())
    }

    /// Initiate a clean close and observe the server's close handshake response.
    pub fn close_with_outcome(&self) -> Result<CloseHandshakeOutcome, Error> {
        if self.closed.swap(true, Ordering::AcqRel) {
            return Err(Error::Transport("connection is already closed".into()));
        }
        self.drain_pending();
        let mut guard = self
            .ws
            .lock()
            .map_err(|_| Error::Transport("websocket lock poisoned".into()))?;
        guard
            .close(Some(normal_close_frame()))
            .map_err(|e| Error::Transport(format!("failed to send websocket close frame: {e}")))?;
        guard
            .flush()
            .map_err(|e| Error::Transport(format!("failed to flush websocket close frame: {e}")))?;
        let _ = guard
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(2)));

        for _ in 0..8 {
            match guard.read() {
                Ok(tungstenite::Message::Close(frame)) => {
                    let (code, reason) = match frame {
                        Some(f) => (Some(u16::from(f.code)), Some(f.reason.to_string())),
                        None => (None, None),
                    };
                    return Ok(CloseHandshakeOutcome::EchoedClose { code, reason });
                }
                Ok(_) => continue,
                Err(tungstenite::Error::Protocol(
                    tungstenite::error::ProtocolError::ResetWithoutClosingHandshake,
                ))
                | Err(tungstenite::Error::ConnectionClosed) => {
                    return Ok(CloseHandshakeOutcome::EofWithoutCloseFrame);
                }
                Err(tungstenite::Error::Io(ref e))
                    if e.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(CloseHandshakeOutcome::EofWithoutCloseFrame);
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    return Ok(CloseHandshakeOutcome::ResetWithoutCloseFrame);
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Err(Error::Transport(
                        "timed out awaiting websocket close frame".into(),
                    ));
                }
                Err(e) => {
                    return Err(Error::Transport(format!(
                        "websocket close handshake failed: {e}"
                    )));
                }
            }
        }

        Err(Error::Transport(
            "did not receive close frame within 8 inbound frames".into(),
        ))
    }
}

fn normal_close_frame() -> tungstenite::protocol::CloseFrame {
    tungstenite::protocol::CloseFrame {
        code: tungstenite::protocol::frame::coding::CloseCode::Normal,
        reason: "Normal closure".into(),
    }
}

fn classify_handshake_error<S: tungstenite::handshake::HandshakeRole>(
    err: tungstenite::HandshakeError<S>,
) -> WsConnectFailure
where
    tungstenite::HandshakeError<S>: std::fmt::Display,
{
    match err {
        tungstenite::HandshakeError::Failure(tungstenite::Error::Http(resp)) => {
            let status = resp.status().as_u16();
            match status {
                401 => WsConnectFailure::unauthorized(Error::Http {
                    status: 401,
                    problem: None,
                }),
                429 | 500 | 502 | 503 | 504 => WsConnectFailure::transient(Error::Transport(
                    format!("websocket handshake failed: HTTP {status}"),
                )),
                _ => {
                    let reason = format!("HTTP {status}");
                    WsConnectFailure::permanent(
                        reason.clone(),
                        Error::Transport(format!("websocket handshake failed: {reason}")),
                    )
                }
            }
        }
        tungstenite::HandshakeError::Failure(tungstenite::Error::Protocol(proto)) => {
            let reason = format!("protocol error: {proto}");
            WsConnectFailure::permanent(
                reason.clone(),
                Error::Transport(format!("websocket handshake failed: {reason}")),
            )
        }
        other => WsConnectFailure::transient(Error::Transport(format!(
            "websocket handshake failed: {other}"
        ))),
    }
}

/// How long the reader can sleep before [`check_keepalive`] has work.
fn reader_wait(
    keepalive: WebSocketKeepalive,
    last_inbound: Instant,
    ping_sent_at: Option<Instant>,
) -> Duration {
    if keepalive.ping_interval.is_zero() {
        return READER_MAX_WAIT;
    }
    let left = match ping_sent_at {
        Some(sent) => keepalive.ping_timeout.saturating_sub(sent.elapsed()),
        None => keepalive
            .ping_interval
            .saturating_sub(last_inbound.elapsed()),
    };
    // The lower limit is for a ping that waits for the socket lock of a writer.
    left.clamp(READER_POLL, READER_MAX_WAIT)
}

#[allow(clippy::too_many_arguments)]
fn check_keepalive(
    r_ws: &Mutex<tungstenite::WebSocket<CountingWsStream>>,
    raw_socket: &TcpStream,
    r_closed: &AtomicBool,
    keepalive: WebSocketKeepalive,
    normal_write_timeout: Duration,
    last_inbound: Instant,
    ping_sent_at: &mut Option<Instant>,
    ping_seq: &mut u64,
) -> bool {
    if keepalive.ping_interval.is_zero() || r_closed.load(Ordering::Acquire) {
        return true;
    }
    let now = Instant::now();
    if let Some(sent) = *ping_sent_at {
        if now.duration_since(sent) >= keepalive.ping_timeout {
            tracing::debug!(
                ping_timeout_ms = keepalive.ping_timeout.as_millis() as u64,
                "websocket ping timeout: closing dead connection"
            );
            r_closed.store(true, Ordering::Release);
            let _ = raw_socket.shutdown(std::net::Shutdown::Both);
            return false;
        }
        return true;
    }
    if now.duration_since(last_inbound) < keepalive.ping_interval {
        return true;
    }
    let Ok(mut guard) = r_ws.try_lock() else {
        return true;
    };
    if r_closed.load(Ordering::Acquire) {
        return false;
    }
    let ping_write_timeout = keepalive
        .ping_timeout
        .clamp(Duration::from_millis(50), Duration::from_secs(5));
    let _ = raw_socket.set_write_timeout(Some(ping_write_timeout));
    let payload = ping_seq.to_be_bytes().to_vec();
    let send_res = guard
        .send(tungstenite::Message::Ping(payload.into()))
        .and_then(|()| guard.flush());
    let _ = raw_socket.set_write_timeout(Some(normal_write_timeout));
    match send_res {
        Ok(()) => {
            *ping_seq = ping_seq.wrapping_add(1);
            *ping_sent_at = Some(Instant::now());
            true
        }
        Err(e) => {
            tracing::debug!(error = %e, "websocket keepalive ping failed: closing dead connection");
            r_closed.store(true, Ordering::Release);
            let _ = raw_socket.shutdown(std::net::Shutdown::Both);
            false
        }
    }
}

impl Drop for WebSocketConnection {
    fn drop(&mut self) {
        let _ = self.close();
        // `close` does nothing on a closed connection, and the reader can still sleep.
        let _ = self.raw_socket.shutdown(std::net::Shutdown::Both);
        if let Some(handle) = self.reader_handle.take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

/// Parsed URL components for opening an RFC 8887 WebSocket connection.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct ParsedWsUrl {
    /// Whether the URL specifies TLS (`wss://`).
    pub is_tls: bool,
    /// Host name or IP address.
    pub host: String,
    /// Resolved or default port number.
    pub port: u16,
    /// Target dial string formatted as `host:port` or `[ipv6]:port`.
    pub dial: String,
}

/// Parse a WebSocket URL (`ws://` or `wss://`) into its host, port, TLS mode, and dial string.
#[doc(hidden)]
pub fn parse_websocket_url(url: &str) -> Result<ParsedWsUrl, Error> {
    let (is_tls, rest) = if let Some(stripped) = url.strip_prefix("wss://") {
        (true, stripped)
    } else if let Some(stripped) = url.strip_prefix("ws://") {
        (false, stripped)
    } else {
        return Err(Error::Transport(format!(
            "invalid websocket scheme in URL: {url}"
        )));
    };

    let authority = match rest.find(['/', '?', '#']) {
        Some(pos) => &rest[..pos],
        None => rest,
    };

    let (host, port) = if authority.starts_with('[') {
        let closing = authority
            .find(']')
            .ok_or_else(|| Error::Transport("unclosed IPv6 bracket in URL".into()))?;
        let host = &authority[1..closing];
        let after_bracket = &authority[closing + 1..];
        let port = if let Some(p) = after_bracket.strip_prefix(':') {
            p.parse::<u16>()
                .map_err(|e| Error::Transport(format!("invalid port: {e}")))?
        } else if after_bracket.is_empty() {
            if is_tls { 443 } else { 80 }
        } else {
            return Err(Error::Transport(format!(
                "invalid characters after IPv6 bracket in URL: {url}"
            )));
        };
        (host.to_owned(), port)
    } else if let Some((h, p)) = authority.split_once(':') {
        let port = p
            .parse::<u16>()
            .map_err(|e| Error::Transport(format!("invalid port: {e}")))?;
        (h.to_owned(), port)
    } else {
        let port = if is_tls { 443 } else { 80 };
        (authority.to_owned(), port)
    };

    if host.is_empty() {
        return Err(Error::Transport(format!(
            "missing host in websocket URL: {url}"
        )));
    }

    let dial = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    Ok(ParsedWsUrl {
        is_tls,
        host,
        port,
        dial,
    })
}

/// Convert a WebSocket URL to its HTTP/HTTPS equivalent URL.
#[doc(hidden)]
pub fn to_http_equivalent_url(ws_url: &str) -> String {
    if let Some(rest) = ws_url.strip_prefix("wss://") {
        format!("https://{rest}")
    } else if let Some(rest) = ws_url.strip_prefix("ws://") {
        format!("http://{rest}")
    } else {
        ws_url.to_owned()
    }
}

/// Rebase a WebSocket URL against an origin host/scheme.
#[doc(hidden)]
pub fn rebase_websocket_url(url: &str, origin: &str) -> String {
    let http_equiv = to_http_equivalent_url(url);
    let rebased_http = crate::url::rebase_origin(&http_equiv, origin);
    if let Some(rest) = rebased_http.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = rebased_http.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        rebased_http
    }
}

/// Timeouts and timing configuration for a [`WebSocketPushSubscription`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketPushTimeouts {
    /// Maximum duration allowed for the initial TCP connection and TLS/WS handshake.
    pub connect: Duration,
    /// Interval between keep-alive Ping control frames sent to the server.
    pub ping_interval: Duration,
    /// Maximum duration to await server activity after a Ping before considering the connection dead.
    pub ping_timeout: Duration,
    /// Initial reconnect backoff delay.
    pub initial_backoff: Duration,
    /// Maximum reconnect backoff delay.
    pub max_backoff: Duration,
}

impl Default for WebSocketPushTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            ping_interval: Duration::from_secs(30),
            ping_timeout: Duration::from_secs(10),
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(30),
        }
    }
}

/// An item received over a [`WebSocketPushSubscription`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum WebSocketPushItem {
    /// A parsed state change event pushed by the server.
    State {
        /// The parsed StateChange notification.
        change: StateChange,
        /// The raw frame text, for a trace log where the frame is consumed.
        raw: String,
    },
    /// The connection dropped and was re-established.
    Reconnected {
        /// The last pushState seen before reconnection, if any.
        push_state: Option<String>,
        /// The total number of successful reconnections so far.
        reconnect_count: u64,
    },
    /// The first connection attempt gave a socket, and the client sent
    /// `WebSocketPushEnable` on it. The server sends no `StateChange` for a
    /// change from before this item.
    Connected,
    /// The closure of [`WebSocketPushSubscription::canceller`] cancelled the subscription.
    Cancelled,
}

/// Internal handles bundled together across reconnect attempts.
struct PushConnectionContext {
    socket: Arc<Mutex<Option<TcpStream>>>,
    push_state_slot: Arc<Mutex<Option<String>>>,
    reconnect_count: Arc<AtomicU64>,
}

/// A long-lived RFC 8887 WebSocket push subscription on a dedicated reader thread.
pub struct WebSocketPushSubscription {
    receiver: Receiver<WebSocketPushItem>,
    sender: Sender<WebSocketPushItem>,
    cancel: CancelFlag,
    socket: Arc<Mutex<Option<TcpStream>>>,
    handle: Option<JoinHandle<()>>,
    headers: SharedHeaders,
    push_state: Arc<Mutex<Option<String>>>,
    reconnect_count: Arc<AtomicU64>,
}

impl std::fmt::Debug for WebSocketPushSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocketPushSubscription")
            .field("reconnect_count", &self.reconnect_count())
            .field("push_state", &self.push_state())
            .finish_non_exhaustive()
    }
}

impl WebSocketPushSubscription {
    /// Start listening for push notifications on the WebSocket endpoint advertised by `client` with default limits.
    pub fn start(
        client: &Client,
        types: &[&str],
        timeouts: WebSocketPushTimeouts,
    ) -> Result<Self, Error> {
        Self::start_with_limits(client, types, timeouts, WebSocketLimits::default())
    }

    /// Start listening for push notifications on the WebSocket endpoint advertised by `client` with explicit timeouts and limits.
    pub fn start_with_limits(
        client: &Client,
        types: &[&str],
        timeouts: WebSocketPushTimeouts,
        limits: WebSocketLimits,
    ) -> Result<Self, Error> {
        if client.is_websocket_disabled() {
            return Err(Error::Protocol(
                "websocket transport is disabled on this client".into(),
            ));
        }

        let session = client.session();
        let capability = session
            .capabilities
            .get(jmap_proto::session::CAPABILITY_WEBSOCKET)
            .ok_or_else(|| {
                Error::Protocol("session does not advertise websocket capability".into())
            })?;

        let raw_url = capability
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                Error::Protocol("websocket capability is missing a non-empty url".into())
            })?;

        let supports_push = capability
            .get("supportsPush")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        if !supports_push {
            return Err(Error::Protocol(
                "websocket capability does not advertise push support".into(),
            ));
        }

        let url = if let Some(origin) = client.rebase_origin() {
            rebase_websocket_url(raw_url, origin)
        } else {
            raw_url.to_owned()
        };

        let _ = parse_websocket_url(&url)?;
        let _ = tungstenite::http::Uri::try_from(&url)
            .map_err(|e| Error::Transport(format!("invalid websocket uri: {e}")))?;

        let http_equivalent = to_http_equivalent_url(&url);
        let may_carry =
            crate::url::may_carry_push_credentials(client.session_url(), &http_equivalent);

        let mut headers = Vec::new();
        if may_carry && let Some(auth) = client.authorization_header() {
            headers.push(("Authorization".to_string(), auth));
        }

        let data_types = if types.is_empty() {
            None
        } else {
            Some(types.iter().map(|s| (*s).to_string()).collect())
        };

        let (sender, receiver) = std::sync::mpsc::channel();
        let thread_sender = sender.clone();
        let socket = Arc::new(Mutex::new(None));
        let push_state = Arc::new(Mutex::new(None));
        let reconnect_count = Arc::new(AtomicU64::new(0));
        let cancel = CancelFlag::default();
        let shared_headers = SharedHeaders::new(headers);

        let ctx = PushConnectionContext {
            socket: Arc::clone(&socket),
            push_state_slot: Arc::clone(&push_state),
            reconnect_count: Arc::clone(&reconnect_count),
        };

        let thread_cancel = cancel.clone();
        let thread_headers = shared_headers.clone();
        let loop_config = PushLoopConfig {
            url,
            data_types,
            headers: thread_headers,
            cancel: thread_cancel,
            sender: thread_sender,
            ctx,
            timeouts,
            limits,
            roots: client.root_certificates().clone(),
        };
        let handle = thread::spawn(move || {
            run_push_loop(loop_config);
        });

        Ok(Self {
            receiver,
            sender,
            cancel,
            socket,
            handle: Some(handle),
            headers: shared_headers,
            push_state,
            reconnect_count,
        })
    }

    /// Block until a [`StateChange`] arrives or `timeout` elapses.
    ///
    /// If a reconnection occurs while waiting, this method continues waiting
    /// for a [`StateChange`] until `timeout` expires.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<StateChange> {
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline - now;
            match self.recv_item_timeout(remaining)? {
                WebSocketPushItem::State { change, .. } => return Some(change),
                WebSocketPushItem::Cancelled => return None,
                WebSocketPushItem::Reconnected { .. } | WebSocketPushItem::Connected => continue,
            }
        }
    }

    /// Block until a [`WebSocketPushItem`] arrives or `timeout` elapses.
    ///
    /// Traces the raw frame text of a `State` item here, on the caller's
    /// thread, at the point the frame leaves the push channel.
    pub fn recv_item_timeout(&self, timeout: Duration) -> Option<WebSocketPushItem> {
        let item = self.receiver.recv_timeout(timeout).ok()?;
        if let WebSocketPushItem::State { ref raw, .. } = item {
            tracing::trace!(frame = %raw, "JMAP WebSocket push StateChange frame");
        }
        Some(item)
    }

    /// Return the last pushState received from the server, if any.
    pub fn push_state(&self) -> Option<String> {
        self.push_state
            .lock()
            .expect("push state lock poisoned")
            .clone()
    }

    /// Return the total number of successful reconnections so far.
    pub fn reconnect_count(&self) -> u64 {
        self.reconnect_count.load(Ordering::SeqCst)
    }

    /// Drop the active connection from the client side by shutting down
    /// the socket, without cancelling the subscription.
    pub fn drop_connection(&self) {
        if let Some(stream) = self.socket.lock().expect("socket lock poisoned").as_ref() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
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
    /// socket, and wakes its receiver, which then gets [`WebSocketPushItem::Cancelled`].
    /// [`stop`](Self::stop) or a drop ends the reader thread.
    pub fn canceller(&self) -> impl Fn() + Send + Sync + 'static {
        let cancel = self.cancel.clone();
        let socket = Arc::clone(&self.socket);
        let sender = self.sender.clone();
        move || {
            cancel.cancel();
            if let Some(stream) = socket.lock().expect("socket lock poisoned").as_ref() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            let _ = sender.send(WebSocketPushItem::Cancelled);
        }
    }

    /// Return the shared header map applied to future reconnect attempts.
    pub fn shared_headers(&self) -> SharedHeaders {
        self.headers.clone()
    }

    /// Return a closure that shuts down the active TCP socket without
    /// cancelling the subscription.
    pub fn connection_dropper(&self) -> impl Fn() + Send + Sync + 'static {
        let socket = Arc::clone(&self.socket);
        move || {
            if let Some(stream) = socket.lock().expect("socket lock poisoned").as_ref() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
    }

    /// Replace headers sent on future reconnect attempts.
    pub fn set_headers(&self, headers: Vec<(String, String)>) {
        self.headers.set(headers);
    }

    /// Stop listening and join the background thread.
    pub fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(stream) = self.socket.lock().expect("socket lock poisoned").take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WebSocketPushSubscription {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sleep_cancellable(duration: Duration, cancel: &CancelFlag) {
    let _ = cancel.wait_timeout(duration);
}

struct PushLoopConfig {
    url: String,
    data_types: Option<Vec<String>>,
    headers: SharedHeaders,
    cancel: CancelFlag,
    sender: Sender<WebSocketPushItem>,
    ctx: PushConnectionContext,
    timeouts: WebSocketPushTimeouts,
    limits: WebSocketLimits,
    roots: RootCertificates,
}

struct PushStreamConfig<'a> {
    url: &'a str,
    data_types: Option<&'a [String]>,
    push_state: Option<&'a str>,
    headers: &'a [(String, String)],
    timeouts: WebSocketPushTimeouts,
    limits: WebSocketLimits,
    roots: &'a RootCertificates,
}

fn run_push_loop(cfg: PushLoopConfig) {
    let mut backoff = cfg.timeouts.initial_backoff;
    let mut connection_attempts: u64 = 0;
    while !cfg.cancel.is_cancelled() {
        let is_reconnect = connection_attempts > 0;
        let push_state = cfg.ctx.push_state_slot.lock().unwrap().clone();
        let headers_snapshot = cfg.headers.snapshot();
        let config = PushStreamConfig {
            url: &cfg.url,
            data_types: cfg.data_types.as_deref(),
            push_state: push_state.as_deref(),
            headers: &headers_snapshot,
            timeouts: cfg.timeouts,
            limits: cfg.limits,
            roots: &cfg.roots,
        };
        let started = Instant::now();
        match connect_and_stream_push(config, &cfg.cancel, &cfg.sender, &cfg.ctx, is_reconnect) {
            // Only a connection that lived for the longest backoff resets it.
            Ok(()) if started.elapsed() >= cfg.timeouts.max_backoff => {
                backoff = cfg.timeouts.initial_backoff;
            }
            Ok(()) => {
                tracing::debug!(url = %crate::url::redact_url(&cfg.url), "websocket push stream ended at once")
            }
            Err(error) => {
                tracing::debug!(%error, url = %crate::url::redact_url(&cfg.url), "websocket push connection ended");
            }
        }
        connection_attempts += 1;
        *cfg.ctx.socket.lock().unwrap() = None;
        if cfg.cancel.is_cancelled() {
            break;
        }
        let jittered = crate::apply_jitter(backoff);
        sleep_cancellable(jittered, &cfg.cancel);
        backoff = crate::next_backoff(backoff, cfg.timeouts.max_backoff);
    }
}

fn connect_and_stream_push(
    config: PushStreamConfig<'_>,
    cancel: &CancelFlag,
    sender: &Sender<WebSocketPushItem>,
    ctx: &PushConnectionContext,
    is_reconnect: bool,
) -> Result<(), Error> {
    let deadline = Instant::now() + config.timeouts.connect;
    let parsed = parse_websocket_url(config.url)?;

    let mut connected_stream = None;
    let mut last_error = None;
    let addrs = match host_lookup::resolve(&parsed.dial, deadline, &|| cancel.is_cancelled()) {
        Ok(addrs) => addrs,
        Err(LookupError::Cancelled) => return Ok(()),
        Err(LookupError::Failed(msg)) => return Err(Error::Unreachable(msg)),
    };
    for addr in addrs {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(s) => {
                connected_stream = Some(s);
                break;
            }
            Err(e) => {
                last_error = Some(e);
            }
        }
    }

    let tcp_stream = connected_stream.ok_or_else(|| {
        let msg = last_error
            .map(|e| e.to_string())
            .unwrap_or_else(|| format!("could not connect to {}", parsed.dial));
        Error::Unreachable(msg)
    })?;

    *ctx.socket.lock().unwrap() = Some(
        tcp_stream
            .try_clone()
            .map_err(|e| Error::Transport(e.to_string()))?,
    );
    if cancel.is_cancelled() {
        return Ok(());
    }

    let ws_stream = if parsed.is_tls {
        let server_name = ServerName::try_from(parsed.host.clone()).map_err(|e| {
            Error::Transport(format!("invalid TLS server name {}: {e}", parsed.host))
        })?;
        let conn = ClientConnection::new(config.roots.client_config(), server_name)
            .map_err(|e| Error::Transport(format!("tls setup failed: {e}")))?;
        WsStream::Tls(Box::new(StreamOwned::new(conn, tcp_stream)))
    } else {
        WsStream::Plain(tcp_stream)
    };

    let req_uri = tungstenite::http::Uri::try_from(config.url)
        .map_err(|e| Error::Transport(format!("invalid websocket uri: {e}")))?;

    let mut builder = tungstenite::ClientRequestBuilder::new(req_uri)
        .with_sub_protocol(jmap_proto::websocket::SUBPROTOCOL);

    for (name, value) in config.headers {
        builder = builder.with_header(name.as_str(), value.as_str());
    }

    let ws_config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(config.limits.max_message_size))
        .max_frame_size(Some(config.limits.max_frame_size));

    let mut stream = CountingWsStream::new(ws_stream);
    stream.bound = Some(IoBound {
        deadline,
        cancel: Some(cancel.clone()),
    });
    let handshake = tungstenite::client::client_with_config(builder, stream, Some(ws_config));
    if cancel.is_cancelled() {
        return Ok(());
    }
    let (mut ws, response) =
        handshake.map_err(|e| Error::Transport(format!("websocket handshake failed: {e}")))?;
    ws.get_mut().bound = None;

    let negotiated = response
        .headers()
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    if negotiated != Some(jmap_proto::websocket::SUBPROTOCOL) {
        let got = negotiated.unwrap_or("<none>");
        let _ = ws.close(None);
        let _ = ws.flush();
        return Err(Error::Protocol(format!(
            "websocket server negotiated unexpected subprotocol: {got}"
        )));
    }

    let _ = ws.get_ref().set_read_timeout(Some(READER_POLL));
    // The handshake left its last short slice as the write timeout.
    let _ = ws
        .get_ref()
        .set_write_timeout(Some(config.timeouts.connect));

    if is_reconnect {
        let count = ctx.reconnect_count.fetch_add(1, Ordering::SeqCst) + 1;
        let last_state = ctx.push_state_slot.lock().unwrap().clone();
        let _ = sender.send(WebSocketPushItem::Reconnected {
            push_state: last_state,
            reconnect_count: count,
        });
    }

    // Send WebSocketPushEnable frame
    let mut enable = serde_json::json!({
        "@type": "WebSocketPushEnable",
    });
    if let Some(types) = config.data_types {
        enable["dataTypes"] = serde_json::json!(types);
    }
    if let Some(state) = config.push_state {
        enable["pushState"] = serde_json::json!(state);
    }
    let json_str = serde_json::to_string(&enable).map_err(Error::Json)?;
    ws.send(tungstenite::Message::Text(json_str.into()))
        .map_err(|e| Error::Transport(format!("failed to send push enable: {e}")))?;
    if !is_reconnect {
        // Send this after the enable frame: before it, the server pushes nothing.
        let _ = sender.send(WebSocketPushItem::Connected);
    }

    let mut last_ping = Instant::now();
    let mut ping_in_flight: Option<Instant> = None;

    while !cancel.is_cancelled() {
        let read_result = ws.read();
        match read_result {
            Ok(msg) => match parse_inbound_message(&msg) {
                InboundFrameAction::StateChange {
                    state_change,
                    push_state,
                    raw,
                } => {
                    ping_in_flight = None;
                    if let Some(new_state) = push_state {
                        *ctx.push_state_slot.lock().unwrap() = Some(new_state);
                    }
                    if sender
                        .send(WebSocketPushItem::State {
                            change: state_change,
                            raw,
                        })
                        .is_err()
                    {
                        return Ok(());
                    }
                }
                InboundFrameAction::Pong(_) => {
                    ping_in_flight = None;
                }
                InboundFrameAction::Ping(payload) => {
                    let _ = ws.send(tungstenite::Message::Pong(payload.into()));
                    let _ = ws.flush();
                }
                InboundFrameAction::Close(_) => {
                    return Ok(());
                }
                InboundFrameAction::Response { .. }
                | InboundFrameAction::RequestError { .. }
                | InboundFrameAction::Ignored => {}
            },
            Err(tungstenite::Error::Io(ref e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                let now = Instant::now();
                if let Some(sent) = ping_in_flight {
                    if now.duration_since(sent) > config.timeouts.ping_timeout {
                        return Err(Error::Transport("ping timeout: dead connection".into()));
                    }
                } else if now.duration_since(last_ping) >= config.timeouts.ping_interval {
                    if let Err(e) = ws.send(tungstenite::Message::Ping(vec![1, 2, 3, 4].into())) {
                        return Err(Error::Transport(format!("failed to send ping: {e}")));
                    }
                    let _ = ws.flush();
                    last_ping = now;
                    ping_in_flight = Some(now);
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => {
                return Err(Error::Transport(format!("websocket read error: {e}")));
            }
        }
    }

    let _ = ws.close(Some(normal_close_frame()));
    let _ = ws.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    #[test]
    fn the_uptime_is_the_first_field_in_seconds() {
        assert_eq!(
            parse_uptime("221304.65 851234.10\n"),
            Some(Duration::from_millis(221_304_650))
        );
        for text in ["", "up 3 days", "-1.00 2.00", "NaN 1.00"] {
            assert_eq!(parse_uptime(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_clock_with_suspends_can_be_read_here() {
        assert!(time_with_suspend().is_some());
        assert!(!SuspendWatch::new().was_suspended());
    }

    #[test]
    fn counting_ws_stream_tracks_bytes_written_and_unchanged_on_closed_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().unwrap();
        let (srv_done_tx, srv_done_rx) = mpsc::channel();
        let server_thread = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut accepted = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "accept timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            let _ = accepted.set_nonblocking(false);
            let _ = accepted.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = [0u8; 16];
            let _ = accepted.read(&mut buf);
            drop(accepted);
            let _ = srv_done_tx.send(());
        });

        let client = TcpStream::connect(addr).expect("connect");
        let mut counting = CountingWsStream::new(WsStream::Plain(client));
        assert_eq!(counting.bytes_written(), 0);

        let n = counting.write(b"hello").expect("write to live peer");
        assert_eq!(n, 5);
        assert_eq!(counting.bytes_written(), 5);

        srv_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server thread finished");
        server_thread.join().unwrap();

        // Once the socket is shut down for writes, a write error leaves bytes_written unchanged.
        if let WsStream::Plain(ref raw) = counting.inner {
            let _ = raw.shutdown(std::net::Shutdown::Write);
        }
        let before = counting.bytes_written();
        let err = counting.write(b"after-shutdown");
        assert!(err.is_err());
        assert_eq!(
            counting.bytes_written(),
            before,
            "failed write with zero bytes accepted must keep bytes_written unchanged"
        );
    }

    #[test]
    fn dropping_connection_from_on_close_does_not_self_join_panic() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().unwrap();
        let (close_srv_tx, close_srv_rx) = mpsc::channel();
        let (srv_done_tx, srv_done_rx) = mpsc::channel();

        let server_thread = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let stream = loop {
                match listener.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "accept timed out");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            let _ = stream.set_nonblocking(false);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            #[allow(clippy::result_large_err)]
            let mut ws = tungstenite::accept_hdr(
                stream,
                |_req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                },
            )
            .expect("ws accept");
            let _ = close_srv_rx.recv_timeout(Duration::from_secs(5));
            let _ = ws.close(None);
            drop(ws);
            let _ = srv_done_tx.send(());
        });

        let slot: Arc<Mutex<Option<Arc<WebSocketConnection>>>> = Arc::new(Mutex::new(None));
        let slot_cb = Arc::clone(&slot);
        let (done_tx, done_rx) = mpsc::channel();

        let conn = WebSocketConnection::connect_with_params(WebSocketConnectParams {
            url: format!("ws://{addr}/jmap/ws"),
            supports_push: false,
            auth_header: None,
            limiter: Arc::new(ConcurrencyLimiter::new(None)),
            max_size_request: Arc::new(AtomicU64::new(0)),
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(2),
            },
            keepalive: WebSocketKeepalive::default(),
            limits: WebSocketLimits::default(),
            on_state_change: None,
            cancel: None,
            on_close: Some(Arc::new(move || {
                let owned = slot_cb.lock().unwrap().take();
                // Dropping the last Arc on the reader thread must not call
                // JoinHandle::join on itself (EDEADLK panic).
                drop(owned);
                let _ = done_tx.send(());
            })),
            roots: RootCertificates::default(),
        })
        .map_err(WsConnectFailure::into_error)
        .expect("connect websocket");

        *slot.lock().unwrap() = Some(Arc::new(conn));
        let _ = close_srv_tx.send(());

        done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("on_close must drop WebSocketConnection cleanly without self-join panic");
        srv_done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server thread finished");
        server_thread.join().unwrap();
    }

    #[test]
    fn a_request_write_restores_the_socket_timeouts() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server_thread = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            #[allow(clippy::result_large_err)]
            let mut ws = tungstenite::accept_hdr(
                stream,
                |_req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                },
            )
            .expect("ws accept");
            // Read the request and never answer it.
            let _ = ws.read();
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
        });

        let request_timeout = Duration::from_millis(300);
        let conn = WebSocketConnection::connect_with_params(WebSocketConnectParams {
            url: format!("ws://{addr}/jmap/ws"),
            supports_push: false,
            auth_header: None,
            limiter: Arc::new(ConcurrencyLimiter::new(None)),
            max_size_request: Arc::new(AtomicU64::new(0)),
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: request_timeout,
            },
            keepalive: WebSocketKeepalive::default(),
            limits: WebSocketLimits::default(),
            on_state_change: None,
            cancel: None,
            on_close: None,
            roots: RootCertificates::default(),
        })
        .map_err(WsConnectFailure::into_error)
        .expect("connect websocket");

        let request = WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
        let result = conn.send_request_detailed(request, None);
        assert!(
            matches!(result, Err(SendRequestError::TimedOut(_))),
            "a request with no answer must time out after the write"
        );
        assert!(!conn.is_closed(), "a timed out answer keeps the socket");
        assert_eq!(
            conn.raw_socket.write_timeout().unwrap(),
            Some(request_timeout)
        );
        let _ = done_tx.send(());
        drop(conn);
        server_thread.join().unwrap();
    }

    #[test]
    fn a_late_error_with_no_id_does_not_fail_the_next_request() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let (timed_out_tx, timed_out_rx) = mpsc::channel::<()>();
        let server_thread = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            #[allow(clippy::result_large_err)]
            let mut ws = tungstenite::accept_hdr(
                stream,
                |_req: &tungstenite::handshake::server::Request,
                 mut resp: tungstenite::handshake::server::Response| {
                    resp.headers_mut().insert(
                        "Sec-WebSocket-Protocol",
                        tungstenite::http::HeaderValue::from_static("jmap"),
                    );
                    Ok(resp)
                },
            )
            .expect("ws accept");
            // The first request gets no answer until it timed out.
            let _ = ws.read();
            let _ = timed_out_rx.recv_timeout(Duration::from_secs(5));
            let second = ws.read().expect("second request");
            let second: serde_json::Value =
                serde_json::from_str(second.to_text().unwrap()).unwrap();
            let late = r#"{"@type":"RequestError","type":"urn:ietf:params:jmap:error:limit","status":400}"#;
            ws.send(tungstenite::Message::Text(late.into())).unwrap();
            let answer = serde_json::json!({
                "@type": "Response",
                "id": second["id"],
                "methodResponses": [],
            });
            ws.send(tungstenite::Message::Text(answer.to_string().into()))
                .unwrap();
            let _ = ws.read();
        });

        let conn = WebSocketConnection::connect_with_params(WebSocketConnectParams {
            url: format!("ws://{addr}/jmap/ws"),
            supports_push: false,
            auth_header: None,
            limiter: Arc::new(ConcurrencyLimiter::new(None)),
            max_size_request: Arc::new(AtomicU64::new(0)),
            timeouts: WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_millis(500),
            },
            keepalive: WebSocketKeepalive::default(),
            limits: WebSocketLimits::default(),
            on_state_change: None,
            cancel: None,
            on_close: None,
            roots: RootCertificates::default(),
        })
        .map_err(WsConnectFailure::into_error)
        .expect("connect websocket");

        let first =
            conn.send_request_detailed(WebSocketRequest::new(["urn:ietf:params:jmap:core"]), None);
        assert!(matches!(first, Err(SendRequestError::TimedOut(_))));
        let _ = timed_out_tx.send(());
        let second =
            conn.send_request_detailed(WebSocketRequest::new(["urn:ietf:params:jmap:core"]), None);
        assert!(
            second.is_ok(),
            "the error with no id may be the late one of the first request"
        );
        {
            let mut map = conn.pending.lock().unwrap();
            for n in 0..MAX_ABANDONED {
                map.insert(format!("old-{n}"), None);
            }
            let (tx, _rx) = mpsc::sync_channel(1);
            map.insert("live".into(), Some(tx));
        }
        conn.abandon("live");
        assert_eq!(
            conn.pending.lock().unwrap().len(),
            1,
            "the abandoned ids are capped"
        );
        drop(conn);
        server_thread.join().unwrap();
    }

    fn stalled_lookup_params(
        connect: Duration,
        cancel: Option<CancelFlag>,
    ) -> WebSocketConnectParams {
        WebSocketConnectParams {
            url: format!(
                "ws://{}:443/jmap/ws",
                crate::host_lookup::tests::STALLED_HOST
            ),
            supports_push: false,
            auth_header: None,
            limiter: Arc::new(ConcurrencyLimiter::new(None)),
            max_size_request: Arc::new(AtomicU64::new(0)),
            timeouts: WebSocketTimeouts {
                connect,
                request: connect,
            },
            keepalive: WebSocketKeepalive::default(),
            limits: WebSocketLimits::default(),
            on_state_change: None,
            on_close: None,
            cancel,
            roots: RootCertificates::default(),
        }
    }

    #[test]
    fn a_stalled_host_lookup_ends_at_the_connect_timeout() {
        let start = Instant::now();
        let result = WebSocketConnection::connect_with_params(stalled_lookup_params(
            Duration::from_millis(300),
            None,
        ));
        let elapsed = start.elapsed();
        assert!(
            matches!(result, Err(WsConnectFailure::Transient(_))),
            "a lookup that does not end must fail the connect"
        );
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
        let result = WebSocketConnection::connect_with_params(stalled_lookup_params(
            Duration::from_secs(10),
            Some(flag),
        ));
        let elapsed = start.elapsed();
        assert!(
            matches!(result, Err(WsConnectFailure::Cancelled)),
            "the cancel must end the connect"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the cancel came at 100 ms, the connect took {elapsed:?}"
        );
    }

    #[test]
    fn a_stalled_host_lookup_ends_the_push_connect_at_the_connect_timeout() {
        let url = format!(
            "ws://{}:443/jmap/ws",
            crate::host_lookup::tests::STALLED_HOST
        );
        let config = PushStreamConfig {
            url: &url,
            data_types: None,
            push_state: None,
            headers: &[],
            timeouts: WebSocketPushTimeouts {
                connect: Duration::from_millis(300),
                ..WebSocketPushTimeouts::default()
            },
            limits: WebSocketLimits::default(),
            roots: &RootCertificates::default(),
        };
        let ctx = PushConnectionContext {
            socket: Arc::new(Mutex::new(None)),
            push_state_slot: Arc::new(Mutex::new(None)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
        };
        let (sender, _receiver) = mpsc::channel();
        let start = Instant::now();
        let result = connect_and_stream_push(config, &CancelFlag::new(), &sender, &ctx, false);
        let elapsed = start.elapsed();
        assert!(
            matches!(result, Err(Error::Unreachable(_))),
            "got {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "the connect timeout is 300 ms, the push connect took {elapsed:?}"
        );
    }

    fn accept_jmap_ws(stream: TcpStream) -> tungstenite::WebSocket<TcpStream> {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        #[allow(clippy::result_large_err)]
        tungstenite::accept_hdr(
            stream,
            |_req: &tungstenite::handshake::server::Request,
             mut resp: tungstenite::handshake::server::Response| {
                resp.headers_mut().insert(
                    "Sec-WebSocket-Protocol",
                    tungstenite::http::HeaderValue::from_static("jmap"),
                );
                Ok(resp)
            },
        )
        .expect("ws accept")
    }

    fn connect_plain_test_ws(
        addr: std::net::SocketAddr,
        timeouts: WebSocketTimeouts,
        keepalive: WebSocketKeepalive,
    ) -> WebSocketConnection {
        WebSocketConnection::connect_with_params(WebSocketConnectParams {
            url: format!("ws://{addr}/jmap/ws"),
            supports_push: true,
            auth_header: None,
            limiter: Arc::new(ConcurrencyLimiter::new(None)),
            max_size_request: Arc::new(AtomicU64::new(0)),
            timeouts,
            keepalive,
            limits: WebSocketLimits::default(),
            on_state_change: None,
            on_close: None,
            cancel: None,
            roots: RootCertificates::default(),
        })
        .map_err(WsConnectFailure::into_error)
        .expect("connect websocket")
    }

    #[test]
    fn keepalive_disabled_sends_no_ping_and_pong_keeps_connection_alive() {
        // 1. ping_interval == ZERO disables client-initiated pings.
        let listener_off = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_off = listener_off.local_addr().unwrap();
        let (saw_ping_tx, saw_ping_rx) = mpsc::channel::<bool>();
        let server_off = thread::spawn(move || {
            let (stream, _) = listener_off.accept().expect("accept");
            let mut ws = accept_jmap_ws(stream);
            let _ = ws
                .get_ref()
                .set_read_timeout(Some(Duration::from_millis(120)));
            let saw_ping = matches!(ws.read(), Ok(tungstenite::Message::Ping(_)));
            let _ = saw_ping_tx.send(saw_ping);
        });

        let conn_off = connect_plain_test_ws(
            addr_off,
            WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(2),
            },
            WebSocketKeepalive {
                ping_interval: Duration::ZERO,
                ping_timeout: Duration::from_millis(50),
            },
        );
        assert!(
            !saw_ping_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("server check"),
            "ping_interval == ZERO must send no Ping frames"
        );
        drop(conn_off);
        server_off.join().unwrap();

        // 2. Answering client keepalive Pings with Pong resets ping_sent_at and keeps the socket open.
        let listener_on = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_on = listener_on.local_addr().unwrap();
        let (pongs_tx, pongs_rx) = mpsc::channel::<usize>();
        let server_on = thread::spawn(move || {
            let (stream, _) = listener_on.accept().expect("accept");
            let mut ws = accept_jmap_ws(stream);
            let _ = ws.get_ref().set_read_timeout(Some(Duration::from_secs(2)));
            let mut replied = 0usize;
            loop {
                match ws.read() {
                    Ok(tungstenite::Message::Ping(payload)) => {
                        ws.send(tungstenite::Message::Pong(payload)).unwrap();
                        ws.flush().unwrap();
                        replied += 1;
                        if replied == 3 {
                            let _ = pongs_tx.send(replied);
                        }
                    }
                    Ok(tungstenite::Message::Close(_)) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });

        let conn_on = connect_plain_test_ws(
            addr_on,
            WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(2),
            },
            WebSocketKeepalive {
                ping_interval: Duration::from_millis(60),
                ping_timeout: Duration::from_millis(100),
            },
        );
        // Receiving 3 consecutive Pings (3 * 60 ms = 180 ms > 100 ms ping_timeout) proves each
        // Pong reset ping_sent_at instead of letting the first Ping expire the connection.
        let replied = pongs_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("server replied to 3 consecutive keepalive pings");
        assert_eq!(replied, 3);
        assert!(
            !conn_on.is_closed(),
            "receiving Pong must reset ping_sent_at and keep the connection alive"
        );
        drop(conn_on);
        server_on.join().unwrap();
    }

    #[test]
    fn noisy_peer_sending_ignored_frames_without_pong_hits_post_drain_keepalive_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s_stop = Arc::clone(&stop);
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut ws = accept_jmap_ws(stream);
            let _ = ws
                .get_ref()
                .set_write_timeout(Some(Duration::from_millis(200)));
            // Keep sending Binary frames (parsed as Ignored, so last_inbound does not advance)
            // so the reader hits the post-drain check_keepalive call instead of peek timeout.
            while !s_stop.load(Ordering::Relaxed) {
                let _ = ws.send(tungstenite::Message::Binary(vec![0u8].into()));
                let _ = ws.flush();
                thread::sleep(Duration::from_millis(5));
            }
        });

        let conn = connect_plain_test_ws(
            addr,
            WebSocketTimeouts {
                connect: Duration::from_secs(2),
                request: Duration::from_secs(2),
            },
            WebSocketKeepalive {
                ping_interval: Duration::from_millis(50),
                ping_timeout: Duration::from_millis(80),
            },
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while !conn.is_closed() {
            assert!(
                Instant::now() < deadline,
                "ignored frames without Pong must still trigger keepalive timeout"
            );
            thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Ordering::Relaxed);
        drop(conn);
        server.join().unwrap();
    }

    #[test]
    fn the_reader_sleeps_until_the_keepalive_has_work() {
        let keepalive = WebSocketKeepalive {
            ping_interval: Duration::from_secs(30),
            ping_timeout: Duration::from_secs(10),
        };
        let now = Instant::now();
        let ago = |seconds| now - Duration::from_secs(seconds);
        let near = |wait: Duration, seconds: u64| {
            let expected = Duration::from_secs(seconds);
            wait <= expected && wait + Duration::from_secs(1) > expected
        };
        assert!(near(reader_wait(keepalive, now, None), 30));
        assert!(near(reader_wait(keepalive, ago(20), None), 10));
        assert!(near(reader_wait(keepalive, ago(34), Some(ago(4))), 6));
        // A ping that is late waits for the lock of a writer.
        assert_eq!(reader_wait(keepalive, ago(31), None), READER_POLL);
        assert_eq!(reader_wait(keepalive, ago(50), Some(ago(11))), READER_POLL);
        let off = WebSocketKeepalive {
            ping_interval: Duration::ZERO,
            ..keepalive
        };
        assert_eq!(reader_wait(off, ago(90), None), READER_MAX_WAIT);
    }

    #[test]
    fn check_keepalive_handles_contended_lock_closed_after_lock_and_ping_write_failure() {
        // Build the socket pair without spawning a WebSocketConnection reader
        // thread so no background thread can contend on `ws` during `try_lock`.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let client_tcp = TcpStream::connect(addr).expect("connect loopback");
        let (_server_tcp, _) = listener.accept().expect("accept loopback");
        let raw_socket = client_tcp.try_clone().expect("clone loopback socket");
        let ws = Mutex::new(tungstenite::WebSocket::from_raw_socket(
            CountingWsStream::new(WsStream::Plain(client_tcp)),
            tungstenite::protocol::Role::Client,
            None,
        ));
        let closed = AtomicBool::new(false);

        let ka = WebSocketKeepalive {
            ping_interval: Duration::from_millis(10),
            ping_timeout: Duration::from_millis(100),
        };
        let past = Instant::now() - Duration::from_secs(1);
        let mut ping_sent_at = None;
        let mut ping_seq = 1u64;

        // 1. Contended r_ws lock: try_lock returns WouldBlock -> returns true without blocking.
        {
            let _held = ws.lock().unwrap();
            let alive = check_keepalive(
                &ws,
                &raw_socket,
                &closed,
                ka,
                Duration::from_secs(1),
                past,
                &mut ping_sent_at,
                &mut ping_seq,
            );
            assert!(alive, "contended lock must defer ping rather than closing");
            assert!(ping_sent_at.is_none());
            assert!(!closed.load(Ordering::Acquire));
        }

        // 2. Write-shutdown socket makes Ping send fail -> sets r_closed and returns false.
        raw_socket
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write");
        let alive = check_keepalive(
            &ws,
            &raw_socket,
            &closed,
            ka,
            Duration::from_secs(1),
            past,
            &mut ping_sent_at,
            &mut ping_seq,
        );
        assert!(!alive, "failed keepalive ping must mark connection dead");
        assert!(closed.load(Ordering::Acquire));
    }

    #[test]
    fn write_shutdown_before_send_reports_not_sent_and_fails_disable_push_and_close() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (stream1, _) = listener.accept().expect("accept 1");
            let _ws1 = accept_jmap_ws(stream1);
            let (stream2, _) = listener.accept().expect("accept 2");
            let _ws2 = accept_jmap_ws(stream2);
            let _ = done_rx.recv_timeout(Duration::from_secs(3));
        });

        let timeouts = WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(2),
        };
        let ka = WebSocketKeepalive {
            ping_interval: Duration::ZERO,
            ping_timeout: Duration::from_secs(1),
        };
        let conn1 = connect_plain_test_ws(addr, timeouts, ka);
        conn1
            .raw_socket
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write 1");

        let disable_err = conn1.disable_push().unwrap_err();
        assert!(
            disable_err
                .to_string()
                .contains("failed to send push disable"),
            "unexpected push disable error: {disable_err:?}"
        );

        let req = WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
        let send_err = conn1.send_request_detailed(req, None);
        assert!(
            matches!(send_err, Err(SendRequestError::NotSent(_))),
            "a write failure with zero bytes written must classify as NotSent"
        );
        assert!(conn1.is_closed());

        // Second connection: write-shutdown before close_with_outcome fails sending close frame.
        let conn2 = connect_plain_test_ws(addr, timeouts, ka);
        conn2
            .raw_socket
            .shutdown(std::net::Shutdown::Write)
            .expect("shutdown write 2");
        let close_err = conn2.close_with_outcome().unwrap_err();
        assert!(
            close_err
                .to_string()
                .contains("failed to send websocket close frame")
                || close_err
                    .to_string()
                    .contains("failed to flush websocket close frame"),
            "unexpected close error: {close_err:?}"
        );

        let _ = done_tx.send(());
        drop(conn1);
        drop(conn2);
        server.join().unwrap();
    }

    /// The reader sleeps up to the next ping, so the end of a connection must wake it.
    #[test]
    fn a_broken_connection_wakes_its_sleeping_reader() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            // Hold the connections open and never answer.
            let _held = [(); 2].map(|()| accept_jmap_ws(listener.accept().expect("accept").0));
            let _ = done_rx.recv_timeout(Duration::from_secs(60));
        });
        let timeouts = WebSocketTimeouts {
            connect: Duration::from_secs(2),
            request: Duration::from_secs(20),
        };
        let quick = Duration::from_secs(5);

        // A failed write ends the other requests of the connection.
        let conn = connect_plain_test_ws(addr, timeouts, WebSocketKeepalive::default());
        let start = Instant::now();
        thread::scope(|scope| {
            let send = || {
                let request = WebSocketRequest::new(["urn:ietf:params:jmap:core"]);
                conn.send_request_detailed(request, None)
            };
            let waiting = scope.spawn(send);
            thread::sleep(Duration::from_millis(200));
            conn.raw_socket
                .shutdown(std::net::Shutdown::Write)
                .expect("shutdown write");
            assert!(send().is_err());
            let result = waiting.join().unwrap();
            assert!(matches!(result, Err(SendRequestError::AfterSend(_))));
        });
        assert!(start.elapsed() < quick, "took {:?}", start.elapsed());

        // The server does not answer the close frame; the drop joins the reader.
        let conn = connect_plain_test_ws(addr, timeouts, WebSocketKeepalive::default());
        thread::sleep(Duration::from_millis(200));
        assert!(conn.close_with_outcome().is_err());
        let start = Instant::now();
        drop(conn);
        assert!(start.elapsed() < quick, "took {:?}", start.elapsed());

        let _ = done_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn connect_and_stream_push_handles_cancel_zero_timeout_dropped_receiver_and_ping_error() {
        let make_ctx = || PushConnectionContext {
            socket: Arc::new(Mutex::new(None)),
            push_state_slot: Arc::new(Mutex::new(None)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
        };

        // 1. Pre-cancelled with STALLED_HOST hits LookupError::Cancelled.
        let cancel = CancelFlag::new();
        cancel.cancel();
        let stalled_url = format!("ws://{}:443/ws", crate::host_lookup::tests::STALLED_HOST);
        let (tx, _rx) = mpsc::channel();
        let res = connect_and_stream_push(
            PushStreamConfig {
                url: &stalled_url,
                data_types: None,
                push_state: None,
                headers: &[],
                timeouts: WebSocketPushTimeouts::default(),
                limits: WebSocketLimits::default(),
                roots: &RootCertificates::default(),
            },
            &cancel,
            &tx,
            &make_ctx(),
            false,
        );
        assert!(res.is_ok(), "cancelled lookup must exit cleanly: {res:?}");

        // 2. Pre-cancelled with IP literal hits cancel check in TCP connect loop.
        let res = connect_and_stream_push(
            PushStreamConfig {
                url: "ws://127.0.0.1:9/ws",
                data_types: None,
                push_state: None,
                headers: &[],
                timeouts: WebSocketPushTimeouts::default(),
                limits: WebSocketLimits::default(),
                roots: &RootCertificates::default(),
            },
            &cancel,
            &tx,
            &make_ctx(),
            false,
        );
        assert!(
            res.is_ok(),
            "cancelled connect loop must exit cleanly: {res:?}"
        );

        // 3. Zero connect timeout with IP literal hits remaining.is_zero() and Unreachable.
        let zero_err = connect_and_stream_push(
            PushStreamConfig {
                url: "ws://127.0.0.1:9/ws",
                data_types: None,
                push_state: None,
                headers: &[],
                timeouts: WebSocketPushTimeouts {
                    connect: Duration::ZERO,
                    ..WebSocketPushTimeouts::default()
                },
                limits: WebSocketLimits::default(),
                roots: &RootCertificates::default(),
            },
            &CancelFlag::new(),
            &tx,
            &make_ctx(),
            false,
        )
        .unwrap_err();
        assert!(matches!(zero_err, Error::Unreachable(_)));
        assert!(zero_err.to_string().contains("could not connect to"));

        // 4. Dropped receiver exits cleanly when a StateChange arrives.
        let listener_drop = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_drop = listener_drop.local_addr().unwrap();
        let server_drop = thread::spawn(move || {
            let (stream, _) = listener_drop.accept().expect("accept");
            let mut ws = accept_jmap_ws(stream);
            let _ = ws.read(); // WebSocketPushEnable
            let sc = r#"{"@type":"StateChange","changed":{"a1":{"Email":"s2"}},"pushState":"ps2"}"#;
            let _ = ws.send(tungstenite::Message::Text(sc.into()));
            let _ = ws.flush();
            let _ = ws.read();
        });
        let (tx_drop, rx_drop) = mpsc::channel();
        drop(rx_drop);
        let drop_url = format!("ws://{addr_drop}/ws");
        let res = connect_and_stream_push(
            PushStreamConfig {
                url: &drop_url,
                data_types: None,
                push_state: None,
                headers: &[],
                timeouts: WebSocketPushTimeouts {
                    connect: Duration::from_secs(2),
                    ..WebSocketPushTimeouts::default()
                },
                limits: WebSocketLimits::default(),
                roots: &RootCertificates::default(),
            },
            &CancelFlag::new(),
            &tx_drop,
            &make_ctx(),
            false,
        );
        assert!(res.is_ok(), "dropped receiver must return Ok(()): {res:?}");
        server_drop.join().unwrap();

        // 5. Write-shutdown on ctx.socket makes keepalive Ping fail in push loop.
        let listener_ping = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr_ping = listener_ping.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let server_ping = thread::spawn(move || {
            let (stream, _) = listener_ping.accept().expect("accept");
            let mut ws = accept_jmap_ws(stream);
            let _ = ws.read(); // WebSocketPushEnable
            let _ = done_rx.recv_timeout(Duration::from_secs(3));
        });
        let ctx_ping = make_ctx();
        let sock_arc = Arc::clone(&ctx_ping.socket);
        let (tx_ping, rx_ping) = mpsc::channel();
        let ping_url = format!("ws://{addr_ping}/ws");
        let shutdown_thread = thread::spawn(move || {
            // Wait for Connected (meaning WebSocketPushEnable was sent), then shut down writes.
            let _ = rx_ping.recv_timeout(Duration::from_secs(2));
            let guard = sock_arc.lock().unwrap();
            let _ = guard
                .as_ref()
                .expect("socket installed")
                .shutdown(std::net::Shutdown::Write);
        });
        let ping_err = connect_and_stream_push(
            PushStreamConfig {
                url: &ping_url,
                data_types: None,
                push_state: None,
                headers: &[],
                timeouts: WebSocketPushTimeouts {
                    connect: Duration::from_secs(2),
                    ping_interval: Duration::from_millis(60),
                    ping_timeout: Duration::from_millis(200),
                    ..WebSocketPushTimeouts::default()
                },
                limits: WebSocketLimits::default(),
                roots: &RootCertificates::default(),
            },
            &CancelFlag::new(),
            &tx_ping,
            &ctx_ping,
            false,
        )
        .unwrap_err();
        let _ = done_tx.send(());
        shutdown_thread.join().unwrap();
        server_ping.join().unwrap();
        assert!(
            ping_err.to_string().contains("failed to send ping"),
            "unexpected ping error: {ping_err:?}"
        );
    }
}
