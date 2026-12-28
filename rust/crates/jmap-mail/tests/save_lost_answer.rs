// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A message that is saved into a folder while online, when the answer of the
//! import is lost.
//!
//! Evolution makes a new `Message-ID` for each save of a draft, so the next save
//! cannot find the first copy. The save itself must find it.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_NONE, CamelDataWrapper, CamelFolder,
    CamelStoreClass, camel_data_wrapper_construct_from_data_sync, camel_folder_append_message_sync,
    camel_folder_info_free, camel_mime_message_new, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, g_error_free, g_free, gchar, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::store::store_type;
use jmap_mail_sync::{Keywords, MailSync};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::Id;
use jmap_proto::mail::role;
use jmap_test_support::{Fault, FaultHandle, FaultTransport};

mod common;
use common::Account;

const DRAFT: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <save-1@example.com>\r\n\
Subject: Lunch?\r\n\
Date: Mon, 28 Dec 2026 12:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// The size and the `Message-ID` of [`DRAFT`], with a different text.
const OTHER_TEXT: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <save-1@example.com>\r\n\
Subject: Lunch?\r\n\
Date: Mon, 28 Dec 2026 12:00:00 +0000\r\n\
MIME-Version: 1.0\r\n\
\r\n\
Two o'clock at the usual place.\r\n";

/// A connected account with its Drafts folder open.
struct Setup {
    server: MockServer,
    drafts: Id,
    _account: Account,
    folder: *mut CamelFolder,
    faults: FaultHandle,
}

impl Setup {
    fn new(server: MockServerBuilder) -> Self {
        let server = server.start();
        let drafts = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.seed_mailbox("Drafts", Some(role::DRAFTS))
        };
        let transport = FaultTransport::new();
        let faults = transport.handle();
        let client = Client::builder()
            .transport(transport)
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let account = Account::open();
        account.connect(MailSync::new(client, server.account_id()));
        let folder = open_drafts(&account);
        Self {
            server,
            drafts,
            _account: account,
            folder,
            faults,
        }
    }

    /// Saves `source` as Camel does, and returns the uid or the error text.
    fn save(&self, source: &[u8]) -> Result<String, String> {
        let mut error: *mut GError = ptr::null_mut();
        let mut appended: *mut gchar = ptr::null_mut();
        // SAFETY: a live folder and message, and writable out-parameters that
        // this function owns after the call.
        unsafe {
            let message = camel_mime_message_new();
            let parsed = camel_data_wrapper_construct_from_data_sync(
                message.cast::<CamelDataWrapper>(),
                source.as_ptr().cast(),
                source.len() as gssize,
                ptr::null_mut(),
                &mut error,
            );
            assert!(parsed != GFALSE && error.is_null());
            let saved = camel_folder_append_message_sync(
                self.folder,
                message,
                ptr::null_mut(),
                &mut appended,
                ptr::null_mut(),
                &mut error,
            );
            g_object_unref(message.cast());
            if saved == GFALSE {
                assert!(appended.is_null() && !error.is_null());
                let text = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                return Err(text);
            }
            assert!(!appended.is_null() && error.is_null());
            let uid = CStr::from_ptr(appended).to_string_lossy().into_owned();
            g_free(appended.cast());
            Ok(uid)
        }
    }

    /// Puts `source` into Drafts with a client that has no faults.
    fn put(&self, source: &[u8]) {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        MailSync::new(client, self.server.account_id())
            .import_message(&self.drafts, source.to_vec(), &Keywords::default(), None)
            .expect("imported");
    }

    /// The id and the bytes of each message on the server.
    fn on_the_server(&self) -> Vec<(String, Vec<u8>)> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        account
            .emails
            .iter()
            .map(|(id, email)| {
                let blob = &account.blobs[email.blob_id.as_ref().unwrap()];
                (id.to_string(), blob.data.clone())
            })
            .collect()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        // SAFETY: the reference that `open_drafts` returned.
        unsafe { g_object_unref(self.folder.cast()) };
    }
}

fn open_drafts(account: &Account) -> *mut CamelFolder {
    let path = CString::new("Drafts").expect("path");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a NUL-terminated path and a writable out-parameter.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let list = (*class).get_folder_info_sync.expect("listing vfunc");
        let tree = list(
            account.store,
            ptr::null(),
            CAMEL_STORE_FOLDER_INFO_REFRESH,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        assert!(!tree.is_null() && error.is_null(), "listing failed");
        camel_folder_info_free(tree);
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null() && error.is_null(), "open failed");
        folder
    }
}

fn proxy_page(forward_first: bool) -> Fault {
    Fault::ProxyHtmlError {
        status: 502,
        forward_first,
    }
}

#[test]
fn a_save_whose_answer_is_lost_reports_the_message_on_the_server() {
    for (label, fault) in [
        ("no answer", Fault::DropResponse),
        (
            "half an answer",
            Fault::TruncateResponse { keep_bytes: None },
        ),
        ("a proxy page", proxy_page(true)),
    ] {
        let setup = Setup::new(MockServer::builder());
        setup.faults.on_next("Email/import", fault);

        let uid = setup.save(DRAFT).expect(label);

        assert_eq!(
            setup.on_the_server(),
            [(uid, DRAFT.to_vec())],
            "{label}: one copy"
        );
    }
}

#[test]
fn a_save_that_did_not_reach_the_server_fails() {
    for (label, fault) in [
        ("no request", Fault::DropRequest),
        ("a proxy page", proxy_page(false)),
    ] {
        let setup = Setup::new(MockServer::builder());
        setup.faults.on_next("Email/import", fault);

        assert!(setup.save(DRAFT).is_err(), "{label}");

        assert!(setup.on_the_server().is_empty(), "{label}");
    }
}

/// Evolution drops the older draft after a good save, so a wrong match loses the text.
#[test]
fn a_message_with_a_different_text_is_not_the_saved_one() {
    let setup = Setup::new(MockServer::builder());
    setup.put(OTHER_TEXT);
    setup.faults.on_next("Email/import", Fault::DropRequest);

    assert!(setup.save(DRAFT).is_err());
}

#[test]
fn a_message_with_a_different_text_does_not_hide_the_saved_one() {
    let setup = Setup::new(MockServer::builder());
    setup.put(OTHER_TEXT);
    setup.faults.on_next("Email/import", Fault::DropResponse);

    let uid = setup.save(DRAFT).expect("saved");

    assert!(setup.on_the_server().contains(&(uid, DRAFT.to_vec())));
}

#[test]
fn a_failed_search_keeps_the_error_of_the_save() {
    let setup = Setup::new(MockServer::builder());
    setup.faults.on_next("Email/import", proxy_page(true));
    setup.faults.on_next("Email/query", Fault::DropRequest);

    let error = setup.save(DRAFT).expect_err("nobody knows");

    assert!(error.contains("502"), "{error}");
}

#[test]
fn a_refused_save_does_not_search() {
    let setup = Setup::new(MockServer::builder().reject_email_import("overQuota"));
    let before = setup.faults.calls_seen("Email/query");

    assert!(setup.save(DRAFT).is_err());

    assert_eq!(setup.faults.calls_seen("Email/query"), before);
}
