// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! EDS keeps C strings, so a NUL in a text reaches Evolution as U+FFFD. A save
//! that does not change this text keeps the text of the server.

mod common;

use common::Fixture;
use serde_json::json;

#[test]
fn a_rename_keeps_a_description_and_a_place_that_hold_a_nul() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "description": "Agenda\0and notes",
            "locations": {"l1": {"@type": "Location", "name": "Room\u{0}42"}},
        }),
    );
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    assert!(icalendar.contains("Agenda\u{fffd}and notes"), "{icalendar}");
    let before = fixture.event(&id);

    let edited = icalendar.replace("SUMMARY:Standup", "SUMMARY:Review");
    fixture
        .sync()
        .save_component(&edited, Some(id.as_str()))
        .unwrap();

    let after = fixture.event(&id);
    assert_eq!(after.title.as_deref(), Some("Review"));
    assert_eq!(after.description, before.description);
    assert_eq!(after.locations, before.locations);
}
