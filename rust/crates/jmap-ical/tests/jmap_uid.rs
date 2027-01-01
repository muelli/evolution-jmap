// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `X-JMAP-UID` keeps the uid of an event, with and without the escapes of a text.

use jmap_ical::event::ical_to_event;

#[test]
fn x_jmap_uid_keeps_its_separators() {
    // libical writes an `X-` property without the escapes of `,` and `;`.
    for value in [r"one\,a\;b\\c:d", r"one,a;b\\c:d"] {
        let event = ical_to_event(&format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:CE1\r\n\
             DTSTART:20261110T130000Z\r\nX-JMAP-UID:{value}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap();
        assert_eq!(event.uid.as_deref(), Some(r"one,a;b\c:d"), "{value}");
    }
}

#[test]
fn x_jmap_uid_starting_with_a_semicolon_keeps_it() {
    for value in [";uid", ";;uid", ";", ";a;b;"] {
        let event = ical_to_event(&format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:CE1\r\n\
             DTSTART:20261110T130000Z\r\nX-JMAP-UID:{value}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap();
        assert_eq!(event.uid.as_deref(), Some(value), "{value}");
    }
}
