// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Evolution contact editor writes each `EMAIL` and `TEL` line again with
//! only its `TYPE` parameter (`extract_email`, `extract_phone`). Thus a save
//! from the editor has no `X-JMAP-KEY` on these lines. The save must still
//! find the server entry of each line, or the parts that the vCard cannot show
//! go away.

mod common;

use common::Fixture;
use jmap_book_sync::{Base, OnConflict};
use serde_json::json;

/// Removes the group and the `X-JMAP-KEY` parameter from each `EMAIL` and `TEL`
/// line, as the contact editor does, and gives the contact a new full name.
fn as_the_editor_saves(vcard: &str) -> String {
    vcard
        .split("\r\n")
        .map(|line| {
            // The editor writes the line with no group, so `item1.TEL` becomes `TEL`.
            let ungrouped = line.split_once('.').map_or(line, |(group, rest)| {
                if group.starts_with("item") {
                    rest
                } else {
                    line
                }
            });
            if ungrouped.starts_with("EMAIL") || ungrouped.starts_with("TEL") {
                let (head, value) = ungrouped.split_once(':').expect("a value");
                let head: Vec<&str> = head
                    .split(';')
                    .filter(|param| !param.starts_with("X-JMAP-KEY="))
                    .collect();
                format!("{}:{value}", head.join(";"))
            } else if line.starts_with("FN:") {
                "FN:Vera Kranz".to_owned()
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn seeded(
    fixture: &Fixture,
    emails: serde_json::Value,
    phones: serde_json::Value,
) -> jmap_proto::Id {
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(&id, json!({"emails": emails, "phones": phones}));
    id
}

#[test]
fn an_editor_save_keeps_the_label_and_vendor_parts_of_an_email_and_a_phone() {
    for base in [false, true] {
        let fixture = Fixture::start();
        let id = seeded(
            &fixture,
            json!({"home": {"address": "vera@home.example", "contexts": {"private": true},
                            "label": "Main", "example.com:verified": true}}),
            json!({"cell": {"number": "+49 30 1234", "features": {"mobile": true},
                            "label": "Own phone", "example.com:checked": true}}),
        );
        let sync = fixture.sync();
        let loaded = sync.load_contact(id.as_str()).unwrap().vcard;
        let edited = as_the_editor_saves(&loaded);
        assert!(!edited.contains("X-JMAP-KEY=home"), "{edited}");
        let base = base.then_some(Base {
            vcard: &loaded,
            on_conflict: OnConflict::KeepLocal,
        });

        sync.save_contact_since(base, &edited, Some(id.as_str()))
            .unwrap();

        let stored = fixture.card(&id);
        let emails = stored.emails.expect("emails");
        let email = emails.get("home").unwrap_or_else(|| panic!("{emails:?}"));
        assert_eq!(email.address, "vera@home.example");
        assert_eq!(email.label(), Some("Main"), "{emails:?}");
        assert_eq!(email.extra.get("example.com:verified"), Some(&json!(true)));
        let phones = stored.phones.expect("phones");
        let phone = phones.get("cell").unwrap_or_else(|| panic!("{phones:?}"));
        assert_eq!(phone.label(), Some("Own phone"), "{phones:?}");
        assert_eq!(phone.extra.get("example.com:checked"), Some(&json!(true)));
        assert_eq!(
            stored.name.and_then(|name| name.full).as_deref(),
            Some("Vera Kranz")
        );
    }
}

#[test]
fn an_editor_save_keeps_each_label_with_its_address_when_the_order_differs_from_the_keys() {
    let fixture = Fixture::start();
    // `pref` puts the entry of `e2` first in the vCard. The editor then gives
    // its line the place of `e1`.
    let id = seeded(
        &fixture,
        json!({"e1": {"address": "first@example.com", "pref": 2, "label": "First"},
               "e2": {"address": "second@example.com", "pref": 1, "label": "Second"}}),
        json!({}),
    );
    let sync = fixture.sync();
    let loaded = sync.load_contact(id.as_str()).unwrap().vcard;
    let edited = as_the_editor_saves(&loaded);

    sync.save_contact_since(
        Some(Base {
            vcard: &loaded,
            on_conflict: OnConflict::KeepLocal,
        }),
        &edited,
        Some(id.as_str()),
    )
    .unwrap();

    let emails = fixture.card(&id).emails.expect("emails");
    let label_of = |address: &str| {
        emails
            .values()
            .find(|email| email.address == address)
            .and_then(|email| email.label().map(str::to_owned))
    };
    assert_eq!(
        label_of("first@example.com").as_deref(),
        Some("First"),
        "{emails:?}"
    );
    assert_eq!(
        label_of("second@example.com").as_deref(),
        Some("Second"),
        "{emails:?}"
    );
}

#[test]
fn an_editor_save_that_removes_the_first_email_removes_only_that_one() {
    let fixture = Fixture::start();
    let id = seeded(
        &fixture,
        json!({"e1": {"address": "one@example.com", "label": "One"},
               "e2": {"address": "two@example.com", "label": "Two"},
               "e3": {"address": "three@example.com", "label": "Three"}}),
        json!({}),
    );
    let sync = fixture.sync();
    let loaded = sync.load_contact(id.as_str()).unwrap().vcard;
    let edited: String = as_the_editor_saves(&loaded)
        .split("\r\n")
        .filter(|line| !line.ends_with(":one@example.com"))
        .collect::<Vec<_>>()
        .join("\r\n");

    sync.save_contact_since(
        Some(Base {
            vcard: &loaded,
            on_conflict: OnConflict::KeepLocal,
        }),
        &edited,
        Some(id.as_str()),
    )
    .unwrap();

    let emails = fixture.card(&id).emails.expect("emails");
    let mut kept: Vec<(String, Option<String>)> = emails
        .values()
        .map(|email| (email.address.clone(), email.label().map(str::to_owned)))
        .collect();
    kept.sort();
    assert_eq!(
        kept,
        [
            ("three@example.com".to_owned(), Some("Three".to_owned())),
            ("two@example.com".to_owned(), Some("Two".to_owned())),
        ]
    );
}
