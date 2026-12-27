// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for the fault-injecting [`FaultTransport`] wrapper and `jmap-mock`
//! WebSocket fault hooks.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use jmap_client::proto::Id;
use jmap_client::proto::contacts::ContactCard;
use jmap_client::proto::mail::Mailbox;
use jmap_client::proto::methods::SetRequest;
use jmap_client::proto::session::CAPABILITY_MAIL;
use jmap_client::transport::CancelFlag;
use jmap_client::{Client, Credentials, Error};
use jmap_mock::{MockServer, WebSocketUpgradeFault};
use jmap_test_support::{
    DelayedDeliveryTransport, Fault, FaultHandle, FaultTransport, Gate, LateOutcome,
};

fn create_mailbox(client: &Client, account_id: &Id, name: &str) -> Result<Id, Error> {
    let mailbox = client.mailbox_create(account_id, &Mailbox::new(name))?;
    Ok(mailbox.id.expect("created mailbox has id"))
}

fn connect_with_faults(server: &MockServer) -> (Client, FaultHandle) {
    let transport = FaultTransport::new();
    let handle = transport.handle();
    let client = Client::builder()
        .transport(transport)
        .connect(server.origin(), Credentials::none())
        .expect("connect to mock server");
    (client, handle)
}

fn mailbox_names(server: &MockServer) -> Vec<String> {
    server.with_account(server.account_id(), |account| {
        let mut names: Vec<String> = account
            .mailboxes
            .iter()
            .map(|(_, mb)| mb.name.clone())
            .collect();
        names.sort();
        names
    })
}

fn count_method_calls(server: &MockServer, method: &str) -> usize {
    server
        .method_calls()
        .iter()
        .filter(|name| name.as_str() == method)
        .count()
}

#[test]
fn drop_request_on_nth_call_leaves_server_untouched() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_call("Mailbox/set", 2, Fault::DropRequest);

    create_mailbox(&client, &account_id, "First").expect("first call succeeds");
    let err = create_mailbox(&client, &account_id, "Second")
        .expect_err("second call drops before reaching the server");
    assert!(matches!(err, Error::Transport(_)), "got {err:?}");
    assert_eq!(mailbox_names(&server), vec!["First"]);
    assert_eq!(count_method_calls(&server, "Mailbox/set"), 1);
    assert_eq!(faults.faults_fired(), 1);

    create_mailbox(&client, &account_id, "Third").expect("third call succeeds");
    assert_eq!(mailbox_names(&server), vec!["First", "Third"]);
    assert_eq!(count_method_calls(&server, "Mailbox/set"), 2);
}

#[test]
fn unreachable_leaves_server_untouched() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next("Mailbox/set", Fault::Unreachable);

    let err = create_mailbox(&client, &account_id, "NeverSent")
        .expect_err("unreachable fault fails before sending");
    assert!(matches!(err, Error::Unreachable(_)), "got {err:?}");
    assert!(mailbox_names(&server).is_empty());
    assert_eq!(count_method_calls(&server, "Mailbox/set"), 0);
}

#[test]
fn drop_response_on_nth_call_applies_on_server_but_fails_client() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_call("Mailbox/set", 2, Fault::DropResponse);

    create_mailbox(&client, &account_id, "First").expect("first call succeeds");
    let err =
        create_mailbox(&client, &account_id, "Second").expect_err("second call loses its response");
    assert!(matches!(err, Error::Transport(_)), "got {err:?}");

    assert_eq!(mailbox_names(&server), vec!["First", "Second"]);
    assert_eq!(count_method_calls(&server, "Mailbox/set"), 2);

    create_mailbox(&client, &account_id, "Third").expect("third call succeeds");
    assert_eq!(mailbox_names(&server), vec!["First", "Second", "Third"]);
}

