// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An edit of a whole series that has an occurrence of its own.
//!
//! EDS keeps the `VEVENT` of the occurrence as it is and sends it with the changed
//! series. The occurrence then still states the old values of the series.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_proto::Id;
use serde_json::{Value, json};

const MOVED: &str = "2026-01-20T09:00:00";

/// A daily series with a guest, a place and one occurrence that has `instance`.
fn seed(fixture: &Fixture, instance: Value) -> Id {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "locations": {"room": {"@type": "Location", "name": "Room A"}},
            "participants": {"ann": {
                "@type": "Participant",
                "name": "Ann",
                "calendarAddress": "mailto:ann@example.com",
                "roles": {"attendee": true},
            }},
            "recurrenceOverrides": {MOVED: instance},
        }),
    );
    id
}

/// The document with `from` replaced by `to` in the series only.
fn in_the_series(icalendar: &str, from: &str, to: &str) -> String {
    let occurrence = icalendar.rfind("BEGIN:VEVENT").expect("two components");
    let (series, rest) = icalendar.split_at(occurrence);
    assert!(
        rest.contains("RECURRENCE-ID"),
        "the occurrence comes last: {icalendar}"
    );
    assert!(series.contains(from), "{series}");
    format!("{}{rest}", series.replacen(from, to, 1))
}

/// The document with `from` replaced by `to` in the occurrence only.
fn in_the_occurrence(icalendar: &str, from: &str, to: &str) -> String {
    let occurrence = icalendar.rfind("BEGIN:VEVENT").expect("two components");
    let (series, rest) = icalendar.split_at(occurrence);
    assert!(rest.contains(from), "{rest}");
    format!("{series}{}", rest.replacen(from, to, 1))
}

fn occurrence(fixture: &Fixture, id: &Id) -> Value {
    fixture.event(id).recurrence_overrides.expect("overrides")[MOVED].clone()
}

#[test]
fn a_new_title_of_the_series_also_applies_to_a_moved_occurrence() {
    let fixture = Fixture::start();
    let moved = json!({"start": "2026-01-20T11:00:00"});
    let id = seed(&fixture, moved.clone());
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(fixture.event(&id).title.as_deref(), Some("Daily"));
    assert_eq!(occurrence(&fixture, &id), moved);
    assert_eq!(saved.icalendar.matches("SUMMARY:Daily").count(), 2);
}

#[test]
fn a_guest_and_a_room_of_the_series_also_apply_to_a_moved_occurrence() {
    let fixture = Fixture::start();
    let moved = json!({"start": "2026-01-20T11:00:00"});
    let id = seed(&fixture, moved.clone());
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, ":Room A", ":Room B");
    let edited = in_the_series(
        &edited,
        "END:VEVENT",
        "ATTENDEE;CN=Bob:mailto:bob@example.com\r\nEND:VEVENT",
    );
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.participants.expect("guests").len(), 2);
    assert_eq!(occurrence(&fixture, &id), moved);
}

#[test]
fn a_new_length_and_title_since_a_base_also_apply_to_a_moved_occurrence() {
    let fixture = Fixture::start();
    let id = seed(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    let sync = fixture.sync();
    let base = sync.load_component(id.as_str()).unwrap().icalendar;
    // A different client moves the occurrence again. The user did not touch it.
    let moved = json!({"start": "2026-01-20T12:00:00"});
    fixture.patch(&id, json!({"recurrenceOverrides": {MOVED: moved}}));

    let edited = in_the_series(&base, "DURATION:PT1H", "DURATION:PT2H");
    let edited = in_the_series(&edited, "SUMMARY:Standup", "SUMMARY:Daily");
    sync.save_component_since(
        Some(Base {
            icalendar: &base,
            on_conflict: OnConflict::Fail,
        }),
        &edited,
        Some(id.as_str()),
        Itip::Send,
    )
    .unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.duration.as_deref(), Some("PT2H"));
    assert_eq!(stored.title.as_deref(), Some("Daily"));
    assert_eq!(occurrence(&fixture, &id), moved);
}

