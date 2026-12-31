// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The new event that a part of a series becomes after an edit in an old editor.
//!
//! For "this and future", EDS makes a new event from the text of the editor. The server has no
//! version of that event, so a save has no base for it. The changes that another client made to
//! the series after the editor opened must therefore be in the text.

use std::collections::{BTreeMap, BTreeSet};

use crate::counted_start::{event_to_ical, ical_to_event_with_iana_zones};
use jmap_object_sync::with_edits_since;
use jmap_proto::calendars::CalendarEvent;
use serde_json::Value;

use crate::moved_start::{Kind, last_day, new_id, one_time_of, shift_of_days};
use crate::{Events, ICALENDAR_MEMBER};

/// The properties with the rules of a series.
pub(crate) const RULES: [&str; 4] = ["RRULE", "RDATE", "EXDATE", "EXRULE"];

/// The member with the relations to other events.
const RELATIONS: &str = "relatedTo";

/// The properties with the time of an occurrence.
pub(crate) const TIMES: [&str; 3] = ["DTSTART", "DTEND", "DURATION"];

/// An occurrence as an editor shows it: the text of its event, and the one of its series.
#[derive(Clone, Copy, Debug)]
pub struct ShownOccurrence<'a> {
    /// `None` if the series does not have the occurrence.
    pub event: Option<&'a str>,
    pub series: &'a str,
}

/// The edited occurrence `edited` with what another client changed since the editor opened.
///
/// `was` is the occurrence that the editor showed, and `now` the one that a new editor shows.
/// If both sides changed a value, the one of the user stays. If the series does not have the
/// occurrence any more, only the changes of the series count, without a change of its times.
/// `None` means "no change".
pub fn joined_part(
    edited: &str,
    was: ShownOccurrence<'_>,
    now: ShownOccurrence<'_>,
) -> Option<String> {
    let edited_lines = own_lines(edited);
    let line = |name: &str| edited_lines.iter().find(|line| is_line_of(line, name));
    // An editor can leave out the rules, for example if the occurrence has its own row.
    let has_rules = RULES.iter().any(|name| line(name).is_some());
    let shown = |mut lines: Vec<String>, series: &str| {
        lines.retain(|line| !is_rule(line));
        if has_rules {
            let rules = own_lines(series);
            lines.extend(rules.into_iter().filter(|line| is_rule(line)));
        }
        lines
    };
    let series_lines = own_lines(now.series);
    let was_event = own_lines(was.event?);
    let (was_lines, now_lines) = if let Some(event) = now.event {
        let now_lines = shown(own_lines(event), now.series);
        (shown(was_event, was.series), now_lines)
    } else {
        // Only the changes of the series count, so a value of the occurrence itself stays.
        let at_its_time = |series: &str| {
            let is_time = |line: &&String| TIMES.iter().any(|name| is_line_of(line, name));
            let mut lines = own_lines(series);
            lines.retain(|line| !is_time(&line));
            lines.extend(was_event.iter().filter(is_time).cloned());
            lines
        };
        // The rules of a series at other times do not fit the time of the occurrence.
        let is_same = has_same_times(was.series, now.series);
        let rules = if is_same { now.series } else { was.series };
        let now_lines = shown(at_its_time(now.series), rules);
        (shown(at_its_time(was.series), was.series), now_lines)
    };
    let files = joined_files(&edited_lines, &was_lines, &now_lines, &series_lines);
    let is_gone = now.event.is_none();
    let (was, mut now) = (event_of(&was_lines)?, event_of(&now_lines)?);
    if is_gone && let (Some(start), Some(own)) = (&now.start, &mut now.recurrence_overrides) {
        // The user edits this occurrence, so the new series has it.
        own.remove(start);
    }
    let user = event_of(&edited_lines)?;
    if was == now && files == files_in(&edited_lines) {
        return None;
    }
    let mut joined = with_edits_since::<Events>(&was, &now, &user)?;
    // The differences of two events do not name a new link, a relation, or the lines that this
    // mapping does not know.
    let links = joined_entries([&was, &user, &now].map(links_of));
    joined.virtual_locations = (!links.is_empty()).then_some(links);
    let relations = joined_entries([&was, &user, &now].map(relations_of));
    joined.extra.remove(RELATIONS);
    if !relations.is_empty() {
        let relations = relations.into_iter().collect();
        let member = (RELATIONS.to_owned(), Value::Object(relations));
        joined.extra.extend([member]);
    }
    if user.recurrence_rule != was.recurrence_rule
        && let Some(end) = end_at_new_time(&user, &joined)
        && let Some(rule) = &mut joined.recurrence_rule
    {
        rule.until = Some(end);
    }
    let lines_of = |event: &CalendarEvent| event.extra.get(ICALENDAR_MEMBER).cloned();
    if lines_of(&was) != lines_of(&user) {
        joined.extra.remove(ICALENDAR_MEMBER);
        let own = lines_of(&user).map(|lines| (ICALENDAR_MEMBER.to_owned(), lines));
        joined.extra.extend(own);
    }
    let text = event_to_ical(&joined);
    let mut lines = own_lines(&text);
    lines.retain(|line| !is_line_of(line, "UID"));
    let rules_of = |lines: &[String]| {
        let rules = lines.iter().filter(|line| is_rule(line));
        rules.cloned().collect::<BTreeSet<_>>()
    };
    if joined.time_zone != now.time_zone && rules_of(&edited_lines) == rules_of(&was_lines) {
        // These lines have the times of the series, which are other times in the zone of the user.
        lines.retain(|line| !is_rule(line));
        lines.extend(now_lines.iter().filter(|line| is_rule(line)).cloned());
    }
    // Only the edited text knows the name of the occurrence.
    let names = ["UID", "RECURRENCE-ID"];
    let is_name = |line: &&String| names.iter().any(|name| is_line_of(line, name));
    lines.extend(edited_lines.iter().filter(is_name).cloned());
    lines.extend(files.into_iter().cloned());
    Some(format!("BEGIN:VEVENT\r\n{}END:VEVENT\r\n", lines.concat()))
}

