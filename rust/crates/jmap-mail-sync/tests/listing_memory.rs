// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The memory that the listing of a large mailbox holds while it runs.
//!
//! The temporary objects of a listing are freed after the rows exist, and the
//! rows stay. Thus each temporary block that lives beside the rows can leave a
//! hole in the heap that the process cannot give back. This binary counts the
//! blocks that the Rust allocator holds on the test thread. The mock server
//! runs on other threads, so its blocks are not in the count.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use jmap_mail_sync::MessageSummary;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{Email, EmailAddress, keyword, role};

mod common;
use common::Fixture;

/// The system allocator, with a count of the live blocks of each thread and
/// the highest count since the last reset.
struct Counting;

thread_local! {
    static BLOCKS: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
    static MADE: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: each call goes to `System` unchanged. The count is a side effect.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = BLOCKS.with(|blocks| {
            blocks.set(blocks.get() + 1);
            blocks.get()
        });
        PEAK.with(|peak| peak.set(peak.get().max(now)));
        MADE.with(|made| made.set(made.get() + 1));
        // SAFETY: the caller gives a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        BLOCKS.with(|blocks| blocks.set(blocks.get() - 1));
        // SAFETY: the caller gives a block from `alloc` with its layout.
        unsafe { System.dealloc(block, layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        MADE.with(|made| made.set(made.get() + 1));
        // SAFETY: the caller gives a block from `alloc` with its layout.
        unsafe { System.realloc(block, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn blocks() -> isize {
    BLOCKS.with(Cell::get)
}

fn reset_peak() {
    PEAK.with(|peak| peak.set(blocks()));
}

fn peak() -> isize {
    PEAK.with(Cell::get)
}

fn made() -> usize {
    MADE.with(Cell::get)
}

/// A listing keeps the `Email` objects of one `Email/get` at a time. Before,
/// it kept the objects of all chunks until the last chunk arrived, and freed
/// them after the summaries existed.
#[test]
fn a_listing_holds_the_messages_of_one_get_at_a_time() {
    const COUNT: isize = 1000;
    let fixture = Fixture::started_with(MockServer::builder().objects_in_get(5));
    let inbox = fixture.seed_mailbox(role::INBOX, Some(role::INBOX));
    fixture.edit(|account| {
        for index in 0..COUNT {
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
    });
    let sync = fixture.sync();

    reset_peak();
    let before = blocks();
    let (_, messages) = sync.messages(&inbox).expect("a listing");
    let kept = blocks() - before;
    let extra = peak() - before - kept;

    assert_eq!(messages.len(), COUNT as usize);
    // The ids of the query and the slots of the result are about one block
    // for each message. Thus the bound leaves room for those, but not for the
    // `Email` objects of all chunks (about 3 more blocks for each message).
    assert!(
        extra < 2 * COUNT,
        "a listing of {COUNT} messages, 5 to a get, held {extra} blocks more than its \
         result at its peak ({kept} blocks kept)"
    );
}

/// The summary takes the strings of its `Email`. A listing of a large mailbox
/// makes one summary per message, and each copy is a temporary block beside
/// the rows.
#[test]
fn a_summary_takes_the_strings_of_its_email() {
    let email = {
        let mut email = Email::default();
        email.id = Some(Id::new("M1"));
        email.blob_id = Some(Id::new("B1"));
        email.thread_id = Some(Id::new("T1"));
        email.size = Some(1024);
        email.received_at = Some("2026-01-15T09:31:00Z".into());
        email.sent_at = Some("2026-01-15T10:30:00+01:00".to_owned());
        email.subject = Some("Lunch?".to_owned());
        email.from = Some(vec![EmailAddress::new(Some("Bob"), "bob@example.com")]);
        email.to = Some(vec![EmailAddress::new(Some("Alice"), "alice@example.com")]);
        email.cc = Some(vec![EmailAddress::new(None, "carol@example.com")]);
        email.message_id = Some(vec!["m1@example.com".to_owned()]);
        email.references = Some(vec!["m0@example.com".to_owned()]);
        email.in_reply_to = Some(vec!["m0@example.com".to_owned()]);
        email.preview = Some("Are you free at one?".to_owned());
        email
    };

    let made_before = made();
    let summary = MessageSummary::from_email(email).expect("a summary");
    let made = made() - made_before;

    assert_eq!(summary.subject.as_deref(), Some("Lunch?"));
    assert_eq!(summary.references, ["m0@example.com"]);
    assert_eq!(
        made, 0,
        "the summary copied {made} blocks of its Email instead of taking them"
    );
}
