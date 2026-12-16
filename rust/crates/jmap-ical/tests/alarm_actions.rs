// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reminders that send a mail or play a sound (RFC 5545 §3.6.6 `ACTION:EMAIL` and
//! `ACTION:AUDIO`). RFC 8984 §4.5.2 has the `email` action. The JSCalendar to
//! iCalendar draft keeps the other lines in the Alert's `iCalendar` member, as
//! Stalwart stores a `VALARM` that arrives over CalDAV.

use jmap_ical::event::{alert_text, maps_alerts};
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn with_valarm(valarm_lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:alarm-actions\r\nDTSTART:20260115T120000Z\r\n\
         DURATION:PT1H\r\nSUMMARY:Birthday party\r\n\
         BEGIN:VALARM\r\nUID:k1\r\nTRIGGER:-PT15M\r\n\
         {valarm_lines}END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn the_alert(event: &CalendarEvent) -> &Value {
    event
        .alerts
        .as_ref()
        .and_then(|alerts| alerts.get("k1"))
        .expect("the reminder is read")
}

fn titled_event(alert: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Birthday party".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.alerts = Some([("k1".to_owned(), alert)].into());
    event
}

/// The unfolded lines of the one `VALARM` in a document.
fn valarm_lines(ics: &str) -> Vec<String> {
    let unfolded = ics.replace("\r\n ", "");
    let start = unfolded.find("BEGIN:VALARM").expect("a VALARM is drawn");
    let end = unfolded.find("END:VALARM").expect("the VALARM ends");
    unfolded[start..end]
        .lines()
        .skip(1)
        .map(str::to_owned)
        .collect()
}

/// The Google export of a mail reminder.
const GOOGLE_EMAIL: &str = "ACTION:EMAIL\r\nDESCRIPTION:This is an event reminder\r\n\
                            SUMMARY:Alarm notification\r\n\
                            ATTENDEE:mailto:alice@example.com\r\n";

#[test]
fn a_mail_reminder_is_read_with_its_subject_body_and_recipients() {
    let event = ical_to_event(&with_valarm(GOOGLE_EMAIL)).unwrap();

    assert_eq!(
        the_alert(&event),
        &json!({
            "@type": "Alert",
            "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
            "action": "email",
            "iCalendar": {
                "@type": "ICalComponent",
                "name": "valarm",
                "properties": [
                    ["attendee", {}, "cal-address", "mailto:alice@example.com"],
                    ["description", {}, "text", "This is an event reminder"],
                    ["summary", {}, "text", "Alarm notification"],
                ],
            },
        })
    );
    assert!(maps_alerts(&event));
}

#[test]
fn a_mail_reminder_comes_back_as_the_same_valarm() {
    let event = ical_to_event(&with_valarm(GOOGLE_EMAIL)).unwrap();

    let lines = valarm_lines(&event_to_ical(&event));

    for wanted in [
        "ACTION:EMAIL",
        "TRIGGER:-PT15M",
        "DESCRIPTION:This is an event reminder",
        "SUMMARY:Alarm notification",
        "ATTENDEE:mailto:alice@example.com",
    ] {
        assert!(
            lines.iter().any(|line| line == wanted),
            "{wanted}: {lines:?}"
        );
    }
    assert_eq!(ical_to_event(&event_to_ical(&event)).unwrap(), event);
}

#[test]
fn the_name_of_a_mail_recipient_is_kept() {
    let event = ical_to_event(&with_valarm(
        "ACTION:EMAIL\r\nDESCRIPTION:Body\r\nSUMMARY:Subject\r\n\
         ATTENDEE;CN=Bob Example:mailto:bob@example.com\r\n\
         ATTENDEE:mailto:carol@example.com\r\n",
    ))
    .unwrap();

    assert_eq!(
        the_alert(&event)["iCalendar"]["properties"][0],
        json!(["attendee", {"cn": "Bob Example"}, "cal-address", "mailto:bob@example.com"])
    );
    let lines = valarm_lines(&event_to_ical(&event));
    assert!(
        lines.contains(&"ATTENDEE;CN=\"Bob Example\":mailto:bob@example.com".to_owned()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"ATTENDEE:mailto:carol@example.com".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn a_mail_reminder_as_stalwart_returns_it_is_drawn() {
    // Stalwart sorts the lines and states the types as `CAL-ADDRESS` and `unknown`.
    let event = titled_event(json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
        "action": "email",
        "iCalendar": {"name": "valarm", "properties": [
            ["attendee", {}, "CAL-ADDRESS", "mailto:bob@example.com"],
            ["description", {}, "unknown", "Body text"],
            ["summary", {}, "unknown", "Alarm notification"],
        ]},
    }));

    assert!(maps_alerts(&event));
    let lines = valarm_lines(&event_to_ical(&event));
    for wanted in [
        "ACTION:EMAIL",
        "DESCRIPTION:Body text",
        "SUMMARY:Alarm notification",
        "ATTENDEE:mailto:bob@example.com",
    ] {
        assert!(
            lines.iter().any(|line| line == wanted),
            "{wanted}: {lines:?}"
        );
    }
}

#[test]
fn a_mail_reminder_with_no_lines_of_its_own_takes_the_title_as_its_body() {
    // RFC 5545 §3.6.6 requires a DESCRIPTION on a mail reminder, as on a display one.
    let event = titled_event(json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
        "action": "email",
    }));

    assert!(maps_alerts(&event));
    let ics = event_to_ical(&event);
    let lines = valarm_lines(&ics);
    assert!(lines.contains(&"ACTION:EMAIL".to_owned()), "{lines:?}");
    assert!(
        lines.contains(&"DESCRIPTION:Birthday party".to_owned()),
        "{lines:?}"
    );
    assert_eq!(
        ical_to_event(&ics).unwrap().alerts,
        event.alerts,
        "a body that is the title adds nothing"
    );
}

