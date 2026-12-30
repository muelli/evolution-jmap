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

/// A series with an occurrence that the component shows only in part, because
/// the server names a guest or a place of it by its own key.
fn seed_shown_in_part(fixture: &Fixture, instance: Value) -> Id {
    let id = seed(fixture, instance);
    let bob = json!({
        "@type": "Participant",
        "calendarAddress": "mailto:bob@example.com",
        "roles": {"attendee": true},
        "participationStatus": "needs-action",
        "scheduleSequence": 3,
    });
    fixture.patch(&id, json!({"participants/bob": bob}));
    id
}

/// The occurrence on the server after `edit` of the document, saved with and without a base.
fn after_an_edit(instance: &Value, edit: impl Fn(&str) -> String) -> Value {
    let saved = [false, true].map(|with_base| {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, instance.clone());
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = edit(&shown);
        assert_ne!(edited, shown);
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::Fail,
        });
        sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Send)
            .unwrap();
        occurrence(&fixture, &id)
    });
    assert_eq!(saved[0], saved[1], "a base makes no difference here");
    saved[0].clone()
}

const DECLINED: &str = "participants/bob/participationStatus";

#[test]
fn an_edit_of_an_occurrence_with_an_answer_of_its_own_keeps_the_answer() {
    let after = after_an_edit(&json!({DECLINED: "declined"}), |shown| {
        in_the_occurrence(shown, "SUMMARY:Standup", "SUMMARY:Review")
    });

    assert_eq!(after, json!({DECLINED: "declined", "title": "Review"}));
}

#[test]
fn a_moved_occurrence_with_an_answer_of_its_own_moves() {
    let after = after_an_edit(&json!({DECLINED: "declined", "title": "Own"}), |shown| {
        in_the_occurrence(shown, "DTSTART:20260120T09", "DTSTART:20260120T14")
    });

    assert_eq!(
        after,
        json!({DECLINED: "declined", "title": "Own", "start": "2026-01-20T14:00:00"})
    );
}

#[test]
fn an_occurrence_with_an_answer_of_its_own_can_be_deleted() {
    let after = after_an_edit(&json!({DECLINED: "declined"}), |shown| {
        let occurrence = shown.rfind("BEGIN:VEVENT").expect("two components");
        shown[..occurrence].replacen(
            "END:VEVENT\r\n",
            "EXDATE:20260120T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            1,
        )
    });

    assert_eq!(after, json!({"excluded": true}));
}

/// The document with `line` in the series, as EDS leaves it after the deletion of the occurrence.
fn without_the_occurrence(shown: &str, line: &str) -> String {
    if shown.contains("RECURRENCE-ID") {
        return series_only(shown, line);
    }
    let date = "RDATE:20260120T090000Z\r\n";
    assert!(shown.contains(date), "{shown}");
    shown.replace(date, line)
}

/// The override on the server after a save with a new rule and without the occurrence. `rules`
/// has the end of the series before and after the save.
fn after_a_shorter_rule(instance: &Value, rules: [&str; 2], itip: Itip) -> Option<Value> {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, instance.clone());
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    if let Some(count) = rules[0].strip_prefix("COUNT=") {
        let count: u32 = count.parse().unwrap();
        fixture.patch(&id, json!({"recurrenceRule/count": count}));
    }
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let rule = shown.lines().find(|line| line.starts_with("RRULE:"));
    let shorter = format!("RRULE:FREQ=DAILY;{}", rules[1]);
    let series = without_the_occurrence(&shown, "");
    let edited = series.replace(rule.unwrap(), &shorter);
    sync.save_component_with(&edited, Some(id.as_str()), itip)
        .unwrap();
    let overrides = fixture.event(&id).recurrence_overrides;
    overrides.and_then(|overrides| overrides.get(MOVED).cloned())
}

/// An override outside of the rule is an additional occurrence (RFC 8984 section 4.3.5).
#[test]
fn the_deletion_of_all_future_occurrences_deletes_one_that_is_shown_in_part() {
    let until = ["", "UNTIL=20260119T090000Z"];
    let count_to_until = ["COUNT=20", "UNTIL=20260119T090000Z"];
    let count = ["COUNT=20", "COUNT=5"];
    let answer = json!({DECLINED: "declined"});
    let with_title = json!({"title": "Review", "example.com:room": "7"});
    // The component shows only the date of this one.
    let hidden = json!({"example.com:room": "7"});
    for itip in [Itip::Send, Itip::Received { reply: false }] {
        for (instance, rules) in [
            (&answer, until),
            (&answer, count_to_until),
            (&answer, count),
            (&with_title, until),
            (&with_title, count),
            (&hidden, until),
            (&hidden, count_to_until),
            (&hidden, count),
        ] {
            if itip != Itip::Send && rules == count {
                continue;
            }
            let after = after_a_shorter_rule(instance, rules, itip);
            assert_eq!(after, None, "{instance}, {rules:?}, {itip:?}");
        }
    }
}

/// The patch must not have an entry below the one that removes all overrides.
#[test]
fn the_deletion_of_the_only_changed_occurrence_goes_with_a_change_of_the_guests() {
    let ann = json!({"ann": {
        "@type": "Participant",
        "name": "Ann",
        "calendarAddress": "mailto:ann@example.com",
        "roles": {"attendee": true},
    }});
    let new_guest =
        |shown: &str| without_the_occurrence(shown, &guest_line("carol").replace("END:VEVENT", ""));
    let guest_goes = |shown: &str| {
        let series = without_the_occurrence(shown, "").replace("\r\n ", "");
        let lines = series
            .lines()
            .filter(|line| !line.ends_with("mailto:ann@example.com"));
        lines.map(|line| format!("{line}\r\n")).collect::<String>()
    };
    let edits: [&dyn Fn(&str) -> String; 2] = [&new_guest, &guest_goes];
    for itip in [Itip::Send, Itip::Received { reply: false }] {
        for edit in edits {
            for own in [
                json!({"participants": ann}),
                json!({"participants/ann/participationStatus": "declined"}),
            ] {
                let fixture = Fixture::start();
                let id = seed(&fixture, own.clone());
                if itip != Itip::Send {
                    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
                    fixture.patch(&id, organizer);
                }
                let sync = fixture.sync();
                let shown = sync.load_component(id.as_str()).unwrap().icalendar;
                let edited = edit(&shown);
                let edited = edited.replace("FREQ=DAILY", "FREQ=DAILY;UNTIL=20260119T090000Z");
                sync.save_component_with(&edited, Some(id.as_str()), itip)
                    .unwrap();
                let event = fixture.event(&id);
                assert_eq!(event.recurrence_overrides, None, "{own}, {itip:?}");
                assert_ne!(event.participants.map_or(0, |guests| guests.len()), 1);
            }
        }
    }
}

#[test]
fn an_occurrence_before_the_new_end_of_the_series_keeps_what_is_not_shown() {
    for instance in [
        json!({DECLINED: "declined"}),
        json!({"example.com:room": "7"}),
    ] {
        for rules in [
            ["", "UNTIL=20260120T090000Z"],
            ["COUNT=20", "UNTIL=20260125T090000Z"],
            ["COUNT=20", "COUNT=30"],
            ["COUNT=20", "INTERVAL=5"],
        ] {
            let after = after_a_shorter_rule(&instance, rules, Itip::Send);
            assert_eq!(after.as_ref(), Some(&instance), "{rules:?}");
        }
    }
}

/// A message of the organizer does not state the user's own values, so it has no component for
/// the occurrence. This one is the sixth, so a series of 15 still has it.
#[test]
fn a_smaller_count_from_the_organizer_keeps_the_answer_for_an_occurrence() {
    let received = Itip::Received { reply: false };
    for instance in [
        json!({DECLINED: "declined"}),
        json!({"example.com:room": "7"}),
    ] {
        let after = after_a_shorter_rule(&instance, ["COUNT=20", "COUNT=15"], received);
        assert_eq!(after, Some(instance));
    }
}

/// The occurrence that the component shows in full follows the message, and the other one stays.
#[test]
fn a_smaller_count_from_the_organizer_removes_only_what_the_message_shows() {
    const LATER: &str = "2026-01-22T09:00:00";
    let answer = json!({DECLINED: "declined"});
    for with_title in [false, true] {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, answer.clone());
        let mut change = json!({
            "organizerCalendarAddress": "mailto:dave@example.com",
            "recurrenceRule/count": 20,
        });
        if with_title {
            change[format!("recurrenceOverrides/{LATER}")] = json!({"title": "Review"});
        }
        fixture.patch(&id, change);
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let first = shown.find("END:VEVENT").unwrap();
        let edited = format!("{}END:VEVENT\r\nEND:VCALENDAR\r\n", &shown[..first]);
        let edited = edited.replace("COUNT=20", "COUNT=15");
        assert_ne!(edited, shown);
        sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
            .unwrap();
        let overrides = fixture.event(&id).recurrence_overrides.unwrap();
        assert_eq!(overrides.get(MOVED), Some(&answer));
        assert_eq!(overrides.get(LATER), None, "{with_title}");
    }
}

