// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The read side of the backend (card list, one card, changes), against a running mock server.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;

use common::Fixture;
use common::race::{AfterEachTransport, DelayedDeliveryTransport, Gate};
use jmap_book_sync::SyncError;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use serde_json::json;

#[test]
fn list_existing_returns_only_the_cards_in_this_address_book() {
    let fixture = Fixture::start();
    let mine = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let (state, contacts) = fixture.sync().list_existing().unwrap();

    assert_eq!(contacts.len(), 1, "the other book must not leak in");
    assert_eq!(contacts[0].uid, mine.to_string());
    assert!(contacts[0].vcard.contains("FN:Vera Oldenburg"));
    assert!(!contacts[0].revision.is_empty());
    assert!(!state.as_str().is_empty());
}

#[test]
fn list_existing_on_an_empty_book_still_yields_a_state() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let (state, contacts) = fixture.sync().list_existing().unwrap();

    assert!(contacts.is_empty());
    assert!(!state.as_str().is_empty());
}

#[test]
fn list_existing_reads_the_state_before_the_query() {
    // A card created between the query and the id fetch would carry a state
    // from after itself, and never be reported by a later `get_changes`. The
    // state must come from a `ContactCard/get` asked before the query, not
    // from the id-driven `ContactCard/get` after it.
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");

    let asked = fixture.server.method_calls().len();
    fixture.sync().list_existing().unwrap();
    let calls = fixture.server.method_calls().split_off(asked);

    assert_eq!(
        calls.first().map(String::as_str),
        Some("ContactCard/get"),
        "the state must be read before the query: {calls:?}"
    );
}

#[test]
fn a_capped_query_still_lists_every_card() {
    let fixture = Fixture::start_with(MockServer::builder().query_page_size(2));
    let mut seeded: Vec<String> = (0..5)
        .map(|n| {
            let name = format!("Card {n}");
            let email = format!("card{n}@example.com");
            fixture.seed(&fixture.ours, &name, &email).to_string()
        })
        .collect();
    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let (_, contacts) = fixture.sync().list_existing().unwrap();

    // EDS removes from its cache each card that the list does not have.
    let mut listed: Vec<String> = contacts.into_iter().map(|contact| contact.uid).collect();
    listed.sort();
    seeded.sort();
    assert_eq!(listed, seeded);
}

#[test]
fn a_query_that_drops_cards_without_a_limit_fails_the_list() {
    let fixture = Fixture::start_with(MockServer::builder().query_page_size(2).query_hides_limit());
    for n in 0..3 {
        fixture.seed(
            &fixture.ours,
            &format!("Card {n}"),
            &format!("card{n}@example.com"),
        );
    }

    let error = fixture.sync().list_existing().unwrap_err();

    assert!(
        matches!(&error, SyncError::Client(jmap_client::Error::Protocol(_))),
        "{error:?}"
    );
}

#[test]
fn the_revision_tracks_the_mapped_content_and_nothing_else() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let before = sync.load_contact(id.as_str()).unwrap().revision;

    // The vCard mapping drops this property. EDS cannot see it, so it must not change the revision.
    fixture.patch(
        &id,
        json!({"preferredLanguages": {"l1": {"language": "de-DE", "pref": 1}}}),
    );
    assert_eq!(sync.load_contact(id.as_str()).unwrap().revision, before);

    // The mapping keeps this property: the user sees the employer on the card.
    fixture.patch(&id, json!({"organizations": {"o1": {"name": "Acme"}}}));
    let with_employer = sync.load_contact(id.as_str()).unwrap().revision;
    assert_ne!(with_employer, before);

    fixture.patch(&id, json!({"name/full": "Vera Oldenburg-Meier"}));
    assert_ne!(
        sync.load_contact(id.as_str()).unwrap().revision,
        with_employer
    );
}

#[test]
fn load_contact_reports_an_unknown_identifier_as_not_found() {
    let fixture = Fixture::start();
    let error = fixture.sync().load_contact("no-such-card").unwrap_err();

    assert!(
        matches!(&error, jmap_book_sync::SyncError::NotFound(uid) if uid == "no-such-card"),
        "{error:?}"
    );
}

#[test]
fn load_contact_reports_a_matched_card_without_an_id_as_a_protocol_violation() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.strip_id(&id);

    let error = fixture.sync().load_contact(id.as_str()).unwrap_err();

    assert!(
        matches!(&error, jmap_book_sync::SyncError::Client(jmap_client::Error::Protocol(message)) if message.contains("without an id")),
        "{error:?}"
    );
}

