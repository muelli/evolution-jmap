// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save of an existing contact sends three edits that the vCard can state:
//! the `TYPE` of a `URL` line (RFC 9553 §2.6.3 `links` `contexts`), the
//! `CALADRURI` lines (RFC 9553 §2.4.2 `schedulingAddresses`), and the "Hide
//! addresses" box of a contact list (`X-EVOLUTION-LIST-SHOW-ADDRESSES`).
//!
//! EDS keeps the parameters of a `URL` line and every `CALADRURI` line when
//! the contact editor saves. The contact list editor writes the list line on
//! each save, `TRUE` or `FALSE`. A list with no such line reads as `FALSE`.

mod common;

use common::Fixture;
use jmap_proto::Id;
use jmap_proto::contacts::{ContactCard, Name};
use jmap_vcard::{GROUP_KIND, VENDOR_LIST_SHOW_ADDRESSES, card_to_vcard};
use serde_json::{Value, json};

const SHOW_LINE: &str = "X-EVOLUTION-LIST-SHOW-ADDRESSES";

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
            Some(if line.starts_with("X-EVOLUTION-CALADRURI") {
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
        |line| (!line.starts_with("X-EVOLUTION-CALADRURI")).then(|| line.to_owned()),
        &[],
    );

    save(&fixture, &id, &vcard);

    assert_eq!(stored(&fixture, &id, "schedulingAddresses"), Value::Null);
}

/// A contact list, created through the code under test, with `show` as the
/// stored flag (`None` for no flag).
fn contact_list(fixture: &Fixture, show: Option<bool>) -> Id {
    let mut card = ContactCard::new()
        .with_kind(GROUP_KIND)
        .with_name(Name::new("Book Club"));
    if let Some(show) = show {
        card.extra
            .insert(VENDOR_LIST_SHOW_ADDRESSES.to_owned(), Value::Bool(show));
    }
    let created = fixture
        .sync()
        .save_contact(&card_to_vcard(&card), None)
        .unwrap();
    let id = Id::from(created.uid.as_str());
    assert_eq!(
        stored(fixture, &id, VENDOR_LIST_SHOW_ADDRESSES),
        show.map_or(Value::Null, Value::Bool),
    );
    id
}

/// The vCard the contact list editor saves: one list line with `flag`.
fn list_editor_save(fixture: &Fixture, id: &Id, flag: &str) -> String {
    let line = format!("{SHOW_LINE}:{flag}");
    edited_vcard(
        fixture,
        id,
        |line| (!line.starts_with(SHOW_LINE)).then(|| line.to_owned()),
        &[&line],
    )
}

#[test]
fn a_list_that_shows_its_addresses_is_sent() {
    let fixture = Fixture::start();
    let id = contact_list(&fixture, None);

    save(&fixture, &id, &list_editor_save(&fixture, &id, "TRUE"));

    assert_eq!(
        stored(&fixture, &id, VENDOR_LIST_SHOW_ADDRESSES),
        json!(true)
    );
}

#[test]
fn a_list_that_hides_its_addresses_again_is_sent() {
    let fixture = Fixture::start();
    let id = contact_list(&fixture, Some(true));

    save(&fixture, &id, &list_editor_save(&fixture, &id, "FALSE"));

    assert_eq!(
        stored(&fixture, &id, VENDOR_LIST_SHOW_ADDRESSES),
        json!(false)
    );
}

#[test]
fn a_list_saved_with_the_default_flag_writes_no_flag() {
    let fixture = Fixture::start();
    let id = contact_list(&fixture, None);

    save(&fixture, &id, &list_editor_save(&fixture, &id, "FALSE"));

    assert_eq!(
        stored(&fixture, &id, VENDOR_LIST_SHOW_ADDRESSES),
        Value::Null
    );
}
