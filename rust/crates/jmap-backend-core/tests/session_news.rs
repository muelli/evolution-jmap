// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The decisions of `session_news::notice` that need no registry.

use std::ptr;

use jmap_backend_core::session_news::{Notice, notice};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use serde_json::json;

fn never() -> *mut eds_sys::ESourceRegistry {
    panic!("the registry was read with nothing to ask")
}

#[test]
fn an_unchanged_state_asks_nothing() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    client.echo(json!({})).unwrap();

    // SAFETY: a NULL backend satisfies `backend_source`.
    let done = unsafe { notice(ptr::null_mut(), &client, never) };

    assert_eq!(done, Notice::Quiet);
}

#[test]
fn a_new_state_without_an_account_reads_no_registry() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    server.state().lock().unwrap().session_state = 2;
    client.echo(json!({})).unwrap();

    // SAFETY: as above.
    let done = unsafe { notice(ptr::null_mut(), &client, never) };

    assert_eq!(done, Notice::NoAccount);
    // SAFETY: as above.
    let again = unsafe { notice(ptr::null_mut(), &client, never) };
    assert_eq!(again, Notice::Quiet, "the same state was told two times");
}
