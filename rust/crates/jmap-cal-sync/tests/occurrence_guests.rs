// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user and another client change the guests of one occurrence of a series.
//!
//! Each guest is an entry of its own, as in an event with no series.

mod common;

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

fn guest(name: &str) -> Value {
    json!({
        "@type": "Participant",
        "calendarAddress": format!("mailto:{name}@example.com"),
        "roles": {"attendee": true},
        "participationStatus": "needs-action",
    })
}

/// A daily meeting with Ann and Bob, as Evolution shows it.
struct Meeting {
    fixture: Fixture,
    id: Id,
    shown: String,
}

impl Meeting {
    /// The occurrence has the fields `own`. With `None`, it has no override.
    fn start(own: Option<Value>) -> Self {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
        let mut event = json!({
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
            "participants": {"ann": guest("ann"), "bob": guest("bob")},
        });
        if let Some(own) = own {
            event["recurrenceOverrides"] = json!({OCCURRENCE: own});
        }
        fixture.patch(&id, event);
        let loaded = fixture.sync().load_component(id.as_str()).unwrap();
        let shown = loaded.icalendar.replace("\r\n ", "");
        Self { fixture, id, shown }
    }

    /// The shown event with an occurrence that has the lines `guests`.
    fn with_guests(&self, guests: &[(&str, &str)]) -> String {
        let (start, end) = ("BEGIN:VEVENT\r\n", "END:VEVENT\r\n");
        let series_end = self.shown.find(end).unwrap() + end.len();
        let series = &self.shown[self.shown.find(start).unwrap()..series_end];
        let mut occurrence: String = series
            .split_inclusive("\r\n")
            .filter(|line| !line.starts_with("RRULE") && !line.starts_with("ATTENDEE"))
            .map(|line| line.replace("20260115", "20260120"))
            .collect();
        let mut lines = "RECURRENCE-ID:20260120T090000Z\r\n".to_owned();
        for (name, status) in guests {
            lines += &format!("ATTENDEE;PARTSTAT={status}:mailto:{name}@example.com\r\n");
        }
        occurrence = occurrence.replace(end, &format!("{lines}{end}"));
        format!("{}{occurrence}END:VCALENDAR\r\n", &self.shown[..series_end])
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
        self.fixture
            .event(&self.id)
            .recurrence_overrides
            .expect("overrides")[OCCURRENCE]
            .clone()
    }
}

#[test]
fn answers_of_two_guests_from_two_clients_both_stay() {
    for on_conflict in ALL_MODES {
        let meeting = Meeting::start(Some(
            json!({"participants/bob/participationStatus": "tentative"}),
        ));
        meeting.change_occurrence(json!({"participants/bob/participationStatus": "declined"}));
        let edited = meeting.with_guests(&[("ann", "ACCEPTED"), ("bob", "TENTATIVE")]);
        meeting.save(&meeting.shown, &edited, on_conflict).unwrap();
        assert_eq!(
            meeting.occurrence(),
            json!({
                "participants/ann/participationStatus": "accepted",
                "participants/bob/participationStatus": "declined",
            }),
            "{on_conflict:?}"
        );
    }
}

#[test]
fn a_guest_that_another_client_adds_stays_when_the_user_removes_a_different_one() {
    for on_conflict in ALL_MODES {
        let meeting = Meeting::start(Some(json!({"title": "Review"})));
        meeting.change_occurrence(json!({"title": "Review", "participants/carol": guest("carol")}));
        let edited = meeting.with_guests(&[("bob", "NEEDS-ACTION")]).replace(
            "SUMMARY:Standup\r\nDTSTART:20260120",
            "SUMMARY:Review\r\nDTSTART:20260120",
        );
        meeting.save(&meeting.shown, &edited, on_conflict).unwrap();
        let own = meeting.occurrence();
        assert_eq!(own["participants/ann"], Value::Null, "{own}");
        assert_eq!(own["participants/carol"], guest("carol"), "{on_conflict:?}");
        assert_eq!(own["title"], "Review");
        assert_eq!(own.as_object().unwrap().len(), 3, "{own}");
    }
}

#[test]
fn only_the_guest_that_both_sides_changed_is_a_conflict() {
    let save = |on_conflict| {
        let meeting = Meeting::start(None);
        meeting.change_occurrence(json!({"participants/ann/participationStatus": "declined"}));
        let edited = meeting.with_guests(&[("ann", "ACCEPTED"), ("bob", "TENTATIVE")]);
        let saved = meeting.save(&meeting.shown, &edited, on_conflict);
        (saved, meeting.occurrence())
    };
    let answers = |ann, bob| {
        json!({
            "participants/ann/participationStatus": ann,
            "participants/bob/participationStatus": bob,
        })
    };
    assert_eq!(
        save(OnConflict::KeepLocal).1,
        answers("accepted", "tentative")
    );
    assert_eq!(
        save(OnConflict::KeepServer).1,
        answers("declined", "tentative")
    );
    let (refused, own) = save(OnConflict::Fail);
    assert!(
        matches!(refused, Err(SyncError::OutOfSync(_))),
        "{refused:?}"
    );
    assert_eq!(
        own,
        json!({"participants/ann/participationStatus": "declined"})
    );
}

