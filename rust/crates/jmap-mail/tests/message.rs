// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `get_message_sync`: the vfunc that turns a row into mail the user can read.
//!
//! `refresh_info_sync` filled the folder with rows: a subject, a sender, a
//! date, a size. None of that is the message. It is what a message list
//! draws, and clicking a line of it asks this vfunc for the rest. The
//! previous increment built the fetch half in `jmap-mail-sync`
//! (`MailSync::message_source`, an `Email/get` for the blob id, and a
//! download of the blob), and stopped at the bytes. This is the other half:
//! a `CamelMimeMessage` parsed out of them.
//!
//! The assertions are deliberately not "the bytes came back". A test that
//! compared the download against the mock's own rendering would test the
//! mock. What has to be true is that *Camel* can read the result. So the
//! message is asked what it is through Camel's own accessors: the subject,
//! the sender, and the body, which is the one that needs the whole message
//! rather than its first few hundred bytes.
//!
//! Two failures matter as much as the success, and they are two different
//! domains. A uid the account no longer holds is
//! `CAMEL_FOLDER_ERROR_INVALID_UID` (the message went away, but the account
//! is fine). A store with no connection is
//! `CAMEL_SERVICE_ERROR_NOT_CONNECTED`, which is what makes Camel reconnect
//! and ask again. Reported the other way round, a single deleted message
//! would take the account offline.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;

use common::Account;
use common::sync_against;
use eds_sys::compat::{folder_dup_uids, folder_free_uids, search_hash_message_id};
use eds_sys::{
    CAMEL_FOLDER_ERROR_INVALID_UID, CAMEL_SERVICE_ERROR_NOT_CONNECTED, CAMEL_STORE_FOLDER_NONE,
    CamelAddress, CamelDataWrapper, CamelFolder, CamelFolderClass, CamelMedium, CamelMimeMessage,
    camel_address_format, camel_data_wrapper_decode_to_output_stream_sync,
    camel_folder_error_quark, camel_folder_get_message_sync, camel_folder_refresh_info_sync,
    camel_medium_get_content, camel_mime_message_get_date, camel_mime_message_get_from,
    camel_mime_message_get_message_id, camel_mime_message_get_subject, camel_service_error_quark,
    camel_store_get_folder_sync,
};
use gio_sys::{
    GMemoryOutputStream, GOutputStream, g_memory_output_stream_get_data,
    g_memory_output_stream_get_data_size, g_memory_output_stream_new_resizable,
};
use glib_sys::{GError, GPtrArray, g_free};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_mail::cache::MessageCache;
use jmap_mail::folder::folder_type;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

/// The one message every test here opens. Named once so the assertions and the
/// seed cannot drift apart.
const SUBJECT: &str = "The only message";
const BODY: &str = "Two lines, so the body is more than a header value.\nAnd the second one.";
const SENDER: &str = "bob@example.com";

/// A connected account whose inbox holds exactly one message, and that inbox
/// opened the way Camel opens it.
fn with_one_message() -> (MockServer, Account, *mut CamelFolder) {
    // A push refresh would add requests at a time that the test does not control.
    let server = MockServer::builder().without_event_source().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", SENDER),
            SUBJECT,
            BODY,
            "2026-01-01T09:00:00Z",
        ));
    }

    let account = Account::open();
    account.connect(sync_against(&server));

    let path = CString::new("Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path alive across the
    // call, and an out-parameter that is writable and currently NULL.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(
        !folder.is_null() && error.is_null(),
        "the folder would not open"
    );
    (server, account, folder)
}

/// The uid Evolution would pass to `get_message_sync`: one it read out of the
/// folder after a refresh, rather than one the test invented.
fn the_one_uid(folder: *mut CamelFolder) -> CString {
    // SAFETY: a live folder. The refresh is Camel's own wrapper, and the uid
    // array comes back owned, and is freed with the function Camel documents.
    unsafe {
        let mut error: *mut GError = ptr::null_mut();
        assert_ne!(
            camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
            glib_sys::GFALSE,
            "the folder would not refresh"
        );
        let array: *mut GPtrArray = folder_dup_uids(folder);
        assert_eq!(
            (*array).len,
            1,
            "the inbox did not hold exactly one message"
        );
        let uid = CStr::from_ptr((*array).pdata.read().cast()).to_owned();
        folder_free_uids(folder, array);
        uid
    }
}

