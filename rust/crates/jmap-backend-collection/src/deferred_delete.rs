// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The undo window of a delete, on the EDS side.
//!
//! `delete_resource_sync` does not destroy at once. [`defer`] disables the child
//! and stores a due time on it. [`watch`] waits on a thread until the due time,
//! then does what [`settle`] decides. `child_added` also calls [`watch`] for a
//! child with a due time, so a pending delete continues after a restart of the
//! registry. [`jmap_collection_sync::pending`] has the rules.
//!
//! A destroy that the server refuses restores the child. A hidden collection
//! that stays on the server is the worst result, because the user cannot see
//! or delete it again. The child also gets the reason, and Evolution shows it
//! ([`jmap_config::delete_refused`]).
//!
//! A destroy that gets no answer, for example offline, keeps the delete pending.
//! The backend calls [`retry`] after each login that succeeds.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use eds_sys::{ESource, e_source_get_enabled, e_source_ref_main_context, e_source_set_enabled};
use glib_sys::{GFALSE, GTRUE, g_main_context_unref};
use gobject_sys::{g_object_ref, g_signal_emit_by_name};
use jmap_backend_core::invoke::{call_in, invoke_in};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::log_critical_for_resource;
use jmap_collection_sync::pending::{Due, Pending, decide};

use crate::delete_resource::DeleteError;

/// Runs `f`, which changes the properties of `source`, on the thread of the main
/// context of `source`. Then lets EDS store the source, before that thread does
/// anything else.
///
/// EDS stores a changed source from an idle callback, and later sets all
/// properties again from the stored text. Thus a property that a different thread
/// changes between the two gets its old value back.
///
/// # Safety
///
/// `source` must be a valid `ESource`, and it must stay valid during the call.
unsafe fn change_in_one_step<T, F>(source: *mut ESource, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce(*mut ESource) -> T + Send + 'static,
{
    struct Shared(*mut ESource);
    // SAFETY: this function waits for the closure, so the source stays valid,
    // and only the closure uses it in that time.
    unsafe impl Send for Shared {}

    let shared = Shared(source);
    // SAFETY: a valid source. The reference to its context ends after the call.
    unsafe {
        let context = e_source_ref_main_context(source);
        let result = call_in(context, "change_in_one_step", move || {
            let shared = shared;
            let result = f(shared.0);
            // The class handler of the registry copies the properties.
            g_signal_emit_by_name(shared.0.cast(), c"changed".as_ptr());
            result
        });
        g_main_context_unref(context);
        result
    }
}

/// Enables `child` again, removes its due time and stores `reason` for the user.
///
/// Do not call this with a lock that the main thread can wait for.
///
/// # Safety
///
/// `child` must be a valid `ESource`.
pub unsafe fn restore(child: *mut ESource, reason: &str) {
    let reason = reason.to_owned();
    // SAFETY: a valid source by the contract of this function.
    unsafe {
        change_in_one_step(child, move |child| {
            jmap_config::delete_refused::write(child, Some(&reason));
            // Enable first, for the reason in `defer`.
            e_source_set_enabled(child, GTRUE);
            jmap_config::pending_delete::write(child, None);
        });
    }
}

/// Removes the due time of `child` on the thread of its main context, if `child`
/// did not change before. Does not wait, so a caller can hold a lock.
///
/// # Safety
///
/// `child` must be a valid `ESource`.
pub unsafe fn clear_due(child: *mut ESource) {
    /// The enabled state and the due time.
    ///
    /// # Safety
    ///
    /// `child` must be a valid `ESource`.
    unsafe fn state_of(child: *mut ESource) -> (bool, Option<Due>) {
        // SAFETY: the contract of this function.
        unsafe {
            (
                e_source_get_enabled(child) != GFALSE,
                jmap_config::pending_delete::read(child),
            )
        }
    }

    struct Held(Owned<ESource>);
    // SAFETY: the reference count is atomic, and only the closure uses the source.
    unsafe impl Send for Held {}

    // SAFETY: a valid source. The closure keeps its own reference.
    unsafe {
        let seen = state_of(child);
        let Some(held) = Owned::from_raw(g_object_ref(child.cast()).cast()) else {
            return;
        };
        let held = Held(held);
        let context = e_source_ref_main_context(child);
        invoke_in(context, "clear_due", move || {
            let held = held;
            let child = held.0.as_ptr();
            // A new delete can come first. It needs its due time.
            if state_of(child) == seen {
                jmap_config::pending_delete::write(child, None);
                // As in `change_in_one_step`.
                g_signal_emit_by_name(child.cast(), c"changed".as_ptr());
            }
        });
        g_main_context_unref(context);
    }
}

/// Disables `child` and stores the due time of a delete that starts at `now`.
/// `login` is the [`login_name`](crate::collection_source::Server::login_name) of
/// the account, or empty if the account names no server.
///
/// The due time is written before the disable. A stop between the two writes then leaves an
/// enabled child with a due time, which the next check undoes. The opposite
/// order can leave a disabled child with no due time, and nothing shows it again.
///
/// # Safety
///
/// `child` must be a valid `ESource`.
pub unsafe fn defer(child: *mut ESource, login: &str, now: SystemTime) -> Due {
    let due = Due::after_window(now);
    // SAFETY: a valid source by the contract of this function.
    unsafe {
        jmap_config::delete_refused::write(child, None);
        jmap_config::pending_delete_server::write(child, login);
        jmap_config::pending_delete::write(child, Some(due));
        e_source_set_enabled(child, GFALSE);
    }
    due
}

/// A child source with a pending delete, as [`settle`] sees it.
pub trait PendingChild {
    /// The uid of the source. [`watch`] uses it to watch each child only once.
    fn uid(&self) -> String;
    /// `false` if the registry no longer has the source.
    fn present(&self) -> bool;
    /// The `enabled` property of the source.
    fn enabled(&self) -> bool;
    /// The stored due time, or `None` for no pending delete.
    fn due(&self) -> Option<Due>;
    /// Removes the stored due time, as [`clear_due`]. Runs with a lock that the main
    /// thread takes, so it must not wait for that thread.
    fn clear_due(&self);
    /// Shows the source again: enables it and removes the due time, as [`restore`].
    /// `reason` tells the user why.
    fn restore(&self, reason: &str);
    /// Destroys the collection on the server.
    fn destroy_on_server(&self) -> Result<(), DeleteError>;
    /// Removes the source from the registry. The `Err` is the reason from EDS.
    fn remove(&self) -> Result<(), String>;
}

/// The result of one [`settle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled {
    /// The source has no due time.
    NotPending,
    /// The registry no longer has the source. Nothing goes to the server.
    Gone,
    /// The source is enabled again. Its due time is cleared.
    Undone,
    /// The due time is in the future. Check again after this time.
    Wait(Duration),
    /// The collection is destroyed and the source is removed.
    Destroyed,
    /// The collection cannot be deleted. The source is enabled again.
    Restored,
    /// The destroy got no answer. The delete stays pending until a [`retry`].
    Kept,
    /// The collection is destroyed, but EDS did not remove the source. The source
    /// stays disabled with no due time. The next populate removes it.
    Stale,
}

