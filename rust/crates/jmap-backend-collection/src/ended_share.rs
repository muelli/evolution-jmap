// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A shared collection that the server no longer gives to this user, and that stays
//! because its cache has an unsent change.
//!
//! The change can perhaps never go out, so the user must be able to remove the
//! collection. "Delete" must then send nothing to the server: the collection
//! belongs to another user. Thus the child is not `remote-deletable` but
//! `removable`. Evolution then asks EDS to remove the source on this computer, and
//! [`crate::delete_resource`] gets no call.
//!
//! EDS clears `removable` when it loads a child. The mark of
//! [`jmap_config::ended_share`] stays in the keyfile, and `child_added` calls
//! [`offer_removal`] for a child with this mark.

use std::time::{SystemTime, UNIX_EPOCH};

use eds_sys::{
    ESource, e_server_side_source_set_remote_deletable, e_server_side_source_set_removable,
    e_source_ref_main_context,
};
use glib_sys::{GFALSE, GTRUE, g_main_context_unref};
use gobject_sys::{g_object_ref, g_signal_emit_by_name};
use jmap_backend_core::invoke::invoke_in;
use jmap_backend_core::owned::Owned;
use jmap_config::ended_share;

/// Marks `child` as an ended share, and lets the user remove it on this computer.
///
/// # Safety
///
/// `child` must be a valid `EServerSideSource`.
pub unsafe fn keep(child: *mut ESource) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_or(1, |since| since.as_secs().max(1).cast_signed());
    // SAFETY: the contract of this function.
    unsafe {
        change(child, "keep an ended share", move |child| {
            offer_removal(child);
            // Each fan-out comes here. Only the first one writes the file.
            let first = ended_share::read(child).is_none();
            if first {
                ended_share::write(child, Some(now));
            }
            first
        });
    }
}

/// Removes the mark of `child`, because the server gives the collection again.
/// A child with no mark does not change.
///
/// # Safety
///
/// As [`keep`], but a child with no mark can be any valid `ESource`.
pub unsafe fn returned(child: *mut ESource) {
    // SAFETY: the contract of this function.
    unsafe {
        if ended_share::read(child).is_none() {
            return;
        }
        change(child, "a share returned", |child| {
            e_server_side_source_set_removable(child.cast(), GFALSE);
            ended_share::write(child, None);
            true
        });
    }
}

/// Lets the user remove `child` on this computer, and not on the server.
///
/// # Safety
///
/// `child` must be a valid `EServerSideSource`.
pub unsafe fn offer_removal(child: *mut ESource) {
    // SAFETY: the contract of this function.
    unsafe {
        e_server_side_source_set_remote_deletable(child.cast(), GFALSE);
        e_server_side_source_set_removable(child.cast(), GTRUE);
    }
}

/// Runs `f` on the thread of the main context of `child`, and does not wait for it.
/// If `f` returns true, EDS stores the source before that thread does anything else.
/// [`crate::deferred_delete`] tells why a change must not come from another thread.
///
/// # Safety
///
/// `child` must be a valid `ESource`.
unsafe fn change<F>(child: *mut ESource, label: &'static str, f: F)
where
    F: FnOnce(*mut ESource) -> bool + Send + 'static,
{
    struct Held(Owned<ESource>);
    // SAFETY: the reference count is atomic, and only the closure uses the source.
    unsafe impl Send for Held {}

    // SAFETY: a valid source. The closure keeps its own reference.
    unsafe {
        let Some(held) = Owned::from_raw(g_object_ref(child.cast()).cast()) else {
            return;
        };
        let held = Held(held);
        let context = e_source_ref_main_context(child);
        invoke_in(context, label, move || {
            let held = held;
            let child = held.0.as_ptr();
            if f(child) {
                g_signal_emit_by_name(child.cast(), c"changed".as_ptr());
            }
        });
        g_main_context_unref(context);
    }
}
