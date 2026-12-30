// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The base of an edit whose rows come from different versions of the event.
//!
//! An editor of an occurrence can stay open during a refresh. The save then has that occurrence
//! of an old version, and the series and each other occurrence of a newer one. The user can also
//! edit one of these before the upload. So each occurrence needs the version that its stamp names.

use std::collections::BTreeMap;

use jmap_ical::event::ical_to_event_with_iana_zones;
use jmap_object_sync::edit_base::{STAMP, revision_of, versions_of, without_property};

use crate::SHOWN_OCCURRENCE;

const BEGIN: &str = "BEGIN:VEVENT";
const END: &str = "END:VEVENT";

/// The properties of a series that its occurrences do not have.
const OF_SERIES: [&str; 6] = ["DTSTART", "DTEND", "RRULE", "RDATE", "EXDATE", "EXRULE"];

/// A calendar text in parts.
#[derive(Default)]
struct Rows {
    /// The lines before and after the events.
    around: [String; 2],
    series: String,
    occurrences: Vec<String>,
}

impl Rows {
    /// `None` if `text` has no series, or more than one.
    fn of(text: &str) -> Option<Self> {
        // A folded line continues the line before it (RFC 5545 section 3.1).
        let text = text.replace("\r\n ", "").replace("\r\n\t", "");
        let mut rows = Self::default();
        let mut events: Vec<String> = Vec::new();
        let mut in_event = false;
        for line in text.split_inclusive('\n') {
            let content = line.trim_end();
            if content == BEGIN {
                in_event = true;
                events.push(String::new());
            }
            match events.last_mut() {
                Some(event) if in_event => event.push_str(line),
                last => rows.around[usize::from(last.is_some())].push_str(line),
            }
            in_event &= content != END;
        }
        let (occurrences, mut series): (Vec<_>, Vec<_>) = events
            .into_iter()
            .partition(|event| line_of(event, "RECURRENCE-ID").is_some());
        rows.occurrences = occurrences;
        rows.series = series.pop().filter(|_| series.is_empty())?;
        Some(rows)
    }

    /// The key of `occurrence` in the overrides of this event.
    fn id_of(&self, occurrence: &str) -> Option<String> {
        let start = line_of(&self.series, "DTSTART")?;
        let id = line_of(occurrence, "RECURRENCE-ID")?;
        let own = id.replacen("RECURRENCE-ID", "DTSTART", 1);
        let [before, after] = &self.around;
        // The title makes the occurrence different from its series.
        let text = format!(
            "{before}{BEGIN}\r\nUID:1\r\n{start}{END}\r\n\
             {BEGIN}\r\nUID:1\r\n{id}{own}SUMMARY:1\r\n{END}\r\n{after}"
        );
        let event = ical_to_event_with_iana_zones(&text).ok()?;
        event.recurrence_overrides?.into_keys().next()
    }

    /// The occurrence `id` as an editor shows it if it has no row, with the mark for that.
    fn shown(&self, id: &str) -> Option<String> {
        if line_of(&self.series, "DTEND").is_some() {
            return None;
        }
        let start = line_of(&self.series, "DTSTART")?;
        let (name, value) = start.trim_end().rsplit_once(':')?;
        let mut time: String = id.chars().filter(|c| !matches!(c, '-' | ':')).collect();
        if !value.contains('T') {
            time.truncate(8);
        }
        let utc = if value.ends_with('Z') { "Z" } else { "" };
        let start = format!("{name}:{time}{utc}\r\n");
        let own = start.replacen("DTSTART", "RECURRENCE-ID", 1);
        let is_kept = |line: &&str| !OF_SERIES.iter().any(|name| is_line_of(line, name));
        let lines: String = self.series.split_inclusive('\n').filter(is_kept).collect();
        let own = format!("{BEGIN}\r\n{own}{start}{SHOWN_OCCURRENCE}:1\r\n");
        Some(lines.replacen(&format!("{BEGIN}\r\n"), &own, 1))
    }
}

