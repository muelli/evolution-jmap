// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mark as Junk and Not Junk move the message.
//!
//! Evolution only sets flags on the row; the next synchronisation of the
//! folder sends them. These tests do the same against the mock server, and
//! look at the mailboxes, the keywords and the rows after it.

mod common;

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use common::append::append_source;
use common::array::StringArray;
use common::race::{DelayedDeliveryTransport, Gate};
use common::{Account, calls_of, sync_against};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_JUNK, CAMEL_MESSAGE_JUNK_LEARN, CAMEL_MESSAGE_NOTJUNK,
    CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelOfflineStore, CamelService, camel_folder_expunge_sync, camel_folder_get_folder_summary,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_message_info_get_flags,
    camel_message_info_set_flags, camel_offline_store_set_online_sync, camel_service_ref_settings,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GPtrArray, GTRUE, g_error_free, gboolean};
use gobject_sys::{g_object_set, g_object_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::message_info::{junk_origin, pending_filing};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{MailboxRights, role};
use jmap_test_support::{Fault, FaultHandle, FaultTransport};

/// A folder that this test holds a reference to.
struct Folder(*mut CamelFolder);

impl Drop for Folder {
    fn drop(&mut self) {
        // SAFETY: the reference that `open` took.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

impl Folder {
    fn open(account: &Account, path: &str) -> Self {
        let path = CString::new(path).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live store, a NUL-terminated path, and a writable NULL
        // error out-parameter.
        let folder = unsafe {
            camel_store_get_folder_sync(
                account.store,
                path.as_ptr(),
                CAMEL_STORE_FOLDER_NONE,
                ptr::null_mut(),
                &mut error,
            )
        };
        if folder.is_null() {
            // SAFETY: a call that gave no folder set the error.
            let reason = unsafe { CStr::from_ptr((*error).message) };
            panic!("{path:?} would not open: {reason:?}");
        }
        Self(folder)
    }

    fn with_row<T>(
        &self,
        uid: &Id,
        read: impl FnOnce(*mut eds_sys::CamelMessageInfo) -> T,
    ) -> Option<T> {
        let uid = CString::new(uid.as_str()).unwrap();
        // SAFETY: a live folder with its summary, and one reference to the
        // row, which this function releases.
        unsafe {
            let info =
                camel_folder_summary_get(camel_folder_get_folder_summary(self.0), uid.as_ptr());
            if info.is_null() {
                return None;
            }
            let value = read(info);
            g_object_unref(info.cast());
            Some(value)
        }
    }

    fn flags(&self, uid: &Id) -> Option<u32> {
        // SAFETY: a live row.
        self.with_row(uid, |row| unsafe { camel_message_info_get_flags(row) })
    }

    /// Whether the message list of the folder shows the message.
    fn shows(&self, uid: &Id) -> bool {
        self.flags(uid)
            .is_some_and(|flags| flags & CAMEL_MESSAGE_DELETED == 0)
    }

    fn origin(&self, uid: &Id) -> Option<Id> {
        // SAFETY: a live row.
        self.with_row(uid, |row| unsafe { junk_origin(row) })
            .flatten()
    }

    fn waits(&self, uid: &Id) -> bool {
        // SAFETY: a live row.
        self.with_row(uid, |row| unsafe { pending_filing(row) }.is_some())
            .unwrap_or_default()
    }

    fn set_flags(&self, uid: &Id, mask: u32, set: u32) {
        // SAFETY: a live row.
        self.with_row(uid, |row| unsafe {
            camel_message_info_set_flags(row, mask, set)
        })
        .expect("a row for the message");
    }

    /// The flags that "Mark as Junk" of Evolution sets.
    fn mark_junk(&self, uid: &Id) {
        let set = CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_JUNK_LEARN;
        self.set_flags(uid, set | CAMEL_MESSAGE_NOTJUNK, set);
    }

    /// The flags that "Mark as Not Junk" of Evolution sets.
    fn mark_not_junk(&self, uid: &Id) {
        let set = CAMEL_MESSAGE_NOTJUNK | CAMEL_MESSAGE_JUNK_LEARN;
        self.set_flags(uid, set | CAMEL_MESSAGE_JUNK, set);
    }

    fn synchronize(&self) -> Result<(), String> {
        // SAFETY: a live folder and a writable NULL error out-parameter.
        answer(|error| unsafe {
            camel_folder_synchronize_sync(self.0, GFALSE, ptr::null_mut(), error)
        })
    }

    /// Deletes the message here and expunges the folder.
    fn expunge(&self, uid: &Id) {
        self.set_flags(uid, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
        // SAFETY: a live folder and a writable NULL error out-parameter.
        answer(|error| unsafe { camel_folder_expunge_sync(self.0, ptr::null_mut(), error) })
            .expect("an expunge");
    }

    fn refresh(&self) {
        // SAFETY: as above.
        answer(|error| unsafe { camel_folder_refresh_info_sync(self.0, ptr::null_mut(), error) })
            .expect("a refresh");
    }

    fn uids(&self) -> Vec<String> {
        // SAFETY: a live folder. The array is freed with its own function.
        unsafe {
            let array = folder_dup_uids(self.0);
            let uids = (0..(*array).len)
                .map(|index| {
                    let uid = *(*array).pdata.add(index as usize);
                    CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
                })
                .collect();
            folder_free_uids(self.0, array);
            uids
        }
    }

    /// Whether the message list of the folder shows messages with the junk flag.
    fn is_junk(&self) -> bool {
        // SAFETY: a live folder.
        let flags = unsafe { eds_sys::camel_folder_get_flags(self.0) };
        flags & eds_sys::CAMEL_FOLDER_IS_JUNK != 0
    }

    /// Leaves the saved summary with rows and no state, as a crash can do.
    fn forget_state(&self) {
        // SAFETY: a live folder with its summary, and a NULL error location,
        // which Camel permits.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.0);
            jmap_mail::summary::clear_summary_state(summary);
            eds_sys::camel_folder_summary_touch(summary);
            let saved = eds_sys::camel_folder_summary_save(summary, ptr::null_mut());
            assert_ne!(saved, GFALSE);
        }
    }

    /// Drags the message into another folder.
    fn drag(&self, uid: &Id, to: &Folder) {
        self.try_drag(uid, to).expect("the drag");
    }

    /// Drags a selection of messages into another folder.
    fn drag_all(&self, uids: &[&Id], to: &Folder) {
        self.transfer(uids, to, GTRUE).expect("the drag");
    }

    fn try_drag(&self, uid: &Id, to: &Folder) -> Result<(), String> {
        self.transfer(&[uid], to, GTRUE)
    }

    fn copy(&self, uid: &Id, to: &Folder) {
        self.transfer(&[uid], to, GFALSE).expect("the copy");
    }

    fn transfer(&self, uids: &[&Id], to: &Folder, moves: gboolean) -> Result<(), String> {
        let uids = StringArray::of(uids);
        let mut moved: *mut GPtrArray = ptr::null_mut();
        // SAFETY: two live folders of one store, an array that outlives the
        // call, and writable NULL out-parameters.
        let result = answer(|error| unsafe {
            camel_folder_transfer_messages_to_sync(
                self.0,
                uids.as_ptr(),
                to.0,
                moves,
                &mut moved,
                ptr::null_mut(),
                error,
            )
        });
        // SAFETY: the array that the call returned, with strings from Camel.
        unsafe {
            if !moved.is_null() {
                #[cfg(camel_folder_get_uids)]
                for index in 0..(*moved).len {
                    glib_sys::g_free(*(*moved).pdata.add(index as usize));
                }
                glib_sys::g_ptr_array_free(moved, GTRUE);
            }
        }
        result
    }
}

/// The result of a Camel call, with the text of its error.
fn answer(call: impl FnOnce(*mut *mut GError) -> gboolean) -> Result<(), String> {
    let mut error: *mut GError = ptr::null_mut();
    if call(&mut error) != GFALSE {
        assert!(error.is_null(), "a call that worked set an error");
        return Ok(());
    }
    assert!(!error.is_null(), "a call failed without an error");
    // SAFETY: a live error that this function owns.
    unsafe {
        let text = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_error_free(error);
        Err(text)
    }
}

/// An account with an Inbox, a Junk folder in the language of the user, and
/// two more folders. The inbox is open and listed.
struct Fixture {
    // The first field drops first, and a folder must not outlive its store.
    inbox: Folder,
    server: MockServer,
    account: Account,
    inbox_id: Id,
    junk_id: Id,
    projects_id: Id,
    archive_id: Id,
}

const JUNK: &str = "Werbung";

impl Fixture {
    fn start() -> Self {
        Self::on(Account::open(), Some(role::JUNK))
    }

    fn on(account: Account, junk_role: Option<&str>) -> Self {
        // A push refreshes the folders on its own thread, at any time.
        let server = MockServer::builder().without_event_source().start();
        let (inbox_id, junk_id, projects_id, archive_id) =
            server.with_account_mut(server.account_id(), |account| {
                (
                    account.seed_mailbox("Inbox", Some(role::INBOX)),
                    account.seed_mailbox(JUNK, junk_role),
                    account.seed_mailbox("Projects", None),
                    account.seed_mailbox("Archive", None),
                )
            });
        account.connect(sync_against(&server));
        let inbox = Folder::open(&account, "Inbox");
        Self {
            server,
            account,
            inbox,
            inbox_id,
            junk_id,
            projects_id,
            archive_id,
        }
    }

    fn deliver_with(&self, mailbox: &Id, change: impl FnOnce(EmailSeed) -> EmailSeed) -> Id {
        let seed = EmailSeed::new(
            mailbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        );
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.deliver_email(change(seed))
            })
    }

    /// A new message that the server has in the inbox and in Junk.
    fn message_in_inbox_and_junk(&self) -> Id {
        let uid = self.deliver_with(&self.inbox_id, |seed| seed);
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(&uid).unwrap().clone();
                    let mailboxes = email.mailbox_ids.get_or_insert_default();
                    mailboxes.insert(self.junk_id.clone(), true);
                    emails.update(&uid, email);
                });
            });
        self.inbox.refresh();
        uid
    }

    /// Another client marks the message as read and as important.
    fn star_and_read_elsewhere(&self, uid: &Id) {
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(uid).unwrap().clone();
                    let keywords = email.keywords.get_or_insert_default();
                    keywords.insert("$seen".into(), true);
                    keywords.insert("$flagged".into(), true);
                    emails.update(uid, email);
                });
            });
    }

    /// A new message in the inbox, with a row.
    fn message(&self) -> Id {
        let uid = self.deliver_with(&self.inbox_id, |seed| seed);
        self.inbox.refresh();
        uid
    }

    fn open(&self, path: &str) -> Folder {
        Folder::open(&self.account, path)
    }

    /// The id of the one message on the server.
    #[track_caller]
    fn only_message(&self) -> Id {
        self.server
            .with_account(self.server.account_id(), |account| {
                let ids: Vec<_> = account.emails.iter().map(|(id, _)| id.clone()).collect();
                assert_eq!(ids.len(), 1, "messages on the server: {ids:?}");
                ids[0].clone()
            })
    }

    fn mailboxes(&self, uid: &Id) -> BTreeSet<Id> {
        self.server
            .with_account(self.server.account_id(), |account| {
                let email = account.emails.get(uid).expect("the message");
                email
                    .mailbox_ids
                    .clone()
                    .unwrap_or_default()
                    .into_keys()
                    .collect()
            })
    }

    /// Whether the message is in `mailbox` and in no other mailbox.
    #[track_caller]
    fn assert_only_in(&self, uid: &Id, mailbox: &Id) {
        assert_eq!(self.mailboxes(uid), BTreeSet::from([mailbox.clone()]));
    }

    fn has_keyword(&self, uid: &Id, keyword: &str) -> bool {
        self.server
            .with_account(self.server.account_id(), |account| {
                let email = account.emails.get(uid).expect("the message");
                email
                    .keywords
                    .as_ref()
                    .is_some_and(|keywords| keywords.contains_key(keyword))
            })
    }

    /// Whether the message list shows the message with no junk flag.
    #[track_caller]
    fn assert_shows_as_good(&self, folder: &Folder, uid: &Id) {
        assert!(folder.shows(uid));
        assert_eq!(folder.flags(uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);
    }

    /// Walks the inbox and the Junk folder twice, in either order.
    #[track_caller]
    fn synchronize_both(&self, junk: &Folder, inbox_first: bool) {
        for _ in 0..2 {
            if inbox_first {
                self.inbox.synchronize().unwrap();
            }
            junk.synchronize().unwrap();
            if !inbox_first {
                self.inbox.synchronize().unwrap();
            }
        }
    }

    /// Gives the inbox `rights` on the server and in the folder list.
    fn restrict_inbox(&self, rights: MailboxRights) {
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.mailboxes.transaction(|mailboxes| {
                    let inbox = mailboxes.get(&self.inbox_id).unwrap().clone();
                    mailboxes.update(&self.inbox_id, inbox.with_my_rights(rights))
                })
            });
        self.list_folders();
    }

    fn writes(&self) -> usize {
        calls_of(&self.server, "Email/set")
    }

    fn set_flag(&self, name: &CStr, value: bool) {
        // SAFETY: a live service, whose settings have this boolean property.
        unsafe {
            let settings = camel_service_ref_settings(self.account.store.cast::<CamelService>());
            let end = ptr::null::<i8>();
            g_object_set(settings.cast(), name.as_ptr(), gboolean::from(value), end);
            g_object_unref(settings.cast());
        }
    }

    fn set_path(&self, name: &CStr, value: &CStr) {
        // SAFETY: a live service, whose settings have this string property.
        unsafe {
            let settings = camel_service_ref_settings(self.account.store.cast::<CamelService>());
            let end = ptr::null::<i8>();
            g_object_set(settings.cast(), name.as_ptr(), value.as_ptr(), end);
            g_object_unref(settings.cast());
        }
    }

    /// Work Offline, as the user selects it.
    fn go_offline(&self) {
        // The folder list that an offline store still has.
        self.list_folders();
        // SAFETY: a live offline store and a writable NULL out-parameter.
        answer(|error| unsafe {
            camel_offline_store_set_online_sync(
                self.account.store.cast::<CamelOfflineStore>(),
                GFALSE,
                ptr::null_mut(),
                error,
            )
        })
        .expect("offline");
        self.account.jmap().drop_connection();
    }

    fn list_folders(&self) {
        self.account
            .jmap()
            .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
            .expect("a folder list");
    }

    /// A new connection. The offline store of the test does not reconnect the
    /// Camel way, so the walks below have a store that is still "offline".
    fn go_online(&self) {
        self.account.connect(sync_against(&self.server));
    }

    /// A new connection that can lose a request or its answer.
    fn go_online_with_faults(&self) -> FaultHandle {
        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .connect(self.server.origin(), Credentials::none())
            .expect("connected");
        let account_id = self.server.account_id();
        self.account.connect(MailSync::new(client, account_id));
        faults
    }

    /// A new connection, which holds the first answer to an `Email/set`.
    fn go_online_with_a_gate(&self) -> Arc<Gate> {
        self.go_online_with_a_gate_on("Email/set")
    }

    fn go_online_with_a_gate_on(&self, method: &'static str) -> Arc<Gate> {
        let gate = Arc::new(Gate::default());
        let transport = DelayedDeliveryTransport::new(Arc::clone(&gate), method);
        let client = Client::builder()
            .transport(transport)
            .connect(self.server.origin(), Credentials::none())
            .expect("connected");
        let account_id = self.server.account_id().clone();
        self.account.connect(MailSync::new(client, account_id));
        gate
    }
}

