// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! RFC 8984 §4.2.2's `descriptionContentType` follows a description edit.
//! Evolution's plain text editor removes each `X-ALT-DESC` on every save, so a
//! save with an unchanged description keeps the server's type.

mod common;

use common::Fixture;
use serde_json::{Value, json};

const HTML: &str = "<p>Agenda</p>";

fn unfolded(icalendar: &str) -> String {
    icalendar.replace("\r\n ", "")
}

/// An event with the given description and type, and its component.
fn seeded(fixture: &Fixture, description: &str, content_type: Value) -> (jmap_proto::Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({"description": description, "descriptionContentType": content_type}),
    );
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, unfolded(&icalendar))
}

fn save(fixture: &Fixture, id: &jmap_proto::Id, icalendar: &str, edited: &str) {
    assert_ne!(edited, icalendar, "the edit was not applied: {icalendar}");
    fixture
        .sync()
        .save_component(edited, Some(id.as_str()))
        .unwrap();
}

/// What Evolution's plain text editor writes: no `X-ALT-DESC` line.
fn without_alt_desc(icalendar: &str) -> String {
    icalendar
        .split_inclusive("\r\n")
        .filter(|line| !line.starts_with("X-ALT-DESC"))
        .collect()
}

fn content_type(fixture: &Fixture, id: &jmap_proto::Id) -> Option<Value> {
    fixture
        .event(id)
        .extra
        .get("descriptionContentType")
        .filter(|value| !value.is_null())
        .cloned()
}

#[test]
fn a_plain_text_edit_of_an_html_description_clears_the_type() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, HTML, json!("text/html"));
    assert!(
        icalendar.contains("X-ALT-DESC;FMTTYPE=text/html:"),
        "{icalendar}"
    );

    let edited = without_alt_desc(&icalendar).replace(
        &format!("DESCRIPTION:{HTML}\r\n"),
        "DESCRIPTION:Agenda and notes\r\n",
    );
    save(&fixture, &id, &icalendar, &edited);

    let event = fixture.event(&id);
    assert_eq!(event.description.as_deref(), Some("Agenda and notes"));
    assert_eq!(content_type(&fixture, &id), None, "plain text is not HTML");
}

#[test]
fn a_cleared_html_description_also_clears_the_type() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, HTML, json!("text/html"));

    let edited = without_alt_desc(&icalendar).replace(&format!("DESCRIPTION:{HTML}\r\n"), "");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(fixture.event(&id).description, None);
    assert_eq!(content_type(&fixture, &id), None);
}

#[test]
fn an_html_description_from_the_component_sends_its_type() {
    // Evolution's Markdown editor writes the source as `DESCRIPTION` and the
    // HTML as `X-ALT-DESC`.
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, "Agenda", Value::Null);

    let edited = icalendar.replace(
        "DESCRIPTION:Agenda\r\n",
        &format!("DESCRIPTION:*Agenda*\r\nX-ALT-DESC;FMTTYPE=text/html:{HTML}\r\n"),
    );
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(fixture.event(&id).description.as_deref(), Some(HTML));
    assert_eq!(content_type(&fixture, &id), Some(json!("text/html")));
}

#[test]
fn an_unrelated_save_without_alt_desc_keeps_the_html_type() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, HTML, json!("text/html"));

    let edited = without_alt_desc(&icalendar).replace("SUMMARY:Standup\r\n", "SUMMARY:Daily\r\n");
    save(&fixture, &id, &icalendar, &edited);

    let event = fixture.event(&id);
    assert_eq!(event.title.as_deref(), Some("Daily"));
    assert_eq!(event.description.as_deref(), Some(HTML));
    assert_eq!(content_type(&fixture, &id), Some(json!("text/html")));
}

#[test]
fn a_description_edit_that_keeps_the_type_keeps_the_servers_spelling() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, HTML, json!("text/html; charset=utf-8"));

    let edited = icalendar.replace(HTML, "<p>Agenda and notes</p>");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).description.as_deref(),
        Some("<p>Agenda and notes</p>")
    );
    assert_eq!(
        content_type(&fixture, &id),
        Some(json!("text/html; charset=utf-8"))
    );
}
