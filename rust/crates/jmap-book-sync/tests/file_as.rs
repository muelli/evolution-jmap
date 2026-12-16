// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card with no explicit file-as gets one derived from its name.
//!
//! Evolution's contact editor refuses to enable Save after an edit to any
//! field but the name itself (and Company) unless File under is non-empty
//! (`sensitize_ok` in `e-contact-editor.c`). `jmap_vcard::card_to_vcard`
//! only ever states `X-EVOLUTION-FILE-AS` for a group card's own name or an
//! explicit `fileAs`, so a plain JMAP-sourced contact loads with it blank,
//! and a user who edits, say, its categories without first touching the
//! name can never save that edit. Defaulting it here, before rendering,
//! gives such a card the same starting point a contact created inside
//! Evolution itself would have had. The derived value must differ from the
//! card's `full` name string, never equal it: a GUI scenario that finds the
//! Contact Editor's Full Name field by its current content (`text_field` in
//! `ci/gui-scenario/contact_photo.py`) would otherwise find the file-as
//! combo's own entry just as well, and silently edit the wrong one.

mod common;

use common::Fixture;
use serde_json::json;

#[test]
fn a_card_with_no_file_as_gets_one_derived_from_its_full_name() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");

    let (_, contacts) = fixture.sync().list_existing().unwrap();

    assert!(
        contacts[0]
            .vcard
            .contains("X-EVOLUTION-FILE-AS:Categories\\, Cara"),
        "vcard: {}",
        contacts[0].vcard
    );
}

/// The vCard of the stored card with `from` replaced by `to`, as Evolution
/// saves an edit.
fn edit(fixture: &Fixture, id: &jmap_proto::Id, from: &str, to: &str) -> String {
    let vcard = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    assert!(vcard.contains(from), "vcard: {vcard}");
    vcard.replace(from, to)
}

fn save(fixture: &Fixture, id: &jmap_proto::Id, vcard: &str) {
    fixture
        .sync()
        .save_contact(vcard, Some(id.as_str()))
        .unwrap();
}

fn name_file_as(fixture: &Fixture, id: &jmap_proto::Id) -> Option<serde_json::Value> {
    fixture.card(id).name?.extra.get("fileAs").cloned()
}

#[test]
fn a_file_under_edit_reaches_the_server() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");

    let vcard = edit(
        &fixture,
        &id,
        "X-EVOLUTION-FILE-AS:Categories\\, Cara",
        "X-EVOLUTION-FILE-AS:Cara C.",
    );
    save(&fixture, &id, &vcard);

    assert_eq!(name_file_as(&fixture, &id), Some(json!("Cara C.")));
}

#[test]
fn a_file_under_edit_replaces_the_servers_file_as() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");
    fixture.patch(&id, json!({"name/fileAs": "Old"}));

    let vcard = edit(
        &fixture,
        &id,
        "X-EVOLUTION-FILE-AS:Old",
        "X-EVOLUTION-FILE-AS:New",
    );
    save(&fixture, &id, &vcard);

    assert_eq!(name_file_as(&fixture, &id), Some(json!("New")));
}

#[test]
fn the_derived_file_as_is_not_written_by_an_other_edit() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");

    let vcard = edit(&fixture, &id, "cara@example.com", "cara@example.org");
    save(&fixture, &id, &vcard);

    assert_eq!(name_file_as(&fixture, &id), None);
    assert_eq!(
        fixture
            .card(&id)
            .emails
            .unwrap()
            .values()
            .next()
            .unwrap()
            .address,
        "cara@example.org"
    );
}

#[test]
fn a_file_under_that_follows_a_name_edit_is_not_written() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");

    // Evolution updates a default File under when the name changes.
    let vcard = edit(&fixture, &id, "FN:Cara Categories", "FN:Cara Colours").replace(
        "X-EVOLUTION-FILE-AS:Categories\\, Cara",
        "X-EVOLUTION-FILE-AS:Colours\\, Cara",
    );
    save(&fixture, &id, &vcard);

    let name = fixture.card(&id).name.unwrap();
    assert_eq!(name.full.as_deref(), Some("Cara Colours"));
    assert_eq!(name.extra.get("fileAs"), None);
}

#[test]
fn a_file_as_of_the_card_is_shown_and_edited_where_it_is() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");
    fixture.patch(&id, json!({"fileAs": "Card, Level"}));

    let vcard = edit(
        &fixture,
        &id,
        "X-EVOLUTION-FILE-AS:Card\\, Level",
        "X-EVOLUTION-FILE-AS:New",
    );
    save(&fixture, &id, &vcard);

    let card = fixture.card(&id);
    assert_eq!(card.extra.get("fileAs"), Some(&json!("New")));
    assert_eq!(card.name.unwrap().extra.get("fileAs"), None);
}

#[test]
fn an_unchanged_save_of_a_card_with_no_name_writes_no_name() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Cara Categories", "cara@example.com");
    fixture.patch(&id, json!({"name": null, "fileAs": "Nobody, A"}));

    let vcard = edit(&fixture, &id, "cara@example.com", "cara@example.org");
    save(&fixture, &id, &vcard);

    let card = fixture.card(&id);
    assert_eq!(card.name, None);
    assert_eq!(card.extra.get("fileAs"), Some(&json!("Nobody, A")));
}
