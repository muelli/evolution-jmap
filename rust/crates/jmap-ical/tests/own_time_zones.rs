// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The IANA name for a time zone that the text defines itself (JSCalendar 2.0 permits no other).

use jmap_ical::{ical_to_event, ical_to_event_preferring_zones, ical_to_event_with_iana_zones};

/// A `VTIMEZONE` with the rules `standard` and `daylight`: offset before, offset after, rule.
fn zone(tzid: &str, standard: [&str; 3], daylight: Option<[&str; 3]>) -> String {
    let part = |name: &str, [from, to, rule]: [&str; 3]| {
        let rule = match rule {
            "" => String::new(),
            rule => format!("RRULE:FREQ=YEARLY;{rule}\r\n"),
        };
        format!(
            "BEGIN:{name}\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:{from}\r\n\
             TZOFFSETTO:{to}\r\n{rule}END:{name}\r\n"
        )
    };
    let daylight = daylight.map_or_else(String::new, |rule| part("DAYLIGHT", rule));
    let standard = part("STANDARD", standard);
    format!("BEGIN:VTIMEZONE\r\nTZID:{tzid}\r\n{standard}{daylight}END:VTIMEZONE\r\n")
}

fn event(zones: &str, tzid: &str, more: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{zones}BEGIN:VEVENT\r\nUID:e\r\n\
         DTSTART;TZID=\"{tzid}\":20270115T090000\r\nDURATION:PT1H\r\n{more}END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

const EUROPE: ([&str; 3], Option<[&str; 3]>) = (
    ["+0200", "+0100", "BYDAY=-1SU;BYMONTH=10"],
    Some(["+0100", "+0200", "BYDAY=-1SU;BYMONTH=3"]),
);
const DAILY: &str = "RRULE:FREQ=DAILY\r\n";

fn zone_of_america(tzid: &str) -> String {
    let daylight = ["-0500", "-0400", "BYDAY=2SU;BYMONTH=3"];
    zone(
        tzid,
        ["-0400", "-0500", "BYDAY=1SU;BYMONTH=11"],
        Some(daylight),
    )
}

/// The time zone of the event, and whether the event defines a time zone.
fn named(text: &str) -> (Option<String>, bool) {
    let event = ical_to_event_with_iana_zones(text).unwrap();
    (event.time_zone, event.time_zones.is_some())
}

#[test]
fn an_own_time_zone_gets_the_name_of_an_equal_one() {
    let names = [
        "Customized Time Zone",
        "/example.com/Office",
        // It looks like an IANA name.
        "Office",
    ];
    let america = (
        ["-0400", "-0500", "BYDAY=1SU;BYMONTH=11"],
        Some(["-0500", "-0400", "BYDAY=2SU;BYMONTH=3"]),
    );
    let india = (["+0530", "+0530", ""], None);
    let cases = [
        (EUROPE, "Europe/Budapest"),
        (america, "America/New_York"),
        (india, "Asia/Kolkata"),
    ];
    for tzid in names {
        for ((standard, daylight), expected) in cases {
            for repeats in ["", DAILY] {
                let text = event(&zone(tzid, standard, daylight), tzid, repeats);
                let expected = (Some(expected.to_owned()), false);
                assert_eq!(named(&text), expected, "{tzid} {repeats:?}");
            }
        }
    }
}

/// Some programs write `EST` for the time of New York, also in summer. The zone of that name has no
/// summer time.
#[test]
fn an_old_name_stays_only_if_its_definition_agrees() {
    let america = zone_of_america;
    let eastern = |tzid: &str| zone(tzid, ["-0500", "-0500", ""], None);
    for (zones, tzid, expected) in [
        (america("EST"), "EST", "America/New_York"),
        (eastern("EST"), "EST", "EST"),
        (america("US/Eastern"), "US/Eastern", "US/Eastern"),
        (String::new(), "EST", "EST"),
        // For a current name, only the name counts.
        (america("Europe/Berlin"), "Europe/Berlin", "Europe/Berlin"),
    ] {
        // In 2005, the definition is wrong for some weeks, because it has only the rules of today.
        for (day, repeats) in [
            ("20270115", ""),
            ("20270715", ""),
            ("20270715", DAILY),
            ("20050715", DAILY),
        ] {
            let text = event(&zones, tzid, repeats).replace("20270115", day);
            let expected = (Some(expected.to_owned()), false);
            assert_eq!(named(&text), expected, "{day} {repeats:?} {zones}");
        }
    }
}

/// Some programs define only the part of the year of the event. On Fedora, `Europe/Stockholm` is an
/// old name too.
#[test]
fn a_name_with_a_region_stays_with_an_incomplete_definition() {
    let regions = [
        ("US/Eastern", "-0500"),
        ("Asia/Calcutta", "+0200"),
        ("Europe/Stockholm", "+0100"),
    ];
    for (tzid, winter) in regions {
        for repeats in ["", DAILY] {
            let text = event(&zone(tzid, [winter, winter, ""], None), tzid, repeats);
            let expected = (Some(tzid.to_owned()), false);
            assert_eq!(named(&text), expected, "{repeats:?}");
        }
    }
}

/// The clocks change on a different day than in each IANA time zone.
#[test]
fn a_time_zone_with_no_equal_one_has_the_offset_of_the_event() {
    let (standard, _) = EUROPE;
    let daylight = Some(["+0100", "+0200", "BYDAY=2SU;BYMONTH=6"]);
    let zones = zone("Office", standard, daylight);
    let (name, is_defined) = named(&event(&zones, "Office", ""));
    let name = name.unwrap();
    assert_ne!(name, "Office");
    assert!(!is_defined);
    let start = "2027-01-15T09:00:00"
        .parse::<jiff::civil::DateTime>()
        .unwrap();
    let offset = start.in_tz(&name).unwrap().offset().seconds();
    assert_eq!(offset, 3600, "{name}");

    // For a series, some of the occurrences would move.
    let text = event(&zones, "Office", DAILY);
    assert_eq!(named(&text), (Some("Office".to_owned()), false));
}

#[test]
fn a_time_zone_with_an_offset_of_no_other_stays() {
    let zones = zone("/example.com/Odd", ["+0123", "+0123", ""], None);
    let text = event(&zones, "/example.com/Odd", "");
    assert_eq!(
        ical_to_event_with_iana_zones(&text).unwrap(),
        ical_to_event(&text).unwrap()
    );
}

#[test]
fn an_occurrence_gets_the_name_of_an_equal_time_zone() {
    let (standard, daylight) = EUROPE;
    let zones = zone("/example.com/Office", standard, daylight);
    let text = event(&zones, "UTC", DAILY).replace(
        "END:VCALENDAR",
        "BEGIN:VEVENT\r\nUID:e\r\nRECURRENCE-ID:20270116T090000Z\r\n\
         DTSTART;TZID=\"/example.com/Office\":20270116T110000\r\nDURATION:PT1H\r\nEND:VEVENT\r\n\
         END:VCALENDAR",
    );
    let event = ical_to_event_with_iana_zones(&text).unwrap();
    assert_eq!(event.time_zones, None);
    let overrides = event.recurrence_overrides.unwrap();
    let occurrence = overrides.values().next().unwrap();
    assert_eq!(occurrence["timeZone"], "Europe/Budapest", "{overrides:?}");
}

#[test]
fn a_named_time_zone_and_a_time_with_no_definition_stay() {
    for tzid in [
        "Europe/Berlin",
        "W. Europe Standard Time",
        "Etc/UTC",
        "/example.com/None",
    ] {
        let text = event("", tzid, "");
        assert_eq!(
            ical_to_event_with_iana_zones(&text).unwrap(),
            ical_to_event(&text).unwrap()
        );
    }
}

/// The clocks change one day before those of Europe, in the same week.
#[test]
fn a_clock_change_on_a_different_day_of_the_week_is_a_difference() {
    let (standard, _) = EUROPE;
    let daylight = Some(["+0100", "+0200", "BYDAY=-1SA;BYMONTH=3"]);
    let text = event(&zone("Office", standard, daylight), "Office", DAILY);
    assert_eq!(named(&text), (Some("Office".to_owned()), false));
}

/// The time 02:30 does not exist on one day of the year, and occurs two times on another one.
#[test]
fn a_time_at_the_clock_change_has_an_equal_time_zone() {
    let (standard, daylight) = EUROPE;
    // The rules of the document give the change to summer time at 02:00 and back at 03:00.
    let zones = zone("Office", standard, daylight).replace(
        "BEGIN:STANDARD\r\nDTSTART:16010101T020000",
        "BEGIN:STANDARD\r\nDTSTART:16010101T030000",
    );
    let text = event(&zones, "Office", DAILY).replace("T090000", "T023000");
    assert_eq!(named(&text), (Some("Europe/Budapest".to_owned()), false));
}

#[test]
fn a_known_name_stays_beside_a_different_definition() {
    let zones = zone("Europe/Berlin", ["+0900", "+0900", ""], None);
    let text = event(&zones, "Europe/Berlin", "");
    assert_eq!(named(&text), (Some("Europe/Berlin".to_owned()), false));
}

/// Havana had the offsets of New York from 2013 to 2025, and Cairo had no summer time then.
#[test]
fn a_series_that_began_long_ago_gets_a_zone_that_is_still_equal() {
    let york = zone(
        "Office",
        ["-0400", "-0500", "BYDAY=1SU;BYMONTH=11"],
        Some(["-0500", "-0400", "BYDAY=2SU;BYMONTH=3"]),
    );
    let two_hours = zone("Office", ["+0200", "+0200", ""], None);
    for (zones, expected) in [
        (york, "America/New_York"),
        (two_hours, "Europe/Kaliningrad"),
    ] {
        let text = event(&zones, "Office", DAILY).replace("20270115T", "20160115T");
        assert_eq!(named(&text), (Some(expected.to_owned()), false));
    }
}

/// The rules of today do not count for a series that is over.
#[test]
fn a_series_that_ended_gets_the_zone_of_its_time() {
    let standard = ["+0400", "+0300", "BYDAY=-1SU;BYMONTH=10"];
    let daylight = Some(["+0300", "+0400", "BYDAY=-1SU;BYMONTH=3"]);
    let zones = zone("Office", standard, daylight);
    for (until, is_named) in [(";UNTIL=20091201T000000Z", true), ("", false)] {
        let rule = format!("RRULE:FREQ=DAILY{until}\r\n");
        let text = event(&zones, "Office", &rule).replace("20270115T", "20080115T");
        let (name, _) = named(&text);
        assert_eq!(name.as_deref() != Some("Office"), is_named, "{name:?}");
    }
}

/// Older zoneinfo files also have the rules of New York for Havana today.
#[test]
fn new_york_comes_before_havana() {
    let york = zone(
        "Office",
        ["-0400", "-0500", "BYDAY=1SU;BYMONTH=11"],
        Some(["-0500", "-0400", "BYDAY=2SU;BYMONTH=3"]),
    );
    let rule = "RRULE:FREQ=DAILY;UNTIL=20210301T000000Z\r\n";
    let text = event(&york, "Office", rule).replace("20270115T", "20160115T");
    let mut held = ical_to_event(&text).unwrap();
    assert_eq!(named(&text), (Some("America/New_York".to_owned()), false));
    held.time_zone = Some("America/Havana".to_owned());
    let event = ical_to_event_preferring_zones(&text, Some(&held)).unwrap();
    assert_eq!(event.time_zone.as_deref(), Some("America/Havana"));
}

/// Several time zones have the offsets of Berlin.
#[test]
fn an_equal_preferred_time_zone_comes_first() {
    let (standard, daylight) = EUROPE;
    let text = event(&zone("Office", standard, daylight), "Office", DAILY);
    for (preferred, expected) in [
        ("Europe/Berlin", "Europe/Berlin"),
        ("Europe/London", "Europe/Budapest"),
        ("/example.com/None", "Europe/Budapest"),
    ] {
        let mut held = ical_to_event(&text).unwrap();
        held.time_zone = Some(preferred.to_owned());
        let event = ical_to_event_preferring_zones(&text, Some(&held)).unwrap();
        assert_eq!(event.time_zone.as_deref(), Some(expected));
    }
}

/// A series can consist of single dates, and a zone that fits only the start is not sufficient.
#[test]
fn a_series_of_dates_with_no_equal_time_zone_stays() {
    let (standard, _) = EUROPE;
    let daylight = Some(["+0100", "+0200", "BYDAY=2SU;BYMONTH=6"]);
    let zones = zone("Office", standard, daylight);
    let text = event(&zones, "Office", "RDATE;TZID=Office:20270501T090000\r\n");
    assert_eq!(named(&text), (Some("Office".to_owned()), false));
}

/// The USA changed the days of its clock changes in 2007, but a document often has only the new days.
#[test]
fn an_old_series_with_the_rules_of_today_gets_the_zone_of_today() {
    let york = zone(
        "Office",
        ["-0400", "-0500", "BYDAY=1SU;BYMONTH=11"],
        Some(["-0500", "-0400", "BYDAY=2SU;BYMONTH=3"]),
    );
    for start in ["20050115T", "20050320T", "19950601T"] {
        for rule in ["", ";COUNT=9", ";UNTIL=20060601T000000Z"] {
            let rule = format!("RRULE:FREQ=WEEKLY{rule}\r\n");
            let text = event(&york, "Office", &rule).replace("20270115T", start);
            let expected = (Some("America/New_York".to_owned()), false);
            assert_eq!(named(&text), expected, "{start} {rule}");
        }
    }
}

/// The time zone has an offset that no other has until 2010, and the offset of Moscow later.
#[test]
fn an_old_series_with_many_other_offsets_stays() {
    let mut zones = zone("Office", ["+0300", "+0300", ""], None);
    zones = zones.replace(
        "END:VTIMEZONE",
        "BEGIN:STANDARD\r\nDTSTART:19000101T000000\r\nTZOFFSETFROM:+0123\r\n\
         TZOFFSETTO:+0123\r\nEND:STANDARD\r\nEND:VTIMEZONE",
    );
    zones = zones.replace("DTSTART:16010101T020000", "DTSTART:20100101T000000");
    let text = event(&zones, "Office", DAILY).replace("20270115T", "20050115T");
    assert_eq!(named(&text), (Some("Office".to_owned()), false));
}

/// Only the week of the event has an offset that no other time zone has.
#[test]
fn one_event_does_not_get_a_zone_that_is_wrong_at_its_start() {
    let part = |from: &str, offsets: [&str; 2]| {
        let [before, after] = offsets;
        format!(
            "BEGIN:STANDARD\r\nDTSTART:{from}T000000\r\nTZOFFSETFROM:{before}\r\n\
             TZOFFSETTO:{after}\r\nEND:STANDARD\r\n"
        )
    };
    let zones = format!(
        "BEGIN:VTIMEZONE\r\nTZID:Office\r\n{}{}END:VTIMEZONE\r\n",
        part("20200112", ["+0300", "+0123"]),
        part("20200119", ["+0123", "+0300"]),
    );
    let text = event(&zones, "Office", "").replace("20270115T", "20200115T");
    assert_eq!(named(&text), (Some("Office".to_owned()), false));
}
