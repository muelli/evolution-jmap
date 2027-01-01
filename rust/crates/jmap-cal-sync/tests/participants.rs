// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests the guest list on save. A meeting that the user edits in Evolution must
//! show the same guests on all other clients of the account, so the save patches
//! `participants`. The address identifies a guest, but the server uses its own
//! keys. Thus each change goes *into* the server's entry, and the data that the
//! `ATTENDEE` line has no space for (`sendTo`, `invitedBy`, a scheduling
//! sequence) stays.

mod common;

use common::Fixture;
use jmap_cal_sync::patch::diff;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value, json};

/// Returns a meeting as the server holds it, with the given guest list.
fn meeting(participants: Value) -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event",
        "uid": "meeting-1",
        "title": "Planning",
        "start": "2026-01-15T13:00:00",
        "timeZone": "Europe/Berlin",
        "duration": "PT1H",
        "organizerCalendarAddress": "mailto:olga@example.com",
        "participants": participants,
    }))
    .expect("a CalendarEvent")
}

/// Returns the component that Evolution shows, unfolded so that a test can edit one line.
fn drawn(event: &CalendarEvent) -> String {
    event_to_ical(event).replace("\r\n ", "")
}

/// Returns the event that EDS gives back after the user edits the component.
fn saved(icalendar: &str) -> CalendarEvent {
    ical_to_event(icalendar).expect("an edited component parses")
}

fn patch_of(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(path, value)| ((*path).to_owned(), value.clone()))
        .collect()
}

/// Returns a meeting in the form that Stalwart and Fastmail store after they
/// normalise it: the organizer's `{owner, attendee}` becomes `{owner}`, and a
/// plain guest's `{attendee}` becomes no `roles`.
fn normalised_meeting() -> CalendarEvent {
    meeting(json!({
        "o": {
            "@type": "Participant",
            "name": "Olga",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true},
            "participationStatus": "accepted",
        },
        "v": {
            "@type": "Participant",
            "name": "Vera",
            "calendarAddress": "mailto:vera@example.com",
            "participationStatus": "needs-action",
            "sendTo": {"imip": "mailto:vera@example.com"},
            "invitedBy": "o",
        },
    }))
}

#[test]
fn an_edit_that_leaves_the_guests_alone_sends_none_against_normalised_roles() {
    let current = normalised_meeting();
    // Evolution's editor writes back the same meeting with the organizer also on
    // the guest list, and with all roles stated.
    let icalendar = drawn(&current)
        .replace("SUMMARY:Planning", "SUMMARY:Planning (moved)")
        .replace(
            "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
            "ATTENDEE;CN=Olga;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\n\
             ATTENDEE;CN=Vera;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION:",
        );
    assert!(icalendar.contains("ROLE=REQ-PARTICIPANT"), "{icalendar}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[("title", json!("Planning (moved)"))]),
        "an unchanged guest list must not be patched back on every save"
    );
}

#[test]
fn a_guests_reply_is_patched_into_the_servers_own_entry() {
    let current = normalised_meeting();
    let icalendar = drawn(&current).replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
        "ATTENDEE;CN=Vera;PARTSTAT=ACCEPTED:",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[("participants/v/participationStatus", json!("accepted"))])
    );
}

#[test]
fn a_delegates_reply_patches_who_sent_it() {
    // RFC 5546 3.2.3: a delegate answers for a guest with SENT-BY.
    let current = normalised_meeting();
    let icalendar = drawn(&current).replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
        "ATTENDEE;CN=Vera;PARTSTAT=ACCEPTED;SENT-BY=\"mailto:bob@example.com\":",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[
            ("participants/v/participationStatus", json!("accepted")),
            ("participants/v/sentBy", json!("bob@example.com")),
        ])
    );
}

#[test]
fn a_sent_by_shown_to_evolution_is_not_patched_back() {
    let mut current = normalised_meeting();
    current
        .participants
        .as_mut()
        .expect("guests")
        .get_mut("v")
        .expect("vera")["sentBy"] = json!("bob@example.com");
    let icalendar = drawn(&current).replace("SUMMARY:Planning", "SUMMARY:Planning (moved)");
    assert!(
        icalendar.contains("SENT-BY=\"mailto:bob@example.com\""),
        "{icalendar}"
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, patch_of(&[("title", json!("Planning (moved)"))]));
}

