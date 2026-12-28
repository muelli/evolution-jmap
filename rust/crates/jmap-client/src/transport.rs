// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP transport abstraction.
//!
//! Trait definitions for unary HTTP requests and responses.
//! [`CancelFlag`] provides cooperative cancellation.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::Duration;

#[derive(Debug, Default)]
struct CancelState {
    cancelled: bool,
    children: Vec<Weak<CancelInner>>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    explicit: AtomicBool,
    state: Mutex<CancelState>,
    wakeup: Condvar,
}

impl CancelInner {
    fn mark_cancelled(&self, explicit: bool) {
        if explicit {
            self.explicit.store(true, Ordering::SeqCst);
        }
        self.cancelled.store(true, Ordering::SeqCst);
        let children: Vec<Arc<CancelInner>> = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.cancelled = true;
            self.wakeup.notify_all();
            guard
                .children
                .drain(..)
                .filter_map(|child| child.upgrade())
                .collect()
        };
        for child in children {
            child.mark_cancelled(false);
        }
    }
}

/// Cooperative cancellation flag shared between an operation and its caller.
#[derive(Clone, Default)]
pub struct CancelFlag {
    inner: Arc<CancelInner>,
}

impl std::fmt::Debug for CancelFlag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelFlag")
            .field("cancelled", &self.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl CancelFlag {
    /// A flag that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return a flag that is cancelled by its own `cancel` or by a cancel of `parent`.
    #[cfg(feature = "websocket")]
    pub(crate) fn child_of(parent: Option<&CancelFlag>) -> Self {
        let child = Arc::new(CancelInner::default());
        if let Some(parent) = parent {
            let mut guard = parent
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.cancelled {
                child.cancelled.store(true, Ordering::SeqCst);
                child
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .cancelled = true;
            } else {
                guard.children.retain(|entry| entry.strong_count() > 0);
                guard.children.push(Arc::downgrade(&child));
            }
        }
        Self { inner: child }
    }

    /// Cancels the operations that use this flag or a child of it.
    pub fn cancel(&self) {
        self.inner.mark_cancelled(true);
    }

    /// Return `true` when this flag itself is cancelled, not only its parent.
    #[cfg(feature = "websocket")]
    pub(crate) fn is_cancelled_here(&self) -> bool {
        self.inner.explicit.load(Ordering::SeqCst)
    }

    /// Whether this flag or one of its parents is cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Wait up to `duration`, returning `true` immediately if cancelled or
    /// `false` when `duration` elapses without cancellation.
    pub(crate) fn wait_timeout(&self, duration: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        if duration.is_zero() {
            return self.is_cancelled();
        }
        let guard = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .inner
            .wakeup
            .wait_timeout_while(guard, duration, |state| !state.cancelled)
            .unwrap_or_else(PoisonError::into_inner);
        guard.cancelled || self.is_cancelled()
    }
}

thread_local! {
    /// The flag this thread's current operation is cancelled through, if it
    /// installed one. See [`CancelScope`].
    static OBSERVED: RefCell<Option<CancelFlag>> = const { RefCell::new(None) };

    /// The `Retry-After` duration observed on this thread.
    static OBSERVED_RETRY_AFTER: RefCell<Option<Duration>> = const { RefCell::new(None) };
}

/// Return the cancellation flag active on this thread.
///
/// Returns `None` if no [`CancelScope`] is installed.
pub fn observed() -> Option<CancelFlag> {
    OBSERVED.with(|observed| observed.borrow().clone())
}

/// Return the `Retry-After` duration observed on this thread.
pub fn observed_retry_after() -> Option<Duration> {
    OBSERVED_RETRY_AFTER.with(|observed| *observed.borrow())
}

/// Set the observed `Retry-After` duration on the current thread.
pub fn set_observed_retry_after(duration: Option<Duration>) {
    OBSERVED_RETRY_AFTER.with(|observed| *observed.borrow_mut() = duration);
}

/// Parse a `Retry-After` header value into a [`Duration`].
///
/// Accepts integer seconds per RFC 7231 Section 7.1.3 and RFC 9110 Section 10.2.3.
pub fn parse_retry_after(header_value: &str) -> Option<Duration> {
    let trimmed = header_value.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    None
}

/// RAII guard setting a thread-local cancellation flag for an operation.
///
/// Operations can set a flag for blocking execution on the current thread.
/// Dropping the scope restores the previous flag.
/// Clients check this scoped flag before falling back to default flags.
pub struct CancelScope {
    /// What this thread observed before, put back on drop.
    previous: Option<CancelFlag>,
    /// Not `Send`: the guard restores a thread-local, so it has to be dropped
    /// on the thread that installed it.
    _thread_bound: PhantomData<*const ()>,
}

impl CancelScope {
    /// Install `flag` on the current thread until the returned scope drops.
    ///
    /// Scopes support nesting. Dropping a child scope restores the parent flag.
    pub fn install(flag: &CancelFlag) -> Self {
        let previous = OBSERVED.with(|observed| observed.replace(Some(flag.clone())));
        Self {
            previous,
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for CancelScope {
    fn drop(&mut self) {
        let previous = self.previous.take();
        OBSERVED.with(|observed| observed.replace(previous));
    }
}

/// The HTTP method of a request. A [`Transport`] must support each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
}

/// A request as handed to the transport. Headers already include
/// authorization and content type.
pub struct HttpRequest<'a> {
    /// The HTTP method.
    pub method: HttpMethod,
    /// The absolute URL.
    pub url: &'a str,
    /// The request headers, as name and value.
    pub headers: &'a [(String, String)],
    /// The request body, if the request has one.
    pub body: Option<&'a [u8]>,
    /// The flag that cancels the request, if the caller gave one.
    pub cancel: Option<&'a CancelFlag>,
    /// Maximum response body size in bytes.
    ///
    /// Responses exceeding this size return [`TransportError::ResponseTooLarge`].
    /// Transports must enforce this limit while streaming data to bound memory consumption.
    pub max_response_bytes: u64,
}

/// A response as the transport gives it back.
pub struct HttpResponse {
    /// The HTTP status code.
    pub status: u16,
    /// The `Content-Type` header, if the response has one.
    pub content_type: Option<String>,
    /// The response body.
    pub body: Vec<u8>,
    /// Final URL after following redirects.
    ///
    /// Defaults to [`HttpRequest::url`] if no redirects occurred.
    /// Callers use this value to detect cross-origin redirects.
    pub final_url: String,
}

/// Errors a transport can produce; mapped onto [`crate::Error`] by the
/// client.
#[derive(Debug)]
#[non_exhaustive]
pub enum TransportError {
    /// The [`CancelFlag`] of the request was cancelled.
    Cancelled,
    /// Any other failure, with a message for people.
    Failed(String),
    /// No connection to the server: the name lookup or the connect failed.
    Unreachable(String),
    /// Response exceeded the configured byte limit.
    ///
    /// `limit` records the maximum allowed size from [`HttpRequest::max_response_bytes`].
    ResponseTooLarge {
        /// The largest body allowed, in bytes.
        limit: u64,
    },
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransportError::Cancelled => write!(f, "transport request cancelled"),
            TransportError::Failed(message) => write!(f, "transport error: {message}"),
            TransportError::Unreachable(message) => write!(f, "server unreachable: {message}"),
            TransportError::ResponseTooLarge { limit } => {
                write!(f, "response body exceeded maximum limit of {limit} bytes")
            }
        }
    }
}

