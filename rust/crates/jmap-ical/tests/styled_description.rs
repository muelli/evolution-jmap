// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Round-trip and import tests for styled descriptions (`X-ALT-DESC`,
//! RFC 9073 `STYLED-DESCRIPTION`, and RFC 8984 `descriptionContentType`).

use jmap_ical::{description_content_type, event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

fn unfolded(ics: &str) -> String {
    ics.replace("\r\n ", "").replace("\r\n\t", "")
}

#[test]
fn x_alt_desc_html_imports_and_round_trips() {
    let html = "<p>Discussion of <b>schema</b>, <i>cache</i>; and &amp; logs.</p>";
    let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Test//EN\r\n\
BEGIN:VEVENT\r\n\
UID:html-desc-1\r\n\
DTSTART:20260904T210000Z\r\n\
DURATION:PT45M\r\n\
SUMMARY:Engineering Sync\r\n\
DESCRIPTION:Plain fallback text.\r\n\
X-ALT-DESC;FMTTYPE=text/html:<p>Discussion of <b>schema</b>\\, <i>cache</i>\\; and &amp\\; logs.</p>\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("parse event with X-ALT-DESC");
    assert_eq!(event.description.as_deref(), Some(html));
    assert_eq!(
        event.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );

    let out = event_to_ical(&event);
    let flat = unfolded(&out);
    assert!(
        flat.contains("DESCRIPTION:<p>Discussion of <b>schema</b>"),
        "expected DESCRIPTION line on export:\n{out}"
    );
    assert!(
        flat.contains("X-ALT-DESC;FMTTYPE=text/html:<p>Discussion of <b>schema</b>"),
        "expected X-ALT-DESC line on export:\n{out}"
    );

    let back = ical_to_event(&out).expect("re-parse exported HTML event");
    assert_eq!(back.description.as_deref(), Some(html));
    assert_eq!(
        back.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );
    assert_eq!(
        event_to_ical(&back),
        out,
        "second round trip must be stable"
    );
}

#[test]
fn styled_description_value_text_imports_and_beats_x_alt_desc() {
    let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Test//EN\r\n\
BEGIN:VEVENT\r\n\
UID:styled-desc-1\r\n\
DTSTART:20260904T210000Z\r\n\
DURATION:PT30M\r\n\
SUMMARY:Design Review\r\n\
DESCRIPTION:Plain fallback\r\n\
X-ALT-DESC;FMTTYPE=text/html:<p>Legacy HTML</p>\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<p>Canonical <b>RFC 9073</b> HTML</p>\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let event = ical_to_event(ics).expect("parse event with STYLED-DESCRIPTION");
    assert_eq!(
        event.description.as_deref(),
        Some("<p>Canonical <b>RFC 9073</b> HTML</p>")
    );
    assert_eq!(
        event.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );

    let md_ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
PRODID:-//Test//EN\r\n\
BEGIN:VEVENT\r\n\
UID:styled-desc-md\r\n\
DTSTART:20260904T210000Z\r\n\
DURATION:PT30M\r\n\
SUMMARY:Markdown Notes\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=TEXT/MARKDOWN:# Agenda\\n\\n- First item\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let md_event = ical_to_event(md_ics).expect("parse markdown STYLED-DESCRIPTION");
    assert_eq!(
        md_event.description.as_deref(),
        Some("# Agenda\n\n- First item")
    );
    assert_eq!(
        md_event.extra.get("descriptionContentType"),
        Some(&json!("text/markdown"))
    );
}

#[test]
fn styled_description_uri_binary_derived_and_plain_follow_rfc_9073() {
    // RFC 9073 §6.5 default VALUE for STYLED-DESCRIPTION is URI.
    let default_uri = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:styled-uri-default\r\n\
DTSTART:20260904T210000Z\r\n\
DESCRIPTION:Fallback plain text\r\n\
STYLED-DESCRIPTION;FMTTYPE=text/html:https://example.com/agenda.html\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let ev = ical_to_event(default_uri).unwrap();
    assert_eq!(ev.description.as_deref(), Some("Fallback plain text"));
    assert!(!ev.extra.contains_key("descriptionContentType"));

    // Explicit VALUE=URI and VALUE=BINARY are not inline text descriptions.
    let explicit_uri_and_bin = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:styled-uri-bin\r\n\
DTSTART:20260904T210000Z\r\n\
DESCRIPTION:Fallback plain text\r\n\
STYLED-DESCRIPTION;VALUE=URI;FMTTYPE=text/html:https://example.com/agenda.html\r\n\
STYLED-DESCRIPTION;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/html:PHA+aGk8L3A+\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let ev = ical_to_event(explicit_uri_and_bin).unwrap();
    assert_eq!(ev.description.as_deref(), Some("Fallback plain text"));
    assert!(!ev.extra.contains_key("descriptionContentType"));

    // Non-derived STYLED-DESCRIPTION beats DERIVED=TRUE.
    let derived_first = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:styled-derived\r\n\
DTSTART:20260904T210000Z\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;DERIVED=TRUE;FMTTYPE=text/html:<p>Derived</p>\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<p>Authoritative</p>\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let ev = ical_to_event(derived_first).unwrap();
    assert_eq!(ev.description.as_deref(), Some("<p>Authoritative</p>"));
    assert_eq!(
        ev.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );

    // STYLED-DESCRIPTION with text/plain alone reads as plain text without content type.
    let plain_styled_only = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:styled-plain-only\r\n\
DTSTART:20260904T210000Z\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/plain:Plain styled body\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";
    let ev = ical_to_event(plain_styled_only).unwrap();
    assert_eq!(ev.description.as_deref(), Some("Plain styled body"));
    assert!(!ev.extra.contains_key("descriptionContentType"));
}

#[test]
fn invalid_or_non_text_fmttype_is_ignored_without_dropping_description() {
    let ics = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:invalid-fmttype\r\n\
DTSTART:20260904T210000Z\r\n\
DESCRIPTION:Plain notes\r\n\
X-ALT-DESC;FMTTYPE=application/pdf:not text\r\n\
X-ALT-DESC:<p>Missing fmttype</p>\r\n\
X-ALT-DESC;VALUE=URI;FMTTYPE=text/html:https://example.com/nope.html\r\n\
X-ALT-DESC;FMTTYPE=text/html:\r\n\
STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=image/png:not text\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

    let ev = ical_to_event(ics).unwrap();
    assert_eq!(ev.description.as_deref(), Some("Plain notes"));
    assert!(!ev.extra.contains_key("descriptionContentType"));
}

#[test]
fn export_handles_plain_html_parameterized_invalid_and_empty_descriptions() {
    let base = || {
        let mut ev = CalendarEvent::default();
        ev.id = Some("desc-export".into());
        ev.start = Some("2026-09-04T21:00:00".to_owned());
        ev.time_zone = Some("Etc/UTC".to_owned());
        ev
    };

    // Plain text (omitted, text/plain, uppercase, or utf-8 charset) emits no X-ALT-DESC.
    for ct in [
        None,
        Some("text/plain"),
        Some("TEXT/PLAIN"),
        Some("text/plain; charset=utf-8"),
    ] {
        let mut ev = base();
        ev.description = Some("Plain notes".to_owned());
        if let Some(ct) = ct {
            ev.extra
                .insert("descriptionContentType".to_owned(), json!(ct));
        }
        let out = event_to_ical(&ev);
        assert!(out.contains("DESCRIPTION:Plain notes\r\n"));
        assert!(
            !out.contains("X-ALT-DESC"),
            "unexpected X-ALT-DESC for {ct:?}:\n{out}"
        );
    }

    // HTML with optional RFC 8984 utf-8 charset parameter emits bare FMTTYPE=text/html.
    for ct in [
        "text/html",
        "TEXT/HTML",
        "text/html; charset=utf-8",
        "text/html; charset=\"UTF-8\"",
    ] {
        let mut ev = base();
        ev.description = Some("<p>Rich</p>".to_owned());
        ev.extra
            .insert("descriptionContentType".to_owned(), json!(ct));
        let out = event_to_ical(&ev);
        assert!(out.contains("DESCRIPTION:<p>Rich</p>\r\n"));
        assert!(
            out.contains("X-ALT-DESC;FMTTYPE=text/html:<p>Rich</p>\r\n"),
            "missing X-ALT-DESC for {ct}:\n{out}"
        );
    }

    // Invalid types, non-text types, non-UTF-8 charsets, and injection attempts do not emit X-ALT-DESC.
    for bad in [
        "application/pdf",
        "text/html; charset=iso-8859-1",
        "text/html\r\nX-EVIL:1",
        "text/",
        "not-a-media-type",
    ] {
        let mut ev = base();
        ev.description = Some("Body".to_owned());
        ev.extra
            .insert("descriptionContentType".to_owned(), json!(bad));
        let out = event_to_ical(&ev);
        assert!(out.contains("DESCRIPTION:Body\r\n"));
        assert!(
            !out.contains("X-ALT-DESC"),
            "must not emit X-ALT-DESC for {bad:?}:\n{out}"
        );
        assert!(
            !out.contains("X-EVIL"),
            "must not inject lines for {bad:?}:\n{out}"
        );
    }

    // Empty or absent description emits neither DESCRIPTION nor X-ALT-DESC.
    for desc in [None, Some("")] {
        let mut ev = base();
        ev.description = desc.map(str::to_owned);
        ev.extra
            .insert("descriptionContentType".to_owned(), json!("text/html"));
        let out = event_to_ical(&ev);
        assert!(!out.contains("DESCRIPTION:"));
        assert!(!out.contains("X-ALT-DESC"));
    }
}

#[test]
fn html_description_with_special_chars_utf8_and_folding_round_trips() {
    let html = "<div style=\"color:red; font-weight:bold\">\n\
        <p>Übung: café, 日本語, item 1, item 2; path C:\\docs\\notes.html</p>\n\
        <p>Long paragraph to force RFC 5545 line folding well past seventy-five octets across UTF-8 boundaries.</p>\n\
        </div>";
    let mut ev = CalendarEvent::default();
    ev.id = Some("html-complex".into());
    ev.start = Some("2026-09-04T21:00:00".to_owned());
    ev.time_zone = Some("Etc/UTC".to_owned());
    ev.description = Some(html.to_owned());
    ev.extra
        .insert("descriptionContentType".to_owned(), json!("text/html"));

    let out = event_to_ical(&ev);
    let back = ical_to_event(&out).expect("round trip complex HTML description");
    assert_eq!(back.description.as_deref(), Some(html));
    assert_eq!(
        back.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );
    assert_eq!(event_to_ical(&back), out);
}

#[test]
fn description_content_type_helper_normalizes_and_filters() {
    let with_ct = |ct: Option<&str>| {
        let mut ev = CalendarEvent::default();
        if let Some(ct) = ct {
            ev.extra
                .insert("descriptionContentType".to_owned(), json!(ct));
        }
        description_content_type(&ev)
    };

    assert_eq!(with_ct(None), None);
    assert_eq!(with_ct(Some("text/plain")), None);
    assert_eq!(with_ct(Some("TEXT/PLAIN")), None);
    assert_eq!(with_ct(Some("text/plain; charset=utf-8")), None);
    assert_eq!(with_ct(Some("text/html")).as_deref(), Some("text/html"));
    assert_eq!(with_ct(Some("TEXT/HTML")).as_deref(), Some("text/html"));
    assert_eq!(
        with_ct(Some("text/html; charset=UTF-8")).as_deref(),
        Some("text/html")
    );
    assert_eq!(
        with_ct(Some("text/markdown")).as_deref(),
        Some("text/markdown")
    );
    assert_eq!(with_ct(Some("application/pdf")), None);
    assert_eq!(with_ct(Some("text/html; charset=iso-8859-1")), None);
    assert_eq!(with_ct(Some("text/html; badparam")), None);
}

/// libical writes an `X-` line without the escape of `;` and `,`.
#[test]
fn an_html_description_keeps_a_semicolon_without_an_escape() {
    let html = "<p style=\"color:red;font-weight:bold;\">Fish &amp; chips, a &lt; b;; c;</p>";
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
         DTSTART:20260904T210000Z\r\nX-ALT-DESC;FMTTYPE=text/html:{html}\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let event = ical_to_event(&ics).unwrap();
    assert_eq!(event.description.as_deref(), Some(html));
}

#[test]
fn an_html_description_starting_with_a_semicolon_keeps_it() {
    for html in [
        ";<p>Agenda</p>",
        ";;<p>Agenda</p>",
        ";",
        ";;;",
        ";<p>a;b</p>;",
    ] {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
             DTSTART:20260904T210000Z\r\nDESCRIPTION:plain\r\n\
             X-ALT-DESC;FMTTYPE=text/html:{html}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event = ical_to_event(&ics).unwrap();
        assert_eq!(
            event.description.as_deref(),
            Some(html),
            "X-ALT-DESC lost leading semicolon for {html:?}"
        );
        assert_eq!(
            event.extra.get("descriptionContentType"),
            Some(&json!("text/html")),
            "descriptionContentType lost for {html:?}"
        );

        let exported = event_to_ical(&event);
        let reparsed = ical_to_event(&exported).unwrap();
        assert_eq!(reparsed.description.as_deref(), Some(html));
        assert_eq!(event_to_ical(&reparsed), exported);
    }

    // Folded right after the colon and combined with a trailing parameter backslash.
    let folded_ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:u\r\nDTSTART:20260904T210000Z\r\n\
         X-ALT-DESC;X-NOTE=\"a\\\";FMTTYPE=text/html:\r\n ;<p>Folded</p>\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n";
    let event = ical_to_event(folded_ics).unwrap();
    assert_eq!(event.description.as_deref(), Some(";<p>Folded</p>"));
    assert_eq!(
        event.extra.get("descriptionContentType"),
        Some(&json!("text/html"))
    );
}

#[test]
fn a_styled_description_starting_with_a_semicolon_keeps_it() {
    for html in [";<p>Agenda</p>", ";;<p>Agenda</p>", ";"] {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:u\r\n\
             DTSTART:20260904T210000Z\r\n\
             STYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:{html}\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let event = ical_to_event(&ics).unwrap();
        assert_eq!(
            event.description.as_deref(),
            Some(html),
            "STYLED-DESCRIPTION lost leading semicolon for {html:?}"
        );
        assert_eq!(
            event.extra.get("descriptionContentType"),
            Some(&json!("text/html")),
            "descriptionContentType lost for {html:?}"
        );
    }
}
