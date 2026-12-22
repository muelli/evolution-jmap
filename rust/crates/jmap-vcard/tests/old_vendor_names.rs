// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Releases up to 0.9.0 wrote vendor names with the prefix `evolution-jmap.org:`.
//! Contacts on servers still have them, so they must read as the current names.

use jmap_proto::contacts::ContactCard;
use jmap_vcard::contact::old_vendor_name;
use jmap_vcard::{card_to_vcard, maps_phone_feature, states_phone_feature};
use serde_json::json;

const NAMES: [&str; 7] = [
    "car",
    "isdn",
    "callback",
    "company",
    "radio",
    "telex",
    "assistant",
];

fn card(prefix: &str) -> ContactCard {
    let name = |name: &str| format!("{prefix}:{name}");
    let phones: serde_json::Map<_, _> = NAMES
        .iter()
        .map(|kind| {
            let phone = json!({"number": format!("+41 {kind}"), "features": {name(kind): true}});
            ((*kind).to_owned(), phone)
        })
        .collect();
    serde_json::from_value(json!({
        "@type": "Card",
        "version": "1.0",
        "id": "c1",
        "uid": "c1",
        "kind": "group",
        "name": {"full": "Chess Club"},
        "members": {"m1": true},
        "phones": phones,
        "anniversaries": {
            "y1": {
                "kind": "wedding",
                "date": {"year": 2019, "month": 6, "day": 1},
                name("label"): "Founded",
            },
        },
        name("listShowAddresses"): true,
        name("bareMembers"): [{"email": "guest@example.com", "name": "Guest"}],
        name("memberDetails"): {"m1": {"name": "Ada", "email": "ada@example.org"}},
        name("orphanGroups"): [{"kind": "label", "value": "Alone"}],
    }))
    .unwrap()
}

#[test]
fn old_names_give_the_same_vcard_as_the_current_names() {
    let current = card_to_vcard(&card("muelli.github.io"));
    for shown in [
        "CAR",
        "Founded",
        "guest@example.com",
        "ada@example.org",
        "Alone",
    ] {
        assert!(current.contains(shown), "{shown} in {current}");
    }
    assert_eq!(card_to_vcard(&card("evolution-jmap.org")), current);
}

#[test]
fn the_current_name_wins_over_the_old_name() {
    let mut both = card("muelli.github.io");
    let current = card_to_vcard(&both);
    both.extra
        .insert("evolution-jmap.org:listShowAddresses".into(), json!(false));
    assert_eq!(card_to_vcard(&both), current);
}

#[test]
fn an_old_phone_feature_counts_as_shown() {
    for name in NAMES {
        let old = format!("evolution-jmap.org:{name}");
        assert!(maps_phone_feature(&old), "{old}");
        assert!(
            states_phone_feature(Some(&json!({&old: true})), &old),
            "{old}"
        );
    }
    assert!(!maps_phone_feature("evolution-jmap.org:other"));
}

#[test]
fn old_names_in_only_one_part_of_the_card_are_read() {
    let whole = card("evolution-jmap.org");
    let mut only_phones = whole.clone();
    only_phones.extra.clear();
    only_phones.anniversaries = None;
    assert!(card_to_vcard(&only_phones).contains("X-EVOLUTION-TELEX"));

    let mut only_days = whole.clone();
    only_days.extra.clear();
    only_days.phones = None;
    assert!(card_to_vcard(&only_days).contains("Founded"));

    let mut only_card = whole;
    only_card.phones = None;
    only_card.anniversaries = None;
    assert!(card_to_vcard(&only_card).contains("guest@example.com"));
}

#[test]
fn only_a_current_vendor_name_has_an_old_name() {
    assert_eq!(
        old_vendor_name("muelli.github.io:car").as_deref(),
        Some("evolution-jmap.org:car")
    );
    for name in ["evolution-jmap.org:car", "example.com:car", "voice"] {
        assert_eq!(old_vendor_name(name), None, "{name}");
    }
}
