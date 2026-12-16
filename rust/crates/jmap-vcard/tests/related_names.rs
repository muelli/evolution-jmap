// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every text relation of a vCard reaches `relatedTo` (RFC 9553 §2.1.8,
//! RFC 9555 §2.9.5).
//!
//! EDS 3.60 gives a backend vCard 3.0 text. Its converter renames the vCard 4.0
//! `RELATED` property to `X-EVOLUTION-RELATED` and keeps `TYPE` and `VALUE`.

use jmap_proto::contacts::Relation;
use jmap_vcard::vcard_to_card;
use std::collections::BTreeMap;

fn relations(vcard: &str) -> BTreeMap<String, Vec<String>> {
    let card = vcard_to_card(vcard).expect("the card parses");
    card.related_to
        .unwrap_or_default()
        .into_iter()
        .map(|(name, relation): (String, Relation)| {
            let kinds = relation.relation.unwrap_or_default().into_keys().collect();
            (name, kinds)
        })
        .collect()
}

fn kinds(list: &[&str]) -> Vec<String> {
    list.iter().map(|kind| (*kind).to_owned()).collect()
}

/// The 3.0 text that EDS 3.60 makes from a vCard 4.0 card with a spouse and
/// two children.
#[test]
fn x_evolution_related_lines_from_eds_reach_related_to() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Example\r\n",
        "X-EVOLUTION-RELATED;TYPE=SPOUSE;VALUE=TEXT:Sam Example\r\n",
        "X-EVOLUTION-RELATED;TYPE=CHILD;VALUE=TEXT:Kim Example\r\n",
        "X-EVOLUTION-RELATED;TYPE=CHILD;VALUE=TEXT:Lee Example\r\n",
        "END:VCARD\r\n",
    );
    assert_eq!(
        relations(vcard),
        BTreeMap::from([
            ("Kim Example".to_owned(), kinds(&["child"])),
            ("Lee Example".to_owned(), kinds(&["child"])),
            ("Sam Example".to_owned(), kinds(&["spouse"])),
        ])
    );
}

/// A line with two types states two relations to one person.
#[test]
fn every_type_of_a_related_line_is_a_relation() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Example\r\n",
        "X-EVOLUTION-RELATED;TYPE=FATHER,PARENT;VALUE=TEXT:Max Example\r\n",
        "X-EVOLUTION-RELATED;TYPE=MOTHER;TYPE=PARENT;VALUE=TEXT:Eva Example\r\n",
        "END:VCARD\r\n",
    );
    assert_eq!(
        relations(vcard),
        BTreeMap::from([
            ("Eva Example".to_owned(), kinds(&["mother", "parent"])),
            ("Max Example".to_owned(), kinds(&["father", "parent"])),
        ])
    );
}

/// A vCard 4.0 file read with no EDS conversion gives the same relations.
#[test]
fn every_type_of_a_vcard_4_related_line_is_a_relation() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Pat Example\r\n",
        "RELATED;TYPE=FATHER,PARENT;VALUE=TEXT:Max Example\r\n",
        "RELATED;TYPE=PARTNER,FRIEND;VALUE=TEXT:Sam Example\r\n",
        "END:VCARD\r\n",
    );
    assert_eq!(
        relations(vcard),
        BTreeMap::from([
            ("Max Example".to_owned(), kinds(&["father", "parent"])),
            ("Sam Example".to_owned(), kinds(&["friend", "spouse"])),
        ])
    );
}

/// A relation with no type is a `contact`, as for `RELATED`.
#[test]
fn an_x_evolution_related_line_with_no_type_is_a_contact() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Pat Example\r\n",
        "X-EVOLUTION-RELATED;VALUE=TEXT:Robin Example\r\n",
        "END:VCARD\r\n",
    );
    assert_eq!(
        relations(vcard),
        BTreeMap::from([("Robin Example".to_owned(), kinds(&["contact"]))])
    );
}
