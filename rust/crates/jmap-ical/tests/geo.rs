// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The position of an event: RFC 5545 Section 3.8.1.6's `GEO` and RFC 8984
//! Section 4.2.5's `Location.coordinates` (a `geo:` URI, RFC 5870), in both
//! directions.

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

fn with_lines(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:g1\r\nDTSTART:20260115T120000Z\r\n{lines}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn geo_lines(ics: &str) -> Vec<&str> {
    ics.lines().filter(|line| line.starts_with("GEO")).collect()
}

fn placed(location: serde_json::Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Site visit".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.locations = Some([("loc1".to_owned(), location)].into());
    event
}

#[test]
fn geo_with_a_location_becomes_the_coordinates_of_that_place() {
    let event = ical_to_event(&with_lines(
        "LOCATION:Town hall\r\nGEO:37.386013;-122.082932\r\n",
    ))
    .unwrap();

    let places = event.locations.unwrap();
    assert_eq!(places.len(), 1, "{places:?}");
    let place = places.values().next().unwrap();
    assert_eq!(place["name"], "Town hall");
    assert_eq!(place["coordinates"], "geo:37.386013,-122.082932");
}

#[test]
fn geo_without_a_location_becomes_a_place_with_only_coordinates() {
    let event = ical_to_event(&with_lines("GEO:52.52;13.405\r\n")).unwrap();

    let places = event.locations.unwrap();
    let place = places.values().next().unwrap();
    assert_eq!(
        place,
        &json!({"@type": "Location", "coordinates": "geo:52.52,13.405"})
    );
}

#[test]
fn geo_out_of_range_or_not_a_number_is_not_read() {
    for line in ["GEO:91;0\r\n", "GEO:0;181\r\n", "GEO:north;east\r\n"] {
        let event = ical_to_event(&with_lines(line)).unwrap();
        assert!(event.locations.is_none(), "{line}: {:?}", event.locations);
    }
}

#[test]
fn coordinates_are_written_as_geo() {
    let ics = event_to_ical(&placed(json!({
        "@type": "Location",
        "name": "Town hall",
        "coordinates": "geo:37.386013,-122.082932",
    })));

    assert_eq!(
        geo_lines(&ics),
        ["GEO;X-JMAP-KEY=loc1:37.386013;-122.082932"],
        "{ics}"
    );
}

#[test]
fn altitude_and_uri_parameters_are_left_out_of_geo() {
    let ics = event_to_ical(&placed(json!({
        "@type": "Location",
        "coordinates": "geo:48.2010,16.3695,183;crs=wgs84;u=40",
    })));

    assert_eq!(
        geo_lines(&ics),
        ["GEO;X-JMAP-KEY=loc1:48.2010;16.3695"],
        "{ics}"
    );
}

#[test]
fn coordinates_that_are_not_a_geo_uri_are_not_written() {
    for coordinates in ["https://example.com/map", "geo:91,0", "geo:a,b", "geo:1"] {
        let ics = event_to_ical(&placed(json!({
            "@type": "Location",
            "name": "Somewhere",
            "coordinates": coordinates,
        })));
        assert!(geo_lines(&ics).is_empty(), "{coordinates}: {ics}");
    }
}

#[test]
fn coordinates_survive_a_round_trip() {
    let event = placed(json!({
        "@type": "Location",
        "name": "Town hall",
        "coordinates": "geo:-33.8688,151.2093",
    }));

    let back = ical_to_event(&event_to_ical(&event)).unwrap();

    assert_eq!(back.locations, event.locations);
}

#[test]
fn a_place_with_only_coordinates_survives_a_round_trip() {
    let event = placed(json!({"@type": "Location", "coordinates": "geo:52.52,13.405"}));

    let back = ical_to_event(&event_to_ical(&event)).unwrap();

    assert_eq!(back.locations, event.locations);
}
