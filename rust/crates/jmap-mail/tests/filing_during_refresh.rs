// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A queued filing lands through one folder while the other folder refreshes.
//!
//! The answer of the refresh is older than the filing. It must not undo the
//! change of the filing in the other folder. Two tests hold the answer of the
//! filing instead, and one test has a click in place of the filing.

mod common;

use std::cell::Cell;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;

use common::Account;
use common::array::StringArray;
use common::race::{DelayedDeliveryTransport, Gate};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelFolderClass, camel_folder_get_folder_summary, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_folder_synchronize_sync, camel_message_info_get_flags,
    camel_message_info_set_flags, camel_store_get_folder_sync,
};
use glib_sys::{GFALSE, gboolean, gpointer};
use gobject_sys::{
    GObject, GParamSpec, g_object_unref, g_signal_connect_data, g_signal_handler_disconnect,
    g_type_class_ref, g_type_class_unref,
};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::summary::clear_summary_state;
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

/// A folder for the thread that refreshes it.
#[derive(Clone, Copy)]
struct FolderPtr(*mut CamelFolder);

// SAFETY: Camel folders are for use from more than one thread, and `Fixture`
// keeps the folder until the test joins the thread.
unsafe impl Send for FolderPtr {}

impl FolderPtr {
    fn refresh(self) {
        // SAFETY: a live folder, and no error out-parameter.
        let ok =
            unsafe { camel_folder_refresh_info_sync(self.0, ptr::null_mut(), ptr::null_mut()) };
        assert_ne!(ok, GFALSE, "the folder would not refresh");
    }

    /// Sets the flags `set` of the message, as a click does, and gives all its flags.
    fn mark(self, uid: &Id, set: u32) -> u32 {
        let uid = CString::new(uid.as_str()).unwrap();
        // SAFETY: the summary of a live folder, and the owned reference of its row.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.0);
            let info = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!info.is_null(), "the folder has no row for the message");
            camel_message_info_set_flags(info, set, set);
            let flags = camel_message_info_get_flags(info);
            g_object_unref(info.cast());
            flags
        }
    }
}

