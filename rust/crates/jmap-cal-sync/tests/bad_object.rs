// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One event that does not parse must not stop the sync of the calendar. The
//! sync skips it, asks for it again at each refresh until it parses, keeps the
//! cached copy, and refuses an edit of it.
//!
//! `jmap-book-sync` has the same cases in `tests/bad_object.rs`.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use common::spoil::{Flaw, Spoil, spoiled_client};
use jmap_cal_sync::{Base, CalSync, Itip, OnConflict, SyncError};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::{Value, json};

/// Two events in the calendar, a sync whose answers `Spoil` changes, and the spoil.
fn two_events(fixture: &Fixture) -> (Id, Id, CalSync, Spoil) {
    let good = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let bad = fixture.seed(&fixture.ours, "Board review", "2026-01-16T10:00:00");
    let spoil = Spoil::default();
    let sync = fixture.sync_with(spoiled_client(fixture.server.origin(), &spoil));
    (good, bad, sync, spoil)
}

fn uids(changed: &[jmap_cal_sync::ComponentInfo]) -> Vec<&str> {
    let mut uids: Vec<&str> = changed.iter().map(|info| info.uid.as_str()).collect();
    uids.sort_unstable();
    uids
}

#[test]
fn a_bad_event_does_not_stop_the_first_sync() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!(-1));

    let (_, events) = sync.list_existing().unwrap();

    assert_eq!(uids(&events), vec![good.as_str()]);
}

#[test]
fn a_bad_event_of_the_first_sync_comes_back_when_it_parses() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!(-1));
    let (tag, _) = sync.list_existing().unwrap();

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();

    assert_eq!(uids(&changes.changed), vec![bad.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
    assert_eq!(quiet.new_state, changes.new_state);
}

#[test]
fn a_bad_event_in_a_delta_does_not_stop_the_others_and_is_not_removed() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&good, json!({"title": "Standup (short)"}));
    fixture.patch(&bad, json!({"title": "Board review (moved)"}));
    spoil.set(bad.as_str(), "sequence", json!(-1));

    let changes = sync.get_changes(&state).unwrap();

    assert_eq!(uids(&changes.changed), vec![good.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);

    spoil.clear();
    let again = sync.get_changes(&changes.new_state).unwrap();
    assert_eq!(uids(&again.changed), vec![bad.as_str()]);
    assert!(again.changed[0].icalendar.contains("Board review (moved)"));
}

#[test]
fn a_delta_with_only_a_bad_event_succeeds() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&bad, json!({"title": "Board review (moved)"}));
    spoil.set(bad.as_str(), "showWithoutTime", json!("yes"));

    let changes = sync.get_changes(&state).unwrap();

    assert!(changes.changed.is_empty() && changes.removed.is_empty());
    assert_ne!(changes.new_state, state);
}

#[test]
fn a_bad_event_that_stays_bad_is_asked_again_alone() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!(-1));
    let (tag, _) = sync.list_existing().unwrap();
    spoil.take_asked();

    let first = sync.get_changes(&tag).unwrap();
    let second = sync.get_changes(&first.new_state).unwrap();

    assert!(first.changed.is_empty() && second.changed.is_empty());
    assert!(first.removed.is_empty() && second.removed.is_empty());
    let asked: Vec<Vec<String>> = spoil
        .take_asked()
        .into_iter()
        .filter(|ids| !ids.is_empty())
        .collect();
    assert_eq!(
        asked,
        vec![vec![bad.to_string()], vec![bad.to_string()]],
        "each refresh asks again for the bad event, and only for it"
    );
}

#[test]
fn a_bad_event_destroyed_later_is_reported_as_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!(-1));
    let (tag, _) = sync.list_existing().unwrap();
    let quiet_tag = sync.get_changes(&tag).unwrap().new_state;

    fixture
        .client()
        .event_destroy(&fixture.account_id, &bad)
        .unwrap();
    let changes = sync.get_changes(&quiet_tag).unwrap();

    assert_eq!(changes.removed, vec![bad.to_string()]);
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
}

