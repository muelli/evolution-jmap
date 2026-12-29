// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CamelFolderSummary`: the object that keeps the rows that
//! [`crate::message_info`] builds for a folder.
//!
//! A `CamelFolder` alone is only a name and a store. The summary holds the
//! contents of the folder. Camel asks the summary for the message count of the
//! folder, for the uid list of the message list, and for the row of each line.
//! Camel asks nothing of a folder that has no summary. Camel tests the
//! `CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY` flag first, and [`crate::folder`] can
//! set that flag only because this summary exists.
//!
//! ## The subclass
//!
//! `CamelJmapSummary` overrides two vfuncs. Usually, a `CamelFolderSummary`
//! subclass builds rows from *messages*. The three `message_info_new_from_*`
//! vfuncs make a row from a parser, a MIME message or a header list, and
//! `next_uid_string` makes a uid for a message that has no uid. This provider
//! does not use those four paths. It does not parse a JMAP folder: the rows
//! come from `Email/get` as structured data, and each row has the immutable id
//! of the server.
//!
//! The first purpose of the subclass is a value that is not a vfunc:
//! `message_info_type`, the class of each row that Camel makes. Camel reads
//! that field when it loads the summary from the database. Without it, a folder
//! has plain `CamelMessageInfoBase` rows after a restart. These rows have no
//! [`server keywords`], and without that column a flag change is a guess, not a
//! difference. The rows that [`crate::message_info`] builds always have the
//! subclass type. This field gives the same type to the rows that Camel builds.
//!
//! [`server keywords`]: crate::message_info::server_keywords
//!
//! ## The state of the rows
//!
//! The two overridden vfuncs are `summary_header_save` and
//! `summary_header_load`. They save and load one string: the `Email` state of
//! the last listing of this mailbox. The state is a fact about the rows (it
//! tells which state they agree with). Thus the summary keeps it, not the
//! folder, and the state is stored and loaded together with the rows. A state
//! kept only in memory is lost at a restart. That case is the most important:
//! without a stored state, the first refresh of each session lists every
//! mailbox in full.
//!
//! The header also keeps the origin of the rows: the API URL and the account
//! id. An `Email` id is unique only on one server, so [`adopt_origin`] removes
//! the rows when the origin changes.
//!
//! Camel keeps one header record per folder next to the rows. The record has a
//! `bdata` field for provider data that Camel does not have. The message row
//! has a `bdata` field too, and [`crate::message_info`] keeps the keywords in
//! it. One difference controls the format below. All classes in the chain write
//! and read the `bdata` of a row through one shared cursor. The `bdata` of a
//! header has no shared cursor: `summary_header_load` gets only the record.
//! Thus the field belongs to the last class in the chain, and this class writes
//! all of the field. It does not append to it.
//!
//! The record is `CamelFIRecord` up to EDS 3.52 and `CamelStoreDBFolderRecord`
//! from 3.58. This module names it [`eds_sys::compat::CamelSummaryFolderRecord`].
//! EDS 3.58 also changed the *signature* of `summary_header_save` (this did not
//! occur for the message row). Before, the vfunc allocates a record and returns
//! it. After, the vfunc fills the record of the caller and reports success.
//! Thus this module has two versions of that vfunc. Both use one function that
//! writes the field.
//!
//! The field starts with a format number before the state. This is for an
//! upgrade, not for a restart. This version must not read a header from a
//! later version of this provider as a state. When the number is not known,
//! the summary has no state. The cost is one full listing, which is the
//! current behaviour of a folder without a state. A misread field can cost
//! the mailbox.
//!
//! ## A message that no listing showed yet
//!
//! A copy or a move that lands with a connection gives this folder no row until the
//! next listing. The header keeps the uid of such a message (`note_unlisted`). An
//! offline move through this folder then takes the message out of it on the server
//! too, also after a restart.
//!
//! ## A listing is not a copy
//!
//! Each refresh of the folder calls [`apply_listing`], so most of the rows that
//! it gets are already in the summary. Three rules apply, and the tests examine
//! them:
//!
//! - When the listing does not name a message, the message is not in the
//!   mailbox, and its row is removed. JMAP moves mail through a change of
//!   `mailboxIds`, so inside one folder a move and a delete look the same.
//! - When a message has a row, the row stays and only its mutable columns
//!   change. RFC 8621 §4.1 makes all properties except `keywords` and
//!   `mailboxIds` immutable, so a refresh cannot get other new data. A new row
//!   would also delete the local marks that Camel keeps in the same flags word.
//! - A new message gets a row with the id of the server, not a uid from the
//!   summary.
//!
//! ## A delta is not a listing
//!
//! [`apply_delta`] is the other path for rows. It is necessary because the
//! first rule above is incorrect for a delta. `Email/changes` gives data for the
//! *account*: it tells what changed, not what is in the mailbox. A row that the
//! delta does not name has no new data. If [`apply_listing`] got a delta with
//! one new message, it would remove all other rows of the folder.
//!
//! Thus the two functions write a row in the same way, but a row that is not
//! named has a different meaning. A delta tells which messages this mailbox
//! holds now (`present`) and which it does not hold (`absent`). All other rows
//! stay as they are. A delta also gives data that a listing cannot give (see
//! [`crate::changes`]). When the delta names a message that has no row, the
//! message arrived after the state that the folder recorded. That is the
//! meaning of recent.

use std::collections::BTreeSet;
use std::ffi::CStr;
use std::ptr;
use std::sync::Mutex;

use eds_sys::compat::{CamelSummaryFolderRecord, summary_dup_uids, summary_free_uids};
use eds_sys::{
    CamelFolder, CamelFolderSummary, CamelFolderSummaryClass, CamelMessageInfo,
    camel_folder_summary_add, camel_folder_summary_check_uid, camel_folder_summary_count,
    camel_folder_summary_get, camel_folder_summary_get_folder, camel_folder_summary_get_type,
    camel_folder_summary_load, camel_folder_summary_lock, camel_folder_summary_remove_uid,
    camel_folder_summary_touch, camel_folder_summary_unlock, camel_folder_take_folder_summary,
    camel_message_info_clone, camel_message_info_get_folder_flagged, camel_message_info_set_dirty,
    camel_message_info_set_folder_flagged, camel_util_bdata_get_number,
    camel_util_bdata_get_string, camel_util_bdata_put_number, camel_util_bdata_put_string,
};
use glib_sys::{
    GError, GFALSE, GTRUE, GType, g_clear_error, g_free, g_string_free, g_string_new, gboolean,
    gchar,
};
use gobject_sys::g_object_new;
use jmap_backend_core::instance::Slot;
use jmap_backend_core::marshal::checked_borrow;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_backend_core::subclass::{self, ObjectSubclass, register_static};
use jmap_backend_core::trampoline::{guard, log_critical};
use jmap_mail_sync::{MessageFlags, MessageSummary};
use jmap_proto::{Id, State};

use crate::changes::Changes;
use crate::folder_info::{c_string, sanitized};
use crate::message_info::{
    PendingAppend, clear_pending_write, drop_pending_filing, message_info_type, new_message_info,
    pending_append, pending_filing, renew_blob_id, set_pending_append, update_listed_columns,
    update_message_info,
};
use crate::transfer::arrived_here;