/// The server learns from each update, so there must be one.
#[test]
fn marking_as_junk_writes_the_keyword_and_the_move_in_one_update() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let writes = fixture.writes();
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert!(fixture.has_keyword(&uid, "$seen"));
    assert_eq!(fixture.writes(), writes + 1);
    assert_eq!(fixture.inbox.uids(), Vec::<String>::new());

    let junk = fixture.open(JUNK);
    assert!(junk.shows(&uid));
    assert_eq!(junk.origin(&uid).as_ref(), Some(&fixture.inbox_id));
    junk.synchronize().unwrap();
    fixture.inbox.synchronize().unwrap();
    assert_eq!(fixture.writes(), writes + 1, "the server learned twice");
}

/// The junk folder is open, so its row is a clone, and the listing after it
/// must keep the origin.
#[test]
fn the_message_is_in_the_open_junk_folder_at_once() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();
    assert!(junk.shows(&uid));

    junk.refresh();
    assert!(junk.shows(&uid));
    assert_eq!(junk.uids().len(), 1);
    assert_eq!(junk.origin(&uid).as_ref(), Some(&fixture.inbox_id));
}

/// A refresh also sends the changes that wait, before it lists.
#[test]
fn a_refresh_moves_a_marked_message_too() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let writes = fixture.writes();
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.refresh();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert_eq!(fixture.writes(), writes + 1);
    assert_eq!(fixture.inbox.flags(&uid), None);
}

#[test]
fn a_selection_of_many_messages_moves_with_one_update_for_each() {
    let fixture = Fixture::start();
    let uids: Vec<Id> = (0..5).map(|_| fixture.message()).collect();
    let writes = fixture.writes();
    for uid in &uids {
        fixture.inbox.mark_junk(uid);
    }

    fixture.inbox.synchronize().unwrap();

    for uid in &uids {
        fixture.assert_only_in(uid, &fixture.junk_id);
    }
    assert_eq!(fixture.writes(), writes + uids.len());
    assert_eq!(fixture.open(JUNK).uids().len(), uids.len());
}

/// The server can file and mark a message on delivery.
#[test]
fn a_junk_keyword_from_the_server_moves_nothing() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.inbox_id, |seed| seed.keyword("$junk"));
    fixture.inbox.refresh();
    let writes = fixture.writes();

    fixture.inbox.synchronize().unwrap();
    fixture
        .inbox
        .set_flags(&uid, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert_eq!(fixture.writes(), writes + 1);
}

/// Only the keyword, as before this feature.
#[test]
fn a_message_stays_without_the_setting_or_without_a_junk_mailbox() {
    let off = Fixture::start();
    off.set_flag(c"use-real-junk-path", false);
    let none = Fixture::on(Account::open(), None);
    for fixture in [off, none] {
        let uid = fixture.message();
        fixture.inbox.mark_junk(&uid);

        fixture.inbox.synchronize().unwrap();

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert!(fixture.has_keyword(&uid, "$junk"));
        assert!(fixture.inbox.shows(&uid));
    }
}

#[test]
fn a_message_that_is_in_junk_already_does_not_move() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed);
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_junk(&uid);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert!(junk.shows(&uid));
}

/// The same as a drag: the message leaves the folder of the click only.
#[test]
fn a_message_in_two_mailboxes_leaves_the_one_the_user_marked_it_in() {
    let fixture = Fixture::start();
    let projects = fixture.projects_id.clone();
    let uid = fixture.deliver_with(&fixture.inbox_id, |seed| seed);
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            account.emails.transaction(|emails| {
                let mut email = emails.get(&uid).unwrap().clone();
                let mailboxes = email.mailbox_ids.get_or_insert_default();
                mailboxes.insert(projects.clone(), true);
                emails.update(&uid, email);
            });
        });
    fixture.inbox.refresh();
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    assert_eq!(
        fixture.mailboxes(&uid),
        BTreeSet::from([fixture.junk_id.clone(), projects])
    );
}

/// The setting names any folder, and that folder shows its junk messages.
#[test]
fn the_folder_of_the_setting_takes_the_junk() {
    let fixture = Fixture::start();
    fixture.set_path(c"real-junk-path", c"Projects");
    let uid = fixture.message();
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.projects_id);
    let projects = fixture.open("Projects");
    // SAFETY: a live folder.
    let flags = unsafe { eds_sys::camel_folder_get_flags(projects.0) };
    assert_ne!(flags & eds_sys::CAMEL_FOLDER_IS_JUNK, 0);
}

/// A renamed Junk folder still has its role.
#[test]
fn a_renamed_junk_folder_is_found_by_its_role() {
    let fixture = Fixture::start();
    fixture.set_path(c"real-junk-path", c"Werbung");
    let uid = fixture.message();
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            assert!(account.rename_mailbox(&fixture.junk_id, "Spam"));
        });
    fixture.list_folders();
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
}

/// The user learns about it, and the message does not vanish.
#[test]
fn a_missing_junk_folder_is_reported_and_the_message_stays() {
    let fixture = Fixture::on(Account::open(), None);
    fixture.set_path(c"real-junk-path", c"Gone");
    let uid = fixture.message();
    fixture.inbox.mark_junk(&uid);

    let problem = fixture.inbox.synchronize().unwrap_err();

    assert!(problem.contains("Gone"), "{problem}");
    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
    assert_eq!(
        fixture.inbox.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK,
        0,
        "a row with the junk flag is not in the counts"
    );
    // The mark is gone, so the next walk has no reason to complain again.
    fixture.inbox.synchronize().unwrap();
    assert!(!fixture.has_keyword(&uid, "$junk"));
}

/// The held folder list still has the Junk mailbox.
#[test]
fn a_junk_mailbox_that_another_client_deleted_keeps_the_message() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    fixture.list_folders();
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            assert!(account.destroy_mailbox(&fixture.junk_id));
        });
    fixture.inbox.mark_junk(&uid);

    let _ = fixture.inbox.synchronize();
    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
}

