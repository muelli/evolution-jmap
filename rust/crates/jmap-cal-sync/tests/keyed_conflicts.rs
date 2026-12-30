// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save with a base copy compares the entries of a keyed map one at a time.
//!
//! A guest, a conference, a link or an occurrence that only a different client changed after
//! the base copy keeps the server's value. An edit of one entry does not
//! revert, delete or block the other entries.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict, SyncError};
use jmap_proto::Id;
use serde_json::{Value, json};

const ANN: &str = "mailto:ann@example.com";
const BOB: &str = "mailto:bob@example.com";
const CAROL: &str = "mailto:carol@example.com";
const DAVE: &str = "mailto:dave@example.com";

fn guest(address: &str) -> Value {
    json!({
        "@type": "Participant",
        "calendarAddress": address,
        "roles": {"attendee": true},
        "participationStatus": "needs-action",
    })
}

/// Seeds "Standup" with Ann and Bob as guests, and returns its id and the
/// iCalendar that a load gives.
fn meeting(fixture: &Fixture) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({"participants": {"g1": guest(ANN), "g2": guest(BOB)}}),
    );
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, icalendar)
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

/// Replaces the `PARTSTAT` of the guest line of `address` (unfolded).
fn with_status(icalendar: &str, address: &str, status: &str) -> String {
    let unfolded = icalendar.replace("\r\n ", "");
    unfolded
        .split("\r\n")
        .map(|line| {
            if line.starts_with("ATTENDEE") && line.ends_with(&format!(":{address}")) {
                line.replace("PARTSTAT=NEEDS-ACTION", &format!("PARTSTAT={status}"))
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn without_guest(icalendar: &str, address: &str) -> String {
    let unfolded = icalendar.replace("\r\n ", "");
    unfolded
        .split("\r\n")
        .filter(|line| !(line.starts_with("ATTENDEE") && line.ends_with(&format!(":{address}"))))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn with_guest(icalendar: &str, address: &str) -> String {
    icalendar.replacen(
        "END:VEVENT",
        &format!("ATTENDEE;PARTSTAT=NEEDS-ACTION:{address}\r\nEND:VEVENT"),
        1,
    )
}

/// The stored guests by address, each with its status.
fn statuses(fixture: &Fixture, id: &Id) -> Vec<(String, String)> {
    let mut guests: Vec<(String, String)> = fixture
        .event(id)
        .participants
        .unwrap_or_default()
        .values()
        .map(|participant| {
            (
                participant["calendarAddress"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                participant["participationStatus"]
                    .as_str()
                    .unwrap_or("needs-action")
                    .to_owned(),
            )
        })
        .collect();
    guests.sort();
    guests
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, s)| ((*a).to_owned(), (*s).to_owned()))
        .collect()
}

#[test]
fn an_answer_from_a_different_client_stays_when_the_user_changes_a_different_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(
        &id,
        json!({"participants/g2/participationStatus": "accepted"}),
    );

    let edited = with_status(&loaded, ANN, "TENTATIVE");
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();
        assert_eq!(
            statuses(&fixture, &id),
            pairs(&[(ANN, "tentative"), (BOB, "accepted")]),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn a_guest_that_a_different_client_added_stays_when_the_user_changes_a_different_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(&id, json!({"participants/g3": guest(CAROL)}));

    let edited = with_status(&loaded, ANN, "TENTATIVE");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    assert_eq!(
        statuses(&fixture, &id),
        pairs(&[
            (ANN, "tentative"),
            (BOB, "needs-action"),
            (CAROL, "needs-action")
        ])
    );
}

#[test]
fn a_guest_that_a_different_client_added_stays_when_the_user_adds_a_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(&id, json!({"participants/p1": guest(CAROL)}));

    let edited = with_guest(&loaded, DAVE);
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();

    assert_eq!(
        statuses(&fixture, &id),
        pairs(&[
            (ANN, "needs-action"),
            (BOB, "needs-action"),
            (CAROL, "needs-action"),
            (DAVE, "needs-action")
        ])
    );
}

#[test]
fn a_guest_that_a_different_client_removed_stays_removed_when_the_user_changes_a_different_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(&id, json!({"participants/g2": null}));

    let edited = with_status(&loaded, ANN, "TENTATIVE");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    assert_eq!(statuses(&fixture, &id), pairs(&[(ANN, "tentative")]));
}

#[test]
fn a_removal_by_the_user_still_goes_out_next_to_an_answer_from_a_different_client() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(
        &id,
        json!({"participants/g2/participationStatus": "accepted"}),
    );

    let edited = without_guest(&loaded, ANN);
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    assert_eq!(statuses(&fixture, &id), pairs(&[(BOB, "accepted")]));
}

#[test]
fn both_sides_changing_the_same_guest_is_still_a_conflict() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(
        &id,
        json!({"participants/g1/participationStatus": "accepted"}),
    );
    let edited = with_status(&loaded, ANN, "DECLINED");

    let result = save(&fixture, &id, &edited, &loaded, OnConflict::Fail);
    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");

    save(&fixture, &id, &edited, &loaded, OnConflict::KeepServer).unwrap();
    assert_eq!(
        statuses(&fixture, &id),
        pairs(&[(ANN, "accepted"), (BOB, "needs-action")])
    );

    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();
    assert_eq!(
        statuses(&fixture, &id),
        pairs(&[(ANN, "declined"), (BOB, "needs-action")])
    );
}

