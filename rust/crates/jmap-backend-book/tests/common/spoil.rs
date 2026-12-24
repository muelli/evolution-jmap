// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport that gives chosen objects of each `/get` answer a value of the
//! wrong type, as a server that sends one bad object. It also records the ids
//! that each `/get` asks for.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use serde_json::Value;

/// The bad values by object id, and the ids of each `/get` request.
#[derive(Clone, Default)]
pub struct Spoil {
    bad: Arc<Mutex<BTreeMap<String, (String, Value)>>>,
    asked: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Spoil {
    /// Gives the property `property` of the object `id` the value `value` in each answer.
    pub fn set(&self, id: &str, property: &str, value: Value) {
        self.bad
            .lock()
            .unwrap()
            .insert(id.to_owned(), (property.to_owned(), value));
    }

    /// Lets each object through unchanged.
    pub fn clear(&self) {
        self.bad.lock().unwrap().clear();
    }

    /// The ids of each `/get` with ids since the last call, in order.
    pub fn take_asked(&self) -> Vec<Vec<String>> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    fn record(&self, body: &[u8]) {
        let Ok(request) = serde_json::from_slice::<Value>(body) else {
            return;
        };
        for call in request["methodCalls"].as_array().into_iter().flatten() {
            let is_get = call[0].as_str().is_some_and(|name| name.ends_with("/get"));
            if let (true, Some(ids)) = (is_get, call[1]["ids"].as_array()) {
                let ids = ids
                    .iter()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect();
                self.asked.lock().unwrap().push(ids);
            }
        }
    }

    fn spoil(&self, body: &[u8]) -> Option<Vec<u8>> {
        let mut response = serde_json::from_slice::<Value>(body).ok()?;
        let bad = self.bad.lock().unwrap();
        for answer in response["methodResponses"].as_array_mut()? {
            if !answer[0]
                .as_str()
                .is_some_and(|name| name.ends_with("/get"))
            {
                continue;
            }
            for object in answer[1]["list"].as_array_mut().into_iter().flatten() {
                let id = object["id"].as_str().unwrap_or_default().to_owned();
                if let Some((property, value)) = bad.get(&id) {
                    object[property.as_str()] = value.clone();
                }
            }
        }
        serde_json::to_vec(&response).ok()
    }
}

struct SpoilTransport {
    inner: UreqTransport,
    spoil: Spoil,
}

impl Transport for SpoilTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let api_call = matches!(request.method, HttpMethod::Post);
        if api_call {
            self.spoil.record(request.body.unwrap_or_default());
        }
        let mut response = self.inner.execute(request)?;
        if api_call && let Some(body) = self.spoil.spoil(&response.body) {
            response.body = body;
        }
        Ok(response)
    }
}

/// A client on `origin` whose answers `spoil` changes.
pub fn spoiled_client(origin: &str, spoil: &Spoil) -> Client {
    Client::builder()
        .transport(SpoilTransport {
            inner: UreqTransport::default(),
            spoil: spoil.clone(),
        })
        .connect(origin, Credentials::none())
        .unwrap()
}