#[test]
fn a_refused_move_keeps_the_message_and_tells_the_user() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.inbox.mark_junk(&uid);
    fixture
        .server
        .fail_next_email_set_update(uid.clone(), "forbidden");

    fixture.inbox.synchronize().unwrap_err();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
    assert!(!fixture.inbox.waits(&uid));
    assert_eq!(fixture.inbox.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);
    assert_eq!(junk.flags(&uid), None);
}

/// With the settings off, only the keyword goes out. The refused click must not
/// move the message later, when another client marks it as junk.
#[test]
fn a_refused_mark_that_moves_nothing_is_undone_with_its_click() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let _junk = fixture.open(JUNK);
    fixture.set_flag(c"use-real-junk-path", false);
    fixture.inbox.mark_junk(&uid);
    fixture
        .server
        .fail_next_email_set_update(uid.clone(), "forbidden");

    fixture.inbox.synchronize().unwrap_err();

    assert_eq!(fixture.inbox.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);
    assert!(!fixture.has_keyword(&uid, "$junk"));

    fixture.set_flag(c"use-real-junk-path", true);
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            account.emails.transaction(|emails| {
                let mut email = emails.get(&uid).unwrap().clone();
                let keywords = email.keywords.get_or_insert_default();
                keywords.insert("$junk".to_owned(), true);
                emails.update(&uid, email);
            });
        });
    fixture.inbox.refresh();
    assert_ne!(fixture.inbox.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);
    let seen = CAMEL_MESSAGE_SEEN;
    fixture.inbox.set_flags(&uid, seen, seen);
    fixture.inbox.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.inbox_id);
}

/// The queued move is the queued move of a drag. The two folders both have a
/// row for it, and only one of them may send it.
#[test]
fn a_mark_made_offline_moves_the_message_at_once_and_reaches_the_server_once() {
    for junk_first in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        let writes = fixture.writes();
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);

        fixture.inbox.synchronize().unwrap();

        assert!(!fixture.inbox.shows(&uid));
        assert!(junk.shows(&uid));
        fixture.assert_only_in(&uid, &fixture.inbox_id);

        fixture.go_online();
        let (first, second) = match junk_first {
            true => (&junk, &fixture.inbox),
            false => (&fixture.inbox, &junk),
        };
        first.synchronize().unwrap();
        second.synchronize().unwrap();

        fixture.assert_only_in(&uid, &fixture.junk_id);
        assert!(fixture.has_keyword(&uid, "$junk"));
        assert_eq!(fixture.writes(), writes + 1, "junk first: {junk_first}");
        assert_eq!(fixture.inbox.flags(&uid), None);
        assert!(junk.shows(&uid) && !junk.waits(&uid));
        assert_eq!(junk.origin(&uid).as_ref(), Some(&fixture.inbox_id));
    }
}

/// The two rows of a copy share a star that the user takes back, but not a junk mark:
/// the mark moves only the row that the user clicked.
#[test]
fn a_junk_mark_on_a_queued_copy_leaves_the_original_in_the_inbox() {
    let star = eds_sys::CAMEL_MESSAGE_FLAGGED;
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let projects = fixture.open("Projects");
        fixture.go_offline();
        fixture.inbox.set_flags(&uid, star, star);
        fixture.inbox.copy(&uid, &projects);
        projects.set_flags(&uid, star, 0);
        projects.mark_junk(&uid);

        fixture.go_online();
        fixture.synchronize_both(&projects, inbox_first);

        let expected = BTreeSet::from([fixture.inbox_id.clone(), fixture.junk_id.clone()]);
        assert_eq!(fixture.mailboxes(&uid), expected, "{inbox_first}");
        assert!(!fixture.has_keyword(&uid, "$flagged"), "{inbox_first}");
        assert!(fixture.has_keyword(&uid, "$junk"), "{inbox_first}");
    }
}

/// The message gets its id from the server only with the upload, so the mark
/// waits for it. The user then sees one message, in the Junk folder.
#[test]
fn a_message_saved_offline_and_marked_as_junk_moves_after_its_upload() {
    let fixture = Fixture::start();
    let junk = fixture.open(JUNK);
    fixture.go_offline();
    let local = append_source(fixture.inbox.0, b"Subject: Saved offline\r\n\r\nBody.\r\n");
    fixture.inbox.mark_junk(&local);
    fixture.inbox.synchronize().unwrap();
    assert!(fixture.inbox.shows(&local));

    fixture.go_online();
    fixture.synchronize_both(&junk, true);

    let uid = fixture.only_message();
    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert_eq!(fixture.inbox.uids(), Vec::<String>::new());
    assert!(junk.shows(&uid) && !junk.waits(&uid));
}

/// The row in the Inbox is the only record of a copy that the user made
/// before the upload. The move into the Junk folder must not write over it.
#[test]
fn a_copy_that_waits_for_an_upload_is_not_lost_when_the_message_is_marked_as_junk() {
    let fixture = Fixture::start();
    let junk = fixture.open(JUNK);
    let projects = fixture.open("Projects");
    fixture.go_offline();
    let local = append_source(fixture.inbox.0, b"Subject: Saved offline\r\n\r\nBody.\r\n");
    fixture.inbox.copy(&local, &projects);
    fixture.inbox.mark_junk(&local);

    fixture.go_online();
    fixture.synchronize_both(&junk, true);

    let uid = fixture.only_message();
    assert_eq!(
        fixture.mailboxes(&uid),
        BTreeSet::from([fixture.junk_id.clone(), fixture.projects_id.clone()])
    );
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert_eq!(fixture.inbox.uids(), Vec::<String>::new());
}

#[test]
fn a_mark_made_offline_survives_a_restart() {
    let fixture = Fixture::on(Account::open().keep_directory(), Some(role::JUNK));
    let uid = fixture.message();
    drop(fixture.open(JUNK));
    fixture.go_offline();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    let writes = fixture.writes();
    let Fixture {
        server,
        account,
        inbox,
        inbox_id,
        junk_id,
        ..
    } = fixture;
    let directory = account.directory();
    drop(inbox);
    drop(account);

    let restarted = Account::open_at(directory);
    restarted.connect(sync_against(&server));
    let junk = Folder::open(&restarted, JUNK);
    let inbox = Folder::open(&restarted, "Inbox");
    assert!(junk.shows(&uid) && !inbox.shows(&uid));
    inbox.synchronize().unwrap();
    junk.synchronize().unwrap();

    assert_eq!(calls_of(&server, "Email/set"), writes + 1);
    assert_eq!(junk.origin(&uid), Some(inbox_id));
    assert!(junk.shows(&uid));
    server.with_account(server.account_id(), |account| {
        let email = account.emails.get(&uid).unwrap();
        let mailboxes = email.mailbox_ids.clone().unwrap_or_default();
        assert_eq!(mailboxes.into_keys().collect::<Vec<_>>(), [junk_id]);
    });
}

/// Another client deleted the Junk mailbox while the move waited.
#[test]
fn a_queued_move_that_the_server_refuses_shows_the_message_again() {
    for junk_first in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        fixture.go_online();
        for _ in 0..3 {
            fixture
                .server
                .fail_next_email_set_update(uid.clone(), "forbidden");
        }

        if junk_first {
            junk.synchronize().unwrap_err();
        }
        fixture.inbox.synchronize().unwrap_err();

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert!(fixture.inbox.shows(&uid), "junk first: {junk_first}");
        assert!(!junk.shows(&uid));
    }
}

/// Another client files the message while the junk move waits. The refreshes
/// skip the waiting rows, and no later change names the message again.
#[test]
fn a_refused_junk_move_shows_the_message_where_another_client_filed_it() {
    // With one error, the refresh of the Junk folder sends the move. With two,
    // the synchronisation does.
    let runs = [1, 2].into_iter().flat_map(|errors| {
        let places = [(false, false), (false, true), (true, false), (true, true)];
        places.map(|(to_junk, junk_first)| (errors, to_junk, junk_first))
    });
    for (errors, to_junk, junk_first) in runs {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        junk.refresh();
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        let place = match to_junk {
            true => &fixture.junk_id,
            false => &fixture.projects_id,
        };
        fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(&uid).unwrap().clone();
                    email.mailbox_ids = Some([(place.clone(), true)].into());
                    emails.update(&uid, email);
                });
            });
        for _ in 0..8 {
            fixture
                .server
                .fail_next_email_set_update(uid.clone(), "forbidden");
        }
        for _ in 0..errors {
            fixture
                .server
                .fail_next_method_with_status("Email/set", 503);
        }
        fixture.go_online();
        fixture.inbox.refresh();
        junk.refresh();
        let first = if junk_first { &junk } else { &fixture.inbox };
        let _ = first.synchronize();

        fixture.inbox.refresh();
        junk.refresh();

        let shown = (fixture.inbox.shows(&uid), junk.shows(&uid));
        let run = format!("errors: {errors}, junk first: {junk_first}");
        assert_eq!(shown, (false, to_junk), "{run}");
    }
}

/// The mark waits for the synchronisation, and each refresh tries the move again.
#[test]
fn a_junk_move_refused_at_each_refresh_does_not_list_the_folder_again() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let _junk = fixture.open(JUNK);
    fixture.inbox.mark_junk(&uid);
    let listings = || calls_of(&fixture.server, "Email/query");
    let before = listings();

    for _ in 0..3 {
        fixture
            .server
            .fail_next_email_set_update(uid.clone(), "forbidden");
        fixture.inbox.refresh();
    }

    assert_eq!(listings(), before);
    assert!(fixture.inbox.shows(&uid));
}

/// The two clicks undo each other, except that the server learns the last.
#[test]
fn junk_and_then_not_junk_before_the_synchronisation_leaves_the_message() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.go_offline();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();

    assert!(fixture.inbox.shows(&uid));
    assert!(!junk.shows(&uid));

    fixture.go_online();
    fixture.inbox.synchronize().unwrap();
    junk.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(!fixture.has_keyword(&uid, "$junk"));
    assert!(fixture.inbox.shows(&uid));
}

/// The same two clicks in the inbox, with no walk between them.
#[test]
fn a_mark_that_the_user_takes_back_at_once_moves_nothing() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.mark_not_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.has_keyword(&uid, "$notjunk"));
}