/// Checks `child` once at `now`, and does what [`decide`] tells.
pub fn settle(child: &impl PendingChild, now: SystemTime) -> Settled {
    match check(child, now) {
        Checked::Due => destroy(child),
        Checked::Done(settled) => settled,
    }
}

/// The part of a [`settle`] that sends nothing to the server.
enum Checked {
    Done(Settled),
    Due,
}

fn check(child: &impl PendingChild, now: SystemTime) -> Checked {
    if !child.present() {
        return Checked::Done(Settled::Gone);
    }
    match decide(child.enabled(), child.due(), now) {
        Pending::NotPending => Checked::Done(Settled::NotPending),
        Pending::Undone => {
            child.clear_due();
            Checked::Done(Settled::Undone)
        }
        Pending::Wait(left) => Checked::Done(Settled::Wait(left)),
        Pending::Destroy => Checked::Due,
    }
}

fn destroy(child: &impl PendingChild) -> Settled {
    if let Err(failure) = child.destroy_on_server() {
        if failure.permits_retry() {
            tracing::warn!(
                resource_id = child.uid(),
                "pending delete: the destroy waits for the next login: {failure}"
            );
            return Settled::Kept;
        }
        log_critical_for_resource(
            &child.uid(),
            &format!(
                "pending delete: the collection cannot be deleted, so the source is shown again: {failure}"
            ),
        );
        child.restore(&failure.to_string());
        return Settled::Restored;
    }
    if let Err(reason) = child.remove() {
        log_critical_for_resource(
            &child.uid(),
            &format!(
                "pending delete: the collection is deleted, but the source could not be removed: {reason}"
            ),
        );
        child.clear_due();
        return Settled::Stale;
    }
    Settled::Destroyed
}

/// The uids that a [`watch`] thread watches now, each with a count of the
/// [`delete_later`] and [`retry`] calls while that thread ran.
///
/// The lock also covers each check of a thread and each [`delete_later`].
/// Without it, a check can clear the due time of a delete that starts after the
/// check read the source, and that delete then has no thread.
static WATCHED: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

