// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A download of a message that ends before its last byte.
//!
//! A response with no `Content-Length` can end early without an error. For a
//! move to a folder of a different store, Camel appends the message that
//! `get_message_sync` gives, and then deletes the original.

mod common;

use std::ffi::CString;
use std::ptr;

use common::array::StringArray;
use common::{Account, sync_against};
use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_folder_get_folder_summary,
    camel_folder_refresh_info_sync, camel_folder_summary_get,
    camel_folder_transfer_messages_to_sync, camel_message_info_get_flags,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GTRUE, g_clear_error};
use gobject_sys::g_object_unref;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

/// Each download loses more bytes than the one before it.
struct ShortDownloads {
    inner: UreqTransport,
    lost: std::sync::atomic::AtomicUsize,
}

impl Transport for ShortDownloads {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let download = request.url.contains("/download/");
        let mut response = self.inner.execute(request)?;
        if download {
            let lost = 10 + self.lost.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            response.body.truncate(response.body.len() - lost);
        }
        Ok(response)
    }
}

/// The inbox of `account`, after a refresh.
fn inbox(account: &Account) -> *mut CamelFolder {
    let path = CString::new("Inbox").unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a NUL-terminated path, and an error out-parameter
    // that is writable and NULL. The caller releases the folder.
    unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null() && error.is_null(), "no inbox");
        assert_eq!(
            camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error),
            GTRUE
        );
        folder
    }
}

fn seeded(with_message: bool) -> (MockServer, Option<Id>) {
    let server = MockServer::builder().start();
    let id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&id).unwrap();
    let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
    let uid = with_message.then(|| {
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "The only message",
            "A text that must arrive complete.",
            "2026-01-01T09:00:00Z",
        ))
    });
    drop(state);
    (server, uid)
}

#[test]
fn a_move_to_a_different_store_with_a_short_download_keeps_the_original() {
    let (from_server, uid) = seeded(true);
    let (into_server, _) = seeded(false);
    let uid = uid.unwrap();
    let client = Client::builder()
        .transport(ShortDownloads {
            inner: UreqTransport::default(),
            lost: Default::default(),
        })
        .connect(from_server.origin(), Credentials::none())
        .unwrap();
    let from = Account::open();
    from.connect(MailSync::new(client, from_server.account_id()));
    let into = Account::open();
    into.connect(sync_against(&into_server));
    let (source, destination) = (inbox(&from), inbox(&into));

    let list = StringArray::of(&[&uid]);
    let row = CString::new(uid.as_str()).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: two live folders of two stores, an array of NUL-terminated uids
    // that is alive during the call, and an error out-parameter that is
    // writable and NULL. The row reference is released here.
    let (failed, flags) = unsafe {
        camel_folder_transfer_messages_to_sync(
            source,
            list.as_ptr(),
            destination,
            GTRUE,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        let failed = !error.is_null();
        g_clear_error(&mut error);
        let info = camel_folder_summary_get(camel_folder_get_folder_summary(source), row.as_ptr());
        let flags = camel_message_info_get_flags(info);
        g_object_unref(info.cast());
        g_object_unref(source.cast());
        g_object_unref(destination.cast());
        (failed, flags)
    };

    let arrived = into_server.with_account(into_server.account_id(), |account| {
        account.emails.iter().count()
    });
    assert_eq!(arrived, 0, "no part of the message is stored");
    assert_eq!(flags & CAMEL_MESSAGE_DELETED, 0, "the original stays");
    assert!(failed, "the user gets an error");
}
