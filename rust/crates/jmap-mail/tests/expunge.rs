// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `expunge_sync`: the vfunc that carries out the user's deletions.
//!
//! Until now, nothing has acted on `CAMEL_MESSAGE_DELETED`. This flag belongs
//! to Camel: `jmap-mail-sync`'s `MessageFlags` has always noted that JMAP has
//! no deleted keyword. Pressing Delete in Evolution marks a row and reaches no
//! server. [`crate::synchronize`] deliberately produces no keyword change for
//! it. This vfunc is where the mark is finally read.
//!
//! ## What "expunge" means here
//!
//! Camel's vfunc asks a *folder* to get rid of its messages marked deleted.
//! `jmap-mail-sync`'s `expunge_message` decides between the two writes this
//! can mean: destroy, for a message whose last mailbox is this one, or
//! `mailboxIds/<this>: null`, for a message the user also filed elsewhere.
//! This file decides everything around that choice: which rows go on the work
//! list, what happens to a row whose message is gone, and what the folder
//! announces.
//!
//! An account with a `trash` mailbox follows IMAPX with a real trash. A delete
//! outside the trash moves the message into the trash, and only the trash
//! destroys. The `with_trash` tests examine that model.
//!
//! ## The rows go now, not at the next listing
//!
//! This follows the same rule [`crate::transfer`] applies to a move, for the
//! same reason. A refresh would reach the same result, but "the next refresh"
//! runs on a timer. Until it fires, the message list would keep offering a
//! message that is gone. So a row whose message left is removed and announced
//! at once, and the announcement redraws a window that is already open.
//!
//! ## Two ways in
//!
//! `camel_folder_expunge_sync` is one way in: Evolution's "Expunge" and
//! "Empty Trash" commands call it. The other is
//! `camel_folder_synchronize_sync` with its `expunge` argument set, which
//! Evolution calls when a folder closes and the account is configured to
//! expunge on exit. Both end in the same walk.
//! [`synchronising_with_expunge_gets_rid_of_the_deleted_rows_too`] tests the
//! second path. Before this increment, that argument was ignored: honest while
//! nothing could act on it, but a silent no-op now.

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::process::Command;
use std::ptr;

use common::Account;
use common::array::StringArray;
use common::signals::{self, Context, close, emissions, watch};
use common::sync_against;
use eds_sys::compat::{summary_dup_uids, summary_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_FLAGGED, CamelFolder, CamelFolderClass,
    camel_folder_expunge_sync, camel_folder_get_folder_summary, camel_folder_get_message_count,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_summary_save,
    camel_folder_synchronize_sync, camel_folder_transfer_messages_to_sync,
    camel_message_info_get_flags, camel_message_info_get_folder_flagged,
    camel_message_info_set_flags,
};
use gio_sys::{G_IO_ERROR_CANCELLED, g_cancellable_cancel, g_cancellable_new, g_io_error_quark};
use glib_sys::{GError, GFALSE, GTRUE};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::store::JmapStore;
use jmap_mail::summary::clear_summary_state;
use jmap_mail_sync::{KeywordChange, Keywords, MailSync};
use jmap_mock::{EmailSeed, EventSourceHold, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultTransport};

/// The two messages the fixture seeds into the inbox, in order.
const MESSAGES: [(&str, &str, &str, &str, &str); 2] = [
    (
        "Bob",
        "bob@example.com",
        "Lunch?",
        "One o'clock.",
        "2026-01-15T09:30:00Z",
    ),
    (
        "Carla",
        "carla@example.com",
        "The invoice",
        "Attached, as promised.",
        "2026-01-15T11:05:00Z",
    ),
];

/// One connected account with a listed inbox and an unopened archive. Every
/// expunge test in this file starts from this state.
struct Fixture {
    server: MockServer,
    /// Held but not read. The folder below borrows its store from this
    /// account. A dropped account leaves the folder pointing at nothing.
    _account: Account,
    inbox: *mut CamelFolder,
    inbox_id: Id,
    archive_id: Id,
    /// The mailbox with the `trash` role, if the account has one.
    trash_id: Option<Id>,
    uids: Vec<Id>,
}

impl Fixture {
    /// An account with no trash mailbox: an expunge destroys.
    fn start() -> Self {
        Self::seeded(false, MockServer::builder())
    }

    /// An account with a `trash` role mailbox: a delete moves into it.
    fn with_trash() -> Self {
        Self::seeded(true, MockServer::builder())
    }

    fn seeded(with_trash: bool, server: MockServerBuilder) -> Self {
        let server = server.start();
        let account_id = server.account_id();
        let (inbox_id, archive_id, trash_id, uids) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let inbox_id = account.seed_mailbox("Inbox", Some(role::INBOX));
            let archive_id = account.seed_mailbox("Archive", None);
            let trash_id = with_trash.then(|| account.seed_mailbox("Trash", Some(role::TRASH)));
            let uids = MESSAGES
                .iter()
                .map(|(name, address, subject, body, received_at)| {
                    account.seed_email(EmailSeed::new(
                        inbox_id.clone(),
                        (*name, *address),
                        subject,
                        body,
                        received_at,
                    ))
                })
                .collect();
            (inbox_id, archive_id, trash_id, uids)
        };

        let account = Account::open();
        let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
        common::connect_and_wait_for_push(&account, &server, MailSync::new(client, account_id));

        let inbox = open(&account, "Inbox");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is writable
        // and currently NULL.
        unsafe {
            assert_ne!(
                camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
                GFALSE,
                "the inbox would not refresh"
            );
        }

        Self {
            server,
            _account: account,
            inbox,
            inbox_id,
            archive_id,
            trash_id,
            uids,
        }
    }

    fn inbox_id(&self) -> &Id {
        &self.inbox_id
    }

    fn trash_id(&self) -> &Id {
        self.trash_id.as_ref().expect("a fixture with a trash")
    }

    /// Seeds one more message straight into the trash, the way another client
    /// or a move by drag puts it there. Nothing marks it deleted.
    fn seed_into_trash(&self, subject: &str) -> Id {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_email(EmailSeed::new(
            self.trash_id().clone(),
            ("Dora", "dora@example.com"),
            subject,
            "Old news.",
            "2026-01-14T08:00:00Z",
        ))
    }

    /// The same fixture, with the inbox watched from here on. This first
    /// pumps away the setup's own emission, for the reason `common::signals`
    /// gives.
    fn watched(self, context: &Context) -> Self {
        emissions(context);
        watch(self.inbox);
        self
    }

    fn uid(&self) -> &Id {
        &self.uids[0]
    }

    fn second(&self) -> &Id {
        &self.uids[1]
    }

    /// Marks a row the way Evolution's Delete key does.
    fn mark_deleted(&self, uid: &Id) {
        mark_deleted_in(self.inbox, uid);
    }

    /// Destroys a message on the server, as another client does.
    fn destroy_elsewhere(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account
            .emails
            .transaction(|transaction| assert!(transaction.destroy(uid)));
    }

    /// Calls the vfunc through Camel's own wrapper. Evolution's "Expunge"
    /// command calls this wrapper.
    fn expunge(&self) -> Expunged {
        expunge_of(self.inbox)
    }

    /// The other way in: a synchronisation asked to expunge.
    fn synchronize(&self, expunge: bool) -> Expunged {
        synchronize_of(self.inbox, expunge)
    }

    /// How many rows the folder is left offering.
    fn rows(&self) -> u32 {
        rows_of(self.inbox)
    }

    /// Opens and lists the trash folder, the folder of "Empty Trash".
    fn open_trash(&self) -> Opened {
        let trash = Opened(open(&self._account, "Trash"));
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is writable
        // and currently NULL.
        unsafe {
            assert_ne!(
                camel_folder_refresh_info_sync(trash.0, ptr::null_mut(), &mut error),
                GFALSE,
                "the trash would not refresh"
            );
        }
        trash
    }

    /// Whether the account still holds the message at all.
    fn holds(&self, uid: &Id) -> bool {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&account_id)
            .unwrap()
            .emails
            .get(uid)
            .is_some()
    }

    /// Which mailboxes the server has the message in now.
    fn mailboxes_on_server(&self, uid: &Id) -> BTreeMap<Id, bool> {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        account
            .emails
            .get(uid)
            .expect("the seeded message")
            .mailbox_ids
            .clone()
            .unwrap_or_default()
    }

    /// Files a message into a second mailbox behind the folder's back, the way
    /// another client would.
    fn also_file_into_archive(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mut email = account.emails.get(uid).expect("the seeded message").clone();
        let mut mailboxes = email.mailbox_ids.take().unwrap_or_default();
        mailboxes.insert(self.archive_id.clone(), true);
        email.mailbox_ids = Some(mailboxes);
        account
            .emails
            .transaction(|transaction| transaction.update(uid, email));
    }

    fn is_starred_on_server(&self, uid: &Id) -> bool {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let keywords = account.emails.get(uid).unwrap().keywords.clone();
        keywords.unwrap_or_default().contains_key("$flagged")
    }

    /// Files a message into the inbox and the trash, as another client does.
    fn file_into_both(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mut email = account.emails.get(uid).expect("the seeded message").clone();
        let both = [&self.inbox_id, self.trash_id()].map(|id| (id.clone(), true));
        email.mailbox_ids = Some(BTreeMap::from(both));
        account
            .emails
            .transaction(|transaction| transaction.update(uid, email));
    }

    /// Moves a message into the archive, as another client does.
    fn file_only_into_archive(&self, uid: &Id) {
        self.file_only_into(uid, &self.archive_id);
    }

    /// Moves a message into `mailbox`, as another client does.
    fn file_only_into(&self, uid: &Id, mailbox: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mut email = account.emails.get(uid).expect("the seeded message").clone();
        email.mailbox_ids = Some(BTreeMap::from([(mailbox.clone(), true)]));
        account
            .emails
            .transaction(|transaction| transaction.update(uid, email));
    }

    /// Marks a message as important, as another client does.
    fn flag_elsewhere(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mut email = account.emails.get(uid).expect("the seeded message").clone();
        email.keywords = Some([("$flagged".to_string(), true)].into());
        account
            .emails
            .transaction(|transaction| transaction.update(uid, email));
    }

    /// Gives the message a `false` `mailboxIds` value, which RFC 8621 §4.1.1
    /// forbids. The write for this one message then fails.
    fn break_message(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mut email = account.emails.get(uid).expect("the seeded message").clone();
        let mut mailboxes = email.mailbox_ids.take().unwrap_or_default();
        mailboxes.insert(self.archive_id.clone(), false);
        email.mailbox_ids = Some(mailboxes);
        account
            .emails
            .transaction(|transaction| transaction.update(uid, email));
    }

    /// Installs a new connection. The store then forgets its folder listing,
    /// and the next walk lists the mailboxes again. Waits for the refresh of
    /// the open inbox that the first connect of the new push stream gives.
    fn reconnect(&self) {
        let changes = common::calls_of(&self.server, "Email/changes");
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        self._account
            .connect(MailSync::new(client, self.server.account_id()));
        common::wait_for_calls(&self.server, "Email/changes", changes + 1);
    }

    /// Installs a new connection whose push stream opens after the release.
    fn connect_without_push(&self) -> EventSourceHold {
        let hold = self.server.hold_event_source();
        self._account.connect(sync_against(&self.server));
        hold
    }

    /// Adds a mailbox without a name. A listing of the account then fails.
    fn break_listing(&self) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_mailbox("", None);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the reference `camel_store_get_folder_sync` handed over.
        unsafe { g_object_unref(self.inbox.cast()) };
    }
}

/// A folder reference that this test owns and releases on drop.
struct Opened(*mut CamelFolder);

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: the reference `camel_store_get_folder_sync` handed over.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

fn mark_deleted_in(folder: *mut CamelFolder, uid: &Id) {
    let uid = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live summary of a listed folder, a NUL-terminated uid it holds
    // a row for, and a reference this releases.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the summary has no row for {uid:?}");
        camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
        g_object_unref(info.cast());
    }
}

fn expunge_of(folder: *mut CamelFolder) -> Expunged {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours and an out-parameter that is writable and
    // currently NULL.
    let ok = unsafe { camel_folder_expunge_sync(folder, ptr::null_mut(), &mut error) };
    Expunged::new(ok, error)
}

