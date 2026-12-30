// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user removes something from a series, and an occurrence has a path below
//! it. RFC 8984 section 1.4.9 makes such an override invalid, and Stalwart then
//! refuses the whole update. The occurrence must keep what it showed.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_proto::Id;
use serde_json::{Value, json};

const DAY: &str = "2026-12-11T10:00:00";

/// A daily series with `extra`, and with the override `own` on the second day.
fn series(extra: Value, own: Value) -> (Fixture, Id) {
    let fixture = Fixture::start();
    let state = fixture.server.state();
    state.lock().unwrap().calendar_event_patch_needs_parents = true;
    let id = fixture.seed(&fixture.ours, "Weekly", "2026-12-10T10:00:00");
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    fixture.patch(&id, json!({"duration": "PT1H", "recurrenceRule": rule}));
    fixture.patch(&id, extra);
    fixture.patch(&id, json!({"recurrenceOverrides": {DAY: own}}));
    (fixture, id)
}

fn shown(fixture: &Fixture, id: &Id) -> String {
    let sync = fixture.sync();
    let text = sync.load_component(id.as_str()).unwrap().icalendar;
    text.replace("\r\n ", "")
}

/// Saves the lines of the series that `is_kept` accepts, and gives the new override.
/// The occurrence must show the same as before.
fn save_series(fixture: &Fixture, id: &Id, is_kept: impl Fn(&str) -> bool) -> Value {
    let (before, after, own) = save_only(fixture, id, is_kept);
    assert_eq!(after, before, "the occurrence changed");
    own
}

/// As [`save_series`], with the lines of the occurrence before and after the save.
fn save_only(
    fixture: &Fixture,
    id: &Id,
    is_kept: impl Fn(&str) -> bool,
) -> (Vec<String>, Vec<String>, Value) {
    let text = shown(fixture, id);
    let (series, occurrence) = text.split_once("END:VEVENT\r\n").unwrap();
    assert!(occurrence.contains("RECURRENCE-ID"), "{text}");
    let kept: String = series
        .split_inclusive('\n')
        .filter(|line| is_kept(line))
        .collect();
    assert_ne!(kept, series, "nothing to remove in {text}");
    let edited = format!("{kept}END:VEVENT\r\n{occurrence}");
    let sync = fixture.sync();
    let base = Base {
        icalendar: &text,
        on_conflict: OnConflict::KeepServer,
    };
    let uid = Some(id.as_str());
    sync.save_component_since(Some(base), &edited, uid, Itip::Send)
        .unwrap();

    let after = shown(fixture, id);
    let (_, now) = after.split_once("END:VEVENT\r\n").unwrap();
    let lines = |text: &str| -> Vec<String> {
        let own = |line: &&str| !line.starts_with("LAST-MODIFIED") && !line.starts_with("DTSTAMP");
        text.lines().filter(own).map(str::to_owned).collect()
    };
    let event = serde_json::to_value(fixture.event(id)).unwrap();
    let own = event["recurrenceOverrides"][DAY].clone();
    (lines(occurrence), lines(now), own)
}

#[test]
fn an_occurrence_keeps_its_place_when_the_series_loses_its_own() {
    let place = |name: &str| json!({"@type": "Location", "name": name});
    let (fixture, id) = series(
        json!({"locations": {"l1": place("Pub")}}),
        json!({"title": "Quiz", "locations/l1/name": "Bar"}),
    );
    let own = save_series(&fixture, &id, |line| !line.starts_with("LOCATION"));
    assert_eq!(
        own,
        json!({"title": "Quiz", "locations": {"l1": place("Bar")}})
    );
    assert_eq!(fixture.event(&id).locations, None);
}

fn alert(offset: &str) -> Value {
    json!({"@type": "Alert", "action": "display",
        "trigger": {"@type": "OffsetTrigger", "offset": offset}})
}

