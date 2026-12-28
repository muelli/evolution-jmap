// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport whose blob downloads fail while the API calls succeed.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};

#[derive(Clone, Copy)]
enum Failure {
    Status(u16),
    Lost,
}

/// How each download fails now. The default lets each one through.
#[derive(Clone, Default)]
pub struct BlobFault(Arc<Mutex<Option<Failure>>>);

impl BlobFault {
    /// Each download gets the HTTP `status`, or a lost connection for `None`.
    pub fn set(&self, status: Option<u16>) {
        *self.0.lock().unwrap() = Some(status.map_or(Failure::Lost, Failure::Status));
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }
}

struct BlobTransport {
    inner: UreqTransport,
    fault: BlobFault,
}

impl Transport for BlobTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let failure = *self.fault.0.lock().unwrap();
        match failure.filter(|_| request.url.contains("/download/")) {
            None => self.inner.execute(request),
            Some(Failure::Lost) => Err(TransportError::Failed("connection lost".into())),
            Some(Failure::Status(status)) => Ok(HttpResponse {
                status,
                content_type: None,
                body: Vec::new(),
                final_url: request.url.to_string(),
            }),
        }
    }
}

/// A client on `origin` whose downloads fail as `fault` tells.
pub fn blob_client(origin: &str, fault: &BlobFault) -> Client {
    Client::builder()
        .transport(BlobTransport {
            inner: UreqTransport::default(),
            fault: fault.clone(),
        })
        .max_rate_limit_retries(0)
        .connect(origin, Credentials::none())
        .unwrap()
}
