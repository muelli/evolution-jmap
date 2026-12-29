// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One message with unsent keyword changes on two rows.
//!
//! A filing that waits for a connection gives the message a second row, a clone
//! ([`crate::transfer`]). The clone also takes an unsent star of the first row.
//! If the user removes the star on the clone, that row has no difference from the
//! server, so it sends nothing. The first row then sends the star.
//!
//! The same applies to a star that the user removes on the first row.
//!
//! Thus both rows remember the keywords that they had at the filing
//! ([`start_keywords`]). A difference from them is a later click. Before a walk or
//! a transfer sends something, [`share_clicks`] gives these clicks to the other
//! rows of the message.
//!
//! After the first row sent its change, [`tell_sent`] records on the other rows that
//! the server has it. Without that, a star that the user removes later on the clone
//! would also show no difference.
//!
//! A junk mark is not shared, because it also moves the message (`crate::junk`).

use std::ffi::{CStr, CString};

use eds_sys::{
    CamelFolder, CamelFolderSummary, CamelMessageInfo, camel_folder_get_folder_summary,
    camel_folder_summary_get, camel_message_info_get_folder_flagged,
    camel_message_info_property_lock, camel_message_info_property_unlock,
};
use glib_sys::GFALSE;
use jmap_backend_core::owned::Owned;
use jmap_mail_sync::KeywordChange;

use crate::junk::JunkWalk;
use crate::message_info::{
    pending_append, pending_filing, row_keywords, server_keywords, set_server_keywords,
    set_start_keywords, start_keywords, take_clicks,
};
use crate::transfer::{cached_siblings, save_row};

/// A row and the summary that holds it.
type Row = (*mut CamelFolderSummary, Owned<CamelMessageInfo>);

/// Runs `read` with the row locked. A refresh writes the keyword columns under the
/// same lock, and between two writes its change looks like a click of the user.
///
/// # Safety
///
/// `row` must point at a live `CamelMessageInfo`.
unsafe fn locked<T>(row: *mut CamelMessageInfo, read: impl FnOnce() -> T) -> T {
    // SAFETY: the contract above. The lock is recursive.
    unsafe {
        camel_message_info_property_lock(row);
        let answer = read();
        camel_message_info_property_unlock(row);
        answer
    }
}

/// The keyword change of the row that is not on the server, without a junk mark.
///
/// # Safety
///
/// `row` must point at a live `CamelMessageInfo`.
unsafe fn unsent_clicks(row: *mut CamelMessageInfo) -> Option<KeywordChange> {
    // SAFETY: the contract above.
    let (server, shown) = unsafe {
        locked(row, || {
            let waits = camel_message_info_get_folder_flagged(row) != GFALSE;
            waits.then(|| (server_keywords(row).unwrap_or_default(), row_keywords(row)))
        })
    }?;
    let change = KeywordChange::between(&server, &shown).without_junk();
    (!change.is_empty()).then_some(change)
}

/// The clicks on the row after it got its [`start_keywords`].
///
/// # Safety
///
/// `row` must point at a live `CamelMessageInfo`.
unsafe fn later_clicks(row: *mut CamelMessageInfo) -> Option<KeywordChange> {
    // SAFETY: the contract above.
    let (start, shown) =
        unsafe { locked(row, || Some((start_keywords(row)?, row_keywords(row)))) }?;
    let change = KeywordChange::between(&start, &shown).without_junk();
    (!change.is_empty()).then_some(change)
}

/// Whether the row has a filing or a keyword change that is not on the server.
///
/// # Safety
///
/// `row` must point at a live `CamelMessageInfo`.
unsafe fn waits(row: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above.
    unsafe { pending_filing(row).is_some() || unsent_clicks(row).is_some() }
}

/// Lets `row` and `clone`, a new row of the same message, remember their keywords,
/// if `row` has a change that is not on the server. The user can take that change
/// back on each of them.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary` that holds `row`, and `clone`
/// at a live `CamelMessageInfo`.
pub(crate) unsafe fn start_clone(
    summary: *mut CamelFolderSummary,
    row: *mut CamelMessageInfo,
    clone: *mut CamelMessageInfo,
) {
    // SAFETY: the contract above. A clone of a clone has the start already.
    unsafe {
        if unsent_clicks(row).is_none() {
            return;
        }
        for each in [row, clone] {
            locked(each, || {
                if start_keywords(each).is_none() {
                    set_start_keywords(each, Some(row_keywords(each)));
                }
            });
        }
        save_row(summary, row);
    }
}