#[test]
fn the_full_listing_keeps_the_cached_copy_of_a_bad_event() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let cached = sync.load_component(bad.as_str()).unwrap().icalendar;
    spoil.set(bad.as_str(), "sequence", json!(-1));

    let (_, events) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();

    assert_eq!(uids(&events), {
        let mut both = vec![good.as_str(), bad.as_str()];
        both.sort_unstable();
        both
    });
    let kept = events.iter().find(|info| info.uid == bad.as_str()).unwrap();
    assert_eq!(kept.icalendar, cached);
    assert_eq!(kept.revision, jmap_object_sync::revision_of(&cached));
}

#[test]
fn an_edit_of_a_bad_event_fails_and_leaves_the_server_copy() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    let edited = sync
        .load_component(bad.as_str())
        .unwrap()
        .icalendar
        .replace("SUMMARY:Board review", "SUMMARY:Board review moved");
    spoil.set(bad.as_str(), "sequence", json!(-1));

    let error = sync.save_component(&edited, Some(bad.as_str()));

    assert!(
        matches!(&error, Err(jmap_cal_sync::SyncError::Client(jmap_client::Error::Protocol(message))) if message.contains(bad.as_str())),
        "{error:?}"
    );
    assert_eq!(fixture.event(&bad).title.as_deref(), Some("Board review"));
}

#[test]
fn the_get_answer_names_the_bad_property_without_its_value() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!("Alice Example"));

    let response = sync
        .client()
        .event_get(&fixture.account_id, &[good.clone(), bad.clone()])
        .unwrap();

    assert_eq!(response.list.len(), 1);
    assert_eq!(response.invalid.len(), 1);
    assert_eq!(response.invalid[0].id.as_ref(), Some(&bad));
    let reason = &response.invalid[0].reason;
    assert!(reason.contains("sequence"), "{reason}");
    assert!(!reason.contains("Alice"), "{reason}");
}

#[test]
fn a_bad_event_without_a_string_id_comes_back_when_it_parses() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let cached = sync.load_component(bad.as_str()).unwrap().icalendar;
    spoil.set(bad.as_str(), "id", json!(7));

    let (tag, events) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();

    assert_eq!(uids(&events), {
        let mut both = vec![good.as_str(), bad.as_str()];
        both.sort_unstable();
        both
    });
    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();
    assert_eq!(uids(&changes.changed), vec![bad.as_str()]);
}

/// Whether `error` is a protocol error that names `id`.
fn is_protocol_error_about(error: &SyncError, id: &Id) -> bool {
    matches!(error, SyncError::Client(jmap_client::Error::Protocol(message)) if message.contains(id.as_str()))
}

#[test]
fn an_event_with_a_null_id_does_not_stop_the_listing_and_comes_back() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let cached = sync.load_component(bad.as_str()).unwrap().icalendar;
    spoil.set(bad.as_str(), "id", Value::Null);

    let (_, events) = sync.list_existing().unwrap();
    assert_eq!(uids(&events), [good.as_str()]);
    let (tag, events) = sync
        .list_existing_with_earlier(&|id| (id == bad.as_str()).then(|| cached.clone()))
        .unwrap();
    let kept = events.iter().find(|info| info.uid == bad.as_str()).unwrap();
    assert_eq!(kept.icalendar, cached);

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();
    assert_eq!(uids(&changes.changed), [bad.as_str()]);
}

#[test]
fn an_event_with_a_null_id_in_a_delta_is_kept_and_asked_for_again() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&good, json!({"title": "Standup (short)"}));
    fixture.patch(&bad, json!({"title": "Board review (moved)"}));
    spoil.set(bad.as_str(), "id", Value::Null);

    let changes = sync.get_changes(&state).unwrap();

    assert_eq!(uids(&changes.changed), [good.as_str()]);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
    spoil.clear();
    let again = sync.get_changes(&changes.new_state).unwrap();
    assert_eq!(uids(&again.changed), [bad.as_str()]);
}