#[test]
fn keep_server_keeps_one_guest_and_still_sends_the_edit_of_a_different_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting(&fixture);
    fixture.patch(
        &id,
        json!({"participants/g1/participationStatus": "accepted"}),
    );

    let edited = with_status(&with_status(&loaded, ANN, "DECLINED"), BOB, "TENTATIVE");
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepServer).unwrap();

    assert_eq!(
        statuses(&fixture, &id),
        pairs(&[(ANN, "accepted"), (BOB, "tentative")])
    );
}

/// Seeds "Standup" with two conferences, and returns its id and the iCalendar
/// that a load gives.
fn conferences(fixture: &Fixture) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({"virtualLocations": {
            "v1": {"@type": "VirtualLocation", "uri": "https://meet.example.com/one", "name": "One"},
            "v2": {"@type": "VirtualLocation", "uri": "https://meet.example.com/two", "name": "Two"},
        }}),
    );
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    assert!(icalendar.contains("meet.example.com/two"), "{icalendar}");
    (id, icalendar)
}

#[test]
fn a_conference_that_a_different_client_moved_stays_when_the_user_moves_a_different_one() {
    let fixture = Fixture::start();
    let (id, loaded) = conferences(&fixture);
    fixture.patch(
        &id,
        json!({"virtualLocations/v2/uri": "https://meet.example.com/moved"}),
    );

    let edited = loaded
        .replace("\r\n ", "")
        .replace("meet.example.com/one", "meet.example.com/new");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    let stored = fixture.event(&id).virtual_locations.unwrap_or_default();
    assert_eq!(stored["v1"]["uri"], "https://meet.example.com/new");
    assert_eq!(stored["v2"]["uri"], "https://meet.example.com/moved");
}

/// Seeds a daily "Standup" whose occurrence on 2026-01-20 has its own title,
/// and returns its id and the iCalendar that a load gives.
fn series_with_one_override(fixture: &Fixture) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "recurrenceOverrides": {"2026-01-20T09:00:00": {"title": "Review"}},
        }),
    );
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    assert!(icalendar.contains("SUMMARY:Review"), "{icalendar}");
    (id, icalendar)
}

#[test]
fn an_occurrence_that_a_different_client_renamed_stays_when_the_user_deletes_a_different_one() {
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        let fixture = Fixture::start();
        let (id, loaded) = series_with_one_override(&fixture);
        fixture.patch(
            &id,
            json!({"recurrenceOverrides/2026-01-20T09:00:00/title": "Retro"}),
        );

        // The series comes first; the EXDATE goes on it alone.
        let edited = loaded.replacen(
            "END:VEVENT\r\n",
            "EXDATE:20260116T090000Z\r\nEND:VEVENT\r\n",
            1,
        );
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();

        let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        assert_eq!(
            overrides.get("2026-01-16T09:00:00"),
            Some(&json!({"excluded": true})),
            "{on_conflict:?}: {overrides:?}"
        );
        assert_eq!(
            overrides["2026-01-20T09:00:00"]["title"], "Retro",
            "{on_conflict:?}: the title of a different client is lost"
        );
    }
}

#[test]
fn an_occurrence_that_a_different_client_deleted_stays_deleted_when_the_user_deletes_a_different_one()
 {
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        fixture.patch(
            &id,
            json!({"recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"}}),
        );
        let loaded = fixture
            .sync()
            .load_component(id.as_str())
            .unwrap()
            .icalendar;
        fixture.patch(
            &id,
            json!({"recurrenceOverrides": {"2026-01-20T09:00:00": {"excluded": true}}}),
        );

        let edited = loaded.replacen(
            "END:VEVENT\r\n",
            "EXDATE:20260116T090000Z\r\nEND:VEVENT\r\n",
            1,
        );
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();

        let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        for date in ["2026-01-16T09:00:00", "2026-01-20T09:00:00"] {
            assert_eq!(
                overrides.get(date),
                Some(&json!({"excluded": true})),
                "{on_conflict:?} {date}: {overrides:?}"
            );
        }
    }
}

#[test]
fn keep_server_keeps_the_occurrence_of_a_different_client_and_still_deletes_the_users_one() {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    fixture.patch(
        &id,
        json!({"recurrenceOverrides/2026-01-20T09:00:00/title": "Retro"}),
    );

    let edited = loaded
        .replace("SUMMARY:Review", "SUMMARY:Planning")
        .replacen(
            "END:VEVENT\r\n",
            "EXDATE:20260116T090000Z\r\nEND:VEVENT\r\n",
            1,
        );
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepServer).unwrap();

    let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
    assert_eq!(overrides["2026-01-20T09:00:00"]["title"], "Retro");
    assert_eq!(
        overrides.get("2026-01-16T09:00:00"),
        Some(&json!({"excluded": true})),
        "{overrides:?}"
    );
}

