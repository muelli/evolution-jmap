// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Text that libical changes on its way through EDS is not an edit of the user.

use jmap_backend_cal::marshal;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

/// An event with `text` in each text property that Evolution shows.
fn event_with(text: &str) -> CalendarEvent {
    serde_json::from_value(json!({
        "@type": "Event", "id": "E1", "uid": "u",
        "start": "2026-11-01T10:00:00", "duration": "PT1H",
        "title": text, "description": text,
        "locations": { "l": { "@type": "Location", "name": text } },
        "keywords": { text: true, "work": true },
        "recurrenceRule": { "@type": "RecurrenceRule", "frequency": "daily", "count": 3 },
        "recurrenceOverrides": { "2026-11-02T10:00:00": { "title": format!("Late {text}") } }
    }))
    .unwrap()
}

/// The iCalendar text after EDS parsed and wrote it as often as for a save.
fn through_libical(ical: &str) -> String {
    let mut ical = ical.to_owned();
    for _ in 0..2 {
        let component = marshal::component_from_ical(&ical);
        assert!(!component.is_null());
        // SAFETY: a live component, released after the copy.
        unsafe {
            ical = marshal::ical_from_component(component).unwrap();
            marshal::component_unref(component);
        }
    }
    ical
}

const TEXTS: [&str; 18] = [
    "Lunch",
    "Lunch ",
    " Lunch",
    "\tLunch\t",
    "\u{b}Lunch\u{b}",
    "one\r\ntwo",
    "one\rtwo",
    "C:\\report\r\n",
    "Lunch\r\n",
    "\r Lunch \r",
    "Lunch\n",
    "a\u{c}b",
    " \u{c} b\u{c}",
    "a\u{8}b",
    "a, b",
    "a;b: \"c\" \\d",
    "\u{a0}Lunch\u{3000}",
    "a long text that a content line must fold, with a space at each edge of the fold ",
];

#[test]
fn a_save_without_an_edit_sends_no_text() {
    for text in TEXTS {
        let event = event_with(text);
        let saved = through_libical(&event_to_ical(&event));
        let patch = jmap_cal_sync::patch::diff(&event, &ical_to_event(&saved).unwrap());
        assert!(patch.is_empty(), "{text:?}: {patch:?}");
    }
}

#[test]
fn an_edit_of_one_text_sends_only_that_text() {
    for text in TEXTS {
        let event = event_with(text);
        let shown = through_libical(&event_to_ical(&event));
        let shown = ical_to_event(&shown).unwrap();

        let mut edited = shown.clone();
        edited.title = Some("Dinner".to_owned());
        assert_eq!(
            Value::Object(jmap_cal_sync::patch::diff(&event, &edited)),
            json!({ "title": "Dinner" }),
            "{text:?}"
        );

        let mut edited = shown.clone();
        let description = format!("{}!", shown.description.unwrap());
        edited.description = Some(description.clone());
        assert_eq!(
            Value::Object(jmap_cal_sync::patch::diff(&event, &edited)),
            json!({ "description": description }),
            "{text:?}"
        );
    }
}

#[test]
fn a_removed_line_break_is_an_edit() {
    let event = event_with("one\r\ntwo");
    let shown = through_libical(&event_to_ical(&event));
    let mut edited = ical_to_event(&shown).unwrap();
    edited.description = Some("onetwo".to_owned());
    assert_eq!(
        Value::Object(jmap_cal_sync::patch::diff(&event, &edited)),
        json!({ "description": "onetwo" })
    );
}

#[test]
fn an_html_description_starting_with_a_semicolon_survives_libical() {
    for html in [
        ";<p>Agenda</p>",
        ";;<p>Agenda</p>",
        ";",
        ";;;",
        ";<p style=\"color:red;\">Fish &amp; chips;;</p>;",
        ";\n<p>next line</p>",
        ";\\<p>backslash</p>",
    ] {
        let event: CalendarEvent = serde_json::from_value(json!({
            "@type": "Event", "id": "E1", "uid": "u",
            "start": "2026-11-01T10:00:00", "duration": "PT1H",
            "title": "Lunch",
            "description": html,
            "descriptionContentType": "text/html",
        }))
        .unwrap();
        let saved = through_libical(&event_to_ical(&event));
        let parsed = ical_to_event(&saved).unwrap();
        assert_eq!(parsed.description.as_deref(), Some(html), "{saved}");
        let patch = jmap_cal_sync::patch::diff(&event, &parsed);
        assert!(patch.is_empty(), "{html:?}: {patch:?}\n{saved}");
    }
}
