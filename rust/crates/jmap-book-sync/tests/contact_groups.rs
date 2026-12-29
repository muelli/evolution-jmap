// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An Evolution contact list (a JSContact group card) round-trips through the
//! server: create, rename, add and remove a member, delete.
//!
//! `ContactCard/set` keys `members` by a member's JSContact `uid`, but EDS
//! names a member by the JMAP id its own vCard `UID` line carries (see
//! `jmap_book_sync::MemberUids` and `resolve_member_ids`). These
//! tests go through both: the vCard that `save_contact` takes names members by
//! id, and the server state that `fixture.card` reads back names them by uid.

mod common;

use std::collections::BTreeSet;

use common::Fixture;
use jmap_book_sync::{Base, OnConflict};
use jmap_proto::Id;
use jmap_proto::contacts::{ContactCard, Name};
use jmap_vcard::{
    GROUP_KIND, VENDOR_BARE_MEMBERS, VENDOR_MEMBER_DETAILS, card_to_vcard, vcard_to_card,
};
use serde_json::json;

/// The vCard Evolution would save for a contact list, naming members by the
/// id their own vCard `UID` line carries.
fn group_vcard(name: &str, member_ids: &[&str]) -> String {
    let mut card = ContactCard::new()
        .with_kind(GROUP_KIND)
        .with_name(Name::new(name));
    card.members = Some(
        member_ids
            .iter()
            .map(|id| ((*id).to_owned(), true))
            .collect(),
    );
    card_to_vcard(&card)
}

fn member_keys(card: &ContactCard) -> BTreeSet<String> {
    card.members
        .iter()
        .flatten()
        .map(|(key, _)| key.clone())
        .collect()
}

#[test]
fn a_contact_list_round_trips_through_the_server() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let member_one = fixture
        .seed(&fixture.ours, "Vera Oldenburg", "vera@example.com")
        .to_string();
    let member_two = fixture
        .seed(&fixture.ours, "Alex Bauer", "alex@example.com")
        .to_string();
    let uid_one = fixture.card(&Id::from(member_one.as_str())).uid.unwrap();
    let uid_two = fixture.card(&Id::from(member_two.as_str())).uid.unwrap();

    // Create, with one member. The server stores it keyed by the member's
    // uid, not the id the vCard named.
    let created = sync
        .save_contact(&group_vcard("Book Club", &[&member_one]), None)
        .unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(stored.kind.as_deref(), Some(GROUP_KIND));
    assert_eq!(member_keys(&stored), [uid_one.clone()].into());

    // The vCard EDS gets back names the member by id again, round-tripped
    // through the server's uid.
    let loaded = vcard_to_card(&sync.load_contact(&created.uid).unwrap().vcard).unwrap();
    assert_eq!(member_keys(&loaded), [member_one.clone()].into());

    // Add a member.
    let added = sync
        .save_contact(
            &group_vcard("Book Club", &[&member_one, &member_two]),
            Some(created.uid.as_str()),
        )
        .unwrap();
    let stored = fixture.card(&Id::from(added.uid.as_str()));
    assert_eq!(
        member_keys(&stored),
        [uid_one.clone(), uid_two.clone()].into(),
        "adding a member keeps the one already there"
    );

    // Remove the first member.
    let removed = sync
        .save_contact(
            &group_vcard("Book Club", &[&member_two]),
            Some(added.uid.as_str()),
        )
        .unwrap();
    let stored = fixture.card(&Id::from(removed.uid.as_str()));
    assert_eq!(member_keys(&stored), [uid_two.clone()].into());

    // Rename.
    let renamed = sync
        .save_contact(
            &group_vcard("Reading Circle", &[&member_two]),
            Some(removed.uid.as_str()),
        )
        .unwrap();
    let stored = fixture.card(&Id::from(renamed.uid.as_str()));
    assert_eq!(
        stored.name.as_ref().unwrap().full.as_deref(),
        Some("Reading Circle")
    );
    assert_eq!(
        member_keys(&stored),
        [uid_two].into(),
        "the rename does not disturb membership"
    );

    // Delete.
    sync.remove_contact(&renamed.uid).unwrap();
    assert!(
        sync.load_contact(&renamed.uid).is_err(),
        "the group is gone after delete"
    );
}

/// A bare member (a destination with no address-book contact behind it) is
/// outside `members`: `jmap_vcard` keeps it in `VENDOR_BARE_MEMBERS`. It
/// round-trips through `BookSync` on create.
#[test]
fn a_bare_member_round_trips_through_the_server() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let vcard = concat!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\n",
        "FN:Newsletter\r\n",
        "X-EVOLUTION-LIST:TRUE\r\n",
        "EMAIL;X-EVOLUTION-DEST-NAME=\"Outside Reader\";X-EVOLUTION-DEST-EMAIL=\
         outsider@example.com:Outside Reader <outsider@example.com>\r\n",
        "END:VCARD\r\n"
    );

    let created = sync.save_contact(vcard, None).unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(
        stored.extra.get(VENDOR_BARE_MEMBERS),
        Some(&json!([{"name": "Outside Reader", "email": "outsider@example.com"}])),
        "{stored:?}"
    );
    assert_eq!(stored.members, None, "a bare member is not in `members`");

    let loaded = sync.load_contact(&created.uid).unwrap();
    assert!(
        loaded.vcard.contains("outsider@example.com"),
        "{}",
        loaded.vcard
    );
    assert!(
        !loaded.vcard.contains("X-EVOLUTION-DEST-CONTACT-UID"),
        "a bare member names no contact: {}",
        loaded.vcard
    );
}

/// A member's cached display name and email (`VENDOR_MEMBER_DETAILS`) round
/// trip through `BookSync` alongside the member itself.
#[test]
fn a_member_detail_round_trips_through_the_server() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let member = fixture
        .seed(&fixture.ours, "Vera Oldenburg", "vera@example.com")
        .to_string();

    let vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Book Club\r\nX-EVOLUTION-LIST:TRUE\r\n\
         EMAIL;X-EVOLUTION-DEST-CONTACT-UID={member};X-EVOLUTION-DEST-NAME=\"Vera O.\":\
         Vera O. <vera@example.com>\r\nEND:VCARD\r\n"
    );

    let created = sync.save_contact(&vcard, None).unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    let uid = fixture.card(&Id::from(member.as_str())).uid.unwrap();
    assert_eq!(
        stored.extra.get(VENDOR_MEMBER_DETAILS),
        Some(&json!({uid: {"name": "Vera O.", "email": "vera@example.com"}})),
        "{stored:?}"
    );

    let loaded = sync.load_contact(&created.uid).unwrap();
    assert!(
        loaded.vcard.contains("X-EVOLUTION-DEST-NAME=\"Vera O.\""),
        "{}",
        loaded.vcard
    );
}

