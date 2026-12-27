// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The read of an object in the request that writes it.
//!
//! An update names the id for the `/get`. A create has no id before the answer, and a result
//! reference (RFC 8620 §3.7) cannot take it out of the `created` map. Thus a `/query` for the
//! `uid` of the new object gives the ids.

use jmap_proto::Id;
use jmap_proto::methods::{GetRequest, GetResponse, QueryRequest, SetRequest, SetResponse};
use jmap_proto::request::{Invocation, ResultReference};
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::client::Client;

/// The most objects that a `/query` for one `uid` may name, for a server that ignores the filter.
const MAX_SAME_UID: u64 = 10;

/// The calls that go out after a `/set`. The default has none.
#[derive(Default)]
pub(crate) struct ReadBack {
    pub(crate) calls: Vec<Invocation>,
    /// The call id of each `/get`.
    gets: Vec<String>,
}

impl Client {
    /// The calls that read the one object that `set` creates or updates: a `/get` for each entry
    /// of `properties`.
    ///
    /// `None` when `set` has a different number of objects, when a new object has no `uid`, or
    /// when the server does not take this number of calls in one request.
    pub(crate) fn read_back<T>(
        &self,
        object: &str,
        set: &SetRequest<T>,
        uid_of: impl Fn(&T) -> Option<String>,
        properties: &[Option<&[&str]>],
    ) -> Option<ReadBack> {
        let mut created = set.create.iter().flat_map(|create| create.values());
        let mut updated = set.update.iter().flat_map(|update| update.keys());
        let account_id = &set.account_id;
        let mut calls = Vec::new();
        let request = match (created.next(), updated.next()) {
            (Some(new), None) => {
                let query_id = self.next_call_id();
                let mut query =
                    QueryRequest::new(account_id.clone()).filter(json!({ "uid": uid_of(new)? }));
                query.limit = Some(MAX_SAME_UID);
                let method = format!("{object}/query");
                calls.push(Invocation::new(&method, &query, &query_id).ok()?);
                GetRequest::all(account_id.clone())
                    .ids_ref(ResultReference::new(query_id, method, "/ids"))
            }
            (None, Some(id)) => GetRequest::ids(account_id.clone(), [id.clone()]),
            _ => return None,
        };
        let destroys = set.destroy.as_ref().is_some_and(|ids| !ids.is_empty());
        if created.next().is_some() || updated.next().is_some() || destroys {
            return None;
        }
        let mut gets = Vec::new();
        for names in properties {
            let mut request = request.clone();
            request.properties = names.map(|names| names.iter().map(|&n| n.to_owned()).collect());
            let call_id = self.next_call_id();
            calls.push(Invocation::new(format!("{object}/get"), &request, &call_id).ok()?);
            gets.push(call_id);
        }
        self.takes_calls_in_one_request(1 + calls.len() as u64)
            .then_some(ReadBack { calls, gets })
    }
}

impl ReadBack {
    /// The answer to the `/get` number `get`, with only the written object.
    ///
    /// `None` when the write failed, or when the answer does not have the object one time in the
    /// state after the write. An answer of a different state can be older than the write.
    pub(crate) fn object_of<T: DeserializeOwned>(
        &self,
        get: usize,
        answers: &[Invocation],
        written: &SetResponse<T>,
        id_of: impl Fn(&T) -> Option<&Id>,
    ) -> Option<GetResponse<T>> {
        let created = written.created.iter().flat_map(|created| created.values());
        let updated = written.updated.iter().flat_map(|updated| updated.keys());
        let id = created.filter_map(&id_of).chain(updated).next()?;
        let call_id = self.gets.get(get)?;
        let answer = answers.iter().find(|answer| answer.call_id == *call_id)?;
        let read = answer.parse::<GetResponse<T>>().inspect_err(
            |error| tracing::debug!(%error, "no usable read in the request of the write"),
        );
        let mut read = read.ok()?;
        read.list.retain(|object| id_of(object) == Some(id));
        let current = written.new_state.as_ref() == Some(&read.state);
        (current && read.list.len() == 1).then_some(read)
    }
}
