// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-event colour (`COLOR`, RFC 7986 Section 5.9) on the save path.

mod common;

use common::Fixture;
use serde_json::json;

fn coloured(fixture: &Fixture, color: &str) -> (jmap_proto::Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(&id, json!({"color": color}));
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, icalendar)
}

#[test]
fn a_new_colour_reaches_the_server() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let icalendar = sync.load_component(id.as_str()).unwrap().icalendar;
    assert!(!icalendar.contains("COLOR"), "{icalendar}");

    let edited = icalendar.replace("SUMMARY:Standup", "SUMMARY:Standup\r\nCOLOR:seagreen");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(fixture.event(&id).color.as_deref(), Some("seagreen"));
}

#[test]
fn a_changed_colour_replaces_the_server_colour() {
    let fixture = Fixture::start();
    let (id, icalendar) = coloured(&fixture, "teal");
    assert!(icalendar.contains("COLOR:teal\r\n"), "{icalendar}");

    let edited = icalendar.replace("COLOR:teal", "COLOR:orangered");
    fixture
        .sync()
        .save_component(&edited, Some(id.as_str()))
        .unwrap();

    assert_eq!(fixture.event(&id).color.as_deref(), Some("orangered"));
}

#[test]
fn removing_the_colour_clears_it_on_the_server() {
    let fixture = Fixture::start();
    let (id, icalendar) = coloured(&fixture, "teal");

    let edited = icalendar.replace("COLOR:teal\r\n", "");
    fixture
        .sync()
        .save_component(&edited, Some(id.as_str()))
        .unwrap();

    assert_eq!(fixture.event(&id).color, None);
}

#[test]
fn a_hexadecimal_colour_is_not_shown_and_survives_an_unrelated_edit() {
    let fixture = Fixture::start();
    let (id, icalendar) = coloured(&fixture, "#336699");
    assert!(!icalendar.contains("COLOR"), "{icalendar}");

    let edited = icalendar.replace("SUMMARY:Standup", "SUMMARY:Standup (short)");
    fixture
        .sync()
        .save_component(&edited, Some(id.as_str()))
        .unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup (short)"));
    assert_eq!(stored.color.as_deref(), Some("#336699"));
}

#[test]
fn an_unchanged_colour_sends_no_patch() {
    let fixture = Fixture::start();
    let (id, icalendar) = coloured(&fixture, "teal");
    let current = fixture.event(&id);
    let edited = jmap_ical::ical_to_event(&icalendar).unwrap();

    assert!(jmap_cal_sync::patch::diff(&current, &edited).is_empty());
}
