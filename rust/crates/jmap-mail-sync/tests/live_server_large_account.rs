// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Measures `MailSync` on a large account that a bulk seed filled before the
//! test starts.
//!
//! `live_server_scale.rs` fills one mailbox itself. This test reads an account
//! with many mailboxes and many messages, as a real account has. It measures
//! the folder tree, the cold listing of the largest mailbox, and a delta with
//! no change. It also checks that the folder tree has each mailbox of the
//! server.
//!
//! ## Running it
//!
//! Fill a throwaway account, for example with `bulk-seed.py` of the harness.
//! Then set `JMAP_LIVE_SERVER_URL`, `JMAP_LIVE_SERVER_WRITE_USER` and
//! `JMAP_LIVE_SERVER_WRITE_PASSWORD`, and run:
//!
//! ```console
//! $ cargo test --release -p evolution-jmap-mail-sync --test live_server_large_account -- --ignored --nocapture
//! ```
//!
//! The test writes nothing. It skips when `JMAP_LIVE_SERVER_WRITE_USER` is
//! unset.

use std::time::Instant;

use jmap_client::Client;
use jmap_mail_sync::{MailSync, MessageUpdate};
use jmap_proto::Id;
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL};
use jmap_test_support::connect_for_write;
use serde_json::json;

/// The peak resident set size of this process, from `/proc`.
fn peak_rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmHWM:")
            .and_then(|rest| rest.trim().strip_suffix("kB"))
            .and_then(|value| value.trim().parse().ok())
    })
}

/// Each mailbox of the account as `(id, totalEmails)`. This uses
/// `Mailbox/query` and `Mailbox/get` in chunks of `maxObjectsInGet`, so it
/// does not depend on the code under test.
fn server_mailboxes(client: &Client, account_id: &Id) -> Vec<(String, u64)> {
    let using = [CAPABILITY_CORE, CAPABILITY_MAIL];
    let chunk = client
        .session()
        .max_objects_in_get()
        .map_or(500, |limit| limit.min(500) as usize);
    let mut ids: Vec<String> = Vec::new();
    loop {
        let answer = client
            .single_call(
                &using,
                "Mailbox/query",
                &json!({ "accountId": account_id, "position": ids.len() }),
            )
            .expect("Mailbox/query failed");
        let page: Vec<String> = answer["ids"]
            .as_array()
            .expect("Mailbox/query gave no ids")
            .iter()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect();
        if page.is_empty() {
            break;
        }
        ids.extend(page);
    }
    ids.chunks(chunk)
        .flat_map(|part| {
            let answer = client
                .single_call(
                    &using,
                    "Mailbox/get",
                    &json!({
                        "accountId": account_id,
                        "ids": part,
                        "properties": ["id", "totalEmails"],
                    }),
                )
                .expect("Mailbox/get of a chunk failed");
            answer["list"]
                .as_array()
                .expect("Mailbox/get gave no list")
                .iter()
                .map(|mailbox| {
                    (
                        mailbox["id"].as_str().unwrap_or_default().to_owned(),
                        mailbox["totalEmails"].as_u64().unwrap_or(0),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

#[test]
#[ignore = "needs a real JMAP server with a seeded account; see the module documentation"]
fn a_large_account_lists_each_mailbox_and_its_largest_folder() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the large account test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let mailboxes = server_mailboxes(&client, &account_id);
    let messages: u64 = mailboxes.iter().map(|(_, total)| total).sum();
    let (largest, largest_total) = mailboxes
        .iter()
        .max_by_key(|(_, total)| *total)
        .cloned()
        .expect("the account has no mailbox");
    eprintln!(
        "SCALE: the server has {} mailboxes and {messages} messages; the largest has {largest_total}",
        mailboxes.len()
    );

    let sync = MailSync::new(client, account_id);
    let largest = Id::from(largest.as_str());

    let started = Instant::now();
    let (state, listed) = sync
        .messages(&largest)
        .expect("the cold listing of the largest mailbox failed");
    eprintln!(
        "SCALE: cold listing of {} messages took {:?}",
        listed.len(),
        started.elapsed()
    );
    assert_eq!(listed.len() as u64, largest_total);

    let started = Instant::now();
    let update = sync
        .messages_since(&largest, &state, listed.len())
        .expect("the delta of the largest mailbox failed");
    eprintln!("SCALE: delta with no change took {:?}", started.elapsed());
    assert!(
        match &update {
            MessageUpdate::Unchanged(_) => true,
            MessageUpdate::Changed {
                present, absent, ..
            } => present.is_empty() && absent.is_empty(),
            _ => false,
        },
        "a delta with no change on the server gave {update:?}"
    );
    if let Some(kb) = peak_rss_kb() {
        eprintln!("SCALE: peak RSS {kb} kB");
    }

    let started = Instant::now();
    let tree = sync.folder_tree().map(|(_, tree)| tree);
    eprintln!("SCALE: folder tree took {:?}", started.elapsed());
    let tree = tree.expect("the folder tree of the large account failed");
    assert_eq!(
        tree.len(),
        mailboxes.len(),
        "the folder tree must have each mailbox of the server"
    );
}

#[test]
fn the_rss_helper_reads_this_process() {
    assert!(peak_rss_kb().is_some_and(|kb| kb > 0));
}
