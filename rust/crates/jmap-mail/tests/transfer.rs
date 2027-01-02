// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `transfer_messages_to_sync`: the vfunc behind dragging a message into
//! another folder.
//!
//! The previous increment built and tested the `Email/set` call for a copy
//! or a move, in `jmap-mail-sync`'s `Filing`. This file covers the Camel
//! half: two folders of one store, the uids Evolution passes in, and the
//! summary the source folder keeps afterward.
//!
//! ## What a JMAP move is, from inside one folder
//!
//! JMAP has no `Email/move` and no `Email/copy`. RFC 8621 §4.6 defines
//! `mailboxIds` as the set of mailboxes a message belongs to. A copy adds a
//! member to the set. A move adds one member and removes another. Either
//! way the message stays one object with one id. Two facts follow:
//!
//! - The uid does not change.
//!   [`the_uid_of_a_transferred_message_is_the_one_it_had`] checks this
//!   through the out-parameter Camel provides for it. IMAPX has no
//!   equivalent assertion, because its server mints a new uid in the
//!   destination.
//! - A move out of a folder is the same event a later listing of that
//!   folder would report as a removed message. The row leaves now, not
//!   later. A message list that still shows a message the user just moved
//!   away is wrong until the next refresh.
//!
//! ## An unsaved flag change
//!
//! Camel keeps the user's unsaved flag changes on the summary row.
//! `synchronize_sync` writes them to the server. A move that removed the
//! row would discard the change too. Marking a message read, then dragging
//! it to another folder before anything synchronizes, is an ordinary
//! sequence. Losing the flag in it would silently drop a change the user
//! made. [`a_move_settles_a_flag_the_user_had_not_saved_yet`] checks this.
//!
//! ## The message list already on screen
//!
//! Removing the row controls what the *next* listing of the source folder
//! shows. The folder's `changed` signal controls what the list already on
//! screen shows. The two are separate. Until this increment, the signal was
//! written the way IMAPX writes it, and never tested. This file tests it
//! through `common::signals`: push a [`Context`] before opening the
//! account, and pump before every read (see that module's header for why).
//!
//! Four things are asserted about the signal. Three of them are silences:
//!
//! - A move announces the rows it removed, and nothing else.
//! - A copy announces nothing, because it removed none.
//! - The *destination* also announces nothing. The message appears there
//!   only when that folder is next listed: a row built from a uid alone
//!   would show no subject, sender, or date.
//! - A transfer that failed without moving a row announces nothing. The
//!   exception is a message destroyed by another client: it leaves the
//!   folder because the server no longer has it.
//!
//! ## A selection, not only a message
//!
//! The sections above transfer one message. The vfunc actually receives a
//! *list*: whatever the user had selected when dragging. Three claims in
//! this file need more than one message:
//!
//! - **The walk files each message that it can.** One request files many
//!   messages, and the server answers for each. A message destroyed by
//!   another client must not block the rest of the selection.
//!   [`a_message_that_is_gone_does_not_hold_up_the_rest_of_the_selection`]
//!   checks that the second message still moves after the first one fails.
//! - **The out-parameter's slots match the input list by position.** Camel
//!   reads the result for a message by its position in the array. A
//!   partially failed transfer leaves NULL in the slot of the message that
//!   did not move, instead of shortening the array.
//!   [`a_partial_transfer_reports_only_the_messages_that_landed`] checks
//!   this.
//! - **One signal emission for the whole selection.** Camel's change info
//!   holds four *lists* so that moving twenty messages redraws the message
//!   list once.
//!   [`the_rows_a_selection_left_behind_are_announced_together`] checks
//!   this.

mod common;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, CString};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use common::Account as CommonAccount;
use common::array::StringArray;
use common::signals::{Context, Emission, close, emissions, watch};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_FOLDER_ERROR_INVALID_UID, CAMEL_MESSAGE_ANSWERED, CAMEL_MESSAGE_DELETED,
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FOLDER_FLAGGED, CAMEL_MESSAGE_JUNK,
    CAMEL_MESSAGE_JUNK_LEARN, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_INFO_REFRESH,
    CAMEL_STORE_FOLDER_NONE, CamelFolder, CamelFolderClass, CamelMessageInfo, CamelStoreClass,
    camel_folder_error_quark, camel_folder_expunge_sync, camel_folder_get_folder_summary,
    camel_folder_info_free, camel_folder_lock, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_folder_summary_save, camel_folder_synchronize_sync,
    camel_folder_transfer_messages_to_sync, camel_folder_unlock, camel_message_info_get_flags,
    camel_message_info_get_subject, camel_message_info_set_flags, camel_mime_message_new,
    camel_offline_store_set_online_sync, camel_store_get_folder_sync,
};
use eds_sys::{CamelDataWrapper, camel_data_wrapper_construct_from_data_sync};
use glib_sys::{
    GError, GFALSE, GMainContext, GPtrArray, GTRUE, g_clear_error, g_free,
    g_main_context_get_thread_default, g_main_context_iteration, g_main_context_ref,
    g_main_context_unref, g_ptr_array_free, gboolean, gchar, gssize,
};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_backend_core::object_data::ObjectData;
use jmap_client::{Client, Credentials};
use jmap_mail::folder::folder_type;
use jmap_mail::message_info::pending_filing;
use jmap_mail::store::store_type;
use jmap_mail_sync::{Filing, MailSync};
use jmap_mock::{EmailSeed, MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultHandle, FaultTransport};
use jmap_tracing_capture::{capture, has};
use tracing::Level;

/// The messages the fixture can seed, in seeding order. A transfer of a
/// *message* uses the first. A transfer of a *selection* uses both.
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

/// Lives as long as the store that carries it, so [`Account::release`] can
/// wait for Camel's queued idle callbacks and any push worker to drop their
/// last references to the store.
static ACCOUNT_STORE: ObjectData<Arc<()>> = ObjectData::new(c"transfer-account-store");

