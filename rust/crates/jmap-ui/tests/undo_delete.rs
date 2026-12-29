// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the info bar after a collection delete: when it shows, its text and its
// time, and what Undo changes on a real `ESource`. No test makes a widget (see
// `evo-sys/tests/gtk.rs` for the reason).

use std::ffi::CString;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eds_sys::{
    E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_RESOURCE,
    e_source_get_enabled, e_source_get_extension, e_source_resource_set_identity,
    e_source_set_display_name, e_source_set_enabled,
};
use glib_sys::{GFALSE, GTRUE};
use jmap_backend_core::source::OwnedSource;
use jmap_collection_sync::ChildKind;
use jmap_collection_sync::pending::Due;
use jmap_ui::undo_delete::notice::{Deleted, take_back_undo, undo, view_kind};

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

const NOW: u64 = 1_800_000_000;

fn deleted(kind: ChildKind, identity: &str) -> Deleted {
    Deleted {
        kind,
        identity: identity.to_owned(),
        display_name: "Team".to_owned(),
        enabled: false,
        due: Due::from_stamp(NOW as i64 + 30),
        refused: None,
        ended: None,
    }
}

#[test]
fn a_pending_delete_of_an_own_calendar_shows_the_time_left() {
    let notice = deleted(ChildKind::Calendar, "cal1")
        .notice(at(NOW))
        .expect("a pending delete shows an info bar");
    assert_eq!(notice.kind, ChildKind::Calendar);
    assert_eq!(notice.seconds, 30);
    assert_eq!(notice.primary, "Calendar \"Team\" is deleted.");
    assert_eq!(
        notice.secondary,
        "The calendar is deleted on the server. To keep it, click Undo before this message closes."
    );
}

#[test]
fn a_shared_calendar_is_deleted_for_all_users_who_share_it() {
    let notice = deleted(ChildKind::Calendar, "owner-account/cal1")
        .notice(at(NOW))
        .expect("a pending delete shows an info bar");
    assert_eq!(
        notice.secondary,
        "The calendar is deleted for all users who share it. To keep it, click Undo before this message closes."
    );
}

#[test]
fn an_address_book_has_its_own_text() {
    let own = deleted(ChildKind::AddressBook, "ab1")
        .notice(at(NOW))
        .expect("a pending delete shows an info bar");
    assert_eq!(own.primary, "Address book \"Team\" is deleted.");
    assert_eq!(
        own.secondary,
        "The address book is deleted on the server. To keep it, click Undo before this message closes."
    );
    let shared = deleted(ChildKind::AddressBook, "owner-account/ab1")
        .notice(at(NOW))
        .expect("a pending delete shows an info bar");
    assert_eq!(
        shared.secondary,
        "The address book is deleted for all users who share it. To keep it, click Undo before this message closes."
    );
}

#[test]
fn a_part_second_rounds_up_so_the_bar_never_closes_before_the_due_time() {
    let notice = deleted(ChildKind::Calendar, "cal1")
        .notice(at(NOW) + Duration::from_millis(100))
        .expect("a pending delete shows an info bar");
    assert_eq!(notice.seconds, 30);
}

#[test]
fn no_info_bar_shows_for_an_undone_a_due_or_a_plain_source() {
    let mut undone = deleted(ChildKind::Calendar, "cal1");
    undone.enabled = true;
    assert_eq!(undone.notice(at(NOW)), None, "an enabled source is undone");

    let due = deleted(ChildKind::Calendar, "cal1");
    assert_eq!(
        due.notice(at(NOW + 30)),
        None,
        "at the due time the destroy goes out"
    );

    let mut plain = deleted(ChildKind::Calendar, "cal1");
    plain.due = None;
    assert_eq!(
        plain.notice(at(NOW)),
        None,
        "a disabled source with no due time"
    );
}

#[test]
fn only_the_calendar_and_the_contacts_views_show_an_info_bar() {
    assert_eq!(view_kind("calendar"), Some(ChildKind::Calendar));
    assert_eq!(view_kind("addressbook"), Some(ChildKind::AddressBook));
    for other in ["mail", "tasks", "memos", ""] {
        assert_eq!(view_kind(other), None, "{other:?}");
    }
}

struct TestSource(OwnedSource);

impl TestSource {
    fn new(extension: Option<&std::ffi::CStr>) -> Self {
        let source = OwnedSource::new("jmap-child");
        if let Some(extension) = extension {
            // SAFETY: a live source and a registered extension name.
            unsafe { e_source_get_extension(source.as_ptr(), extension.as_ptr()) };
        }
        Self(source)
    }

    fn pending(self, identity: &str, name: &str, due: Due) -> Self {
        let identity = CString::new(identity).expect("no NUL");
        let name = CString::new(name).expect("no NUL");
        // SAFETY: a live source, NUL-terminated strings, and the resource
        // extension that `e_source_get_extension` returns.
        unsafe {
            let resource =
                e_source_get_extension(self.0.as_ptr(), E_SOURCE_EXTENSION_RESOURCE.as_ptr());
            e_source_resource_set_identity(resource.cast(), identity.as_ptr());
            e_source_set_display_name(self.0.as_ptr(), name.as_ptr());
            jmap_config::pending_delete::write(self.0.as_ptr(), Some(due));
            e_source_set_enabled(self.0.as_ptr(), GFALSE);
        }
        self
    }

    fn read(&self) -> Option<Deleted> {
        // SAFETY: a live source.
        unsafe { Deleted::read(self.0.as_ptr()) }
    }
}

