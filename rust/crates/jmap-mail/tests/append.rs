// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `append_message_sync`: the vfunc that puts a message Camel holds into a
//! JMAP folder.
//!
//! [`crate::transfer`] moves a message the *account already has* into another
//! of its mailboxes. That is one `Email/set` call. This file covers a
//! different arrival: a `CamelMimeMessage` from an outside source. Sources
//! include the folder another account's message was dragged out of, the
//! composer saving a draft, and a `.eml` file the user dropped on the folder.
//! A JMAP account takes such a message only through `Email/import` over an
//! uploaded blob. [`MailSync::import_message`] built the sync half of that
//! earlier. These tests cover the Camel half.
//!
//! ## The message goes up as the bytes Camel would write out
//!
//! The vfunc argument is an object, but `Email/import` takes a blob, so
//! something must serialize it. [`jmap_mail::mime`] does this, using Camel's
//! own writer. [`crate::message`] parses incoming mail with Camel's parser for
//! the same reason: the emit on the way out must also be Camel's. Otherwise
//! this provider would be a second MIME implementation that disagrees with
//! the first about the message content. [`jmap_mail::mime`] has its own
//! module and its own tests, because sending needs the same bytes. These
//! tests check what an append does with the serialized bytes.
//!
//! [`the_message_that_went_up_is_the_message_that_comes_back_down`] checks
//! that round trip end to end: append as an object, list as a row, open again
//! as an object. Every step is a place a byte could be lost.
//!
//! ## The row comes from the listing, not from the append
//!
//! An append adds nothing to the folder's summary.
//! [`an_appended_message_does_not_appear_in_the_folder_until_it_is_listed`]
//! checks this. [`crate::transfer`] made the same decision for the folder a
//! message is dragged *into*, for the same reason: this side holds only a
//! uid. A row built from a uid alone would be a message list line with no
//! subject, sender, or date, until a refresh replaces it.
//!
//! ## What Camel knows about the message that the message does not say
//!
//! The `CamelMessageInfo` argument is the folder's answer to "and this is
//! what it was". Two parts of it reach the server: the flags and labels, as
//! keywords, and `date_received`, as `receivedAt`. Both matter for the
//! ordinary case of moving mail between two accounts. A transfer that
//! arrives unread when it was read, or dated to the moment of the copy,
//! loses something the user could see.
//!
//! The argument may also be absent. `camel_folder_append_message_sync`
//! declares it nullable, and Camel's own callers pass NULL for a message
//! with no known history. [`a_message_appended_with_no_row_carries_no_keywords`]
//! checks this normal case, not a defensive one.
//!
//! ## Offline
//!
//! [`appending_to_a_folder_of_a_disconnected_account_is_queued_and_shown_locally`]
//! covers ROADMAP item 176(b)'s pending append: with no connection, the
//! append does not fail, and unlike the connected case above, a row for the
//! message appears in the folder right away, because there is no listing to
//! wait for.
//!
//! [`crate::transfer`]: jmap_mail::transfer
//! [`crate::message`]: jmap_mail::message
//! [`MailSync::import_message`]: jmap_mail_sync::MailSync::import_message

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;

use common::array::StringArray;
use common::signals::{Context, alerts, watch_alerts};
use common::{Account, calls_of};
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_FOLDER_ERROR_INSUFFICIENT_PERMISSION, CAMEL_FOLDER_ERROR_INVALID, CAMEL_MESSAGE_DELETED,
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelDataWrapper,
    CamelFolder, CamelFolderClass, CamelMessageInfo, CamelMimeMessage,
    camel_data_wrapper_construct_from_data_sync, camel_folder_append_message_sync,
    camel_folder_error_quark, camel_folder_get_folder_summary, camel_folder_get_message_sync,
    camel_folder_refresh_info_sync, camel_folder_summary_get, camel_folder_synchronize_sync,
    camel_message_info_get_flags, camel_message_info_new, camel_message_info_set_date_received,
    camel_message_info_set_flags, camel_message_info_set_user_flag, camel_mime_message_get_subject,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, GPtrArray, g_free, gboolean, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::folder::{JmapFolder, folder_type};
use jmap_mail::message_info::pending_append;
use jmap_mail::summary::set_summary_state;
use jmap_mail_sync::{MailSync, MessageSummary};
use jmap_mock::MockServer;
use jmap_proto::mail::{MailboxRights, role};
use jmap_proto::{Id, State};

/// The RFC 5322 bytes of the message to append: CRLF line endings, a header
/// block, a blank line, and a body.
const MESSAGE: &[u8] = b"From: Bob <bob@example.com>\r\n\
To: Alice <alice@example.com>\r\n\
Subject: Lunch?\r\n\
Message-ID: <lunch@example.com>\r\n\
Date: Thu, 15 Jan 2026 09:30:00 +0000\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// One connected account with one empty folder open. This is the state every
/// append starts from: a folder receiving an outside message may not yet be
/// listed.
struct Fixture {
    server: MockServer,
    account: Account,
    archive: *mut CamelFolder,
    archive_id: Id,
}

impl Fixture {
    fn start() -> Self {
        Self::started_with(MockServer::builder())
    }

    fn started_with(builder: jmap_mock::MockServerBuilder) -> Self {
        let server = builder.start();
        let account_id = server.account_id();
        let archive_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_mailbox("Archive", None)
        };

        let account = Account::open();
        let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
        account.connect(MailSync::new(client, account_id));

        let archive = open(&account, "Archive");