/// A message of a shared account must not end in the account of the user.
#[test]
fn a_shared_message_goes_to_the_junk_of_its_own_account_or_stays() {
    for has_junk in [true, false] {
        let server = MockServer::builder().start();
        let owner = Id::new("agent-shared-owner");
        let (inbox_id, junk_id, uid) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let own = server.account_id();
            let mine = state.account_mut(&own).unwrap();
            mine.seed_mailbox("Inbox", Some(role::INBOX));
            mine.seed_mailbox(JUNK, Some(role::JUNK));
            let sharer = state.add_account(owner.clone(), "Bob");
            sharer.is_personal = false;
            let inbox = sharer.seed_mailbox("Inbox", Some(role::INBOX));
            let junk = sharer.seed_mailbox("Spam", has_junk.then_some(role::JUNK));
            let uid = sharer.seed_email(EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                "Lunch?",
                "One o'clock.",
                "2026-01-15T09:30:00Z",
            ));
            (inbox, junk, uid)
        };
        let account = Account::open();
        account.connect(sync_against(&server));
        let inbox = Folder::open(&account, "Shared/Bob/Inbox");
        inbox.mark_junk(&uid);

        inbox.synchronize().unwrap();

        server.with_account(owner.clone(), |account| {
            let email = account.emails.get(&uid).unwrap();
            let mailboxes = email.mailbox_ids.clone().unwrap_or_default();
            let expected = if has_junk { junk_id } else { inbox_id };
            assert_eq!(mailboxes.into_keys().collect::<Vec<_>>(), [expected]);
            assert!(email.keywords.as_ref().unwrap().contains_key("$junk"));
        });
    }
}

/// Moves the message to Junk from `Projects`, by the mark of the user.
fn marked_in_projects(fixture: &Fixture) -> (Id, Folder, Folder) {
    let uid = fixture.deliver_with(&fixture.projects_id, |seed| seed);
    let projects = fixture.open("Projects");
    projects.refresh();
    projects.mark_junk(&uid);
    projects.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.junk_id);
    let junk = fixture.open(JUNK);
    (uid, junk, projects)
}

#[test]
fn not_junk_moves_the_message_back_to_the_folder_it_came_from() {
    let fixture = Fixture::start();
    let (uid, junk, projects) = marked_in_projects(&fixture);
    let writes = fixture.writes();
    junk.mark_not_junk(&uid);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.projects_id);
    assert!(fixture.has_keyword(&uid, "$notjunk"));
    assert!(!fixture.has_keyword(&uid, "$junk"));
    assert_eq!(fixture.writes(), writes + 1);
    assert!(projects.shows(&uid));
    assert_eq!(projects.origin(&uid), None);
    assert_eq!(junk.flags(&uid), None);
}

#[test]
fn not_junk_without_a_known_origin_moves_the_message_to_the_inbox() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_not_junk(&uid);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
}

#[test]
fn not_junk_moves_the_message_to_the_inbox_when_its_origin_is_gone() {
    let fixture = Fixture::start();
    let (uid, junk, projects) = marked_in_projects(&fixture);
    drop(projects);
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            assert!(account.destroy_mailbox(&fixture.projects_id));
        });
    junk.mark_not_junk(&uid);

    // The held folder list still has the origin, and the server refuses it.
    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
}

#[test]
fn the_folder_of_the_not_junk_setting_has_priority_over_the_origin() {
    let fixture = Fixture::start();
    let (uid, junk, _) = marked_in_projects(&fixture);
    let (other, _, _) = marked_in_projects(&fixture);
    junk.refresh();
    fixture.set_flag(c"use-real-not-junk-path", true);
    fixture.set_path(c"real-not-junk-path", c"Archive");
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.archive_id);

    // A folder that does not exist leaves the choice to the next rule.
    fixture.set_path(c"real-not-junk-path", c"Gone");
    junk.mark_not_junk(&other);
    junk.synchronize().unwrap();
    fixture.assert_only_in(&other, &fixture.projects_id);
}

#[test]
fn a_drag_into_junk_records_the_folder_the_message_came_from() {
    for offline in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.deliver_with(&fixture.projects_id, |seed| seed);
        let projects = fixture.open("Projects");
        projects.refresh();
        let junk = fixture.open(JUNK);
        if offline {
            fixture.go_offline();
        }
        projects.drag(&uid, &junk);
        if offline {
            fixture.go_online();
            projects.synchronize().unwrap();
            junk.synchronize().unwrap();
        }
        junk.refresh();
        fixture.assert_only_in(&uid, &fixture.junk_id);
        assert_eq!(
            junk.origin(&uid).as_ref(),
            Some(&fixture.projects_id),
            "offline: {offline}"
        );
        junk.mark_not_junk(&uid);
        junk.synchronize().unwrap();
        fixture.assert_only_in(&uid, &fixture.projects_id);
    }
}

/// The message got `$notjunk` before the drag, so the click changes nothing
/// but the learn mark.
#[test]
fn not_junk_moves_a_dragged_message_that_has_the_keyword_already() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$notjunk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_not_junk(&uid);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    fixture.assert_shows_as_good(&fixture.inbox, &uid);
}

/// The two rows of the queued move send one update, as for Mark as Junk.
#[test]
fn not_junk_made_offline_reaches_the_server_once() {
    let fixture = Fixture::start();
    let (uid, junk, projects) = marked_in_projects(&fixture);
    let writes = fixture.writes();
    fixture.go_offline();
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    assert!(projects.shows(&uid) && !junk.shows(&uid));

    fixture.go_online();
    projects.synchronize().unwrap();
    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.projects_id);
    assert_eq!(fixture.writes(), writes + 1);
    assert!(fixture.has_keyword(&uid, "$notjunk"));
}

/// Offline, the user changes the mind twice. The last click counts.
#[test]
fn not_junk_and_then_junk_again_keeps_the_message_in_junk() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
        let junk = fixture.open(JUNK);
        junk.refresh();
        fixture.go_offline();
        junk.mark_not_junk(&uid);
        junk.synchronize().unwrap();
        assert!(fixture.inbox.shows(&uid));
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        assert!(junk.shows(&uid) && !fixture.inbox.shows(&uid));

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);

        fixture.assert_only_in(&uid, &fixture.junk_id);
        assert!(fixture.has_keyword(&uid, "$junk"));
        assert!(!fixture.has_keyword(&uid, "$notjunk"));
        assert!(junk.shows(&uid));
    }
}

/// The source row can be on screen, with no Junk folder that opens offline or
/// with "Show Deleted Messages".
#[test]
fn a_mark_that_the_user_takes_back_on_the_source_row_cancels_the_move() {
    for junk_is_open in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = junk_is_open.then(|| fixture.open(JUNK));
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        fixture.inbox.mark_not_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        assert!(fixture.inbox.shows(&uid) && !fixture.inbox.waits(&uid));
        assert!(junk.as_ref().is_none_or(|junk| !junk.shows(&uid)));

        fixture.go_online();
        fixture.inbox.synchronize().unwrap();
        if let Some(junk) = &junk {
            junk.synchronize().unwrap();
        }

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert!(!fixture.has_keyword(&uid, "$junk"));
        assert!(fixture.has_keyword(&uid, "$notjunk"));
    }
}

/// The same for a row in Junk that waits to go back.
#[test]
fn junk_again_on_a_row_that_waits_to_leave_junk_cancels_the_move() {
    let fixture = Fixture::start();
    let (uid, junk, projects) = marked_in_projects(&fixture);
    drop(projects);
    fixture.go_offline();
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    junk.mark_junk(&uid);
    junk.synchronize().unwrap();

    fixture.go_online();
    junk.synchronize().unwrap();
    fixture.open("Projects").synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert!(junk.shows(&uid));
}

