// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every id that a `/query` matches, on all the pages of the server (RFC 8620 section 5.5).

use std::collections::HashSet;

use jmap_proto::Id;
use jmap_proto::methods::{Comparator, QueryRequest, QueryResponse};
use serde::Serialize;

use crate::client::Client;
use crate::error::Error;

/// The maximum number of pages in one list.
const MAX_QUERY_PAGES: usize = 1024;

impl Client {
    /// Gets all pages of `method` for `filter` and optional `sort`. It asks for the next page while the server
    /// reports a `limit` and has more ids.
    ///
    /// It fails when the ids go past the id budget, or do not agree with the `total` of the
    /// server. A partial list must not reach the caller: a cache that syncs from the list
    /// would delete each item that the list does not have.
    ///
    /// Each page starts at the last id of the page before it. When another client removes
    /// objects between two pages, the later objects move forward. A page with no known id can
    /// thus come after a gap, and this function goes back until a page has one. The list can
    /// have an object that another client removed in that time.
    pub fn query_every_id<F: Serialize + Clone>(
        &self,
        using: &[&str],
        method: &str,
        account_id: &Id,
        filter: F,
        sort: Option<Vec<Comparator>>,
    ) -> Result<Vec<Id>, Error> {
        self.query_every_id_after(using, method, account_id, filter, sort, None)
    }

    /// [`Self::query_every_id`] for a caller that can have the answer for the first page.
    ///
    /// `first` must be the answer to the same query at position 0, with `calculateTotal`.
    pub fn query_every_id_after<F: Serialize + Clone>(
        &self,
        using: &[&str],
        method: &str,
        account_id: &Id,
        filter: F,
        sort: Option<Vec<Comparator>>,
        mut first: Option<QueryResponse>,
    ) -> Result<Vec<Id>, Error> {
        let mut ids: Vec<Id> = Vec::new();
        let mut known: HashSet<Id> = HashSet::new();
        let mut budget = self.id_budget();
        let mut position: usize = 0;
        let mut overlaps = false;
        let mut step_back = 1;

        for _ in 0..MAX_QUERY_PAGES {
            let response = match first.take() {
                Some(response) => response,
                None => {
                    let mut request = QueryRequest::new(account_id.clone()).filter(filter.clone());
                    request.sort = sort.clone();
                    request.position = position as i64;
                    request.calculate_total = true;
                    serde_json::from_value(self.single_call(using, method, &request)?)?
                }
            };
            let count = response.ids.len();
            if overlaps && !response.ids.iter().any(|id| known.contains(id)) {
                step_back = (step_back * 2).max(count);
                position = position.saturating_sub(step_back);
                overlaps = position > 0;
                continue;
            }
            step_back = 1;
            let end = position + count;

            for id in response.ids {
                if known.contains(&id) {
                    continue;
                }
                if !budget.charge(id.as_str()) {
                    return Err(Error::Protocol(format!(
                        "{method} reports more ids than the budget for one sync"
                    )));
                }
                // Only a further page needs the known ids.
                if response.limit.is_some() {
                    known.insert(id.clone());
                }
                ids.push(id);
            }
            // No limit: all remaining ids are in this page. A limited page with no id after the
            // last known one: no ids remain.
            let complete = match response.limit {
                None => true,
                Some(limit) => count == 0 || (overlaps && count == 1 && limit > 1),
            };
            if complete {
                return match response.total {
                    Some(total) if total != end as u64 => Err(Error::Protocol(format!(
                        "{method} gave {end} ids, but reports a total of {total}"
                    ))),
                    _ => Ok(ids),
                };
            }
            // A page of one id cannot have the last known id and a new one.
            overlaps = count > 1;
            position = if overlaps { end - 1 } else { end };
        }
        Err(Error::Protocol(format!(
            "{method} never stopped reporting a limited answer"
        )))
    }
}