/// Before `diff_member_vendor_extra`, an edit that only added a bare member
/// or changed a member detail never reached the server: `diff_members`
/// patches `members` alone, and these two properties live outside it.
#[test]
fn adding_a_bare_member_on_an_edit_reaches_the_server() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let created = sync
        .save_contact(&group_vcard("Friends", &[]), None)
        .unwrap();

    let edited_vcard = concat!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\n",
        "FN:Friends\r\n",
        "X-EVOLUTION-LIST:TRUE\r\n",
        "EMAIL;X-EVOLUTION-DEST-NAME=\"Outside Reader\";X-EVOLUTION-DEST-EMAIL=\
         outsider@example.com:Outside Reader <outsider@example.com>\r\n",
        "END:VCARD\r\n"
    );
    let edited = sync
        .save_contact(edited_vcard, Some(created.uid.as_str()))
        .unwrap();
    let stored = fixture.card(&Id::from(edited.uid.as_str()));
    assert_eq!(
        stored.extra.get(VENDOR_BARE_MEMBERS),
        Some(&json!([{"name": "Outside Reader", "email": "outsider@example.com"}])),
        "the bare member reaches the server on an edit, not only on create: {stored:?}"
    );
}

/// A real server (Stalwart 1.0.1) was found to leave `uid` unset on a
/// `ContactCard/set` create that omits it, against RFC 9553 section 2.1.8's
/// "the server MUST set uid" requirement. `jmap_mock::MockServer::builder()
/// .contact_create_omits_uid()` models that server. `save_contact` must not
/// depend on the server assigning a `uid`: without one, a card can never be
/// named as a group member (`members` is keyed by `uid`), and a save silently
/// drops the member instead of failing loudly.
#[test]
fn a_contact_list_keeps_its_members_when_the_server_never_assigns_a_uid() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_create_omits_uid());
    let sync = fixture.sync();

    let member = sync
        .save_contact(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Vera Oldenburg\r\nEND:VCARD\r\n",
            None,
        )
        .unwrap();
    assert!(
        fixture.card(&Id::from(member.uid.as_str())).uid.is_some(),
        "save_contact must give the member a uid itself when the server does not"
    );

    let created = sync
        .save_contact(&group_vcard("Book Club", &[&member.uid]), None)
        .unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(
        member_keys(&stored).len(),
        1,
        "the member should still be in the group even though the server never \
         assigned its uid: {stored:?}"
    );
}

/// RFC 9553 §2.3.1 lets a group card have its own `emails`. The vCard of a
/// contact list has no line for them: each `EMAIL` line is a member. Thus a
/// save with no base copy must keep the group addresses of the server.
#[test]
fn renaming_a_contact_list_keeps_the_group_email_that_the_vcard_cannot_show() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let member = fixture
        .seed(&fixture.ours, "Vera Oldenburg", "vera@example.com")
        .to_string();
    let created = sync
        .save_contact(&group_vcard("Book Club", &[&member]), None)
        .unwrap();
    let id = Id::from(created.uid.as_str());
    fixture.patch(
        &id,
        json!({"emails": {"g1": {"@type": "EmailAddress", "address": "club@example.com"}}}),
    );

    let renamed = sync
        .save_contact(
            &group_vcard("Reading Circle", &[&member]),
            Some(created.uid.as_str()),
        )
        .unwrap();

    let stored = fixture.card(&Id::from(renamed.uid.as_str()));
    assert_eq!(
        stored.name.as_ref().unwrap().full.as_deref(),
        Some("Reading Circle")
    );
    let addresses: Vec<&str> = stored
        .emails
        .iter()
        .flatten()
        .map(|(_, email)| email.address.as_str())
        .collect();
    assert_eq!(addresses, ["club@example.com"], "the group email stays");
}

/// The vCard 3.0 text that EDS 3.60 gives a backend for a vCard 4.0 card with
/// `UID` `uid`. The converter keeps `UID`.
fn imported_contact(uid: &str, name: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEND:VCARD\r\n")
}

/// RFC 6350 §6.6.5 names a group member by a URI, often the `UID` of the
/// member card. EDS 3.60 renames `KIND` and `MEMBER` in the 3.0 text it gives
/// a backend, and adds `X-EVOLUTION-LIST:TRUE`.
const IMPORTED_GROUP: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e00\r\n\
FN:Book Club\r\n\
X-EVOLUTION-KIND:group\r\n\
X-EVOLUTION-LIST:TRUE\r\n\
X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01\r\n\
X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02\r\n\
END:VCARD\r\n";

/// An imported vCard 4.0 group reaches the server with its members, and an
/// edit with no base copy keeps them.
#[test]
fn an_imported_vcard4_group_keeps_its_members_through_create_and_edit() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let uid_one = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01";
    let uid_two = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02";
    let one = sync
        .save_contact(&imported_contact(uid_one, "Vera Oldenburg"), None)
        .unwrap();
    let two = sync
        .save_contact(&imported_contact(uid_two, "Alex Bauer"), None)
        .unwrap();
    let all: BTreeSet<String> = [uid_one.to_owned(), uid_two.to_owned()].into();

    let created = sync.save_contact(IMPORTED_GROUP, None).unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(stored.kind.as_deref(), Some(GROUP_KIND));
    assert_eq!(member_keys(&stored), all, "after create");

    // EDS gets the members back by the id of each member card.
    let loaded = vcard_to_card(&created.vcard).unwrap();
    assert_eq!(member_keys(&loaded), [one.uid, two.uid].into());

    let renamed = created.vcard.replace("Book Club", "Reading Circle");
    sync.save_contact(&renamed, Some(created.uid.as_str()))
        .unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), all, "after an edit with no base");
}

