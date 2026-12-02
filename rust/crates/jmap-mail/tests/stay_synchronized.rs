// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! "Synchronize remote mail locally in all folders": the `stay-synchronized`
//! setting of `CamelOfflineSettings`.
//!
//! Before Evolution goes offline, it calls
//! `camel_offline_store_prepare_for_offline_sync`. That function downloads the
//! folders that `camel_offline_store_dup_downsync_folders` gives. The default
//! of `CamelOfflineStore` gives only the open folders. Thus a folder that the
//! user never opened stays empty offline, although the user asked for all
//! folders. IMAPX gives all folders of the account for the same reason.
//!
//! The folder option "Copy folder content locally for offline operation" asks
//! the same for one folder. The folder keeps it in its state file, so the
//! option stays after the folder closes and after a restart.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;

use common::Account;
use common::sync_against;
use eds_sys::compat::{folder_dup_uids, folder_free_uids};
use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CAMEL_THREE_STATE_ON, CamelFolder, CamelObject, CamelOfflineFolder,
    CamelOfflineSettings, CamelOfflineStore, CamelService, camel_folder_get_full_name,
    camel_folder_get_message_cached, camel_object_state_write,
    camel_offline_folder_get_offline_sync, camel_offline_folder_set_offline_sync,
    camel_offline_settings_set_stay_synchronized, camel_offline_store_dup_downsync_folders,
    camel_offline_store_prepare_for_offline_sync, camel_service_ref_settings,
    camel_store_get_folder_sync,
};
use glib_sys::{
    GError, GPtrArray, GTRUE, g_main_context_acquire, g_main_context_default,
    g_main_context_release, g_ptr_array_free,
};
use gobject_sys::g_object_unref;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::mail::role;

/// A connected account with one message in the inbox and one in an archive.
/// No folder is open.
fn account_with_two_folders() -> (MockServer, Account) {
    let server = server_with_two_folders();
    let account = Account::open();
    account.connect(sync_against(&server));
    (server, account)
}

/// A server with one message in the inbox and one in an archive.
fn server_with_two_folders() -> MockServer {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        let archive = account.seed_mailbox("Archive", Some(role::ARCHIVE));
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "In the inbox",
            "The inbox body.",
            "2026-01-01T09:00:00Z",
        ));
        account.seed_email(EmailSeed::new(
            archive,
            ("Carol", "carol@example.com"),
            "In the archive",
            "The archive body.",
            "2026-01-01T09:05:00Z",
        ));
    }
    server
}

/// Sets the account option "Synchronize remote mail locally in all folders".
fn stay_synchronized(account: &Account, on: bool) {
    // SAFETY: a live store of ours. Its settings object is a
    // `CamelOfflineSettings`, and the call returns one reference.
    unsafe {
        let settings = camel_service_ref_settings(account.store.cast::<CamelService>());
        assert!(!settings.is_null(), "the store has no settings");
        camel_offline_settings_set_stay_synchronized(
            settings.cast::<CamelOfflineSettings>(),
            on.into(),
        );
        g_object_unref(settings.cast());
    }
}

/// The full names of the folders that the store gives for an offline sync.
fn downsync_folders(account: &Account) -> Vec<String> {
    // SAFETY: a live store of ours, which is a `CamelOfflineStore`. The array
    // and each folder in it come back owned, and are released here.
    unsafe {
        let array: *mut GPtrArray =
            camel_offline_store_dup_downsync_folders(account.store.cast::<CamelOfflineStore>());
        if array.is_null() {
            return Vec::new();
        }
        let mut names: Vec<String> = (0..(*array).len)
            .map(|index| {
                let folder: *mut CamelFolder = (*array).pdata.add(index as usize).read().cast();
                let name = CStr::from_ptr(camel_folder_get_full_name(folder))
                    .to_string_lossy()
                    .into_owned();
                g_object_unref(folder.cast());
                name
            })
            .collect();
        g_ptr_array_free(array, GTRUE);
        names.sort();
        names
    }
}

/// Sets the folder option "Copy folder content locally for offline
/// operation" and saves it, as the folder properties dialog of Evolution does.
fn keep_offline_copy(folder: *mut CamelFolder) {
    // SAFETY: a live folder of ours, which is a `CamelOfflineFolder` and a
    // `CamelObject`.
    unsafe {
        camel_offline_folder_set_offline_sync(
            folder.cast::<CamelOfflineFolder>(),
            CAMEL_THREE_STATE_ON,
        );
        assert_eq!(
            camel_object_state_write(folder.cast::<CamelObject>()),
            0,
            "the folder did not save its state"
        );
    }
}

/// Opens the archive, sets its offline option, closes it, and restarts the
/// account. Returns the restarted account, connected, with no folder open.
fn restart_after_archive_option(server: &MockServer) -> Account {
    let first = Account::open().keep_directory();
    first.connect(sync_against(server));
    let archive = open(&first, "Archive");
    keep_offline_copy(archive);
    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(archive.cast()) };
    let directory = first.directory();
    drop(first);

    let restarted = Account::open_at(directory);
    restarted.connect(sync_against(server));
    restarted
}

/// Opens one folder by its full name.
fn open(account: &Account, name: &str) -> *mut CamelFolder {
    let path = CString::new(name).expect("a path with no NUL");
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
        "the folder {name} would not open"
    );
    folder
}