#[test]
fn a_guest_made_optional_keeps_the_roles_the_line_cannot_show() {
    let current = meeting(json!({
        "o": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true},
        },
        "v": {
            "@type": "Participant",
            "calendarAddress": "mailto:vera@example.com",
            "roles": {"attendee": true, "contact": true},
        },
    }));
    let icalendar = drawn(&current).replace(
        "ATTENDEE;ROLE=REQ-PARTICIPANT:mailto:vera",
        "ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:vera",
    );
    assert!(icalendar.contains("OPT-PARTICIPANT"), "{icalendar}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/v/roles",
            json!({"attendee": true, "optional": true, "contact": true})
        )])
    );
}

/// A role that the `ROLE` parameter can state goes when the line no longer states it.
/// A role that the line cannot state stays.
#[test]
fn a_chair_made_a_plain_guest_loses_the_chair_role_and_keeps_the_rest() {
    let current = meeting(json!({
        "o": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true},
        },
        "v": {
            "@type": "Participant",
            "calendarAddress": "mailto:vera@example.com",
            "roles": {"attendee": true, "chair": true, "contact": true},
        },
    }));
    let icalendar = drawn(&current).replace(
        "ATTENDEE;ROLE=CHAIR:mailto:vera",
        "ATTENDEE;ROLE=REQ-PARTICIPANT:mailto:vera",
    );
    assert!(icalendar.contains("REQ-PARTICIPANT"), "{icalendar}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/v/roles",
            json!({"attendee": true, "contact": true})
        )])
    );
}

/// RFC 8984 §4.4.6 allows more than one owner. The component shows only the
/// first owner as the organizer, so a second owner that attends is an `ATTENDEE`
/// line with no trace of the role. A role edit on that line must not remove it.
#[test]
fn a_co_owner_made_optional_keeps_the_owner_role_that_the_line_cannot_show() {
    let current = meeting(json!({
        "a": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true},
        },
        "c": {
            "@type": "Participant",
            "calendarAddress": "mailto:carl@example.com",
            "roles": {"owner": true, "attendee": true},
        },
    }));
    let shown = drawn(&current);
    assert!(shown.contains("ORGANIZER:mailto:olga"), "{shown}");
    let icalendar = shown.replace(
        "ATTENDEE;ROLE=REQ-PARTICIPANT:mailto:carl",
        "ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:carl",
    );
    assert!(icalendar.contains("OPT-PARTICIPANT"), "{shown}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/c/roles",
            json!({"owner": true, "attendee": true, "optional": true})
        )])
    );
}

/// The organizer that the user replaces in Evolution loses the `owner` role, as
/// before: the `ORGANIZER` line showed that role.
#[test]
fn an_organizer_made_a_plain_guest_loses_the_owner_role() {
    let current = meeting(json!({
        "a": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true, "attendee": true, "contact": true},
        },
        "c": {
            "@type": "Participant",
            "calendarAddress": "mailto:carl@example.com",
            "roles": {"attendee": true},
        },
    }));
    let shown = drawn(&current);
    let icalendar = shown.replace("ORGANIZER:mailto:olga", "ORGANIZER:mailto:carl");
    assert!(icalendar.contains("ORGANIZER:mailto:carl"), "{shown}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch.get("participants/a/roles"),
        Some(&json!({"attendee": true, "contact": true})),
        "{patch:?}"
    );
}