        Self {
            server,
            account,
            archive,
            archive_id,
        }
    }

    /// The same single-folder account, with myRights already set on its one
    /// mailbox before the first listing. The mailbox has every right except
    /// mayAddItems, the shape a read-only share leaves.
    fn started_without_add_rights() -> Self {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let archive_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let id = account.seed_mailbox("Archive", None);
            account.mailboxes.transaction(|mailboxes| {
                let mailbox = mailboxes.get(&id).expect("the seeded mailbox").clone();
                let denied = mailbox.with_my_rights(MailboxRights::new().with_may_add_items(false));
                assert!(
                    mailboxes.update(&id, denied),
                    "the seeded mailbox was not there"
                );
            });
            id
        };

        let account = Account::open();
        let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
        account.connect(MailSync::new(client, account_id));

        let archive = open(&account, "Archive");

        Self {
            server,
            account,
            archive,
            archive_id,
        }
    }

    /// Appends through Camel's own wrapper, the function Evolution calls when
    /// a message arrives in the folder from outside the account.
    fn append(&self, message: &Message, info: *mut CamelMessageInfo) -> Appended {
        let mut uid: *mut glib_sys::gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, a live message, an info that is NULL
        // or a live row, and two out-parameters that are writable and currently
        // NULL.
        let ok = unsafe {
            camel_folder_append_message_sync(
                self.archive,
                message.0,
                info,
                &mut uid,
                ptr::null_mut(),
                &mut error,
            )
        };
        Appended::new(ok, uid, error)
    }

    /// Appends through the pointer in the class, skipping what Camel's
    /// wrapper does on the way in.
    ///
    /// This is not a shortcut: it is the only way to test the vfunc directly.
    /// `camel_folder_append_message_sync` connects the service before it
    /// dispatches, so the wrapper reconnects a store whose connection was
    /// dropped. Against these settings, which name no server, the
    /// reconnection fails first, so the reported failure is the
    /// reconnection's (`URL_INVALID`), not the vfunc's. [`crate::transfer`]'s
    /// tests reach past the wrapper for the same reason.
    fn append_straight(&self, message: &Message, info: *mut CamelMessageInfo) -> Appended {
        let mut uid: *mut glib_sys::gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs class_init, which installs the
        // vfunc. The folder is an instance of that class. Both
        // out-parameters are writable and currently NULL.
        let ok = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .append_message_sync
                .expect("the folder cannot append messages");
            let ok = vfunc(
                self.archive,
                message.0,
                info,
                &mut uid,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            ok
        };
        Appended::new(ok, uid, error)
    }

    /// What the mailbox holds now, as a folder refresh would find it. This
    /// asks the server, not the summary, because an append does not write
    /// the summary.
    fn listing(&self) -> Vec<MessageSummary> {
        let client =
            Client::connect(self.server.origin(), Credentials::none()).expect("connected again");
        let sync = MailSync::new(client, self.server.account_id());
        let (_, messages) = sync.messages(&self.archive_id).expect("the mailbox lists");
        messages
    }

    /// The one row the mailbox holds, or a failure naming how many it holds
    /// instead.
    fn only(&self) -> MessageSummary {
        let messages = self.listing();
        assert_eq!(messages.len(), 1, "one appended message");
        messages.into_iter().next().expect("the row just counted")
    }

    /// The keywords the server holds for the message.
    fn keywords_on_server(&self, uid: &Id) -> BTreeMap<String, bool> {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&account_id).unwrap();
        account
            .emails
            .get(uid)
            .expect("the appended message")
            .keywords
            .clone()
            .unwrap_or_default()
    }

    /// The mailbox a local row's pending append is queued for, or `None` if
    /// the row has none (including no row at all).
    fn pending_append(&self, uid: &str) -> Option<Id> {
        let uid = CString::new(uid).expect("a uid with no NUL");
        // SAFETY: a live folder with a summary, a NUL-terminated uid alive
        // across the call, and one reference to the row, released here.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.archive);
            assert!(!summary.is_null(), "the folder has no summary");
            let info: *mut CamelMessageInfo = camel_folder_summary_get(summary, uid.as_ptr());
            if info.is_null() {
                return None;
            }
            let append = pending_append(info);
            g_object_unref(info.cast());
            append.map(|append| append.mailbox().clone())
        }
    }

    /// Deletes the not-yet-uploaded bytes a pending append queued, the way
    /// only a damaged cache directory would: `replay_append` still finds the
    /// row and its mark, but the bytes behind them are gone.
    fn lose_pending_append_bytes(&self, uid: &str) {
        // SAFETY: `self.archive` is a live `JmapFolder` for the whole fixture.
        unsafe {
            let folder = JmapFolder::borrow(self.archive).expect("a live JmapFolder");
            let cache = folder
                .pending_append_cache()
                .expect("the folder has a pending-append cache");
            cache.remove(uid);
        }
    }

    /// Appends through the pointer in the class, like [`Self::append_straight`],
    /// but with the `appended_uid` out-parameter itself NULL: the shape
    /// `message_info::report`'s own doc allows for a caller with no interest
    /// in the new uid.
    fn append_with_uid_ignored(
        &self,
        message: &Message,
        info: *mut CamelMessageInfo,
    ) -> (bool, *mut GError) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs class_init, which installs the
        // vfunc. The folder is an instance of that class, the message and
        // info meet the vfunc's own contract, and the error out-parameter is
        // writable and currently NULL. `report` documents `appended_uid`
        // itself as nullable.
        let ok = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .append_message_sync
                .expect("the folder cannot append messages");
            let ok = vfunc(
                self.archive,
                message.0,
                info,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            ok
        };
        (ok != GFALSE, error)
    }

    /// Synchronises through Camel's wrapper, and expects no error.
    fn synchronize_ok(&self) {
        let (ok, error) = self.synchronize();
        Appended::new(gboolean::from(ok), ptr::null_mut(), error).expect_ok();
    }

    fn seed_mailbox(&self, name: &str) {
        self.seed_mailbox_with_role(name, None);
    }

    fn seed_mailbox_with_role(&self, name: &str, role: Option<&str>) {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.server.account_id()).unwrap();
        account.seed_mailbox(name, role);
    }

    /// Whether the row of `uid` is marked deleted, so the message list hides it.
    fn is_deleted(&self, uid: &str) -> bool {
        self.with_row(uid, |row| {
            // SAFETY: a live row, by the contract of `with_row`.
            unsafe { camel_message_info_get_flags(row) & CAMEL_MESSAGE_DELETED != 0 }
        })
    }

    /// Marks a row the way the Delete key does.
    fn mark_deleted(&self, uid: &str) {
        self.with_row(uid, |row| {
            // SAFETY: a live row, by the contract of `with_row`.
            unsafe {
                camel_message_info_set_flags(row, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DELETED)
            }
        });
    }

    /// Calls `use_row` with the live row of `uid`.
    fn with_row<T>(&self, uid: &str, use_row: impl FnOnce(*mut CamelMessageInfo) -> T) -> T {
        let uid = CString::new(uid).expect("a uid with no NUL");
        // SAFETY: a live folder with a summary, and one reference to the row,
        // released after its use.
        unsafe {
            let summary = camel_folder_get_folder_summary(self.archive);
            let info = camel_folder_summary_get(summary, uid.as_ptr());
            assert!(!info.is_null(), "the folder has no such row");
            let result = use_row(info);
            g_object_unref(info.cast());
            result
        }
    }

    /// Connects the store again after `drop_connection`.
    fn reconnect(&self) {
        let client =
            Client::connect(self.server.origin(), Credentials::none()).expect("connected again");
        self.account
            .connect(MailSync::new(client, self.server.account_id()));
    }

    /// Removes the mailbox the way another client would.
    fn removed_elsewhere(&self) {
        let account_id = self.server.account_id();
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let mailbox = self.archive_id.clone();
        account.mailboxes.transaction(|mailboxes| {
            assert!(
                mailboxes.destroy(&mailbox),
                "the seeded mailbox was not there"
            );
        });
    }

    /// Lists the folder the way Evolution's message list does.
    fn refresh(&self) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is writable
        // and currently NULL.
        unsafe {
            assert_ne!(
                camel_folder_refresh_info_sync(self.archive, ptr::null_mut(), &mut error),
                GFALSE,
                "the folder would not refresh"
            );
        }
    }

    /// The subject of the message that opens for `uid`, or the error text.
    /// Through the pointer in the class, so that no reconnect comes first.
    fn opened(&self, uid: &str) -> Result<String, String> {
        let uid = CString::new(uid).expect("a uid with no NUL");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of the class, a NUL-terminated uid, and an error
        // that is writable and currently NULL. This function owns the results.
        unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .get_message_sync
                .expect("the folder cannot open messages");
            let message = vfunc(self.archive, uid.as_ptr(), ptr::null_mut(), &mut error);
            g_type_class_unref(class.cast());
            if message.is_null() {
                return Err(Appended::new(GFALSE, ptr::null_mut(), error).message());
            }
            let subject = camel_mime_message_get_subject(message);
            assert!(!subject.is_null(), "the message that opened has no subject");
            let subject = CStr::from_ptr(subject).to_string_lossy().into_owned();
            g_object_unref(message.cast());
            Ok(subject)
        }
    }

    /// Through Camel's own wrapper, the way Evolution's generic reconnect
    /// flush calls it on every open folder.
    fn synchronize(&self) -> (bool, *mut GError) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder of ours, and an out-parameter that is writable
        // and currently NULL.
        let ok = unsafe {
            camel_folder_synchronize_sync(self.archive, GFALSE, ptr::null_mut(), &mut error)
        };
        (ok != GFALSE, error)
    }

    /// Files a row of the folder into `destination` through the pointer in the
    /// class, for the reason that `synchronize_straight` gives.
    fn file(&self, destination: *mut CamelFolder, uid: &str, moves: bool) -> Appended {
        let uids = StringArray::of(&[uid]);
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: two live folders of the class, a uid array that outlives the
        // call, and an error that is writable and currently NULL.
        let ok = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .transfer_messages_to_sync
                .expect("the folder cannot transfer messages");
            let ok = vfunc(
                self.archive,
                uids.as_ptr(),
                destination,
                gboolean::from(moves),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            ok
        };
        Appended::new(ok, ptr::null_mut(), error)
    }

    /// Through the pointer in the class, skipping what Camel's wrapper does
    /// on the way in: the wrapper reconnects the service before it
    /// dispatches, so a call through it while genuinely offline fails at
    /// that reconnection (these settings name no server), not in the vfunc
    /// this crate installed. `tests/synchronize.rs`'s own
    /// `synchronize_straight` is the same shortcut, for the same reason.
    fn synchronize_straight(&self) -> (bool, *mut GError) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs class_init, which installs the
        // vfunc. The folder is an instance of that class, and the
        // out-parameter is writable and currently NULL.
        let ok = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .synchronize_sync
                .expect("the folder cannot be synchronised");
            let ok = vfunc(self.archive, GFALSE, ptr::null_mut(), &mut error);
            g_type_class_unref(class.cast());
            ok
        };
        (ok != GFALSE, error)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // SAFETY: releases the reference this fixture took from
        // `get_folder_sync`. The store this folder depends on is released
        // after this.
        unsafe { g_object_unref(self.archive.cast()) };
    }
}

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

