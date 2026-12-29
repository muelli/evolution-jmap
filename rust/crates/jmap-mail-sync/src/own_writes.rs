// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `Email` states before and after each write of this client.
//!
//! `Email/changes` does not tell which client made a change. A caller that
//! looks for the changes of other clients can start after its own writes.

use std::collections::{HashSet, VecDeque};
use std::sync::{Mutex, PoisonError};

use jmap_proto::{Id, State};

/// Older writes go first. A write that is not here counts as a change of
/// another client.
const KEPT: usize = 1000;

struct OwnWrite {
    account: Id,
    before: State,
    after: State,
    /// The messages that the write put into a mailbox.
    filed: Vec<Id>,
}

/// The last writes, in the order of their answers.
#[derive(Default)]
pub struct OwnWrites(Mutex<VecDeque<OwnWrite>>);

impl OwnWrites {
    /// Records one `Email/set`: `oldState` and `newState` of its answer
    /// (RFC 8620 §5.3). `filed` has the messages that the write put into a mailbox.
    pub(crate) fn record(&self, account: &Id, before: &State, after: &State, filed: Vec<Id>) {
        if before == after {
            return;
        }
        let mut writes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if writes.len() == KEPT {
            writes.pop_front();
        }
        writes.push_back(OwnWrite {
            account: account.clone(),
            before: before.clone(),
            after: after.clone(),
            filed,
        });
    }

    /// The last state after `since` with only writes of this client between
    /// the two, and each message that these writes put into a mailbox. The state
    /// is `since` if a different change came first.
    pub fn run_after(&self, account: &Id, since: &State) -> (State, HashSet<Id>) {
        let writes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut end = since;
        let mut filed = HashSet::new();
        for write in writes.iter().filter(|write| write.account == *account) {
            if write.before == *end {
                end = &write.after;
                filed.extend(write.filed.iter().cloned());
            }
        }
        (end.clone(), filed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn writes(states: &[(&str, &str, &str)]) -> OwnWrites {
        let writes = OwnWrites::default();
        for (account, before, after) in states {
            writes.record(
                &Id::new(*account),
                &State::new(*before),
                &State::new(*after),
                vec![Id::new(*after)],
            );
        }
        writes
    }

    fn end(writes: &OwnWrites, since: &str) -> String {
        let end = writes.run_after(&Id::new("own"), &State::new(since)).0;
        end.as_str().to_owned()
    }

    #[test]
    fn a_run_ends_at_the_change_of_another_client() {
        let writes = writes(&[("own", "1", "2"), ("own", "2", "3"), ("own", "4", "5")]);
        assert_eq!(end(&writes, "1"), "3");
        assert_eq!(end(&writes, "3"), "3");
        assert_eq!(end(&writes, "4"), "5");
    }

    #[test]
    fn a_run_names_the_messages_that_it_put_into_a_mailbox() {
        let writes = writes(&[("own", "1", "2"), ("own", "2", "3"), ("own", "4", "5")]);
        let (end, filed) = writes.run_after(&Id::new("own"), &State::new("2"));
        assert_eq!(end.as_str(), "3");
        assert_eq!(filed, HashSet::from([Id::new("3")]));
    }

    #[test]
    fn a_write_in_a_different_account_does_not_count() {
        let writes = writes(&[("shared", "1", "2")]);
        assert_eq!(end(&writes, "1"), "1");
    }

    #[test]
    fn a_long_run_starts_at_the_oldest_write_that_is_kept() {
        let writes = OwnWrites::default();
        for state in 0..=KEPT {
            let (before, after) = (state.to_string(), (state + 1).to_string());
            let states = [State::new(before), State::new(after)];
            writes.record(&Id::new("own"), &states[0], &states[1], Vec::new());
        }
        assert_eq!(end(&writes, "0"), "0");
        assert_eq!(end(&writes, "1"), (KEPT + 1).to_string());
    }
}