/// The format number of the stored header. Increase it when the meaning of the
/// fields after it changes. A header with a different number gives a summary
/// with no state, the same as a folder that has never listed.
///
/// Version 2 adds the origin after the state.
const HEADER_VERSION: i64 = 2;

/// The format that stores the state only. It loads as a state with no origin.
const HEADER_VERSION_STATE_ONLY: i64 = 1;

/// The format that stores the origin, for rows whose state was removed. The
/// number after the origin is 1 if a listing gave the rows.
const HEADER_VERSION_ORIGIN_ONLY: i64 = 3;

/// The mailbox that the rows of a summary are from, as the header stores it: the
/// account that shares the mailbox (empty for the account itself), `/`, and the
/// id. An `Id` has no `/` (RFC 8620 §1.2).
pub(crate) fn mailbox_key(mailbox: &Id, owner: Option<&Id>) -> String {
    format!("{}/{mailbox}", owner.map_or("", Id::as_str))
}

/// What the summary records about its rows: the state and the origin of the
/// listing that gave them.
///
/// It is public only so that `tests/hostile.rs` can name it. Its fields stay private.
#[derive(Default)]
pub struct Recorded {
    state: Option<State>,
    /// The server and account that gave the rows (see [`adopt_origin`]).
    origin: Option<String>,
    /// The [`mailbox_key`] of the rows. Camel keys them by the path, and another
    /// client can give the path to a different mailbox. `None` in the header of
    /// an earlier version.
    mailbox: Option<String>,
    /// Whether the last load of the rows from the disk failed (see [`load_missed_rows`]).
    not_loaded: bool,
    /// Whether a listing gave the rows. It stays when the state goes, so that a
    /// folder with no rows is known to be empty.
    listed: bool,
    /// The uids that another folder settled since the refresh that runs sent
    /// its request. `None` while no refresh runs (see [`Refreshing`]).
    settled: Option<BTreeSet<String>>,
    /// The messages that a filing put here and that no listing showed yet.
    unlisted: BTreeSet<String>,
}

/// The instance struct: the summary of Camel, plus the one fact about its rows
/// that Camel has no field for.
#[repr(C)]
pub struct JmapSummary {
    parent: CamelFolderSummary,
    /// The `Email` state of the listing that gave these rows. `None` for a
    /// summary that has never listed, so the next refresh lists and does not
    /// ask for a delta from an invented state.
    ///
    /// A [`Slot`], because the struct starts zeroed and no destructor runs when
    /// it is freed. A [`Mutex`], because each refresh writes it and Camel uses a
    /// folder from more than one thread.
    state: Slot<Mutex<Recorded>>,
}

impl JmapSummary {
    /// The Rust view of a summary from Camel, or `None` if the summary is not
    /// of this type.
    ///
    /// The type is checked for the same reason that [`crate::message_info`]
    /// checks a row: a folder that existed before this type was registered has
    /// a plain `CamelFolderSummary`.
    ///
    /// # Safety
    ///
    /// `summary` must be NULL or point at a live `CamelFolderSummary`.
    unsafe fn borrow<'a>(summary: *mut CamelFolderSummary) -> Option<&'a Self> {
        // SAFETY: the contract above makes the type check legal, and the check
        // makes the cast inside sound.
        unsafe { checked_borrow(summary, summary_type()) }
    }
}

/// The class struct. It adds no field to the parent class; `class_init` sets
/// the parent's `message_info_type`, which is the purpose of this type.
#[repr(C)]
pub struct JmapSummaryClass {
    parent_class: CamelFolderSummaryClass,
}

// SAFETY: both structs are #[repr(C)] and start with the CamelFolderSummary
// instance and class structs, whose layouts eds-sys's tests/layout.rs checks
// against `g_type_query`; CamelFolderSummary derives from GObject.
unsafe impl ObjectSubclass for JmapSummary {
    const NAME: &'static CStr = c"CamelJmapSummary";
    type Instance = JmapSummary;
    type Class = JmapSummaryClass;

    fn parent_type() -> GType {
        // SAFETY: the function has no arguments, and the type initialises
        // itself.
        unsafe { camel_folder_summary_get_type() }
    }

    fn class_init_types() -> Vec<GType> {
        // Register the row type before this type, not in its class initialiser.
        // `class_init` runs under the class-initialisation lock of GLib, and
        // there it cannot get the registration lock without inverting the two.
        vec![message_info_type()]
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: the class starts with CamelFolderSummaryClass, by the
        // contract above.
        let class = unsafe { &mut (*class).parent_class };
        // Camel makes a row of this type each time it builds a row itself. After
        // a restart, that is every row of every folder, from the summary
        // database.
        class.message_info_type = message_info_type();
        class.summary_header_save = Some(summary_header_save);
        class.summary_header_load = Some(summary_header_load);
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // Fill the slot here. Then an unlisted summary gives `None` because its
        // state is empty, not because the slot is empty. An empty slot is a bug
        // that looks like an empty state.
        //
        // SAFETY: the instance is being constructed, so this is the only
        // reference to it.
        unsafe { (*instance).state.init(Mutex::new(Recorded::default())) };
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // SAFETY: the instance is being finalized, so nothing can still reach
        // it and no borrow from `get` is alive.
        unsafe { (*instance).state.clear() };
    }
}

/// The `Email` state of the rows of `summary`. `None` if the summary has never
/// listed, or if it is not of this type.
///
/// This returns a copy, not a borrow, for the same reason as the keywords of a
/// row. The value is behind a mutex that gives out no references, so a refresh
/// that changes it cannot occur while a reader uses it.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn summary_state(summary: *mut CamelFolderSummary) -> Option<State> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let summary = unsafe { JmapSummary::borrow(summary) }?;
    let recorded = summary
        .state
        .get()?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    recorded.state.clone()
}

/// The origin of the rows of `summary`. `None` if the summary has not adopted
/// an origin, or if it is not of this type.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn summary_origin(summary: *mut CamelFolderSummary) -> Option<String> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let summary = unsafe { JmapSummary::borrow(summary) }?;
    let recorded = summary
        .state
        .get()?
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    recorded.origin.clone()
}

/// The [`mailbox_key`] of the rows of `summary`, if it is known.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
unsafe fn summary_mailbox(summary: *mut CamelFolderSummary) -> Option<String> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let summary = unsafe { JmapSummary::borrow(summary) }?;
    lock(summary.state.get()?).mailbox.clone()
}

/// The result of [`adopt_origin`].
pub enum Adopted {
    /// The rows are from this origin.
    Same,
    /// The rows were from a different origin and are gone. The folder must
    /// emit these removals.
    Replaced(Changes),
    /// Rows from a different origin are still there, because the cache refused
    /// the removal or did not load. The caller must send nothing for a row.
    Refused(Changes),
}