fn synchronize_of(folder: *mut CamelFolder, expunge: bool) -> Expunged {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: as above.
    let ok = unsafe {
        camel_folder_synchronize_sync(
            folder,
            glib_sys::gboolean::from(expunge),
            ptr::null_mut(),
            &mut error,
        )
    };
    Expunged::new(ok, error)
}

fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    let refreshed = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    assert_ne!(refreshed, GFALSE, "the folder would not refresh");
}

/// Writes the summary to disk.
fn save_summary(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: as above. The folder has a summary for all of its life.
    let saved =
        unsafe { camel_folder_summary_save(camel_folder_get_folder_summary(folder), &mut error) };
    assert_ne!(saved, GFALSE, "the summary would not save");
}

/// The uids of the rows in the folder.
fn listed(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder of ours. The caller of `summary_dup_uids` owns the
    // array, and each slot is a NUL-terminated string.
    unsafe {
        let rows = summary_dup_uids(camel_folder_get_folder_summary(folder));
        let uids = (0..(*rows).len)
            .map(|index| {
                let uid = (*rows).pdata.add(index as usize).read();
                CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
            })
            .collect();
        summary_free_uids(rows);
        uids
    }
}

fn rows_of(folder: *mut CamelFolder) -> u32 {
    // SAFETY: a live folder with a summary on it.
    unsafe { camel_folder_get_message_count(folder) as u32 }
}

/// What one call to the vfunc answered.
struct Expunged {
    ok: bool,
    error: *mut GError,
}

impl Expunged {
    fn new(ok: glib_sys::gboolean, error: *mut GError) -> Self {
        Self {
            ok: ok != GFALSE,
            error,
        }
    }

    fn expect_ok(&self) {
        assert!(self.ok, "the expunge failed: {}", self.message());
        assert!(self.error.is_null(), "a success left an error behind");
    }

    fn message(&self) -> String {
        if self.error.is_null() {
            return "(no error was set)".to_owned();
        }
        // SAFETY: a GError this owns; the message is a string it owns.
        unsafe { std::ffi::CStr::from_ptr((*self.error).message) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Expunged {
    fn drop(&mut self) {
        if !self.error.is_null() {
            // SAFETY: the out-parameter's GError, owned here.
            unsafe { glib_sys::g_error_free(self.error) };
        }
    }
}

/// The folder at `path`, or `None` if it does not open.
fn try_open(account: &Account, path: &str) -> Option<*mut CamelFolder> {
    let path = CString::new(path).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path, and an out-parameter
    // that is writable and currently NULL. This function owns the error.
    let folder = unsafe {
        let folder = eds_sys::camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        );
        glib_sys::g_clear_error(&mut error);
        folder
    };
    (!folder.is_null()).then_some(folder)
}

fn open(account: &Account, path: &str) -> *mut CamelFolder {
    try_open(account, path).expect("the folder would not open")
}

#[test]
fn a_message_this_mailbox_is_the_last_home_of_is_destroyed() {
    // The ordinary delete-then-expunge path. The mark Camel puts on the row
    // becomes an `Email/set` destroy, because the inbox is the only mailbox
    // naming the message.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();

    assert!(
        !fixture.holds(fixture.uid()),
        "the expunged message should be gone from the account"
    );
    assert!(
        fixture.holds(fixture.second()),
        "a message nobody deleted must survive the expunge beside it"
    );
}

#[test]
fn an_expunged_row_leaves_the_folder_at_once() {
    // Not at the next listing. The message list the user is viewing was drawn
    // from these rows. A list that keeps offering a message the user just
    // destroyed is wrong until the refresh timer fires.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();

    assert_eq!(
        fixture.rows(),
        1,
        "the folder should be left holding only the message that was not deleted"
    );
}

#[test]
fn an_expunge_announces_the_rows_it_took_away() {
    // The expunge announces the removed rows once, in one emission. This is
    // what redraws a window already open. The row count alone only affects
    // what the next listing would draw from.
    let context = Context::push();
    let fixture = Fixture::start().watched(&context);
    fixture.mark_deleted(fixture.uid());
    fixture.mark_deleted(fixture.second());

    fixture.expunge().expect_ok();

    let announced = emissions(&context);
    assert_eq!(announced.len(), 1, "one emission for the whole expunge");
    let mut removed = announced[0].removed.clone();
    removed.sort();
    let mut expected = vec![
        fixture.uid().as_str().to_owned(),
        fixture.second().as_str().to_owned(),
    ];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(announced[0].added.is_empty());
    assert!(announced[0].changed.is_empty());
}

#[test]
fn an_expunge_with_nothing_marked_deleted_announces_nothing() {
    // Makes no request either. Evolution synchronises a folder every time it
    // closes one, so the common case must be free.
    let context = Context::push();
    let fixture = Fixture::start().watched(&context);
    let writes = common::calls_of(&fixture.server, "Email/set");

    fixture.expunge().expect_ok();

    assert_eq!(common::calls_of(&fixture.server, "Email/set"), writes);
    assert!(emissions(&context).is_empty());
    assert_eq!(fixture.rows(), 2);
    assert!(fixture.holds(fixture.uid()));
}

#[test]
fn a_message_filed_elsewhere_too_only_leaves_this_mailbox() {
    // The decision `jmap-mail-sync` makes, seen from the folder. The user's
    // copy in another folder survives an expunge of the inbox. The row still
    // goes, because the message has left *this* mailbox.
    let fixture = Fixture::start();
    fixture.also_file_into_archive(fixture.uid());
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();

    assert!(
        fixture.holds(fixture.uid()),
        "a message the user also filed elsewhere must survive"
    );
    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .keys()
            .collect::<Vec<_>>(),
        vec![&fixture.archive_id],
        "only the expunged mailbox should have been taken off the message"
    );
    assert_eq!(fixture.rows(), 1, "the row leaves this folder either way");
}

#[test]
fn a_message_another_client_destroyed_takes_its_row_with_it() {
    // Not a failure. A uid in a summary is a claim about the last listing. A
    // message that is already gone is a message the expunge wanted gone. An
    // error here would alert the user about a message that does not exist.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());
    fixture.destroy_elsewhere(fixture.uid());

    fixture.expunge().expect_ok();

    assert_eq!(
        fixture.rows(),
        1,
        "the row of a message that is already gone should go too"
    );
}

/// A server can answer `notFound` for a message that it still lists. The next
/// refresh then brings the row back.
#[test]
fn a_row_that_a_notfound_answer_expunged_comes_back_at_the_next_refresh() {
    let server = MockServer::builder().email_update_always_not_found();
    let fixture = Fixture::seeded(true, server);
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();
    assert_eq!(fixture.rows(), 1);

    refresh(fixture.inbox);
    assert!(
        listed(fixture.inbox).contains(&fixture.uid().to_string()),
        "the server still lists the message, but its row stayed away"
    );
}

/// The same, with a kill after the expunge. A copy of the directory is what
/// the disk holds at the kill.
#[test]
fn a_row_that_a_notfound_answer_expunged_comes_back_after_a_kill() {
    let server = MockServer::builder().email_update_always_not_found();
    let fixture = Fixture::seeded(true, server);
    save_summary(fixture.inbox);
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();
    let mut killed = fixture._account.directory().into_os_string();
    killed.push("-killed");
    let killed = PathBuf::from(killed);
    let _ = std::fs::remove_dir_all(&killed);
    let copied = Command::new("cp")
        .arg("-a")
        .arg(fixture._account.directory())
        .arg(&killed)
        .status()
        .expect("cp starts");
    assert!(copied.success());

    let restarted = Account::open_at(killed);
    let client = Client::connect(fixture.server.origin(), Credentials::none()).expect("connected");
    restarted.connect(MailSync::new(client, fixture.server.account_id()));
    let inbox = Opened(open(&restarted, "Inbox"));
    refresh(inbox.0);
    assert!(
        listed(inbox.0).contains(&fixture.uid().to_string()),
        "the server still lists the message, but its row stayed away"
    );
}

/// The expunge took the state of the folder. A start with no connection must
/// still show the rows that are on disk.
#[test]
fn a_folder_opens_offline_after_a_notfound_answer_to_an_expunge() {
    let fixture = Fixture::start();
    save_summary(fixture.inbox);
    fixture.destroy_elsewhere(fixture.uid());
    fixture.mark_deleted(fixture.uid());
    fixture.expunge().expect_ok();
    save_summary(fixture.inbox);

    let restarted = Account::open_at(fixture._account.directory());
    restarted.set_online(false);
    let inbox = Opened(open(&restarted, "Inbox"));
    assert_eq!(listed(inbox.0), [fixture.second().to_string()]);
}

/// The same when the expunge took the last message: the folder is known, and it
/// is empty.
#[test]
fn an_empty_folder_opens_offline_after_a_notfound_answer_to_an_expunge() {
    let fixture = Fixture::start();
    save_summary(fixture.inbox);
    for uid in &fixture.uids {
        fixture.destroy_elsewhere(uid);
        fixture.mark_deleted(uid);
    }
    fixture.expunge().expect_ok();
    save_summary(fixture.inbox);

    let restarted = Account::open_at(fixture._account.directory());
    restarted.set_online(false);
    let inbox = Opened(open(&restarted, "Inbox"));
    assert_eq!(listed(inbox.0), Vec::<String>::new());
}

/// A folder that never listed must not look empty, also when an open with a
/// connection failed before.
#[test]
fn a_folder_that_never_listed_does_not_open_offline() {
    let fixture = Fixture::start();
    fixture
        .server
        .fail_next_method_with_status("Email/query", 400);
    let opened = try_open(&fixture._account, "Archive").map(Opened);
    assert!(opened.is_none(), "the listing failed");

    let restarted = Account::open_at(fixture._account.directory());
    restarted.set_online(false);
    let opened = try_open(&restarted, "Archive").map(Opened);
    assert!(opened.is_none(), "it shows an empty folder");
}

/// The same with a connection, and a server that refuses the listing. The
/// folder still has no state, so the next refresh lists it in full.
#[test]
fn a_folder_opens_after_a_notfound_answer_when_the_server_refuses_the_listing() {
    let fixture = Fixture::start();
    save_summary(fixture.inbox);
    fixture.destroy_elsewhere(fixture.uid());
    fixture.mark_deleted(fixture.uid());
    fixture.expunge().expect_ok();
    save_summary(fixture.inbox);

    let restarted = Account::open_at(fixture._account.directory());
    restarted.connect(common::sync_against(&fixture.server));
    fixture
        .server
        .fail_next_method_with_status("Email/query", 400);
    let inbox = Opened(open(&restarted, "Inbox"));
    assert_eq!(listed(inbox.0), [fixture.second().to_string()]);

    let listings = common::calls_of(&fixture.server, "Email/query");
    refresh(inbox.0);
    assert_eq!(listed(inbox.0), [fixture.second().to_string()]);
    assert!(common::calls_of(&fixture.server, "Email/query") > listings);
}

#[test]
fn a_row_nobody_deleted_is_left_where_it_is() {
    // The deleted flag is the whole work list. An expunge must leave alone a
    // folder full of mail the user read but did not delete.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.second());

    fixture.expunge().expect_ok();

    assert!(fixture.holds(fixture.uid()));
    assert!(!fixture.holds(fixture.second()));
    assert_eq!(fixture.rows(), 1);
}

#[test]
fn synchronising_with_expunge_gets_rid_of_the_deleted_rows_too() {
    // The second way in. Evolution calls `synchronize_sync` with this argument
    // set when a folder closes and the account expunges on exit. Before this
    // increment the argument was ignored, honest while nothing acted on it.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());

    fixture.synchronize(true).expect_ok();

    assert!(!fixture.holds(fixture.uid()));
    assert_eq!(fixture.rows(), 1);
}

#[test]
fn synchronising_without_expunge_leaves_the_deleted_rows_alone() {
    // The argument is read, not assumed. On an account with no trash, a
    // synchronisation not asked to expunge must leave the mark where it was,
    // because the user can still undelete the message.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());

    fixture.synchronize(false).expect_ok();

    assert!(
        fixture.holds(fixture.uid()),
        "a plain synchronisation must not destroy anything"
    );
    assert_eq!(fixture.rows(), 2);
}

#[test]
fn a_refused_removal_fails_a_synchronisation_with_expunge() {
    // Evolution closes the folder and reads the result. A success would tell
    // it that the deleted message is gone, but the server still has it.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());
    fixture.break_message(fixture.uid());

    let answered = fixture.synchronize(true);

    assert!(!answered.ok, "a refused removal was reported as done");
    assert!(!answered.error.is_null(), "a failure with no error set");
    assert!(fixture.holds(fixture.uid()));
    assert_eq!(fixture.rows(), 2, "the marked row stays for the next try");
}

#[test]
fn a_refused_move_into_the_trash_fails_a_synchronisation() {
    // The same for the move into the trash of a plain synchronisation.
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    fixture.break_message(fixture.uid());

    let answered = fixture.synchronize(false);

    assert!(!answered.ok, "a refused move was reported as done");
    assert!(!answered.error.is_null(), "a failure with no error set");
    assert!(
        !fixture
            .mailboxes_on_server(fixture.uid())
            .contains_key(fixture.trash_id()),
        "the server moved the message after all"
    );
    assert_eq!(fixture.rows(), 2, "the marked row stays for the next try");
}

/// The two messages show again. One error cannot tell the user both reasons.
#[test]
fn two_refused_removals_give_both_reasons() {
    let context = Context::push();
    let fixture = Fixture::with_trash();
    signals::watch_alerts(fixture._account.store);
    fixture.mark_deleted(fixture.uid());
    fixture.mark_deleted(fixture.second());
    for (uid, reason) in [
        (fixture.uid(), "forbidden"),
        (fixture.second(), "invalidProperties"),
    ] {
        fixture
            .server
            .fail_next_email_set_update(uid.clone(), reason);
    }

    let answered = fixture.synchronize(false);

    let mut told = signals::alerts(&context);
    told.push(answered.message());
    for reason in ["forbidden", "invalidProperties"] {
        let count = told.iter().filter(|text| text.contains(reason)).count();
        assert_eq!(count, 1, "{reason} in {told:?}");
    }
}

/// No retry lands such a removal. The message shows again, and the folder
/// synchronises again.
#[test]
fn a_move_into_the_trash_that_the_server_refuses_for_good_is_undone() {
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    fixture.mark_deleted(fixture.second());
    fixture
        .server
        .fail_next_email_set_update(fixture.uid().clone(), "forbidden");

    let answered = fixture.synchronize(false);

    assert!(!answered.ok, "a refused move was reported as done");
    let message = answered.message();
    assert!(message.contains("forbidden"), "{message}");
    assert_eq!(listed(fixture.inbox), [fixture.uid().as_str()]);
    assert!(!is_deleted_in(fixture.inbox, fixture.uid()));
    let writes = common::calls_of(&fixture.server, "Email/set");
    fixture.synchronize(false).expect_ok();
    assert_eq!(common::calls_of(&fixture.server, "Email/set"), writes);
}

#[test]
fn a_destroy_that_the_server_refuses_for_good_is_undone() {
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());
    fixture
        .server
        .fail_next_email_set_destroy(fixture.uid().clone(), "forbidden");