/// An Inbox with one message and an empty Archive, both open and listed.
struct Fixture {
    inbox: *mut CamelFolder,
    archive: *mut CamelFolder,
    account: Account,
    server: MockServer,
    uid: Id,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let uid = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let own = state.account_mut(&server.account_id()).unwrap();
            let inbox = own.seed_mailbox("Inbox", Some(role::INBOX));
            own.seed_mailbox("Archive", None);
            own.seed_mailbox("Plans", None);
            own.seed_email(EmailSeed::new(
                inbox,
                ("Alice", "alice@example.com"),
                "own",
                "text",
                "2026-01-15T09:00:00Z",
            ))
        };
        let account = Account::open();
        account.connect(common::sync_against(&server));
        let [inbox, archive] = ["Inbox", "Archive"].map(|path| {
            let path = CString::new(path).unwrap();
            // SAFETY: a live store and a NUL-terminated path.
            let folder = unsafe {
                camel_store_get_folder_sync(
                    account.store,
                    path.as_ptr(),
                    CAMEL_STORE_FOLDER_NONE,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            assert!(!folder.is_null(), "the folder would not open");
            FolderPtr(folder).refresh();
            folder
        });
        Self {
            inbox,
            archive,
            account,
            server,
            uid,
        }
    }

    /// Files the message from the Inbox into the Archive with no connection.
    fn file_offline(&self, moves: bool) {
        assert!(self.account.jmap().drop_connection());
        self.file(moves);
    }

    /// Files the message from the Inbox into the Archive.
    fn file(&self, moves: bool) {
        self.file_between(self.inbox, self.archive, moves);
    }

    fn file_between(&self, source: *mut CamelFolder, destination: *mut CamelFolder, moves: bool) {
        let uids = StringArray::of(&[&self.uid]);
        // SAFETY: the class reference installs the vfunc, and both folders are
        // instances of that class. The wrapper of Camel connects first.
        unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let transfer = (*class).transfer_messages_to_sync.unwrap();
            let ok = transfer(
                source,
                uids.as_ptr(),
                destination,
                gboolean::from(moves),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            g_type_class_unref(class.cast());
            assert_ne!(ok, GFALSE, "the filing failed");
        }
    }

    /// Lets the next refresh of `folder` tell where the message is, with a full
    /// listing or with the changes. Gives the method with that answer.
    fn name_message_in_refresh(&self, folder: *mut CamelFolder, lists: bool) -> &'static str {
        if lists {
            // SAFETY: the summary of a live folder.
            unsafe { clear_summary_state(camel_folder_get_folder_summary(folder)) };
            return "Email/query";
        }
        // Another client stars the message.
        self.server
            .with_account_mut(self.server.account_id(), |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(&self.uid).unwrap().clone();
                    let keywords = email.keywords.get_or_insert_default();
                    keywords.insert("$flagged".to_owned(), true);
                    emails.update(&self.uid, email);
                });
            });
        "Email/get"
    }

    /// Connects again and refreshes `refreshed`. The filing goes out through
    /// `sender` after the server answered `method` of that refresh, and before
    /// the client gets the answer.
    fn land_during_refresh(
        &self,
        refreshed: *mut CamelFolder,
        sender: *mut CamelFolder,
        method: &'static str,
    ) {
        self.run_during_refresh(refreshed, method, || {
            // SAFETY: a live folder, and no error out-parameter.
            let sent = unsafe {
                camel_folder_synchronize_sync(sender, GFALSE, ptr::null_mut(), ptr::null_mut())
            };
            assert_ne!(sent, GFALSE, "the filing did not land");
        });
    }

    /// As [`Self::land_during_refresh`], with `run` in place of the filing.
    fn run_during_refresh(
        &self,
        refreshed: *mut CamelFolder,
        method: &'static str,
        run: impl FnOnce(),
    ) {
        // A push would refresh the folders too.
        let _push = self.server.hold_event_source();
        let gate = Arc::new(Gate::default());
        let client = Client::builder()
            .transport(DelayedDeliveryTransport::new(gate.clone(), method))
            .connect(self.server.origin(), Credentials::none())
            .expect("connected");
        self.account
            .connect(MailSync::new(client, self.server.account_id()));
        let refreshed = FolderPtr(refreshed);
        let refresh = std::thread::spawn(move || refreshed.refresh());
        gate.wait_for_start();
        run();
        gate.release();
        refresh.join().expect("the refresh");
    }

    /// The uids in the Inbox and in the Archive.
    fn rows(&self) -> [Vec<String>; 2] {
        [self.inbox, self.archive].map(|folder| {
            // SAFETY: a live folder. The array is owned and holds
            // NUL-terminated strings.
            unsafe {
                let array = folder_dup_uids(folder);
                let uids = (0..(*array).len)
                    .map(|index| CStr::from_ptr((*(*array).pdata.add(index as usize)).cast()))
                    .map(|uid| uid.to_string_lossy().into_owned())
                    .collect();
                folder_free_uids(folder, array);
                uids
            }
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: the two references of `start`.
        unsafe {
            g_object_unref(self.inbox.cast());
            g_object_unref(self.archive.cast());
        }
    }
}

/// What a test does in the middle of a click.
type InTheClick<'a> = Cell<Option<Box<dyn FnOnce() + 'a>>>;

/// Camel tells of a new flag before it marks the row as waiting for the server.
unsafe extern "C" fn in_the_click(_: *mut GObject, _: *mut GParamSpec, data: gpointer) {
    // SAFETY: the test connects this handler with an `InTheClick` that lives until
    // the handler is disconnected.
    if let Some(run) = unsafe { &*data.cast::<InTheClick>() }.take() {
        run();
    }
}

/// The answer of a refresh from before the click arrives while Camel still
/// writes the click. The message list of Evolution takes no lock of the summary.
#[test]
fn a_click_that_meets_the_answer_of_a_refresh_reaches_the_server() {
    for lists in [false, true] {
        let fixture = Fixture::start();
        // Another client stars the message, so that the answer names it.
        let method = fixture.name_message_in_refresh(fixture.inbox, false);
        if lists {
            // SAFETY: the summary of a live folder.
            unsafe { clear_summary_state(camel_folder_get_folder_summary(fixture.inbox)) };
        }
        let _push = fixture.server.hold_event_source();
        let gate = Arc::new(Gate::default());
        let client = Client::builder()
            .transport(DelayedDeliveryTransport::new(gate.clone(), method))
            .connect(fixture.server.origin(), Credentials::none())
            .expect("connected");
        fixture
            .account
            .connect(MailSync::new(client, fixture.server.account_id()));
        let inbox = FolderPtr(fixture.inbox);
        let refresh = std::thread::spawn(move || inbox.refresh());
        gate.wait_for_start();

        let uid = CString::new(fixture.uid.as_str()).unwrap();
        let rest: InTheClick = Cell::new(Some(Box::new(|| {
            gate.release();
            refresh.join().expect("the refresh");
        })));
        // SAFETY: the owned reference of a live row, and `rest` outlives the
        // handler. The transmute gives the erased type that GObject wants.
        unsafe {
            let summary = camel_folder_get_folder_summary(fixture.inbox);
            let row = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!row.is_null(), "the folder has no row for the message");
            let handler = g_signal_connect_data(
                row.cast(),
                c"notify::flags".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut GObject, *mut GParamSpec, gpointer),
                    unsafe extern "C" fn(),
                >(in_the_click)),
                ptr::from_ref(&rest).cast_mut().cast(),
                None,
                0,
            );
            camel_message_info_set_flags(row, CAMEL_MESSAGE_SEEN, CAMEL_MESSAGE_SEEN);
            g_signal_handler_disconnect(row.cast(), handler);
            g_object_unref(row.cast());
        }
        assert!(rest.take().is_none(), "the answer did not meet the click");

        // SAFETY: a live folder, and no error out-parameter.
        let sent = unsafe {
            camel_folder_synchronize_sync(fixture.inbox, GFALSE, ptr::null_mut(), ptr::null_mut())
        };
        assert_ne!(sent, GFALSE, "the click did not go out");
        let account = fixture.server.account_id();
        let keywords = fixture.server.with_account_mut(account, |account| {
            account.emails.get(&fixture.uid).unwrap().keywords.clone()
        });
        let wanted = ["$flagged", "$seen"].map(|name| (name.to_owned(), true));
        assert_eq!(keywords, Some(wanted.into()), "lists: {lists}");
    }
}