/// Makes `origin` the origin of the rows, and removes the rows of a different
/// origin.
///
/// The origin names the server and the account (see [`crate::origin`]). An
/// `Email` id is unique only in one account of one server. Two servers can give
/// the same id to different messages. A row keeps its immutable columns at each
/// refresh, so a row from the old server keeps its subject under the id of a
/// different message. A change that waits on such a row would go to that
/// message. Thus a change of origin removes all rows and the state, and the
/// next listing builds the rows again. Only a message that waits for its own
/// upload stays, because no server has it. It then waits for `mailbox`, which
/// is the mailbox of the folder on the new server.
///
/// The same occurs when the rows are from a different mailbox. Another client
/// can delete a folder and make a new one with its path. See
/// `crate::moved_folders` for a mailbox that only has a new path.
///
/// If a row stays, the summary keeps the old origin, and the next call tries
/// again.
///
/// A summary with no origin adopts `origin` and keeps its rows. Such a summary
/// was written before the header had an origin, and its rows are most likely
/// from the same server.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn adopt_origin(
    summary: *mut CamelFolderSummary,
    origin: &str,
    mailbox: &Id,
    owner: Option<&Id>,
) -> Adopted {
    let key = mailbox_key(mailbox, owner);
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(slot) = (unsafe { JmapSummary::borrow(summary) }).and_then(|s| s.state.get()) else {
        return Adopted::Same;
    };
    let recorded = || {
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    // SAFETY: the summary is live and of this type, by the borrow above. The
    // summary lock is recursive, and the row removal takes it again. No call
    // into Camel runs while `recorded` is locked.
    unsafe {
        camel_folder_summary_lock(summary);
        let (known, rows_of, not_loaded) = {
            let recorded = recorded();
            (
                recorded.origin.clone(),
                recorded.mailbox.clone(),
                recorded.not_loaded,
            )
        };
        let same_origin = known.is_none_or(|known| crate::origin::same(&known, origin));
        let adopted = match (same_origin, rows_of) {
            (true, Some(rows_of)) if rows_of == key => Adopted::Same,
            (true, None) => {
                {
                    let mut recorded = recorded();
                    recorded.origin.get_or_insert_with(|| origin.to_owned());
                    recorded.mailbox = Some(key);
                }
                camel_folder_summary_touch(summary);
                Adopted::Same
            }
            _ => {
                {
                    let mut recorded = recorded();
                    recorded.state = None;
                    recorded.listed = false;
                    recorded.unlisted.clear();
                }
                let changes = remove_foreign_rows(summary, mailbox);
                camel_folder_summary_touch(summary);
                if not_loaded || !changes.kept().is_empty() {
                    tracing::warn!("could not remove the rows of another mailbox from the cache");
                    Adopted::Refused(changes)
                } else {
                    let mut recorded = recorded();
                    recorded.origin = Some(origin.to_owned());
                    recorded.mailbox = Some(key);
                    Adopted::Replaced(changes)
                }
            }
        };
        camel_folder_summary_unlock(summary);
        adopted
    }
}

/// Removes each row, except a message that waits for its own upload. Such a row
/// loses its queued filing, because the filing names mailboxes of the old server,
/// and its upload goes to `mailbox`.
///
/// # Safety
///
/// `summary` must be live and locked.
unsafe fn remove_foreign_rows(summary: *mut CamelFolderSummary, mailbox: &Id) -> Changes {
    let mut changes = Changes::new();
    // SAFETY: the contract above. `row_uids` copies the uids, and `Owned`
    // releases the reference of each row.
    unsafe {
        for uid in row_uids(summary) {
            let key = c_string(&uid);
            let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, key.as_ptr()))
            else {
                // The row can hold a message that no server has.
                changes.keep(&uid);
                continue;
            };
            if pending_append(info.as_ptr()).is_some() {
                let append = PendingAppend::into_mailbox(mailbox.clone());
                set_pending_append(info.as_ptr(), Some(append));
                camel_message_info_set_dirty(info.as_ptr(), GTRUE);
                if drop_pending_filing(info.as_ptr()) {
                    changes.change(&uid);
                }
            } else if remove_uid(summary, key.as_ptr()) {
                changes.remove(&uid);
            } else {
                changes.keep(&uid);
            }
        }
    }
    changes
}

/// The number of rows in `summary`. A refresh uses this number to decide how
/// much of the mailbox to fetch.
///
/// Camel counts in `guint`. The count is used only as a cost estimate against a
/// number of messages, so a count that does not fit in `usize` becomes
/// `usize::MAX`. For a mailbox that large, the estimate is "very large" in all
/// cases.
///
/// Zero for a NULL summary. This is not a special case: a folder with no rows
/// gets no benefit from a delta.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn summary_rows(summary: *mut CamelFolderSummary) -> usize {
    if summary.is_null() {
        return 0;
    }
    // SAFETY: a live summary by the contract above; the accessor takes the
    // summary's own lock.
    let count = unsafe { camel_folder_summary_count(summary) };
    usize::try_from(count).unwrap_or(usize::MAX)
}

/// Whether a listing gave the rows of `summary` and they are all in memory. With
/// no rows, the folder is then empty, not unknown.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn was_listed(summary: *mut CamelFolderSummary) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    unsafe { JmapSummary::borrow(summary) }
        .and_then(|summary| summary.state.get())
        .is_some_and(|slot| {
            let recorded = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            recorded.listed && !recorded.not_loaded
        })
}

/// Records the state of one listing, and replaces the state that the summary
/// had.
///
/// It touches the summary when the state changes. Camel does not save a
/// summary that is not marked as changed, and a refresh with no new mail
/// changes nothing else. Without the touch, the state is lost with the folder.
///
/// It does nothing for a summary that is not of this type. The result is the
/// same as `None`: a folder that cannot keep a state does a full listing.
///
/// It also does nothing when a different folder settled a row during the
/// refresh. A later delta does not always name that row.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn set_summary_state(summary: *mut CamelFolderSummary, state: State) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(borrowed) = (unsafe { JmapSummary::borrow(summary) }) else {
        return;
    };
    let Some(slot) = borrowed.state.get() else {
        return;
    };
    {
        let mut slot = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.settled.as_ref().is_some_and(|rows| !rows.is_empty()) {
            return;
        }
        if slot.state.as_ref() == Some(&state) {
            // This is the usual result for a mailbox with no writes. If this
            // marked the summary as changed, Camel would write the database at
            // each poll of each folder.
            return;
        }
        slot.state = Some(state);
        slot.listed = true;
    }
    // SAFETY: the summary is live and of this type, by the borrow above.
    unsafe { camel_folder_summary_touch(summary) };
}

/// Forgets the recorded state of `summary`, the way a change of origin
/// already does. The next refresh has no state to ask `Email/changes`
/// since, so it lists the mailbox in full and reconciles the rows against
/// what the server actually has.
///
/// Also used for a queued append whose bytes are gone (`crate::append`).
/// Used after a filing the server refused with `notFound`: the row left is
/// removed on this folder's own say-so, not on a listing, so a hostile or
/// buggy server that still lists the message would otherwise leave that row
/// gone for good.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub unsafe fn clear_summary_state(summary: *mut CamelFolderSummary) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(borrowed) = (unsafe { JmapSummary::borrow(summary) }) else {
        return;
    };
    let Some(slot) = borrowed.state.get() else {
        return;
    };
    {
        let mut slot = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.state.is_none() {
            return;
        }
        slot.state = None;
    }
    // SAFETY: the summary is live and of this type, by the borrow above.
    unsafe { camel_folder_summary_touch(summary) };
}