/// The last day of the series `edited` at the time of `joined`, if the start has another time.
fn end_at_new_time(edited: &CalendarEvent, joined: &CalendarEvent) -> Option<String> {
    let start = joined.start.as_deref()?;
    let kind = Kind::of(joined);
    if edited.start.as_deref() == Some(start) && Kind::of(edited) == kind {
        return None;
    }
    // Other rules have more than one time in a day.
    one_time_of(edited).and(one_time_of(joined))?;
    let last = last_day(edited.recurrence_rule.as_ref()?.until.as_deref()?, edited)?;
    let shift = shift_of_days(edited, start, &kind, joined);
    Some(new_id(&last, start, shift))
}

/// Whether two versions of a series have the same start and the same rule.
fn has_same_times(was: &str, now: &str) -> bool {
    let [was, now] = [was, now].map(|series| event_of(&own_lines(series)));
    let times = |event: CalendarEvent| (event.start, event.time_zone, event.recurrence_rule);
    was.map(times) == now.map(times)
}

type Entries = BTreeMap<String, Value>;

fn links_of(event: &CalendarEvent) -> Entries {
    event.virtual_locations.clone().unwrap_or_default()
}

fn relations_of(event: &CalendarEvent) -> Entries {
    let relations = event.extra.get(RELATIONS).and_then(Value::as_object);
    relations
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// The entries `now` with the changes of the user from `was` to `user`.
fn joined_entries([was, user, mut now]: [Entries; 3]) -> Entries {
    now.retain(|key, _| user.contains_key(key) || !was.contains_key(key));
    let own = user
        .into_iter()
        .filter(|(key, value)| was.get(key) != Some(value));
    now.extend(own);
    now
}

/// The lines of the files in `edited`, with the files that another client added and without
/// those that it removed.
///
/// A row names a local copy of a file and a version has its content, so only the names count.
/// An occurrence with its own row does not name the files of its series `series`, so a file that
/// the series still has is not gone.
fn joined_files<'a>(
    edited: &'a [String],
    was: &[String],
    now: &'a [String],
    series: &[String],
) -> Vec<&'a String> {
    let names =
        |lines| -> Vec<&str> { files_in(lines).into_iter().map(|l| file_name(l)).collect() };
    let (in_edited, in_was, in_now) = (names(edited), names(was), names(now));
    let in_series = names(series);
    let count = |names: &[&str], name| names.iter().filter(|other| **other == name).count();
    let mut files = files_in(edited);
    files.retain(|line| {
        let name = file_name(line);
        // The user can have added a file with the name of one that is gone.
        in_now.contains(&name)
            || in_series.contains(&name)
            || count(&in_edited, name) > count(&in_was, name)
    });
    let mut new = files_in(now);
    new.retain(|line| {
        let name = file_name(line);
        !in_was.contains(&name) && !in_edited.contains(&name)
    });
    files.extend(new);
    files
}