    let answered = fixture.expunge();

    assert!(!answered.ok, "a refused destroy was reported as done");
    assert!(!is_deleted_in(fixture.inbox, fixture.uid()));
    fixture.expunge().expect_ok();
    assert!(fixture.holds(fixture.uid()), "the user did not ask again");
}

#[test]
fn a_removal_that_the_server_can_take_later_stays() {
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    fixture
        .server
        .fail_next_email_set_update(fixture.uid().clone(), "rateLimit");

    let answered = fixture.synchronize(false);

    assert!(!answered.ok, "a refused move was reported as done");
    assert!(is_deleted_in(fixture.inbox, fixture.uid()));
    fixture.synchronize(false).expect_ok();
    assert_eq!(fixture.rows(), 1, "the retry moved the message");
}

/// A refresh reports no refusal, so it must not undo the removal silently.
#[test]
fn a_refresh_leaves_a_refused_empty_trash_to_the_synchronisation() {
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    // A refresh of the new push stream would remove the message first.
    let hold = fixture.connect_without_push();
    let refuse = || {
        fixture
            .server
            .fail_next_email_set_destroy(old.clone(), "forbidden");
    };

    refuse();
    refresh(trash.0);
    assert!(is_deleted_in(trash.0, &old), "undone with no report");

    refuse();
    let answered = synchronize_of(trash.0, false);
    assert!(!answered.ok, "the user must know about the refusal");
    assert!(!is_deleted_in(trash.0, &old));
    synchronize_of(trash.0, false).expect_ok();
    assert!(fixture.holds(&old));
    hold.release();
}

#[test]
fn expunging_a_folder_of_a_store_that_is_not_connected_succeeds_locally() {
    // ROADMAP item 176(b): an offline Expunge or Empty Trash must not fail
    // outright, the same as a keyword change left for a later synchronise.
    // The row stays marked deleted and in the folder; only the server write
    // is deferred, so nothing here claims a removal that did not happen.
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let inbox_id = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX))
    };
    let uid = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_email(EmailSeed::new(
            inbox_id,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ))
    };

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let inbox = open(&account, "Inbox");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours and a writable out-parameter.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
            GFALSE
        );
    }
    let uid_c = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live summary with a row for the listed message.
    unsafe {
        let summary = camel_folder_get_folder_summary(inbox);
        let info = camel_folder_summary_get(summary, uid_c.as_ptr());
        camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED);
        g_object_unref(info.cast());
    }
    assert!(account.jmap().drop_connection());

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: as above.
    let ok = unsafe { camel_folder_expunge_sync(inbox, ptr::null_mut(), &mut error) };
    let answered = Expunged::new(ok, error);
    answered.expect_ok();

    assert_eq!(
        rows_of(inbox),
        1,
        "the row must stay in the folder while offline: removal happens \
         only after a server write confirms it"
    );
    // SAFETY: a live summary with a row for the listed message.
    unsafe {
        let summary = camel_folder_get_folder_summary(inbox);
        let info = camel_folder_summary_get(summary, uid_c.as_ptr());
        assert_ne!(
            camel_message_info_get_flags(info) & CAMEL_MESSAGE_DELETED,
            0,
            "the row must stay marked deleted so a later call finds it again"
        );
        g_object_unref(info.cast());
    }
    {
        let state = server.state();
        let state = state.lock().unwrap();
        assert!(
            state
                .account(&account_id)
                .unwrap()
                .emails
                .get(&uid)
                .is_some(),
            "a disconnected store must not have reached the server"
        );
    }
    // SAFETY: the reference `camel_store_get_folder_sync` handed over.
    unsafe { g_object_unref(inbox.cast()) };
}

/// Whether the row is marked deleted, so that the message list hides it.
fn is_deleted_in(folder: *mut CamelFolder, uid: &Id) -> bool {
    let uid = CString::new(uid.as_str()).unwrap();
    // SAFETY: a live summary with a row for the uid, and a reference that this
    // releases.
    unsafe {
        let info = camel_folder_summary_get(camel_folder_get_folder_summary(folder), uid.as_ptr());
        assert!(!info.is_null(), "the summary has no row for {uid:?}");
        let flags = camel_message_info_get_flags(info);
        g_object_unref(info.cast());
        flags & CAMEL_MESSAGE_DELETED != 0
    }
}

fn undelete_in(folder: *mut CamelFolder, uid: &Id) {
    set_flags_in(folder, uid, CAMEL_MESSAGE_DELETED, 0);
}

fn set_flags_in(folder: *mut CamelFolder, uid: &Id, mask: u32, set: u32) {
    let uid = CString::new(uid.as_str()).unwrap();
    // SAFETY: as above.
    unsafe {
        let info = camel_folder_summary_get(camel_folder_get_folder_summary(folder), uid.as_ptr());
        camel_message_info_set_flags(info, mask, set);
        g_object_unref(info.cast());
    }
}

#[test]
fn a_trash_emptied_offline_is_emptied_on_the_server_later() {
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    let older = fixture.seed_into_trash("Older news");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());

    expunge_of(trash.0).expect_ok();

    assert!(is_deleted_in(trash.0, &old), "the user sees an empty trash");
    assert!(is_deleted_in(trash.0, &older));
    assert!(fixture.holds(&old));
    let later = fixture.seed_into_trash("Not seen by the user");

    fixture.reconnect();
    synchronize_of(trash.0, false).expect_ok();

    assert!(!fixture.holds(&old), "Empty Trash was lost");
    assert!(!fixture.holds(&older), "Empty Trash was lost");
    assert!(
        fixture.holds(&later),
        "the user did not remove this message"
    );
}

#[test]
fn a_trash_emptied_offline_and_closed_is_emptied_at_its_next_refresh() {
    // "Empty Trash" opens the trash only for the call. No synchronisation
    // walks a closed folder after the reconnect.
    let context = Context::push();
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    let trash = fixture.open_trash();
    save_summary(trash.0);
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    close(&context, trash.0);
    std::mem::forget(trash);
    fixture.reconnect();
    assert!(fixture.holds(&old));

    let trash = fixture.open_trash();

    assert!(!fixture.holds(&old), "Empty Trash was lost");
    assert_eq!(rows_of(trash.0), 0);
}

#[test]
fn an_offline_expunge_with_no_trash_mailbox_goes_out_later() {
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());
    assert!(fixture._account.jmap().drop_connection());
    fixture.expunge().expect_ok();
    fixture.reconnect();
    fixture.mark_deleted(fixture.second());

    fixture.synchronize(false).expect_ok();

    assert!(!fixture.holds(fixture.uid()), "the expunge was lost");
    assert!(
        fixture.holds(fixture.second()),
        "a delete with no expunge destroys nothing"
    );
}

#[test]
fn an_offline_expunge_outside_the_trash_never_destroys() {
    // The user expected to find the message in the trash. The mailbox loses
    // its `trash` role before the reconnect.
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    assert!(fixture._account.jmap().drop_connection());
    fixture.expunge().expect_ok();
    {
        let account_id = fixture.server.account_id();
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.mailboxes.transaction(|mailboxes| {
            let mut trash = mailboxes.get(fixture.trash_id()).unwrap().clone();
            trash.role = None;
            assert!(mailboxes.update(fixture.trash_id(), trash));
        });
    }
    fixture.reconnect();

    fixture.synchronize(false).expect_ok();

    assert!(fixture.holds(fixture.uid()));
}

#[test]
fn an_undelete_takes_an_offline_empty_trash_back() {
    let fixture = Fixture::with_trash();
    let kept = fixture.seed_into_trash("Kept");
    let deleted_again = fixture.seed_into_trash("Deleted again");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    undelete_in(trash.0, &kept);
    undelete_in(trash.0, &deleted_again);
    mark_deleted_in(trash.0, &deleted_again);
    fixture.reconnect();

    synchronize_of(trash.0, false).expect_ok();
    refresh(trash.0);

    assert!(fixture.holds(&kept));
    assert!(
        fixture.holds(&deleted_again),
        "a delete after the undelete is no request to empty the trash"
    );
}

#[test]
fn a_move_out_of_a_trash_emptied_offline_wins() {
    let fixture = Fixture::with_trash();
    let rescued = fixture.seed_into_trash("Rescued");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    let uids = StringArray::of(&[rescued.as_str()]);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of ours, a uid array that outlives the call,
    // no out-parameter for the new uids, and a writable error that is NULL.
    let queued = unsafe {
        camel_folder_transfer_messages_to_sync(
            trash.0,
            uids.as_ptr(),
            fixture.inbox,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        )
    };
    Expunged::new(queued, error).expect_ok();
    fixture.reconnect();

    synchronize_of(trash.0, false).expect_ok();
    synchronize_of(fixture.inbox, false).expect_ok();
    refresh(fixture.inbox);

    assert_eq!(
        fixture
            .mailboxes_on_server(&rescued)
            .keys()
            .collect::<Vec<_>>(),
        vec![fixture.inbox_id()],
    );
}

#[test]
fn an_offline_empty_trash_keeps_a_message_that_another_client_rescued() {
    let fixture = Fixture::with_trash();
    let rescued = fixture.seed_into_trash("Rescued");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    fixture.file_only_into_archive(&rescued);
    fixture.reconnect();

    synchronize_of(trash.0, false).expect_ok();

    assert_eq!(
        fixture
            .mailboxes_on_server(&rescued)
            .keys()
            .collect::<Vec<_>>(),
        vec![&fixture.archive_id],
    );
}