/// The occurrence was outside of the rule before, so the new end does not remove it.
#[test]
fn an_additional_occurrence_stays_when_the_series_gets_a_new_end() {
    for instance in [json!({}), json!({"example.com:room": "7"})] {
        let fixture = Fixture::start();
        let id = seed(&fixture, instance.clone());
        let until = json!({"recurrenceRule/until": "2026-01-19T09:00:00"});
        fixture.patch(&id, until);
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = shown.replace("UNTIL=20260119", "UNTIL=20260118");
        assert_ne!(edited, shown);
        sync.save_component(&edited, Some(id.as_str())).unwrap();
        assert_eq!(occurrence(&fixture, &id), instance, "{shown}");
    }
}

#[test]
fn a_new_answer_and_a_new_guest_reach_an_occurrence_with_an_answer_of_its_own() {
    let after = after_an_edit(&json!({DECLINED: "declined"}), |shown| {
        let edited = in_the_occurrence(shown, "PARTSTAT=DECLINED", "PARTSTAT=ACCEPTED");
        in_the_occurrence(
            &edited,
            "END:VEVENT",
            "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:carol@example.com\r\nEND:VEVENT",
        )
    });

    assert_eq!(after[DECLINED], json!("accepted"));
    assert_eq!(
        after["participants/p1"]["calendarAddress"],
        json!("mailto:carol@example.com")
    );
    assert_eq!(after.as_object().unwrap().len(), 2, "{after}");
}

#[test]
fn a_guest_can_leave_an_occurrence_with_an_answer_of_its_own() {
    let after = after_an_edit(&json!({DECLINED: "declined"}), |shown| {
        let shown = shown.replace("\r\n ", "");
        let line = shown
            .lines()
            .rfind(|line| line.ends_with(":mailto:bob@example.com"))
            .expect("the guest");
        in_the_occurrence(&shown, &format!("{line}\r\n"), "")
    });

    assert_eq!(after, json!({"participants/bob": null}));
}

#[test]
fn an_edit_of_an_occurrence_keeps_guests_that_the_override_states_whole() {
    let own = json!({"bob": {
        "@type": "Participant",
        "calendarAddress": "mailto:bob@example.com",
        "roles": {"attendee": true},
        "participationStatus": "declined",
        "scheduleSequence": 4,
    }});
    let after = after_an_edit(&json!({"participants": own}), |shown| {
        let edited = in_the_occurrence(shown, "PARTSTAT=DECLINED", "PARTSTAT=ACCEPTED");
        in_the_occurrence(&edited, "SUMMARY:Standup", "SUMMARY:Review")
    });

    let mut wanted = json!({"participants": own, "title": "Review"});
    wanted["participants"]["bob"]["participationStatus"] = json!("accepted");
    assert_eq!(after, wanted);
}

#[test]
fn an_edit_of_an_occurrence_keeps_a_place_with_more_than_a_name() {
    let own = json!({"@type": "Location", "name": "Room C", "coordinates": "geo:48.1,11.5"});
    let after = after_an_edit(&json!({"locations": {"c": own}}), |shown| {
        in_the_occurrence(shown, "SUMMARY:Standup", "SUMMARY:Review")
    });

    assert_eq!(after, json!({"locations": {"c": own}, "title": "Review"}));
}

#[test]
fn an_edit_of_an_occurrence_keeps_a_value_that_has_no_line() {
    let after = after_an_edit(
        &json!({"replyTo": {"imip": "mailto:x@example.com"}, "title": "Own"}),
        |shown| in_the_occurrence(shown, "SUMMARY:Own", "SUMMARY:Review"),
    );

    assert_eq!(
        after,
        json!({"replyTo": {"imip": "mailto:x@example.com"}, "title": "Review"})
    );
}

/// Saves a new title of the occurrence from a copy that is older than `change`.
///
/// The two sides changed different fields, so no mode sees a conflict.
fn after_a_change_since_the_base(instance: &Value, change: &Value) -> Value {
    let save = |on_conflict| {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, instance.clone());
        let sync = fixture.sync();
        let base = sync.load_component(id.as_str()).unwrap().icalendar;
        fixture.patch(&id, json!({"recurrenceOverrides": {MOVED: change}}));
        let edited = in_the_occurrence(&base, "SUMMARY:Own", "SUMMARY:Review");
        let base = Base {
            icalendar: &base,
            on_conflict,
        };
        sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
            .unwrap();
        occurrence(&fixture, &id)
    };

    let after = save(OnConflict::KeepLocal);
    assert_eq!(save(OnConflict::KeepServer), after);
    assert_eq!(save(OnConflict::Fail), after);
    after
}

#[test]
fn an_edit_from_an_older_copy_keeps_an_answer_that_came_later() {
    let change = json!({"title": "Own", DECLINED: "declined"});
    let after = after_a_change_since_the_base(&json!({"title": "Own"}), &change);

    assert_eq!(after, json!({"title": "Review", DECLINED: "declined"}));
}

#[test]
fn an_edit_from_an_older_copy_keeps_a_newer_start_and_answer() {
    let change = json!({
        "title": "Own",
        "start": "2026-01-20T16:00:00",
        DECLINED: "accepted",
    });
    let after = after_a_change_since_the_base(
        &json!({"title": "Own", "start": "2026-01-20T11:00:00", DECLINED: "declined"}),
        &change,
    );

    assert_eq!(
        after,
        json!({"title": "Review", "start": "2026-01-20T16:00:00", DECLINED: "accepted"})
    );
}

#[test]
fn a_new_place_of_an_occurrence_replaces_a_path_into_the_place_of_the_series() {
    let after = after_an_edit(
        &json!({DECLINED: "declined", "locations/room/name": "Room C"}),
        |shown| in_the_occurrence(shown, ":Room C", ":Room D"),
    );

    assert_eq!(after[DECLINED], json!("declined"));
    let places = after["locations"].as_object().expect("a whole value");
    assert_eq!(places.len(), 1, "{after}");
    assert!(places.values().all(|place| place["name"] == "Room D"));
    assert_eq!(after.as_object().unwrap().len(), 2, "{after}");
}

#[test]
fn a_new_place_of_an_occurrence_replaces_a_place_with_a_hidden_value() {
    let own = json!({"@type": "Location", "name": "Room C", "description": "Third floor"});
    let after = after_an_edit(&json!({"locations": {"c": own}}), |shown| {
        in_the_occurrence(shown, ":Room C", ":Room D")
    });

    let places = after["locations"].as_object().expect("a whole value");
    assert!(places.values().all(|place| place["name"] == "Room D"));
}

#[test]
fn the_answer_of_a_guest_that_only_the_occurrence_has_changes_in_its_entry() {
    let carol = json!({
        "@type": "Participant",
        "calendarAddress": "mailto:carol@example.com",
        "roles": {"attendee": true},
        "participationStatus": "tentative",
        "scheduleSequence": 5,
    });
    let after = after_an_edit(&json!({"participants/carol": carol}), |shown| {
        in_the_occurrence(shown, "PARTSTAT=TENTATIVE", "PARTSTAT=ACCEPTED")
    });

    let mut wanted = carol;
    wanted["participationStatus"] = json!("accepted");
    assert_eq!(after, json!({"participants/carol": wanted}));
}

#[test]
fn a_value_that_the_component_cannot_show_is_not_replaced() {
    let after = after_an_edit(&json!({"status": "x-moved", "title": "Own"}), |shown| {
        let edited = in_the_occurrence(shown, "STATUS:CONFIRMED", "STATUS:TENTATIVE");
        in_the_occurrence(&edited, "SUMMARY:Own", "SUMMARY:Review")
    });

    assert_eq!(after, json!({"status": "x-moved", "title": "Review"}));
}

#[test]
fn a_new_start_of_an_occurrence_replaces_a_zone_that_the_component_cannot_show() {
    let after = after_an_edit(&json!({"timeZone": "no zone", "title": "Own"}), |shown| {
        in_the_occurrence(shown, "DTSTART:20260120T09", "DTSTART:20260120T14")
    });

    assert_eq!(
        after,
        json!({"start": "2026-01-20T14:00:00", "title": "Own"})
    );
}