#[test]
fn a_guest_added_in_evolution_is_filed_under_a_key_the_server_does_not_use() {
    // The server keys here are the same keys that this crate invents when it
    // reads a guest list from a component. Thus the key of the edited event
    // would overwrite the organizer.
    let current = meeting(json!({
        "p1": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true},
        },
        "p2": {
            "@type": "Participant",
            "calendarAddress": "mailto:vera@example.com",
        },
    }));
    let icalendar = drawn(&current).replace(
        "END:VEVENT",
        "ATTENDEE;CN=Nils;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:nils@example.com\r\nEND:VEVENT",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch.len(), 1, "{patch:?}");
    let (path, guest) = patch.iter().next().unwrap();
    let key = path
        .strip_prefix("participants/")
        .unwrap_or_else(|| panic!("an entry added into the map, not {path}"));
    assert!(!["p1", "p2"].contains(&key), "{path} overwrites a guest");
    assert!(!key.contains('/'), "{path}");
    assert_eq!(
        guest,
        &json!({
            "@type": "Participant",
            "name": "Nils",
            "calendarAddress": "mailto:nils@example.com",
            "roles": {"attendee": true},
            "participationStatus": "needs-action",
            "expectReply": true,
        })
    );
}

#[test]
fn a_guest_removed_in_evolution_is_removed_from_the_server() {
    let current = normalised_meeting();
    let icalendar = drawn(&current).replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:mailto:vera@example.com\r\n",
        "",
    );
    assert!(!icalendar.contains("vera"), "{icalendar}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, patch_of(&[("participants/v", Value::Null)]));
}

#[test]
fn the_first_guests_write_the_guest_list_and_its_organizer_whole() {
    let mut current = meeting(Value::Null);
    current.organizer_calendar_address = None;
    let icalendar = drawn(&current).replace(
        "END:VEVENT",
        "ORGANIZER;CN=Olga:mailto:olga@example.com\r\n\
         ATTENDEE;CN=Olga;ROLE=CHAIR;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\n\
         ATTENDEE;CN=Vera;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION:mailto:vera@example.com\r\n\
         END:VEVENT",
    );
    let edited = saved(&icalendar);

    let patch = diff(&current, &edited);

    assert_eq!(
        patch,
        patch_of(&[
            (
                "participants",
                serde_json::to_value(edited.participants.as_ref().unwrap()).unwrap()
            ),
            ("organizerCalendarAddress", json!("mailto:olga@example.com")),
        ])
    );
}

#[test]
fn removing_every_guest_turns_the_meeting_back_into_an_appointment() {
    let current = normalised_meeting();
    let icalendar: String = drawn(&current)
        .split_inclusive("\r\n")
        .filter(|line| !line.starts_with("ORGANIZER") && !line.starts_with("ATTENDEE"))
        .collect();

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[
            ("participants", Value::Null),
            ("organizerCalendarAddress", Value::Null),
        ])
    );
}

#[test]
fn a_participant_no_line_could_show_outlives_the_guests_removed_beside_it() {
    // Only a web form reaches this participant. No CAL-ADDRESS names it, so it was
    // never on the component, and its absence there is not a deletion.
    let mut current = normalised_meeting();
    current.participants.as_mut().unwrap().insert(
        "w".to_owned(),
        json!({
            "@type": "Participant",
            "name": "Room booking",
            "sendTo": {"web": "https://rooms.example.com/book"},
        }),
    );
    let icalendar = drawn(&current).replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:mailto:vera@example.com\r\n",
        "",
    );
    assert!(!icalendar.contains("rooms.example.com"), "{icalendar}");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, patch_of(&[("participants/v", Value::Null)]));
}

#[test]
fn a_reply_saved_through_the_backend_keeps_what_the_line_has_no_room_for() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Planning", "2026-01-15T13:00:00");
    let guests = normalised_meeting().participants.unwrap();
    fixture.patch(
        &id,
        json!({
            "participants": guests,
            "organizerCalendarAddress": "mailto:olga@example.com",
        }),
    );
    let sync = fixture.sync();

    let icalendar = sync
        .load_component(id.as_str())
        .unwrap()
        .icalendar
        .replace("\r\n ", "");
    assert!(
        icalendar.contains("ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:mailto:vera@example.com"),
        "{icalendar}"
    );
    let edited = icalendar.replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
        "ATTENDEE;CN=Vera;PARTSTAT=DECLINED:",
    );
    sync.save_component(&edited, Some(id.as_str())).unwrap();

    let stored = fixture.event(&id).participants.unwrap();
    let mut vera = guests["v"].clone();
    vera["participationStatus"] = json!("declined");
    assert_eq!(stored["v"], vera);
    let mut olga = guests["o"].clone();
    // The client adds the new form of `roles`.
    olga["isOwner"] = json!(true);
    assert_eq!(stored["o"], olga);
}