/// As the two tests above, but the first try of the move got no answer. The server can have moved
/// the message, so the row that shows again needs a filing back.
#[test]
fn a_mark_that_the_user_takes_back_after_a_lost_answer_moves_the_message_back() {
    let mut wrong = Vec::new();
    for into_junk in [true, false] {
        for (fault, landed) in [(Fault::DropResponse, true), (Fault::DropRequest, false)] {
            for refresh_first in [false, true] {
                let case = format!("into junk {into_junk}, landed {landed}, {refresh_first}");
                let fixture = Fixture::start();
                let _no_push = fixture.server.hold_event_source();
                let (uid, here) = match into_junk {
                    true => (fixture.message(), fixture.open("Inbox")),
                    false => {
                        let (uid, junk, _) = marked_in_projects(&fixture);
                        (uid, junk)
                    }
                };
                let home = fixture.mailboxes(&uid);
                (fixture.go_online_with_faults()).on_next("Email/set", fault.clone());
                match into_junk {
                    true => here.mark_junk(&uid),
                    false => here.mark_not_junk(&uid),
                }
                assert!(here.synchronize().is_err(), "{case}: no failure");
                assert!(!here.shows(&uid), "{case}: the row is not hidden");
                match into_junk {
                    true => here.mark_not_junk(&uid),
                    false => here.mark_junk(&uid),
                }
                if refresh_first {
                    here.refresh();
                }
                here.synchronize().unwrap();
                here.refresh();
                if fixture.mailboxes(&uid) != home {
                    wrong.push(format!("{case}: in {:?}", fixture.mailboxes(&uid)));
                }
                if !here.shows(&uid) {
                    wrong.push(format!("{case}: no row"));
                }
                if fixture.has_keyword(&uid, "$junk") == into_junk {
                    wrong.push(format!("{case}: a wrong junk mark"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The drag is the last action of the user, so the older mark moves nothing.
#[test]
fn a_drag_into_junk_replaces_an_unsent_not_junk_mark() {
    for in_junk_first in [false, true] {
        let fixture = Fixture::start();
        let junk = fixture.open(JUNK);
        let uid = match in_junk_first {
            false => fixture.message(),
            true => fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk")),
        };
        junk.refresh();
        fixture.go_offline();
        if in_junk_first {
            junk.mark_not_junk(&uid);
            junk.synchronize().unwrap();
        } else {
            fixture.inbox.mark_not_junk(&uid);
        }
        fixture.inbox.drag(&uid, &junk);
        assert!(junk.shows(&uid) && !fixture.inbox.shows(&uid));

        fixture.go_online();
        fixture.synchronize_both(&junk, in_junk_first);

        fixture.assert_only_in(&uid, &fixture.junk_id);
        assert!(!fixture.has_keyword(&uid, "$notjunk"));
    }
}

/// The first move reached the server through the other folder, and this row
/// does not know it.
#[test]
fn a_mark_on_a_row_whose_first_move_landed_moves_the_message_from_here() {
    // Not Junk after a drag into Junk.
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.go_offline();
    fixture.inbox.drag(&uid, &junk);
    fixture.go_online();
    fixture.inbox.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.junk_id);
    fixture.go_offline();
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    assert!(fixture.inbox.shows(&uid) && !junk.shows(&uid));
    fixture.go_online();
    fixture.synchronize_both(&junk, false);
    fixture.assert_only_in(&uid, &fixture.inbox_id);

    // Mark as Junk after a drag into another folder.
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    let projects = fixture.open("Projects");
    fixture.go_offline();
    fixture.inbox.drag(&uid, &projects);
    fixture.go_online();
    fixture.inbox.synchronize().unwrap();
    fixture.go_offline();
    projects.mark_junk(&uid);
    projects.synchronize().unwrap();
    fixture.go_online();
    projects.synchronize().unwrap();
    fixture.synchronize_both(&junk, false);
    fixture.assert_only_in(&uid, &fixture.junk_id);
}

/// A drag back has the same problem.
#[test]
fn a_drag_back_after_the_first_move_landed_moves_the_message_back() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let projects = fixture.open("Projects");
    fixture.go_offline();
    fixture.inbox.drag(&uid, &projects);
    fixture.go_online();
    fixture.inbox.synchronize().unwrap();
    fixture.go_offline();
    projects.drag(&uid, &fixture.inbox);
    assert!(fixture.inbox.shows(&uid));

    fixture.go_online();
    projects.synchronize().unwrap();
    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
}

/// A row with the junk flag is not in the counts of each other folder. The
/// move and the keyword are one update, so that the server learns once.
#[test]
fn a_drag_out_of_junk_takes_the_junk_keyword_away() {
    for offline in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        let junk = fixture.open(JUNK);
        let writes = fixture.writes();
        if offline {
            fixture.go_offline();
        }
        junk.drag(&uid, &fixture.inbox);
        if offline {
            fixture.assert_shows_as_good(&fixture.inbox, &uid);
            fixture.go_online();
            fixture.synchronize_both(&junk, true);
        }
        fixture.inbox.refresh();

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        fixture.assert_shows_as_good(&fixture.inbox, &uid);
        assert!(!fixture.has_keyword(&uid, "$junk"));
        assert_eq!(fixture.writes(), writes + 1, "offline: {offline}");
    }
}

/// The mark also set `$seen`, which waits too. The message goes back to the
/// inbox, or on to another folder.
#[test]
fn a_drag_of_a_selection_out_of_junk_takes_each_junk_keyword_away() {
    let fixture = Fixture::start();
    let marked = |seed: EmailSeed| seed.keyword("$junk");
    let first = fixture.deliver_with(&fixture.junk_id, marked);
    let second = fixture.deliver_with(&fixture.junk_id, marked);
    let plain = [(); 2].map(|()| fixture.deliver_with(&fixture.junk_id, |seed| seed));
    let junk = fixture.open(JUNK);
    junk.refresh();
    let writes = fixture.writes();

    junk.drag_all(&[&first, &plain[0], &second, &plain[1]], &fixture.inbox);
    fixture.inbox.refresh();

    for uid in [&first, &second, &plain[0], &plain[1]] {
        fixture.assert_only_in(uid, &fixture.inbox_id);
        fixture.assert_shows_as_good(&fixture.inbox, uid);
        assert!(!fixture.has_keyword(uid, "$junk"));
    }
    // The two without the keyword share a request.
    assert_eq!(fixture.writes(), writes + 3);
}

#[test]
fn a_drag_of_a_selection_into_junk_records_each_origin_and_drops_a_not_junk_mark() {
    let fixture = Fixture::start();
    let uids = [(); 3].map(|()| fixture.message());
    let junk = fixture.open(JUNK);
    fixture.inbox.mark_not_junk(&uids[1]);

    fixture
        .inbox
        .drag_all(&[&uids[0], &uids[1], &uids[2]], &junk);
    junk.synchronize().unwrap();

    for uid in &uids {
        fixture.assert_only_in(uid, &fixture.junk_id);
        assert_eq!(junk.origin(uid), Some(fixture.inbox_id.clone()));
        assert!(!fixture.has_keyword(uid, "$notjunk"));
    }
}

/// One walk has messages that the user read and messages that the user marked.
/// The first share a request, and a mark goes only with its move.
#[test]
fn a_walk_with_other_changes_sends_each_junk_mark_only_with_its_move() {
    let fixture = Fixture::start();
    let uids = [(); 4].map(|()| fixture.message());
    let writes = fixture.writes();
    for uid in &uids[..2] {
        fixture
            .inbox
            .set_flags(uid, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    }
    for uid in &uids[2..] {
        fixture.inbox.mark_junk(uid);
    }

    fixture.inbox.synchronize().unwrap();

    for uid in &uids[..2] {
        fixture.assert_only_in(uid, &fixture.inbox_id);
        assert!(fixture.has_keyword(uid, "$seen"));
    }
    for uid in &uids[2..] {
        fixture.assert_only_in(uid, &fixture.junk_id);
        assert!(fixture.has_keyword(uid, "$junk"));
    }
    assert_eq!(fixture.writes(), writes + 3);
}

#[test]
fn a_drag_out_of_junk_offline_takes_an_unsent_mark_back() {
    for back in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        let projects = fixture.open("Projects");
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        let (to, id) = match back {
            true => (&fixture.inbox, &fixture.inbox_id),
            false => (&projects, &fixture.projects_id),
        };
        junk.drag(&uid, to);
        fixture.assert_shows_as_good(to, &uid);
        assert!(!junk.shows(&uid));

        fixture.go_online();
        fixture.synchronize_both(&junk, true);
        projects.synchronize().unwrap();

        fixture.assert_only_in(&uid, id);
        fixture.assert_shows_as_good(to, &uid);
        assert!(!fixture.has_keyword(&uid, "$junk"));
        assert!(fixture.has_keyword(&uid, "$seen"));
    }
}

/// Junk that the user throws away is still junk.
#[test]
fn a_drag_from_junk_into_the_trash_keeps_the_junk_keyword() {
    let fixture = Fixture::start();
    let trash_id = fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            account.create_mailbox("Trash", Some(role::TRASH), None)
        });
    fixture.list_folders();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
    let junk = fixture.open(JUNK);
    junk.refresh();

    junk.drag(&uid, &fixture.open("Trash"));

    fixture.assert_only_in(&uid, &trash_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
}

/// The refused move keeps the message as it was, on the server and on screen.
#[test]
fn a_refused_drag_out_of_junk_keeps_the_junk_mark() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    fixture
        .server
        .fail_next_email_set_update(uid.clone(), "forbidden");

    junk.try_drag(&uid, &fixture.inbox).unwrap_err();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert_ne!(junk.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);
    junk.synchronize().unwrap();
    assert!(fixture.has_keyword(&uid, "$junk"));
}

/// The user selects a Junk folder that is on screen, and later another one.
#[test]
fn an_open_folder_follows_the_junk_folder_setting() {
    let fixture = Fixture::start();
    let projects = fixture.open("Projects");
    fixture.set_path(c"real-junk-path", c"Projects");
    let uid = fixture.message();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.projects_id);
    assert!(projects.is_junk());

    fixture.set_path(c"real-junk-path", c"Archive");
    projects.refresh();
    assert!(!projects.is_junk());
    let archive = fixture.open("Archive");
    archive.refresh();
    assert!(archive.is_junk());
}

/// A refresh cannot tell the user, so it leaves the mark to the next
/// synchronisation.
#[test]
fn a_refusal_in_a_refresh_is_reported_by_the_synchronisation() {
    for offline_mark in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let _junk = fixture.open(JUNK);
        if offline_mark {
            fixture.go_offline();
        }
        fixture.inbox.mark_junk(&uid);
        if offline_mark {
            fixture.inbox.synchronize().unwrap();
            fixture.go_online();
        }
        for _ in 0..6 {
            fixture
                .server
                .fail_next_email_set_update(uid.clone(), "forbidden");
        }
        fixture.inbox.refresh();
        assert_ne!(fixture.inbox.flags(&uid).unwrap() & CAMEL_MESSAGE_JUNK, 0);

        fixture.inbox.synchronize().unwrap_err();

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        fixture.assert_shows_as_good(&fixture.inbox, &uid);
    }
}

/// With the settings off, the click sends the keyword and is done.
#[test]
fn an_old_click_moves_nothing_when_the_user_reads_the_message() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    fixture.set_flag(c"use-real-junk-path", false);
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.junk_id);

    fixture.set_flag(c"use-real-junk-path", true);
    junk.set_flags(&uid, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
    junk.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.junk_id);

    // A new click sets the same flags again.
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();
    fixture.assert_only_in(&uid, &fixture.inbox_id);
}

/// The Defaults page keeps the second box ticked when the first one goes off.
#[test]
fn nothing_moves_when_the_junk_setting_is_off() {
    let fixture = Fixture::start();
    fixture.set_flag(c"use-real-junk-path", false);
    fixture.set_flag(c"use-real-not-junk-path", true);
    fixture.set_path(c"real-not-junk-path", c"Archive");
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_not_junk(&uid);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$notjunk"));
}

/// A folder that another thread walks.
struct Walked<'a>(&'a Folder);
// SAFETY: the folder outlives the thread, and Camel locks what it changes.
unsafe impl Send for Walked<'_> {}

impl Walked<'_> {
    fn synchronize(self) -> Result<(), String> {
        self.0.synchronize()
    }
}

/// The user clicks Not Junk while the request of Mark as Junk runs.
#[test]
fn a_click_during_the_move_into_junk_moves_the_message_back() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    let gate = fixture.go_online_with_a_gate();
    fixture.inbox.mark_junk(&uid);
    std::thread::scope(|scope| {
        let walked = Walked(&fixture.inbox);
        let walk = scope.spawn(move || walked.synchronize());
        gate.wait_for_start();
        fixture.inbox.mark_not_junk(&uid);
        gate.release();
        walk.join().unwrap().unwrap();
    });

    fixture.synchronize_both(&junk, false);

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.has_keyword(&uid, "$notjunk"));
    fixture.assert_shows_as_good(&fixture.inbox, &uid);
}

/// A push refreshes one folder while the user synchronises the other one. Both
/// have a row for the move, and the server must learn once.
#[test]
fn two_folders_that_synchronise_at_once_send_one_move() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
        let junk = fixture.open(JUNK);
        junk.refresh();
        let writes = fixture.writes();
        fixture.go_offline();
        junk.mark_not_junk(&uid);
        junk.synchronize().unwrap();
        let gate = fixture.go_online_with_a_gate();
        let (first, second) = match inbox_first {
            true => (Walked(&fixture.inbox), Walked(&junk)),
            false => (Walked(&junk), Walked(&fixture.inbox)),
        };
        std::thread::scope(|scope| {
            let first = scope.spawn(move || first.synchronize());
            gate.wait_for_start();
            let second = scope.spawn(move || second.synchronize());
            // The time that a second request needs, if the code sends one.
            std::thread::sleep(Duration::from_millis(300));
            gate.release();
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });
        fixture.synchronize_both(&junk, inbox_first);

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert_eq!(fixture.writes(), writes + 1, "inbox first: {inbox_first}");
        assert!(fixture.inbox.shows(&uid) && !junk.shows(&uid));
    }
}

