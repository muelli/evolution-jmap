// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save with a base copy follows `OnConflict` for a property that both the
//! user and a different client changed.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;

use common::Fixture;
use common::race::{AfterEachTransport, DelayedDeliveryTransport, Gate};
use jmap_cal_sync::{Base, Itip, OnConflict, SyncError};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use serde_json::json;

/// Seeds "Standup" and returns its id and the iCalendar that a load gives.
fn loaded(fixture: &Fixture) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    assert!(icalendar.contains("SUMMARY:Standup\r\n"), "{icalendar}");
    (id, icalendar)
}

fn described(icalendar: &str) -> String {
    icalendar.replacen("END:VEVENT", "DESCRIPTION:new\r\nEND:VEVENT", 1)
}

fn save(
    fixture: &Fixture,
    id: &Id,
    edited: &str,
    loaded: &str,
    on_conflict: OnConflict,
) -> Result<jmap_cal_sync::ComponentInfo, SyncError> {
    fixture.sync().save_component_since(
        Some(Base {
            icalendar: loaded,
            on_conflict,
        }),
        edited,
        Some(id.as_str()),
        Itip::Send,
    )
}

#[test]
fn keep_server_keeps_the_server_value_and_still_sends_the_other_edits() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"title": "Standup (moved)"}));

    let edited = described(&loaded).replace("SUMMARY:Standup\r\n", "SUMMARY:Standup local\r\n");
    let saved = save(&fixture, &id, &edited, &loaded, OnConflict::KeepServer).unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup (moved)"));
    assert_eq!(stored.description.as_deref(), Some("new"));
    assert!(
        saved.icalendar.contains("SUMMARY:Standup (moved)"),
        "{}",
        saved.icalendar
    );
}

#[test]
fn fail_refuses_a_conflict_and_writes_nothing() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"title": "Standup (moved)"}));

    let edited = described(&loaded).replace("SUMMARY:Standup\r\n", "SUMMARY:Standup local\r\n");
    let result = save(&fixture, &id, &edited, &loaded, OnConflict::Fail);

    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");
    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup (moved)"));
    assert_eq!(stored.description.as_deref().unwrap_or(""), "");
}

#[test]
fn fail_accepts_edits_of_different_properties() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"title": "Standup (moved)"}));

    save(
        &fixture,
        &id,
        &described(&loaded),
        &loaded,
        OnConflict::Fail,
    )
    .unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup (moved)"));
    assert_eq!(stored.description.as_deref(), Some("new"));
}

/// A1-1's shape (`jmap-ui/src/filters/io.rs`), narrowed to the window A2-2
/// of the race/TOCTOU audit names: `save_component_since` reads `current`
/// once and sends the update with no `ifInState`, so a true conflict that
/// lands in the round trip between the fetch and the write goes undetected
/// and the local edit silently overwrites it, even under `OnConflict::Fail`.
#[test]
fn a_concurrent_edit_landing_between_the_fetch_and_the_write_is_not_silently_overwritten() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);

    let gate = Arc::new(Gate::default());
    let transport = DelayedDeliveryTransport::new(Arc::clone(&gate), "CalendarEvent/get");
    let gated = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(gated);

    let edited = described(&loaded).replace("SUMMARY:Standup\r\n", "SUMMARY:Standup local\r\n");
    let loaded_for_save = loaded.clone();
    let id_for_save = id.clone();
    let save = thread::spawn(move || {
        sync.save_component_since(
            Some(Base {
                icalendar: &loaded_for_save,
                on_conflict: OnConflict::Fail,
            }),
            &edited,
            Some(id_for_save.as_str()),
            Itip::Send,
        )
    });

    // The save's own fetch has already left the server and is parked on its
    // way back. This edit is the server's honest, later answer: the race
    // this test reproduces is the fetch's stale answer landing regardless.
    gate.wait_for_start();
    fixture.patch(&id, json!({"title": "Standup (moved)"}));
    gate.release();

    let result = save.join().unwrap();

    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");
    assert_eq!(
        fixture.event(&id).title.as_deref(),
        Some("Standup (moved)"),
        "the concurrent edit must survive a save that started before it landed"
    );
}

/// The other edit lands between the read and the write of the save, so the save tries again.
#[test]
fn a_save_that_goes_again_decides_a_conflict_with_the_newer_server_copy() {
    for (on_conflict, title) in [
        (OnConflict::KeepLocal, "Standup local"),
        (OnConflict::KeepServer, "Standup (moved)"),
    ] {
        let fixture = Fixture::start();
        let (id, loaded) = loaded(&fixture);
        let gate = Arc::new(Gate::default());
        let transport = DelayedDeliveryTransport::new(Arc::clone(&gate), "CalendarEvent/get");
        let gated = Client::builder()
            .transport(transport)
            .connect(fixture.server.origin(), Credentials::none())
            .unwrap();
        let sync = fixture.sync_with(gated);
        let edited = described(&loaded).replace("SUMMARY:Standup\r\n", "SUMMARY:Standup local\r\n");

        thread::scope(|scope| {
            let save = scope.spawn(|| {
                let base = Base {
                    icalendar: &loaded,
                    on_conflict,
                };
                sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
            });
            gate.wait_for_start();
            fixture.patch(&id, json!({"title": "Standup (moved)", "priority": 3}));
            gate.release();
            save.join()
                .unwrap()
                .expect("the second try saves the event");
        });

        let stored = fixture.event(&id);
        assert_eq!(stored.title.as_deref(), Some(title));
        assert_eq!(stored.description.as_deref(), Some("new"));
        assert_eq!(stored.priority, Some(3));
    }
}

