// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user and another client change the categories or the reminders of one occurrence.
//!
//! Each category and each reminder is an entry of its own, as in an event with no series.

mod common;

use std::collections::BTreeSet;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict, SyncError};
use jmap_proto::Id;
use serde_json::{Value, json};

const OCCURRENCE: &str = "2026-01-20T09:00:00";
const ALL_MODES: [OnConflict; 3] = [
    OnConflict::KeepLocal,
    OnConflict::KeepServer,
    OnConflict::Fail,
];

fn tags(names: &[&str]) -> Value {
    names.iter().map(|name| (*name, true)).collect()
}

fn alert(before: &str) -> Value {
    json!({
        "@type": "Alert",
        "action": "display",
        "trigger": {"@type": "OffsetTrigger", "offset": before},
    })
}

/// A daily event with the category "work" and the reminder "r1", as Evolution shows it.
struct Series {
    fixture: Fixture,
    id: Id,
    shown: String,
}

impl Series {
    /// The occurrence has the fields `own`. With `None`, it has no override.
    fn start(own: Option<Value>) -> Self {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        let mut event = json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "keywords": tags(&["work"]),
            "alerts": {"r1": alert("-PT10M")},
        });
        if let Some(own) = own {
            event["recurrenceOverrides"] = json!({OCCURRENCE: own});
        }
        fixture.patch(&id, event);
        let loaded = fixture.sync().load_component(id.as_str()).unwrap();
        let shown = loaded.icalendar.replace("\r\n ", "");
        Self { fixture, id, shown }
    }

    /// The shown event with an occurrence that `edit` changes.
    fn with_occurrence(&self, edit: impl Fn(&str) -> String) -> String {
        let (start, end) = ("BEGIN:VEVENT\r\n", "END:VEVENT\r\n");
        let series_end = self.shown.find(end).unwrap() + end.len();
        let series = &self.shown[self.shown.find(start).unwrap()..series_end];
        let occurrence: String = series
            .split_inclusive("\r\n")
            .filter(|line| !line.starts_with("RRULE"))
            .map(|line| line.replace("20260115", "20260120"))
            .collect();
        let named = format!("{start}RECURRENCE-ID:20260120T090000Z\r\n");
        let occurrence = edit(&occurrence.replacen(start, &named, 1));
        format!("{}{occurrence}END:VCALENDAR\r\n", &self.shown[..series_end])
    }

    fn with_categories(&self, names: &str) -> String {
        self.with_occurrence(|text| {
            assert!(text.contains("CATEGORIES:work\r\n"), "{text}");
            text.replace(
                "CATEGORIES:work\r\n",
                &match names {
                    "" => String::new(),
                    names => format!("CATEGORIES:{names}\r\n"),
                },
            )
        })
    }

    /// Another client gives the event the entry `path`.
    fn change(&self, path: &str, value: Value) {
        self.fixture.patch(&self.id, json!({path: value}));
    }

    /// Another client gives the occurrence the fields `own`.
    fn change_occurrence(&self, own: Value) {
        self.change(&format!("recurrenceOverrides/{OCCURRENCE}"), own);
    }

    fn save(&self, base: &str, edited: &str, on_conflict: OnConflict) -> Result<(), SyncError> {
        let base = Base {
            icalendar: base,
            on_conflict,
        };
        let id = Some(self.id.as_str());
        let sync = self.fixture.sync();
        sync.save_component_since(Some(base), edited, id, Itip::Send)
            .map(|_| ())
    }

    fn occurrence(&self) -> Value {
        let event = self.fixture.event(&self.id);
        event.recurrence_overrides.expect("overrides")[OCCURRENCE].clone()
    }
}

