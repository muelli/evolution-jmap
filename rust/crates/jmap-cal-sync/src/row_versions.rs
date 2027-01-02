// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The base of an edit whose rows come from different versions of the event.
//!
//! An editor of an occurrence can stay open during a refresh. The save then has that occurrence
//! of an old version, and the series and each other occurrence of a newer one. The user can also
//! edit one of these before the upload. So each occurrence needs the version that its stamp names.

use std::collections::{BTreeMap, BTreeSet};

use jmap_ical::event::unique_tzid_to_iana;
use jmap_ical::ical_to_event;
use jmap_object_sync::edit_base::{STAMP, revision_of, versions_of, without_property};

use crate::SHOWN_OCCURRENCE;
use crate::moved_days::{has_other_time, occurrences_at_new_time};
use crate::patch::{PARTICIPANTS, own_guest_units};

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
        self.id_beside(occurrence, &self.around)
    }

    /// As [`Rows::id_of`], for an occurrence of a text with the lines `around` its events.
    ///
    /// A client can name an occurrence by its time in UTC. Only a text with the definition of the
    /// time zone then gives the local time, and EDS adds that definition to an edited text.
    fn id_beside(&self, occurrence: &str, around: &[String; 2]) -> Option<String> {
        let start = line_of(&self.series, "DTSTART")?;
        let id = line_of(occurrence, "RECURRENCE-ID")?;
        let own = id.replacen("RECURRENCE-ID", "DTSTART", 1);
        let [before, after] = around;
        // The title makes the occurrence different from its series.
        let text = format!(
            "{before}{BEGIN}\r\nUID:1\r\n{start}{END}\r\n\
             {BEGIN}\r\nUID:1\r\n{id}{own}SUMMARY:1\r\n{END}\r\n{after}"
        );
        // The IANA name of the zone makes no difference for the key, and its search is slow.
        let event = ical_to_event(&text).ok()?;
        event.recurrence_overrides?.into_keys().next()
    }

    /// The occurrences of this event that have a different time in the later version `now`.
    fn at_time_of(&self, now: &Self) -> Vec<String> {
        if !has_other_time(&self.series, &now.series) {
            return Vec::new();
        }
        // An additional occurrence, which only its own row names, does not move.
        let was = format!("{}{}", self.series, self.occurrences.concat());
        let moved = occurrences_at_new_time(&self.occurrences, &now.series, &was);
        moved.into_iter().flatten().collect()
    }

    /// `occurrence` of this event with the mark that names its own fields.
    fn with_own_fields(&self, occurrence: &str) -> String {
        let [before, after] = &self.around;
        let text = format!("{before}{}{occurrence}{after}", self.series);
        // The series can also have deleted and additional occurrences.
        let fields = self.id_of(occurrence).and_then(|id| {
            let mut event = ical_to_event(&text).ok()?;
            let own = event.recurrence_overrides.take()?.remove(&id)?;
            let mut fields: Vec<_> = own.as_object()?.keys().cloned().collect();
            if let Some(guests) = own.get(PARTICIPANTS) {
                fields.extend(own_guest_units(&event, guests));
            }
            Some(fields)
        });
        match fields {
            Some(fields) => {
                let mark = format!("{SHOWN_OCCURRENCE}:{}\r\n{END}", fields.join(","));
                occurrence.replacen(END, &mark, 1)
            }
            None => occurrence.to_owned(),
        }
    }

    /// The occurrence `id` as an editor shows it if it has no row, with the mark for that.
    ///
    /// Its time is as in the later version `now`, and its other fields are as in this one.
    fn shown(&self, id: &str, now: &Self) -> Option<String> {
        if line_of(&self.series, "DTEND").is_some() {
            return None;
        }
        let start = line_of(&now.series, "DTSTART")?;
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

/// The parameters of a date with a time, and `Z` for UTC.
type Zone = (String, &'static str);

/// The zone in the line of a date with a time, and its digits.
fn zone_of(line: &str) -> Option<(Zone, &str)> {
    let (name, value) = line.trim_end().rsplit_once(':')?;
    let parameters = name.trim_start_matches(|c: char| c != ';').to_owned();
    let digits = value.strip_suffix('Z');
    let utc = if digits.is_some() { "Z" } else { "" };
    let digits = digits.unwrap_or(value);
    digits.contains('T').then_some(((parameters, utc), digits))
}

/// `zone` with a short name. An editor can write the name as libical does, for example
/// `/freeassociation.sourceforge.net/Europe/Berlin`.
fn short((parameters, utc): &Zone) -> Zone {
    let name = parameters.strip_prefix(";TZID=");
    let name = name.and_then(|name| unique_tzid_to_iana(name.trim_matches('"')));
    let parameters = name.map_or(parameters.clone(), |name| format!(";TZID={name}"));
    (parameters, utc)
}

/// `event` with the lines `names` in the zone `to`, if they are in the zone `from`.
fn with_zone(event: &str, names: &[&str], from: &Zone, to: &Zone) -> String {
    let lines = event.split_inclusive('\n').map(|line| {
        let name = names.iter().find(|name| is_line_of(line, name));
        match name.zip(zone_of(line)) {
            Some((name, (zone, digits))) if short(&zone) == short(from) => {
                format!("{name}{}:{digits}{}\r\n", to.0, to.1)
            }
            _ => line.to_owned(),
        }
    });
    lines.collect()
}

/// The zone in the id of `row`. An earlier save can have changed it, but not the stamp.
///
/// `start` has the digits of the start of the series in the version of the stamp. That save kept
/// the digits, so an id with a different time of day is in its zone for another reason.
fn zone_from_earlier_save(row: &str, start: &str) -> Option<Zone> {
    let (zone, digits) = zone_of(line_of(row, "RECURRENCE-ID")?)?;
    let time = |digits: &str| Some(digits.split_once('T')?.1.to_owned());
    (time(digits) == time(start)).then_some(zone)
}

/// An edited text, with its occurrences in the zone that the series has now.
struct Mixed {
    edited: Rows,
    /// The version of the series.
    base: Rows,
    /// What the editor of each older occurrence showed, by the id of the occurrence.
    shown: BTreeMap<String, String>,
    has_new_zone: bool,
}

impl Mixed {
    /// `None` means that one version is sufficient, or that the texts do not give the versions.
    fn of(edited: &str, extra: &str) -> Option<Self> {
        let edited = Rows::of(edited)?;
        // The name of an edition can follow the revision.
        let stamp_of = |event: &str| {
            let stamp = without_property(event, STAMP).1?;
            stamp.split('.').next().map(str::to_owned)
        };
        let of_series = stamp_of(&edited.series)?;
        let versions: BTreeMap<String, String> = versions_of(extra)
            .into_iter()
            .map(|version| (revision_of(&version), version))
            .collect();
        let base = Rows::of(versions.get(&of_series)?)?;
        let mut mixed = Self {
            edited,
            base,
            shown: BTreeMap::new(),
            has_new_zone: false,
        };
        for index in 0..mixed.edited.occurrences.len() {
            let stamp = stamp_of(&mixed.edited.occurrences[index]);
            let stamp = stamp.filter(|stamp| *stamp != of_series);
            // An occurrence from another calendar has a stamp that `extra` does not know.
            if let Some(version) = stamp.and_then(|stamp| versions.get(&stamp)) {
                mixed.add(index, Rows::of(version)?)?;
            }
        }
        // The version of the series can have a row for the same occurrence in the new zone.
        if mixed.has_new_zone {
            let Self {
                edited,
                base,
                shown,
                ..
            } = &mut mixed;
            edited.occurrences.retain(|row| {
                let is_old = stamp_of(row).is_some_and(|stamp| stamp != of_series);
                let id = base.id_of(row).filter(|_| !is_old);
                id.is_none_or(|id| !shown.contains_key(&id))
            });
        }
        (!mixed.shown.is_empty()).then_some(mixed)
    }

    /// Adds what `version` shows for the edited occurrence `index`.
    fn add(&mut self, index: usize, mut version: Rows) -> Option<()> {
        let Self { edited, base, .. } = self;
        let row = &mut edited.occurrences[index];
        let start = |rows: &Rows| line_of(&rows.series, "DTSTART").map(str::to_owned);
        let (was, now) = (start(&version)?, start(base)?);
        // The definitions of two different time zones say nothing against each other.
        let has_same_zone = was.rsplit_once(':')?.0 == now.rsplit_once(':')?.0;
        if has_same_zone && version.around != base.around {
            return None;
        }
        // The row can have the time from after a move of the series.
        let at_new_time = version.at_time_of(base);
        let zones = zone_of(&was).zip(zone_of(&now));
        let zones = zones.map(|((was, digits), (now, _))| {
            let of_row = zone_from_earlier_save(row, digits).unwrap_or_else(|| was.clone());
            (of_row, was, now)
        });
        let mut in_new_zone = None;
        match &zones {
            Some((of_row, was, now)) if was != now || short(of_row) != short(now) => {
                // The id is the local time of the series (RFC 8984 section 4.3.5).
                let names = ["RECURRENCE-ID", "DTSTART", "DTEND"];
                in_new_zone = Some(with_zone(row, &names, of_row, now));
                *row = with_zone(row, &names[..1], of_row, now);
                version.series = with_zone(&version.series, &names, was, now);
                for own in &mut version.occurrences {
                    *own = with_zone(own, &names, was, now);
                }
            }
            Some(_) => {}
            // A day has no time zone.
            None if has_same_zone => {}
            // The row has its time from after a change to or from "all day".
            None if zone_of(line_of(row, "RECURRENCE-ID")?).is_some()
                == zone_of(&now).is_some() => {}
            None => return None,
        }
        let id = base.id_beside(row, &edited.around)?;
        let mut own = version.occurrences.iter();
        let own = own.find(|own| base.id_of(own).as_ref() == Some(&id));
        let mut moved = at_new_time.iter();
        let own = own.or_else(|| moved.find(|own| base.id_of(own).as_ref() == Some(&id)));
        let own = own.map(|own| version.with_own_fields(own));
        let shown = own.or_else(|| version.shown(&id, base))?;
        if let Some(moved) = in_new_zone {
            self.has_new_zone = true;
            // A time that the user changed stays the time that the editor showed.
            if line_of(&moved, "DTSTART") == line_of(&shown, "DTSTART") {
                *row = moved;
            }
        }
        self.shown.insert(id, shown);
        Some(())
    }
}

/// The stamp of the series in `edited`, if `extra` does not have the version of this stamp.
///
/// The occurrences can have a newer stamp that `extra` knows. The version of that stamp is not a
/// base for the series: its old values would go to the server as changes of the user.
pub fn unknown_stamp_of_series(edited: &str, extra: &str) -> Option<String> {
    let stamp = without_property(&Rows::of(edited)?.series, STAMP).1?;
    let revision = stamp.split('.').next();
    let versions = versions_of(extra);
    let is_known = |version: &String| Some(revision_of(version).as_str()) == revision;
    (!versions.iter().any(is_known)).then_some(stamp)
}

/// `edited` with each older occurrence in the time zone that the series has now.
///
/// Another client can change the time zone of a series while the editor of an occurrence is
/// open. `edited` must still have its stamps. `None` means "no change".
pub fn in_zone_of_series(edited: &str, extra: &str) -> Option<String> {
    let mixed = Mixed::of(edited, extra)?;
    let Rows {
        around: [before, after],
        series,
        occurrences,
    } = &mixed.edited;
    let text = format!("{before}{series}{}{after}", occurrences.concat());
    mixed.has_new_zone.then_some(text)
}

/// The edited event `occurrence` as [`in_zone_of_series`] changes it, for a row beside `series`.
///
/// `series` is the row of the series. Both must still have their stamps.
pub fn occurrence_in_zone_of_series(occurrence: &str, series: &str, extra: &str) -> Option<String> {
    let text = format!("BEGIN:VCALENDAR\r\n{series}{occurrence}END:VCALENDAR\r\n");
    let mut mixed = Mixed::of(&text, extra)?;
    let occurrence = mixed.edited.occurrences.pop();
    occurrence.filter(|_| mixed.has_new_zone)
}

/// `edited`, one event of a client, in the time zone of `base`, if EDS read that zone wrong.
///
/// EDS ignores the number at the end of a zone such as `Etc/GMT-5`, so its editor writes
/// `Etc/GMT` for it. The times keep their digits. `base` has the text that the editor showed.
/// `id` is the local time of the edited occurrence, if its id in `edited` is a different time.
/// `None` means "no change".
pub fn in_zone_with_number(edited: &str, base: &str, id: Option<&str>) -> Option<String> {
    let edited = edited.replace("\r\n ", "").replace("\r\n\t", "");
    if !edited.contains("Etc/GMT") {
        return None;
    }
    let base = Rows::of(base)?;
    let time = |event: &str| Some(zone_of(line_of(event, "RECURRENCE-ID")?)?.1.to_owned());
    let id = id.map(str::to_owned).or_else(|| time(&edited));
    let mut own = base.occurrences.iter();
    let own = own.find(|own| id.is_some() && time(own) == id);
    let zone = |event: &str| {
        let zone = short(&zone_of(line_of(event, "DTSTART")?)?.0);
        zone.0.starts_with(";TZID=Etc/GMT-").then_some(zone)
    };
    let mut text = edited.clone();
    // An occurrence can have a zone of its own, but its id is in the zone of the series.
    for (names, event) in [
        (&["DTSTART", "DTEND"][..], own.unwrap_or(&base.series)),
        (&["RECURRENCE-ID", "EXDATE", "RDATE"], &base.series),
    ] {
        if let Some(zone) = zone(event) {
            let without_number = (";TZID=Etc/GMT".to_owned(), "");
            text = with_zone(&text, names, &without_number, &zone);
        }
    }
    (text != edited).then_some(text)
}

/// The base of `edited` if an occurrence has the stamp of a different version than its series.
///
/// It is the version of the series, but such an occurrence is as its own version shows it.
/// `edited` must still have its stamps, and `extra` keeps the versions. `None` means that one
/// version is sufficient, or that the texts do not give the base.
pub fn base_of_rows(edited: &str, extra: &str) -> Option<String> {
    let Mixed { base, shown, .. } = Mixed::of(edited, extra)?;
    let mut rows = BTreeMap::new();
    for row in &base.occurrences {
        rows.insert(base.id_of(row)?, row.clone());
    }
    rows.extend(shown);
    let [before, after] = &base.around;
    let rows: String = rows.into_values().collect();
    Some(format!("{before}{}{rows}{after}", base.series))
}

/// The fields that each occurrence with a [`SHOWN_OCCURRENCE`] in `base` had itself.
pub(crate) fn own_fields(base: &str) -> BTreeMap<String, BTreeSet<String>> {
    if !base.contains(SHOWN_OCCURRENCE) {
        return BTreeMap::new();
    }
    let rows = Rows::of(base).unwrap_or_default();
    let fields = rows.occurrences.iter().filter_map(|row| {
        let (_, fields) = line_of(row, SHOWN_OCCURRENCE)?.trim_end().split_once(':')?;
        let fields = fields.split(',').filter(|field| !["", "1"].contains(field));
        Some((rows.id_of(row)?, fields.map(str::to_owned).collect()))
    });
    fields.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jmap_ical::ical_to_event_with_iana_zones;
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
        let tea = row(18, "Tea").replace(END, &format!("{SHOWN_OCCURRENCE}:title\r\n{END}"));
        let of_18 = [row(17, "Jog"), tea, row(19, "Nap")];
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

    /// EDS adds the definition of the time zone to the edited text, but a version has none.
    #[test]
    fn an_occurrence_named_in_utc_has_a_base() {
        let zone = "BEGIN:VTIMEZONE\r\nTZID:Pacific/Auckland\r\nBEGIN:STANDARD\r\n\
            DTSTART:19700101T000000\r\nTZOFFSETFROM:+1300\r\nTZOFFSETTO:+1300\r\n\
            END:STANDARD\r\nEND:VTIMEZONE\r\n";
        let at = |day: u32| format!(";TZID=Pacific/Auckland:202601{day}T090000");
        let [old, new] = ["A", "B"].map(|title| text(&series(&at(15), title), &[]));
        let lines = format!(
            "RECURRENCE-ID:20260116T200000Z\r\nDTSTART{}\r\nSUMMARY:Mine\r\n",
            at(17)
        );
        let mine = edited_from(&old, &event(&lines));
        let edited = text(&edited_from(&new, &series(&at(15), "B")), &[mine]);
        let edited = edited.replacen(BEGIN, &format!("{zone}{BEGIN}"), 1);
        let base = base_of_rows(&edited, &extra(&new, Some(&old))).unwrap();
        let start = at(17);
        let lines = format!(
            "RECURRENCE-ID{start}\r\nDTSTART{start}\r\n{SHOWN_OCCURRENCE}:1\r\nUID:CE1\r\nSUMMARY:A"
        );
        assert!(base.contains(&lines), "{base}");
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
    fn an_occurrence_goes_to_the_new_time_zone_of_its_series() {
        let berlin = |text: &str| {
            let zone = |name: &str| (format!("{name}:"), format!("{name};TZID=Europe/Berlin:"));
            ["RECURRENCE-ID", "DTSTART"].iter().fold(
                text.replace("090000Z", "090000"),
                |text, name| {
                    let (utc, berlin) = zone(name);
                    text.replace(&utc, &berlin)
                },
            )
        };
        let old = text(&series(START, "A"), &[row(17, "Run")]);
        let new = berlin(&old).replace("SUMMARY:A", "SUMMARY:B");
        let extra = extra(&new, Some(&old));
        let edited = |mine: &str, others: &str| {
            let series = edited_from(&new, &berlin(&series(START, "B")));
            text(&series, &[others.to_owned(), edited_from(&old, mine)])
        };
        let in_zone = |mine: &str, others: &str| in_zone_of_series(&edited(mine, others), &extra);
        let mine = row(17, "Mine");
        // The cache also has the row of the new version.
        let shown = edited_from(&new, &berlin(&row(17, "Run")));
        let expected = edited(&berlin(&mine), "");
        assert_eq!(in_zone(&mine, &shown), Some(expected));
        assert_eq!(
            base_of_rows(&edited(&mine, &shown), &extra),
            Some(new.replacen(
                &format!("Run\r\nDURATION:PT1H\r\n{END}"),
                &format!("Run\r\nDURATION:PT1H\r\n{SHOWN_OCCURRENCE}:title\r\n{END}"),
                1
            ))
        );

        // The user gave the occurrence a new time in the zone that the editor showed.
        let later = mine.replace("DTSTART:20260117T09", "DTSTART:20260117T12");
        let moved = later.replace(
            "RECURRENCE-ID:20260117T090000Z",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260117T090000",
        );
        assert_eq!(in_zone(&later, ""), Some(edited(&moved, "")));
        assert_eq!(in_zone_of_series(&edited(&berlin(&mine), ""), ""), None);
    }

    #[test]
    fn a_row_that_an_earlier_save_changed_goes_to_the_next_time_zone() {
        let at = |zone: &str, day: u32, time: &str| match zone {
            "" => format!(":202601{day}T{time}Z"),
            zone => format!(";TZID={zone}:202601{day}T{time}"),
        };
        let row = |zone: &str, day: u32, time: &str| {
            let start = at(zone, day, time);
            event(&format!(
                "RECURRENCE-ID{start}\r\nDTSTART{start}\r\nSUMMARY:Mine\r\n"
            ))
        };
        let in_zone = |[was, of_row, now]: [&str; 3], time: &str| {
            let version =
                |zone: &str, title: &str| text(&series(&at(zone, 15, "090000"), title), &[]);
            let (old, new) = (version(was, "A"), version(now, "B"));
            let series = edited_from(&new, &series(&at(now, 15, "090000"), "B"));
            let edited = |row: &str| text(&series, &[edited_from(&old, row)]);
            let found =
                in_zone_of_series(&edited(&row(of_row, 17, time)), &extra(&new, Some(&old)));
            found.map(|found| found == edited(&row(now, 17, "090000")))
        };
        let (berlin, new_york) = ("Europe/Berlin", "America/New_York");
        for zones in [
            ["", berlin, new_york],
            [berlin, "", new_york],
            [berlin, new_york, ""],
            // The series is in its first zone again.
            ["", berlin, ""],
            [berlin, new_york, berlin],
        ] {
            assert_eq!(in_zone(zones, "090000"), Some(true), "{zones:?}");
        }
        // The same moment in UTC is no time of an earlier save.
        assert_eq!(in_zone([berlin, "", berlin], "080000"), None);
    }

    #[test]
    fn a_series_with_a_new_kind_of_time_has_no_such_base() {
        let old = text(&series(START, "A"), &[]);
        let new = text(&series(";VALUE=DATE:20260115", "A"), &[]);
        let mine = edited_from(&old, &row(17, "Mine"));
        let stamped = edited_from(&new, &series(";VALUE=DATE:20260115", "A"));
        let edited = text(&stamped, &[mine]);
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

    #[test]
    fn a_time_zone_of_the_event_is_named_only_one_time() {
        let zone = "BEGIN:VTIMEZONE\r\nTZID:Customized Time Zone\r\n\
            BEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\n\
            TZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\n\
            BEGIN:DAYLIGHT\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\n\
            TZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\n\
            END:VTIMEZONE\r\n";
        let start = |day| format!(";TZID=Customized Time Zone:202601{day}T090000");
        let own = |day, title: &str| {
            let start = start(day);
            event(&format!(
                "RECURRENCE-ID{start}\r\nDTSTART{start}\r\nSUMMARY:{title}\r\n"
            ))
        };
        let text = |series: &str, rows: &[String]| {
            text(series, rows).replacen("BEGIN:VEVENT", &format!("{zone}BEGIN:VEVENT"), 1)
        };
        let rows = |title| (16..28).map(|day| own(day, title)).collect::<Vec<_>>();
        let [a, b] = ["A", "B"].map(|title| series(&start(15), title));
        let (old, new) = (text(&a, &rows("Run")), text(&b, &rows("Jog")));
        let mut edited = rows("Jog")
            .iter()
            .map(|row| edited_from(&new, row))
            .collect::<Vec<_>>();
        edited[11] = edited_from(&old, &own(27, "Mine"));
        let edited = text(&edited_from(&new, &b), &edited);

        ical_to_event_with_iana_zones(&new).unwrap();
        let one_name = std::time::Instant::now();
        ical_to_event_with_iana_zones(&new).unwrap();
        let one_name = one_name.elapsed();
        // The best of 3 runs, because a busy machine can stop one of them.
        let (base, all) = (0..3)
            .map(|_| {
                let begin = std::time::Instant::now();
                let base = base_of_rows(&edited, &extra(&new, Some(&old)));
                (base, begin.elapsed())
            })
            .min_by_key(|(_, time)| *time)
            .unwrap();

        let mut expected = rows("Jog");
        let mark = format!("{SHOWN_OCCURRENCE}:title\r\n{END}");
        expected[11] = own(27, "Run").replace(END, &mark);
        assert_eq!(base, Some(text(&b, &expected)));
        // A search for each occurrence takes more than 10 times as long as one search.
        let limit = one_name * 3;
        assert!(all < limit, "{all:?} for all, {one_name:?} for one name");
    }

    #[test]
    fn a_zone_with_a_number_comes_back() {
        const EDITOR: &str = ";TZID=/freeassociation.sourceforge.net/Etc/GMT:20260117T090000";
        let row = |zone: &str, title: &str| {
            event(&format!(
                "RECURRENCE-ID;TZID=Etc/GMT-5:20260117T090000\r\n\
                 DTSTART;TZID={zone}:20260117T090000\r\nSUMMARY:{title}\r\n"
            ))
        };
        let of = |zone: &str| series(&format!(";TZID={zone}:20260115T090000"), "A");
        let id = |line: &str| {
            event(&format!(
                "RECURRENCE-ID{line}\r\nDTSTART{EDITOR}\r\nDTEND{EDITOR}\r\n"
            ))
        };
        let dates = event(&format!("DTSTART{EDITOR}\r\nEXDATE{EDITOR}\r\n"));
        let times = |series: &str, own: &str, edited: &str| {
            let base = text(series, &[own.to_owned()]);
            let text = in_zone_with_number(edited, &base, None)?;
            let lines = text.lines().filter(|line| line.contains("2026"));
            let zone = |line: &str| Some(line.split_once("TZID=")?.1.split_once(':')?.0.to_owned());
            Some(
                lines
                    .map(|line| zone(line).unwrap_or_default())
                    .collect::<Vec<_>>(),
            )
        };
        let (five, three) = ("Etc/GMT-5", "Etc/GMT-3");
        let series = of(five);
        let expected = |zones: &[&str]| Some(zones.iter().map(|zone| zone.to_string()).collect());
        assert_eq!(
            times(&series, &row(three, "Own"), &dates),
            expected(&[five, five])
        );
        // The client gives the id in UTC, or as in the row.
        for (line, zone) in [
            (":20260117T090000Z", ""),
            (";TZID=Etc/GMT-5:20260117T090000", five),
            (EDITOR, five),
        ] {
            assert_eq!(
                times(&series, &row(three, "Own"), &id(line)),
                expected(&[zone, three, three]),
                "{line}"
            );
        }
        // An occurrence that the user did not change before has the zone of the series.
        assert_eq!(
            times(&series, &row(three, "Own"), &id(":20260118T090000Z")),
            expected(&["", five, five])
        );
        // The user selected UTC, or the event had this zone or a different one before.
        let utc = event("DTSTART:20260115T090000Z\r\nLOCATION:Etc/GMT\r\n");
        assert_eq!(times(&series, "", &utc), None);
        for zone in ["Etc/GMT", "Etc/GMT+5", "Europe/Berlin"] {
            assert_eq!(times(&of(zone), "", &dates), None, "{zone}");
        }
    }

    #[test]
    fn an_occurrence_in_a_zone_with_a_number_keeps_it_in_a_different_series() {
        const EDITOR: &str = ";TZID=/freeassociation.sourceforge.net/Etc/GMT:20260117T090000";
        let event_of =
            |id: &str, start: &str| event(&format!("RECURRENCE-ID{id}\r\nDTSTART{start}\r\n"));
        let own = event_of(
            ";TZID=Europe/Berlin:20260117T090000",
            ";TZID=Etc/GMT-5:20260117T090000",
        );
        let base = text(&series(";TZID=Europe/Berlin:20260115T090000", "A"), &[own]);
        let edited = event_of(":20260117T080000Z", EDITOR);
        let expected = edited.replace("/freeassociation.sourceforge.net/Etc/GMT", "Etc/GMT-5");
        let local = Some("20260117T090000");
        assert_eq!(in_zone_with_number(&edited, &base, local), Some(expected));
        assert_eq!(in_zone_with_number(&edited, &base, None), None);
    }
}
