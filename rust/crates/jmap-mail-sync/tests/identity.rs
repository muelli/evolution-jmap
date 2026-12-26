// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The selection of the identity for an outgoing message, against a mock
//! server.
//!
//! [`Outgoing`](jmap_mail_sync::Outgoing) takes an identity id. Camel gives the
//! transport an address, and the server needs an id: this lookup connects the
//! two. RFC 8621 §7 makes the server check `From` against the identity, so a
//! wrong match causes a refusal. The important case is an account with
//! several addresses, where the message must use the correct one.

use jmap_mail_sync::identity::{Choice, Sender};
use jmap_mail_sync::{MailSync, SyncError};
use jmap_proto::Id;
use jmap_proto::mail::Identity;

mod common;
use common::Fixture;

impl Fixture {
    /// Seed an identity without an `id`, which violates RFC 8620 §5.1 in the
    /// `Identity/get` answer.
    fn seed_identity_without_id(&self, email: &str) -> Id {
        let state = self.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&self.account_id).unwrap();
        let id = account.identities.alloc_id();
        let mut identity = Identity::default();
        identity.email = email.to_owned();
        account.identities.seed_with_id(id.clone(), identity);
        id
    }
}

/// The identity that covers `address`, or `None`.
fn covering(sync: &MailSync, address: &str) -> Option<Id> {
    let sender = sync.sender_for(address, None).expect("an identity to try");
    assert_eq!(sender.mail_from, address, "the sender address changed");
    sender.matched.then_some(sender.identity)
}

#[test]
fn the_address_the_message_is_sent_from_picks_the_identity_that_has_it() {
    let fixture = Fixture::start();
    let work = fixture.seed_identity("Alice at work", "alice@example.com");
    let home = fixture.seed_identity("Alice at home", "alice@example.net");

    // The usual case: the user selects an address in the composer, and Camel
    // gives it to the transport as the envelope sender. The submission must
    // name the identity for that address, not the first identity.
    assert_eq!(
        covering(&fixture.sync(), "alice@example.net").unwrap(),
        home
    );
    assert_eq!(
        covering(&fixture.sync(), "alice@example.com").unwrap(),
        work
    );
}

#[test]
fn an_address_that_no_identity_covers_is_left_to_the_server() {
    let fixture = Fixture::start();
    let alice = fixture.seed_identity("Alice", "alice@example.com");
    fixture.seed_identity("Carol", "carol@example.com");

    // The server can permit an address that no identity names. The address does
    // not change, because the user did not choose a different one.
    assert_eq!(
        fixture.sync().sender_for("bob@example.com", None).unwrap(),
        Sender {
            identity: alice,
            mail_from: "bob@example.com".to_owned(),
            matched: false,
        }
    );
}

fn carol_for(address: &str) -> Choice {
    Choice {
        address: address.to_owned(),
        identity: "Carol@example.com".to_owned(),
    }
}

#[test]
fn a_chosen_identity_gives_its_own_address_as_the_envelope_sender() {
    let fixture = Fixture::start();
    fixture.seed_identity("Alice", "alice@example.com");
    let carol = fixture.seed_identity("Carol", "carol@example.com");

    assert_eq!(
        fixture
            .sync()
            .sender_for("bob@example.com", Some(&carol_for("bob@example.com")))
            .unwrap(),
        Sender {
            identity: carol,
            mail_from: "carol@example.com".to_owned(),
            matched: false,
        }
    );
}

#[test]
fn a_choice_for_another_address_or_a_removed_identity_changes_nothing() {
    let fixture = Fixture::start();
    let alice = fixture.seed_identity("Alice", "alice@example.com");
    let unchanged = Sender {
        identity: alice.clone(),
        mail_from: "bob@example.com".to_owned(),
        matched: false,
    };

    // No identity has the address of Carol.
    let removed = carol_for("bob@example.com");
    assert_eq!(
        fixture
            .sync()
            .sender_for("bob@example.com", Some(&removed))
            .unwrap(),
        unchanged
    );

    fixture.seed_identity("Carol", "carol@example.com");
    let other = carol_for("dave@example.com");
    assert_eq!(
        fixture
            .sync()
            .sender_for("bob@example.com", Some(&other))
            .unwrap(),
        unchanged
    );
}