/// Returns a meeting whose organizer also attends, in the form a server that
/// keeps both roles stores it. The component shows the organizer on an
/// `ORGANIZER` line and on an `ATTENDEE` line.
fn meeting_with_attending_organizer() -> CalendarEvent {
    meeting(json!({
        "o": {
            "@type": "Participant",
            "name": "Olga",
            "calendarAddress": "mailto:olga@example.com",
            "roles": {"owner": true, "attendee": true},
            "kind": "individual",
            "participationStatus": "accepted",
            "sendTo": {"imip": "mailto:olga@example.com"},
        },
        "v": {
            "@type": "Participant",
            "name": "Vera",
            "calendarAddress": "mailto:vera@example.com",
            "participationStatus": "needs-action",
        },
    }))
}

#[test]
fn an_attending_organizers_own_answer_is_patched_into_the_servers_entry() {
    let current = meeting_with_attending_organizer();
    let shown = drawn(&current);
    let line = "ATTENDEE;CN=Olga;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:";
    assert!(shown.contains("ORGANIZER;CN=Olga:mailto:olga"), "{shown}");
    assert!(shown.contains(line), "{shown}");
    let icalendar = shown.replace(
        line,
        "ATTENDEE;CN=Olga;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=TENTATIVE:",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[("participants/o/participationStatus", json!("tentative"))])
    );
}

#[test]
fn an_attending_organizers_kind_and_reply_request_are_patched() {
    let current = meeting_with_attending_organizer();
    let icalendar = drawn(&current).replace(
        "ATTENDEE;CN=Olga;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:",
        "ATTENDEE;CN=Olga;CUTYPE=GROUP;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE:",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[
            ("participants/o/kind", json!("group")),
            ("participants/o/expectReply", json!(true)),
        ])
    );
}

#[test]
fn an_attending_organizer_saved_unchanged_sends_nothing() {
    let current = meeting_with_attending_organizer();
    let icalendar = drawn(&current).replace("SUMMARY:Planning", "SUMMARY:Planning (moved)");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, patch_of(&[("title", json!("Planning (moved)"))]));
}

/// An organizer that the server keeps as `owner` alone has no `ATTENDEE` line.
/// The line that Evolution adds for itself shows nothing from the server, so a
/// save does not write its members.
#[test]
fn a_guest_line_that_evolution_adds_for_a_non_attending_organizer_is_not_patched() {
    let current = normalised_meeting();
    let shown = drawn(&current);
    assert!(!shown.contains("ATTENDEE;CN=Olga"), "{shown}");
    let icalendar = shown.replace(
        "ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
        "ATTENDEE;CN=Olga;ROLE=REQ-PARTICIPANT;PARTSTAT=TENTATIVE;RSVP=TRUE:mailto:olga@example.com\r\n\
         ATTENDEE;CN=Vera;PARTSTAT=NEEDS-ACTION:",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, Map::new());
}

/// Returns a meeting of Olga where no participant has the `owner` role.
fn meeting_without_an_owner(guests: Value) -> CalendarEvent {
    let current = meeting(guests);
    assert!(current.organizer_calendar_address.is_some());
    current
}

fn vera() -> Value {
    json!({
        "@type": "Participant",
        "name": "Vera",
        "calendarAddress": "mailto:vera@example.com",
        "participationStatus": "needs-action",
    })
}

/// Evolution makes the user the organizer of a meeting that shows none.
fn evolution_saves(icalendar: &str) -> CalendarEvent {
    let mut icalendar = icalendar.replace("SUMMARY:Planning", "SUMMARY:Review");
    if !icalendar.contains("ORGANIZER") {
        icalendar = icalendar.replace(
            "END:VEVENT",
            "ORGANIZER;CN=Paul:mailto:paul@example.com\r\nEND:VEVENT",
        );
    }
    saved(&icalendar)
}

