// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A generator of `VCALENDAR` texts for the cross-check.

use ::ical::tzdb;
use jmap_crosscheck::ical::civil_seconds;
use proptest::prelude::*;

const ZONES: [&str; 6] = [
    "Europe/Berlin",
    "America/New_York",
    "Asia/Kolkata",
    "Australia/Sydney",
    "Europe/London",
    "America/Sao_Paulo",
];
const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

/// How a generated `DTSTART` is stated.
#[derive(Clone, Copy, Debug)]
enum Clock {
    Floating,
    Utc,
    Zone(&'static str),
    Date,
}

fn clock() -> impl Strategy<Value = Clock> {
    prop_oneof![
        Just(Clock::Floating),
        Just(Clock::Utc),
        prop::sample::select(&ZONES[..]).prop_map(Clock::Zone),
        Just(Clock::Date),
    ]
}

fn rrule(date: bool) -> impl Strategy<Value = String> {
    let frequency = prop::sample::select(&["DAILY", "WEEKLY", "MONTHLY", "YEARLY"][..]);
    let end = prop_oneof![
        (1u32..20).prop_map(|count| format!(";COUNT={count}")),
        (2u32..12, 1u32..28).prop_map(move |(month, day)| if date {
            format!(";UNTIL=2027{month:02}{day:02}")
        } else {
            format!(";UNTIL=2027{month:02}{day:02}T120000Z")
        }),
        Just(String::new()),
    ];
    let by_day = prop::sample::subsequence(&WEEKDAYS[..], 0..3);
    let ordinal = prop::sample::select(&[1i32, 2, 3, 4, -1][..]);
    let month_day = prop::sample::select(&[1i32, 10, 15, 28, -1][..]);
    (frequency, 1u32..4, end, by_day, ordinal, month_day, 0u8..3).prop_map(
        |(frequency, interval, end, by_day, ordinal, month_day, variant)| {
            let parts = match (frequency, variant) {
                ("WEEKLY", 1 | 2) if !by_day.is_empty() => format!(";BYDAY={}", by_day.join(",")),
                ("MONTHLY", 1) => format!(";BYDAY={ordinal}{}", by_day.first().unwrap_or(&"MO")),
                ("MONTHLY", 2) => format!(";BYMONTHDAY={month_day}"),
                ("YEARLY", 1) => format!(
                    ";BYMONTH=3,9;BYDAY={ordinal}{}",
                    by_day.first().unwrap_or(&"SU")
                ),
                _ => String::new(),
            };
            format!("RRULE:FREQ={frequency};INTERVAL={interval}{parts}{end}")
        },
    )
}

/// A generated `VCALENDAR` with one `VEVENT`: a start on one of four clocks
/// (a zoned one with or without its `VTIMEZONE`), a length, the closed
/// vocabularies, keywords and, half the time, an `RRULE`.
pub fn arb_vcalendar() -> impl Strategy<Value = String> {
    let start = (
        1u32..13,
        1u32..29,
        0u32..24,
        prop::sample::select(&[0u32, 15, 30, 45][..]),
    );
    let fields = (
        prop::sample::select(&["CONFIRMED", "TENTATIVE", "CANCELLED"][..]),
        prop::sample::select(&["OPAQUE", "TRANSPARENT"][..]),
        prop::sample::select(&["PUBLIC", "PRIVATE", "CONFIDENTIAL"][..]),
        0u32..10,
        prop::sample::subsequence(&["Work", "Home", "Travel"][..], 0..3),
    );
    let flags = (any::<bool>(), any::<bool>());
    (
        clock(),
        start,
        1u32..180,
        fields,
        flags,
        "[A-Za-z][A-Za-z ]{0,20}",
    )
        .prop_flat_map(|(clock, start, length, fields, (recurs, defined), title)| {
            let date = matches!(clock, Clock::Date);
            let rule = if recurs {
                rrule(date).prop_map(Some).boxed()
            } else {
                Just(None).boxed()
            };
            (Just((clock, start, length, fields, defined, title)), rule)
        })
        .prop_map(
            |((clock, (month, day, hour, minute), length, fields, defined, title), rule)| {
                let (status, transparency, class, priority, keywords) = fields;
                let stamp = format!("2026{month:02}{day:02}T{hour:02}{minute:02}00");
                let (dtstart, duration) = match clock {
                    Clock::Floating => (format!("DTSTART:{stamp}"), format!("PT{length}M")),
                    Clock::Utc => (format!("DTSTART:{stamp}Z"), format!("PT{length}M")),
                    Clock::Zone(zone) => (
                        format!("DTSTART;TZID={zone}:{stamp}"),
                        format!("PT{length}M"),
                    ),
                    Clock::Date => (
                        format!("DTSTART;VALUE=DATE:2026{month:02}{day:02}"),
                        format!("P{}D", length % 3 + 1),
                    ),
                };
                let mut lines = vec![
                    "BEGIN:VCALENDAR".to_owned(),
                    "VERSION:2.0".to_owned(),
                    "PRODID:-//crosscheck//generated//EN".to_owned(),
                ];
                if let (Clock::Zone(zone), true) = (clock, defined) {
                    let anchor = civil_seconds(&format!("2026-{month:02}-{day:02}")).unwrap_or(0);
                    let vtimezone =
                        tzdb::vtimezone(zone, anchor).expect("the database knows the zone");
                    lines.extend(vtimezone.to_string().lines().map(str::to_owned));
                }
                lines.extend([
                    "BEGIN:VEVENT".to_owned(),
                    "UID:generated@example.com".to_owned(),
                    "DTSTAMP:20260101T000000Z".to_owned(),
                    dtstart,
                    format!("DURATION:{duration}"),
                    format!("SUMMARY:{}", title.trim()),
                    format!("STATUS:{status}"),
                    format!("TRANSP:{transparency}"),
                    format!("CLASS:{class}"),
                    format!("PRIORITY:{priority}"),
                ]);
                if !keywords.is_empty() {
                    lines.push(format!("CATEGORIES:{}", keywords.join(",")));
                }
                lines.extend(rule);
                lines.extend(["END:VEVENT".to_owned(), "END:VCALENDAR".to_owned()]);
                lines.join("\r\n") + "\r\n"
            },
        )
}
