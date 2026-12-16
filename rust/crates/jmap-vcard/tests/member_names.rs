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