/// The uids Camel would draw a message list from, asked of the folder the way
/// Evolution asks.
fn listed(folder: *mut CamelFolder) -> Vec<String> {
    // SAFETY: a live folder; the array comes back owned and is freed with the
    // function Camel documents for it.
    unsafe {
        let array: *mut GPtrArray = folder_dup_uids(folder);
        let uids = (0..(*array).len)
            .map(|index| {
                let uid = *(*array).pdata.add(index as usize);
                CStr::from_ptr(uid.cast()).to_string_lossy().into_owned()
            })
            .collect();
        folder_free_uids(folder, array);
        uids
    }
}

/// The object Camel hands the vfunc: a `CamelMimeMessage` parsed from bytes.
/// This is exactly how the message reaches the vfunc in Camel's own
/// cross-store transfer, through `get_message_sync` on the source folder.
struct Message(*mut CamelMimeMessage);

impl Message {
    fn parsed(source: &[u8]) -> Self {
        // SAFETY: a fresh message is a valid `CamelDataWrapper`, `source` is a
        // live buffer of the length given, and the error out-parameter is a
        // local that starts NULL.
        unsafe {
            let message = eds_sys::camel_mime_message_new();
            let mut error: *mut GError = ptr::null_mut();
            let parsed = camel_data_wrapper_construct_from_data_sync(
                message.cast::<CamelDataWrapper>(),
                source.as_ptr().cast(),
                source.len() as gssize,
                ptr::null_mut(),
                &mut error,
            );
            assert_ne!(parsed, GFALSE, "the fixture message would not parse");
            Self(message)
        }
    }
}

