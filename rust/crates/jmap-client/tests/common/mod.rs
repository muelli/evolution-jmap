// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared bounded wait helpers for `jmap-client` integration tests.
//!
//! Any test server or worker thread that blocks on a socket or channel must
//! have an explicit upper bound so a defect fails fast instead of stalling
//! the test runner.

#![allow(dead_code)]

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

struct SignalOnDrop(mpsc::Sender<()>);

impl Drop for SignalOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// A thread handle paired with a completion channel so waiting on it can time out.
pub struct BoundedThread<T> {
    handle: Option<thread::JoinHandle<T>>,
    done_rx: mpsc::Receiver<()>,
    label: &'static str,
}

impl<T: Send + 'static> BoundedThread<T> {
    /// Spawn a thread whose exit (normal or panic) signals completion.
    pub fn spawn<F>(label: &'static str, f: F) -> Self
    where
        F: FnOnce() -> T + Send + 'static,
    {
        let (done_tx, done_rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let _signal = SignalOnDrop(done_tx);
            f()
        });
        Self {
            handle: Some(handle),
            done_rx,
            label,
        }
    }

    /// Wait up to `timeout` for the thread to exit, then join and return its result.
    pub fn join_timeout(mut self, timeout: Duration) -> T {
        self.done_rx.recv_timeout(timeout).unwrap_or_else(|err| {
            panic!(
                "thread '{}' did not finish within {:?}: {err}",
                self.label, timeout
            )
        });
        self.handle
            .take()
            .expect("join handle present")
            .join()
            .unwrap_or_else(|_| panic!("thread '{}' panicked", self.label))
    }

    /// Wait up to `timeout` for the thread to exit and ignore its return value or panic.
    pub fn finish_within(mut self, timeout: Duration) {
        self.done_rx.recv_timeout(timeout).unwrap_or_else(|err| {
            panic!(
                "thread '{}' did not finish within {:?}: {err}",
                self.label, timeout
            )
        });
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// Accept one TCP connection from `listener` until `stop` is set or `timeout` elapses.
///
/// Configures the accepted stream back to blocking mode with bounded read and
/// write timeouts so mock server threads cannot stall indefinitely on I/O.
pub fn accept_bounded(
    listener: &TcpListener,
    stop: &AtomicBool,
    timeout: Duration,
) -> Option<TcpStream> {
    let _ = listener.set_nonblocking(true);
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return None;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(timeout));
                let _ = stream.set_write_timeout(Some(timeout));
                return Some(stream);
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return None,
        }
    }
}

/// Helper for tests that just need a shared stop flag alongside `accept_bounded`.
pub fn stop_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}