fn watched() -> MutexGuard<'static, BTreeMap<String, u64>> {
    WATCHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Removes a uid from [`WATCHED`] if its thread stops on a panic.
struct Unwatch(Option<String>);

impl Drop for Unwatch {
    fn drop(&mut self) {
        if let Some(uid) = self.0.take() {
            watched().remove(&uid);
        }
    }
}

/// Defers the delete of `source` (refer to [`defer`]) and starts a [`watch`]
/// of `child`, under one lock.
///
/// If a thread already watches `child`, that thread starts its wait again.
/// Thus a delete after an Undo gets a full window.
///
/// Returns `None` if the main context of `source` ended before the delete.
///
/// # Safety
///
/// `source` must be a valid `ESource`, and `child` must stand for it.
pub unsafe fn delete_later<C: PendingChild + Send + 'static>(
    source: *mut ESource,
    login: &str,
    child: C,
    now: SystemTime,
) -> Option<Due> {
    let login = login.to_owned();
    // The main thread also takes the lock, so take it only on that thread.
    // SAFETY: the contract of this function.
    unsafe {
        change_in_one_step(source, move |source| {
            let mut watched = watched();
            let due = defer(source, &login, now);
            start_again(&mut watched, child);
            due
        })
    }
}

/// Tries the delete of `child` again if its due time is past.
///
/// If a thread sends the destroy of `child` now, that thread tries one more time
/// when its destroy gets no answer. So a login during a slow destroy is not lost.
pub fn retry<C: PendingChild + Send + 'static>(child: C) {
    let mut watched = watched();
    if decide(child.enabled(), child.due(), SystemTime::now()) == Pending::Destroy {
        start_again(&mut watched, child);
    }
}

fn start_again<C: PendingChild + Send + 'static>(uids: &mut BTreeMap<String, u64>, child: C) {
    match uids.get_mut(&child.uid()) {
        Some(restarts) => *restarts = restarts.wrapping_add(1),
        None => {
            let _ = start(uids, child);
        }
    }
}

/// Starts a thread that runs [`settle`] on `child` until the result is not a
/// wait. Returns `None` if a thread already watches this child, so two
/// threads cannot send two destroys.
///
/// The thread holds `child` for at most the undo window. A stop of the process
/// stops the thread, and the stored due time continues the delete after the
/// next start.
pub fn watch<C: PendingChild + Send + 'static>(child: C) -> Option<JoinHandle<Settled>> {
    start(&mut watched(), child)
}

fn start<C: PendingChild + Send + 'static>(
    uids: &mut BTreeMap<String, u64>,
    child: C,
) -> Option<JoinHandle<Settled>> {
    let uid = child.uid();
    if uids.contains_key(&uid) {
        return None;
    }
    uids.insert(uid.clone(), 0);
    let spawned = thread::Builder::new()
        .name("jmap-pending-delete".to_owned())
        .spawn(move || {
            let uid_of_thread = child.uid();
            let mut unwatch = Unwatch(Some(uid_of_thread.clone()));
            // The first wait sets the end on the monotonic clock, as the timer of
            // the info bar does. A wall clock that moves back cannot extend it.
            let mut end: Option<Instant> = None;
            let mut restarts = 0;
            loop {
                let mut watched = watched();
                // A new delete of the same child sets a new end.
                if let Some(&count) = watched.get(&uid_of_thread)
                    && count != restarts
                {
                    restarts = count;
                    end = None;
                }
                let mut checked = check(&child, SystemTime::now());
                if let Checked::Done(Settled::Wait(left)) = checked {
                    let now = Instant::now();
                    let end = *end.get_or_insert(now + left);
                    if now < end {
                        drop(watched);
                        thread::sleep(left.min(end - now));
                        continue;
                    }
                    checked = Checked::Due;
                }
                let settled = match checked {
                    Checked::Done(settled) => settled,
                    Checked::Due => {
                        drop(watched);
                        let settled = destroy(&child);
                        watched = self::watched();
                        if watched.get(&uid_of_thread) != Some(&restarts) {
                            continue;
                        }
                        settled
                    }
                };
                // The thread ends here, so remove the uid in the same lock as
                // the last check.
                if let Some(uid) = unwatch.0.take() {
                    watched.remove(&uid);
                }
                return settled;
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(error) => {
            uids.remove(&uid);
            log_critical_for_resource(
                &uid,
                &format!("pending delete: no thread to wait for the due time: {error}"),
            );
            None
        }
    }
}