/// The answer of the refresh does not have the message yet.
#[test]
fn a_filing_that_lands_during_a_refresh_keeps_its_row_in_the_destination() {
    for (moves, lists) in [(false, false), (false, true), (true, false), (true, true)] {
        let fixture = Fixture::start();
        fixture.file_offline(moves);
        let method = fixture.name_message_in_refresh(fixture.archive, lists);

        fixture.land_during_refresh(fixture.archive, fixture.inbox, method);

        let uid = fixture.uid.as_str().to_owned();
        let inbox = if moves { vec![] } else { vec![uid.clone()] };
        let expected = [inbox, vec![uid]];
        let case = format!("moves: {moves}, lists: {lists}");
        assert_eq!(fixture.rows(), expected, "{case}");
        FolderPtr(fixture.archive).refresh();
        assert_eq!(fixture.rows(), expected, "{case}, later");
    }
}

/// The user copies the message while a refresh of the destination runs, so the answer
/// does not have it. Offline, the user moves it there too, and back. It must leave.
#[test]
fn a_copy_that_lands_during_a_refresh_is_not_forgotten() {
    let fixture = Fixture::start();
    let method = fixture.name_message_in_refresh(fixture.archive, true);
    fixture.run_during_refresh(fixture.archive, method, || fixture.file(false));
    assert_eq!(fixture.rows()[1], Vec::<String>::new());

    fixture.file_offline(true);
    fixture.file_between(fixture.archive, fixture.inbox, true);
    fixture
        .account
        .connect(common::sync_against(&fixture.server));
    for folder in [fixture.archive, fixture.inbox] {
        // SAFETY: a live folder, and no error out-parameter.
        let sent = unsafe {
            camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), ptr::null_mut())
        };
        assert_ne!(sent, GFALSE, "the filing did not land");
        FolderPtr(folder).refresh();
    }
    let uid = fixture.uid.as_str().to_owned();
    assert_eq!(fixture.rows(), [vec![uid], vec![]]);
}

