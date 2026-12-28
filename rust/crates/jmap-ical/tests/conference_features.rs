// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `FEATURE` parameter of a `CONFERENCE` line (RFC 7986 §6.3).

use jmap_ical::ical_to_event;
use serde_json::{Value, json};

fn features(parameter: &str) -> Value {
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
         DTSTART:20260904T210000Z\r\n\
         CONFERENCE;VALUE=URI;{parameter};X-JMAP-KEY=v:https://meet.example.com/a\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let places = ical_to_event(&ics).unwrap().virtual_locations.unwrap();
    places["v"]["features"].clone()
}

#[test]
fn each_spelling_of_two_features_reads_the_same() {
    // The third one is how libical writes the first one.
    for parameter in [
        "FEATURE=AUDIO,VIDEO",
        "FEATURE=AUDIO;FEATURE=VIDEO",
        "FEATURE=\"AUDIO,VIDEO\"",
    ] {
        assert_eq!(
            features(parameter),
            json!({ "audio": true, "video": true }),
            "{parameter}"
        );
    }
}