/// RFC 9553 §2.1.6 does not require a card for each member, and Stalwart
/// stores such a member. EDS cannot show it, so a save with no base copy must
/// keep it.
#[test]
fn an_edit_with_no_base_keeps_a_member_that_names_no_card() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let uid_one = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01";
    sync.save_contact(&imported_contact(uid_one, "Vera Oldenburg"), None)
        .unwrap();
    let group = IMPORTED_GROUP.replace(
        "X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02",
        "X-EVOLUTION-MEMBER:mailto:club@example.com",
    );
    let all: BTreeSet<String> = [uid_one.to_owned(), "mailto:club@example.com".to_owned()].into();

    let created = sync.save_contact(&group, None).unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), all, "after create");

    let renamed = created.vcard.replace("Book Club", "Reading Circle");
    sync.save_contact(&renamed, Some(created.uid.as_str()))
        .unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), all, "after an edit with no base");
}

/// RFC 9553 §2.1.6 wants `true` for a member, but a server can store `false`.
/// EDS cannot show such a member, and a save with no base copy must not
/// make it active.
#[test]
fn an_edit_with_no_base_keeps_an_inactive_member_inactive() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let uid_one = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01";
    sync.save_contact(&imported_contact(uid_one, "Vera Oldenburg"), None)
        .unwrap();
    let group = IMPORTED_GROUP.replace(
        "X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02\r\n",
        "",
    );
    let created = sync.save_contact(&group, None).unwrap();
    let id = Id::from(created.uid.as_str());
    fixture.patch(&id, json!({ "members/mailto:club@example.com": false }));

    let renamed = created.vcard.replace("Book Club", "Reading Circle");
    sync.save_contact(&renamed, Some(created.uid.as_str()))
        .unwrap();
    let stored = fixture.card(&id);
    assert_eq!(
        stored.members,
        Some(
            [
                (uid_one.to_owned(), true),
                ("mailto:club@example.com".to_owned(), false)
            ]
            .into()
        ),
        "the inactive member stays inactive"
    );
}

/// RFC 8620 §1.2 allows `-` and `_` in an id, and Cyrus uses them. A member
/// named by such an id still reaches the server by its `uid`.
#[test]
fn a_member_whose_id_has_a_dash_is_sent_by_its_uid() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_ids_with_dash());
    let sync = fixture.sync();
    let member = fixture
        .seed(&fixture.ours, "Vera Oldenburg", "vera@example.com")
        .to_string();
    assert!(
        member.contains('-'),
        "the mock gives an id with a dash: {member}"
    );
    let uid = fixture.card(&Id::from(member.as_str())).uid.unwrap();

    let created = sync
        .save_contact(&group_vcard("Book Club", &[&member]), None)
        .unwrap();
    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), [uid].into());
}

/// A save with a base copy removes only the member that the user removed: not
/// one that names no card, and not one that another client added.
#[test]
fn removing_a_member_keeps_the_members_that_the_user_did_not_see() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let seed = |name: &str| {
        let id = fixture.seed(&fixture.ours, name, "someone@example.com");
        let uid = fixture.card(&id).uid.unwrap();
        (id.to_string(), uid)
    };
    let (gone, _) = seed("Vera Oldenburg");
    let (stays, stays_uid) = seed("Alex Bauer");
    let (_, remote_uid) = seed("Ines Tollow");
    let created = sync
        .save_contact(&group_vcard("Book Club", &[&gone, &stays]), None)
        .unwrap();
    let id = Id::from(created.uid.as_str());
    fixture.patch(&id, json!({"members/mailto:club@example.com": true}));
    let shown = sync.load_contact(&created.uid).unwrap().vcard;
    let base = |on_conflict| {
        Some(Base {
            vcard: &shown,
            on_conflict,
        })
    };

    // The member with no card is not a change of another client.
    sync.save_contact_since(
        base(OnConflict::Fail),
        &group_vcard("Book Club", &[&stays]),
        Some(&created.uid),
    )
    .unwrap();
    let hidden = "mailto:club@example.com".to_owned();
    assert_eq!(
        member_keys(&fixture.card(&id)),
        [stays_uid.clone(), hidden.clone()].into()
    );

    fixture.patch(&id, json!({format!("members/{remote_uid}"): true}));
    sync.save_contact_since(
        base(OnConflict::KeepLocal),
        &group_vcard("Book Club", &[&gone]),
        Some(&created.uid),
    )
    .unwrap();
    assert_eq!(
        member_keys(&fixture.card(&id)),
        [remote_uid, hidden].into(),
        "the user removed only {stays_uid}"
    );
}

/// A different member that another client added is no conflict.
#[test]
fn removing_the_last_member_keeps_one_that_another_client_added() {
    for on_conflict in [OnConflict::Fail, OnConflict::KeepServer] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let one = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let two = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
        let two_uid = fixture.card(&two).uid.unwrap();
        let created = sync
            .save_contact(&group_vcard("Book Club", &[one.as_str()]), None)
            .unwrap();
        let id = Id::from(created.uid.as_str());
        fixture.patch(&id, json!({format!("members/{two_uid}"): true}));

        let base = Base {
            vcard: &created.vcard,
            on_conflict,
        };
        let edited = group_vcard("Book Club", &[]);
        sync.save_contact_since(Some(base), &edited, Some(&created.uid))
            .unwrap();
        assert_eq!(member_keys(&fixture.card(&id)), [two_uid].into());
    }
}

/// A new name is no change of the members, so a member of another client is no conflict.
#[test]
fn a_new_name_keeps_a_member_that_another_client_added() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let one = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let two = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
    let two_uid = fixture.card(&two).uid.unwrap();
    let created = sync
        .save_contact(&group_vcard("Book Club", &[one.as_str()]), None)
        .unwrap();
    let id = Id::from(created.uid.as_str());
    fixture.patch(&id, json!({format!("members/{two_uid}"): true}));
    let before = member_keys(&fixture.card(&id));

    let base = Base {
        vcard: &created.vcard,
        on_conflict: OnConflict::Fail,
    };
    let edited = created.vcard.replace("Book Club", "Reading Circle");
    sync.save_contact_since(Some(base), &edited, Some(&created.uid))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(member_keys(&stored), before);
    assert_eq!(stored.name.unwrap().full.as_deref(), Some("Reading Circle"));
}

/// The vCard of a contact list whose members have a name and an address.
fn list_with_details(name: &str, members: &[(&Id, &str, &str)]) -> String {
    let mut text = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{name}\r\nX-EVOLUTION-LIST:TRUE\r\n");
    for (id, member, address) in members {
        text.push_str(&format!(
            "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={id};X-EVOLUTION-DEST-NAME=\"{member}\":\
             {member} <{address}>\r\n"
        ));
    }
    text.push_str("END:VCARD\r\n");
    text
}