#[test]
fn duplicate_request_executes_twice_on_server_and_returns_second_answer() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let book_id = server.with_account_mut(account_id.clone(), |account| {
        account.seed_address_book("Personal", true)
    });
    let (client, faults) = connect_with_faults(&server);

    let mut card = ContactCard::new();
    card.address_book_ids = Some(std::collections::BTreeMap::from([(book_id, true)]));

    faults.on_next("ContactCard/set", Fault::DuplicateRequest);
    client
        .contact_create(&account_id, &card)
        .expect("client receives second create response");

    let card_count = server.with_account(account_id.clone(), |account| account.contact_cards.len());
    assert_eq!(card_count, 2, "duplicate request created two cards");
    assert_eq!(count_method_calls(&server, "ContactCard/set"), 2);

    let mb_id = create_mailbox(&client, &account_id, "Original").expect("create mailbox");
    let current_state = client
        .mailbox_get(&account_id)
        .expect("list mailboxes")
        .state;

    let mut update = std::collections::BTreeMap::new();
    update.insert(mb_id, serde_json::json!({ "name": "Renamed" }));
    let guarded = SetRequest::<Mailbox>::new(account_id.clone())
        .if_in_state(current_state)
        .with_update(update);

    faults.on_next("Mailbox/set", Fault::DuplicateRequest);
    let err = client
        .mailbox_set(&guarded)
        .expect_err("second execution sees stateMismatch after first updated state");
    assert!(
        err.is_state_mismatch(),
        "expected stateMismatch, got {err:?}"
    );
    assert_eq!(mailbox_names(&server), vec!["Renamed"]);
}

#[test]
fn chained_rules_fire_on_consecutive_and_nth_calls_without_stranding() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next("Mailbox/get", Fault::DropRequest);
    faults.on_next("Mailbox/get", Fault::Unreachable);
    faults.on_call("Mailbox/get", 3, Fault::DropResponse);

    assert!(matches!(
        client.mailbox_get(&account_id),
        Err(Error::Transport(_))
    ));
    assert!(matches!(
        client.mailbox_get(&account_id),
        Err(Error::Unreachable(_))
    ));
    assert!(matches!(
        client.mailbox_get(&account_id),
        Err(Error::Transport(_))
    ));
    client
        .mailbox_get(&account_id)
        .expect("fourth call passes through");
    assert_eq!(faults.faults_fired(), 3);
    assert_eq!(count_method_calls(&server, "Mailbox/get"), 2);
}

#[test]
fn swap_answers_delivers_newer_response_before_older() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server.with_account_mut(account_id.clone(), |account| {
        account.seed_mailbox("Before", None);
    });

    let (client, faults) = connect_with_faults(&server);
    let client = Arc::new(client);
    let swap = faults.swap_answers("Mailbox/get", "Mailbox/get");
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let first_handle = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        let order = Arc::clone(&order);
        thread::spawn(move || {
            let resp = client.mailbox_get(&account_id).expect("first Mailbox/get");
            order.lock().unwrap().push("first");
            resp
        })
    };

    swap.wait_for_first_parked();

    server.with_account_mut(account_id.clone(), |account| {
        account.seed_mailbox("After", None);
    });

    let second_resp = client.mailbox_get(&account_id).expect("second Mailbox/get");
    order.lock().unwrap().push("second");
    swap.release_first();

    let first_resp = first_handle.join().expect("first thread panicked");

    assert_eq!(*order.lock().unwrap(), vec!["second", "first"]);
    assert_eq!(first_resp.list.len(), 1, "first ran before After was added");
    assert_eq!(
        second_resp.list.len(),
        2,
        "second ran after After was added"
    );
}

#[test]
fn swap_answers_between_different_methods_enforces_server_order() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server.with_account_mut(account_id.clone(), |account| {
        account.seed_mailbox("Inbox", Some("inbox"));
    });

    let (client, faults) = connect_with_faults(&server);
    let client = Arc::new(client);
    let mut swap = faults.swap_answers("Mailbox/get", "Mailbox/set");
    swap.release_after_second();

    let first_handle = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        thread::spawn(move || client.mailbox_get(&account_id).expect("Mailbox/get"))
    };
    let second_handle = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        thread::spawn(move || create_mailbox(&client, &account_id, "CreatedSecond").expect("set"))
    };

    let first_resp = first_handle.join().expect("first thread panicked");
    let _created_id = second_handle.join().expect("second thread panicked");

    assert_eq!(
        first_resp.list.len(),
        1,
        "Mailbox/get must execute on the server before Mailbox/set creates CreatedSecond"
    );
    assert_eq!(mailbox_names(&server), vec!["CreatedSecond", "Inbox"]);
}

