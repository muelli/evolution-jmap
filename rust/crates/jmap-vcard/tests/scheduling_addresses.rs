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
        .filter(|line| line.starts_with("CALADRURI"))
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
        vec!["CALADRURI;X-JMAP-KEY=s1:mailto:valid@example.com"]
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
            "CALADRURI;X-JMAP-KEY=s0:mailto:first-a@example.com",
            "CALADRURI;X-JMAP-KEY=s3:mailto:first-b@example.com",
            "CALADRURI;X-JMAP-KEY=s2:mailto:second@example.com",
            "CALADRURI;X-JMAP-KEY=s1:mailto:unranked@example.com",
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
            "CALADRURI;X-JMAP-KEY=s2:mailto:primary@example.com",
            "CALADRURI;X-JMAP-KEY=s1:mailto:secondary@example.com",
        ]
    );

    let reread = vcard_to_card(&vcard).expect("re-parse");
    let reread_map = reread.scheduling_addresses.expect("re-read map");
    assert_eq!(reread_map["s1"].uri, "mailto:secondary@example.com");
    assert_eq!(reread_map["s2"].uri, "mailto:primary@example.com");
}
