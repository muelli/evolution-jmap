// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Holds the view updates of a refresh until the refresh releases the cache.
//!
//! A refresh holds the cache write lock from its first request to its end. The
//! backend sends no view update in that time. Thus a view update never waits
//! for a view while the refresh holds the cache.

use std::cell::RefCell;
use std::collections::HashSet;

/// The updates that this thread holds for one backend.
struct Held {
    backend: usize,
    uids: Vec<String>,
    seen: HashSet<String>,
}

thread_local! {
    static HELD: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
}

/// Starts to hold the view updates of `backend` on this thread.
pub fn start(backend: usize) {
    HELD.with_borrow_mut(|held| {
        if !held.iter().any(|held| held.backend == backend) {
            held.push(Held {
                backend,
                uids: Vec::new(),
                seen: HashSet::new(),
            });
        }
    });
}

/// Holds the update of `uid` if this thread holds the updates of `backend`.
///
/// Returns `false` when the caller must send the update now.
pub fn hold(backend: usize, uid: &str) -> bool {
    HELD.with_borrow_mut(|held| {
        let Some(held) = held.iter_mut().find(|held| held.backend == backend) else {
            return false;
        };
        if held.seen.insert(uid.to_owned()) {
            held.uids.push(uid.to_owned());
        }
        true
    })
}

/// Stops to hold the updates of `backend` on this thread.
///
/// Returns the uids of the held updates, each one time, in the order of the first update.
pub fn take(backend: usize) -> Vec<String> {
    HELD.with_borrow_mut(|held| {
        let Some(index) = held.iter().position(|held| held.backend == backend) else {
            return Vec::new();
        };
        held.swap_remove(index).uids
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_goes_through_when_nothing_holds_it() {
        assert!(!hold(1, "a"));
        assert!(take(1).is_empty());
    }

    #[test]
    fn a_held_uid_comes_back_one_time_in_order() {
        start(2);
        assert!(hold(2, "b"));
        assert!(hold(2, "a"));
        assert!(hold(2, "b"));
        assert_eq!(take(2), ["b", "a"]);
        assert!(!hold(2, "c"), "the take stops the hold");
    }

    #[test]
    fn the_hold_of_one_backend_keeps_the_other_free() {
        start(3);
        assert!(!hold(4, "x"));
        start(4);
        assert!(hold(4, "x"));
        start(3);
        assert!(hold(3, "y"));
        assert_eq!(take(3), ["y"]);
        assert_eq!(take(4), ["x"]);
    }

    #[test]
    fn another_thread_sends_its_updates_now() {
        start(5);
        assert!(
            !std::thread::spawn(|| hold(5, "z"))
                .join()
                .expect("the thread ends")
        );
        assert!(take(5).is_empty());
    }
}