fn reminder(offset: &str) -> Value {
    json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": offset},
        "action": "display",
    })
}

#[test]
fn a_reminder_that_a_different_client_added_stays_when_the_user_changes_a_different_one() {
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        fixture.patch(&id, json!({"alerts": {"k1": reminder("-PT15M")}}));
        let loaded = fixture
            .sync()
            .load_component(id.as_str())
            .unwrap()
            .icalendar;
        fixture.patch(&id, json!({"alerts/k2": reminder("-PT2H")}));

        let edited = loaded.replace("TRIGGER:-PT15M", "TRIGGER:-PT1H");
        assert_ne!(edited, loaded);
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();

        let alerts = fixture.event(&id).alerts.unwrap_or_default();
        assert_eq!(
            alerts["k1"]["trigger"]["offset"], "-PT1H",
            "{on_conflict:?}"
        );
        assert_eq!(
            alerts.get("k2"),
            Some(&reminder("-PT2H")),
            "{on_conflict:?}: the reminder of a different client is lost: {alerts:?}"
        );
    }
}

fn tagged(fixture: &Fixture, tags: Value) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(&id, json!({"keywords": tags}));
    let loaded = fixture.sync().load_component(id.as_str()).unwrap();
    (id, loaded.icalendar)
}

fn tags(fixture: &Fixture, id: &Id) -> Vec<String> {
    let tags = fixture.event(id).keywords.unwrap_or_default();
    tags.into_keys().collect()
}

#[test]
fn a_tag_that_a_different_client_added_stays_when_the_user_changes_the_tags() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        for (edited, expected) in [
            ("CATEGORIES:work,home", vec!["a/b", "home", "work"]),
            ("CATEGORIES:home", vec!["a/b", "home"]),
            ("X-NONE:", vec!["a/b"]),
        ] {
            let fixture = Fixture::start();
            let (id, loaded) = tagged(&fixture, json!({"work": true}));
            let edited = loaded.replace("CATEGORIES:work", edited);
            assert_ne!(edited, loaded);
            fixture.patch(&id, json!({"keywords/a~1b": true}));

            save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();
            assert_eq!(tags(&fixture, &id), expected, "{on_conflict:?}");
        }
    }
}

#[test]
fn a_tag_that_a_different_client_removed_stays_removed_when_the_user_adds_one() {
    let fixture = Fixture::start();
    let (id, loaded) = tagged(&fixture, json!({"old": true, "work": true}));
    fixture.patch(&id, json!({"keywords/old": null}));

    let edited = loaded.replace("CATEGORIES:old,work", "CATEGORIES:old,work,home");
    assert_ne!(edited, loaded);
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();
    assert_eq!(tags(&fixture, &id), ["home", "work"]);
}

#[test]
fn a_guest_that_a_different_client_added_stays_when_the_user_removes_each_guest() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let (id, loaded) = meeting(&fixture);
        fixture.patch(&id, json!({"participants/g3": guest(CAROL)}));

        let edited = without_guest(&without_guest(&loaded, ANN), BOB);
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();
        assert_eq!(
            statuses(&fixture, &id),
            pairs(&[(CAROL, "needs-action")]),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn the_first_guests_of_two_clients_both_stay() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        let loaded = fixture.sync().load_component(id.as_str()).unwrap();
        fixture.patch(&id, json!({"participants": {"g3": guest(CAROL)}}));

        let edited = with_guest(&loaded.icalendar, DAVE);
        save(&fixture, &id, &edited, &loaded.icalendar, on_conflict).unwrap();
        assert_eq!(
            statuses(&fixture, &id),
            pairs(&[(CAROL, "needs-action"), (DAVE, "needs-action")]),
            "{on_conflict:?}"
        );
    }
}

/// The removal of the last entries is one `null` for the map. It is no
/// conflict with an entry that a different client removed.
#[test]
fn both_sides_removing_different_entries_is_no_conflict() {
    for on_conflict in [OnConflict::KeepServer, OnConflict::Fail] {
        let fixture = Fixture::start();
        let (id, loaded) = meeting(&fixture);
        fixture.patch(&id, json!({"participants/g2": null}));

        let edited = without_guest(&without_guest(&loaded, ANN), BOB);
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();
        assert_eq!(statuses(&fixture, &id), [], "{on_conflict:?}");
    }
}

/// libical gives one tag with a comma back as two tags. The base copy is the
/// text that this crate made, so it has one.
#[test]
fn a_part_of_a_tag_with_a_comma_can_be_removed() {
    let fixture = Fixture::start();
    let (id, loaded) = tagged(&fixture, json!({"red,blue": true, "work": true}));
    let shown = loaded.replace("red\\,blue", "red,blue");
    assert_ne!(shown, loaded);

    let edited = shown.replace("red,blue", "red");
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();
    assert_eq!(tags(&fixture, &id), ["red", "work"]);
}