impl Drop for Message {
    fn drop(&mut self) {
        // SAFETY: the one reference, taken at construction.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// A summary row built the way Camel builds one for a message it is about to
/// append: detached from any summary, carrying whatever the source folder knew.
struct Row(*mut CamelMessageInfo);

impl Row {
    fn blank() -> Self {
        // SAFETY: NULL for the summary is the documented way to build a row
        // that belongs to none, which is what an append's argument is.
        Self(unsafe { camel_message_info_new(ptr::null_mut()) })
    }

    fn flags(self, flags: u32) -> Self {
        // SAFETY: a live row this value owns; the mask and the value are the
        // same word, which sets exactly the named bits.
        unsafe { camel_message_info_set_flags(self.0, flags, flags) };
        self
    }

    fn label(self, name: &CStr) -> Self {
        // SAFETY: as above, and a NUL-terminated name Camel copies.
        unsafe { camel_message_info_set_user_flag(self.0, name.as_ptr(), 1) };
        self
    }

    fn received_at(self, seconds: i64) -> Self {
        // SAFETY: as above.
        unsafe { camel_message_info_set_date_received(self.0, seconds) };
        self
    }
}

impl Drop for Row {
    fn drop(&mut self) {
        // SAFETY: the one reference, taken at construction.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// One append and both of its answers, owned the way Camel owns them.
struct Appended {
    ok: bool,
    uid: *mut glib_sys::gchar,
    error: *mut GError,
}

impl Appended {
    fn new(ok: gboolean, uid: *mut glib_sys::gchar, error: *mut GError) -> Self {
        Self {
            ok: ok != GFALSE,
            uid,
            error,
        }
    }

    fn expect_ok(&self) {
        assert!(self.ok, "the append failed: {}", self.message());
        assert!(self.error.is_null(), "an append that worked set an error");
    }

    /// The uid the message has in the folder, as reported.
    fn reported(&self) -> Option<String> {
        if self.uid.is_null() {
            return None;
        }
        // SAFETY: a NUL-terminated string this value owns.
        Some(unsafe { CStr::from_ptr(self.uid).to_string_lossy().into_owned() })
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

    /// The domain and code Camel reports, for the tests about a refusal.
    fn failure(&self) -> (glib_sys::GQuark, i32) {
        assert!(!self.ok, "the append was expected to fail");
        assert!(!self.error.is_null(), "a failed append set no error");
        // SAFETY: a live GError.
        unsafe { ((*self.error).domain, (*self.error).code) }
    }
}

impl Drop for Appended {
    fn drop(&mut self) {
        // SAFETY: the string and the error are both the caller's to free, and
        // this value is the caller.
        unsafe {
            if !self.uid.is_null() {
                g_free(self.uid.cast());
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

#[test]
fn an_appended_message_is_a_message_of_the_folder_it_was_appended_to() {
    let fixture = Fixture::start();
    let appended = fixture.append(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();

    // The uid the vfunc answered with is the uid the mailbox lists it under:
    // what Camel records for the message has to be what it will next find the
    // message by.
    let row = fixture.only();
    assert_eq!(appended.reported().as_deref(), Some(row.uid.as_str()));
}

#[test]
fn the_message_that_went_up_is_the_message_that_comes_back_down() {
    let fixture = Fixture::start();
    fixture
        .append(&Message::parsed(MESSAGE), ptr::null_mut())
        .expect_ok();

    // Out as an object and back in as one, through Camel's own writer and
    // Camel's own parser, with an upload and a download in between. Every
    // property below is one a serialisation that dropped a header would lose.
    let row = fixture.only();
    assert_eq!(row.subject.as_deref(), Some("Lunch?"));
    assert_eq!(
        row.from.first().map(|from| from.email.as_str()),
        Some("bob@example.com")
    );
    assert_eq!(row.message_id.as_deref(), Some("lunch@example.com"));

    fixture.refresh();
    let uid = CString::new(row.uid.as_str()).expect("a uid with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, a NUL-terminated uid alive across the
    // call, and an out-parameter that is writable and currently NULL.
    unsafe {
        let message = camel_folder_get_message_sync(
            fixture.archive,
            uid.as_ptr(),
            ptr::null_mut(),
            &mut error,
        );
        assert!(!message.is_null(), "the appended message would not open");
        let subject = camel_mime_message_get_subject(message);
        assert!(!subject.is_null(), "the reopened message lost its subject");
        assert_eq!(
            CStr::from_ptr(subject).to_string_lossy(),
            "Lunch?",
            "the reopened message is not the one that went up"
        );
        g_object_unref(message.cast());
    }
}

#[test]
fn the_flags_and_labels_a_row_carries_go_up_as_keywords() {
    let fixture = Fixture::start();
    let row = Row::blank()
        .flags(CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED)
        .label(c"Work");

    fixture.append(&Message::parsed(MESSAGE), row.0).expect_ok();

    // A message dragged in from another account arrives read if it was read:
    // the whole round trip through the keyword mapping, read back as the
    // server holds it.
    let listed = fixture.only();
    assert!(listed.flags.seen, "the appended message arrived unread");
    assert!(listed.flags.flagged, "the appended message lost its star");
    assert_eq!(listed.tags, vec!["Work".to_owned()]);
    assert_eq!(
        fixture.keywords_on_server(&listed.uid).keys().count(),
        3,
        "the server holds keywords the row did not carry"
    );
}

#[test]
fn a_message_appended_with_no_row_carries_no_keywords() {
    let fixture = Fixture::start();
    fixture
        .append(&Message::parsed(MESSAGE), ptr::null_mut())
        .expect_ok();

    // Camel declares the argument nullable. An append that invents a keyword
    // for an unknown message would put a label on it that every other
    // client would show.
    let listed = fixture.only();
    assert!(!listed.flags.seen, "an unknown message arrived read");
    assert!(listed.tags.is_empty(), "{:?}", listed.tags);
}

#[test]
fn the_moment_a_row_says_the_message_arrived_is_the_moment_it_keeps() {
    let fixture = Fixture::start();
    // 2026-01-15T09:30:00Z, which is what Camel parsed out of the message when
    // the folder it came from listed it.
    let received_at = 1_768_469_400;
    let row = Row::blank().received_at(received_at);

    fixture.append(&Message::parsed(MESSAGE), row.0).expect_ok();

    // Left to the server it would be the moment of the copy, which sorts a
    // message moved between accounts to the wrong end of the folder.
    assert_eq!(fixture.only().received_at, Some(received_at));
}

#[test]
fn a_message_appended_with_no_moment_is_dated_by_the_server() {
    let fixture = Fixture::start();
    // A row Camel built and never dated: `date_received` is zero. This does
    // not mean 1970, it means "nothing known". Sending it as a date would
    // file the message at the epoch forever.
    let row = Row::blank();

    fixture.append(&Message::parsed(MESSAGE), row.0).expect_ok();

    let received_at = fixture.only().received_at.expect("the server dated it");
    assert!(received_at > 0, "{received_at}");
}

#[test]
fn an_appended_message_does_not_appear_in_the_folder_until_it_is_listed() {
    let fixture = Fixture::start();
    let appended = fixture.append(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();

    // The row is the listing's to write, for [`crate::transfer`]'s reason: a
    // row built from a uid alone would be a message list line with no subject,
    // sender or date.
    assert!(
        listed(fixture.archive).is_empty(),
        "the append wrote a row of its own"
    );

    fixture.refresh();
    assert_eq!(
        listed(fixture.archive),
        vec![appended.reported().expect("a uid was reported")]
    );
}

/// ROADMAP item 176(b): an append made with no connection must not fail
/// outright. `append_message_sync` queues the message on a local row and
/// reports success, the same way an offline move or an offline Expunge
/// already succeeds locally ([`crate::transfer`], [`crate::expunge`]). Unlike
/// a connected append, the row appears at once: there is no listing to wait
/// for while offline.
#[test]
fn appending_to_a_folder_of_a_disconnected_account_is_queued_and_shown_locally() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();

    let uid = appended.reported().expect("a queued append reports a uid");
    assert!(
        uid.starts_with("jmap-local-"),
        "a queued append's uid must be tagged as synthetic: {uid}"
    );
    assert_eq!(
        listed(fixture.archive),
        vec![uid.clone()],
        "a queued append must show in the folder right away, with no listing"
    );

    let state = fixture.server.state();
    let state = state.lock().unwrap();
    assert!(
        state
            .account(&fixture.server.account_id())
            .unwrap()
            .blobs
            .is_empty(),
        "a queued append must not reach the server at all"
    );
    drop(state);

    assert_eq!(
        fixture.pending_append(&uid),
        Some(fixture.archive_id.clone()),
        "the queued row must remember which mailbox the append is bound for"
    );
}

#[test]
fn a_queued_append_opens_before_its_upload() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let uid = appended.reported().expect("a queued append reports a uid");

    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"), "offline");

    // The row waits for the next synchronise, so the server has no such message.
    fixture.reconnect();
    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"), "online");
}

/// Going offline normally lets a queued append succeed locally
/// ([`appending_to_a_folder_of_a_disconnected_account_is_queued_and_shown_locally`]),
/// because queuing is only a local disk write. That write can itself fail,
/// for example a full disk or a cache directory a sweep left read-only. The
/// append must then fail and report no uid, not claim success for a draft it
/// could not even remember.
///
/// A regular file takes the place of the store's subdirectory. A read-only
/// directory does not stop root, and CI runs some legs as root.
#[test]
fn an_offline_append_whose_local_queue_cannot_be_written_fails_cleanly() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let blocker = std::path::Path::new(&fixture.account.cache_dir()).join("pending-append");
    if blocker.is_dir() {
        std::fs::remove_dir_all(&blocker).expect("the empty store can be removed");
    }
    std::fs::write(&blocker, b"").expect("the cache directory is writable");

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());

    // Remove the file before any assertion can panic, so that the teardown
    // of the fixture finds the directory it expects.
    std::fs::remove_file(&blocker).expect("the file is still there");

    // SAFETY: no arguments, and the quark registers itself.
    let quark = unsafe { eds_sys::camel_service_error_quark() };
    assert_eq!(
        appended.failure(),
        (quark, eds_sys::CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32),
        "{}",
        appended.message()
    );
    assert_eq!(appended.reported(), None, "a failed append reported a uid");
    assert!(
        listed(fixture.archive).is_empty(),
        "an append that could not even be queued must leave no row behind"
    );
}

/// ROADMAP item 176(b)'s reconnect walk: synchronising a folder that still
/// holds an unsent append must not fail. Before the walk learned to skip a
/// pending-append row, `push_row` read the row's own flags and labels as a
/// keyword change against its synthetic uid and tried to send it, which
/// only `Email/set` on a real uid can ever answer.
#[test]
fn synchronising_a_folder_with_a_queued_append_still_offline_does_not_fail() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let row = Row::blank()
        .flags(CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED)
        .label(c"Work");
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), row.0);
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");

    let (ok, error) = fixture.synchronize_straight();
    assert!(
        ok,
        "a still-offline synchronise with a queued append must not fail: {}",
        if error.is_null() {
            "no error".to_owned()
        } else {
            // SAFETY: a live GError from the call above.
            unsafe {
                CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned()
            }
        }
    );
    // SAFETY: NULL or a GError this function owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }
    assert_eq!(
        listed(fixture.archive),
        vec![local_uid],
        "the queued row must stay exactly as it was"
    );
}

/// The queued append reaches the server once the store reconnects, with no
/// explicit `Email/import` call from the client beyond the generic
/// `CamelOfflineStore` reconnect flush: the same flush `transfer.rs`'s own
/// queued-move test already proves exists for a pending filing.
#[test]
fn a_queued_append_lands_once_the_store_reconnects() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let row = Row::blank()
        .flags(CAMEL_MESSAGE_SEEN | CAMEL_MESSAGE_FLAGGED)
        .label(c"Work");
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), row.0);
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");

    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    fixture
        .account
        .connect(MailSync::new(client, fixture.server.account_id()));

    let (ok, error) = fixture.synchronize();
    assert!(
        ok,
        "the reconnect synchronise failed: {}",
        if error.is_null() {
            "no error".to_owned()
        } else {
            // SAFETY: a live GError from the call above.
            unsafe {
                CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned()
            }
        }
    );
    // SAFETY: NULL or a GError this function owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    assert!(
        fixture.pending_append(&local_uid).is_none(),
        "the synthetic row must be gone after the append lands"
    );
    let remaining = listed(fixture.archive);
    assert_eq!(
        remaining.len(),
        1,
        "exactly the one landed row must remain: {remaining:?}"
    );
    let new_uid = &remaining[0];
    assert!(
        *new_uid != local_uid && !new_uid.starts_with("jmap-local-"),
        "the landed row must carry the server's own uid, not the synthetic one: {new_uid}"
    );

    let message = fixture.only();
    assert_eq!(message.uid.as_str(), new_uid);
    assert!(message.flags.seen, "the landed append lost its read flag");
    assert!(message.flags.flagged, "the landed append lost its star");
    assert_eq!(message.tags, vec!["Work".to_owned()]);
}

#[test]
fn a_move_of_a_queued_append_after_the_reconnect_keeps_the_message() {
    // The user saves a draft while offline, comes back online, and moves the
    // draft before the reconnect walk has sent it.
    let fixture = Fixture::start();
    let projects_id = {
        let account_id = fixture.server.account_id();
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_mailbox("Projects", None)
    };
    fixture.account.jmap().drop_connection();
    let row = Row::blank().flags(CAMEL_MESSAGE_SEEN);
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), row.0);
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    fixture
        .account
        .connect(MailSync::new(client, fixture.server.account_id()));
    let projects = open(&fixture.account, "Projects");

    let uids = StringArray::of(&[local_uid.as_str()]);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: referencing the class runs class_init, which installs the
    // vfunc. Both folders are instances of that class, the uid array outlives
    // the call, and the error is writable and currently NULL.
    let ok = unsafe {
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class)
            .transfer_messages_to_sync
            .expect("the folder cannot transfer messages");
        let ok = vfunc(
            fixture.archive,
            uids.as_ptr(),
            projects,
            gboolean::from(true),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        ok
    };
    // Report the failure, if any, before the check of the server.
    let moved = Appended::new(ok, ptr::null_mut(), error);
    let (ok, error) = fixture.synchronize();
    // SAFETY: NULL or a GError this test owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }
    assert!(ok, "the synchronise after the move failed");

    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    let sync = MailSync::new(client, fixture.server.account_id());
    let (_, in_projects) = sync.messages(&projects_id).expect("the mailbox lists");
    let in_archive = fixture.listing();
    // SAFETY: the reference `camel_store_get_folder_sync` handed over.
    unsafe { g_object_unref(projects.cast()) };
    assert_eq!(
        in_projects.len() + in_archive.len(),
        1,
        "the draft that waited for its upload is lost (move: {})",
        moved.message()
    );
    moved.expect_ok();
    assert_eq!(in_projects.len(), 1, "the draft did not move");
}