fn files_in(lines: &[String]) -> Vec<&String> {
    let files = lines.iter().filter(|line| is_line_of(line, "ATTACH"));
    files.collect()
}

/// The `FILENAME` of the `ATTACH` line `line`, or the address of a file that is only a link.
fn file_name(line: &str) -> &str {
    let mut is_quoted = false;
    let mut is_end = |byte: char, end: char| {
        is_quoted ^= byte == '"';
        byte == end && !is_quoted
    };
    let value = line.find(|byte| is_end(byte, ':')).unwrap_or(line.len());
    let (parameters, value) = line.split_at(value);
    let Some((_, name)) = parameters.split_once(";FILENAME=") else {
        return value.trim_start_matches(':').trim_end();
    };
    let end = name.find(|byte| is_end(byte, ';')).unwrap_or(name.len());
    name[..end].trim_matches('"')
}

/// The unfolded lines of the first event in `text`, with those of its alarms.
pub(crate) fn own_lines(text: &str) -> Vec<String> {
    // The next events can be long, and a caller can ask for each of them.
    let end = text.find("\nEND:VEVENT").map_or(text.len(), |at| at + 1);
    // A folded line continues the line before it (RFC 5545 section 3.1).
    let text = text[..end].replace("\r\n", "\n");
    let text = text.replace("\n ", "").replace("\n\t", "");
    let lines = text.lines().skip_while(|line| *line != "BEGIN:VEVENT");
    let lines = lines.skip(1).take_while(|line| *line != "END:VEVENT");
    let mut lines: Vec<_> = lines.map(|line| format!("{line}\r\n")).collect();
    // The properties of the event come before its alarms, so that a new line can go to the end.
    let mut is_in_alarm = false;
    let mut alarms = Vec::new();
    lines.retain(|line| {
        is_in_alarm |= line.starts_with("BEGIN:");
        if is_in_alarm {
            alarms.push(line.clone());
        }
        let is_kept = !is_in_alarm;
        is_in_alarm &= !line.starts_with("END:");
        is_kept
    });
    if !alarms.is_empty() {
        lines.push(alarms.concat());
    }
    lines
}

/// The event with the properties `lines`, without its place in a series and without its files.
pub(crate) fn event_of(lines: &[String]) -> Option<CalendarEvent> {
    let without = ["RECURRENCE-ID", "ATTACH", "UID"];
    let is_kept = |line: &&String| {
        !line.starts_with("X-JMAP-") && !without.iter().any(|name| is_line_of(line, name))
    };
    let lines: String = lines.iter().filter(is_kept).map(String::as_str).collect();
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\n{lines}END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    ical_to_event_with_iana_zones(&text).ok()
}

fn is_rule(line: &str) -> bool {
    RULES.iter().any(|name| is_line_of(line, name))
}

