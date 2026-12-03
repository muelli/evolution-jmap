// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The load of a settings page, and how it follows the shell state.
//!
//! Each settings page connects to the server and loads its data on a worker
//! thread. The shell can go offline or online before the load starts, while
//! it runs, and after it ends. This module holds the part that all pages
//! share:
//!
//! - [`spawn_load`] starts the load, or answers [`LoadOutcome::Offline`]
//!   without a network call when the shell is offline.
//! - [`settle`] reads the shell state again when the answer arrives.
//! - [`LoadWait`] keeps the account source and tells the page what to do for
//!   a change of the shell state.

use gobject_sys::GObject;

use crate::dispatch;
use crate::link::{self, AccountLink, LoadOutcome, SendSource};

/// What a page does with the answer of its load.
pub(crate) enum Settled<T> {
    /// The server answered. The page must read the shell state after it
    /// fills its widgets, because the shell can be offline now.
    Loaded(T),
    /// The shell is offline. Show the offline note and call
    /// [`LoadWait::wait`].
    Offline,
    /// The load did not run because the shell was offline, and the shell is
    /// online now. Start the load again.
    Retry,
    /// The load failed while the shell was online.
    Failed(String),
}

/// What a page does for a change of the shell state.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShellChange {
    /// Nothing changes for this page.
    Ignore,
    /// The page waited for the shell. Start the load again.
    Reload,
    /// The page has its data. Lock or unlock its widgets.
    Apply,
}

/// The load data that a page keeps in its state.
#[derive(Default)]
pub(crate) struct LoadWait {
    /// The account source, kept so that the page can load again.
    source: Option<SendSource>,
    /// True while the page shows the offline note because its load did not
    /// run or failed offline. The next online change starts the load again.
    waits_for_online: bool,
}

impl LoadWait {
    /// Keeps the account source of the page.
    pub(crate) fn set_source(&mut self, source: SendSource) {
        self.source = Some(source);
    }

    /// A new reference to the account source, for a worker thread.
    pub(crate) fn source(&self) -> Option<SendSource> {
        self.source.as_ref().map(SendSource::another_ref)
    }

    /// Makes the next online change start the load again.
    pub(crate) fn wait(&mut self) {
        self.waits_for_online = true;
    }

    /// Decides what a change of the shell state to `offline` does.
    ///
    /// `has_link` is true after a load gave the page its data.
    /// `page_offline` is the lock state of such a page; this function
    /// updates it for [`ShellChange::Apply`].
    pub(crate) fn shell_change(
        &mut self,
        has_link: bool,
        page_offline: &mut bool,
        offline: bool,
    ) -> ShellChange {
        if !has_link {
            if offline || !self.waits_for_online {
                return ShellChange::Ignore;
            }
            self.waits_for_online = false;
            return ShellChange::Reload;
        }
        if *page_offline == offline {
            return ShellChange::Ignore;
        }
        *page_offline = offline;
        ShellChange::Apply
    }
}

/// Reads the shell state for the answer of a load.
///
/// A load that failed while the shell is offline is an offline load: the
/// page shows its offline note, not a transport error.
///
/// # Safety
///
/// Call on the main loop.
pub(crate) unsafe fn settle<T>(outcome: LoadOutcome<T>) -> Settled<T> {
    // SAFETY: this function runs on the main loop, per its contract.
    let offline = unsafe { link::shell_is_offline() };
    match outcome {
        LoadOutcome::Loaded(loaded) => Settled::Loaded(loaded),
        LoadOutcome::Offline | LoadOutcome::Failed(_) if offline => Settled::Offline,
        LoadOutcome::Offline => Settled::Retry,
        LoadOutcome::Failed(message) => Settled::Failed(message),
    }
}

