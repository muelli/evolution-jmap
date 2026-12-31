// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The text of an editor that stayed open while the user changed its event in the calendar.
//!
//! Online, the save sends only what differs from the version that the editor showed. Offline,
//! EDS stores the full text, which has the old value of each field that changed since then.
//! This module puts the later changes into that text. It keeps all other lines as they are,
//! because the upload compares them with the server version.

use std::collections::BTreeSet;

use jmap_proto::calendars::CalendarEvent;
use serde_json::Value;

use crate::later_part::{RULES, TIMES, event_of, is_line_of, own_lines};

const CATEGORIES: &str = "CATEGORIES";

/// The first of [`TIMES`], which names all of them here.
const START: &str = "DTSTART";

/// The properties with one line for each entry. Each side can add and remove entries.
const LISTS: [&str; 7] = [
    CATEGORIES,
    "EXDATE",
    "RDATE",
    "ATTENDEE",
    "ATTACH",
    "CONFERENCE",
    "RELATED-TO",
];

/// The properties that name the event, or that EDS writes with each change.
const NAMES: [&str; 6] = [
    "UID",
    "RECURRENCE-ID",
    "DTSTAMP",
    "CREATED",
    "LAST-MODIFIED",
    "SEQUENCE",
];

/// The first line of the alarms, which [`own_lines`] gives as one entry.
const ALARMS: &str = "BEGIN";

const ALARM_END: &str = "END:VALARM\r\n";

/// One reminder of an event.
struct Alarm {
    /// The key on the server. A new reminder has none.
    name: Option<String>,
    /// The reminder on the server, or its text if the server cannot have it.
    alert: Value,
    text: String,
}

impl Alarm {
    /// The reminder in `alarms` with the name of this one, or an equal one.
    fn find_in<'a>(&self, alarms: &'a [Alarm]) -> Option<&'a Alarm> {
        let has_name = |other: &&Alarm| self.name.is_some() && other.name == self.name;
        let is_equal = |other: &&Alarm| other.alert == self.alert;
        let named = alarms.iter().find(has_name);
        named.or_else(|| alarms.iter().find(is_equal))
    }
}

/// The lines of one event, and the event itself.
struct Side {
    lines: Vec<String>,
    event: Option<CalendarEvent>,
}

impl Side {
    fn of(text: &str) -> Self {
        let lines = own_lines(text);
        let event = event_of(&lines);
        Self { lines, event }
    }

    /// The lines of `group`, with one line for each category.
    fn lines_of(&self, group: &str) -> Vec<String> {
        let lines = self.lines.iter().filter(|line| group_of(line) == group);
        if group != CATEGORIES {
            return lines.cloned().collect();
        }
        let names = lines.flat_map(|line| categories_in(entry_of(line)));
        names
            .map(|name| format!("{CATEGORIES}:{name}\r\n"))
            .collect()
    }

    fn alarms(&self) -> Vec<Alarm> {
        let of_event = self.lines.iter().filter(|line| group_of(line) != ALARMS);
        let of_event: Vec<String> = of_event.cloned().collect();
        let alarms = self.lines_of(ALARMS).concat();
        let alarms = alarms.split_inclusive(ALARM_END);
        alarms
            .map(|text| {
                let event = event_of(&[&of_event[..], &[text.to_owned()]].concat());
                let alerts = event.and_then(|event| event.alerts).unwrap_or_default();
                let name = text.lines().find_map(|line| line.strip_prefix("UID:"));
                Alarm {
                    name: name.map(str::to_owned),
                    alert: alerts.into_values().next().unwrap_or_else(|| text.into()),
                    text: text.to_owned(),
                }
            })
            .collect()
    }

    /// The start with its time zone, and the length.
    fn times(&self) -> Option<(impl PartialEq + '_, &str)> {
        let event = self.event.as_ref()?;
        let start = (&event.start, &event.time_zone, event.show_without_time);
        // RFC 5545 section 3.6.1: this is the length of an event that names none.
        let none = match event.show_without_time {
            Some(true) => "P1D",
            _ => "PT0S",
        };
        Some((start, event.duration.as_deref().unwrap_or(none)))
    }
}

