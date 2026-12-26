// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Structured tracing tests for `jmap-mail`.
//!
//! Each test asserts structured fields in `tracing` events for store and transport operations.
//! Covered operations: folder listing, message listing, change diffs, message fetch, keyword
//! updates, filing, expunging, import, subscriptions, folder management (create, delete, rename),
//! sending, and service lifecycle.

use eds_sys::CAMEL_STORE_FOLDER_INFO_REFRESH;
use jmap_client::{Client, Credentials};
use jmap_mail::store::JmapStore;
use jmap_mail::transport::JmapTransport;
use jmap_mail_sync::{Filing, FolderInfo, KeywordChange, Keywords, MailSync};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{Envelope, EnvelopeAddress, role};
use jmap_tracing_capture::{capture, has};
use tracing::Level;

struct Fixture {
    server: MockServer,
    inbox_id: Id,
    account_id: Id,
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let inbox_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.accounts.get_mut(&account_id).unwrap();
            account.seed_mailbox("Inbox", Some(role::INBOX))
        };
        Self {
            server,
            inbox_id,
            account_id,
        }
    }

    fn sync(&self) -> MailSync {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        MailSync::new(client, self.account_id.clone())
    }

    fn store(&self) -> Box<JmapStore> {
        let store = JmapStore::detached();
        store.store_connection(self.sync());
        store
    }

    fn transport(&self) -> Box<JmapTransport> {
        let transport = JmapTransport::detached();
        transport.install_connection(self.sync());
        transport
    }
}

#[test]
fn store_connection_lifecycle_traces_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let store = JmapStore::detached();

    let sync = capture(|| fixture.sync()).0;
    let (_, logs) = capture(|| {
        store.store_connection(sync);
    });
    assert!(
        logs.iter().any(|(l, n, v)| *l == Level::DEBUG
            && n == "message"
            && v == "storing mail connection in store"),
        "expected connection store event, got {logs:?}"
    );

    let (_, logs) = capture(|| {
        let dropped = store.drop_connection();
        assert!(dropped);
    });
    assert!(
        has(&logs, Level::DEBUG, "dropped", "true"),
        "expected dropped=true field, got {logs:?}"
    );
}

#[test]
fn folders_traces_structured_fields_on_success() {
    let fixture = capture(Fixture::start).0;
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let tree = store
            .folders(CAMEL_STORE_FOLDER_INFO_REFRESH)
            .expect("folders");
        assert!(!tree.is_empty());
    });

    assert!(
        has(
            &logs,
            Level::DEBUG,
            "flags",
            &CAMEL_STORE_FOLDER_INFO_REFRESH.to_string()
        ),
        "expected flags field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "state"),
        "expected state field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "count"),
        "expected count field, got {logs:?}"
    );
}

#[test]
fn messages_and_messages_since_trace_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let (state, messages) = store.messages(&fixture.inbox_id, None).expect("messages");
        assert!(messages.is_empty());

        let _update = store
            .messages_since(&fixture.inbox_id, None, &state, 0)
            .expect("messages_since");
    });

    assert!(
        has(&logs, Level::DEBUG, "mailbox_id", fixture.inbox_id.as_str()),
        "expected mailbox_id field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "state"),
        "expected state field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "since"),
        "expected since field, got {logs:?}"
    );
}

#[test]
fn message_source_and_keywords_trace_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let message_uid = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.accounts.get_mut(&fixture.account_id).unwrap();
        account.seed_email(EmailSeed::new(
            fixture.inbox_id.clone(),
            ("Alice", "alice@example.com"),
            "Test",
            "body",
            "2026-01-01T09:00:00Z",
        ))
    };
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let source = store
            .message_source(&message_uid, None, None)
            .expect("message_source");
        assert!(!source.is_empty());

        let before = Keywords::default();
        let after = Keywords::from_iter(["$seen".to_string()]);
        let change = KeywordChange::between(&before, &after);
        store
            .set_keywords(&message_uid, &change, None)
            .expect("set_keywords");
    });

    assert!(
        has(&logs, Level::DEBUG, "uid", message_uid.as_str()),
        "expected uid field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "size"),
        "expected size field, got {logs:?}"
    );
}

#[test]
fn file_and_expunge_message_trace_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let archive_id = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.accounts.get_mut(&fixture.account_id).unwrap();
        account.seed_mailbox("Archive", Some(role::ARCHIVE))
    };
    let message_uid = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.accounts.get_mut(&fixture.account_id).unwrap();
        account.seed_email(EmailSeed::new(
            fixture.inbox_id.clone(),
            ("Bob", "bob@example.com"),
            "Move me",
            "body",
            "2026-01-01T09:00:00Z",
        ))
    };
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let filing = Filing::moved(fixture.inbox_id.clone(), archive_id.clone());
        store
            .file_message(&message_uid, None, &filing)
            .expect("file_message");

        store
            .expunge_message(&message_uid, &archive_id, None)
            .expect("expunge_message");
    });

    assert!(
        has(&logs, Level::DEBUG, "uid", message_uid.as_str()),
        "expected uid field, got {logs:?}"
    );
    assert!(
        has(&logs, Level::DEBUG, "mailbox_id", archive_id.as_str()),
        "expected mailbox_id field, got {logs:?}"
    );
}