/// Connects the account of `source` and runs `load` on a worker thread, then
/// gives the outcome to `finish` on the main loop if `page` is still alive.
/// If the shell is offline, the outcome is [`LoadOutcome::Offline`] and no
/// network call runs.
///
/// # Safety
///
/// `page` must be a live `GObject`. Call on the main loop.
pub(crate) unsafe fn spawn_load<T, L, F>(page: *mut GObject, source: SendSource, load: L, finish: F)
where
    T: Send + 'static,
    L: FnOnce(AccountLink) -> Result<T, String> + Send + 'static,
    F: FnOnce(*mut GObject, LoadOutcome<T>) + Send + 'static,
{
    // SAFETY: this function runs on the main loop, per its contract.
    let offline = unsafe { link::shell_is_offline() };
    let work = move || {
        if offline {
            return LoadOutcome::Offline;
        }
        // SAFETY: `source` keeps the source alive for all of this closure.
        match unsafe { link::connect_account(source.as_ptr()) }.and_then(load) {
            Ok(loaded) => LoadOutcome::Loaded(loaded),
            Err(message) => LoadOutcome::Failed(message),
        }
    };
    // SAFETY: `page` is live, per the contract of this function.
    unsafe { dispatch::spawn_for(page, work, finish) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::ShellOffline;

    fn settled(outcome: LoadOutcome<u8>, shell_offline: bool) -> Settled<u8> {
        let _shell = ShellOffline::set(shell_offline);
        // SAFETY: a test has no shell; the answer comes from `ShellOffline`.
        unsafe { settle(outcome) }
    }

    #[test]
    fn a_load_that_did_not_run_waits_while_the_shell_is_offline() {
        assert!(matches!(
            settled(LoadOutcome::Offline, true),
            Settled::Offline
        ));
    }

    /// The shell went online between the start of the load and its answer.
    /// No later online change comes, so the page must start the load now.
    #[test]
    fn a_load_that_did_not_run_starts_again_when_the_shell_is_online() {
        assert!(matches!(
            settled(LoadOutcome::Offline, false),
            Settled::Retry
        ));
    }

    #[test]
    fn a_load_that_fails_while_the_shell_is_offline_is_an_offline_load() {
        let outcome = LoadOutcome::Failed("no route to host".to_owned());
        assert!(matches!(settled(outcome, true), Settled::Offline));
    }

    #[test]
    fn a_load_that_fails_while_the_shell_is_online_keeps_its_message() {
        let outcome = LoadOutcome::Failed("no route to host".to_owned());
        match settled(outcome, false) {
            Settled::Failed(message) => assert_eq!(message, "no route to host"),
            _ => panic!("a failed load online must show its message"),
        }
    }

    #[test]
    fn a_loaded_answer_stays_loaded_while_the_shell_is_offline() {
        assert!(matches!(
            settled(LoadOutcome::Loaded(7), true),
            Settled::Loaded(7)
        ));
    }

    #[test]
    fn a_page_that_waits_reloads_one_time_when_the_shell_goes_online() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        load.wait();
        assert_eq!(
            load.shell_change(false, &mut page_offline, true),
            ShellChange::Ignore,
            "a second offline change must not start a load"
        );
        assert_eq!(
            load.shell_change(false, &mut page_offline, false),
            ShellChange::Reload
        );
        assert_eq!(
            load.shell_change(false, &mut page_offline, false),
            ShellChange::Ignore,
            "one load is in flight; a second online change must not start one more"
        );
        assert!(!page_offline, "a page with no link has no lock state");
    }

    /// A page with no link for a different cause (a load that failed online,
    /// or a server that does not offer the feature) keeps its message.
    #[test]
    fn a_page_that_does_not_wait_ignores_the_shell() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        for offline in [true, false] {
            assert_eq!(
                load.shell_change(false, &mut page_offline, offline),
                ShellChange::Ignore
            );
        }
    }

    #[test]
    fn a_loaded_page_applies_each_real_change_one_time() {
        let mut load = LoadWait::default();
        let mut page_offline = false;
        assert_eq!(
            load.shell_change(true, &mut page_offline, false),
            ShellChange::Ignore
        );
        assert_eq!(
            load.shell_change(true, &mut page_offline, true),
            ShellChange::Apply
        );
        assert!(page_offline);
        assert_eq!(
            load.shell_change(true, &mut page_offline, true),
            ShellChange::Ignore
        );
        assert_eq!(
            load.shell_change(true, &mut page_offline, false),
            ShellChange::Apply
        );
        assert!(!page_offline);
    }
}
