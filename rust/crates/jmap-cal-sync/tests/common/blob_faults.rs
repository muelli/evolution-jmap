// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport whose blob downloads fail while the API calls succeed.

#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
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
pub struct BlobFault {
    failure: Arc<Mutex<Option<Failure>>>,
    /// The only blob whose download fails. `None` is each blob.
    only: Arc<Mutex<Option<String>>>,
    downloads: Arc<AtomicUsize>,
}

impl BlobFault {
    /// Each download gets the HTTP `status`, or a lost connection for `None`.
    pub fn set(&self, status: Option<u16>) {
        *self.failure.lock().unwrap() = Some(status.map_or(Failure::Lost, Failure::Status));
    }

    /// Only the download of `blob` fails.
    pub fn only(&self, blob: &str) {
        *self.only.lock().unwrap() = Some(blob.to_owned());
    }

    pub fn clear(&self) {
        *self.failure.lock().unwrap() = None;
    }

    pub fn downloads(&self) -> usize {
        self.downloads.load(Ordering::Relaxed)
    }

    pub fn reset_downloads(&self) {
        self.downloads.store(0, Ordering::Relaxed);
    }
}

struct BlobTransport {
    inner: UreqTransport,
    fault: BlobFault,
}

impl Transport for BlobTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_download = request.url.contains("/download/");
        if is_download {
            self.fault.downloads.fetch_add(1, Ordering::Relaxed);
        }
        let failure = *self.fault.failure.lock().unwrap();
        let only = self.fault.only.lock().unwrap().clone();
        let fails = is_download && only.is_none_or(|blob| request.url.contains(&blob));
        match failure.filter(|_| fails) {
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