/// The occurrence after the series moves from Berlin to New York.
fn occurrence_after_a_new_zone(instance: Value, edit: (&str, &str)) -> Value {
    let fixture = Fixture::start();
    let id = seed(&fixture, instance);
    fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=America/New_York");
    let edited = in_the_occurrence(&edited, edit.0, edit.1);
    sync.save_component(&edited, Some(id.as_str())).unwrap();
    assert_eq!(
        fixture.event(&id).time_zone.as_deref(),
        Some("America/New_York")
    );
    occurrence(&fixture, &id)
}

#[test]
fn a_moved_occurrence_keeps_its_time_when_the_series_gets_a_new_zone() {
    // 11:00 in Berlin is not 11:00 in New York.
    let berlin = |start: &str| json!({"start": start, "timeZone": "Europe/Berlin"});
    let moved = json!({"start": "2026-01-20T11:00:00"});
    assert_eq!(
        occurrence_after_a_new_zone(moved.clone(), ("T110000", "T110000")),
        berlin("2026-01-20T11:00:00")
    );
    assert_eq!(
        occurrence_after_a_new_zone(moved, ("T110000", "T120000")),
        berlin("2026-01-20T12:00:00")
    );
}

#[test]
fn an_occurrence_at_the_time_of_the_series_gets_its_new_zone() {
    let titled = json!({"title": "Board"});
    assert_eq!(
        occurrence_after_a_new_zone(titled.clone(), ("Board", "Board")),
        titled
    );
}

#[test]
fn an_occurrence_keeps_its_own_title_when_the_series_gets_a_new_one() {
    let fixture = Fixture::start();
    let own = json!({"title": "Standup with the board"});
    let id = seed(&fixture, own.clone());
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    // The new title of the series is the title that the occurrence has.
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Standup with the board");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(occurrence(&fixture, &id), own);
}

