// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests [`jmap_cal_sync::is_cancellation`], which tells a cancelled meeting
//! from a guest whom the organizer removed (RFC 5546 3.2.5).

use jmap_cal_sync::is_cancellation;

fn message(method: &str, statuses: &[&str]) -> String {
    let events: String = statuses
        .iter()
        .map(|status| format!("BEGIN:VEVENT\r\nUID:a@localhost\r\n{status}END:VEVENT\r\n"))
        .collect();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n\
         BEGIN:VTIMEZONE\r\nTZID:Z\r\nEND:VTIMEZONE\r\n{events}END:VCALENDAR\r\n"
    )
}

const CANCELLED: &str = "STATUS:CANCELLED\r\n";

#[test]
fn a_cancel_of_each_event_is_a_cancellation() {
    assert!(is_cancellation(&message("CANCEL", &[CANCELLED])));
    assert!(is_cancellation(&message(
        "cancel",
        &["STATUS:cancelled\r\n"]
    )));
    assert!(is_cancellation(&message("CANCEL", &[CANCELLED, CANCELLED])));
}

#[test]
fn a_cancel_that_does_not_cancel_each_event_is_none() {
    assert!(!is_cancellation(&message("CANCEL", &[])));
    assert!(!is_cancellation(&message("CANCEL", &[""])));
    assert!(!is_cancellation(&message(
        "CANCEL",
        &["STATUS:CONFIRMED\r\n"]
    )));
    assert!(!is_cancellation(&message("CANCEL", &[CANCELLED, ""])));
}

#[test]
fn a_different_method_is_no_cancellation() {
    assert!(!is_cancellation(&message("REQUEST", &[CANCELLED])));
    assert!(!is_cancellation("this is not iCalendar"));
}
