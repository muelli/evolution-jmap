// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A TLS server in front of a plain one, with a certificate from a private CA.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};

/// The CA that signed the certificate of the front, in DER form.
pub const CA: &[u8] = include_bytes!("../fixtures/private-ca.der");

/// Starts a front for the plain server at `origin`, and returns its `https` origin.
pub fn start(origin: &str) -> String {
    let backend: SocketAddr = origin
        .strip_prefix("http://")
        .and_then(|addr| addr.parse().ok())
        .expect("a plain http origin with an address");
    let leaf = include_bytes!("../fixtures/private-ca-leaf.der");
    let key = include_bytes!("../fixtures/private-ca-leaf-key.der");
    let config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the default TLS versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(leaf.as_slice())],
                PrivatePkcs8KeyDer::from(key.as_slice()).into(),
            )
            .expect("the test certificate and its key");
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("local address");
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let config = Arc::clone(&config);
            thread::spawn(move || {
                // An error here is a client that closed or refused the certificate.
                let _ = forward(client, backend, config);
            });
        }
    });
    format!("https://{addr}")
}

fn forward(
    mut client: TcpStream,
    backend: SocketAddr,
    config: Arc<ServerConfig>,
) -> std::io::Result<()> {
    let mut backend = TcpStream::connect(backend)?;
    let mut tls = ServerConnection::new(config).map_err(std::io::Error::other)?;
    let poll = Some(Duration::from_millis(2));
    client.set_read_timeout(poll)?;
    backend.set_read_timeout(poll)?;
    let mut buffer = [0; 16 * 1024];
    loop {
        while tls.wants_write() {
            tls.write_tls(&mut client)?;
        }
        match tls.read_tls(&mut client) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                let state = tls.process_new_packets().map_err(std::io::Error::other);
                if state.is_err() {
                    // The alert tells the client why.
                    let _ = tls.write_tls(&mut client);
                }
                let mut left = state?.plaintext_bytes_to_read();
                while left > 0 {
                    let read = tls.reader().read(&mut buffer)?;
                    backend.write_all(&buffer[..read])?;
                    left -= read;
                }
            }
            Err(error) if is_timeout(&error) => {}
            Err(error) => return Err(error),
        }
        match backend.read(&mut buffer) {
            Ok(0) => {
                tls.send_close_notify();
                while tls.wants_write() {
                    tls.write_tls(&mut client)?;
                }
                return Ok(());
            }
            Ok(read) => tls.writer().write_all(&buffer[..read])?,
            Err(error) if is_timeout(&error) => {}
            Err(error) => return Err(error),
        }
    }
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}