/// Gives the unsent change of `row` to the row that the destination of a queued
/// filing has already. The user sees the message arrive there with its marks.
///
/// # Safety
///
/// `target` must point at a live `CamelFolderSummary`, `row` at a live row.
pub(crate) unsafe fn give_to_arrival(
    row: *mut CamelMessageInfo,
    target: *mut CamelFolderSummary,
    uid: &CStr,
) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let Some(change) = unsent_clicks(row) else {
            return;
        };
        let Some(there) = Owned::from_raw(camel_folder_summary_get(target, uid.as_ptr())) else {
            return;
        };
        let there = there.as_ptr();
        locked(there, || {
            if start_keywords(there).is_none() {
                set_start_keywords(there, Some(row_keywords(there)));
            }
        });
        take_clicks(there, &change);
        save_row(target, there);
    }
}

/// Gives the later clicks on each row of the messages `uids` to the other rows
/// that wait for the server, in all folders of the account that were listed.
///
/// Most messages have one row and no waiting filing. They cost no folder here.
///
/// Returns the unsent change of each row that can have a second row, for
/// [`tell_sent`].
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn share_clicks<'a>(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uids: impl Iterator<Item = &'a CStr>,
) -> Vec<(CString, KeywordChange)> {
    let mut unsent = Vec::new();
    for uid in uids {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        unsafe {
            let Some(here) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            else {
                continue;
            };
            let row = here.as_ptr();
            // The row that a folder had before a copy arrived has no filing.
            let has_twin = pending_filing(row).is_some() || start_keywords(row).is_some();
            let sends_twice = has_twin && unsent_clicks(row).is_some();
            if pending_append(row).is_some() || !(sends_twice || later_clicks(row).is_some()) {
                continue;
            }
            if walk.cached.is_none() {
                walk.cached = cached_siblings(folder).ok();
            }
            let mut rows = vec![(summary, here)];
            rows.extend(other_rows(walk, uid));
            share_between(&rows);
            if sends_twice && let Some(change) = unsent_clicks(row) {
                unsent.push((uid.to_owned(), change));
            }
        }
    }
    unsent
}

/// The rows of the message in the other folders that `walk` has open.
///
/// # Safety
///
/// The folders of `walk` must be live, with their summaries.
unsafe fn other_rows(walk: &JunkWalk, uid: &CStr) -> Vec<Row> {
    let others = walk.cached.iter().flatten();
    others
        .filter_map(|other| {
            // SAFETY: the contract above. `Owned` releases the reference of the row.
            unsafe {
                let summary = camel_folder_get_folder_summary(other.as_ptr());
                if summary.is_null() {
                    return None;
                }
                let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
                Some((summary, row))
            }
        })
        .collect()
}

/// Records on the other rows of each message which part of `unsent` the server has
/// now. A change that it refused is not on the row of `summary` as sent.
///
/// # Safety
///
/// `summary` must point at the live summary that [`share_clicks`] got, with the same
/// `walk`.
pub(crate) unsafe fn tell_sent(
    walk: &JunkWalk,
    summary: *mut CamelFolderSummary,
    unsent: Vec<(CString, KeywordChange)>,
) {
    for (uid, change) in unsent {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        unsafe {
            let Some(row) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) else {
                continue;
            };
            let server = server_keywords(row.as_ptr()).unwrap_or_default();
            if server.patched(&change) != server {
                continue;
            }
            for (summary, other) in other_rows(walk, &uid) {
                let other = other.as_ptr();
                locked(other, || {
                    let before = server_keywords(other).unwrap_or_default();
                    // A mark that this row does not show would look like one to remove.
                    let change = change.shown_by(&row_keywords(other));
                    set_server_keywords(other, before.patched(&change));
                });
                save_row(summary, other);
            }
        }
    }
}

/// The part of [`share_clicks`] for the rows of one message.
///
/// # Safety
///
/// Each entry must have a live summary and a live row of it.
unsafe fn share_between(rows: &[Row]) {
    for (index, (summary, from)) in rows.iter().enumerate() {
        let from = from.as_ptr();
        // SAFETY: the contract above.
        let Some(clicks) = (unsafe { later_clicks(from) }) else {
            continue;
        };
        let others = rows.iter().enumerate().filter(|(other, _)| *other != index);
        let mut shared = false;
        for (_, (summary, to)) in others {
            // SAFETY: the contract above.
            unsafe {
                if waits(to.as_ptr()) {
                    take_clicks(to.as_ptr(), &clicks);
                    save_row(*summary, to.as_ptr());
                    shared = true;
                }
            }
        }
        // SAFETY: the contract above. With no other row that waits, the row is
        // like each other row again. A click after the read above stays a later one.
        unsafe {
            locked(from, || {
                let start = start_keywords(from).filter(|_| shared);
                set_start_keywords(from, start.map(|start| start.patched(&clicks)));
            });
            save_row(*summary, from);
        }
    }
}