#[test]
fn a_rename_keeps_the_organizer_that_is_no_participant() {
    let current = meeting_without_an_owner(json!({ "v": vera() }));

    let patch = diff(&current, &evolution_saves(&drawn(&current)));

    assert_eq!(patch, patch_of(&[("title", json!("Review"))]));
}

#[test]
fn a_rename_keeps_the_organizer_that_is_a_guest_with_no_owner_role() {
    let current = meeting_without_an_owner(json!({
        "o": {
            "@type": "Participant",
            "name": "Olga",
            "calendarAddress": "MAILTO:Olga@example.com",
            "participationStatus": "accepted",
        },
        "v": vera(),
    }));
    let icalendar = drawn(&current);

    let patch = diff(&current, &evolution_saves(&icalendar));

    assert_eq!(patch, patch_of(&[("title", json!("Review"))]));
    assert!(
        icalendar.contains("ORGANIZER;CN=Olga:mailto:olga@example.com"),
        "{icalendar}"
    );
}

#[test]
fn an_organizer_that_joins_the_guest_list_becomes_a_participant() {
    let current = meeting_without_an_owner(json!({ "v": vera() }));
    let icalendar = drawn(&current).replace(
        "END:VEVENT",
        "ATTENDEE;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\nEND:VEVENT",
    );

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/p1",
            json!({
                "@type": "Participant",
                "calendarAddress": "mailto:olga@example.com",
                "roles": {"attendee": true, "owner": true},
                "participationStatus": "accepted",
            })
        )])
    );
}

#[test]
fn an_organizer_of_an_event_with_no_guests_has_no_line() {
    // Evolution refuses to save an event that has an ORGANIZER and no ATTENDEE.
    let current = meeting(Value::Null);

    let icalendar = drawn(&current);

    assert!(!icalendar.contains("ORGANIZER"), "{icalendar}");
}

#[test]
fn a_meeting_with_an_owner_shows_one_organizer() {
    let icalendar = drawn(&normalised_meeting());

    assert_eq!(icalendar.matches("ORGANIZER").count(), 1, "{icalendar}");
}

/// Returns a meeting as Stalwart 1.4 gives it, with `isOwner` and `role` for `roles`.
fn meeting_with_role_members() -> CalendarEvent {
    meeting(json!({
        "o": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.com",
            "isOwner": true,
        },
        "v": {
            "@type": "Participant",
            "calendarAddress": "mailto:vera@example.com",
            "role": "optional",
            "participationStatus": "needs-action",
        },
        "w": {
            "@type": "Participant",
            "calendarAddress": "mailto:wim@example.com",
            "isOwner": true,
            "role": "required",
        },
    }))
}

#[test]
fn an_edit_that_leaves_the_guests_alone_sends_none_against_role_members() {
    let current = meeting_with_role_members();
    let icalendar = drawn(&current).replace("SUMMARY:Planning", "SUMMARY:Planning (moved)");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(patch, patch_of(&[("title", json!("Planning (moved)"))]));
}

#[test]
fn a_new_role_replaces_the_one_of_a_role_member() {
    let current = meeting_with_role_members();
    let icalendar = drawn(&current).replace("ROLE=OPT-PARTICIPANT", "ROLE=CHAIR");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/v/roles",
            json!({"attendee": true, "chair": true})
        )])
    );
}

#[test]
fn a_new_role_keeps_a_second_owner_of_a_role_member() {
    let current = meeting_with_role_members();
    let shown = drawn(&current);
    let wim = shown
        .lines()
        .find(|line| line.contains("wim@"))
        .expect("the second owner is a guest");
    let icalendar = shown.replace(wim, "ATTENDEE;ROLE=CHAIR:mailto:wim@example.com");

    let patch = diff(&current, &saved(&icalendar));

    assert_eq!(
        patch,
        patch_of(&[(
            "participants/w/roles",
            json!({"attendee": true, "chair": true, "owner": true})
        )])
    );
}