/// The answer of the refresh has the message with its old mailbox.
#[test]
fn a_move_that_lands_during_a_refresh_does_not_come_back_to_the_source() {
    for lists in [false, true] {
        let fixture = Fixture::start();
        fixture.file_offline(true);
        let method = fixture.name_message_in_refresh(fixture.inbox, lists);

        fixture.land_during_refresh(fixture.inbox, fixture.archive, method);

        let uid = fixture.uid.as_str().to_owned();
        let expected = [vec![], vec![uid]];
        assert_eq!(fixture.rows(), expected, "lists: {lists}");
        FolderPtr(fixture.inbox).refresh();
        assert_eq!(fixture.rows(), expected, "lists: {lists}, later");
    }
}

/// The message is in both folders. The user files it into the Archive again, and
/// deletes it there before the answer comes.
#[test]
fn a_deletion_in_the_destination_during_a_filing_stays() {
    for moves in [false, true] {
        let fixture = Fixture::start();
        fixture.file(false);
        FolderPtr(fixture.archive).refresh();
        let _push = fixture.server.hold_event_source();
        let gate = Arc::new(Gate::default());
        let client = Client::builder()
            .transport(DelayedDeliveryTransport::new(gate.clone(), "Email/set"))
            .connect(fixture.server.origin(), Credentials::none())
            .expect("connected");
        fixture
            .account
            .connect(MailSync::new(client, fixture.server.account_id()));

        let archive = FolderPtr(fixture.archive);
        let uid = fixture.uid.clone();
        let user = std::thread::spawn(move || {
            gate.wait_for_start();
            archive.mark(&uid, CAMEL_MESSAGE_DELETED);
            gate.release();
        });
        fixture.file(moves);
        user.join().expect("the deletion");

        let flags = archive.mark(&fixture.uid, 0);
        assert_ne!(flags & CAMEL_MESSAGE_DELETED, 0, "moves: {moves}");
    }
}

/// As above, but the user moves the message out of the Archive before the answer
/// comes, and the connection is gone. In the second case, the message was deleted there.
#[test]
fn a_move_out_of_the_destination_during_a_filing_stays_a_move() {
    struct User<'a>(&'a Fixture, *mut CamelFolder);
    // SAFETY: the store and the folders lock what the two threads share.
    unsafe impl Send for User<'_> {}
    impl User<'_> {
        fn move_out(&self) {
            assert!(self.0.account.jmap().drop_connection());
            self.0.file_between(self.0.archive, self.1, true);
        }
    }

    for deleted in [false, true] {
        let fixture = Fixture::start();
        fixture.file(false);
        let archive = FolderPtr(fixture.archive);
        archive.refresh();
        if deleted {
            archive.mark(&fixture.uid, CAMEL_MESSAGE_DELETED);
        }
        // SAFETY: a live store and a NUL-terminated path.
        let plans = unsafe {
            camel_store_get_folder_sync(
                fixture.account.store,
                c"Plans".as_ptr(),
                CAMEL_STORE_FOLDER_NONE,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        assert!(!plans.is_null(), "the folder would not open");
        let _push = fixture.server.hold_event_source();
        let gate = Arc::new(Gate::default());
        let client = Client::builder()
            .transport(DelayedDeliveryTransport::new(gate.clone(), "Email/set"))
            .connect(fixture.server.origin(), Credentials::none())
            .expect("connected");
        fixture
            .account
            .connect(MailSync::new(client, fixture.server.account_id()));

        let user = User(&fixture, plans);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let user = user;
                gate.wait_for_start();
                user.move_out();
                gate.release();
            });
            fixture.file(false);
        });

        let flags = archive.mark(&fixture.uid, 0);
        assert_ne!(
            flags & CAMEL_MESSAGE_DELETED,
            0,
            "the move is not hidden, deleted before: {deleted}"
        );
        // SAFETY: the reference that the store gave.
        unsafe { g_object_unref(plans.cast()) };
    }
}