#[test]
fn an_edit_of_the_occurrence_beside_one_of_the_series_sends_only_the_edited_part() {
    let fixture = Fixture::start();
    let id = seed(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    let edited = in_the_occurrence(&edited, ":Room A", ":Room B");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    let stored = occurrence(&fixture, &id);
    assert_eq!(stored["start"], "2026-01-20T11:00:00");
    assert_eq!(stored["locations"]["room"]["name"], "Room B", "{stored}");
    assert_eq!(stored.get("title"), None, "{stored}");
}

#[test]
fn an_occurrence_made_equal_to_the_old_series_reaches_the_server() {
    let fixture = Fixture::start();
    let id = seed(&fixture, json!({"title": "Standup with the board"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    let edited = in_the_occurrence(&edited, "SUMMARY:Standup with the board", "SUMMARY:Standup");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(occurrence(&fixture, &id), json!({"title": "Standup"}));
}

#[test]
fn an_occurrence_made_equal_to_the_new_series_has_no_value_of_its_own() {
    let fixture = Fixture::start();
    let id = seed(
        &fixture,
        json!({"start": "2026-01-20T11:00:00", "title": "Standup with the board"}),
    );
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    let edited = in_the_occurrence(&edited, "SUMMARY:Standup with the board", "SUMMARY:Daily");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T11:00:00"})
    );
}

#[test]
fn an_occurrence_that_a_received_message_states_is_taken_as_stated() {
    // The organizer sends the full meeting, so the old title of the occurrence is meant.
    let fixture = Fixture::start();
    let id = seed(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T11:00:00", "title": "Standup"})
    );
}

/// The rules of the zone, as the backend adds them to the text that EDS saves.
const BERLIN: &str = "BEGIN:VTIMEZONE\r\n\
TZID:Europe/Berlin\r\n\
BEGIN:DAYLIGHT\r\n\
TZOFFSETFROM:+0100\r\n\
TZOFFSETTO:+0200\r\n\
DTSTART:19700329T020000\r\n\
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\n\
END:DAYLIGHT\r\n\
BEGIN:STANDARD\r\n\
TZOFFSETFROM:+0200\r\n\
TZOFFSETTO:+0100\r\n\
DTSTART:19701025T030000\r\n\
RRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\n\
END:STANDARD\r\n\
END:VTIMEZONE\r\n";

/// Saves a weekly event of one day, with a detached occurrence on the day before
/// summer time that has the title "Hills" and ends at `end`. Returns that occurrence.
fn occurrence_across_the_clock_change(end: &str) -> Value {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Retreat", "2026-03-21T12:00:00");
    fixture.patch(
        &id,
        json!({
            "timeZone": "Europe/Berlin",
            "duration": "P1D",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "weekly"},
        }),
    );
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = shown
        .replacen("BEGIN:VEVENT", &format!("{BERLIN}BEGIN:VEVENT"), 1)
        .replace(
            "END:VCALENDAR",
            &format!(
                "BEGIN:VEVENT\r\n\
                 UID:{id}\r\n\
                 RECURRENCE-ID;TZID=Europe/Berlin:20260328T120000\r\n\
                 DTSTART;TZID=Europe/Berlin:20260328T120000\r\n\
                 DTEND;TZID=Europe/Berlin:{end}\r\n\
                 STATUS:CONFIRMED\r\n\
                 SUMMARY:Hills\r\n\
                 END:VEVENT\r\n\
                 END:VCALENDAR"
            ),
        );
    sync.save_component(&edited, Some(id.as_str())).unwrap();
    fixture.event(&id).recurrence_overrides.expect("overrides")["2026-03-28T12:00:00"].clone()
}

#[test]
fn a_renamed_occurrence_across_a_clock_change_keeps_the_length_of_the_series() {
    // Evolution writes one day as a `DTEND` on the wall clock. That is 23 hours here.
    assert_eq!(
        occurrence_across_the_clock_change("20260329T120000"),
        json!({"title": "Hills"})
    );
}

#[test]
fn a_new_end_of_an_occurrence_across_a_clock_change_still_reaches_the_server() {
    assert_eq!(
        occurrence_across_the_clock_change("20260329T140000"),
        json!({"title": "Hills", "duration": "PT25H"})
    );
}

#[test]
fn a_shorter_occurrence_of_a_series_that_starts_before_a_clock_change_keeps_its_length() {
    // The `DTEND` of this series reads as 23 hours, the length that the user gives the
    // occurrence.
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Retreat", "2026-03-28T12:00:00");
    fixture.patch(
        &id,
        json!({
            "timeZone": "Europe/Berlin",
            "duration": "P1D",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "weekly"},
            "recurrenceOverrides": {"2026-04-04T12:00:00": {"title": "Hills"}},
        }),
    );
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = shown.replacen("BEGIN:VEVENT", &format!("{BERLIN}BEGIN:VEVENT"), 1);
    let edited = in_the_series(
        &edited,
        "DURATION:P1D",
        "DTEND;TZID=Europe/Berlin:20260329T120000",
    );
    let edited = in_the_occurrence(&edited, "DURATION:P1D", "DURATION:PT23H");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.duration.as_deref(), Some("P1D"));
    assert_eq!(
        stored.recurrence_overrides.expect("overrides")["2026-04-04T12:00:00"],
        json!({"title": "Hills", "duration": "PT23H"})
    );
}

/// Only `organizerCalendarAddress` names the organizer. The occurrence shows it
/// too. Without it, the guests of the occurrence look different from the series.
#[test]
fn an_edit_of_an_occurrence_copies_no_guests_of_a_meeting_without_an_owner() {
    let fixture = Fixture::start();
    let id = seed(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    fixture.patch(
        &id,
        json!({"organizerCalendarAddress": "mailto:dave@example.com"}),
    );
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_occurrence(&shown, "SUMMARY:Standup", "SUMMARY:Review");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T11:00:00", "title": "Review"})
    );
    let organizers = shown.matches("ORGANIZER:mailto:dave@example.com").count();
    assert_eq!(organizers, 2, "{shown}");
}