/// Seeds "Standup" of Dave with Ann and Bob. No participant has the `owner` role.
fn meeting_of_dave(fixture: &Fixture) -> (Id, String) {
    let (id, _) = meeting(fixture);
    fixture.patch(&id, json!({"organizerCalendarAddress": DAVE}));
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    assert!(icalendar.contains("ORGANIZER:mailto:dave@"), "{icalendar}");
    (id, icalendar)
}

#[test]
fn a_rename_since_a_base_keeps_an_organizer_that_is_no_participant() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting_of_dave(&fixture);
    let before = fixture.event(&id);
    let edited = loaded.replace("SUMMARY:Standup", "SUMMARY:Review");

    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    let after = fixture.event(&id);
    assert_eq!(after.title.as_deref(), Some("Review"));
    assert_eq!(after.organizer_calendar_address.as_deref(), Some(DAVE));
    assert_eq!(after.participants, before.participants);
}

#[test]
fn an_organizer_that_joins_since_a_base_replaces_no_guest() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting_of_dave(&fixture);
    // The base copy has the invented key `p1` for Dave, and the server has it for Carol.
    fixture.patch(&id, json!({"participants/p1": guest(CAROL)}));

    let edited = with_guest(&loaded, DAVE);
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    let guests: Vec<String> = statuses(&fixture, &id)
        .into_iter()
        .map(|(a, _)| a)
        .collect();
    assert_eq!(guests, [ANN, BOB, CAROL, DAVE]);
}

#[test]
fn a_guest_that_a_different_client_removed_does_not_come_back_with_a_rename() {
    let fixture = Fixture::start();
    let (id, loaded) = meeting_of_dave(&fixture);
    fixture.patch(&id, json!({"participants/g2": null}));

    let edited = loaded.replace("SUMMARY:Standup", "SUMMARY:Review");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    let guests: Vec<String> = statuses(&fixture, &id)
        .into_iter()
        .map(|(a, _)| a)
        .collect();
    assert_eq!(guests, [ANN]);
}

#[test]
fn a_name_that_a_different_client_gave_the_organizer_stays_when_evolution_adds_its_guest_line() {
    let fixture = Fixture::start();
    let (id, _) = meeting_of_dave(&fixture);
    let owner = json!({
        "@type": "Participant",
        "calendarAddress": DAVE,
        "name": "Dave",
        "roles": {"owner": true},
    });
    fixture.patch(&id, json!({"participants/o": owner}));
    let loaded = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    fixture.patch(&id, json!({"participants/o/name": "David"}));

    let edited = with_guest(&loaded, DAVE).replace("SUMMARY:Standup", "SUMMARY:Review");
    save(&fixture, &id, &edited, &loaded, OnConflict::Fail).unwrap();

    let after = fixture.event(&id);
    assert_eq!(after.title.as_deref(), Some("Review"));
    assert_eq!(after.participants.unwrap()["o"]["name"], json!("David"));
}

/// Saves an edit of the occurrence of [`series_with_one_override`] after another client gave
/// that occurrence `theirs`. Returns the stored override.
fn occurrence_changed_on_both_sides(
    edit: (&str, &str),
    theirs: Value,
    on_conflict: OnConflict,
) -> Result<Value, SyncError> {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    fixture.patch(
        &id,
        json!({"recurrenceOverrides/2026-01-20T09:00:00": theirs}),
    );
    let edited = loaded.replace(edit.0, edit.1);
    assert_ne!(edited, loaded);
    let stored = || {
        let mut overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        overrides
            .remove("2026-01-20T09:00:00")
            .unwrap_or(Value::Null)
    };
    let before = stored();
    let saved = save(&fixture, &id, &edited, &loaded, on_conflict);
    if saved.is_err() {
        assert_eq!(stored(), before, "a refused save writes nothing");
    }
    saved.map(|_| stored())
}

