// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Round-trip tests for attendee delegation (`DELEGATED-FROM`, `DELEGATED-TO`,
//! `MEMBER`), `FILENAME` on URI `ATTACH`, lowercase `z` on `DTSTART`, and
//! multi-valued `DISPLAY` parameters on `IMAGE`.

use std::collections::BTreeMap;

use jmap_ical::{
    ResolvedAttachment, event_to_ical, event_to_ical_with_all_attachments, ical_to_event,
    read_detached_inline_attachments, read_inline_attachments, read_occurrence_inline_attachments,
    strip_unmapped_time_zones,
};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn unfold(ics: &str) -> String {
    ics.replace("\r\n ", "").replace("\r\n\t", "")
}

fn event_with_participants(participants: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.id = Some("evt-1".into());
    event.uid = Some("evt-1".to_owned());
    event.title = Some("Delegation review".to_owned());
    event.start = Some("2026-06-15T09:00:00".to_owned());
    event.time_zone = Some("Etc/UTC".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.participants = Some(
        serde_json::from_value::<BTreeMap<String, Value>>(participants).expect("participants map"),
    );
    event
}

#[test]
fn attendee_delegation_and_member_round_trip_both_ways() {
    let input = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:del-1\r\n",
        "DTSTART:20260615T090000Z\r\n",
        "DURATION:PT1H\r\n",
        "SUMMARY:Delegated review\r\n",
        "ORGANIZER;CN=Org:mailto:org@example.com\r\n",
        "ATTENDEE;CN=Alice;ROLE=REQ-PARTICIPANT;PARTSTAT=DELEGATED;",
        "DELEGATED-TO=\"mailto:bob@example.com\",\"mailto:carol@example.com\";",
        "MEMBER=\"mailto:team@example.com\":mailto:alice@example.com\r\n",
        "ATTENDEE;CN=Bob;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED;",
        "DELEGATED-FROM=\"mailto:alice@example.com\";",
        "MEMBER=\"mailto:team@example.com\",\"mailto:eng@example.com\":mailto:bob@example.com\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let event = ical_to_event(input).expect("parse delegated event");
    let participants = event.participants.as_ref().expect("participants");
    let alice = participants
        .values()
        .find(|p| p["calendarAddress"] == "mailto:alice@example.com")
        .expect("alice");
    let bob = participants
        .values()
        .find(|p| p["calendarAddress"] == "mailto:bob@example.com")
        .expect("bob");

    assert_eq!(
        alice["delegatedTo"],
        json!({
            "mailto:bob@example.com": true,
            "mailto:carol@example.com": true,
        })
    );
    assert_eq!(alice["memberOf"], json!({"mailto:team@example.com": true}));
    assert_eq!(
        bob["delegatedFrom"],
        json!({"mailto:alice@example.com": true})
    );
    assert_eq!(
        bob["memberOf"],
        json!({
            "mailto:eng@example.com": true,
            "mailto:team@example.com": true,
        })
    );

    // Export and check RFC 5545 quoted URI parameter syntax and fixed-point stability.
    let exported = event_to_ical(&event);
    let unfolded = unfold(&exported);
    assert!(
        unfolded.contains("DELEGATED-TO=\"mailto:bob@example.com\",\"mailto:carol@example.com\""),
        "{unfolded}"
    );
    assert!(
        unfolded.contains("DELEGATED-FROM=\"mailto:alice@example.com\""),
        "{unfolded}"
    );
    assert!(
        unfolded.contains("MEMBER=\"mailto:eng@example.com\",\"mailto:team@example.com\""),
        "{unfolded}"
    );

    let reparsed = ical_to_event(&exported).expect("reparse");
    assert_eq!(reparsed.participants, event.participants);
    assert_eq!(event_to_ical(&reparsed), exported);
}

#[test]
fn delegation_and_member_resolve_rfc8984_participant_ids_and_skip_organizer_only() {
    let event = event_with_participants(json!({
        "org": {
            "@type": "Participant",
            "name": "Organizer",
            "calendarAddress": "mailto:org@example.com",
            "roles": {"owner": true},
            "delegatedTo": {"mailto:alice@example.com": true},
            "memberOf": {"mailto:group@example.com": true},
        },
        "alice": {
            "@type": "Participant",
            "name": "Alice",
            "calendarAddress": "mailto:alice@example.com",
            "roles": {"attendee": true},
            "delegatedTo": {
                "bob": true,
                "unknown-id": true,
                "mailto:dropped@example.com": false,
                "data:text/plain;base64,QQ==": true,
            },
        },
        "bob": {
            "@type": "Participant",
            "name": "Bob",
            "calendarAddress": "mailto:bob@example.com",
            "roles": {"attendee": true},
            "delegatedFrom": {"alice": true},
            "memberOf": {"group-id": true},
        },
        "group-id": {
            "@type": "Participant",
            "name": "Engineering",
            "calendarAddress": "mailto:eng@example.com",
            "kind": "group",
            "roles": {"attendee": true},
        },
    }));

    let unfolded = unfold(&event_to_ical(&event));
    let organizer_line = unfolded
        .split("\r\n")
        .find(|line| line.starts_with("ORGANIZER"))
        .expect("ORGANIZER line");
    assert!(!organizer_line.contains("DELEGATED-TO"), "{organizer_line}");
    assert!(!organizer_line.contains("MEMBER="), "{organizer_line}");

    let alice_line = unfolded
        .split("\r\n")
        .find(|line| line.starts_with("ATTENDEE") && line.ends_with(":mailto:alice@example.com"))
        .expect("Alice ATTENDEE");
    assert!(
        alice_line.contains("DELEGATED-TO=\"mailto:bob@example.com\""),
        "{alice_line}"
    );
    assert!(!alice_line.contains("unknown-id"), "{alice_line}");
    assert!(!alice_line.contains("dropped"), "{alice_line}");
    assert!(!alice_line.contains("data:"), "{alice_line}");

    let bob_line = unfolded
        .split("\r\n")
        .find(|line| line.starts_with("ATTENDEE") && line.ends_with(":mailto:bob@example.com"))
        .expect("Bob ATTENDEE");
    assert!(
        bob_line.contains("DELEGATED-FROM=\"mailto:alice@example.com\""),
        "{bob_line}"
    );
    assert!(
        bob_line.contains("MEMBER=\"mailto:eng@example.com\""),
        "{bob_line}"
    );
}

#[test]
fn duplicate_attendee_lines_merge_delegation_and_drop_invalid_uris() {
    let input = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:del-merge\r\n",
        "DTSTART:20260615T090000Z\r\n",
        "DURATION:PT1H\r\n",
        "ATTENDEE;DELEGATED-TO=\"mailto:bob@example.com\",\"not-a-uri\",\"data:text/plain,x\":mailto:alice@example.com\r\n",
        "ATTENDEE;DELEGATED-TO=\"mailto:carol@example.com\";MEMBER=\"mailto:team@example.com\":mailto:ALICE@example.com\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let event = ical_to_event(input).expect("parse merged attendee");
    let participants = event.participants.as_ref().expect("participants");
    assert_eq!(participants.len(), 1);
    let alice = participants.values().next().expect("alice");
    assert_eq!(
        alice["delegatedTo"],
        json!({
            "mailto:bob@example.com": true,
            "mailto:carol@example.com": true,
        })
    );
    assert_eq!(alice["memberOf"], json!({"mailto:team@example.com": true}));
}

#[test]
fn uri_attach_filename_maps_to_link_title_on_import() {
    let input = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:attach-filename\r\n",
        "DTSTART:20260615T090000Z\r\n",
        "DURATION:PT1H\r\n",
        "ATTACH;FMTTYPE=application/pdf;SIZE=1024;FILENAME=agenda.pdf:https://files.example.com/1\r\n",
        "ATTACH;X-APPLE-FILENAME=\"Q3 Report.pdf\":https://files.example.com/2\r\n",
        "ATTACH;FILENAME=primary.txt;X-APPLE-FILENAME=fallback.txt:https://files.example.com/3\r\n",
        "ATTACH;FILENAME=\"   \":https://files.example.com/4\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let event = ical_to_event(input).expect("parse uri attach filename");
    let links = event.links.as_ref().expect("links");
    assert_eq!(links["k1"]["title"], json!("agenda.pdf"));
    assert_eq!(links["k1"]["contentType"], json!("application/pdf"));
    assert_eq!(links["k1"]["size"], json!(1024));
    assert_eq!(links["k2"]["title"], json!("Q3 Report.pdf"));
    assert_eq!(links["k3"]["title"], json!("primary.txt"));
    assert!(links["k4"].get("title").is_none());

    // URI ATTACH export does not emit FILENAME for arbitrary Link.title strings.
    let exported = unfold(&event_to_ical(&event));
    assert!(!exported.contains("FILENAME="), "{exported}");
}

#[test]
fn lowercase_z_on_dtstart_reads_as_utc_not_floating() {
    for line in [
        "DTSTART:20260615T090000z",
        "DTSTART:20260615t090000z",
        "DTSTART;VALUE=TEXT:20260615T090000z",
        "DTSTART;VALUE=TEXT:20260615t090000z",
    ] {
        let input = format!(
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//Test//EN\r\n\
             BEGIN:VEVENT\r\n\
             UID:lc-z\r\n\
             {line}\r\n\
             DURATION:PT1H\r\n\
             SUMMARY:Lowercase Z\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        );
        let event = ical_to_event(&input).expect("parse lowercase z");
        assert_eq!(
            event.start.as_deref(),
            Some("2026-06-15T09:00:00"),
            "{line}"
        );
        assert_eq!(event.time_zone.as_deref(), Some("Etc/UTC"), "{line}");
    }
}

#[test]
fn image_multi_display_reads_and_writes_all_valid_values() {
    let input = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:img-display\r\n",
        "DTSTART:20260615T090000Z\r\n",
        "DURATION:PT1H\r\n",
        "IMAGE;VALUE=URI;DISPLAY=GRAPHIC,BADGE;FMTTYPE=image/png;X-JMAP-KEY=i1:https://example.com/1.png\r\n",
        "IMAGE;VALUE=URI;DISPLAY=\"THUMBNAIL,BADGE,X-CUSTOM\";X-JMAP-KEY=i2:https://example.com/2.png\r\n",
        "IMAGE;VALUE=URI;DISPLAY=FULLSIZE;DISPLAY=BADGE;X-JMAP-KEY=i3:https://example.com/3.png\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let event = ical_to_event(input).expect("parse multi-display image");
    let links = event.links.as_ref().expect("links");
    assert_eq!(
        links["i1"]["display"],
        json!({"badge": true, "graphic": true})
    );
    assert_eq!(
        links["i2"]["display"],
        json!({"badge": true, "thumbnail": true})
    );
    assert_eq!(
        links["i3"]["display"],
        json!({"badge": true, "fullsize": true})
    );

    let exported = event_to_ical(&event);
    let unfolded = unfold(&exported);
    assert!(
        unfolded.contains(
            "IMAGE;VALUE=URI;DISPLAY=BADGE,GRAPHIC;FMTTYPE=image/png;X-JMAP-KEY=i1:https://example.com/1.png"
        ),
        "{unfolded}"
    );
    assert!(
        unfolded.contains(
            "IMAGE;VALUE=URI;DISPLAY=BADGE,THUMBNAIL;X-JMAP-KEY=i2:https://example.com/2.png"
        ),
        "{unfolded}"
    );
    assert!(
        unfolded.contains(
            "IMAGE;VALUE=URI;DISPLAY=BADGE,FULLSIZE;X-JMAP-KEY=i3:https://example.com/3.png"
        ),
        "{unfolded}"
    );

    let reparsed = ical_to_event(&exported).expect("reparse multi-display");
    assert_eq!(reparsed.links, event.links);
    assert_eq!(event_to_ical(&reparsed), exported);
}

#[test]
fn detached_occurrence_inline_attachments_read_and_write_round_trip() {
    let input = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Test//EN\r\n",
        "BEGIN:VTIMEZONE\r\n",
        "TZID:Europe/Berlin\r\n",
        "BEGIN:STANDARD\r\n",
        "DTSTART:19701025T030000\r\n",
        "TZOFFSETFROM:+0200\r\n",
        "TZOFFSETTO:+0100\r\n",
        "RRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\n",
        "END:STANDARD\r\n",
        "BEGIN:DAYLIGHT\r\n",
        "DTSTART:19700329T020000\r\n",
        "TZOFFSETFROM:+0100\r\n",
        "TZOFFSETTO:+0200\r\n",
        "RRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\n",
        "END:DAYLIGHT\r\n",
        "END:VTIMEZONE\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:series-att\r\n",
        "DTSTART;TZID=Europe/Berlin:20260115T100000\r\n",
        "DURATION:PT1H\r\n",
        "SUMMARY:Weekly Sync\r\n",
        "RRULE:FREQ=WEEKLY\r\n",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=master.txt;X-JMAP-KEY=m1:bWFzdGVy\r\n",
        "END:VEVENT\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:series-att\r\n",
        "RECURRENCE-ID:20260122T090000Z\r\n",
        "DTSTART;TZID=Europe/Berlin:20260122T100000\r\n",
        "DURATION:PT1H\r\n",
        "SUMMARY:Weekly Sync\r\n",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/plain;FILENAME=week2.txt;X-JMAP-KEY=o1:d2VlazI=\r\n",
        "ATTACH:https://files.example.com/ignored-uri.pdf\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let master = read_inline_attachments(input).expect("master attachments");
    assert_eq!(master.len(), 1);
    assert_eq!(master[0].filename.as_deref(), Some("master.txt"));
    assert_eq!(master[0].data, b"master");

    let by_occ = read_occurrence_inline_attachments(input, None).expect("occurrence attachments");
    assert_eq!(by_occ.len(), 1);
    let occ = by_occ
        .get("2026-01-22T10:00:00")
        .expect("UTC RECURRENCE-ID converts to Europe/Berlin local key");
    assert_eq!(occ.len(), 1);
    assert_eq!(occ[0].key.as_deref(), Some("o1"));
    assert_eq!(occ[0].filename.as_deref(), Some("week2.txt"));
    assert_eq!(occ[0].content_type.as_deref(), Some("text/plain"));
    assert_eq!(occ[0].data, b"week2");

    // Rendering with per-occurrence attachments promotes an attachment-only override
    // from bare RDATE to a detached VEVENT carrying its binary ATTACH.
    let mut event = ical_to_event(input).expect("parse series");
    event.recurrence_overrides = Some(
        [(
            "2026-01-22T10:00:00".to_owned(),
            json!({"links": {"o1": {"@type": "Link", "blobId": "B1", "title": "week2.txt"}}}),
        )]
        .into(),
    );
    let master_resolved = vec![
        ResolvedAttachment::new("m1", "master.txt", b"master".to_vec())
            .with_content_type("text/plain"),
    ];
    let occ_resolved = BTreeMap::from([(
        "2026-01-22T10:00:00".to_owned(),
        vec![
            ResolvedAttachment::new("o1", "week2.txt", b"week2".to_vec())
                .with_content_type("text/plain"),
        ],
    )]);

    let rendered = event_to_ical_with_all_attachments(&event, &master_resolved, &occ_resolved);
    assert!(!rendered.contains("RDATE"), "{rendered}");
    assert_eq!(rendered.matches("BEGIN:VEVENT").count(), 2, "{rendered}");

    let master_again = read_inline_attachments(&rendered).expect("master again");
    assert_eq!(master_again.len(), 1);
    assert_eq!(master_again[0].data, b"master");

    let occ_again = read_occurrence_inline_attachments(&rendered, Some("Europe/Berlin"))
        .expect("occurrence again");
    assert_eq!(occ_again.len(), 1);
    assert_eq!(occ_again["2026-01-22T10:00:00"][0].data, b"week2");
    assert_eq!(
        occ_again["2026-01-22T10:00:00"][0].filename.as_deref(),
        Some("week2.txt")
    );
}

#[test]
fn an_occurrence_with_no_file_of_the_series_has_its_own_component() {
    let mut event = ical_to_event(concat!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\n",
        "DTSTART:20260115T100000\r\nDURATION:PT1H\r\nRRULE:FREQ=DAILY\r\n",
        "END:VEVENT\r\nEND:VCALENDAR\r\n",
    ))
    .expect("parse series");
    let day = "2026-01-16T10:00:00".to_owned();
    event.recurrence_overrides = Some([(day.clone(), json!({"links/m1": null}))].into());
    let files = [ResolvedAttachment::new("m1", "a.txt", b"a".to_vec())];

    let without = BTreeMap::from([(day.clone(), Vec::new())]);
    let rendered = event_to_ical_with_all_attachments(&event, &files, &without);

    let detached = read_detached_inline_attachments(&rendered, None).expect("detached");
    assert_eq!(detached, BTreeMap::from([(day, Vec::new())]));
    assert_eq!(read_inline_attachments(&rendered).expect("series").len(), 1);
    let with_files = read_occurrence_inline_attachments(&rendered, None).expect("files");
    assert!(with_files.is_empty());
}

