// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An edit of one occurrence that is older than the other rows of its series.
//!
//! An editor of an occurrence can stay open during a refresh. The save then has the occurrence
//! of the old version, and the new version of the series and of each other occurrence. With the
//! old version as the base, a change of another client in these rows is no edit of the user.

use std::collections::BTreeMap;

use jmap_ical::event::ical_to_event_with_iana_zones;
use jmap_proto::calendars::CalendarEvent;
use serde_json::Value;

const BEGIN: &str = "BEGIN:VEVENT";
const END: &str = "END:VEVENT";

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
        let is_occurrence = |event: &String| event.contains("\nRECURRENCE-ID");
        let (occurrences, mut series): (Vec<_>, Vec<_>) =
            events.into_iter().partition(is_occurrence);
        rows.occurrences = occurrences;
        rows.series = series.pop().filter(|_| series.is_empty())?;
        Some(rows)
    }

    fn event_with<'a>(
        &self,
        series: &str,
        occurrences: impl IntoIterator<Item = &'a String>,
    ) -> Option<CalendarEvent> {
        let [before, after] = &self.around;
        let events: String = occurrences.into_iter().map(String::as_str).collect();
        ical_to_event_with_iana_zones(&format!("{before}{series}{events}{after}")).ok()
    }

    /// Each occurrence with its id and its override in `series`.
    fn overrides(&self, series: &str) -> Option<BTreeMap<String, (&String, Value)>> {
        let own = self.event_with(series, [])?.recurrence_overrides;
        let own = own.unwrap_or_default();
        let mut found = BTreeMap::new();
        for row in &self.occurrences {
            let overrides = self.event_with(series, [row])?.recurrence_overrides?;
            let mut of_row = overrides
                .into_iter()
                .filter(|(id, value)| own.get(id) != Some(value));
            // A row that changes nothing has no place here, so the caller must not guess.
            let (id, value) = of_row.next()?;
            found.insert(id, (row, value));
        }
        Some(found)
    }
}

/// `edited` with only the edits of the user since the version `base`.
///
/// `seen` is the newer version that the calendar showed at the save. Each row of `edited` that
/// is equal to its row in `seen` gets the text of `base`. `None` means "no change": the user
/// edited the series, or the texts do not tell which rows the user edited.
pub fn without_seen_changes(edited: &str, base: &str, seen: &str) -> Option<String> {
    let [edited, base, seen] = [Rows::of(edited)?, Rows::of(base)?, Rows::of(seen)?];
    if base.around != seen.around {
        return None;
    }
    if edited.event_with(&edited.series, [])? != seen.event_with(&seen.series, [])? {
        return None;
    }
    let of_seen = seen.overrides(&seen.series)?;
    let mut rows = base.overrides(&base.series)?;
    for (id, (row, value)) in edited.overrides(&seen.series)? {
        if of_seen.get(&id).is_none_or(|(_, seen)| *seen != value) {
            rows.insert(id, (row, value));
        }
    }
    let [before, after] = &edited.around;
    let occurrences: String = rows.values().map(|(row, _)| row.as_str()).collect();
    Some(format!("{before}{}{occurrences}{after}", base.series))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(lines: &str) -> String {
        format!(
            "{BEGIN}\r\nUID:CE1\r\nDTSTART:20260115T090000Z\r\nDURATION:PT1H\r\n{lines}\r\n{END}\r\n"
        )
    }

    fn row(day: u32, title: &str) -> String {
        event(&format!(
            "RECURRENCE-ID:202601{day}T090000Z\r\nSUMMARY:{title}"
        ))
    }

    fn text(title: &str, rows: &[String]) -> String {
        let series = event(&format!("RRULE:FREQ=DAILY\r\nSUMMARY:{title}"));
        let rows = rows.concat();
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{series}{rows}END:VCALENDAR\r\n")
    }

    #[test]
    fn only_the_edited_row_differs_from_the_base() {
        let base = text("A", &[row(17, "Run"), row(18, "Old")]);
        // Another client changed the series and one row, removed a row and added one.
        let seen = [row(17, "Jog"), row(19, "New")];
        let edited = |mine: String| {
            let mut rows = seen.to_vec();
            rows.push(mine);
            without_seen_changes(&text("B", &rows), &base, &text("B", &seen))
        };
        let expected = |rows: &[String]| Some(text("A", rows));
        let mine = row(20, "Mine");
        let all = [row(17, "Run"), row(18, "Old"), mine.clone()];
        assert_eq!(edited(mine), expected(&all));
        // The other client removed the row that the user edits.
        let mine = row(18, "Mine");
        assert_eq!(edited(mine.clone()), expected(&[row(17, "Run"), mine]));
    }

    #[test]
    fn an_edit_of_the_row_that_another_client_changed_stays() {
        let base = text("A", &[row(17, "Run")]);
        let seen = text("A", &[row(17, "Jog")]);
        let edited = text("A", &[row(17, "Swim")]);
        assert_eq!(
            without_seen_changes(&edited, &base, &seen).as_ref(),
            Some(&edited)
        );
    }

    #[test]
    fn a_text_with_an_edited_series_does_not_change() {
        let base = text("A", &[row(17, "Run")]);
        let seen = text("B", &[row(17, "Run")]);
        let edited = text("C", &[row(17, "Run")]);
        assert_eq!(without_seen_changes(&edited, &base, &seen), None);
        let zone = "BEGIN:VTIMEZONE\r\nTZID:Own\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\n";
        let zoned = seen.replacen("BEGIN:VEVENT\r\n", zone, 1);
        assert_eq!(without_seen_changes(&seen, &base, &zoned), None);
        assert_eq!(without_seen_changes("", &base, &seen), None);
    }
}
