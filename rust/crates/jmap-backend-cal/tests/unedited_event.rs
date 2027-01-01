// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save of an event sends only what the user changed, for each form of a
//! value that a server can send.

use jmap_backend_cal::marshal;
use jmap_cal_sync::event_to_ical;
use jmap_ical::ical_to_event;
use jmap_proto::calendars::CalendarEvent;
use proptest::prelude::*;
use serde_json::{Map, Value, json};

const TEXTS: &[&str] = &[
    "Room 1",
    " edge ",
    "a, b; c: \"d\" \\e",
    "<p style=\"color:red;\">Fish &amp; chips;;</p>",
    ";<p>leading semicolon</p>",
    "one\ntwo",
    "one\r\ntwo\r\n",
    "",
    "Caf\u{e9} \u{202e}x\u{2069} \u{1f389}",
    "^n ^^ ^'",
    "a text that is so long that a content line must fold it, and then some more words",
];

fn pick(values: &'static [&'static str]) -> BoxedStrategy<Value> {
    prop::sample::select(values).prop_map(Value::from).boxed()
}

fn text() -> BoxedStrategy<Value> {
    pick(TEXTS)
}

/// An object with `fixed` and any of the `optional` members.
fn object(
    fixed: Value,
    optional: Vec<(&'static str, BoxedStrategy<Value>)>,
) -> BoxedStrategy<Value> {
    optional
        .into_iter()
        .map(|(name, value)| {
            prop::option::weighted(0.3, value).prop_map(move |value| value.map(|v| (name, v)))
        })
        .collect::<Vec<_>>()
        .prop_map(move |members| {
            let mut object = fixed.clone();
            for (name, value) in members.into_iter().flatten() {
                object[name] = value;
            }
            object
        })
        .boxed()
}

/// Zero to two entries, under keys that a server can choose.
fn entries(value: BoxedStrategy<Value>) -> BoxedStrategy<Value> {
    let key = prop::sample::select(&["1", "k1", "a-b_c", "K1"][..]);
    prop::collection::btree_map(key, value, 0..3)
        .prop_map(|map| {
            Value::Object(
                map.into_iter()
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect(),
            )
        })
        .boxed()
}

fn set_of(values: &'static [&'static str]) -> BoxedStrategy<Value> {
    prop::sample::subsequence(values, 0..=2.min(values.len()))
        .prop_map(|names| {
            Value::Object(
                names
                    .into_iter()
                    .map(|name| (name.to_owned(), Value::Bool(true)))
                    .collect(),
            )
        })
        .boxed()
}

fn duration() -> BoxedStrategy<Value> {
    pick(&[
        "PT1H",
        "PT60M",
        "PT0S",
        "P1D",
        "PT24H",
        "P1W",
        "P7D",
        "P1DT2H",
        "PT36H",
        "PT1H30M15S",
    ])
}

fn start() -> BoxedStrategy<Value> {
    pick(&[
        "2026-11-01T10:00:00",
        "2026-11-01T00:00:00",
        "2026-03-29T02:30:00",
        "2026-10-25T02:30:00",
        "2026-03-28T12:00:00",
        "1969-12-31T23:59:59",
    ])
}

fn zone() -> BoxedStrategy<Value> {
    pick(&[
        "Europe/Berlin",
        "UTC",
        "Etc/UTC",
        "Etc/GMT+5",
        "US/Eastern",
        "Asia/Calcutta",
        "Mars/Olympus",
    ])
}

fn location() -> BoxedStrategy<Value> {
    object(
        json!({ "@type": "Location" }),
        vec![
            ("name", text()),
            ("description", text()),
            (
                "coordinates",
                pick(&["geo:52.5,13.4", "geo:52.520008,13.404954,30", "geo:0,0"]),
            ),
            ("timeZone", zone()),
            ("locationTypes", set_of(&["office"])),
        ],
    )
}

fn virtual_location() -> BoxedStrategy<Value> {
    object(
        json!({ "@type": "VirtualLocation", "uri": "https://meet.example.com/a?b=c,d;e" }),
        vec![
            ("name", text()),
            ("description", text()),
            ("features", set_of(&["audio", "video", "x-other"])),
        ],
    )
}

fn link() -> BoxedStrategy<Value> {
    let href = pick(&[
        "https://example.com/a.pdf",
        "https://example.com/a?b=c,d;e",
        "https://example.com/\u{e9} x",
        "data:text/plain;base64,SGk=",
        "cid:part1",
    ]);
    let rest = object(
        json!({ "@type": "Link" }),
        vec![
            (
                "contentType",
                pick(&["application/pdf", "text/plain; charset=utf-8", "TEXT/HTML"]),
            ),
            (
                "rel",
                pick(&["enclosure", "icon", "describedby", "alternate"]),
            ),
            ("size", (0u32..9000).prop_map(Value::from).boxed()),
            ("title", text()),
            ("display", set_of(&["badge", "graphic", "fullsize"])),
        ],
    );
    (href, rest)
        .prop_map(|(href, mut link)| {
            link["href"] = href;
            link
        })
        .boxed()
}