#[test]
fn a_base_that_does_not_parse_falls_back_to_the_server_copy() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);

    save(
        &fixture,
        &id,
        &described(&loaded),
        "not iCalendar",
        OnConflict::Fail,
    )
    .unwrap();

    assert_eq!(fixture.event(&id).description.as_deref(), Some("new"));
}

#[test]
fn a_title_that_libical_trimmed_does_not_replace_the_title_of_a_different_client() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup ", "2026-01-15T09:00:00");
    let loaded = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    fixture.patch(&id, json!({"title": "Standup (moved)"}));

    let edited = described(&loaded).replace("SUMMARY:Standup \r\n", "SUMMARY:Standup\r\n");
    assert!(edited.contains("SUMMARY:Standup\r\n"), "{edited}");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).expect("no conflict");

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup (moved)"));
    assert_eq!(stored.description.as_deref(), Some("new"));
}

/// The state covers all events of the account (RFC 8620 section 5.3). So each
/// event that another client changes, for example in an import, refuses a write once.
#[test]
fn a_save_and_a_removal_succeed_while_another_client_changes_a_different_event() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    let other = fixture.seed(&fixture.ours, "Review", "2026-01-16T10:00:00");
    let busy_sync = || {
        let client = fixture.client();
        let (account_id, other) = (fixture.account_id.clone(), other.clone());
        let reads = AtomicU32::new(0);
        let transport = AfterEachTransport::new("CalendarEvent/get", move || {
            let count = reads.fetch_add(1, Ordering::SeqCst);
            if count < 4 {
                let patch = json!({ "description": format!("change {count}") });
                client.event_update(&account_id, &other, patch).unwrap();
            }
        });
        let client = Client::builder()
            .transport(transport)
            .connect(fixture.server.origin(), Credentials::none())
            .unwrap();
        fixture.sync_with(client)
    };

    let saved = busy_sync().save_component_since(
        Some(Base {
            icalendar: &loaded,
            on_conflict: OnConflict::Fail,
        }),
        &described(&loaded),
        Some(id.as_str()),
        Itip::Send,
    );
    assert!(saved.is_ok(), "{saved:?}");
    assert_eq!(fixture.event(&id).description.as_deref(), Some("new"));

    let removed = busy_sync().remove_component(id.as_str());
    assert!(removed.is_ok(), "{removed:?}");
    let cancelled = fixture.seed(&fixture.ours, "Offsite", "2026-01-17T10:00:00");
    fixture.patch(
        &cancelled,
        json!({
            format!("calendarIds/{}", fixture.theirs): true,
            "organizerCalendarAddress": "mailto:vera@example.com",
        }),
    );
    let removed = busy_sync().remove_cancelled(cancelled.as_str());
    assert!(removed.is_ok(), "{removed:?}");
    let ids = [id, cancelled];
    let left = fixture.client().event_get(&fixture.account_id, &ids);
    assert!(
        left.unwrap().list.is_empty(),
        "the event is still on the server"
    );
}

/// A start is a time in its zone, so both come from the side that wins.
#[test]
fn the_start_and_its_zone_come_from_the_same_side() {
    let berlin = |time: &str| format!("DTSTART;TZID=Europe/Berlin:20260115T{time}");
    let new_york = "DTSTART;TZID=America/New_York:20260115T090000".to_owned();
    let nine = berlin("090000");
    let when = |start: &str, zone: &str| json!({"start": format!("2026-01-15T{start}:00"), "timeZone": zone});
    for (theirs, line, ours) in [
        (
            when("09:00", "America/New_York"),
            berlin("120000"),
            when("12:00", "Europe/Berlin"),
        ),
        (
            when("03:00", "America/New_York"),
            berlin("120000"),
            when("12:00", "Europe/Berlin"),
        ),
        (
            when("04:00", "Europe/Berlin"),
            new_york,
            when("09:00", "America/New_York"),
        ),
    ] {
        for policy in [
            OnConflict::KeepLocal,
            OnConflict::KeepServer,
            OnConflict::Fail,
        ] {
            let fixture = Fixture::start();
            let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
            fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
            let sync = fixture.sync();
            let loaded = sync.load_component(id.as_str()).unwrap().icalendar;
            assert!(loaded.contains(&nine), "{loaded}");
            fixture.patch(&id, theirs.clone());

            let result = save(
                &fixture,
                &id,
                &loaded.replace(&nine, &line),
                &loaded,
                policy,
            );

            assert_eq!(result.is_err(), policy == OnConflict::Fail, "{result:?}");
            let expected = match policy {
                OnConflict::KeepLocal => &ours,
                _ => &theirs,
            };
            let stored = fixture.event(&id);
            let stored = json!({"start": stored.start, "timeZone": stored.time_zone});
            assert_eq!(&stored, expected, "{line} {policy:?}");
        }
    }
}

