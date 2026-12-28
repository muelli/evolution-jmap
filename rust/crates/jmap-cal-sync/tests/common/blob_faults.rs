// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport whose blob downloads fail while the API calls succeed.

#![allow(dead_code)]

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, ClientBuilder, Credentials};
use serde_json::{Value, json};

/// The start of the id that a stored blob gets with [`BlobFault::rename_stored_blobs`].
const STORED: &str = "stored-";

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
    rename: Arc<AtomicBool>,
    shrink: Arc<AtomicBool>,
    swap: Arc<AtomicBool>,
    after_write: Arc<Mutex<Option<Hook>>>,
}

type Hook = Box<dyn FnOnce() + Send>;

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

    /// Each link of a stored event has a different `blobId` than the upload, as with Stalwart.
    pub fn rename_stored_blobs(&self) {
        self.rename.store(true, Ordering::Relaxed);
    }

    /// Each link of a stored event has a smaller `size` than the upload.
    pub fn shrink_stored_files(&self) {
        self.shrink.store(true, Ordering::Relaxed);
    }

    /// The links of a stored event have their keys in the opposite order.
    pub fn swap_stored_keys(&self) {
        self.swap.store(true, Ordering::Relaxed);
    }

    /// Runs `hook` after the next write of an event. The answer of that write has no read.
    pub fn after_write(&self, hook: impl FnOnce() + Send + 'static) {
        *self.after_write.lock().unwrap() = Some(Box::new(hook));
    }

    /// Runs the hook of [`BlobFault::after_write`] if `answer` is the answer of a write.
    fn finish_write(&self, answer: &mut Value) {
        let calls = answer["methodResponses"].as_array_mut().unwrap();
        if calls.iter().any(|call| call[0] == "CalendarEvent/set")
            && let Some(hook) = self.after_write.lock().unwrap().take()
        {
            calls.retain(|call| call[0] != "CalendarEvent/get");
            hook();
        }
    }

    fn change_links(&self, value: &mut Value) {
        if self.swap.load(Ordering::Relaxed)
            && let Some(links) = value.get_mut("links").and_then(Value::as_object_mut)
        {
            let keys: Vec<String> = links.keys().rev().cloned().collect();
            *links = keys.into_iter().zip(links.values().cloned()).collect();
        }
        match value {
            Value::Object(link) if link.get("@type") == Some(&json!("Link")) => {
                if let Some(blob) = link.get("blobId").and_then(Value::as_str) {
                    link.insert("blobId".into(), json!(format!("{STORED}{blob}")));
                }
                if let (true, Some(size)) = (
                    self.shrink.load(Ordering::Relaxed),
                    link.get("size").and_then(Value::as_u64),
                ) {
                    link.insert("size".into(), json!(size - 1));
                }
            }
            Value::Object(map) => map.values_mut().for_each(|value| self.change_links(value)),
            Value::Array(list) => list.iter_mut().for_each(|value| self.change_links(value)),
            _ => {}
        }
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

impl BlobTransport {
    /// Sends the request, with other blob ids on each side after `rename_stored_blobs`.
    fn send(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if !self.fault.rename.load(Ordering::Relaxed) || request.url.contains("/upload/") {
            return self.inner.execute(request);
        }
        let url = request.url.replace(STORED, "");
        let body = request.body.map(|body| match std::str::from_utf8(body) {
            Ok(text) => Cow::Owned(text.replace(STORED, "").into_bytes()),
            Err(_) => Cow::Borrowed(body),
        });
        let mut response = self.inner.execute(HttpRequest {
            url: &url,
            body: body.as_deref(),
            ..request
        })?;
        if let Ok(mut answer) = serde_json::from_slice::<Value>(&response.body)
            && answer.get("methodResponses").is_some()
        {
            self.fault.finish_write(&mut answer);
            self.fault.change_links(&mut answer);
            response.body = serde_json::to_vec(&answer).unwrap();
        }
        Ok(response)
    }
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
            None => self.send(request),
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
    blob_builder(fault)
        .max_rate_limit_retries(0)
        .connect(origin, Credentials::none())
        .unwrap()
}

/// A client builder with the transport that counts the downloads and lets them fail.
pub fn blob_builder(fault: &BlobFault) -> ClientBuilder {
    Client::builder().transport(BlobTransport {
        inner: UreqTransport::default(),
        fault: fault.clone(),
    })
}
