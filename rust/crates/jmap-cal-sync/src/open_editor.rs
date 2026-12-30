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

    /// The start with its time zone, and the length.
    fn times(&self) -> Option<(impl PartialEq + '_, &String)> {
        let event = self.event.as_ref()?;
        let start = (&event.start, &event.time_zone, event.show_without_time);
        Some((start, event.duration.as_ref()?))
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
}