#[test]
fn strip_unmapped_time_zones_clears_series_and_override_unmapped_zones_and_prunes() {
    let custom_def = json!({
        "@type": "TimeZone",
        "tzId": "/custom/Valid",
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "1970-01-01T00:00:00",
            "offsetFrom": "+03:00",
            "offsetTo": "+03:00",
        }],
    });
    let orphan_def = json!({
        "@type": "TimeZone",
        "tzId": "/custom/Orphan",
        "standard": [{
            "@type": "TimeZoneRule",
            "start": "1970-01-01T00:00:00",
            "offsetFrom": "+04:00",
            "offsetTo": "+04:00",
        }],
    });

    // Case 1: series keeps a valid IANA zone; unmapped override becomes explicit null (floating),
    // while valid custom override keeps its definition and orphan definitions are pruned.
    let mut event = CalendarEvent::default();
    event.start = Some("2026-06-15T09:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.time_zones = Some(
        [
            ("/custom/Valid".to_owned(), custom_def.clone()),
            ("/custom/Orphan".to_owned(), orphan_def.clone()),
        ]
        .into(),
    );
    event.recurrence_overrides = Some(
        [
            (
                "2026-06-22T09:00:00".to_owned(),
                json!({"timeZone": "/custom/NoVTimezone", "title": "Moved"}),
            ),
            (
                "2026-06-29T09:00:00".to_owned(),
                json!({"timeZone": "/custom/Valid"}),
            ),
        ]
        .into(),
    );

    strip_unmapped_time_zones(&mut event);
    assert_eq!(event.time_zone.as_deref(), Some("Europe/Berlin"));
    let overrides = event.recurrence_overrides.as_ref().expect("overrides");
    assert_eq!(
        overrides["2026-06-22T09:00:00"],
        json!({"timeZone": null, "title": "Moved"})
    );
    assert_eq!(
        overrides["2026-06-29T09:00:00"],
        json!({"timeZone": "/custom/Valid"})
    );
    let zones = event.time_zones.as_ref().expect("kept custom zone");
    assert!(zones.contains_key("/custom/Valid"));
    assert!(!zones.contains_key("/custom/Orphan"));

    // Case 2: unmapped series zone becomes floating, and unmapped override removes timeZone key.
    let mut floating = CalendarEvent::default();
    floating.start = Some("2026-06-15T09:00:00".to_owned());
    floating.time_zone = Some("Unknown Custom Zone".to_owned());
    floating.time_zones = Some([("/custom/Orphan".to_owned(), orphan_def)].into());
    floating.recurrence_overrides = Some(
        [(
            "2026-06-22T09:00:00".to_owned(),
            json!({"timeZone": "/custom/Missing", "title": "Floating"}),
        )]
        .into(),
    );

    strip_unmapped_time_zones(&mut floating);
    assert_eq!(floating.time_zone, None);
    assert_eq!(floating.time_zones, None);
    assert_eq!(
        floating.recurrence_overrides.as_ref().unwrap()["2026-06-22T09:00:00"],
        json!({"title": "Floating"})
    );
}