/// An answer that does not name the event that the save asked for is no base for a patch.
#[test]
fn an_edit_writes_nothing_when_the_answer_is_not_about_the_event() {
    let fixture = Fixture::start();
    let (good, bad, sync, spoil) = two_events(&fixture);
    let loaded = sync.load_component(bad.as_str()).unwrap().icalendar;
    let edited = loaded.replace("Board review", "Board lunch");
    for flaw in [
        Flaw::set("id", Value::Null),
        Flaw::set("id", json!(good.as_str())),
        Flaw::leave_out(),
    ] {
        spoil.add(bad.as_str(), flaw);
        for base in [None, Some(OnConflict::KeepLocal)] {
            let base = base.map(|on_conflict| Base {
                icalendar: &loaded,
                on_conflict,
            });
            let error = sync
                .save_component_since(base, &edited, Some(bad.as_str()), Itip::Send)
                .unwrap_err();
            assert!(is_protocol_error_about(&error, &bad), "{error:?}");
            assert_eq!(fixture.event(&bad).title.as_deref(), Some("Board review"));
        }
        let error = sync.load_component(bad.as_str()).unwrap_err();
        assert!(is_protocol_error_about(&error, &bad), "{error:?}");
    }
}

/// The delete asks who organises the meeting. No answer must not count as "somebody else".
#[test]
fn a_delete_without_an_answer_about_the_event_deletes_nothing() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    let sync = sync.with_server_scheduling(true);
    spoil.add(bad.as_str(), Flaw::leave_out());

    let error = sync
        .remove_component_with(bad.as_str(), Itip::Suppress)
        .unwrap_err();

    assert!(is_protocol_error_about(&error, &bad), "{error:?}");
    assert_eq!(fixture.event(&bad).title.as_deref(), Some("Board review"));
}

/// A retry answer with no usable `calendarIds` does not tell that the event moved out.
#[test]
fn an_event_with_unknown_membership_is_kept_and_asked_for_again() {
    for unknown in [Value::Null, json!({})] {
        let fixture = Fixture::start();
        let (_, bad, sync, spoil) = two_events(&fixture);
        let (state, _) = sync.list_existing().unwrap();
        fixture.patch(&bad, json!({"title": "Board lunch"}));
        spoil.set(bad.as_str(), "sequence", json!(-1));
        let tag = sync.get_changes(&state).unwrap().new_state;

        spoil.set(bad.as_str(), "calendarIds", unknown);
        let next = sync.get_changes(&tag).unwrap();
        spoil.clear();
        let recovered = sync.get_changes(&next.new_state).unwrap();

        assert!(next.changed.is_empty() && next.removed.is_empty());
        assert_eq!(uids(&recovered.changed), [bad.as_str()]);
        assert_eq!(recovered.new_state, fixture_state(&fixture));
    }
}

fn fixture_state(fixture: &Fixture) -> jmap_proto::State {
    fixture
        .client()
        .calendar_event_state(&fixture.account_id)
        .unwrap()
}

#[test]
fn a_bad_event_that_moved_to_another_calendar_is_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "sequence", json!(-1));
    let (tag, _) = sync.list_existing().unwrap();
    fixture.set_calendar_ids(&bad, BTreeMap::from([(fixture.theirs.clone(), true)]));

    spoil.clear();
    let changes = sync.get_changes(&tag).unwrap();

    assert_eq!(changes.removed, [bad.to_string()]);
    assert_eq!(changes.new_state, fixture_state(&fixture));
}

/// [`two_events`], each with a reminder whose text the server sends only to a get that names it.
fn two_reminded_events() -> (Fixture, Id, Id, CalSync, Spoil) {
    let fixture = Fixture::start_with(MockServer::builder().alert_ical_only_when_named());
    let (good, bad, sync, spoil) = two_events(&fixture);
    for id in [&good, &bad] {
        fixture.patch(
            id,
            json!({"alerts": {"k1": {
                "@type": "Alert",
                "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
                "action": "display",
                "iCalendar": {
                    "name": "valarm",
                    "properties": [["description", {}, "text", "Bring the cake"]],
                },
            }}}),
        );
    }
    (fixture, good, bad, sync, spoil)
}

