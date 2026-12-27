// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Incremental state synchronization via `/changes` (RFC 8620 §5.2).

use std::collections::{BTreeMap, BTreeSet};

use jmap_proto::methods::{ChangesRequest, ChangesResponse};
use jmap_proto::session::{
    CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_CORE, CAPABILITY_MAIL,
    CAPABILITY_PRINCIPALS, CAPABILITY_SIEVE, CAPABILITY_SUBMISSION,
};
use jmap_proto::{Id, State};

use crate::client::Client;
use crate::error::Error;
use crate::limits::IdBudget;

impl Client {
    /// Request changes for a data type (`Foo/changes`, RFC 8620 §5.2).
    pub fn changes(
        &self,
        account_id: &Id,
        type_name: &str,
        since_state: &State,
    ) -> Result<ChangesResponse, Error> {
        let capability = match type_name {
            "Mailbox" | "Email" | "Thread" => CAPABILITY_MAIL,
            "AddressBook" | "ContactCard" => CAPABILITY_CONTACTS,
            "Calendar" | "CalendarEvent" | "ParticipantIdentity" | "CalendarEventNotification" => {
                CAPABILITY_CALENDARS
            }
            "EmailSubmission" | "Identity" => CAPABILITY_SUBMISSION,
            "Principal" | "ShareNotification" => CAPABILITY_PRINCIPALS,
            "SieveScript" => CAPABILITY_SIEVE,
            other => {
                return Err(Error::Protocol(format!(
                    "no known capability for data type {other}"
                )));
            }
        };
        let request = ChangesRequest::new(account_id.clone(), since_state.clone());
        let arguments = self.single_call(
            &[CAPABILITY_CORE, capability],
            &format!("{type_name}/changes"),
            &request,
        )?;
        Ok(serde_json::from_value(arguments)?)
    }
}

/// Maximum number of change pages before terminating pagination.
const MAX_CHANGES_PAGES: usize = 1024;

/// Changes for a data type between two states.
///
/// Identifiers are stored in sets to eliminate duplicates across pages.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChangeSet {
    /// The state to ask from next time.
    pub new_state: State,
    /// The ids of the objects that the server created.
    pub created: BTreeSet<Id>,
    /// The ids of the objects that the server changed.
    pub updated: BTreeSet<Id>,
    /// The ids of the objects that the server destroyed.
    pub destroyed: BTreeSet<Id>,
}

impl ChangeSet {
    /// A change set with no changes up to `new_state`.
    pub fn new(new_state: State) -> Self {
        Self {
            new_state,
            created: BTreeSet::new(),
            updated: BTreeSet::new(),
            destroyed: BTreeSet::new(),
        }
    }

    /// Whether nothing changed at all.
    pub fn is_empty(&self) -> bool {
        self.created.is_empty() && self.updated.is_empty() && self.destroyed.is_empty()
    }
}

/// History of an object across a sync window, folded page by page.
#[derive(Default)]
struct Disposition {
    /// The first page that names the id creates it: absent before the window.
    new: bool,
    /// The last page that names the id destroys it: absent after the window.
    gone: bool,
    updated: bool,
}

/// What one `/changes` page says about an id.
#[derive(Default)]
struct PageEntry {
    created: bool,
    updated: bool,
    destroyed: bool,
}

