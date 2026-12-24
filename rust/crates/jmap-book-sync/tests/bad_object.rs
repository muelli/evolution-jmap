// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One card that does not parse must not stop the sync of the address book.
//! The sync skips it, asks for it again at each refresh until it parses, keeps
//! the cached copy, and refuses an edit of it.
//!
//! `jmap-cal-sync` has the same cases in `tests/bad_object.rs`.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use common::spoil::{Flaw, Spoil, spoiled_client};
use jmap_book_sync::{Base, BookSync, OnConflict, SyncError};
use jmap_proto::Id;
use serde_json::{Value, json};

/// Two cards in the book, a sync whose answers `Spoil` changes, and the spoil.
fn two_cards(fixture: &Fixture) -> (Id, Id, BookSync, Spoil) {
    let good = fixture.seed(&fixture.ours, "Ada Reinsch", "ada@example.com");
    let bad = fixture.seed(&fixture.ours, "Ines Tollow", "ines@example.com");
    let spoil = Spoil::default();
    let sync = fixture.sync_with(spoiled_client(fixture.server.origin(), &spoil));
    (good, bad, sync, spoil)
}

fn uids(changed: &[jmap_book_sync::ContactInfo]) -> Vec<&str> {
    let mut uids: Vec<&str> = changed.iter().map(|info| info.uid.as_str()).collect();
    uids.sort_unstable();
    uids
}

#[test]
fn a_bad_card_does_not_stop_the_first_sync() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "uid", json!(7));

    let (_, cards) = sync.list_existing().unwrap();

    assert_eq!(uids(&cards), vec![good.as_str()]);
}

#[test]
fn a_bad_card_of_the_first_sync_comes_back_when_it_parses() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "uid", json!(7));
    let (tag, _) = sync.list_existing().unwrap();

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();

    assert_eq!(uids(&changes.changed), vec![bad.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
    assert_eq!(quiet.new_state, changes.new_state);
}

#[test]
fn a_bad_card_in_a_delta_does_not_stop_the_others_and_is_not_removed() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&good, json!({"name/full": "Ada Reinsch-Brandt"}));
    fixture.patch(&bad, json!({"name/full": "Ines Tollow-Weber"}));
    spoil.set(bad.as_str(), "uid", json!(7));

    let changes = sync.get_changes(&state).unwrap();

    assert_eq!(uids(&changes.changed), vec![good.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);

    spoil.clear();
    let again = sync.get_changes(&changes.new_state).unwrap();
    assert_eq!(uids(&again.changed), vec![bad.as_str()]);
    assert!(again.changed[0].vcard.contains("FN:Ines Tollow-Weber"));
}

#[test]
fn a_delta_with_only_a_bad_card_succeeds() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&bad, json!({"name/full": "Ines Tollow-Weber"}));
    spoil.set(bad.as_str(), "uid", json!(7));

    let changes = sync.get_changes(&state).unwrap();

    assert!(changes.changed.is_empty() && changes.removed.is_empty());
    assert_ne!(changes.new_state, state);
}

#[test]
fn a_bad_card_that_stays_bad_is_asked_again_alone() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "uid", json!(7));
    let (tag, _) = sync.list_existing().unwrap();
    spoil.take_asked();

    let first = sync.get_changes(&tag).unwrap();
    let second = sync.get_changes(&first.new_state).unwrap();

    assert!(first.changed.is_empty() && second.changed.is_empty());
    assert!(first.removed.is_empty() && second.removed.is_empty());
    let asked: Vec<Vec<String>> = spoil
        .take_asked()
        .into_iter()
        .filter(|ids| !ids.is_empty())
        .collect();
    assert_eq!(
        asked,
        vec![vec![bad.to_string()], vec![bad.to_string()]],
        "each refresh asks again for the bad card, and only for it"
    );
}

