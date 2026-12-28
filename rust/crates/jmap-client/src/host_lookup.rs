// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Host name lookups bounded by a deadline and a cancel flag.
//!
//! The system resolver has no timeout parameter, so each lookup runs on a
//! helper thread. A caller that gives up leaves the thread to end when the
//! resolver returns; at most [`MAX_LOOKUPS`] such threads exist at a time.

use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const MAX_LOOKUPS: usize = 8;
const POLL: Duration = Duration::from_millis(50);
static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

type LookupFn = fn(&str) -> io::Result<Vec<SocketAddr>>;

#[derive(Debug)]
pub(crate) enum LookupError {
    Cancelled,
    Failed(String),
}

/// Resolves `dial` (`host:port`), or fails at `deadline` or when `is_cancelled` returns true.
pub(crate) fn resolve(
    dial: &str,
    deadline: Instant,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<SocketAddr>, LookupError> {
    resolve_with(
        &LOOKUPS,
        MAX_LOOKUPS,
        system_lookup,
        dial,
        deadline,
        is_cancelled,
    )
}

/// Connects to the first of `addrs` that answers before `deadline`.
///
/// Returns `Ok(None)` if `is_cancelled` is true before a connection.
pub(crate) fn connect(
    addrs: &[SocketAddr],
    deadline: Instant,
    is_cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<TcpStream>> {
    connect_addrs_within(addrs, deadline, is_cancelled, TcpStream::connect_timeout)
}

/// [`connect`] with `dial` for the connection to one address.
///
/// Each address gets half of the time that is left, and the last one gets all of it.
/// Thus an address that never answers, as with a broken IPv6 route, does not use up the time.
fn connect_addrs_within<S>(
    addrs: &[SocketAddr],
    deadline: Instant,
    is_cancelled: &dyn Fn() -> bool,
    mut dial: impl FnMut(&SocketAddr, Duration) -> io::Result<S>,
) -> io::Result<Option<S>> {
    let mut last_error = None;
    for (at, addr) in addrs.iter().enumerate() {
        if is_cancelled() {
            return Ok(None);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let last = at + 1 == addrs.len();
        let share = if last { left } else { left / 2 };
        if share.is_zero() {
            break;
        }
        match dial(addr, share) {
            Ok(stream) => return Ok(Some(stream)),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "could not connect to the server in time",
        )
    }))
}

fn system_lookup(dial: &str) -> io::Result<Vec<SocketAddr>> {
    #[cfg(test)]
    if dial.starts_with(tests::STALLED_HOST) {
        thread::sleep(tests::STALL);
        return Err(io::Error::other("stalled lookup"));
    }
    dial.to_socket_addrs().map(Iterator::collect)
}

/// Releases a lookup slot, also when the lookup panics.
struct Slot(&'static AtomicUsize);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn resolve_with(
    slots: &'static AtomicUsize,
    max: usize,
    lookup: LookupFn,
    dial: &str,
    deadline: Instant,
    is_cancelled: &dyn Fn() -> bool,
) -> Result<Vec<SocketAddr>, LookupError> {
    if let Ok(addr) = dial.parse::<SocketAddr>() {
        tracing::trace!(dial = %dial, addrs = %addr, "resolved host");
        return Ok(vec![addr]);
    }
    let timed_out = || LookupError::Failed(format!("timed out resolving {dial}"));
    let slot = loop {
        if is_cancelled() {
            return Err(LookupError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timed_out());
        }
        if slots
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < max).then_some(n + 1)
            })
            .is_ok()
        {
            break Slot(slots);
        }
        thread::sleep(remaining.min(POLL));
    };

    let (tx, rx) = mpsc::sync_channel(1);
    let owned = dial.to_owned();
    thread::Builder::new()
        .name("jmap-host-lookup".to_owned())
        .spawn(move || {
            let _slot = slot;
            let _ = tx.send(lookup(&owned));
        })
        .map_err(|e| LookupError::Failed(format!("failed to start a lookup thread: {e}")))?;

    loop {
        if is_cancelled() {
            return Err(LookupError::Cancelled);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timed_out());
        }
        match rx.recv_timeout(remaining.min(POLL)) {
            Ok(Ok(addrs)) => {
                tracing::trace!(dial = %dial, addrs = ?addrs, "resolved host");
                return Ok(addrs);
            }
            Ok(Err(e)) => {
                return Err(LookupError::Failed(format!(
                    "failed to resolve {dial}: {e}"
                )));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(LookupError::Failed(format!(
                    "failed to resolve {dial}: the lookup thread ended"
                )));
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A host whose lookup takes [`STALL`] and then fails.
    pub(crate) const STALLED_HOST: &str = "stalled-lookup.invalid";
    pub(crate) const STALL: Duration = Duration::from_secs(2);

    fn stalled(_: &str) -> io::Result<Vec<SocketAddr>> {
        thread::sleep(STALL);
        Err(io::Error::other("stalled lookup"))
    }

    #[test]
    fn a_lookup_waits_for_a_free_slot_until_the_deadline() {
        static SLOTS: AtomicUsize = AtomicUsize::new(0);
        let never = || false;
        let far = Instant::now() + Duration::from_millis(300);
        let first = resolve_with(&SLOTS, 1, stalled, "a.invalid:443", far, &never);
        assert!(matches!(first, Err(LookupError::Failed(_))), "{first:?}");
        assert_eq!(
            SLOTS.load(Ordering::SeqCst),
            1,
            "the stuck lookup keeps its slot"
        );

        let start = Instant::now();
        let near = start + Duration::from_millis(200);
        let second = resolve_with(&SLOTS, 1, |_| unreachable!(), "b.invalid:443", near, &never);
        assert!(matches!(second, Err(LookupError::Failed(_))), "{second:?}");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{:?}",
            start.elapsed()
        );

        let freed = Instant::now() + STALL + Duration::from_secs(3);
        while SLOTS.load(Ordering::SeqCst) != 0 {
            assert!(
                Instant::now() < freed,
                "the lookup thread did not give its slot back"
            );
            thread::sleep(POLL);
        }
    }

    #[test]
    fn an_address_literal_needs_no_lookup_thread() {
        static SLOTS: AtomicUsize = AtomicUsize::new(0);
        let deadline = Instant::now() + Duration::from_secs(1);
        let addrs = resolve_with(
            &SLOTS,
            0,
            |_| unreachable!(),
            "[::1]:8080",
            deadline,
            &|| false,
        )
        .expect("an address literal");
        assert_eq!(addrs, vec!["[::1]:8080".parse().unwrap()]);
    }

    #[test]
    fn an_address_that_never_answers_leaves_time_for_the_next_one() {
        let addrs: Vec<SocketAddr> = vec![
            "[2001:db8::1]:443".parse().unwrap(),
            "127.0.0.1:443".parse().unwrap(),
        ];
        let deadline = Instant::now() + Duration::from_millis(400);
        let connected = connect_addrs_within(&addrs, deadline, &|| false, |addr, timeout| {
            if addr.is_ipv6() {
                thread::sleep(timeout);
                return Err(io::ErrorKind::TimedOut.into());
            }
            Ok(*addr)
        });
        assert_eq!(
            connected.expect("the second address answers"),
            Some(addrs[1])
        );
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
        let mut seen_timeouts = Vec::new();
        let res: io::Result<Option<()>> =
            connect_addrs_within(&addrs, deadline, &|| false, |_addr, timeout| {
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
