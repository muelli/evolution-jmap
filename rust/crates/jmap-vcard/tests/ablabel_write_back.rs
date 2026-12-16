// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A custom `label` goes back to the vCard as an Apple `X-ABLabel` group.
//! Without it, an export or a read from an empty cache loses the label.

use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::{Value, json};

/// An Apple card with a custom label on each property that has a `label`.
/// The `TYPE=OTHER` lines have the shape that the Evolution importer makes.
const APPLE_CARD: &str = concat!(
    "BEGIN:VCARD\r\n",
    "VERSION:3.0\r\n",
    "FN:Label Keeper\r\n",
    "item1.EMAIL;TYPE=INTERNET;TYPE=OTHER:keeper@uni.example\r\n",
    "item1.X-ABLabel:Uni\r\n",
    "item2.EMAIL;TYPE=INTERNET;TYPE=WORK:keeper@club.example\r\n",
    "item2.X-ABLabel:Chess Club\r\n",
    "item3.TEL;TYPE=VOICE:+41 44 000 00 00\r\n",
    "item3.X-ABLabel:Holiday Flat\r\n",
    "item4.ADR;TYPE=OTHER:;;Main Street 1;Basel;;4000;Switzerland\r\n",
    "item4.X-ABLabel:Summer House\r\n",
    "item5.URL:https://keeper.example/\r\n",
    "item5.X-ABLabel:Portfolio\r\n",
    "item6.CALURI:https://keeper.example/cal.ics\r\n",
    "item6.X-ABLabel:Team Calendar\r\n",
    "item7.IMPP:xmpp:keeper@chat.example\r\n",
    "item7.X-ABLabel:Chat Server\r\n",
    "item8.X-ABDATE:2019-06-01\r\n",
    "item8.X-ABLabel:Graduation\r\n",
    "END:VCARD\r\n",
);

const LABELLED: [&str; 7] = [
    "emails",
    "phones",
    "addresses",
    "links",
    "calendars",
    "onlineServices",
    "anniversaries",
];

fn labels_of(card: &Value, property: &str) -> Vec<String> {
    let mut labels: Vec<String> = card[property]
        .as_object()
        .into_iter()
        .flat_map(|entries| entries.values())
        .filter_map(|entry| {
            entry
                .get("label")
                .or_else(|| entry.get("evolution-jmap.org:label"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();
    labels.sort();
    labels
}

#[test]
fn every_custom_label_survives_a_write_and_a_read() {
    let imported = serde_json::to_value(vcard_to_card(APPLE_CARD).expect("parse")).expect("json");
    for property in LABELLED {
        assert!(
            !labels_of(&imported, property).is_empty(),
            "{property} has its label after the import: {imported:#}"
        );
    }

    let written = card_to_vcard(&vcard_to_card(APPLE_CARD).expect("parse"));
    let read_back =
        serde_json::to_value(vcard_to_card(&written).expect("parse written card")).expect("json");
    for property in LABELLED {
        assert_eq!(
            labels_of(&read_back, property),
            labels_of(&imported, property),
            "{property} label after a write and a read of:\n{written}"
        );
    }
}

#[test]
fn a_label_from_the_server_is_written_as_an_apple_group() {
    let card = serde_json::from_value(json!({
        "@type": "Card",
        "version": "1.0",
        "uid": "urn:uuid:label-writer",
        "name": {"full": "Server Labels"},
        "emails": {
            "e1": {"address": "one@example.com", "label": "Uni"},
            "e2": {"address": "two@example.com", "label": "Choir"},
        },
        "addresses": {
            "a1": {"components": [{"kind": "locality", "value": "Basel"}], "label": "Summer House"},
        },
    }))
    .expect("card");
    let written = card_to_vcard(&card);
    let lines: Vec<&str> = written.lines().collect();

    for (property, label) in [
        ("EMAIL", "Uni"),
        ("EMAIL", "Choir"),
        ("ADR", "Summer House"),
    ] {
        let label_line = lines
            .iter()
            .find(|line| line.ends_with(&format!(".X-ABLabel:{label}")))
            .unwrap_or_else(|| panic!("no X-ABLabel for {label} in:\n{written}"));
        let group = label_line.split('.').next().expect("group");
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(&format!("{group}.{property};"))),
            "{property} line in group {group} of:\n{written}"
        );
    }

    let groups: std::collections::BTreeSet<&str> = lines
        .iter()
        .filter(|line| line.contains(".X-ABLabel:"))
        .map(|line| line.split('.').next().expect("group"))
        .collect();
    assert_eq!(groups.len(), 3, "one group per label in:\n{written}");
}

#[test]
fn a_card_with_no_label_has_no_group() {
    let card = vcard_to_card(concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Plain\r\n",
        "EMAIL;TYPE=WORK:plain@example.com\r\n",
        "item1.TEL:+41 44 000 00 01\r\n",
        "item1.X-ABLabel:_$!<Other>!$_\r\n",
        "END:VCARD\r\n",
    ))
    .expect("parse");
    let written = card_to_vcard(&card);
    assert!(!written.contains("X-ABLabel"), "{written}");
}