/// The local spam filter of Evolution clears the learn mark after the click.
#[test]
fn not_junk_moves_the_message_after_the_spam_filter_learned_it() {
    let fixture = Fixture::start();
    let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$notjunk"));
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_not_junk(&uid);
    junk.set_flags(&uid, CAMEL_MESSAGE_JUNK_LEARN, 0);

    junk.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
}

/// Both rows wait to go to the other folder. The last click counts.
#[test]
fn two_marks_on_a_message_in_inbox_and_junk_do_not_hide_it() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.message_in_inbox_and_junk();
        let junk = fixture.open(JUNK);
        let writes = fixture.writes();
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        junk.mark_not_junk(&uid);
        junk.synchronize().unwrap();
        assert!(fixture.inbox.shows(&uid));

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);

        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert!(!fixture.has_keyword(&uid, "$junk"));
        assert!(fixture.inbox.shows(&uid));
        // `$seen` of Mark as Junk goes in its own update.
        assert!(fixture.writes() <= writes + 2);
    }
}

/// A message is in the inbox and in Junk. Offline, the user marks it as junk in the
/// inbox, and then drags it out of Junk. The drag is the last step, so it counts.
#[test]
fn a_drag_out_of_junk_ends_a_junk_mark_on_the_other_row() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.message_in_inbox_and_junk();
        let junk = fixture.open(JUNK);
        let projects = fixture.open("Projects");
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        junk.drag(&uid, &projects);

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);
        projects.synchronize().unwrap();

        fixture.assert_only_in(&uid, &fixture.projects_id);
        assert!(!fixture.has_keyword(&uid, "$junk"), "{inbox_first}");
        fixture.assert_shows_as_good(&projects, &uid);
    }
}

/// Another client reads and stars a message that is in the inbox and in Junk. Only the
/// inbox lists it again. A drag out of Junk joins the waiting move of the inbox, but the
/// old marks of the Junk row must not go to the server.
#[test]
fn a_drag_out_of_junk_keeps_the_newer_marks_of_the_other_row() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let uid = fixture.message_in_inbox_and_junk();
        let junk = fixture.open(JUNK);
        junk.refresh();
        let projects = fixture.open("Projects");
        fixture.star_and_read_elsewhere(&uid);
        fixture.inbox.refresh();
        fixture.go_offline();
        fixture.inbox.drag(&uid, &junk);
        junk.drag(&uid, &projects);

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);
        projects.synchronize().unwrap();

        fixture.assert_only_in(&uid, &fixture.projects_id);
        assert!(fixture.has_keyword(&uid, "$flagged"), "{inbox_first}");
        assert!(fixture.has_keyword(&uid, "$seen"), "{inbox_first}");
    }
}

/// A share can allow keywords and no removal. The keyword still goes out.
#[test]
fn a_mailbox_that_lets_no_message_go_keeps_a_junk_message() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    fixture.restrict_inbox(MailboxRights::new().with_may_remove_items(false));
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
}

/// "Mark as Junk" also marks the message as read. A share can refuse only that.
#[test]
fn a_mailbox_that_refuses_the_read_mark_lets_a_junk_message_go() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    fixture.restrict_inbox(MailboxRights::new().with_may_set_seen(false));
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
    assert!(!fixture.has_keyword(&uid, "$seen"));
}

/// A mailbox that refuses the junk keyword keeps the message.
#[test]
fn a_mailbox_that_refuses_the_junk_keyword_keeps_the_message() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    fixture.restrict_inbox(MailboxRights::new().with_may_set_keywords(false));
    fixture.inbox.mark_junk(&uid);

    fixture.inbox.synchronize().unwrap();

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.has_keyword(&uid, "$seen"));
    assert!(!fixture.has_keyword(&uid, "$junk"));
}

/// Camel reserves the name of a folder that opens, so its first refresh must
/// not open the other folder. Neither summary has a state here.
#[test]
fn a_folder_that_opens_for_the_first_time_opens_no_other_folder() {
    let fixture = Fixture::on(Account::open().keep_directory(), Some(role::JUNK));
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    let writes = fixture.writes();
    fixture.go_offline();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    for folder in [&fixture.inbox, &junk] {
        folder.forget_state();
    }
    drop(junk);
    let Fixture {
        server,
        account,
        inbox,
        junk_id,
        ..
    } = fixture;
    let directory = account.directory();
    drop(inbox);
    drop(account);
    let sync = sync_against(&server);

    // A deadlock would hold the test for ever.
    let (done, opened) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let restarted = Account::open_at(directory);
        restarted.connect(sync);
        let inbox = Folder::open(&restarted, "Inbox");
        let junk = Folder::open(&restarted, JUNK);
        inbox.synchronize().unwrap();
        junk.synchronize().unwrap();
        done.send(junk.shows(&uid)).unwrap();
        drop((inbox, junk));
        drop(restarted);
        done.send(true).unwrap();
        server.with_account(server.account_id(), |account| {
            let email = account.emails.get(&uid).unwrap();
            let mailboxes = email.mailbox_ids.clone().unwrap_or_default();
            assert_eq!(mailboxes.into_keys().collect::<Vec<_>>(), [junk_id]);
        });
        assert_eq!(calls_of(&server, "Email/set"), writes + 1);
        done.send(true).unwrap();
    });
    for _ in 0..3 {
        let step = opened.recv_timeout(Duration::from_secs(30));
        assert_eq!(step, Ok(true));
    }
}

/// The copy and the original are two rows of one message. A mark on the copy
/// moves only the copy, as with a connection.
#[test]
fn a_junk_mark_on_a_queued_copy_leaves_the_original_in_its_folder() {
    for inbox_first in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let (projects, junk) = (fixture.open("Projects"), fixture.open(JUNK));
        fixture.go_offline();
        fixture.inbox.copy(&uid, &projects);
        projects.mark_junk(&uid);
        projects.synchronize().unwrap();

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);
        projects.synchronize().unwrap();

        assert_eq!(
            fixture.mailboxes(&uid),
            BTreeSet::from([fixture.inbox_id.clone(), fixture.junk_id.clone()]),
            "inbox first: {inbox_first}"
        );
        assert!(fixture.has_keyword(&uid, "$junk"));
    }
}

/// The new row has the junk flag of its source, but no click of the user.
#[test]
fn a_copy_out_of_junk_before_the_mark_is_sent_stays_where_the_user_put_it() {
    for projects_first in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let (projects, junk) = (fixture.open("Projects"), fixture.open(JUNK));
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        junk.copy(&uid, &projects);

        fixture.go_online();
        if projects_first {
            projects.synchronize().unwrap();
        }
        fixture.synchronize_both(&junk, true);
        projects.synchronize().unwrap();

        assert_eq!(
            fixture.mailboxes(&uid),
            BTreeSet::from([fixture.junk_id.clone(), fixture.projects_id.clone()]),
            "projects first: {projects_first}"
        );
        assert!(fixture.has_keyword(&uid, "$junk"));
    }
}

/// The row in the Inbox carries the same copy. It must not send the copy again
/// after Not Junk, or the message is back in the Junk folder.
#[test]
fn not_junk_on_a_queued_copy_takes_the_message_out_of_junk_for_good() {
    for in_refresh in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        fixture.go_offline();
        fixture.inbox.copy(&uid, &junk);
        fixture.go_online();

        junk.mark_not_junk(&uid);
        if in_refresh {
            junk.refresh();
        }
        junk.synchronize().unwrap();
        fixture.assert_only_in(&uid, &fixture.inbox_id);

        fixture.inbox.synchronize().unwrap();
        fixture.assert_only_in(&uid, &fixture.inbox_id);
        assert!(fixture.inbox.shows(&uid) && !fixture.inbox.waits(&uid));
    }
}

/// The original waits for its own move into the Junk folder. Not Junk on the
/// copy is newer, and puts the message back where it was.
#[test]
fn not_junk_on_a_queued_copy_also_ends_a_junk_mark_on_the_original() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.go_offline();
    fixture.inbox.copy(&uid, &junk);
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    junk.mark_not_junk(&uid);
    junk.synchronize().unwrap();

    fixture.go_online();
    fixture.synchronize_both(&junk, true);

    fixture.assert_only_in(&uid, &fixture.inbox_id);
    fixture.assert_shows_as_good(&fixture.inbox, &uid);
}

/// Offline, the user copies a new junk message back to the Inbox. The two
/// steps together are a copy, so the click must not move the original again.
#[test]
fn a_copy_back_out_of_junk_keeps_the_message_in_both_folders() {
    for inbox_first in [false, true] {
        let fixture = Fixture::start();
        let uid = fixture.message();
        let junk = fixture.open(JUNK);
        fixture.go_offline();
        fixture.inbox.mark_junk(&uid);
        fixture.inbox.synchronize().unwrap();
        junk.copy(&uid, &fixture.inbox);
        assert!(fixture.inbox.shows(&uid));

        fixture.go_online();
        fixture.synchronize_both(&junk, inbox_first);

        assert_eq!(
            fixture.mailboxes(&uid),
            BTreeSet::from([fixture.inbox_id.clone(), fixture.junk_id.clone()]),
            "inbox first: {inbox_first}"
        );
    }
}

/// A message leaves Junk while offline, and a copy of it goes back to Junk from a
/// third folder. The first move must not take it out of Junk again.
#[test]
fn a_message_that_comes_back_to_junk_through_a_third_folder_stays() {
    for (online, moves) in [(false, false), (false, true), (true, false), (true, true)] {
        let fixture = Fixture::start();
        let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
        let junk = fixture.open(JUNK);
        junk.refresh();
        let archive = fixture.open("Archive");
        let projects = fixture.open("Projects");
        fixture.go_offline();
        junk.drag(&uid, &archive);
        archive.copy(&uid, &projects);
        if online {
            fixture.go_online();
        }

        match moves {
            true => projects.drag(&uid, &junk),
            false => projects.copy(&uid, &junk),
        }

        let case = format!("online: {online}, moves: {moves}");
        assert!(junk.shows(&uid), "{case}");
        fixture.go_online();
        for folder in [&archive, &junk, &projects] {
            folder.synchronize().unwrap();
        }
        let mut expected = BTreeSet::from([fixture.junk_id.clone(), fixture.archive_id.clone()]);
        if !moves {
            expected.insert(fixture.projects_id.clone());
        }
        assert_eq!(fixture.mailboxes(&uid), expected, "{case}");
    }
}

