// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The create path of `CalSync::save_component` matches a re-sent event to the
//! stored event by its UID, not to the first event that an unfiltered query returns.

mod common;

use common::Fixture;

const APPOINTMENT_A: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:appointment-aaaa@localhost\r\n\
SUMMARY:Alpha\r\n\
DTSTART;TZID=Europe/Berlin:20260115T130000\r\n\
DURATION:PT30M\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

const APPOINTMENT_B: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:appointment-bbbb@localhost\r\n\
SUMMARY:Beta\r\n\
DTSTART;TZID=Europe/Berlin:20260115T140000\r\n\
DURATION:PT30M\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

const APPOINTMENT_B_RENAMED: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:appointment-bbbb@localhost\r\n\
SUMMARY:Beta Renamed\r\n\
DTSTART;TZID=Europe/Berlin:20260115T140000\r\n\
DURATION:PT30M\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

#[test]
fn a_resend_edits_the_event_holding_its_own_uid_not_whichever_is_first() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let alpha = sync.save_component(APPOINTMENT_A, None).unwrap();
    let beta = sync.save_component(APPOINTMENT_B, None).unwrap();
    assert_ne!(alpha.uid, beta.uid);

    let resent = sync.save_component(APPOINTMENT_B_RENAMED, None).unwrap();

    assert_eq!(
        resent.uid, beta.uid,
        "a resend naming UID appointment-bbbb must edit Beta, not Alpha"
    );
    assert!(resent.icalendar.contains("SUMMARY:Beta Renamed"));

    let alpha_reloaded = sync.load_component(&alpha.uid).unwrap();
    assert!(
        alpha_reloaded.icalendar.contains("SUMMARY:Alpha"),
        "Alpha must be untouched by a resend naming Beta's UID: {}",
        alpha_reloaded.icalendar
    );
}

/// Files an event with the JSCalendar `uid` in `calendar`, as a server files an
/// invitation that came by mail.
fn file_invitation(fixture: &Fixture, calendar: &jmap_proto::Id, uid: &str) -> jmap_proto::Id {
    let mut event = jmap_proto::calendars::CalendarEvent::simple(
        calendar.clone(),
        "Filed invitation",
        "2026-01-15T15:00:00",
        "PT30M",
    );
    event.uid = Some(uid.to_owned());
    fixture
        .client()
        .event_create(&fixture.account_id, &event)
        .unwrap()
        .id
        .expect("server assigned id")
}

#[test]
fn a_load_by_the_uid_of_an_invitation_finds_the_event_the_server_filed() {
    let fixture = Fixture::start();
    let id = file_invitation(&fixture, &fixture.ours, "invitation-cccc@example.org");

    // Evolution looks up an invitation from a mail by its iCalendar UID, not by the JMAP id.
    let found = fixture
        .sync()
        .load_component("invitation-cccc@example.org")
        .expect("the filed event is found by its uid");

    assert_eq!(
        found.uid,
        id.to_string(),
        "the answer names the event by its JMAP id"
    );
    assert!(found.icalendar.contains("SUMMARY:Filed invitation"));
}

#[test]
fn a_load_by_uid_does_not_find_an_event_of_a_different_calendar() {
    let fixture = Fixture::start();
    file_invitation(&fixture, &fixture.theirs, "invitation-dddd@example.org");

    let result = fixture.sync().load_component("invitation-dddd@example.org");

    assert!(
        matches!(result, Err(jmap_cal_sync::SyncError::NotFound(_))),
        "an event of the Team calendar is not an event of Personal: {result:?}"
    );
}
