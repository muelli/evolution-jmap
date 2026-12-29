// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the info bar after a collection delete shows, and for how long.
//!
//! [`jmap_collection_sync::pending`] has the rules of the undo window. This
//! module only reads them: an info bar shows while [`decide`] tells to wait.

use std::time::SystemTime;

use eds_sys::{
    E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_RESOURCE,
    ESource, ESourceResource, e_source_dup_display_name, e_source_get_enabled,
    e_source_has_extension, e_source_resource_get_identity, e_source_set_enabled,
};
use glib_sys::{GFALSE, GTRUE};
use jmap_backend_core::i18n::{translate, translate_with};
use jmap_backend_core::marshal::{extension_if_present, read_string, take_string};
use jmap_collection_sync::pending::{Due, Pending, decide};
use jmap_collection_sync::{ChildKind, split_shared_identity};

/// The state of a child source that decides the info bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub kind: ChildKind,
    /// `[Resource] Identity`: a collection id, or `<accountId>/<collectionId>`
    /// for a collection that another user shares.
    pub identity: String,
    pub display_name: String,
    pub enabled: bool,
    pub due: Option<Due>,
    /// The reason why the last delete failed, if the user did not see it yet.
    pub refused: Option<String>,
    /// The time from which the registry keeps a share that ended.
    pub ended: Option<i64>,
}

/// The text and the timer of one info bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: ChildKind,
    pub primary: String,
    pub secondary: String,
    /// The time until the destroy, in whole seconds, rounded up.
    pub seconds: u32,
}