/// Tells if each message of the folder is in the disk cache.
fn all_cached(folder: *mut CamelFolder) -> bool {
    // SAFETY: a live folder. The uid array comes back owned and is freed with
    // the function that Camel documents. Each message is one reference.
    unsafe {
        let uids = folder_dup_uids(folder);
        assert!((*uids).len > 0, "the folder has no messages");
        let mut cached = true;
        for index in 0..(*uids).len {
            let uid: *const glib_sys::gchar = (*uids).pdata.add(index as usize).read().cast();
            let message = camel_folder_get_message_cached(folder, uid, ptr::null_mut());
            if message.is_null() {
                cached = false;
            } else {
                g_object_unref(message.cast());
            }
        }
        folder_free_uids(folder, uids);
        cached
    }
}

#[test]
fn with_the_option_on_the_store_gives_every_folder_for_the_offline_sync() {
    let (_server, account) = account_with_two_folders();
    stay_synchronized(&account, true);

    assert_eq!(downsync_folders(&account), ["Archive", "Inbox"]);
}

#[test]
fn with_the_option_off_the_store_gives_only_the_open_folders() {
    let (_server, account) = account_with_two_folders();
    let inbox = open(&account, "Inbox");

    assert_eq!(downsync_folders(&account), ["Inbox"]);

    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(inbox.cast()) };
}

/// Evolution asks `camel_offline_store_requires_downsync` on its main thread.
/// There, the store opens no folder, because a first open asks the server.
#[test]
fn on_the_main_thread_the_store_gives_only_the_open_folders() {
    let (_server, account) = account_with_two_folders();
    stay_synchronized(&account, true);
    let inbox = open(&account, "Inbox");

    // SAFETY: the default context exists for the life of the process. This
    // thread releases it before the end of the test.
    let acquired = unsafe { g_main_context_acquire(g_main_context_default()) };
    assert_eq!(acquired, GTRUE, "another thread owns the main context");
    let folders = downsync_folders(&account);
    // SAFETY: this thread acquired the context above.
    unsafe { g_main_context_release(g_main_context_default()) };

    assert_eq!(folders, ["Inbox"]);
    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(inbox.cast()) };
}

#[test]
fn the_offline_sync_downloads_a_folder_that_the_user_never_opened() {
    let (_server, account) = account_with_two_folders();
    stay_synchronized(&account, true);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, and an out-parameter that is writable and
    // currently NULL.
    let ok = unsafe {
        camel_offline_store_prepare_for_offline_sync(
            account.store.cast::<CamelOfflineStore>(),
            ptr::null_mut(),
            &mut error,
        )
    };
    assert_eq!(ok, GTRUE, "the offline sync failed");

    let archive = open(&account, "Archive");
    assert!(
        all_cached(archive),
        "a message of a folder that the user never opened is not on the disk"
    );
    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(archive.cast()) };
}

#[test]
fn a_folder_keeps_its_offline_option_after_a_restart() {
    let server = server_with_two_folders();
    let restarted = restart_after_archive_option(&server);

    let archive = open(&restarted, "Archive");
    // SAFETY: a live folder of ours, which is a `CamelOfflineFolder`.
    let option = unsafe { camel_offline_folder_get_offline_sync(archive.cast()) };
    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(archive.cast()) };

    assert_eq!(
        option, CAMEL_THREE_STATE_ON,
        "the folder lost its offline option"
    );
}

#[test]
fn with_the_account_option_off_the_offline_sync_downloads_a_closed_folder_with_its_own_option() {
    let server = server_with_two_folders();
    let restarted = restart_after_archive_option(&server);

    assert_eq!(downsync_folders(&restarted), ["Archive"]);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, and an out-parameter that is writable and
    // currently NULL.
    let ok = unsafe {
        camel_offline_store_prepare_for_offline_sync(
            restarted.store.cast::<CamelOfflineStore>(),
            ptr::null_mut(),
            &mut error,
        )
    };
    assert_eq!(ok, GTRUE, "the offline sync failed");

    let archive = open(&restarted, "Archive");
    assert!(
        all_cached(archive),
        "a message of a closed folder with its own offline option is not on the disk"
    );
    // SAFETY: the one reference that `open` returned.
    unsafe { g_object_unref(archive.cast()) };
}

/// Before it goes offline, Evolution asks `camel_offline_store_requires_downsync`
/// on its main thread, and syncs only if the answer is yes. A closed folder
/// with its own option must give yes, with no request to the server.
#[test]
fn on_the_main_thread_a_closed_folder_with_its_own_option_is_given_with_no_request() {
    let server = server_with_two_folders();
    let restarted = restart_after_archive_option(&server);
    // The connected store lists its folders once, as Evolution does at start.
    restarted
        .jmap()
        .folders(0)
        .expect("a connected store lists its folders");
    let calls_before = server.method_calls().len();

    // SAFETY: the default context exists for the life of the process. This
    // thread releases it before the end of the test.
    let acquired = unsafe { g_main_context_acquire(g_main_context_default()) };
    assert_eq!(acquired, GTRUE, "another thread owns the main context");
    let folders = downsync_folders(&restarted);
    // SAFETY: this thread acquired the context above.
    unsafe { g_main_context_release(g_main_context_default()) };

    assert_eq!(folders, ["Archive"]);
    assert_eq!(
        server.method_calls()[calls_before..],
        [] as [String; 0],
        "the main thread sent a request to the server"
    );
}