/// The offsets of the reminders in `own`.
fn offsets(own: &Value) -> BTreeSet<String> {
    let alerts = own["alerts"].as_object().expect("reminders").values();
    alerts
        .map(|alert| alert["trigger"]["offset"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_category_from_each_client_stays() {
    for on_conflict in ALL_MODES {
        let series = Series::start(None);
        series.change_occurrence(json!({"keywords": tags(&["work", "theirs"])}));
        let edited = series.with_categories("work,mine");
        series.save(&series.shown, &edited, on_conflict).unwrap();
        assert_eq!(
            series.occurrence(),
            json!({"keywords": tags(&["work", "theirs", "mine"])}),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn a_category_that_the_user_removes_goes_and_the_new_one_stays() {
    for on_conflict in ALL_MODES {
        let series = Series::start(None);
        series.change_occurrence(json!({"keywords": tags(&["work", "theirs"])}));
        let edited = series.with_categories("");
        series.save(&series.shown, &edited, on_conflict).unwrap();
        assert_eq!(
            series.occurrence(),
            json!({"keywords": tags(&["theirs"])}),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn an_occurrence_can_lose_its_last_category() {
    let series = Series::start(None);
    let edited = series.with_categories("");
    series
        .save(&series.shown, &edited, OnConflict::KeepServer)
        .unwrap();
    assert_eq!(series.occurrence(), json!({"keywords": null}));
}

#[test]
fn a_new_category_of_the_series_comes_to_the_occurrence_of_the_user() {
    let series = Series::start(None);
    series.change("keywords/theirs", json!(true));
    let edited = series.with_categories("work,mine");
    series
        .save(&series.shown, &edited, OnConflict::Fail)
        .unwrap();
    assert_eq!(
        series.occurrence(),
        json!({"keywords": tags(&["work", "theirs", "mine"])})
    );
}

#[test]
fn a_category_that_comes_back_after_a_lost_answer_stays() {
    let series = Series::start(None);
    let sent = series.with_categories("mine");
    let keep = OnConflict::KeepServer;
    series.save(&series.shown, &sent, keep).unwrap();
    series.change_occurrence(json!({"keywords": tags(&["mine", "theirs"])}));
    let sync = series.fixture.sync();
    let base = sync.version_after(series.id.as_str(), &series.shown, &[sent]);
    let base = base.expect("the server shows the first save");
    let edited = series.with_categories("work");
    series.save(&base, &edited, keep).unwrap();
    assert_eq!(
        series.occurrence(),
        json!({"keywords": tags(&["work", "theirs"])})
    );
}

#[test]
fn a_reminder_from_each_client_stays() {
    for on_conflict in ALL_MODES {
        let series = Series::start(None);
        series.change_occurrence(json!({
            "alerts": {"r1": alert("-PT10M"), "r2": alert("-PT20M")},
        }));
        let edited = series.with_occurrence(|text| {
            let own = "BEGIN:VALARM\r\nUID:r3\r\nACTION:DISPLAY\r\nDESCRIPTION:Standup\r\n\
                       TRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT";
            text.replace("END:VEVENT", own)
        });
        series.save(&series.shown, &edited, on_conflict).unwrap();
        assert_eq!(
            offsets(&series.occurrence()),
            ["-PT10M", "-PT20M", "-PT30M"].map(str::to_owned).into(),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn only_the_reminder_that_both_sides_changed_is_a_conflict() {
    let save = |on_conflict| {
        let series = Series::start(None);
        series.change_occurrence(json!({
            "alerts": {"r1": alert("-PT15M"), "r2": alert("-PT20M")},
        }));
        let edited = series.with_occurrence(|text| {
            assert!(text.contains("TRIGGER:-PT10M"), "{text}");
            text.replace("TRIGGER:-PT10M", "TRIGGER:-PT5M")
        });
        let saved = series.save(&series.shown, &edited, on_conflict);
        (saved, offsets(&series.occurrence()))
    };
    let with_theirs = |first: &str| [first, "-PT20M"].map(str::to_owned).into();
    assert_eq!(save(OnConflict::KeepLocal).1, with_theirs("-PT5M"));
    assert_eq!(save(OnConflict::KeepServer).1, with_theirs("-PT15M"));
    let (refused, own) = save(OnConflict::Fail);
    assert!(
        matches!(refused, Err(SyncError::OutOfSync(_))),
        "{refused:?}"
    );
    assert_eq!(own, with_theirs("-PT15M"));
}

/// The event with one new reminder, which has no name as in Evolution.
fn with_reminder(text: &str, before: &str) -> String {
    let alarm = format!(
        "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Standup\r\nTRIGGER:-PT{before}M\r\n\
         END:VALARM\r\nEND:VEVENT"
    );
    text.replacen("END:VEVENT", &alarm, 1)
}

#[test]
fn a_new_reminder_from_each_client_stays_also_with_the_same_key() {
    for on_conflict in ALL_MODES {
        let series = Series::start(None);
        series.change("alerts/a1", alert("-PT20M"));
        let edited = with_reminder(&series.shown, "30");
        series.save(&series.shown, &edited, on_conflict).unwrap();
        let event = series.fixture.event(&series.id);
        assert_eq!(
            offsets(&json!({"alerts": event.alerts})),
            ["-PT10M", "-PT20M", "-PT30M"].map(str::to_owned).into(),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn an_occurrence_keeps_a_new_reminder_from_each_client() {
    let theirs = [
        json!({"alerts": {"r1": alert("-PT10M"), "a1": alert("-PT20M")}}),
        json!({"alerts/a1": alert("-PT20M")}),
    ];
    for own in theirs {
        for on_conflict in ALL_MODES {
            let series = Series::start(None);
            series.change_occurrence(own.clone());
            let edited = series.with_occurrence(|text| with_reminder(text, "30"));
            series.save(&series.shown, &edited, on_conflict).unwrap();
            assert_eq!(
                offsets(&series.occurrence()),
                ["-PT10M", "-PT20M", "-PT30M"].map(str::to_owned).into(),
                "{own} {on_conflict:?}"
            );
        }
    }
}

/// The first save got no answer, and the server gave its reminder a new key.
#[test]
fn a_repeated_save_adds_no_second_reminder() {
    let series = Series::start(None);
    series.change("alerts/a1", alert("-PT20M"));
    let edited = with_reminder(&series.shown, "30");
    for _ in 0..2 {
        let keep = OnConflict::KeepServer;
        series.save(&series.shown, &edited, keep).unwrap();
    }
    let alerts = series.fixture.event(&series.id).alerts.unwrap();
    assert_eq!(alerts.len(), 3, "{alerts:?}");
}

#[test]
fn a_reminder_that_the_editor_writes_with_no_name_keeps_its_key() {
    let series = Series::start(None);
    let edited = series.shown.replacen("UID:r1\r\n", "", 1);
    assert_ne!(edited, series.shown);
    let edited = with_reminder(&edited, "30");
    let keep = OnConflict::KeepServer;
    series.save(&series.shown, &edited, keep).unwrap();
    let alerts = series.fixture.event(&series.id).alerts.unwrap();
    assert_eq!(alerts.len(), 2, "{alerts:?}");
    assert_eq!(alerts["r1"], alert("-PT10M"));
}

#[test]
fn a_new_reminder_with_the_old_time_of_a_changed_one_stays_beside_it() {
    let series = Series::start(None);
    let changed = series.shown.replace("TRIGGER:-PT10M", "TRIGGER:-PT5M");
    let edited = with_reminder(&changed, "10");
    let keep = OnConflict::KeepServer;
    series.save(&series.shown, &edited, keep).unwrap();
    let alerts = json!({"alerts": series.fixture.event(&series.id).alerts});
    let both = ["-PT10M", "-PT5M"].map(str::to_owned).into();
    assert_eq!(offsets(&alerts), both);
    assert_eq!(alerts["alerts"]["r1"], alert("-PT5M"));
}

/// Another client changed the reminder of the series only.
#[test]
fn a_changed_reminder_of_an_occurrence_is_no_conflict_with_the_series() {
    for on_conflict in ALL_MODES {
        let series = Series::start(None);
        series.change("alerts/r1", alert("-PT15M"));
        let edited = series.with_occurrence(|text| text.replace("TRIGGER:-PT10M", "TRIGGER:-PT5M"));
        series.save(&series.shown, &edited, on_conflict).unwrap();
        let own = ["-PT5M".to_owned()].into();
        assert_eq!(offsets(&series.occurrence()), own, "{on_conflict:?}");
    }
}

/// Another client removes one of two new categories before the user saves again.
#[test]
fn a_category_that_went_after_a_lost_answer_can_come_back() {
    let series = Series::start(None);
    let sent = series.with_categories("work,mine,gone");
    let keep = OnConflict::KeepServer;
    series.save(&series.shown, &sent, keep).unwrap();
    series.change_occurrence(json!({"keywords": tags(&["work", "mine"])}));
    let sync = series.fixture.sync();
    let base = sync.version_after(
        series.id.as_str(),
        &series.shown,
        std::slice::from_ref(&sent),
    );
    let base = base.expect("the server shows a part of the first save");
    series.save(&base, &sent, keep).unwrap();
    assert_eq!(
        series.occurrence(),
        json!({"keywords": tags(&["work", "mine", "gone"])})
    );
}

/// The offsets of the reminders after two saves of an editor, for the event or an occurrence.
///
/// The first save adds a reminder with the offset 30, and gets no answer. The next one has `next`
/// in its place. `their_key` is the key of a new reminder of another client, and `dismisses` tells
/// whether the user dismisses the reminder of the first save between the two.
fn after_a_lost_answer(
    in_occurrence: bool,
    their_key: Option<&str>,
    dismisses: bool,
    next: Option<&str>,
) -> BTreeSet<String> {
    let series = Series::start(None);
    if let Some(key) = their_key {
        series.change(&format!("alerts/{key}"), alert("-PT20M"));
    }
    let edited = |before: Option<&str>| {
        let add = |text: &str| before.map_or(text.to_owned(), |before| with_reminder(text, before));
        match in_occurrence {
            true => series.with_occurrence(add),
            false => add(&series.shown),
        }
    };
    let alerts = || {
        let of_series = json!(series.fixture.event(&series.id).alerts);
        let own = in_occurrence.then(|| series.occurrence().get("alerts").cloned());
        own.flatten().unwrap_or(of_series)
    };
    let sent = edited(Some("30"));
    let keep = OnConflict::KeepServer;
    series.save(&series.shown, &sent, keep).unwrap();
    if dismisses {
        let mut dismissed = alerts();
        let new = dismissed.as_object_mut().unwrap().values_mut();
        let mut new = new.filter(|alert| alert["trigger"]["offset"] == "-PT30M");
        new.next().unwrap()["acknowledged"] = json!("2026-01-01T00:00:00Z");
        match in_occurrence {
            true => series.change_occurrence(json!({"alerts": dismissed})),
            false => series.change("alerts", dismissed),
        }
    }
    let sync = series.fixture.sync();
    let base = sync.version_after(series.id.as_str(), &series.shown, &[sent]);
    let base = base.expect("the server shows the first save");
    series.save(&base, &edited(next), keep).unwrap();
    let alerts = alerts();
    let count = alerts.as_object().unwrap().len();
    let offsets = offsets(&json!({"alerts": alerts}));
    assert_eq!(count, offsets.len(), "{alerts}");
    let is_dismissed = alerts.to_string().contains("acknowledged");
    assert_eq!(is_dismissed, dismisses && next == Some("30"), "{alerts}");
    offsets
}

#[test]
fn a_new_reminder_after_a_lost_answer_follows_the_editor() {
    for in_occurrence in [false, true] {
        for their_key in [None, Some("a1"), Some("r2")] {
            for dismisses in [false, true] {
                for next in [None, Some("25"), Some("30")] {
                    let found = after_a_lost_answer(in_occurrence, their_key, dismisses, next);
                    let mut expected = BTreeSet::from(["-PT10M".to_owned()]);
                    expected.extend(their_key.map(|_| "-PT20M".to_owned()));
                    expected.extend(next.map(|next| format!("-PT{next}M")));
                    let case = format!("{in_occurrence} {their_key:?} {dismisses} {next:?}");
                    assert_eq!(found, expected, "{case}");
                }
            }
        }
    }
}

/// Another client removes the only category, reminder or place of the occurrence.
#[test]
fn an_occurrence_that_lost_its_last_entry_shows_none_and_can_get_a_new_one() {
    let cases = [
        ("alerts", "r1", "BEGIN:VALARM"),
        ("keywords", "work", "CATEGORIES"),
        ("locations", "l1", "LOCATION"),
    ];
    for (name, key, line) in cases {
        for own in [json!({format!("{name}/{key}"): null}), json!({name: null})] {
            let series = Series::start(None);
            series.change(
                "locations",
                json!({"l1": {"@type": "Location", "name": "Room"}}),
            );
            series.change_occurrence(own.clone());
            let sync = series.fixture.sync();
            let shown = sync.load_component(series.id.as_str()).unwrap().icalendar;
            let (rest, occurrence) = shown.split_at(shown.rfind("BEGIN:VEVENT").unwrap());
            assert!(occurrence.contains("RECURRENCE-ID"), "{own}: {shown}");
            assert!(!occurrence.contains(line), "{own}: {shown}");

            let new = match name {
                "alerts" => with_reminder(occurrence, "30"),
                _ => occurrence.replacen("END:VEVENT", &format!("{line}:New\r\nEND:VEVENT"), 1),
            };
            let edited = format!("{rest}{new}");
            series.save(&shown, &edited, OnConflict::Fail).unwrap();
            let entries = series.occurrence()[name].as_object().map(|own| own.len());
            assert_eq!(entries, Some(1), "{own}: {}", series.occurrence());
        }
    }
}
