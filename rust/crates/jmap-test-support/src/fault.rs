// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deterministic network fault injection and response-ordering helpers for
//! [`jmap_client::transport::Transport`] tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use jmap_client::transport::{
    CancelFlag, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};

/// The longest time a [`Gate`] or [`AnswerSwap`] wait blocks.
///
/// A missed signal fails the test and does not hang it.
pub const GATE_TIMEOUT: Duration = Duration::from_secs(60);

/// Synchronization gate that parks a response and notifies the test when the
/// response has actually parked, avoiding sleep-based races.
#[derive(Default)]
pub struct Gate {
    started: Mutex<bool>,
    started_cond: Condvar,
    released: Mutex<bool>,
    released_cond: Condvar,
}

impl Gate {
    /// Create a fresh gate that has neither started nor been released.
    pub fn new() -> Self {
        Self::default()
    }

    /// Block until the gated call invokes [`Self::signal_start`].
    pub fn wait_for_start(&self) {
        let started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        let (_guard, wait) = self
            .started_cond
            .wait_timeout_while(started, GATE_TIMEOUT, |started| !*started)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "the gated response did not arrive in {GATE_TIMEOUT:?}"
        );
    }

    /// Notify waiters that the gated call has reached the hold point.
    pub fn signal_start(&self) {
        *self.started.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.started_cond.notify_all();
    }

    /// Block until the test invokes [`Self::release`].
    pub fn wait_for_release(&self) {
        let released = self.released.lock().unwrap_or_else(PoisonError::into_inner);
        let (_guard, wait) = self
            .released_cond
            .wait_timeout_while(released, GATE_TIMEOUT, |released| !*released)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "the test did not release the gate in {GATE_TIMEOUT:?}"
        );
    }

    /// Release the gate so any waiting call continues.
    pub fn release(&self) {
        *self.released.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.released_cond.notify_all();
    }

    /// Block until [`Self::release`] runs or `cancel` becomes cancelled.
    ///
    /// Returns `true` when released, or `false` when aborted by cancellation.
    pub fn wait_for_release_or_cancel(&self, cancel: Option<&CancelFlag>) -> bool {
        let Some(flag) = cancel else {
            self.wait_for_release();
            return true;
        };
        let deadline = Instant::now() + GATE_TIMEOUT;
        loop {
            if flag.is_cancelled() {
                return false;
            }
            let guard = self.released.lock().unwrap_or_else(PoisonError::into_inner);
            if *guard {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "the test did not release or cancel the gate in {GATE_TIMEOUT:?}"
            );
            let step = remaining.min(Duration::from_millis(10));
            let (guard, _) = self
                .released_cond
                .wait_timeout(guard, step)
                .unwrap_or_else(PoisonError::into_inner);
            if *guard {
                return true;
            }
        }
    }
}

/// How a parked late response finishes once released or cancelled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LateOutcome {
    /// Deliver the server's real response after the gate is released.
    Deliver,
    /// Return [`TransportError::Cancelled`] as soon as the request's
    /// [`CancelFlag`] is cancelled, or deliver the response if released first.
    CancelOnFlag,
    /// Return a timeout [`TransportError::Failed`] after the gate is released.
    Timeout,
}

