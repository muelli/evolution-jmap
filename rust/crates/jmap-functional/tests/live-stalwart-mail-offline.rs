// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Does a move queued while offline survive a restart and land on a real JMAP
//! server, not only on `jmap-mock`?
//!
//! `rust/crates/jmap-functional/tests/mail-offline-move-restart.rs` answers
//! this against the mock. This file runs the same `restart-prime`/
//! `restart-second` pair against a real Stalwart, through
//! `tests/functional/mail-live-client.c`'s `offline-move-restart-prime`/
//! `offline-move-restart-second` phases, the same way
//! `live-stalwart-mail.rs` runs its phases against a real server instead of
//! the mock.
//!
//! A separate file, and so a separate `cargo test` binary and its own
//! `cmake/Functional.cmake` registration, for the reason
//! `mail-offline-move-restart.rs` gives.
//!
//! ## How to run it
//!
//! Use the same environment as `live-stalwart-mail.rs` (see
//! `docs/manual-test-live-server.md`): a throwaway `stw seed` account, then
//!
//! ```console
//! $ cargo test -p jmap-functional --test live-stalwart-mail-offline -- --ignored
//! ```
//!
//! When `JMAP_LIVE_SERVER_WRITE_USER`/`_PASSWORD` are not set, the test skips
//! and does not fail.

use std::env;

use jmap_client::{Client, Credentials};
use jmap_functional::{
    Keyfile, Session, SourceKind, observations, required_path, spawn_loopback_proxy,
};
use jmap_proto::mail::EmailQueryFilter;
use jmap_proto::session::CAPABILITY_MAIL;
use jmap_test_support::unique_suffix;

/// `(origin, user, password)`, or `None` to skip. A copy of the function of
/// the same name in `live-stalwart-mail.rs`.
fn live_server_params() -> Option<(String, String, String)> {
    let user = env::var("JMAP_LIVE_SERVER_WRITE_USER").ok()?;
    let password = env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD")
        .expect("JMAP_LIVE_SERVER_WRITE_USER is set but JMAP_LIVE_SERVER_WRITE_PASSWORD is not");
    let origin = env::var("JMAP_LIVE_SERVER_URL")
        .expect("set JMAP_LIVE_SERVER_URL alongside JMAP_LIVE_SERVER_WRITE_USER");
    Some((origin, user, password))
}

/// The keyfile of `mail.rs`, with a real `User=`. A copy of the function of
/// the same name in `live-stalwart-mail.rs`.
fn keyfile(port: u16, user: &str) -> String {
    Keyfile::new(SourceKind::MailAccount, port)
        .display_name("JMAP functional live-Stalwart mail offline test")
        .user(user)
        .to_string()
}

/// Runs the client twice against the same session directory, the live
/// equivalent of `mail-offline-move-restart.rs`'s own pair. The first run
/// (`offline-move-restart-prime`) connects normally, appends a message, goes
/// offline and moves it into Trash: `transfer_messages_to_sync`'s offline
/// queue must queue the move, not fail, even against the real
/// provider and a real `CamelStore`. The second
/// (`offline-move-restart-second`) starts a fresh process, with neither
/// folder reopened, reads Trash from disk, then goes online and
/// synchronizes Inbox directly: the queued move must land on the real
/// server.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_queued_move_made_offline_survives_a_restart_and_lands_on_the_real_server() {
    let Some((origin, user, password)) = live_server_params() else {
        eprintln!(
            "JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the real-server offline leg"
        );
        return;
    };

    let client = required_path("JMAP_FUNCTIONAL_MAIL_LIVE_CLIENT");
    let module = required_path("JMAP_FUNCTIONAL_MAIL_MODULE");
    let urls = required_path("JMAP_FUNCTIONAL_MAIL_URLS");

    let authority = origin
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let port = spawn_loopback_proxy(authority.to_owned());

    let mut session = Session::new(concat!(
        env!("CARGO_TARGET_TMPDIR"),
        "/live-stalwart-mail-offline"
    ));
    session.write_source("jmap-functional", &keyfile(port, &user));
    session.set_variable("JMAP_FUNCTIONAL_STORE_PASSWORD", &password);
    // The session document gives the configured `apiUrl`, not the proxy
    // address. See the comment on this line in `live-stalwart-book.rs`.
    session.set_variable("JMAP_LIVE_SERVER_REBASE_URLS", "1");
    session.stage_camel_provider(&module, &urls);

    let subject = format!("agent-fnoffline-{:x}", unique_suffix() & 0xffff_ffff_ffff);

    let prime_output = session.run(
        &client,
        &["jmap-functional", &subject, "offline-move-restart-prime"],
    );
    let prime_stdout = String::from_utf8_lossy(&prime_output.stdout);
    let prime_stderr = String::from_utf8_lossy(&prime_output.stderr);
    let prime_report =
        format!("--- client stdout ---\n{prime_stdout}--- client stderr ---\n{prime_stderr}");
    let prime_seen = observations(&prime_stdout);

    assert!(
        prime_output.status.success(),
        "the priming run failed against the real server with {}\n{prime_report}",
        prime_output.status
    );
    assert_eq!(
        prime_seen.get("went-offline"),
        Some(&"1"),
        "the store never reported going offline\n{prime_report}"
    );
    assert_eq!(
        prime_seen.get("offline-move-restart-queued"),
        Some(&"1"),
        "moving a message into Trash while offline should queue it, not fail\n{prime_report}"
    );

    let restart_output = session.run(
        &client,
        &["jmap-functional", &subject, "offline-move-restart-second"],
    );
    let restart_stdout = String::from_utf8_lossy(&restart_output.stdout);
    let restart_stderr = String::from_utf8_lossy(&restart_output.stderr);
    let restart_report =
        format!("--- client stdout ---\n{restart_stdout}--- client stderr ---\n{restart_stderr}");
    let restart_seen = observations(&restart_stdout);

    assert!(
        restart_output.status.success(),
        "the restarted run failed against the real server with {}\n{restart_report}",
        restart_output.status
    );
    assert_eq!(
        restart_seen.get("went-online"),
        Some(&"1"),
        "the restarted process never reported going online\n{restart_report}"
    );
    assert_eq!(
        restart_seen.get("inbox-synchronized-after-reopen"),
        Some(&"1"),
        "the restarted process never synchronized Inbox directly\n{restart_report}"
    );

    // The main check: the queued move reached the server. The folders of the
    // client cannot show this, because Trash has a row for a queued move too.
    let server = Client::builder()
        .rebase_urls_to_origin(true)
        .connect(&origin, Credentials::basic(&user, &password))
        .expect("the session document");
    let account = server
        .primary_account(CAPABILITY_MAIL)
        .expect("an account with mail");
    let trash = server
        .mailbox_get(&account)
        .expect("Mailbox/get failed")
        .list
        .into_iter()
        .find(|mailbox| mailbox.role.as_deref() == Some("trash"))
        .and_then(|mailbox| mailbox.id)
        .expect("the account has a Trash");
    let ids = server
        .email_query_every_id(
            &account,
            EmailQueryFilter::default().subject(&subject),
            None,
        )
        .expect("Email/query failed");
    let mails = server
        .email_get(&account, &ids, Some(&["id", "subject", "mailboxIds"]))
        .expect("Email/get failed");
    let folders: Vec<_> = mails
        .iter()
        .filter(|mail| mail.subject.as_deref() == Some(subject.as_str()))
        .map(|mail| {
            mail.mailbox_ids
                .iter()
                .flat_map(|ids| ids.keys())
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(
        folders,
        [vec![&trash]],
        "the queued move never reached Trash on the real server\n{restart_report}"
    );
}
