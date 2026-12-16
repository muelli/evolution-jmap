// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A `jmap-mockd` child process. Drop stops it.
pub struct Mockd {
    child: Child,
    pub origin: String,
}

impl Mockd {
    /// Spawn `jmap-mockd --port 0 <extra_args>` and wait for its origin.
    pub fn spawn(extra_args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jmap-mockd"))
            .arg("--port")
            .arg("0")
            .args(extra_args)
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn jmap-mockd");

        let stdout = child.stdout.take().expect("piped stdout");
        let mut reader = BufReader::new(stdout);
        let mut first_line = String::new();
        reader
            .read_line(&mut first_line)
            .expect("a readable startup line");
        let origin = first_line
            .trim_end()
            .strip_prefix("jmap-mockd listening on ")
            .unwrap_or_else(|| panic!("unexpected startup line: {first_line}"))
            .to_owned();

        std::thread::spawn(move || {
            let _ = std::io::copy(&mut reader, &mut std::io::sink());
        });

        Self { child, origin }
    }

    /// Send one HTTP request and return `(status_line, headers, body)`.
    pub fn request(&self, method: &str, path: &str, body: &[u8]) -> (String, Vec<String>, String) {
        self.request_with_headers(method, path, body, &[])
    }

    /// Send one HTTP request with `headers` ("Name: value") added.
    pub fn request_with_headers(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        headers: &[&str],
    ) -> (String, Vec<String>, String) {
        let address = self
            .origin
            .strip_prefix("http://")
            .expect("the mock serves plain HTTP");
        let mut stream = TcpStream::connect(address).expect("connect to the mock");

        let mut head = format!(
            "{method} {path} HTTP/1.1\r\n\
             Host: {address}\r\n\
             Content-Length: {}\r\n",
            body.len()
        );
        if !body.is_empty() {
            head.push_str("Content-Type: application/json\r\n");
        }
        for header in headers {
            head.push_str(header);
            head.push_str("\r\n");
        }
        head.push_str("Connection: close\r\n\r\n");

        stream.write_all(head.as_bytes()).expect("write headers");
        if !body.is_empty() {
            stream.write_all(body).expect("write body");
        }
        stream.flush().expect("flush the request");

        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read the response");
        let (head, body) = response
            .split_once("\r\n\r\n")
            .expect("a response with a header block");
        let mut lines = head.lines();
        let status = lines.next().expect("a status line").to_owned();
        let headers = lines.map(str::to_owned).collect();
        (status, headers, body.to_owned())
    }
}

impl Drop for Mockd {
    fn drop(&mut self) {
        // SIGTERM, not SIGKILL: `jmap-mockd` catches it and exits cleanly,
        // which is the only exit path a coverage build's profile-writing
        // atexit hook runs on. SIGKILL skips that hook; a coverage run
        // would then never measure the daemon's own binary at all.
        // SAFETY: `self.child`'s pid names the process this `Mockd` spawned
        // and still owns (no reuse); SIGTERM carries no payload.
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => break,
            }
        }
        // Did not exit in time (a wedged test run, not ordinary shutdown):
        // fall back to the old, unconditional stop.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
