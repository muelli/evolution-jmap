// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The web address of an event: RFC 5545 Section 3.8.4.6 `URL` and JSCalendar
//! `links` with `rel: "describedby"` (draft-ietf-calext-jscalendar-icalendar
//! Sections 2.3.43 and 3.4), in both directions.

use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn with_lines(lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:u1\r\nDTSTART:20260115T120000Z\r\n{lines}\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn unfolded_lines(ics: &str) -> Vec<String> {
    let unfolded = ics.replace("\r\n ", "").replace("\r\n\t", "");
    unfolded.lines().map(str::to_owned).collect()
}

fn lines_starting_with(ics: &str, prefix: &str) -> Vec<String> {
    unfolded_lines(ics)
        .into_iter()
        .filter(|line| line.starts_with(prefix))
        .collect()
}

fn linked(links: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Conference".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.links = Some(serde_json::from_value(links).unwrap());
    event
}

#[test]
fn url_is_read_as_a_describedby_link() {
    let event = ical_to_event(&with_lines("URL:https://example.com/event\r\n")).unwrap();

    let links = event.links.expect("URL should populate links");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(
        links["k1"],
        json!({
            "@type": "Link",
            "href": "https://example.com/event",
            "rel": "describedby",
        })
    );
}

#[test]
fn url_preserves_x_jmap_key_and_avoids_colliding_with_attach_keys() {
    let event = ical_to_event(&with_lines(
        "URL;X-JMAP-KEY=web1:https://example.com/event\r\n\
         ATTACH:https://example.com/doc.pdf\r\n",
    ))
    .unwrap();
    let links = event.links.expect("links present");
    assert_eq!(links["web1"]["rel"], "describedby");
    assert_eq!(links["web1"]["href"], "https://example.com/event");
    assert_eq!(links["k1"]["href"], "https://example.com/doc.pdf");
    assert!(links["k1"].get("rel").is_none());

    let event = ical_to_event(&with_lines(
        "URL:https://example.com/event\r\n\
         ATTACH;X-JMAP-KEY=k1:https://example.com/doc.pdf\r\n",
    ))
    .unwrap();
    let links = event.links.expect("links present");
    assert_eq!(links["k2"]["rel"], "describedby");
    assert_eq!(links["k2"]["href"], "https://example.com/event");
    assert_eq!(links["k1"]["href"], "https://example.com/doc.pdf");
}

#[test]
fn url_with_invalid_local_data_or_binary_value_is_dropped() {
    for line in [
        "URL:not a uri\r\n",
        "URL:file:///etc/passwd\r\n",
        "URL:data:text/plain,hello\r\n",
        "URL;VALUE=BINARY:aGVsbG8=\r\n",
    ] {
        let event = ical_to_event(&with_lines(line)).unwrap();
        assert!(event.links.is_none(), "{line}: {:?}", event.links);
    }
}

#[test]
fn url_ignores_parameters_not_defined_on_url() {
    let event = ical_to_event(&with_lines(
        "URL;FMTTYPE=text/html;SIZE=42;DISPLAY=BADGE:https://example.com/event\r\n",
    ))
    .unwrap();

    let links = event.links.expect("links present");
    assert_eq!(
        links["k1"],
        json!({
            "@type": "Link",
            "href": "https://example.com/event",
            "rel": "describedby",
        })
    );
}

#[test]
fn describedby_link_is_written_as_url_with_x_jmap_key() {
    let ics = event_to_ical(&linked(json!({
        "web1": {
            "@type": "Link",
            "href": "https://example.com/event",
            "rel": "describedby",
        }
    })));

    assert_eq!(
        lines_starting_with(&ics, "URL"),
        ["URL;X-JMAP-KEY=web1:https://example.com/event"],
        "{ics}"
    );
    assert!(lines_starting_with(&ics, "ATTACH").is_empty(), "{ics}");
    assert!(lines_starting_with(&ics, "IMAGE").is_empty(), "{ics}");
}

#[test]
fn describedby_link_omits_fmttype_size_and_display_on_url_line() {
    let ics = event_to_ical(&linked(json!({
        "web1": {
            "@type": "Link",
            "href": "https://example.com/event",
            "rel": "describedby",
            "contentType": "text/html",
            "size": 123,
            "display": "badge",
        }
    })));

    assert_eq!(
        lines_starting_with(&ics, "URL"),
        ["URL;X-JMAP-KEY=web1:https://example.com/event"],
        "{ics}"
    );
}

#[test]
fn second_describedby_link_falls_back_to_attach_and_reaches_fixed_point() {
    let event = linked(json!({
        "u1": {
            "@type": "Link",
            "href": "https://example.com/primary",
            "rel": "describedby",
        },
        "u2": {
            "@type": "Link",
            "href": "https://example.com/secondary",
            "rel": "describedby",
            "contentType": "text/html",
        },
    }));

    let ics1 = event_to_ical(&event);
    assert_eq!(
        lines_starting_with(&ics1, "URL"),
        ["URL;X-JMAP-KEY=u1:https://example.com/primary"],
        "{ics1}"
    );
    assert_eq!(
        lines_starting_with(&ics1, "ATTACH"),
        ["ATTACH;FMTTYPE=text/html;X-JMAP-KEY=u2:https://example.com/secondary"],
        "{ics1}"
    );

    let event2 = ical_to_event(&ics1).unwrap();
    let ics2 = event_to_ical(&event2);
    let event3 = ical_to_event(&ics2).unwrap();
    assert_eq!(ics1, ics2);
    assert_eq!(event2, event3);
}

#[test]
fn invalid_describedby_link_does_not_block_a_valid_later_describedby_link() {
    let ics = event_to_ical(&linked(json!({
        "u1": {
            "@type": "Link",
            "href": "file:///local/secret",
            "rel": "describedby",
        },
        "u2": {
            "@type": "Link",
            "href": "https://example.com/ok",
            "rel": "describedby",
        },
    })));

    assert_eq!(
        lines_starting_with(&ics, "URL"),
        ["URL;X-JMAP-KEY=u2:https://example.com/ok"],
        "{ics}"
    );
    assert!(lines_starting_with(&ics, "ATTACH").is_empty(), "{ics}");
}

#[test]
fn url_survives_a_round_trip_including_semicolons_and_commas() {
    let event = linked(json!({
        "web1": {
            "@type": "Link",
            "href": "https://example.com/events/2026;room=a,b?view=full&x=1#top",
            "rel": "describedby",
        }
    }));

    let ics = event_to_ical(&event);
    assert_eq!(
        lines_starting_with(&ics, "URL"),
        ["URL;X-JMAP-KEY=web1:https://example.com/events/2026;room=a,b?view=full&x=1#top"],
        "{ics}"
    );
    let back = ical_to_event(&ics).unwrap();
    assert_eq!(back.links, event.links);
}

#[test]
fn multiple_incoming_url_lines_keep_all_links_and_reach_fixed_point() {
    let ics0 = with_lines(
        "URL:https://example.com/first\r\n\
         URL:https://example.com/second\r\n",
    );
    let event1 = ical_to_event(&ics0).unwrap();
    let links1 = event1.links.as_ref().expect("both URLs kept on import");
    assert_eq!(links1.len(), 2, "{links1:?}");
    assert_eq!(links1["k1"]["href"], "https://example.com/first");
    assert_eq!(links1["k1"]["rel"], "describedby");
    assert_eq!(links1["k2"]["href"], "https://example.com/second");
    assert_eq!(links1["k2"]["rel"], "describedby");

    let ics1 = event_to_ical(&event1);
    let event2 = ical_to_event(&ics1).unwrap();
    let ics2 = event_to_ical(&event2);
    let event3 = ical_to_event(&ics2).unwrap();
    assert_eq!(ics1, ics2);
    assert_eq!(event2, event3);
}

#[test]
fn url_coexists_with_attach_and_image_in_both_directions() {
    let event = linked(json!({
        "a1": {
            "@type": "Link",
            "href": "https://example.com/agenda.pdf",
            "contentType": "application/pdf",
            "size": 1024,
        },
        "i1": {
            "@type": "Link",
            "href": "https://example.com/logo.png",
            "rel": "icon",
            "display": {"badge": true},
            "contentType": "image/png",
        },
        "u1": {
            "@type": "Link",
            "href": "https://example.com/event",
            "rel": "describedby",
        },
    }));

    let ics = event_to_ical(&event);
    assert_eq!(
        lines_starting_with(&ics, "URL"),
        ["URL;X-JMAP-KEY=u1:https://example.com/event"],
        "{ics}"
    );
    assert_eq!(
        lines_starting_with(&ics, "ATTACH"),
        ["ATTACH;FMTTYPE=application/pdf;SIZE=1024;X-JMAP-KEY=a1:https://example.com/agenda.pdf"],
        "{ics}"
    );
    assert_eq!(
        lines_starting_with(&ics, "IMAGE"),
        [
            "IMAGE;VALUE=URI;DISPLAY=BADGE;FMTTYPE=image/png;X-JMAP-KEY=i1:https://example.com/logo.png"
        ],
        "{ics}"
    );

    let back = ical_to_event(&ics).unwrap();
    assert_eq!(back.links, event.links);
}