#[test]
fn delayed_delivery_transport_parks_and_releases_first_matching_call() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server.with_account_mut(account_id.clone(), |account| {
        account.seed_mailbox("Initial", None);
    });

    let gate = Arc::new(Gate::default());
    let client = Arc::new(
        Client::builder()
            .transport(DelayedDeliveryTransport::new(
                Arc::clone(&gate),
                "Mailbox/get",
            ))
            .connect(server.origin(), Credentials::none())
            .expect("connect"),
    );

    let first_handle = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        thread::spawn(move || client.mailbox_get(&account_id).expect("gated get"))
    };

    gate.wait_for_start();
    server.with_account_mut(account_id.clone(), |account| {
        account.seed_mailbox("Later", None);
    });

    let second = client
        .mailbox_get(&account_id)
        .expect("second get is ungated");
    assert_eq!(second.list.len(), 2);

    gate.release();
    let first = first_handle.join().expect("first thread panicked");
    assert_eq!(first.list.len(), 1);
}

#[test]
fn late_response_after_cancel_returns_cancelled_while_server_applied() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let cancel = CancelFlag::new();
    let gate = Arc::new(Gate::new());

    let transport = FaultTransport::new();
    let faults = transport.handle();
    let client = Arc::new(
        Client::builder()
            .transport(transport)
            .cancel_flag(cancel.clone())
            .connect(server.origin(), Credentials::none())
            .expect("connect"),
    );

    faults.on_next(
        "Mailbox/set",
        Fault::DelayResponse {
            gate: Arc::clone(&gate),
            outcome: LateOutcome::CancelOnFlag,
        },
    );

    let worker = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        thread::spawn(move || create_mailbox(&client, &account_id, "LateCancel"))
    };

    gate.wait_for_start();
    assert_eq!(mailbox_names(&server), vec!["LateCancel"]);

    cancel.cancel();
    let err = worker
        .join()
        .expect("worker panicked")
        .expect_err("cancelled while waiting for late answer");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(mailbox_names(&server), vec!["LateCancel"]);
}

#[test]
fn late_response_after_deadline_returns_transport_error_while_server_applied() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);
    let client = Arc::new(client);
    let gate = Arc::new(Gate::new());

    faults.on_next(
        "Mailbox/set",
        Fault::DelayResponse {
            gate: Arc::clone(&gate),
            outcome: LateOutcome::Timeout,
        },
    );

    let worker = {
        let client = Arc::clone(&client);
        let account_id = account_id.clone();
        thread::spawn(move || create_mailbox(&client, &account_id, "LateTimeout"))
    };

    gate.wait_for_start();
    assert_eq!(mailbox_names(&server), vec!["LateTimeout"]);
    gate.release();

    let err = worker
        .join()
        .expect("worker panicked")
        .expect_err("deadline expired before answer returned");
    assert!(matches!(err, Error::Transport(_)), "got {err:?}");
    assert_eq!(mailbox_names(&server), vec!["LateTimeout"]);
}

#[test]
fn truncate_response_cuts_body_after_server_applied() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next("Mailbox/set", Fault::TruncateResponse { keep_bytes: None });

    let err = create_mailbox(&client, &account_id, "CutInHalf")
        .expect_err("truncated JSON response fails parsing");
    assert!(matches!(err, Error::Json(_)), "got {err:?}");
    assert_eq!(mailbox_names(&server), vec!["CutInHalf"]);
}

#[test]
fn proxy_html_error_502_503_504_returns_http_without_problem_details() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next(
        "Mailbox/set",
        Fault::ProxyHtmlError {
            status: 503,
            forward_first: false,
        },
    );
    let err = create_mailbox(&client, &account_id, "NotForwarded")
        .expect_err("503 HTML proxy page fails");
    assert!(
        matches!(
            err,
            Error::Http {
                status: 503,
                problem: None
            }
        ),
        "got {err:?}"
    );
    assert!(mailbox_names(&server).is_empty());

    faults.on_next(
        "Mailbox/set",
        Fault::ProxyHtmlError {
            status: 504,
            forward_first: true,
        },
    );
    let err = create_mailbox(&client, &account_id, "ForwardedBefore504")
        .expect_err("504 gateway timeout after upstream write fails");
    assert!(
        matches!(
            err,
            Error::Http {
                status: 504,
                problem: None
            }
        ),
        "got {err:?}"
    );
    assert_eq!(mailbox_names(&server), vec!["ForwardedBefore504"]);

    faults.on_next(
        "Mailbox/get",
        Fault::ProxyHtmlError {
            status: 502,
            forward_first: false,
        },
    );
    let err = client
        .mailbox_get(&account_id)
        .expect_err("502 bad gateway fails");
    assert!(
        matches!(
            err,
            Error::Http {
                status: 502,
                problem: None
            }
        ),
        "got {err:?}"
    );
}