/// Pumps every ready source queued on `context` without blocking.
fn pump_context(context: *mut GMainContext) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` is a live `GMainContext` owned by this thread. Passing
    // `GFALSE` drains ready sources without blocking.
    unsafe { while g_main_context_iteration(context, GFALSE) != GFALSE {} }
}

/// Ensures this test thread has a private thread-default `GMainContext` so
/// `CamelSession` captures it instead of the global default context.
///
/// Returns the owned [`Context`] when this call pushed one, and a referenced
/// pointer to the active thread-default context to pump during teardown.
fn capture_thread_context() -> (Option<Context>, *mut GMainContext) {
    // SAFETY: `g_main_context_get_thread_default` returns NULL or a borrowed
    // pointer to the current thread-default context.
    let current = unsafe { g_main_context_get_thread_default() };
    let owned = current.is_null().then(Context::push);
    // SAFETY: a thread-default context is now pushed, and `g_main_context_ref`
    // takes a reference balanced by `g_main_context_unref` in `Account::drop`.
    let active = unsafe {
        let context = g_main_context_get_thread_default();
        assert!(!context.is_null(), "thread-default main context is missing");
        g_main_context_ref(context)
    };
    (owned, active)
}

/// Tracks open accounts sharing one cache directory so a restarted account
/// that drops before the original fixture does not delete `folders.db` while
/// the original store is still open or finalizing.
struct DirectoryLease {
    open: usize,
    cleanup: bool,
}

fn open_directories() -> &'static Mutex<HashMap<PathBuf, DirectoryLease>> {
    static DIRS: OnceLock<Mutex<HashMap<PathBuf, DirectoryLease>>> = OnceLock::new();
    DIRS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn acquire_directory(directory: &Path) {
    let mut dirs = open_directories()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lease = dirs
        .entry(directory.to_path_buf())
        .or_insert(DirectoryLease {
            open: 0,
            cleanup: false,
        });
    lease.open += 1;
}

fn release_directory(directory: &Path, cleanup: bool) {
    let remove = {
        let mut dirs = open_directories()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(lease) = dirs.get_mut(directory) else {
            return;
        };
        lease.cleanup |= cleanup;
        lease.open -= 1;
        if lease.open == 0 {
            dirs.remove(directory).is_some_and(|lease| lease.cleanup)
        } else {
            false
        }
    };
    if remove {
        let _ = std::fs::remove_dir_all(directory);
    }
}

/// A mail account for transfer tests that disconnects its store and drains
/// Camel's queued idle callbacks on drop so the `CamelStore` finalizes and
/// stops its background threads before the next test starts.
struct Account {
    inner: Option<CommonAccount>,
    cleanup: bool,
    session_context: *mut GMainContext,
    /// Dropped after `inner` releases its store, popping the thread-default
    /// context only when this account pushed it.
    _context: Option<Context>,
}

impl Account {
    fn open() -> Self {
        let (owned, session_context) = capture_thread_context();
        // Always disable `CommonAccount`'s own `remove_dir_all`: `release`
        // deletes the directory only after the store has finalized and no
        // other open account in the test shares the directory.
        let inner = CommonAccount::open().keep_directory();
        acquire_directory(&inner.directory());
        Self {
            inner: Some(inner),
            cleanup: true,
            session_context,
            _context: owned,
        }
    }

    fn open_at(directory: PathBuf) -> Self {
        let (owned, session_context) = capture_thread_context();
        let inner = CommonAccount::open_at(directory).keep_directory();
        acquire_directory(&inner.directory());
        Self {
            inner: Some(inner),
            cleanup: true,
            session_context,
            _context: owned,
        }
    }

    fn keep_directory(mut self) -> Self {
        self.cleanup = false;
        self
    }

    /// Stops the connection, drains queued folder idle callbacks, and drops
    /// the underlying store until GObject finalizes it.
    fn release(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let directory = inner.directory();
        let cleanup = self.cleanup;
        inner.jmap().drop_connection();
        pump_context(self.session_context);

        let alive = Arc::new(());
        // SAFETY: `inner.store` is a live `CamelStore` GObject; GObject drops
        // the clone when the store finalizes.
        unsafe { ACCOUNT_STORE.set(inner.store.cast(), Arc::clone(&alive)) };
        drop(inner);

        // An in-flight push refresh pass can briefly hold a strong reference
        // to the store or queue one last idle callback before exiting.
        let deadline = Instant::now() + Duration::from_secs(20);
        while Arc::strong_count(&alive) > 1 && Instant::now() < deadline {
            pump_context(self.session_context);
            thread::sleep(Duration::from_millis(1));
        }
        release_directory(&directory, cleanup);
        assert!(
            std::thread::panicking() || Arc::strong_count(&alive) == 1,
            "the mail store stayed alive after account release"
        );
    }

    /// Releases the current store and opens a fresh one at `directory`,
    /// keeping the directory on disk and reusing the active main context.
    fn reopen_at(&mut self, directory: PathBuf) {
        self.release();
        let inner = CommonAccount::open_at(directory).keep_directory();
        acquire_directory(&inner.directory());
        self.cleanup = false;
        self.inner = Some(inner);
    }
}

impl Deref for Account {
    type Target = CommonAccount;

    fn deref(&self) -> &Self::Target {
        self.inner.as_ref().expect("account is open")
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        self.release();
        // SAFETY: balances the `g_main_context_ref` in `capture_thread_context`.
        unsafe { g_main_context_unref(self.session_context) };
    }
}

/// One connected account with two folders open: an inbox holding the seeded
/// messages, and an archive holding none. Every transfer test starts from
/// this state.
struct Fixture {
    /// Declared before `server` so the store disconnects and finalizes while
    /// the mock server is still reachable for any in-flight refresh pass.
    account: Account,
    server: MockServer,
    inbox: *mut CamelFolder,
    archive: *mut CamelFolder,
    inbox_id: Id,
    archive_id: Id,
    projects_id: Id,
    uids: Vec<Id>,
}

impl Fixture {
    /// One message in the inbox. Most of this file tests a transfer of a
    /// single message.
    fn start() -> Self {
        Self::seeded(1)
    }

    /// Two messages, for the tests about a selection rather than a single
    /// message: one refusal does not stop the others, the out-parameter's
    /// slots match the input list by position, and the removed rows are
    /// announced together.
    fn selection() -> Self {
        Self::seeded(2)
    }

    fn seeded(messages: usize) -> Self {
        Self::seeded_with(messages, MockServer::builder())
    }

    /// [`Self::start`], with an account whose directory outlives it, for a
    /// test that opens a second store at the same directory the way a
    /// restarted process does.
    fn restartable() -> Self {
        Self::seeded_on(1, MockServer::builder(), Account::open().keep_directory())
    }

    /// [`Self::restartable`], where no push of the server starts a refresh.
    fn restartable_without_push() -> Self {
        let builder = MockServer::builder().without_event_source();
        Self::seeded_on(1, builder, Account::open().keep_directory())
    }

    /// [`Self::seeded`], with a caller-built server instead of the default
    /// one, for a test against a hostile or edge-case server.
    fn seeded_with(messages: usize, builder: MockServerBuilder) -> Self {
        Self::seeded_on(messages, builder, Account::open())
    }

    /// [`Self::seeded_with`], on an account the caller built.
    fn seeded_on(messages: usize, builder: MockServerBuilder, account: Account) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let (inbox_id, archive_id, projects_id, uids) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let inbox_id = account.seed_mailbox("Inbox", Some(role::INBOX));
            let archive_id = account.seed_mailbox("Archive", None);
            // A third folder, for the tests that transfer a message twice
            // while offline. It stays closed until such a test opens it.
            let projects_id = account.seed_mailbox("Projects", None);
            let uids = MESSAGES[..messages]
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
            (inbox_id, archive_id, projects_id, uids)
        };

        let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
        account.connect(MailSync::new(client, account_id));

        let inbox = open(&account, "Inbox");
        let archive = open(&account, "Archive");

        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL. Only the inbox is refreshed. The
        // archive stays unlisted, because that is the ordinary state of a
        // folder a message gets dragged into.
        unsafe {
            assert_ne!(
                camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error),
                GFALSE,
                "the inbox would not refresh"
            );
        }

        Self {
            server,
            account,
            inbox,
            archive,
            inbox_id,
            archive_id,
            projects_id,
            uids,
        }
    }

    /// Ends the process and starts a new one with no network, so that no refresh can
    /// list a folder. Gives back the "Projects" folder. The caller releases each folder
    /// that it opened. Needs [`Self::restartable`].
    fn restart_offline(&mut self) -> *mut CamelFolder {
        let directory = self.account.directory();
        // With no network, only a folder that was open before opens again.
        let projects = open(&self.account, "Projects");
        self.account.jmap().drop_connection();
        // SAFETY: the reference above, and those that `seeded_on` or this function took.
        unsafe {
            for folder in [projects, self.inbox, self.archive] {
                g_object_unref(folder.cast());
            }
        }
        self.account.reopen_at(directory);
        self.account.set_online(false);
        self.inbox = open(&self.account, "Inbox");
        self.archive = open(&self.account, "Archive");
        let projects = open(&self.account, "Projects");
        self.account.set_online(true);
        projects
    }

    /// Moves the message into `into` alone, as a different client does.
    fn move_on_server(&self, uid: &Id, into: &Id) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.server.account_id()).unwrap();
        let email = account.emails.get_mut(uid).expect("the message");
        email.mailbox_ids = Some([(into.clone(), true)].into());
    }

    /// The first seeded message. Tests transfer this one unless stated
    /// otherwise.
    fn uid(&self) -> &Id {
        &self.uids[0]
    }

    /// The second message, for a fixture built by [`Fixture::selection`].
    fn second(&self) -> &Id {
        &self.uids[1]
    }

    /// The same fixture, with one of its folders listened to from here on.
    ///
    /// This drains pending emissions first, then connects the handler.
    /// Otherwise the emission queued by the inbox's own refresh would reach a
    /// test that asks what the *transfer* announced. `context` must have been
    /// pushed before the fixture opened the account: see
    /// `common::signals::Context`.
    fn watched(self, context: &Context, folder: fn(&Self) -> *mut CamelFolder) -> Self {
        emissions(context);
        watch(folder(&self));
        self
    }

    /// Through Camel's own wrapper, the function Evolution calls when the
    /// user drags a message or picks "Move to Folder".
    fn transfer(&self, uids: &[&Id], delete_originals: bool) -> Transferred {
        self.transfer_between(self.inbox, self.archive, uids, delete_originals)
    }

    fn transfer_between(
        &self,
        source: *mut CamelFolder,
        destination: *mut CamelFolder,
        uids: &[&Id],
        delete_originals: bool,
    ) -> Transferred {
        let list = StringArray::of(uids);
        let mut transferred: *mut GPtrArray = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders of one store, an array of NUL-terminated
        // uids alive across the call, and two out-parameters that are
        // writable and currently NULL.
        let ok = unsafe {
            camel_folder_transfer_messages_to_sync(
                source,
                list.as_ptr(),
                destination,
                gboolean::from(delete_originals),
                &mut transferred,
                ptr::null_mut(),
                &mut error,
            )
        };
        Transferred::new(ok, transferred, error)
    }

    /// Appends a message to `folder` while the store has no connection, and
    /// gives back the synthetic uid of the row that waits for the upload.
    ///
    /// This goes through the pointer in the class for the reason
    /// [`Self::transfer_straight`] gives: Camel's own wrapper reconnects the
    /// store first, and the reconnection fails before the vfunc runs.
    fn append_offline(&self, folder: *mut CamelFolder) -> Id {
        let source = b"Subject: An offline draft\r\n\r\nBody.\r\n";
        let mut uid: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a fresh message is a valid `CamelDataWrapper`, the buffer
        // is live for the call, referencing the class runs the class_init
        // that installs the vfunc, and both out-parameters are writable and
        // currently NULL.
        let appended = unsafe {
            let message = camel_mime_message_new();
            assert_ne!(
                camel_data_wrapper_construct_from_data_sync(
                    message.cast::<CamelDataWrapper>(),
                    source.as_ptr().cast(),
                    source.len() as gssize,
                    ptr::null_mut(),
                    &mut error,
                ),
                GFALSE,
                "the fixture message would not parse"
            );
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .append_message_sync
                .expect("the folder cannot append messages");
            let ok = vfunc(
                folder,
                message,
                ptr::null_mut(),
                &mut uid,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            g_object_unref(message.cast());
            ok
        };
        assert_ne!(appended, GFALSE, "the offline append failed");
        // SAFETY: a NUL-terminated string the vfunc gives to the caller.
        let text = unsafe { CStr::from_ptr(uid).to_string_lossy().into_owned() };
        // SAFETY: the same string, released the way Camel's own callers do.
        unsafe { g_free(uid.cast()) };
        Id::new(&text)
    }

    /// Through the pointer in the class, skipping the checks Camel's own
    /// wrapper makes before calling a provider. Camel itself answers a
    /// transfer into the message's own folder, and a transfer of no
    /// messages, without asking the provider.
    fn transfer_straight(
        &self,
        source: *mut CamelFolder,
        destination: *mut CamelFolder,
        uids: &[&Id],
        delete_originals: bool,
    ) -> Transferred {
        let list = StringArray::of(uids);
        let mut transferred: *mut GPtrArray = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs the class_init that installs
        // the vfunc. Both folders are instances of that class, and the two
        // out-parameters are writable and currently NULL.
        let ok = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .transfer_messages_to_sync
                .expect("the folder cannot transfer messages");
            let ok = vfunc(
                source,
                list.as_ptr(),
                destination,
                gboolean::from(delete_originals),
                &mut transferred,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            ok
        };
        Transferred::new(ok, transferred, error)
    }

    /// The mailboxes of the one message that the fixture did not seed.
    fn mailboxes_of_the_upload(&self) -> BTreeMap<Id, bool> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let uploads: Vec<_> = account
            .emails
            .iter()
            .filter(|(id, _)| !self.uids.contains(id))
            .map(|(_, email)| email.mailbox_ids.clone().unwrap_or_default())
            .collect();
        assert_eq!(uploads.len(), 1, "one uploaded message");
        uploads.into_iter().next().unwrap()
    }

    /// The mailboxes the server has the message in now.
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

    /// The keywords the server has for the message now.
    fn keywords_on_server(&self, uid: &Id) -> BTreeMap<String, bool> {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        account
            .emails
            .get(uid)
            .expect("the seeded message")
            .keywords
            .clone()
            .unwrap_or_default()
    }

    /// Destroys the message, as another client would.
    fn destroyed_elsewhere(&self, uid: &Id) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let uid = uid.clone();
        account.emails.transaction(|emails| {
            assert!(emails.destroy(&uid), "the seeded message was not there");
        });
    }

    /// Destroys the destination mailbox, as another client would. The
    /// queued filing then names a mailbox the account no longer has, and
    /// the server refuses the `Email/set` with `invalidProperties`
    /// (RFC 8621 §4.6).
    fn destination_destroyed_elsewhere(&self) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let archive = self.archive_id.clone();
        account.mailboxes.transaction(|mailboxes| {
            assert!(
                mailboxes.destroy(&archive),
                "the seeded mailbox was not there"
            );
        });
    }

    /// Changes the message's flags the way Evolution's message list does,
    /// without saving them.
    fn mark_read(&self) {
        self.mark(self.inbox, self.uid(), CAMEL_MESSAGE_SEEN);
    }

    fn mark(&self, folder: *mut CamelFolder, uid: &Id, flag: u32) {
        self.click(folder, uid, flag, true);
    }

    /// Sets the flag on the row, or takes it off.
    fn click(&self, folder: *mut CamelFolder, uid: &Id, flag: u32, set: bool) {
        let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
        // SAFETY: a live folder with a summary, a NUL-terminated uid alive
        // across the call, and one reference to the row, released here.
        unsafe {
            let summary = camel_folder_get_folder_summary(folder);
            assert!(!summary.is_null(), "the folder has no summary");
            let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!info.is_null(), "the refresh left no row for the message");
            camel_message_info_set_flags(info, flag, if set { flag } else { 0 });
            g_object_unref(info.cast());
        }
    }

    /// The Camel flags of the row for `uid` in `folder`.
    fn flags_of(&self, folder: *mut CamelFolder, uid: &Id) -> u32 {
        let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
        // SAFETY: a live folder with a summary, a NUL-terminated uid alive
        // across the call, and one reference to the row, released here.
        unsafe {
            let summary = camel_folder_get_folder_summary(folder);
            assert!(!summary.is_null(), "the folder has no summary");
            let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!info.is_null(), "the folder has no row for this uid");
            let flags = camel_message_info_get_flags(info);
            g_object_unref(info.cast());
            flags
        }
    }

    /// Asks the store for its folder tree, the way Evolution does when it
    /// shows the folder list. The store holds the answer, so a later offline
    /// call can still name the folder that shows a mailbox.
    fn list_folders(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs the class_init that installs the
        // vfunc. A NULL `top` asks for the whole tree, as Camel does, and the
        // out-parameter is writable and currently NULL. The tree comes back
        // owned, and is freed with the function Camel documents for it.
        unsafe {
            let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
            let vfunc = (*class).get_folder_info_sync.expect("a listing vfunc");
            let tree = vfunc(
                self.account.store,
                ptr::null(),
                CAMEL_STORE_FOLDER_INFO_REFRESH,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            assert!(!tree.is_null() && error.is_null(), "the listing failed");
            camel_folder_info_free(tree);
        }
    }

    /// Through Camel's own wrapper, the way Evolution's "Expunge" command
    /// calls it.
    fn expunge(&self, folder: *mut CamelFolder) -> Synchronised {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder, and an out-parameter that is writable and
        // currently NULL.
        let ok = unsafe { camel_folder_expunge_sync(folder, ptr::null_mut(), &mut error) };
        Synchronised::new(ok, error)
    }

    /// Installs a new connection, the way Camel reconnects a store after an
    /// outage. The store forgets its folder listing; the next request lists
    /// it again.
    fn reconnect(&self) {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        self.account
            .connect(MailSync::new(client, self.server.account_id()));
    }

    /// As [`Self::reconnect`], with a connection that can lose a request or an answer.
    fn reconnect_with_faults(&self) -> FaultHandle {
        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .connect(self.server.origin(), Credentials::none())
            .expect("connected");
        let sync = MailSync::new(client, self.server.account_id().clone());
        self.account.connect(sync);
        faults
    }

    /// Stops the server while the store stays connected to it, so each
    /// request fails in the transport.
    fn stop_server(&mut self) {
        drop(std::mem::replace(
            &mut self.server,
            MockServer::builder().start(),
        ));
    }

    /// Through Camel's own wrapper, the way the refresh timer and a push
    /// notification both reach a folder.
    fn refresh(&self, folder: *mut CamelFolder) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is
        // writable and currently NULL.
        unsafe {
            assert_ne!(
                camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
                GFALSE,
                "the folder would not refresh"
            );
        }
    }

    /// Through Camel's own wrapper, the way Evolution's generic reconnect
    /// flush calls it on every open folder.
    fn synchronize(&self, folder: *mut CamelFolder) -> Synchronised {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder, and an out-parameter that is writable and
        // currently NULL.
        let ok =
            unsafe { camel_folder_synchronize_sync(folder, GFALSE, ptr::null_mut(), &mut error) };
        Synchronised::new(ok, error)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // Stop push and drop the connection before unreffing folders so no
        // push refresh can re-reference a folder or the store during teardown.
        self.account.jmap().drop_connection();
        // SAFETY: the two references this fixture took from
        // `get_folder_sync`, released before the store they belong to.
        unsafe {
            g_object_unref(self.inbox.cast());
            g_object_unref(self.archive.cast());
        }
    }
}

/// A raw folder pointer, sent to a background thread.
///
/// Sound for the same reason as `transfer_race.rs`'s own copy: the folder is
/// a real `CamelFolder` GObject, kept alive by the fixture for as long as
/// the background thread using it runs.
#[derive(Clone, Copy)]
struct FolderPtr(*mut CamelFolder);
// SAFETY: the folder outlives every use of this wrapper, and every use goes
// through Camel's own thread-safe locking functions.
unsafe impl Send for FolderPtr {}

/// One of the account's folders, opened the way Camel opens one.
fn open(account: &Account, path: &str) -> *mut CamelFolder {
    let path = CString::new(path).expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path alive across the
    // call, and an out-parameter that is writable and currently NULL.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(
            !folder.is_null() && error.is_null(),
            "the folder would not open"
        );
        folder
    }
}

/// The uids Camel would draw a message list from, asked of the folder
/// rather than of its summary, the way Evolution asks.
fn listed(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder. The array comes back owned and is freed with
    // the function Camel documents for it.
    unsafe {
        let array = folder_dup_uids(folder);
        let uids = uid_list(array);
        folder_free_uids(folder, array);
        uids
    }
}

/// Writes the folder's summary to its database, the way the save timer of
/// the folder does.
fn save_summary(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, thus a live summary, and an error
    // out-parameter that is writable and currently NULL.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        assert!(!summary.is_null(), "the folder has no summary");
        let ok = camel_folder_summary_save(summary, &mut error);
        g_clear_error(&mut error);
        assert_ne!(ok, GFALSE, "the summary would not save");
    }
}

/// The filing the folder's row for `uid` still waits to send.
fn filing_of(folder: *mut CamelFolder, uid: &Id) -> Option<Filing> {
    let key = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder of ours, and a key that outlives both calls.
    // `camel_folder_summary_get` gives a reference that this function
    // releases before it returns.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        assert!(!summary.is_null(), "the folder has no summary");
        let info = camel_folder_summary_get(summary, key.as_ptr());
        assert!(!info.is_null(), "the folder has no row for this uid");
        let filing = pending_filing(info);
        g_object_unref(info.cast());
        filing
    }
}

/// The subject the folder's own summary has for `uid`, if it has a row.
fn subject_in(folder: *mut CamelFolder, uid: &Id) -> Option<String> {
    let key = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder of ours, and a key that outlives both calls.
    // `camel_folder_summary_get` gives a reference that this function
    // releases before it returns.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info = camel_folder_summary_get(summary, key.as_ptr());
        if info.is_null() {
            return None;
        }
        let subject = camel_message_info_get_subject(info);
        let text =
            (!subject.is_null()).then(|| CStr::from_ptr(subject).to_string_lossy().into_owned());
        g_object_unref(info.cast());
        text
    }
}

/// A borrowed `GPtrArray` of uids, as strings.
///
/// # Safety
///
/// `array` must be NULL or a live array of NUL-terminated strings.
unsafe fn uid_list(array: *mut GPtrArray) -> Vec<String> {
    if array.is_null() {
        return Vec::new();
    }
    // SAFETY: the contract above. The strings live as long as the array.
    unsafe {
        (0..(*array).len)
            .map(|index| {
                let uid = *(*array).pdata.add(index as usize);
                CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
            })
            .collect()
    }
}

/// One transfer and all three of its results, owned the way Camel owns
/// them.
struct Transferred {
    ok: bool,
    uids: *mut GPtrArray,
    error: *mut GError,
}

impl Transferred {
    fn new(ok: gboolean, uids: *mut GPtrArray, error: *mut GError) -> Self {
        Self {
            ok: ok != GFALSE,
            uids,
            error,
        }
    }

    fn expect_ok(&self) {
        assert!(self.ok, "the transfer failed: {}", self.message());
        assert!(self.error.is_null(), "a transfer that worked set an error");
    }

    /// The uids the messages have in the destination, as reported.
    fn reported(&self) -> Vec<Option<String>> {
        if self.uids.is_null() {
            return Vec::new();
        }
        // SAFETY: a live array this value owns, holding NUL-terminated
        // strings and NULLs.
        unsafe {
            (0..(*self.uids).len)
                .map(|index| {
                    let uid = *(*self.uids).pdata.add(index as usize);
                    (!uid.is_null())
                        .then(|| CStr::from_ptr(uid.cast()).to_string_lossy().into_owned())
                })
                .collect()
        }
    }

    fn message(&self) -> String {
        if self.error.is_null() {
            return "no error".to_owned();
        }
        // SAFETY: a live GError whose message is NUL-terminated.
        unsafe {
            CStr::from_ptr((*self.error).message)
                .to_string_lossy()
                .into_owned()
        }
    }
}

impl Drop for Transferred {
    fn drop(&mut self) {
        // SAFETY: both are references this value took from the call that
        // made it. The array is owned whole, but how a filled slot's string
        // is released depends on the installed EDS, the split
        // `jmap_mail::transfer::Reported`'s own doc names: before EDS 3.58,
        // Camel's own callers free the members with `g_free`, then the
        // array; from 3.58, the array carries its own `g_free` and one call
        // frees everything. The error is one allocation.
        unsafe {
            if !self.uids.is_null() {
                #[cfg(camel_folder_get_uids)]
                for index in 0..(*self.uids).len {
                    g_free(*(*self.uids).pdata.add(index as usize));
                }
                g_ptr_array_free(self.uids, GTRUE);
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// One synchronisation, and both of its answers, owned the same way
/// [`Transferred`] owns its own.
struct Synchronised {
    ok: bool,
    error: *mut GError,
}

impl Synchronised {
    fn new(ok: gboolean, error: *mut GError) -> Self {
        Self {
            ok: ok != GFALSE,
            error,
        }
    }

    fn expect_ok(&self) {
        assert!(self.ok, "the synchronisation failed: {}", self.message());
        assert!(
            self.error.is_null(),
            "a synchronisation that worked set an error"
        );
    }

    fn message(&self) -> String {
        if self.error.is_null() {
            return "no error".to_owned();
        }
        // SAFETY: a live GError whose message is NUL-terminated.
        unsafe {
            CStr::from_ptr((*self.error).message)
                .to_string_lossy()
                .into_owned()
        }
    }
}

impl Drop for Synchronised {
    fn drop(&mut self) {
        // SAFETY: an allocation this value owns from the call that made it.
        unsafe {
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// The copy half: the message gains a mailbox and keeps the one it was in.
/// In JMAP a mailbox is a member of a set, not a place.
#[test]
fn a_message_the_user_copied_is_in_both_mailboxes() {
    let fixture = Fixture::start();

    fixture.transfer(&[fixture.uid()], false).expect_ok();

    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([
            (fixture.inbox_id.clone(), true),
            (fixture.archive_id.clone(), true)
        ])
    );
}

/// The message stays in the folder it was copied out of. This is the
/// effect of the `delete_originals` flag, seen from this side.
#[test]
fn a_copied_message_stays_in_the_folder_it_came_from() {
    let fixture = Fixture::start();

    fixture.transfer(&[fixture.uid()], false).expect_ok();

    assert_eq!(listed(fixture.inbox), vec![fixture.uid().to_string()]);
}

/// The move half: one patch, and the mailbox it came out of is gone from
/// the set.
#[test]
fn a_message_the_user_moved_is_only_in_the_destination() {
    let fixture = Fixture::start();

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)])
    );
}

/// The row goes with it. Waiting for the next listing to notice would leave
/// the message the user just moved sitting in the message list they moved it
/// out of, until the next refresh.
#[test]
fn a_moved_message_leaves_the_folder_it_came_from() {
    let fixture = Fixture::start();

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    assert!(
        listed(fixture.inbox).is_empty(),
        "the moved message is still in the folder it left"
    );
}

/// `transfer_messages_to_sync` takes `camel_folder_lock` on the source
/// folder itself, because Camel's own wrapper does not (see this module's
/// header for why). A lock that a transfer takes and never releases would
/// block every later operation on that folder. This test checks that a lock
/// taken from another thread, right after a transfer, still returns.
#[test]
fn a_transfer_releases_the_source_folders_lock() {
    let fixture = Fixture::start();

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    let inbox = FolderPtr(fixture.inbox);
    let (done_tx, done_rx) = channel();
    thread::spawn(move || {
        let inbox = inbox;
        // SAFETY: a live folder, locked and unlocked in a balanced pair.
        unsafe {
            camel_folder_lock(inbox.0);
            camel_folder_unlock(inbox.0);
        }
        let _ = done_tx.send(());
    });

    assert!(
        done_rx.recv_timeout(Duration::from_secs(30)).is_ok(),
        "camel_folder_lock on the source folder never returned after the transfer; \
         transfer_messages_to_sync left it locked"
    );
}

/// RFC 8621 §4.1 gives an `Email` one immutable id per account. Filing it
/// somewhere else does not make a second object, so the message in the
/// destination is the same message that was in the source, under the uid
/// the caller passed in. Camel's out-parameter reports exactly this.
#[test]
fn the_uid_of_a_transferred_message_is_the_one_it_had() {
    let fixture = Fixture::start();

    let transferred = fixture.transfer(&[fixture.uid()], true);

    transferred.expect_ok();
    assert_eq!(
        transferred.reported(),
        vec![Some(fixture.uid().to_string())],
        "the transfer did not report where the message ended up"
    );
}

/// The user marks a message read, then drags it into another folder before
/// anything synchronizes. The flag lives on the summary row until
/// `synchronize_sync` writes it. A move that dropped the row would drop the
/// change with it. The destination would never learn of the change either,
/// because what it lists is what the server holds.
#[test]
fn a_move_settles_a_flag_the_user_had_not_saved_yet() {
    let fixture = Fixture::start();
    fixture.mark_read();

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    assert_eq!(
        fixture.keywords_on_server(fixture.uid()),
        BTreeMap::from([("$seen".to_owned(), true)]),
        "the move lost the user's unsaved flag change"
    );
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)])
    );
}

/// A move first saves the flag change that the user has not saved yet. When
/// the server refuses that save for a reason other than a lost connection,
/// the move stops there: the message stays in its folder, on the server and
/// in the list, and the user sees the reason of the server.
#[test]
fn a_move_whose_unsaved_flag_the_server_refuses_stays_in_its_folder() {
    let fixture = Fixture::start();
    fixture.mark_read();
    fixture
        .server
        .fail_next_email_set_update(fixture.uid().clone(), "forbidden");

    let moved = fixture.transfer(&[fixture.uid()], true);

    assert!(!moved.ok, "a move with a refused flag save went on");
    assert!(
        moved.message().contains("forbidden"),
        "the error must give the reason of the server: {}",
        moved.message()
    );
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.inbox_id.clone(), true)]),
        "the message must not move"
    );
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "the row must stay in the folder it came from"
    );
}

/// A caller can pass no list for the uids of the transferred messages. The
/// move still lands, and the provider writes no uid anywhere.
#[test]
fn a_move_with_no_list_for_the_new_uids_still_lands() {
    let fixture = Fixture::start();
    let list = StringArray::of(&[fixture.uid()]);
    let mut error: *mut GError = ptr::null_mut();

    // SAFETY: two live folders of one store, an array of NUL-terminated uids
    // alive across the call, no list for the new uids, and an error
    // out-parameter that is writable and currently NULL.
    let ok = unsafe {
        camel_folder_transfer_messages_to_sync(
            fixture.inbox,
            list.as_ptr(),
            fixture.archive,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        )
    };

    Transferred::new(ok, ptr::null_mut(), error).expect_ok();
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)])
    );
    assert!(listed(fixture.inbox).is_empty());
}

/// A move into the folder the message is already in cannot be written down:
/// the same `mailboxIds` member would have to be both set and cleared. So
/// nothing is sent, and the row is not removed as though the message had
/// left. This test calls the vfunc through the class, because Camel's own
/// wrapper answers `source == destination` before asking any provider.
/// Succeeding with no connection proves no request was made.
#[test]
fn a_move_into_the_folder_the_message_is_already_in_is_not_a_request() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.inbox, &[fixture.uid()], true)
        .expect_ok();

    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a message that went nowhere was taken out of its folder"
    );
    assert_eq!(
        fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED,
        0,
        "a message that went nowhere was hidden"
    );
    assert!(
        filing_of(fixture.inbox, fixture.uid()).is_none(),
        "a message that went nowhere waits for a filing"
    );
}

/// The same move with a connection: no request, and the row stays.
#[test]
fn a_move_into_the_folder_the_message_is_already_in_online_is_not_a_request() {
    let fixture = Fixture::start();
    let sets = common::calls_of(&fixture.server, "Email/set");

    fixture
        .transfer_straight(fixture.inbox, fixture.inbox, &[fixture.uid()], true)
        .expect_ok();

    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a message that went nowhere was taken out of its folder"
    );
    assert_eq!(
        common::calls_of(&fixture.server, "Email/set"),
        sets,
        "a move that goes nowhere sent a request"
    );
}

/// A transfer of an empty selection asks the server nothing, the same way a
/// folder with nothing queued synchronizes without a server call. This test
/// calls the vfunc directly, bypassing the wrapper's own shortcut for an
/// empty selection, to check that the provider itself handles it too.
#[test]
fn a_transfer_of_no_messages_needs_no_server() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[], true)
        .expect_ok();
}

/// A move or copy made with no connection must not fail outright.
/// `file_message` queues the filing on the row and reports success,
/// the same way an offline flag change or an offline Expunge already
/// succeeds locally, and the row stays in this folder until
/// `synchronize_sync`'s reconnect walk actually lands it (see
/// [`a_queued_move_lands_once_the_store_reconnects`]).
#[test]
fn a_move_with_no_connection_is_queued_and_the_row_stays() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    let transferred =
        fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true);

    transferred.expect_ok();
    assert_eq!(
        transferred.reported(),
        vec![Some(fixture.uid().to_string())],
        "a queued filing must be reported as landed, the same as an \
         immediate one, so the caller sees the move as done"
    );
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "the row must stay in the folder while offline: removal happens \
         only after a server write actually confirms the move"
    );
}

/// The same move, on a row whose keyword the user changed and Camel has not
/// saved yet. Evolution's mark-seen timer makes this the usual state of the
/// row the cursor rests on, so an offline move of the selected message hits
/// it almost every time.
///
/// The settle (`push_row`) cannot reach the server either, but its failure
/// must not refuse the move: the row stays in this folder with the keyword
/// and the work-list mark still on it, so the change is not lost, only held
/// over to the reconnect walk.
#[test]
fn an_offline_move_of_a_row_with_an_unsaved_flag_is_queued() {
    let fixture = Fixture::start();
    fixture.mark_read();
    assert!(fixture.account.jmap().drop_connection());

    let transferred =
        fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true);

    transferred.expect_ok();
    assert_eq!(
        transferred.reported(),
        vec![Some(fixture.uid().to_string())],
        "an unsaved keyword must not refuse a move that is only queued"
    );
    assert!(
        filing_of(fixture.inbox, fixture.uid()).is_some(),
        "the row kept no queued filing"
    );
}

/// The other half: the held-over keyword is not dropped. `synchronize_sync`
/// walks the row with `push_row` first and `replay_filing` after it, so the
/// reconnect sends the keyword and then the move, both from the one row.
#[test]
fn a_queued_move_lands_the_unsaved_flag_it_held_over() {
    let fixture = Fixture::start();
    fixture.mark_read();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();

    assert_eq!(
        fixture.keywords_on_server(fixture.uid()),
        BTreeMap::from([("$seen".to_owned(), true)]),
        "the queued move lost the user's unsaved flag change"
    );
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)]),
        "the queued move never reached the server after reconnecting"
    );
}

/// The limit of that rule. A second offline move out of the folder the
/// message only passes through rechains the two filings and removes this
/// row ([`a_second_queued_move_empties_the_folder_it_passed_through`]). A
/// row that goes away is again the only record of the unsaved keyword, so
/// the settle failure reaches the user, as it did before the rule.
#[test]
fn an_offline_move_that_rechains_still_reports_an_unsaved_flag() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    fixture.mark_read();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();

    let again = fixture.transfer_straight(projects, fixture.archive, &[fixture.uid()], true);

    let refused = !again.ok;
    let message = again.message();
    drop(again);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert!(
        refused,
        "a move that takes the row away must still report the unsaved flag"
    );
    assert!(
        message.contains("not connected"),
        "the reported reason was {message:?}"
    );
}

/// Re-audit finding F6 (`AUDIT-FFI-20261118.md`). The refusal above must not
/// also rewrite `rechain`'s own durable side effect: the inbox row's filing
/// stays the first one, moved into Projects, not the joined filing the
/// refused rechain never finished.
#[test]
fn a_refused_rechain_leaves_the_origin_rows_filing_untouched() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    fixture.mark_read();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();

    let _ = fixture.transfer_straight(projects, fixture.archive, &[fixture.uid()], true);

    assert_eq!(
        filing_of(fixture.inbox, fixture.uid()),
        Some(Filing::moved(
            fixture.inbox_id.clone(),
            fixture.projects_id.clone()
        )),
        "a refused rechain must not rewrite the origin row's filing"
    );
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
}

/// The user already dragged the message away, so the source row must not
/// still look present while the move waits to land. `queue_filing` hides it
/// the way a queued delete already hides its own
/// row, by setting the same `CAMEL_MESSAGE_DELETED` mark.
#[test]
fn a_queued_move_hides_its_source_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    assert_ne!(
        fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED,
        0,
        "a queued move must hide its source row"
    );
}

/// A queued copy never hides its source row: the message never left that
/// mailbox.
#[test]
fn a_queued_copy_does_not_hide_its_source_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    assert_eq!(
        fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED,
        0,
        "a queued copy must not hide its source row"
    );
}

/// The hide mark above is `CAMEL_MESSAGE_DELETED`, the same mark a real
/// deletion uses. "Expunge" must not read it as one: the
/// message is only mid-move, and destroying it would lose the user's data.
#[test]
fn expunge_does_not_destroy_a_row_that_only_hides_a_queued_move() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.expunge(fixture.inbox).expect_ok();

    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "expunge destroyed a message that was only waiting for its own move"
    );
}

/// The queued filing reaches the server once the store reconnects, with no
/// explicit `Email/set` call from the client beyond the generic
/// `CamelOfflineStore` reconnect flush: the same flush
/// `expunge.rs`'s own offline test already proves exists for a deleted mark.
#[test]
fn a_queued_move_lands_once_the_store_reconnects() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();

    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)]),
        "the queued move never reached the server after reconnecting"
    );
    assert!(
        listed(fixture.inbox).is_empty(),
        "the row stayed in the source folder after the queued move finally landed"
    );
}

/// A refresh can come before the reconnect walk: Work Online skips its flush
/// when the store is already connecting, and a push refreshes the open
/// folders. The refresh sends the queued keyword changes first. The row of a
/// queued move has none, and it must keep its mark for its filing.
///
/// This reads the mark, as `a_transport_failure_restores_the_filing_mark`
/// does: Camel's in-memory `dirty` bit keeps a loaded row on the work list
/// too, but a save clears that bit and a restart loses it.
#[test]
fn a_refresh_before_the_reconnect_walk_keeps_the_filing_mark() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.refresh(fixture.inbox);

    assert!(
        is_marked(fixture.inbox, fixture.uid()),
        "the refresh took the queued move off the work list"
    );
    fixture.synchronize(fixture.inbox).expect_ok();
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([(fixture.archive_id.clone(), true)]),
        "the queued move never reached the server"
    );
}

/// Whether the row of `uid` in `folder` waits for the server.
fn is_marked(folder: *mut CamelFolder, uid: &Id) -> bool {
    let uid = CString::new(uid.as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder with a summary, a NUL-terminated uid alive
    // across the call, and one reference to the row, released here.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the folder has no row for the message");
        let marked = camel_message_info_get_flags(info) & CAMEL_MESSAGE_FOLDER_FLAGGED != 0;
        g_object_unref(info.cast());
        marked
    }
}

/// A transport failure (a DNS failure, a refused connection, a TLS failure)
/// is `StoreError::Client`, not `StoreError::Disconnected`. `push_row`, run
/// just before `replay_filing` in
/// the same walk, already cleared the row's `CAMEL_MESSAGE_FOLDER_FLAGGED`
/// mark (this filing changes no keyword, so `push_row` sends no request of
/// its own and settles the row on `Ok(())`). Unlike a `Disconnected` answer,
/// nothing restored the mark for this other kind of failure, so the filing
/// fell off `synchronize_sync`'s work list and the real server coming back
/// later never saw it again (the roadmap's own report: "after the failed DNS
/// replay and a restart, the queued move and copy never did [land]").
///
/// This checks the mark directly, not through a second `synchronize_sync`
/// call: Camel's own `dirty` bit on the row (separate from
/// `CAMEL_MESSAGE_FOLDER_FLAGGED`, and not `replay_filing`'s to restore)
/// also keeps a uid on the work list, purely because `push_row`'s own write
/// above changed the row at all, and stays set for as long as this row's
/// `CamelMessageInfo` is loaded in memory. The roadmap's own reproduction
/// needed a restart to lose that transient bit; this test does not restart,
/// so it reads the one mark `replay_filing` actually owns instead.
///
/// The account reconnects to the server first, so this is not
/// `Disconnected`. Then the server stops, so the next request fails at the
/// transport level.
#[test]
fn a_transport_failure_restores_the_filing_mark() {
    let mut fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.stop_server();

    let synced = fixture.synchronize(fixture.inbox);
    assert!(
        !synced.ok,
        "a transport failure must be reported, not swallowed"
    );

    let uid = CString::new(fixture.uid().as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder with a summary, a NUL-terminated uid alive
    // across the call, and one reference to the row, released here.
    unsafe {
        let summary = camel_folder_get_folder_summary(fixture.inbox);
        let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the refresh left no row for the message");
        assert_ne!(
            camel_message_info_get_flags(info) & CAMEL_MESSAGE_FOLDER_FLAGGED,
            0,
            "a transport failure must leave the row marked for retry, the \
             same as a Disconnected answer does, or synchronize_sync's own \
             work list drops this filing for good"
        );
        g_object_unref(info.cast());
    }
}

/// `replay_filing` traces a transport failure too, the same way it traces a
/// landed, dropped or rolled-back filing (a GUI scenario reads this line
/// while the real server is down, since it cannot otherwise observe a queued
/// filing through JMAP at that point).
#[test]
fn a_transport_failure_traces_the_kept_filing() {
    let mut fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.stop_server();

    let (synced, logs) = capture(|| fixture.synchronize(fixture.inbox));
    assert!(
        !synced.ok,
        "a transport failure must be reported, not swallowed"
    );
    assert!(
        has(
            &logs,
            Level::TRACE,
            "message",
            "kept filing pending after a transport failure"
        ),
        "expected a kept-pending trace event, got {logs:?}"
    );
    assert!(
        has(&logs, Level::TRACE, "uid", fixture.uid().as_str()),
        "expected the queued uid as a field, got {logs:?}"
    );
}

/// A queued copy behaves the same way as a queued move, except that it never
/// removes the row: a copy leaves every mailbox the message was already in.
#[test]
fn a_queued_copy_lands_once_the_store_reconnects() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();

    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([
            (fixture.inbox_id.clone(), true),
            (fixture.archive_id.clone(), true)
        ]),
        "the queued copy never reached the server after reconnecting"
    );
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a copy must never remove the row it came from"
    );
}

/// A queued move or copy must show in the destination at once, the way the
/// offline journal of IMAPX shows one. Until the
/// filing lands, the server knows nothing about it, so only a local row
/// can show it. The row is a clone of the source row, so it has the
/// subject, sender and date, not only a uid.
#[test]
fn a_queued_move_shows_the_row_in_the_destination() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    assert_eq!(
        listed(fixture.archive),
        vec![fixture.uid().to_string()],
        "a queued move must show the message in the destination at once"
    );
    assert_eq!(
        subject_in(fixture.archive, fixture.uid()).as_deref(),
        Some(MESSAGES[0].2),
        "the destination row must be a full clone, not a bare uid"
    );
}

/// A queued copy shows in the destination for the same reason, and also
/// stays in the folder it came from.
#[test]
fn a_queued_copy_shows_the_row_in_the_destination() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    assert_eq!(
        listed(fixture.archive),
        vec![fixture.uid().to_string()],
        "a queued copy must show the message in the destination at once"
    );
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a copy must never remove the row it came from"
    );
}

/// The destination row is also the record that makes the filing land when
/// the source folder is not walked.
///
/// `camel_store_synchronize_sync` walks the open folders of the store
/// (`camel-store.c`, `store_synchronize_sync`), and a restart leaves that
/// list empty. Thus a reconnect flush can reach the destination folder and
/// not the source folder. The destination row carries the same filing as
/// the source row, so that walk alone lands the whole move: the message
/// arrives where the user put it and leaves the mailbox it came from. The
/// two requests are equal, so the order does not matter.
#[test]
fn a_queued_filing_lands_from_the_destination_folder_alone() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.archive).expect_ok();

    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .get(&fixture.archive_id),
        Some(&true),
        "a walk of the destination folder alone must put the message there"
    );
    assert_eq!(
        fixture
            .mailboxes_on_server(fixture.uid())
            .get(&fixture.inbox_id),
        None,
        "that walk must also finish the move, not only half of it"
    );
}

/// A message that waits for its own upload has no id on the server, so a
/// clone of its row in a second folder would name nothing there and would
/// ask for a second upload. Such a row stays in the source folder only.
#[test]
fn a_queued_filing_of_an_unsent_append_adds_no_destination_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&appended], true)
        .expect_ok();

    assert!(
        listed(fixture.archive).is_empty(),
        "a message with no id on the server must not get a destination row"
    );
}

/// A row that waits for its own upload has no id on the server, so it has
/// nothing to send into a different account. While the store has no
/// connection, a move of that row into a shared mailbox is refused. After
/// the reconnect, the upload still lands in the folder of the user.
#[test]
fn an_offline_move_of_an_unsent_append_into_a_shared_mailbox_is_refused() {
    let fixture = Fixture::start();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("agent-shared-owner"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Archive", None);
    }
    fixture.reconnect();
    fixture.list_folders();
    let shared = open(&fixture.account, "Shared/Bob/Archive");
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);

    let moved = fixture.transfer_straight(fixture.inbox, shared, &[&appended], true);

    assert!(
        !moved.ok,
        "a move of a message with no id on the server worked"
    );
    drop(moved);
    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();
    let in_inbox = {
        let state = fixture.server.state();
        let state = state.lock().unwrap();
        state
            .account(&fixture.server.account_id())
            .unwrap()
            .emails
            .iter()
            .filter(|(_, email)| {
                email
                    .mailbox_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains_key(&fixture.inbox_id))
            })
            .count()
    };
    assert_eq!(
        in_inbox, 2,
        "the upload must land in the Inbox beside the seeded message"
    );
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(shared.cast()) };
}

/// The user saves a message while offline and moves it before the reconnect.
/// The uid of its row is a local one, so the upload must land first. A filing
/// with the local uid is lost, and the hidden row then goes into the trash.
#[test]
fn a_message_saved_and_moved_offline_lands_in_the_destination() {
    let fixture = Fixture::start();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&fixture.server.account_id()).unwrap();
        account.seed_mailbox("Trash", Some(role::TRASH));
    }
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&appended], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();

    assert_eq!(
        fixture.mailboxes_of_the_upload(),
        BTreeMap::from([(fixture.archive_id.clone(), true)]),
        "the moved message is not in the destination"
    );
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "the moved message still has a row in the source folder"
    );
}

/// As above, for a copy: the message is in the two folders.
#[test]
fn a_message_saved_and_copied_offline_lands_in_both_folders() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();

    assert_eq!(
        fixture.mailboxes_of_the_upload(),
        BTreeMap::from([
            (fixture.inbox_id.clone(), true),
            (fixture.archive_id.clone(), true)
        ]),
        "the copied message is not in the two folders"
    );
}

/// Only the source row knows of the copy, and it was saved before the copy.
/// `quits` saves the summary as a normal end of the process does.
#[test]
fn a_copy_of_an_unsent_message_survives_a_restart() {
    for quits in [true, false] {
        let fixture = Fixture::restartable();
        assert!(fixture.account.jmap().drop_connection());
        let appended = fixture.append_offline(fixture.inbox);
        save_summary(fixture.inbox);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
            .expect_ok();
        if quits {
            save_summary(fixture.inbox);
        }

        let restarted = Account::open_at(fixture.account.directory());
        let client =
            Client::connect(fixture.server.origin(), Credentials::none()).expect("connected");
        restarted.connect(MailSync::new(client, fixture.server.account_id()));
        let inbox = open(&restarted, "Inbox");
        fixture.synchronize(inbox).expect_ok();
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(inbox.cast()) };

        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            BTreeMap::from([
                (fixture.inbox_id.clone(), true),
                (fixture.archive_id.clone(), true)
            ]),
            "the copy is lost (a normal end: {quits})"
        );
    }
}

/// Offline, the user moves a message and deletes it in its new folder. The process
/// then ends with no save of the summary.
#[test]
fn a_message_deleted_after_an_offline_move_stays_deleted_after_a_crash() {
    let fixture = Fixture::restartable();
    assert!(fixture.account.jmap().drop_connection());
    let moved = fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true);
    moved.expect_ok();
    fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_DELETED);
    fixture.synchronize(fixture.archive).expect_ok();

    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let archive = open(&restarted, "Archive");
    let flags = fixture.flags_of(archive, fixture.uid());
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(archive.cast()) };

    assert_ne!(flags & CAMEL_MESSAGE_DELETED, 0, "the deletion is lost");
}

/// The user deletes a message in a folder, and then puts it back there from another one.
#[test]
fn a_message_that_comes_back_to_a_folder_is_not_deleted_there() {
    for (online, moves) in [(true, false), (true, true), (false, false), (false, true)] {
        let case = format!("online: {online}, moves: {moves}");
        let fixture = Fixture::start();
        let account_id = fixture.server.account_id();
        fixture.server.with_account_mut(account_id, |account| {
            account.create_mailbox("Trash", Some(role::TRASH), None);
        });
        fixture.list_folders();
        let copy =
            fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false);
        copy.expect_ok();
        fixture.refresh(fixture.archive);
        if !online {
            assert!(fixture.account.jmap().drop_connection());
        }
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_DELETED);

        let back =
            fixture.transfer_straight(fixture.archive, fixture.inbox, &[fixture.uid()], moves);
        back.expect_ok();

        let flags = fixture.flags_of(fixture.inbox, fixture.uid());
        assert_eq!(flags & CAMEL_MESSAGE_DELETED, 0, "{case}");
        if !online {
            fixture.reconnect();
        }
        for folder in [fixture.inbox, fixture.archive] {
            fixture.synchronize(folder).expect_ok();
        }
        let mut expected = BTreeMap::from([(fixture.inbox_id.clone(), true)]);
        if !moves {
            expected.insert(fixture.archive_id.clone(), true);
        }
        assert_eq!(
            fixture.mailboxes_on_server(fixture.uid()),
            expected,
            "{case}"
        );
    }
}

/// The same, but the row that the user deletes also waits for its copy into the other folder.
#[test]
fn a_message_that_comes_back_beside_its_waiting_copy_is_not_deleted_there() {
    for (online, moves) in [(true, false), (true, true), (false, false), (false, true)] {
        let case = format!("online: {online}, moves: {moves}");
        let fixture = Fixture::start();
        let account_id = fixture.server.account_id();
        fixture.server.with_account_mut(account_id, |account| {
            account.create_mailbox("Trash", Some(role::TRASH), None);
        });
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        let copy =
            fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false);
        copy.expect_ok();
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_DELETED);
        if online {
            fixture.reconnect();
        }

        let back =
            fixture.transfer_straight(fixture.archive, fixture.inbox, &[fixture.uid()], moves);
        back.expect_ok();

        let flags = fixture.flags_of(fixture.inbox, fixture.uid());
        assert_eq!(flags & CAMEL_MESSAGE_DELETED, 0, "{case}");
        fixture.reconnect();
        for folder in [fixture.inbox, fixture.archive] {
            fixture.synchronize(folder).expect_ok();
        }
        let mut expected = BTreeMap::from([(fixture.inbox_id.clone(), true)]);
        if !moves {
            expected.insert(fixture.archive_id.clone(), true);
        }
        let mailboxes = fixture.mailboxes_on_server(fixture.uid());
        assert_eq!(mailboxes, expected, "{case}");
    }
}

/// As above, and the process ends before the folder is saved again.
#[test]
fn a_message_that_comes_back_beside_its_waiting_copy_survives_a_crash() {
    let fixture = Fixture::restartable();
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());
    let copy = fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false);
    copy.expect_ok();
    fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_DELETED);
    save_summary(fixture.inbox);
    let back = fixture.transfer_straight(fixture.archive, fixture.inbox, &[fixture.uid()], false);
    back.expect_ok();

    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    let flags = fixture.flags_of(inbox, fixture.uid());
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(inbox.cast()) };
    assert_eq!(
        flags & CAMEL_MESSAGE_DELETED,
        0,
        "the message is hidden again"
    );
}

/// A move sends the star first. The server then refuses the move, and the process ends.
#[test]
fn a_star_that_a_refused_move_sent_is_on_disk() {
    let fixture = Fixture::restartable();
    let _no_push = fixture.server.hold_event_source();
    assert!(fixture.account.jmap().drop_connection());
    fixture.mark(fixture.inbox, fixture.uid(), eds_sys::CAMEL_MESSAGE_FLAGGED);
    save_summary(fixture.inbox);
    fixture.destination_destroyed_elsewhere();
    fixture.reconnect();
    assert!(!fixture.transfer(&[fixture.uid()], true).ok);

    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    // SAFETY: a live folder, whose reference on the row is released here.
    let known = unsafe {
        let uid = CString::new(fixture.uid().as_str()).unwrap();
        let info = camel_folder_summary_get(camel_folder_get_folder_summary(inbox), uid.as_ptr());
        let known = jmap_mail::message_info::server_keywords(info).expect("a row");
        g_object_unref(info.cast());
        known
    };
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(inbox.cast()) };
    assert!(
        known.iter().any(|name| *name == *"$flagged"),
        "the star would go out again"
    );
}

/// A row that was read offline and saved is not saved again for its mark only.
#[test]
fn an_offline_copy_of_a_read_message_survives_a_restart() {
    let fixture = Fixture::restartable();
    assert!(fixture.account.jmap().drop_connection());
    fixture.mark_read();
    save_summary(fixture.inbox);
    let copy = fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false);
    copy.expect_ok();

    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let folders = ["Inbox", "Archive"].map(|name| open(&restarted, name));
    let filings = folders.map(|folder| filing_of(folder, fixture.uid()));
    for folder in folders {
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(folder.cast()) };
    }
    assert!(filings[0].is_some(), "the source row lost the copy");
    assert!(filings[1].is_some(), "the destination row lost the copy");
}

/// A queued message has a filing of its own, and the user files it again
/// before a reconnect. The row holds one filing and the first destination has
/// no row, so the second filing is refused and the first one still lands.
#[test]
fn a_second_offline_filing_of_an_unsent_append_keeps_the_first() {
    for moves in [true, false] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        assert!(fixture.account.jmap().drop_connection());
        let appended = fixture.append_offline(fixture.inbox);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
            .expect_ok();

        let second = fixture.transfer_straight(fixture.inbox, projects, &[&appended], moves);

        assert!(!second.ok, "the second filing replaced the first one");
        drop(second);
        fixture.reconnect();
        fixture.synchronize(fixture.inbox).expect_ok();
        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            BTreeMap::from([
                (fixture.inbox_id.clone(), true),
                (fixture.archive_id.clone(), true)
            ]),
            "the first copy is missing (second filing moves: {moves})"
        );
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// As above, but the second filing has a connection, so it uploads the
/// message itself. The first filing must go out before the row can leave.
#[test]
fn a_filing_after_the_reconnect_sends_the_queued_copy_of_an_append_first() {
    for moves in [true, false] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        assert!(fixture.account.jmap().drop_connection());
        let appended = fixture.append_offline(fixture.inbox);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
            .expect_ok();
        fixture.reconnect();

        fixture
            .transfer_straight(fixture.inbox, projects, &[&appended], moves)
            .expect_ok();
        fixture.synchronize(fixture.inbox).expect_ok();

        let mut expected = BTreeMap::from([
            (fixture.archive_id.clone(), true),
            (fixture.projects_id.clone(), true),
        ]);
        if !moves {
            expected.insert(fixture.inbox_id.clone(), true);
        }
        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            expected,
            "the first copy is missing (second filing moves: {moves})"
        );
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// Saves a message while offline and copies it into the archive. At the
/// reconnect the upload lands, but the server fails at the copy. Gives back
/// the uid of the uploaded message.
fn upload_with_an_unsent_copy(fixture: &Fixture) -> Id {
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
        .expect_ok();
    fixture.reconnect();
    fixture
        .server
        .fail_next_method_with_status("Email/set", 500);
    assert!(
        !fixture.synchronize(fixture.inbox).ok,
        "the copy must fail after the upload"
    );
    let landed = listed(fixture.inbox)
        .into_iter()
        .find(|uid| uid != fixture.uid().as_str())
        .expect("the uploaded message has no row");
    assert_ne!(landed, appended.to_string(), "the upload did not land");
    Id::new(&landed)
}

/// The upload landed and its queued copy did not. Only the row in the first
/// folder carries that copy, so a second offline filing must not replace it.
#[test]
fn a_second_offline_filing_after_the_upload_keeps_the_first() {
    for moves in [true, false] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        let landed = upload_with_an_unsent_copy(&fixture);
        assert!(fixture.account.jmap().drop_connection());

        let second = fixture.transfer_straight(fixture.inbox, projects, &[&landed], moves);

        assert!(!second.ok, "the second filing replaced the first one");
        drop(second);
        fixture.reconnect();
        fixture.synchronize(fixture.inbox).expect_ok();
        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            BTreeMap::from([
                (fixture.inbox_id.clone(), true),
                (fixture.archive_id.clone(), true)
            ]),
            "the first copy is missing (second filing moves: {moves})"
        );
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// As above, but the second filing has a connection: the first copy goes out
/// before the second filing.
#[test]
fn a_second_filing_after_the_upload_sends_the_waiting_copy_first() {
    for moves in [true, false] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        let landed = upload_with_an_unsent_copy(&fixture);

        fixture
            .transfer_straight(fixture.inbox, projects, &[&landed], moves)
            .expect_ok();
        fixture.synchronize(fixture.inbox).expect_ok();

        let mut expected = BTreeMap::from([
            (fixture.archive_id.clone(), true),
            (fixture.projects_id.clone(), true),
        ]);
        if !moves {
            expected.insert(fixture.inbox_id.clone(), true);
        }
        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            expected,
            "the first copy is missing (second filing moves: {moves})"
        );
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// One request files the plain messages of a selection. A message that waits
/// for its upload, or for an earlier copy, needs that step first.
#[test]
fn a_selection_with_a_waiting_message_sends_what_waits_first() {
    for uploaded in [false, true] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        let mut expected = BTreeMap::from([(fixture.projects_id.clone(), true)]);
        let waiting = if uploaded {
            expected.insert(fixture.archive_id.clone(), true);
            upload_with_an_unsent_copy(&fixture)
        } else {
            assert!(fixture.account.jmap().drop_connection());
            let appended = fixture.append_offline(fixture.inbox);
            fixture.reconnect();
            appended
        };

        fixture
            .transfer_between(fixture.inbox, projects, &[fixture.uid(), &waiting], true)
            .expect_ok();

        assert_eq!(
            fixture.mailboxes_on_server(fixture.uid()),
            BTreeMap::from([(fixture.projects_id.clone(), true)])
        );
        assert_eq!(
            fixture.mailboxes_of_the_upload(),
            expected,
            "the message waits for its copy: {uploaded}"
        );
        assert!(listed(fixture.inbox).is_empty());
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// The same copy again asks for nothing new, so it is not refused.
#[test]
fn the_same_offline_copy_after_the_upload_is_not_refused() {
    let fixture = Fixture::start();
    let landed = upload_with_an_unsent_copy(&fixture);
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&landed], false)
        .expect_ok();
    assert_eq!(listed(fixture.archive), vec![landed.to_string()]);
}

/// A message that is on the server has a row in the first destination, and
/// that row carries the first copy. A second offline copy is thus queued.
#[test]
fn two_offline_copies_of_a_message_on_the_server_both_land() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    assert!(fixture.account.jmap().drop_connection());
    for destination in [fixture.archive, projects] {
        fixture
            .transfer_straight(fixture.inbox, destination, &[fixture.uid()], false)
            .expect_ok();
    }
    fixture.reconnect();
    for folder in [fixture.inbox, fixture.archive, projects] {
        fixture.synchronize(folder).expect_ok();
    }

    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        BTreeMap::from([
            (fixture.inbox_id.clone(), true),
            (fixture.archive_id.clone(), true),
            (fixture.projects_id.clone(), true)
        ])
    );
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(projects.cast()) };
}

/// A refusal that no retry can fix must roll the queued filing back, and show
/// the reason the server gave.
///
/// The destination row is a promise this provider made on its own, before
/// the server saw the move. A server that then refuses the filing breaks
/// that promise, so the walk of the destination folder takes the row away
/// again. A row left there would say "the message is here" for ever, for a
/// message the server never files.
#[test]
fn a_refused_filing_takes_the_destination_row_away_again() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    assert_eq!(
        listed(fixture.archive),
        vec![fixture.uid().to_string()],
        "the queued move must show in the destination before the refusal"
    );

    fixture.destination_destroyed_elsewhere();
    fixture.reconnect();
    let (synced, logs) = capture(|| fixture.synchronize(fixture.archive));

    assert!(
        !synced.ok,
        "a refusal that no retry can fix must be reported, not swallowed"
    );
    assert!(
        synced.message().contains("invalidProperties"),
        "the report must carry the reason of the server, got {:?}",
        synced.message()
    );
    assert!(
        listed(fixture.archive).is_empty(),
        "the promised destination row must go again when the server refuses"
    );
    assert!(
        has(&logs, Level::TRACE, "message", "rolled back filing"),
        "expected a rolled-back-filing trace event, got {logs:?}"
    );
}

/// The source row of a refused move stays where it is, because the message
/// never left that mailbox. Only its filing goes, so the next walk does not
/// send a request that the server refuses again.
#[test]
fn a_refused_move_keeps_the_row_it_came_from_and_stops_retrying() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.destination_destroyed_elsewhere();
    fixture.reconnect();
    assert!(
        !fixture.synchronize(fixture.inbox).ok,
        "a refusal that no retry can fix must be reported, not swallowed"
    );

    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a move the server refused must leave the message where it was"
    );
    let uid = CString::new(fixture.uid().as_str()).expect("a uid with no NUL");
    // SAFETY: a live folder with a summary, a NUL-terminated uid alive
    // across the call, and one reference to the row, released here.
    unsafe {
        let summary = camel_folder_get_folder_summary(fixture.inbox);
        let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
        assert!(!info.is_null(), "the refused move removed the source row");
        assert_eq!(
            camel_message_info_get_flags(info) & CAMEL_MESSAGE_FOLDER_FLAGGED,
            0,
            "a filing the server refused for good must leave the work list"
        );
        g_object_unref(info.cast());
    }
    assert!(
        fixture.synchronize(fixture.inbox).ok,
        "the second walk must send nothing, because the filing is gone"
    );
}

/// A refusal rolls back the hide from [`a_queued_move_hides_its_source_row`]
/// as well as the filing. Leaving the mark would strand the row looking
/// deleted forever, with no retry left to
/// clear it.
#[test]
fn a_refused_move_un_hides_its_source_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.destination_destroyed_elsewhere();
    fixture.reconnect();
    assert!(
        !fixture.synchronize(fixture.inbox).ok,
        "a refusal that no retry can fix must be reported, not swallowed"
    );

    assert_eq!(
        fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED,
        0,
        "a refused move must show its source row again"
    );
}

/// The destination row of a queued move must not inherit the hide mark of the
/// source row.
///
/// `queue_filing` marks the source row `CAMEL_MESSAGE_DELETED` to hide it,
/// and the destination row is a clone of that row, taken afterwards. A
/// clone that keeps the mark is hidden in the destination too, which leaves
/// the user with a message that shows in neither folder.
#[test]
fn a_queued_move_does_not_hide_its_destination_row() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    assert_eq!(
        fixture.flags_of(fixture.archive, fixture.uid()) & CAMEL_MESSAGE_DELETED,
        0,
        "a queued move must show its destination row, not hide it too"
    );
}

/// The user can move a message twice before the first move reaches the
/// server, because the first move already shows it in its new folder. The two
/// moves must land as one.
///
/// A request that files the message into the folder it only passed through
/// must not stay queued. Nothing orders the walks of two folders, so such a
/// request can reach the server after the request that files the message
/// into the folder the user chose last. The message then sits in both.
#[test]
fn a_message_moved_twice_while_offline_lands_only_in_the_last_folder() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    eprintln!(
        "DBG inbox rows before reconnect: {:?}",
        listed(fixture.inbox)
    );
    eprintln!(
        "DBG inbox flags {:x}",
        fixture.flags_of(fixture.inbox, fixture.uid())
    );
    fixture.reconnect();
    // The folder the message came from is walked first, the order a
    // reconnect flush takes when only that folder is open. Its row holds
    // the first move, and that is the request this test is about.
    fixture.synchronize(fixture.inbox).expect_ok();
    fixture.synchronize(projects).expect_ok();
    fixture.synchronize(fixture.archive).expect_ok();

    let mailboxes: Vec<Id> = fixture
        .mailboxes_on_server(fixture.uid())
        .keys()
        .cloned()
        .collect();
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(
        mailboxes,
        vec![fixture.archive_id.clone()],
        "a message moved twice while offline must land only where it went last"
    );
}

/// The folder a message only passed through keeps no row for it: the
/// message was never there on the server, and the row is the record of a
/// request that is now part of the second move.
#[test]
fn a_second_queued_move_empties_the_folder_it_passed_through() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    let passed_through = listed(projects);
    let landed = listed(fixture.archive);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert!(
        passed_through.is_empty(),
        "the folder the message passed through must keep no row, got {passed_through:?}"
    );
    assert_eq!(
        landed,
        vec![fixture.uid().to_string()],
        "the second move must show the message where it went last"
    );
}

/// Moves the message to Projects while offline, or copies it, and goes online.
/// The two rows then hold the same filing.
fn queued_into_projects(fixture: &Fixture, moves: bool) -> *mut CamelFolder {
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], moves)
        .expect_ok();
    fixture.reconnect();
    projects
}

/// The mailboxes of the message on the server, after a walk of the inbox and
/// of `projects`. This releases `projects`.
fn mailboxes_after_all_walks(fixture: &Fixture, projects: *mut CamelFolder) -> Vec<Id> {
    fixture.synchronize(fixture.inbox).expect_ok();
    fixture.synchronize(projects).expect_ok();
    // SAFETY: the reference that `queued_into_projects` took.
    unsafe { g_object_unref(projects.cast()) };
    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    mailboxes.keys().cloned().collect()
}

/// The walk of the destination lands a queued move while the source folder is
/// closed. A later move must not be undone by the row in the source folder.
#[test]
fn a_landed_move_is_not_sent_again_from_the_source_folder() {
    let fixture = Fixture::start();
    let projects = queued_into_projects(&fixture, true);
    fixture.synchronize(projects).expect_ok();
    fixture
        .transfer_between(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    assert_eq!(
        mailboxes_after_all_walks(&fixture, projects),
        vec![fixture.archive_id.clone()],
        "the row in the source folder brought the message back"
    );
    assert!(listed(fixture.inbox).is_empty(), "the hidden row must go");
}

/// Evolution marks the source row as read after an offline move. That mark is
/// on no other row, so it must reach the server before the row goes away.
#[test]
fn a_read_mark_on_the_source_row_is_sent_when_the_destination_lands_the_move() {
    let fixture = Fixture::start();
    // The refresh of a reconnect would send the mark itself.
    let _no_push = fixture.server.hold_event_source();
    let projects = queued_into_projects(&fixture, true);
    fixture.mark_read();
    fixture.synchronize(projects).expect_ok();
    // SAFETY: the reference that `queued_into_projects` took.
    unsafe { g_object_unref(projects.cast()) };
    assert!(listed(fixture.inbox).is_empty(), "the hidden row must go");
    let keywords = fixture.keywords_on_server(fixture.uid());
    assert_eq!(keywords.get("$seen"), Some(&true), "the read mark is lost");
}

/// Two walks at the same time each settle a row in the other folder. They must
/// not wait for each other, and the message must land once.
#[test]
fn the_walks_of_both_folders_at_the_same_time_land_the_move_once() {
    struct Walk(*mut CamelFolder);
    // SAFETY: the folder lives until the scope below ends, and Camel locks it.
    unsafe impl Send for Walk {}

    for _ in 0..20 {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        let projects = queued_into_projects(&fixture, true);
        std::thread::scope(|scope| {
            for walk in [Walk(fixture.inbox), Walk(projects)] {
                scope.spawn(move || {
                    let walk = walk;
                    let mut error: *mut GError = ptr::null_mut();
                    // SAFETY: a live folder, and an out-parameter that is NULL.
                    unsafe {
                        camel_folder_synchronize_sync(walk.0, GFALSE, ptr::null_mut(), &mut error);
                    }
                    assert!(error.is_null(), "the walk failed");
                });
            }
        });
        assert_eq!(listed(projects), vec![fixture.uid().to_string()]);
        assert!(listed(fixture.inbox).is_empty());
        assert_eq!(
            mailboxes_after_all_walks(&fixture, projects),
            vec![fixture.projects_id.clone()]
        );
    }
}

/// The message list of the source folder, if it is open, drops the hidden row.
#[test]
fn a_landed_move_is_announced_in_the_source_folder() {
    let context = Context::push();
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    let projects = queued_into_projects(&fixture, true);
    let fixture = fixture.watched(&context, |fixture| fixture.inbox);
    fixture.synchronize(projects).expect_ok();
    let removed: Vec<String> = emissions(&context)
        .into_iter()
        .flat_map(|emission| emission.removed)
        .collect();
    // SAFETY: the reference that `queued_into_projects` took.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(removed, vec![fixture.uid().to_string()]);
}

/// A crash after the walk must not leave the landed copy on the source row.
#[test]
fn a_landed_copy_leaves_the_summary_database_of_the_source_folder() {
    let fixture = Fixture::restartable();
    let _no_push = fixture.server.hold_event_source();
    let projects = queued_into_projects(&fixture, false);
    save_summary(fixture.inbox);
    fixture.synchronize(projects).expect_ok();
    // SAFETY: the reference that `queued_into_projects` took.
    unsafe { g_object_unref(projects.cast()) };

    // The first store is still open, so nothing else has saved the row.
    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    let filing = filing_of(inbox, fixture.uid());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(inbox.cast()) };
    assert_eq!(filing, None, "the next start would send the copy again");
}

/// The same for the row that sent the filing: in a walk of its folder, and before a copy
/// back into the inbox.
#[test]
fn a_landed_filing_leaves_the_summary_database_of_its_own_folder() {
    type Step = fn(&Fixture, *mut CamelFolder);
    let steps: [(&str, bool, &str, Step); 3] = [
        ("copy", false, "Inbox", |fixture, _| {
            fixture.synchronize(fixture.inbox).expect_ok();
        }),
        ("move", true, "Projects", |fixture, projects| {
            fixture.synchronize(projects).expect_ok();
        }),
        ("copy back", true, "Projects", |fixture, projects| {
            fixture
                .transfer_between(projects, fixture.inbox, &[fixture.uid()], false)
                .expect_ok();
        }),
    ];
    let left: Vec<_> = steps
        .into_iter()
        .filter_map(|(name, moves, path, step)| {
            let fixture = Fixture::restartable();
            let _no_push = fixture.server.hold_event_source();
            let projects = queued_into_projects(&fixture, moves);
            save_summary(fixture.inbox);
            save_summary(projects);
            step(&fixture, projects);

            let restarted = Account::open_at(fixture.account.directory());
            restarted.set_online(false);
            let folder = open(&restarted, path);
            let filing = filing_of(folder, fixture.uid());
            // SAFETY: the references of `open` and `queued_into_projects`.
            unsafe {
                g_object_unref(folder.cast());
                g_object_unref(projects.cast());
            }
            filing.map(|filing| (name, filing))
        })
        .collect();
    assert_eq!(left, [], "the next start would send these again");
}

/// The same for the row in the destination, when the source folder lands the
/// move and a different client then moves the message.
#[test]
fn a_landed_move_is_not_sent_again_from_the_destination_folder() {
    let fixture = Fixture::start();
    let projects = queued_into_projects(&fixture, true);
    fixture.synchronize(fixture.inbox).expect_ok();
    fixture.move_on_server(fixture.uid(), &fixture.archive_id);
    assert_eq!(
        mailboxes_after_all_walks(&fixture, projects),
        vec![fixture.archive_id.clone()],
        "the row in the destination folder brought the message back"
    );
}

/// The same for a copy: the row in the source folder stays, with no filing.
#[test]
fn a_landed_copy_is_not_sent_again_from_the_source_folder() {
    let fixture = Fixture::start();
    let projects = queued_into_projects(&fixture, false);
    fixture.synchronize(projects).expect_ok();
    fixture
        .transfer_between(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    assert_eq!(filing_of(fixture.inbox, fixture.uid()), None);
    let mut expected = [fixture.inbox_id.clone(), fixture.archive_id.clone()];
    expected.sort();
    assert_eq!(mailboxes_after_all_walks(&fixture, projects), expected);
}

/// After the reconnect, the user moves the message on before the walk sent the
/// first move.
#[test]
fn a_move_after_the_reconnect_sends_the_queued_move_first() {
    let fixture = Fixture::start();
    let projects = queued_into_projects(&fixture, true);
    fixture
        .transfer_between(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    assert_eq!(
        mailboxes_after_all_walks(&fixture, projects),
        vec![fixture.archive_id.clone()],
        "a message moved twice must land only where it went last"
    );
}

/// A second queued move back into the folder the message came from cancels
/// the first one. The message never left that mailbox, so there is nothing
/// left to ask the server for, and the source row shows again.
#[test]
fn a_queued_move_back_to_the_source_cancels_itself() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.inbox, &[fixture.uid()], true)
        .expect_ok();

    let hidden = fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED;
    fixture.reconnect();
    let walked = fixture.synchronize(fixture.inbox).ok;
    let mailboxes: Vec<Id> = fixture
        .mailboxes_on_server(fixture.uid())
        .keys()
        .cloned()
        .collect();
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(hidden, 0, "a move that came back must show its row again");
    assert!(walked, "the walk must send nothing and report no failure");
    assert_eq!(
        mailboxes,
        vec![fixture.inbox_id.clone()],
        "a move that came back must leave the message where it started"
    );
}

/// A copy out of a folder that the message is only queued into stays a
/// copy. The queued move must still land, and the message must end in both
/// mailboxes.
///
/// `queue_filing` joined the two filings whenever the waiting one was a
/// move, whatever the new one asked for. The copy became a move, so the
/// message left the folder the user had just copied it out of.
#[test]
fn a_copy_out_of_a_queued_move_lands_in_both_mailboxes() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();
    fixture.synchronize(projects).expect_ok();
    fixture.synchronize(fixture.archive).expect_ok();

    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert!(
        mailboxes.contains_key(&fixture.projects_id),
        "the copy must leave the message where the move put it, got {mailboxes:?}"
    );
    assert!(
        mailboxes.contains_key(&fixture.archive_id),
        "the copy must also file the message where it went, got {mailboxes:?}"
    );
    assert!(
        !mailboxes.contains_key(&fixture.inbox_id),
        "the move must still take the message out of the inbox, got {mailboxes:?}"
    );
}

/// A delta must not take away the row that a queued filing lives on. The
/// server does not have that filing yet, so every delta until it lands says
/// the mailbox does not hold the message. The row is the only record of the
/// filing, so a removal here loses the move or the copy of the user, with no
/// notice at all.
///
/// `apply_listing` already keeps such a row. `apply_delta` did not, and the
/// delta path is the one a push or a refresh timer takes, so it can arrive
/// between the moment the row is queued and the walk that sends it. That
/// made `a_copy_out_of_a_queued_move_lands_in_both_mailboxes` above fail
/// about one run in three: the move landed, which moved the state of the
/// server, and the next delta then took the queued copy away.
#[test]
fn a_delta_keeps_the_row_a_queued_filing_lives_on() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    // The archive needs a state of its own, or the refresh below lists the
    // mailbox instead of asking for a delta.
    fixture.refresh(fixture.archive);
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    fixture.reconnect();
    // The move lands first. The server then holds the message in Projects
    // alone, so the delta below tells the archive that the message is not
    // in it.
    fixture.synchronize(fixture.inbox).expect_ok();
    fixture.refresh(fixture.archive);

    assert!(
        subject_in(fixture.archive, fixture.uid()).is_some(),
        "the delta took away the row that the queued copy lives on"
    );
    assert_eq!(
        filing_of(fixture.archive, fixture.uid()),
        Some(Filing::copied_into(fixture.archive_id.clone())),
        "the delta took the queued copy off the row it lives on"
    );

    fixture.synchronize(fixture.archive).expect_ok();
    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert!(
        mailboxes.contains_key(&fixture.archive_id),
        "the copy never reached the server, got {mailboxes:?}"
    );
}

/// The folder a message is copied out of keeps its row, even when that row
/// itself waits for a queued move. A copy takes no row away.
#[test]
fn a_copy_out_of_a_queued_move_keeps_the_row_it_came_from() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], false)
        .expect_ok();

    let copied_from = listed(projects);
    let landed = listed(fixture.archive);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(
        copied_from,
        vec![fixture.uid().to_string()],
        "a copy must keep the row it came from, got {copied_from:?}"
    );
    assert_eq!(
        landed,
        vec![fixture.uid().to_string()],
        "the copy must show the message in the folder it went to"
    );
}

/// The row that holds the first of two queued moves must reach the summary
/// database with the joined filing. The second move rewrites that row in a
/// folder of its own, and the user can quit before the filing is sent.
///
/// `rewrite_origin_row` changed no Camel-visible bit of that row, because
/// the first move had already set the only one it writes. Nothing marked
/// the row for a save. The database kept the first move alone, so a
/// restarted process filed the message into the folder it only passes
/// through as well as into the folder the user chose.
#[test]
fn a_rechained_filing_reaches_the_summary_database() {
    let fixture = Fixture::restartable();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    // The save that the folder makes on its own, between the two moves.
    save_summary(fixture.inbox);
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    save_summary(fixture.inbox);

    let directory = fixture.account.directory();
    let uid = fixture.uid().clone();
    let joined = Filing::moved(fixture.inbox_id.clone(), fixture.archive_id.clone());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    drop(fixture);

    // A new store at the same directory, offline, as a restarted process
    // with no network has.
    let restarted = Account::open_at(directory);
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    let filing = filing_of(inbox, &uid);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(inbox.cast()) };
    assert_eq!(
        filing,
        Some(joined),
        "a restart must find the joined filing, not the move it replaced"
    );
}

/// A copy into a folder, then a move out of that same folder before the copy
/// lands, must still land the message in the copy's source and in the move's
/// destination, and nowhere else.
///
/// `queue_filing` found no `out_of_mailbox` on the waiting copy, so it fell
/// through and overwrote the row with a plain move, instead of rechaining
/// onto the row that holds the copy. The row the message copied out of kept
/// its own, now stale, copy filing. Depending on which folder's walk reached
/// the server last, the message could end up in all three mailboxes:
/// `AUDIT-FFI-20261115.md`'s F3.
#[test]
fn a_copy_then_a_move_out_of_it_keeps_the_source_and_lands_once() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], false)
        .expect_ok();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    let waypoint = listed(projects);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(
        waypoint,
        Vec::<String>::new(),
        "the folder the message only passed through keeps no row, got {waypoint:?}"
    );

    fixture.reconnect();
    // Archive's walk before Inbox's: on the pre-fix code, this is the walk
    // order that lets the stale copy Inbox's own row still carries land
    // last and put the message back in the waypoint. The fix must hold in
    // either order; this is the one that catches a regression.
    fixture.synchronize(fixture.archive).expect_ok();
    fixture.synchronize(fixture.inbox).expect_ok();

    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    assert!(
        mailboxes.contains_key(&fixture.inbox_id),
        "the copy's source must keep the message, got {mailboxes:?}"
    );
    assert!(
        mailboxes.contains_key(&fixture.archive_id),
        "the move must land the message where it went, got {mailboxes:?}"
    );
    assert!(
        !mailboxes.contains_key(&fixture.projects_id),
        "the waypoint must not keep a copy of the message, got {mailboxes:?}"
    );
}

/// The row that holds the original copy must reach the summary database with
/// the joined filing, the same guarantee
/// [`a_rechained_filing_reaches_the_summary_database`] already gives a move
/// chain.
#[test]
fn a_rechained_copy_reaches_the_summary_database() {
    let fixture = Fixture::restartable();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], false)
        .expect_ok();
    save_summary(fixture.inbox);
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    save_summary(fixture.inbox);

    let directory = fixture.account.directory();
    let uid = fixture.uid().clone();
    let joined = Filing::copied_from(fixture.inbox_id.clone(), fixture.archive_id.clone());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    drop(fixture);

    // A new store at the same directory, offline, as a restarted process
    // with no network has.
    let restarted = Account::open_at(directory);
    restarted.set_online(false);
    let inbox = open(&restarted, "Inbox");
    let filing = filing_of(inbox, &uid);
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(inbox.cast()) };
    assert_eq!(
        filing,
        Some(joined),
        "a restart must find the joined copy, not the move it replaced"
    );
}

/// A copy queued beside a row that is itself still waiting for an earlier
/// move must not let a later move out of the copy's destination rechain
/// onto that other row: the other row does not carry the copy, only its own
/// move, and a rechain that ignores this overwrites the move with the copy
/// chain's own filing, corrupting it.
///
/// `queue_filing`'s "copy beside a waiting filing" branch returned the new
/// filing with a `copy_source` naming the row it was copied from, as if
/// that row held the copy. It does not: only the new destination row does.
/// A later move out of that destination then rechained onto the wrong row.
///
/// The later move goes back to the inbox, so the first move becomes a copy.
#[test]
fn a_copy_beside_a_waiting_move_does_not_let_a_later_move_corrupt_that_move() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());

    // Projects's row now waits for the queued Inbox -> Projects move.
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
        .expect_ok();
    // A copy out of that waiting row: "copy beside a waiting filing".
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], false)
        .expect_ok();
    // A move back out of the copy's destination, before it lands.
    fixture
        .transfer_straight(fixture.archive, fixture.inbox, &[fixture.uid()], true)
        .expect_ok();

    let still_waiting = filing_of(projects, fixture.uid());
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(
        still_waiting,
        Some(Filing::copied_from(
            fixture.inbox_id.clone(),
            fixture.projects_id.clone()
        )),
        "the first filing must still go to Projects, but not out of the inbox again"
    );

    fixture.reconnect();
    fixture.synchronize(fixture.archive).expect_ok();
    fixture.synchronize(fixture.inbox).expect_ok();

    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    assert!(
        mailboxes.contains_key(&fixture.projects_id),
        "the original move must still land, got {mailboxes:?}"
    );
    assert!(
        mailboxes.contains_key(&fixture.inbox_id),
        "the last move must land, got {mailboxes:?}"
    );
    assert!(
        !mailboxes.contains_key(&fixture.archive_id),
        "the detour through the copy's destination must leave no trace, got {mailboxes:?}"
    );
}

/// The user copied the message and then moved the original. The original row
/// is hidden and carries its move, so a move of the copy must not replace it:
/// a hidden row with no move goes to the trash.
#[test]
fn a_move_of_a_copy_keeps_a_newer_move_of_the_original() {
    let fixture = Fixture::start();
    let account_id = fixture.server.account_id().clone();
    let (later, trash) = fixture
        .server
        .with_account_mut(account_id.clone(), |account| {
            (
                account.create_mailbox("Later", None, None),
                account.create_mailbox("Trash", Some(role::TRASH), None),
            )
        });
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    let later_folder = open(&fixture.account, "Later");
    assert!(fixture.account.jmap().drop_connection());
    for (from, to, moves) in [
        (fixture.inbox, projects, false),
        (fixture.inbox, fixture.archive, true),
        (projects, later_folder, true),
    ] {
        fixture
            .transfer_straight(from, to, &[fixture.uid()], moves)
            .expect_ok();
    }
    let kept = filing_of(fixture.inbox, fixture.uid());

    // Another client deleted the folder of the copy.
    fixture
        .server
        .with_account_mut(account_id.clone(), |account| {
            account.mailboxes.transaction(|all| all.destroy(&later));
        });
    fixture.reconnect();
    let _ = fixture.synchronize(fixture.inbox);
    let _ = fixture.synchronize(fixture.archive);
    // SAFETY: the references this test took from `get_folder_sync`.
    unsafe {
        g_object_unref(projects.cast());
        g_object_unref(later_folder.cast());
    }

    let mailboxes = fixture.mailboxes_on_server(fixture.uid());
    assert!(!mailboxes.contains_key(&trash), "got {mailboxes:?}");
    assert!(mailboxes.contains_key(&fixture.archive_id));
    let moved = Filing::moved(fixture.inbox_id.clone(), fixture.archive_id.clone());
    assert_eq!(kept, Some(moved));
}

/// The user copies the message and then moves the original into the same
/// folder. A move out of that folder moves the one message that is left.
#[test]
fn a_move_out_of_a_folder_with_the_copy_and_the_original_takes_both() {
    for back in [false, true] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        let (last, last_id) = match back {
            false => (fixture.archive, &fixture.archive_id),
            true => (fixture.inbox, &fixture.inbox_id),
        };
        for (from, to, moves) in [
            (fixture.inbox, projects, false),
            (fixture.inbox, projects, true),
            (projects, last, true),
        ] {
            fixture
                .transfer_straight(from, to, &[fixture.uid()], moves)
                .expect_ok();
        }

        fixture.reconnect();
        fixture.synchronize(fixture.archive).expect_ok();
        let mailboxes = mailboxes_after_all_walks(&fixture, projects);
        assert_eq!(mailboxes, vec![last_id.clone()], "back: {back}");
    }
}

/// Offline, the user copies a message and then moves the original into the same folder.
/// A later step out of that folder must not be undone by the walk of the inbox.
#[test]
fn a_move_after_a_copy_into_the_same_folder_is_sent_one_time() {
    for deletes in [false, true] {
        let fixture = Fixture::start();
        let trash_id = fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.seed_mailbox("Trash", Some(role::TRASH))
            });
        let projects = open(&fixture.account, "Projects");
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        for moves in [false, true] {
            fixture.transfer(&[fixture.uid()], moves).expect_ok();
        }

        fixture.reconnect();
        let expected = if deletes {
            fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_DELETED);
            fixture.synchronize(fixture.archive).expect_ok();
            fixture.synchronize(fixture.archive).expect_ok();
            trash_id
        } else {
            fixture
                .transfer_between(fixture.archive, projects, &[fixture.uid()], true)
                .expect_ok();
            fixture.projects_id.clone()
        };

        let mailboxes = mailboxes_after_all_walks(&fixture, projects);
        assert_eq!(mailboxes, vec![expected], "deletes: {deletes}");
        assert!(listed(fixture.inbox).is_empty(), "deletes: {deletes}");
    }
}

/// Offline, the user copies a message into a folder that has it, and then moves it out
/// of that folder. The copy must not go out after the move.
#[test]
fn an_offline_copy_into_a_folder_with_the_message_does_not_undo_a_later_move() {
    let fixture = Fixture::start();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    fixture.transfer(&[fixture.uid()], false).expect_ok();
    fixture.refresh(fixture.archive);
    assert!(fixture.account.jmap().drop_connection());
    let again = fixture.transfer(&[fixture.uid()], false);
    again.expect_ok();
    assert_eq!(again.reported(), [Some(fixture.uid().to_string())]);
    fixture
        .transfer_between(fixture.archive, projects, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.archive).expect_ok();
    let mut expected = vec![fixture.inbox_id.clone(), fixture.projects_id.clone()];
    expected.sort();
    assert_eq!(mailboxes_after_all_walks(&fixture, projects), expected);
}

/// Another client took the message out of the folder, and no refresh has shown that yet.
/// The copy must still reach the server, or the removal of the original destroys it.
#[test]
fn an_offline_copy_into_a_folder_with_an_old_row_keeps_the_message() {
    let context = Context::push();
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], false)
        .expect_ok();
    fixture.refresh(projects);
    // A refresh of the inbox also refreshes each open folder.
    close(&context, projects);
    let account_id = fixture.server.account_id().clone();
    fixture.server.with_account_mut(account_id, |account| {
        let mut email = account.emails.get(fixture.uid()).unwrap().clone();
        email.mailbox_ids = Some([(fixture.inbox_id.clone(), true)].into());
        account
            .emails
            .transaction(|all| all.update(fixture.uid(), email));
    });
    fixture.refresh(fixture.inbox);

    assert!(fixture.account.jmap().drop_connection());
    let projects = open(&fixture.account, "Projects");
    assert_eq!(listed(projects).len(), 1, "the row must be old");
    fixture
        .transfer_straight(fixture.inbox, projects, &[fixture.uid()], false)
        .expect_ok();
    fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_DELETED);
    fixture.expunge(fixture.inbox).expect_ok();
    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();
    // SAFETY: the reference of `open`.
    unsafe { g_object_unref(projects.cast()) };

    let kept = fixture
        .server
        .with_account_mut(fixture.server.account_id().clone(), |account| {
            let email = account.emails.get(fixture.uid());
            email.and_then(|email| email.mailbox_ids.clone())
        });
    let kept = kept.expect("the message must not be destroyed");
    assert!(kept.contains_key(&fixture.projects_id));
}

/// Offline, two folders have a copy that waits for the same folder. A move out of there
/// takes both back, also when the user deleted the message there before.
#[test]
fn an_offline_move_out_of_a_folder_takes_back_each_copy_into_it() {
    for deleted in [false, true] {
        let fixture = Fixture::restartable();
        let _no_push = fixture.server.hold_event_source();
        let account_id = fixture.server.account_id().clone();
        let later_id = fixture.server.with_account_mut(account_id, |account| {
            account.create_mailbox("Later", None, None)
        });
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        let later = open(&fixture.account, "Later");
        let copy = |from, to, moves| {
            fixture
                .transfer_straight(from, to, &[fixture.uid()], moves)
                .expect_ok();
        };
        copy(fixture.inbox, later, false);
        fixture.refresh(later);
        if deleted {
            copy(fixture.inbox, fixture.archive, false);
            fixture.refresh(fixture.archive);
        }
        assert!(fixture.account.jmap().drop_connection());
        if deleted {
            fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_DELETED);
        }
        copy(fixture.inbox, fixture.archive, false);
        copy(later, fixture.archive, false);
        copy(fixture.archive, projects, true);

        // A crash now must not bring the copy back.
        let restarted = Account::open_at(fixture.account.directory());
        restarted.set_online(false);
        let inbox = open(&restarted, "Inbox");
        let waiting = filing_of(inbox, fixture.uid());
        // SAFETY: the reference of `open`.
        unsafe { g_object_unref(inbox.cast()) };
        if deleted {
            assert_eq!(waiting, None);
        }

        fixture.reconnect();
        fixture.synchronize(fixture.archive).expect_ok();
        fixture.synchronize(later).expect_ok();
        // SAFETY: the reference of `open`.
        unsafe { g_object_unref(later.cast()) };
        let mut expected = vec![
            fixture.inbox_id.clone(),
            fixture.projects_id.clone(),
            later_id,
        ];
        expected.sort();
        let mailboxes = mailboxes_after_all_walks(&fixture, projects);
        assert_eq!(mailboxes, expected, "deleted: {deleted}");
    }
}

/// A folder has the message already. Offline, the user moves the original into it, and
/// then moves the message on. The first move must not put it back there.
#[test]
fn an_offline_move_into_a_folder_with_the_message_goes_on_with_a_later_move() {
    for back in [false, true] {
        let fixture = Fixture::restartable();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        fixture.transfer(&[fixture.uid()], false).expect_ok();
        fixture.refresh(fixture.archive);
        assert!(fixture.account.jmap().drop_connection());
        fixture.transfer(&[fixture.uid()], true).expect_ok();
        let (last, last_id) = match back {
            true => (fixture.inbox, &fixture.inbox_id),
            false => (projects, &fixture.projects_id),
        };
        fixture
            .transfer_straight(fixture.archive, last, &[fixture.uid()], true)
            .expect_ok();

        // A crash now must not bring the first move back.
        let restarted = Account::open_at(fixture.account.directory());
        restarted.set_online(false);
        let inbox = open(&restarted, "Inbox");
        let waiting = filing_of(inbox, fixture.uid());
        // SAFETY: the reference of `open`.
        unsafe { g_object_unref(inbox.cast()) };
        let joined = Filing::moved(fixture.inbox_id.clone(), last_id.clone());
        assert_eq!(waiting, (!back).then_some(joined));
        let hidden = fixture.flags_of(fixture.inbox, fixture.uid()) & CAMEL_MESSAGE_DELETED != 0;
        assert_eq!(hidden, !back);

        fixture.reconnect();
        fixture.synchronize(fixture.archive).expect_ok();
        let mailboxes = mailboxes_after_all_walks(&fixture, projects);
        assert_eq!(mailboxes, std::slice::from_ref(last_id), "back: {back}");
    }
}

/// The server gets a queued filing, but its answer is lost. The user then goes offline
/// and files the message on, or back. The server can have the message in the folder in
/// the middle or not, and the last step counts in both cases.
#[test]
fn a_filing_that_got_no_answer_does_not_undo_the_next_one() {
    let cases = [false, true].into_iter().flat_map(|first_moves| {
        [true, false].into_iter().flat_map(move |answer| {
            [false, true].into_iter().flat_map(move |from_inbox| {
                ["move on", "move back", "copy back"]
                    .into_iter()
                    .map(move |next| (first_moves, answer, from_inbox, next))
            })
        })
    });
    let mut wrong = Vec::new();
    for (first_moves, answer, from_inbox, next) in cases {
        let case =
            format!("moves {first_moves}, answer lost {answer}, inbox walk {from_inbox}, {next}");
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        assert!(fixture.account.jmap().drop_connection());
        fixture.transfer(&[fixture.uid()], first_moves).expect_ok();

        let faults = fixture.reconnect_with_faults();
        let fault = match answer {
            true => Fault::DropResponse,
            false => Fault::DropRequest,
        };
        faults.on_next("Email/set", fault);
        let walked = match from_inbox {
            true => fixture.inbox,
            false => fixture.archive,
        };
        assert!(!fixture.synchronize(walked).ok, "{case}");
        assert!(fixture.account.jmap().drop_connection());
        let into = match next {
            "move on" => projects,
            _ => fixture.inbox,
        };
        fixture
            .transfer_straight(fixture.archive, into, &[fixture.uid()], next != "copy back")
            .expect_ok();

        fixture.reconnect();
        // The walk that failed goes first.
        fixture.synchronize(walked).expect_ok();
        fixture.synchronize(fixture.archive).expect_ok();
        let mut mailboxes = mailboxes_after_all_walks(&fixture, projects);
        let mut expected = match (first_moves, next) {
            (true, "move on") => vec![fixture.projects_id.clone()],
            (false, "move on") => vec![fixture.inbox_id.clone(), fixture.projects_id.clone()],
            (_, "move back") => vec![fixture.inbox_id.clone()],
            _ => vec![fixture.inbox_id.clone(), fixture.archive_id.clone()],
        };
        mailboxes.sort();
        expected.sort();
        if mailboxes != expected {
            wrong.push(format!("{case}: {mailboxes:?}, not {expected:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Offline, the user files messages into a folder that has them already. That folder does
/// not wait for the filing. Then the user takes them out of it, before or after the
/// reconnect. The older filing must not put them back, in each order of the walks.
#[test]
fn a_late_filing_does_not_undo_a_later_step_in_its_destination() {
    let mut wrong = Vec::new();
    for first_moves in [true, false] {
        for when in ["online", "after a restart", "offline", "inbox first"] {
            for step in ["move on", "move back", "delete", "junk"] {
                let (found, expected) = step_after_a_late_filing(first_moves, when, step);
                for mailboxes in found.into_iter().filter(|found| *found != expected) {
                    let case = format!("moves {first_moves}, {when}, {step}");
                    wrong.push(format!("{case}: {mailboxes:?}, not {expected:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The mailboxes of the two messages after all walks, and the expected ones.
fn step_after_a_late_filing(first_moves: bool, when: &str, step: &str) -> (Vec<Vec<Id>>, Vec<Id>) {
    let account = Account::open().keep_directory();
    let fixture = Fixture::seeded_on(2, MockServer::builder(), account);
    let _no_push = fixture.server.hold_event_source();
    let account_id = fixture.server.account_id().clone();
    let [trash_id, junk_id] = fixture.server.with_account_mut(account_id, |account| {
        [("Trash", role::TRASH), ("Junk", role::JUNK)]
            .map(|(name, role)| account.create_mailbox(name, Some(role), None))
    });
    let uids: Vec<&Id> = fixture.uids.iter().collect();
    fixture.list_folders();
    let listed_before = open(&fixture.account, "Projects");
    fixture.transfer(&uids, false).expect_ok();
    fixture.refresh(fixture.archive);
    assert!(fixture.account.jmap().drop_connection());
    fixture.transfer(&uids, first_moves).expect_ok();

    let restarted =
        (when == "after a restart").then(|| Account::open_at(fixture.account.directory()));
    let account = restarted.as_ref().unwrap_or(&fixture.account);
    let connect = || {
        let client = Client::connect(fixture.server.origin(), Credentials::none());
        let sync = MailSync::new(client.expect("connected"), fixture.server.account_id());
        account.connect(sync);
    };
    let offline = matches!(when, "offline" | "inbox first");
    if !offline {
        connect();
    }
    let [inbox, archive, projects] =
        ["Inbox", "Archive", "Projects"].map(|path| open(account, path));
    let step_into = |folder| {
        let step = fixture.transfer_straight(archive, folder, &uids, true);
        step.expect_ok();
    };
    let click = |flags| {
        for uid in &uids {
            fixture.click(archive, uid, flags, true);
        }
        fixture.synchronize(archive).expect_ok();
    };
    let last = match step {
        "move on" => {
            step_into(projects);
            &fixture.projects_id
        }
        "move back" => {
            step_into(inbox);
            &fixture.inbox_id
        }
        "delete" => {
            click(CAMEL_MESSAGE_DELETED);
            &trash_id
        }
        _ => {
            click(CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_JUNK_LEARN);
            &junk_id
        }
    };
    if offline {
        connect();
    }
    let walks = match when {
        "inbox first" => [inbox, archive, projects],
        _ => [archive, inbox, projects],
    };
    for folder in walks {
        fixture.synchronize(folder).expect_ok();
    }

    let mut expected = match (first_moves, step) {
        (true, _) | (_, "move back") => vec![last.clone()],
        // A message that is in a different folder too does not go into the trash.
        (false, "delete") => vec![fixture.inbox_id.clone()],
        (false, _) => vec![fixture.inbox_id.clone(), last.clone()],
    };
    expected.sort();
    let found = uids.iter().map(|uid| {
        let mailboxes = fixture.mailboxes_on_server(uid);
        mailboxes.keys().cloned().collect()
    });
    let found = found.collect();
    for folder in walks.into_iter().chain([listed_before]) {
        // SAFETY: the references of `open`.
        unsafe { g_object_unref(folder.cast()) };
    }
    (found, expected)
}

/// Offline, the user files a message into one folder from two others. The new row there
/// carries only the first filing. The second one must not undo a later step.
#[test]
fn a_second_late_filing_does_not_undo_a_later_step() {
    let mut wrong = Vec::new();
    for first_moves in [true, false] {
        for step in ["move on", "junk"] {
            for origins_first in [true, false] {
                let fixture = Fixture::start();
                let _no_push = fixture.server.hold_event_source();
                let account_id = fixture.server.account_id().clone();
                let [later_id, last_id, junk_id] =
                    fixture.server.with_account_mut(account_id, |account| {
                        [("Later", None), ("Last", None), ("Junk", Some(role::JUNK))]
                            .map(|(name, role)| account.create_mailbox(name, role, None))
                    });
                fixture.list_folders();
                let [projects, later, last_folder] =
                    ["Projects", "Later", "Last"].map(|path| open(&fixture.account, path));
                show_in_both(&fixture);
                assert!(fixture.account.jmap().drop_connection());
                let file = |from, to, moves| {
                    let step = fixture.transfer_straight(from, to, &[fixture.uid()], moves);
                    step.expect_ok();
                };
                file(fixture.inbox, projects, first_moves);
                file(fixture.archive, projects, true);
                let last = match step {
                    "move on" => {
                        file(projects, later, true);
                        fixture.reconnect();
                        file(later, last_folder, true);
                        &last_id
                    }
                    _ => {
                        let marks = CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_JUNK_LEARN;
                        fixture.click(projects, fixture.uid(), marks, true);
                        fixture.synchronize(projects).expect_ok();
                        fixture.reconnect();
                        &junk_id
                    }
                };
                let mut walks = [fixture.inbox, fixture.archive, projects, later, last_folder];
                if !origins_first {
                    walks.reverse();
                }
                for folder in walks {
                    fixture.synchronize(folder).expect_ok();
                }

                let mut expected = vec![last.clone()];
                if !first_moves {
                    expected.push(fixture.inbox_id.clone());
                }
                expected.sort();
                let found = fixture.mailboxes_on_server(fixture.uid());
                let found: Vec<Id> = found.keys().cloned().collect();
                if found != expected {
                    let case =
                        format!("moves {first_moves}, {step}, origins first {origins_first}");
                    wrong.push(format!(
                        "{case}: {found:?}, not {expected:?}, later {later_id:?}"
                    ));
                }
                for folder in [projects, later, last_folder] {
                    // SAFETY: the references of `open`.
                    unsafe { g_object_unref(folder.cast()) };
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Offline, the user moves the message on two times, and the folder in the middle had it
/// before. The first move goes on to the last folder too. After the reconnect the user
/// moves the message back, before the walk of the first folder.
#[test]
fn a_late_filing_that_goes_on_does_not_undo_a_step_after_the_reconnect() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    show_in_both(&fixture);
    assert!(fixture.account.jmap().drop_connection());
    for (from, to) in [
        (fixture.inbox, fixture.archive),
        (fixture.archive, projects),
    ] {
        let step = fixture.transfer_straight(from, to, &[fixture.uid()], true);
        step.expect_ok();
    }

    fixture.reconnect();
    fixture
        .transfer_straight(projects, fixture.archive, &[fixture.uid()], true)
        .expect_ok();

    fixture.synchronize(fixture.archive).expect_ok();
    let mailboxes = mailboxes_after_all_walks(&fixture, projects);
    assert_eq!(mailboxes, std::slice::from_ref(&fixture.archive_id));
    assert!(listed(fixture.inbox).is_empty(), "the hidden row must go");
}

/// The user copies a message online, and no listing of that folder shows it yet.
/// Offline, the user files the message there again and then on, or back. The message
/// must leave the folder in the middle, and a copy back must keep it there.
#[test]
fn a_folder_that_got_the_message_before_its_listing_does_not_keep_it() {
    let mut wrong = Vec::new();
    for from_inbox in [false, true] {
        for (first_moves, next) in [
            (true, "move on"),
            (false, "move on"),
            (true, "move back"),
            (true, "copy back"),
        ] {
            let fixture = Fixture::start();
            let _no_push = fixture.server.hold_event_source();
            fixture.list_folders();
            let projects = open(&fixture.account, "Projects");
            fixture.transfer(&[fixture.uid()], false).expect_ok();
            assert!(listed(fixture.archive).is_empty(), "a listing ran");

            assert!(fixture.account.jmap().drop_connection());
            fixture.transfer(&[fixture.uid()], first_moves).expect_ok();
            let into = match next {
                "move on" => projects,
                _ => fixture.inbox,
            };
            fixture
                .transfer_straight(fixture.archive, into, &[fixture.uid()], next != "copy back")
                .expect_ok();

            fixture.reconnect();
            let (first, second) = match from_inbox {
                true => (fixture.inbox, fixture.archive),
                false => (fixture.archive, fixture.inbox),
            };
            fixture.synchronize(first).expect_ok();
            fixture.synchronize(second).expect_ok();
            let mut mailboxes = mailboxes_after_all_walks(&fixture, projects);
            let mut expected = match (first_moves, next) {
                (true, "move on") => vec![fixture.projects_id.clone()],
                (false, "move on") => vec![fixture.inbox_id.clone(), fixture.projects_id.clone()],
                (_, "move back") => vec![fixture.inbox_id.clone()],
                _ => vec![fixture.inbox_id.clone(), fixture.archive_id.clone()],
            };
            mailboxes.sort();
            expected.sort();
            if mailboxes != expected {
                wrong.push(format!(
                    "moves {first_moves}, inbox walk {from_inbox}, {next}: {mailboxes:?}, not {expected:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As above, but Evolution restarts before a listing of that folder.
#[test]
fn a_restart_does_not_forget_a_message_that_no_listing_showed() {
    let mut wrong = Vec::new();
    for refreshed in [false, true] {
        for (first_moves, next) in [(true, "move on"), (false, "move on"), (true, "copy back")] {
            let mut fixture = Fixture::restartable_without_push();
            fixture.list_folders();
            if refreshed {
                fixture.refresh(fixture.archive);
            }
            fixture.transfer(&[fixture.uid()], false).expect_ok();
            assert!(listed(fixture.archive).is_empty(), "a listing ran");

            let projects = fixture.restart_offline();
            fixture
                .transfer_straight(
                    fixture.inbox,
                    fixture.archive,
                    &[fixture.uid()],
                    first_moves,
                )
                .expect_ok();
            let into = if next == "move on" {
                projects
            } else {
                fixture.inbox
            };
            fixture
                .transfer_straight(fixture.archive, into, &[fixture.uid()], next == "move on")
                .expect_ok();

            fixture.reconnect();
            fixture.synchronize(fixture.archive).expect_ok();
            let mut mailboxes = mailboxes_after_all_walks(&fixture, projects);
            let mut expected = match (first_moves, next) {
                (true, "move on") => vec![fixture.projects_id.clone()],
                (false, "move on") => vec![fixture.inbox_id.clone(), fixture.projects_id.clone()],
                _ => vec![fixture.inbox_id.clone(), fixture.archive_id.clone()],
            };
            mailboxes.sort();
            expected.sort();
            if mailboxes != expected {
                wrong.push(format!(
                    "refreshed {refreshed}, moves {first_moves}, {next}: {mailboxes:?}, not {expected:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A listing answers for the message, so the record ends: also if a different client
/// took the message out first, and also on the disk. The two offline steps are then one
/// filing, and the folder in the middle keeps no row.
#[test]
fn a_listing_ends_the_record_of_a_message_that_left_again() {
    for restart in [false, true] {
        for listed_there in [false, true] {
            let mut fixture = Fixture::restartable_without_push();
            fixture.list_folders();
            let inbox_id = fixture.inbox_id.clone();
            fixture.transfer(&[fixture.uid()], false).expect_ok();
            if listed_there {
                fixture.refresh(fixture.archive);
            }
            let account_id = fixture.server.account_id();
            fixture.server.with_account_mut(account_id, |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(fixture.uid()).unwrap().clone();
                    email.mailbox_ids = Some([(inbox_id.clone(), true)].into());
                    emails.update(fixture.uid(), email);
                });
            });
            fixture.refresh(fixture.archive);
            assert!(
                listed(fixture.archive).is_empty(),
                "the message is not there"
            );

            let projects = match restart {
                true => fixture.restart_offline(),
                false => {
                    let projects = open(&fixture.account, "Projects");
                    assert!(fixture.account.jmap().drop_connection());
                    projects
                }
            };
            fixture
                .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
                .expect_ok();
            fixture
                .transfer_straight(fixture.archive, projects, &[fixture.uid()], true)
                .expect_ok();
            assert!(listed(fixture.archive).is_empty(), "two filings");
            assert_eq!(
                filing_of(projects, fixture.uid()),
                Some(Filing::moved(inbox_id, fixture.projects_id.clone())),
                "restart {restart}, listed {listed_there}: the record stayed"
            );
            // SAFETY: the reference that `open` took.
            unsafe { g_object_unref(projects.cast()) };
        }
    }
}

/// As above, but the refresh of the reconnect lists the folder while the row waits. The
/// row still waits then, so it does not say that the server has the message there.
#[test]
fn a_refresh_does_not_forget_a_message_whose_row_still_waits() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    fixture.transfer(&[fixture.uid()], false).expect_ok();
    assert!(fixture.account.jmap().drop_connection());
    fixture.transfer(&[fixture.uid()], true).expect_ok();

    fixture.reconnect();
    fixture.refresh(fixture.archive);
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.archive, projects, &[fixture.uid()], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.archive).expect_ok();
    assert_eq!(
        mailboxes_after_all_walks(&fixture, projects),
        vec![fixture.projects_id.clone()]
    );
}

/// The copy of a message that waited for its upload gives the destination no row, and
/// lands from the walk. A later offline move through that folder must take it out.
#[test]
fn a_copy_that_lands_after_the_upload_leaves_with_a_later_move() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    assert!(fixture.account.jmap().drop_connection());
    let appended = fixture.append_offline(fixture.inbox);
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[&appended], false)
        .expect_ok();
    fixture.reconnect();
    fixture.synchronize(fixture.inbox).expect_ok();
    let landed = listed(fixture.inbox)
        .into_iter()
        .find(|uid| uid != fixture.uid().as_str())
        .map(Id::new)
        .expect("the uploaded message has no row");
    assert!(listed(fixture.archive).is_empty(), "a listing ran");
    assert!(fixture.account.jmap().drop_connection());
    fixture.transfer(&[&landed], true).expect_ok();
    fixture
        .transfer_straight(fixture.archive, projects, &[&landed], true)
        .expect_ok();

    fixture.reconnect();
    fixture.synchronize(fixture.archive).expect_ok();
    mailboxes_after_all_walks(&fixture, projects);
    assert_eq!(
        fixture.mailboxes_of_the_upload(),
        BTreeMap::from([(fixture.projects_id.clone(), true)])
    );
}

/// The request of a copy was lost, so the server does not have the message in the folder
/// in the middle. Offline, the user takes it out of there and puts it back, and empties
/// the trash with the original. The message must not be lost.
#[test]
fn a_message_that_comes_back_after_a_lost_copy_is_in_that_folder() {
    for (moves_back, from_trash) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("moves back {moves_back}, trash walk {from_trash}");
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.create_mailbox("Trash", Some(role::TRASH), None)
            });
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        let trash = open(&fixture.account, "Trash");
        let uid = [fixture.uid()];
        fixture
            .transfer_straight(fixture.inbox, trash, &uid, true)
            .expect_ok();
        fixture.refresh(trash);
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(trash, fixture.archive, &uid, false)
            .expect_ok();
        let faults = fixture.reconnect_with_faults();
        faults.on_next("Email/set", Fault::DropRequest);
        let walked = match from_trash {
            true => trash,
            false => fixture.archive,
        };
        assert!(!fixture.synchronize(walked).ok, "{case}");
        assert!(fixture.account.jmap().drop_connection());
        for (from, to, moves) in [
            (fixture.archive, projects, true),
            (projects, fixture.archive, moves_back),
        ] {
            fixture.transfer_straight(from, to, &uid, moves).expect_ok();
        }
        fixture.mark(trash, fixture.uid(), CAMEL_MESSAGE_DELETED);
        let _ = fixture.expunge(trash);

        fixture.reconnect();
        for folder in [trash, fixture.archive, projects, trash] {
            fixture.synchronize(folder).expect_ok();
        }
        // SAFETY: the references that this test took from `get_folder_sync`.
        unsafe {
            g_object_unref(projects.cast());
            g_object_unref(trash.cast());
        }
        let mailboxes = fixture.mailboxes_on_server(fixture.uid());
        assert!(mailboxes.contains_key(&fixture.archive_id), "{case}");
        let copied = mailboxes.contains_key(&fixture.projects_id);
        assert_eq!(copied, !moves_back, "{case}");
    }
}

/// As above, but Evolution restarts while the message is out of the folder in the middle.
#[test]
fn a_message_that_comes_back_after_a_lost_copy_and_a_restart_is_in_that_folder() {
    for (moves_back, from_trash) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("moves back {moves_back}, trash walk {from_trash}");
        let account = Account::open().keep_directory();
        let fixture = Fixture::seeded_on(1, MockServer::builder(), account);
        let _no_push = fixture.server.hold_event_source();
        fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.create_mailbox("Trash", Some(role::TRASH), None)
            });
        fixture.list_folders();
        let [projects, trash] = ["Projects", "Trash"].map(|path| open(&fixture.account, path));
        let uid = [fixture.uid()];
        fixture
            .transfer_straight(fixture.inbox, trash, &uid, true)
            .expect_ok();
        fixture.refresh(trash);
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(trash, fixture.archive, &uid, false)
            .expect_ok();
        let faults = fixture.reconnect_with_faults();
        faults.on_next("Email/set", Fault::DropRequest);
        let walked = match from_trash {
            true => trash,
            false => fixture.archive,
        };
        assert!(!fixture.synchronize(walked).ok, "{case}");
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(fixture.archive, projects, &uid, true)
            .expect_ok();
        for folder in [trash, fixture.archive, projects] {
            save_summary(folder);
        }

        let restarted = Account::open_at(fixture.account.directory());
        let folders = ["Archive", "Projects", "Trash"].map(|path| open(&restarted, path));
        let [archive, later, last] = folders;
        fixture
            .transfer_straight(later, archive, &uid, moves_back)
            .expect_ok();
        fixture.mark(last, fixture.uid(), CAMEL_MESSAGE_DELETED);
        let _ = fixture.expunge(last);
        let client = Client::connect(fixture.server.origin(), Credentials::none());
        let sync = MailSync::new(client.expect("connected"), fixture.server.account_id());
        restarted.connect(sync);
        for folder in [last, archive, later, last] {
            fixture.synchronize(folder).expect_ok();
        }
        // SAFETY: the references that this test took from `get_folder_sync`.
        unsafe {
            for folder in folders.into_iter().chain([projects, trash]) {
                g_object_unref(folder.cast());
            }
        }
        let mailboxes = fixture.mailboxes_on_server(fixture.uid());
        assert!(mailboxes.contains_key(&fixture.archive_id), "{case}");
        let copied = mailboxes.contains_key(&fixture.projects_id);
        assert_eq!(copied, !moves_back, "{case}");
    }
}

/// With no fault: a copy beside a waiting move does not know its source. Offline, the user
/// moves that copy on and puts it back. The server never had it there, so it must go there.
#[test]
fn an_unsent_copy_that_comes_back_is_in_its_folder() {
    for moves_back in [true, false] {
        for restarts in [false, true] {
            for reversed in [false, true] {
                let case = format!("moves back {moves_back}, {restarts}, {reversed}");
                let account = Account::open().keep_directory();
                let fixture = Fixture::seeded_on(1, MockServer::builder(), account);
                let _no_push = fixture.server.hold_event_source();
                let later_id = fixture
                    .server
                    .with_account_mut(fixture.server.account_id(), |account| {
                        account.create_mailbox("Later", None, None)
                    });
                fixture.list_folders();
                let paths = ["Inbox", "Archive", "Projects", "Later"];
                let first = paths.map(|path| open(&fixture.account, path));
                for folder in first {
                    fixture.refresh(folder);
                }
                assert!(fixture.account.jmap().drop_connection());
                let uid = [fixture.uid()];
                let file = |from, to, moves| {
                    let step = fixture.transfer_straight(from, to, &uid, moves);
                    step.expect_ok();
                };
                file(first[0], first[1], true);
                file(first[1], first[2], false);
                file(first[2], first[3], true);
                for folder in first {
                    save_summary(folder);
                }

                let restarted = restarts.then(|| Account::open_at(fixture.account.directory()));
                let account = restarted.as_ref().unwrap_or(&fixture.account);
                let mut walks = paths.map(|path| open(account, path));
                file(walks[3], walks[2], moves_back);
                let client = Client::connect(fixture.server.origin(), Credentials::none());
                let client = client.expect("connected");
                account.connect(MailSync::new(client, fixture.server.account_id()));
                if reversed {
                    walks.reverse();
                }
                for folder in walks.into_iter().chain(walks) {
                    fixture.synchronize(folder).expect_ok();
                }

                let mut expected = vec![fixture.archive_id.clone(), fixture.projects_id.clone()];
                if !moves_back {
                    expected.push(later_id.clone());
                }
                expected.sort();
                let found = fixture.mailboxes_on_server(fixture.uid());
                assert_eq!(found.into_keys().collect::<Vec<_>>(), expected, "{case}");
                for folder in walks.into_iter().chain(first) {
                    // SAFETY: the references of `open`.
                    unsafe { g_object_unref(folder.cast()) };
                }
            }
        }
    }
}

/// As above, but the message comes back with a second copy from the folder that the first
/// copy came from. That folder waits for a move itself, so only the new row can have the copy.
#[test]
fn an_unsent_copy_that_is_made_again_is_in_its_folder() {
    // The folder that the copies come from, and the one that the first copy moves on to. The
    // last one can have the message from the start.
    for (from, to, starts) in [(1, 3, false), (1, 0, false), (1, 1, false), (3, 1, true)] {
        for restarts in [false, true] {
            for reversed in [false, true] {
                let account = Account::open().keep_directory();
                let fixture = Fixture::seeded_on(1, MockServer::builder(), account);
                let _no_push = fixture.server.hold_event_source();
                let later = fixture
                    .server
                    .with_account_mut(fixture.server.account_id(), |account| {
                        account.create_mailbox("Later", None, None)
                    });
                if starts {
                    fixture
                        .server
                        .with_account_mut(fixture.server.account_id(), |account| {
                            let mut email = account.emails.get(fixture.uid()).unwrap().clone();
                            let ids = [&fixture.inbox_id, &fixture.archive_id];
                            email.mailbox_ids = Some(ids.map(|id| (id.clone(), true)).into());
                            account
                                .emails
                                .transaction(|all| all.update(fixture.uid(), email));
                        });
                }
                fixture.list_folders();
                let paths = ["Inbox", "Archive", "Projects", "Later"];
                let first = paths.map(|path| open(&fixture.account, path));
                for folder in first {
                    fixture.refresh(folder);
                }
                assert!(fixture.account.jmap().drop_connection());
                let file = |from: *mut CamelFolder, to, moves| {
                    let step = fixture.transfer_straight(from, to, &[fixture.uid()], moves);
                    step.expect_ok();
                };
                file(first[0], first[from], true);
                file(first[from], first[2], false);
                file(first[2], first[to], true);
                for folder in first {
                    save_summary(folder);
                }

                let restarted = restarts.then(|| Account::open_at(fixture.account.directory()));
                let account = restarted.as_ref().unwrap_or(&fixture.account);
                let mut walks = paths.map(|path| open(account, path));
                file(walks[from], walks[2], false);
                let client = Client::connect(fixture.server.origin(), Credentials::none());
                let client = client.expect("connected");
                account.connect(MailSync::new(client, fixture.server.account_id()));
                if reversed {
                    walks.reverse();
                }
                for folder in walks.into_iter().chain(walks) {
                    fixture.synchronize(folder).expect_ok();
                }

                let ids = [
                    &fixture.inbox_id,
                    &fixture.archive_id,
                    &fixture.projects_id,
                    &later,
                ];
                let expected = BTreeSet::from([ids[from], ids[2], ids[to]]);
                let found = fixture.mailboxes_on_server(fixture.uid());
                assert_eq!(
                    found.keys().collect::<BTreeSet<_>>(),
                    expected,
                    "{from} to {to}, {starts}, restarts {restarts}, reversed {reversed}"
                );
                for folder in walks.into_iter().chain(first) {
                    // SAFETY: the references of `open`.
                    unsafe { g_object_unref(folder.cast()) };
                }
            }
        }
    }
}

/// The user rescues a deleted message from the trash with a copy, puts that copy into the
/// trash, and rescues the message again. "Empty Trash" must not destroy it.
#[test]
fn a_message_that_is_copied_out_of_the_trash_twice_survives_an_emptied_trash() {
    for empties_offline in [false, true] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.create_mailbox("Trash", Some(role::TRASH), None)
            });
        fixture.list_folders();
        let trash = open(&fixture.account, "Trash");
        fixture.refresh(trash);
        assert!(fixture.account.jmap().drop_connection());
        for (from, to, moves) in [
            (fixture.inbox, trash, true),
            (trash, fixture.archive, false),
            (fixture.archive, trash, true),
            (trash, fixture.archive, false),
        ] {
            let step = fixture.transfer_straight(from, to, &[fixture.uid()], moves);
            step.expect_ok();
        }
        if empties_offline {
            fixture.expunge(trash).expect_ok();
        }
        fixture.reconnect();
        fixture.synchronize(trash).expect_ok();
        fixture.expunge(trash).expect_ok();
        fixture.synchronize(fixture.archive).expect_ok();
        // SAFETY: the reference that this test took from `get_folder_sync`.
        unsafe { g_object_unref(trash.cast()) };
        let found = fixture.mailboxes_on_server(fixture.uid());
        assert!(
            found.contains_key(&fixture.archive_id),
            "emptied offline {empties_offline}: {found:?}"
        );
    }
}

/// A filing that landed ends the doubt about the folder in the middle. When another
/// client then takes the message out of it, a detour of the user must not put it back.
#[test]
fn a_lost_copy_that_landed_later_is_not_sent_again() {
    // The second detour starts with a move or with a copy.
    for copies in [false, true] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        let uid = [fixture.uid()];
        assert!(fixture.account.jmap().drop_connection());
        fixture.transfer(&uid, false).expect_ok();
        let faults = fixture.reconnect_with_faults();
        faults.on_next("Email/set", Fault::DropRequest);
        assert!(!fixture.synchronize(fixture.archive).ok);
        for removed in [false, true] {
            assert!(fixture.account.jmap().drop_connection());
            for (from, to, moves) in [
                (fixture.archive, projects, !(copies && removed)),
                (projects, fixture.archive, true),
            ] {
                fixture.transfer_straight(from, to, &uid, moves).expect_ok();
            }
            fixture.reconnect();
            fixture.synchronize(fixture.archive).expect_ok();
            if removed {
                break;
            }
            fixture
                .server
                .with_account_mut(fixture.server.account_id(), |account| {
                    let mut email = account.emails.get(fixture.uid()).expect("seeded").clone();
                    let mailboxes = email.mailbox_ids.as_mut().expect("in a mailbox");
                    mailboxes.remove(&fixture.archive_id);
                    account
                        .emails
                        .transaction(|all| all.update(fixture.uid(), email));
                });
        }
        fixture.synchronize(projects).expect_ok();
        // SAFETY: the reference that this test took from `get_folder_sync`.
        unsafe { g_object_unref(projects.cast()) };
        let mailboxes = fixture.mailboxes_on_server(fixture.uid());
        assert!(
            !mailboxes.contains_key(&fixture.archive_id),
            "got {mailboxes:?}"
        );
    }
}

/// A waiting move is not taken back: its row is hidden, and with no move it is a removal.
/// It goes into the last folder. A waiting copy into a different folder stays.
#[test]
fn an_offline_move_out_of_a_folder_keeps_each_other_filing() {
    for moves in [false, true] {
        let fixture = Fixture::start();
        let account_id = fixture.server.account_id().clone();
        let later_id = fixture.server.with_account_mut(account_id, |account| {
            account.create_mailbox("Later", None, None)
        });
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        let later = open(&fixture.account, "Later");
        fixture.transfer(&[fixture.uid()], false).expect_ok();
        fixture.refresh(fixture.archive);
        assert!(fixture.account.jmap().drop_connection());
        let inbox_id = fixture.inbox_id.clone();
        let (into, expected) = match moves {
            true => (
                fixture.archive,
                Filing::moved(inbox_id, fixture.projects_id.clone()),
            ),
            false => (later, Filing::copied_from(inbox_id, later_id)),
        };
        for (from, to, moves) in [
            (fixture.inbox, into, moves),
            (fixture.archive, projects, true),
        ] {
            fixture
                .transfer_straight(from, to, &[fixture.uid()], moves)
                .expect_ok();
        }

        let waiting = filing_of(fixture.inbox, fixture.uid());
        // SAFETY: the references of `open`.
        unsafe {
            g_object_unref(projects.cast());
            g_object_unref(later.cast());
        }
        assert_eq!(waiting, Some(expected));
    }
}

/// The user deleted the message in the folder before, so there the copy is still
/// necessary: the deletion can reach the server first.
#[test]
fn an_offline_copy_into_a_folder_where_the_message_is_deleted_waits() {
    let fixture = Fixture::start();
    fixture.list_folders();
    fixture.transfer(&[fixture.uid()], false).expect_ok();
    fixture.refresh(fixture.archive);
    assert!(fixture.account.jmap().drop_connection());
    fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_DELETED);
    fixture.transfer(&[fixture.uid()], false).expect_ok();

    let copy = Filing::copied_from(fixture.inbox_id.clone(), fixture.archive_id.clone());
    assert_eq!(filing_of(fixture.inbox, fixture.uid()), Some(copy));
    let flags = fixture.flags_of(fixture.archive, fixture.uid());
    assert_eq!(flags & CAMEL_MESSAGE_DELETED, 0);
}

/// Offline, the user moves a message out of the inbox, and puts it back there from a
/// third folder. The first move must not take it out again.
#[test]
fn a_message_that_comes_back_through_a_third_folder_stays() {
    // The steps into Projects, and whether the last step moves the message.
    let through_archive: fn(&Fixture, _) -> _ = |fixture, projects| {
        [
            (fixture.inbox, fixture.archive, true),
            (fixture.archive, projects, false),
        ]
    };
    let from_inbox: fn(&Fixture, _) -> _ = |fixture, projects| {
        [
            (fixture.inbox, projects, false),
            (fixture.inbox, fixture.archive, true),
        ]
    };
    for (name, steps) in [
        ("through archive", through_archive),
        ("from inbox", from_inbox),
    ] {
        for (moves, online, archive_first) in [
            (false, false, false),
            (false, false, true),
            (true, false, false),
            (true, false, true),
            (false, true, false),
            (true, true, true),
        ] {
            let case = format!("{name}, moves: {moves}, online: {online}, {archive_first}");
            let fixture = Fixture::start();
            let projects = open(&fixture.account, "Projects");
            fixture.list_folders();
            assert!(fixture.account.jmap().drop_connection());
            for (from, to, moves) in steps(&fixture, projects) {
                let step = fixture.transfer_straight(from, to, &[fixture.uid()], moves);
                step.expect_ok();
            }
            if online {
                fixture.reconnect();
            }

            let back = fixture.transfer_straight(projects, fixture.inbox, &[fixture.uid()], moves);
            back.expect_ok();

            let flags = fixture.flags_of(fixture.inbox, fixture.uid());
            assert_eq!(flags & CAMEL_MESSAGE_DELETED, 0, "hidden: {case}");
            fixture.reconnect();
            if archive_first {
                fixture.synchronize(fixture.archive).expect_ok();
            }
            fixture.synchronize(fixture.inbox).expect_ok();
            fixture.synchronize(fixture.archive).expect_ok();
            let mailboxes = mailboxes_after_all_walks(&fixture, projects);
            let mut expected = vec![fixture.inbox_id.clone(), fixture.archive_id.clone()];
            if !moves {
                expected.push(fixture.projects_id.clone());
            }
            expected.sort();
            assert_eq!(mailboxes, expected, "{case}");
        }
    }
}

/// Both rows of the old move are on disk as a copy, for a process that ends now.
#[test]
fn a_message_that_comes_back_through_a_third_folder_survives_a_crash() {
    let fixture = Fixture::restartable();
    let projects = open(&fixture.account, "Projects");
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());
    for (from, to, moves) in [
        (fixture.inbox, fixture.archive, true),
        (fixture.archive, projects, false),
        (projects, fixture.inbox, false),
    ] {
        let step = fixture.transfer_straight(from, to, &[fixture.uid()], moves);
        step.expect_ok();
    }
    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(projects.cast()) };

    let restarted = Account::open_at(fixture.account.directory());
    restarted.set_online(false);
    for path in ["Inbox", "Archive"] {
        let folder = open(&restarted, path);
        let filing = filing_of(folder, fixture.uid());
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(folder.cast()) };
        let copy = Filing::copied_from(fixture.inbox_id.clone(), fixture.archive_id.clone());
        assert_eq!(filing, Some(copy), "{path}");
    }
}

/// Offline, the user stars and reads the message, files it, and undoes both in the
/// new folder. The last click counts, whichever folder synchronises first.
#[test]
fn a_mark_that_the_user_takes_back_after_an_offline_filing_is_gone() {
    for (moves, inbox_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let case = format!("moves: {moves}, inbox first: {inbox_first}");
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        // The mode stays: a walk can run after the connect, and before the store is
        // online.
        set_store_offline(&fixture.account);
        fixture.account.jmap().drop_connection();
        let marks = CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED;
        fixture.click(fixture.inbox, fixture.uid(), marks, true);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], moves)
            .expect_ok();
        fixture.click(fixture.archive, fixture.uid(), marks, false);
        fixture.reconnect();

        synchronize_both(&fixture, inbox_first);

        let keywords = fixture.keywords_on_server(fixture.uid());
        assert_eq!(keywords, BTreeMap::new(), "{case}");
        fixture.refresh(fixture.archive);
        let flags = fixture.flags_of(fixture.archive, fixture.uid());
        assert_eq!(flags & marks, 0, "{case}");
        if !moves {
            let flags = fixture.flags_of(fixture.inbox, fixture.uid());
            assert_eq!(flags & marks, 0, "{case}");
        }
    }
}

/// The user can also take the marks back in the first folder. The copy must not send
/// them.
#[test]
fn a_mark_that_the_user_takes_back_on_the_original_of_a_copy_is_gone() {
    for (there_before, inbox_first) in [(false, true), (false, false), (true, true), (true, false)]
    {
        let case = format!("there before: {there_before}, inbox first: {inbox_first}");
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        if there_before {
            show_in_both(&fixture);
        }
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        let marks = CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED;
        fixture.click(fixture.inbox, fixture.uid(), marks, true);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
            .expect_ok();
        fixture.click(fixture.inbox, fixture.uid(), marks, false);
        fixture.reconnect();

        synchronize_both(&fixture, inbox_first);

        let keywords = fixture.keywords_on_server(fixture.uid());
        assert_eq!(keywords, BTreeMap::new(), "{case}");
        for folder in [fixture.inbox, fixture.archive] {
            fixture.refresh(folder);
            assert_eq!(fixture.flags_of(folder, fixture.uid()) & marks, 0, "{case}");
        }
    }
}

/// Puts the store in the mode of "Work Offline".
fn set_store_offline(account: &Account) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of a subclass of `CamelOfflineStore`, and an
    // out-parameter that is writable and currently NULL.
    let done = unsafe {
        camel_offline_store_set_online_sync(
            account.store.cast(),
            GFALSE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert_ne!(done, GFALSE, "the store would not go offline");
}

/// Puts the message in both folders. A copy with [`Fixture::transfer`] would also
/// refresh the inbox in the background, and the next click races with that.
fn show_in_both(fixture: &Fixture) {
    let account_id = fixture.server.account_id();
    fixture.server.with_account_mut(account_id, |account| {
        account.emails.transaction(|emails| {
            let mut email = emails.get(fixture.uid()).unwrap().clone();
            let folders = [&fixture.inbox_id, &fixture.archive_id];
            email.mailbox_ids = Some(folders.map(|id| (id.clone(), true)).into());
            emails.update(fixture.uid(), email);
        });
    });
    fixture.refresh(fixture.archive);
}

/// Two walks of the two folders, in both orders.
fn synchronize_both(fixture: &Fixture, inbox_first: bool) {
    let folders = match inbox_first {
        true => [fixture.inbox, fixture.archive],
        false => [fixture.archive, fixture.inbox],
    };
    for folder in folders.into_iter().chain(folders) {
        fixture.synchronize(folder).expect_ok();
    }
}

/// The walk of the inbox sends the star and the filing. The row in the archive must
/// know that, or it does not send that the user takes the star back later.
#[test]
fn a_mark_that_the_user_takes_back_after_the_other_row_sent_it_is_gone() {
    for moves in [true, false] {
        for there_before in [true, false] {
            let case = format!("moves: {moves}, there before: {there_before}");
            let fixture = Fixture::start();
            let _no_push = fixture.server.hold_event_source();
            if there_before {
                show_in_both(&fixture);
            }
            fixture.list_folders();
            assert!(fixture.account.jmap().drop_connection());
            if there_before {
                fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_ANSWERED);
            }
            fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
            fixture
                .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], moves)
                .expect_ok();
            fixture.reconnect();
            fixture.synchronize(fixture.inbox).expect_ok();
            let keywords = fixture.keywords_on_server(fixture.uid());
            assert_eq!(keywords.get("$flagged"), Some(&true), "{case}");

            fixture.click(fixture.archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED, false);
            synchronize_both(&fixture, false);

            let keywords = fixture.keywords_on_server(fixture.uid());
            let answered = there_before.then(|| ("$answered".to_owned(), true));
            assert_eq!(keywords, answered.into_iter().collect(), "{case}");
        }
    }
}

/// A click on one of the two rows does not undo a click on the other one.
#[test]
fn clicks_on_both_rows_of_a_queued_copy_reach_the_server() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        fixture.mark_read();
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
            .expect_ok();
        fixture.mark(fixture.archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_ANSWERED);
        fixture.reconnect();

        synchronize_both(&fixture, inbox_first);

        let keywords = fixture.keywords_on_server(fixture.uid());
        let expected = ["$answered", "$flagged", "$seen"].map(|name| (name.to_owned(), true));
        assert_eq!(keywords, expected.into(), "inbox first: {inbox_first}");
    }
}

/// A refresh also sends the marks that wait, and can run before the first walk.
#[test]
fn a_refresh_sends_no_mark_that_the_user_took_back() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());
    fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
        .expect_ok();
    fixture.click(fixture.archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED, false);
    fixture.reconnect();

    fixture.refresh(fixture.inbox);

    let keywords = fixture.keywords_on_server(fixture.uid());
    assert_eq!(keywords, BTreeMap::new());
}

/// The row in the archive shows a star of another client. That is no click of this
/// user, so the walk of the inbox must not send it.
#[test]
fn a_star_of_another_client_is_not_sent_as_a_click() {
    let fixture = Fixture::start();
    let _no_push = fixture.server.hold_event_source();
    show_in_both(&fixture);
    fixture.list_folders();
    assert!(fixture.account.jmap().drop_connection());
    fixture.mark_read();
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    fixture.reconnect();
    let star = |set: bool| {
        fixture
            .server
            .with_account_mut(fixture.server.account_id(), |account| {
                account.emails.transaction(|emails| {
                    let mut email = emails.get(fixture.uid()).unwrap().clone();
                    let mut keywords = email.keywords.take().unwrap_or_default();
                    keywords.remove("$flagged");
                    keywords.extend(set.then(|| ("$flagged".to_owned(), true)));
                    email.keywords = Some(keywords);
                    emails.update(fixture.uid(), email);
                });
            });
    };
    star(true);
    fixture.refresh(fixture.archive);
    let flags = fixture.flags_of(fixture.archive, fixture.uid());
    assert_ne!(
        flags & CAMEL_MESSAGE_FLAGGED,
        0,
        "the star of the other client"
    );
    star(false);

    fixture.synchronize(fixture.inbox).expect_ok();

    let keywords = fixture.keywords_on_server(fixture.uid());
    assert_eq!(keywords, [("$seen".to_owned(), true)].into());
}

/// The folder has a row of the message before the move, so it gets no new row.
#[test]
fn a_mark_taken_back_on_a_row_that_was_there_before_the_move_is_gone() {
    for inbox_first in [true, false] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        show_in_both(&fixture);
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
            .expect_ok();
        let flags = fixture.flags_of(fixture.archive, fixture.uid());
        assert_ne!(flags & CAMEL_MESSAGE_FLAGGED, 0, "the star goes along");
        fixture.click(fixture.archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED, false);
        fixture.reconnect();

        synchronize_both(&fixture, inbox_first);

        let keywords = fixture.keywords_on_server(fixture.uid());
        assert_eq!(keywords, BTreeMap::new(), "inbox first: {inbox_first}");
    }
}

/// The user moves the message on before the first walk, or back to the inbox.
#[test]
fn a_mark_taken_back_between_two_filings_is_gone() {
    for (back, online) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("back: {back}, online: {online}");
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        let projects = open(&fixture.account, "Projects");
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
            .expect_ok();
        fixture.click(fixture.archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED, false);
        if online {
            fixture.reconnect();
        }
        let target = if back { fixture.inbox } else { projects };
        fixture
            .transfer_straight(fixture.archive, target, &[fixture.uid()], true)
            .expect_ok();
        if !online {
            fixture.reconnect();
        }

        synchronize_both(&fixture, true);
        fixture.synchronize(projects).expect_ok();

        let keywords = fixture.keywords_on_server(fixture.uid());
        assert_eq!(keywords, BTreeMap::new(), "{case}");
        fixture.refresh(target);
        let flags = fixture.flags_of(target, fixture.uid());
        assert_eq!(flags & CAMEL_MESSAGE_FLAGGED, 0, "{case}");
        // SAFETY: the reference this test took from `get_folder_sync`.
        unsafe { g_object_unref(projects.cast()) };
    }
}

/// The user quits offline before and after the click that takes the mark back.
#[test]
fn a_mark_taken_back_after_a_restart_is_gone() {
    for inbox_first in [true, false] {
        let fixture = Fixture::restartable();
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        fixture.mark(fixture.inbox, fixture.uid(), CAMEL_MESSAGE_FLAGGED);
        fixture
            .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], false)
            .expect_ok();
        save_summary(fixture.inbox);
        save_summary(fixture.archive);

        let click = Account::open_at(fixture.account.directory()).keep_directory();
        click.set_online(false);
        let archive = open(&click, "Archive");
        fixture.click(archive, fixture.uid(), CAMEL_MESSAGE_FLAGGED, false);
        save_summary(archive);
        // SAFETY: the reference that `open` gave this test.
        unsafe { g_object_unref(archive.cast()) };
        drop(click);

        let last = Account::open_at(fixture.account.directory());
        let client =
            Client::connect(fixture.server.origin(), Credentials::none()).expect("connected");
        last.connect(MailSync::new(client, fixture.server.account_id()));
        let mut paths = ["Inbox", "Archive"];
        if !inbox_first {
            paths.reverse();
        }
        for path in paths {
            let folder = open(&last, path);
            fixture.synchronize(folder).expect_ok();
            // SAFETY: the reference that `open` gave this test.
            unsafe { g_object_unref(folder.cast()) };
        }

        let keywords = fixture.keywords_on_server(fixture.uid());
        assert_eq!(keywords, BTreeMap::new(), "inbox first: {inbox_first}");
    }
}

/// The two steps together are a copy: the message is in both folders.
#[test]
fn a_copy_back_out_of_a_queued_move_keeps_the_message_in_both_folders() {
    for (destination_first, online) in [(false, false), (true, false), (false, true)] {
        let fixture = Fixture::start();
        let projects = open(&fixture.account, "Projects");
        fixture.list_folders();
        assert!(fixture.account.jmap().drop_connection());
        fixture
            .transfer_straight(fixture.inbox, projects, &[fixture.uid()], true)
            .expect_ok();
        if online {
            fixture.reconnect();
        }
        fixture
            .transfer_straight(projects, fixture.inbox, &[fixture.uid()], false)
            .expect_ok();

        fixture.reconnect();
        if destination_first {
            fixture.synchronize(projects).expect_ok();
        }
        let mut mailboxes = mailboxes_after_all_walks(&fixture, projects);
        mailboxes.sort();
        let mut both = vec![fixture.inbox_id.clone(), fixture.projects_id.clone()];
        both.sort();
        assert_eq!(mailboxes, both, "{destination_first} {online}");
    }
}

/// The offline mail queue traces its own uid so a GUI scenario can assert
/// "queued", "replayed" and "dropped" without reading server state.
#[test]
fn queuing_a_filing_offline_traces_the_uid() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());

    let (transferred, logs) = capture(|| {
        fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
    });

    transferred.expect_ok();
    assert!(
        has(&logs, Level::TRACE, "message", "queued filing"),
        "expected a queued-filing trace event, got {logs:?}"
    );
    assert!(
        has(&logs, Level::TRACE, "uid", fixture.uid().as_str()),
        "expected the queued uid as a field, got {logs:?}"
    );
}

/// The reconnect walk's `replay_filing` traces the uid it actually sent, not
/// only the one it queued: a test or a support report can tell the two
/// events apart.
#[test]
fn a_queued_filing_landing_on_reconnect_traces_the_uid() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    fixture.reconnect();

    let (synced, logs) = capture(|| fixture.synchronize(fixture.inbox));

    synced.expect_ok();
    assert!(
        has(&logs, Level::TRACE, "message", "replayed filing"),
        "expected a replayed-filing trace event, got {logs:?}"
    );
    assert!(
        has(&logs, Level::TRACE, "uid", fixture.uid().as_str()),
        "expected the replayed uid as a field, got {logs:?}"
    );
}

/// Another client can destroy the message between the offline queue and the
/// reconnect walk. `replay_filing` then has nothing left to send: it clears
/// the pending filing instead of retrying it forever, and traces that this
/// uid's filing was dropped, not replayed.
#[test]
fn a_queued_filing_whose_message_is_gone_traces_dropped() {
    let fixture = Fixture::start();
    assert!(fixture.account.jmap().drop_connection());
    fixture
        .transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true)
        .expect_ok();
    fixture.destroyed_elsewhere(fixture.uid());
    fixture.reconnect();

    let (_synced, logs) = capture(|| fixture.synchronize(fixture.inbox));

    assert!(
        has(&logs, Level::TRACE, "message", "dropped filing"),
        "expected a dropped-filing trace event, got {logs:?}"
    );
    assert!(
        has(&logs, Level::TRACE, "uid", fixture.uid().as_str()),
        "expected the dropped uid as a field, got {logs:?}"
    );
    assert!(
        !has(&logs, Level::TRACE, "message", "replayed filing"),
        "a dropped filing must not also report as replayed, got {logs:?}"
    );
}

/// A uid in a summary is a claim about the last listing. Another client
/// destroying the message since then is ordinary. A flag write is a
/// consequence the user never asked for, so it is settled in silence. A
/// transfer is something the user did, so it is reported, as `INVALID_UID`.
/// Evolution reads this code as "that message is gone", not as a reason to
/// take the account offline. The row still goes, because the message is not
/// in this folder either.
#[test]
fn a_message_another_client_deleted_is_reported_and_leaves_the_folder() {
    let fixture = Fixture::start();
    fixture.destroyed_elsewhere(fixture.uid());

    let transferred = fixture.transfer(&[fixture.uid()], true);

    assert!(!transferred.ok, "a message that is gone was transferred");
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*transferred.error).domain, camel_folder_error_quark());
        assert_eq!(
            (*transferred.error).code,
            CAMEL_FOLDER_ERROR_INVALID_UID as i32
        );
    }
    assert!(
        listed(fixture.inbox).is_empty(),
        "the folder still lists a message the server does not have"
    );
}

/// A hostile or merely buggy server can answer `notFound` for an id that it
/// still lists everywhere else. This
/// code cannot tell that apart from the genuine deletion race the test
/// above covers, so it removes the row the same way, for a copy as much as
/// for a move: a failed `Email/set` never touches the server's own
/// `mailboxIds` for the message, so the server's data stays correct.
///
/// The row does not stay gone for good. The failed `Email/set` also clears
/// the folder's recorded state, so the next refresh cannot ask `Email/changes`
/// since a state nothing moved; it lists the mailbox in full instead (see
/// `refresh.rs`'s module doc: "a folder that has none has never listed this
/// mailbox, and lists"). A listing finds the message still there and brings
/// the row back. A genuine deletion stays gone, because a full listing does
/// not name it either.
#[test]
fn a_notfound_copy_from_a_server_that_still_lists_the_message_comes_back_on_refresh() {
    let fixture = Fixture::seeded_with(1, MockServer::builder().email_update_always_not_found());
    let before = fixture.mailboxes_on_server(fixture.uid());

    assert!(
        !fixture.transfer(&[fixture.uid()], false).ok,
        "a copy the server answered notFound for was reported as transferred"
    );
    assert!(
        listed(fixture.inbox).is_empty(),
        "the folder still lists a message the server answered notFound for"
    );
    assert_eq!(
        fixture.mailboxes_on_server(fixture.uid()),
        before,
        "a failed Email/set must not have changed the server's own mailboxIds"
    );

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and an out-parameter that is writable
    // and currently NULL.
    unsafe {
        assert_ne!(
            camel_folder_refresh_info_sync(fixture.inbox, ptr::null_mut(), &mut error),
            GFALSE,
            "the inbox would not refresh"
        );
    }
    assert_eq!(
        listed(fixture.inbox),
        vec![fixture.uid().to_string()],
        "a full listing, forced by the cleared state, must bring back a row \
         the server still lists"
    );
}

/// The same server, and a process that is killed after the refusal. A copy of
/// the directory is what the disk holds at the kill. If it holds the old state
/// and no row, no later delta names the message, and it stays away.
#[test]
fn a_row_that_a_notfound_answer_removed_comes_back_after_a_kill() {
    let fixture = Fixture::seeded_with(1, MockServer::builder().email_update_always_not_found());
    fixture.list_folders();
    save_summary(fixture.inbox);

    assert!(!fixture.transfer(&[fixture.uid()], true).ok);
    assert!(listed(fixture.inbox).is_empty());
    let mut killed = fixture.account.directory().into_os_string();
    killed.push("-killed");
    let killed = PathBuf::from(killed);
    let _ = std::fs::remove_dir_all(&killed);
    let copied = Command::new("cp")
        .arg("-a")
        .arg(fixture.account.directory())
        .arg(&killed)
        .status()
        .expect("cp starts");
    assert!(copied.success());

    let restarted = Account::open_at(killed);
    let client = Client::connect(fixture.server.origin(), Credentials::none()).expect("connected");
    restarted.connect(MailSync::new(client, fixture.server.account_id()));
    let inbox = open(&restarted, "Inbox");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, an out-parameter that is writable and
    // NULL, and the reference that `open` gave.
    let uids = unsafe {
        let refreshed = camel_folder_refresh_info_sync(inbox, ptr::null_mut(), &mut error);
        assert_ne!(refreshed, GFALSE, "the inbox would not refresh");
        let uids = listed(inbox);
        g_object_unref(inbox.cast());
        uids
    };
    assert_eq!(uids, vec![fixture.uid().to_string()]);
}

/// Taking the row away settles what the next listing of the folder would
/// show. This emission tells the list already on screen the same thing. A
/// move is the only kind of transfer with anything to announce about the
/// folder it left.
#[test]
fn a_move_tells_camel_the_row_that_left() {
    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.inbox);

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    assert_eq!(
        emissions(&context),
        vec![Emission {
            added: Vec::new(),
            removed: vec![fixture.uid().to_string()],
            changed: Vec::new(),
            recent: Vec::new(),
        }]
    );
}

/// A copy leaves every row where it was, so there is nothing to announce.
/// Announcing anyway would redraw the message list the user is reading, and
/// lose their place in it, for a folder where nothing happened.
#[test]
fn a_copy_says_nothing_about_the_folder_it_came_from() {
    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.inbox);

    fixture.transfer(&[fixture.uid()], false).expect_ok();

    let emissions = emissions(&context);
    assert!(
        emissions.is_empty(),
        "a copy announced {emissions:?} about the folder it left"
    );
}

/// The folder the message arrived in says nothing either. This is the
/// visible half of this file's decision not to build a row there: the
/// message appears in the destination when that folder is next listed,
/// because the listing is the only thing that knows what its row should
/// say.
///
/// This test watches the archive, not the inbox. The recorder tracks one
/// list for whatever folder it is connected to, so watching both folders at
/// once would not show which folder emitted.
#[test]
fn a_move_says_nothing_about_the_folder_it_arrives_in() {
    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.archive);

    fixture.transfer(&[fixture.uid()], true).expect_ok();

    let emissions = emissions(&context);
    assert!(
        emissions.is_empty(),
        "the destination announced {emissions:?} for a message it has no row for"
    );
    assert!(
        listed(fixture.archive).is_empty(),
        "the destination gained a row from a transfer rather than from a listing"
    );
}

/// A message another client destroyed is the one failure that still changes
/// the folder: it is not in this mailbox because it is not anywhere, so the
/// row goes and the list on screen is told. The transfer is still reported
/// as failed. See
/// [`a_message_another_client_deleted_is_reported_and_leaves_the_folder`] for
/// that half.
#[test]
fn a_message_another_client_deleted_is_announced_as_its_row_goes() {
    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.inbox);
    fixture.destroyed_elsewhere(fixture.uid());

    assert!(
        !fixture.transfer(&[fixture.uid()], true).ok,
        "a message that is gone was transferred"
    );

    assert_eq!(
        emissions(&context),
        vec![Emission {
            added: Vec::new(),
            removed: vec![fixture.uid().to_string()],
            changed: Vec::new(),
            recent: Vec::new(),
        }]
    );
}

/// A queued offline filing does not announce the row as removed, because it
/// leaves the row where it is (see
/// [`a_move_with_no_connection_is_queued_and_the_row_stays`]): only
/// `replay_filing`'s later, successful write removes it and announces that. A
/// folder that announced the message as removed before the server actually
/// agreed would take it off the user's screen too soon. Camel still announces
/// the row itself as *changed*: marking it for the reconnect walk to find is a
/// real mutation of the row (`CAMEL_MESSAGE_FOLDER_FLAGGED` goes from unset to
/// set), the same as any other summary property change.
#[test]
fn a_queued_transfer_does_not_announce_the_row_as_removed() {
    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.inbox);
    assert!(fixture.account.jmap().drop_connection());

    let transferred =
        fixture.transfer_straight(fixture.inbox, fixture.archive, &[fixture.uid()], true);

    transferred.expect_ok();
    assert_eq!(
        emissions(&context),
        vec![Emission {
            added: Vec::new(),
            removed: Vec::new(),
            changed: vec![fixture.uid().to_string()],
            recent: Vec::new(),
        }],
        "a queued transfer must not announce the row as removed before the \
         server agreed"
    );
}

// ---------------------------------------------------------------------------
// a selection rather than a message

/// The ordinary drag: the user highlighted two messages and dropped both.
/// Each is its own `Email/set` call, and both are written.
#[test]
fn every_message_of_a_selection_is_filed() {
    let fixture = Fixture::selection();

    fixture
        .transfer(&[fixture.uid(), fixture.second()], true)
        .expect_ok();

    let archived = BTreeMap::from([(fixture.archive_id.clone(), true)]);
    assert_eq!(fixture.mailboxes_on_server(fixture.uid()), archived);
    assert_eq!(fixture.mailboxes_on_server(fixture.second()), archived);
    assert!(
        listed(fixture.inbox).is_empty(),
        "a selection the user moved is still in the folder it left"
    );
}

/// One `Email/set` files the whole selection, and the server answers for each
/// message (RFC 8620 §5.3). A message another client destroyed must not block
/// the rest of the user's selection.
///
/// The transfer is still reported as failed, because one of the messages
/// the user asked about did not move.
#[test]
fn a_message_that_is_gone_does_not_hold_up_the_rest_of_the_selection() {
    let fixture = Fixture::selection();
    fixture.destroyed_elsewhere(fixture.uid());

    let transferred = fixture.transfer(&[fixture.uid(), fixture.second()], true);

    assert!(!transferred.ok, "a message that is gone was transferred");
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*transferred.error).domain, camel_folder_error_quark());
        assert_eq!(
            (*transferred.error).code,
            CAMEL_FOLDER_ERROR_INVALID_UID as i32
        );
    }
    assert_eq!(
        fixture.mailboxes_on_server(fixture.second()),
        BTreeMap::from([(fixture.archive_id.clone(), true)]),
        "the message behind the one that is gone was left where it was"
    );
}

/// What the caller is told about a transfer that half worked. Camel's
/// out-parameter is an array with one slot per uid the caller passed. The
/// answer for a message is read by its position: the uid for the one that
/// landed (see [`the_uid_of_a_transferred_message_is_the_one_it_had`] for
/// why it is the same uid it came in as), and NULL for the one that did
/// not. A shorter array, or one with the gap closed up, would tell the
/// caller the wrong message had moved.
#[test]
fn a_partial_transfer_reports_only_the_messages_that_landed() {
    let fixture = Fixture::selection();
    fixture.destroyed_elsewhere(fixture.uid());

    let transferred = fixture.transfer(&[fixture.uid(), fixture.second()], true);

    assert!(!transferred.ok, "a message that is gone was transferred");
    assert_eq!(
        transferred.reported(),
        vec![None, Some(fixture.second().to_string())]
    );
}

/// One emission for the whole selection, not one per message. Camel's
/// change info is four *lists* for exactly this reason: redrawing the
/// message list once for a drag of twenty messages, rather than twenty
/// times, is the point of it.
///
/// Both rows are on the emission although only one message moved. The other
/// is not in this mailbox because it is not anywhere, the same case
/// [`a_message_another_client_deleted_is_announced_as_its_row_goes`] checks
/// for a selection of one. So this test also shows the emission and the
/// reported outcome deliberately disagree: the transfer failed, but both
/// rows still left the folder.
#[test]
fn the_rows_a_selection_left_behind_are_announced_together() {
    let context = Context::push();
    let fixture = Fixture::selection().watched(&context, |fixture| fixture.inbox);
    fixture.destroyed_elsewhere(fixture.uid());

    assert!(
        !fixture
            .transfer(&[fixture.uid(), fixture.second()], true)
            .ok,
        "a message that is gone was transferred"
    );

    assert_eq!(
        emissions(&context),
        vec![Emission {
            added: Vec::new(),
            removed: vec![fixture.uid().to_string(), fixture.second().to_string()],
            changed: Vec::new(),
            recent: Vec::new(),
        }]
    );
}

/// A mailbox [`jmap_mail_sync::FolderTree::merge_shared`] merges in from a
/// shared account is a mailbox of a *different* JMAP account, and `Email/set`
/// is a method call under one `accountId`. A transfer between two such
/// mailboxes
/// of the same shared account must reach that account, not the account this
/// store otherwise addresses.
#[test]
fn transferring_between_two_shared_mailboxes_lands_in_their_owning_account() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();

    let shared_account_id = Id::new("agent-shared-owner");
    let (shared_archive_id, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let inbox = sharer.seed_mailbox("Inbox", None);
        let archive = sharer.seed_mailbox("Archive", None);
        let uid = sharer.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "One o'clock.",
            "2026-01-15T09:30:00Z",
        ));
        (archive, uid)
    };

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let source = open(&account, "Shared/Bob/Inbox");
    let destination = open(&account, "Shared/Bob/Archive");

    let list = StringArray::of(&[&shared_uid]);
    let mut transferred: *mut GPtrArray = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of one store, an array of NUL-terminated uids
    // alive across the call, and two out-parameters that are writable and
    // currently NULL.
    let ok = unsafe {
        camel_folder_transfer_messages_to_sync(
            source,
            list.as_ptr(),
            destination,
            GTRUE,
            &mut transferred,
            ptr::null_mut(),
            &mut error,
        )
    };
    Transferred::new(ok, transferred, error).expect_ok();

    let state = server.state();
    let state = state.lock().unwrap();
    assert!(
        state.account(&account_id).unwrap().emails.is_empty(),
        "the message must not change in this store's own account"
    );
    assert_eq!(
        state
            .account(&shared_account_id)
            .unwrap()
            .emails
            .get(&shared_uid)
            .unwrap()
            .mailbox_ids
            .clone()
            .unwrap_or_default()
            .into_keys()
            .collect::<Vec<_>>(),
        vec![shared_archive_id],
        "the message must move in the shared mailbox's own account"
    );

    // SAFETY: the two references this test took from `get_folder_sync`.
    unsafe {
        g_object_unref(source.cast());
        g_object_unref(destination.cast());
    }
}

/// One step on the message: a move, a copy or a deletion, from and into Inbox (0),
/// Archive (1) or Projects (2). A `q` closes and starts Evolution, with no connection.
type Step = (char, usize, usize);

/// Does `before`, then loses the answer or the request of the walk of `lost`, and does
/// `after` offline. With `lost` empty, `before` runs online, and no listing shows it.
/// Gives the mailboxes of the message after all walks, and the mailbox ids.
fn mailboxes_after_steps(
    before: &[Step],
    lost: Option<(usize, Fault)>,
    after: &[Step],
    reverse: bool,
) -> (Vec<Id>, [Id; 4]) {
    let account = Account::open().keep_directory();
    let fixture = Fixture::seeded_on(1, MockServer::builder(), account);
    let _no_push = fixture.server.hold_event_source();
    let account_id = fixture.server.account_id().clone();
    let trash_id = fixture.server.with_account_mut(account_id, |account| {
        account.create_mailbox("Trash", Some(role::TRASH), None)
    });
    fixture.list_folders();
    let projects = open(&fixture.account, "Projects");
    let first_folders = [fixture.inbox, fixture.archive, projects];
    let mut folders = first_folders;
    let mut opened = vec![projects];
    let mut restarted = None;
    let mut run = |steps: &[Step]| {
        for (kind, from, to) in steps {
            match kind {
                'q' => {
                    let account = Account::open_at(fixture.account.directory());
                    folders = ["Inbox", "Archive", "Projects"].map(|path| open(&account, path));
                    opened.extend(folders);
                    restarted = Some(account);
                }
                'd' => {
                    let mark = CAMEL_MESSAGE_DELETED;
                    fixture.click(folders[*from], fixture.uid(), mark, true);
                }
                _ => fixture
                    .transfer_straight(folders[*from], folders[*to], &[fixture.uid()], *kind == 'm')
                    .expect_ok(),
            }
        }
    };
    if lost.is_some() {
        assert!(fixture.account.jmap().drop_connection());
    }
    run(before);
    if let Some((folder, fault)) = lost {
        let faults = fixture.reconnect_with_faults();
        faults.on_next("Email/set", fault);
        assert!(
            !fixture.synchronize(first_folders[folder]).ok,
            "nothing was lost"
        );
    }
    assert!(fixture.account.jmap().drop_connection());
    run(after);

    let account = restarted.as_ref().unwrap_or(&fixture.account);
    let client = Client::connect(fixture.server.origin(), Credentials::none());
    let sync = MailSync::new(client.expect("connected"), fixture.server.account_id());
    account.connect(sync);
    let mut walks = folders;
    if reverse {
        walks.reverse();
    }
    for folder in walks.into_iter().chain(walks) {
        fixture.synchronize(folder).expect_ok();
    }
    for folder in opened {
        // SAFETY: the references that this function took from `open`.
        unsafe { g_object_unref(folder.cast()) };
    }
    let found = fixture.mailboxes_on_server(fixture.uid());
    let ids = [
        fixture.inbox_id.clone(),
        fixture.archive_id.clone(),
        fixture.projects_id.clone(),
        trash_id,
    ];
    (found.keys().cloned().collect(), ids)
}

/// The mailboxes that differ from `expected` (3 is the trash), in both orders of walks.
fn wrong_mailboxes(
    before: &[Step],
    lost: Option<(usize, fn() -> Fault)>,
    after: &[Step],
    expected: &[usize],
) -> Vec<String> {
    let mut wrong = Vec::new();
    for reverse in [false, true] {
        let lost = lost.map(|(folder, fault)| (folder, fault()));
        let (found, ids) = mailboxes_after_steps(before, lost, after, reverse);
        let mut found: Vec<usize> = found
            .iter()
            .filter_map(|id| ids.iter().position(|known| known == id))
            .collect();
        found.sort_unstable();
        // A deletion that goes out before the copy back puts the message there too.
        if found.len() > 1 {
            found.retain(|at| *at != 3);
        }
        if found != expected {
            wrong.push(format!(
                "{before:?}, {after:?}, reverse {reverse}: {found:?}, not {expected:?}"
            ));
        }
    }
    wrong
}

/// The request or the answer of a queued move is lost. The server can have taken the
/// message out of its first folder. Offline, the user copies or moves it back there, and
/// also takes one more step. Each step counts, in each order of the walks.
#[test]
fn a_message_comes_back_to_the_folder_that_a_lost_move_left() {
    let moved = ('m', 0, 1);
    let copy_back = ('c', 1, 0);
    let restart = ('q', 0, 0);
    let cases: [(&[Step], &[Step], &[usize]); 12] = [
        (&[moved], &[copy_back, ('m', 1, 2)], &[0, 2]),
        (&[moved], &[copy_back, ('c', 1, 2)], &[0, 1, 2]),
        (&[moved], &[('m', 1, 2), ('c', 2, 0)], &[0, 2]),
        (&[moved], &[('c', 1, 2), ('c', 2, 0)], &[0, 1, 2]),
        (&[moved], &[copy_back, ('d', 1, 1)], &[0]),
        (&[moved], &[('m', 1, 2), ('d', 2, 2)], &[3]),
        (&[moved], &[restart, ('m', 1, 0)], &[0]),
        (&[moved], &[restart, ('m', 1, 2)], &[2]),
        (&[('c', 0, 2), moved], &[('m', 2, 0)], &[0, 1]),
        (&[('c', 0, 2), moved], &[('c', 2, 0), ('m', 2, 1)], &[0, 1]),
        (
            &[('c', 0, 2), moved],
            &[('m', 2, 0), restart, ('m', 1, 2)],
            &[0, 2],
        ),
        (
            &[('c', 0, 2), moved],
            &[('c', 2, 0), restart, ('m', 1, 0)],
            &[0, 2],
        ),
    ];
    let mut wrong = Vec::new();
    for (before, after, expected) in cases {
        for fault in [|| Fault::DropResponse, || Fault::DropRequest] {
            wrong.extend(wrong_mailboxes(before, Some((0, fault)), after, expected));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The user copies a message online, and no listing of that folder shows it yet. Offline,
/// the user moves it there, takes one more step, and then deletes the message in the last
/// folder. The first move waits on a different row and must not put it back.
#[test]
fn a_deletion_counts_in_a_folder_that_did_not_list_the_message() {
    let copied = [('c', 0, 1)];
    let mut wrong = Vec::new();
    for (after, expected) in [
        ([('m', 0, 1), ('c', 1, 0), ('d', 1, 1)], 0),
        ([('m', 0, 1), ('m', 1, 2), ('d', 2, 2)], 3),
    ] {
        wrong.extend(wrong_mailboxes(&copied, None, &after, &[expected]));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The answer of an online move is lost, and the message stays in the list of the inbox.
/// Offline, the user moves it to a third folder and back. The server can miss it in the
/// inbox since the first move.
#[test]
fn a_message_comes_back_offline_after_an_online_move_with_no_answer() {
    for landed in [true, false] {
        let fixture = Fixture::start();
        let _no_push = fixture.server.hold_event_source();
        fixture.list_folders();
        let projects = open(&fixture.account, "Projects");
        let uids = [fixture.uid()];
        let fault = match landed {
            true => Fault::DropResponse,
            false => Fault::DropRequest,
        };
        fixture.reconnect_with_faults().on_next("Email/set", fault);
        assert!(!fixture.transfer(&uids, true).ok, "nothing was lost");

        assert!(fixture.account.jmap().drop_connection());
        for (from, to) in [(fixture.inbox, projects), (projects, fixture.inbox)] {
            fixture.transfer_straight(from, to, &uids, true).expect_ok();
        }
        fixture.reconnect();
        fixture.synchronize(fixture.inbox).expect_ok();
        let mailboxes = mailboxes_after_all_walks(&fixture, projects);
        assert!(
            mailboxes.contains(&fixture.inbox_id),
            "landed {landed}: {mailboxes:?}"
        );
    }
}

/// Lives as long as the store that carries it, so a test can tell whether a
/// fixture released its `CamelStore` instead of leaking it and its threads.
static LIVE_STORE: ObjectData<Arc<()>> = ObjectData::new(c"transfer-test-live-store");

fn track_store(account: &Account) -> Arc<()> {
    let alive = Arc::new(());
    // SAFETY: `account.store` is a live `CamelStore` GObject; GObject drops
    // the clone when it finalizes the store.
    unsafe { LIVE_STORE.set(account.store.cast(), Arc::clone(&alive)) };
    alive
}

/// Dropping a fixture must finalize its `CamelStore` and stop its connection,
/// so the store's threads do not accumulate across tests.
#[test]
fn dropping_a_fixture_releases_its_store() {
    let fixture = Fixture::start();
    let store_alive = track_store(&fixture.account);
    fixture.transfer(&[fixture.uid()], true).expect_ok();
    drop(fixture);
    assert_eq!(
        Arc::strong_count(&store_alive),
        1,
        "the mail store stayed alive after the fixture dropped"
    );

    let context = Context::push();
    let fixture = Fixture::start().watched(&context, |fixture| fixture.inbox);
    let watched_store_alive = track_store(&fixture.account);
    fixture.transfer(&[fixture.uid()], true).expect_ok();
    drop(fixture);
    assert_eq!(
        Arc::strong_count(&watched_store_alive),
        1,
        "the watched fixture's mail store stayed alive after drop"
    );
    drop(context);

    let mut fixture = Fixture::restartable();
    let first_store = track_store(&fixture.account);
    let projects = fixture.restart_offline();
    assert_eq!(
        Arc::strong_count(&first_store),
        1,
        "restart_offline left the previous mail store alive"
    );
    let second_store = track_store(&fixture.account);
    // SAFETY: the reference that `restart_offline` returned.
    unsafe { g_object_unref(projects.cast()) };

    let restarted = Account::open_at(fixture.account.directory());
    let restarted_store = track_store(&restarted);
    let client = Client::connect(fixture.server.origin(), Credentials::none()).expect("connected");
    restarted.connect(MailSync::new(client, fixture.server.account_id()));
    let inbox = open(&restarted, "Inbox");
    fixture.refresh(inbox);
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(inbox.cast()) };
    drop(restarted);
    assert_eq!(
        Arc::strong_count(&restarted_store),
        1,
        "the restarted account's mail store stayed alive after drop"
    );

    drop(fixture);
    assert_eq!(
        Arc::strong_count(&second_store),
        1,
        "the restarted mail store stayed alive after the fixture dropped"
    );
}