#[test]
fn a_message_rescued_and_deleted_again_survives_an_offline_empty_trash() {
    let calls: [fn(*mut CamelFolder); 3] = [
        refresh,
        |trash| synchronize_of(trash, false).expect_ok(),
        |trash| synchronize_of(trash, true).expect_ok(),
    ];
    for call in calls {
        let fixture = Fixture::with_trash();
        let again = fixture.seed_into_trash("Deleted again");
        let old = fixture.seed_into_trash("Old news");
        let trash = fixture.open_trash();
        assert!(fixture._account.jmap().drop_connection());
        expunge_of(trash.0).expect_ok();
        // Another client takes the message out of the trash, and deletes it later.
        fixture.file_only_into_archive(&again);
        fixture.file_only_into(&again, fixture.trash_id());
        fixture.reconnect();

        call(trash.0);

        assert!(fixture.holds(&again), "the second delete destroyed it");
        assert!(!is_deleted_in(trash.0, &again), "the row does not show");
        assert!(!fixture.holds(&old), "Empty Trash was lost");
    }
}

/// Sends a flag of this client, as the walk of an open folder does.
fn flag_online(folder: *mut CamelFolder, uid: &Id) {
    set_flags_in(folder, uid, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FLAGGED);
    synchronize_of(folder, false).expect_ok();
}

#[test]
fn a_flag_sent_before_the_offline_time_does_not_stop_an_offline_empty_trash() {
    let fixture = Fixture::with_trash();
    let read = fixture.seed_into_trash("Read, then removed");
    let trash = fixture.open_trash();
    // No push, so that no refresh sees the change of this client.
    let hold = fixture.connect_without_push();
    flag_online(trash.0, &read);
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    hold.release();
    fixture.reconnect();

    refresh(trash.0);

    assert!(!fixture.holds(&read), "Empty Trash was lost");
}

/// The connection can break and come back with no refresh of the trash.
#[test]
fn a_flag_sent_over_an_earlier_connection_does_not_stop_an_offline_empty_trash() {
    let fixture = Fixture::with_trash();
    let read = fixture.seed_into_trash("Read, then removed");
    let trash = fixture.open_trash();
    let first = fixture.connect_without_push();
    flag_online(trash.0, &read);
    let second = fixture.connect_without_push();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    first.release();
    second.release();
    fixture.reconnect();

    refresh(trash.0);

    assert!(!fixture.holds(&read), "Empty Trash was lost");
}

#[test]
fn a_rescue_after_a_change_of_this_client_survives_an_offline_empty_trash() {
    let fixture = Fixture::with_trash();
    let again = fixture.seed_into_trash("Deleted again");
    let trash = fixture.open_trash();
    let hold = fixture.connect_without_push();
    flag_online(trash.0, &again);
    fixture.file_only_into_archive(&again);
    fixture.file_only_into(&again, fixture.trash_id());
    flag_online(fixture.inbox, fixture.uid());
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    hold.release();
    fixture.reconnect();

    refresh(trash.0);

    assert!(fixture.holds(&again), "the second delete destroyed it");
    assert!(!is_deleted_in(trash.0, &again), "the row does not show");
}

/// The user deletes the message from its other mailbox after "Empty Trash".
/// That delete only asks for the trash.
#[test]
fn a_change_of_this_client_after_an_offline_empty_trash_keeps_the_message() {
    let fixture = Fixture::with_trash();
    let shared = fixture.seed_into_trash("In two mailboxes");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    let _hold = fixture.connect_without_push();
    let flagged = Keywords::from_iter(["$flagged".to_string()]);
    let change = KeywordChange::between(&Keywords::default(), &flagged);
    let store = fixture._account.jmap();
    store
        .set_keywords(&shared, &change, None)
        .expect("a change of this client");

    refresh(trash.0);

    assert!(fixture.holds(&shared));
}

/// The question about the changes fails, and the listing after it works.
#[test]
fn a_rescued_message_survives_an_empty_trash_whose_first_try_fails() {
    let fixture = Fixture::with_trash();
    let again = fixture.seed_into_trash("Deleted again");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    expunge_of(trash.0).expect_ok();
    fixture.file_only_into_archive(&again);
    fixture.file_only_into(&again, fixture.trash_id());
    let _hold = fixture.connect_without_push();
    fixture
        .server
        .fail_next_method_with_status("Email/changes", 503);
    refresh(trash.0);

    refresh(trash.0);

    assert!(fixture.holds(&again), "the second delete destroyed it");
    assert!(!is_deleted_in(trash.0, &again), "the row does not show");
}

#[test]
fn a_flag_set_offline_does_not_stop_an_offline_empty_trash() {
    let fixture = Fixture::with_trash();
    let read = fixture.seed_into_trash("Read, then removed");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    set_flags_in(trash.0, &read, CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FLAGGED);
    expunge_of(trash.0).expect_ok();
    fixture.reconnect();

    refresh(trash.0);

    assert!(!fixture.holds(&read), "Empty Trash was lost");
}

#[test]
fn an_offline_empty_trash_destroys_nothing_when_the_changes_are_unknown() {
    let context = Context::push();
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    // SAFETY: the live summary of a live folder.
    unsafe { clear_summary_state(camel_folder_get_folder_summary(trash.0)) };
    expunge_of(trash.0).expect_ok();
    synchronize_of(trash.0, false).expect_ok();
    assert!(is_deleted_in(trash.0, &old), "offline, the request stays");
    emissions(&context);
    watch(trash.0);
    fixture.reconnect();

    synchronize_of(trash.0, false).expect_ok();

    assert!(fixture.holds(&old));
    assert!(!is_deleted_in(trash.0, &old), "the row does not show");
    let told = emissions(&context);
    assert!(
        told.iter().any(|told| told.changed == [old.as_str()]),
        "an open message list does not show the row again"
    );
}

#[test]
fn a_deleted_message_moves_into_the_trash_on_expunge() {
    // IMAPX with a real trash does the same. The trash is the one place where
    // the user expects to find a deleted message again.
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();

    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .keys()
            .collect::<Vec<_>>(),
        vec![fixture.trash_id()],
        "an expunge outside the trash must keep the message in the trash"
    );
    assert_eq!(fixture.rows(), 1, "the row leaves the inbox at once");
}

#[test]
fn a_deleted_message_moves_into_the_trash_on_synchronize() {
    // IMAPX moves a deleted message to its real trash in the write of the flag
    // changes. Thus every other client sees the delete, not only this one.
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());

    fixture.synchronize(false).expect_ok();

    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .keys()
            .collect::<Vec<_>>(),
        vec![fixture.trash_id()],
    );
    assert_eq!(fixture.rows(), 1);
    assert!(fixture.holds(fixture.second()));
}

#[test]
fn a_deleted_message_also_filed_elsewhere_leaves_only_this_mailbox() {
    // The copy in the archive is the place of the message now. It does not
    // also go to the trash.
    let fixture = Fixture::with_trash();
    fixture.also_file_into_archive(fixture.uid());
    fixture.mark_deleted(fixture.uid());

    fixture.expunge().expect_ok();

    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .keys()
            .collect::<Vec<_>>(),
        vec![&fixture.archive_id],
    );
}

#[test]
fn expunging_the_trash_removes_every_message_in_it() {
    // "Empty Trash" is a plain expunge of the trash folder, and nothing in the
    // trash carries the deleted mark. IMAPX marks every row of its real trash
    // before the expunge for the same reason.
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    let older = fixture.seed_into_trash("Older news");
    let trash = fixture.open_trash();
    assert_eq!(rows_of(trash.0), 2);

    expunge_of(trash.0).expect_ok();

    assert!(!fixture.holds(&old), "an emptied trash keeps nothing");
    assert!(!fixture.holds(&older), "an emptied trash keeps nothing");
    assert_eq!(rows_of(trash.0), 0);
    assert!(
        fixture.holds(fixture.uid()),
        "mail outside the trash is not touched"
    );
}

#[test]
fn an_emptied_trash_keeps_a_message_whose_move_out_of_it_waits() {
    // The user moves a message out of the trash while offline, and empties
    // the trash after the reconnect but before the queued move is sent.
    let fixture = Fixture::with_trash();
    let rescued = fixture.seed_into_trash("Rescued");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    let uids = StringArray::of(&[rescued.as_str()]);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of ours, a uid array that outlives the call,
    // no out-parameter for the new uids, and a writable error that is NULL.
    let queued = unsafe {
        camel_folder_transfer_messages_to_sync(
            trash.0,
            uids.as_ptr(),
            fixture.inbox,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        )
    };
    Expunged::new(queued, error).expect_ok();
    fixture.reconnect();

    expunge_of(trash.0).expect_ok();

    assert!(
        fixture.holds(&rescued),
        "Empty Trash destroyed a message whose move out of the trash still waits"
    );
    synchronize_of(trash.0, false).expect_ok();
    assert_eq!(
        fixture
            .mailboxes_on_server(&rescued)
            .keys()
            .collect::<Vec<_>>(),
        vec![fixture.inbox_id()],
        "the queued move did not land after the emptied trash"
    );
}

/// Offline, the user moves a message into the trash and copies it out again.
/// Only the row of the copy knows of it. Then the inbox sends the move.
/// Gives back the trash and the archive.
fn copied_out_of_the_trash(fixture: &Fixture) -> [Opened; 2] {
    let trash = fixture.open_trash();
    let archive = Opened(open(&fixture._account, "Archive"));
    assert!(fixture._account.jmap().drop_connection());
    let uids = StringArray::of(&[fixture.uid().as_str()]);
    for (from, to, moves) in [
        (fixture.inbox, trash.0, GTRUE),
        (trash.0, archive.0, GFALSE),
    ] {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders of ours, a uid array that outlives the call,
        // no out-parameter for the new uids, and a writable error that is NULL.
        let queued = unsafe {
            camel_folder_transfer_messages_to_sync(
                from,
                uids.as_ptr(),
                to,
                moves,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            )
        };
        Expunged::new(queued, error).expect_ok();
    }
    fixture.reconnect();
    synchronize_of(fixture.inbox, false).expect_ok();
    [trash, archive]
}

#[test]
fn an_emptied_trash_keeps_a_message_whose_copy_out_of_it_waits() {
    let fixture = Fixture::with_trash();
    let [trash, archive] = copied_out_of_the_trash(&fixture);

    expunge_of(trash.0).expect_ok();

    assert!(
        fixture.holds(fixture.uid()),
        "Empty Trash destroyed a message whose copy out of the trash still waits"
    );
    assert_eq!(rows_of(trash.0), 0, "the trash is not empty");
    synchronize_of(archive.0, false).expect_ok();
    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    assert_eq!(mailboxes.keys().collect::<Vec<_>>(), [&fixture.archive_id]);
    assert_eq!(rows_of(archive.0), 1);
}

/// The server fails while the queued copy goes out. The message then stays in
/// the trash too, and the next try lands the copy and empties the trash.
#[test]
fn an_emptied_trash_waits_when_a_copy_out_of_it_does_not_land() {
    let fixture = Fixture::with_trash();
    let [trash, archive] = copied_out_of_the_trash(&fixture);

    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);
    assert!(!expunge_of(trash.0).ok, "a failed copy was not reported");
    assert!(fixture.holds(fixture.uid()), "the message is destroyed");
    assert_eq!(rows_of(trash.0), 1, "the row left the trash");

    expunge_of(trash.0).expect_ok();
    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    assert_eq!(mailboxes.keys().collect::<Vec<_>>(), [&fixture.archive_id]);
    assert_eq!([rows_of(trash.0), rows_of(archive.0)], [0, 1]);
}

