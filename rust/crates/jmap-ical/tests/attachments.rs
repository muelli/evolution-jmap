// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Binary inline `ATTACH` reading and writing tests for `jmap-ical`.

use std::collections::BTreeMap;

use jmap_ical::{
    DEFAULT_FILENAME, InlineAttachment, ResolvedAttachment, event_to_ical_with_attachments,
    ical_to_event, read_inline_attachments, sanitize_filename,
};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

fn minimal_event() -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.id = Some("E1".into());
    event.uid = Some("uid-1".into());
    event.title = Some("Design review".into());
    event.start = Some("2026-12-10T10:00:00".into());
    event.duration = Some("PT1H".into());
    event
}

fn inline_attachment(
    key: &str,
    filename: &str,
    content_type: &str,
    data: Vec<u8>,
) -> InlineAttachment {
    let mut attachment = InlineAttachment::new(data);
    attachment.key = Some(key.to_owned());
    attachment.filename = Some(filename.to_owned());
    attachment.content_type = Some(content_type.to_owned());
    attachment
}

#[test]
fn binary_and_utf8_inline_attachments_round_trip_without_corruption() {
    let mut event = minimal_event();
    event.links = Some(BTreeMap::from([(
        "u1".to_owned(),
        json!({
            "@type": "Link",
            "href": "https://example.com/spec.pdf",
            "contentType": "application/pdf",
            "size": 99
        }),
    )]));

    let binary_bytes: Vec<u8> = vec![0x25, 0x50, 0x44, 0x46, 0x00, 0x80, 0xff, 0xfe, 0x0a];
    let text_bytes: Vec<u8> = b"line1\\n,;\r\nhttps://example.com/\n".to_vec();
    let empty_bytes: Vec<u8> = Vec::new();

    let rendered = event_to_ical_with_attachments(
        &event,
        &[
            ResolvedAttachment::new("a1", "slides.pdf", binary_bytes.clone())
                .with_content_type("application/pdf"),
            ResolvedAttachment::new("a2", "notes with spaces.txt", text_bytes.clone())
                .with_content_type("text/plain"),
            ResolvedAttachment::new("a3", "empty.bin", empty_bytes.clone())
                .with_content_type("application/octet-stream"),
        ],
    );

    let unfolded = rendered.replace("\r\n ", "");
    assert!(unfolded.contains("ENCODING=BASE64"));
    assert!(unfolded.contains("VALUE=BINARY"));
    assert!(unfolded.contains("https://example.com/spec.pdf"));

    // Plain URI link stays in event.links; binary attachments do not leak into event.links.
    let parsed_event = ical_to_event(&rendered).expect("valid iCalendar");
    let links = parsed_event.links.expect("URI link preserved");
    assert_eq!(links.len(), 1);
    assert_eq!(links["u1"]["href"], "https://example.com/spec.pdf");

    // Inline binary attachments decode back byte-for-byte with metadata intact.
    let attachments = read_inline_attachments(&rendered).expect("inline attachments parse");
    assert_eq!(
        attachments,
        vec![
            inline_attachment("a1", "slides.pdf", "application/pdf", binary_bytes),
            inline_attachment("a2", "notes with spaces.txt", "text/plain", text_bytes),
            inline_attachment("a3", "empty.bin", "application/octet-stream", empty_bytes),
        ]
    );
}