#[test]
fn appending_to_a_mailbox_the_account_no_longer_has_fails() {
    let fixture = Fixture::start();
    fixture.removed_elsewhere();

    let appended = fixture.append(&Message::parsed(MESSAGE), ptr::null_mut());
    assert!(
        !appended.ok && !appended.error.is_null(),
        "the message was appended to a mailbox that is gone"
    );
    assert_eq!(
        appended.reported(),
        None,
        "an append that failed reported a uid"
    );
}

/// A shared mailbox whose `myRights.mayAddItems` is `false` (RFC 8621 §2) has
/// the shape a read-only share leaves. The append is refused locally, from
/// the last listing, instead of being uploaded for the server to reject.
#[test]
fn appending_to_a_mailbox_without_add_rights_is_refused_locally() {
    let fixture = Fixture::started_without_add_rights();

    let appended = fixture.append(&Message::parsed(MESSAGE), ptr::null_mut());

    // SAFETY: no arguments, and the quark registers itself.
    let quark = unsafe { camel_folder_error_quark() };
    assert_eq!(
        appended.failure(),
        (quark, CAMEL_FOLDER_ERROR_INSUFFICIENT_PERMISSION as i32),
        "{}",
        appended.message()
    );
    assert_eq!(
        appended.reported(),
        None,
        "an append that failed reported a uid"
    );

    // Nothing reached the server: the refusal is local, before the upload.
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    assert!(
        state
            .account(&fixture.server.account_id())
            .unwrap()
            .blobs
            .is_empty(),
        "a locally refused append still uploaded the message"
    );
}

/// ROADMAP item 179(d), the append-path slice: a mailbox
/// [`jmap_mail_sync::FolderTree::merge_shared`] merges in from a shared
/// account is a mailbox of a *different* JMAP account, and `Email/import` is
/// a method call under one `accountId`. Appending to it must reach the
/// mailbox's own account, not the account this store otherwise addresses.
#[test]
fn appending_to_a_shared_mailbox_lands_in_its_owning_account() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();

    let shared_account_id = Id::new("agent-shared-owner");
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let shared = open(&account, "Shared/Bob/Projects");

    let mut uid: *mut glib_sys::gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    let message = Message::parsed(MESSAGE);
    // SAFETY: a live folder of ours, a live message, a NULL row, and
    // out-parameters that are writable and currently NULL.
    let ok = unsafe {
        camel_folder_append_message_sync(
            shared,
            message.0,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        )
    };
    let appended = Appended::new(ok, uid, error);
    appended.expect_ok();

    let state = server.state();
    let state = state.lock().unwrap();
    assert!(
        state.account(&account_id).unwrap().emails.is_empty(),
        "the message must not land in this store's own account"
    );
    assert_eq!(
        state.account(&shared_account_id).unwrap().emails.len(),
        1,
        "the message must land in the shared mailbox's own account"
    );

    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(shared.cast()) };
}

/// Item 192 row R4: mailbox ids are unique inside one account only, so a
/// shared account numbers its mailboxes from the same first id as this
/// store's own account does. `tests/messages.rs`'s
/// `a_shared_mailbox_lists_its_own_account_when_the_mailbox_ids_collide`
/// reproduces the read side of the same collision. A rights check that
/// looks up the mailbox by id alone, with no account to scope it, can then
/// answer with the *own* account's `myRights` for a mailbox in the *shared*
/// account.
///
/// This store's own mailbox forbids `mayAddItems`; the shared one of the
/// same id does not restrict it. Appending to the shared one must not be
/// refused by the unrelated mailbox the id collides with.
#[test]
fn appending_to_a_shared_mailbox_is_not_refused_by_an_own_mailboxs_rights_on_a_colliding_id() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();

    let shared_account_id = Id::new("agent-shared-owner");
    {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state.account_mut(&account_id).unwrap();
        let own_inbox_id = own.seed_mailbox("Inbox", None);
        own.mailboxes.transaction(|mailboxes| {
            let mailbox = mailboxes
                .get(&own_inbox_id)
                .expect("the seeded mailbox")
                .clone();
            let denied = mailbox.with_my_rights(MailboxRights::new().with_may_add_items(false));
            assert!(
                mailboxes.update(&own_inbox_id, denied),
                "the seeded mailbox was not there"
            );
        });

        let sharer = state.add_account(shared_account_id.clone(), "Bob");
        sharer.is_personal = false;
        let shared_mailbox_id = sharer.seed_mailbox("Projects", None);
        assert_eq!(
            own_inbox_id, shared_mailbox_id,
            "the two accounts must number their mailboxes from the same id"
        );
    }

    let account = Account::open();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));

    let shared = open(&account, "Shared/Bob/Projects");

    let mut uid: *mut glib_sys::gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    let message = Message::parsed(MESSAGE);
    // SAFETY: a live folder of ours, a live message, a NULL row, and
    // out-parameters that are writable and currently NULL.
    let ok = unsafe {
        camel_folder_append_message_sync(
            shared,
            message.0,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        )
    };
    let appended = Appended::new(ok, uid, error);
    appended.expect_ok();

    let state = server.state();
    let state = state.lock().unwrap();
    assert_eq!(
        state.account(&shared_account_id).unwrap().emails.len(),
        1,
        "the message must land in the shared mailbox the user actually appended to"
    );

    // SAFETY: the reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(shared.cast()) };
}