/// A refresh that waits for its answer, until the drop.
///
/// A queued filing has a row in two folders, and the folder that sends it
/// settles both ([`settled_elsewhere`]). The folder lock of a refresh covers
/// only its own folder, so its answer can be older than the filing. The answer
/// then does not add or remove that row, and the next refresh lists in full.
pub(crate) struct Refreshing(*mut CamelFolderSummary);

impl Refreshing {
    /// # Safety
    ///
    /// `summary` must be NULL or point at a `CamelFolderSummary` that lives
    /// longer than the result.
    pub(crate) unsafe fn start(summary: *mut CamelFolderSummary) -> Self {
        // SAFETY: the contract above.
        unsafe { with_recorded(summary, |recorded| recorded.settled = Some(BTreeSet::new())) };
        Self(summary)
    }
}

impl Drop for Refreshing {
    fn drop(&mut self) {
        // SAFETY: the contract of `start`.
        unsafe { with_recorded(self.0, |recorded| recorded.settled = None) };
    }
}

/// Notes that a different folder settles the row of `uid`. Call this before
/// the change of the row, so that a refresh cannot see the change alone.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub(crate) unsafe fn settled_elsewhere(summary: *mut CamelFolderSummary, uid: &CStr) {
    let uid = uid.to_string_lossy();
    // SAFETY: the contract above.
    unsafe {
        with_recorded(summary, |recorded| {
            if let Some(settled) = &mut recorded.settled {
                settled.insert(uid.into_owned());
            }
        });
    }
}

/// Whether the answer of the refresh that runs can be too old for `uid`.
///
/// # Safety
///
/// As [`settled_elsewhere`].
unsafe fn answer_is_old(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    let uid = uid.to_string_lossy();
    // SAFETY: the contract above.
    unsafe {
        with_recorded(summary, |recorded| {
            let settled = recorded.settled.as_ref();
            settled.is_some_and(|settled| settled.contains(uid.as_ref()))
        })
    }
    .unwrap_or(false)
}

/// Runs `with` on the record of `summary`, if the summary is of this type.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
unsafe fn with_recorded<R>(
    summary: *mut CamelFolderSummary,
    with: impl FnOnce(&mut Recorded) -> R,
) -> Option<R> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let recorded = unsafe { JmapSummary::borrow(summary) }?.state.get()?;
    Some(with(&mut lock(recorded)))
}

/// Records that a filing put `uid` here, and that no listing showed it yet. The caller
/// saves the summary.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub(crate) unsafe fn note_unlisted(summary: *mut CamelFolderSummary, uid: &str) {
    // SAFETY: the contract above. A record exists only for a live summary.
    unsafe {
        if with_recorded(summary, |recorded| recorded.unlisted.insert(uid.to_owned())) == Some(true)
        {
            camel_folder_summary_touch(summary);
        }
    }
}

/// The uids that [`note_unlisted`] recorded.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub(crate) unsafe fn unlisted(summary: *mut CamelFolderSummary) -> BTreeSet<String> {
    // SAFETY: the contract above.
    unsafe { with_recorded(summary, |recorded| recorded.unlisted.clone()) }.unwrap_or_default()
}

/// Forgets the uids of `listed`, which a listing answered for.
///
/// # Safety
///
/// `summary` must be NULL or point at a live `CamelFolderSummary`.
pub(crate) unsafe fn forget_unlisted(summary: *mut CamelFolderSummary, listed: &BTreeSet<String>) {
    // SAFETY: the contract above. A record exists only for a live summary.
    unsafe {
        let forgot = with_recorded(summary, |recorded| {
            let before = recorded.unlisted.len();
            recorded.unlisted.retain(|uid| !listed.contains(uid));
            recorded.unlisted.len() != before
        });
        if forgot == Some(true) {
            camel_folder_summary_touch(summary);
        }
    }
}

/// `CamelFolderSummaryClass.summary_header_save`, up to EDS 3.52: writes the
/// state into the record that Camel stores, and returns the record.
///
/// The parent allocates the record (this function chains up), so each count
/// and flag in it comes from the class that owns it. Only `bdata` belongs to
/// this class. [`store_state`] writes it, and the EDS 3.58 version below uses
/// it too.
#[cfg(camel_summary_records)]
unsafe extern "C" fn summary_header_save(
    summary: *mut CamelFolderSummary,
    error: *mut *mut GError,
) -> *mut CamelSummaryFolderRecord {
    guard_summary("summary_header_save", summary, ptr::null_mut(), || {
        // SAFETY: chaining up to the parent's own save, on an instance of a
        // type derived from it, with the arguments Camel passed through
        // unchanged.
        let record = unsafe { parent_class() }
            .and_then(|class| class.summary_header_save)
            .map_or(ptr::null_mut(), |save| unsafe { save(summary, error) });
        if record.is_null() {
            return record;
        }

        // SAFETY: `summary` is of this type, by the guard; the parent just
        // allocated the record, so nothing else holds its `bdata`.
        unsafe { store_state(summary, record) };
        record
    })
}

/// The same vfunc from EDS 3.58. Here it fills a record that the *caller* owns,
/// and reports success.
///
/// This is the only vfunc in the provider where a newer EDS changed the
/// signature and not only a name, so it needs two functions, not an alias. In
/// 3.52, the implementation allocates a `CamelFIRecord` and returns it. In 3.58,
/// `camel_folder_summary_save` zeroes a `CamelStoreDBFolderRecord` on its own
/// stack, gives it to the vfunc to fill, writes it, and then clears it with
/// `camel_store_db_folder_record_clear`.
///
/// For this provider, only the plumbing changes. Be careful here, because a
/// port that looks correct can easily be wrong. The `bdata` of the record is
/// still a `g_malloc`ed string that the record owns, and `record_clear`
/// `g_free`s it. Thus [`store_state`] gives the same value as for the older
/// release. Do not allocate a record and return a pointer to it, as the older
/// signature does. On this release, that leaks the record and loses the state.
#[cfg(not(camel_summary_records))]
unsafe extern "C" fn summary_header_save(
    summary: *mut CamelFolderSummary,
    record: *mut CamelSummaryFolderRecord,
    error: *mut *mut GError,
) -> gboolean {
    guard_summary("summary_header_save", summary, GFALSE, || {
        // SAFETY: chaining up first, so that each count and flag Camel keeps
        // in the record comes from the class that owns it, with the arguments
        // Camel passed through unchanged.
        let chained = unsafe { parent_class() }
            .and_then(|class| class.summary_header_save)
            .map_or(GFALSE, |save| unsafe { save(summary, record, error) });
        if chained == GFALSE || record.is_null() {
            return chained;
        }

        // SAFETY: `summary` is of this type, by the guard; the record is live
        // for the call and the parent does not write `bdata`.
        unsafe { store_state(summary, record) };
        GTRUE
    })
}