/// The text `edited` of an editor with the changes from `was` to `now`.
///
/// `was` is the event that the editor showed, and `now` the one in the calendar. If the user
/// changed a field in the editor too, the value from the editor stays. `None` means "no change".
pub fn with_later_changes(edited: &str, was: &str, now: &str) -> Option<String> {
    let [edited, was, now] = [edited, was, now].map(Side::of);
    // An occurrence can have the rules of its series, or not. They are no part of the edit.
    let mut lines = edited.lines.iter();
    let is_occurrence = lines.any(|line| is_line_of(line, "RECURRENCE-ID"));
    let is_kept = |group: &str| {
        NAMES.contains(&group)
            || group.starts_with("X-JMAP-")
            || is_occurrence && RULES.contains(&group)
    };
    let mut lines = edited.lines.clone();
    let groups: BTreeSet<_> = was
        .lines
        .iter()
        .chain(&now.lines)
        .map(|l| group_of(l))
        .collect();
    for group in groups.into_iter().filter(|group| !is_kept(group)) {
        if is_same(group, &was, &now) || is_same(group, &edited, &now) {
            continue;
        }
        let new = if is_same(group, &edited, &was) {
            now.lines_of(group)
        } else if group == ALARMS {
            joined_alarms([&edited, &was, &now].map(Side::alarms))
        } else if LISTS.contains(&group) {
            joined_list([&edited, &was, &now].map(|side| side.lines_of(group)))
        } else if let Some(times) = joined_times(&edited, &was, &now).filter(|_| group == START) {
            times
        } else {
            continue;
        };
        lines.retain(|line| group_of(line) != group);
        if group == CATEGORIES && !new.is_empty() {
            let names: Vec<_> = new.iter().map(|line| entry_of(line)).collect();
            lines.push(format!("{CATEGORIES}:{}\r\n", names.join(",")));
        } else {
            lines.extend(new);
        }
    }
    // The properties of the event come before its alarms.
    lines.sort_by_key(|line| group_of(line) == ALARMS);
    let is_new = lines.iter().collect::<BTreeSet<_>>() != edited.lines.iter().collect();
    is_new.then(|| format!("BEGIN:VEVENT\r\n{}END:VEVENT\r\n", lines.concat()))
}

/// The text `edited` with the value of `now` for each field that another client changed too.
///
/// `was` is the event that the editor showed, and `base` the server version that `now` is an edit
/// of. The upload of an edit of `was` keeps the value of the other client. If the user changed the
/// field again after that, which `now` shows, the value from the editor stays.
///
/// For an occurrence, `series` is `base` with the values of its series. A new value of the series
/// is no change of the occurrence.
pub fn with_values_of_others(
    edited: &str,
    was: &str,
    base: &str,
    series: Option<&str>,
    now: &str,
) -> String {
    let [edited, was, base, now] = [edited, was, base, now].map(Side::of);
    let series = series.map(Side::of);
    let mut lines = edited.lines.clone();
    let groups: BTreeSet<_> = [&edited, &was, &base]
        .into_iter()
        .flat_map(|side| &side.lines)
        .map(|line| group_of(line))
        .collect();
    for group in groups {
        // The join has the entries of both sides.
        let is_joined = group == ALARMS
            || LISTS.contains(&group)
            || group == START && joined_times(&edited, &was, &now).is_some();
        let is_of_series = |series: &Side| RULES.contains(&group) || is_same(group, &base, series);
        if is_joined
            || NAMES.contains(&group)
            || group.starts_with("X-JMAP-")
            || series.as_ref().is_some_and(is_of_series)
        {
            continue;
        }
        let is_conflict = !is_same(group, &edited, &was) && !is_same(group, &base, &was);
        if is_conflict && is_same(group, &now, &base) {
            lines.retain(|line| group_of(line) != group);
            lines.extend(now.lines_of(group));
        }
    }
    lines.sort_by_key(|line| group_of(line) == ALARMS);
    format!("BEGIN:VEVENT\r\n{}END:VEVENT\r\n", lines.concat())
}