/// Refreshes `refreshed`, and synchronises `sender` between the answer of the
/// server and its delivery.
fn synchronize_during_refresh(gate: &Gate, refreshed: &Folder, sender: &Folder) {
    // An address, because a raw pointer does not go to another thread.
    let folder = refreshed.0 as usize;
    let refresh = std::thread::spawn(move || {
        let folder = std::mem::ManuallyDrop::new(Folder(folder as *mut CamelFolder));
        folder.refresh();
    });
    gate.wait_for_start();
    let sent = sender.synchronize();
    gate.release();
    refresh.join().expect("the refresh");
    sent.expect("the filing");
}

#[test]
fn a_message_marked_during_a_refresh_of_the_junk_folder_stays_there() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    junk.forget_state();
    let gate = fixture.go_online_with_a_gate_on("Email/query");
    fixture.inbox.mark_junk(&uid);

    synchronize_during_refresh(&gate, &junk, &fixture.inbox);

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(junk.shows(&uid));
}

/// The refresh of the inbox could not send the mark, so the Junk folder sends
/// it. Another client changed the message, so the refresh names it.
#[test]
fn a_message_that_leaves_during_a_refresh_of_the_inbox_does_not_come_back() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let junk = fixture.open(JUNK);
    fixture.go_offline();
    fixture.inbox.mark_junk(&uid);
    fixture.inbox.synchronize().unwrap();
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            account.emails.transaction(|emails| {
                let mut email = emails.get(&uid).unwrap().clone();
                let keywords = email.keywords.get_or_insert_default();
                keywords.insert("$flagged".to_owned(), true);
                emails.update(&uid, email);
            });
        });
    let gate = fixture.go_online_with_a_gate_on("Email/get");
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);

    synchronize_during_refresh(&gate, &fixture.inbox, &junk);

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert_eq!(fixture.inbox.uids(), [""; 0]);
    assert!(junk.shows(&uid));
}