#[test]
fn a_received_message_leaves_an_occurrence_with_an_answer_of_its_own() {
    let fixture = Fixture::start();
    let own = json!({DECLINED: "declined"});
    let id = seed_shown_in_part(&fixture, own.clone());
    fixture.patch(
        &id,
        json!({"organizerCalendarAddress": "mailto:dave@example.com"}),
    );
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "SUMMARY:Standup", "SUMMARY:Daily");
    let edited = in_the_occurrence(&edited, "PARTSTAT=DECLINED", "PARTSTAT=NEEDS-ACTION");
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    assert_eq!(fixture.event(&id).title.as_deref(), Some("Daily"));
    assert_eq!(occurrence(&fixture, &id), own);
}

#[test]
fn an_occurrence_with_no_place_and_no_guests_gets_both() {
    let own = json!({"replyTo": null, "locations": null, "participants": null});
    let after = after_an_edit(&own, |shown| {
        in_the_occurrence(
            shown,
            "END:VEVENT",
            "LOCATION:Room D\r\n\
             ATTENDEE;PARTSTAT=ACCEPTED:mailto:carol@example.com\r\nEND:VEVENT",
        )
    });

    let only = |name: &str| after[name].as_object().unwrap().values().next().unwrap();
    assert_eq!(only("locations")["name"], json!("Room D"));
    assert_eq!(
        only("participants")["calendarAddress"],
        json!("mailto:carol@example.com")
    );
}

const NEW_GUEST: &str = "PARTSTAT=NEEDS-ACTION:mailto:";

/// The document with a new guest line at the end of a component.
fn guest_line(name: &str) -> String {
    format!("ATTENDEE;{NEW_GUEST}{name}@example.com\r\nEND:VEVENT")
}

/// The document without the occurrence, with `line` added to the series.
fn series_only(icalendar: &str, line: &str) -> String {
    let occurrence = icalendar.rfind("BEGIN:VEVENT").expect("two components");
    let end = format!("{line}END:VEVENT\r\nEND:VCALENDAR\r\n");
    icalendar[..occurrence].replacen("END:VEVENT\r\n", &end, 1)
}

#[test]
fn a_new_guest_of_the_series_takes_no_key_of_a_guest_of_an_occurrence() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({DECLINED: "declined"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_occurrence(&shown, "END:VEVENT", &guest_line("carol"));
    let shown = sync
        .save_component(&edited, Some(id.as_str()))
        .unwrap()
        .icalendar;
    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("dave"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    let shown = saved.icalendar.replace("\r\n ", "");
    assert_eq!(shown.matches("mailto:dave@example.com").count(), 2);
    assert_eq!(shown.matches("mailto:carol@example.com").count(), 1);
}

#[test]
fn a_received_cancel_removes_an_occurrence_with_an_answer_of_its_own() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({DECLINED: "declined"}));
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = series_only(&shown, "EXDATE:20260120T090000Z\r\n");
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    assert_eq!(occurrence(&fixture, &id), json!({"excluded": true}));
}

/// The document without the line of Bob in the series.
fn without_bob(icalendar: &str) -> String {
    let unfolded = icalendar.replace("\r\n ", "");
    let line = unfolded
        .lines()
        .find(|line| line.ends_with(":mailto:bob@example.com"))
        .expect("the guest");
    in_the_series(&unfolded, &format!("{line}\r\n"), "")
}

#[test]
fn a_guest_that_leaves_the_series_takes_the_answer_for_an_occurrence_along() {
    for with_base in [false, true] {
        let fixture = Fixture::start();
        let own = json!({DECLINED: "declined", "title": "Own"});
        let id = seed_shown_in_part(&fixture, own);
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::Fail,
        });
        let edited = without_bob(&shown);
        sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Send)
            .unwrap();

        let guests = fixture.event(&id).participants.expect("guests");
        assert_eq!(guests.keys().collect::<Vec<_>>(), ["ann"]);
        assert_eq!(occurrence(&fixture, &id), json!({"title": "Own"}));
    }
}

#[test]
fn an_occurrence_with_the_answer_of_a_guest_that_is_gone_can_change() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"title": "Review"}));
    let sync = fixture.sync();
    let wanted = sync.load_component(id.as_str()).unwrap().icalendar;
    fixture.patch(&id, json!({"participants/bob": null}));
    let lost = json!({MOVED: {DECLINED: "declined"}});
    fixture.patch(&id, json!({"recurrenceOverrides": lost}));

    sync.save_component(&wanted, Some(id.as_str())).unwrap();

    assert_eq!(occurrence(&fixture, &id)["title"], json!("Review"));
    assert_eq!(occurrence(&fixture, &id).get(DECLINED), None);
}

#[test]
fn a_guest_can_leave_in_the_save_that_changes_the_occurrence() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({DECLINED: "declined"}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;

    let edited = in_the_occurrence(&shown, "SUMMARY:Standup", "SUMMARY:Review");
    sync.save_component(&without_bob(&edited), Some(id.as_str()))
        .unwrap();

    assert_eq!(occurrence(&fixture, &id), json!({"title": "Review"}));
}

#[test]
fn a_received_message_that_removes_a_guest_removes_the_answer_for_an_occurrence() {
    let fixture = Fixture::start();
    let own = json!({DECLINED: "declined", "title": "Own"});
    let id = seed_shown_in_part(&fixture, own);
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = without_bob(&shown);
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    let guests = fixture.event(&id).participants.expect("guests");
    assert!(
        !guests.contains_key("bob"),
        "the message did not remove Bob"
    );
    assert_eq!(occurrence(&fixture, &id), json!({"title": "Own"}));
}

/// The document without the guests and the organizer of the series.
fn without_guests(icalendar: &str) -> String {
    let unfolded = icalendar.replace("\r\n ", "");
    let occurrence = unfolded.rfind("BEGIN:VEVENT").expect("two components");
    let (series, rest) = unfolded.split_at(occurrence);
    let series: String = series
        .split_inclusive("\r\n")
        .filter(|line| !line.starts_with("ATTENDEE") && !line.starts_with("ORGANIZER"))
        .collect();
    series + rest
}

#[test]
fn an_occurrence_can_change_after_the_series_lost_its_last_guest() {
    let carol = json!({
        "@type": "Participant",
        "calendarAddress": "mailto:carol@example.com",
        "roles": {"attendee": true},
    });
    for own in [json!(null), carol] {
        let fixture = Fixture::start();
        let instance = json!({DECLINED: "declined", "participants/c": own, "title": "Own"});
        let id = seed_shown_in_part(&fixture, instance);
        let sync = fixture.sync();

        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let shown = sync
            .save_component(&without_guests(&shown), Some(id.as_str()))
            .unwrap()
            .icalendar;
        assert_eq!(fixture.event(&id).participants, None);
        let edited = in_the_occurrence(&shown, "SUMMARY:Own", "SUMMARY:Review");
        sync.save_component(&edited, Some(id.as_str())).unwrap();
        let mut wanted = json!({"title": "Review"});
        if !own.is_null() {
            wanted["participants"] = json!({"c": own});
        }
        assert_eq!(occurrence(&fixture, &id), wanted);
    }
}

#[test]
fn a_received_message_with_no_guests_removes_the_answer_for_an_occurrence() {
    let fixture = Fixture::start();
    let own = json!({DECLINED: "declined", "title": "Own"});
    let id = seed_shown_in_part(&fixture, own);
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = without_guests(&shown);
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    assert_eq!(fixture.event(&id).participants, None);
    assert_eq!(occurrence(&fixture, &id), json!({"title": "Own"}));
}

#[test]
fn a_new_title_of_the_series_does_not_write_an_occurrence() {
    let fixture = Fixture::start();
    let own = json!({"participants/gone/participationStatus": "declined"});
    let id = seed_shown_in_part(&fixture, own.clone());
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = shown.replace("SUMMARY:Standup", "SUMMARY:Daily");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(fixture.event(&id).title.as_deref(), Some("Daily"));
    assert_eq!(occurrence(&fixture, &id), own);
}