/// The user and another client change one list. Each member follows the side that
/// changed it, and `on_conflict` decides only a member with two different addresses.
#[test]
fn each_member_of_a_list_merges_on_its_own() {
    merge_lists(OnConflict::KeepServer);
}

#[test]
fn each_member_of_a_list_merges_on_its_own_with_the_text_of_the_user() {
    merge_lists(OnConflict::KeepLocal);
}

fn merge_lists(on_conflict: OnConflict) {
    const NAMES: [&str; 4] = ["Ann", "Ben", "Cid", "Dan"];
    // The addresses of the members. An empty text is no member.
    const BASE: [&str; 4] = ["a@old", "b@old", "", ""];
    let choices = |choices: [&[&'static str]; 4]| -> Vec<[&'static str; 4]> {
        let mut all = vec![[""; 4]];
        for (at, addresses) in choices.into_iter().enumerate() {
            let with = |row: [&'static str; 4]| {
                addresses.iter().map(move |address| {
                    let mut row = row;
                    row[at] = address;
                    row
                })
            };
            all = all.into_iter().flat_map(with).collect();
        }
        all
    };
    let ours = choices([&["a@old", "", "a@ours"], &["b@old"], &["", "c@ours"], &[""]]);
    let theirs = choices([
        &["a@old", "", "a@theirs"],
        &["b@old", ""],
        &["", "c@theirs"],
        &["", "d@theirs"],
    ]);
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let ids = NAMES.map(|name| fixture.seed(&fixture.ours, name, "x@example.com"));
    let uids = ids.each_ref().map(|id| fixture.card(id).uid.unwrap());
    let vcard = |addresses: &[&str; 4]| {
        let members: Vec<_> = (0..4)
            .filter(|&at| !addresses[at].is_empty())
            .map(|at| (&ids[at], NAMES[at], addresses[at]))
            .collect();
        list_with_details("Club", &members)
    };
    let detail = |at: usize, address: &str| json!({ "name": NAMES[at], "email": address });
    let mut wrong = Vec::new();
    for (ours, theirs) in ours.iter().flat_map(|o| theirs.iter().map(move |t| (o, t))) {
        let created = sync.save_contact(&vcard(&BASE), None).unwrap();
        let id = Id::from(created.uid.as_str());
        let mut patch = serde_json::Map::new();
        for at in (0..4).filter(|&at| theirs[at] != BASE[at]) {
            let (member, address) = (!theirs[at].is_empty(), theirs[at]);
            let uid = &uids[at];
            let value = |value| if member { value } else { json!(null) };
            patch.insert(format!("members/{uid}"), value(json!(true)));
            let path = format!("{VENDOR_MEMBER_DETAILS}/{uid}");
            patch.insert(path, value(detail(at, address)));
        }
        if !patch.is_empty() {
            fixture.patch(&id, patch.into());
        }

        let base = Base {
            vcard: &created.vcard,
            on_conflict,
        };
        let saved = sync.save_contact_since(Some(base), &vcard(ours), Some(&created.uid));

        let expected: [&str; 4] = std::array::from_fn(|at| {
            let (base, ours, theirs) = (BASE[at], ours[at], theirs[at]);
            if ours == base {
                theirs
            } else if theirs == base {
                ours
            } else if ours.is_empty() || (theirs.is_empty() && !base.is_empty()) {
                ""
            } else if on_conflict == OnConflict::KeepLocal {
                ours
            } else {
                theirs
            }
        });
        let there = (0..4).filter(|&at| !expected[at].is_empty());
        let details: serde_json::Map<_, _> = there
            .clone()
            .map(|at| (uids[at].clone(), detail(at, expected[at])))
            .collect();
        let card = fixture.card(&id);
        let stored = card.extra.get(VENDOR_MEMBER_DETAILS).cloned();
        if saved.is_err()
            || member_keys(&card) != there.map(|at| uids[at].clone()).collect()
            || stored.unwrap_or_else(|| json!({})) != json!(details)
        {
            wrong.push(format!(
                "{on_conflict:?}: ours {ours:?}, theirs {theirs:?}, expected {expected:?}: \
                 {:?} {:?}, {:?}",
                card.members,
                card.extra.get(VENDOR_MEMBER_DETAILS),
                saved.err()
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// A member that the user removed after another client deleted its card
/// goes away on the server too, with its name and address.
#[test]
fn removing_a_member_whose_card_was_deleted_removes_it() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let alex = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
    let alex_uid = fixture.card(&alex).uid.unwrap();
    let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
    let alex_entry = (&alex, "Alex Bauer", "alex@example.com");
    let created = sync
        .save_contact(&list_with_details("Club", &[vera_entry, alex_entry]), None)
        .unwrap();
    let id = Id::from(created.uid.as_str());
    let shown = sync.load_contact(&created.uid).unwrap().vcard;
    fixture
        .client()
        .contact_destroy(&fixture.account_id, &vera)
        .unwrap();

    let base = Base {
        vcard: &shown,
        on_conflict: OnConflict::Fail,
    };
    let edited = list_with_details("Club", &[alex_entry]);
    sync.save_contact_since(Some(base), &edited, Some(&created.uid))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(member_keys(&stored), [alex_uid.clone()].into());
    let details = stored
        .extra
        .get(VENDOR_MEMBER_DETAILS)
        .and_then(|d| d.as_object());
    let keys: BTreeSet<&String> = details.into_iter().flat_map(|d| d.keys()).collect();
    assert_eq!(keys, [&alex_uid].into());
}

/// Another client deletes the card of a member. The user then changes the
/// address of a different member. The first member keeps its name and address,
/// and the edit is no conflict.
#[test]
fn an_address_edit_keeps_the_details_of_a_member_whose_card_was_deleted() {
    for on_conflict in [OnConflict::Fail, OnConflict::KeepLocal] {
        let fixture =
            Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let alex = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
        let vera_uid = fixture.card(&vera).uid.unwrap();
        let alex_uid = fixture.card(&alex).uid.unwrap();
        let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let alex_entry = (&alex, "Alex Bauer", "alex@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[vera_entry, alex_entry]), None)
            .unwrap();
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        fixture
            .client()
            .contact_destroy(&fixture.account_id, &vera)
            .unwrap();

        let base = Base {
            vcard: &shown,
            on_conflict,
        };
        let edited = list_with_details(
            "Club",
            &[vera_entry, (&alex, "Alex Bauer", "alex@example.org")],
        );
        let saved = sync.save_contact_since(Some(base), &edited, Some(&created.uid));
        assert!(saved.is_ok(), "{on_conflict:?}: {saved:?}");

        let stored = fixture.card(&Id::from(created.uid.as_str()));
        assert_eq!(
            stored.extra.get(VENDOR_MEMBER_DETAILS),
            Some(&json!({
                vera_uid: { "name": "Vera Oldenburg", "email": "vera@example.com" },
                alex_uid: { "name": "Alex Bauer", "email": "alex@example.org" },
            })),
            "{on_conflict:?}"
        );
    }
}

/// Another client adds a member that names no card, with a name and an
/// address. The vCard cannot show that member. A removal of an other member
/// keeps its name and address, and is no conflict.
#[test]
fn removing_a_member_keeps_the_details_of_a_member_that_the_vcard_cannot_show() {
    for on_conflict in [OnConflict::Fail, OnConflict::KeepLocal] {
        let fixture =
            Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[vera_entry]), None)
            .unwrap();
        let id = Id::from(created.uid.as_str());
        let hidden = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e09";
        let detail = json!({ "name": "Ines Tollow", "email": "ines@example.com" });
        fixture.patch(
            &id,
            json!({
                format!("members/{hidden}"): true,
                format!("{VENDOR_MEMBER_DETAILS}/{hidden}"): detail,
            }),
        );
        let shown = sync.load_contact(&created.uid).unwrap().vcard;

        let base = Base {
            vcard: &shown,
            on_conflict,
        };
        let edited = list_with_details("Club", &[]);
        sync.save_contact_since(Some(base), &edited, Some(&created.uid))
            .unwrap();

        let stored = fixture.card(&id);
        let case = format!("{on_conflict:?}");
        assert_eq!(member_keys(&stored), [hidden.to_owned()].into(), "{case}");
        assert_eq!(
            stored.extra.get(VENDOR_MEMBER_DETAILS),
            Some(&json!({ hidden: detail })),
            "{case}"
        );
    }
}

/// The removal of a member whose card was deleted keeps each other member that
/// names no card. If two such members have the same name and address, both stay.
#[test]
fn removing_a_member_whose_card_was_deleted_keeps_the_other_members_without_a_card() {
    for twin in [false, true] {
        let fixture =
            Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let vera_uid = fixture.card(&vera).uid.unwrap();
        let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[vera_entry]), None)
            .unwrap();
        let id = Id::from(created.uid.as_str());
        let detail = |name: &str, email: &str| json!({ "name": name, "email": email });
        let other = if twin {
            detail("Vera Oldenburg", "vera@example.com")
        } else {
            detail("Ines Tollow", "ines@example.com")
        };
        let hidden = "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e09";
        let path = format!("{VENDOR_MEMBER_DETAILS}/{hidden}");
        fixture.patch(
            &id,
            json!({ format!("members/{hidden}"): true, path: other }),
        );
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        fixture
            .client()
            .contact_destroy(&fixture.account_id, &vera)
            .unwrap();

        let base = Base {
            vcard: &shown,
            on_conflict: OnConflict::Fail,
        };
        sync.save_contact_since(
            Some(base),
            &list_with_details("Club", &[]),
            Some(&created.uid),
        )
        .unwrap();

        let stored = fixture.card(&id);
        let expected: BTreeSet<String> = if twin {
            [vera_uid, hidden.to_owned()].into()
        } else {
            [hidden.to_owned()].into()
        };
        assert_eq!(member_keys(&stored), expected, "twin {twin}");
        let details = stored.extra.get(VENDOR_MEMBER_DETAILS);
        assert_eq!(
            details.and_then(|d| d.get(hidden)),
            Some(&other),
            "twin {twin}"
        );
    }
}

/// The id of a contact in a local address book. The server has no card with it.
const LOCAL_ID: &str = "pas-id-5F3A9C2E00000001";

/// Saves `edited`, an edit of the list `created` whose vCard is `shown`, the
/// way `case` names: as a new list, or as an edit with or without a base.
fn save_as(
    sync: &jmap_book_sync::BookSync,
    case: &str,
    created: &str,
    shown: &str,
    edited: &str,
) -> Result<jmap_book_sync::ContactInfo, jmap_book_sync::SyncError> {
    match case {
        "create" => sync.save_contact(edited, None),
        "no base" => sync.save_contact(edited, Some(created)),
        _ => {
            let base = Base {
                vcard: shown,
                on_conflict: OnConflict::Fail,
            };
            sync.save_contact_since(Some(base), edited, Some(created))
        }
    }
}

/// An added member whose card the server does not know (a contact of a
/// local address book) stays in the list with its name and address only.
#[test]
fn an_added_member_that_names_no_card_stays_with_its_name_and_address() {
    for case in ["create", "no base", "base"] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let vera_uid = fixture.card(&vera).uid.unwrap();
        let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[vera_entry]), None)
            .unwrap();
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        let local = Id::from(LOCAL_ID);
        let local_entry = (&local, "Ines Tollow", "ines@example.com");
        let edited = list_with_details("Club", &[vera_entry, local_entry]);

        let saved = save_as(&sync, case, &created.uid, &shown, &edited).unwrap();

        let stored = fixture.card(&Id::from(saved.uid.as_str()));
        assert_eq!(member_keys(&stored), [vera_uid].into(), "{case}");
        assert_eq!(
            stored.extra.get(VENDOR_BARE_MEMBERS),
            Some(&json!([{ "name": "Ines Tollow", "email": "ines@example.com" }])),
            "{case}"
        );
    }
}

