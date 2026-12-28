// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The server copy that a save read, for the load that EDS does right after it.
//!
//! A save reads the object back, because the server can change it. EDS then
//! loads the same object, with the `extra` that the save returned. The most
//! recent version in this `extra` is the server copy, so the load needs no
//! request.
//!
//! The copy is valid only until the next refresh. A refresh stores a newer sync
//! tag, and then no later refresh corrects an older copy in the cache. After a
//! refresh, the copy is only a replacement for a load that fails.

use std::sync::Mutex;

use crate::poison::lock;

/// How a load matches the last save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedMatch {
    /// No refresh ran since the save: the `extra` holds the present server copy.
    Fresh,
    /// A refresh ran since the save, so the server can have a newer copy.
    Stale,
    /// The load is not for the last save.
    Other,
}

/// The last save of a backend that no load has followed yet.
#[derive(Default)]
pub struct SavedAnswer(Mutex<Option<Saved>>);

struct Saved {
    uid: String,
    extra: String,
    generation: u64,
}

impl SavedAnswer {
    /// Notes a save that returned `uid` and `extra`.
    ///
    /// `generation` is the number of refreshes before the save sent its first request.
    pub fn note(&self, uid: String, extra: String, generation: u64) {
        *lock(&self.0) = Some(Saved {
            uid,
            extra,
            generation,
        });
    }

    /// How a load of `uid` with `extra` matches the last save. Forgets the save.
    ///
    /// `generation` is the number of refreshes up to now.
    pub fn take(&self, uid: &str, extra: &str, generation: u64) -> SavedMatch {
        match lock(&self.0).take() {
            Some(saved) if saved.uid == uid && saved.extra == extra => {
                if saved.generation == generation {
                    SavedMatch::Fresh
                } else {
                    SavedMatch::Stale
                }
            }
            _ => SavedMatch::Other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved() -> SavedAnswer {
        let answer = SavedAnswer::default();
        answer.note("C1".to_owned(), "v2".to_owned(), 7);
        answer
    }

    #[test]
    fn the_load_after_a_save_uses_the_answer_one_time() {
        let answer = saved();
        assert_eq!(answer.take("C1", "v2", 7), SavedMatch::Fresh);
        assert_eq!(answer.take("C1", "v2", 7), SavedMatch::Other);
    }

    #[test]
    fn a_different_load_does_not_use_the_answer() {
        assert_eq!(saved().take("C2", "v2", 7), SavedMatch::Other);
        assert_eq!(saved().take("C1", "v1", 7), SavedMatch::Other);
    }

    #[test]
    fn a_refresh_after_the_save_makes_the_answer_old() {
        assert_eq!(saved().take("C1", "v2", 8), SavedMatch::Stale);
    }
}