#[test]
fn an_occurrence_given_an_answer_from_evolution_still_gets_a_new_guest_of_the_series() {
    for prior in [None, Some(json!({"start": "2026-01-20T11:00:00"}))] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        let mut init = json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "participants": {
                "ann": {
                    "@type": "Participant",
                    "name": "Ann",
                    "calendarAddress": "mailto:ann@example.com",
                    "roles": {"attendee": true},
                },
                "bob": {
                    "@type": "Participant",
                    "name": "Bob",
                    "calendarAddress": "mailto:bob@example.com",
                    "roles": {"attendee": true},
                    "participationStatus": "needs-action",
                    "scheduleSequence": 3,
                },
            },
        });
        if let Some(instance) = &prior {
            init["recurrenceOverrides"] = json!({MOVED: instance});
        }
        fixture.patch(&id, init);
        let sync = fixture.sync();

        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = if prior.is_some() {
            in_the_occurrence(&shown, "PARTSTAT=NEEDS-ACTION", "PARTSTAT=DECLINED")
        } else {
            let detached = format!(
                "BEGIN:VEVENT\r\n\
                 UID:{id}\r\n\
                 RECURRENCE-ID:20260120T090000Z\r\n\
                 DTSTART:20260120T090000Z\r\n\
                 DTEND:20260120T100000Z\r\n\
                 STATUS:CONFIRMED\r\n\
                 SUMMARY:Standup\r\n\
                 ATTENDEE;CN=Ann;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n\
                 ATTENDEE;CN=Bob;PARTSTAT=DECLINED:mailto:bob@example.com\r\n\
                 END:VEVENT\r\n\
                 END:VCALENDAR\r\n"
            );
            shown.replacen("END:VCALENDAR\r\n", &detached, 1)
        };
        let shown = sync
            .save_component(&edited, Some(id.as_str()))
            .unwrap()
            .icalendar;

        let mut expected = prior
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        expected.insert(DECLINED.to_owned(), json!("declined"));
        assert_eq!(occurrence(&fixture, &id), Value::Object(expected));

        let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
        let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

        let unfolded = saved.icalendar.replace("\r\n ", "");
        assert_eq!(
            unfolded.matches("mailto:carol@example.com").count(),
            2,
            "{unfolded}"
        );
        assert_eq!(unfolded.matches("PARTSTAT=DECLINED").count(), 1);
    }
}

#[test]
fn an_edited_occurrence_with_p1_keys_keeps_its_answer_as_a_path_and_gets_a_new_guest() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "participants": {
                "p1": {
                    "@type": "Participant",
                    "name": "Ann",
                    "calendarAddress": "mailto:ann@example.com",
                    "roles": {"attendee": true},
                },
                "p2": {
                    "@type": "Participant",
                    "name": "Bob",
                    "calendarAddress": "mailto:bob@example.com",
                    "roles": {"attendee": true},
                    "participationStatus": "needs-action",
                },
            },
            "recurrenceOverrides": {
                MOVED: {"participants/p2/participationStatus": "declined"},
            },
        }),
    );
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_occurrence(&shown, "SUMMARY:Standup", "SUMMARY:Review");
    let shown = sync
        .save_component(&edited, Some(id.as_str()))
        .unwrap()
        .icalendar;

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"participants/p2/participationStatus": "declined", "title": "Review"})
    );

    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    let unfolded = saved.icalendar.replace("\r\n ", "");
    assert_eq!(
        unfolded.matches("mailto:carol@example.com").count(),
        2,
        "{unfolded}"
    );
    assert_eq!(unfolded.matches("PARTSTAT=DECLINED").count(), 1);
}

#[test]
fn a_created_series_with_a_declined_occurrence_gives_it_a_new_guest_of_the_series() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let icalendar = "BEGIN:VCALENDAR\r\n\
        VERSION:2.0\r\n\
        PRODID:-//Test//Test//EN\r\n\
        BEGIN:VEVENT\r\n\
        UID:created-declined-1\r\n\
        DTSTART:20260115T090000Z\r\n\
        DTEND:20260115T100000Z\r\n\
        RRULE:FREQ=DAILY\r\n\
        STATUS:CONFIRMED\r\n\
        SUMMARY:Standup\r\n\
        ATTENDEE;CN=Ann;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n\
        ATTENDEE;CN=Bob;PARTSTAT=NEEDS-ACTION:mailto:bob@example.com\r\n\
        END:VEVENT\r\n\
        BEGIN:VEVENT\r\n\
        UID:created-declined-1\r\n\
        RECURRENCE-ID:20260120T090000Z\r\n\
        DTSTART:20260120T090000Z\r\n\
        DTEND:20260120T100000Z\r\n\
        STATUS:CONFIRMED\r\n\
        SUMMARY:Standup\r\n\
        ATTENDEE;CN=Ann;PARTSTAT=NEEDS-ACTION:mailto:ann@example.com\r\n\
        ATTENDEE;CN=Bob;PARTSTAT=DECLINED:mailto:bob@example.com\r\n\
        END:VEVENT\r\n\
        END:VCALENDAR\r\n";

    let created = sync.save_component(icalendar, None).unwrap();
    let id = Id::from(created.uid.as_str());
    assert_eq!(
        occurrence(&fixture, &id),
        json!({"participants/p2/participationStatus": "declined"})
    );

    let edited = in_the_series(&created.icalendar, "END:VEVENT", &guest_line("carol"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();
    let unfolded = saved.icalendar.replace("\r\n ", "");
    assert_eq!(
        unfolded.matches("mailto:carol@example.com").count(),
        2,
        "{unfolded}"
    );
    assert_eq!(unfolded.matches("PARTSTAT=DECLINED").count(), 1);
}

#[test]
fn an_occurrence_with_a_whole_guest_list_containing_the_series_guests_gets_a_new_guest() {
    for with_base in [false, true] {
        let fixture = Fixture::start();
        let own = json!({
            "ann": {
                "@type": "Participant",
                "name": "Ann",
                "calendarAddress": "mailto:ann@example.com",
                "roles": {"attendee": true},
            },
            "bob": {
                "@type": "Participant",
                "calendarAddress": "mailto:bob@example.com",
                "roles": {"attendee": true},
                "participationStatus": "declined",
                "scheduleSequence": 4,
            },
        });
        let id = seed_shown_in_part(&fixture, json!({"participants": own}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::Fail,
        });

        let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
        let saved = sync
            .save_component_since(base, &edited, Some(id.as_str()), Itip::Send)
            .unwrap();

        let unfolded = saved.icalendar.replace("\r\n ", "");
        assert_eq!(
            unfolded.matches("mailto:carol@example.com").count(),
            2,
            "{unfolded}"
        );
        let stored = occurrence(&fixture, &id);
        assert_eq!(
            stored["participants"]["bob"]["participationStatus"],
            "declined"
        );
        assert_eq!(stored["participants"]["bob"]["scheduleSequence"], 4);
    }
}

#[test]
fn an_occurrence_whose_series_had_no_guests_gets_a_new_guest_of_the_series() {
    let fixture = Fixture::start();
    let carol = json!({
        "@type": "Participant",
        "calendarAddress": "mailto:carol@example.com",
        "roles": {"attendee": true},
    });
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "recurrenceOverrides": {MOVED: {"participants": {"c": carol}}},
        }),
    );
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("dave"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    let unfolded = saved.icalendar.replace("\r\n ", "");
    assert_eq!(
        unfolded.matches("mailto:dave@example.com").count(),
        2,
        "{unfolded}"
    );
    assert_eq!(
        unfolded.matches("mailto:carol@example.com").count(),
        1,
        "{unfolded}"
    );
}

#[test]
fn an_occurrence_with_a_reduced_whole_guest_list_or_no_guests_keeps_its_own_list() {
    let reduced = json!({"participants": {"bob": {
        "@type": "Participant",
        "calendarAddress": "mailto:bob@example.com",
        "roles": {"attendee": true},
        "participationStatus": "declined",
    }}});
    for own in [reduced, json!({"participants": null})] {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, own.clone());
        let sync = fixture.sync();

        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
        let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

        assert_eq!(occurrence(&fixture, &id), own);
        let unfolded = saved.icalendar.replace("\r\n ", "");
        assert_eq!(unfolded.matches("mailto:carol@example.com").count(), 1);
    }

    // A received message states each occurrence in full and must not inject the series guest.
    let fixture = Fixture::start();
    let own = json!({"participants": {
        "ann": {
            "@type": "Participant",
            "name": "Ann",
            "calendarAddress": "mailto:ann@example.com",
            "roles": {"attendee": true},
        },
        "bob": {
            "@type": "Participant",
            "calendarAddress": "mailto:bob@example.com",
            "roles": {"attendee": true},
            "participationStatus": "declined",
            "scheduleSequence": 4,
        },
    }});
    let id = seed_shown_in_part(&fixture, own.clone());
    fixture.patch(
        &id,
        json!({"organizerCalendarAddress": "mailto:dave@example.com"}),
    );
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();
    assert_eq!(occurrence(&fixture, &id), own);
}

