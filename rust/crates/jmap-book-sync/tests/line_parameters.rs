// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! A save of an existing contact sends two edits that the vCard can state:
//! the `TYPE` of a `URL` line (RFC 9553 §2.6.3 `links` `contexts`) and the
//! `CALADRURI` lines (RFC 9553 §2.4.2 `schedulingAddresses`).
//!
//! EDS keeps the parameters of a `URL` line and every `CALADRURI` line when
//! the contact editor saves.

mod common;

use common::Fixture;
use jmap_proto::Id;
use serde_json::{Value, json};

/// The vCard that EDS holds for the card, with `edit` applied to each line.
/// `edit` returns `None` to remove a line. `added` comes before `END:VCARD`.
fn edited_vcard(
    fixture: &Fixture,
    id: &Id,
    edit: impl Fn(&str) -> Option<String>,
    added: &[&str],
) -> String {
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap();
    let mut lines: Vec<String> = loaded
        .vcard
        .split("\r\n")
        .filter(|line| !line.is_empty() && *line != "END:VCARD")
        .filter_map(&edit)
        .collect();
    lines.extend(added.iter().map(|line| (*line).to_owned()));
    lines.push("END:VCARD".to_owned());
    lines.join("\r\n") + "\r\n"
}

fn save(fixture: &Fixture, id: &Id, vcard: &str) {
    fixture
        .sync()
        .save_contact(vcard, Some(id.as_str()))
        .unwrap();
}

fn stored(fixture: &Fixture, id: &Id, property: &str) -> Value {
    serde_json::to_value(fixture.card(id)).unwrap()[property].clone()
}

/// A contact with a home page that has a `private` context and a context
/// that vCard cannot state.
fn contact_with_home_page(fixture: &Fixture) -> Id {
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"links": {"site": {
            "@type": "Link",
            "uri": "https://vera.example/",
            "contexts": {"private": true, "x-club": true},
        }}}),
    );
    id
}

#[test]
fn a_link_moved_from_home_to_work_is_sent() {
    let fixture = Fixture::start();
    let id = contact_with_home_page(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| Some(line.replace("TYPE=HOME", "TYPE=WORK")),
        &[],
    );
    assert!(vcard.contains("TYPE=WORK"), "{vcard}");

    save(&fixture, &id, &vcard);

    assert_eq!(
        stored(&fixture, &id, "links")["site"]["contexts"],
        json!({"work": true, "x-club": true}),
    );
}

#[test]
fn a_link_type_removed_drops_only_the_stated_context() {
    let fixture = Fixture::start();
    let id = contact_with_home_page(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| Some(line.replace(";TYPE=HOME", "")),
        &[],
    );

    save(&fixture, &id, &vcard);

    assert_eq!(
        stored(&fixture, &id, "links")["site"]["contexts"],
        json!({"x-club": true}),
    );
}

#[test]
fn an_unrelated_edit_keeps_the_link_contexts() {
    let fixture = Fixture::start();
    let id = contact_with_home_page(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| Some(line.replace("Vera Oldenburg", "Vera Oldenburg-Kranz")),
        &[],
    );

    save(&fixture, &id, &vcard);

    let links = stored(&fixture, &id, "links");
    assert_eq!(
        links["site"]["contexts"],
        json!({"private": true, "x-club": true})
    );
    assert_eq!(links["site"]["uri"], json!("https://vera.example/"));
}

/// A contact with a preferred, labelled scheduling address.
fn contact_with_scheduling_address(fixture: &Fixture) -> Id {
    let id = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
    fixture.patch(
        &id,
        json!({"schedulingAddresses": {"office": {
            "@type": "SchedulingAddress",
            "uri": "mailto:alex@example.com",
            "pref": 1,
            "contexts": {"work": true},
        }}}),
    );
    id
}

#[test]
fn an_edited_scheduling_address_keeps_its_members() {
    let fixture = Fixture::start();
    let id = contact_with_scheduling_address(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| {
            Some(if line.starts_with("CALADRURI") {
                line.replace("mailto:alex@example.com", "mailto:alex@work.example")
            } else {
                line.to_owned()
            })
        },
        &[],
    );
    assert!(vcard.contains("mailto:alex@work.example"), "{vcard}");

    save(&fixture, &id, &vcard);

    assert_eq!(
        stored(&fixture, &id, "schedulingAddresses"),
        json!({"office": {
            "@type": "SchedulingAddress",
            "uri": "mailto:alex@work.example",
            "pref": 1,
            "contexts": {"work": true},
        }}),
    );
}

#[test]
fn an_added_scheduling_address_is_sent() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Alex Bauer", "alex@example.com");
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| Some(line.to_owned()),
        &["CALADRURI:mailto:alex@example.com"],
    );

    save(&fixture, &id, &vcard);

    let addresses = stored(&fixture, &id, "schedulingAddresses");
    let uris: Vec<&Value> = addresses
        .as_object()
        .expect("scheduling addresses stored")
        .values()
        .map(|address| &address["uri"])
        .collect();
    assert_eq!(uris, [&json!("mailto:alex@example.com")]);
}

#[test]
fn an_added_scheduling_address_keeps_the_others() {
    let fixture = Fixture::start();
    let id = contact_with_scheduling_address(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| Some(line.to_owned()),
        &["CALADRURI;X-JMAP-KEY=office:mailto:alex@home.example"],
    );

    save(&fixture, &id, &vcard);

    let addresses = stored(&fixture, &id, "schedulingAddresses");
    let addresses = addresses.as_object().expect("scheduling addresses stored");
    assert_eq!(addresses.len(), 2, "{addresses:?}");
    assert_eq!(addresses["office"]["uri"], json!("mailto:alex@example.com"));
    assert_eq!(addresses["office"]["pref"], json!(1));
    assert!(
        addresses
            .values()
            .any(|address| address["uri"] == json!("mailto:alex@home.example")),
        "{addresses:?}",
    );
}

#[test]
fn a_removed_scheduling_address_is_sent() {
    let fixture = Fixture::start();
    let id = contact_with_scheduling_address(&fixture);
    let vcard = edited_vcard(
        &fixture,
        &id,
        |line| (!line.starts_with("CALADRURI")).then(|| line.to_owned()),
        &[],
    );

    save(&fixture, &id, &vcard);

    assert_eq!(stored(&fixture, &id, "schedulingAddresses"), Value::Null);
}
