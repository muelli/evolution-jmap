// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request methods of `JmapStore` with no connection and with a 401.

use jmap_client::{Client, Credentials};
use jmap_mail::connect::StoreError;
use jmap_mail::store::JmapStore;
use jmap_mail_sync::{Filing, FolderInfo, KeywordChange, Keywords, MailSync, OtherAccount};
use jmap_mock::MockServer;
use jmap_proto::mail::EmailQueryFilter;
use jmap_proto::methods::Filter;
use jmap_proto::{Id, State};
use jmap_tracing_capture::capture;

const TOKEN: &str = "token-of-the-connection";
const SOURCE: &[u8] = b"Subject: x\r\n\r\nx\r\n";

/// One request method of the store, and the error it gave.
type Call<'a> = (&'static str, Box<dyn Fn() -> Option<StoreError> + 'a>);

fn call<'a>(name: &'static str, run: impl Fn() -> Option<StoreError> + 'a) -> Call<'a> {
    (name, Box::new(run))
}

fn mailbox() -> Id {
    Id::new("M1")
}

fn uid() -> Id {
    Id::new("E1")
}

fn folder() -> FolderInfo {
    FolderInfo {
        id: mailbox(),
        path: "Projects".to_owned(),
        display_name: "Projects".to_owned(),
        role: None,
        total: 0,
        unread: 0,
        subscribed: false,
        may_add_items: None,
        may_set_seen: None,
        may_set_keywords: None,
        may_share: None,
        account_id: None,
        children: Vec::new(),
    }
}

/// Each request method of `store`.
fn calls(store: &JmapStore) -> Vec<Call<'_>> {
    let seen = || Keywords::from_iter(["$seen".to_owned()]);
    let change = move || KeywordChange::between(&Keywords::default(), &seen());
    let filing = || Filing::moved(mailbox(), Id::new("M2"));
    let other = move || filing().into_other_account(OtherAccount::Shared(Id::new("A2")));
    let filter = || Filter::condition(EmailQueryFilter::default().subject("Invoice"));
    let keywords = Keywords::default;
    vec![
        call("messages", move || store.messages(&mailbox(), None).err()),
        call("messages_since", move || {
            let since = State::new("s1");
            store.messages_since(&mailbox(), None, &since, 0).err()
        }),
        call("quotas", move || store.quotas().err()),
        call("message_source", move || {
            store.message_source(&uid(), None, None).err()
        }),
        call("set_keywords", move || {
            store.set_keywords(&uid(), &change(), None).err()
        }),
        call("file_message", move || {
            store.file_message(&uid(), None, &filing()).err()
        }),
        call("transfer_between_accounts", move || {
            store
                .transfer_between_accounts(&uid(), None, &other())
                .err()
        }),
        call("search", move || {
            store.search(&mailbox(), None, filter()).err()
        }),
        call("trash_message", move || {
            let trash = Id::new("M2");
            store.trash_message(&uid(), &mailbox(), &trash, None).err()
        }),
        call("expunge_message", move || {
            store.expunge_message(&uid(), &mailbox(), None).err()
        }),
        call("import_message", move || {
            let source = SOURCE.to_vec();
            store
                .import_message(&mailbox(), None, source, &keywords(), None)
                .err()
        }),
        call("import_queued_message", move || {
            let source = SOURCE.to_vec();
            store
                .import_queued_message(&mailbox(), None, source, &keywords(), None)
                .err()
        }),
        call("set_subscribed", move || {
            store.set_subscribed(&mailbox(), None, true).err()
        }),
        call("create_folder", move || {
            store.create_folder(None, "New").err()
        }),
        call("delete_folder", move || {
            store.delete_folder(&mailbox(), None).err()
        }),
        call("rename_folder", move || {
            store.rename_folder(&folder(), None, "Renamed").err()
        }),
    ]
}

/// With no connection, each request method fails with `Disconnected` and
/// logs nothing.
#[test]
fn each_request_of_a_store_with_no_connection_is_disconnected_and_logs_nothing() {
    let store = JmapStore::detached();
    let mut wrong = Vec::new();
    for (name, run) in calls(&store) {
        let (error, logs) = capture(run);
        if !matches!(error, Some(StoreError::Disconnected)) || !logs.is_empty() {
            wrong.push(format!("{name}: {error:?} {logs:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The token goes stale. A store with no `CamelService` cannot get a new
/// token, so each request method gets one 401 and fails.
#[test]
fn each_request_with_a_stale_token_fails_after_one_401() {
    let server = MockServer::builder().bearer_token(TOKEN).start();
    let client = Client::connect(server.origin(), Credentials::bearer(TOKEN)).unwrap();
    let store = JmapStore::detached();
    store.store_connection(MailSync::new(client, server.account_id()));
    server.expire_bearer_token_after(0);

    let mut wrong = Vec::new();
    for (name, run) in calls(&store) {
        let before = server.unauthorized_responses();
        let error = run();
        let refused = server.unauthorized_responses() - before;
        let failed = error.is_some() && !matches!(error, Some(StoreError::Disconnected));
        if !failed || refused != 1 {
            wrong.push(format!("{name}: {refused} 401s, {error:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