#[test]
fn a_new_guest_of_the_series_and_of_an_occurrence_in_one_save_take_different_keys() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({DECLINED: "declined"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
    let edited = in_the_occurrence(&edited, "END:VEVENT", &guest_line("dave"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    let unfolded = saved.icalendar.replace("\r\n ", "");
    assert_eq!(
        unfolded.matches("mailto:carol@example.com").count(),
        2,
        "{unfolded}"
    );
    assert_eq!(
        unfolded.matches("mailto:dave@example.com").count(),
        1,
        "{unfolded}"
    );
}

#[test]
fn restoring_an_answer_on_an_occurrence_clears_its_participant_path() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"title": "Own", DECLINED: "declined"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_occurrence(&shown, "PARTSTAT=DECLINED", "PARTSTAT=NEEDS-ACTION");
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(occurrence(&fixture, &id), json!({"title": "Own"}));
}

#[test]
fn adding_and_removing_an_occurrence_only_guest_leaves_no_stale_null_path() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"title": "Own"}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let added = in_the_occurrence(&shown, "END:VEVENT", &guest_line("carol"));
    let shown = sync
        .save_component(&added, Some(id.as_str()))
        .unwrap()
        .icalendar;
    assert!(
        occurrence(&fixture, &id).get("participants").is_none(),
        "occurrence-only guest must use a pointer path"
    );

    let unfolded = shown.replace("\r\n ", "");
    let line = unfolded
        .lines()
        .rfind(|line| line.ends_with(":mailto:carol@example.com"))
        .expect("carol on the occurrence");
    let removed = in_the_occurrence(&unfolded, &format!("{line}\r\n"), "");
    sync.save_component(&removed, Some(id.as_str())).unwrap();

    assert_eq!(occurrence(&fixture, &id), json!({"title": "Own"}));
}

#[test]
fn a_whole_guest_list_keeps_an_occurrence_only_guest_when_its_key_matches_the_series() {
    let fixture = Fixture::start();
    let own = json!({
        "ann": {
            "@type": "Participant",
            "name": "Ann",
            "calendarAddress": "mailto:ann@example.com",
            "roles": {"attendee": true},
        },
        "bob": {
            "@type": "Participant",
            "calendarAddress": "mailto:bob@example.com",
            "roles": {"attendee": true},
            "participationStatus": "declined",
        },
        "p1": {
            "@type": "Participant",
            "calendarAddress": "mailto:eve@example.com",
            "roles": {"attendee": true},
        },
    });
    let id = seed_shown_in_part(&fixture, json!({"participants": own}));
    let sync = fixture.sync();

    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "END:VEVENT", &guest_line("carol"));
    let saved = sync.save_component(&edited, Some(id.as_str())).unwrap();

    let unfolded = saved.icalendar.replace("\r\n ", "");
    assert_eq!(
        unfolded.matches("mailto:carol@example.com").count(),
        2,
        "{unfolded}"
    );
    assert_eq!(
        unfolded.matches("mailto:eve@example.com").count(),
        1,
        "{unfolded}"
    );
}

/// The guests that the last component of `icalendar` names.
fn guests_of_the_occurrence(icalendar: &str) -> Vec<String> {
    let unfolded = icalendar.replace("\r\n ", "");
    let occurrence = unfolded.rfind("BEGIN:VEVENT").expect("two components");
    assert!(
        unfolded[occurrence..].contains("RECURRENCE-ID"),
        "{unfolded}"
    );
    let mut guests: Vec<String> = unfolded[occurrence..]
        .lines()
        .filter(|line| line.starts_with("ATTENDEE"))
        .filter_map(|line| Some(line.rsplit_once("mailto:")?.1.to_owned()))
        .collect();
    guests.sort();
    guests
}

/// Saves a received message, and returns the guests of the occurrence before and after.
fn received_guests(instance: Value, edit: impl Fn(&str) -> String) -> (Vec<String>, Vec<String>) {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, instance);
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = edit(&shown);
    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();
    // A path must not be a prefix of another one (RFC 8984 section 1.4.9).
    let stored = occurrence(&fixture, &id);
    let mut names = stored.as_object().unwrap().keys();
    assert!(
        !names.any(|name| name.starts_with("participants/")),
        "{stored}"
    );
    let stored = sync.load_component(id.as_str()).unwrap().icalendar;
    (
        guests_of_the_occurrence(&edited),
        guests_of_the_occurrence(&stored),
    )
}

#[test]
fn a_received_occurrence_without_the_new_guest_of_the_series_does_not_get_the_guest() {
    let (stated, stored) = received_guests(json!({"title": "Own"}), |shown| {
        in_the_series(shown, "END:VEVENT", &guest_line("carol"))
    });
    assert_eq!(stated.len(), 2);
    assert_eq!(stored, stated);
}

#[test]
fn a_received_occurrence_keeps_a_guest_who_leaves_the_series() {
    let (stated, stored) = received_guests(json!({"title": "Own"}), without_bob);
    assert_eq!(stated.len(), 2);
    assert_eq!(stored, stated);
}

#[test]
fn a_received_occurrence_with_a_new_answer_does_not_get_the_new_guest_of_the_series() {
    let (stated, stored) = received_guests(json!({"title": "Own"}), |shown| {
        let edited = in_the_series(shown, "END:VEVENT", &guest_line("carol"));
        let edited = in_the_occurrence(&edited, "SUMMARY:Own", "SUMMARY:Other");
        in_the_occurrence(&edited, "PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED")
    });
    assert_eq!(stored, stated);
}

#[test]
fn a_new_time_from_the_organizer_reaches_an_occurrence_that_the_user_declined() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"title": "Own"}));
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let unfolded = shown.replace("\r\n ", "");
    let line = unfolded
        .lines()
        .rfind(|line| line.ends_with(":mailto:bob@example.com"))
        .expect("bob on the occurrence");
    let declined = line.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=DECLINED");
    assert_ne!(declined, line);
    let edited = in_the_occurrence(&unfolded, line, &declined);
    let shown = sync
        .save_component(&edited, Some(id.as_str()))
        .unwrap()
        .icalendar;

    let moved = in_the_occurrence(&shown, "SUMMARY:Own", "SUMMARY:New");
    let moved = in_the_occurrence(&moved, "DTSTART:20260120T09", "DTSTART:20260120T08");
    sync.save_component_with(&moved, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();
    assert_eq!(
        occurrence(&fixture, &id),
        json!({DECLINED: "declined", "title": "New", "start": "2026-01-20T08:00:00"})
    );
}

#[test]
fn a_received_message_leaves_the_reminder_of_a_declined_occurrence() {
    let fixture = Fixture::start();
    let alerts = json!({"a": {
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
        "action": "display",
    }});
    let own = json!({DECLINED: "declined", "alerts": alerts});
    let id = seed_shown_in_part(&fixture, own);
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let (before, alarm) = shown.split_once("BEGIN:VALARM").expect("the reminder");
    let (_, after) = alarm.split_once("END:VALARM\r\n").expect("its end");
    let edited = in_the_occurrence(
        &format!("{before}{after}"),
        "SUMMARY:Standup",
        "SUMMARY:New",
    );

    sync.save_component_with(&edited, Some(id.as_str()), Itip::Received { reply: false })
        .unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({DECLINED: "declined", "alerts": alerts, "title": "New"})
    );
}

/// The occurrence with an answer of its own and `own`, after the organizer changed it by `edit`.
fn declined_after_a_message(own: Value, edit: impl Fn(&str) -> String) -> Value {
    let fixture = Fixture::start();
    let mut instance = own;
    instance[DECLINED] = json!("declined");
    let id = seed_shown_in_part(&fixture, instance);
    let organizer = json!({"organizerCalendarAddress": "mailto:dave@example.com"});
    fixture.patch(&id, organizer);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let received = Itip::Received { reply: false };
    sync.save_component_with(&edit(&shown), Some(id.as_str()), received)
        .unwrap();
    occurrence(&fixture, &id)
}

#[test]
fn a_declined_occurrence_gets_the_title_of_the_series_back_from_the_organizer() {
    let after = declined_after_a_message(json!({"title": "Own"}), |shown| {
        in_the_occurrence(shown, "SUMMARY:Own", "SUMMARY:Standup")
    });
    assert_eq!(after, json!({DECLINED: "declined"}));
}

#[test]
fn a_declined_occurrence_gets_a_new_time_in_the_zone_of_the_organizer() {
    let after = declined_after_a_message(json!({}), |shown| {
        let edited = in_the_occurrence(
            shown,
            "DTSTART:20260120T090000Z",
            "DTSTART;TZID=Europe/Berlin:20260120T110000",
        );
        let occurrence = edited.rfind("BEGIN:VEVENT").expect("two components");
        let (series, rest) = edited.split_at(occurrence);
        let rest: String = rest
            .split_inclusive("\r\n")
            .filter(|line| !line.starts_with("DTEND") && !line.starts_with("DURATION"))
            .collect();
        format!(
            "{series}{}",
            rest.replacen("SUMMARY", "DURATION:PT1H\r\nSUMMARY", 1)
        )
    });
    assert_eq!(after["start"], "2026-01-20T11:00:00");
    assert_eq!(after["timeZone"], "Europe/Berlin");
    assert_eq!(after[DECLINED], "declined");
}