pub(crate) fn is_line_of(line: &str, name: &str) -> bool {
    let rest = line.strip_prefix(name);
    rest.is_some_and(|rest| rest.starts_with([':', ';']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_the_name_of_its_parameter_or_its_address() {
        for (line, name) in [
            ("ATTACH;FILENAME=a.txt:file:///x/a.txt\r\n", "a.txt"),
            ("ATTACH;SIZE=1;FILENAME=\"a;b:c\";X=1:eA==\r\n", "a;b:c"),
            (
                "ATTACH;X=1:https://example.com/f\r\n",
                "https://example.com/f",
            ),
        ] {
            assert_eq!(file_name(line), name);
        }
    }

    #[test]
    fn only_a_file_that_the_series_lost_goes() {
        let files = |names: &[&str]| -> Vec<String> {
            let lines = names
                .iter()
                .map(|name| format!("ATTACH;FILENAME={name}:x\r\n"));
            lines.collect()
        };
        let joined = |[edited, was, now, series]: [&[&str]; 4]| {
            let (edited, now) = (files(edited), files(now));
            let joined = joined_files(&edited, &files(was), &now, &files(series));
            let mut names = Vec::new();
            for line in joined {
                names.push(file_name(line).to_owned());
            }
            names
        };
        assert_eq!(joined([&["a"], &["a"], &["b"], &["b"]]), ["b"]);
        // The user removed the file.
        assert_eq!(joined([&[], &["a"], &["a"], &["a"]]), [""; 0]);
        // Another client gave the occurrence its own row.
        assert_eq!(joined([&["a"], &["a"], &[], &["a"]]), ["a"]);
        // The user added a file with the same name.
        assert_eq!(joined([&["a", "a"], &["a"], &[], &[]]), ["a", "a"]);
    }

    #[test]
    fn a_line_that_the_mapping_does_not_know_stays() {
        let text = |more: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID:20270101T100000Z\r\n\
                 DTSTART:20270101T100000Z\r\nDURATION:PT1H\r\n{more}END:VEVENT\r\n"
            )
        };
        let (own, new) = ("COMMENT:Mine\r\n", "DESCRIPTION:New\r\n");
        let of_server = "COMMENT:Theirs\r\n";
        for (edited, now, comment) in [
            (text(own), text(new), own),
            (text(""), text(&format!("{of_server}{new}")), of_server),
        ] {
            let was = text("");
            let [was, now] = [&was, &now].map(|event| ShownOccurrence {
                event: Some(event),
                series: event,
            });
            let joined = joined_part(&edited, was, now).unwrap();
            assert!(joined.contains(new), "{joined}");
            assert!(joined.contains(comment), "{joined}");
        }
    }

    #[test]
    fn the_end_of_a_moved_series_keeps_its_last_day() {
        let text = |start: &str, until: &str| {
            format!(
                "BEGIN:VEVENT\r\nUID:1\r\nDTSTART;TZID={start}\r\nDURATION:PT1H\r\n\
                 RRULE:FREQ=DAILY;UNTIL={until}\r\nEND:VEVENT\r\n"
            )
        };
        let (old, own) = (
            "Europe/Berlin:20270101T100000",
            "Europe/Berlin:20270101T160000",
        );
        let new = "America/New_York:20270101T200000";
        let was = text(old, "20270106T090000Z");
        let now = text(new, "20270107T010000Z");
        for (edited, end) in [
            // The user selects an earlier last day.
            (text(old, "20270104T090000Z"), "20270105T010000Z"),
            // The user selects only a different start.
            (text(own, "20270106T090000Z"), "20270107T010000Z"),
        ] {
            let [was, now] = [&was, &now].map(|event| ShownOccurrence {
                event: Some(event),
                series: event,
            });
            let joined = joined_part(&edited, was, now).unwrap();
            assert!(joined.contains(&format!("UNTIL={end}")), "{joined}");
        }
    }

    #[test]
    fn an_entry_that_the_user_did_not_change_has_the_new_value() {
        let entries = |entries: &[(&str, i64)]| -> Entries {
            let entries = entries.iter();
            entries
                .map(|(key, value)| ((*key).to_owned(), Value::from(*value)))
                .collect()
        };
        let was = entries(&[("a", 1), ("b", 1), ("c", 1)]);
        let user = entries(&[("a", 1), ("b", 2), ("c", 1)]);
        let now = entries(&[("a", 3), ("b", 3)]);
        let joined = joined_entries([was, user, now]);
        assert_eq!(joined, entries(&[("a", 3), ("b", 2)]));
    }

    #[test]
    fn a_link_or_a_relation_of_each_side_stays() {
        let text = |lines: &[&str]| {
            format!(
                "BEGIN:VEVENT\r\nUID:1\r\nDTSTART:20270101T100000Z\r\nDURATION:PT1H\r\n\
                 {}END:VEVENT\r\n",
                lines.concat()
            )
        };
        let link = |name: &str| {
            format!("CONFERENCE;VALUE=URI;X-JMAP-KEY={name}:https://example.com/{name}\r\n")
        };
        let relation = |name: &str| format!("RELATED-TO;RELTYPE=PARENT:{name}\r\n");
        let names = |text: &str| {
            let lines = own_lines(text);
            let is_kept = |line: &&String| {
                ["CONFERENCE", "RELATED-TO"]
                    .iter()
                    .any(|name| is_line_of(line, name))
            };
            let mut names: Vec<_> = lines
                .iter()
                .filter(is_kept)
                .map(|line| {
                    let end = line.trim_end();
                    end.rsplit([':', '/']).next().unwrap().to_owned()
                })
                .collect();
            names.sort();
            names
        };
        for line in [&link as &dyn Fn(&str) -> String, &relation] {
            let [old, gone, own, new] = ["old", "gone", "own", "new"].map(line);
            let title = "SUMMARY:Other\r\n";
            for (edited, was, now, expected) in [
                (
                    text(&[&old, &own]),
                    text(&[&old, &gone]),
                    text(&[&old, &gone, &new]),
                    &["new", "old", "own"][..],
                ),
                (text(&[]), text(&[&gone]), text(&[&gone, title]), &[]),
            ] {
                let [was, now] = [&was, &now].map(|event| ShownOccurrence {
                    event: Some(event),
                    series: event,
                });
                let joined = joined_part(&edited, was, now).unwrap();
                assert_eq!(names(&joined), expected, "{joined}");
            }
        }
    }

    /// Another client moves the series, so it does not have the edited occurrence any more.
    #[test]
    fn a_deleted_day_stays_deleted_after_a_move_of_the_series() {
        let rules = |hour: &str| format!("RRULE:FREQ=DAILY\r\nEXDATE:20270103T{hour}0000Z\r\n");
        let text = |day: &str, hour: &str, more: &str| {
            let rules = rules(hour);
            format!(
                "BEGIN:VEVENT\r\nUID:1\r\nDTSTART:202701{day}T{hour}0000Z\r\nDURATION:PT1H\r\n\
                 {more}{rules}END:VEVENT\r\n"
            )
        };
        let event = text("02", "10", "");
        let was = ShownOccurrence {
            event: Some(&event),
            series: &text("01", "10", ""),
        };
        let now = ShownOccurrence {
            event: None,
            series: &text("01", "14", "DESCRIPTION:New\r\n"),
        };
        let joined = joined_part(&text("02", "10", "SUMMARY:Chess\r\n"), was, now).unwrap();
        for line in [
            "DTSTART:20270102T100000Z",
            "SUMMARY:Chess",
            "DESCRIPTION:New",
        ] {
            assert!(joined.lines().any(|l| l == line), "{joined}");
        }
        assert!(joined.contains("20270103T10"), "{joined}");
        assert!(!joined.contains("T14"), "{joined}");
    }

    #[test]
    fn a_time_zone_that_the_text_does_not_define_stays() {
        for zone in ["Europe/Berlin", "Own"] {
            let text = |title: &str, more: &str| {
                format!(
                    "BEGIN:VEVENT\r\nUID:1\r\nRECURRENCE-ID;TZID={zone}:20270101T100000\r\n\
                     DTSTART;TZID={zone}:20270101T100000\r\nDURATION:PT1H\r\n\
                     SUMMARY:{title}\r\n{more}END:VEVENT\r\n"
                )
            };
            let [was, now] = [text("Team", ""), text("Team", "DESCRIPTION:New\r\n")];
            let [was, now] = [&was, &now].map(|event| ShownOccurrence {
                event: Some(event),
                series: event,
            });
            let joined = joined_part(&text("Chess", ""), was, now).unwrap();
            let time = format!("TZID={zone}:20270101T100000");
            for line in [
                "UID:1",
                &format!("RECURRENCE-ID;{time}"),
                &format!("DTSTART;{time}"),
                "SUMMARY:Chess",
                "DESCRIPTION:New",
            ] {
                assert_eq!(joined.lines().filter(|l| *l == line).count(), 1, "{joined}");
            }
        }
    }
}
