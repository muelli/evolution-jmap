// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One-shot method holds for deterministic concurrency tests against [`crate::MockServer`].

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Point in the `/jmap` request lifecycle where a [`MethodHold`] pauses the request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum HoldPoint {
    /// Pause before dispatching the JMAP request against server state.
    ///
    /// Other HTTP requests proceed normally while the held request waits.
    /// When released, dispatch runs against the latest server state.
    BeforeDispatch,
    /// Dispatch the JMAP request first, then pause before sending the HTTP response.
    ///
    /// The held response captures the server state from before the hold while
    /// other HTTP requests proceed normally.
    BeforeResponse,
}

#[derive(Default)]
struct GateState {
    held: bool,
    released: bool,
}

pub(crate) struct HoldGate {
    state: Mutex<GateState>,
    condvar: Condvar,
}

impl HoldGate {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            condvar: Condvar::new(),
        }
    }

    /// Mark the matching request as held and wait until [`Self::release`] runs.
    pub(crate) fn arrive_and_wait(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.held = true;
        self.condvar.notify_all();
        while !guard.released {
            guard = self
                .condvar
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Release the gate so any waiting request continues.
    pub(crate) fn release(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.released = true;
        self.condvar.notify_all();
    }

    fn is_held(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .held
    }

    fn wait_until_held(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !guard.held {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, result) = self
                .condvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
            if result.timed_out() && !guard.held {
                return false;
            }
        }
        true
    }
}

/// Handle to a one-shot hold armed on [`crate::MockServer`].
///
/// Dropping the handle releases any waiting request automatically so a failing
/// test cannot leave the mock server blocked.
pub struct MethodHold {
    method: String,
    gate: Arc<HoldGate>,
}

impl MethodHold {
    /// Block until a matching `/jmap` request hits this hold, or panic on timeout.
    pub fn wait_until_held(&self, timeout: Duration) {
        assert!(
            self.try_wait_until_held(timeout),
            "no `{}` request arrived at mock hold within {timeout:?}",
            self.method
        );
    }

    /// Block until a matching `/jmap` request hits this hold or `timeout` elapses.
    pub fn try_wait_until_held(&self, timeout: Duration) -> bool {
        self.gate.wait_until_held(timeout)
    }

    /// Return whether a matching `/jmap` request has arrived at this hold.
    pub fn is_held(&self) -> bool {
        self.gate.is_held()
    }

    /// Release the held request so the server resumes handling it.
    pub fn release(self) {
        self.gate.release();
    }
}

impl Drop for MethodHold {
    fn drop(&mut self) {
        self.gate.release();
    }
}

/// Handle to a hold on the response head of each new `/eventsource` request.
///
/// A held client has no stream, so its push has not connected yet. Dropping
/// the handle releases the held requests.
pub struct EventSourceHold {
    pub(crate) gate: Arc<HoldGate>,
    pub(crate) state: Arc<Mutex<crate::ServerState>>,
}

impl EventSourceHold {
    /// Lets the held requests and the later ones get their streams.
    pub fn release(self) {}
}

impl Drop for EventSourceHold {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .event_source
            .hold = None;
        self.gate.release();
    }
}

struct PendingHold {
    method: String,
    point: HoldPoint,
    gate: Arc<HoldGate>,
}

#[derive(Default)]
struct QueueInner {
    pending: VecDeque<PendingHold>,
    active: Vec<Arc<HoldGate>>,
    workers: Vec<JoinHandle<()>>,
}

/// Thread-safe registry of armed holds and parked request threads.
#[derive(Default)]
pub(crate) struct HoldQueue {
    inner: Mutex<QueueInner>,
}

impl HoldQueue {
    pub(crate) fn arm(&self, method: String, point: HoldPoint) -> MethodHold {
        let gate = Arc::new(HoldGate::new());
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.pending.push_back(PendingHold {
            method: method.clone(),
            point,
            gate: Arc::clone(&gate),
        });
        MethodHold { method, gate }
    }

    /// Pop the first pending hold whose method name appears in `body`.
    pub(crate) fn take_matching(&self, body: &[u8]) -> Option<(HoldPoint, Arc<HoldGate>)> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.pending.is_empty() {
            return None;
        }
        let methods = request_method_names(body);
        if methods.is_empty() {
            return None;
        }
        let position = inner
            .pending
            .iter()
            .position(|entry| methods.iter().any(|name| name == &entry.method))?;
        let entry = inner.pending.remove(position)?;
        inner.active.push(Arc::clone(&entry.gate));
        Some((entry.point, entry.gate))
    }

    pub(crate) fn record_worker(&self, handle: JoinHandle<()>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.workers.push(handle);
    }

    /// Release all pending and active holds and join parked worker threads.
    pub(crate) fn release_all_and_join(&self) {
        let workers = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for entry in inner.pending.drain(..) {
                entry.gate.release();
            }
            for gate in inner.active.drain(..) {
                gate.release();
            }
            std::mem::take(&mut inner.workers)
        };
        for worker in workers {
            let _ = worker.join();
        }
    }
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
