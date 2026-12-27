// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The create path of `CalSync::save_component` matches a re-sent event to the
//! stored event by its UID, not to the first event that an unfiltered query returns.

mod common;

use common::Fixture;
use common::spoil::{Flaw, Spoil, spoiled_client};
use jmap_cal_sync::{Base, Itip, OnConflict, SyncError};
use jmap_mock::MockServer;
use jmap_proto::Id;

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

/// Servers whose `CalendarEvent/get` neither gives an iCalendar `UID` as an id
/// nor names it as not found: one like Stalwart, one like Cyrus.
fn servers_silent_about_a_uid() -> [Fixture; 2] {
    [
        Fixture::start_with(MockServer::builder().event_get_omits_foreign_ids()),
        Fixture::start_with(MockServer::builder().event_get_finds_uids()),
    ]
}

#[test]
fn a_load_by_uid_finds_the_event_when_the_get_is_silent_about_the_uid() {
    for fixture in servers_silent_about_a_uid() {
        let id = file_invitation(&fixture, &fixture.ours, "invitation-eeee@example.org");
        let theirs = file_invitation(&fixture, &fixture.theirs, "invitation-ffff@example.org");
        let sync = fixture.sync();

        let found = sync.load_component("invitation-eeee@example.org").unwrap();
        assert_eq!(found.uid, id.to_string());

        let other = sync.load_component("invitation-ffff@example.org");
        assert!(
            other.is_err(),
            "{theirs} is in the Team calendar: {other:?}"
        );
        assert!(sync.load_component("invitation-gggg@example.org").is_err());
    }
}

/// No answer about an event does not tell that it is gone. With `NotFound`, the
/// backend would remove the cached copy.
#[test]
fn a_load_without_an_answer_and_without_a_match_is_not_reported_as_gone() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let spoil = Spoil::default();
    let sync = fixture.sync_with(spoiled_client(fixture.server.origin(), &spoil));
    spoil.add(id.as_str(), Flaw::leave_out());

    let error = sync.load_component(id.as_str()).unwrap_err();

    assert!(
        matches!(&error, SyncError::Client(jmap_client::Error::Protocol(message)) if message.contains(id.as_str())),
        "{error:?}"
    );
}

/// The ways of an event through Evolution: an event made offline, sent again,
/// found by its `UID`, edited, received again from a mail, and deleted.
#[test]
fn an_event_made_with_a_uid_can_be_edited_and_deleted_when_the_get_is_silent_about_the_uid() {
    for fixture in servers_silent_about_a_uid() {
        let sync = fixture.sync().with_server_scheduling(true);
        let created = sync.save_component(APPOINTMENT_B, None).unwrap();
        let id = Id::from(created.uid.as_str());
        let sent_again = sync.save_component(APPOINTMENT_B, None).unwrap();
        assert_eq!(sent_again.uid, created.uid);

        let loaded = sync.load_component("appointment-bbbb@localhost").unwrap();
        assert_eq!(loaded.uid, created.uid);
        let base = Base {
            icalendar: &loaded.icalendar,
            on_conflict: OnConflict::Fail,
        };
        let edited = loaded.icalendar.replace("SUMMARY:Beta", "SUMMARY:Gamma");
        sync.save_component_since(Some(base), &edited, Some(&loaded.uid), Itip::Send)
            .unwrap();
        assert_eq!(fixture.event(&id).title.as_deref(), Some("Gamma"));

        let received = Itip::Received { reply: false };
        let again = sync
            .save_component_with(APPOINTMENT_B_RENAMED, None, received)
            .unwrap();
        assert_eq!(again.uid, created.uid);
        assert_eq!(fixture.event(&id).title.as_deref(), Some("Beta Renamed"));

        sync.remove_component_with(&loaded.uid, Itip::Suppress)
            .unwrap();
        assert!(sync.load_component("appointment-bbbb@localhost").is_err());
    }
}

/// EDS gives a local `UID` as the id only for an edit of an event that it did
/// not upload yet. Such a save and a delete never touch another event.
#[test]
fn an_edit_and_a_delete_by_uid_are_refused_when_the_get_is_silent_about_the_uid() {
    for fixture in servers_silent_about_a_uid() {
        let id = file_invitation(&fixture, &fixture.ours, "appointment-bbbb@localhost");
        let sync = fixture.sync().with_server_scheduling(true);

        let saved = sync.save_component(APPOINTMENT_B, Some("appointment-bbbb@localhost"));
        assert!(saved.is_err(), "{saved:?}");
        let removed = sync.remove_component_with("appointment-bbbb@localhost", Itip::Suppress);
        assert!(removed.is_err(), "{removed:?}");

        let stored = fixture.event(&id);
        assert_eq!(stored.title.as_deref(), Some("Filed invitation"));
    }
}

/// Two servers do not name an unknown `UID` in the answer to a get. The event is gone, as the
/// user wanted: an error would keep the offline delete in the queue.
#[test]
fn a_delete_of_an_event_that_is_gone_succeeds_when_the_get_is_silent_about_it() {
    for fixture in servers_silent_about_a_uid() {
        let removed = fixture
            .sync()
            .remove_component("appointment-bbbb@localhost");
        assert!(removed.is_ok(), "{removed:?}");
    }
}

/// A delete by a local iCalendar UID gets `notFound`, but the server holds an
/// event with that UID under its own id. The delete is not done, so it must
/// not look done.
#[test]
fn a_delete_by_the_uid_of_an_event_the_server_holds_is_not_reported_as_done() {
    let fixture = Fixture::start();
    let id = file_invitation(&fixture, &fixture.ours, "appointment-bbbb@localhost");
    let sync = fixture.sync();

    let removed = sync.remove_component("appointment-bbbb@localhost");

    assert!(removed.is_err(), "{removed:?}");
    assert_eq!(
        fixture.event(&id).title.as_deref(),
        Some("Filed invitation")
    );
}
