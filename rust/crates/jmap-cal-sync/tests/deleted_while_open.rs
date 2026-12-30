// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An editor of a series from before another client deleted an occurrence. The text of the
//! editor has no `EXDATE` for it, but the user did not ask for the occurrence.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict};
use serde_json::{Value, json};

const DAY: &str = "2026-12-11T10:00:00";

/// Saves the series alone in an editor from when the server had `before` for the occurrence.
/// The server has `now` for it at the time of the save. Gives what it has after the save.
fn save_series(before: Value, now: Value, itip: Itip) -> Value {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Weekly", "2026-12-10T10:00:00");
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    fixture.patch(&id, json!({"recurrenceRule": rule}));
    let entry = format!("recurrenceOverrides/{DAY}");
    fixture.patch(&id, json!({"recurrenceOverrides": {DAY: before}}));
    let sync = fixture.sync();
    let base = sync.load_component(id.as_str()).unwrap().icalendar;
    fixture.patch(&id, json!({entry: now}));

    let end = base.find("END:VEVENT").unwrap();
    let series: String = base[..end]
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("EXDATE"))
        .collect();
    let edited = series.replace("SUMMARY:Weekly", "SUMMARY:Mine") + "END:VEVENT\r\nEND:VCALENDAR";
    let since = Base {
        icalendar: &base,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_component_since(Some(since), &edited, Some(id.as_str()), itip)
        .unwrap();
    let event = serde_json::to_value(fixture.event(&id)).unwrap();
    assert_eq!(event["title"], "Mine");
    event["recurrenceOverrides"][DAY].clone()
}

#[test]
fn an_occurrence_that_another_client_deleted_stays_deleted() {
    let deleted = json!({"excluded": true});
    let own = save_series(json!({"title": "Quiz"}), deleted.clone(), Itip::Send);
    assert_eq!(own, deleted);
}

/// The editor showed the occurrence as deleted, for example before an undo.
#[test]
fn the_user_can_bring_a_deleted_occurrence_back() {
    let deleted = json!({"excluded": true});
    let own = save_series(deleted.clone(), deleted, Itip::Send);
    assert_eq!(own, Value::Null);
}

/// The occurrence is still there on the server, so the save must not delete it.
#[test]
fn an_occurrence_that_follows_the_series_again_is_not_deleted() {
    let title = json!({"title": "Quiz"});
    let own = save_series(title.clone(), title, Itip::Send);
    assert_eq!(own, Value::Null);
}

#[test]
fn a_received_message_brings_a_deleted_occurrence_back() {
    let deleted = json!({"excluded": true});
    let received = Itip::Received { reply: false };
    let own = save_series(json!({"title": "Quiz"}), deleted, received);
    assert_eq!(own, Value::Null);
}

/// The text has no rule any more, but it still names a deletion that the editor knew.
#[test]
fn a_known_deletion_in_the_text_stays_without_the_rule() {
    const OTHER: &str = "2026-12-12T10:00:00";
    const THIRD: &str = "2026-12-13T10:00:00";
    let deleted = json!({"excluded": true});
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Weekly", "2026-12-10T10:00:00");
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    let mut known = json!({DAY: deleted});
    fixture.patch(
        &id,
        json!({"recurrenceRule": rule, "recurrenceOverrides": known}),
    );
    let sync = fixture.sync();
    let base = sync.load_component(id.as_str()).unwrap().icalendar;
    let unseen = format!("recurrenceOverrides/{OTHER}");
    let titled = format!("recurrenceOverrides/{THIRD}");
    fixture.patch(&id, json!({unseen: deleted, titled: {"title": "Quiz"}}));

    let lines = base.split_inclusive('\n');
    let edited: String = lines.filter(|line| !line.starts_with("RRULE")).collect();
    let since = Base {
        icalendar: &base,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_component_since(Some(since), &edited, Some(id.as_str()), Itip::Send)
        .unwrap();
    let event = serde_json::to_value(fixture.event(&id)).unwrap();
    assert_eq!(event["recurrenceRule"], Value::Null);
    known[THIRD] = json!({"title": "Quiz"});
    assert_eq!(event["recurrenceOverrides"], known);
}

/// Another client deletes the first day of a series that has only additional dates.
#[test]
fn a_deletion_hides_no_event_that_has_lost_its_additional_dates() {
    const FIRST: &str = "2026-12-10T10:00:00";
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily"});
    let deleted = json!({"excluded": true});
    let dates = json!({DAY: {}});
    let now = json!({"recurrenceOverrides": {DAY: {}, FIRST: deleted}});
    let mut with_rule = now.clone();
    with_rule["recurrenceRule"] = rule;
    for (before, removes_dates, now, expected) in [
        (&dates, true, &now, Value::Null),
        (&dates, false, &now, now["recurrenceOverrides"].clone()),
        // The event is still a series, because another client gave it a rule.
        (&dates, true, &with_rule, json!({FIRST: deleted})),
        // The editor showed a single event.
        (&Value::Null, true, &now, now["recurrenceOverrides"].clone()),
    ] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Weekly", FIRST);
        fixture.patch(&id, json!({"recurrenceOverrides": before}));
        let sync = fixture.sync();
        let base = sync.load_component(id.as_str()).unwrap().icalendar;
        fixture.patch(&id, now.clone());

        let lines = base.split_inclusive('\n');
        let is_kept = |line: &&str| !(removes_dates && line.starts_with("RDATE"));
        let edited: String = lines.filter(is_kept).collect();
        let edited = edited.replace("SUMMARY:Weekly", "SUMMARY:Mine");
        let since = Base {
            icalendar: &base,
            on_conflict: OnConflict::KeepLocal,
        };
        sync.save_component_since(Some(since), &edited, Some(id.as_str()), Itip::Send)
            .unwrap();
        let event = serde_json::to_value(fixture.event(&id)).unwrap();
        assert_eq!(event["title"], "Mine");
        let own = &event["recurrenceOverrides"];
        assert_eq!(*own, expected, "{before}, {removes_dates}, {now}");
    }
}