#[test]
fn a_new_start_replaces_the_all_day_flag_of_another_client() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    let all_day = json!({
        "start": "2026-01-16T00:00:00",
        "timeZone": null,
        "duration": "P1D",
        "showWithoutTime": true,
    });
    fixture.patch(&id, all_day);
    let edited = loaded.replace("20260115T090000", "20260115T120000");
    assert_ne!(edited, loaded);

    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();

    let stored = fixture.event(&id);
    assert_eq!(stored.start.as_deref(), Some("2026-01-15T12:00:00"));
    assert_ne!(stored.show_without_time, Some(true));
}

/// A day is the length of an all-day event, and an hour is the length of one with a time.
#[test]
fn the_length_comes_from_the_side_that_gives_the_all_day_flag() {
    let all_day = json!({
        "start": "2026-01-16T00:00:00",
        "timeZone": null,
        "duration": "P1D",
        "showWithoutTime": true,
    });
    let just_all_day =
        json!({"showWithoutTime": true, "start": "2026-01-16T00:00:00", "timeZone": null});
    let later = json!({"start": "2026-01-15T14:00:00"});
    let new_start = |shown: &str| shown.replace("20260115T090000", "20260115T120000");
    let new_flag = |shown: &str| {
        shown
            .replace("DTSTART:20260115T090000Z", "DTSTART;VALUE=DATE:20260115")
            .replace("DURATION:PT1H", "DURATION:P1D")
    };
    let new_length = |shown: &str| shown.replace("DURATION:PT1H", "DURATION:PT2H");
    for (theirs, edit, policy, duration, flag) in [
        (
            &all_day,
            &new_start as &dyn Fn(&str) -> String,
            OnConflict::KeepLocal,
            "PT1H",
            false,
        ),
        (&all_day, &new_start, OnConflict::KeepServer, "P1D", true),
        (&later, &new_flag, OnConflict::KeepLocal, "P1D", true),
        (&later, &new_flag, OnConflict::KeepServer, "PT1H", false),
        // The user did not touch the flag, so the length that they gave is not lost.
        (
            &just_all_day,
            &new_length,
            OnConflict::KeepLocal,
            "PT2H",
            true,
        ),
    ] {
        let fixture = Fixture::start();
        let (id, loaded) = loaded(&fixture);
        fixture.patch(&id, theirs.clone());
        let edited = edit(&loaded);
        assert_ne!(edited, loaded);

        save(&fixture, &id, &edited, &loaded, policy).unwrap();

        let stored = fixture.event(&id);
        assert_eq!(
            stored.duration.as_deref(),
            Some(duration),
            "{theirs} {policy:?}"
        );
        assert_eq!(
            stored.show_without_time == Some(true),
            flag,
            "{theirs} {policy:?}"
        );
    }
}

/// A server can send the default of the flag, `false`.
#[test]
fn a_length_that_the_user_gives_stays_when_both_give_the_event_a_time() {
    for policy in [OnConflict::KeepLocal, OnConflict::KeepServer] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T00:00:00");
        let all_day = json!({"showWithoutTime": true, "duration": "P1D", "timeZone": null});
        fixture.patch(&id, all_day);
        let shown = fixture.sync().load_component(id.as_str()).unwrap();
        let shown = shown.icalendar;
        let theirs = json!({"showWithoutTime": false, "duration": "PT1H",
            "start": "2026-01-15T14:00:00", "timeZone": "Europe/Berlin"});
        fixture.patch(&id, theirs);
        let edited = shown
            .replace(
                "DTSTART;VALUE=DATE:20260115",
                "DTSTART;TZID=Europe/Berlin:20260115T120000",
            )
            .replace("DURATION:P1D", "DURATION:PT2H");
        assert!(
            edited.contains("T120000") && edited.contains("PT2H"),
            "{edited}"
        );

        save(&fixture, &id, &edited, &shown, policy).unwrap();

        let stored = fixture.event(&id);
        let time = (stored.start.as_deref(), stored.duration.as_deref());
        let expected = match policy {
            OnConflict::KeepLocal => (Some("2026-01-15T12:00:00"), Some("PT2H")),
            _ => (Some("2026-01-15T14:00:00"), Some("PT1H")),
        };
        assert_eq!(time, expected, "{policy:?}");
    }
}