impl std::error::Error for TransportError {}

/// Sends HTTP requests for a [`crate::Client`].
///
/// Implement it to use another HTTP library, or to answer requests in tests.
pub trait Transport: Send + Sync + 'static {
    /// Sends `request` and returns the response, after any redirects.
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError>;

    /// As [`Transport::execute`], for a blob of about `bytes` bytes that may
    /// take longer than the total timeout while it makes progress.
    fn execute_blob(
        &self,
        request: HttpRequest<'_>,
        bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        let _ = bytes;
        self.execute(request)
    }
}

#[cfg(feature = "transport-ureq")]
pub use ureq_transport::UreqTransport;

#[cfg(feature = "transport-ureq")]
mod ureq_transport {
    use std::io::Read;
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use ureq::tls::{Certificate, RootCerts, TlsConfig};

    use super::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};
    use crate::suspend::SuspendWatch;
    use crate::tls::RootCertificates;

    /// The longest idle time after which a request uses a connection again.
    ///
    /// Servers close an idle connection after some time; Stalwart does it
    /// after 30 seconds. The client must stop first.
    pub const MAX_IDLE_AGE: Duration = Duration::from_secs(15);

    /// The slowest blob transfer that is not cut at the total timeout.
    const MIN_BLOB_BYTES_PER_SECOND: u64 = 32 * 1024;

    /// Default [`Transport`] built on `ureq` (blocking, rustls).
    pub struct UreqTransport {
        pool: Mutex<Pool>,
        read: Duration,
        total: Duration,
    }

    /// The agent, which keeps the idle connections, and the suspends since its start.
    struct Pool {
        agent: ureq::Agent,
        suspend_watch: SuspendWatch,
    }

    impl Pool {
        fn new(config: ureq::config::Config) -> Self {
            Self {
                agent: config.into(),
                suspend_watch: SuspendWatch::new(),
            }
        }
    }

    /// Timeouts for a blob: each read or write, and the whole call.
    #[derive(Clone, Copy)]
    struct BlobTimeouts {
        per_io: Duration,
        total: Duration,
    }

    /// Whether `error` means that no connection to the server came up.
    ///
    /// A TLS failure, or a failure after the connect, is not one of them.
    pub(super) fn is_unreachable(error: &ureq::Error) -> bool {
        use std::io::ErrorKind;
        match error {
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => true,
            ureq::Error::Timeout(timeout) => {
                matches!(timeout, ureq::Timeout::Resolve | ureq::Timeout::Connect)
            }
            ureq::Error::Io(io) => {
                matches!(
                    io.kind(),
                    ErrorKind::ConnectionRefused
                        | ErrorKind::HostUnreachable
                        | ErrorKind::NetworkUnreachable
                        | ErrorKind::NetworkDown
                        | ErrorKind::AddrNotAvailable
                )
                    // std gives a failed getaddrinfo() no kind of its own, only this text.
                    || io.to_string().starts_with("failed to lookup address information")
            }
            _ => false,
        }
    }

    /// Gives one hop the time left of the call, and a blob its own timeouts.
    fn with_hop_timeouts<B>(
        builder: ureq::RequestBuilder<B>,
        blob: Option<BlobTimeouts>,
        left: Duration,
    ) -> ureq::RequestBuilder<B> {
        let config = builder.config().timeout_global(Some(left));
        let Some(blob) = blob else {
            return config.build();
        };
        config
            .timeout_recv_body(None)
            .timeout_per_read(Some(blob.per_io))
            .timeout_per_write(Some(blob.per_io))
            .build()
    }

    impl UreqTransport {
        /// Build a transport with explicit timeouts for connection, response read,
        /// and total call duration.
        pub fn with_timeouts(connect: Duration, read: Duration, total: Duration) -> Self {
            Self::with_timeouts_and_idle_age(connect, read, total, MAX_IDLE_AGE)
        }

        /// Build a transport that uses an idle connection again only when it
        /// was idle for less than `max_idle_age`.
        pub fn with_timeouts_and_idle_age(
            connect: Duration,
            read: Duration,
            total: Duration,
            max_idle_age: Duration,
        ) -> Self {
            Self::build(
                connect,
                read,
                total,
                max_idle_age,
                &RootCertificates::default(),
            )
        }

        /// Build a transport that trusts the certificate authorities in `roots`.
        pub fn with_timeouts_and_roots(
            connect: Duration,
            read: Duration,
            total: Duration,
            roots: &RootCertificates,
        ) -> Self {
            Self::build(connect, read, total, MAX_IDLE_AGE, roots)
        }

        fn build(
            connect: Duration,
            read: Duration,
            total: Duration,
            max_idle_age: Duration,
            roots: &RootCertificates,
        ) -> Self {
            let root_certs = match roots.certificates() {
                Some(certificates) => certificates
                    .iter()
                    .map(|der| Certificate::from_der(der).to_owned())
                    .collect::<Vec<_>>()
                    .into(),
                None => RootCerts::WebPki,
            };
            let config = ureq::Agent::config_builder()
                .tls_config(TlsConfig::builder().root_certs(root_certs).build())
                // A path can drop an idle connection and send no close. A
                // request on that connection gets no answer.
                .max_idle_age(max_idle_age)
                // Non-2xx responses must reach the client as data (the body
                // carries RFC 7807 problem details), not as transport errors.
                .http_status_as_error(false)
                .timeout_connect(Some(connect))
                .timeout_recv_response(Some(read))
                .timeout_recv_body(Some(read))
                .timeout_global(Some(total))
                // Redirects are handled directly in execute() to ensure
                // trailing dot hosts (e.g. api.fastmail.com.) are recognized as
                // the same origin as dotless hosts, keeping Authorization headers.
                .max_redirects(0)
                .build();
            Self {
                pool: Mutex::new(Pool::new(config)),
                read,
                total,
            }
        }

        /// The agent for the next request, with no connection from before a suspend.
        fn agent(&self) -> ureq::Agent {
            let mut pool = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
            // `ureq` measures the idle age with `Instant`, which does not count a suspend.
            if pool.suspend_watch.suspended() > pool.agent.config().max_idle_age() {
                tracing::debug!("the computer was suspended: leaving the idle HTTP connections");
                *pool = Pool::new(pool.agent.config().clone());
            }
            pool.agent.clone()
        }

        fn blob_timeouts(&self, bytes: u64) -> BlobTimeouts {
            let transfer = Duration::from_secs(bytes / MIN_BLOB_BYTES_PER_SECOND);
            BlobTimeouts {
                per_io: self.read,
                total: self.total.saturating_add(transfer),
            }
        }

        /// A transport that uses `timeout` for the connect, each read, and the
        /// whole request.
        pub fn new(timeout: Duration) -> Self {
            Self::with_timeouts(timeout, timeout, timeout)
        }
    }

    impl Default for UreqTransport {
        fn default() -> Self {
            Self::new(Duration::from_secs(30))
        }
    }

    struct RequestExecution<'a> {
        original_url: &'a str,
        current_method: HttpMethod,
        current_url: String,
        current_headers: Vec<(String, String)>,
        body: Option<&'a [u8]>,
        max_response_bytes: u64,
        cancel: Option<&'a super::CancelFlag>,
        blob: Option<BlobTimeouts>,
        /// The time for the call with all its redirects.
        total: Duration,
    }

    fn execute_inner(
        agent: &ureq::Agent,
        mut req: RequestExecution<'_>,
    ) -> Result<(HttpResponse, Option<Duration>), TransportError> {
        let mut redirect_count = 0;
        let deadline = Instant::now().checked_add(req.total);

        loop {
            if req.cancel.is_some_and(super::CancelFlag::is_cancelled) {
                return Err(TransportError::Cancelled);
            }
            let left = deadline.map_or(req.total, |d| d.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                let error = ureq::Error::Timeout(ureq::Timeout::Global);
                return Err(TransportError::Failed(error.to_string()));
            }

            tracing::trace!(
                method = ?req.current_method,
                url = %crate::url::redact_url(&req.current_url),
                redirect_count,
                "sending HTTP request"
            );

            let result = match req.current_method {
                HttpMethod::Get => {
                    let mut builder =
                        with_hop_timeouts(agent.get(&req.current_url), req.blob, left);
                    for (name, value) in &req.current_headers {
                        builder = builder.header(name, value);
                    }
                    builder.call()
                }
                HttpMethod::Post => {
                    let mut builder =
                        with_hop_timeouts(agent.post(&req.current_url), req.blob, left);
                    for (name, value) in &req.current_headers {
                        builder = builder.header(name, value);
                    }
                    builder.send(req.body.unwrap_or_default())
                }
            };

            if req.cancel.is_some_and(super::CancelFlag::is_cancelled) {
                return Err(TransportError::Cancelled);
            }

            let response = result.map_err(|error| {
                tracing::debug!(url = %crate::url::redact_url(&req.current_url), %error, "HTTP request failed");
                if is_unreachable(&error) {
                    TransportError::Unreachable(error.to_string())
                } else {
                    TransportError::Failed(error.to_string())
                }
            })?;

            let status = response.status().as_u16();

            if matches!(status, 301..=303 | 307 | 308)
                && redirect_count < 10
                && let Some(location) = response
                    .headers()
                    .get("location")
                    .and_then(|value| value.to_str().ok())
            {
                let next_url = crate::url::resolve_redirect(&req.current_url, location)
                    .map_err(TransportError::Failed)?;

                // RFC 8620 §8.1: a session on TLS never continues without it.
                if crate::url::downgrades(&req.current_url, &next_url) {
                    return Err(TransportError::Failed(format!(
                        "refused a redirect from TLS to {}",
                        crate::url::origin_of(&next_url)
                    )));
                }

                let same_origin = crate::url::same_origin(&req.current_url, &next_url);
                // A 307 or 308 sends the same body again (RFC 9110
                // Section 15.4.8 and 15.4.9). A public OAuth client sends its
                // refresh token, or its code and PKCE verifier, in the body,
                // so removing `Authorization` does not protect them. Never
                // send a POST body to an origin the caller did not name.
                if !same_origin
                    && matches!(status, 307 | 308)
                    && req.current_method == HttpMethod::Post
                {
                    return Err(TransportError::Failed(format!(
                        "refused a {status} redirect of a request body to {}",
                        crate::url::origin_of(&next_url)
                    )));
                }
                if !same_origin {
                    // Cross-origin redirect: strip Authorization per RFC 7235
                    req.current_headers
                        .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
                }

                if matches!(status, 301..=303) && req.current_method == HttpMethod::Post {
                    req.current_method = HttpMethod::Get;
                    req.current_headers.retain(|(name, _)| {
                        !name.eq_ignore_ascii_case("content-type")
                            && !name.eq_ignore_ascii_case("content-length")
                    });
                }

                drop(response);
                req.current_url = next_url;
                redirect_count += 1;
                continue;
            }

            if matches!(status, 301..=303 | 307 | 308) && redirect_count >= 10 {
                return Err(TransportError::Failed("too many redirects".to_string()));
            }

            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);

            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(super::parse_retry_after);

            tracing::trace!(
                status,
                final_url = %crate::url::redact_url(&req.current_url),
                redirected = req.current_url != req.original_url,
                "received HTTP response"
            );

            // Before 3.5.2, a `ureq` limit counts gzip bytes on the wire; `take` counts inflated ones.
            let mut body = Vec::new();
            response
                .into_body()
                .into_reader()
                .take(req.max_response_bytes.saturating_add(1))
                .read_to_end(&mut body)
                .map_err(|error| TransportError::Failed(ureq::Error::from(error).to_string()))?;
            if body.len() as u64 > req.max_response_bytes {
                return Err(TransportError::ResponseTooLarge {
                    limit: req.max_response_bytes,
                });
            }

            if req.cancel.is_some_and(super::CancelFlag::is_cancelled) {
                return Err(TransportError::Cancelled);
            }

            return Ok((
                HttpResponse {
                    status,
                    content_type,
                    body,
                    final_url: req.current_url,
                },
                retry_after,
            ));
        }
    }

    impl Transport for UreqTransport {
        fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            self.execute_with(request, None)
        }

        fn execute_blob(
            &self,
            request: HttpRequest<'_>,
            bytes: u64,
        ) -> Result<HttpResponse, TransportError> {
            self.execute_with(request, Some(self.blob_timeouts(bytes)))
        }
    }

    impl UreqTransport {
        fn execute_with(
            &self,
            request: HttpRequest<'_>,
            blob: Option<BlobTimeouts>,
        ) -> Result<HttpResponse, TransportError> {
            let total = blob.map_or(self.total, |blob| blob.total);
            let cancel = request.cancel.cloned().or_else(super::observed);
            let Some(flag) = cancel else {
                let (response, retry_after) = execute_inner(
                    &self.agent(),
                    RequestExecution {
                        original_url: request.url,
                        current_method: request.method,
                        current_url: request.url.to_string(),
                        current_headers: request.headers.to_vec(),
                        body: request.body,
                        max_response_bytes: request.max_response_bytes,
                        cancel: None,
                        blob,
                        total,
                    },
                )?;
                super::set_observed_retry_after(retry_after);
                return Ok(response);
            };

            if flag.is_cancelled() {
                return Err(TransportError::Cancelled);
            }

            let agent = self.agent();
            let original_url = request.url.to_string();
            let method = request.method;
            let url = request.url.to_string();
            let headers = request.headers.to_vec();
            let body = request.body.map(|b| b.to_vec());
            let max_response_bytes = request.max_response_bytes;
            let flag_for_worker = flag.clone();
            let dispatcher = tracing::dispatcher::get_default(|d| d.clone());

            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let spawn_result = std::thread::Builder::new()
                .name("jmap-http-worker".to_string())
                .spawn(move || {
                    tracing::dispatcher::with_default(&dispatcher, || {
                        let _scope = super::CancelScope::install(&flag_for_worker);
                        let res = execute_inner(
                            &agent,
                            RequestExecution {
                                original_url: &original_url,
                                current_method: method,
                                current_url: url,
                                current_headers: headers,
                                body: body.as_deref(),
                                max_response_bytes,
                                cancel: Some(&flag_for_worker),
                                blob,
                                total,
                            },
                        );
                        let _ = tx.send(res);
                    });
                });

            match spawn_result {
                Ok(_) => loop {
                    if flag.is_cancelled() {
                        return Err(TransportError::Cancelled);
                    }
                    match rx.recv_timeout(Duration::from_millis(50)) {
                        Ok(res) => {
                            if flag.is_cancelled() {
                                return Err(TransportError::Cancelled);
                            }
                            let (response, retry_after) = res?;
                            super::set_observed_retry_after(retry_after);
                            return Ok(response);
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            if flag.is_cancelled() {
                                return Err(TransportError::Cancelled);
                            }
                            return Err(TransportError::Failed(
                                "transport worker disconnected".to_string(),
                            ));
                        }
                    }
                },
                Err(e) => {
                    tracing::warn!(
                        "failed to spawn transport worker thread: {e}; executing synchronously"
                    );
                    let (response, retry_after) = execute_inner(
                        &self.agent(),
                        RequestExecution {
                            original_url: request.url,
                            current_method: request.method,
                            current_url: request.url.to_string(),
                            current_headers: request.headers.to_vec(),
                            body: request.body,
                            max_response_bytes: request.max_response_bytes,
                            cancel: Some(&flag),
                            blob,
                            total,
                        },
                    )?;
                    if flag.is_cancelled() {
                        return Err(TransportError::Cancelled);
                    }
                    super::set_observed_retry_after(retry_after);
                    Ok(response)
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        use tracing::field::{Field, Visit};
        use tracing::span::{Attributes, Id, Record};
        use tracing::{Event, Level, Metadata, Subscriber};

        use super::*;

        /// Collects tracing events for test assertions.
        ///
        /// Records log levels and structured fields.
        struct CapturingSubscriber {
            captured: Arc<Mutex<Vec<(Level, String, String)>>>,
        }

        struct Recorder<'a> {
            level: Level,
            sink: &'a Mutex<Vec<(Level, String, String)>>,
        }

        impl Visit for Recorder<'_> {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                self.sink.lock().unwrap().push((
                    self.level,
                    field.name().to_owned(),
                    format!("{value:?}"),
                ));
            }

            fn record_str(&mut self, field: &Field, value: &str) {
                self.sink.lock().unwrap().push((
                    self.level,
                    field.name().to_owned(),
                    value.to_owned(),
                ));
            }

            fn record_bool(&mut self, field: &Field, value: bool) {
                self.sink.lock().unwrap().push((
                    self.level,
                    field.name().to_owned(),
                    value.to_string(),
                ));
            }
        }

        impl Subscriber for CapturingSubscriber {
            fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
                true
            }

            fn new_span(&self, _span: &Attributes<'_>) -> Id {
                Id::from_u64(1)
            }

            fn record(&self, _span: &Id, _values: &Record<'_>) {}

            fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

            fn event(&self, event: &Event<'_>) {
                event.record(&mut Recorder {
                    level: *event.metadata().level(),
                    sink: &self.captured,
                });
            }

            fn enter(&self, _span: &Id) {}

            fn exit(&self, _span: &Id) {}
        }

        type CapturedEvents = Vec<(Level, String, String)>;

        fn run_captured(
            request: HttpRequest<'_>,
        ) -> (Result<HttpResponse, TransportError>, CapturedEvents) {
            let captured = Arc::new(Mutex::new(Vec::new()));
            let subscriber = CapturingSubscriber {
                captured: captured.clone(),
            };
            let transport = UreqTransport::default();
            let result =
                tracing::subscriber::with_default(subscriber, || transport.execute(request));
            let captured = captured.lock().unwrap().clone();
            (result, captured)
        }

        #[test]
        fn a_plain_request_traces_its_url_and_the_response_status() {
            let server = jmap_mock::MockServer::builder().start();
            let url = format!("{}/.well-known/jmap", server.origin());

            let (result, captured) = run_captured(HttpRequest {
                method: HttpMethod::Get,
                url: &url,
                headers: &[],
                body: None,
                cancel: None,
                max_response_bytes: 1_000_000,
            });

            result.expect("the mock server answers the well-known path");
            assert!(
                captured
                    .iter()
                    .any(|(level, name, value)| *level == Level::TRACE
                        && name == "url"
                        && *value == url),
                "expected a TRACE url={url} field before the request, got {captured:?}"
            );
            assert!(
                captured
                    .iter()
                    .any(|(level, name, _)| *level == Level::TRACE && name == "status"),
                "expected a TRACE status field after the response, got {captured:?}"
            );
            assert!(
                captured
                    .iter()
                    .any(|(level, name, value)| *level == Level::TRACE
                        && name == "redirected"
                        && value == "false"),
                "a same-URL response should trace redirected=false, got {captured:?}"
            );
        }

        #[test]
        fn a_redirected_request_traces_redirected_true_and_the_final_url() {
            let server = jmap_mock::MockServer::builder()
                .session_via_redirect()
                .start();
            let url = format!("{}/.well-known/jmap", server.origin());

            let (result, captured) = run_captured(HttpRequest {
                method: HttpMethod::Get,
                url: &url,
                headers: &[],
                body: None,
                cancel: None,
                max_response_bytes: 1_000_000,
            });

            let response = result.expect("the redirect target answers the request");
            assert_ne!(
                response.final_url, url,
                "session_via_redirect should actually redirect to a different path"
            );
            assert!(
                captured
                    .iter()
                    .any(|(level, name, value)| *level == Level::TRACE
                        && name == "redirected"
                        && value == "true"),
                "a redirected response should trace redirected=true, got {captured:?}"
            );
            assert!(
                captured
                    .iter()
                    .any(|(level, name, value)| *level == Level::TRACE
                        && name == "final_url"
                        && *value == response.final_url),
                "expected a TRACE final_url={} field, got {captured:?}",
                response.final_url
            );
        }

        #[test]
        fn a_failed_request_traces_the_error_at_debug() {
            // Port 1 refuses the connection immediately, which produces a fast test failure.
            let (result, captured) = run_captured(HttpRequest {
                method: HttpMethod::Get,
                url: "http://127.0.0.1:1/",
                headers: &[],
                body: None,
                cancel: None,
                max_response_bytes: 1_000_000,
            });

            assert!(
                matches!(result, Err(TransportError::Unreachable(_))),
                "a port nothing listens on makes the server unreachable, got {:?}",
                result.err()
            );
            assert!(
                captured
                    .iter()
                    .any(|(level, name, _)| *level == Level::DEBUG && name == "error"),
                "expected a DEBUG error field on transport failure, got {captured:?}"
            );
        }

        #[test]
        fn a_name_that_does_not_resolve_makes_the_server_unreachable() {
            // RFC 6761 Section 6.4: a name under .invalid never resolves.
            let (result, _) = run_captured(HttpRequest {
                method: HttpMethod::Get,
                url: "http://jmap.invalid/",
                headers: &[],
                body: None,
                cancel: None,
                max_response_bytes: 1_000_000,
            });

            assert!(
                matches!(result, Err(TransportError::Unreachable(_))),
                "got {:?}",
                result.err()
            );
        }

        #[test]
        fn only_a_failed_lookup_or_connect_is_unreachable() {
            use std::io::{Error as IoError, ErrorKind};
            let unreachable = [
                ureq::Error::HostNotFound,
                ureq::Error::ConnectionFailed,
                ureq::Error::Timeout(ureq::Timeout::Resolve),
                ureq::Error::Timeout(ureq::Timeout::Connect),
                ureq::Error::Io(IoError::from(ErrorKind::ConnectionRefused)),
                ureq::Error::Io(IoError::from(ErrorKind::NetworkUnreachable)),
                ureq::Error::Io(IoError::other(
                    "failed to lookup address information: Temporary failure in name resolution",
                )),
            ];
            for error in &unreachable {
                assert!(is_unreachable(error), "{error} should be unreachable");
            }
            let reachable = [
                ureq::Error::Timeout(ureq::Timeout::Global),
                ureq::Error::Timeout(ureq::Timeout::RecvResponse),
                ureq::Error::Io(IoError::from(ErrorKind::ConnectionReset)),
                ureq::Error::Tls("bad certificate"),
                ureq::Error::StatusCode(503),
            ];
            for error in &reachable {
                assert!(!is_unreachable(error), "{error} is not unreachable");
            }
        }

        /// Answer the first request of each connection and no later one, like a dead path.
        fn spawn_server_that_forgets_connections() -> String {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
            let url = format!("http://{}/", listener.local_addr().expect("local addr"));
            std::thread::spawn(move || {
                let mut open = Vec::new();
                for stream in listener.incoming() {
                    let mut stream = stream.expect("a connection");
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        let mut byte = [0];
                        stream.read_exact(&mut byte).expect("a request head");
                        head.push(byte[0]);
                    }
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                        .expect("write the answer");
                    open.push(stream);
                }
            });
            url
        }

        /// Send a request before a suspend of `time` and two after it. Tell which of the two got an answer.
        fn requests_after_a_suspend(time: Duration) -> [bool; 2] {
            let url = spawn_server_that_forgets_connections();
            let transport = UreqTransport::new(Duration::from_secs(2));
            let get = || {
                let request = HttpRequest {
                    method: HttpMethod::Get,
                    url: &url,
                    headers: &[],
                    body: None,
                    cancel: None,
                    max_response_bytes: 1024,
                };
                transport.execute(request).is_ok()
            };
            assert!(get());
            let mut pool = transport.pool.lock().unwrap();
            pool.suspend_watch.pretend_suspend(time);
            drop(pool);
            [get(), get()]
        }

        #[test]
        fn a_suspend_ends_the_use_of_the_idle_connections_once() {
            // The second request uses the new connection again, so it gets no answer.
            let answered = requests_after_a_suspend(Duration::from_secs(60));
            assert_eq!(answered, [true, false]);
        }

        #[test]
        fn a_short_suspend_keeps_the_idle_connection() {
            let answered = requests_after_a_suspend(Duration::from_secs(5));
            assert_eq!(answered, [false, true]);
        }
    }
}