/// Fault played by [`FaultTransport`] on the n-th call of a named JMAP method.
#[derive(Clone)]
pub enum Fault {
    /// Drop the connection before forwarding the request to the server.
    DropRequest,
    /// Report the server unreachable before forwarding the request.
    Unreachable,
    /// Forward the request to the server, then discard the response.
    DropResponse,
    /// Forward the same request to the server twice and return the second response.
    DuplicateRequest,
    /// Forward the request to the server, park the answer on `gate`, and finish
    /// according to `outcome`.
    DelayResponse {
        /// Gate used to coordinate the hold without sleeps.
        gate: Arc<Gate>,
        /// Outcome returned once the hold ends.
        outcome: LateOutcome,
    },
    /// Forward the request to the server, then truncate the response body.
    ///
    /// Keeps `keep_bytes` bytes when `Some`, or half of the body when `None`.
    TruncateResponse {
        /// Optional byte count to keep; defaults to half of the body.
        keep_bytes: Option<usize>,
    },
    /// Return an HTML proxy error page (for example 502, 503, or 504).
    ProxyHtmlError {
        /// Non-2xx HTTP status code.
        status: u16,
        /// When `true`, forward the request to the server before returning the error page.
        forward_first: bool,
    },
    /// Return HTTP 429 with an optional `Retry-After` duration.
    RateLimit {
        /// Optional `Retry-After` duration exposed to `jmap-client`.
        retry_after: Option<Duration>,
        /// When `true`, forward the request to the server before returning HTTP 429.
        forward_first: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SwapPhase {
    WaitingForFirst,
    FirstInFlight,
    FirstParked,
    SecondFinished,
}

struct SwapInner {
    first_claimed: bool,
    second_claimed: bool,
    phase: SwapPhase,
    manual_release: bool,
    released: bool,
    aborted: bool,
}

struct SwapSlot {
    first_method: String,
    second_method: String,
    inner: Mutex<SwapInner>,
    cond: Condvar,
}

impl SwapSlot {
    fn new(first_method: String, second_method: String) -> Self {
        Self {
            first_method,
            second_method,
            inner: Mutex::new(SwapInner {
                first_claimed: false,
                second_claimed: false,
                phase: SwapPhase::WaitingForFirst,
                manual_release: true,
                released: false,
                aborted: false,
            }),
            cond: Condvar::new(),
        }
    }

    fn abort(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.aborted = true;
        guard.released = true;
        self.cond.notify_all();
    }

    fn is_done(&self) -> bool {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.aborted || (guard.first_claimed && guard.second_claimed)
    }

    fn mark_first_parked_and_wait(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.phase = SwapPhase::FirstParked;
        self.cond.notify_all();

        let (_guard, wait) = self
            .cond
            .wait_timeout_while(guard, GATE_TIMEOUT, |state| {
                !state.aborted
                    && !(state.phase == SwapPhase::SecondFinished
                        && (!state.manual_release || state.released))
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "swapped first response for `{}` was not released in {GATE_TIMEOUT:?}",
            self.first_method
        );
    }

    fn wait_for_first_parked_before_second(&self) {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let (_guard, wait) = self
            .cond
            .wait_timeout_while(guard, GATE_TIMEOUT, |state| {
                !state.aborted && state.phase != SwapPhase::FirstParked
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "first call `{}` did not park before `{}` in {GATE_TIMEOUT:?}",
            self.first_method,
            self.second_method
        );
    }

    fn mark_second_finished(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.phase = SwapPhase::SecondFinished;
        self.cond.notify_all();
    }
}

struct AbortSwapOnDrop<'a> {
    slot: &'a SwapSlot,
    armed: bool,
}

impl<'a> AbortSwapOnDrop<'a> {
    fn new(slot: &'a SwapSlot) -> Self {
        Self { slot, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for AbortSwapOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.slot.abort();
        }
    }
}

#[derive(Clone, Copy)]
enum SwapRole {
    First,
    Second,
}

/// Handle to an armed two-answer swap on [`FaultTransport`].
///
/// By default, the parked first response waits until [`Self::release_first`] is
/// called, so the test can finish processing the second response before the
/// older first response arrives. Call [`Self::release_after_second`] to let
/// the first response resume automatically once the second request completes.
#[must_use = "dropping AnswerSwap aborts a manual swap unless release_after_second() was called"]
pub struct AnswerSwap {
    slot: Arc<SwapSlot>,
    consumed: bool,
}

impl AnswerSwap {
    /// Block until the first request has executed on the server and parked.
    pub fn wait_for_first_parked(&self) {
        let guard = self
            .slot
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (_guard, wait) = self
            .slot
            .cond
            .wait_timeout_while(guard, GATE_TIMEOUT, |state| {
                !state.aborted
                    && !matches!(
                        state.phase,
                        SwapPhase::FirstParked | SwapPhase::SecondFinished
                    )
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "first call `{}` did not park in {GATE_TIMEOUT:?}",
            self.slot.first_method
        );
    }

    /// Block until the second request has finished executing on the server.
    pub fn wait_for_second_finished(&self) {
        let guard = self
            .slot
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (_guard, wait) = self
            .slot
            .cond
            .wait_timeout_while(guard, GATE_TIMEOUT, |state| {
                !state.aborted && state.phase != SwapPhase::SecondFinished
            })
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            !wait.timed_out(),
            "second call `{}` did not finish in {GATE_TIMEOUT:?}",
            self.slot.second_method
        );
    }

    /// Allow the parked first response to return automatically as soon as the
    /// second request finishes on the server.
    pub fn release_after_second(&mut self) {
        let mut guard = self
            .slot
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.manual_release = false;
        self.consumed = true;
        self.slot.cond.notify_all();
    }

    /// Release the parked first response to its caller.
    pub fn release_first(mut self) {
        let mut guard = self
            .slot
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.released = true;
        self.consumed = true;
        self.slot.cond.notify_all();
    }
}

impl Drop for AnswerSwap {
    fn drop(&mut self) {
        if !self.consumed {
            self.slot.abort();
        }
    }
}

struct FaultRule {
    method: String,
    occurrence: usize,
    seen: usize,
    fault: Fault,
}

#[derive(Default)]
struct FaultState {
    rules: Vec<FaultRule>,
    swaps: Vec<Arc<SwapSlot>>,
    calls_seen: BTreeMap<String, usize>,
    faults_fired: usize,
}

/// Shared handle used to arm faults and inspect observed calls on a [`FaultTransport`].
#[derive(Clone)]
pub struct FaultHandle {
    state: Arc<Mutex<FaultState>>,
}

impl FaultHandle {
    /// Arm `fault` to fire once on the `occurrence`-th matching call to `method`
    /// after this rule is armed (`occurrence` is 1-based).
    pub fn on_call(&self, method: impl Into<String>, occurrence: usize, fault: Fault) {
        assert!(occurrence >= 1, "fault occurrence is 1-based, got 0");
        if let Fault::ProxyHtmlError { status, .. } = &fault {
            assert!(
                !(200..300).contains(status),
                "proxy error status must not be 2xx, got {status}"
            );
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.rules.push(FaultRule {
            method: method.into(),
            occurrence,
            seen: 0,
            fault,
        });
    }

    /// Arm `fault` to fire once on the next matching call to `method`.
    pub fn on_next(&self, method: impl Into<String>, fault: Fault) {
        self.on_call(method, 1, fault);
    }

    /// Arm a deterministic swap of two responses.
    ///
    /// The first matching call to `first_method` executes on the server first
    /// and parks its response. The next matching call to `second_method`
    /// executes on the server second and returns before the first response is
    /// released.
    pub fn swap_answers(
        &self,
        first_method: impl Into<String>,
        second_method: impl Into<String>,
    ) -> AnswerSwap {
        let slot = Arc::new(SwapSlot::new(first_method.into(), second_method.into()));
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.swaps.push(Arc::clone(&slot));
        AnswerSwap {
            slot,
            consumed: false,
        }
    }

    /// Return how many times `method` has been observed by this transport.
    pub fn calls_seen(&self, method: &str) -> usize {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.calls_seen.get(method).copied().unwrap_or(0)
    }

    /// Return how many armed faults have fired so far.
    pub fn faults_fired(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.faults_fired
    }
}

/// A [`Transport`] wrapper that injects deterministic network faults and can
/// reorder responses between concurrent requests.
pub struct FaultTransport<T = UreqTransport> {
    inner: T,
    state: Arc<Mutex<FaultState>>,
}

impl FaultTransport<UreqTransport> {
    /// Create a fault transport wrapping a default [`UreqTransport`].
    pub fn new() -> Self {
        Self::wrapping(UreqTransport::default())
    }
}

impl Default for FaultTransport<UreqTransport> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Transport> FaultTransport<T> {
    /// Create a fault transport wrapping `inner`.
    pub fn wrapping(inner: T) -> Self {
        Self {
            inner,
            state: Arc::new(Mutex::new(FaultState::default())),
        }
    }

    /// Return a cloneable handle to arm faults and inspect call counts.
    pub fn handle(&self) -> FaultHandle {
        FaultHandle {
            state: Arc::clone(&self.state),
        }
    }

    fn plan_call(&self, methods: &[String]) -> PlannedAction {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for method in methods {
            *state.calls_seen.entry(method.clone()).or_insert(0) += 1;
        }

        state.swaps.retain(|slot| !slot.is_done());
        for slot in &state.swaps {
            let mut slot_guard = slot.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if slot_guard.aborted {
                continue;
            }
            if !slot_guard.first_claimed && methods.iter().any(|m| m == &slot.first_method) {
                slot_guard.first_claimed = true;
                slot_guard.phase = SwapPhase::FirstInFlight;
                slot.cond.notify_all();
                return PlannedAction::Swap(Arc::clone(slot), SwapRole::First);
            }
            if !slot_guard.second_claimed && methods.iter().any(|m| m == &slot.second_method) {
                slot_guard.second_claimed = true;
                return PlannedAction::Swap(Arc::clone(slot), SwapRole::Second);
            }
        }

        let mut matched_idx = None;
        for (idx, rule) in state.rules.iter_mut().enumerate() {
            if methods.iter().any(|m| m == &rule.method) {
                if matched_idx.is_none() {
                    rule.seen += 1;
                    if rule.seen == rule.occurrence {
                        matched_idx = Some(idx);
                    }
                } else if rule.seen + 1 < rule.occurrence {
                    rule.seen += 1;
                }
            }
        }
        if let Some(idx) = matched_idx {
            let rule = state.rules.remove(idx);
            state.faults_fired += 1;
            return PlannedAction::Fault(rule.fault);
        }

        PlannedAction::PassThrough
    }
}

enum PlannedAction {
    PassThrough,
    Swap(Arc<SwapSlot>, SwapRole),
    Fault(Fault),
}

fn request_method_names(body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(calls) = value
        .get("methodCalls")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };
    calls
        .iter()
        .filter_map(|call| call.as_array()?.first()?.as_str().map(str::to_owned))
        .collect()
}

impl<T: Transport> Transport for FaultTransport<T> {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let methods = request.body.map(request_method_names).unwrap_or_default();
        match self.plan_call(&methods) {
            PlannedAction::PassThrough => self.inner.execute(request),
            PlannedAction::Swap(slot, SwapRole::First) => {
                let mut abort_guard = AbortSwapOnDrop::new(&slot);
                let result = self.inner.execute(request);
                abort_guard.disarm();
                slot.mark_first_parked_and_wait();
                result
            }
            PlannedAction::Swap(slot, SwapRole::Second) => {
                let mut abort_guard = AbortSwapOnDrop::new(&slot);
                slot.wait_for_first_parked_before_second();
                let result = self.inner.execute(request);
                abort_guard.disarm();
                slot.mark_second_finished();
                result
            }
            PlannedAction::Fault(fault) => match fault {
                Fault::DropRequest => {
                    jmap_client::transport::set_observed_retry_after(None);
                    Err(TransportError::Failed(
                        "fault injected: connection closed before request reached server"
                            .to_owned(),
                    ))
                }
                Fault::Unreachable => {
                    jmap_client::transport::set_observed_retry_after(None);
                    Err(TransportError::Unreachable(
                        "fault injected: server unreachable before request".to_owned(),
                    ))
                }
                Fault::DropResponse => {
                    let _ = self.inner.execute(request)?;
                    jmap_client::transport::set_observed_retry_after(None);
                    Err(TransportError::Failed(
                        "fault injected: connection lost before response arrived".to_owned(),
                    ))
                }
                Fault::DuplicateRequest => {
                    let first_request = HttpRequest {
                        method: request.method,
                        url: request.url,
                        headers: request.headers,
                        body: request.body,
                        cancel: request.cancel,
                        max_response_bytes: request.max_response_bytes,
                    };
                    let _ = self.inner.execute(first_request)?;
                    self.inner.execute(request)
                }
                Fault::DelayResponse { gate, outcome } => {
                    let cancel = request
                        .cancel
                        .cloned()
                        .or_else(jmap_client::transport::observed);
                    let response = self.inner.execute(request)?;
                    gate.signal_start();
                    match outcome {
                        LateOutcome::Deliver => {
                            gate.wait_for_release();
                            Ok(response)
                        }
                        LateOutcome::CancelOnFlag => {
                            if gate.wait_for_release_or_cancel(cancel.as_ref()) {
                                Ok(response)
                            } else {
                                Err(TransportError::Cancelled)
                            }
                        }
                        LateOutcome::Timeout => {
                            gate.wait_for_release();
                            Err(TransportError::Failed(
                                "fault injected: response arrived after deadline".to_owned(),
                            ))
                        }
                    }
                }
                Fault::TruncateResponse { keep_bytes } => {
                    let mut response = self.inner.execute(request)?;
                    let cut = keep_bytes
                        .unwrap_or(response.body.len() / 2)
                        .min(response.body.len().saturating_sub(1));
                    response.body.truncate(cut);
                    Ok(response)
                }
                Fault::ProxyHtmlError {
                    status,
                    forward_first,
                } => {
                    let final_url = request.url.to_owned();
                    if forward_first {
                        let _ = self.inner.execute(request)?;
                    }
                    jmap_client::transport::set_observed_retry_after(None);
                    Ok(HttpResponse {
                        status,
                        content_type: Some("text/html; charset=utf-8".to_owned()),
                        body: format!(
                            "<!doctype html><html><head><title>{status}</title></head>\
                             <body><h1>{status} Proxy Error</h1></body></html>"
                        )
                        .into_bytes(),
                        final_url,
                    })
                }
                Fault::RateLimit {
                    retry_after,
                    forward_first,
                } => {
                    let final_url = request.url.to_owned();
                    if forward_first {
                        let _ = self.inner.execute(request)?;
                    }
                    jmap_client::transport::set_observed_retry_after(retry_after);
                    Ok(HttpResponse {
                        status: 429,
                        content_type: Some("application/problem+json".to_owned()),
                        body: br#"{"type":"urn:ietf:params:jmap:error:limit","status":429,"detail":"fault injected: rate limited"}"#.to_vec(),
                        final_url,
                    })
                }
            },
        }
    }

    fn execute_blob(
        &self,
        request: HttpRequest<'_>,
        bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        self.inner.execute_blob(request, bytes)
    }
}

/// Forwards every request to a real transport and parks the response to the
/// first request calling `method` on `gate` until released.
pub struct DelayedDeliveryTransport {
    inner: FaultTransport<UreqTransport>,
}

impl DelayedDeliveryTransport {
    /// Create a transport that parks the first call to `method` on `gate`.
    pub fn new(gate: Arc<Gate>, method: &'static str) -> Self {
        let inner = FaultTransport::new();
        inner.handle().on_call(
            method,
            1,
            Fault::DelayResponse {
                gate,
                outcome: LateOutcome::Deliver,
            },
        );
        Self { inner }
    }
}

impl Transport for DelayedDeliveryTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        self.inner.execute(request)
    }

    fn execute_blob(
        &self,
        request: HttpRequest<'_>,
        bytes: u64,
    ) -> Result<HttpResponse, TransportError> {
        self.inner.execute_blob(request, bytes)
    }
}