fn alert() -> BoxedStrategy<Value> {
    let offset = object(
        json!({ "@type": "OffsetTrigger" }),
        vec![("relativeTo", pick(&["start", "end"]))],
    );
    let trigger = prop_oneof![
        (
            offset,
            pick(&["-PT15M", "-PT60M", "-P1W", "-P7D", "PT0S", "PT5M"])
        )
            .prop_map(|(mut trigger, offset)| {
                trigger["offset"] = offset;
                trigger
            }),
        Just(json!({ "@type": "AbsoluteTrigger", "when": "2026-10-31T09:00:00Z" })),
    ];
    let rest = object(
        json!({ "@type": "Alert" }),
        vec![
            ("action", pick(&["display", "email"])),
            ("acknowledged", Just(json!("2026-10-31T09:00:00Z")).boxed()),
        ],
    );
    (trigger, rest)
        .prop_map(|(trigger, mut alert)| {
            alert["trigger"] = trigger;
            alert
        })
        .boxed()
}

fn participant() -> BoxedStrategy<Value> {
    let address = pick(&[
        "mailto:a@example.com",
        "mailto:B@Example.com",
        "mailto:c@example.org",
    ]);
    let rest = object(
        json!({ "@type": "Participant" }),
        vec![
            ("name", text()),
            ("roles", set_of(&["owner", "attendee", "optional", "chair"])),
            ("kind", pick(&["individual", "resource", "location"])),
            (
                "participationStatus",
                pick(&["needs-action", "accepted", "declined", "tentative"]),
            ),
            ("expectReply", any::<bool>().prop_map(Value::from).boxed()),
            ("participationComment", text()),
            ("sentBy", pick(&["mailto:s@example.com", "s@example.com"])),
            (
                "delegatedTo",
                set_of(&["mailto:d@example.com", "mailto:e@example.com"]),
            ),
            (
                "delegatedFrom",
                set_of(&["mailto:f@example.com", "mailto:g@example.com"]),
            ),
            (
                "memberOf",
                set_of(&["mailto:t@example.com", "mailto:u@example.com"]),
            ),
            ("language", pick(&["de"])),
        ],
    );
    (address, rest)
        .prop_map(|(address, mut participant)| {
            participant["calendarAddress"] = address;
            participant
        })
        .boxed()
}

fn rule() -> BoxedStrategy<Value> {
    object(
        json!({ "@type": "RecurrenceRule", "frequency": "daily" }),
        vec![
            ("frequency", pick(&["weekly", "monthly", "yearly"])),
            ("interval", (1u32..3).prop_map(Value::from).boxed()),
            ("count", (3u32..6).prop_map(Value::from).boxed()),
            ("firstDayOfWeek", pick(&["mo", "su"])),
            ("byMonth", Just(json!(["11", "3"])).boxed()),
            (
                "byDay",
                Just(json!([{ "@type": "NDay", "day": "tu" }, { "day": "mo" }])).boxed(),
            ),
            ("skip", pick(&["omit", "forward"])),
        ],
    )
}

fn occurrence() -> BoxedStrategy<Value> {
    prop_oneof![
        Just(json!({ "excluded": true })),
        object(
            json!({}),
            vec![
                ("title", text()),
                ("description", text()),
                ("start", start()),
                ("duration", duration()),
                ("status", pick(&["confirmed", "cancelled"])),
                ("priority", (0u32..10).prop_map(Value::from).boxed()),
                ("keywords", set_of(&["work", "a, b"])),
                ("locations", entries(location())),
                ("alerts", entries(alert())),
                ("timeZone", zone()),
                ("color", pick(&["red", "#ff0000"])),
                ("privacy", pick(&["private", "x-other"])),
                ("freeBusyStatus", pick(&["free", "busy"])),
                ("participants", entries(participant())),
                ("virtualLocations", entries(virtual_location())),
                ("links", entries(link())),
                ("showWithoutTime", Just(json!(true)).boxed()),
                ("recurrenceIdTimeZone", zone()),
            ],
        ),
    ]
    .boxed()
}

fn occurrences() -> BoxedStrategy<Value> {
    let id = prop::sample::select(&["2026-11-02T10:00:00", "2026-11-03T10:00:00"][..]);
    prop::collection::btree_map(id, occurrence(), 0..3)
        .prop_map(|map| json!(map))
        .boxed()
}

