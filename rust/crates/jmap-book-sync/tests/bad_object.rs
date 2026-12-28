// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One card that does not parse must not stop the sync of the address book.
//! The sync skips it, asks for it again at each refresh until it parses, keeps
//! the cached copy, and refuses an edit of it.
//!
//! `jmap-cal-sync` has the same cases in `tests/bad_object.rs`.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::Fixture;
use common::spoil::{Flaw, Spoil, spoiled_client};
use jmap_book_sync::{Base, BookSync, ContactInfo, OnConflict, SyncError};
use jmap_proto::Id;
use jmap_proto::contacts::{ContactCard, Name};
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

/// Creates a contact list with `members` through `sync`.
fn book_club(sync: &BookSync, members: &[&Id]) -> ContactInfo {
    let mut group = ContactCard::new()
        .with_kind(jmap_vcard::GROUP_KIND)
        .with_name(Name::new("Book Club"));
    group.members = Some(members.iter().map(|id| (id.to_string(), true)).collect());
    sync.save_contact(&jmap_vcard::card_to_vcard(&group), None)
        .unwrap()
}

/// The `uid`s of the members that the server stores for `group`.
fn stored_members(fixture: &Fixture, group: &ContactInfo) -> BTreeSet<String> {
    let stored = fixture.card(&Id::from(group.uid.as_str()));
    stored.members.unwrap_or_default().into_keys().collect()
}

/// `vcard` without the line of the member `id`.
fn without_member(vcard: &str, id: &Id) -> String {
    let named = format!("CONTACT-UID={id}:");
    assert!(vcard.contains(&named), "{vcard}");
    vcard
        .lines()
        .filter(|line| !line.contains(&named))
        .map(|line| format!("{line}\r\n"))
        .collect()
}

/// Each answer that does not give the `uid` of a member card.
fn answers_without_a_uid() -> [Flaw; 5] {
    [
        Flaw::set("uid", json!(7)),
        Flaw::set("uid", Value::Null),
        Flaw::set("id", Value::Null),
        Flaw::set("name", json!("Ines")),
        Flaw::leave_out(),
    ]
}

#[test]
fn removing_a_member_keeps_the_member_whose_card_is_bad() {
    for flaw in answers_without_a_uid() {
        for on_conflict in [
            OnConflict::KeepLocal,
            OnConflict::KeepServer,
            OnConflict::Fail,
        ] {
            let fixture = Fixture::start();
            let (good, bad, sync, spoil) = two_cards(&fixture);
            let group = book_club(&sync, &[&good, &bad]);
            let kept = fixture.card(&bad).uid.unwrap();
            let edited = without_member(&group.vcard, &good);
            spoil.add(bad.as_str(), flaw.clone());

            let base = Base {
                vcard: &group.vcard,
                on_conflict,
            };
            sync.save_contact_since(Some(base), &edited, Some(&group.uid))
                .unwrap();

            assert_eq!(stored_members(&fixture, &group), [kept].into());
        }
    }
}

/// The save cannot tell which `uid` to remove, so it must not guess.
#[test]
fn removing_the_member_whose_card_is_bad_is_refused() {
    for flaw in answers_without_a_uid() {
        let fixture = Fixture::start();
        let (good, bad, sync, spoil) = two_cards(&fixture);
        let group = book_club(&sync, &[&good, &bad]);
        let before = stored_members(&fixture, &group);
        let edited = without_member(&group.vcard, &bad).replace("Book Club", "Team");
        spoil.add(bad.as_str(), flaw);

        let base = Base {
            vcard: &group.vcard,
            on_conflict: OnConflict::KeepLocal,
        };
        let error = sync
            .save_contact_since(Some(base), &edited, Some(&group.uid))
            .unwrap_err();

        assert!(is_protocol_error_about(&error, &bad), "{error:?}");
        assert_eq!(stored_members(&fixture, &group), before);
        let stored = fixture.card(&Id::from(group.uid.as_str()));
        assert_eq!(stored.name.unwrap().full.as_deref(), Some("Book Club"));
    }
}

#[test]
fn removing_a_member_is_refused_when_a_kept_member_has_the_same_uid() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &group);
    let kept = fixture.card(&good).uid.unwrap();
    spoil.set(bad.as_str(), "uid", json!(kept));

    for removed in [&good, &bad] {
        let base = Base {
            vcard: &group.vcard,
            on_conflict: OnConflict::KeepLocal,
        };
        let edited = without_member(&group.vcard, removed);
        let result = sync.save_contact_since(Some(base), &edited, Some(&group.uid));

        assert!(result.is_err(), "{result:?}");
        assert_eq!(stored_members(&fixture, &group), before);
    }
}