/// An added member that names no card and has no address cannot stay in the
/// list in any form. The save fails and the list on the server stays the same.
/// With no base, such a line can be an old member: see
/// `a_rename_with_no_base_keeps_a_member_with_no_address_whose_card_was_deleted`.
#[test]
fn an_added_member_with_no_card_and_no_address_refuses_the_save() {
    for case in ["create", "base"] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[vera_entry]), None)
            .unwrap();
        let id = Id::from(created.uid.as_str());
        let before = fixture.card(&id);
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        let line = format!("EMAIL;X-EVOLUTION-DEST-CONTACT-UID={LOCAL_ID}:{LOCAL_ID}\r\nEND:VCARD");
        let edited = list_with_details("Club", &[vera_entry]).replace("END:VCARD", &line);

        let error = save_as(&sync, case, &created.uid, &shown, &edited).unwrap_err();

        assert!(error.to_string().contains(LOCAL_ID), "{case}: {error}");
        assert_eq!(fixture.card(&id), before, "{case}");
    }
}

/// A rename with no base, after another client deleted the card of a member,
/// keeps that member once. The vCard still names the old id, so the member is
/// also an unknown card, but its name and address are already stored.
#[test]
fn a_rename_with_no_base_keeps_a_member_whose_card_was_deleted_once() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let vera_uid = fixture.card(&vera).uid.unwrap();
    let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
    let created = sync
        .save_contact(&list_with_details("Club", &[vera_entry]), None)
        .unwrap();
    fixture
        .client()
        .contact_destroy(&fixture.account_id, &vera)
        .unwrap();

    sync.save_contact(
        &list_with_details("Team", &[vera_entry]),
        Some(&created.uid),
    )
    .unwrap();

    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), [vera_uid].into());
    assert_eq!(stored.extra.get(VENDOR_BARE_MEMBERS), None);
}

