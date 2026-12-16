// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `CALADRURI` (`schedulingAddresses`) visibility predicate,
//! whitespace and carriage-return guards, and preference ordering.

use std::collections::BTreeMap;

use jmap_proto::contacts::{ContactCard, SchedulingAddress};
use jmap_vcard::{card_to_vcard, states_scheduling_address, vcard_to_card};

fn unfolded(vcard: &str) -> String {
    vcard.replace("\r\n ", "").replace("\r\n\t", "")
}

fn caladruri_lines(vcard: &str) -> Vec<String> {
    unfolded(vcard)
        .lines()
        .filter(|line| line.starts_with("X-EVOLUTION-CALADRURI"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn states_scheduling_address_is_reexported_and_guards_unroundtrippable_uris() {
    assert!(states_scheduling_address(&SchedulingAddress::new(
        "mailto:vera-calendar@example.com"
    )));
    assert!(states_scheduling_address(&SchedulingAddress::new(
        "https://calendar.example/vera"
    )));

    assert!(!states_scheduling_address(&SchedulingAddress::new("")));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        " mailto:vera@example.com"
    )));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        "mailto:vera@example.com "
    )));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        "\tmailto:vera@example.com"
    )));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        "mailto:vera@example.com\n"
    )));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        "mailto:vera@example.com\r\n"
    )));
    assert!(!states_scheduling_address(&SchedulingAddress::new(
        "mailto:vera\r@example.com"
    )));
}

#[test]
fn scheduling_addresses_with_edge_whitespace_or_cr_are_skipped_both_ways() {
    let mut scheduling = BTreeMap::new();
    scheduling.insert(
        "s1".to_owned(),
        SchedulingAddress::new("mailto:valid@example.com"),
    );
    scheduling.insert(
        "s2".to_owned(),
        SchedulingAddress::new(" mailto:leading@example.com"),
    );
    scheduling.insert(
        "s3".to_owned(),
        SchedulingAddress::new("mailto:trailing@example.com "),
    );
    scheduling.insert(
        "s4".to_owned(),
        SchedulingAddress::new("mailto:cr@example.com\r\n"),
    );
    let mut card = ContactCard::default();
    card.scheduling_addresses = Some(scheduling);

    let vcard = card_to_vcard(&card);
    assert_eq!(
        caladruri_lines(&vcard),
        vec!["X-EVOLUTION-CALADRURI;X-JMAP-KEY=s1;VALUE=URI:mailto:valid@example.com"]
    );

    let imported = vcard_to_card(concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Vera Oldenburg\r\n",
        "CALADRURI;X-JMAP-KEY=s1:mailto:valid@example.com\r\n",
        "CALADRURI;X-JMAP-KEY=s2: mailto:leading@example.com\r\n",
        "CALADRURI;X-JMAP-KEY=s3:mailto:trailing@example.com \r\n",
        "END:VCARD\r\n",
    ))
    .expect("parse");
    let map = imported.scheduling_addresses.expect("schedulingAddresses");
    assert_eq!(map.keys().collect::<Vec<_>>(), vec!["s1"]);
    assert_eq!(map["s1"].uri, "mailto:valid@example.com");
}

#[test]
fn scheduling_addresses_emit_in_pref_then_key_order() {
    let mut scheduling = BTreeMap::new();
    scheduling.insert(
        "s1".to_owned(),
        SchedulingAddress::new("mailto:unranked@example.com"),
    );
    scheduling.insert(
        "s2".to_owned(),
        SchedulingAddress::new("mailto:second@example.com").with_pref(2),
    );
    scheduling.insert(
        "s3".to_owned(),
        SchedulingAddress::new("mailto:first-b@example.com").with_pref(1),
    );
    scheduling.insert(
        "s0".to_owned(),
        SchedulingAddress::new("mailto:first-a@example.com").with_pref(1),
    );
    let mut card = ContactCard::default();
    card.scheduling_addresses = Some(scheduling);

    let vcard = card_to_vcard(&card);
    assert_eq!(
        caladruri_lines(&vcard),
        vec![
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s0;VALUE=URI:mailto:first-a@example.com",
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s3;VALUE=URI:mailto:first-b@example.com",
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s2;VALUE=URI:mailto:second@example.com",
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s1;VALUE=URI:mailto:unranked@example.com",
        ]
    );
}