/// The message is in the inbox and in Junk, and the account has no trash. Offline, the user
/// deletes it in one folder and expunges it, and then marks it in the other folder, so it
/// goes into the first folder again. That is the last step, so the removal must not go out.
#[test]
fn a_mark_brings_a_message_back_into_the_folder_where_it_was_expunged() {
    let mut wrong = Vec::new();
    for into_junk in [false, true] {
        for copied in [false, true] {
            for marked_online in [false, true] {
                for inbox_first in [false, true] {
                    let fixture = Fixture::start();
                    let uid = fixture.message_in_inbox_and_junk();
                    let (junk, archive) = (fixture.open(JUNK), fixture.open("Archive"));
                    junk.refresh();
                    archive.refresh();
                    let (expunged, marked, target) = match into_junk {
                        true => (&junk, &fixture.inbox, &fixture.junk_id),
                        false => (&fixture.inbox, &junk, &fixture.inbox_id),
                    };
                    fixture.go_offline();
                    if copied {
                        // The row then waits for this copy when the user expunges it.
                        expunged.copy(&uid, &archive);
                    }
                    expunged.expunge(&uid);
                    if marked_online {
                        fixture.go_online();
                    }
                    match into_junk {
                        true => marked.mark_junk(&uid),
                        false => marked.mark_not_junk(&uid),
                    }
                    marked.synchronize().unwrap();
                    if !marked_online {
                        fixture.go_online();
                    }
                    fixture.synchronize_both(&junk, inbox_first);

                    let mut wanted = BTreeSet::from([target.clone()]);
                    if copied {
                        wanted.insert(fixture.archive_id.clone());
                    }
                    let account = fixture.server.account_id();
                    let found = fixture.server.with_account(account, |account| {
                        let email = account.emails.get(&uid)?;
                        Some(email.mailbox_ids.clone()?.into_keys().collect())
                    });
                    if found.as_ref() != Some(&wanted) || !expunged.shows(&uid) {
                        wrong.push(format!(
                            "into junk {into_junk}, copied {copied}, marked online {marked_online}, \
                             inbox first {inbox_first}: {found:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The server refuses the move of "Not Junk" for good. It did not bring the message into the
/// inbox, so the deletion there stays.
#[test]
fn a_refused_mark_does_not_take_a_deletion_back() {
    let fixture = Fixture::start();
    let uid = fixture.message_in_inbox_and_junk();
    let junk = fixture.open(JUNK);
    junk.refresh();
    let deleted = CAMEL_MESSAGE_DELETED;
    fixture.inbox.set_flags(&uid, deleted, deleted);
    junk.mark_not_junk(&uid);
    for _ in 0..2 {
        fixture
            .server
            .fail_next_email_set_update(uid.clone(), "forbidden");
    }
    junk.synchronize().unwrap_err();
    assert!(!fixture.inbox.shows(&uid));
}

/// The network fails for a moment when "Not Junk" goes out. The move waits, so the message
/// comes back into the inbox later, and the deletion there must not destroy it.
#[test]
fn a_mark_that_waits_after_a_failure_takes_the_deletion_back() {
    let fixture = Fixture::start();
    let uid = fixture.message_in_inbox_and_junk();
    let junk = fixture.open(JUNK);
    junk.refresh();
    fixture.go_offline();
    fixture.inbox.expunge(&uid);
    fixture.go_online();
    junk.mark_not_junk(&uid);
    fixture
        .server
        .fail_next_method_with_status("Email/set", 503);
    junk.synchronize().unwrap_err();
    fixture.synchronize_both(&junk, true);

    assert_eq!(fixture.only_message(), uid);
    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
}

/// As above, but the mark is on a row that waits for a move: that move then goes into Junk.
#[test]
fn a_mark_on_a_moved_message_takes_the_deletion_in_junk_back() {
    let fixture = Fixture::start();
    let uid = fixture.message_in_inbox_and_junk();
    let (junk, archive) = (fixture.open(JUNK), fixture.open("Archive"));
    junk.refresh();
    archive.refresh();
    fixture.go_offline();
    junk.expunge(&uid);
    fixture.inbox.drag(&uid, &archive);
    archive.mark_junk(&uid);
    archive.synchronize().unwrap();
    assert!(junk.shows(&uid) && !archive.shows(&uid));

    fixture.go_online();
    fixture.synchronize_both(&junk, false);
    archive.synchronize().unwrap();
    assert_eq!(fixture.only_message(), uid);
    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(junk.shows(&uid));
}

/// The user deletes the message in the inbox while the request of "Not Junk" runs. The
/// deletion is the last step, so it stays.
#[test]
fn a_deletion_during_the_request_of_a_mark_stays() {
    let fixture = Fixture::start();
    let uid = fixture.message_in_inbox_and_junk();
    let junk = fixture.open(JUNK);
    junk.refresh();
    junk.mark_not_junk(&uid);
    let gate = fixture.go_online_with_a_gate();
    std::thread::scope(|scope| {
        let walked = Walked(&junk);
        let walk = scope.spawn(move || walked.synchronize());
        gate.wait_for_start();
        fixture
            .inbox
            .set_flags(&uid, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
        gate.release();
        walk.join().unwrap().unwrap();
    });
    assert!(!fixture.inbox.shows(&uid));
}

/// Offline, the user copies a message out of Junk, and then moves it to the same folder.
/// The copy shows the junk mark, and that mark must not take the message back to Junk.
#[test]
fn a_move_out_of_junk_after_a_copy_to_the_same_folder_stays() {
    for (into_inbox, by_mark) in [(false, false), (true, false), (true, true)] {
        for junk_first in [true, false] {
            let fixture = Fixture::start();
            let uid = fixture.deliver_with(&fixture.junk_id, |seed| seed.keyword("$junk"));
            let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
            junk.refresh();
            let (target, mailbox) = match into_inbox {
                true => (&fixture.inbox, &fixture.inbox_id),
                false => (&projects, &fixture.projects_id),
            };
            fixture.go_offline();
            junk.copy(&uid, target);
            if by_mark {
                junk.mark_not_junk(&uid);
                junk.synchronize().unwrap();
            } else {
                junk.drag(&uid, target);
            }

            fixture.go_online();
            let order = match junk_first {
                true => [&junk, target],
                false => [target, &junk],
            };
            for folder in order {
                folder.synchronize().unwrap();
            }
            target.synchronize().unwrap();

            let case = format!("inbox: {into_inbox}, mark: {by_mark}, junk first: {junk_first}");
            let found = fixture.mailboxes(&uid);
            assert_eq!(found, BTreeSet::from([mailbox.clone()]), "{case}");
            assert!(!fixture.has_keyword(&uid, "$junk"), "{case}");
            fixture.assert_shows_as_good(target, &uid);
        }
    }
}

/// Offline, the user marks a queued copy as junk, and then moves the original to the same
/// folder. The mark is still a wish of the user.
#[test]
fn a_move_after_a_copy_keeps_the_junk_mark_on_the_copy() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
    fixture.go_offline();
    fixture.inbox.copy(&uid, &projects);
    projects.mark_junk(&uid);
    fixture.inbox.drag(&uid, &projects);

    fixture.go_online();
    projects.synchronize().unwrap();
    fixture.synchronize_both(&junk, true);

    fixture.assert_only_in(&uid, &fixture.junk_id);
    assert!(fixture.has_keyword(&uid, "$junk"));
}

/// Online, the user copied a message into Junk. Offline, the user copies it to a second folder,
/// marks that copy as junk, and then takes the message out of Junk. The mark was for the copy,
/// so the original stays in the inbox, or the message goes where the user moves it.
#[test]
fn a_move_out_of_junk_after_a_mark_on_a_copy_leaves_the_original() {
    let mut wrong = Vec::new();
    for into in ["Inbox", "Later", "Trash"] {
        for junk_first in [true, false] {
            let fixture = Fixture::start();
            let account_id = fixture.server.account_id();
            let ids = fixture.server.with_account_mut(account_id, |account| {
                ["Later", "Trash"].map(|name| {
                    let role = (name == "Trash").then_some(role::TRASH);
                    account.create_mailbox(name, role, None)
                })
            });
            fixture.list_folders();
            let uid = fixture.message();
            let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
            fixture.inbox.copy(&uid, &junk);
            junk.refresh();
            let target = fixture.open(into);
            target.refresh();
            fixture.go_offline();
            fixture.inbox.copy(&uid, &projects);
            projects.mark_junk(&uid);
            projects.synchronize().unwrap();
            junk.drag(&uid, &target);

            fixture.go_online();
            for _ in 0..2 {
                fixture.synchronize_both(&junk, !junk_first);
                projects.synchronize().unwrap();
                target.synchronize().unwrap();
            }
            let mut expected = BTreeSet::from([fixture.inbox_id.clone()]);
            match into {
                "Later" => expected.extend([ids[0].clone()]),
                "Trash" => expected.extend([ids[1].clone()]),
                _ => {}
            }
            let found = fixture.mailboxes(&uid);
            if found != expected || fixture.has_keyword(&uid, "$junk") {
                wrong.push(format!("{into}, junk first {junk_first}: {found:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Runs `steps` on one message, the first one online and the others offline, and gives back
/// the message in `fixture`. A step is `(kind, from, to)`: `c` a copy, `m` a move, `j` "Junk"
/// and `n` "Not Junk". Folder 0 is the inbox, 1 is Junk and 2 is Projects.
fn run_steps(fixture: &Fixture, steps: &[(char, usize, usize)], inbox_first: bool) -> Id {
    let uid = fixture.message();
    let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
    let folders = [&fixture.inbox, &junk, &projects];
    for (index, (kind, from, to)) in steps.iter().enumerate() {
        match kind {
            'c' => folders[*from].copy(&uid, folders[*to]),
            'm' => folders[*from].drag(&uid, folders[*to]),
            'j' => folders[*from].mark_junk(&uid),
            _ => folders[*from].mark_not_junk(&uid),
        }
        folders[*from].synchronize().unwrap();
        if index == 0 {
            folders.iter().for_each(|folder| folder.refresh());
            fixture.go_offline();
        }
    }
    fixture.go_online();
    for _ in 0..2 {
        fixture.synchronize_both(&junk, inbox_first);
        projects.synchronize().unwrap();
    }
    uid
}

/// The message is in Junk and in one more folder, and has waiting steps. A mark or a move
/// then ends in the folders that the user sees, in each order of the walks.
#[test]
fn a_mark_beside_waiting_steps_ends_where_the_user_sees_it() {
    const JUNK_MARK: [bool; 2] = [true, false];
    const NOT_JUNK_MARK: [bool; 2] = [false, true];
    // Name, steps, folders at the end, and whether the message has `$junk` and `$notjunk`.
    let cases: [(&str, &[_], &[usize], [bool; 2]); 10] = [
        // The message comes back to Junk after it left it.
        (
            "back by a mark",
            &[('c', 0, 1), ('c', 0, 2), ('m', 1, 0), ('j', 2, 1)],
            &[0, 1],
            JUNK_MARK,
        ),
        (
            "back beside a move",
            &[('c', 0, 1), ('m', 1, 2), ('j', 0, 1), ('m', 2, 0)],
            &[0, 1],
            JUNK_MARK,
        ),
        (
            "back to the same folder",
            &[('c', 0, 1), ('m', 1, 2), ('j', 2, 1)],
            &[0, 1],
            JUNK_MARK,
        ),
        (
            "after Not Junk",
            &[('c', 0, 1), ('m', 0, 2), ('n', 1, 1), ('j', 2, 1)],
            &[0, 1],
            JUNK_MARK,
        ),
        // A filing of a different row still goes into the folder that the mark leaves.
        (
            "two copies",
            &[('c', 0, 1), ('c', 1, 2), ('m', 0, 2), ('j', 2, 1)],
            &[1],
            JUNK_MARK,
        ),
        (
            "a marked row moves",
            &[('c', 0, 1), ('j', 0, 1), ('c', 1, 0), ('m', 0, 2)],
            &[1, 2],
            JUNK_MARK,
        ),
        // "Not Junk" uses the folder that the message came from last.
        (
            "back to the last folder",
            &[('m', 0, 1), ('m', 1, 2), ('m', 2, 1), ('n', 1, 1)],
            &[2],
            NOT_JUNK_MARK,
        ),
        (
            "back to the last folder, by marks",
            &[('j', 0, 1), ('m', 1, 2), ('j', 2, 1), ('n', 1, 1)],
            &[2],
            NOT_JUNK_MARK,
        ),
        // The mark came with a filing that does not take place.
        (
            "a mark of a copy",
            &[
                ('c', 0, 2),
                ('j', 0, 1),
                ('c', 1, 0),
                ('c', 0, 2),
                ('m', 2, 0),
            ],
            &[0, 1],
            JUNK_MARK,
        ),
        (
            "a mark of a chain",
            &[
                ('c', 0, 1),
                ('j', 0, 1),
                ('c', 1, 0),
                ('m', 0, 2),
                ('m', 2, 0),
            ],
            &[0, 1],
            [false, false],
        ),
    ];
    let mut wrong = Vec::new();
    for (name, steps, expected, expected_marks) in cases {
        for inbox_first in [true, false] {
            let fixture = Fixture::start();
            let uid = run_steps(&fixture, steps, inbox_first);
            let ids = [&fixture.inbox_id, &fixture.junk_id, &fixture.projects_id];
            let expected: BTreeSet<Id> = expected.iter().map(|at| ids[*at].clone()).collect();
            let found = fixture.mailboxes(&uid);
            let marks = ["$junk", "$notjunk"].map(|mark| fixture.has_keyword(&uid, mark));
            if found != expected || marks != expected_marks {
                wrong.push(format!(
                    "{name}, inbox first {inbox_first}: {found:?}, $junk and $notjunk {marks:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Offline, the user copies the message out of the inbox. Then the request of the copy or its
/// answer is lost, and the next steps run online. The message ends in the folders that the
/// user sees. The folders are as in [`run_steps`].
#[test]
fn steps_after_a_lost_answer_end_where_the_user_sees_the_message() {
    // Name, folder of the copy, whether the walk of the inbox loses the answer (if not, the
    // first step does), steps, and the folders at the end.
    type Case = (
        &'static str,
        usize,
        bool,
        &'static [(char, usize, usize)],
        &'static [usize],
    );
    let cases: [Case; 5] = [
        (
            "copied again, then moved back",
            1,
            true,
            &[('c', 0, 1), ('m', 1, 0)],
            &[0],
        ),
        (
            "copied again, then moved on",
            1,
            true,
            &[('c', 0, 1), ('m', 1, 2)],
            &[0, 2],
        ),
        (
            "copied again, then Not Junk",
            1,
            true,
            &[('c', 0, 1), ('n', 1, 1)],
            &[0],
        ),
        (
            "Junk, then a move of the original",
            2,
            false,
            &[('j', 2, 1), ('m', 0, 2)],
            &[1, 2],
        ),
        (
            "Junk, then a copy back",
            2,
            false,
            &[('j', 2, 1), ('c', 1, 2)],
            &[0, 1, 2],
        ),
    ];
    let mut wrong = Vec::new();
    for (name, copied_to, walk_first, steps, expected) in cases {
        for (landed, fault) in [(true, Fault::DropResponse), (false, Fault::DropRequest)] {
            for inbox_first in [true, false] {
                let fixture = Fixture::start();
                let _no_push = fixture.server.hold_event_source();
                let uid = fixture.message();
                let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
                let folders = [&fixture.inbox, &junk, &projects];
                folders.iter().for_each(|folder| folder.refresh());
                fixture.go_offline();
                fixture.inbox.copy(&uid, folders[copied_to]);
                fixture
                    .go_online_with_faults()
                    .on_next("Email/set", fault.clone());
                if walk_first {
                    assert!(fixture.inbox.synchronize().is_err(), "{name}: no failure");
                }
                for (index, (kind, from, to)) in steps.iter().enumerate() {
                    if !folders[*from].shows(&uid) {
                        wrong.push(format!("{name}: step {index} has no row"));
                        continue;
                    }
                    match kind {
                        'c' => folders[*from].copy(&uid, folders[*to]),
                        'm' => folders[*from].drag(&uid, folders[*to]),
                        'j' => folders[*from].mark_junk(&uid),
                        _ => folders[*from].mark_not_junk(&uid),
                    }
                    let failed = "jn".contains(*kind) && folders[*from].synchronize().is_err();
                    assert_eq!(failed, !walk_first && index == 0, "{name}: step {index}");
                }
                for _ in 0..2 {
                    fixture.synchronize_both(&junk, inbox_first);
                    projects.synchronize().unwrap();
                }
                let ids = [&fixture.inbox_id, &fixture.junk_id, &fixture.projects_id];
                let expected: BTreeSet<Id> = expected.iter().map(|at| ids[*at].clone()).collect();
                let found = fixture.mailboxes(&uid);
                if found != expected {
                    wrong.push(format!(
                        "{name}, landed {landed}, inbox first {inbox_first}: {found:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The server refuses the queued copy, so the message is not in the folder of the mark. The
/// mark must not move it: the message stays in the inbox only.
#[test]
fn a_mark_on_a_copy_that_the_server_refuses_moves_nothing() {
    let fixture = Fixture::start();
    let uid = fixture.message();
    let (junk, projects) = (fixture.open(JUNK), fixture.open("Projects"));
    fixture.go_offline();
    fixture.inbox.copy(&uid, &projects);
    fixture.go_online();
    // The rows of both folders send the copy.
    for _ in 0..2 {
        fixture
            .server
            .fail_next_email_set_update(uid.clone(), "forbidden");
    }
    projects.mark_junk(&uid);
    projects.synchronize().unwrap_err();
    fixture.inbox.synchronize().unwrap_err();
    assert!(!projects.shows(&uid));
    assert!(!junk.shows(&uid));

    fixture.synchronize_both(&junk, false);
    fixture.assert_only_in(&uid, &fixture.inbox_id);
    assert!(fixture.inbox.shows(&uid));
}

/// The junk move of the message landed, but its answer is lost. Offline, "Not Junk" shows
/// the message in the inbox again. A copy into Junk then goes out before the move back, and
/// the message must still return to the inbox.
#[test]
fn a_copy_into_junk_after_a_lost_answer_and_not_junk_keeps_the_inbox() {
    for by_mark in [true, false] {
        for inbox_first in [true, false] {
            let fixture = Fixture::start();
            let _no_push = fixture.server.hold_event_source();
            let uid = fixture.message();
            let junk = fixture.open(JUNK);
            fixture.go_offline();
            match by_mark {
                true => fixture.inbox.mark_junk(&uid),
                false => fixture.inbox.drag(&uid, &junk),
            }
            fixture.inbox.synchronize().unwrap();
            let faults = fixture.go_online_with_faults();
            faults.on_next("Email/set", Fault::DropResponse);
            fixture.inbox.synchronize().unwrap_err();
            fixture.assert_only_in(&uid, &fixture.junk_id);

            fixture.go_offline();
            junk.mark_not_junk(&uid);
            junk.synchronize().unwrap();
            fixture.go_online();
            fixture.inbox.copy(&uid, &junk);
            for _ in 0..2 {
                fixture.synchronize_both(&junk, inbox_first);
            }

            let expected = BTreeSet::from([fixture.inbox_id.clone(), fixture.junk_id.clone()]);
            let found = fixture.mailboxes(&uid);
            assert_eq!(found, expected, "mark {by_mark}, inbox first {inbox_first}");
            assert!(fixture.inbox.shows(&uid) && junk.shows(&uid));
        }
    }
}