/// An added member that names no card, with the address of a bare member of
/// the list, does not add that address a second time.
#[test]
fn an_added_member_with_the_address_of_a_bare_member_adds_no_second_entry() {
    for case in ["create", "no base", "base"] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let bare = "EMAIL;X-EVOLUTION-DEST-EMAIL=ines@example.com:ines@example.com\r\nEND:VCARD";
        let list = list_with_details("Club", &[]).replace("END:VCARD", bare);
        let created = sync.save_contact(&list, None).unwrap();
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        let local = Id::from(LOCAL_ID);
        let local_entry = (&local, "Ines Tollow", "ines@example.com");
        let edited = list_with_details("Club", &[local_entry]).replace("END:VCARD", bare);

        let saved = save_as(&sync, case, &created.uid, &shown, &edited).unwrap();

        let stored = fixture.card(&Id::from(saved.uid.as_str()));
        assert_eq!(
            stored.extra.get(VENDOR_BARE_MEMBERS),
            Some(&json!([{ "email": "ines@example.com" }])),
            "{case}"
        );
    }
}

/// With no base, a vCard line can be an old member whose card another client
/// deleted after the last load. A rename keeps that member, also when it has
/// no address, and does not fail.
#[test]
fn a_rename_with_no_base_keeps_a_member_with_no_address_whose_card_was_deleted() {
    let fixture = Fixture::start_with(jmap_mock::MockServer::builder().contact_members_any_uid());
    let sync = fixture.sync();
    let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let vera_uid = fixture.card(&vera).uid.unwrap();
    let created = sync
        .save_contact(&group_vcard("Club", &[vera.as_str()]), None)
        .unwrap();
    let shown = sync.load_contact(&created.uid).unwrap().vcard;
    fixture
        .client()
        .contact_destroy(&fixture.account_id, &vera)
        .unwrap();

    sync.save_contact(&shown.replace("Club", "Team"), Some(&created.uid))
        .unwrap();

    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(member_keys(&stored), [vera_uid].into());
    assert_eq!(stored.name.unwrap().full.as_deref(), Some("Team"));
}

/// A save with a base changes only the bare members that the user changed.
/// A bare member that another client added after the base stays, and one that
/// another client removed does not come back, and a new name from another
/// client stays. The server has no key for a bare
/// member, so the save writes the whole list.
#[test]
fn a_save_with_a_base_keeps_the_bare_members_that_another_client_changed() {
    let added_lines = [
        // A contact of a local address book.
        format!(
            "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={LOCAL_ID};X-EVOLUTION-DEST-NAME=\"Ines Tollow\":\
             Ines Tollow <ines@example.com>\r\n"
        ),
        // An address that the user typed.
        "EMAIL;X-EVOLUTION-DEST-NAME=\"Ines Tollow\";X-EVOLUTION-DEST-EMAIL=ines@example.com:\
         Ines Tollow <ines@example.com>\r\n"
            .to_owned(),
    ];
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        for added in &added_lines {
            let fixture = Fixture::start();
            let sync = fixture.sync();
            let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
            let vera_uid = fixture.card(&vera).uid.unwrap();
            let zeno = "EMAIL;X-EVOLUTION-DEST-EMAIL=zeno@example.com:zeno@example.com\r\n";
            let olaf = "EMAIL;X-EVOLUTION-DEST-EMAIL=olaf@example.com:olaf@example.com\r\n";
            let vera_entry = (&vera, "Vera Oldenburg", "vera@example.com");
            let list = list_with_details("Club", &[vera_entry])
                .replace("END:VCARD", &format!("{zeno}{olaf}END:VCARD"));
            let created = sync.save_contact(&list, None).unwrap();
            let id = Id::from(created.uid.as_str());
            let shown = sync.load_contact(&created.uid).unwrap().vcard;
            assert!(shown.contains("zeno@example.com"), "{shown}");
            let theirs = json!([
                { "name": "Olaf Tern", "email": "olaf@example.com" },
                { "name": "Yara Brook", "email": "yara@example.com" },
            ]);
            fixture.patch(&id, json!({ VENDOR_BARE_MEMBERS: theirs }));
            let edited = shown.replace("END:VCARD", &format!("{added}END:VCARD"));

            let base = Base {
                vcard: &shown,
                on_conflict,
            };
            sync.save_contact_since(Some(base), &edited, Some(&created.uid))
                .unwrap_or_else(|error| panic!("{on_conflict:?}: {error}"));

            let stored = fixture.card(&id);
            assert_eq!(member_keys(&stored), [vera_uid].into(), "{on_conflict:?}");
            assert_eq!(
                stored.extra.get(VENDOR_BARE_MEMBERS),
                Some(&json!([
                    { "name": "Olaf Tern", "email": "olaf@example.com" },
                    { "name": "Yara Brook", "email": "yara@example.com" },
                    { "name": "Ines Tollow", "email": "ines@example.com" },
                ])),
                "{on_conflict:?}, {added}"
            );
        }
    }
}

/// A list that shows two addresses, and then gets the contacts of both of them.
struct LinkedList {
    fixture: Fixture,
    id: Id,
    shown: String,
    contacts: [Id; 2],
}

const VERA: &str = "vera@example.com";
const ALEX: &str = "alex@example.com";