/// The same contact can be in two address books, as two cards with one `uid`.
#[test]
fn replacing_a_member_by_a_card_with_the_same_uid_changes_no_member() {
    let fixture = Fixture::start();
    let (good, twin, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good]);
    let before = stored_members(&fixture, &group);
    let uid = fixture.card(&good).uid.unwrap();
    spoil.set(twin.as_str(), "uid", json!(uid));

    let base = Base {
        vcard: &group.vcard,
        on_conflict: OnConflict::Fail,
    };
    let named = |id: &Id| format!("CONTACT-UID={id}:{id}");
    let edited = group.vcard.replace(&named(&good), &named(&twin));
    assert_ne!(edited, group.vcard);
    sync.save_contact_since(Some(base), &edited, Some(&group.uid))
        .unwrap();

    assert_eq!(stored_members(&fixture, &group), before);
}

/// With no base copy, a missing line can also mean that the vCard could not show the member.
#[test]
fn a_member_that_the_vcard_does_not_name_stays_when_its_card_has_no_uid() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &group);
    spoil.set(bad.as_str(), "uid", Value::Null);

    sync.save_contact(&without_member(&group.vcard, &bad), Some(&group.uid))
        .unwrap();

    assert_eq!(stored_members(&fixture, &group), before);
}

/// The card can be good again when the save looks up what the vCard did not show.
#[test]
fn a_member_whose_card_is_bad_for_one_answer_stays_without_a_base() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &group);
    spoil.add(bad.as_str(), Flaw::set("uid", json!(7)).once());

    sync.save_contact(
        &group.vcard.replace("Book Club", "Reading Circle"),
        Some(&group.uid),
    )
    .unwrap();

    assert_eq!(stored_members(&fixture, &group), before);
}

#[test]
fn a_card_with_no_uid_in_the_answer_stays_a_member_without_a_base() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &group);
    spoil.set(bad.as_str(), "uid", Value::Null);

    sync.save_contact(
        &group.vcard.replace("Book Club", "Reading Circle"),
        Some(&group.uid),
    )
    .unwrap();

    assert_eq!(stored_members(&fixture, &group), before);
}

#[test]
fn a_failed_lookup_of_the_members_refuses_the_edit() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let group = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &group);
    let renamed = group.vcard.replace("Book Club", "Reading Circle");
    for (base, edited) in [
        (None, renamed),
        (
            Some(OnConflict::KeepLocal),
            without_member(&group.vcard, &good),
        ),
    ] {
        spoil.add(bad.as_str(), Flaw::fail().once());
        let base = base.map(|on_conflict| Base {
            vcard: &group.vcard,
            on_conflict,
        });

        let result = sync.save_contact_since(base, &edited, Some(&group.uid));

        assert!(result.is_err(), "{result:?}");
        assert_eq!(stored_members(&fixture, &group), before);
    }
}

#[test]
fn adding_a_member_whose_card_does_not_parse_is_refused() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let alone = book_club(&sync, &[&good]);
    let both = book_club(&sync, &[&good, &bad]);
    let before = stored_members(&fixture, &alone);
    spoil.set(bad.as_str(), "uid", json!(7));

    for base in [None, Some(OnConflict::KeepLocal)] {
        let base = base.map(|on_conflict| Base {
            vcard: &alone.vcard,
            on_conflict,
        });
        let error = sync
            .save_contact_since(base, &both.vcard, Some(&alone.uid))
            .unwrap_err();
        assert!(is_protocol_error_about(&error, &bad), "{error:?}");
        assert_eq!(stored_members(&fixture, &alone), before);
    }
    let error = sync.save_contact(&both.vcard, None).unwrap_err();
    assert!(is_protocol_error_about(&error, &bad), "{error:?}");
}

/// A rename keeps the stored name and address of a member whose card does
/// not give its `uid`, not only the membership. With a base and without one.
#[test]
fn a_rename_keeps_the_details_of_a_member_whose_card_is_bad() {
    for with_base in [false, true] {
        for (n, flaw) in answers_without_a_uid().into_iter().enumerate() {
            let fixture = Fixture::start();
            let (_, bad, sync, spoil) = two_cards(&fixture);
            let text = format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Club\r\nX-EVOLUTION-LIST:TRUE\r\n\
                 EMAIL;X-EVOLUTION-DEST-CONTACT-UID={bad};X-EVOLUTION-DEST-NAME=\"Ines\":\
                 Ines <ines@example.com>\r\nEND:VCARD\r\n"
            );
            let group = sync.save_contact(&text, None).unwrap();
            let id = Id::from(group.uid.as_str());
            let key = jmap_vcard::VENDOR_MEMBER_DETAILS;
            let before = fixture.card(&id);
            assert!(before.extra.contains_key(key), "{before:?}");
            spoil.add(bad.as_str(), flaw);

            let renamed = group.vcard.replace("Club", "Team");
            let base = with_base.then_some(Base {
                vcard: &group.vcard,
                on_conflict: OnConflict::KeepLocal,
            });
            sync.save_contact_since(base, &renamed, Some(&group.uid))
                .unwrap();

            let after = fixture.card(&id);
            let case = format!("flaw {n}, base {with_base}");
            assert_eq!(after.name.unwrap().full.as_deref(), Some("Team"), "{case}");
            assert_eq!(after.members, before.members, "{case}");
            assert_eq!(after.extra.get(key), before.extra.get(key), "{case}");
        }
    }
}