/// The trash and the inbox have the message. Offline, the user moves or copies it from the
/// inbox into the trash too, and empties the trash. What waits must not put it back.
/// A move after "Empty Trash" keeps the message in the trash.
#[test]
fn an_emptied_trash_stays_empty_when_a_filing_into_it_waits() {
    let mut wrong = Vec::new();
    for steps in [
        ["file", "reconnect", "empty"],
        ["file", "empty", "reconnect"],
        ["empty", "file", "reconnect"],
    ] {
        for (moves, inbox_first) in [(true, false), (true, true), (false, false), (false, true)] {
            let fixture = Fixture::with_trash();
            let _no_push = fixture.server.hold_event_source();
            let message = fixture.seed_into_trash("In two folders");
            fixture.file_into_both(&message);
            let trash = fixture.open_trash();
            refresh(fixture.inbox);
            assert!(fixture._account.jmap().drop_connection());
            for step in steps {
                match step {
                    "file" => file(fixture.inbox, trash.0, &message, moves),
                    "empty" => expunge_of(trash.0).expect_ok(),
                    _ => fixture._account.connect(sync_against(&fixture.server)),
                }
            }
            let walks = match inbox_first {
                true => [fixture.inbox, trash.0, trash.0],
                false => [trash.0, fixture.inbox, trash.0],
            };
            for folder in walks {
                synchronize_of(folder, false).expect_ok();
            }

            let found = fixture.holds(&message).then(|| {
                let mailboxes = fixture.mailboxes_on_server(&message);
                mailboxes.into_keys().collect::<Vec<_>>()
            });
            // The move of the inbox reaches the server after an offline "Empty Trash". Thus the
            // message is not destroyed, and its row shows again.
            let shows = steps[1] == "file" || (steps[1] == "empty" && inbox_first && moves);
            let mut expected = Vec::new();
            if !moves {
                expected.push(fixture.inbox_id().clone());
            }
            if shows {
                expected.push(fixture.trash_id().clone());
            }
            let expected = Some(expected).filter(|expected| !expected.is_empty());
            let row = listed(trash.0).contains(&message.to_string());
            let visible = row && !is_deleted_in(trash.0, &message);
            if found != expected || visible != shows {
                wrong.push(format!(
                    "{steps:?}, moves {moves}, inbox first {inbox_first}: {found:?}, not \
                     {expected:?}, visible {visible}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The server fails while the waiting move into the trash goes out. The message then stays,
/// and the next "Empty Trash" removes it.
#[test]
fn an_emptied_trash_waits_when_a_move_into_it_does_not_land() {
    let fixture = Fixture::with_trash();
    let _no_push = fixture.server.hold_event_source();
    let message = fixture.seed_into_trash("In two folders");
    fixture.file_into_both(&message);
    let trash = fixture.open_trash();
    refresh(fixture.inbox);
    assert!(fixture._account.jmap().drop_connection());
    file(fixture.inbox, trash.0, &message, true);
    fixture._account.connect(sync_against(&fixture.server));

    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);
    assert!(!expunge_of(trash.0).ok, "a failed move was not reported");
    assert_eq!(fixture.mailboxes_on_server(&message).len(), 2);
    assert!(listed(trash.0).contains(&message.to_string()));

    expunge_of(trash.0).expect_ok();
    synchronize_of(fixture.inbox, false).expect_ok();
    assert!(!fixture.holds(&message), "the message is back");
    assert!(!listed(fixture.inbox).contains(&message.to_string()));
}

/// The account has no trash. Offline, the user moves a message into a folder that has it
/// already, and deletes it there after the reconnect. The waiting move must not keep it.
#[test]
fn a_deletion_with_no_trash_is_not_undone_by_a_move_that_waits() {
    for step in ["expunge", "synchronize"] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.also_file_into_archive(fixture.uid());
        let archive = Opened(open(&fixture._account, "Archive"));
        refresh(archive.0);
        assert!(fixture._account.jmap().drop_connection());
        file(fixture.inbox, archive.0, fixture.uid(), true);
        fixture._account.connect(sync_against(&fixture.server));

        mark_deleted_in(archive.0, fixture.uid());
        match step {
            "expunge" => expunge_of(archive.0).expect_ok(),
            _ => synchronize_of(archive.0, true).expect_ok(),
        }
        synchronize_of(fixture.inbox, false).expect_ok();

        assert!(!fixture.holds(fixture.uid()), "{step}: the message is back");
        assert_eq!([rows_of(archive.0), rows_of(fixture.inbox)], [0, 1]);
    }
}

/// The user stars a message, deletes it and expunges the folder at once, so no synchronisation
/// ran before. The star goes with the message into the trash.
#[test]
fn an_expunge_sends_a_star_before_the_message_moves_into_the_trash() {
    let fixture = Fixture::with_trash();
    let _no_push = fixture.server.hold_event_source();
    let marks = CAMEL_MESSAGE_FLAGGED | CAMEL_MESSAGE_DELETED;
    for uid in [fixture.uid(), fixture.second()] {
        set_flags_in(fixture.inbox, uid, marks, marks);
    }
    let before = common::calls_of(&fixture.server, "Email/set");
    fixture.expunge().expect_ok();
    for uid in [fixture.uid(), fixture.second()] {
        assert_eq!(
            fixture.mailboxes_on_server(uid),
            BTreeMap::from([(fixture.trash_id().clone(), true)])
        );
        assert!(fixture.is_starred_on_server(uid));
    }
    assert_eq!(fixture.rows(), 0);
    // One request for all stars, and one for all moves.
    let sent = common::calls_of(&fixture.server, "Email/set") - before;
    assert_eq!(sent, 2);
}

/// The server cannot take the star now. The message then stays, because its row is the only
/// record of the star.
#[test]
fn a_message_with_a_star_that_did_not_land_does_not_move_into_the_trash_yet() {
    for step in ["expunge", "synchronize"] {
        let fixture = Fixture::with_trash();
        let _no_push = fixture.server.hold_event_source();
        let marks = CAMEL_MESSAGE_FLAGGED | CAMEL_MESSAGE_DELETED;
        set_flags_in(fixture.inbox, fixture.uid(), marks, marks);
        mark_deleted_in(fixture.inbox, fixture.second());
        // The synchronisation tries the star first, and then the removal does.
        let tries = if step == "expunge" { 1 } else { 2 };
        for _ in 0..tries {
            fixture
                .server
                .fail_next_method_with_status("Email/set", 503);
        }
        let done = match step {
            "expunge" => fixture.expunge(),
            _ => fixture.synchronize(false),
        };
        assert!(!done.ok, "{step}: the failure was not reported");
        let in_trash = |uid| {
            let mailboxes = fixture.mailboxes_on_server(uid);
            mailboxes.contains_key(fixture.trash_id())
        };
        assert!(!in_trash(fixture.uid()), "{step}");
        assert!(in_trash(fixture.second()), "{step}");
        assert!(is_deleted_in(fixture.inbox, fixture.uid()), "{step}");

        fixture.synchronize(false).expect_ok();
        assert!(in_trash(fixture.uid()), "{step}");
        assert!(fixture.is_starred_on_server(fixture.uid()), "{step}");
        assert_eq!(fixture.rows(), 0, "{step}");
    }
}

/// The server refuses the star for good. The user gets the reason, and the message moves.
#[test]
fn a_refused_star_does_not_keep_a_message_out_of_the_trash() {
    let fixture = Fixture::with_trash();
    let _no_push = fixture.server.hold_event_source();
    let marks = CAMEL_MESSAGE_FLAGGED | CAMEL_MESSAGE_DELETED;
    set_flags_in(fixture.inbox, fixture.uid(), marks, marks);
    fixture
        .server
        .fail_next_email_set_update(fixture.uid().clone(), "forbidden");
    let done = fixture.expunge();
    assert!(!done.ok, "the refusal was not reported");
    assert!(
        done.message().contains("forbidden"),
        "got {}",
        done.message()
    );
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.trash_id().clone(), true)])
    );
    assert!(!fixture.is_starred_on_server(fixture.uid()));
}

/// Without a connection, an "Expunge" leaves the mark that tells that the row waits.
#[test]
fn an_offline_expunge_keeps_the_mark_of_a_deleted_row() {
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    assert!(fixture._account.jmap().drop_connection());
    fixture.expunge().expect_ok();
    let uid = CString::new(fixture.uid().as_str()).unwrap();
    // SAFETY: a live summary with a row for the uid, and a reference that this releases.
    unsafe {
        let summary = camel_folder_get_folder_summary(fixture.inbox);
        let row = camel_folder_summary_get(summary, uid.as_ptr());
        assert_ne!(camel_message_info_get_folder_flagged(row), GFALSE);
        g_object_unref(row.cast());
    }
}

/// Moves or copies one message, as a drag of the user does.
fn file(from: *mut CamelFolder, to: *mut CamelFolder, uid: &Id, moves: bool) {
    file_all(from, to, &[uid], moves).expect_ok();
}

fn file_all(from: *mut CamelFolder, to: *mut CamelFolder, uids: &[&Id], moves: bool) -> Expunged {
    let uids: Vec<&str> = uids.iter().map(|uid| uid.as_str()).collect();
    let uids = StringArray::of(&uids);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of ours, a uid array that outlives the call,
    // no out-parameter for the new uids, and a writable error that is NULL.
    let moved = unsafe {
        camel_folder_transfer_messages_to_sync(
            from,
            uids.as_ptr(),
            to,
            if moves { GTRUE } else { GFALSE },
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        )
    };
    Expunged::new(moved, error)
}

#[test]
fn a_trashed_message_also_filed_elsewhere_survives_an_emptied_trash() {
    // The destroy decision stays per message: a message in a second mailbox
    // only leaves the trash.
    let fixture = Fixture::with_trash();
    let old = fixture.seed_into_trash("Old news");
    fixture.also_file_into_archive(&old);
    let trash = fixture.open_trash();

    expunge_of(trash.0).expect_ok();

    assert_eq!(
        fixture.mailboxes_on_server(&old).keys().collect::<Vec<_>>(),
        vec![&fixture.archive_id],
    );
}

#[test]
fn closing_the_trash_with_expunge_removes_only_the_deleted_rows() {
    // A synchronisation with expunge runs on every close of a folder when the
    // account expunges on exit. On the trash, that must not mean "empty it":
    // IMAPX expunges only the marked messages there.
    let fixture = Fixture::with_trash();
    let kept = fixture.seed_into_trash("Keep me");
    let gone = fixture.seed_into_trash("Remove me");
    let trash = fixture.open_trash();
    mark_deleted_in(trash.0, &gone);

    synchronize_of(trash.0, true).expect_ok();

    assert!(fixture.holds(&kept));
    assert!(!fixture.holds(&gone));
    assert_eq!(rows_of(trash.0), 1);
}

#[test]
fn closing_the_trash_without_expunge_destroys_nothing() {
    // Inside the trash, a delete is a request to destroy. Only an expunge
    // carries it out, so the user can still undelete.
    let fixture = Fixture::with_trash();
    let marked = fixture.seed_into_trash("Marked");
    let trash = fixture.open_trash();
    mark_deleted_in(trash.0, &marked);

    synchronize_of(trash.0, false).expect_ok();

    assert!(fixture.holds(&marked));
    assert_eq!(rows_of(trash.0), 1);
}

#[test]
fn a_failed_listing_destroys_nothing() {
    // The walk needs the listing to find the trash. A failed listing is an
    // error, not "no trash": a destroy in its place loses the message.
    let fixture = Fixture::with_trash();
    fixture.mark_deleted(fixture.uid());
    fixture.reconnect();
    fixture.break_listing();

    let answered = fixture.expunge();

    assert!(!answered.ok, "an expunge without a listing claimed success");
    assert!(!answered.error.is_null(), "a failure with no error set");
    assert!(fixture.holds(fixture.uid()), "the message was destroyed");
    assert_eq!(fixture.rows(), 2, "the marked row stays for the next try");
}

#[test]
fn one_failed_message_does_not_stop_the_others() {
    // The walk tries each marked row and reports the failure at the end. Run
    // once with each message as the failing one, so the order of the rows in
    // the summary does not matter.
    for broken in 0..2 {
        let fixture = Fixture::start();
        let (bad, good) = (&fixture.uids[broken], &fixture.uids[1 - broken]);
        fixture.mark_deleted(bad);
        fixture.mark_deleted(good);
        fixture.break_message(bad);

        let answered = fixture.expunge();

        assert!(!answered.ok, "a failed message was reported as expunged");
        assert!(!answered.error.is_null(), "a failure with no error set");
        assert!(!fixture.holds(good), "the walk stopped at the failure");
        assert!(fixture.holds(bad));
        assert_eq!(fixture.rows(), 1, "only the row of the failure stays");
    }
}