#[test]
fn a_bad_card_destroyed_later_is_reported_as_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "uid", json!(7));
    let (tag, _) = sync.list_existing().unwrap();
    let quiet_tag = sync.get_changes(&tag).unwrap().new_state;

    fixture
        .client()
        .contact_destroy(&fixture.account_id, &bad)
        .unwrap();
    let changes = sync.get_changes(&quiet_tag).unwrap();

    assert_eq!(changes.removed, vec![bad.to_string()]);
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
}

#[test]
fn the_full_listing_keeps_the_cached_copy_of_a_bad_card() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let cached = sync.load_contact(bad.as_str()).unwrap().vcard;
    spoil.set(bad.as_str(), "uid", json!(7));

    let (_, cards) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();

    assert_eq!(uids(&cards), {
        let mut both = vec![good.as_str(), bad.as_str()];
        both.sort_unstable();
        both
    });
    let kept = cards.iter().find(|info| info.uid == bad.as_str()).unwrap();
    assert_eq!(kept.vcard, cached);
    assert_eq!(kept.revision, jmap_object_sync::revision_of(&cached));
}

#[test]
fn an_edit_of_a_bad_card_fails_and_leaves_the_server_copy() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    let edited = sync
        .load_contact(bad.as_str())
        .unwrap()
        .vcard
        .replace("FN:Ines Tollow", "FN:Ines Tollow-Weber");
    spoil.set(bad.as_str(), "uid", json!(7));

    let error = sync.save_contact(&edited, Some(bad.as_str()));

    assert!(
        matches!(&error, Err(jmap_book_sync::SyncError::Client(jmap_client::Error::Protocol(message))) if message.contains(bad.as_str())),
        "{error:?}"
    );
    let name = fixture.card(&bad).name.and_then(|name| name.full);
    assert_eq!(name.as_deref(), Some("Ines Tollow"));
}

#[test]
fn a_bad_card_without_a_string_id_comes_back_when_it_parses() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let cached = sync.load_contact(bad.as_str()).unwrap().vcard;
    spoil.set(bad.as_str(), "id", json!(7));

    let (tag, cards) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();

    assert_eq!(uids(&cards), {
        let mut both = vec![good.as_str(), bad.as_str()];
        both.sort_unstable();
        both
    });
    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();
    assert_eq!(uids(&changes.changed), vec![bad.as_str()]);
}

/// A group edit must not drop a member whose card does not parse.
#[test]
fn an_edit_of_a_group_keeps_a_member_whose_card_does_not_parse() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = jmap_proto::contacts::ContactCard::new()
        .with_kind(jmap_vcard::GROUP_KIND)
        .with_name(jmap_proto::contacts::Name::new("Book Club"));
    let mut group = group;
    group.members = Some(
        [good.to_string(), bad.to_string()]
            .into_iter()
            .map(|id| (id, true))
            .collect(),
    );
    let created = sync
        .save_contact(&jmap_vcard::card_to_vcard(&group), None)
        .unwrap();
    let members = |fixture: &Fixture| -> Vec<String> {
        let stored = fixture.card(&Id::from(created.uid.as_str()));
        stored
            .members
            .into_iter()
            .flatten()
            .map(|(uid, _)| uid)
            .collect()
    };
    let before = members(&fixture);
    assert_eq!(before.len(), 2, "{before:?}");
    spoil.set(bad.as_str(), "uid", json!(7));

    let renamed = created.vcard.replace("Book Club", "Reading Circle");
    sync.save_contact(&renamed, Some(created.uid.as_str()))
        .unwrap();

    assert_eq!(members(&fixture), before);
}

/// Whether `error` is a protocol error that names `id`.
fn is_protocol_error_about(error: &SyncError, id: &Id) -> bool {
    matches!(error, SyncError::Client(jmap_client::Error::Protocol(message)) if message.contains(id.as_str()))
}