/// An added member whose card gives no `uid` stays in the list with its name
/// and address only: `members` has no key for it. On create, and on an edit
/// with a base and without one.
#[test]
fn an_added_member_whose_card_has_no_uid_stays_with_its_name_and_address() {
    for case in ["create", "no base", "base"] {
        let fixture = Fixture::start();
        let (good, bad, sync, spoil) = two_cards(&fixture);
        let good_uid = fixture.card(&good).uid.unwrap();
        let group = book_club(&sync, &[&good]);
        spoil.set(bad.as_str(), "uid", Value::Null);
        let line = format!(
            "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={bad};X-EVOLUTION-DEST-NAME=\"Ines Tollow\":\
             Ines Tollow <ines@example.com>\r\nEND:VCARD"
        );
        let edited = group.vcard.replace("END:VCARD", &line);

        let saved = match case {
            "create" => sync.save_contact(&edited, None),
            "no base" => sync.save_contact(&edited, Some(&group.uid)),
            _ => {
                let base = Base {
                    vcard: &group.vcard,
                    on_conflict: OnConflict::Fail,
                };
                sync.save_contact_since(Some(base), &edited, Some(&group.uid))
            }
        }
        .unwrap();

        let stored = fixture.card(&Id::from(saved.uid.as_str()));
        let members: BTreeSet<String> = stored.members.unwrap_or_default().into_keys().collect();
        assert_eq!(members, [good_uid].into(), "{case}");
        assert_eq!(
            stored.extra.get(jmap_vcard::VENDOR_BARE_MEMBERS),
            Some(&json!([{ "name": "Ines Tollow", "email": "ines@example.com" }])),
            "{case}"
        );
    }
}

/// Another client added a member whose card now gives no `uid`, and the user
/// adds the same card. It stays one member, with no bare copy of it.
#[test]
fn adding_a_member_that_another_client_added_keeps_one_entry_when_its_card_has_no_uid() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_cards(&fixture);
    let good_uid = fixture.card(&good).uid.unwrap();
    let bad_uid = fixture.card(&bad).uid.unwrap();
    let group = book_club(&sync, &[&good]);
    let id = Id::from(group.uid.as_str());
    fixture.patch(&id, json!({ format!("members/{bad_uid}"): true }));
    spoil.set(bad.as_str(), "uid", Value::Null);
    let line = format!(
        "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={bad};X-EVOLUTION-DEST-NAME=\"Ines Tollow\":\
         Ines Tollow <ines@example.com>\r\nEND:VCARD"
    );
    let edited = group.vcard.replace("END:VCARD", &line);

    let base = Base {
        vcard: &group.vcard,
        on_conflict: OnConflict::Fail,
    };
    sync.save_contact_since(Some(base), &edited, Some(&group.uid))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(stored_members(&fixture, &group), [good_uid, bad_uid].into());
    assert_eq!(stored.extra.get(jmap_vcard::VENDOR_BARE_MEMBERS), None);
}

/// A property that does not parse does not hide which books hold the card.
#[test]
fn a_bad_card_is_removed_from_this_book_only() {
    for in_other_book in [true, false] {
        let fixture = Fixture::start();
        let (_, bad, sync, spoil) = two_cards(&fixture);
        if in_other_book {
            let other_book = format!("addressBookIds/{}", fixture.theirs);
            fixture.patch(&bad, json!({ other_book: true }));
        }
        spoil.add(
            bad.as_str(),
            Flaw::set("emails", json!("none")).when_not_named(),
        );
        assert!(sync.load_contact(bad.as_str()).is_err());

        sync.remove_contact(bad.as_str()).unwrap();

        let ids = std::slice::from_ref(&bad);
        let client = fixture.client();
        let left = client.contact_get(&fixture.account_id, ids).unwrap().list;
        let books: Vec<_> = left
            .into_iter()
            .map(|card| card.address_book_ids.unwrap())
            .collect();
        let expected = in_other_book.then(|| BTreeMap::from([(fixture.theirs.clone(), true)]));
        assert_eq!(books, Vec::from_iter(expected));
    }
}

/// With no usable answer about the books, a different book can hold the card.
#[test]
fn a_card_with_unreadable_books_is_not_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_cards(&fixture);
    spoil.set(bad.as_str(), "addressBookIds", json!("none"));

    assert!(sync.remove_contact(bad.as_str()).is_err());

    fixture.card(&bad);
}