#[test]
fn rate_limit_429_with_retry_after_retries_idempotent_and_surfaces_on_set() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next(
        "Mailbox/get",
        Fault::RateLimit {
            retry_after: Some(Duration::ZERO),
            forward_first: false,
        },
    );
    client
        .mailbox_get(&account_id)
        .expect("idempotent Mailbox/get retries after 429 and succeeds");
    assert_eq!(faults.calls_seen("Mailbox/get"), 2);
    assert_eq!(count_method_calls(&server, "Mailbox/get"), 1);

    faults.on_next(
        "Mailbox/set",
        Fault::RateLimit {
            retry_after: Some(Duration::from_secs(7)),
            forward_first: false,
        },
    );
    let err = create_mailbox(&client, &account_id, "RateLimited")
        .expect_err("non-idempotent Mailbox/set does not retry on 429");
    assert!(err.is_rate_limited(), "got {err:?}");
    assert_eq!(err.rate_limit_retry_after(), Some(Duration::from_secs(7)));
    assert_eq!(count_method_calls(&server, "Mailbox/set"), 0);
}

#[test]
fn mock_fail_next_method_with_status_works_through_fault_transport() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    server.fail_next_method_with_status("Mailbox/get", 503);
    let err = client
        .mailbox_get(&account_id)
        .expect_err("mock one-shot 503 fails the call");
    assert!(
        matches!(err, Error::Http { status: 503, .. }),
        "got {err:?}"
    );
    assert_eq!(faults.calls_seen("Mailbox/get"), 1);

    client
        .mailbox_get(&account_id)
        .expect("following Mailbox/get succeeds");
}

#[test]
fn method_match_ignores_method_name_inside_argument_values() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (client, faults) = connect_with_faults(&server);

    faults.on_next("Email/get", Fault::DropRequest);

    create_mailbox(&client, &account_id, "Email/get")
        .expect("a mailbox named Email/get must not trigger an Email/get fault");
    assert_eq!(faults.faults_fired(), 0);

    let err = client
        .single_call(
            &[CAPABILITY_MAIL],
            "Email/get",
            &serde_json::json!({ "accountId": account_id, "ids": [] }),
        )
        .expect_err("real Email/get triggers the fault");
    assert!(matches!(err, Error::Transport(_)), "got {err:?}");
    assert_eq!(faults.faults_fired(), 1);
}

#[test]
fn websocket_upgrade_fault_close_before_response_falls_back_to_http() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    server.set_websocket_upgrade_fault(Some(WebSocketUpgradeFault::CloseBeforeResponse));

    let client = Client::builder()
        .use_websocket(true)
        .connect(server.origin(), Credentials::none())
        .expect("connect");

    client
        .mailbox_get(&account_id)
        .expect("falls back to HTTP when WebSocket upgrade closes before response");
    assert!(
        server.websocket_upgrade_attempts() >= 1,
        "client attempted a WebSocket upgrade"
    );
    assert_eq!(server.websocket_requests(), 0);
}

#[test]
fn websocket_upgrade_fault_http_status_and_drop_after_dispatch() {
    let server = MockServer::builder().with_websocket().start();
    let account_id = server.account_id();
    server.set_websocket_upgrade_fault(Some(WebSocketUpgradeFault::HttpStatus(503)));

    let fallback_client = Client::builder()
        .use_websocket(true)
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    fallback_client
        .mailbox_get(&account_id)
        .expect("HTTP fallback succeeds when upgrade returns 503");
    assert_eq!(server.websocket_requests(), 0);

    server.set_websocket_upgrade_fault(None);
    let ws_client = Client::builder()
        .use_websocket(true)
        .connect(server.origin(), Credentials::none())
        .expect("connect");
    ws_client
        .mailbox_get(&account_id)
        .expect("initial WebSocket request succeeds");
    assert_eq!(server.websocket_requests(), 1);

    server.drop_next_websocket_after_dispatch();
    let err = create_mailbox(&ws_client, &account_id, "DroppedOverWs")
        .expect_err("non-idempotent write surfaces error when WebSocket drops after dispatch");
    assert!(matches!(err, Error::Transport(_)), "got {err:?}");
    assert_eq!(mailbox_names(&server), vec!["DroppedOverWs"]);
}