fn event() -> BoxedStrategy<Value> {
    let single = object(
        json!({
            "@type": "Event", "id": "E1", "uid": "u", "title": "Lunch",
            "start": "2026-11-01T10:00:00"
        }),
        vec![
            ("start", start()),
            ("timeZone", zone()),
            ("duration", duration()),
            (
                "showWithoutTime",
                any::<bool>().prop_map(Value::from).boxed(),
            ),
            ("description", text()),
            ("descriptionContentType", pick(&["text/plain", "text/html"])),
            (
                "status",
                pick(&["confirmed", "tentative", "cancelled", "x-other"]),
            ),
            ("freeBusyStatus", pick(&["free", "busy", "x-other"])),
            ("privacy", pick(&["public", "private", "secret", "x-other"])),
            ("priority", (0u32..10).prop_map(Value::from).boxed()),
            ("color", pick(&["red", "CornflowerBlue", "#ff0000", "#F00"])),
            ("keywords", set_of(&["work", " edge ", "a, b", "Work"])),
            ("locations", entries(location())),
            ("virtualLocations", entries(virtual_location())),
            ("links", entries(link())),
            ("alerts", entries(alert())),
            (
                "useDefaultAlerts",
                any::<bool>().prop_map(Value::from).boxed(),
            ),
            ("participants", entries(participant())),
            ("sequence", (0u32..4).prop_map(Value::from).boxed()),
            ("locale", pick(&["de", "en-GB"])),
            (
                "relatedTo",
                Just(json!({ "p1": { "@type": "Relation", "relation": { "parent": true, "child": true } } })).boxed(),
            ),
            ("organizerCalendarAddress", pick(&["mailto:A@example.com", "mailto:o@example.com"])),
            (
                "iCalendar",
                Just(json!({ "properties": [
                    ["x-kept", { "x-p": "a,b" }, "unknown", "one; two, three \\; four"],
                    ["comment", {}, "text", "a; b, c"],
                    ["contact", {}, "text", "a; b, c"],
                    ["resources", {}, "text", "a", "b, c"]
                ] })).boxed(),
            ),
        ],
    );
    let series = prop::option::of((rule(), prop::option::of(occurrences())));
    (single, series)
        .prop_map(|(mut event, series)| {
            if let Some((rule, occurrences)) = series {
                event["recurrenceRule"] = rule;
                if let Some(occurrences) = occurrences {
                    event["recurrenceOverrides"] = occurrences;
                }
            }
            event
        })
        .boxed()
}

fn series() -> BoxedStrategy<Value> {
    (event(), rule())
        .prop_map(|(mut event, rule)| {
            event
                .as_object_mut()
                .unwrap()
                .entry("recurrenceRule")
                .or_insert(rule);
            event
        })
        .boxed()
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

/// What a save sends after `edit`, and the text that EDS gave back.
fn sent(event: &Value, edit: impl FnOnce(&mut CalendarEvent)) -> (Map<String, Value>, String) {
    let event: CalendarEvent = serde_json::from_value(event.clone()).unwrap();
    let text = through_libical(&event_to_ical(&event));
    let mut edited = ical_to_event(&text).unwrap();
    edit(&mut edited);
    (jmap_cal_sync::patch::diff(&event, &edited), text)
}

proptest! {
    #[test]
    fn a_save_without_an_edit_sends_nothing(event in event()) {
        let (patch, text) = sent(&event, |_| {});
        prop_assert!(patch.is_empty(), "{patch:?}\n{text}");
    }

    #[test]
    fn a_new_title_sends_only_the_title(event in event()) {
        let (patch, text) = sent(&event, |edited| edited.title = Some("Dinner".to_owned()));
        prop_assert_eq!(Value::Object(patch), json!({ "title": "Dinner" }), "{}", text);
    }

    #[test]
    fn a_new_start_sends_only_the_start(event in event()) {
        let start = "2026-12-24T00:00:00";
        let (patch, text) = sent(&event, |edited| edited.start = Some(start.to_owned()));
        prop_assert_eq!(Value::Object(patch), json!({ "start": start }), "{}", text);
    }

    #[test]
    fn a_new_category_sends_only_the_category(event in event()) {
        let (patch, text) = sent(&event, |edited| {
            edited.keywords.get_or_insert_default().insert("new".to_owned(), json!(true));
        });
        let names: Vec<_> = patch.keys().map(|path| path.split('/').next().unwrap()).collect();
        prop_assert_eq!(names, ["keywords"], "{:?}\n{}", patch, text);
    }

    #[test]
    fn a_deleted_occurrence_sends_only_that_occurrence(event in series()) {
        let id = "2026-11-04T10:00:00";
        let (patch, text) = sent(&event, |edited| {
            let overrides = edited.recurrence_overrides.get_or_insert_default();
            overrides.insert(id.to_owned(), serde_json::from_value(json!({ "excluded": true })).unwrap());
        });
        let names: Vec<_> = patch.keys().map(|path| path.split('/').next().unwrap()).collect();
        prop_assert_eq!(names, ["recurrenceOverrides"], "{:?}\n{}", patch, text);
        let others = patch.get("recurrenceOverrides").and_then(Value::as_object);
        if let Some(sent) = others {
            for (other, held) in event["recurrenceOverrides"].as_object().into_iter().flatten() {
                prop_assert_eq!(sent.get(other), Some(held));
            }
        }
    }
}