/// Writes the state and the origin into the `bdata` of a record, for both vfuncs above.
///
/// It writes all of the field and does not append, because a header's `bdata`
/// is not shared through the class chain (see the module documentation). It
/// frees the old value of the field first: if a base class starts to use the
/// field, a leak at each save would occur otherwise.
///
/// A summary with no state stores only its origin. Its rows are still from that
/// server, and [`adopt_origin`] must not give them to a different one. A
/// mailbox that has never listed has neither, and stores nothing.
///
/// # Safety
///
/// `summary` must be a live summary of this type, and `record` a live record
/// whose `bdata` nothing else holds.
unsafe fn store_state(summary: *mut CamelFolderSummary, record: *mut CamelSummaryFolderRecord) {
    // SAFETY: the contract above, and `g_string_free` gives a `g_malloc`ed
    // string that the record takes ownership of. The record frees it on 3.52,
    // and `camel_store_db_folder_record_clear` frees it from 3.58.
    unsafe {
        let state = summary_state(summary);
        let origin = summary_origin(summary);
        let unlisted = unlisted(summary);
        if state.is_none() && origin.is_none() && unlisted.is_empty() {
            return;
        }
        let only_origin = state.is_none();
        let bdata = g_string_new(ptr::null());
        if let Some(state) = state {
            camel_util_bdata_put_number(bdata, HEADER_VERSION);
            camel_util_bdata_put_string(bdata, c_string(state.as_str()).as_ptr());
        } else {
            camel_util_bdata_put_number(bdata, HEADER_VERSION_ORIGIN_ONLY);
        }
        camel_util_bdata_put_string(bdata, c_string(&origin.unwrap_or_default()).as_ptr());
        if only_origin {
            camel_util_bdata_put_number(bdata, i64::from(was_listed(summary)));
        }
        // An earlier version ignores what comes after the fields that it knows.
        let mailbox = summary_mailbox(summary);
        if mailbox.is_some() || !unlisted.is_empty() {
            camel_util_bdata_put_string(bdata, c_string(&mailbox.unwrap_or_default()).as_ptr());
        }
        for uid in &unlisted {
            camel_util_bdata_put_string(bdata, c_string(uid).as_ptr());
        }
        g_free((*record).bdata.cast());
        (*record).bdata = g_string_free(bdata, GFALSE);
    }
}

/// `CamelFolderSummaryClass.summary_header_load`: reads the state from the
/// record that Camel stored.
///
/// A record without data from this class (written before this column existed,
/// or by a different provider for the same folder name) does not change the
/// state, and the function still reports success. A failure would reject all of
/// the header, with the counts and the next uid, because of one field that
/// nothing else needs.
unsafe extern "C" fn summary_header_load(
    summary: *mut CamelFolderSummary,
    record: *mut CamelSummaryFolderRecord,
) -> gboolean {
    guard_summary("summary_header_load", summary, GFALSE, || {
        // SAFETY: chaining up first, on an instance of a type derived from the
        // parent, with the record Camel passed through unchanged.
        let chained = unsafe { parent_class() }
            .and_then(|class| class.summary_header_load)
            .map_or(GFALSE, |load| unsafe { load(summary, record) });
        if chained == GFALSE || record.is_null() {
            return chained;
        }

        // SAFETY: the record is live for the call, and its `bdata` is NULL or a
        // NUL-terminated string.
        let Some(header) = (unsafe { read_header((*record).bdata) }) else {
            return GTRUE;
        };

        // SAFETY: `summary` is of this type, by the guard above.
        unsafe {
            if let Some(slot) = JmapSummary::borrow(summary).and_then(|s| s.state.get()) {
                let mut recorded = slot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                recorded.origin = header.origin;
                recorded.mailbox = header.mailbox;
                recorded.listed = header.listed;
                recorded.unlisted = header.unlisted;
            }
            if let Some(stored) = header.state {
                set_summary_state(summary, State::new(stored));
            }
        }
        GTRUE
    })
}

/// The `bdata` of a stored header.
pub(crate) struct Header {
    state: Option<String>,
    pub(crate) origin: Option<String>,
    pub(crate) mailbox: Option<String>,
    listed: bool,
    unlisted: BTreeSet<String>,
}

/// Reads the `bdata` that [`store_state`] wrote. `None` if it is from a
/// different provider or a later version.
///
/// # Safety
///
/// `bdata` must be NULL or a NUL-terminated string.
pub(crate) unsafe fn read_header(bdata: *const gchar) -> Option<Header> {
    if bdata.is_null() {
        return None;
    }
    let mut cursor = bdata.cast_mut();
    let cursor = ptr::addr_of_mut!(cursor);
    // SAFETY: the contract above. The reads move the cursor through the string
    // and take no ownership of it.
    unsafe {
        let version = camel_util_bdata_get_number(cursor, 0);
        let state = match version {
            HEADER_VERSION | HEADER_VERSION_STATE_ONLY => Some(take_string(cursor)?),
            HEADER_VERSION_ORIGIN_ONLY => None,
            _ => return None,
        };
        let mut header = Header {
            state,
            origin: None,
            mailbox: None,
            listed: false,
            unlisted: BTreeSet::new(),
        };
        if version != HEADER_VERSION_STATE_ONLY {
            header.origin = take_string(cursor).filter(|origin| !origin.is_empty());
            header.listed = version == HEADER_VERSION_ORIGIN_ONLY
                && camel_util_bdata_get_number(cursor, 0) == 1;
            header.mailbox = take_string(cursor).filter(|mailbox| !mailbox.is_empty());
            // Each string moves the cursor, so this ends at the end of the field.
            while let Some(uid) = take_string(cursor) {
                header.unlisted.insert(uid);
            }
        }
        Some(header)
    }
}

/// Reads one string at `cursor` and moves the cursor past it. `None` if the
/// record has no string there.
///
/// # Safety
///
/// `cursor` must point at a pointer into a live NUL-terminated `bdata` string.
unsafe fn take_string(cursor: *mut *mut gchar) -> Option<String> {
    // SAFETY: the contract above; `get_string` gives a `g_malloc`ed copy that
    // this function frees after it copies the text.
    unsafe {
        let text = camel_util_bdata_get_string(cursor, ptr::null());
        if text.is_null() {
            return None;
        }
        let value = CStr::from_ptr(text).to_string_lossy().into_owned();
        g_free(text.cast());
        Some(value)
    }
}

/// The class of the parent, for chaining up.
///
/// Use the *parent's* class, not the class of this type, for the reason that
/// [`crate::message_info`] gives. With the class of this type, a further
/// subclass would chain into these same functions and recurse until the stack
/// overflows.
///
/// # Safety
///
/// An instance of this type must exist. This makes sure that the class of its
/// parent is initialised and alive.
unsafe fn parent_class<'a>() -> Option<&'a CamelFolderSummaryClass> {
    // SAFETY: the contract above.
    unsafe { subclass::parent_class::<CamelFolderSummaryClass>(JmapSummary::parent_type()) }
}