#[test]
fn import_message_and_subscription_trace_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let raw = b"From: me@example.com\r\nTo: you@example.com\r\nSubject: Import\r\n\r\nImported body\r\n".to_vec();
        let uid = store
            .import_message(&fixture.inbox_id, None, raw, &Keywords::default(), None)
            .expect("import_message");
        assert!(!uid.as_str().is_empty());

        store
            .set_subscribed(&fixture.inbox_id, None, true)
            .expect("set_subscribed");
    });

    assert!(
        has(&logs, Level::DEBUG, "mailbox_id", fixture.inbox_id.as_str()),
        "expected mailbox_id field, got {logs:?}"
    );
    assert!(
        has(&logs, Level::DEBUG, "subscribed", "true"),
        "expected subscribed=true field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "uid"),
        "expected uid field, got {logs:?}"
    );
}

#[test]
fn folder_management_traces_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let store = fixture.store();

    let (created_id, created_path) = {
        let mut id = Id::from("");
        let mut path = String::new();
        let (_, logs) = capture(|| {
            let created = store
                .create_folder(None, "Projects")
                .expect("create_folder");
            id = created.id;
            path = created.path;
        });

        assert!(
            has(&logs, Level::DEBUG, "name", "Projects"),
            "expected name=Projects field, got {logs:?}"
        );
        assert!(
            has(&logs, Level::DEBUG, "folder_id", id.as_str()),
            "expected folder_id field, got {logs:?}"
        );
        (id, path)
    };

    let folder_info = FolderInfo {
        id: created_id.clone(),
        path: created_path,
        display_name: "Projects".to_string(),
        role: None,
        total: 0,
        unread: 0,
        subscribed: false,
        may_add_items: None,
        may_remove_items: None,
        may_set_seen: None,
        may_set_keywords: None,
        may_share: None,
        account_id: None,
        children: Vec::new(),
    };

    let (_, logs) = capture(|| {
        let renamed = store
            .rename_folder(&folder_info, None, "Archived Projects")
            .expect("rename_folder");
        assert_eq!(renamed.display_name, "Archived Projects");

        store
            .delete_folder(&created_id, None)
            .expect("delete_folder");
    });

    assert!(
        has(&logs, Level::DEBUG, "mailbox_id", created_id.as_str()),
        "expected mailbox_id field, got {logs:?}"
    );
    assert!(
        has(&logs, Level::DEBUG, "name", "Archived Projects"),
        "expected name field, got {logs:?}"
    );
}

#[test]
fn transport_send_message_traces_structured_fields() {
    let fixture = capture(Fixture::start).0;
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.accounts.get_mut(&fixture.account_id).unwrap();
        account.seed_mailbox("Drafts", Some(role::DRAFTS));
        account.seed_mailbox("Sent", Some(role::SENT));
        account.seed_identity("Alice", "alice@example.com");
    }
    let transport = fixture.transport();

    let raw = b"From: Alice <alice@example.com>\r\nTo: Bob <bob@example.com>\r\nSubject: Hi\r\n\r\nSent body\r\n".to_vec();
    let envelope = Envelope::new(
        EnvelopeAddress::new("alice@example.com"),
        [EnvelopeAddress::new("bob@example.com")],
    );

    let (_, logs) = capture(|| {
        let sent = transport
            .send_message(raw, envelope, None)
            .expect("send_message");
        assert!(!sent.uid.as_str().is_empty());
    });

    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "size"),
        "expected size field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "uid"),
        "expected uid field, got {logs:?}"
    );
    assert!(
        has(&logs, Level::DEBUG, "saved", "true"),
        "expected saved=true field, got {logs:?}"
    );
}

#[test]
fn store_operations_error_paths_trace_structured_fields() {
    let fixture = capture(Fixture::start).0;
    let store = fixture.store();

    let (_, logs) = capture(|| {
        let _ = store.set_subscribed(&Id::from("nonexistent_mailbox"), None, true);
    });

    assert!(
        has(&logs, Level::DEBUG, "mailbox_id", "nonexistent_mailbox"),
        "expected mailbox_id field, got {logs:?}"
    );
    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "failure"),
        "expected failure field, got {logs:?}"
    );
}

#[test]
fn send_message_identity_error_traces_failure_field() {
    let fixture = capture(Fixture::start).0;
    let transport = fixture.transport();

    let raw = b"From: Unknown <unknown@example.com>\r\nTo: Bob <bob@example.com>\r\n\r\nBody\r\n"
        .to_vec();
    let envelope = Envelope::new(
        EnvelopeAddress::new("unknown@example.com"),
        [EnvelopeAddress::new("bob@example.com")],
    );

    let (_, logs) = capture(|| {
        let result = transport.send_message(raw, envelope, None);
        assert!(result.is_err());
    });

    assert!(
        logs.iter()
            .any(|(l, n, _)| *l == Level::DEBUG && n == "failure"),
        "expected failure field, got {logs:?}"
    );
}