/// Each answer that does not give the reminder texts of the event.
fn answers_without_reminder_texts() -> [Flaw; 7] {
    [
        Flaw::set("alerts", json!(7)),
        Flaw::set("alerts", Value::Null),
        Flaw::set("alerts", json!({})),
        Flaw::set("alerts", json!({"k1": 7})),
        Flaw::set("recurrenceOverrides", json!("weekly")),
        Flaw::set("id", Value::Null),
        Flaw::leave_out(),
    ]
    .map(Flaw::when_named)
}

#[test]
fn a_bad_answer_about_the_reminder_texts_counts_as_a_bad_event() {
    for flaw in answers_without_reminder_texts() {
        let (fixture, good, bad, sync, spoil) = two_reminded_events();
        let cached = sync.load_component(bad.as_str()).unwrap().icalendar;
        let earlier = |id: &str| (id == bad.as_str()).then(|| cached.clone());
        spoil.add(bad.as_str(), flaw);

        let error = sync.load_component(bad.as_str()).unwrap_err();
        assert!(is_protocol_error_about(&error, &bad), "{error:?}");

        let (tag, events) = sync.list_existing_with_earlier(&earlier).unwrap();
        assert_eq!(events.len(), 2, "{events:?}");
        for info in &events {
            assert!(
                info.icalendar.contains("DESCRIPTION:Bring the cake"),
                "{}",
                info.icalendar
            );
        }

        fixture.patch(&good, json!({"title": "Standup (short)"}));
        fixture.patch(&bad, json!({"title": "Board lunch"}));
        let changes = sync.get_changes_with_earlier(&tag, &earlier).unwrap();
        assert_eq!(uids(&changes.changed), [good.as_str()]);
        assert!(changes.removed.is_empty(), "{:?}", changes.removed);

        spoil.clear();
        let again = sync.get_changes(&changes.new_state).unwrap();
        assert_eq!(uids(&again.changed), [bad.as_str()]);
        assert!(again.changed[0].icalendar.contains("Bring the cake"));
    }
}

#[test]
fn an_event_that_is_gone_at_the_reminder_get_is_removed() {
    let (fixture, _, bad, sync, spoil) = two_reminded_events();
    let (state, _) = sync.list_existing().unwrap();
    fixture.patch(&bad, json!({"title": "Board lunch"}));
    spoil.add(bad.as_str(), Flaw::not_found().when_named());

    let changes = sync.get_changes(&state).unwrap();

    assert!(changes.changed.is_empty(), "{:?}", changes.changed);
    assert_eq!(changes.removed, [bad.to_string()]);
    assert_eq!(changes.new_state, fixture_state(&fixture));
}

/// A property that does not parse does not hide which calendars hold the event.
#[test]
fn a_bad_event_is_removed_from_this_calendar_only() {
    for in_other_calendar in [true, false] {
        let fixture = Fixture::start();
        let (_, bad, sync, spoil) = two_events(&fixture);
        if in_other_calendar {
            let other_calendar = format!("calendarIds/{}", fixture.theirs);
            fixture.patch(&bad, json!({ other_calendar: true }));
        }
        spoil.add(
            bad.as_str(),
            Flaw::set("sequence", json!(-1)).when_not_named(),
        );
        assert!(sync.load_component(bad.as_str()).is_err());

        sync.remove_component(bad.as_str()).unwrap();

        let ids = std::slice::from_ref(&bad);
        let client = fixture.client();
        let left = client.event_get(&fixture.account_id, ids).unwrap().list;
        let calendars: Vec<_> = left
            .into_iter()
            .map(|event| event.calendar_ids.unwrap())
            .collect();
        let expected = in_other_calendar.then(|| BTreeMap::from([(fixture.theirs.clone(), true)]));
        assert_eq!(calendars, Vec::from_iter(expected));
    }
}

/// With no usable answer about the calendars, a different calendar can hold the event.
#[test]
fn an_event_with_unreadable_calendars_is_not_removed() {
    let fixture = Fixture::start();
    let (_, bad, sync, spoil) = two_events(&fixture);
    spoil.set(bad.as_str(), "calendarIds", json!("none"));

    assert!(sync.remove_component(bad.as_str()).is_err());

    fixture.event(&bad);
}