/// Runs one vfunc body. It does not run the body on a summary that is not of
/// this type.
///
/// The type check lets the bodies above use the instance struct without a
/// check of their own. The panic guard is the rule for each `extern "C"`
/// function in this repository.
fn guard_summary<T>(
    what: &str,
    summary: *mut CamelFolderSummary,
    fallback: T,
    body: impl FnOnce() -> T,
) -> T {
    // SAFETY: `summary` is the argument Camel dispatched on, so it is NULL or a
    // live instance.
    if unsafe { JmapSummary::borrow(summary) }.is_none() {
        log_critical(&format!(
            "CamelJmapSummary::{what} called on a summary of another type"
        ));
        return fallback;
    }
    guard(what, fallback, body)
}

/// Registers the summary type, or returns it if it is already registered.
pub fn summary_type() -> GType {
    register_static::<JmapSummary>()
}

/// Gives `folder` the summary that keeps its rows, and loads the stored rows.
///
/// [`crate::folder::new_folder`] calls this once, because the summary is
/// constructed with its folder and a folder must always have one. Otherwise
/// there is a time when Camel can ask a folder with `HAS_SUMMARY_CAPABILITY`
/// for a count that it cannot get. `take_folder_summary` takes the reference
/// and does not add one. Thus the folder owns the summary, and only the
/// finalizer of the folder releases it.
///
/// The construction is the same as in `camel_folder_summary_new` (the folder is
/// a construct-only property), but this function does not call it, because
/// this folder needs the subclass above. A failed load is recorded, and the
/// next refresh loads again (`load_missed_rows`).
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder` that has no summary yet.
pub unsafe fn attach_summary(folder: *mut CamelFolder) {
    // SAFETY: a variadic construct call on a registered type; `folder` is a
    // live `CamelFolder` by this function's contract, which is the type the
    // property carries, and the list is NULL-terminated. The summary is given
    // directly to the folder with its ownership.
    unsafe {
        let summary = g_object_new(
            summary_type(),
            c"folder".as_ptr(),
            folder,
            ptr::null::<gchar>(),
        )
        .cast::<CamelFolderSummary>();
        load_rows(summary);
        camel_folder_take_folder_summary(folder, summary);
    }
}

/// Loads the stored rows of `summary`, and records whether that failed.
/// Returns whether the load worked.
///
/// # Safety
///
/// `summary` must point at a live summary of this type.
unsafe fn load_rows(summary: *mut CamelFolderSummary) -> bool {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the contract above, and an out-parameter that is writable and
    // NULL. The error is copied into the log and then freed.
    let loaded = unsafe {
        let loaded = camel_folder_summary_load(summary, &mut error) != GFALSE && error.is_null();
        if !loaded {
            tracing::warn!(
                error = %crate::cache::describe(error),
                "could not load the rows of a folder from the cache"
            );
        }
        g_clear_error(&mut error);
        loaded
    };
    // SAFETY: the contract above.
    if let Some(slot) = unsafe { JmapSummary::borrow(summary) }.and_then(|s| s.state.get()) {
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .not_loaded = !loaded;
    }
    loaded
}

/// The result of [`load_missed_rows`].
pub(crate) enum Loaded {
    /// The rows were loaded before.
    Before,
    /// This call loaded the rows, and these are new in memory.
    Now(Changes),
    /// The rows are still only on the disk.
    No,
}

/// Loads the rows again if their last load failed.
///
/// A summary with no rows and a stored state looks like an empty mailbox. A
/// delta from that state then removes no row that is only on the disk, and
/// the next start shows it for good.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub(crate) unsafe fn load_missed_rows(summary: *mut CamelFolderSummary) -> Loaded {
    // SAFETY: the contract above, and `borrow` checks the type.
    let missed = unsafe { JmapSummary::borrow(summary) }
        .and_then(|s| s.state.get())
        .is_some_and(|slot| {
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .not_loaded
        });
    if !missed {
        return Loaded::Before;
    }
    // SAFETY: the contract above. The summary lock is recursive.
    unsafe {
        camel_folder_summary_lock(summary);
        let before = row_uids(summary);
        let loaded = load_rows(summary);
        let after = row_uids(summary);
        camel_folder_summary_unlock(summary);
        if !loaded {
            return Loaded::No;
        }
        let mut changes = Changes::new();
        for uid in after.difference(&before) {
            changes.add(uid);
        }
        Loaded::Now(changes)
    }
}

/// The uids of the rows of `summary`.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub(crate) unsafe fn row_uids(summary: *mut CamelFolderSummary) -> BTreeSet<String> {
    // SAFETY: `summary_dup_uids` gives an array that this function owns, and
    // each string in it lives as long as the array.
    unsafe {
        let array = summary_dup_uids(summary);
        if array.is_null() {
            return BTreeSet::new();
        }
        let uids = (0..(*array).len)
            .map(|index| (*array).pdata.add(index as usize).read().cast::<gchar>())
            .filter(|uid| !uid.is_null())
            .map(|uid| CStr::from_ptr(uid).to_string_lossy().into_owned())
            .collect();
        summary_free_uids(array);
        uids
    }
}

/// Makes the summary agree with one listing of the mailbox, and reports the
/// changes.
///
/// All of the work occurs under the lock of the summary, so a reader never
/// sees the folder during a refresh. Half a mailbox is a worse result than the
/// previous one.
///
/// The returned [`Changes`] are the other half of the result. New rows update a
/// folder that is *opened* later. Only the diff updates a folder that is
/// already open. The function returns the diff and does not emit it, because a
/// `CamelFolder` emits and this function gets only a summary. This separation
/// also lets the tests examine each rule without a signal.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn apply_listing(
    summary: *mut CamelFolderSummary,
    messages: &[MessageSummary],
) -> Changes {
    // SAFETY: the summary is live by this function's contract.
    unsafe {
        let rows = messages
            .iter()
            .map(|message| listed_row(summary, message))
            .collect();
        apply_listed_rows(summary, rows)
    }
}

/// One message of a listing, with its new row made before the summary lock.
///
/// A listing of a large mailbox makes one of these per message as each
/// `Email/get` chunk arrives, and frees the [`MessageSummary`] at once. If all
/// summaries stayed until the rows existed, their free would leave holes in
/// the heap between the rows. The process cannot give that memory back.
pub struct ListedRow {
    uid: Id,
    flags: MessageFlags,
    tags: Vec<String>,
    /// The blob id for a message that has a row.
    blob_id: Option<Id>,
    /// The row for a message that the summary does not have. A message that
    /// has a row needs only the columns above.
    row: Option<Owned<CamelMessageInfo>>,
}

/// The [`ListedRow`] of `message`, for [`apply_listed_rows`].
///
/// The function does not add the row to the summary and does not take the
/// summary lock. Camel lets the setters of a row run before the row is in the
/// summary. It makes no row for a message that the summary has a row for: a
/// relist updates the flags, the labels and the blob id of that row.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn listed_row(summary: *mut CamelFolderSummary, message: &MessageSummary) -> ListedRow {
    let key = c_string(message.uid.as_str());
    // SAFETY: the summary is live by this function's contract, and the uid
    // outlives each call. Each call takes the summary lock itself. `Owned`
    // releases the reference of `summary_get`.
    let row = unsafe {
        let has_row = camel_folder_summary_check_uid(summary, key.as_ptr()) != GFALSE
            && Owned::from_raw(camel_folder_summary_get(summary, key.as_ptr())).is_some();
        match has_row {
            true => None,
            false => Owned::from_raw(new_message_info(summary, message)),
        }
    };
    ListedRow {
        uid: message.uid.clone(),
        flags: message.flags,
        tags: message.tags.clone(),
        blob_id: message.blob_id.clone().filter(|_| row.is_none()),
        row,
    }
}

/// [`apply_listing`] with rows made by [`listed_row`].
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`, the one that `rows`
/// were made for.
pub unsafe fn apply_listed_rows(summary: *mut CamelFolderSummary, rows: Vec<ListedRow>) -> Changes {
    // The stored row is keyed on the sanitized uid (`c_string`), so the
    // membership test below must compare against that same form: a raw id
    // the sanitizer rewrites would otherwise never match its own row, and
    // every listing would look like a removal and a fresh arrival of it.
    let listed: BTreeSet<String> = rows
        .iter()
        .map(|row| sanitized(row.uid.as_str()).into_owned())
        .collect();
    let mut changes = Changes::new();

    // SAFETY: the summary is live by this function's contract, and Camel's
    // summary lock is recursive: the calls below take it again themselves.
    unsafe {
        camel_folder_summary_lock(summary);
        remove_absent(summary, &listed, &mut changes);
        for row in rows {
            apply_listed_row(summary, row, &mut changes);
        }
        camel_folder_summary_unlock(summary);
    }

    changes
}