/// The declined occurrence with `own`, after the organizer moves the series from Berlin
/// to New York. The occurrence in the message still names Berlin.
fn declined_after_a_new_zone(own: Value) -> Value {
    let fixture = Fixture::start();
    let mut instance = own;
    instance[DECLINED] = json!("declined");
    let id = seed_shown_in_part(&fixture, instance);
    let berlin = json!({
        "organizerCalendarAddress": "mailto:dave@example.com",
        "timeZone": "Europe/Berlin",
    });
    fixture.patch(&id, berlin);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=America/New_York");
    let received = Itip::Received { reply: false };
    sync.save_component_with(&edited, Some(id.as_str()), received)
        .unwrap();
    occurrence(&fixture, &id)
}

#[test]
fn a_moved_and_declined_occurrence_keeps_its_time_when_the_series_gets_a_new_zone() {
    // 11:00 in Berlin is not 11:00 in New York.
    let start = "2026-01-20T11:00:00";
    assert_eq!(
        declined_after_a_new_zone(json!({"start": start})),
        json!({DECLINED: "declined", "start": start, "timeZone": "Europe/Berlin"})
    );
}

#[test]
fn a_declined_occurrence_at_the_time_of_the_series_gets_its_new_zone() {
    assert_eq!(
        declined_after_a_new_zone(json!({})),
        json!({DECLINED: "declined"})
    );
}

#[test]
fn a_declined_occurrence_follows_the_series_again_when_the_organizer_no_longer_states_it() {
    let own = json!({"start": "2026-01-20T11:00:00", "title": "Own"});
    let after = declined_after_a_message(own, |shown| series_only(shown, "COMMENT:x\r\n"));
    assert_eq!(after, json!({DECLINED: "declined"}));
}

/// The occurrence `own` after `edit` of the document, while another client writes `theirs`.
fn beside_another_client(
    own: Value,
    theirs: Value,
    itip: Itip,
    edit: impl Fn(&str) -> String,
) -> Value {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, own);
    let berlin = json!({
        "organizerCalendarAddress": "mailto:dave@example.com",
        "timeZone": "Europe/Berlin",
    });
    fixture.patch(&id, berlin);
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    fixture.patch(&id, theirs);
    let base = Base {
        icalendar: &shown,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_component_since(Some(base), &edit(&shown), Some(id.as_str()), itip)
        .unwrap();
    occurrence(&fixture, &id)
}

/// 11:00 in Berlin is 05:00 in New York. The server can state the time in the new zone of
/// the series. The start of one side with the zone of the other side is a wrong time.
#[test]
fn a_new_zone_of_the_series_keeps_the_time_of_an_occurrence_that_the_server_already_changed() {
    let received = Itip::Received { reply: false };
    for (itip, answer) in [(received, true), (received, false), (Itip::Suppress, false)] {
        let with_answer = |mut value: Value| {
            if answer {
                value[DECLINED] = json!("declined");
            }
            value
        };
        let start = "2026-01-20T11:00:00";
        let theirs = with_answer(json!({"start": "2026-01-20T05:00:00"}));
        let after = beside_another_client(
            with_answer(json!({"start": start})),
            json!({
                "timeZone": "America/New_York",
                format!("recurrenceOverrides/{MOVED}"): theirs,
            }),
            itip,
            |shown| in_the_series(shown, "TZID=Europe/Berlin", "TZID=America/New_York"),
        );
        // The user did not change the occurrence, so it keeps the time of the server.
        let expected = with_answer(match itip {
            Itip::Suppress => json!({"start": "2026-01-20T05:00:00"}),
            _ => json!({"start": start, "timeZone": "Europe/Berlin"}),
        });
        assert_eq!(after, expected, "{itip:?}");
    }
}

#[test]
fn a_new_zone_of_an_occurrence_goes_with_the_start_that_the_user_saw() {
    let tokyo = |start: &str| json!({"start": start, "timeZone": "Asia/Tokyo"});
    let after = beside_another_client(
        tokyo("2026-01-20T11:00:00"),
        json!({format!("recurrenceOverrides/{MOVED}"): tokyo("2026-01-20T12:00:00")}),
        Itip::Suppress,
        |shown| {
            in_the_occurrence(
                shown,
                "DTSTART;TZID=Asia/Tokyo",
                "DTSTART;TZID=Europe/Berlin",
            )
        },
    );
    assert_eq!(after, json!({"start": "2026-01-20T11:00:00"}));
}

/// 12:00 in Berlin, saved while another client gives the series the zone of New York.
#[test]
fn a_new_start_of_an_occurrence_keeps_the_zone_that_the_user_saw() {
    let start = |start: &str| json!({"start": start});
    let received = Itip::Received { reply: false };
    let mut declined = start("2026-01-20T05:00:00");
    declined[DECLINED] = json!("declined");
    let in_berlin = json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Berlin"});
    for (theirs, itip) in [
        (start("2026-01-20T05:00:00"), Itip::Suppress),
        (in_berlin, Itip::Suppress),
        (start("2026-01-20T05:00:00"), received),
        (declined, received),
    ] {
        let after = beside_another_client(
            start("2026-01-20T11:00:00"),
            json!({
                "timeZone": "America/New_York",
                format!("recurrenceOverrides/{MOVED}"): theirs,
            }),
            itip,
            |shown| in_the_occurrence(shown, ":20260120T110000", ":20260120T120000"),
        );
        assert_eq!(after["start"], "2026-01-20T12:00:00", "{theirs} {itip:?}");
        assert_eq!(after["timeZone"], "Europe/Berlin", "{theirs} {itip:?}");
    }
}

#[test]
fn an_edit_of_the_title_keeps_the_time_that_another_client_gave_the_occurrence() {
    let own = |start: &str| json!({"start": start, "title": "Own"});
    let theirs = json!({
        "timeZone": "America/New_York",
        format!("recurrenceOverrides/{MOVED}"): own("2026-01-20T05:00:00"),
    });
    let after = beside_another_client(
        own("2026-01-20T11:00:00"),
        theirs,
        Itip::Suppress,
        |shown| in_the_occurrence(shown, "SUMMARY:Own", "SUMMARY:Review"),
    );
    assert_eq!(after["title"], "Review");
    assert_eq!(after["start"], "2026-01-20T05:00:00");
    // The zone of the series on the server, stated or not.
    let zone = after.get("timeZone");
    assert!(
        zone.is_none_or(|zone| zone == "America/New_York"),
        "{after}"
    );
}

#[test]
fn a_message_with_a_new_title_leaves_the_start_and_the_zone_of_the_server() {
    let own =
        |title: &str| json!({DECLINED: "declined", "start": "2026-01-20T11:00:00", "title": title});
    let after = beside_another_client(
        own("Own"),
        json!({"timeZone": "America/New_York"}),
        Itip::Received { reply: false },
        |shown| in_the_occurrence(shown, "SUMMARY:Own", "SUMMARY:Review"),
    );
    assert_eq!(after, own("Review"));
}

/// The first moved date of a series writes the whole map, and its zone can need a definition.
#[test]
fn the_first_moved_occurrence_keeps_a_custom_zone_that_the_server_no_longer_has() {
    const ZONE: &str = "/example.com/Berlin";
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let definition = json!({
        "@type": "TimeZone",
        "tzId": ZONE,
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "1970-10-25T03:00:00",
            "offsetFrom": "+0207",
            "offsetTo": "+0107",
        }],
    });
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "timeZones": {ZONE: definition},
            "timeZone": ZONE,
        }),
    );
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let line = format!("DTSTART;TZID={ZONE}:20260115T090000\r\n");
    let event = &shown[shown.find("BEGIN:VEVENT").unwrap()..shown.find("END:VCALENDAR").unwrap()];
    let moved: String = event
        .replacen(&line, &line.replace("20260115T09", "20260120T12"), 1)
        .replacen(
            "DTSTART",
            &format!("RECURRENCE-ID;TZID={ZONE}:20260120T090000\r\nDTSTART"),
            1,
        )
        .split_inclusive("\r\n")
        .filter(|line| !line.starts_with("RRULE"))
        .collect();
    assert!(moved.contains(":20260120T120000"), "{shown}");
    let edited = shown.replace("END:VCALENDAR", &format!("{moved}END:VCALENDAR"));
    let theirs = json!({
        "timeZone": "America/New_York",
        "start": "2026-01-15T03:00:00",
        "timeZones": null,
    });
    fixture.patch(&id, theirs);
    let base = Base {
        icalendar: &shown,
        on_conflict: OnConflict::KeepLocal,
    };

    sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
        .unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.time_zone.as_deref(), Some("America/New_York"));
    let after = occurrence(&fixture, &id);
    assert_eq!(after["start"], "2026-01-20T12:00:00");
    assert_eq!(after["timeZone"], ZONE);
    assert!(stored.time_zones.expect("definitions").contains_key(ZONE));
}