#[test]
fn link_with_both_blob_id_and_href_is_emitted_once_when_resolved() {
    let mut event = minimal_event();
    event.links = Some(BTreeMap::from([(
        "a1".to_owned(),
        json!({
            "@type": "Link",
            "blobId": "B1",
            "href": "https://example.com/fallback.pdf",
            "contentType": "application/pdf",
            "title": "fallback.pdf",
            "rel": "enclosure"
        }),
    )]));

    let rendered = event_to_ical_with_attachments(
        &event,
        &[
            ResolvedAttachment::new("a1", "fallback.pdf", b"%PDF-".to_vec())
                .with_content_type("application/pdf"),
        ],
    );

    assert!(
        !rendered.contains("https://example.com/fallback.pdf"),
        "resolved blobId link must not duplicate its href fallback: {rendered}"
    );
    let attachments = read_inline_attachments(&rendered).expect("inline attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].data, b"%PDF-");
}

#[test]
fn binary_attach_holding_a_utf8_url_is_not_misread_as_a_uri_link() {
    let ical = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:u1\r\n",
        "DTSTART:20261210T100000Z\r\n",
        "SUMMARY:URL in file\r\n",
        // Base64 of "https://example.com/secret"
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=link.txt:aHR0cHM6Ly9leGFtcGxlLmNvbS9zZWNyZXQ=\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let event = ical_to_event(ical).expect("valid iCalendar");
    assert!(
        event.links.is_none(),
        "binary attachment whose bytes are a URL must not become an href link: {:?}",
        event.links
    );

    let attachments = read_inline_attachments(ical).expect("inline attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].filename.as_deref(), Some("link.txt"));
    assert_eq!(attachments[0].data, b"https://example.com/secret");
}

#[test]
fn x_apple_filename_is_read_as_fallback_and_path_traversal_is_sanitized() {
    let ical = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//test//EN\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:u2\r\n",
        "DTSTART:20261210T100000Z\r\n",
        "SUMMARY:Apple invite\r\n",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/plain;X-APPLE-FILENAME=agenda.txt:SGVsbG8=\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let attachments = read_inline_attachments(ical).expect("inline attachments");
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].filename.as_deref(), Some("agenda.txt"));
    assert_eq!(attachments[0].content_type.as_deref(), Some("text/plain"));
    assert_eq!(attachments[0].data, b"Hello");

    let rendered = event_to_ical_with_attachments(
        &minimal_event(),
        &[
            ResolvedAttachment::new("a1", "../../etc/passwd\r\nX-INJECT:1", b"Hello".to_vec())
                .with_content_type("text/plain; charset=utf-8"),
        ],
    );
    assert!(!rendered.contains("\r\nX-INJECT"));
    assert!(!rendered.contains(".."));
    assert!(!rendered.contains("FMTTYPE="));
    let back = read_inline_attachments(&rendered).expect("re-parse");
    assert_eq!(back[0].filename.as_deref(), Some("passwdX-INJECT:1"));
}

#[test]
fn large_folded_binary_attachment_round_trips_and_respects_75_octet_folding() {
    let payload: Vec<u8> = (0u8..=255).cycle().take(4096).collect();
    let rendered = event_to_ical_with_attachments(
        &minimal_event(),
        &[ResolvedAttachment::new("big", "blob.bin", payload.clone())
            .with_content_type("application/octet-stream")],
    );

    for line in rendered.split("\r\n") {
        assert!(
            line.len() <= 75,
            "line exceeds 75 octets ({} bytes): {line:?}",
            line.len()
        );
    }

    let back = read_inline_attachments(&rendered).expect("parse folded binary");
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].data, payload);
}

#[test]
fn a_title_that_differs_from_the_filename_round_trips() {
    let mut file = ResolvedAttachment::new("a2", "scan (a2).pdf", b"%PDF-".to_vec());
    file.title = Some("scan.pdf".to_owned());
    let rendered = event_to_ical_with_attachments(&minimal_event(), &[file]);

    let back = read_inline_attachments(&rendered).expect("inline attachments");
    assert_eq!(back[0].filename.as_deref(), Some("scan (a2).pdf"));
    assert_eq!(back[0].title.as_deref(), Some("scan.pdf"));
    assert_eq!(back[0].effective_filename(), "scan.pdf");
}

#[test]
fn a_filename_keeps_only_its_last_part_and_never_names_a_directory() {
    for (raw, safe) in [
        ("C:\\Users\\a\\report.pdf", "report.pdf"),
        ("dir/sub\\scan.pdf", "scan.pdf"),
        ("  notes.txt \t", "notes.txt"),
        ("..", DEFAULT_FILENAME),
        ("a/..", DEFAULT_FILENAME),
        (".", DEFAULT_FILENAME),
        ("", DEFAULT_FILENAME),
        ("   ", DEFAULT_FILENAME),
        ("folder/", DEFAULT_FILENAME),
        (". \u{7}.", ". ."),
        ("\u{0}..\u{1f}", DEFAULT_FILENAME),
    ] {
        assert_eq!(sanitize_filename(raw), safe, "{raw:?}");
    }
}