/// Makes the summary agree with one *delta* of the mailbox, and reports the
/// changes.
///
/// `present` holds the rows of this mailbox for the messages that the delta
/// names. `absent` holds the uids that the mailbox does not hold now. The rows
/// that neither list names do not change. That is the difference from
/// [`apply_listing`], and the reason for a second function.
///
/// The lock is the same, and the result is the same [`Changes`], with one more
/// list that a listing leaves empty. When the delta names a message that has no
/// row, the message arrived after the state of the delta request. Thus it goes
/// on the recent list of Camel and also on the added list.
/// [`crate::changes`] tells why only this path can do that.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn apply_delta(
    summary: *mut CamelFolderSummary,
    present: &[MessageSummary],
    absent: &[Id],
) -> Changes {
    let mut changes = Changes::new();

    // SAFETY: the summary is live by this function's contract, and Camel's
    // summary lock is recursive: the calls below take it again themselves.
    unsafe {
        camel_folder_summary_lock(summary);
        for uid in absent {
            remove_row(summary, uid.as_str(), &mut changes);
        }
        for message in present {
            if apply_message(summary, message, &mut changes) {
                changes.arrive(message.uid.as_str());
            }
        }
        camel_folder_summary_unlock(summary);
    }

    changes
}

/// Whether a row that the server calls absent waits for its own upload or filing.
///
/// Such a row stays. If the message was in this mailbox before, another client took
/// it out. The filing can change nothing on the server then, for example a copy that
/// is there already, and no later delta names the message. So `changes` keeps the
/// row, and each refresh lists in full until the filing settles.
///
/// # Safety
///
/// `summary` must be live and `info` a live row of it.
unsafe fn waits(
    summary: *mut CamelFolderSummary,
    info: *mut CamelMessageInfo,
    uid: &str,
    changes: &mut Changes,
) -> bool {
    // SAFETY: the contract above. The folder of a live summary is live or NULL.
    unsafe {
        if pending_append(info).is_some() {
            return true;
        }
        let Some(filing) = pending_filing(info) else {
            return false;
        };
        if !arrived_here(camel_folder_summary_get_folder(summary), &filing) {
            changes.keep(uid);
        }
        true
    }
}

/// Removes the row for one uid that a delta reports as absent, if the folder
/// has that row.
///
/// Most uids that a delta calls absent were never in this folder.
/// `Email/changes` reports on all mailboxes of the account, so a message that
/// the user moved to a different folder is also on the absent list of this
/// folder. To report those uids would tell Camel to remove lines that the
/// message list does not have. It would also make a delta about a different
/// folder look like a change here, and that controls whether the folder emits
/// `changed`.
///
/// A row that waits for its own filing or its own upload stays, the rule
/// [`remove_absent`] applies to a listing and for the same reason: the server
/// does not have that change yet, so it calls the message absent from this
/// mailbox on every delta until the change lands. The row is the only record
/// of the change, so a removal here loses the move, the copy or the message
/// of the user with no notice.
///
/// # Safety
///
/// `summary` must be live and locked.
unsafe fn remove_row(summary: *mut CamelFolderSummary, uid: &str, changes: &mut Changes) {
    let key = c_string(uid);
    // SAFETY: the uid outlives both calls, and neither takes ownership of it.
    unsafe {
        if camel_folder_summary_check_uid(summary, key.as_ptr()) == GFALSE {
            return;
        }
        // SAFETY: a live summary and a uid it holds a row for. `Owned`
        // releases the row's reference at the end of the block.
        let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, key.as_ptr())) else {
            // The row can hold a change that the server does not have.
            changes.keep(uid);
            return;
        };
        if waits(summary, info.as_ptr(), uid, changes) {
            return;
        }
        if answer_is_old(summary, &key) || !remove_uid(summary, key.as_ptr()) {
            changes.keep(uid);
            return;
        }
    }
    changes.remove(uid);
}

/// Removes the rows for the messages that the listing does not name.
///
/// # Safety
///
/// `summary` must be live and locked.
unsafe fn remove_absent(
    summary: *mut CamelFolderSummary,
    listed: &BTreeSet<String>,
    changes: &mut Changes,
) {
    // SAFETY: `summary_dup_uids` gives a snapshot that the caller owns, with
    // its own reference to each uid in it. Thus the removal of a row during
    // the loop does not free the string being read and does not disturb the
    // loop.
    unsafe {
        let existing = summary_dup_uids(summary);
        if existing.is_null() {
            return;
        }
        for index in 0..(*existing).len {
            let uid: *const gchar = (*existing).pdata.add(index as usize).read().cast();
            if uid.is_null() {
                continue;
            }
            // A stored uid that is not valid UTF-8 cannot be a uid that the
            // listing names, so its row is removed too.
            let text = std::ffi::CStr::from_ptr(uid).to_str();
            if text.is_ok_and(|uid| listed.contains(uid)) {
                continue;
            }
            // A listing never names `crate::append`'s own synthetic uid: the
            // server does not have that message yet. Removing the row here
            // would orphan the queued append, since nothing else refers to
            // the bytes still sitting in the pending-append cache.
            // `crate::append::replay_append` removes the row itself once the
            // upload lands and the real row takes its uid.
            //
            // A listing also does not name a message whose filing is still
            // queued (`crate::transfer`), because the server does not have
            // that change yet. The row is the only record of the filing, in
            // the source folder and in the destination folder alike, so a
            // listing must not remove it. `replay_filing` clears the filing
            // once it settles, and the next listing then removes the row if
            // the mailbox really does not hold the message.
            let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid)) else {
                // The row can hold a change that the server does not have.
                changes.keep(&CStr::from_ptr(uid).to_string_lossy());
                continue;
            };
            let name = CStr::from_ptr(uid).to_string_lossy();
            if waits(summary, info.as_ptr(), &name, changes) {
                continue;
            }
            let removed = !answer_is_old(summary, CStr::from_ptr(uid)) && remove_uid(summary, uid);
            // Report the removal under the name that Camel uses, when there is
            // one. A removal under a name that the message list does not have
            // leaves the line on the screen.
            match (removed, text) {
                (true, Ok(text)) => changes.remove(text),
                (true, Err(_)) => {}
                (false, _) => changes.keep(&CStr::from_ptr(uid).to_string_lossy()),
            }
        }
        summary_free_uids(existing);
    }
}