#[test]
fn of_two_failures_the_first_is_reported() {
    // Both messages fail. The error names the row that the walk reached first,
    // which is the first uid of the summary.
    let fixture = Fixture::start();
    for uid in &fixture.uids {
        fixture.mark_deleted(uid);
        fixture.break_message(uid);
    }
    // SAFETY: a live summary of a listed folder. The array is freed below
    // with the matching function.
    let first = unsafe {
        let rows = summary_dup_uids(camel_folder_get_folder_summary(fixture.inbox));
        let uid = std::ffi::CStr::from_ptr((*rows).pdata.read().cast())
            .to_string_lossy()
            .into_owned();
        summary_free_uids(rows);
        uid
    };
    let last = fixture
        .uids
        .iter()
        .find(|uid| uid.as_str() != first)
        .expect("two messages");

    let answered = fixture.expunge();

    assert!(!answered.ok);
    let message = answered.message();
    assert!(message.contains(&first), "not the first failure: {message}");
    assert!(
        !message.contains(last.as_str()),
        "the last failure: {message}"
    );
}

#[test]
fn a_synchronisation_with_nothing_deleted_makes_no_request() {
    // Evolution synchronises every folder it closes. With no listing held,
    // a walk that went on would list the account each time.
    let fixture = Fixture::with_trash();
    fixture.reconnect();
    let before = fixture.server.api_requests();

    fixture.synchronize(false).expect_ok();
    fixture.synchronize(true).expect_ok();

    assert_eq!(fixture.server.api_requests(), before);
}

/// ROADMAP item 179(d): `Email/get` and `Email/set` are method calls under
/// one `accountId`, so expunging a message of a
/// [`jmap_mail_sync::FolderTree::merge_shared`] mailbox must reach that
/// mailbox's own account, not the account this store otherwise addresses.
///
/// This goes through [`JmapStore::expunge_message`] directly, not the
/// `expunge_sync` vfunc: the vfunc needs a prior Camel summary listing of
/// the shared folder, and [`JmapStore::messages`] (the listing behind
/// `refresh_info_sync`) does not yet resolve the owning account either,
/// a separate, unclaimed gap (`JmapStore::search` has the same one). This
/// test is scoped to the write `expunge_message` makes, the same way
/// `manage.rs`'s `connected()`/`held()` pair reaches `JmapStore` directly.
#[test]
fn expunge_message_destroys_in_the_shared_mailboxs_owning_account() {
    let server = MockServer::builder().start();

    let shared_account_id = Id::new("agent-shared-owner");
    let (shared_inbox_id, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        let uid = sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (inbox, uid)
    };

    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    store
        .expunge_message(&shared_uid, &shared_inbox_id, Some(&shared_account_id))
        .expect("the expunge to reach the shared mailbox's own account");

    let state = server.state();
    let state = state.lock().unwrap();
    assert!(
        !state
            .account(&shared_account_id)
            .unwrap()
            .emails
            .contains(&shared_uid),
        "the message must be destroyed in the shared mailbox's own account"
    );
}

/// ROADMAP item 179(d): trashing a message of a
/// [`jmap_mail_sync::FolderTree::merge_shared`] mailbox must write into that
/// mailbox's own account, not the account this store otherwise addresses,
/// the same reason [`expunge_message_destroys_in_the_shared_mailboxs_owning_account`]
/// gives for the expunge write. This goes through [`JmapStore::trash_message`]
/// directly, for the same reason that test does.
#[test]
fn trash_message_moves_into_the_shared_mailboxs_own_trash() {
    let server = MockServer::builder().start();

    let shared_account_id = Id::new("agent-shared-owner");
    let (shared_inbox_id, shared_trash_id, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        let trash = sharer.seed_mailbox("Trash", None);
        let uid = sharer.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (inbox, trash, uid)
    };

    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    store
        .trash_message(
            &shared_uid,
            &shared_inbox_id,
            &shared_trash_id,
            Some(&shared_account_id),
        )
        .expect("the trash to reach the shared mailbox's own account");

    let state = server.state();
    let state = state.lock().unwrap();
    let mailboxes = state
        .account(&shared_account_id)
        .unwrap()
        .emails
        .get(&shared_uid)
        .unwrap()
        .mailbox_ids
        .clone()
        .unwrap_or_default();
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&shared_trash_id],
        "the message must move into the shared mailbox's own trash"
    );
}

/// The id collision: a shared mailbox can have the same mailbox id as a
/// mailbox of the store's own account. `JmapStore::expunge_message` must use
/// the owner the caller gives it, not look the mailbox id up in the merged
/// tree (`FolderTree::owning_account`), because that lookup finds the
/// store's own folder first and answers `None` for it, which then destroys
/// against the wrong account. Mirrors `search_owning_account.rs`'s own
/// collision test.
#[test]
fn a_shared_mailboxs_expunge_reaches_its_own_account_when_the_mailbox_ids_collide() {
    let server = MockServer::builder().start();
    let shared_account_id = Id::new("agent-shared-owner");
    let (mailbox_id, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state
            .account_mut(&server.account_id())
            .expect("the mock's own account");
        let own_mailbox_id = own.seed_mailbox("Inbox", None);

        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let shared_mailbox_id = sharer.seed_mailbox("Projects", None);
        assert_eq!(
            own_mailbox_id, shared_mailbox_id,
            "the two accounts must number their mailboxes from the same id"
        );
        let uid = sharer.seed_email(EmailSeed::new(
            shared_mailbox_id.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (shared_mailbox_id, uid)
    };

    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    store
        .expunge_message(&shared_uid, &mailbox_id, Some(&shared_account_id))
        .expect("the expunge to reach the shared mailbox's own account despite the id collision");

    let state = server.state();
    let state = state.lock().unwrap();
    assert!(
        !state
            .account(&shared_account_id)
            .unwrap()
            .emails
            .contains(&shared_uid),
        "the message must be destroyed in the shared mailbox's own account"
    );
}

/// The same id collision, for a keyword write: a flag set in a shared
/// mailbox must land on the owner's message, not on this account's own
/// message that has the same id.
#[test]
fn a_shared_mailboxs_keyword_write_reaches_its_own_account_when_the_ids_collide() {
    let server = MockServer::builder().start();
    let shared_account_id = Id::new("agent-shared-owner");
    let (own_uid, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let seed = |mailbox: Id| {
            EmailSeed::new(
                mailbox,
                ("Bob", "bob@example.com"),
                "Lunch?",
                "One o'clock.",
                "2026-01-15T09:30:00Z",
            )
        };
        let own = state
            .account_mut(&server.account_id())
            .expect("the mock's own account");
        let own_mailbox = own.seed_mailbox("Inbox", None);
        let own_uid = own.seed_email(seed(own_mailbox));
        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let shared_mailbox = sharer.seed_mailbox("Projects", None);
        let shared_uid = sharer.seed_email(seed(shared_mailbox));
        assert_eq!(
            own_uid, shared_uid,
            "the two accounts must number their emails alike"
        );
        (own_uid, shared_uid)
    };

    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));
    let flagged = Keywords::from_iter(["$flagged".to_string()]);
    let change = KeywordChange::between(&Keywords::default(), &flagged);
    store
        .set_keywords(&shared_uid, &change, Some(&shared_account_id))
        .expect("the keyword write to reach the shared mailbox's own account");

    let state = server.state();
    let state = state.lock().unwrap();
    let flagged_in = |account: &Id, uid: &Id| {
        state
            .account(account)
            .unwrap()
            .emails
            .get(uid)
            .and_then(|e| e.keywords.clone())
            .is_some_and(|k| k.contains_key("$flagged"))
    };
    assert!(
        flagged_in(&shared_account_id, &shared_uid),
        "the owner's message must be flagged"
    );
    assert!(
        !flagged_in(&server.account_id(), &own_uid),
        "this account's own message must stay unflagged"
    );
}

/// The same id collision as above, for `JmapStore::trash_message`.
#[test]
fn a_shared_mailboxs_trash_reaches_its_own_account_when_the_mailbox_ids_collide() {
    let server = MockServer::builder().start();
    let shared_account_id = Id::new("agent-shared-owner");
    let (mailbox_id, shared_trash_id, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state
            .account_mut(&server.account_id())
            .expect("the mock's own account");
        let own_mailbox_id = own.seed_mailbox("Inbox", None);

        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let shared_mailbox_id = sharer.seed_mailbox("Projects", None);
        assert_eq!(
            own_mailbox_id, shared_mailbox_id,
            "the two accounts must number their mailboxes from the same id"
        );
        let trash = sharer.seed_mailbox("Trash", None);
        let uid = sharer.seed_email(EmailSeed::new(
            shared_mailbox_id.clone(),
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (shared_mailbox_id, trash, uid)
    };

    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    store
        .trash_message(
            &shared_uid,
            &mailbox_id,
            &shared_trash_id,
            Some(&shared_account_id),
        )
        .expect("the trash to reach the shared mailbox's own account despite the id collision");

    let state = server.state();
    let state = state.lock().unwrap();
    let mailboxes = state
        .account(&shared_account_id)
        .unwrap()
        .emails
        .get(&shared_uid)
        .unwrap()
        .mailbox_ids
        .clone()
        .unwrap_or_default();
    assert_eq!(
        mailboxes.keys().collect::<Vec<_>>(),
        vec![&shared_trash_id],
        "the message must move into the shared mailbox's own trash despite the id collision"
    );
}

#[test]
fn an_expunge_the_user_stopped_destroys_nothing() {
    // The vfunc itself, not Camel's wrapper: the wrapper tests the cancellable
    // before the vfunc runs, so it would hide a vfunc that ignores the stop.
    let fixture = Fixture::start();
    fixture.mark_deleted(fixture.uid());
    let mut error: *mut GError = ptr::null_mut();

    // SAFETY: referencing the class runs `class_init`, which installs the
    // vfunc. The folder is an instance of that class. The cancellable is live
    // until the unref below, and `error` is writable and currently NULL.
    let ok = unsafe {
        let stopped = g_cancellable_new();
        g_cancellable_cancel(stopped);
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class).expunge_sync.expect("an expunge vfunc");
        let ok = vfunc(fixture.inbox, stopped, &mut error);
        g_type_class_unref(class.cast());
        g_object_unref(stopped.cast());
        ok
    };
    let answered = Expunged::new(ok, error);

    assert!(!answered.ok, "a stopped expunge claimed success");
    // SAFETY: a failure sets a live GError, checked non-NULL first.
    unsafe {
        assert!(!answered.error.is_null(), "a failure with no error set");
        assert_eq!((*answered.error).domain, g_io_error_quark());
        assert_eq!((*answered.error).code, G_IO_ERROR_CANCELLED);
    }
    assert!(
        fixture.holds(fixture.uid()),
        "a stopped expunge destroyed mail"
    );
    assert_eq!(fixture.rows(), 2);
}

/// The move can come before the first refresh after the reconnect. It takes
/// the removal back, so the flag set offline must go with the message.
#[test]
fn a_move_after_the_reconnect_keeps_the_flag_of_a_removed_message() {
    let fixture = Fixture::with_trash();
    let rescued = fixture.seed_into_trash("Rescued");
    let trash = fixture.open_trash();
    assert!(fixture._account.jmap().drop_connection());
    set_flags_in(
        trash.0,
        &rescued,
        CAMEL_MESSAGE_FLAGGED,
        CAMEL_MESSAGE_FLAGGED,
    );
    expunge_of(trash.0).expect_ok();
    // A refresh of the new push stream would remove the message first.
    let hold = fixture.connect_without_push();
    let uids = StringArray::of(&[rescued.as_str()]);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of ours, a uid array that outlives the call,
    // no out-parameter for the new uids, and a writable error that is NULL.
    let moved = unsafe {
        camel_folder_transfer_messages_to_sync(
            trash.0,
            uids.as_ptr(),
            fixture.inbox,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        )
    };
    Expunged::new(moved, error).expect_ok();

    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let email = account.emails.get(&rescued).expect("the moved message");
    let keywords = email.keywords.as_ref();
    assert!(
        keywords.is_some_and(|keywords| keywords.contains_key("$flagged")),
        "the flag was lost"
    );
    drop(state);
    hold.release();
}

/// What happens between the offline "Expunge" and the walks, in [`expunged_while_it_waits`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum Between {
    Nothing,
    /// Another client marks the message.
    OtherClient,
    /// The user takes the deletion back.
    Undelete,
    /// The server refuses the filing for good, for the row of each folder.
    Refusal,
}

