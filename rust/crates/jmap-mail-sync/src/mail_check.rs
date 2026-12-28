// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One `Email/changes` for all folders of a mail check.
//!
//! `Email/changes` answers for the full account, but Camel refreshes one
//! folder at a time. A [`MailCheck`] keeps the answers of one operation, and
//! each folder of that operation uses them.
//!
//! An answer serves a folder only if all of these are true:
//!
//! - The folder asks from the same state of the same account.
//! - The folder did not use this answer before.
//! - This client wrote no mail after the request. An older answer can undo
//!   the change of the user in the list.
//! - The answer is not older than [`MAX_AGE`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use jmap_client::ChangeSet;
use jmap_proto::{Id, State};

use crate::message::MessageSummary;

/// A long check asks again after this time, so that its last folders do not
/// show old mail.
const MAX_AGE: Duration = Duration::from_secs(10);

/// The number of states that one check keeps. Most folders have the same one.
const MAX_ANSWERS: usize = 4;

/// The answers of one mail check. Make a new one for each operation.
#[derive(Debug, Default)]
pub struct MailCheck {
    answers: Mutex<Vec<Kept>>,
}

#[derive(Debug)]
struct Kept {
    epoch: u64,
    account: Id,
    since: State,
    asked: Instant,
    served: BTreeSet<Id>,
    answer: Arc<Answer>,
}

/// What the server said about the mail of an account.
#[derive(Debug)]
pub(crate) struct Answer {
    pub changes: ChangeSet,
    /// The changed messages, after a folder got them. Empty for a large answer.
    pub messages: OnceLock<Vec<Placed>>,
}

/// A message, and the `mailboxIds` that the server gave for it.
#[derive(Debug)]
pub(crate) struct Placed {
    pub summary: MessageSummary,
    pub mailboxes: BTreeMap<Id, bool>,
}

impl MailCheck {
    pub fn new() -> Self {
        Self::default()
    }

    /// The answer for `mailbox`, if one can serve it.
    pub(crate) fn answer_for(
        &self,
        mailbox: &Id,
        account: &Id,
        since: &State,
        epoch: u64,
    ) -> Option<Arc<Answer>> {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.retain(|kept| kept.epoch == epoch && kept.asked.elapsed() <= MAX_AGE);
        let kept = answers
            .iter_mut()
            .find(|kept| kept.account == *account && kept.since == *since)?;
        kept.served
            .insert(mailbox.clone())
            .then(|| Arc::clone(&kept.answer))
    }

    /// Keeps the answer that `mailbox` got. `asked` and `epoch` are from
    /// before the request.
    pub(crate) fn keep(
        &self,
        mailbox: &Id,
        account: &Id,
        since: &State,
        epoch: u64,
        asked: Instant,
        answer: &Arc<Answer>,
    ) {
        let mut answers = self.answers.lock().unwrap_or_else(PoisonError::into_inner);
        answers.retain(|kept| kept.account != *account || kept.since != *since);
        if answers.len() == MAX_ANSWERS {
            answers.remove(0);
        }
        answers.push(Kept {
            epoch,
            account: account.clone(),
            since: since.clone(),
            asked,
            served: BTreeSet::from([mailbox.clone()]),
            answer: Arc::clone(answer),
        });
    }
}

/// Changes with each write of one connection, and has a new value each time
/// that a write runs. No two connections of the process have the same value,
/// so an answer never serves a different connection.
#[derive(Debug)]
pub(crate) struct WriteEpoch(Mutex<Writes>);

#[derive(Debug)]
struct Writes {
    epoch: u64,
    running: usize,
}

impl WriteEpoch {
    pub fn new() -> Self {
        Self(Mutex::new(Writes {
            epoch: next_epoch(),
            running: 0,
        }))
    }

    pub fn current(&self) -> u64 {
        let writes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match writes.running {
            0 => writes.epoch,
            _ => next_epoch(),
        }
    }

    pub fn start(&self) {
        let mut writes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        writes.running += 1;
    }

    pub fn end(&self) {
        let mut writes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        writes.running -= 1;
        writes.epoch = next_epoch();
    }
}

fn next_epoch() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(text: &str) -> Id {
        Id::new(text)
    }

    fn answer() -> Arc<Answer> {
        Arc::new(Answer {
            changes: ChangeSet::new(State::new("2")),
            messages: OnceLock::new(),
        })
    }

    /// A check that holds the answer from state 1, which mailbox `a` got.
    fn check(asked: Instant, epoch: u64) -> MailCheck {
        let check = MailCheck::new();
        check.keep(
            &id("a"),
            &id("own"),
            &State::new("1"),
            epoch,
            asked,
            &answer(),
        );
        check
    }

    fn serves(check: &MailCheck, mailbox: &str, account: &str, since: &str, epoch: u64) -> bool {
        check
            .answer_for(&id(mailbox), &id(account), &State::new(since), epoch)
            .is_some()
    }

    #[test]
    fn an_answer_serves_each_other_folder_one_time() {
        let check = check(Instant::now(), 7);
        assert!(!serves(&check, "a", "own", "1", 7));
        assert!(serves(&check, "b", "own", "1", 7));
        assert!(!serves(&check, "b", "own", "1", 7));
        assert!(serves(&check, "c", "own", "1", 7));
    }

    #[test]
    fn an_answer_serves_only_its_account_and_its_state() {
        let check = check(Instant::now(), 7);
        assert!(!serves(&check, "b", "other", "1", 7));
        assert!(!serves(&check, "b", "own", "2", 7));
        assert!(serves(&check, "b", "own", "1", 7));
    }

    #[test]
    fn an_answer_from_before_a_write_serves_nobody() {
        let writes = WriteEpoch::new();
        let check = check(Instant::now(), writes.current());
        writes.start();
        assert!(!serves(&check, "b", "own", "1", writes.current()));
        writes.end();
        assert!(!serves(&check, "b", "own", "1", writes.current()));
    }

    #[test]
    fn an_answer_from_during_a_write_serves_nobody() {
        let writes = WriteEpoch::new();
        writes.start();
        let check = check(Instant::now(), writes.current());
        assert!(!serves(&check, "b", "own", "1", writes.current()));
        writes.end();
        assert!(!serves(&check, "b", "own", "1", writes.current()));
    }

    #[test]
    fn two_connections_have_no_common_epoch() {
        let (one, other) = (WriteEpoch::new(), WriteEpoch::new());
        assert_ne!(one.current(), other.current());
        one.start();
        one.end();
        assert_ne!(one.current(), other.current());
    }

    #[test]
    fn an_old_answer_serves_nobody() {
        let Some(asked) = Instant::now().checked_sub(MAX_AGE + Duration::from_secs(1)) else {
            return;
        };
        assert!(!serves(&check(asked, 7), "b", "own", "1", 7));
    }

    #[test]
    fn a_check_keeps_the_newest_answers_only() {
        let check = check(Instant::now(), 7);
        for since in ["2", "3", "4", "5"] {
            let since = State::new(since);
            check.keep(&id("a"), &id("own"), &since, 7, Instant::now(), &answer());
        }
        assert!(!serves(&check, "b", "own", "1", 7));
        assert!(serves(&check, "b", "own", "2", 7));
        assert!(serves(&check, "b", "own", "5", 7));
    }
}
