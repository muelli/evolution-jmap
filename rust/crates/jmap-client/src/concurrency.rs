// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Concurrency bounding for requests and uploads (RFC 8620 §2).
//!
//! Servers declare `maxConcurrentRequests` and `maxConcurrentUpload` in their
//! `urn:ietf:params:jmap:core` session capability.
//!
//! A conforming client must not issue more concurrent requests or uploads
//! than the server limit.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::Error;
use crate::transport::CancelFlag;

/// How often a request goes out to a server that refuses it because of
/// `maxConcurrentRequests` or `maxConcurrentUpload`. The waits take 5 s at most.
const BUSY_ATTEMPTS: u32 = 8;

/// After one request used all its waits, a new request does not wait for this
/// time. Else each request of a loop waits 5 s while the server stays busy.
const BUSY_PAUSE: Duration = Duration::from_secs(10);

/// When a request last used all its waits, for each of the two limits.
#[derive(Debug, Default)]
pub(crate) struct BusyPauses {
    requests: Option<Instant>,
    uploads: Option<Instant>,
}

impl BusyPauses {
    /// Ends the pause when the server answers. The answer to a request that is
    /// not an upload says nothing about the limit for uploads.
    pub(crate) fn answered(&mut self, is_upload: bool) {
        self.requests = None;
        if is_upload {
            self.uploads = None;
        }
    }
}

/// The waits of one request for a server that is busy with other requests of
/// the user. Other clients of the user count for the limit too, so
/// [`ConcurrencyLimiter`] cannot prevent the refusal.
#[derive(Debug, Default)]
pub(crate) struct BusyWaits {
    refusals: u32,
}

impl BusyWaits {
    /// The wait before `error` lets the request go out again, or `None` when
    /// the error is final.
    ///
    /// The server did not process a request that it refuses for a limit
    /// (RFC 8620 §3.6.1), so also a `/set` can go out again. A 429 has its own
    /// rule, which repeats only reads.
    ///
    /// `pauses` are those of this client.
    pub(crate) fn next(&mut self, error: &Error, pauses: &Mutex<BusyPauses>) -> Option<Duration> {
        let Error::Http {
            status,
            problem: Some(problem),
        } = error
        else {
            return None;
        };
        let limit = problem.extra.get("limit").and_then(|limit| limit.as_str());
        if *status == 429 || problem.error_type != jmap_proto::error::request::LIMIT {
            return None;
        }
        let mut pauses = pauses.lock().unwrap_or_else(PoisonError::into_inner);
        let gave_up_at = match limit {
            Some("maxConcurrentRequests") => &mut pauses.requests,
            Some("maxConcurrentUpload") => &mut pauses.uploads,
            _ => return None,
        };
        self.refusals += 1;
        if self.refusals == 1 && gave_up_at.is_some_and(|at| at.elapsed() < BUSY_PAUSE) {
            return None;
        }
        if self.refusals >= BUSY_ATTEMPTS {
            *gave_up_at = Some(Instant::now());
            return None;
        }
        let wait = Duration::from_millis(50 << (self.refusals - 1));
        Some(apply_jitter(wait.min(Duration::from_secs(2))))
    }
}

/// Tracks in-flight operations against an advertised concurrency limit.
#[derive(Debug)]
pub(crate) struct ConcurrencyLimiter {
    state: Mutex<LimiterState>,
    cvar: Condvar,
}

#[derive(Debug)]
struct LimiterState {
    limit: usize,
    in_flight: usize,
}

impl ConcurrencyLimiter {
    /// Create a limiter with an optional limit.
    ///
    /// When `limit` is `None`, concurrency is unbounded.
    /// When `limit` is `Some(n)`, at most `max(1, n)` operations run at once.
    pub(crate) fn new(limit: Option<u64>) -> Self {
        let limit = parse_limit(limit);
        Self {
            state: Mutex::new(LimiterState {
                limit,
                in_flight: 0,
            }),
            cvar: Condvar::new(),
        }
    }

    /// Update the concurrency limit, e.g. after a session refresh.
    pub(crate) fn set_limit(&self, limit: Option<u64>) {
        let new_limit = parse_limit(limit);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.limit = new_limit;
        self.cvar.notify_all();
    }

    /// Acquire a permit to execute one operation.
    ///
    /// Blocks until an in-flight slot becomes available or the request is cancelled.
    pub(crate) fn acquire<'a>(
        &'a self,
        cancel: Option<&CancelFlag>,
    ) -> Result<ConcurrencyPermit<'a>, Error> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while state.in_flight >= state.limit {
            if cancel.is_some_and(CancelFlag::is_cancelled) {
                return Err(Error::Cancelled);
            }
            let (next_state, _timeout) = self
                .cvar
                .wait_timeout(state, Duration::from_millis(50))
                .unwrap_or_else(PoisonError::into_inner);
            state = next_state;
        }
        if cancel.is_some_and(CancelFlag::is_cancelled) {
            return Err(Error::Cancelled);
        }
        state.in_flight += 1;
        Ok(ConcurrencyPermit { limiter: self })
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_flight = state.in_flight.saturating_sub(1);
        self.cvar.notify_one();
    }
}

fn parse_limit(limit: Option<u64>) -> usize {
    match limit {
        Some(0) => 1,
        Some(n) => n.try_into().unwrap_or(usize::MAX),
        None => usize::MAX,
    }
}

/// A permit representing an active slot under a [`ConcurrencyLimiter`].
///
/// Dropping the permit decrements the in-flight counter and wakes a waiting thread.
#[derive(Debug)]
pub(crate) struct ConcurrencyPermit<'a> {
    limiter: &'a ConcurrencyLimiter,
}

impl Drop for ConcurrencyPermit<'_> {
    fn drop(&mut self) {
        self.limiter.release();
    }
}

struct SimpleRng(u64);

impl SimpleRng {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x853c49e6748fea9b);
        Self(nanos ^ 0x9e3779b97f4a7c15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        self.0
    }

    fn next_ratio(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64)
    }
}

/// A random time between the half of `base` and `base`.
pub(crate) fn apply_jitter(base: Duration) -> Duration {
    let mut rng = SimpleRng::new();
    let factor = 0.5 + 0.5 * rng.next_ratio();
    base.mul_f64(factor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_request_waits_again_after_the_pause() {
        let problem = json!({
            "type": jmap_proto::error::request::LIMIT,
            "limit": "maxConcurrentRequests",
        });
        let error = Error::Http {
            status: 400,
            problem: serde_json::from_value(problem).unwrap(),
        };
        let gave_up = |ago: Duration| {
            Mutex::new(BusyPauses {
                requests: Instant::now().checked_sub(ago),
                uploads: None,
            })
        };

        let old = gave_up(BUSY_PAUSE + Duration::from_secs(1));
        assert!(BusyWaits::default().next(&error, &old).is_some());

        let recent = gave_up(Duration::from_secs(1));
        assert!(BusyWaits::default().next(&error, &recent).is_none());

        // A request that waits already goes on.
        let mut waits = BusyWaits { refusals: 1 };
        assert!(waits.next(&error, &recent).is_some());
    }
}
