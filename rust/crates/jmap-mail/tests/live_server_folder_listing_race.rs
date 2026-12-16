// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stale-refresh-vs-concurrent-create race from
//! `folder_listing_race.rs`, proven against a real JMAP server instead of
//! `jmap-mock`.
//!
//! `folder_listing_race.rs` proves the fix: `JmapStore::folders` must not
//! let a `Mailbox/changes` answer erase a folder from the cache, when the
//! server computed the answer before a concurrent `create_folder` call
//! but delivered it after. That test uses a transport that wraps a real
//! one against `jmap_mock::MockServer`. The server genuinely answers the
//! request; only its delivery back to the caller is held. This technique
//! does not depend on which server answers the request, so this file
//! reruns the same race against real Stalwart instead of the mock. Only
//! the real server can show whether a real `Mailbox/changes` answer's
//! shape still round-trips through the same decision correctly under the
//! same timing.
//!
//! ## Running it
//!
//! This test needs the same environment as the other live-server tests.
//! See `docs/manual-test-live-server.md`:
//!
//! ```console
//! $ cargo test -p jmap-mail --features testing -- --ignored
//! ```
//!
//! The test is skipped, not failed, when `JMAP_LIVE_SERVER_WRITE_USER` or
//! `_PASSWORD` is unset.

mod common;

use std::sync::Arc;
use std::thread;

use common::race::DelayedDeliveryTransport;
use common::race::Gate;
use common::race::StorePtr;
use jmap_client::Client;
use jmap_mail::store::JmapStore;
use jmap_mail_sync::MailSync;
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::{LiveAccount, unique_suffix};

/// Mirrors `live_server_folder.rs::connect_for_write`, but installs the
/// delayed-delivery transport rather than the default one.
fn connect_for_write_with_gate(gate: Arc<Gate>) -> Option<Client> {
    let transport = DelayedDeliveryTransport::new(gate, "Mailbox/changes");
    Some(LiveAccount::write()?.connect_with(Client::builder().transport(transport)))
}

/// Same scenario as `folder_listing_race.rs`, against real Stalwart. A
/// refresh's `Mailbox/changes` request gets a genuine answer (truthfully:
/// nothing changed yet), but its delivery is held until a concurrent
/// `create_folder` call finishes. The stale but honest answer must not
/// erase the folder that the create just added.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_folder_created_while_a_refresh_is_in_flight_is_not_lost_to_a_stale_answer_on_the_real_server()
{
    let gate = Arc::new(Gate::default());
    let Some(client) = connect_for_write_with_gate(gate.clone()) else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");
    let sync = MailSync::new(client, account_id);

    let store = JmapStore::detached();
    store.store_connection(sync);
    // Primes the cache with the account's current tree. This request is
    // plain; the gate holds only `Mailbox/changes` requests.
    store.folders(0).expect("initial listing failed");

    // SAFETY: the test joins the background thread before `store` drops.
    let store_ptr = unsafe { StorePtr::new(&store) };
    let refresh = thread::spawn(move || {
        store_ptr
            .borrow()
            .folders(eds_sys::CAMEL_STORE_FOLDER_INFO_REFRESH)
    });

    // The real server has now genuinely answered the refresh's
    // `Mailbox/changes` request. Its delivery to the caller is held back.
    gate.wait_for_start();

    let name = format!("agent-folderrace-{}", unique_suffix());
    let created = store
        .create_folder(None, &name)
        .expect("create_folder should succeed while the refresh is parked");
    assert_eq!(created.display_name, name);

    // Lets the parked, now-stale (pre-create) answer land.
    gate.release();
    let refreshed = refresh
        .join()
        .expect("the refresh thread panicked")
        .expect("refresh should still succeed against the real server");

    let paths: Vec<&str> = refreshed
        .iter()
        .map(|folder| folder.path.as_str())
        .collect();
    assert!(
        paths.contains(&name.as_str()),
        "the folder created while the refresh was in flight was lost to the refresh's \
         stale (pre-create) answer landing after it; store's tree has {paths:?}"
    );

    // The store's own held listing agrees too.
    let held = store.folders(0).expect("cached listing");
    let held_paths: Vec<&str> = held.iter().map(|folder| folder.path.as_str()).collect();
    assert!(
        held_paths.contains(&name.as_str()),
        "store's cached listing lost the created folder; has {held_paths:?}"
    );

    store
        .delete_folder(&created.id, None)
        .expect("cleanup: delete_folder failed against the real server");
}