/// A message larger than the account's `maxSizeUpload` (RFC 8620 §6.1) is
/// refused before a byte of it is sent. The folder states the reason.
///
/// The size limit is the one refusal that is knowable in advance: it is in
/// the session document, and the message is already in hand. Sending the
/// message anyway would cost the user the whole upload. For a large
/// attachment on a slow connection, that can mean minutes of a progress bar.
/// The user would learn at the end what the folder could have said at the
/// start.
///
/// The test reports this in `CAMEL_FOLDER_ERROR`, not `CAMEL_SERVICE_ERROR`.
/// Nothing is wrong with the account. Evolution reads a service error as a
/// sign that the account is unusable. This matches the judgement the vfunc
/// makes about a message that Camel's writer refuses: the message, not the
/// account, could not be used.
#[test]
fn appending_a_message_over_the_accounts_upload_limit_fails_before_it_is_sent() {
    let fixture = Fixture::started_with(MockServer::builder().size_upload(64));
    assert!(MESSAGE.len() > 64, "the test message is not over the limit");

    let appended = fixture.append(&Message::parsed(MESSAGE), ptr::null_mut());

    // SAFETY: no arguments, and the quark registers itself.
    let quark = unsafe { camel_folder_error_quark() };
    assert_eq!(
        appended.failure(),
        (quark, CAMEL_FOLDER_ERROR_INVALID as i32),
        "{}",
        appended.message()
    );
    // The limit is in the sentence, because "too large" without the number is
    // not something a user can act on.
    assert!(appended.message().contains("64"), "{}", appended.message());
    assert_eq!(
        appended.reported(),
        None,
        "an append that failed reported a uid"
    );

    // And the mailbox is as it was: no blob, no message.
    assert!(fixture.listing().is_empty());
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    assert!(
        state
            .account(&fixture.server.account_id())
            .unwrap()
            .blobs
            .is_empty(),
        "a refused append still uploaded the message"
    );
}

/// A fixture with an upload limit, and a queued message over that limit.
fn with_a_queued_append_over_the_limit() -> (Fixture, String) {
    with_a_large_queued_append(MockServer::builder().size_upload(512))
}

/// [`MESSAGE`] with a body of more than 512 bytes, saved offline. The connection
/// is back, but nothing is sent yet.
fn with_a_large_queued_append(builder: jmap_mock::MockServerBuilder) -> (Fixture, String) {
    let fixture = Fixture::started_with(builder);
    let message = [MESSAGE, "A long line.\r\n".repeat(50).as_bytes()].concat();
    watch_alerts(fixture.account.store);
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(&message), ptr::null_mut());
    appended.expect_ok();
    let uid = appended.reported().expect("a queued append reports a uid");
    fixture.reconnect();
    (fixture, uid)
}

/// The upload of a message over `maxSizeUpload` can never succeed. The message
/// is the only copy, so it stays, and the synchronise does not fail for it.
#[test]
fn a_queued_append_too_large_for_the_server_stays_and_the_user_is_told_once() {
    let context = Context::push();
    let (fixture, uid) = with_a_queued_append_over_the_limit();

    fixture.synchronize_ok();
    assert_eq!(
        alerts(&context),
        [
            "The message “Lunch?” in the folder “Archive” is too large for the server, \
             which accepts at most 512 bytes. The message is only on this computer."
        ]
    );
    assert_eq!(
        fixture.pending_append(&uid),
        Some(fixture.archive_id.clone())
    );
    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"));
    fixture.refresh();
    assert_eq!(listed(fixture.archive), [uid.as_str()], "after a refresh");

    // A later synchronise costs no request and gives no second alert.
    let queries = calls_of(&fixture.server, "Email/query");
    fixture.synchronize_ok();
    assert_eq!(calls_of(&fixture.server, "Email/query"), queries);
    assert!(alerts(&context).is_empty(), "the alert came again");
}

#[test]
fn a_queued_append_after_one_that_is_too_large_still_lands() {
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.account.jmap().drop_connection();
    let small = Message::parsed(b"Subject: Small\r\n\r\nText\r\n");
    fixture.append_straight(&small, ptr::null_mut()).expect_ok();
    fixture.reconnect();

    fixture.synchronize_ok();

    assert_eq!(fixture.only().subject.as_deref(), Some("Small"));
    assert!(fixture.pending_append(&uid).is_some());
}

#[test]
fn a_queued_append_that_was_too_large_lands_after_the_server_raises_its_limit() {
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.synchronize_ok();

    fixture.server.state().lock().unwrap().size_upload = Some(1_000_000);
    fixture.reconnect();
    fixture.synchronize_ok();

    assert_eq!(fixture.only().subject.as_deref(), Some("Lunch?"));
    assert!(fixture.pending_append(&uid).is_none());
}

/// A reverse proxy can have a limit that the session does not show. It answers
/// HTTP 413, and each retry sends the full message for the same answer.
#[test]
fn a_queued_append_too_large_for_a_proxy_stays_and_the_user_is_told_once() {
    let context = Context::push();
    let builder = MockServer::builder().proxy_size_upload(512);
    let (fixture, uid) = with_a_large_queued_append(builder);

    fixture.synchronize_ok();
    assert_eq!(
        alerts(&context),
        [
            "The message “Lunch?” in the folder “Archive” is too large for the server. \
             The message is only on this computer."
        ]
    );
    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"));

    // The body has 700 bytes, and a small request can run beside the walk.
    let sends_the_message = || {
        let before = fixture.server.request_bytes_received();
        fixture.synchronize_ok();
        fixture.server.request_bytes_received() - before > 700
    };
    assert!(!sends_the_message(), "sent again");

    // Each new connection is worth one try, but no second alert.
    fixture.reconnect();
    assert!(sends_the_message(), "no new try");
    assert!(alerts(&context).is_empty(), "the alert came again");

    fixture.server.state().lock().unwrap().proxy_size_upload = None;
    fixture.reconnect();
    fixture.synchronize_ok();
    assert_eq!(fixture.only().subject.as_deref(), Some("Lunch?"));
    assert!(fixture.pending_append(&uid).is_none());
}

/// The same for a server that enforces a `maxSizeUpload` that its session does
/// not have (RFC 8620 section 3.6.1).
#[test]
fn a_queued_append_over_a_limit_that_the_session_does_not_have_stays() {
    let context = Context::push();
    let (fixture, uid) = with_a_large_queued_append(MockServer::builder().no_size_upload());
    fixture.server.state().lock().unwrap().size_upload = Some(512);

    fixture.synchronize_ok();

    assert_eq!(alerts(&context).len(), 1);
    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"));
}