#[test]
fn vcard4_caladruri_pref_rank_orders_exported_lines() {
    let imported = vcard_to_card(concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Ada Lovelace\r\n",
        "CALADRURI;PREF=2:mailto:secondary@example.com\r\n",
        "CALADRURI;PREF=1:mailto:primary@example.com\r\n",
        "END:VCARD\r\n",
    ))
    .expect("parse vCard 4.0 CALADRURI");

    let map = imported.scheduling_addresses.as_ref().expect("map");
    assert_eq!(map["s1"].pref, Some(2));
    assert_eq!(map["s2"].pref, Some(1));

    let vcard = card_to_vcard(&imported);
    assert_eq!(
        caladruri_lines(&vcard),
        vec![
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s2;VALUE=URI:mailto:primary@example.com",
            "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s1;VALUE=URI:mailto:secondary@example.com",
        ]
    );

    let reread = vcard_to_card(&vcard).expect("re-parse");
    let reread_map = reread.scheduling_addresses.expect("re-read map");
    assert_eq!(reread_map["s1"].uri, "mailto:secondary@example.com");
    assert_eq!(reread_map["s2"].uri, "mailto:primary@example.com");
}

/// Property names that the vCard 3.0 writer of EDS 3.60 keeps (RFC 2426 and RFC 2739).
const VCARD_30_PROPERTIES: &[&str] = &[
    "BEGIN",
    "END",
    "NAME",
    "PROFILE",
    "SOURCE",
    "FN",
    "N",
    "NICKNAME",
    "PHOTO",
    "BDAY",
    "ADR",
    "LABEL",
    "TEL",
    "EMAIL",
    "MAILER",
    "TZ",
    "GEO",
    "TITLE",
    "ROLE",
    "LOGO",
    "AGENT",
    "ORG",
    "CATEGORIES",
    "NOTE",
    "PRODID",
    "REV",
    "SORT-STRING",
    "SOUND",
    "UID",
    "URL",
    "VERSION",
    "CLASS",
    "KEY",
    "FBURL",
    "CAPURI",
    "CALURI",
];

/// Drops each line as the vCard 3.0 writer of EDS 3.60 does: a property that is not an
/// `X-` name and not in [`VCARD_30_PROPERTIES`] goes.
fn as_eds_360_writes_vcard_30(vcard: &str) -> String {
    unfolded(vcard)
        .split("\r\n")
        .filter(|line| {
            let head = line.split([';', ':']).next().unwrap_or_default();
            let name = head.rsplit('.').next().unwrap_or_default();
            name.is_empty()
                || name.to_ascii_uppercase().starts_with("X-")
                || VCARD_30_PROPERTIES.contains(&name.to_ascii_uppercase().as_str())
        })
        .map(|line| format!("{line}\r\n"))
        .collect::<String>()
        .trim_end_matches("\r\n\r\n")
        .to_owned()
}

#[test]
fn scheduling_addresses_survive_the_vcard_30_writer_of_eds_360() {
    let mut scheduling = BTreeMap::new();
    let mut primary = SchedulingAddress::new("mailto:primary@example.com");
    primary.pref = Some(1);
    scheduling.insert("s2".to_owned(), primary);
    scheduling.insert(
        "s1".to_owned(),
        SchedulingAddress::new("https://calendar.example/vera"),
    );
    let mut card = ContactCard::new();
    card.uid = Some("urn:uuid:sched-eds360".to_owned());
    card.scheduling_addresses = Some(scheduling);

    let written = card_to_vcard(&card);
    let kept = as_eds_360_writes_vcard_30(&written);
    let back = vcard_to_card(&kept).expect("parse the text that EDS 3.60 keeps");

    let addresses = back
        .scheduling_addresses
        .unwrap_or_else(|| panic!("no scheduling address left in:\n{kept}"));
    assert_eq!(addresses.len(), 2, "{kept}");
    assert_eq!(addresses["s2"].uri, "mailto:primary@example.com");
    assert_eq!(addresses["s1"].uri, "https://calendar.example/vera");
}

#[test]
fn x_evolution_caladruri_reads_as_a_scheduling_address() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "UID:urn:uuid:sched-x-evolution\r\n",
        "X-EVOLUTION-CALADRURI;X-JMAP-KEY=s4;VALUE=URI:mailto:renamed@example.com\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse X-EVOLUTION-CALADRURI");
    let addresses = card.scheduling_addresses.expect("scheduling addresses");
    assert_eq!(addresses.len(), 1);
    assert_eq!(addresses["s4"].uri, "mailto:renamed@example.com");
}