/// The first line of `event` with the property `name`.
fn line_of<'a>(event: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = event.split_inclusive('\n');
    lines.find(|line| is_line_of(line, name))
}

fn is_line_of(line: &str, name: &str) -> bool {
    let rest = line.strip_prefix(name);
    rest.is_some_and(|rest| rest.starts_with([':', ';']))
}

/// The base of `edited` if an occurrence has the stamp of a different version than its series.
///
/// It is the version of the series, but such an occurrence is as its own version shows it.
/// `edited` must still have its stamps, and `extra` keeps the versions. `None` means that one
/// version is sufficient, or that the texts do not give the base.
pub fn base_of_rows(edited: &str, extra: &str) -> Option<String> {
    let edited = Rows::of(edited)?;
    // The name of an edition can follow the revision.
    let stamp_of = |event: &str| {
        let stamp = without_property(event, STAMP).1?;
        stamp.split('.').next().map(str::to_owned)
    };
    let of_series = stamp_of(&edited.series)?;
    let mut others: Vec<(&String, String)> = Vec::new();
    for row in &edited.occurrences {
        let stamp = stamp_of(row).filter(|stamp| *stamp != of_series);
        others.extend(stamp.map(|stamp| (row, stamp)));
    }
    if others.is_empty() {
        return None;
    }
    let versions: BTreeMap<String, String> = versions_of(extra)
        .into_iter()
        .map(|version| (revision_of(&version), version))
        .collect();
    // An occurrence from another calendar has a stamp that `extra` does not know.
    others.retain(|(_, stamp)| versions.contains_key(stamp));
    let base = Rows::of(versions.get(&of_series)?).filter(|_| !others.is_empty())?;
    let mut rows = BTreeMap::new();
    for row in &base.occurrences {
        rows.insert(base.id_of(row)?, row.clone());
    }
    for (row, stamp) in others {
        let version = Rows::of(&versions[&stamp])?;
        // The id and the times have a meaning only together with the zone of the series.
        let zone = |rows: &Rows| {
            let start = line_of(&rows.series, "DTSTART")?.trim_end();
            let (name, value) = start.rsplit_once(':')?;
            Some((name.to_owned(), value.len()))
        };
        if version.around != base.around || zone(&version) != zone(&base) {
            return None;
        }
        let id = base.id_of(row)?;
        let mut own = version.occurrences.iter();
        let own = own.find(|own| base.id_of(own).as_ref() == Some(&id));
        let shown = own.cloned().or_else(|| version.shown(&id))?;
        rows.insert(id, shown);
    }
    let [before, after] = &base.around;
    let rows: String = rows.into_values().collect();
    Some(format!("{before}{}{rows}{after}", base.series))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jmap_object_sync::edit_base::{extra, stamp};

    fn event(lines: &str) -> String {
        format!("{BEGIN}\r\nUID:CE1\r\n{lines}DURATION:PT1H\r\n{END}\r\n")
    }

    fn row(day: u32, title: &str) -> String {
        event(&format!(
            "RECURRENCE-ID:202601{day}T090000Z\r\nDTSTART:202601{day}T090000Z\r\nSUMMARY:{title}\r\n"
        ))
    }

    fn series(start: &str, title: &str) -> String {
        event(&format!(
            "DTSTART{start}\r\nRRULE:FREQ=DAILY\r\nSUMMARY:{title}\r\n"
        ))
    }

    fn text(series: &str, rows: &[String]) -> String {
        let rows = rows.concat();
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{series}{rows}END:VCALENDAR\r\n")
    }

    const START: &str = ":20260115T090000Z";

    fn edited_from(version: &str, event: &str) -> String {
        stamp(event, "VEVENT", &revision_of(version))
    }

    #[test]
    fn each_occurrence_has_the_version_of_its_stamp() {
        let old = text(&series(START, "A"), &[row(17, "Run"), row(18, "Tea")]);
        // Another client changed the series and an occurrence, and removed and added one.
        let new = text(&series(START, "B"), &[row(17, "Jog"), row(19, "Nap")]);
        let extra = extra(&new, Some(&old));
        let base = |mine: &str| {
            let rows = [row(17, "Jog"), row(19, "Nap")];
            let rows = rows.map(|row| edited_from(&new, &row)).concat();
            let edited = edited_from(&new, &series(START, "B"));
            base_of_rows(&text(&edited, &[rows, mine.to_owned()]), &extra)
        };
        let expected = |rows: &[String]| Some(text(&series(START, "B"), rows));
        let of_18 = [row(17, "Jog"), row(18, "Tea"), row(19, "Nap")];
        assert_eq!(base(&edited_from(&old, &row(18, "Mine"))), expected(&of_18));
        // The old version has no row for this one, so the editor showed the series.
        let shown = row(20, "A").replacen("UID:CE1\r\n", "", 1).replacen(
            "SUMMARY",
            &format!("{SHOWN_OCCURRENCE}:1\r\nUID:CE1\r\nSUMMARY"),
            1,
        );
        let of_20 = [row(17, "Jog"), row(19, "Nap"), shown];
        assert_eq!(base(&edited_from(&old, &row(20, "Mine"))), expected(&of_20));

        assert_eq!(base(&edited_from(&new, &row(20, "Mine"))), None);
        assert_eq!(base(&edited_from("other calendar", &row(20, "Mine"))), None);
        assert_eq!(base(&row(20, "Mine")), None);
    }

    #[test]
    fn a_folded_line_and_a_day_keep_their_form() {
        for (start, id) in [
            (";VALUE=DATE:20260115", ";VALUE=DATE:20260117"),
            (
                ";TZID=Europe/Berlin:20260115T090000",
                ";TZID=Europe/Berlin:20260117T090000",
            ),
        ] {
            let folded = start.replacen(':', ":\r\n ", 1);
            let old = text(&series(&folded, "A"), &[]);
            let new = text(&series(start, "B"), &[]);
            let lines = format!("RECURRENCE-ID{id}\r\nDTSTART{id}\r\nSUMMARY:Mine\r\n");
            let mine = edited_from(&old, &event(&lines));
            let edited = text(&edited_from(&new, &series(start, "B")), &[mine]);
            let base = base_of_rows(&edited, &extra(&new, Some(&old))).unwrap();
            let lines = format!("RECURRENCE-ID{id}\r\nDTSTART{id}\r\n{SHOWN_OCCURRENCE}:1\r\n");
            assert!(base.contains(&lines), "{base}");
        }
    }

    #[test]
    fn a_series_with_a_new_time_has_no_such_base() {
        let old = text(&series(";TZID=Europe/Berlin:20260115T090000", "A"), &[]);
        let new = text(&series(START, "A"), &[]);
        let mine = edited_from(&old, &row(17, "Mine"));
        let edited = text(&edited_from(&new, &series(START, "A")), &[mine]);
        assert_eq!(base_of_rows(&edited, &extra(&new, Some(&old))), None);
        assert_eq!(base_of_rows("", &extra(&new, Some(&old))), None);

        // The time zone has the same name, but other rules.
        let zone = |offset: &str| {
            let zone =
                format!("BEGIN:VTIMEZONE\r\nTZID:Own\r\nX-OFFSET:{offset}\r\nEND:VTIMEZONE\r\n");
            let event = series(";TZID=Own:20260115T090000", "A");
            [
                format!("{zone}{event}"),
                format!("{zone}{}", stamp(&event, "VEVENT", "?")),
            ]
        };
        let [old, new] = [text(&zone("1")[0], &[]), text(&zone("2")[0], &[])];
        let mine = edited_from(&old, &row(17, "Mine"));
        let edited =
            text(&zone("2")[1], &[mine]).replacen(":?", &format!(":{}", revision_of(&new)), 1);
        assert_eq!(base_of_rows(&edited, &extra(&new, Some(&old))), None);
    }
}