/// The name of the property in `line`. The times of an event have one name.
fn group_of(line: &str) -> &str {
    let name = line.split([':', ';']).next().unwrap_or_default();
    if TIMES.contains(&name) {
        TIMES[0]
    } else {
        name
    }
}

/// Whether the properties of `group` have the same value in `a` and `b`.
fn is_same(group: &str, a: &Side, b: &Side) -> bool {
    let [mut own, mut other] = [a, b].map(|side| side.lines_of(group));
    own.sort();
    other.sort();
    if own == other {
        return true;
    }
    // An editor can write the same value in a different way, for example a duration as an end.
    let (Some(a_event), Some(b_event)) = (&a.event, &b.event) else {
        return false;
    };
    match group {
        START => a.times().is_some() && a.times() == b.times(),
        "RRULE" => a_event.recurrence_rule == b_event.recurrence_rule,
        ALARMS => a_event.alerts == b_event.alerts,
        _ => false,
    }
}

/// The times if one side changed only the start, and the other one only the length.
fn joined_times(edited: &Side, was: &Side, now: &Side) -> Option<Vec<String>> {
    let (user, old, later) = (edited.times()?, was.times()?, now.times()?);
    let (start, length) = if user.1 == old.1 && later.0 == old.0 {
        (edited, later.1)
    } else if user.0 == old.0 && later.1 == old.1 {
        (now, user.1)
    } else {
        return None;
    };
    let mut lines = start.lines_of(START);
    lines.retain(|line| is_line_of(line, START));
    lines.push(format!("DURATION:{length}\r\n"));
    Some(lines)
}

/// The lines `edited` with the entries that came, changed or went from `was` to `now`.
fn joined_list([edited, was, now]: [Vec<String>; 3]) -> Vec<String> {
    let find = |lines: &[String], wanted: &str| {
        let mut lines = lines.iter();
        lines
            .find(|line| entry_of(line) == entry_of(wanted))
            .cloned()
    };
    let kept = edited.iter().filter_map(|line| {
        let is_unedited = find(&was, line).as_ref() == Some(line);
        if is_unedited {
            find(&now, line)
        } else {
            Some(line.clone())
        }
    });
    let is_new = |line: &&String| find(&was, line).is_none() && find(&edited, line).is_none();
    kept.chain(now.iter().filter(is_new).cloned()).collect()
}

/// The text of the reminders `edited`, with those that came, changed or went from `was` to `now`.
fn joined_alarms([edited, was, now]: [Vec<Alarm>; 3]) -> Vec<String> {
    let kept = edited.iter().filter_map(|alarm| match alarm.find_in(&was) {
        Some(old) if old.alert == alarm.alert => old.find_in(&now),
        _ => Some(alarm),
    });
    let is_new = |alarm: &&Alarm| alarm.find_in(&was).or(alarm.find_in(&edited)).is_none();
    let joined: String = kept
        .chain(now.iter().filter(is_new))
        .map(|alarm| &*alarm.text)
        .collect();
    Some(joined)
        .filter(|text| !text.is_empty())
        .into_iter()
        .collect()
}

/// The value of `line` without its parameters: the time, the address or the file.
fn entry_of(line: &str) -> &str {
    let mut is_quoted = false;
    let value = line.find(|byte| {
        is_quoted ^= byte == '"';
        byte == ':' && !is_quoted
    });
    value.map_or(line, |value| line[value + 1..].trim_end())
}