/// Offline, the user moves or copies a message from the inbox into the archive, or into the
/// trash if the account has one. The user deletes it in the folder `deleted_in` (0 is the
/// inbox), and expunges that folder, or closes it if the inbox goes second. Gives the mailboxes of the message after all walks, and whether that folder still
/// shows it.
fn expunged_while_it_waits(
    with_trash: bool,
    moves: bool,
    deleted_in: usize,
    between: Between,
    inbox_first: bool,
) -> (Vec<Id>, bool) {
    let (fixture, path) = match with_trash {
        true => (Fixture::with_trash(), "Trash"),
        false => (Fixture::start(), "Archive"),
    };
    let _no_push = fixture.server.hold_event_source();
    let archive = Opened(open(&fixture._account, path));
    refresh(archive.0);
    assert!(fixture._account.jmap().drop_connection());
    let uid = fixture.uid();
    file(fixture.inbox, archive.0, uid, moves);
    let folder = [fixture.inbox, archive.0][deleted_in];
    mark_deleted_in(folder, uid);
    match inbox_first {
        true => expunge_of(folder).expect_ok(),
        false => synchronize_of(folder, true).expect_ok(),
    }
    if between == Between::Undelete {
        undelete_in(folder, uid);
    }
    if between == Between::OtherClient {
        fixture.flag_elsewhere(uid);
    }
    fixture._account.connect(sync_against(&fixture.server));

    let mut walks = [fixture.inbox, archive.0, fixture.inbox, archive.0];
    if !inbox_first {
        walks.reverse();
    }
    for walked in walks {
        if between == Between::Refusal {
            fixture
                .server
                .fail_next_email_set_update(uid.clone(), "forbidden");
        }
        let result = synchronize_of(walked, false);
        assert!(
            between == Between::Refusal || result.ok,
            "{}",
            result.message()
        );
    }
    let found = match fixture.holds(uid) {
        true => fixture.mailboxes_on_server(uid).into_keys().collect(),
        false => Vec::new(),
    };
    let row = listed(folder).contains(&uid.to_string());
    (found, row && !is_deleted_in(folder, uid))
}

