// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `mainLocationId` selection when drawing `LOCATION` and `GEO` for multi-location
//! events (RFC 8984 Section 4.2.5 and jscalendarbis Section 3.2.6).

use std::collections::BTreeMap;

use jmap_ical::event::{drawn_geo, drawn_place};
use jmap_ical::{event_to_ical, maps_locations};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Value, json};

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "")
}

fn lines_matching(ics: &str, prefix: &str) -> Vec<String> {
    unfolded(ics)
        .lines()
        .filter(|line| line.starts_with(prefix))
        .map(str::to_owned)
        .collect()
}

fn base_event(locations: BTreeMap<String, Value>, main_location_id: Option<&str>) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.id = Some(Id::from("evt-main-loc"));
    event.title = Some("All Hands".to_owned());
    event.start = Some("2026-07-01T10:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.locations = Some(locations);
    event.main_location_id = main_location_id.map(Id::from);
    event
}

#[test]
fn main_location_id_picks_non_first_location_for_location_and_geo() {
    let locations = BTreeMap::from([
        (
            "a-overflow".to_owned(),
            json!({
                "@type": "Location",
                "name": "Overflow Room",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "z-main".to_owned(),
            json!({
                "@type": "Location",
                "name": "Main Auditorium",
                "coordinates": "geo:48.1351,11.5820"
            }),
        ),
    ]);
    let event = base_event(locations, Some("z-main"));

    assert_eq!(
        drawn_place(&event),
        Some((&"z-main".to_owned(), "Main Auditorium"))
    );
    assert_eq!(
        drawn_geo(&event),
        Some((&"z-main".to_owned(), "48.1351", "11.5820"))
    );
    assert!(
        !maps_locations(event.locations.as_ref().unwrap()),
        "multi-location map stays protected from overwrite"
    );

    let ics = event_to_ical(&event);
    assert_eq!(
        lines_matching(&ics, "LOCATION"),
        vec!["LOCATION;X-JMAP-KEY=z-main:Main Auditorium"]
    );
    assert_eq!(
        lines_matching(&ics, "GEO"),
        vec!["GEO;X-JMAP-KEY=z-main:48.1351;11.5820"]
    );
}

#[test]
fn main_location_id_without_coordinates_falls_back_for_geo_only() {
    let locations = BTreeMap::from([
        (
            "a-campus".to_owned(),
            json!({
                "@type": "Location",
                "name": "North Campus",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "z-room".to_owned(),
            json!({
                "@type": "Location",
                "name": "Main Hall"
            }),
        ),
    ]);
    let event = base_event(locations, Some("z-room"));

    assert_eq!(
        drawn_place(&event),
        Some((&"z-room".to_owned(), "Main Hall"))
    );
    assert_eq!(
        drawn_geo(&event),
        Some((&"a-campus".to_owned(), "52.5200", "13.4050"))
    );

    let ics = event_to_ical(&event);
    assert_eq!(
        lines_matching(&ics, "LOCATION"),
        vec!["LOCATION;X-JMAP-KEY=z-room:Main Hall"]
    );
    assert_eq!(
        lines_matching(&ics, "GEO"),
        vec!["GEO;X-JMAP-KEY=a-campus:52.5200;13.4050"]
    );
}

#[test]
fn main_location_id_without_name_falls_back_for_location_only() {
    let locations = BTreeMap::from([
        (
            "a-named".to_owned(),
            json!({
                "@type": "Location",
                "name": "Lobby",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "z-pin".to_owned(),
            json!({
                "@type": "Location",
                "name": "",
                "coordinates": "geo:48.1351,11.5820"
            }),
        ),
    ]);
    let event = base_event(locations, Some("z-pin"));

    assert_eq!(drawn_place(&event), Some((&"a-named".to_owned(), "Lobby")));
    assert_eq!(
        drawn_geo(&event),
        Some((&"z-pin".to_owned(), "48.1351", "11.5820"))
    );

    let ics = event_to_ical(&event);
    assert_eq!(
        lines_matching(&ics, "LOCATION"),
        vec!["LOCATION;X-JMAP-KEY=a-named:Lobby"]
    );
    assert_eq!(
        lines_matching(&ics, "GEO"),
        vec!["GEO;X-JMAP-KEY=z-pin:48.1351;11.5820"]
    );
}

#[test]
fn dangling_main_location_id_falls_back_to_first_usable_entry() {
    let locations = BTreeMap::from([
        (
            "a-empty".to_owned(),
            json!({
                "@type": "Location",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "b-room".to_owned(),
            json!({
                "@type": "Location",
                "name": "Room B",
                "coordinates": "geo:48.1351,11.5820"
            }),
        ),
    ]);
    let event = base_event(locations, Some("nonexistent"));

    assert_eq!(drawn_place(&event), Some((&"b-room".to_owned(), "Room B")));
    assert_eq!(
        drawn_geo(&event),
        Some((&"a-empty".to_owned(), "52.5200", "13.4050"))
    );
}

#[test]
fn absent_main_location_id_keeps_key_order_selection() {
    let locations = BTreeMap::from([
        (
            "a-first".to_owned(),
            json!({
                "@type": "Location",
                "name": "Room A",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "z-second".to_owned(),
            json!({
                "@type": "Location",
                "name": "Room Z",
                "coordinates": "geo:48.1351,11.5820"
            }),
        ),
    ]);
    let event = base_event(locations, None);

    assert_eq!(drawn_place(&event), Some((&"a-first".to_owned(), "Room A")));
    assert_eq!(
        drawn_geo(&event),
        Some((&"a-first".to_owned(), "52.5200", "13.4050"))
    );
}

#[test]
fn detached_recurrence_instance_inherits_main_location_id() {
    let locations = BTreeMap::from([
        (
            "a-overflow".to_owned(),
            json!({
                "@type": "Location",
                "name": "Overflow Room",
                "coordinates": "geo:52.5200,13.4050"
            }),
        ),
        (
            "z-main".to_owned(),
            json!({
                "@type": "Location",
                "name": "Main Auditorium",
                "coordinates": "geo:48.1351,11.5820"
            }),
        ),
    ]);
    let mut event = base_event(locations, Some("z-main"));
    let mut rule = RecurrenceRule::default();
    rule.frequency = "weekly".to_owned();
    rule.count = Some(3);
    event.recurrence_rule = Some(rule);
    event.recurrence_overrides = Some(BTreeMap::from([
        (
            "2026-07-08T10:00:00".to_owned(),
            json!({ "title": "All Hands (Special)" }),
        ),
        (
            "2026-07-15T10:00:00".to_owned(),
            json!({
                "locations": {
                    "b-override": {
                        "@type": "Location",
                        "name": "Studio 2"
                    }
                }
            }),
        ),
    ]));

    let ics = event_to_ical(&event);
    // Master VEVENT + first detached occurrence inherit z-main; second overrides locations.
    assert_eq!(
        lines_matching(&ics, "LOCATION"),
        vec![
            "LOCATION;X-JMAP-KEY=z-main:Main Auditorium",
            "LOCATION;X-JMAP-KEY=z-main:Main Auditorium",
            "LOCATION;X-JMAP-KEY=b-override:Studio 2",
        ]
    );
    assert_eq!(
        lines_matching(&ics, "GEO"),
        vec![
            "GEO;X-JMAP-KEY=z-main:48.1351;11.5820",
            "GEO;X-JMAP-KEY=z-main:48.1351;11.5820",
        ]
    );
}