#[test]
fn a_source_is_read_with_its_kind_identity_name_and_due_time() {
    let due = Due::from_stamp(NOW as i64 + 30).expect("a positive stamp");
    let source =
        TestSource::new(Some(E_SOURCE_EXTENSION_CALENDAR)).pending("acct/cal1", "Team", due);
    assert_eq!(
        source.read(),
        Some(Deleted {
            kind: ChildKind::Calendar,
            identity: "acct/cal1".to_owned(),
            display_name: "Team".to_owned(),
            enabled: false,
            due: Some(due),
            refused: None,
            ended: None,
        })
    );

    let book = TestSource::new(Some(E_SOURCE_EXTENSION_ADDRESS_BOOK)).pending("ab1", "Team", due);
    assert_eq!(
        book.read().map(|deleted| deleted.kind),
        Some(ChildKind::AddressBook)
    );
}

#[test]
fn a_source_that_is_not_a_collection_is_not_read() {
    assert_eq!(TestSource::new(None).read(), None);
}

#[test]
fn undo_enables_the_source_and_clears_the_due_time() {
    let due = Due::from_stamp(NOW as i64 + 30).expect("a positive stamp");
    let source = TestSource::new(Some(E_SOURCE_EXTENSION_CALENDAR)).pending("cal1", "Team", due);
    // SAFETY: a live source.
    unsafe { undo(source.0.as_ptr()) };
    // SAFETY: a live source.
    assert_eq!(unsafe { e_source_get_enabled(source.0.as_ptr()) }, GTRUE);
    let read = source.read().expect("still a calendar");
    assert_eq!(read.due, None);
    assert_eq!(read.notice(at(NOW)), None);
}

/// The registry refused the write of an undo, so the delete still waits there.
/// Before, the local copy said that the delete was undone, and no info bar
/// could show again.
#[test]
fn an_undo_that_was_not_written_can_be_taken_back() {
    let due = Due::from_stamp(NOW as i64 + 30).expect("a positive stamp");
    let source = TestSource::new(Some(E_SOURCE_EXTENSION_CALENDAR)).pending("cal1", "Team", due);
    let before = source.read();
    // SAFETY: a live source.
    let cleared = unsafe { undo(source.0.as_ptr()) };
    assert_eq!(cleared, Some(due));
    // SAFETY: a live source.
    unsafe { take_back_undo(source.0.as_ptr(), due) };
    assert_eq!(source.read(), before);
    let notice = source.read().and_then(|deleted| deleted.notice(at(NOW)));
    assert_eq!(notice.map(|notice| notice.seconds), Some(30));
}

/// The user saw "is deleted", and the collection is back.
#[test]
fn a_refused_delete_gives_a_warning_with_the_reason_until_it_is_shown() {
    for (extension, primary, secondary) in [
        (
            E_SOURCE_EXTENSION_CALENDAR,
            "Calendar \"Team\" could not be deleted.",
            "The calendar shows again. The reason: forbidden",
        ),
        (
            E_SOURCE_EXTENSION_ADDRESS_BOOK,
            "Address book \"Team\" could not be deleted.",
            "The address book shows again. The reason: forbidden",
        ),
    ] {
        let due = Due::from_stamp(NOW as i64 + 30).expect("a positive stamp");
        let source = TestSource::new(Some(extension)).pending("id1", "Team", due);
        let refusal = || source.read().expect("still a collection").refusal();
        assert_eq!(refusal(), None, "nothing is refused yet");

        // SAFETY: a live source.
        unsafe {
            undo(source.0.as_ptr());
            jmap_config::delete_refused::write(source.0.as_ptr(), Some("forbidden"));
        }
        assert_eq!(refusal(), Some((primary.to_owned(), secondary.to_owned())));

        // The view writes the source with the refusal. It must not write a
        // delete that is pending again only in this process.
        // SAFETY: as above.
        unsafe { take_back_undo(source.0.as_ptr(), due) };
        assert_eq!(refusal(), None, "a new delete is pending");
        // SAFETY: as above.
        unsafe { undo(source.0.as_ptr()) };

        // SAFETY: as above.
        unsafe { jmap_config::delete_refused::write(source.0.as_ptr(), None) };
        assert_eq!(refusal(), None, "the user saw it");
    }
}

/// The user must see why a calendar that nobody shares any more is still here.
#[test]
fn a_share_that_ended_with_unsent_changes_tells_why_it_is_still_here() {
    let texts = [
        (
            E_SOURCE_EXTENSION_CALENDAR,
            "Calendar \"Team\" is no longer shared with you.",
            "The calendar is still here because it has changes that are not on the server. To remove it from this computer, delete the calendar. Nothing is deleted on the server.",
        ),
        (
            E_SOURCE_EXTENSION_ADDRESS_BOOK,
            "Address book \"Team\" is no longer shared with you.",
            "The address book is still here because it has changes that are not on the server. To remove it from this computer, delete the address book. Nothing is deleted on the server.",
        ),
    ];
    for (extension, primary, secondary) in texts {
        let source = TestSource::new(Some(extension));
        let ended = || source.read().expect("a collection").ended_share();
        // SAFETY: a live source and a NUL-terminated string.
        unsafe { e_source_set_display_name(source.0.as_ptr(), c"Team".as_ptr()) };
        assert_eq!(ended(), None, "a usual share");

        // SAFETY: a live source.
        unsafe { jmap_config::ended_share::write(source.0.as_ptr(), Some(NOW as i64)) };
        assert_eq!(ended(), Some((primary.to_owned(), secondary.to_owned())));

        // SAFETY: as above.
        unsafe {
            jmap_config::pending_delete::write(source.0.as_ptr(), Due::from_stamp(NOW as i64))
        };
        assert_eq!(ended(), None, "the user deleted it");
    }
}