impl Deleted {
    /// Reads `source`. Returns `None` for a source that is not an address book
    /// or a calendar.
    ///
    /// # Safety
    ///
    /// `source` must be a valid `ESource`.
    pub unsafe fn read(source: *mut ESource) -> Option<Self> {
        // SAFETY: a valid source by the contract of this function. Each string
        // that a getter returns stays valid while the source is unchanged.
        unsafe {
            let kind = if e_source_has_extension(source, E_SOURCE_EXTENSION_ADDRESS_BOOK.as_ptr())
                != GFALSE
            {
                ChildKind::AddressBook
            } else if e_source_has_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr()) != GFALSE
            {
                ChildKind::Calendar
            } else {
                return None;
            };
            let identity =
                extension_if_present::<ESourceResource>(source, E_SOURCE_EXTENSION_RESOURCE)
                    .and_then(|resource| read_string(e_source_resource_get_identity(resource)))
                    .unwrap_or_default();
            Some(Self {
                kind,
                identity,
                display_name: take_string(e_source_dup_display_name(source)).unwrap_or_default(),
                enabled: e_source_get_enabled(source) != GFALSE,
                due: jmap_config::pending_delete::read(source),
                refused: jmap_config::delete_refused::read(source),
                ended: jmap_config::ended_share::read(source),
            })
        }
    }

    /// The two texts of the warning about a delete that failed, or `None` if no
    /// such delete waits for the user.
    pub fn refusal(&self) -> Option<(String, String)> {
        let reason = self.refused.as_deref().filter(|_| self.due.is_none())?;
        let name = self.display_name.as_str();
        Some(match self.kind {
            ChildKind::Calendar => (
                // TRANSLATORS: %1$s is the name of the calendar.
                translate_with(c"Calendar \"%1$s\" could not be deleted.", &[name]),
                // TRANSLATORS: %1$s is the reason, for example from the server.
                translate_with(c"The calendar shows again. The reason: %1$s", &[reason]),
            ),
            ChildKind::AddressBook => (
                // TRANSLATORS: %1$s is the name of the address book.
                translate_with(c"Address book \"%1$s\" could not be deleted.", &[name]),
                // TRANSLATORS: %1$s is the reason, for example from the server.
                translate_with(c"The address book shows again. The reason: %1$s", &[reason]),
            ),
        })
    }

    /// Whether another user shares this collection.
    pub fn is_shared(&self) -> bool {
        split_shared_identity(&self.identity).is_some()
    }

    /// The two texts about a share that ended and stays because of unsent changes, or
    /// `None` for each other collection.
    pub fn ended_share(&self) -> Option<(String, String)> {
        self.ended.filter(|_| self.due.is_none())?;
        let name = self.display_name.as_str();
        Some(match self.kind {
            ChildKind::Calendar => (
                // TRANSLATORS: %1$s is the name of the calendar.
                translate_with(c"Calendar \"%1$s\" is no longer shared with you.", &[name]),
                translate(
                    c"The calendar is still here because it has changes that are not on the server. To remove it from this computer, delete the calendar. Nothing is deleted on the server.",
                ),
            ),
            ChildKind::AddressBook => (
                // TRANSLATORS: %1$s is the name of the address book.
                translate_with(c"Address book \"%1$s\" is no longer shared with you.", &[name]),
                translate(
                    c"The address book is still here because it has changes that are not on the server. To remove it from this computer, delete the address book. Nothing is deleted on the server.",
                ),
            ),
        })
    }

    /// The info bar for this state at `now`, or `None` if no info bar shows.
    pub fn notice(&self, now: SystemTime) -> Option<Notice> {
        let Pending::Wait(left) = decide(self.enabled, self.due, now) else {
            return None;
        };
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        let name = self.display_name.as_str();
        let (primary, secondary) = match (self.kind, self.is_shared()) {
            (ChildKind::Calendar, true) => (
                // TRANSLATORS: %1$s is the name of the calendar.
                translate_with(c"Calendar \"%1$s\" is deleted.", &[name]),
                translate(
                    c"The calendar is deleted for all users who share it. To keep it, click Undo before this message closes.",
                ),
            ),
            (ChildKind::Calendar, false) => (
                // TRANSLATORS: %1$s is the name of the calendar.
                translate_with(c"Calendar \"%1$s\" is deleted.", &[name]),
                translate(
                    c"The calendar is deleted on the server. To keep it, click Undo before this message closes.",
                ),
            ),
            (ChildKind::AddressBook, true) => (
                // TRANSLATORS: %1$s is the name of the address book.
                translate_with(c"Address book \"%1$s\" is deleted.", &[name]),
                translate(
                    c"The address book is deleted for all users who share it. To keep it, click Undo before this message closes.",
                ),
            ),
            (ChildKind::AddressBook, false) => (
                // TRANSLATORS: %1$s is the name of the address book.
                translate_with(c"Address book \"%1$s\" is deleted.", &[name]),
                translate(
                    c"The address book is deleted on the server. To keep it, click Undo before this message closes.",
                ),
            ),
        };
        Some(Notice {
            kind: self.kind,
            primary,
            secondary,
            seconds: u32::try_from(seconds).unwrap_or(u32::MAX),
        })
    }
}

/// Undoes the delete on the local copy of `source`: enables it, then clears the
/// due time. The caller writes the source to the registry.
///
/// The order is the order of the registry. An enabled source with a due time is
/// an undo there, so a stop between the two changes keeps the collection.
///
/// Returns the due time that it cleared, for [`take_back_undo`].
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn undo(source: *mut ESource) -> Option<Due> {
    // SAFETY: a valid source by the contract of this function.
    unsafe {
        let due = jmap_config::pending_delete::read(source);
        e_source_set_enabled(source, GTRUE);
        jmap_config::pending_delete::write(source, None);
        due
    }
}

/// Puts the pending delete back on the local copy of `source`, after the
/// registry refused the write of [`undo`]. The delete still waits there.
///
/// # Safety
///
/// `source` must be a valid `ESource`.
pub unsafe fn take_back_undo(source: *mut ESource, due: Due) {
    // SAFETY: a valid source by the contract of this function.
    unsafe {
        jmap_config::pending_delete::write(source, Some(due));
        e_source_set_enabled(source, GFALSE);
    }
}

/// The kind of collection that the shell view `name` shows, or `None` for a
/// view that shows no info bar.
pub fn view_kind(name: &str) -> Option<ChildKind> {
    match name {
        "calendar" => Some(ChildKind::Calendar),
        "addressbook" => Some(ChildKind::AddressBook),
        _ => None,
    }
}