#[test]
fn a_new_start_in_the_new_zone_of_the_series_states_no_zone() {
    let after = beside_another_client(
        json!({"start": "2026-01-20T11:00:00"}),
        json!({"title": "Other"}),
        Itip::Suppress,
        |shown| {
            let edited = in_the_occurrence(shown, ":20260120T110000", ":20260120T120000");
            edited.replace(
                "DTSTART;TZID=Europe/Berlin",
                "DTSTART;TZID=America/New_York",
            )
        },
    );
    assert_eq!(after, json!({"start": "2026-01-20T12:00:00"}));
}

/// A date that the save does not move keeps its time when the series gets an older zone back.
#[test]
fn a_restored_zone_of_the_series_does_not_move_the_other_occurrences() {
    const UNSEEN: &str = "2026-01-22T09:00:00";
    let start = |start: &str| json!({"start": start});
    let received = Itip::Received { reply: false };
    for (itip, answer) in [
        (Itip::Suppress, false),
        (Itip::Suppress, true),
        (received, false),
        (received, true),
    ] {
        let with_answer = |mut value: Value| {
            if answer {
                value[DECLINED] = json!("declined");
            }
            value
        };
        let fixture = Fixture::start();
        let own = with_answer(start("2026-01-20T11:00:00"));
        let id = seed_shown_in_part(&fixture, own);
        let berlin = json!({
            "organizerCalendarAddress": "mailto:dave@example.com",
            "timeZone": "Europe/Berlin",
        });
        fixture.patch(&id, berlin);
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let theirs = json!({
            "timeZone": "America/New_York",
            "start": "2026-01-15T03:00:00",
            format!("recurrenceOverrides/{MOVED}"): with_answer(start("2026-01-20T05:00:00")),
            format!("recurrenceOverrides/{UNSEEN}"): start("2026-01-22T05:00:00"),
        });
        fixture.patch(&id, theirs);
        let edited = in_the_series(&shown, ":20260115T090000", ":20260115T100000");
        let base = Base {
            icalendar: &shown,
            on_conflict: OnConflict::KeepLocal,
        };

        sync.save_component_since(Some(base), &edited, Some(id.as_str()), itip)
            .unwrap();

        let stored = fixture.event(&id);
        assert_eq!(stored.time_zone.as_deref(), Some("Europe/Berlin"));
        assert_eq!(stored.start.as_deref(), Some("2026-01-15T10:00:00"));
        let in_new_york = |start: &str| json!({"start": start, "timeZone": "America/New_York"});
        let overrides = stored.recurrence_overrides.expect("overrides");
        assert_eq!(
            overrides[MOVED],
            with_answer(in_new_york("2026-01-20T05:00:00")),
            "{itip:?}"
        );
        assert_eq!(
            overrides[UNSEEN],
            in_new_york("2026-01-22T05:00:00"),
            "{itip:?}"
        );
    }
}

/// The message states 11:00 in the new zone, so the old zone does not go to the occurrence.
#[test]
fn a_received_zone_applies_to_an_occurrence_that_the_message_states_in_it() {
    for with_base in [true, false] {
        let fixture = Fixture::start();
        let own = json!({"start": "2026-01-20T11:00:00"});
        let id = seed_shown_in_part(&fixture, own.clone());
        let berlin = json!({
            "organizerCalendarAddress": "mailto:dave@example.com",
            "timeZone": "Europe/Berlin",
        });
        fixture.patch(&id, berlin);
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::KeepLocal,
        });
        let edited = shown.replace("Europe/Berlin", "America/New_York");
        let received = Itip::Received { reply: false };

        sync.save_component_since(base, &edited, Some(id.as_str()), received)
            .unwrap();

        let zone = fixture.event(&id).time_zone;
        assert_eq!(zone.as_deref(), Some("America/New_York"));
        assert_eq!(occurrence(&fixture, &id), own, "with a base: {with_base}");
    }
}

/// The text of the user has no definition of the zone, but the server has one.
#[test]
fn a_date_in_a_custom_zone_of_the_server_does_not_stop_the_edit_of_another_date() {
    const ZONE: &str = "/example.com/York";
    const UNSEEN: &str = "2026-01-22T09:00:00";
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let definition = json!({
        "@type": "TimeZone",
        "tzId": ZONE,
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "1970-11-01T02:00:00",
            "offsetFrom": "-0400",
            "offsetTo": "-0500",
        }],
    });
    let theirs = json!({
        "timeZones": {ZONE: definition},
        "timeZone": ZONE,
        "start": "2026-01-15T03:00:00",
        format!("recurrenceOverrides/{UNSEEN}"): {"start": "2026-01-22T05:00:00"},
    });
    fixture.patch(&id, theirs);
    let edited = in_the_series(&shown, ":20260115T090000", ":20260115T100000");
    let edited = in_the_occurrence(&edited, ":20260120T110000", ":20260120T120000");
    let base = Base {
        icalendar: &shown,
        on_conflict: OnConflict::KeepLocal,
    };

    sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
        .unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T12:00:00"})
    );
    let unseen = &fixture.event(&id).recurrence_overrides.unwrap()[UNSEEN];
    assert_eq!(
        unseen,
        &json!({"start": "2026-01-22T05:00:00", "timeZone": ZONE})
    );
}

/// The user gives a date the zone of the series, and another client gives the series a new one.
#[test]
fn an_occurrence_put_in_the_zone_of_the_series_keeps_the_zone_that_the_user_saw() {
    let in_london = json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/London"});
    let mut declined = in_london.clone();
    declined[DECLINED] = json!("declined");
    for own in [in_london, declined] {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, own.clone());
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        fixture.patch(&id, json!({"timeZone": "America/New_York"}));
        let edited = in_the_occurrence(&shown, "TZID=Europe/London", "TZID=Europe/Berlin");
        let base = Base {
            icalendar: &shown,
            on_conflict: OnConflict::KeepLocal,
        };

        sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
            .unwrap();

        let mut expected = own;
        expected["timeZone"] = json!("Europe/Berlin");
        assert_eq!(occurrence(&fixture, &id), expected);
    }
}

/// The conflict keeps the time of the server, and only the user gives the series a new zone.
#[test]
fn a_time_of_another_client_keeps_its_zone_when_the_series_gets_a_new_one() {
    for policy in [OnConflict::KeepLocal, OnConflict::KeepServer] {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, json!({"start": "2026-01-20T11:00:00"}));
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let theirs = json!({"start": "2026-01-20T13:00:00"});
        fixture.patch(&id, json!({format!("recurrenceOverrides/{MOVED}"): theirs}));
        let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=Asia/Tokyo");
        let base = Base {
            icalendar: &shown,
            on_conflict: policy,
        };

        sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
            .unwrap();

        assert_eq!(fixture.event(&id).time_zone.as_deref(), Some("Asia/Tokyo"));
        assert_eq!(
            occurrence(&fixture, &id),
            json!({"start": "2026-01-20T13:00:00", "timeZone": "Europe/Berlin"}),
            "{policy:?}"
        );
    }
}

/// The server states the zone of the series in the occurrence too. The text does not show that.
#[test]
fn a_new_zone_of_the_series_and_an_occurrence_replaces_a_stated_zone() {
    for with_base in [true, false] {
        let fixture = Fixture::start();
        let own = json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Berlin"});
        let id = seed_shown_in_part(&fixture, own);
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=Asia/Tokyo");
        let edited = in_the_occurrence(
            &edited,
            "DTSTART;TZID=Europe/Berlin",
            "DTSTART;TZID=Asia/Tokyo",
        );
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::Fail,
        });

        sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Suppress)
            .unwrap();

        assert_eq!(fixture.event(&id).time_zone.as_deref(), Some("Asia/Tokyo"));
        assert_eq!(
            occurrence(&fixture, &id),
            json!({"start": "2026-01-20T11:00:00", "timeZone": "Asia/Tokyo"}),
            "with a base: {with_base}"
        );
    }
}

/// The user gives the series and the occurrence a new zone, and the server keeps its own time.
#[test]
fn a_time_that_wins_on_the_server_does_not_get_the_zone_that_the_user_gave() {
    let in_berlin = json!({"start": "2026-01-20T13:00:00", "timeZone": "Europe/Berlin"});
    let in_paris = json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Paris"});
    for (theirs, stamp, expected) in [
        (
            json!({"start": "2026-01-20T13:00:00"}),
            "T120000",
            in_berlin,
        ),
        (in_paris.clone(), "T110000", in_paris),
    ] {
        let fixture = Fixture::start();
        let id = seed_shown_in_part(&fixture, json!({"start": "2026-01-20T11:00:00"}));
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        fixture.patch(&id, json!({format!("recurrenceOverrides/{MOVED}"): theirs}));
        let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=Asia/Tokyo");
        let edited = in_the_occurrence(
            &edited,
            "DTSTART;TZID=Europe/Berlin:20260120T110000",
            &format!("DTSTART;TZID=Asia/Tokyo:20260120{stamp}"),
        );
        let base = Base {
            icalendar: &shown,
            on_conflict: OnConflict::KeepServer,
        };

        sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
            .unwrap();

        assert_eq!(fixture.event(&id).time_zone.as_deref(), Some("Asia/Tokyo"));
        assert_eq!(occurrence(&fixture, &id), expected);
    }
}

