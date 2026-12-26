// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A send that fails after the server has the draft, and the next try.
//!
//! Evolution keeps the message in the Outbox and sends it again. The next try
//! must send the draft of the first one and leave no second copy in Drafts.
//! It must never send a draft with a different text.

use jmap_client::{Client, Credentials};
use jmap_mail::transport::JmapTransport;
use jmap_mail_sync::{MailSync, Outgoing};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::mail::{Envelope, EnvelopeAddress, role};
use jmap_test_support::{Fault, FaultHandle, FaultTransport};

const MESSAGE: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <send-again-1@example.com>\r\n\
Subject: Lunch?\r\n\
\r\n\
One o'clock at the usual place.\r\n";

/// The size and the `Message-ID` of [`MESSAGE`], with a different text.
const OLDER_TEXT: &[u8] = b"From: Alice <alice@example.com>\r\n\
To: Bob <bob@example.com>\r\n\
Message-ID: <send-again-1@example.com>\r\n\
Subject: Lunch?\r\n\
\r\n\
Two o'clock at the usual place.\r\n";

fn envelope() -> Envelope {
    Envelope::new(
        EnvelopeAddress::new("alice@example.com"),
        [EnvelopeAddress::new("bob@example.com")],
    )
}

struct Setup {
    server: MockServer,
    drafts: Id,
    sent: Id,
    identity: Id,
    transport: Box<JmapTransport>,
    faults: FaultHandle,
}

impl Setup {
    fn new() -> Self {
        let server = MockServer::builder().start();
        let (drafts, sent, identity) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            (
                account.seed_mailbox("Drafts", Some(role::DRAFTS)),
                account.seed_mailbox("Sent", Some(role::SENT)),
                account.seed_identity("Alice", "alice@example.com"),
            )
        };
        let faulty = FaultTransport::new();
        let faults = faulty.handle();
        let client = Client::builder()
            .transport(faulty)
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let transport = JmapTransport::detached();
        transport.install_connection(MailSync::new(client, server.account_id()));
        Self {
            server,
            drafts,
            sent,
            identity,
            transport,
            faults,
        }
    }

    fn send(&self) -> bool {
        self.transport
            .send_message(MESSAGE.to_vec(), envelope(), None)
            .is_ok()
    }

    /// Puts `source` into Drafts, as a send that stops before the submission.
    fn stage(&self, source: &[u8]) -> Id {
        let client = Client::connect(self.server.origin(), Credentials::none()).expect("connected");
        MailSync::new(client, self.server.account_id())
            .stage_outgoing_message(&Outgoing {
                source: source.to_vec(),
                identity: self.identity.clone(),
                envelope: Some(envelope()),
                staging: self.drafts.clone(),
                destination: Some(self.sent.clone()),
            })
            .expect("staged")
    }

    fn sources_in(&self, mailbox: &Id) -> Vec<Vec<u8>> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        account
            .emails
            .iter()
            .filter(|(_, email)| {
                let mailboxes = email.mailbox_ids.as_ref();
                mailboxes.is_some_and(|ids| ids.get(mailbox) == Some(&true))
            })
            .map(|(_, email)| account.blobs[email.blob_id.as_ref().unwrap()].data.clone())
            .collect()
    }

    fn submissions(&self) -> usize {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        account.submissions.iter().count()
    }

    /// One message went out, with the text of the user, and is in Sent only.
    fn assert_sent_one_time(&self, label: &str) {
        assert_eq!(self.submissions(), 1, "{label}: submissions");
        assert_eq!(self.sources_in(&self.sent), [MESSAGE], "{label}: Sent");
        assert!(self.sources_in(&self.drafts).is_empty(), "{label}: Drafts");
    }
}

#[test]
fn the_next_try_sends_the_draft_of_the_first_one() {
    let page = |forward_first| Fault::ProxyHtmlError {
        status: 503,
        forward_first,
    };
    for (label, method, fault) in [
        ("a lost import answer", "Email/import", Fault::DropResponse),
        ("a proxy page for the import", "Email/import", page(true)),
        (
            "a lost submission",
            "EmailSubmission/set",
            Fault::DropRequest,
        ),
        ("a refused submission", "EmailSubmission/set", page(false)),
    ] {
        let setup = Setup::new();
        setup.faults.on_next(method, fault);
        assert!(!setup.send(), "{label}: the first try fails");
        assert_eq!(setup.sources_in(&setup.drafts), [MESSAGE], "{label}");

        assert!(setup.send(), "{label}: the next try");

        setup.assert_sent_one_time(label);
    }
}

#[test]
fn a_draft_with_a_different_text_does_not_go_out() {
    let setup = Setup::new();
    setup.stage(OLDER_TEXT);

    assert!(setup.send());

    assert_eq!(setup.sources_in(&setup.sent), [MESSAGE]);
    assert_eq!(setup.sources_in(&setup.drafts), [OLDER_TEXT]);
}

/// Without `$draft` the message is not one of an unfinished send.
#[test]
fn a_message_that_is_no_draft_stays_in_drafts() {
    let setup = Setup::new();
    let uid = setup.stage(MESSAGE);
    {
        let state = setup.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&setup.server.account_id()).unwrap();
        let email = account.emails.get_mut(&uid).unwrap();
        email.keywords.as_mut().unwrap().remove("$draft");
    }

    assert!(setup.send());

    assert_eq!(setup.sources_in(&setup.sent), [MESSAGE]);
    assert_eq!(setup.sources_in(&setup.drafts), [MESSAGE]);
}

/// A draft that the server cannot give must not stop the send for good.
#[test]
fn a_draft_that_does_not_read_does_not_stop_the_send() {
    let setup = Setup::new();
    let uid = setup.stage(MESSAGE);
    {
        let state = setup.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&setup.server.account_id()).unwrap();
        account.emails.get_mut(&uid).unwrap().blob_id = Some(Id::new("gone"));
    }

    assert!(setup.send());

    assert_eq!(setup.submissions(), 1);
    assert_eq!(setup.sources_in(&setup.sent), [MESSAGE]);
}
