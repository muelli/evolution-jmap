// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `ci/coverage.sh` runs the daemon as a child process (`common::Mockd`); a
//! coverage build only writes that child's profile on a normal process
//! exit, never on `SIGKILL`. This pins the daemon's own half: it must
//! leave its park loop and exit successfully on `SIGTERM`.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_sigterm_stops_the_daemon_with_a_successful_exit() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jmap-mockd"))
        .arg("--port")
        .arg("0")
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn jmap-mockd");

    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout);
    let mut first_line = String::new();
    reader
        .read_line(&mut first_line)
        .expect("a readable startup line");

    let pid = child.id();
    // SAFETY: `pid` names the child this test just spawned and still holds
    // (no reuse), and `SIGTERM` is a plain signal number with no payload.
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    assert_eq!(rc, 0, "kill(2) failed: {}", std::io::Error::last_os_error());

    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the child") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "jmap-mockd did not exit within 5s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    assert!(status.success(), "expected a clean exit, got {status}");
}