impl Client {
    /// Fetch and fold all changes since `since_state` (RFC 8620 §5.2).
    ///
    /// Automatically follows `hasMoreChanges` pages up to `MAX_CHANGES_PAGES`.
    /// Fails when the distinct ids go past the client's [`IdBudget`].
    /// Consolidates intermediate states into a canonical [`ChangeSet`].
    pub fn all_changes(
        &self,
        account_id: &Id,
        type_name: &str,
        since_state: &State,
    ) -> Result<ChangeSet, Error> {
        let mut state = since_state.clone();
        let mut by_id: BTreeMap<Id, Disposition> = BTreeMap::new();
        let mut budget = self.id_budget();

        for _ in 0..MAX_CHANGES_PAGES {
            let response = self.changes(account_id, type_name, &state)?;
            let mut page: BTreeMap<Id, PageEntry> = BTreeMap::new();
            for id in response.created {
                page.entry(id).or_default().created = true;
            }
            for id in response.updated {
                page.entry(id).or_default().updated = true;
            }
            for id in response.destroyed {
                page.entry(id).or_default().destroyed = true;
            }
            for (id, entry) in page {
                let seen = by_id.contains_key(&id);
                let disposition = keep(&mut by_id, &mut budget, id, type_name)?;
                if !seen {
                    disposition.new = entry.created;
                }
                disposition.gone = entry.destroyed;
                // A created id seen on an earlier page is a new object under an old id.
                disposition.updated |= entry.updated || (seen && entry.created);
            }

            let advanced = response.new_state != state;
            state = response.new_state;
            if !response.has_more_changes {
                return Ok(ChangeSet::classify(state, by_id));
            }
            // Reject responses that do not advance state.
            if !advanced {
                return Err(Error::Protocol(format!(
                    "{type_name}/changes reports more changes without advancing the state"
                )));
            }
        }
        Err(Error::Protocol(format!(
            "{type_name}/changes never stopped reporting more changes"
        )))
    }
}

/// The entry for `id` in `by_id`. A new id is charged to `budget` first.
fn keep<'a>(
    by_id: &'a mut BTreeMap<Id, Disposition>,
    budget: &mut IdBudget,
    id: Id,
    type_name: &str,
) -> Result<&'a mut Disposition, Error> {
    if !by_id.contains_key(&id) && !budget.charge(id.as_str()) {
        return Err(Error::Protocol(format!(
            "{type_name}/changes reports more ids than the budget for one sync"
        )));
    }
    Ok(by_id.entry(id).or_default())
}

impl ChangeSet {
    fn classify(new_state: State, by_id: BTreeMap<Id, Disposition>) -> Self {
        let mut set = Self::new(new_state);
        for (id, disposition) in by_id {
            match (disposition.new, disposition.gone) {
                // Discard objects created and destroyed in the same window.
                (true, true) => {}
                (true, false) => {
                    set.created.insert(id);
                }
                (false, true) => {
                    set.destroyed.insert(id);
                }
                (false, false) if disposition.updated => {
                    set.updated.insert(id);
                }
                (false, false) => {}
            }
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changeset_classify_does_not_mark_updated_when_disposition_has_no_changes() {
        let mut by_id = BTreeMap::new();
        by_id.insert(Id::new("unchanged1"), Disposition::default());
        let set = ChangeSet::classify(State::new("state1"), by_id);
        assert!(set.updated.is_empty());
        assert!(set.created.is_empty());
        assert!(set.destroyed.is_empty());
    }

    #[test]
    fn changeset_classify_discards_objects_created_and_destroyed_in_same_window() {
        let mut by_id = BTreeMap::new();
        by_id.insert(
            Id::new("transient"),
            Disposition {
                new: true,
                updated: true,
                gone: true,
            },
        );
        let set = ChangeSet::classify(State::new("state1"), by_id);
        assert!(set.is_empty());
    }

    #[test]
    fn changeset_classify_marks_created_and_destroyed_correctly() {
        let mut by_id = BTreeMap::new();
        by_id.insert(
            Id::new("c1"),
            Disposition {
                new: true,
                updated: true,
                gone: false,
            },
        );
        by_id.insert(
            Id::new("d1"),
            Disposition {
                new: false,
                updated: true,
                gone: true,
            },
        );
        by_id.insert(
            Id::new("u1"),
            Disposition {
                new: false,
                updated: true,
                gone: false,
            },
        );
        let set = ChangeSet::classify(State::new("state1"), by_id);
        assert!(set.created.contains(&Id::new("c1")));
        assert!(!set.updated.contains(&Id::new("c1")));
        assert!(set.destroyed.contains(&Id::new("d1")));
        assert!(!set.updated.contains(&Id::new("d1")));
        assert!(set.updated.contains(&Id::new("u1")));
    }
}