#[test]
fn an_identity_that_covers_the_address_wins_over_a_choice() {
    let fixture = Fixture::start();
    fixture.seed_identity("Carol", "carol@example.com");
    let bob = fixture.seed_identity("Bob", "bob@example.com");

    assert_eq!(
        fixture
            .sync()
            .sender_for("bob@example.com", Some(&carol_for("bob@example.com")))
            .unwrap(),
        Sender {
            identity: bob,
            mail_from: "bob@example.com".to_owned(),
            matched: true,
        }
    );
}

#[test]
fn an_account_with_no_identities_at_all_is_refused() {
    let fixture = Fixture::start();

    assert!(matches!(
        fixture.sync().sender_for("alice@example.com", None),
        Err(SyncError::NoIdentity)
    ));
}

#[test]
fn a_wildcard_identity_covers_any_address_in_its_domain() {
    let fixture = Fixture::start();
    let any = fixture.seed_identity("Example", "*@example.com");

    // RFC 8621 §6: a local part of only `*` permits any address in that domain.
    // Servers that host a domain often publish one such identity. A comparison
    // of the full string prevents all sends from such an account.
    assert_eq!(covering(&fixture.sync(), "alice@example.com").unwrap(), any);
    assert_eq!(covering(&fixture.sync(), "bob@example.com").unwrap(), any);
}

#[test]
fn a_wildcard_identity_covers_only_its_own_domain() {
    let fixture = Fixture::start();
    fixture.seed_identity("Example", "*@example.com");

    assert_eq!(covering(&fixture.sync(), "alice@example.net"), None);
    // A domain that only ends with the same text is a different domain. The
    // full label must match, else `example.com` also permits `notexample.com`.
    assert_eq!(covering(&fixture.sync(), "alice@notexample.com"), None);
}

#[test]
fn an_identity_whose_local_part_only_begins_with_a_star_is_not_a_wildcard() {
    let fixture = Fixture::start();
    fixture.seed_identity("Starred", "*alice@example.com");

    // The RFC wildcard is a local part of only the character `*`.
    // `*alice@example.com` is an address with an unusual local part. As a
    // wildcard, it sends the mail of Bob through the identity of Alice.
    assert_eq!(covering(&fixture.sync(), "bob@example.com"), None);
}

#[test]
fn an_identity_that_has_the_address_outright_beats_one_that_matches_by_domain() {
    let fixture = Fixture::start();
    // Seed the wildcard first, so that a first-match lookup gets the wrong one.
    fixture.seed_identity("Example", "*@example.com");
    let alice = fixture.seed_identity("Alice", "alice@example.com");

    // The user configured the exact identity: it has the name and the
    // signature, and the server writes `From` from it. The wildcard is the
    // fallback for all other addresses.
    assert_eq!(
        covering(&fixture.sync(), "alice@example.com").unwrap(),
        alice
    );
}

#[test]
fn the_first_of_two_identities_with_the_same_address_wins() {
    let fixture = Fixture::start();
    let first = fixture.seed_identity("Alice", "alice@example.com");
    fixture.seed_identity("Alice, again", "alice@example.com");

    // The two are equal here, but the result must always be the same. Else,
    // each retry of one message can get a different signature.
    assert_eq!(
        covering(&fixture.sync(), "alice@example.com").unwrap(),
        first
    );
}

#[test]
fn an_address_that_differs_only_in_case_is_the_same_address() {
    let fixture = Fixture::start();
    let alice = fixture.seed_identity("Alice", "Alice@Example.COM");
    let any = fixture.seed_identity("Example", "*@EXAMPLE.com");

    // DNS makes the domain case-insensitive, and the local part is compared the
    // same way. Both spellings are the address of the user, so a refusal
    // because of a capital letter has no cause. The server always checks
    // `From` against the identity. Thus a permissive match can only cause a
    // refusal, never mail sent as a different person.
    assert_eq!(
        covering(&fixture.sync(), "alice@example.com").unwrap(),
        alice
    );
    assert_eq!(covering(&fixture.sync(), "BOB@example.com").unwrap(), any);
}

#[test]
fn a_matched_identity_with_no_id_is_a_protocol_violation() {
    let fixture = Fixture::start();
    fixture.seed_identity_without_id("alice@example.com");

    let error = fixture
        .sync()
        .sender_for("alice@example.com", None)
        .expect_err("an identity with no id cannot be named in a submission");

    match error {
        SyncError::Client(jmap_client::Error::Protocol(message)) => {
            assert!(message.contains("without an id"), "{message}");
        }
        other => panic!("expected a protocol failure, got {other:?}"),
    }
}
