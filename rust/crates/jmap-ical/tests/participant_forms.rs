// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A participant has `roles` (RFC 8984) or `isOwner` and `role` (jscalendarbis-25).
//! Both forms show the same lines.

use jmap_ical::event::restated_exactly;
use jmap_ical::event_to_ical;
use serde_json::{Value, json};

/// The guest lines of a meeting whose organizer and guest have these members.
fn lines(organizer: Value, guest: Value) -> Vec<String> {
    let person = |name: &str, members: Value| {
        let mut person = json!({
            "@type": "Participant",
            "calendarAddress": format!("mailto:{name}@example.org"),
        });
        person
            .as_object_mut()
            .unwrap()
            .extend(members.as_object().unwrap().clone());
        person
    };
    let event = serde_json::from_value(json!({
        "@type": "Event",
        "uid": "forms",
        "start": "2027-05-03T09:00:00",
        "duration": "PT1H",
        "organizerCalendarAddress": "mailto:olga@example.org",
        "participants": {"p1": person("olga", organizer), "p2": person("vera", guest)},
    }))
    .unwrap();
    event_to_ical(&event)
        .replace("\r\n ", "")
        .lines()
        .filter(|line| line.starts_with("ORGANIZER") || line.starts_with("ATTENDEE"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn each_role_shows_the_same_in_both_forms() {
    for (roles, role) in [
        (json!({"attendee": true}), json!({})),
        (json!({"attendee": true}), json!({"role": "required"})),
        (json!({"attendee": true}), json!({"role": "x-unknown"})),
        (json!({"optional": true}), json!({"role": "optional"})),
        (json!({"chair": true}), json!({"role": "chair"})),
        (
            json!({"informational": true}),
            json!({"role": "informational"}),
        ),
    ] {
        let old = lines(json!({"roles": {"owner": true}}), json!({"roles": roles}));
        let new = lines(json!({"isOwner": true}), role);
        // A guest line without a ROLE means a required guest.
        let required = |lines: Vec<String>| -> Vec<String> {
            let lines = lines.into_iter();
            lines
                .map(|line| line.replace(";ROLE=REQ-PARTICIPANT", ""))
                .collect()
        };
        assert_eq!(required(new), required(old));
    }
}

#[test]
fn an_organizer_is_a_guest_only_if_it_attends() {
    let guests = |organizer: Value| {
        let lines = lines(organizer, json!({}));
        let olga = lines.iter().filter(|line| line.contains("olga"));
        olga.map(|line| line.split([';', ':']).next().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    for only_organizer in [
        json!({"isOwner": true}),
        json!({"isOwner": true, "name": "Olga"}),
        // Stalwart 1.4 keeps the old member, and can add an answer.
        json!({"isOwner": true, "roles": {"owner": true}, "participationStatus": "needs-action"}),
    ] {
        assert_eq!(guests(only_organizer), ["ORGANIZER"]);
    }
    for attends in [
        json!({"isOwner": true, "role": "chair"}),
        json!({"isOwner": true, "role": "required"}),
        json!({"isOwner": true, "participationStatus": "accepted"}),
        json!({"isOwner": true, "roles": {"owner": true, "attendee": true}}),
    ] {
        assert_eq!(guests(attends), ["ORGANIZER", "ATTENDEE"]);
    }
}

#[test]
fn the_new_members_win_over_old_roles() {
    let shown = lines(
        json!({"isOwner": true}),
        json!({"isOwner": false, "role": "optional", "roles": {"owner": true, "chair": true}}),
    );
    assert_eq!(
        shown,
        [
            "ORGANIZER:mailto:olga@example.org",
            "ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:vera@example.org",
        ]
    );
}

#[test]
fn an_occurrence_can_state_guests_in_the_new_form() {
    let guests = json!({
        "p1": {
            "@type": "Participant",
            "calendarAddress": "mailto:olga@example.org",
            "isOwner": true,
            "roles": {"owner": true},
        },
        "p2": {
            "@type": "Participant",
            "calendarAddress": "mailto:vera@example.org",
            "role": "optional",
        },
    });
    assert!(restated_exactly("participants", &guests));
}