/// A queued move hides the row. The message never gets to the server, so
/// nothing else would show it again.
#[test]
fn a_queued_move_of_an_append_that_is_too_large_shows_the_message_again() {
    let context = Context::push();
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.seed_mailbox("Projects");
    fixture.reconnect();
    let projects = open(&fixture.account, "Projects");
    fixture.account.jmap().drop_connection();
    fixture.file(projects, &uid, true).expect_ok();
    assert!(fixture.is_deleted(&uid), "a queued move hides the row");
    fixture.reconnect();

    fixture.synchronize_ok();

    assert!(!fixture.is_deleted(&uid), "the message is not visible");
    assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"));
    assert_eq!(alerts(&context).len(), 1);

    // The user already knows that the message is too large, but not that this
    // second move is gone too.
    fixture.account.jmap().drop_connection();
    fixture.file(projects, &uid, true).expect_ok();
    fixture.reconnect();
    fixture.synchronize_ok();
    assert!(
        !fixture.is_deleted(&uid),
        "the second move hides the message"
    );
    assert_eq!(alerts(&context).len(), 1);
    // SAFETY: the reference `camel_store_get_folder_sync` handed over.
    unsafe { g_object_unref(projects.cast()) };
}

#[test]
fn a_move_of_an_append_that_is_too_large_fails_and_keeps_the_message() {
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.seed_mailbox("Projects");
    fixture.reconnect();
    let projects = open(&fixture.account, "Projects");

    for attempt in ["first", "second"] {
        let moved = fixture.file(projects, &uid, true);
        assert!(!moved.ok, "the {attempt} move reported success");
        assert!(moved.message().contains("512"), "{}", moved.message());
        assert!(!fixture.is_deleted(&uid), "the {attempt} move hides it");
        assert_eq!(fixture.opened(&uid).as_deref(), Ok("Lunch?"));
    }
    // SAFETY: the reference `camel_store_get_folder_sync` handed over.
    unsafe { g_object_unref(projects.cast()) };
}

/// The way out for the user: the server does not know the message, so the
/// removal is local, and it takes the bytes too.
#[test]
fn a_deleted_append_that_is_too_large_leaves_with_its_bytes() {
    let context = Context::push();
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.seed_mailbox_with_role("Trash", Some(role::TRASH));
    fixture.reconnect();
    fixture.mark_deleted(&uid);

    fixture.synchronize_ok();

    assert!(listed(fixture.archive).is_empty(), "the row stays");
    assert!(fixture.opened(&uid).is_err(), "the bytes stay");
    assert!(
        alerts(&context).is_empty(),
        "an alert for a deleted message"
    );
}

#[test]
fn a_deleted_append_known_as_too_large_leaves_with_no_request() {
    let (fixture, uid) = with_a_queued_append_over_the_limit();
    fixture.seed_mailbox_with_role("Trash", Some(role::TRASH));
    fixture.reconnect();
    fixture.synchronize_ok();
    let requests = || ["Email/get", "Email/set"].map(|name| calls_of(&fixture.server, name));
    let before = requests();

    fixture.mark_deleted(&uid);
    fixture.synchronize_ok();

    assert!(listed(fixture.archive).is_empty(), "the row stays");
    assert_eq!(requests(), before, "the server was asked about a local uid");
}

/// The expunge waits for the connection together with the upload.
#[test]
fn a_queued_append_that_was_expunged_offline_does_not_stay_on_the_server() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    fixture.mark_deleted(&local_uid);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of this class, whose `expunge_sync` is set, and a
    // writable out-parameter that is NULL. A direct call, as in
    // `append_straight`: `camel_folder_expunge_sync` connects first.
    let expunged = unsafe {
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let expunge = (*class).expunge_sync.expect("expunge_sync is set");
        let expunged = expunge(fixture.archive, ptr::null_mut(), &mut error);
        g_type_class_unref(class.cast());
        expunged
    };
    assert_ne!(expunged, GFALSE);
    fixture.reconnect();

    fixture.synchronize_ok();

    assert!(listed(fixture.archive).is_empty(), "the row stays");
    assert!(
        fixture.listing().is_empty(),
        "the message stays on the server"
    );
}

/// A listing that runs before the reconnect flush has replayed a queued
/// append must not remove the queued row: it never names the synthetic uid,
/// since the server does not have the message yet. This can happen for
/// real: a push, or `MailSync`'s own delta-cost rule, can trigger a
/// listing-based refresh with no guarantee it runs after
/// `synchronize_sync`'s reconnect flush has uploaded the append.
#[test]
fn a_listing_that_runs_before_a_queued_append_lands_does_not_remove_its_row() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");

    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    fixture
        .account
        .connect(MailSync::new(client, fixture.server.account_id()));

    // Force the next refresh to be a full relist rather than a delta
    // (`tests/refresh.rs`'s own
    // `a_refresh_from_a_state_the_server_will_not_calculate_from_lists_again`
    // uses the same trick): a state the mock does not recognize answers
    // `Email/changes` with `cannotCalculateChanges`, so `messages_since`
    // falls back to `relist`, the one path that calls `apply_listing` and so
    // `remove_absent`. The folder's one real message is empty right now
    // (the queued append never reached the server), so the listing names
    // nothing, and only the synthetic row is at risk of being swept away.
    unsafe {
        set_summary_state(
            camel_folder_get_folder_summary(fixture.archive),
            State::new("a state from some other server"),
        );
    }

    fixture.refresh();

    assert_eq!(
        listed(fixture.archive),
        vec![local_uid.clone()],
        "a relisting ahead of the reconnect flush must not drop the queued row"
    );
    assert_eq!(
        fixture.pending_append(&local_uid),
        Some(fixture.archive_id.clone()),
        "the row must still remember which mailbox the append is bound for"
    );
}

/// `replay_append`'s catch-all match arm propagates a refusal that is
/// neither a disconnect nor a permanent size refusal, instead of giving up
/// quietly like those two: the mailbox a queued append targets is destroyed
/// by another client while this account is offline, so the replay is
/// refused for a reason the first attempt never saw.
#[test]
fn a_queued_append_whose_mailbox_is_gone_fails_the_synchronise_and_stays_queued() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");

    fixture.removed_elsewhere();

    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    fixture
        .account
        .connect(MailSync::new(client, fixture.server.account_id()));

    let (ok, error) = fixture.synchronize();
    assert!(
        !ok,
        "a replay the server refuses for an unexpected reason must fail the synchronise"
    );
    // SAFETY: NULL or a GError this function owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    assert_eq!(
        fixture.pending_append(&local_uid),
        Some(fixture.archive_id.clone()),
        "an unexpected refusal must keep the row queued, unlike a permanent one"
    );
}

/// The bytes a pending append queued can be gone from the cache with the
/// row and its mark both still in the summary: only a damaged cache
/// directory does this. `replay_append` gives up quietly on this row, the
/// same restraint it already takes for a server that refuses the message
/// for good.
#[test]
fn a_queued_append_whose_bytes_are_gone_gives_up_without_failing_the_synchronise() {
    let fixture = Fixture::start();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");

    fixture.lose_pending_append_bytes(&local_uid);

    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    fixture
        .account
        .connect(MailSync::new(client, fixture.server.account_id()));

    let (ok, error) = fixture.synchronize();
    assert!(
        ok,
        "missing bytes for one row must not fail the whole synchronise: {}",
        if error.is_null() {
            "no error".to_owned()
        } else {
            // SAFETY: a live GError from the call above.
            unsafe {
                CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned()
            }
        }
    );
    // SAFETY: NULL or a GError this function owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    assert_eq!(
        fixture.pending_append(&local_uid),
        None,
        "a row whose bytes are gone must give up, not retry forever"
    );
    assert_eq!(
        listed(fixture.archive),
        vec![local_uid],
        "the row itself stays in the folder under its synthetic uid"
    );
}

