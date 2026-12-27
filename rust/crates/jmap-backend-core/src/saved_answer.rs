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
//! tag, and then no later refresh corrects an older copy in the cache.

use std::sync::Mutex;

use crate::poison::lock;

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

    /// Whether `extra` holds the present server copy of `uid`. Forgets the save.
    ///
    /// `generation` is the number of refreshes up to now.
    pub fn take(&self, uid: &str, extra: &str, generation: u64) -> bool {
        lock(&self.0).take().is_some_and(|saved| {
            saved.uid == uid && saved.extra == extra && saved.generation == generation
        })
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
        assert!(answer.take("C1", "v2", 7));
        assert!(!answer.take("C1", "v2", 7));
    }

    #[test]
    fn a_different_load_does_not_use_the_answer() {
        assert!(!saved().take("C2", "v2", 7));
        assert!(!saved().take("C1", "v1", 7));
    }

    #[test]
    fn a_refresh_after_the_save_makes_the_answer_old() {
        assert!(!saved().take("C1", "v2", 8));
    }
}