/// Whether `line` is not in an alarm.
fn no_alarm() -> impl Fn(&str) -> bool {
    let in_alarm = std::cell::Cell::new(false);
    move |line| {
        let starts = line.starts_with("BEGIN:VALARM");
        let was = in_alarm.replace((in_alarm.get() || starts) && !line.starts_with("END:VALARM"));
        !was && !starts
    }
}

#[test]
fn an_occurrence_keeps_its_alarm_when_the_series_loses_its_own() {
    let (fixture, id) = series(
        json!({"alerts": {"a": alert("-PT15M")}}),
        json!({"title": "Quiz", "alerts/a/trigger/offset": "-PT5M"}),
    );
    let own = save_series(&fixture, &id, no_alarm());
    assert_eq!(own["alerts"]["a"]["trigger"]["offset"], "-PT5M", "{own}");
    assert_eq!(fixture.event(&id).alerts, None);
}

/// The occurrence has no alarm, and then the series has none.
#[test]
fn a_removal_in_an_occurrence_goes_with_what_it_removed() {
    let (fixture, id) = series(
        json!({"alerts": {"a": alert("-PT15M")}}),
        json!({"title": "Quiz", "alerts/a": null}),
    );
    let (_, _, own) = save_only(&fixture, &id, no_alarm());
    assert_eq!(own, json!({"title": "Quiz"}));
}

#[test]
fn an_occurrence_without_one_alarm_keeps_the_other_one() {
    let (fixture, id) = series(
        json!({"alerts": {"a": alert("-PT15M"), "b": alert("-PT30M")}}),
        json!({"title": "Quiz", "alerts/a": null}),
    );
    let own = save_series(&fixture, &id, no_alarm());
    let own = own["alerts"].as_object().unwrap();
    assert_eq!(own.keys().collect::<Vec<_>>(), ["b"]);
}

/// The series loses a different alarm, so the change of the occurrence stays as it is.
#[test]
fn a_change_of_an_alarm_that_stays_is_not_made_whole() {
    let (fixture, id) = series(
        json!({"alerts": {"a": alert("-PT15M"), "b": alert("-PT30M")}}),
        json!({"title": "Quiz", "alerts/a/trigger/offset": "-PT5M"}),
    );
    // The alarms are in the order of their keys.
    let alarms = std::cell::Cell::new(0);
    let not_in_b = |line: &str| {
        let is_first_line = line.starts_with("BEGIN:VALARM");
        alarms.set(alarms.get() + usize::from(is_first_line));
        alarms.get() < 2
    };
    let (_, _, own) = save_only(&fixture, &id, not_in_b);
    let alerts = fixture.event(&id).alerts.unwrap();
    assert_eq!(alerts.keys().collect::<Vec<_>>(), ["a"]);
    let expected = json!({"title": "Quiz", "alerts/a/trigger/offset": "-PT5M"});
    assert_eq!(own, expected);
}

#[test]
fn an_occurrence_keeps_its_tags_when_the_series_loses_its_own() {
    let (fixture, id) = series(
        json!({"keywords": {"work": true}}),
        json!({"title": "Quiz", "keywords/fun": true}),
    );
    let own = save_series(&fixture, &id, |line| !line.starts_with("CATEGORIES"));
    assert_eq!(
        own,
        json!({"title": "Quiz", "keywords": {"fun": true, "work": true}})
    );
}

#[test]
fn an_occurrence_keeps_its_file_when_the_series_loses_its_own() {
    let (fixture, id) = series(json!({}), json!({"title": "Quiz"}));
    let blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |account| {
            account.add_blob("text/plain", b"agenda".to_vec())
        });
    let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
        "title": "agenda.txt", "contentType": "text/plain", "size": 6});
    fixture.patch(&id, json!({"links": {"f": link}}));
    fixture.patch(
        &id,
        json!({"recurrenceOverrides": {DAY: {"title": "Quiz", "links/f/title": "quiz.txt"}}}),
    );
    let own = save_series(&fixture, &id, |line| !line.starts_with("ATTACH"));
    assert_eq!(own["links"]["f"]["title"], "quiz.txt", "{own}");
    assert_eq!(fixture.event(&id).links.unwrap_or_default().len(), 0);
}
