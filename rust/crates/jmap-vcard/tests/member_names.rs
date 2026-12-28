// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every member of a vCard 4.0 group reaches `members` (RFC 9553 §2.1.6).
//!
//! EDS 3.60 gives a backend vCard 3.0 text. Its converter renames the vCard 4.0
//! `KIND` and `MEMBER` properties to `X-EVOLUTION-KIND` and
//! `X-EVOLUTION-MEMBER`, and adds `X-EVOLUTION-LIST:TRUE` for a group.

use jmap_vcard::{GROUP_KIND, vcard_to_card};

/// The 3.0 text that EDS 3.60 makes from a vCard 4.0 group with two members.
#[test]
fn x_evolution_member_lines_from_eds_reach_members() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Book Club\r\n",
        "X-EVOLUTION-KIND:group\r\n",
        "X-EVOLUTION-LIST:TRUE\r\n",
        "X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01\r\n",
        "X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("the card parses");
    assert_eq!(card.kind.as_deref(), Some(GROUP_KIND));
    let members: Vec<&str> = card
        .members
        .iter()
        .flatten()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(
        members,
        [
            "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01",
            "urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e02",
        ]
    );
}

/// RFC 6350 §6.6.5 allows `MEMBER` only on a group, also with the EDS name.
#[test]
fn an_x_evolution_member_line_on_an_individual_is_not_a_member() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Example\r\n",
        "X-EVOLUTION-MEMBER:urn:uuid:9d3c1f52-7a40-4b0e-9a8e-2f6b1c0d4e01\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("the card parses");
    assert_eq!(card.kind, None);
    assert_eq!(card.members, None);
}

/// The text value of each `EMAIL` line, with the vCard escapes undone.
fn email_values(vcard: &str) -> Vec<String> {
    vcard
        .replace("\r\n ", "")
        .split("\r\n")
        .filter(|line| line.starts_with("EMAIL"))
        .map(|line| {
            let (_, value) = line.rsplit_once(':').expect("a value");
            let mut text = String::new();
            let mut chars = value.chars();
            while let Some(c) = chars.next() {
                match (c, c == '\\') {
                    (_, true) => text.extend(chars.next()),
                    (c, false) => text.push(c),
                }
            }
            text
        })
        .collect()
}

/// EDS reads the value of a list line as an address list
/// (`camel_address_unformat`) and takes the first address. A name with a
/// comma or a quote mark must thus be a quoted phrase (RFC 5322 §3.2.4).
#[test]
fn a_member_name_with_a_comma_or_a_quote_mark_is_a_quoted_phrase() {
    let card: jmap_proto::contacts::ContactCard = serde_json::from_value(serde_json::json!({
        "@type": "Card",
        "version": "1.0",
        "kind": "group",
        "name": {"full": "Team"},
        "members": {"urn:uuid:m1": true, "urn:uuid:m2": true},
        "muelli.github.io:memberDetails": {
            "urn:uuid:m1": {"name": "Doe, Jane", "email": "jane@example.com"},
            "urn:uuid:m2": {"name": "Pat Example", "email": "pat@example.com"}
        },
        "muelli.github.io:bareMembers": [
            {"name": "Roe, \"Rick\" <boss@example.com>", "email": "rick@example.com"}
        ]
    }))
    .expect("a card");

    let vcard = jmap_vcard::card_to_vcard(&card);

    let mut values = email_values(&vcard);
    values.sort();
    assert_eq!(
        values,
        [
            r#""Doe, Jane" <jane@example.com>"#,
            r#""Roe, \"Rick\" <boss@example.com>" <rick@example.com>"#,
            "Pat Example <pat@example.com>",
        ],
        "{vcard}"
    );
}

/// A server id can name a different contact in another account, but this `uid` cannot.
#[test]
fn the_uid_of_a_member_card_comes_back_from_the_vcard() {
    for uid in ["urn:uuid:dora", "a \"b\"; c", "dora@example.com"] {
        let mut group = jmap_proto::contacts::ContactCard::new().with_kind(jmap_vcard::GROUP_KIND);
        group.members = Some([("C1".to_owned(), true)].into());
        let details = serde_json::json!({ "C1": { "uid": uid } });
        group.extra.insert(
            jmap_vcard::VENDOR_MEMBER_DETAILS.to_owned(),
            details.clone(),
        );

        let vcard = jmap_vcard::card_to_vcard(&group);
        let read = jmap_vcard::vcard_to_card(&vcard).unwrap();

        assert_eq!(read.members, group.members, "{vcard}");
        let expected = details["C1"]["uid"].as_str().unwrap().replace('"', "'");
        let found = read.extra[jmap_vcard::VENDOR_MEMBER_DETAILS]["C1"]["uid"].as_str();
        assert_eq!(
            found.map(|uid| uid.replace('"', "'")),
            Some(expected),
            "{vcard}"
        );
        assert!(
            read.extra[jmap_vcard::VENDOR_MEMBER_DETAILS]["C1"]
                .get("email")
                .is_none()
        );
    }
}