/// The row that the user deleted waits for its copy or its move, so "Expunge" cannot remove
/// it yet. The removal goes out after the filing.
#[test]
fn an_offline_expunge_of_a_message_that_waits_for_a_filing_goes_out_later() {
    let mut wrong = Vec::new();
    for inbox_first in [true, false] {
        for (with_trash, moves, deleted_in, count) in [
            (false, false, 0, 1),
            (false, false, 1, 1),
            (false, true, 1, 0),
            (true, false, 1, 1),
            (true, true, 1, 0),
        ] {
            let (found, shown) = expunged_while_it_waits(
                with_trash,
                moves,
                deleted_in,
                Between::Nothing,
                inbox_first,
            );
            if found.len() != count || shown {
                wrong.push(format!(
                    "trash {with_trash}, moves {moves}, deleted in {deleted_in}, inbox first {inbox_first}: \
                     {found:?}, shown {shown}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The removal must not go out if the user wants the message, or if the server refuses the
/// copy: the original is then the only one. If another client changed the message, only a
/// removal that destroys it must not go out.
#[test]
fn an_offline_expunge_of_a_message_that_waits_for_a_filing_is_taken_back() {
    let mut wrong = Vec::new();
    for inbox_first in [true, false] {
        for (between, moves, count, stays) in [
            (Between::Undelete, false, 2, true),
            (Between::Refusal, false, 1, true),
            (Between::OtherClient, false, 1, false),
            (Between::OtherClient, true, 1, true),
        ] {
            // After a move, only the archive shows the message.
            let deleted_in = usize::from(moves);
            let (found, shown) =
                expunged_while_it_waits(false, moves, deleted_in, between, inbox_first);
            if found.len() != count || shown != stays {
                wrong.push(format!(
                    "{between:?}, moves {moves}, inbox first {inbox_first}: {found:?}, shown {shown}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Connects the account again, with a transport that fails the next `Email/set`.
fn fail_next_write(fixture: &Fixture, fault: Fault) {
    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connected");
    let account_id = fixture.server.account_id();
    fixture._account.connect(MailSync::new(client, account_id));
    faults.on_next("Email/set", fault);
}

/// The account has no trash, and each message is in the inbox and in the archive. The user moves
/// them to the archive with a connection, and the answer is lost.
fn moved_with_no_answer(count: usize, fault: Fault) -> (Fixture, Opened, EventSourceHold) {
    let fixture = Fixture::start();
    // A push would refresh the folders, and then the inbox does not show the messages.
    let hold = fixture.server.hold_event_source();
    let uids: Vec<&Id> = fixture.uids[..count].iter().collect();
    for uid in &uids {
        fixture.also_file_into_archive(uid);
    }
    let archive = Opened(open(&fixture._account, "Archive"));
    refresh(archive.0);
    fail_next_write(&fixture, fault);
    let moved = file_all(fixture.inbox, archive.0, &uids, true);
    assert!(!moved.ok, "the lost answer was not reported");
    (fixture, archive, hold)
}

/// The inbox still shows the messages. An "Expunge" of the archive must not destroy them.
#[test]
fn an_expunge_after_a_move_with_no_answer_keeps_the_message_in_the_first_folder() {
    for landed in [true, false] {
        for count in [1, 2] {
            for offline in [false, true] {
                let fault = match landed {
                    true => Fault::DropResponse,
                    false => Fault::DropRequest,
                };
                let (fixture, archive, _no_push) = moved_with_no_answer(count, fault);
                let case = format!("landed {landed}, count {count}, offline {offline}");
                if offline {
                    fixture._account.jmap().drop_connection();
                }
                for uid in &fixture.uids[..count] {
                    mark_deleted_in(archive.0, uid);
                }
                expunge_of(archive.0).expect_ok();
                if offline {
                    fixture._account.connect(sync_against(&fixture.server));
                    synchronize_of(archive.0, false).expect_ok();
                }

                // The message is in the inbox again before it leaves the archive.
                let (mailbox, rows) = (fixture.inbox_id(), [2, 0]);
                for uid in &fixture.uids[..count] {
                    assert!(fixture.holds(uid), "{case}: the message is lost");
                    let kept = BTreeMap::from([(mailbox.clone(), true)]);
                    assert_eq!(fixture.mailboxes_on_server(uid), kept, "{case}");
                }
                refresh(fixture.inbox);
                refresh(archive.0);
                let shown = [rows_of(fixture.inbox), rows_of(archive.0)];
                assert_eq!(shown, rows, "{case}");
            }
        }
    }
}

/// The user deletes the message in the inbox too, or a refresh takes it off the inbox. The
/// archive has the last copy then, and the expunge destroys it.
#[test]
fn an_expunge_after_a_move_with_no_answer_destroys_a_message_that_no_folder_shows() {
    for refreshed in [false, true] {
        let (fixture, archive, _no_push) = moved_with_no_answer(1, Fault::DropResponse);
        match refreshed {
            true => refresh(fixture.inbox),
            false => fixture.mark_deleted(fixture.uid()),
        }
        mark_deleted_in(archive.0, fixture.uid());
        expunge_of(archive.0).expect_ok();
        assert!(!fixture.holds(fixture.uid()), "refreshed: {refreshed}");
    }
}

/// The server cannot take the message back into the inbox now, or another client destroyed it.
/// The expunge destroys nothing that a folder shows, and it does not fail on a lost message.
#[test]
fn an_expunge_after_a_move_with_no_answer_waits_until_the_message_is_back() {
    for destroyed in [false, true] {
        let (fixture, archive, _no_push) = moved_with_no_answer(1, Fault::DropResponse);
        mark_deleted_in(archive.0, fixture.uid());
        if destroyed {
            fixture.destroy_elsewhere(fixture.uid());
            expunge_of(archive.0).expect_ok();
            assert_eq!(rows_of(archive.0), 0);
            continue;
        }
        fixture
            .server
            .fail_next_method_with_status("Email/set", 503);
        assert!(!expunge_of(archive.0).ok, "the failure was not reported");
        assert!(fixture.holds(fixture.uid()));
        assert!(is_deleted_in(archive.0, fixture.uid()));

        expunge_of(archive.0).expect_ok();
        let inbox = BTreeMap::from([(fixture.inbox_id.clone(), true)]);
        assert_eq!(fixture.mailboxes_on_server(fixture.uid()), inbox);
    }
}

/// The answer of an "Expunge" of the inbox is lost, and the user undeletes the messages there.
/// The inbox shows them, so an expunge of the last other folder must not destroy them.
#[test]
fn an_expunge_keeps_a_message_that_the_user_undeleted_after_a_lost_answer() {
    let mut wrong = Vec::new();
    for with_trash in [false, true] {
        for landed in [true, false] {
            for count in [1, 2] {
                let case = format!("trash {with_trash}, landed {landed}, count {count}");
                let fixture = match with_trash {
                    true => Fixture::with_trash(),
                    false => Fixture::start(),
                };
                let _no_push = fixture.server.hold_event_source();
                let uids = &fixture.uids[..count];
                let other = if with_trash {
                    fixture.open_trash()
                } else {
                    uids.iter()
                        .for_each(|uid| fixture.also_file_into_archive(uid));
                    Opened(open(&fixture._account, "Archive"))
                };
                let fault = match landed {
                    true => Fault::DropResponse,
                    false => Fault::DropRequest,
                };
                fail_next_write(&fixture, fault);
                uids.iter().for_each(|uid| fixture.mark_deleted(uid));
                assert!(!fixture.expunge().ok, "{case}: no failure was reported");
                uids.iter().for_each(|uid| undelete_in(fixture.inbox, uid));

                refresh(other.0);
                if !with_trash {
                    uids.iter().for_each(|uid| mark_deleted_in(other.0, uid));
                }
                expunge_of(other.0).expect_ok();
                refresh(fixture.inbox);
                for uid in uids {
                    if !fixture.holds(uid) {
                        wrong.push(format!("{case}: the message is lost"));
                    } else if !fixture
                        .mailboxes_on_server(uid)
                        .contains_key(&fixture.inbox_id)
                    {
                        wrong.push(format!("{case}: not in the inbox"));
                    }
                }
                if fixture.rows() != 2 {
                    wrong.push(format!("{case}: {} rows", fixture.rows()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As above, but the user does not undelete the messages. No folder shows them then, so the
/// expunge of the other folder destroys them.
#[test]
fn an_expunge_destroys_a_message_that_stays_deleted_after_a_lost_answer() {
    for with_trash in [false, true] {
        let fixture = match with_trash {
            true => Fixture::with_trash(),
            false => Fixture::start(),
        };
        let _no_push = fixture.server.hold_event_source();
        let other = if with_trash {
            fixture.open_trash()
        } else {
            fixture.also_file_into_archive(fixture.uid());
            Opened(open(&fixture._account, "Archive"))
        };
        fail_next_write(&fixture, Fault::DropResponse);
        fixture.mark_deleted(fixture.uid());
        assert!(!fixture.expunge().ok, "no failure was reported");
        refresh(other.0);
        if !with_trash {
            mark_deleted_in(other.0, fixture.uid());
        }
        expunge_of(other.0).expect_ok();
        assert!(!fixture.holds(fixture.uid()), "trash: {with_trash}");
    }
}

/// The answer of an "Expunge" of the inbox is lost, the user undeletes the messages there, and
/// nothing else is expunged. The next refresh must not take the messages off the inbox.
#[test]
fn an_undelete_after_a_lost_answer_brings_the_message_back() {
    let mut wrong = Vec::new();
    for with_trash in [false, true] {
        for landed in [true, false] {
            for (count, restarts, refresh_first) in [
                (1, false, false),
                (1, false, true),
                (2, false, true),
                (1, true, true),
            ] {
                let case = format!(
                    "trash {with_trash}, landed {landed}, count {count}, restart {restarts}, \
                     refresh first {refresh_first}"
                );
                let fixture = match with_trash {
                    true => Fixture::with_trash(),
                    false => Fixture::start(),
                };
                let _no_push = fixture.server.hold_event_source();
                let uids = &fixture.uids[..count];
                if !with_trash {
                    uids.iter()
                        .for_each(|uid| fixture.also_file_into_archive(uid));
                }
                let expected: Vec<_> = uids
                    .iter()
                    .map(|uid| fixture.mailboxes_on_server(uid))
                    .collect();
                let fault = match landed {
                    true => Fault::DropResponse,
                    false => Fault::DropRequest,
                };
                fail_next_write(&fixture, fault);
                uids.iter().for_each(|uid| fixture.mark_deleted(uid));
                assert!(!fixture.expunge().ok, "{case}: no failure was reported");
                uids.iter().for_each(|uid| undelete_in(fixture.inbox, uid));

                let restarted = restarts.then(|| {
                    save_summary(fixture.inbox);
                    let restarted = Account::open_at(fixture._account.directory());
                    restarted.connect(sync_against(&fixture.server));
                    let inbox = Opened(open(&restarted, "Inbox"));
                    (inbox, restarted)
                });
                let inbox = restarted
                    .as_ref()
                    .map_or(fixture.inbox, |(inbox, _)| inbox.0);
                if refresh_first {
                    refresh(inbox);
                }
                synchronize_of(inbox, false).expect_ok();
                refresh(inbox);

                for (uid, expected) in std::iter::zip(uids, expected) {
                    if !fixture.holds(uid) {
                        wrong.push(format!("{case}: the message is lost"));
                    } else if fixture.mailboxes_on_server(uid) != expected {
                        wrong.push(format!("{case}: in other folders than before"));
                    }
                }
                if rows_of(inbox) != 2 {
                    wrong.push(format!("{case}: {} rows", rows_of(inbox)));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As above, but the lost request destroyed the message. Its row goes away.
#[test]
fn an_undelete_of_a_destroyed_message_leaves_no_row() {
    for refresh_first in [false, true] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fail_next_write(&fixture, Fault::DropResponse);
        fixture.mark_deleted(fixture.uid());
        assert!(!fixture.expunge().ok, "no failure was reported");
        undelete_in(fixture.inbox, fixture.uid());
        if refresh_first {
            refresh(fixture.inbox);
        }
        fixture.synchronize(false).expect_ok();
        refresh(fixture.inbox);
        assert!(!fixture.holds(fixture.uid()));
        assert_eq!(fixture.rows(), 1, "refresh first: {refresh_first}");
    }
}

/// The user takes one more step after the undelete, and that step wins.
#[test]
fn a_later_step_wins_over_an_undelete_after_a_lost_answer() {
    let mut wrong = Vec::new();
    for landed in [true, false] {
        for step in ["delete", "move", "move with a lost answer"] {
            let case = format!("landed {landed}, {step}");
            let fixture = Fixture::with_trash();
            let _no_push = fixture.server.hold_event_source();
            let archive = Opened(open(&fixture._account, "Archive"));
            let uid = fixture.uid();
            let fault = match landed {
                true => Fault::DropResponse,
                false => Fault::DropRequest,
            };
            fail_next_write(&fixture, fault);
            fixture.mark_deleted(uid);
            assert!(!fixture.expunge().ok, "{case}: no failure was reported");
            undelete_in(fixture.inbox, uid);
            match step {
                "delete" => {
                    fixture.mark_deleted(uid);
                    fixture.expunge().expect_ok();
                }
                "move" => {
                    let uids = [uid];
                    file_all(fixture.inbox, archive.0, &uids, true).expect_ok();
                }
                _ => {
                    fail_next_write(&fixture, Fault::DropResponse);
                    let uids = [uid];
                    assert!(!file_all(fixture.inbox, archive.0, &uids, true).ok);
                }
            }
            for _ in 0..2 {
                fixture.synchronize(false).expect_ok();
                refresh(fixture.inbox);
            }
            let there = fixture.mailboxes_on_server(uid);
            if there.contains_key(&fixture.inbox_id) || fixture.rows() != 1 {
                wrong.push(format!("{case}: in {there:?}, {} rows", fixture.rows()));
            }
            if (step == "delete") != there.contains_key(fixture.trash_id()) && !landed {
                wrong.push(format!("{case}: trash, in {there:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The same in the trash itself: the message also is in the archive, so nothing destroys it.
#[test]
fn an_undelete_in_the_trash_after_a_lost_answer_brings_the_message_back() {
    for landed in [true, false] {
        let fixture = Fixture::with_trash();
        let _no_push = fixture.server.hold_event_source();
        let uid = fixture.seed_into_trash("In the trash and in the archive");
        fixture.also_file_into_archive(&uid);
        let before = fixture.mailboxes_on_server(&uid);
        let trash = fixture.open_trash();
        refresh(trash.0);
        let fault = match landed {
            true => Fault::DropResponse,
            false => Fault::DropRequest,
        };
        fail_next_write(&fixture, fault);
        mark_deleted_in(trash.0, &uid);
        assert!(!expunge_of(trash.0).ok, "no failure was reported");
        undelete_in(trash.0, &uid);
        refresh(trash.0);
        synchronize_of(trash.0, false).expect_ok();
        refresh(trash.0);
        assert_eq!(fixture.mailboxes_on_server(&uid), before, "{landed}");
        assert!(listed(trash.0).contains(&uid.to_string()), "{landed}");
    }
}

/// The account has no trash. Offline, the user copies or moves the message to the archive, and
/// the answer of that filing is lost. Offline again, the user expunges the message in one
/// folder. The filing landed, so the server says that the message changed.
#[test]
fn an_offline_expunge_after_a_lost_answer_leaves_only_that_folder() {
    let mut wrong = Vec::new();
    for fault in [Fault::DropResponse, Fault::DropRequest] {
        for expunged_in in [0, 1] {
            for inbox_first in [true, false] {
                let fixture = Fixture::start();
                let _no_push = fixture.server.hold_event_source();
                let archive = Opened(open(&fixture._account, "Archive"));
                refresh(archive.0);
                let uid = fixture.uid();
                fixture._account.jmap().drop_connection();
                file(fixture.inbox, archive.0, uid, false);
                fail_next_write(&fixture, fault.clone());
                assert!(!synchronize_of(fixture.inbox, false).ok);

                fixture._account.jmap().drop_connection();
                let folders = [fixture.inbox, archive.0];
                mark_deleted_in(folders[expunged_in], uid);
                expunge_of(folders[expunged_in]).expect_ok();
                fixture._account.connect(sync_against(&fixture.server));
                for _ in 0..2 {
                    let first = usize::from(!inbox_first);
                    synchronize_of(folders[first], false).expect_ok();
                    synchronize_of(folders[1 - first], false).expect_ok();
                }

                let kept = [&fixture.archive_id, fixture.inbox_id()][expunged_in];
                let found: Vec<Id> = fixture.mailboxes_on_server(uid).into_keys().collect();
                let shown = listed(folders[expunged_in]).contains(&uid.to_string());
                if found != [kept.clone()] || shown {
                    wrong.push(format!(
                        "expunged in {expunged_in}, inbox first {inbox_first}: {found:?}, shown {shown}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The account has no trash, and two folders have the messages. The user expunges them offline in
/// both. The first removal is a write of this client, so the second one can destroy them. After
/// a change of another client the messages stay in one folder, and show there.
#[test]
fn an_offline_expunge_in_both_folders_destroys_the_message() {
    let mut wrong = Vec::new();
    for changed in [false, true] {
        for restart in [false, true] {
            for inbox_first in [true, false] {
                let fixture = Fixture::start();
                let _no_push = fixture.server.hold_event_source();
                let archive = Opened(open(&fixture._account, "Archive"));
                for uid in &fixture.uids {
                    file(fixture.inbox, archive.0, uid, false);
                }
                let folders = [fixture.inbox, archive.0];
                refresh(fixture.inbox);
                refresh(archive.0);
                fixture._account.jmap().drop_connection();
                for folder in folders {
                    for uid in &fixture.uids {
                        mark_deleted_in(folder, uid);
                    }
                    expunge_of(folder).expect_ok();
                }
                if changed {
                    fixture.flag_elsewhere(fixture.uid());
                }
                fixture._account.connect(sync_against(&fixture.server));
                let first = usize::from(!inbox_first);
                synchronize_of(folders[first], false).expect_ok();
                if restart {
                    fixture._account.jmap().drop_connection();
                    fixture._account.connect(sync_against(&fixture.server));
                }
                for walked in [1 - first, first, 1 - first] {
                    synchronize_of(folders[walked], false).expect_ok();
                }

                for (index, uid) in fixture.uids.iter().enumerate() {
                    let shown = folders.map(|folder| listed(folder).contains(&uid.to_string()));
                    let rows = shown.iter().filter(|shown| **shown).count();
                    if fixture.holds(uid) != changed || rows != usize::from(changed) {
                        wrong.push(format!(
                            "changed {changed}, restart {restart}, inbox first {inbox_first}, \
                             {index}: held {}, shown {shown:?}",
                            fixture.holds(uid)
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The trash and the inbox have the message. Offline, the user empties the trash, and then
/// deletes the message in the inbox. The deletion only asks for the trash, thus the message
/// stays there if the deletion goes out first.
#[test]
fn a_deletion_after_an_offline_empty_trash_keeps_the_message_in_the_trash() {
    let fixture = Fixture::with_trash();
    let _no_push = fixture.server.hold_event_source();
    let trash = Opened(open(&fixture._account, "Trash"));
    let uid = fixture.uid();
    file(fixture.inbox, trash.0, uid, false);
    refresh(trash.0);
    fixture._account.jmap().drop_connection();
    expunge_of(trash.0).expect_ok();
    mark_deleted_in(fixture.inbox, uid);
    synchronize_of(fixture.inbox, false);
    fixture._account.connect(sync_against(&fixture.server));

    synchronize_of(fixture.inbox, false).expect_ok();
    assert_eq!(
        fixture.mailboxes_on_server(uid),
        BTreeMap::from([(fixture.trash_id().clone(), true)])
    );
    synchronize_of(trash.0, false).expect_ok();

    assert!(fixture.holds(uid), "the message is lost");
    assert!(listed(trash.0).contains(&uid.to_string()));
}

/// As above, but the folder has the only copy. The lost move and the change of another client
/// look the same, so the message must stay, and its row shows again.
#[test]
fn an_offline_expunge_of_the_last_copy_after_a_lost_answer_destroys_nothing() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    let archive = Opened(open(&fixture._account, "Archive"));
    refresh(archive.0);
    let uid = fixture.uid();
    fixture._account.jmap().drop_connection();
    file(fixture.inbox, archive.0, uid, true);
    fail_next_write(&fixture, Fault::DropResponse);
    assert!(!synchronize_of(fixture.inbox, false).ok);

    fixture._account.jmap().drop_connection();
    mark_deleted_in(archive.0, uid);
    expunge_of(archive.0).expect_ok();
    fixture._account.connect(sync_against(&fixture.server));
    for _ in 0..2 {
        synchronize_of(archive.0, false).expect_ok();
        synchronize_of(fixture.inbox, false).expect_ok();
    }

    assert!(fixture.holds(uid));
    assert!(listed(archive.0).contains(&uid.to_string()));
    assert!(!is_deleted_in(archive.0, uid), "the row does not show");
}

/// The user expunges two messages offline, and another client changes both. The server
/// refuses the first request as a whole, so each message goes alone. A destroy is not
/// permitted, but the message that is also in the archive leaves the inbox.
#[test]
fn an_offline_expunge_of_changed_messages_destroys_none_of_them() {
    for refused in [false, true] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture._account.jmap().drop_connection();
        let (only_here, elsewhere) = (fixture.uid(), fixture.second());
        fixture.mark_deleted(only_here);
        fixture.mark_deleted(elsewhere);
        fixture.expunge().expect_ok();
        fixture.flag_elsewhere(only_here);
        fixture.also_file_into_archive(elsewhere);
        match refused {
            true => fail_next_write(
                &fixture,
                Fault::ProxyHtmlError {
                    status: 500,
                    forward_first: false,
                },
            ),
            false => fixture._account.connect(sync_against(&fixture.server)),
        }

        fixture.synchronize(false).expect_ok();

        assert!(fixture.holds(only_here), "refused {refused}: destroyed");
        assert!(
            !is_deleted_in(fixture.inbox, only_here),
            "the row does not show"
        );
        let kept = BTreeMap::from([(fixture.archive_id.clone(), true)]);
        assert_eq!(
            fixture.mailboxes_on_server(elsewhere),
            kept,
            "refused {refused}"
        );
        assert_eq!(listed(fixture.inbox), [only_here.to_string()]);
    }
}