fn linked_list(addresses: [&str; 2]) -> LinkedList {
    let fixture = Fixture::start();
    let contacts = [
        fixture.seed(&fixture.ours, "Vera Oldenburg", VERA),
        fixture.seed(&fixture.ours, "Alex Bauer", ALEX),
    ];
    let lines = [VERA, ALEX].map(|to| format!("EMAIL;X-EVOLUTION-DEST-EMAIL={to}:{to}\r\n"));
    let list = list_with_details("Club", &[])
        .replace("END:VCARD", &format!("{}END:VCARD", lines.concat()));
    let id = Id::from(fixture.sync().save_contact(&list, None).unwrap().uid);
    let shown = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    let uids = [0, 1].map(|n| fixture.card(&contacts[n]).uid.unwrap());
    let [vera, alex] = addresses;
    fixture.patch(
        &id,
        json!({
            "members": { &uids[0]: true, &uids[1]: true },
            VENDOR_MEMBER_DETAILS: { &uids[0]: { "email": vera }, &uids[1]: { "email": alex } },
            VENDOR_BARE_MEMBERS: null,
        }),
    );
    LinkedList {
        fixture,
        id,
        shown,
        contacts,
    }
}

impl LinkedList {
    /// Saves the list with `lines` in place of its members, and gives the contacts in it.
    fn save(&self, lines: &str, on_conflict: OnConflict) -> Vec<&Id> {
        let edited = list_with_details("Club", &[]);
        let edited = edited.replace("END:VCARD", &format!("{lines}END:VCARD"));
        let base = Base {
            vcard: &self.shown,
            on_conflict,
        };
        self.fixture
            .sync()
            .save_contact_since(Some(base), &edited, Some(self.id.as_str()))
            .unwrap_or_else(|error| panic!("{on_conflict:?}: {error}"));
        let stored = self.fixture.card(&self.id);
        assert_eq!(stored.extra.get(VENDOR_BARE_MEMBERS), None);
        let members = member_keys(&stored);
        let details = stored.extra.get(VENDOR_MEMBER_DETAILS);
        let details = details
            .and_then(|all| all.as_object())
            .into_iter()
            .flatten();
        assert_eq!(
            details.map(|(uid, _)| uid.clone()).collect::<BTreeSet<_>>(),
            members
        );
        let has = |id: &&Id| members.contains(&self.fixture.card(id).uid.unwrap());
        self.contacts.iter().filter(has).collect()
    }
}

/// The contact of a removed address goes away, and the other contact stays.
#[test]
fn removing_an_address_that_got_its_contact_removes_the_contact() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let list = linked_list([VERA, ALEX]);
        let alex = format!("EMAIL;X-EVOLUTION-DEST-EMAIL={ALEX}:{ALEX}\r\n");
        assert_eq!(list.save(&alex, on_conflict), [&list.contacts[1]]);
        let list = linked_list([VERA, ALEX]);
        assert_eq!(list.save("", on_conflict), [&list.contacts[0]; 0]);
    }
}

/// The user selected the contact in place of its address.
#[test]
fn an_address_that_the_user_replaced_by_its_contact_keeps_the_contact() {
    let list = linked_list([VERA, ALEX]);
    let [vera, alex] = &list.contacts;
    let lines = format!(
        "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={vera};X-EVOLUTION-DEST-EMAIL={VERA}:{VERA}\r\n\
         EMAIL;X-EVOLUTION-DEST-EMAIL={ALEX}:{ALEX}\r\n"
    );
    assert_eq!(list.save(&lines, OnConflict::Fail), [vera, alex]);
}

/// The address got a contact, and the user selected a different one with that address.
#[test]
fn an_address_that_the_user_replaced_by_another_contact_keeps_only_that_one() {
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        let mut list = linked_list([VERA, ALEX]);
        let private = list.fixture.seed(&list.fixture.ours, "Vera Private", VERA);
        let lines = format!(
            "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={private};X-EVOLUTION-DEST-EMAIL={VERA}:{VERA}\r\n\
             EMAIL;X-EVOLUTION-DEST-EMAIL={ALEX}:{ALEX}\r\n"
        );
        list.contacts = [list.contacts[0].clone(), private.clone()];
        assert_eq!(list.save(&lines, on_conflict), [&private]);
        assert_eq!(member_keys(&list.fixture.card(&list.id)).len(), 2);
    }
}

/// Nothing tells which one of the two contacts had the address.
#[test]
fn an_address_of_two_contacts_removes_none_of_them() {
    let list = linked_list([VERA, VERA]);
    let alex = format!("EMAIL;X-EVOLUTION-DEST-EMAIL={ALEX}:{ALEX}\r\n");
    let [vera, other] = &list.contacts;
    assert_eq!(list.save(&alex, OnConflict::KeepLocal), [vera, other]);
}

/// Another client gave a shown contact the address that the user removed.
#[test]
fn a_contact_that_the_user_saw_stays_when_it_gets_the_removed_address() {
    let mut list = linked_list([VERA, ALEX]);
    let alex = list.fixture.card(&list.contacts[1]).uid.unwrap();
    let details = |email| json!({ VENDOR_MEMBER_DETAILS: { &alex: { "email": email } } });
    let mut before = details("old@example.com");
    before["members"] = json!({ &alex: true });
    before[VENDOR_BARE_MEMBERS] = json!([{ "email": ALEX }]);
    list.fixture.patch(&list.id, before);
    let shown = list.fixture.sync().load_contact(list.id.as_str());
    list.shown = shown.unwrap().vcard;
    let mut after = details(ALEX);
    after[VENDOR_BARE_MEMBERS] = json!(null);
    list.fixture.patch(&list.id, after);

    let line = format!(
        "EMAIL;X-EVOLUTION-DEST-CONTACT-UID={};X-EVOLUTION-DEST-EMAIL=old@example.com:\
         old@example.com\r\n",
        list.contacts[1]
    );
    assert_eq!(list.save(&line, OnConflict::KeepLocal), [&list.contacts[1]]);
}

/// The address did not become the contact, so the removal is of the address only.
#[test]
fn a_removed_address_that_is_still_in_the_list_keeps_a_contact_with_it() {
    let list = linked_list([VERA, ALEX]);
    let bare = json!([{ "email": VERA }]);
    list.fixture
        .patch(&list.id, json!({ VENDOR_BARE_MEMBERS: bare }));
    let alex = format!("EMAIL;X-EVOLUTION-DEST-EMAIL={ALEX}:{ALEX}\r\n");
    let [vera, other] = &list.contacts;
    assert_eq!(list.save(&alex, OnConflict::KeepLocal), [vera, other]);
}