/// The text gives the occurrence a zone that nothing defines. The save leaves such an occurrence
/// alone, but another edit in the same save must arrive.
#[test]
fn an_undefined_zone_of_an_occurrence_stays_out_and_other_edits_arrive() {
    for own in [
        json!({"start": "2026-01-20T11:00:00"}),
        json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Berlin"}),
    ] {
        for zone in [
            "TZID=Unknown Vendor Standard Time",
            "TZID=/example.com/Office",
        ] {
            for with_base in [true, false] {
                let fixture = Fixture::start();
                let id = seed_shown_in_part(&fixture, own.clone());
                fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
                let sync = fixture.sync();
                let shown = sync.load_component(id.as_str()).unwrap().icalendar;
                let edited = in_the_occurrence(
                    &shown,
                    "DTSTART;TZID=Europe/Berlin",
                    &format!("DTSTART;{zone}"),
                );
                let edited = in_the_series(
                    &edited,
                    "SUMMARY:",
                    "EXDATE;TZID=Europe/Berlin:20260122T090000\r\nSUMMARY:",
                );
                let base = with_base.then_some(Base {
                    icalendar: &shown,
                    on_conflict: OnConflict::Fail,
                });

                sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Suppress)
                    .unwrap();

                assert_eq!(occurrence(&fixture, &id), own, "{zone}, base: {with_base}");
                let overrides = fixture.event(&id).recurrence_overrides.unwrap();
                assert_eq!(
                    overrides.get("2026-01-22T09:00:00"),
                    Some(&json!({"excluded": true})),
                    "{zone}, base: {with_base}"
                );
            }
        }
    }
}

/// The series gets a new zone, and the occurrence a zone that nothing defines. The occurrence
/// keeps the time and the zone of the server.
#[test]
fn an_undefined_zone_of_an_occurrence_keeps_the_zone_of_the_server() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    let edited = in_the_series(&shown, "TZID=Europe/Berlin", "TZID=Asia/Tokyo");
    let edited = in_the_occurrence(
        &edited,
        "DTSTART;TZID=Europe/Berlin",
        "DTSTART;TZID=Unknown Vendor Standard Time",
    );

    sync.save_component(&edited, Some(id.as_str())).unwrap();

    assert_eq!(fixture.event(&id).time_zone.as_deref(), Some("Asia/Tokyo"));
    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Berlin"})
    );
}

/// The user takes the zone from the series and from the occurrence, so both become floating.
#[test]
fn an_occurrence_that_becomes_floating_loses_a_stated_zone() {
    for with_base in [true, false] {
        let fixture = Fixture::start();
        let own = json!({"start": "2026-01-20T11:00:00", "timeZone": "Europe/Berlin"});
        let id = seed_shown_in_part(&fixture, own);
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let shown = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = shown.replace(";TZID=Europe/Berlin", "");
        let base = with_base.then_some(Base {
            icalendar: &shown,
            on_conflict: OnConflict::Fail,
        });

        sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Suppress)
            .unwrap();

        assert_eq!(fixture.event(&id).time_zone, None);
        assert_eq!(
            occurrence(&fixture, &id),
            json!({"start": "2026-01-20T11:00:00", "timeZone": null}),
            "with a base: {with_base}"
        );
    }
}

/// The series and the occurrence get the same zone, and nothing defines it. The save cannot send
/// it, so each of them keeps its zone.
#[test]
fn an_undefined_zone_of_the_series_and_an_occurrence_keeps_both_zones() {
    for zone in [json!("Europe/Paris"), json!(null)] {
        for (stamp, start) in [
            ("T110000", "2026-01-20T11:00:00"),
            ("T120000", "2026-01-20T12:00:00"),
        ] {
            for with_base in [true, false] {
                let fixture = Fixture::start();
                let own = json!({"start": "2026-01-20T11:00:00", "timeZone": zone});
                let id = seed_shown_in_part(&fixture, own);
                fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
                let sync = fixture.sync();
                let shown = sync.load_component(id.as_str()).unwrap().icalendar;
                let undefined = "DTSTART;TZID=Unknown Vendor Standard Time";
                let edited = in_the_series(&shown, "DTSTART;TZID=Europe/Berlin", undefined);
                let was = match zone.as_str() {
                    Some(zone) => format!("DTSTART;TZID={zone}:20260120T110000"),
                    None => "DTSTART:20260120T110000".to_owned(),
                };
                let edited =
                    in_the_occurrence(&edited, &was, &format!("{undefined}:20260120{stamp}"));
                let base = with_base.then_some(Base {
                    icalendar: &shown,
                    on_conflict: OnConflict::Fail,
                });

                sync.save_component_since(base, &edited, Some(id.as_str()), Itip::Suppress)
                    .unwrap();

                assert_eq!(
                    fixture.event(&id).time_zone.as_deref(),
                    Some("Europe/Berlin")
                );
                assert_eq!(
                    occurrence(&fixture, &id),
                    json!({"start": start, "timeZone": zone}),
                    "with a base: {with_base}"
                );
            }
        }
    }
}

/// Another client gives a floating series a zone. The user saw no zone at the new time.
#[test]
fn a_new_floating_time_of_an_occurrence_stays_floating_when_the_series_gets_a_zone() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"start": "2026-01-20T11:00:00"}));
    fixture.patch(&id, json!({"timeZone": null}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    fixture.patch(&id, json!({"timeZone": "America/New_York"}));
    let edited = in_the_occurrence(&shown, "20260120T110000", "20260120T120000");
    let base = Base {
        icalendar: &shown,
        on_conflict: OnConflict::Fail,
    };

    sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Suppress)
        .unwrap();

    assert_eq!(
        occurrence(&fixture, &id),
        json!({"start": "2026-01-20T12:00:00", "timeZone": null})
    );
}

/// Another client deletes an occurrence, and the save tells if that ends an edit of the user.
#[test]
fn a_save_names_each_edited_occurrence_that_stays_deleted() {
    for (old, new, title) in [
        ("SUMMARY:Own", "SUMMARY:Review", Some("Review")),
        ("DTSTART:20260120T11", "DTSTART:20260120T10", Some("Own")),
        (":Room A", ":Room 7", Some("Own")),
        (
            "SUMMARY:Own",
            "SUMMARY:Own\r\nDESCRIPTION:Towel",
            Some("Own"),
        ),
        ("SUMMARY:Own", "SUMMARY:Own", None),
    ] {
        for policy in [OnConflict::KeepLocal, OnConflict::KeepServer] {
            let context = format!("{new:?}, {policy:?}");
            let fixture = Fixture::start();
            let own = json!({"title": "Own", "start": "2026-01-20T11:00:00"});
            let id = seed_shown_in_part(&fixture, own);
            let sync = fixture.sync();
            let shown = sync.load_component(id.as_str()).unwrap().icalendar;
            let excluded = json!({"excluded": true});
            fixture.patch(&id, json!({"recurrenceOverrides": {MOVED: excluded}}));
            let edited = in_the_occurrence(&shown, old, new);
            let base = Base {
                icalendar: &shown,
                on_conflict: policy,
            };

            let uid = Some(id.as_str());
            let saved = sync.save_component_since_status(Some(base), &edited, uid, Itip::Send);

            let lost = saved.unwrap().lost_occurrences;
            let is_deleted = occurrence(&fixture, &id) == excluded;
            let expected: Vec<&str> = title.filter(|_| is_deleted).into_iter().collect();
            assert_eq!(lost, expected, "{context}");
            let stays = title.is_none() || policy == OnConflict::KeepServer;
            assert_eq!(is_deleted, stays, "{context}");
        }
    }
}

/// The title of the server wins, but the occurrence is still there.
#[test]
fn a_save_does_not_name_an_occurrence_that_another_client_only_changed() {
    let fixture = Fixture::start();
    let id = seed_shown_in_part(&fixture, json!({"title": "Own"}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    fixture.patch(
        &id,
        json!({"recurrenceOverrides": {MOVED: {"title": "Theirs"}}}),
    );
    let edited = in_the_occurrence(&shown, "SUMMARY:Own", "SUMMARY:Review");
    let base = Base {
        icalendar: &shown,
        on_conflict: OnConflict::KeepServer,
    };

    let uid = Some(id.as_str());
    let saved = sync.save_component_since_status(Some(base), &edited, uid, Itip::Send);

    assert_eq!(saved.unwrap().lost_occurrences, [""; 0]);
    assert_eq!(occurrence(&fixture, &id), json!({"title": "Theirs"}));
}