/// Removes the row of `uid` after a change that the server or the user made
/// final. Returns whether the row went.
///
/// When the delete on disk fails, the row stays, and the summary forgets its
/// state. No delta names a row that only this client has, so the next refresh
/// lists the mailbox in full and removes the row then.
///
/// # Safety
///
/// `summary` must be live.
pub(crate) unsafe fn remove_settled_row(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. The lock is recursive, so the caller can
    // hold it already. A row that is not in memory is gone already.
    unsafe {
        camel_folder_summary_lock(summary);
        let removed = camel_folder_summary_check_uid(summary, uid.as_ptr()) == GFALSE
            || remove_uid(summary, uid.as_ptr());
        camel_folder_summary_unlock(summary);
        if !removed {
            tracing::warn!(
                "could not remove a row from the cache, the next refresh lists the mailbox"
            );
            clear_summary_state(summary);
        }
        removed
    }
}

/// Removes the row of `uid`, in memory and on disk. Returns whether the row went.
///
/// Camel removes the row from memory first, and then from its database. When
/// the delete on disk fails, the function puts a copy of the row back in
/// memory. Else a later save stores a state that is newer than the row on disk,
/// and the next start loads a row that no delta names again. The copy is
/// necessary because the removal unlinks the row from the summary, and a row
/// with no summary changes no count. A row that does not load stays, because
/// nothing could go back after a failed delete.
///
/// The add marks the row as waiting for the server, so the function sets the
/// mark back to its value before the removal.
///
/// # Safety
///
/// `summary` must be live and locked, and `uid` a live string.
unsafe fn remove_uid(summary: *mut CamelFolderSummary, uid: *const gchar) -> bool {
    // SAFETY: the contract above. `Owned` keeps a reference to the row past
    // its removal, and `camel_folder_summary_add` takes its own reference.
    unsafe {
        let Some(row) = Owned::from_raw(camel_folder_summary_get(summary, uid)) else {
            return false;
        };
        let queued = camel_message_info_get_folder_flagged(row.as_ptr());
        if camel_folder_summary_remove_uid(summary, uid) != GFALSE {
            return true;
        }
        if camel_folder_summary_check_uid(summary, uid) == GFALSE
            && let Some(copy) = Owned::from_raw(camel_message_info_clone(row.as_ptr(), summary))
        {
            camel_folder_summary_add(summary, copy.as_ptr(), GTRUE);
            camel_message_info_set_folder_flagged(copy.as_ptr(), queued);
        }
        false
    }
}

/// [`apply_message`] for a [`ListedRow`]: it adds the row made before the
/// lock, or updates the row that is already there.
///
/// # Safety
///
/// `summary` must be live and locked.
unsafe fn apply_listed_row(
    summary: *mut CamelFolderSummary,
    listed: ListedRow,
    changes: &mut Changes,
) {
    let uid = c_string(listed.uid.as_str());

    // SAFETY: as in `apply_message`. The made row is a new row that no
    // summary holds yet.
    unsafe {
        if camel_folder_summary_check_uid(summary, uid.as_ptr()) != GFALSE
            && let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
        {
            renew_blob_id(info.as_ptr(), listed.blob_id.as_ref());
            if update_listed_columns(info.as_ptr(), &listed.flags, &listed.tags) {
                changes.change(listed.uid.as_str());
            }
            return;
        }
        if answer_is_old(summary, &uid) {
            changes.keep(listed.uid.as_str());
            return;
        }
        let Some(info) = listed.row else {
            return;
        };
        camel_folder_summary_add(summary, info.as_ptr(), GTRUE);
        clear_pending_write(info.as_ptr());
        changes.add(listed.uid.as_str());
    }
}

/// Adds the row for one message, or updates the row that is already there.
///
/// Returns `true` when the folder did not have the row. [`apply_delta`] uses
/// this to identify an arrival. [`apply_listing`] ignores it, because a listing
/// gives the full mailbox. The return value tells only that the row is new.
/// The function puts the change on `changes` in both cases, when the change is
/// worth a report to Camel.
///
/// # Safety
///
/// `summary` must be live and locked.
unsafe fn apply_message(
    summary: *mut CamelFolderSummary,
    message: &MessageSummary,
    changes: &mut Changes,
) -> bool {
    let uid = c_string(message.uid.as_str());

    // SAFETY: the uid outlives every call it is passed to; `summary_get`
    // returns a reference this function owns and releases when `info` drops
    // at the end of its scope, and `summary_add` takes a reference of its own
    // to the row built here; this function's own reference to that row is
    // released the same way.
    unsafe {
        if camel_folder_summary_check_uid(summary, uid.as_ptr()) != GFALSE
            && let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
        {
            renew_blob_id(info.as_ptr(), message.blob_id.as_ref());
            // Report the row only when it changed. A refresh is a poll, so
            // almost all rows that it gets are unchanged. If the folder reported
            // all of them, the message list would redraw at each poll.
            if update_message_info(info.as_ptr(), message) {
                changes.change(message.uid.as_str());
            }
            return false;
        }
        // Execution continues here for a uid that the summary does not know
        // (the usual case of a new message). It also continues here for a uid
        // that the summary knows but has no row for, because the database of
        // the summary is missing. For that second case, the recovery is to
        // build the row again from the listing, which the code below does.
        if answer_is_old(summary, &uid) {
            changes.keep(message.uid.as_str());
            return false;
        }

        let Some(info) = Owned::from_raw(new_message_info(summary, message)) else {
            return false;
        };
        // `force_keep_uid` is TRUE because the uid is the JMAP `Email` id. It is
        // unique in the mailbox and immutable, and each later request uses it.
        // A row with a uid from the counter of the summary cannot be fetched.
        // The flag states this but does not enforce it: Camel changes only a
        // uid that is empty or already loaded, and the check above stops the
        // second case. The value stays correct if that case ever occurs.
        camel_folder_summary_add(summary, info.as_ptr(), GTRUE);
        // Clear the pending-write mark that `add` sets. Camel marks an added
        // row as data to send to the server. That is correct for a message that
        // the user composed and appended. Here it is incorrect, because the row
        // exists *because* the server described it. If the mark stays,
        // [`crate::synchronize`] writes each message of each mailbox back to
        // the server that just listed it.
        clear_pending_write(info.as_ptr());
        changes.add(message.uid.as_str());
        true
    }
}