/// The list shows a contact and also its address. The user and another client remove
/// the address, and the card of the contact can be deleted.
#[test]
fn a_contact_that_the_user_kept_stays_when_its_address_also_goes() {
    for deleted in [false, true] {
        let mut list = linked_list([VERA, ALEX]);
        let bare = json!([{ "email": VERA }]);
        list.fixture
            .patch(&list.id, json!({ VENDOR_BARE_MEMBERS: bare }));
        let shown = list.fixture.sync().load_contact(list.id.as_str());
        list.shown = shown.unwrap().vcard;
        let before = member_keys(&list.fixture.card(&list.id));
        list.fixture
            .patch(&list.id, json!({ VENDOR_BARE_MEMBERS: null }));
        if deleted {
            list.fixture
                .client()
                .contact_destroy(&list.fixture.account_id, &list.contacts[0])
                .unwrap();
        }
        let only_bare = |line: &&str| line.contains(VERA) && !line.contains("CONTACT-UID");
        let unfolded = list.shown.replace("\r\n ", "");
        assert_eq!(unfolded.lines().filter(only_bare).count(), 1);
        let edited: String = unfolded
            .lines()
            .filter(|line| !only_bare(line))
            .map(|line| format!("{line}\r\n"))
            .collect();
        let base = Base {
            vcard: &list.shown,
            on_conflict: OnConflict::KeepLocal,
        };
        list.fixture
            .sync()
            .save_contact_since(Some(base), &edited, Some(list.id.as_str()))
            .unwrap();
        let after = member_keys(&list.fixture.card(&list.id));
        assert_eq!(after, before, "deleted: {deleted}");
    }
}

/// A list from another account names its members by the ids of that account. Such an
/// id can be the id of a different person here.
#[test]
fn an_added_member_with_the_id_of_a_different_person_stays_with_its_address_only() {
    for case in ["create", "no base", "base"] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let eve = fixture.seed(&fixture.ours, "Eve Evans", "eve@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[]), None)
            .unwrap();
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        let edited = list_with_details("Club", &[(&eve, "Dora Dean", "dora@example.com")]);

        let saved = save_as(&sync, case, &created.uid, &shown, &edited).unwrap();

        let stored = fixture.card(&Id::from(saved.uid.as_str()));
        assert_eq!(member_keys(&stored), BTreeSet::new(), "{case}");
        assert_eq!(
            stored.extra.get(VENDOR_BARE_MEMBERS),
            Some(&json!([{ "name": "Dora Dean", "email": "dora@example.com" }])),
            "{case}"
        );
    }
}

/// A list keeps the old name and the old address of its members, so one of the two is enough.
#[test]
fn an_added_member_with_an_old_name_or_an_old_address_keeps_its_contact() {
    for (name, address) in [
        ("Vera Oldenburg", "old@example.com"),
        ("Vera Newman", "Vera@Example.com"),
        ("Vera Oldenburg", "vera@example.com"),
    ] {
        for case in ["create", "no base", "base"] {
            let fixture = Fixture::start();
            let sync = fixture.sync();
            let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
            let created = sync
                .save_contact(&list_with_details("Club", &[]), None)
                .unwrap();
            let shown = sync.load_contact(&created.uid).unwrap().vcard;
            let edited = list_with_details("Club", &[(&vera, name, address)]);

            let saved = save_as(&sync, case, &created.uid, &shown, &edited).unwrap();

            let stored = fixture.card(&Id::from(saved.uid.as_str()));
            let vera_uid = fixture.card(&vera).uid.unwrap();
            assert_eq!(member_keys(&stored), [vera_uid].into(), "{case} {name}");
            assert_eq!(stored.extra.get(VENDOR_BARE_MEMBERS), None, "{case} {name}");
        }
    }
}

/// Another client gave the contact a new name and a new address. The list on the
/// server names it already, so a new name of the list does not change its members.
#[test]
fn a_member_that_the_list_has_stays_when_its_contact_changed() {
    for case in ["no base", "base"] {
        let fixture = Fixture::start();
        let sync = fixture.sync();
        let vera = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let entry = (&vera, "Vera Oldenburg", "vera@example.com");
        let created = sync
            .save_contact(&list_with_details("Club", &[entry]), None)
            .unwrap();
        let shown = sync.load_contact(&created.uid).unwrap().vcard;
        let email = fixture.card(&vera).emails.unwrap().into_keys().next();
        let patch = json!({
            "name": { "full": "Vera Newman" },
            format!("emails/{}/address", email.unwrap()): "newman@example.com",
        });
        fixture.patch(&vera, patch);
        let edited = shown.replace("Club", "Team");

        save_as(&sync, case, &created.uid, &shown, &edited).unwrap();

        let stored = fixture.card(&Id::from(created.uid.as_str()));
        let vera_uid = fixture.card(&vera).uid.unwrap();
        assert_eq!(member_keys(&stored), [vera_uid].into(), "{case}");
        assert_eq!(stored.extra.get(VENDOR_BARE_MEMBERS), None, "{case}");
        assert_eq!(stored.name.unwrap().full.as_deref(), Some("Team"));
    }
}

/// The list shows a contact and also its address. The address gets a second contact,
/// and the user removes both lines.
#[test]
fn a_removed_contact_and_its_removed_address_leave_no_contact() {
    for kept_by_other in [false, true] {
        let mut list = linked_list([VERA, VERA]);
        let [vera, other] = [0, 1].map(|n| list.fixture.card(&list.contacts[n]).uid.unwrap());
        let detail = json!({ "email": VERA });
        list.fixture.patch(
            &list.id,
            json!({
                "members": { &vera: true },
                VENDOR_MEMBER_DETAILS: { &vera: detail },
                VENDOR_BARE_MEMBERS: [{ "email": VERA }],
            }),
        );
        let shown = list.fixture.sync().load_contact(list.id.as_str());
        list.shown = shown.unwrap().vcard;
        let mut members = json!({ &other: true });
        let mut details = json!({ &other: detail });
        if kept_by_other {
            members[&vera] = json!(true);
            details[&vera] = detail;
        }
        list.fixture.patch(
            &list.id,
            json!({
                "members": members,
                VENDOR_MEMBER_DETAILS: details,
                VENDOR_BARE_MEMBERS: null,
            }),
        );

        let left = list.save("", OnConflict::KeepLocal);

        assert_eq!(left, [&list.contacts[0]; 0], "both: {kept_by_other}");
    }
}
