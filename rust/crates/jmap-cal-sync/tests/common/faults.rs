// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport that fails each API call in a way the test selects, as an
//! expired sign-in, a busy server, a server fault, an outage or a cancel.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use jmap_client::transport::{
    CancelFlag, HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};

/// How the transport fails an API call.
#[derive(Clone, Debug)]
pub enum Fault {
    /// The server answers with this HTTP status and an RFC 7807 problem body.
    Status(u16),
    /// The connection fails, as when the network is down.
    Offline,
    /// The server answers the first call in full, then the caller cancels.
    CancelAfterFirstCall,
}

/// The fault that applies now. `None` lets each call through.
#[derive(Clone, Default)]
pub struct Switch(Arc<Mutex<Option<Fault>>>);

impl Switch {
    pub fn set(&self, fault: Fault) {
        *self.0.lock().unwrap() = Some(fault);
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap() = None;
    }

    fn get(&self) -> Option<Fault> {
        self.0.lock().unwrap().clone()
    }
}

/// Sends each request to a real transport, unless the switch selects a fault
/// for an API call. The session request at connect always goes through.
pub struct FaultTransport {
    inner: UreqTransport,
    switch: Switch,
    cancel: CancelFlag,
}

impl Transport for FaultTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let api_call = matches!(request.method, HttpMethod::Post);
        match self.switch.get().filter(|_| api_call) {
            None => self.inner.execute(request),
            Some(Fault::Offline) => Err(TransportError::Failed(
                "connection refused (test fault)".into(),
            )),
            Some(Fault::Status(status)) => Ok(HttpResponse {
                status,
                content_type: Some("application/problem+json".into()),
                body: format!(r#"{{"type":"about:blank","status":{status}}}"#).into_bytes(),
                final_url: request.url.to_string(),
            }),
            Some(Fault::CancelAfterFirstCall) => {
                let response = self.inner.execute(request);
                self.cancel.cancel();
                self.switch.clear();
                response
            }
        }
    }
}

/// A client on `origin` whose API calls fail as `switch` selects.
pub fn faulty_client(origin: &str, switch: &Switch) -> (Client, CancelFlag) {
    let cancel = CancelFlag::new();
    let transport = FaultTransport {
        inner: UreqTransport::default(),
        switch: switch.clone(),
        cancel: cancel.clone(),
    };
    let client = Client::builder()
        .transport(transport)
        .cancel_flag(cancel.clone())
        .max_rate_limit_retries(1)
        .connect(origin, Credentials::none())
        .unwrap();
    (client, cancel)
}