/// One call, and the two things it can produce.
struct Opened {
    message: *mut CamelMimeMessage,
    error: *mut GError,
}

impl Opened {
    /// Through Camel's own wrapper, which is what Evolution's preview pane
    /// calls.
    fn of(folder: *mut CamelFolder, uid: &CStr) -> Self {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live folder, a NUL-terminated uid alive across the call,
        // and an out-parameter that is writable and currently NULL.
        let message = unsafe {
            camel_folder_get_message_sync(folder, uid.as_ptr(), ptr::null_mut(), &mut error)
        };
        Self { message, error }
    }

    /// Through the pointer in the class, skipping whatever the wrapper does
    /// first. `tests/refresh.rs` has this same pair for the same reason: a
    /// store that Camel would have reconnected on the way in is not the
    /// state under test.
    fn straight(folder: *mut CamelFolder, uid: &CStr) -> Self {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: referencing the class runs the class_init that installs the
        // vfunc. `folder` is an instance of that class, and `error` is
        // writable and currently NULL.
        let message = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .get_message_sync
                .expect("the folder cannot open a message");
            let message = vfunc(folder, uid.as_ptr(), ptr::null_mut(), &mut error);
            g_type_class_unref(class.cast());
            message
        };
        Self { message, error }
    }

    fn expect_message(&self) -> *mut CamelMimeMessage {
        assert!(
            !self.message.is_null(),
            "the message would not open: {}",
            self.message_text()
        );
        assert!(self.error.is_null(), "an open that worked set an error");
        self.message
    }

    fn message_text(&self) -> String {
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

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: one reference each, taken by the call above.
        unsafe {
            if !self.message.is_null() {
                g_object_unref(self.message.cast());
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// Through `get_message_cached` directly. This is the lock-free slot that
/// `camel_folder_get_message_sync` tries before it ever locks the folder,
/// and before it falls back to `get_message_sync`. It is reached the same
/// way `Opened::straight` reaches `get_message_sync`: no store, no
/// connection, nothing but the pointer in the class. This vfunc's whole
/// point is answering without either.
struct Cached {
    message: *mut CamelMimeMessage,
}

impl Cached {
    fn of(folder: *mut CamelFolder, uid: &CStr) -> Self {
        // SAFETY: referencing the class runs the class_init that installs the
        // vfunc. `folder` is an instance of that class.
        let message = unsafe {
            let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
            let vfunc = (*class)
                .get_message_cached
                .expect("the folder has no lock-free cache path");
            let message = vfunc(folder, uid.as_ptr(), ptr::null_mut());
            g_type_class_unref(class.cast());
            message
        };
        Self { message }
    }
}

impl Drop for Cached {
    fn drop(&mut self) {
        // SAFETY: one reference, taken by the call above.
        unsafe {
            if !self.message.is_null() {
                g_object_unref(self.message.cast());
            }
        }
    }
}

/// Through `get_filename`, the vfunc behind "View Source" and "Save Message
/// As". It is reached by the pointer in the class, as `Cached` reaches its
/// own vfunc. The result is the path, or the message of the error.
fn filename_of(folder: *mut CamelFolder, uid: &CStr) -> Result<String, String> {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: referencing the class runs the class_init that installs the
    // vfunc. `folder` is an instance of that class, `uid` is alive across the
    // call, and `error` is writable and NULL. The path and the error are owned
    // here and freed below.
    unsafe {
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class)
            .get_filename
            .expect("the folder gives no file of a message");
        let path = vfunc(folder, uid.as_ptr(), &mut error);
        g_type_class_unref(class.cast());
        let result = match (borrowed(path), error.is_null()) {
            (Some(path), true) => Ok(path),
            (None, false) => Err(CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned()),
            (path, _) => panic!("get_filename gave the path {path:?} and an error together"),
        };
        g_free(path.cast());
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
        result
    }
}

/// Before any open, there is nothing to answer with, and nowhere to report
/// that, since the slot has no `GError` out-parameter at all. NULL is the
/// whole of the miss.
#[test]
fn get_message_cached_is_null_before_any_open() {
    let (_server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    let cached = Cached::of(folder, &uid);

    assert!(
        cached.message.is_null(),
        "an unopened message answered the lock-free path"
    );

    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// Once a message has been opened (and so cached), the lock-free vfunc
/// serves it on its own, with no store and no connection. This is what
/// lets `camel_folder_get_message_sync` skip the folder lock entirely on a
/// repeat open.
#[test]
fn get_message_cached_serves_an_already_opened_message_disconnected() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    Opened::of(folder, &uid).expect_message();
    drop(server);

    let cached = Cached::of(folder, &uid);

    assert!(
        !cached.message.is_null(),
        "the lock-free path missed a message already cached"
    );
    // SAFETY: a live message; the accessor borrows from it.
    unsafe {
        assert_eq!(
            borrowed(camel_mime_message_get_subject(cached.message)).as_deref(),
            Some(SUBJECT)
        );
    }

    drop(cached);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A NUL-terminated string Camel owns, as a `String`.
///
/// # Safety
///
/// `s` must be NULL or a live NUL-terminated string.
unsafe fn borrowed(s: *const glib_sys::gchar) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: the contract above.
    Some(unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

/// The message's body, decoded the way a renderer decodes it.
///
/// This uses `camel_medium_get_content` and the data wrapper's own decoder,
/// not a re-read of the download. The question this answers is whether the
/// bytes reached the part of the object Camel renders from. Only Camel's
/// own path through the message can answer that.
fn body_of(message: *mut CamelMimeMessage) -> String {
    // SAFETY: a live message. The content is borrowed from it. The stream is
    // owned here and unreffed below. The error out-parameter is writable and
    // currently NULL.
    unsafe {
        let content: *mut CamelDataWrapper =
            camel_medium_get_content(message.cast::<CamelMedium>());
        assert!(!content.is_null(), "the message has no content");

        let stream: *mut GOutputStream = g_memory_output_stream_new_resizable();
        let mut error: *mut GError = ptr::null_mut();
        let written = camel_data_wrapper_decode_to_output_stream_sync(
            content,
            stream,
            ptr::null_mut(),
            &mut error,
        );
        assert!(written >= 0 && error.is_null(), "the body would not decode");

        let memory = stream.cast::<GMemoryOutputStream>();
        let size = g_memory_output_stream_get_data_size(memory);
        let data = g_memory_output_stream_get_data(memory).cast::<u8>();
        // A resizable memory stream that nothing was written to has no buffer
        // at all. `from_raw_parts` on its NULL is undefined behavior, not an
        // empty slice. Without this check, a test that should fail with "the
        // body decoded to \"\"" would abort instead, with no assertion in it.
        let body = if data.is_null() || size == 0 {
            String::new()
        } else {
            String::from_utf8_lossy(std::slice::from_raw_parts(data, size)).into_owned()
        };
        g_object_unref(stream.cast());
        body
    }
}

/// The whole point of the increment: a uid out of the message list becomes a
/// message Camel can read, headers and body alike.
#[test]
fn an_opened_uid_becomes_the_message_the_server_holds() {
    let (_server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    let opened = Opened::of(folder, &uid);
    let message = opened.expect_message();

    // SAFETY: a live message; both accessors borrow from it.
    unsafe {
        assert_eq!(
            borrowed(camel_mime_message_get_subject(message)).as_deref(),
            Some(SUBJECT)
        );
        let from = camel_mime_message_get_from(message);
        assert!(!from.is_null(), "the message has no From");
        let formatted = camel_address_format(from.cast::<CamelAddress>());
        let sender = borrowed(formatted).unwrap_or_default();
        g_free(formatted.cast());
        assert!(sender.contains(SENDER), "the message came from {sender:?}");
    }

    let body = body_of(message);
    assert!(
        body.contains("And the second one."),
        "the body decoded to {body:?}"
    );

    drop(opened);
    // SAFETY: the one reference this test took from `get_folder_sync`.
    unsafe { g_object_unref(folder.cast()) };
}

/// The methods that one open sends to the API. A download is not a method.
fn methods_of_an_open(server: &MockServer, folder: *mut CamelFolder, uid: &CStr) -> Vec<String> {
    let before = server.method_calls().len();
    let opened = Opened::of(folder, uid);
    let body = body_of(opened.expect_message());
    assert!(body.contains("And the second one."), "opened {body:?}");
    server.method_calls().split_off(before)
}

/// Gives the message a new blob with the same bytes, as a server that moves
/// its storage does. The old blob id then names nothing.
fn rename_the_blob(server: &MockServer, uid: &CStr) {
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&server.account_id()).unwrap();
    let uid = Id::new(uid.to_str().unwrap());
    let mut email = account.emails.get(&uid).unwrap().clone();
    let old = email.blob_id.take().unwrap();
    let blob = account.blobs.remove(&old).unwrap();
    email.blob_id = Some(account.add_blob(blob.content_type, blob.data));
    account
        .emails
        .transaction(|transaction| transaction.update(&uid, email));
}

/// The listing gave the blob id, so an open needs the download only.
#[test]
fn a_listed_message_opens_with_the_download_alone() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    let methods = methods_of_an_open(&server, folder, &uid);

    assert!(methods.is_empty(), "the open also asked for {methods:?}");
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// RFC 8620 Section 6.2 answers 404 for a blob id that the server forgot. The
/// open then asks for the present one.
#[test]
fn a_message_with_a_new_blob_id_still_opens() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    rename_the_blob(&server, &uid);

    let methods = methods_of_an_open(&server, folder, &uid);

    assert_eq!(methods, ["Email/get"]);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A delta that names the message renews the blob id of its row.
#[test]
fn a_refresh_renews_the_blob_id_of_a_row() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    rename_the_blob(&server, &uid);
    the_one_uid(folder);

    let methods = methods_of_an_open(&server, folder, &uid);

    assert!(methods.is_empty(), "the open also asked for {methods:?}");
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// The row of a message that is gone on the server, together with its blob.
#[test]
fn a_listed_message_that_is_gone_is_an_invalid_uid() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.destroy_email(&Id::new(uid.to_str().unwrap()));
        account.blobs.clear();
    }

    let opened = Opened::of(folder, &uid);

    assert!(opened.message.is_null() && !opened.error.is_null());
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*opened.error).domain, camel_folder_error_quark());
        assert_eq!((*opened.error).code, CAMEL_FOLDER_ERROR_INVALID_UID as i32);
    }
    drop(opened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A uid is a claim about the last listing. Another client deleting the
/// message since then is ordinary. `CAMEL_FOLDER_ERROR_INVALID_UID` is how
/// Evolution hears "that one is gone" instead of "this account is broken".
#[test]
fn a_uid_the_account_does_not_hold_is_an_invalid_uid() {
    let (_server, _account, folder) = with_one_message();
    let uid = CString::new("no-such-message").expect("a uid with no NUL");

    let opened = Opened::of(folder, &uid);

    assert!(opened.message.is_null(), "a made-up uid opened a message");
    assert!(!opened.error.is_null(), "it failed without saying why");
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*opened.error).domain, camel_folder_error_quark());
        assert_eq!(
            (*opened.error).code,
            CAMEL_FOLDER_ERROR_INVALID_UID as i32,
            "reported as {}",
            opened.message_text()
        );
    }

    drop(opened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// The second open of a message is not a second download. This test asserts
/// it by taking the server away between the two opens. What answers the
/// second call cannot have come from the network, and it still has to be
/// the whole message, not just its headers.
#[test]
fn a_message_opened_once_opens_again_with_the_server_gone() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    Opened::of(folder, &uid).expect_message();
    drop(server);

    let reopened = Opened::of(folder, &uid);
    let message = reopened.expect_message();
    // SAFETY: a live message; the accessor borrows from it.
    unsafe {
        assert_eq!(
            borrowed(camel_mime_message_get_subject(message)).as_deref(),
            Some(SUBJECT),
            "the cached message is not the one that was opened"
        );
    }
    let body = body_of(message);
    assert!(
        body.contains("And the second one."),
        "the cached body decoded to {body:?}"
    );

    drop(reopened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// The cache entry lands in the *account's* cache directory, not the
/// folder's. A JMAP message is filed in mailboxes the way a mail is
/// labelled, so the same id is a row in several folders, and has to be one
/// file. This is only true while every folder of the account keys its cache
/// off the same directory. This test reads the entry back through a
/// separate cache handle, which is the second holder that property is
/// about.
#[test]
fn the_cached_message_is_the_account_s_rather_than_the_folder_s() {
    let (_server, account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    Opened::of(folder, &uid).expect_message();

    let cache = MessageCache::open(&account.cache_dir()).expect("the account's cache directory");
    let cached = cache
        .load(uid.to_str().expect("a UTF-8 uid"), None)
        .expect("the opened message was not cached under the account");
    let source = String::from_utf8_lossy(&cached);
    assert!(
        source.contains(SUBJECT) && source.contains("And the second one."),
        "the cached entry is not the whole message: {source:?}"
    );

    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A cache entry is a file, and a file written by a process that died
/// mid-write is a short one. MIME has no length field, so Camel's parser
/// reads a truncated message as a complete one with a truncated body. It
/// does this silently, for as long as the entry survives. The row already
/// carries the one number that closes this gap: RFC 8621 §4.1's `size`, the
/// octet count of exactly these bytes.
#[test]
fn a_cached_message_shorter_than_its_row_is_fetched_again() {
    let (_server, account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    let key = uid.to_str().expect("a UTF-8 uid");

    // The entry the first open leaves, cut short the way a crash would cut it.
    // It is a prefix of the real message, so what is lost is the end of the
    // body, not a header that would make the parser refuse the message.
    Opened::of(folder, &uid).expect_message();
    let cache = MessageCache::open(&account.cache_dir()).expect("the account's cache directory");
    let whole = cache
        .load(key, None)
        .expect("the opened message was cached");
    let truncated = &whole[..whole.len() - 24];
    assert!(
        cache.store(key, truncated, None),
        "the truncated entry was not written"
    );

    let reopened = Opened::of(folder, &uid);
    let message = reopened.expect_message();

    let body = body_of(message);
    assert!(
        body.contains("And the second one."),
        "a truncated cache entry was served as the message: {body:?}"
    );

    drop(reopened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// "View Source" opens the path that `get_filename` gives and shows the bytes
/// in it. After an open, these are the bytes of the message the server holds.
#[test]
fn view_source_reads_the_cached_copy_of_an_opened_message() {
    let (_server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    Opened::of(folder, &uid).expect_message();

    let path = filename_of(folder, &uid).expect("an opened message has a file");

    let source = String::from_utf8(std::fs::read(&path).expect("the file of an opened message"))
        .expect("a UTF-8 message");
    assert!(
        source.contains(SUBJECT) && source.contains("And the second one."),
        "the file of the message is not the message: {source:?}"
    );

    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// "View Source" shows the file with no check of its own. A copy cut short by
/// a crash is thus refused against the size of the row, so the user does not
/// see a message with no end.
#[test]
fn view_source_refuses_a_cached_copy_shorter_than_its_row() {
    let (_server, account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    let key = uid.to_str().expect("a UTF-8 uid");
    Opened::of(folder, &uid).expect_message();
    let cache = MessageCache::open(&account.cache_dir()).expect("the account's cache directory");
    let whole = cache
        .load(key, None)
        .expect("the opened message was cached");
    assert!(
        cache.store(key, &whole[..whole.len() - 24], None),
        "the truncated entry was not written"
    );

    let refused = filename_of(folder, &uid);

    assert_eq!(
        refused,
        Err("this message has no local file".to_owned()),
        "a cached copy shorter than its row was given to View Source"
    );
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// The other domain. The message is fetched over the store's connection, so
/// a store with no connection cannot answer. `NOT_CONNECTED` is what makes
/// Camel connect and ask again, rather than show the account as broken.
#[test]
fn a_folder_whose_store_has_no_connection_reports_it() {
    let (_server, account, folder) = with_one_message();
    let uid = the_one_uid(folder);
    assert!(account.jmap().drop_connection());

    let opened = Opened::straight(folder, &uid);

    assert!(opened.message.is_null(), "a disconnected folder answered");
    assert!(!opened.error.is_null(), "it failed without saying why");
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*opened.error).domain, camel_service_error_quark());
        assert_eq!(
            (*opened.error).code,
            CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
        );
    }

    drop(opened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// An opened message provides access to its Message-ID and Date headers parsed by Camel.
#[test]
fn an_opened_message_provides_message_id_and_date() {
    let (_server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    let opened = Opened::of(folder, &uid);
    let message = opened.expect_message();

    unsafe {
        let msg_id = camel_mime_message_get_message_id(message);
        assert!(!msg_id.is_null());
        let msg_id_str = CStr::from_ptr(msg_id).to_str().unwrap();
        assert_eq!(msg_id_str, "E1@mock.invalid");

        let mut offset: glib_sys::gint = 0;
        let date = camel_mime_message_get_date(message, &mut offset);
        // "2026-01-01T09:00:00Z" is 1767258000
        assert_eq!(date, 1_767_258_000);
        assert_eq!(offset, 0);
    }

    drop(opened);
    unsafe { g_object_unref(folder.cast()) };
}

/// An opened message's Message-ID can be hashed using Camel's search helper.
#[test]
fn an_opened_message_message_id_hashes_consistently() {
    let (_server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    let opened = Opened::of(folder, &uid);
    let message = opened.expect_message();

    unsafe {
        let msg_id = camel_mime_message_get_message_id(message);
        assert!(!msg_id.is_null());

        let hash1 = search_hash_message_id(msg_id, glib_sys::GFALSE);
        let hash2 = search_hash_message_id(msg_id, glib_sys::GFALSE);
        assert_eq!(hash1, hash2);
        assert_ne!(hash1, 0);
    }

    drop(opened);
    unsafe { g_object_unref(folder.cast()) };
}

/// An empty uid is not a message Camel ever handed out, and it is a
/// different branch from a uid the account no longer holds: the vfunc never
/// asks the store at all, the same way an empty OAuth 2.0 token is caught
/// before any request goes out elsewhere in this crate.
#[test]
fn an_empty_uid_is_an_invalid_uid() {
    let (_server, _account, folder) = with_one_message();
    let uid = CString::new("").expect("an empty uid has no NUL to begin with");

    let opened = Opened::straight(folder, &uid);

    assert!(opened.message.is_null(), "an empty uid opened a message");
    assert!(!opened.error.is_null(), "it failed without saying why");
    // SAFETY: a live GError, and the quark accessor takes no arguments.
    unsafe {
        assert_eq!((*opened.error).domain, camel_folder_error_quark());
        assert_eq!(
            (*opened.error).code,
            CAMEL_FOLDER_ERROR_INVALID_UID as i32,
            "reported as {}",
            opened.message_text()
        );
    }

    drop(opened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// `get_message_cached` has no uid pre-check of its own; an empty uid reaches
/// `cached_message`'s read directly, which answers the same way as a uid
/// never cached: a miss, not a panic.
#[test]
fn get_message_cached_with_an_empty_uid_is_a_miss() {
    let (_server, _account, folder) = with_one_message();
    let uid = CString::new("").expect("an empty uid has no NUL to begin with");

    let cached = Cached::of(folder, &uid);

    assert!(
        cached.message.is_null(),
        "an empty uid answered the lock-free path"
    );

    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// `get_message_sync` checks the cache itself, not only through
/// `get_message_cached`. `camel_folder_get_message_sync` (what `Opened::of`
/// drives) never reaches that check: its own lock-free pre-check already
/// serves a cached message before the locked vfunc runs at all. Only a
/// caller that reaches the vfunc directly, bypassing the wrapper, drives
/// `get_message_sync` past its first lines and into this check.
/// `Opened::straight` is such a caller.
#[test]
fn get_message_sync_itself_also_serves_an_already_cached_message() {
    let (server, _account, folder) = with_one_message();
    let uid = the_one_uid(folder);

    Opened::of(folder, &uid).expect_message();
    drop(server);

    let reopened = Opened::straight(folder, &uid);
    let message = reopened.expect_message();
    // SAFETY: a live message; the accessor borrows from it.
    unsafe {
        assert_eq!(
            borrowed(camel_mime_message_get_subject(message)).as_deref(),
            Some(SUBJECT),
            "the cached message is not the one that was opened"
        );
    }

    drop(reopened);
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A shared mailbox whose owning account id holds a byte
/// `crate::cache::valid_key` refuses (a server can name an account anything,
/// including an address with a dot and an `@`) gets no cache directory at
/// all: `account_cache_dir` answers `None` for such an id, so the folder's
/// `cache()` is `None` too. `get_message_sync` must still open the message,
/// it just has nothing to write the download into.
///
/// Found: this is a real gap, not only an uncovered branch. The message
/// opens live every time; nothing ever serves it offline. That is a loss of
/// a convenience, not of correctness: no crash, no wrong message, no data
/// loss. Acceptable as is.
#[test]
fn a_shared_mailbox_with_no_cache_key_opens_live_but_never_caches() {
    const SHARED_SUBJECT: &str = "A message from an odd account id";
    const SHARED_BODY: &str = "The owning account id has a dot and an at sign in it.";

    let server = MockServer::builder().start();
    let odd_owner = Id::new("owner@example.com");
    let shared_uid = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(odd_owner.clone(), "owner@example.com");
        sharer.is_personal = false;
        let mailbox = sharer.seed_mailbox("Inbox", None);
        sharer.seed_email(EmailSeed::new(
            mailbox,
            ("Carol", "carol@example.com"),
            SHARED_SUBJECT,
            SHARED_BODY,
            "2026-01-20T09:00:00Z",
        ))
    };

    let account = Account::open();
    account.connect(sync_against(&server));
    account
        .jmap()
        .folders(0)
        .expect("the shared folder was listed");

    let path = CString::new("Shared/owner@example.com/Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store and a NUL-terminated path alive across the call.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(!folder.is_null(), "the shared inbox did not open");

    let uid = CString::new(shared_uid.as_str()).expect("a uid with no NUL");
    let opened = Opened::of(folder, &uid);
    let message = opened.expect_message();
    let body = body_of(message);
    assert!(
        body.contains(SHARED_BODY),
        "the shared inbox served the wrong message body: {body:?}"
    );
    drop(opened);

    drop(server);
    let reopened = Opened::straight(folder, &uid);
    assert!(
        reopened.message.is_null(),
        "a message opened with no cache key still answered with the server gone"
    );

    drop(reopened);
    assert_eq!(
        filename_of(folder, &uid),
        Err("this message has no local file".to_owned()),
        "a folder with no cache gave View Source a file"
    );
    // SAFETY: the one reference this test took.
    unsafe { g_object_unref(folder.cast()) };
}

/// A shared mailbox's messages cache under the *owning* account, not the
/// store's own, when the two accounts' message ids collide.
///
/// A JMAP email id is unique only within its own account (RFC 8621 section
/// 2), so two accounts number their messages from the same first id, the
/// same reason `tests/messages.rs`'s
/// `a_shared_mailbox_lists_its_own_account_when_the_mailbox_ids_collide`
/// gives for mailbox ids. Before this fix, every folder of the store, shared
/// or not, cached under the one account directory `account_cache_dir`
/// named from the store alone, so opening the colliding id in the shared
/// folder served (or overwrote) the store's own cached entry for that id.
#[test]
fn a_shared_mailboxs_message_caches_under_its_owning_account() {
    const CACHED: eds_sys::CamelStoreGetFolderInfoFlags = 0;
    const OWN_SUBJECT: &str = "Own message";
    const OWN_BODY: &str = "In the user's own inbox.";
    const SHARED_SUBJECT: &str = "Shared message";
    const SHARED_BODY: &str = "In the shared inbox, a longer body than the own one.";

    let server = MockServer::builder().start();
    let shared_account_id = Id::new("agent-shared-owner");
    let (own_uid, shared_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state
            .account_mut(&server.account_id())
            .expect("the mock's own account");
        let own_mailbox_id = own.seed_mailbox("Inbox", None);
        let own_uid = own.seed_email(EmailSeed::new(
            own_mailbox_id,
            ("Alice", "alice@example.com"),
            OWN_SUBJECT,
            OWN_BODY,
            "2026-01-15T09:30:00Z",
        ));

        let sharer = state.add_account(shared_account_id.clone(), "agent-owner@example.test");
        sharer.is_personal = false;
        let shared_mailbox_id = sharer.seed_mailbox("Inbox", None);
        let shared_uid = sharer.seed_email(EmailSeed::new(
            shared_mailbox_id,
            ("Bob", "bob@example.com"),
            SHARED_SUBJECT,
            SHARED_BODY,
            "2026-01-15T10:30:00Z",
        ));

        (own_uid, shared_uid)
    };
    assert_eq!(
        own_uid, shared_uid,
        "the two accounts must number their messages from the same id"
    );

    let account = Account::open();
    account.connect(sync_against(&server));
    account.jmap().folders(CACHED).expect("listed");

    let own_path = CString::new("Inbox").expect("a path with no NUL");
    let shared_path =
        CString::new("Shared/agent-owner@example.test/Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store and NUL-terminated paths alive across the calls.
    let own_folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            own_path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(!own_folder.is_null(), "the own inbox did not open");
    // SAFETY: as above.
    let shared_folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            shared_path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(!shared_folder.is_null(), "the shared inbox did not open");

    let uid = CString::new(own_uid.as_str()).expect("a uid with no NUL");

    let own_opened = Opened::of(own_folder, &uid);
    let own_message = own_opened.expect_message();
    let own_body = body_of(own_message);
    assert!(
        own_body.contains(OWN_BODY),
        "the own inbox served the wrong message body: {own_body:?}"
    );

    let shared_opened = Opened::of(shared_folder, &uid);
    let shared_message = shared_opened.expect_message();
    let shared_body = body_of(shared_message);
    assert!(
        shared_body.contains(SHARED_BODY),
        "the shared inbox served the wrong message body: {shared_body:?}"
    );

    // Each account's cache, read directly, holds only its own message.
    let own_cache =
        MessageCache::open(&account.cache_dir()).expect("the account's cache directory");
    let own_cached = own_cache
        .load(own_uid.as_str(), None)
        .expect("the own message was not cached under the account");
    assert!(
        String::from_utf8_lossy(&own_cached).contains(OWN_BODY),
        "the account's own cache entry is the shared message instead"
    );

    let shared_cache_dir = format!("{}/shared-{shared_account_id}", account.cache_dir());
    let shared_cache =
        MessageCache::open(&shared_cache_dir).expect("the shared owner's cache directory");
    let shared_cached = shared_cache
        .load(shared_uid.as_str(), None)
        .expect("the shared message was not cached under its own account");
    assert!(
        String::from_utf8_lossy(&shared_cached).contains(SHARED_BODY),
        "the shared owner's cache entry is the user's own message instead"
    );

    drop(own_opened);
    drop(shared_opened);
    // SAFETY: the one reference each open above took.
    unsafe {
        g_object_unref(own_folder.cast());
        g_object_unref(shared_folder.cast());
    }
}