#[test]
fn a_guest_that_another_client_adds_to_the_series_comes_to_the_occurrence_of_the_user() {
    let meeting = Meeting::start(None);
    meeting.change("participants/carol", guest("carol"));
    let edited = meeting.with_guests(&[("ann", "ACCEPTED"), ("bob", "NEEDS-ACTION")]);
    meeting
        .save(&meeting.shown, &edited, OnConflict::Fail)
        .unwrap();
    assert_eq!(
        meeting.occurrence(),
        json!({"participants/ann/participationStatus": "accepted"})
    );
}

#[test]
fn an_answer_of_a_guest_that_left_the_series() {
    let save = |on_conflict| {
        let meeting = Meeting::start(None);
        meeting.change("participants/bob", Value::Null);
        let edited = meeting.with_guests(&[("ann", "NEEDS-ACTION"), ("bob", "ACCEPTED")]);
        let saved = meeting.save(&meeting.shown, &edited, on_conflict);
        (
            saved,
            meeting.fixture.event(&meeting.id).recurrence_overrides,
        )
    };
    let (saved, overrides) = save(OnConflict::KeepLocal);
    saved.unwrap();
    // The series has no Bob, so a path below him is not valid: the occurrence states him whole.
    let own = overrides.expect("overrides")[OCCURRENCE].clone();
    let own = own.as_object().unwrap();
    let (path, bob) = own.iter().next().unwrap();
    assert_eq!(own.len(), 1, "{own:?}");
    assert_eq!(path.split('/').count(), 2, "{own:?}");
    assert_eq!(bob["calendarAddress"], "mailto:bob@example.com");
    assert_eq!(bob["participationStatus"], "accepted");

    let (saved, overrides) = save(OnConflict::KeepServer);
    saved.unwrap();
    assert_eq!(overrides.expect("overrides")[OCCURRENCE], json!({}));
    let (refused, overrides) = save(OnConflict::Fail);
    assert!(
        matches!(refused, Err(SyncError::OutOfSync(_))),
        "{refused:?}"
    );
    assert_eq!(overrides, None);
}

/// Saves the guests `first` with no answer, lets another client change the occurrence, and
/// returns the occurrence after the next save with the guests `second`.
fn after_a_lost_answer(
    first: &[(&str, &str)],
    theirs: impl Fn(&mut Value),
    second: &[(&str, &str)],
) -> Value {
    let meeting = Meeting::start(None);
    let sent = meeting.with_guests(first);
    meeting
        .save(&meeting.shown, &sent, OnConflict::KeepServer)
        .unwrap();
    let mut own = meeting.occurrence();
    theirs(&mut own);
    meeting.change_occurrence(own);
    let sync = meeting.fixture.sync();
    let base = sync.version_after(meeting.id.as_str(), &meeting.shown, &[sent]);
    let edited = meeting.with_guests(second);
    let base = base.expect("the server shows the first save");
    meeting
        .save(&base, &edited, OnConflict::KeepServer)
        .unwrap();
    meeting.occurrence()
}

#[test]
fn a_second_answer_after_a_lost_one_is_sent_beside_the_answer_of_another_guest() {
    let own = after_a_lost_answer(
        &[("ann", "TENTATIVE"), ("bob", "NEEDS-ACTION")],
        |own| own["participants/bob/participationStatus"] = json!("declined"),
        &[("ann", "ACCEPTED"), ("bob", "NEEDS-ACTION")],
    );
    assert_eq!(
        own,
        json!({
            "participants/ann/participationStatus": "accepted",
            "participants/bob/participationStatus": "declined",
        })
    );
}

#[test]
fn a_new_guest_whose_save_got_no_answer_keeps_the_name_from_another_client() {
    let two = [("ann", "NEEDS-ACTION"), ("bob", "NEEDS-ACTION")];
    let named = |own: &mut Value| {
        let guests = own.as_object_mut().unwrap();
        assert_eq!(guests.len(), 1, "{guests:?}");
        for carol in guests.values_mut() {
            carol["name"] = json!("Carol");
        }
    };
    let first = [two[0], two[1], ("carol", "NEEDS-ACTION")];
    let same = [two[0], two[1], ("carol", "ACCEPTED")];
    let own = after_a_lost_answer(&first, named, &same);
    let carol = own.as_object().unwrap().values().next().unwrap();
    assert_eq!(carol["participationStatus"], "accepted", "{own}");
    assert_eq!(carol["name"], "Carol", "{own}");
}

#[test]
fn a_new_role_in_one_occurrence_replaces_the_old_role_member() {
    // A server with `role` has the role of the last save in the occurrence.
    let roles = |role: &str| json!({"attendee": true, role: true});
    let meeting = Meeting::start(Some(json!({
        "participants/bob/roles": roles("chair"),
        "participants/bob/role": "chair",
    })));
    let save = |from: &str, to: &str| {
        let shown = meeting
            .fixture
            .sync()
            .load_component(meeting.id.as_str())
            .unwrap()
            .icalendar
            .replace("\r\n ", "");
        assert!(shown.contains(from), "{shown}");
        let edited = shown.replace(from, to);
        meeting.save(&shown, &edited, OnConflict::Fail).unwrap();
        meeting.occurrence()
    };

    let optional = save("ROLE=CHAIR", "ROLE=OPT-PARTICIPANT");
    assert_eq!(optional["participants/bob/role"], "optional");
    assert_eq!(optional["participants/bob/roles"], roles("optional"));

    let required = save("ROLE=OPT-PARTICIPANT", "ROLE=REQ-PARTICIPANT");
    assert!(required["participants/bob/role"].is_null(), "{required}");
}