#[cfg(test)]
mod cancel_flag_tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use super::CancelFlag;

    #[test]
    fn wait_timeout_sleeps_until_cancelled_or_elapsed() {
        let flag = CancelFlag::new();
        let start = Instant::now();
        assert!(!flag.wait_timeout(Duration::from_millis(60)));
        assert!(start.elapsed() >= Duration::from_millis(50));

        let canceller = flag.clone();
        let wake_start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(move || {
                thread::sleep(Duration::from_millis(40));
                canceller.cancel();
            });
            assert!(flag.wait_timeout(Duration::from_secs(10)));
        });
        assert!(
            wake_start.elapsed() < Duration::from_secs(1),
            "cancel did not wake wait_timeout: {:?}",
            wake_start.elapsed()
        );
    }

    #[cfg(feature = "websocket")]
    #[test]
    fn cancelling_a_parent_wakes_a_child_wait_timeout() {
        let parent = CancelFlag::new();
        let child = CancelFlag::child_of(Some(&parent));
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(40));
                parent.cancel();
            });
            assert!(child.wait_timeout(Duration::from_secs(10)));
        });
        assert!(child.is_cancelled());
        assert!(!child.is_cancelled_here());
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "parent cancel did not wake child wait_timeout: {:?}",
            start.elapsed()
        );
    }
}
