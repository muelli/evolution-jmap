// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! All objects that a `/query` matches, with the state for the next `/changes`.

use std::collections::{BTreeMap, HashSet};

use jmap_proto::methods::{GetRequest, GetResponse, QueryRequest, QueryResponse};
use jmap_proto::request::{Invocation, ResultReference};
use jmap_proto::{Id, State};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::client::Client;
use crate::each::Each;
use crate::error::Error;

/// The size of the first page when the server does not tell its `maxObjectsInGet`.
const FALLBACK_OBJECTS_IN_GET: u64 = 50;

/// The result of [`Client::contact_list`] and [`Client::event_list`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Listing<T> {
    /// The state from before the query. A `/changes` from it tells each later change.
    pub state: State,
    /// Each id that the query matches.
    pub ids: Vec<Id>,
    /// The answer to a `/get` for `ids`.
    pub objects: GetResponse<T>,
}

/// The parts of a listing that came with the state.
struct FirstPage<T> {
    query: Option<QueryResponse>,
    objects: Option<GetResponse<T>>,
}

impl Client {
    /// Lists the objects of type `object` (such as `ContactCard`) that match `filter`.
    ///
    /// One request asks for the state, all ids and the first objects. Each part that it does
    /// not give, for example after a rate limit, then gets its own request.
    pub(crate) fn list_with_objects<T: DeserializeOwned, F: Serialize + Clone>(
        &self,
        using: &[&str],
        object: &str,
        account_id: &Id,
        filter: F,
        id_of: impl Fn(&T) -> Option<&Id>,
    ) -> Result<Listing<T>, Error> {
        let get = format!("{object}/get");
        let query = format!("{object}/query");

        let reads = self.first_page_calls(&get, &query, account_id, &filter)?;
        let nothing = GetRequest::ids(account_id.clone(), std::iter::empty::<Id>());
        let (state, answers) =
            self.call_with_reads(using, &get, &nothing, &BTreeMap::new(), &reads, |_| false)?;
        let state = serde_json::from_value::<GetResponse<Each<T>>>(state)?.state;
        let first = Self::first_page(&get, &reads, &answers, &id_of);

        let ids =
            self.query_every_id_after(using, &query, account_id, filter, None, first.query)?;
        let mut objects = first
            .objects
            .unwrap_or_else(|| GetResponse::new(account_id.clone(), state.clone(), Vec::new()));
        // The objects are from a query of their own. Only `ids` decides what the listing has.
        Self::keep_requested(&mut objects.list, &ids, &id_of);
        Self::keep_requested(&mut objects.invalid, &ids, |bad| bad.id.as_ref());
        // An object with no id is one of the missing ids below.
        objects.invalid.retain(|bad| bad.id.is_some());

        let invalid = objects.invalid.iter().filter_map(|bad| bad.id.as_ref());
        let arrived: HashSet<&Id> = objects
            .list
            .iter()
            .filter_map(&id_of)
            .chain(invalid)
            .collect();
        let missing: Vec<Id> = ids
            .iter()
            .filter(|id| !arrived.contains(id))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let rest = self.get_chunked_each(using, &get, account_id, &missing, None, &id_of)?;
            objects.list.extend(rest.list);
            objects.invalid.extend(rest.invalid);
            objects.not_found = rest.not_found;
            objects.state = rest.state;
        }
        Ok(Listing {
            state,
            ids,
            objects,
        })
    }

    /// The calls for all ids, for the ids of the first page, and for the objects of that page.
    ///
    /// The first page has a query of its own, because a server refuses a `/get` for more ids
    /// than its `maxObjectsInGet`. Empty when the server does not take so many calls.
    fn first_page_calls<F: Serialize + Clone>(
        &self,
        get: &str,
        query: &str,
        account_id: &Id,
        filter: &F,
    ) -> Result<Vec<Invocation>, Error> {
        if !self.takes_calls_in_one_request(4) {
            return Ok(Vec::new());
        }
        let mut every_id = QueryRequest::new(account_id.clone()).filter(filter.clone());
        every_id.calculate_total = true;
        let mut page = QueryRequest::new(account_id.clone()).filter(filter.clone());
        let advertised = self.session_snapshot().max_objects_in_get();
        page.limit = advertised
            .filter(|&limit| limit > 0)
            .or(Some(FALLBACK_OBJECTS_IN_GET));

        let calls: [String; 3] = std::array::from_fn(|_| self.next_call_id());
        let objects = GetRequest::all(account_id.clone()).ids_ref(ResultReference::new(
            calls[1].clone(),
            query,
            "/ids",
        ));
        Ok(vec![
            Invocation::new(query, &every_id, &calls[0])?,
            Invocation::new(query, &page, &calls[1])?,
            Invocation::new(get, &objects, &calls[2])?,
        ])
    }

    /// The usable parts of `answers` to `calls` from [`Self::first_page_calls`].
    fn first_page<T: DeserializeOwned>(
        get: &str,
        calls: &[Invocation],
        answers: &[Invocation],
        id_of: impl Fn(&T) -> Option<&Id>,
    ) -> FirstPage<T> {
        let [every_id, _, objects] = calls else {
            return FirstPage {
                query: None,
                objects: None,
            };
        };
        let objects = answer_to::<GetResponse<Each<T>>>(objects, answers);
        FirstPage {
            query: answer_to(every_id, answers),
            objects: objects.map(|objects| Self::sort_out_invalid(get, objects, id_of)),
        }
    }
}

/// The parsed answer to `call`, or `None` when it is an error or missing.
fn answer_to<T: DeserializeOwned>(call: &Invocation, answers: &[Invocation]) -> Option<T> {
    let answer = answers.iter().find(|a| a.call_id == call.call_id)?.clone();
    Client::unwrap_invocation(answer, &call.name)
        .and_then(|arguments| Ok(serde_json::from_value(arguments)?))
        .inspect_err(|error| {
            tracing::debug!(method = call.name, %error, "no usable answer with the state");
        })
        .ok()
}
