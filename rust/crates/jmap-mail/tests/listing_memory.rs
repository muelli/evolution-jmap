// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The memory that the first refresh of a large folder holds while it runs.
//!
//! The rows of the folder stay after the refresh. Each temporary block that a
//! refresh frees after the rows exist can leave a hole in the heap between the
//! rows, and the process cannot give that memory back. This binary counts the
//! blocks that the Rust allocator holds on the test thread. The mock server
//! runs on other threads, so its blocks are not in the count. Camel makes the
//! rows with GLib, so the rows are not in the count either.

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::CString;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};

use common::{Account, sync_against};
use eds_sys::{
    CAMEL_STORE_FOLDER_NONE, CamelFolder, camel_folder_get_folder_summary,
    camel_folder_get_message_count, camel_folder_refresh_info_sync, camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE};
use gobject_sys::g_object_unref;
use jmap_mail::summary::set_summary_state;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::State;
use jmap_proto::mail::{keyword, role};

/// The system allocator, with a count of the live blocks of the process and
/// the highest count since the last reset.
struct Counting;

static BLOCKS: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

// SAFETY: each call goes to `System` unchanged. The count is a side effect.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = BLOCKS.fetch_add(1, Ordering::Relaxed) + 1;
        PEAK.fetch_max(now, Ordering::Relaxed);
        // SAFETY: the caller gives a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        BLOCKS.fetch_sub(1, Ordering::Relaxed);
        // SAFETY: the caller gives a block from `alloc` with its layout.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn blocks() -> isize {
    BLOCKS.load(Ordering::Relaxed)
}

fn reset_peak() {
    PEAK.store(blocks(), Ordering::Relaxed);
}

fn peak() -> isize {
    PEAK.load(Ordering::Relaxed)
}

/// The count is for the whole process. Hold this lock for the full test, so
/// that the tests do not count the blocks of each other.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// A mock server with `count` read messages in its Inbox, 5 to a get.
fn server_with_inbox_of(count: isize) -> MockServer {
    let server = MockServer::builder().objects_in_get(5).start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        for index in 0..count {
            account.seed_email(
                EmailSeed::new(
                    inbox.clone(),
                    ("Bob Example", "bob@example.com"),
                    &format!("Message {index}"),
                    "Some text for the preview line of the message list.",
                    "2026-01-15T10:00:00Z",
                )
                .keyword(keyword::SEEN),
            );
        }
    }
    server
}

/// The Inbox of `account`, not refreshed yet.
fn open_inbox(account: &Account) -> *mut CamelFolder {
    let path = CString::new("Inbox").unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store, a NUL-terminated path that outlives the call, and
    // an out-parameter that is writable and NULL.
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
        "the Inbox did not open"
    );
    folder
}

/// Refreshes `folder`, and returns the blocks that the refresh kept and the
/// blocks that it held at its peak on top of these.
fn refresh_blocks(folder: *mut CamelFolder) -> (isize, isize) {
    reset_peak();
    let before = blocks();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder, and an out-parameter that is writable and NULL.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    let kept = blocks() - before;
    let extra = peak() - before - kept;
    assert!(ok != GFALSE && error.is_null(), "the refresh failed");
    (kept, extra)
}

/// The first refresh makes the row of each message when its `Email/get`
/// arrives. Before, it kept a summary of each message until the last chunk
/// arrived, made all rows, and then freed the summaries between the rows.
#[test]
fn a_first_refresh_holds_no_summary_of_each_message_beside_the_rows() {
    let _serial = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    const COUNT: isize = 1000;
    let server = server_with_inbox_of(COUNT);
    let account = Account::open();
    // A push refresh on another thread would list the folder first.
    let hold = server.hold_event_source();
    account.connect(sync_against(&server));
    let folder = open_inbox(&account);

    let (kept, extra) = refresh_blocks(folder);
    hold.release();

    // SAFETY: `folder` is live.
    assert_eq!(
        unsafe { camel_folder_get_message_count(folder) },
        COUNT as i32
    );
    // The ids of the query and the uid of each waiting row are about two
    // blocks for each message. A summary of each message is about eight
    // more blocks.
    assert!(
        extra < 4 * COUNT,
        "a first refresh of {COUNT} messages, 5 to a get, held {extra} blocks more than \
         it kept at its peak ({kept} blocks kept)"
    );

    // SAFETY: the one reference that `get_folder_sync` gave this test.
    unsafe { g_object_unref(folder.cast()) };
}

/// A relist gets the full mailbox again, for example when the server cannot
/// calculate the changes from the state of the folder. It makes the rows per
/// `Email/get` chunk too, and makes no new row for a message that the folder
/// already has.
#[test]
fn a_relist_holds_no_summary_of_each_message_beside_the_rows() {
    let _serial = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    const COUNT: isize = 1000;
    let server = server_with_inbox_of(COUNT);
    let account = Account::open();
    let hold = server.hold_event_source();
    account.connect(sync_against(&server));
    let folder = open_inbox(&account);
    refresh_blocks(folder);
    // SAFETY: `folder` is live and has a summary of this provider.
    unsafe {
        set_summary_state(
            camel_folder_get_folder_summary(folder),
            State::new("a state from some other server"),
        );
    }

    let (kept, extra) = refresh_blocks(folder);
    let calls = server.method_calls();
    hold.release();

    assert!(
        calls.iter().filter(|call| *call == "Email/query").count() >= 2,
        "the refresh did not list the mailbox again: {calls:?}"
    );
    // SAFETY: `folder` is live.
    assert_eq!(
        unsafe { camel_folder_get_message_count(folder) },
        COUNT as i32
    );
    assert!(
        extra < 4 * COUNT,
        "a relist of {COUNT} messages, 5 to a get, held {extra} blocks more than \
         it kept at its peak ({kept} blocks kept)"
    );

    // SAFETY: the one reference that `get_folder_sync` gave this test.
    unsafe { g_object_unref(folder.cast()) };
}