#[test]
fn a_card_with_a_null_id_does_not_stop_the_listing_and_comes_back() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let cached = sync.load_contact(bad.as_str()).unwrap().vcard;
    spoil.set(bad.as_str(), "id", Value::Null);

    let (_, cards) = sync.list_existing().unwrap();
    assert_eq!(uids(&cards), [good.as_str()]);
    let (tag, cards) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();
    let kept = cards.iter().find(|info| info.uid == bad.as_str()).unwrap();
    assert_eq!(kept.vcard, cached);

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();
    assert_eq!(uids(&changes.changed), [bad.as_str()]);
}

#[test]
fn a_card_with_a_null_id_in_a_delta_is_kept_and_asked_for_again() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&good, json!({"name/full": "Ada Reinsch-Brandt"}));
    fixture.patch(&bad, json!({"name/full": "Ines Tollow-Weber"}));
    spoil.set(bad.as_str(), "id", Value::Null);

    let changes = sync.get_changes(&state).unwrap();

    assert_eq!(uids(&changes.changed), [good.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
    spoil.clear();
    let again = sync.get_changes(&changes.new_state).unwrap();
    assert_eq!(uids(&again.changed), [bad.as_str()]);
}

/// An answer that does not name the card that the save asked for is no base for a patch.
#[test]
fn an_edit_writes_nothing_when_the_answer_is_not_about_the_card() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let loaded = sync.load_contact(bad.as_str()).unwrap().vcard;
    let edited = loaded.replace("Ines Tollow", "Ines New");
    for flaw in [
        Flaw::set("id", Value::Null),
        Flaw::set("id", json!(good.as_str())),
        Flaw::leave_out(),
    ] {
        spoil.add(bad.as_str(), flaw);
        for base in [None, Some(OnConflict::KeepLocal)] {
            let base = base.map(|on_conflict| Base {
                vcard: &loaded,
                on_conflict,
            });
            let error = sync
                .save_contact_since(base, &edited, Some(bad.as_str()))
                .unwrap_err();
            assert!(is_protocol_error_about(&error, &bad), "{error:?}");
            let name = fixture.card(&bad).name.unwrap().full;
            assert_eq!(name.as_deref(), Some("Ines Tollow"));
        }
        let error = sync.load_contact(bad.as_str()).unwrap_err();
        assert!(is_protocol_error_about(&error, &bad), "{error:?}");
    }
}

/// A retry answer with no usable `addressBookIds` does not tell that the card moved out.
#[test]
fn a_card_with_unknown_membership_is_kept_and_asked_for_again() {
    for unknown in [Value::Null, json!({})] {
        let fixture = Fixture::start();
        let (_, bad, sync, spoil) = two_cards(&fixture);
        let (state, _) = sync.list_existing().unwrap();
        fixture.patch(&bad, json!({"name/full": "Ines New"}));
        spoil.set(bad.as_str(), "uid", json!(7));
        let tag = sync.get_changes(&state).unwrap().new_state;

        spoil.set(bad.as_str(), "addressBookIds", unknown);
        let next = sync.get_changes(&tag).unwrap();
        spoil.clear();
        let recovered = sync.get_changes(&next.new_state).unwrap();

        assert!(next.changed.is_empty() && next.removed.is_empty());
        assert_eq!(uids(&recovered.changed), [bad.as_str()]);
        assert_eq!(recovered.new_state, fixture_state(&fixture));
    }
}

fn fixture_state(fixture: &Fixture) -> jmap_proto::State {
    fixture.client().contact_state(&fixture.account_id).unwrap()
}

#[test]
fn a_bad_card_that_moved_to_another_book_is_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "uid", json!(7));
    let (tag, _) = sync.list_existing().unwrap();
    fixture.set_address_book_ids(&bad, BTreeMap::from([(fixture.theirs.clone(), true)]));

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();

    assert_eq!(changes.removed, [bad.to_string()]);
    assert_eq!(changes.new_state, fixture_state(&fixture));
}