#[test]
fn a_sound_reminder_is_read_with_its_sound() {
    let event = ical_to_event(&with_valarm(
        "ACTION:AUDIO\r\nATTACH;FMTTYPE=audio/basic:file:///usr/share/sounds/ding.wav\r\n",
    ))
    .unwrap();

    assert_eq!(
        the_alert(&event),
        &json!({
            "@type": "Alert",
            "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
            "action": "display",
            "iCalendar": {
                "@type": "ICalComponent",
                "name": "valarm",
                "properties": [
                    ["action", {}, "text", "AUDIO"],
                    ["attach", {"fmttype": "audio/basic"}, "uri",
                     "file:///usr/share/sounds/ding.wav"],
                ],
            },
        })
    );

    let lines = valarm_lines(&event_to_ical(&event));
    assert!(lines.contains(&"ACTION:AUDIO".to_owned()), "{lines:?}");
    assert!(
        lines.contains(&"ATTACH;FMTTYPE=audio/basic:file:///usr/share/sounds/ding.wav".to_owned()),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|line| line.starts_with("DESCRIPTION")),
        "RFC 5545 gives a sound reminder no text: {lines:?}"
    );
    assert_eq!(ical_to_event(&event_to_ical(&event)).unwrap(), event);
}

#[test]
fn a_sound_reminder_with_the_default_sound_comes_back() {
    let event = ical_to_event(&with_valarm("ACTION:AUDIO\r\n")).unwrap();

    assert_eq!(
        the_alert(&event)["iCalendar"]["properties"],
        json!([["action", {}, "text", "AUDIO"]])
    );
    let lines = valarm_lines(&event_to_ical(&event));
    assert!(lines.contains(&"ACTION:AUDIO".to_owned()), "{lines:?}");
    assert_eq!(ical_to_event(&event_to_ical(&event)).unwrap(), event);
}

#[test]
fn a_sound_reminder_as_stalwart_returns_it_is_drawn() {
    let event = titled_event(json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT5M"},
        "action": "display",
        "iCalendar": {"name": "valarm", "properties": [
            ["action", {}, "unknown", "AUDIO"],
            ["attach", {"fmttype": "audio/basic"}, "unknown", "file:///x.wav"],
        ]},
    }));

    assert!(maps_alerts(&event));
    let lines = valarm_lines(&event_to_ical(&event));
    assert!(lines.contains(&"ACTION:AUDIO".to_owned()), "{lines:?}");
    assert!(
        lines.contains(&"ATTACH;FMTTYPE=audio/basic:file:///x.wav".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn reminder_lines_that_do_not_fit_the_action_are_not_drawn() {
    // A save replaces `alerts` whole, so a line the VALARM cannot state must keep
    // the reminder off the document.
    for (action, properties) in [
        ("display", json!([["summary", {}, "text", "Subject"]])),
        (
            "display",
            json!([["attendee", {}, "cal-address", "mailto:a@example.com"]]),
        ),
        (
            "display",
            json!([
                ["action", {}, "text", "AUDIO"],
                ["description", {}, "text", "x"]
            ]),
        ),
        ("email", json!([["action", {}, "text", "AUDIO"]])),
        ("email", json!([["attach", {}, "uri", "file:///x.wav"]])),
        (
            "email",
            json!([["attendee", {"role": "CHAIR"}, "cal-address", "mailto:a@example.com"]]),
        ),
        ("email", json!([["x-unknown", {}, "text", "value"]])),
        (
            "email",
            json!([["summary", {}, "text", "a"], ["summary", {}, "text", "b"]]),
        ),
        ("x-sms", json!([])),
    ] {
        let event = titled_event(json!({
            "@type": "Alert",
            "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
            "action": action,
            "iCalendar": {"name": "valarm", "properties": properties},
        }));
        assert!(!maps_alerts(&event), "{action} {properties}");
        assert!(
            !event_to_ical(&event).contains("BEGIN:VALARM"),
            "{action} {properties}"
        );
    }
}

#[test]
fn the_text_of_a_mail_reminder_is_its_body() {
    let member = json!({"name": "valarm", "properties": [
        ["description", {}, "text", "Body"],
        ["summary", {}, "text", "Subject"],
    ]});

    assert_eq!(alert_text(&member), Some("Body"));
}

#[test]
fn a_mail_reminder_with_an_attachment_is_not_read() {
    // The member has no place for a mail attachment here, so the reminder is not
    // read rather than read without it.
    let event = ical_to_event(&with_valarm(
        "ACTION:EMAIL\r\nDESCRIPTION:Body\r\nSUMMARY:Subject\r\n\
         ATTENDEE:mailto:alice@example.com\r\nATTACH:https://example.com/a.pdf\r\n",
    ))
    .unwrap();

    assert_eq!(event.alerts, None);
}

#[test]
fn a_mail_reminder_from_the_evolution_editor_is_read() {
    // The VALARM that libecal writes for "Send an email": the recipient has the
    // parameters of a meeting guest. Only the name is a property of a recipient.
    let event = ical_to_event(&with_valarm(
        "ACTION:EMAIL\r\nDESCRIPTION:Custom message\r\n\
         ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;\r\n \
         RSVP=FALSE;CN=Bob Example:mailto:bob@example.com\r\n",
    ))
    .unwrap();

    assert_eq!(the_alert(&event)["action"], "email");
    assert_eq!(
        the_alert(&event)["iCalendar"]["properties"],
        json!([
            ["attendee", {"cn": "Bob Example"}, "cal-address", "mailto:bob@example.com"],
            ["description", {}, "text", "Custom message"],
        ])
    );
    assert!(maps_alerts(&event));
}
