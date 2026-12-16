// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save keeps the parts of a name and of a contact list that the vCard
//! cannot show. The user did not see them, so their absence is not an edit.

mod common;

use common::Fixture;
use jmap_proto::Id;
use jmap_vcard::{VENDOR_BARE_MEMBERS, VENDOR_MEMBER_DETAILS};
use serde_json::json;

/// The vCard of the stored card with each line that `drop` matches removed,
/// and `from` replaced by `to`. This is how Evolution saves an edit.
fn edit(fixture: &Fixture, uid: &str, drop: &[&str], from: &str, to: &str) -> String {
    let loaded = fixture.sync().load_contact(uid).unwrap();
    loaded
        .vcard
        .split("\r\n")
        .filter(|line| !drop.iter().any(|prefix| line.starts_with(prefix)))
        .collect::<Vec<_>>()
        .join("\r\n")
        .replace(from, to)
}

#[test]
fn clearing_the_name_keeps_its_default_separator() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(&id, json!({"name/defaultSeparator": " "}));

    let vcard = edit(
        &fixture,
        id.as_str(),
        &["FN", "N:", "N;", "X-EVOLUTION-FILE-AS"],
        "",
        "",
    );
    fixture
        .sync()
        .save_contact(&vcard, Some(id.as_str()))
        .unwrap();

    let stored = fixture.card(&id);
    let name = stored.name.expect("the separator keeps the name");
    assert_eq!(name.full, None, "the cleared name goes");
    assert_eq!(name.default_separator.as_deref(), Some(" "));
}

/// A group card with one shown member, extra fields in its entry, the details
/// of a key that is not a member, and a bare destination with no address.
/// The vCard shows none of these extras.
fn group_with_hidden_parts(fixture: &Fixture) -> (Id, String) {
    let member = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let member_uid = fixture.card(&member).uid.unwrap();
    let vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Book Club\r\nX-EVOLUTION-LIST:TRUE\r\n\
         EMAIL;X-EVOLUTION-DEST-CONTACT-UID={member};X-EVOLUTION-DEST-NAME=\"Vera O.\":\
         Vera O. <vera@example.com>\r\nEND:VCARD\r\n"
    );
    let created = fixture.sync().save_contact(&vcard, None).unwrap();
    let id = Id::from(created.uid.as_str());
    fixture.patch(
        &id,
        json!({
            VENDOR_MEMBER_DETAILS: {
                member_uid.clone(): {"name": "Vera O.", "email": "vera@example.com", "note": "x"},
                "urn:uuid:gone": {"name": "Ghost", "email": "ghost@example.com"},
            },
            VENDOR_BARE_MEMBERS: [
                {"name": " Out", "email": "out@example.com", "note": "y"},
                {"name": "No Address"},
            ],
        }),
    );
    (id, member_uid)
}

#[test]
fn renaming_a_contact_list_keeps_the_member_details_it_cannot_show() {
    let fixture = Fixture::start();
    let (id, _) = group_with_hidden_parts(&fixture);
    let before = fixture.card(&id);

    let vcard = edit(
        &fixture,
        id.as_str(),
        &[],
        "FN:Book Club",
        "FN:Reading Circle",
    );
    fixture
        .sync()
        .save_contact(&vcard, Some(id.as_str()))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(
        stored.name.as_ref().unwrap().full.as_deref(),
        Some("Reading Circle")
    );
    assert_eq!(
        stored.extra.get(VENDOR_MEMBER_DETAILS),
        before.extra.get(VENDOR_MEMBER_DETAILS),
    );
    assert_eq!(
        stored.extra.get(VENDOR_BARE_MEMBERS),
        before.extra.get(VENDOR_BARE_MEMBERS),
    );
}

#[test]
fn a_changed_member_name_keeps_the_other_fields_of_its_entry() {
    let fixture = Fixture::start();
    let (id, member_uid) = group_with_hidden_parts(&fixture);

    let vcard = edit(&fixture, id.as_str(), &[], "Vera O.", "Vera Oldenburg");
    fixture
        .sync()
        .save_contact(&vcard, Some(id.as_str()))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(
        stored.extra.get(VENDOR_MEMBER_DETAILS),
        Some(&json!({
            member_uid: {"name": "Vera Oldenburg", "email": "vera@example.com", "note": "x"},
            "urn:uuid:gone": {"name": "Ghost", "email": "ghost@example.com"},
        })),
    );
}

#[test]
fn a_removed_bare_destination_goes_and_the_hidden_one_stays() {
    let fixture = Fixture::start();
    let (id, _) = group_with_hidden_parts(&fixture);

    let vcard = edit(
        &fixture,
        id.as_str(),
        &["EMAIL;X-EVOLUTION-DEST-EMAIL"],
        "",
        "",
    );
    assert!(!vcard.contains("out@example.com"), "{vcard}");
    fixture
        .sync()
        .save_contact(&vcard, Some(id.as_str()))
        .unwrap();

    let stored = fixture.card(&id);
    assert_eq!(
        stored.extra.get(VENDOR_BARE_MEMBERS),
        Some(&json!([{"name": "No Address"}])),
    );
}

#[test]
fn a_removed_member_takes_its_details_with_it() {
    let fixture = Fixture::start();
    let (id, member_uid) = group_with_hidden_parts(&fixture);

    let vcard = edit(
        &fixture,
        id.as_str(),
        &["EMAIL;X-EVOLUTION-DEST-CONTACT-UID"],
        "",
        "",
    );
    fixture
        .sync()
        .save_contact(&vcard, Some(id.as_str()))
        .unwrap();

    let stored = fixture.card(&id);
    assert!(
        !stored
            .members
            .iter()
            .flatten()
            .any(|(k, _)| *k == member_uid),
        "{stored:?}"
    );
    assert_eq!(
        stored.extra.get(VENDOR_MEMBER_DETAILS),
        Some(&json!({"urn:uuid:gone": {"name": "Ghost", "email": "ghost@example.com"}})),
    );
}