/// The categories in `value`, which can have an escaped comma in a name.
fn categories_in(value: &str) -> Vec<String> {
    let mut names = vec![String::new()];
    let mut is_escaped = false;
    for byte in value.chars() {
        if byte == ',' && !is_escaped {
            names.push(String::new());
        } else if let Some(name) = names.last_mut() {
            name.push(byte);
        }
        is_escaped = byte == '\\' && !is_escaped;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "DTSTART;TZID=Europe/Berlin:20270101T100000\r\n";
    const HOUR: &str = "DURATION:PT1H\r\n";

    fn event(lines: &[&str]) -> String {
        let lines = lines.concat();
        format!("BEGIN:VEVENT\r\nUID:1\r\nDTSTAMP:20270101T000000Z\r\n{lines}END:VEVENT\r\n")
    }

    /// The lines after the merge of `edited`, `was` and `now`, in order.
    fn joined(edited: &[&str], was: &[&str], now: &[&str]) -> Vec<String> {
        let [edited, was, now] = [edited, was, now].map(event);
        let joined = with_later_changes(&edited, &was, &now).unwrap_or(edited);
        let mut lines = own_lines(&joined);
        lines.retain(|line| !NAMES.contains(&group_of(line)));
        lines.sort();
        lines
    }

    #[test]
    fn a_field_has_the_later_value_unless_the_editor_changed_it() {
        let [old, user, later] = ["Old", "User", "Later"].map(|text| format!("SUMMARY:{text}\r\n"));
        let (old, user, later) = (&*old, &*user, &*later);
        let place = "LOCATION:Room\r\n";
        for (edited, was, now, expected) in [
            (
                &[old, place][..],
                &[old][..],
                &[later][..],
                &[place, later][..],
            ),
            (&[user], &[old], &[later], &[user]),
            (&[user], &[old], &[old], &[user]),
            (&[old], &[old], &[], &[]),
            (&[], &[old], &[old, place], &[place]),
            (&[user], &[old], &[old, place], &[place, user]),
        ] {
            assert_eq!(joined(edited, was, now), expected);
        }
    }

    #[test]
    fn a_field_that_another_client_changed_keeps_this_value_until_the_user_changes_it() {
        let [old, user, other, later] =
            ["Old", "User", "Other", "Later"].map(|text| format!("SUMMARY:{text}\r\n"));
        let (old, user, other, later) = (&*old, &*user, &*other, &*later);
        let place = "LOCATION:Room\r\n";
        let tag = "CATEGORIES:Tag\r\n";
        const LONG: &str = "DURATION:PT4H\r\n";
        const EARLY: &str = "DTSTART;TZID=Europe/Berlin:20270101T080000\r\n";
        const LATER: &str = "DTSTART;TZID=Europe/Berlin:20270101T120000\r\n";
        for (edited, base, series, now, expected) in [
            (&[user][..], &[other][..], None, &[other][..], &[other][..]),
            (&[user], &[], None, &[], &[]),
            (&[], &[other], None, &[other], &[other]),
            (&[user], &[other], None, &[later], &[user]),
            (&[user], &[old], None, &[old], &[user]),
            (&[old, place], &[other], None, &[other], &[old, place]),
            (
                &[old, tag],
                &[old, "CATEGORIES:Other\r\n"],
                None,
                &[old, "CATEGORIES:Other\r\n"],
                &[old, tag],
            ),
            // The join gives the later start to the new length.
            (
                &[old, START, LONG],
                &[old, LATER, HOUR],
                None,
                &[old, LATER, HOUR],
                &[old, START, LONG],
            ),
            (
                &[old, EARLY, HOUR],
                &[old, LATER, HOUR],
                None,
                &[old, LATER, HOUR],
                &[old, LATER, HOUR],
            ),
            // The title of an occurrence is the one of its series, or its own.
            (&[user], &[other], Some(&[other][..]), &[other], &[user]),
            (&[user], &[other], Some(&[old][..]), &[other], &[other]),
        ] {
            let has_start = edited.iter().any(|line| line.starts_with("DTSTART"));
            let was: &[&str] = if has_start {
                &[old, START, HOUR]
            } else {
                &[old]
            };
            let [edited, was, base, now] = [edited, was, base, now].map(event);
            let series = series.map(event);
            let text = with_values_of_others(&edited, &was, &base, series.as_deref(), &now);
            assert_eq!(text, event(expected));
        }
    }

    /// Evolution writes an end for an event that has none.
    #[test]
    fn an_event_with_no_length_has_the_later_start() {
        let day = |day: u8| format!("DTSTART;VALUE=DATE:202701{day:02}\r\n");
        let hour = |hour: u8| format!("DTSTART:20270101T{hour}0000\r\n");
        for (old, end, later) in [
            (day(1), "DTEND;VALUE=DATE:20270102\r\n", day(5)),
            (hour(10), "DTEND:20270101T100000\r\n", hour(14)),
        ] {
            assert_eq!(joined(&[&old, end], &[&old], &[&later]), [later]);
        }
    }

    #[test]
    fn an_edit_with_no_later_change_stays_as_it_is() {
        let (was, edited) = (event(&["SUMMARY:A\r\n"]), event(&["SUMMARY:B\r\n"]));
        assert_eq!(with_later_changes(&edited, &was, &was), None);
        let now = was.replace("DTSTAMP", "SEQUENCE:3\r\nX-JMAP-EDITION:1\r\nDTSTAMP");
        assert_eq!(with_later_changes(&edited, &was, &now), None);
    }

    #[test]
    fn each_side_can_change_a_list() {
        let day = |day: &str| format!("EXDATE:202701{day}T100000Z\r\n");
        let [a, b, c, d] = ["02", "03", "04", "05"].map(day);
        let (a, b, c, d) = (&*a, &*b, &*c, &*d);
        // The user brings `a` back and deletes `c`. Later, `b` came back and `d` went.
        assert_eq!(joined(&[b, c], &[a, b], &[a, d]), [c, d]);
        assert_eq!(joined(&[a], &[a], &[a, b]), [a, b]);

        let guest = |answer: &str| format!("ATTENDEE;PARTSTAT={answer}:mailto:g@example.com\r\n");
        let [none, yes, no] = ["NEEDS-ACTION", "ACCEPTED", "DECLINED"].map(guest);
        let (none, yes, no) = (&*none, &*yes, &*no);
        let other = "ATTENDEE;CN=\"a:b\":mailto:o@example.com\r\n";
        assert_eq!(joined(&[none, other], &[none], &[yes]), [other, yes]);
        assert_eq!(joined(&[no], &[none], &[yes]), [no]);
    }

    #[test]
    fn a_time_or_a_rule_in_a_different_form_is_no_edit() {
        let end = "DTEND;TZID=Europe/Berlin:20270101T110000\r\n";
        let moved = "DTSTART;TZID=Europe/Berlin:20270101T140000\r\n";
        assert_eq!(
            joined(&[START, end], &[START, HOUR], &[moved, HOUR]),
            [moved, HOUR]
        );

        let edited = "RRULE;X-EVOLUTION-ENDDATE=20270105T090000Z:FREQ=DAILY;COUNT=5\r\n";
        let [was, now] = [5, 3].map(|count| format!("RRULE:COUNT={count};FREQ=DAILY\r\n"));
        assert_eq!(
            joined(
                &[START, HOUR, edited],
                &[START, HOUR, &was],
                &[START, HOUR, &now]
            ),
            [START, HOUR, &now]
        );
    }

    #[test]
    fn a_new_start_and_a_new_length_both_stay() {
        let end = |hour: u8| format!("DTEND;TZID=Europe/Berlin:20270101T{hour}0000\r\n");
        let moved = "DTSTART;TZID=Europe/Berlin:20270101T140000\r\n";
        let long = "DURATION:PT2H\r\n";
        let was = &[START, HOUR][..];
        for user in [HOUR, &end(15)] {
            assert_eq!(joined(&[moved, user], was, &[START, long]), [moved, long]);
        }
        for user in [long, &end(12)] {
            assert_eq!(joined(&[START, user], was, &[moved, HOUR]), [moved, long]);
        }
        let own = [START, "DURATION:PT3H\r\n"];
        assert_eq!(joined(&own, was, &[moved, long]), own);
    }

    #[test]
    fn each_side_can_change_the_categories() {
        let line = |names: &str| format!("CATEGORIES:{names}\r\n");
        let [edited, was, now] = ["b,x\\,y", "a,b", "c,b,a"].map(line);
        assert_eq!(joined(&[&edited], &[&was], &[&now]), [line("b,x\\,y,c")]);
        assert_eq!(joined(&[&was], &[&was], &[]), [""; 0]);
    }

    #[test]
    fn the_rules_in_the_text_of_an_occurrence_stay() {
        let id = "RECURRENCE-ID:20270102T090000Z\r\n";
        let rule = "RRULE:FREQ=DAILY\r\n";
        let (old, later) = ("SUMMARY:Old\r\n", "SUMMARY:Later\r\n");
        assert_eq!(
            joined(&[id, old], &[id, old, rule], &[id, later, rule]),
            [later]
        );
        assert_eq!(
            joined(&[id, old, rule], &[id, old, rule], &[id, later]),
            [rule, later]
        );
    }

    #[test]
    fn the_alarms_come_after_the_properties() {
        let alarm = |minutes: u8| {
            format!("BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT{minutes}M\r\nEND:VALARM\r\n")
        };
        let [old, new] = [alarm(5), alarm(10)];
        let place = "LOCATION:Room\r\n";
        let joined = with_later_changes(
            &event(&[START, &old]),
            &event(&[START, &old]),
            &event(&[START, place, &new]),
        );
        let joined = joined.unwrap();
        assert!(
            joined.ends_with(&format!("{place}{new}END:VEVENT\r\n")),
            "{joined}"
        );
        assert!(!joined.contains(&old), "{joined}");
    }

    #[test]
    fn each_side_can_change_the_alarms() {
        let alarm = |name: &str, minutes: u8| {
            let name = match name {
                "" => String::new(),
                name => format!("UID:{name}\r\n"),
            };
            format!(
                "BEGIN:VALARM\r\n{name}ACTION:DISPLAY\r\nTRIGGER:-PT{minutes}M\r\nEND:VALARM\r\n"
            )
        };
        let [a, b, a_user, a_later] =
            [("a", 5), ("b", 10), ("a", 6), ("a", 7)].map(|(name, minutes)| alarm(name, minutes));
        let [user, later] = [20, 30].map(|minutes| alarm("", minutes));
        for (edited, was, now, expected) in [
            // Each side adds one.
            (
                vec![&a, &user],
                vec![&a],
                vec![&a, &later],
                vec![&a, &user, &later],
            ),
            (vec![&user], vec![], vec![&later], vec![&user, &later]),
            // Each side adds the same one.
            (
                vec![&a, &user],
                vec![&a],
                vec![&a, &b, &user],
                vec![&a, &user, &b],
            ),
            // One side removes or changes one, and the other side adds one.
            (
                vec![&b],
                vec![&a, &b],
                vec![&a, &b, &later],
                vec![&b, &later],
            ),
            (vec![&a, &b, &user], vec![&a, &b], vec![&b], vec![&b, &user]),
            (
                vec![&a, &user],
                vec![&a],
                vec![&a_later],
                vec![&a_later, &user],
            ),
            // Both sides change or remove all of them.
            (vec![&a_user], vec![&a], vec![&a_later], vec![&a_user]),
            (vec![&a], vec![&a, &b], vec![&b], vec![]),
        ] {
            let [edited, was, now] = [edited, was, now].map(|alarms| {
                let alarms: String = alarms.into_iter().map(String::as_str).collect();
                event(&[START, HOUR, &alarms])
            });
            let joined = with_later_changes(&edited, &was, &now).unwrap_or(edited);
            let expected: String = expected.into_iter().map(String::as_str).collect();
            assert_eq!(
                own_lines(&joined).get(4).cloned().unwrap_or_default(),
                expected
            );
        }
    }
}