/// A crash after the upload can leave the local row on disk with no bytes. No
/// delta names the local uid, so only a full listing removes the row.
#[test]
fn a_queued_append_whose_bytes_are_gone_leaves_at_the_next_refresh() {
    let fixture = Fixture::start();
    fixture.refresh();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    fixture.lose_pending_append_bytes(&local_uid);
    fixture.reconnect();

    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the synchronise failed");
    fixture.refresh();

    assert_eq!(
        listed(fixture.archive),
        Vec::<String>::new(),
        "the row with no message stays after a refresh"
    );
}

/// The bytes are gone, and the next refresh takes the row away. Without an
/// alert, the message disappears with only a line in the log.
#[test]
fn the_user_is_told_when_the_bytes_of_a_queued_append_are_gone() {
    let context = Context::push();
    let fixture = Fixture::start();
    watch_alerts(fixture.account.store);
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    fixture.lose_pending_append_bytes(&local_uid);
    fixture.reconnect();

    fixture.synchronize_ok();
    assert_eq!(
        alerts(&context),
        [
            "The content of the message “Lunch?” is not on this computer any more, so it cannot \
             go to the server. If the folder “Archive” does not show the message after the next \
             refresh, the message is lost."
        ]
    );

    fixture.synchronize_ok();
    assert!(alerts(&context).is_empty(), "the alert came again");
}

/// A queued move hides the row in the same way as a deletion, but the user did
/// not delete the message.
#[test]
fn the_user_is_told_when_the_bytes_of_a_queued_append_with_a_queued_move_are_gone() {
    let context = Context::push();
    let fixture = Fixture::start();
    fixture.seed_mailbox("Projects");
    fixture.reconnect();
    let projects = open(&fixture.account, "Projects");
    watch_alerts(fixture.account.store);
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    fixture.file(projects, &local_uid, true).expect_ok();
    fixture.lose_pending_append_bytes(&local_uid);
    fixture.reconnect();

    fixture.synchronize_ok();

    let alerts = alerts(&context);
    assert_eq!(alerts.len(), 1, "{alerts:?}");
    assert!(alerts[0].contains("“Lunch?”"), "{alerts:?}");
    // SAFETY: the reference `camel_store_get_folder_sync` handed over.
    unsafe { g_object_unref(projects.cast()) };
}

/// The stored bytes of a queued append, made to fail each read for a time.
struct UnreadableEntry {
    entry: PathBuf,
    aside: PathBuf,
}

impl UnreadableEntry {
    fn make(fixture: &Fixture, local_uid: &str) -> Self {
        let store = Path::new(&fixture.account.cache_dir()).join("pending-append");
        let entry = std::fs::read_dir(store)
            .expect("the store of the queued appends")
            .map(|bucket| bucket.expect("a bucket").path().join(local_uid))
            .find(|path| path.exists())
            .expect("the stored bytes");
        let aside = entry.with_extension("aside");
        std::fs::rename(&entry, &aside).expect("the entry moves aside");
        // A link to itself fails to open with ELOOP, also for root.
        std::os::unix::fs::symlink(&entry, &entry).expect("a link to itself");
        Self { entry, aside }
    }

    fn restore(self) {
        std::fs::remove_file(&self.entry).expect("the link goes");
        std::fs::rename(&self.aside, &self.entry).expect("the entry moves back");
    }
}

/// The user moves a queued message, with a connection, while its bytes do not
/// read. The server does not know the local uid, so the filing must wait.
#[test]
fn a_move_of_a_queued_append_whose_bytes_do_not_read_waits_for_the_upload() {
    let fixture = Fixture::start();
    let projects_id = {
        let account_id = fixture.server.account_id();
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_mailbox("Projects", None)
    };
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    let entry = UnreadableEntry::make(&fixture, &local_uid);
    fixture.reconnect();
    let projects = open(&fixture.account, "Projects");

    fixture.file(projects, &local_uid, true).expect_ok();
    assert_eq!(
        fixture.pending_append(&local_uid),
        Some(fixture.archive_id.clone()),
        "the move dropped the queued message"
    );
    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the synchronise failed");
    assert_eq!(
        fixture.pending_append(&local_uid),
        Some(fixture.archive_id.clone()),
        "a synchronise dropped the queued message"
    );

    entry.restore();
    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the synchronise failed");
    let client =
        Client::connect(fixture.server.origin(), Credentials::none()).expect("connected again");
    let sync = MailSync::new(client, fixture.server.account_id());
    let (_, landed) = sync.messages(&projects_id).expect("the mailbox lists");
    assert_eq!(landed.len(), 1, "the message is not in the destination");
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(projects.cast()) };
}

/// As above, into a folder of a shared account. That filing goes out with
/// another request, and it must not name the local uid either.
#[test]
fn a_queued_append_whose_bytes_do_not_read_stays_when_filed_into_a_shared_folder() {
    let fixture = Fixture::start();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("agent-shared-owner"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }
    fixture.reconnect();
    fixture
        .account
        .jmap()
        .folders(0)
        .expect("the folders of the two accounts list");
    let shared = open(&fixture.account, "Shared/Bob/Projects");
    fixture.account.jmap().drop_connection();
    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    let entry = UnreadableEntry::make(&fixture, &local_uid);
    fixture.reconnect();

    for moves in [false, true] {
        let filed = fixture.file(shared, &local_uid, moves);
        assert!(!filed.ok, "a message with no id on the server moved");
        assert_eq!(
            fixture.pending_append(&local_uid),
            Some(fixture.archive_id.clone()),
            "the filing dropped the queued message (moves: {moves})"
        );
    }

    entry.restore();
    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the synchronise failed");
    fixture.only();
    // SAFETY: the reference that `open` gave this test.
    unsafe { g_object_unref(shared.cast()) };
}

/// A failed read, for example with no free file descriptor, does not mean that
/// the bytes are gone. They are the only copy of the message.
#[test]
fn a_queued_append_whose_bytes_do_not_read_once_lands_at_the_next_synchronise() {
    let fixture = Fixture::start();
    fixture.refresh();
    fixture.account.jmap().drop_connection();

    let appended = fixture.append_straight(&Message::parsed(MESSAGE), ptr::null_mut());
    appended.expect_ok();
    let local_uid = appended.reported().expect("a queued append reports a uid");
    let entry = UnreadableEntry::make(&fixture, &local_uid);
    fixture.reconnect();

    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the synchronise failed");
    assert_eq!(
        fixture.pending_append(&local_uid),
        Some(fixture.archive_id.clone()),
        "a failed read dropped the queued message"
    );

    entry.restore();
    let (ok, error) = fixture.synchronize();
    assert!(ok && error.is_null(), "the second synchronise failed");
    let landed = fixture.only();
    assert_eq!(listed(fixture.archive), vec![landed.uid.to_string()]);
}

/// `message_info::report`'s out-parameter is documented optional: a caller
/// through the raw vfunc pointer may pass NULL for `appended_uid` with no
/// interest in the new uid. The append must still land the message.
#[test]
fn an_append_with_the_uid_out_parameter_null_still_lands_the_message() {
    let fixture = Fixture::start();

    let (ok, error) = fixture.append_with_uid_ignored(&Message::parsed(MESSAGE), ptr::null_mut());
    assert!(
        ok,
        "the append failed with appended_uid NULL: {}",
        if error.is_null() {
            "no error".to_owned()
        } else {
            // SAFETY: a live GError from the call above.
            unsafe {
                CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned()
            }
        }
    );
    // SAFETY: NULL or a GError this function owns.
    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    fixture.refresh();
    assert_eq!(
        fixture.listing().len(),
        1,
        "the message must land even with no uid out-parameter"
    );
}