#[test]
fn list_existing_leaves_out_a_matched_card_without_an_id_and_asks_for_it_again() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.strip_id(&id);

    let (tag, cards) = fixture.sync().list_existing().unwrap();

    assert!(cards.is_empty(), "{cards:?}");
    let retry = jmap_object_sync::SyncTag::parse(&tag).retry;
    assert_eq!(retry, [id].into());
}

#[test]
fn get_changes_reports_creations_updates_and_destructions() {
    let fixture = Fixture::start();
    // Create this card before the window. A card created *and* destroyed in
    // one window is correctly in neither list, so it cannot test a destruction.
    let doomed = fixture.seed(&fixture.ours, "Ines Tollow", "ines@example.com");
    let edited = fixture.seed(&fixture.ours, "Ada Reinsch", "ada@example.com");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    let created = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(&edited, json!({"name/full": "Ada Reinsch-Brandt"}));
    sync.remove_contact(doomed.as_str()).unwrap();

    let changes = sync.get_changes(&state).unwrap();

    let mut changed: Vec<&str> = changes.changed.iter().map(|c| c.uid.as_str()).collect();
    changed.sort_unstable();
    let mut expected = vec![created.as_str(), edited.as_str()];
    expected.sort_unstable();
    assert_eq!(changed, expected);
    assert!(
        changes
            .changed
            .iter()
            .any(|c| c.vcard.contains("FN:Ada Reinsch-Brandt")),
        "the changed card is rendered, not just named"
    );
    assert_eq!(changes.removed, vec![doomed.to_string()]);
    assert_ne!(changes.new_state, state);

    // Nothing changed since, so the next delta is empty.
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
}

#[test]
fn get_changes_ignores_cards_in_another_address_book() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.seed(&fixture.theirs, "Someone Else", "else@example.com");

    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty(), "{:?}", changes.changed);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
}

#[test]
fn a_card_moved_to_another_address_book_is_reported_as_removed() {
    let fixture = Fixture::start();
    let moved = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.patch(
        &moved,
        json!({"addressBookIds": {fixture.theirs.to_string(): true}}),
    );

    // The server reports an update, not a destruction. Reporting it as changed
    // keeps a contact in the book that the book no longer contains.
    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty(), "{:?}", changes.changed);
    assert_eq!(changes.removed, vec![moved.to_string()]);
}

/// A `false` entry for non-membership violates RFC 9610's set semantics.
/// `jmap-mail-sync`'s `messages_since` refuses the same malformed shape.
/// This crate has no basis to read the entry as absence, so it must refuse it.
#[test]
fn get_changes_refuses_a_false_valued_address_book_entry() {
    let fixture = Fixture::start();
    let flagged = fixture.seed(
        &fixture.ours,
        "Still here, allegedly not",
        "vera@example.com",
    );
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.set_address_book_ids(&flagged, BTreeMap::from([(fixture.ours.clone(), false)]));

    let error = sync
        .get_changes(&state)
        .expect_err("a false-valued addressBookIds entry must not be guessed at");
    match error {
        jmap_book_sync::SyncError::Client(jmap_client::Error::Protocol(message)) => {
            assert!(
                message.contains("false-valued"),
                "expected a message naming the false-valued entry, got: {message}"
            );
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
}

#[test]
fn remove_contact_destroys_the_card() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();

    sync.remove_contact(id.as_str()).unwrap();

    assert!(sync.list_existing().unwrap().1.is_empty());
    let left = fixture
        .client()
        .contact_get(&fixture.account_id, std::slice::from_ref(&id))
        .unwrap();
    assert!(left.list.is_empty(), "the card is still on the server");
}

/// Another client destroys the card after the removal read it. The destroy then
/// gets `notFound`, and the removal still succeeds.
#[test]
fn removing_a_card_that_another_client_destroys_during_the_removal_succeeds() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "ContactCard/get",
        ))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(gated);
    let uid = id.to_string();
    let removal = thread::spawn(move || sync.remove_contact(&uid));

    gate.wait_for_start();
    fixture
        .client()
        .contact_destroy(&fixture.account_id, &id)
        .unwrap();
    gate.release();

    removal.join().unwrap().unwrap();
}

/// Another client adds the card to a second book after the removal read it.
/// The destroy must not delete the card in that book too.
#[test]
fn removing_a_card_that_another_client_adds_to_a_book_during_the_removal_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "ContactCard/get",
        ))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(gated);
    let uid = id.to_string();
    let removal = thread::spawn(move || sync.remove_contact(&uid));

    gate.wait_for_start();
    fixture.patch(
        &id,
        json!({ format!("addressBookIds/{}", fixture.theirs): true }),
    );
    gate.release();

    removal.join().unwrap().unwrap();
    let books = fixture.card(&id).address_book_ids.expect("address books");
    assert_eq!(
        books,
        BTreeMap::from([(fixture.theirs.clone(), true)]),
        "the removal from one book destroyed the card in the other"
    );
}

