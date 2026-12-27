// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A transport that changes chosen objects of each `/get` answer, as a server
//! that sends one bad object. It also records the ids that each `/get` asks for.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use serde_json::Value;

/// What an answer does with an object.
#[derive(Clone)]
enum Change {
    Set(String, Value),
    LeaveOut,
    NotFound,
    Fail,
}

/// One change to the answers about an object.
#[derive(Clone)]
pub struct Flaw {
    change: Change,
    /// Only an answer to a `/get` with (`true`) or without `properties` has the flaw.
    named: Option<bool>,
    left: usize,
}

impl Flaw {
    fn new(change: Change) -> Self {
        Self {
            change,
            named: None,
            left: usize::MAX,
        }
    }

    /// The property `property` has the value `value`.
    pub fn set(property: &str, value: Value) -> Self {
        Self::new(Change::Set(property.to_owned(), value))
    }

    /// The answer does not mention the object.
    pub fn leave_out() -> Self {
        Self::new(Change::LeaveOut)
    }

    /// The answer has the object in `notFound`.
    pub fn not_found() -> Self {
        Self::new(Change::NotFound)
    }

    /// The answer that has the object is a `serverFail` error.
    pub fn fail() -> Self {
        Self::new(Change::Fail)
    }

    /// Only the next answer about the object has the flaw.
    pub fn once(mut self) -> Self {
        self.left = 1;
        self
    }

    /// Only a `/get` that names `properties` has the flaw.
    pub fn when_named(mut self) -> Self {
        self.named = Some(true);
        self
    }

    /// Only a `/get` for all properties has the flaw.
    pub fn when_not_named(mut self) -> Self {
        self.named = Some(false);
        self
    }
}

/// The flaws by object id, and the ids of each `/get` request.
#[derive(Clone, Default)]
pub struct Spoil {
    bad: Arc<Mutex<BTreeMap<String, Flaw>>>,
    asked: Arc<Mutex<Vec<Vec<String>>>>,
}

impl Spoil {
    /// Gives the property `property` of the object `id` the value `value` in each answer.
    pub fn set(&self, id: &str, property: &str, value: Value) {
        self.add(id, Flaw::set(property, value));
    }

    /// Gives the answers about the object `id` the flaw `flaw`.
    pub fn add(&self, id: &str, flaw: Flaw) {
        self.bad.lock().unwrap().insert(id.to_owned(), flaw);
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

    /// Records the ids of each `/get` that takes them from an earlier call of `request`.
    fn record_chained(&self, request: &[u8], body: &[u8]) {
        let parse = |body| serde_json::from_slice::<Value>(body).unwrap_or_default();
        let (request, response) = (parse(request), parse(body));
        let answers = response["methodResponses"].as_array();
        for call in request["methodCalls"].as_array().into_iter().flatten() {
            let answer = answers.and_then(|all| all.iter().find(|answer| answer[2] == call[2]));
            if let (true, Some(answer)) = (call[1]["#ids"].is_object(), answer) {
                let list = answer[1]["list"].as_array().into_iter().flatten();
                let ids = list
                    .filter_map(|object| object["id"].as_str().map(str::to_owned))
                    .collect();
                self.asked.lock().unwrap().push(ids);
            }
        }
    }

    fn spoil(&self, request: &[u8], body: &[u8]) -> Option<Vec<u8>> {
        let request = serde_json::from_slice::<Value>(request).ok()?;
        let named: Vec<&Value> = request["methodCalls"]
            .as_array()?
            .iter()
            .filter(|call| call[1]["properties"].is_array())
            .map(|call| &call[2])
            .collect();
        let mut response = serde_json::from_slice::<Value>(body).ok()?;
        let mut bad = self.bad.lock().unwrap();
        for answer in response["methodResponses"].as_array_mut()? {
            if !answer[0]
                .as_str()
                .is_some_and(|name| name.ends_with("/get"))
            {
                continue;
            }
            let is_named = named.contains(&&answer[2]);
            let Some(list) = answer[1]["list"].as_array_mut() else {
                continue;
            };
            let mut not_found = Vec::new();
            let mut fails = false;
            list.retain_mut(|object| {
                let id = object["id"].clone();
                let Some(flaw) = bad.get_mut(id.as_str().unwrap_or_default()).filter(|flaw| {
                    flaw.left > 0 && flaw.named.is_none_or(|named| named == is_named)
                }) else {
                    return true;
                };
                flaw.left -= 1;
                match &flaw.change {
                    Change::Set(property, value) => {
                        object[property.as_str()] = value.clone();
                        return true;
                    }
                    Change::LeaveOut => {}
                    Change::NotFound => not_found.push(id),
                    Change::Fail => fails = true,
                }
                false
            });
            if let Some(answered) = answer[1]["notFound"].as_array_mut() {
                answered.extend(not_found);
            }
            if fails {
                answer[0] = Value::from("error");
                answer[1] = serde_json::json!({"type": "serverFail"});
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
        let asked = request.body.unwrap_or_default();
        if api_call {
            self.spoil.record(asked);
        }
        let mut response = self.inner.execute(request)?;
        if api_call {
            self.spoil.record_chained(asked, &response.body);
        }
        if api_call && let Some(body) = self.spoil.spoil(asked, &response.body) {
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
