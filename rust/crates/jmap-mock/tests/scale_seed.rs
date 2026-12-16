// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use jmap_mock::{MockServer, ScaleSeedOptions};
use jmap_proto::mail::role;

#[test]
fn mock_server_scale_seed_builder() {
    let opts = ScaleSeedOptions {
        mails: 30,
        mailboxes: 12,
        contacts: 15,
        events: 10,
    };
    let server = MockServer::builder().scale_seed(opts).start();

    let state = server.state();
    let state = state.lock().expect("state lock");
    let account = state.account(&server.account_id()).expect("account exists");

    // Mailboxes
    assert_eq!(account.mailboxes.len(), 12);
    let mut roles = Vec::new();
    for (_, mbox) in account.mailboxes.iter() {
        if let Some(ref r) = mbox.role {
            roles.push(r.as_str());
        }
    }
    assert!(roles.contains(&role::INBOX));
    assert!(roles.contains(&role::SENT));
    assert!(roles.contains(&role::DRAFTS));

    // Contacts
    assert_eq!(account.contact_cards.len(), 15);
    for (_, card) in account.contact_cards.iter() {
        assert!(card.name.is_some());
        assert!(card.emails.is_some());
        assert!(card.phones.is_some());
        assert!(card.titles.is_some());
        assert!(card.organizations.is_some());
        assert!(card.address_book_ids.is_some());
    }

    // Events
    assert_eq!(account.calendar_events.len(), 10);
    let mut has_rrule = false;
    let mut has_override = false;
    for (_, ev) in account.calendar_events.iter() {
        assert!(ev.title.is_some());
        assert!(ev.start.is_some());
        assert!(ev.duration.is_some());
        if ev.recurrence_rule.is_some() {
            has_rrule = true;
        }
        if ev.recurrence_overrides.is_some() {
            has_override = true;
        }
    }
    assert!(has_rrule, "expected some events with recurrence_rule");
    assert!(
        has_override,
        "expected some events with recurrence_overrides"
    );

    // Emails
    assert_eq!(account.emails.len(), 30);
    let mut has_html = false;
    let mut has_attachment = false;
    for (_, email) in account.emails.iter() {
        assert!(email.subject.is_some());
        assert!(email.mailbox_ids.is_some());
        assert!(email.thread_id.is_some());
        if let Some(true) = email.has_attachment {
            has_attachment = true;
        }
        if let Some(ref blob_id) = email.blob_id
            && let Some(blob) = account.blobs.get(blob_id)
            && let Ok(s) = std::str::from_utf8(&blob.data)
            && s.contains("Content-Type: text/html")
        {
            has_html = true;
        }
    }
    assert!(has_html, "expected some HTML emails");
    assert!(has_attachment, "expected some emails with attachments");

    // Threads: multiple emails share thread_id
    let mut multi_email_thread = false;
    for (_, thread) in account.threads.iter() {
        if thread.email_ids.len() > 1 {
            multi_email_thread = true;
            break;
        }
    }
    assert!(multi_email_thread, "expected threads with multiple emails");
}

#[test]
fn mock_server_with_default_scale_seed() {
    let server = MockServer::builder().with_scale_seed().start();

    let state = server.state();
    let state = state.lock().expect("state lock");
    let account = state.account(&server.account_id()).expect("account exists");

    assert_eq!(account.mailboxes.len(), 20);
    assert_eq!(account.contact_cards.len(), 50);
    assert_eq!(account.calendar_events.len(), 25);
    assert_eq!(account.emails.len(), 100);
}

#[test]
fn client_reads_scale_seeded_data() {
    let opts = ScaleSeedOptions {
        mails: 20,
        mailboxes: 8,
        contacts: 10,
        events: 10,
    };
    let server = MockServer::builder().scale_seed(opts).start();

    let client = jmap_client::Client::connect(server.origin(), jmap_client::Credentials::none())
        .expect("connect");
    let mail_account = client
        .primary_account(jmap_proto::session::CAPABILITY_MAIL)
        .expect("primary mail account");

    let mailboxes = client.mailbox_get(&mail_account).expect("mailbox_get");
    assert_eq!(mailboxes.list.len(), 8);

    let emails = client
        .email_query_every_id(
            &mail_account,
            jmap_proto::mail::EmailQueryFilter::default(),
            None,
        )
        .expect("email_query_every_id");
    assert_eq!(emails.len(), 20);
}