/// A change to a different card after the read makes the first destroy fail
/// with `stateMismatch`. The removal reads again and then destroys the card.
#[test]
fn removing_a_card_while_another_client_changes_a_different_card_destroys_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let other = fixture.seed(&fixture.ours, "Otto Other", "otto@example.com");
    let gate = Arc::new(Gate::default());
    let gated = Client::builder()
        .transport(DelayedDeliveryTransport::new(
            Arc::clone(&gate),
            "ContactCard/get",
        ))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(gated);
    let uid = id.to_string();
    let removal = thread::spawn(move || sync.remove_contact(&uid));

    gate.wait_for_start();
    fixture.patch(&other, json!({ "name/full": "Otto Changed" }));
    gate.release();

    removal.join().unwrap().unwrap();
    let left = fixture
        .client()
        .contact_get(&fixture.account_id, std::slice::from_ref(&id))
        .unwrap();
    assert!(left.list.is_empty(), "the card is still on the server");
}

/// Another client changes a card after each read of the removal. Each destroy
/// then fails with `stateMismatch`. The removal gives an error and destroys nothing.
#[test]
fn removing_a_card_that_changes_after_each_read_fails_and_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let other = fixture.seed(&fixture.ours, "Otto Other", "otto@example.com");
    let origin = fixture.server.origin().to_owned();
    let account_id = fixture.account_id.clone();
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let hooked = Client::builder()
        .transport(AfterEachTransport::new("ContactCard/get", move || {
            let n = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Client::connect(&origin, Credentials::none())
                .unwrap()
                .contact_update(
                    &account_id,
                    &other,
                    json!({ "name/full": format!("Otto {n}") }),
                )
                .unwrap();
        }))
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(hooked);

    let outcome = sync.remove_contact(id.as_str());

    assert!(
        matches!(&outcome, Err(SyncError::Client(error)) if error.is_state_mismatch()),
        "expected a state mismatch, got {outcome:?}"
    );
    assert_eq!(
        reads.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the removal reads the card once and once again"
    );
    assert_eq!(
        fixture.card(&id).address_book_ids.expect("address books"),
        BTreeMap::from([(fixture.ours.clone(), true)]),
        "the card left its book"
    );
}

/// A card can be in more than one address book (RFC 9610 section 2). A removal
/// in this book takes the card out of this book only.
#[test]
fn removing_a_card_that_is_also_in_another_book_keeps_it_there() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let other_book = format!("addressBookIds/{}", fixture.theirs);
    fixture.patch(&id, json!({ other_book: true }));
    let sync = fixture.sync();

    sync.remove_contact(id.as_str()).unwrap();

    let books = fixture.card(&id).address_book_ids.expect("address books");
    assert_eq!(books, BTreeMap::from([(fixture.theirs.clone(), true)]));
}

/// Only a `true` value puts the card in a book (RFC 9610 section 2).
#[test]
fn removing_a_card_whose_other_book_is_false_destroys_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.set_address_book_ids(
        &id,
        BTreeMap::from([
            (fixture.ours.clone(), true),
            (fixture.theirs.clone(), false),
        ]),
    );
    let sync = fixture.sync();

    sync.remove_contact(id.as_str()).unwrap();

    let left = fixture
        .client()
        .contact_get(&fixture.account_id, std::slice::from_ref(&id))
        .unwrap();
    assert!(left.list.is_empty(), "the card is still on the server");
}

/// Another client moved the card to a different book. The removal from this
/// book does not destroy it there.
#[test]
fn removing_a_card_that_another_client_moved_to_another_book_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    let (ours, theirs) = (fixture.ours.to_string(), fixture.theirs.to_string());
    fixture.patch(
        &id,
        json!({ format!("addressBookIds/{theirs}"): true,
                            format!("addressBookIds/{ours}"): null }),
    );

    sync.remove_contact(id.as_str()).unwrap();

    let books = fixture.card(&id).address_book_ids.expect("address books");
    assert_eq!(books, BTreeMap::from([(fixture.theirs.clone(), true)]));
}

/// A card that another client destroyed, or an offline removal that EDS sends
/// again after a lost answer, gives `notFound` (RFC 8620 §5.3). The card is
/// gone, as the user wanted. An error would keep the contact in Evolution, and
/// offline it would stop the upload of each later change.
#[test]
fn removing_a_card_that_is_already_gone_succeeds() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let sync = fixture.sync();
    fixture
        .client()
        .contact_destroy(&fixture.account_id, &id)
        .unwrap();

    sync.remove_contact(id.as_str()).unwrap();

    assert!(sync.list_existing().unwrap().1.is_empty());
}