#[test]
fn two_clients_can_change_different_fields_of_one_occurrence() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let stored = occurrence_changed_on_both_sides(
            ("SUMMARY:Review", "SUMMARY:Planning"),
            json!({"title": "Review", "description": "Bring notes"}),
            on_conflict,
        );
        assert_eq!(
            stored.unwrap(),
            json!({"title": "Planning", "description": "Bring notes"}),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn both_sides_changing_one_field_of_an_occurrence_is_a_conflict_of_that_field_only() {
    let edit = (
        "SUMMARY:Review",
        "SUMMARY:Planning\r\nDESCRIPTION:Bring notes",
    );
    let theirs = json!({"title": "Retro", "priority": 1});
    let save = |on_conflict| occurrence_changed_on_both_sides(edit, theirs.clone(), on_conflict);

    let refused = save(OnConflict::Fail);
    assert!(
        matches!(refused, Err(SyncError::OutOfSync(_))),
        "{refused:?}"
    );
    for (on_conflict, title) in [
        (OnConflict::KeepLocal, "Planning"),
        (OnConflict::KeepServer, "Retro"),
    ] {
        assert_eq!(
            save(on_conflict).unwrap(),
            json!({"title": title, "description": "Bring notes", "priority": 1}),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn the_same_change_of_an_occurrence_on_both_sides_is_no_conflict() {
    let stored = occurrence_changed_on_both_sides(
        (
            "SUMMARY:Review",
            "SUMMARY:Planning\r\nDESCRIPTION:Bring notes",
        ),
        json!({"title": "Planning"}),
        OnConflict::Fail,
    );
    assert_eq!(
        stored.unwrap(),
        json!({"title": "Planning", "description": "Bring notes"})
    );
}

#[test]
fn the_start_of_an_occurrence_and_its_zone_come_from_the_same_side() {
    let edit = (
        "DTSTART:20260120T090000Z",
        "DTSTART;TZID=Europe/Berlin:20260120T110000",
    );
    let theirs =
        json!({"title": "Review", "start": "2026-01-20T07:00:00", "timeZone": "Asia/Tokyo"});
    let save = |on_conflict| occurrence_changed_on_both_sides(edit, theirs.clone(), on_conflict);
    assert!(matches!(
        save(OnConflict::Fail),
        Err(SyncError::OutOfSync(_))
    ));
    let kept = save(OnConflict::KeepServer).unwrap();
    assert_eq!(kept["start"], theirs["start"]);
    assert_eq!(kept["timeZone"], theirs["timeZone"]);
    let sent = save(OnConflict::KeepLocal).unwrap();
    assert_eq!(sent["start"], "2026-01-20T11:00:00");
    assert_eq!(sent["timeZone"], "Europe/Berlin");
}

#[test]
fn an_occurrence_that_a_different_client_deleted_or_reset_is_a_conflict_with_an_edit() {
    for theirs in [json!({"excluded": true}), Value::Null] {
        let edit = ("SUMMARY:Review", "SUMMARY:Planning");
        let save =
            |on_conflict| occurrence_changed_on_both_sides(edit, theirs.clone(), on_conflict);
        let refused = save(OnConflict::Fail);
        assert!(
            matches!(refused, Err(SyncError::OutOfSync(_))),
            "{refused:?}"
        );
        assert_eq!(save(OnConflict::KeepServer).unwrap(), theirs);
        assert_eq!(
            save(OnConflict::KeepLocal).unwrap()["title"],
            json!("Planning")
        );
    }
}

/// An update of the title landed, but its answer got lost. Then another client changed the
/// same occurrence, and the user changed the title again.
#[test]
fn a_second_edit_of_an_occurrence_after_a_lost_answer_is_no_conflict_with_the_first() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let (id, loaded) = series_with_one_override(&fixture);
        let first = loaded.replace("SUMMARY:Review", "SUMMARY:Planning");
        fixture.patch(
            &id,
            json!({"recurrenceOverrides/2026-01-20T09:00:00":
                {"title": "Planning", "description": "Bring notes"}}),
        );
        let base = fixture
            .sync()
            .version_after(id.as_str(), &loaded, std::slice::from_ref(&first))
            .unwrap_or(loaded);

        let edited = first.replace("SUMMARY:Planning", "SUMMARY:Retro");
        save(&fixture, &id, &edited, &base, on_conflict).unwrap();
        let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        assert_eq!(
            overrides["2026-01-20T09:00:00"],
            json!({"title": "Retro", "description": "Bring notes"}),
            "{on_conflict:?}"
        );
    }
}

/// The editor showed the series before another client changed it.
#[test]
fn an_edit_of_an_occurrence_that_shows_its_series_sends_only_the_edit() {
    let edit = json!({"title": "Retro"});
    let own = json!({"priority": 1});
    for (theirs, expected) in [
        (None, edit.clone()),
        (Some(&own), json!({"title": "Retro", "priority": 1})),
    ] {
        for on_conflict in [
            OnConflict::KeepServer,
            OnConflict::KeepLocal,
            OnConflict::Fail,
        ] {
            let fixture = Fixture::start();
            let (id, loaded) = series_with_one_override(&fixture);
            let base = loaded.replace(
                "SUMMARY:Review",
                "X-JMAP-SHOWN-OCCURRENCE:1\r\nDESCRIPTION:Old\r\nSUMMARY:Standup",
            );
            assert_ne!(base, loaded);
            let key = "2026-01-20T09:00:00";
            let overrides = theirs.map(|own| json!({key: own}));
            fixture.patch(
                &id,
                json!({"recurrenceOverrides": overrides, "title": "Daily", "description": "New"}),
            );
            let edited = base.replacen("SUMMARY:Standup", "SUMMARY:Daily\r\nDESCRIPTION:New", 1);
            let (series, occurrence) = edited.split_at(edited.rfind("BEGIN:VEVENT").unwrap());
            let edited = format!("{series}{}", occurrence.replace(":Standup", ":Retro"));
            let base = Base {
                icalendar: &base,
                on_conflict,
            };
            let sync = fixture.sync();
            sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
                .unwrap();
            let event = fixture.event(&id);
            let result = json!(event.recurrence_overrides.unwrap_or_default());
            assert_eq!(result, json!({key: expected}), "{on_conflict:?}");
            assert_eq!(event.title.as_deref(), Some("Daily"));
        }
    }
}

/// The first update of an occurrence with no override yet, or with one that the user removed.
#[test]
fn a_lost_answer_shows_the_first_edit_of_an_occurrence() {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    let occurrence = &loaded[loaded.rfind("BEGIN:VEVENT").unwrap()..];
    let after = |base: &str, sent: &str, now: Value| {
        fixture.patch(&id, json!({"recurrenceOverrides": now}));
        fixture
            .sync()
            .version_after(id.as_str(), base, &[sent.to_owned()])
    };
    let new = occurrence.replace("20260120", "20260122");
    let sent = loaded.replace(
        occurrence,
        &format!("{}{new}", occurrence.replace("END:VCALENDAR\r\n", "")),
    );
    let both = json!({
        "2026-01-20T09:00:00": {"title": "Review"},
        "2026-01-22T09:00:00": {"title": "Review", "description": "Bring notes"},
    });
    let shown = after(&loaded, &sent, both).expect("the update landed");
    assert_eq!(shown.matches("SUMMARY:Review").count(), 2, "{shown}");
    assert!(!shown.contains("Bring notes"), "{shown}");

    // The user made a deleted occurrence again. Its old state has no fields to compare.
    let deleted = loaded.replace(occurrence, "END:VCALENDAR\r\n").replacen(
        "END:VEVENT",
        "EXDATE:20260120T090000Z\r\nEND:VEVENT",
        1,
    );
    let theirs = json!({"2026-01-20T09:00:00": {"title": "Review", "description": "Notes"}});
    assert_eq!(after(&deleted, &loaded, theirs), None);
}

/// An update that moved an occurrence did not land if the server has a different zone.
#[test]
fn a_start_in_a_different_zone_is_not_the_start_of_the_lost_update() {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    let sent = loaded.replace(
        "DTSTART:20260120T090000Z",
        "DTSTART;TZID=Europe/Berlin:20260120T110000",
    );
    assert_ne!(sent, loaded);
    let theirs =
        json!({"title": "Review", "start": "2026-01-20T11:00:00", "timeZone": "Asia/Tokyo"});
    fixture.patch(
        &id,
        json!({"recurrenceOverrides/2026-01-20T09:00:00": theirs}),
    );
    let shown = fixture.sync().version_after(id.as_str(), &loaded, &[sent]);
    assert_eq!(shown, None);
}

/// Evolution writes the length of each occurrence as an end. That is no edit of the length.
#[test]
fn a_length_that_an_end_restates_is_no_conflict_with_a_new_length() {
    for on_conflict in [OnConflict::KeepServer, OnConflict::Fail] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-03-28T12:00:00");
        fixture.patch(
            &id,
            json!({
                "timeZone": "Europe/Berlin",
                "duration": "PT24H",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
                "recurrenceOverrides": {"2026-03-28T12:00:00": {"title": "Review"}},
            }),
        );
        let loaded = fixture
            .sync()
            .load_component(id.as_str())
            .unwrap()
            .icalendar;
        let change = json!({"title": "Review", "duration": "PT2H"});
        fixture.patch(
            &id,
            json!({"recurrenceOverrides/2026-03-28T12:00:00": change}),
        );
        let at = loaded.rfind("DURATION:PT24H").expect("a length");
        let edited = format!(
            "{}DTEND;TZID=Europe/Berlin:20260329T120000{}",
            &loaded[..at],
            &loaded[at + "DURATION:PT24H".len()..]
        )
        .replace("SUMMARY:Review", "SUMMARY:Planning");
        save(&fixture, &id, &edited, &loaded, on_conflict).unwrap();
        let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        assert_eq!(
            overrides["2026-03-28T12:00:00"],
            json!({"title": "Planning", "duration": "PT2H"}),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn a_lost_update_of_the_series_and_of_an_occurrence_shows_both() {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    let sent = loaded
        .replace("SUMMARY:Standup", "SUMMARY:Daily")
        .replace("SUMMARY:Review", "SUMMARY:Planning");
    fixture.patch(
        &id,
        json!({
            "title": "Daily",
            "recurrenceOverrides/2026-01-20T09:00:00":
                {"title": "Planning", "description": "Bring notes"},
        }),
    );
    let shown = fixture.sync().version_after(id.as_str(), &loaded, &[sent]);
    let shown = shown.expect("the update landed");
    assert!(shown.contains("SUMMARY:Daily"), "{shown}");
    assert!(shown.contains("SUMMARY:Planning"), "{shown}");
    assert!(!shown.contains("Bring notes"), "{shown}");
}

/// The first update of an occurrence got no answer. Then another client gave the occurrence a
/// file, which has no line in the base, and the user changed the same field again.
#[test]
fn a_second_edit_after_a_lost_answer_stays_beside_a_file_of_another_client() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let (id, first) = series_with_one_override(&fixture);
        let at = first.rfind("BEGIN:VEVENT").unwrap();
        let loaded = format!("{}END:VCALENDAR\r\n", &first[..at]);
        let link = |name: &str| {
            let href = format!("https://example.com/{name}");
            json!({"@type": "Link", "href": href, "rel": "enclosure"})
        };
        fixture.patch(
            &id,
            json!({
                "links": {"series": link("series")},
                "recurrenceOverrides/2026-01-20T09:00:00":
                    {"title": "Review", "links/own": link("own")},
            }),
        );
        let base = fixture
            .sync()
            .version_after(id.as_str(), &loaded, std::slice::from_ref(&first))
            .unwrap_or(loaded);

        let edited = first.replace("SUMMARY:Review", "SUMMARY:Retro");
        save(&fixture, &id, &edited, &base, on_conflict).unwrap();
        let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
        assert_eq!(
            overrides["2026-01-20T09:00:00"],
            json!({"title": "Retro", "links/own": link("own")}),
            "{on_conflict:?}"
        );
    }
}

/// The occurrences on the server after the user ends the series early. `rules` has the rule before
/// and after the save. `unseen` is what a different client changes before it.
fn after_an_earlier_end(
    rules: [&str; 2],
    unseen: Value,
    on_conflict: OnConflict,
) -> Option<Vec<String>> {
    let fixture = Fixture::start();
    let (id, loaded) = series_with_one_override(&fixture);
    let loaded = loaded.replace("RRULE:FREQ=DAILY", rules[0]);
    let mut rule = json!({"@type": "RecurrenceRule", "frequency": "daily"});
    if rules[0].contains("COUNT=20") {
        rule["count"] = json!(20);
    }
    if rules[0].contains("UNTIL") {
        rule["until"] = json!("2026-01-22T09:00:00");
    }
    fixture.patch(&id, json!({ "recurrenceRule": rule }));
    fixture.patch(&id, unseen);

    let edited = loaded.replace(rules[0], rules[1]);
    assert_ne!(edited, loaded);
    save(&fixture, &id, &edited, &loaded, on_conflict).ok()?;
    let overrides = fixture.event(&id).recurrence_overrides.unwrap_or_default();
    Some(overrides.into_keys().map(|id| id[8..10].into()).collect())
}

const DAILY: &str = "RRULE:FREQ=DAILY";
const COUNT_20: &str = "RRULE:FREQ=DAILY;COUNT=20";
const UNTIL_22: &str = "RRULE:FREQ=DAILY;UNTIL=20260122T090000Z";
const UNTIL_20: &str = "RRULE:FREQ=DAILY;UNTIL=20260120T090000Z";
const COUNT_6: &str = "RRULE;X-EVOLUTION-ENDDATE=20260120T090000Z:FREQ=DAILY;COUNT=6";

/// An override after the end is an additional occurrence (RFC 8984 section 4.3.5).
#[test]
fn an_unseen_change_of_an_occurrence_goes_with_an_earlier_end() {
    let unseen = |id: &str, value: Value| json!({format!("recurrenceOverrides/2026-01-{id}T09:00:00"): value});
    let retro = json!({"title": "Retro"});
    let (local, server) = (OnConflict::KeepLocal, OnConflict::KeepServer);
    for rules in [
        [DAILY, UNTIL_20],
        [UNTIL_22, UNTIL_20],
        [COUNT_20, UNTIL_20],
        [COUNT_20, COUNT_6],
    ] {
        let after =
            |id, value: &Value, how| after_an_earlier_end(rules, unseen(id, value.clone()), how);
        assert_eq!(after("21", &retro, local).unwrap(), ["20"], "{rules:?}");
        // This one is still in the series.
        assert_eq!(
            after("19", &retro, local).unwrap(),
            ["19", "20"],
            "{rules:?}"
        );
        // The user must see the change of the different client.
        assert_eq!(
            after("21", &retro, server).unwrap(),
            ["20", "21"],
            "{rules:?}"
        );
        assert_eq!(after("21", &retro, OnConflict::Fail), None, "{rules:?}");
        // An exclusion after the end changes nothing.
        let gone = json!({"excluded": true});
        let kept = after("21", &gone, OnConflict::Fail);
        assert_eq!(kept.unwrap(), ["20", "21"], "{rules:?}");
        // No line shows this value.
        let hidden = json!({"example.com:room": "7"});
        assert_eq!(after("21", &hidden, server).unwrap(), ["20"], "{rules:?}");
        assert_eq!(
            after("21", &hidden, OnConflict::Fail).unwrap(),
            ["20"],
            "{rules:?}"
        );
    }
}

#[test]
fn an_unseen_change_of_an_occurrence_stays_beside_a_different_edit() {
    let unseen = |day: &str| {
        let id = format!("recurrenceOverrides/2026-01-{day}T09:00:00");
        json!({ id: {"title": "Retro"} })
    };
    let count_21 = "RRULE;X-EVOLUTION-ENDDATE=20260123T090000Z:FREQ=DAILY;COUNT=21";
    let no_date = "RRULE:FREQ=DAILY;COUNT=6";
    for (rules, day) in [
        // An additional occurrence after the old end is no part of the rule.
        ([UNTIL_22, UNTIL_20], "25"),
        // The series gets longer.
        ([UNTIL_20, UNTIL_22], "25"),
        ([COUNT_20, count_21], "25"),
        // The end is unknown.
        ([COUNT_20, no_date], "21"),
    ] {
        let after = after_an_earlier_end(rules, unseen(day), OnConflict::KeepLocal);
        assert_eq!(after.unwrap(), ["20", day], "{rules:?}");
    }
}

/// The rule does not give it, so no other series has its day.
#[test]
fn an_unseen_additional_occurrence_stays_after_an_earlier_end() {
    for rules in [
        [DAILY, UNTIL_20],
        [UNTIL_22, UNTIL_20],
        [COUNT_20, UNTIL_20],
        [COUNT_20, COUNT_6],
    ] {
        let after = |id: &str| {
            let added = json!({format!("recurrenceOverrides/{id}"): {"title": "Retro"}});
            after_an_earlier_end(rules, added, OnConflict::KeepLocal).unwrap()
        };
        assert_eq!(after("2026-01-21T15:00:00"), ["20", "21"], "{rules:?}");
        if rules[0] != DAILY {
            assert_eq!(after("2026-02-25T09:00:00"), ["20", "25"], "{rules:?}");
        }
    }
}

/// The user sees these additional days, so an edit of later occurrences moves them to the new series.
#[test]
fn an_unseen_change_of_a_shown_additional_occurrence_goes_with_an_earlier_end() {
    let fixture = Fixture::start();
    let (id, _) = series_with_one_override(&fixture);
    let added = "recurrenceOverrides/2026-01-21T15:00:00";
    let restored = "recurrenceOverrides/2026-01-22T09:00:00";
    fixture.patch(&id, json!({added: {}, restored: {"excluded": true}}));
    let loaded = fixture.sync().load_component(id.as_str()).unwrap();
    let loaded = loaded.icalendar.replace("\r\n ", "");
    let title = json!({"title": "Retro"});
    fixture.patch(&id, json!({added: title, restored: title}));

    let lines = loaded.split_inclusive("\r\n");
    let edited: String = lines.filter(|line| !line.starts_with("RDATE")).collect();
    assert_ne!(edited, loaded);
    let edited = edited.replace(DAILY, UNTIL_20);
    save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();

    let left = fixture.event(&id).recurrence_overrides.unwrap();
    let days: Vec<_> = left.keys().map(|id| &id[8..10]).collect();
    // The new series does not have the day that was deleted here.
    assert_eq!(days, ["20", "22"]);
}

/// The user sees the occurrence after the new end, and it stays in the text.
#[test]
fn an_occurrence_that_the_text_still_has_stays_after_an_earlier_end() {
    let until_18 = "RRULE:FREQ=DAILY;UNTIL=20260118T090000Z";
    let unseen = json!({"title": "Team"});
    let after = after_an_earlier_end([DAILY, until_18], unseen, OnConflict::KeepLocal);
    assert_eq!(after.unwrap(), ["20"]);
}

#[test]
fn the_only_occurrence_with_an_unseen_change_goes_only_after_the_end() {
    for (day, stays) in [("20", true), ("21", false)] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        let rule = json!({"@type": "RecurrenceRule", "frequency": "daily"});
        fixture.patch(&id, json!({ "recurrenceRule": rule }));
        let sync = fixture.sync();
        let loaded = sync.load_component(id.as_str()).unwrap().icalendar;
        let changed = format!("2026-01-{day}T09:00:00");
        let overrides = json!({ changed: {"title": "Retro"} });
        fixture.patch(&id, json!({ "recurrenceOverrides": overrides }));

        let edited = loaded.replace(DAILY, UNTIL_20);
        save(&fixture, &id, &edited, &loaded, OnConflict::KeepLocal).unwrap();

        let left = fixture.event(&id).recurrence_overrides;
        assert_eq!(left.is_some(), stays, "{day}: {left:?}");
    }
}

/// Both sides change the end, and the one of the server stays.
#[test]
fn an_occurrence_stays_if_the_server_keeps_its_own_end() {
    let unseen = json!({
        "recurrenceRule/until": "2026-01-24T09:00:00",
        "recurrenceOverrides/2026-01-21T09:00:00": {"example.com:room": "7"},
    });
    let after = after_an_earlier_end([UNTIL_22, UNTIL_20], unseen, OnConflict::KeepServer);
    assert_eq!(after.unwrap(), ["20", "21"]);
}
