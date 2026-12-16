// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The memory that the Rust columns of one summary row hold.
//!
//! Camel keeps each row of an open folder in memory, so a large folder
//! multiplies each byte of a row by its message count. This binary counts
//! the bytes that the Rust allocator holds for a row. GLib allocations are
//! not in the count, because Camel owns those columns.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr;

use eds_sys::CamelMessageInfo;
use gobject_sys::g_object_unref;
use jmap_mail::message_info::new_message_info;
use jmap_mail_sync::{MessageFlags, MessageSummary};
use jmap_proto::Id;

/// The system allocator, with a count of the live bytes of each thread.
struct Counting;

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static BLOCKS: Cell<isize> = const { Cell::new(0) };
}

// SAFETY: each call goes to `System` unchanged. The count is a side effect.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.with(|live| live.set(live.get() + layout.size() as isize));
        BLOCKS.with(|blocks| blocks.set(blocks.get() + 1));
        // SAFETY: the caller gives a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        LIVE.with(|live| live.set(live.get() - layout.size() as isize));
        BLOCKS.with(|blocks| blocks.set(blocks.get() - 1));
        // SAFETY: the caller gives a block from `alloc` with its layout.
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn live() -> isize {
    LIVE.with(Cell::get)
}

fn blocks() -> isize {
    BLOCKS.with(Cell::get)
}

fn message(index: usize, seen: bool) -> MessageSummary {
    MessageSummary {
        uid: Id::new(format!("Mrow{index:06}")),
        blob_id: None,
        thread_id: None,
        flags: MessageFlags {
            seen,
            ..MessageFlags::default()
        },
        tags: Vec::new(),
        size: 0,
        received_at: Some(1_767_225_600),
        sent_at: None,
        subject: None,
        from: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        message_id: None,
        references: Vec::new(),
        preview: None,
    }
}

/// The live bytes and blocks per row of `count` rows, on this thread.
fn held_per_row(count: usize, seen: bool) -> (isize, isize) {
    let messages: Vec<MessageSummary> = (0..count).map(|index| message(index, seen)).collect();
    let (bytes_before, blocks_before) = (live(), blocks());
    let rows: Vec<*mut CamelMessageInfo> = messages
        .iter()
        // SAFETY: NULL is a valid summary for a row that no folder holds.
        .map(|message| unsafe { new_message_info(ptr::null_mut(), message) })
        .collect();
    let bytes =
        live() - bytes_before - (rows.capacity() * size_of::<*mut CamelMessageInfo>()) as isize;
    let held_blocks = blocks() - blocks_before - 1;
    for row in rows {
        // SAFETY: each row is a new object that this function owns.
        unsafe { g_object_unref(row.cast()) };
    }
    (bytes / count as isize, held_blocks / count as isize)
}

fn bytes_per_row(count: usize, seen: bool) -> isize {
    held_per_row(count, seen).0
}

/// Most messages of a real inbox are read. Thus `$seen` is on most rows, and
/// the row must not pay a large fixed cost for its first keyword.
#[test]
fn a_keyword_adds_few_bytes_to_a_row() {
    // The first row registers the type. That is a one-time cost.
    bytes_per_row(1, false);

    let unseen = bytes_per_row(1000, false);
    let seen = bytes_per_row(1000, true);

    assert!(
        seen - unseen <= 64,
        "a read message costs {seen} bytes of Rust memory a row, an unread one {unseen}"
    );
}

/// Each block also costs the allocator a header, and most rows carry no
/// thread id, filing or pending append.
#[test]
fn an_unread_row_holds_one_small_block() {
    held_per_row(1, false);

    let (bytes, blocks) = held_per_row(1000, false);

    assert!(
        blocks <= 1 && bytes <= 96,
        "an unread row holds {bytes} bytes of Rust memory in {blocks} blocks"
    );
}
