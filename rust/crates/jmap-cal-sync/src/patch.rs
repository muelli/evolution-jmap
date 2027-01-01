// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Converts an edited component back into a `CalendarEvent/set` PatchObject.
//!
//! A `VEVENT` is a lossy view of a JSCalendar event. The mapping reads a fixed
//! set of properties and drops all others. If a save
//! sent the parsed event back whole, it would delete data that the user did not
//! see and did not remove (for example, a guest's `sendTo` or the sequence number).
//!
//! Data also gets lost *inside* the mapped properties. Thus this module does not
//! compare the edited event with the server's event. It compares the edited event
//! with **the server's event after the same round trip**. This baseline is exactly
//! what Evolution showed, so each difference from it is an edit, and nothing else is.
//! As a result:
//!
//! - a `timeZone` of `UTC` does not change to `Etc/UTC` because the `Z` suffix on
//!   the component reads back as `Etc/UTC`,
//! - an `RRULE` that dropped `INTERVAL=1` does not send a rule without `interval`,
//! - a `status` outside the closed vocabulary stays when a save does not change it.
//! - text that libical trims or cleans, for example a title with a final space,
//!   stays when the save gives it back in that form.
//!
//! Ten properties need more than the baseline, because "no difference" does not
//! answer the full question for them:
//!
//! - **`locations` is a map of places, and the component has one place.** The
//!   save patches the name and the coordinates *into* the server's entry and does
//!   not replace the property.
//!   See `diff_locations`.
//! - **`virtualLocations` is a map of places, and the component has one line for
//!   each.** Each line carries the key of its entry in an `X-JMAP-KEY`. The save
//!   patches the members that the line shows into that entry. A line with a key
//!   that the server does not hold creates nothing and deletes nothing. See
//!   `diff_virtual_locations`.
//! - **`links` is a map of resources, and only one member of an entry is the
//!   user's.** A line shows the address, the media type and the size. The type and
//!   the size are the server's description, and the `cid` and the `title` have no
//!   space on the line. Thus the save patches only `links/<key>/href`. See
//!   `diff_links`. The `URL` line has a field in Evolution's editor, so it also
//!   adds and removes its entry. See `diff_web_page`.
//! - **`keywords` is a set, and the tag is the key of its entry.** The save patches
//!   `keywords/<tag>`. A tag that the `CATEGORIES` line cannot carry was not shown,
//!   so the save does not touch it. See `diff_keywords`.
//! - **`alerts` is a map that the save patches by key, and a second property
//!   controls if clients read it.** A `VALARM` here cannot show each reminder,
//!   for example one with a member that this mapping does not draw. When
//!   RFC 8984 §4.5.1's `useDefaultAlerts` is true, clients ignore the property.
//!   In both cases the reminders were not shown, so the save does not write them.
//!   See `diff_alerts`.
//! - **`recurrenceRule` is one property, not a merge point** (jscalendarbis
//!   §3.3.3: singular, not RFC 8984's plural `recurrenceRules` array). This crate
//!   cannot write a rule with `rscale` as an `RRULE`, so a patch would narrow the
//!   recurrence without the user's knowledge. If a server rule fails
//!   [`maps_recurrence`], the save does not touch the property. The same
//!   applies to a rule from the *save* that fails it, as for the series'
//!   `timeZone`: the save replaces the property whole, so one part that the server
//!   can refuse costs all other edits in the save.
//! - **`recurrenceOverrides` has the same problem one level down.** An `EXDATE`,
//!   an `RDATE` and a `RECURRENCE-ID` component can say that an instance is off,
//!   that it occurs, or that it occurs with a different title, start, zone,
//!   duration, description, status, transparency, priority, privacy, set of tags,
//!   set of reminders, place or guest list (only when the instance's lines state
//!   them whole). An override that only a bare `RDATE` can show comes back as the
//!   empty patch and deletes what was not shown. Thus, if a server override fails
//!   [`sends_recurrence_override`], the save writes only the properties that the
//!   user changed into it. If an override from the *save* holds a value that the
//!   save cannot send, as for the series' `timeZone`, the save does not touch that
//!   instance. The save patches each other changed instance under its own key. See
//!   `diff_overrides`.
//! - **`timeZones` is not compared: the save only adds to it.** The map defines the
//!   identifiers that the event uses. A server entry can hold a `url`, a
//!   `validUntil` or `aliases`, and a `VTIMEZONE` has no space for them. Thus the
//!   save never replaces the map. It writes one entry for each identifier that the
//!   save sends and the server does not define. See `diff_time_zones`.
//! - **RFC 8984 requires `start`.** If the mapping cannot read the `DTSTART`, the
//!   component has no start. `"start": null` is not legal, so the server's start
//!   stays.
//!
//! - **`participants` is a map of guests: the server sets the keys, and the
//!   component identifies guests by address.** The save patches the changes of a
//!   guest into the server entry for that address. It compares roles in the way
//!   that servers normalise them, or each save would patch them back. See
//!   `diff_participants`.
//!
//! One property gets a check on output, not against the baseline. A `TZID` is an
//! iCalendar identifier. RFC 8984 §1.4.8 accepts it as a time zone only under its
//! own name or next to its definition. See [`jmap_ical::maps_time_zone`] and [`diff`].

use std::collections::{BTreeMap, BTreeSet};

use jmap_ical::event::{
    AlarmLines, DESCRIBEDBY_REL, OWNER_ROLE, PARTICIPANT_ROLES, RuleOccurrences, UsableOverride,
    alarm_lines, calendar_address, drawn_alert, drawn_passthrough, draws_override_field, excluded,
    geo_uri_position, known_privacy, maps_recurrence, normalize_keyword, participant_roles,
    safe_param_name, usable_override, uses_default_alerts,
};
use jmap_ical::{
    description_content_type, ends_after_on_the_wall_clock, maps_keyword, maps_locations,
    maps_time_zone, maps_virtual_locations, occurrence_ends_after_on_the_wall_clock,
    sends_recurrence_override, time_zone_definition,
};
use jmap_object_sync::{
    ObjectKind, OnConflict, overlaps, whole_set_for_star, without_unedited_text,
};
use jmap_proto::calendars::{CalendarEvent, RecurrenceRule};
use serde_json::{Map, Value, json};

use crate::Events;
use crate::counted_start::{event_to_ical, for_eds, ical_to_event_with_iana_zones};

/// Returns the patch that changes the server's event into the event that
/// Evolution saved. The patch is empty when the edit changes nothing this mapping
/// can see.
pub fn diff(current: &CalendarEvent, edited: &CalendarEvent) -> Map<String, Value> {
    let mut patch = diff_mapped(current, edited);
    complete(&mut patch, current, edited);
    patch
}

/// The edited event with the `duration` of an earlier copy that the text only
/// restates.
///
/// Evolution writes the length as a `DTEND` on the wall clock. Across a change of
/// the clock, that end reads as another `duration`, and the save would change
/// the length of each occurrence. Give the copies in order: the base first, then
/// the server's event.
pub(crate) fn with_restated_length(
    edited: &CalendarEvent,
    icalendar: &str,
    earlier: [Option<&CalendarEvent>; 2],
) -> Option<CalendarEvent> {
    let length = earlier
        .into_iter()
        .flatten()
        .filter_map(|copy| copy.duration.as_deref())
        .find(|length| ends_after_on_the_wall_clock(icalendar, length))?;
    (edited.duration.as_deref() != Some(length)).then(|| {
        let mut restated = edited.clone();
        restated.duration = Some(length.to_owned());
        restated
    })
}

/// Gives each occurrence of `restated` only the values that the user changed in it.
///
/// EDS sends a changed series together with its detached occurrences as they were.
/// Such an occurrence repeats the old values of the series, for example the old
/// title or guest list. Those values are no edit: the occurrence keeps the fields
/// that it has in `earlier`, and the rest comes from the changed series.
///
/// `newer` is the server's event as a component shows it, if `earlier` is an
/// older copy. An unchanged field then has the newer value, for example the
/// answer of a guest that came after the copy.
///
/// `edited` is the event as `icalendar` states it. `restated` is the same event
/// with the length from [`with_restated_length`].
///
/// `own_fields` has the occurrences of `earlier` that are older than the series there, with the
/// fields that each had itself, see [`SHOWN_OCCURRENCE`](crate::SHOWN_OCCURRENCE). One that had
/// none gets only the fields that the user changed.
///
/// If the user and another client changed the same field of an occurrence, `on_conflict`
/// decides. Each different field keeps the change of its side.
pub(crate) fn keep_unedited_occurrences(
    restated: &mut CalendarEvent,
    edited: &CalendarEvent,
    icalendar: &str,
    earlier: &CalendarEvent,
    newer: Option<&CalendarEvent>,
    own_fields: &BTreeMap<String, BTreeSet<String>>,
    on_conflict: OnConflict,
) -> KeptOccurrences {
    let mut result = KeptOccurrences::default();
    // Serialising an event cannot fail: it holds strings, numbers and JSON values.
    let whole = |event: &CalendarEvent| serde_json::to_value(event).unwrap_or(Value::Null);
    let (series_was, series_stated) = (whole(earlier), whole(edited));
    let series_newer = newer.map(whole);
    // An occurrence must not refer to a guest that another client removed from the series.
    if let Some(series) = &series_newer
        && series.get(PARTICIPANTS) != series_was.get(PARTICIPANTS)
        && restated.recurrence_overrides.is_some()
    {
        let lists = [&series_was, series, &series_stated]
            .map(|event| event.get(PARTICIPANTS).cloned().unwrap_or_default());
        let (guests, _) = joined_guests(earlier, lists, None, on_conflict);
        restated.participants = serde_json::from_value(guests).unwrap_or_default();
    }
    let series_now = whole(restated);
    let empty = Map::new();
    let Some(overrides) = restated.recurrence_overrides.as_mut() else {
        return result;
    };
    for (id, after) in overrides {
        let before = earlier
            .recurrence_overrides
            .as_ref()
            .and_then(|overrides| overrides.get(id))
            .map_or(Some(&empty), Value::as_object);
        let (Some(before), Some(stated)) = (before, after.as_object()) else {
            continue;
        };
        if before.contains_key(EXCLUDED) || stated.contains_key(EXCLUDED) {
            continue;
        }
        let value = |fields: &Map<String, Value>, series: &Value, name: &str| {
            occurrence_value(id, fields, series, name)
        };
        let own = newer
            .and_then(|event| event.recurrence_overrides.as_ref()?.get(id)?.as_object())
            .filter(|fields| !fields.contains_key(EXCLUDED));
        let has_newer = own.is_some();
        // The server has no override that this one could be in conflict with.
        let had = own_fields.get(id);
        let is_gone = had.is_some_and(BTreeSet::is_empty)
            && newer.is_some_and(|event| own_value(event, id).is_none());
        let (own, series_of_own) = match (own, &series_newer) {
            (Some(own), Some(series)) => (own, series),
            _ => (before, &series_was),
        };
        let differs =
            |name: &str| value(before, &series_was, name) != value(stated, &series_stated, name);
        let ends_as_before = |was: &Value| {
            was.as_str().is_some_and(|length| {
                occurrence_ends_after_on_the_wall_clock(icalendar, id, length)
            })
        };
        let is_edited = |name: &str| {
            differs(name)
                && !(name == DURATION && ends_as_before(&value(before, &series_was, name)))
        };
        let is_deleted = newer
            .and_then(|event| own_value(event, id))
            .is_some_and(|own| own[EXCLUDED] == true);
        let mut names = before.keys().chain(stated.keys());
        if is_deleted && names.any(|name| is_edited(name)) {
            let title = value(stated, &series_stated, "title");
            let title = title.as_str().unwrap_or_default().to_owned();
            result.deleted.push((id.clone(), title));
        }
        // A value that the editor showed from the old series is no value that the server removed.
        let was_of_series = |name: &str| had.is_some_and(|had| !had.contains(name));
        let changed_on_the_server = |name: &str| {
            own.get(name) != before.get(name) && !(was_of_series(name) && !own.contains_key(name))
        };
        // With no override, each entry of a list is one of the series.
        let of_no_override = is_gone || before.is_empty() && !has_newer;
        // Each category and each reminder is a field of its own.
        let lists: BTreeMap<&str, (Value, bool)> = ENTRY_LISTS
            .into_iter()
            .filter(|name| differs(name))
            .map(|name| {
                let (own, series_of_own) = match &series_newer {
                    Some(series) if of_no_override => (&empty, series),
                    _ => (own, series_of_own),
                };
                let sides = [
                    value(before, &series_was, name),
                    value(own, series_of_own, name),
                    value(stated, &series_stated, name),
                ];
                let is_conflict = changed_on_the_server(name) && in_entry_conflict(&sides);
                let keeps_server = is_conflict && on_conflict == OnConflict::KeepServer;
                (name, (joined_entries(&sides, keeps_server), is_conflict))
            })
            .collect();
        // The two sides gave a field, or a field that belongs to it, different values.
        let in_conflict = |name: &str| {
            let unit = fields_of_unit(&name);
            unit.iter().any(|name| is_edited(name))
                && unit.iter().any(|name| changed_on_the_server(name))
                && unit.iter().any(|name| {
                    value(own, series_of_own, name) != value(stated, &series_stated, name)
                })
        };
        // Each guest is a field of its own. With no override, the guests are those of the series.
        let guests = differs(PARTICIPANTS).then(|| {
            let (own, series_of_own) = match &series_newer {
                Some(series) if of_no_override => (&empty, series),
                _ => (own, series_of_own),
            };
            let own = value(own, series_of_own, PARTICIPANTS);
            let was = value(before, &series_was, PARTICIPANTS);
            let now = value(stated, &series_stated, PARTICIPANTS);
            let own_units = |series: &Value, guests: &Value| {
                let of_series = series.get(PARTICIPANTS).cloned().unwrap_or_default();
                guest_units(
                    &with_guests(earlier, of_series),
                    &with_guests(earlier, guests.clone()),
                )
            };
            // The series in `earlier` is newer than an occurrence that has a mark.
            let mut of_occurrence = match had {
                Some(had) => had
                    .iter()
                    .filter(|name| *name != PARTICIPANTS)
                    .cloned()
                    .collect(),
                None => own_units(&series_was, &was),
            };
            of_occurrence.extend(own_units(series_of_own, &own));
            joined_guests(earlier, [was, own, now], Some(&of_occurrence), on_conflict)
        });
        result.refused |= on_conflict == OnConflict::Fail
            && guests.as_ref().is_some_and(|(_, conflict)| *conflict);
        let in_conflict = |name: &str| match &guests {
            Some((_, conflict)) if name == PARTICIPANTS => *conflict,
            _ => match lists.get(name) {
                Some((_, is_conflict)) => *is_conflict,
                None => in_conflict(name),
            },
        };
        let is_joined = |name: &str| name == PARTICIPANTS || lists.contains_key(name);
        let of_server = |name: &str| {
            !is_joined(name) && on_conflict == OnConflict::KeepServer && in_conflict(name)
        };
        // The start is a time in the zone, so both come from the same side.
        let moved = differs(START) || differs(TIME_ZONE);
        let mut kept = Map::new();
        let names: BTreeSet<&str> = before
            .keys()
            .chain(stated.keys())
            .chain(own.keys())
            .map(String::as_str)
            .chain([DURATION, START, TIME_ZONE])
            .collect();
        if is_gone
            || (has_newer
                && (on_conflict != OnConflict::Fail || !names.iter().any(|n| in_conflict(n))))
        {
            result.joined.insert(format!("{OVERRIDES}/{}", escaped(id)));
        }
        for name in names {
            let was = value(before, &series_was, name);
            let now = match &guests {
                Some((joined, _)) if name == PARTICIPANTS => joined.clone(),
                _ => match lists.get(name) {
                    Some((joined, _)) => joined.clone(),
                    None => value(stated, &series_stated, name),
                },
            };
            let of_the_time = [START, TIME_ZONE].contains(&name);
            let unedited = was == now && !(of_the_time && moved)
                || (name == DURATION && ends_as_before(&was))
                || of_server(name);
            if unedited {
                if is_gone {
                    continue;
                }
                if let Some(own) = own.get(name) {
                    kept.insert(name.to_owned(), own.clone());
                } else if name == TIME_ZONE && kept.contains_key(START) {
                    // A start of its own means a time in the zone that the series had with it.
                    // The names are in order, so the start is known here.
                    let zone = value(own, series_of_own, name);
                    if zone != value(&empty, &series_now, name) {
                        kept.insert(name.to_owned(), zone);
                    }
                }
            } else {
                if name == PARTICIPANTS {
                    result.edited_guests.insert(id.clone());
                }
                if now != value(&empty, &series_now, name) {
                    kept.insert(name.to_owned(), now);
                }
            }
        }
        *after = Value::Object(kept);
    }
    result
}

/// Keeps each occurrence deleted that another client deleted after `earlier`.
///
/// Its row is gone, and an editor of the series from before has no `EXDATE` for it. So `edited`
/// has nothing for that occurrence, as if the user had removed its change.
pub(crate) fn keep_deleted_occurrences(
    edited: &mut CalendarEvent,
    earlier: &CalendarEvent,
    current: &CalendarEvent,
) {
    for (id, held) in current.recurrence_overrides.iter().flatten() {
        let was_there = own_value(earlier, id).is_some_and(|before| !excluded(before));
        if excluded(held) && was_there && own_value(edited, id).is_none() {
            let overrides = edited.recurrence_overrides.get_or_insert_default();
            overrides.insert(id.clone(), json!({EXCLUDED: true}));
        }
    }
}

/// The guests of an occurrence with the changes of both sides, and whether they are in conflict.
///
/// The three lists are the one before the edit, the one of the server and the one of the user.
/// Each is a map of participants or null. `series` gives the other properties of the event.
/// `of_occurrence` has what the occurrence gives other values than its series, by
/// [`conflict_unit`], before the edit or on the server.
fn joined_guests(
    series: &CalendarEvent,
    lists: [Value; 3],
    of_occurrence: Option<&[String]>,
    on_conflict: OnConflict,
) -> (Value, bool) {
    let [was, own, edited] = lists.map(|guests| with_guests(series, guests));
    let mut conflicts = Events::conflicts(&was, &own, &edited);
    if let Some(of_occurrence) = of_occurrence {
        // An answer that another client changed only for the series is no conflict. A guest
        // that is gone from the series still is one, and so is a guest that both sides added.
        let before = was.participants.clone().unwrap_or_default();
        let is_new = |address: &str| !holds(&before, &unescaped(address));
        conflicts.retain(|unit| match unit.splitn(3, '/').collect::<Vec<_>>()[..] {
            [_, guest, _] => {
                is_new(guest) || of_occurrence.iter().any(|other| overlaps(other, unit))
            }
            _ => true,
        });
    }
    let kept = match on_conflict {
        OnConflict::KeepServer => &conflicts,
        OnConflict::KeepLocal | OnConflict::Fail => &BTreeSet::new(),
    };
    let patch = Events::diff_since_except(&was, &own, &edited, kept);
    (shown_guests(own, &patch), !conflicts.is_empty())
}

/// What differs between the guests of `from` and `to`, by [`conflict_unit`].
fn guest_units(from: &CalendarEvent, to: &CalendarEvent) -> Vec<String> {
    let patch = diff_mapped(from, to);
    let units = patch.iter();
    units
        .map(|(path, value)| conflict_unit(path, value, from))
        .collect()
}

/// What differs between the guests of the series `event` and `guests` of an occurrence, by
/// [`conflict_unit`].
pub(crate) fn own_guest_units(event: &CalendarEvent, guests: &Value) -> Vec<String> {
    guest_units(event, &with_guests(event, guests.clone()))
}

/// The guests of an occurrence after an update that got no answer, without the changes of
/// other clients. `None` if the server shows nothing of the update.
///
/// The three lists are the one before the update, the one of the server and the sent one.
fn landed_guests(series: &CalendarEvent, lists: [Value; 3]) -> Option<Value> {
    let [was, now, sent] = lists.map(|guests| with_guests(series, guests));
    let missing = guest_units(&now, &sent);
    let mut landed = diff_mapped(&was, &sent);
    landed.retain(|path, value| {
        // Another client can have changed a guest that the update added.
        let added = calendar_address(value).is_some_and(|address| {
            holds(
                now.participants.as_ref().unwrap_or(&BTreeMap::new()),
                address,
            )
        });
        let unit = conflict_unit(path, value, &was);
        added || !missing.iter().any(|other| overlaps(other, &unit))
    });
    (!landed.is_empty()).then(|| shown_guests(was, &landed))
}

/// The event `series` with only the map `guests`.
fn with_guests(series: &CalendarEvent, guests: Value) -> CalendarEvent {
    let mut event = series.clone();
    event.recurrence_overrides = None;
    event.participants = serde_json::from_value(guests).unwrap_or_default();
    event
}

/// The guests of `event` after `patch`, as the lines of a component give them.
///
/// The lines give the keys that an override must have to go out.
fn shown_guests(mut event: CalendarEvent, patch: &Map<String, Value>) -> Value {
    let guests = series_guests_after(&event, patch);
    event.participants = Some(guests).filter(|guests| !guests.is_empty());
    let shown = ical_to_event_with_iana_zones(&event_to_ical(&event));
    let guests = shown.ok().and_then(|event| event.participants);
    guests.map_or(Value::Null, |guests| json!(guests))
}

/// `landed` with the fields of each occurrence that an update from `old` to `sent` changed.
///
/// `landed` is the event after that update, by whole overrides, or `None` if it shows nothing
/// of the update. `shown` is the event on the server now. Another client can have changed
/// a different field of the same occurrence there.
pub(crate) fn with_landed_occurrences(
    landed: Option<CalendarEvent>,
    old: &CalendarEvent,
    shown: &CalendarEvent,
    sent: &CalendarEvent,
) -> Option<CalendarEvent> {
    let fields = |event, id| {
        let own = own_value(event, id).and_then(Value::as_object);
        own.filter(|fields| !fields.contains_key(EXCLUDED))
    };
    // Serialising an event cannot fail: it holds strings, numbers and JSON values.
    let whole = |event: &CalendarEvent| serde_json::to_value(event).unwrap_or(Value::Null);
    let (series_was, series_now, series_sent) = (whole(old), whole(shown), whole(sent));
    let mut joined = BTreeMap::new();
    for id in sent.recurrence_overrides.iter().flatten().map(|(id, _)| id) {
        let (Some(now), Some(stated)) = (fields(shown, id), fields(sent, id)) else {
            continue;
        };
        let empty = Map::new();
        let before = match own_value(old, id) {
            None => &empty,
            Some(_) => match fields(old, id) {
                Some(before) => before,
                None => continue,
            },
        };
        let mut after = before.clone();
        let lists = [
            (before, &series_was),
            (now, &series_now),
            (stated, &series_sent),
        ]
        .map(|(own, series)| occurrence_value(id, own, series, PARTICIPANTS));
        if lists[0] != lists[2]
            && let Some(guests) = landed_guests(old, lists)
        {
            after.insert(PARTICIPANTS.to_owned(), guests);
        }
        for name in before.keys().chain(stated.keys()) {
            let name = name.as_str();
            if name == PARTICIPANTS {
                continue;
            }
            if ENTRY_LISTS.contains(&name) {
                let sides = [
                    (before, &series_was),
                    (now, &series_now),
                    (stated, &series_sent),
                ]
                .map(|(own, series)| occurrence_value(id, own, series, name));
                if let Some(entries) = landed_entries(&sides) {
                    after.insert(name.to_owned(), entries);
                }
                continue;
            }
            let unit = fields_of_unit(&name);
            if unit.iter().all(|name| now.get(*name) == stated.get(*name)) {
                match stated.get(name) {
                    Some(value) => after.insert(name.to_owned(), value.clone()),
                    None => after.remove(name),
                };
            }
        }
        // An override with a value that no line shows is not in `landed`.
        let is_shown = landed
            .as_ref()
            .is_some_and(|event| fields(event, id).is_some());
        if (now != stated || !is_shown) && after != *before {
            joined.insert(id.clone(), Value::Object(after));
        }
    }
    if joined.is_empty() {
        return landed;
    }
    let mut event = landed.unwrap_or_else(|| old.clone());
    let overrides = event.recurrence_overrides.get_or_insert_default();
    overrides.extend(joined);
    Some(event)
}

/// The keys that `was` and `edited` give different entries.
fn changed_entries<'a>(was: &'a Value, edited: &'a Value) -> BTreeSet<&'a str> {
    let sides = [was, edited].into_iter().filter_map(Value::as_object);
    let keys = sides.flat_map(Map::keys).map(String::as_str);
    keys.filter(|key| was.get(key) != edited.get(key)).collect()
}

/// `entries` with the values of `from` for `keys`. An empty list is `null` (RFC 8984).
fn with_entries(entries: &Value, from: &Value, keys: BTreeSet<&str>) -> Value {
    let mut entries = entries.as_object().cloned().unwrap_or_default();
    for key in keys {
        match from.get(key) {
            Some(entry) => entries.insert(key.to_owned(), entry.clone()),
            None => entries.remove(key),
        };
    }
    match entries.is_empty() {
        true => Value::Null,
        false => Value::Object(entries),
    }
}

/// Whether the user and the server gave one entry of a list different values.
///
/// The three lists are the one before the edit, the one of the server and the edited one.
fn in_entry_conflict([was, own, edited]: &[Value; 3]) -> bool {
    let mut changed = changed_entries(was, edited).into_iter();
    changed.any(|key| own.get(key) != was.get(key) && own.get(key) != edited.get(key))
}

/// The list of the server with the entries that the user changed, see [`in_entry_conflict`].
///
/// With `keeps_server`, an entry that both sides changed has the value of the server.
fn joined_entries([was, own, edited]: &[Value; 3], keeps_server: bool) -> Value {
    let mut changed = changed_entries(was, edited);
    changed.retain(|key| !keeps_server || own.get(key) == was.get(key));
    with_entries(own, edited, changed)
}

/// The list before an update, with the entries of the update that the server has now.
///
/// The lists are the one before the update, the one now and the one that the update sent.
/// `None` if the server has no such entry.
fn landed_entries([was, now, sent]: &[Value; 3]) -> Option<Value> {
    let mut landed = changed_entries(was, sent);
    landed.retain(|key| now.get(key) == sent.get(key));
    (!landed.is_empty()).then(|| with_entries(was, sent, landed))
}

/// What [`keep_unedited_occurrences`] found out about the overrides.
#[derive(Default)]
pub(crate) struct KeptOccurrences {
    /// The ids of the overrides whose `participants` the user edited in this save.
    pub edited_guests: BTreeSet<String>,
    /// The units of the overrides that have the changes of both sides. They are no conflict.
    pub joined: BTreeSet<String>,
    /// Both sides changed the same guest of an occurrence, and the save must fail then.
    pub refused: bool,
    /// The ids and titles of the overrides that the user edited and another client deleted.
    pub deleted: Vec<(String, String)>,
}

impl KeptOccurrences {
    /// The titles of the edited occurrences that stay deleted after `patch`.
    pub(crate) fn titles_of_lost(&self, patch: &Map<String, Value>) -> Vec<String> {
        let is_lost = |id: &str| match patch.get(OVERRIDES) {
            Some(all) => all[id][EXCLUDED] == true,
            None => !patch.contains_key(&format!("{OVERRIDES}/{}", escaped(id))),
        };
        let lost = self.deleted.iter().filter(|(id, _)| is_lost(id));
        lost.map(|(_, title)| title.clone()).collect()
    }
}

/// The fields of an override that have a meaning only together with `name`.
fn fields_of_unit<'a>(name: &'a &'a str) -> &'a [&'a str] {
    match *name {
        START | TIME_ZONE => &[START, TIME_ZONE],
        "description" | "descriptionContentType" => &["description", "descriptionContentType"],
        _ => std::slice::from_ref(name),
    }
}

/// Names the zone of the start of an occurrence, when `patch` leaves the series in a different one.
///
/// A start with no zone of its own is a time in the zone of the series, and that zone can change
/// after the user read the event. A new time has the zone of the series in `edited`. A time
/// that stays has the zone of the series on the server, unless the edit from `shown` states it.
pub(crate) fn name_zones_of_starts(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    shown: Option<&CalendarEvent>,
    edited: &CalendarEvent,
) {
    let series_zone = match patch.get(TIME_ZONE) {
        Some(zone) => zone.clone(),
        None => json!(current.time_zone),
    };
    let ids: BTreeSet<&String> = [current, edited]
        .into_iter()
        .flat_map(|event| event.recurrence_overrides.iter().flatten())
        .map(|(id, _)| id)
        .collect();
    let whole = patch.contains_key(OVERRIDES);
    let mut named = false;
    for id in ids {
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let held = own_value(current, id);
        let sent = match whole {
            true => patch.get(OVERRIDES).and_then(|all| all.get(id)),
            false => patch.get(&entry).or(held),
        };
        let Some(mut fields) = sent.and_then(Value::as_object).cloned() else {
            continue;
        };
        let Some(start) = fields.get(START).filter(|_| !fields.contains_key(EXCLUDED)) else {
            continue;
        };
        // An edit can also remove the zone and keep the start.
        let new_time = [START, TIME_ZONE]
            .iter()
            .any(|name| held.and_then(|held| held.get(name)) != fields.get(*name));
        let zone = if new_time {
            match own_value(edited, id).and_then(|own| own.get(TIME_ZONE)) {
                Some(zone) => zone.clone(),
                None if maps_time_zone(edited) => json!(edited.time_zone),
                // The save cannot send the zone of the series in `edited`.
                None => {
                    let [_, zone] = time_of(id, current);
                    zone
                }
            }
        } else {
            let stated = shown.and_then(|shown| stated_zone(id, start, shown, edited));
            match (fields.contains_key(TIME_ZONE), stated) {
                // The text shows no difference between the zone of the series and the same zone
                // in the occurrence, so `patch` can miss the edit.
                (true, Some(zone))
                    if shown.is_some_and(|shown| time_of(id, shown) == time_of(id, current)) =>
                {
                    zone
                }
                (true, _) => continue,
                (false, stated) => stated.unwrap_or_else(|| json!(current.time_zone)),
            }
        };
        if fields.get(TIME_ZONE).unwrap_or(&series_zone) != &zone {
            fields.insert(TIME_ZONE.to_owned(), zone);
            named = true;
            match patch.get_mut(OVERRIDES).and_then(Value::as_object_mut) {
                Some(all) => all.insert(id.clone(), Value::Object(fields)),
                None => patch.insert(entry, Value::Object(fields)),
            };
        }
    }
    if named {
        diff_time_zones(patch, current, edited);
    }
}

/// The override `id` of `event`.
fn own_value<'a>(event: &'a CalendarEvent, id: &str) -> Option<&'a Value> {
    event.recurrence_overrides.as_ref()?.get(id)
}

/// The zone of the occurrence `id` in `edited`, if the edit from `shown` gives it the time `start`,
/// for example the same time in a new zone. `None` for a zone that a save cannot send.
fn stated_zone(
    id: &str,
    start: &Value,
    shown: &CalendarEvent,
    edited: &CalendarEvent,
) -> Option<Value> {
    let now = time_of(id, edited);
    let stated = now[0] == *start && now != time_of(id, shown);
    let [_, zone] = now;
    let sendable = || sends_recurrence_override(edited, id, &json!({TIME_ZONE: &zone}));
    (stated && sendable()).then_some(zone)
}

/// The start and the zone of the occurrence `id` of `event`.
fn time_of(id: &str, event: &CalendarEvent) -> [Value; 2] {
    // Serialising an event cannot fail: it holds strings, numbers and JSON values.
    let series = serde_json::to_value(event).unwrap_or(Value::Null);
    let own = own_value(event, id).and_then(Value::as_object);
    let own = own.cloned().unwrap_or_default();
    [START, TIME_ZONE].map(|name| occurrence_value(id, &own, &series, name))
}

/// Takes the length of the event from the side that gives the all-day flag, when the server
/// and `edited` differ in that flag.
///
/// A length of one day belongs to an all-day event. With a time of day, it is 24 hours.
pub(crate) fn keep_length_with_all_day_flag(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    base: &CalendarEvent,
    edited: &CalendarEvent,
) {
    // The default of the flag is false, and a server can send it.
    let all_day = |event: &CalendarEvent| event.show_without_time == Some(true);
    if patch.contains_key(ALL_DAY) {
        if current.duration != edited.duration {
            set(patch, DURATION, edited.duration.as_deref());
        }
    } else if all_day(base) != all_day(edited) && all_day(current) != all_day(edited) {
        // The conflict kept the flag of the server.
        patch.remove(DURATION);
    }
}

/// The value of `name` in the occurrence `id`: its own, or the one of the series.
fn occurrence_value(id: &str, own: &Map<String, Value>, series: &Value, name: &str) -> Value {
    let inherited = || match name {
        START => Value::String(id.to_owned()),
        _ => series.get(name).cloned().unwrap_or(Value::Null),
    };
    own.get(name).cloned().unwrap_or_else(inherited)
}

const ALL_DAY: &str = "showWithoutTime";
const DURATION: &str = "duration";
const EXCLUDED: &str = "excluded";
const START: &str = "start";
const TIME_ZONE: &str = "timeZone";

/// [`diff`] without the `timeZones` definitions.
pub(crate) fn diff_mapped(current: &CalendarEvent, edited: &CalendarEvent) -> Map<String, Value> {
    // The baseline is what Evolution showed. If the server's event does not parse
    // back, no baseline is reliable, so send nothing.
    let drawn = event_to_ical(current);
    let Ok(baseline) = ical_to_event_with_iana_zones(&drawn) else {
        return Map::new();
    };
    let patch = diff_from(&baseline, current, edited);
    match ical_to_event_with_iana_zones(&through_libical(&drawn)) {
        Ok(shown) if !patch.is_empty() && shown != baseline => {
            without_unedited_text(patch, &diff_from(&shown, current, edited))
        }
        _ => patch,
    }
}

/// The document with the text changes that libical makes: it drops CR, BS and
/// FF, trims each value, and splits a category at a comma. A NUL is U+FFFD there.
fn through_libical(drawn: &str) -> String {
    drawn
        .replace("\r\n ", "")
        .replace('\0', "\u{fffd}")
        .split("\r\n")
        .map(|line| {
            let mut quoted = false;
            let colon = line.find(|c| {
                quoted ^= c == '"';
                c == ':' && !quoted
            });
            let Some((name, value)) = colon.map(|colon| line.split_at(colon + 1)) else {
                return line.to_owned();
            };
            let trimmed = |text: &str| text.trim_matches([' ', '\t', '\u{b}']).to_owned();
            let value = without_dropped_characters(value);
            let value = match name {
                "CATEGORIES:" => {
                    let tags = value.replace("\\,", ",");
                    tags.split(',').map(trimmed).collect::<Vec<_>>().join(",")
                }
                _ => trimmed(&value),
            };
            format!("{name}{value}")
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// An escaped TEXT value without its CR (written as `\r`), BS and FF.
fn without_dropped_characters(value: &str) -> String {
    let mut kept = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\r' | '\u{8}' | '\u{c}' => {}
            '\\' => match chars.next() {
                Some('r') => {}
                escaped => {
                    kept.push(c);
                    kept.extend(escaped);
                }
            },
            _ => kept.push(c),
        }
    }
    kept
}

fn diff_from(
    baseline: &CalendarEvent,
    current: &CalendarEvent,
    edited: &CalendarEvent,
) -> Map<String, Value> {
    let mut patch = Map::new();

    // `start` is the only property that has no legal way to be absent.
    let baseline_start = baseline.start.as_deref().filter(|s| !s.is_empty());
    let edited_start = edited.start.as_deref().filter(|s| !s.is_empty());
    if edited_start.is_some() && edited_start != baseline_start {
        set(&mut patch, "start", edited_start);
    }
    // A new `timeZone` value can be unsendable. A component states its zone with a
    // `TZID`, not with an RFC 8984 §1.4.8 name. If the document gives no
    // translation, keep the server's zone: do not send it or clear it.
    //
    // A custom identifier (§1.4.8's second form) is sendable next to a `timeZones`
    // entry that defines it. `jmap_ical::maps_time_zone` checks this, as on the
    // create path, and [`diff_time_zones`] adds the entry. An identifier that the
    // document neither names nor defines stays out (for example, a Windows zone
    // from an Exchange invitation, or a solidus-prefixed one with no `VTIMEZONE`).
    let baseline_tz = baseline.time_zone.as_deref().filter(|s| !s.is_empty());
    let edited_tz = edited.time_zone.as_deref().filter(|s| !s.is_empty());
    if maps_time_zone(edited) && baseline_tz != edited_tz {
        set(&mut patch, "timeZone", edited_tz);
    }
    for (property, was, now) in [
        ("title", &baseline.title, &edited.title),
        ("description", &baseline.description, &edited.description),
        ("duration", &baseline.duration, &edited.duration),
        ("status", &baseline.status, &edited.status),
        // Like `status`, this needs only the baseline. Both sides drop a value
        // outside RFC 8984 §4.4.2's two states, so a save that does not change it
        // sends nothing. Clearing it sends `null`, which is the default, the same
        // state as a component with no `TRANSP`.
        (
            "freeBusyStatus",
            &baseline.free_busy_status,
            &edited.free_busy_status,
        ),
        // Both sides drop a colour that is no CSS3 name, so a save keeps a hex colour.
        ("color", &baseline.color, &edited.color),
    ] {
        let was_norm = was.as_deref().filter(|s| !s.is_empty());
        let now_norm = now.as_deref().filter(|s| !s.is_empty());
        if was_norm != now_norm {
            set(&mut patch, property, now_norm);
        }
    }
    diff_description_type(&mut patch, baseline, edited);

    diff_privacy(&mut patch, current, baseline, edited);

    // `priority` is an integer, but otherwise like `status`. Both sides drop a
    // value outside the range of RFC 8984 §4.4.1 and RFC 5545 §3.8.1.9, so a save
    // that does not change it sends nothing. Clearing it sends `null`, which is the
    // default of 0, the same state as a component with no `PRIORITY`.
    if baseline.priority != edited.priority {
        patch.insert(
            "priority".to_owned(),
            edited.priority.map_or(Value::Null, Value::from),
        );
    }

    // The component shows "all day" only as a DATE-valued `DTSTART`. The mapping
    // renders some all-day events as timed (for example, one that starts at 09:00
    // or has a zone). The baseline loses the flag in the same way, so only a real
    // change gets patched.
    if baseline.show_without_time != edited.show_without_time {
        patch.insert(
            "showWithoutTime".to_owned(),
            // Send `null`, not `false`: the RFC 8984 default is false, and
            // removing a property restores its default.
            edited.show_without_time.map_or(Value::Null, Value::Bool),
        );
    }

    diff_locations(&mut patch, current, baseline, edited);
    diff_virtual_locations(&mut patch, current, baseline, edited);
    diff_links(&mut patch, current, baseline, edited);
    diff_web_page(&mut patch, current, baseline, edited);
    diff_keywords(&mut patch, current, baseline, edited);
    diff_alerts(&mut patch, current, baseline, edited);
    diff_recurrence(&mut patch, current, baseline, edited);
    diff_participants(&mut patch, current, baseline, edited);
    diff_overrides(&mut patch, current, baseline, edited);
    patch
}

/// Patches `descriptionContentType` (RFC 8984 §4.2.2) next to a changed
/// `description`.
///
/// The component states a type other than plain text only in an `X-ALT-DESC`
/// line. Evolution's plain text editor removes that line on every save. Thus a
/// save without the line changes the type only when it also changes the text.
/// A changed text gets the type that the component states, or `null` for plain
/// text. A type that has the same meaning as the server's type is not sent.
fn diff_description_type(
    patch: &mut Map<String, Value>,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let Some(description) = patch.get("description") else {
        return;
    };
    // A cleared text has no type, and RFC 8984 §4.2.2's default is plain text.
    let now = if description.is_null() {
        None
    } else {
        description_content_type(edited)
    };
    if description_content_type(baseline) != now {
        set(patch, "descriptionContentType", now.as_deref());
    }
}

/// Patches `privacy` (RFC 8984 §4.4.3, the iCalendar `CLASS`).
///
/// Evolution's editor writes `CLASS` on each save (Options ▸ Classification).
/// Thus the first save of an event without `privacy` patches it to `public`.
/// This write is redundant but correct: `public` and no value are the same state.
/// It occurs one time, because after it the baseline also shows `CLASS`.
///
/// The vocabulary is open. The component cannot show a server value outside the
/// three that `CLASS` can spell, and Evolution then shows public. So for such a
/// value, `public` and no `CLASS` mean "unchanged". Only another classification
/// replaces the server value.
fn diff_privacy(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let now = edited.privacy.as_deref().filter(|s| !s.is_empty());
    if hides_privacy(current) {
        if let Some(chosen) = now.filter(|privacy| !privacy.eq_ignore_ascii_case("public")) {
            set(patch, "privacy", Some(chosen));
        }
        return;
    }
    if baseline.privacy.as_deref().filter(|s| !s.is_empty()) != now {
        set(patch, "privacy", now);
    }
}

/// Whether the server's `privacy` is a value that no `CLASS` can show.
fn hides_privacy(current: &CalendarEvent) -> bool {
    current
        .privacy
        .as_deref()
        .is_some_and(|privacy| !privacy.is_empty() && !known_privacy(privacy))
}

/// Adds the definitions that the custom identifiers in `patch` need.
///
/// RFC 8984 §1.4.8's second form of `TimeZoneId` (solidus-prefixed, made by a
/// server or an Exchange organiser for a zone that no database names) is legal
/// only when the event's §4.7.2 `timeZones` map defines it. Without the
/// definition, the server can refuse the full `CalendarEvent/set`. The other
/// functions write such identifiers and rely on this function. It reads them from
/// the patch, not from `edited`: a zone in `edited` that is not in the patch is
/// not sent.
///
/// The patch adds **one entry at a time** (`timeZones/<pointer>`) and does not
/// replace the property. A `VTIMEZONE` has no space for the `aliases`, `url` or
/// `validUntil` of a server definition, so a replacement deletes data that the
/// user did not see. For the same reason, an identifier that the server already
/// defines stays unchanged. The patch writes the full property only when the
/// server's event has no `timeZones`: RFC 8620 §5.3 requires each path segment
/// before the last to exist, and nothing is there to overwrite.
///
/// This function does not remove definitions that the edit no longer uses. The
/// create path removes them ([`jmap_ical::prune_time_zones`]) because it builds
/// the full map. Here the map is the server's, an unused entry is legal, and a
/// removal is a guess.
pub(crate) fn diff_time_zones(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let mut wanted: BTreeMap<String, Value> = BTreeMap::new();
    for property in ["timeZone", OVERRIDES] {
        // The entries of the property: the property itself, or one entry for
        // each instance.
        let paths: Vec<String> = patch
            .keys()
            .filter(|path| {
                path.as_str() == property
                    || (property == OVERRIDES && path.starts_with(&format!("{OVERRIDES}/")))
            })
            .cloned()
            .collect();
        // The zone of the series, or the zone of each override. `timeZone` is a
        // string, an instance is a patch object, and `recurrenceOverrides` is a
        // map of them, so the shape tells them apart. A `null` names no zone.
        let named: BTreeSet<String> = paths
            .iter()
            .filter_map(|path| patch.get(path))
            .flat_map(|value| match value.as_object() {
                Some(_) if property == "timeZone" => Vec::new(),
                Some(object) if object.values().all(Value::is_object) && !object.is_empty() => {
                    object
                        .values()
                        .filter_map(|instance| custom_zone(instance.get("timeZone")))
                        .collect()
                }
                Some(instance) => custom_zone(instance.get("timeZone")).into_iter().collect(),
                None => custom_zone(Some(value)).into_iter().collect(),
            })
            .collect();
        // The document or the server defines each identifier in the patch, so
        // these lookups succeed. If one fails, remove the property from the
        // patch, as for a zone that the document cannot name. A reference to no
        // definition can cause the server to refuse the full `CalendarEvent/set`.
        if named.iter().any(|tzid| {
            [edited, current]
                .iter()
                .all(|event| time_zone_definition(event, tzid).is_none())
        }) {
            for path in paths {
                patch.remove(&path);
            }
            continue;
        }
        for tzid in named {
            // The server already defines this zone: do not change it.
            if time_zone_definition(current, &tzid).is_some() {
                continue;
            }
            if let Some(definition) = time_zone_definition(edited, &tzid) {
                wanted.insert(tzid, definition.clone());
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    match current.time_zones.is_some() {
        true => {
            for (tzid, definition) in wanted {
                patch.insert(format!("timeZones/{}", escaped(&tzid)), definition);
            }
        }
        false => {
            patch.insert(
                "timeZones".to_owned(),
                Value::Object(wanted.into_iter().collect()),
            );
        }
    }
}

/// Returns the custom `TimeZoneId` that a `timeZone` value states, if any.
///
/// Only RFC 8984 §1.4.8's solidus-prefixed form needs a definition. All readers
/// have the IANA database, and a `null` clears the zone.
fn custom_zone(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|tzid| tzid.starts_with('/'))
        .map(str::to_owned)
}

/// Patches the place of the event. This is the one property that this module
/// patches *into* and does not replace.
///
/// A `LOCATION` is one line of text, and a `GEO` line holds a latitude and a
/// longitude. A JSCalendar Location also holds links, types and a zone, and the
/// event holds a map of them. Thus the patch writes `locations/<key>/name` and
/// `locations/<key>/coordinates` under the server's key, and all other data stays.
///
/// The key comes from the server's event, not from the component. The key goes
/// out and comes back in `X-JMAP-KEY`, but Evolution's editor writes new lines
/// and can drop unknown parameters. The diff compares only the two shown members,
/// and the component has only one place.
///
/// The baseline holds the coordinates as the `GEO` line shows them. A server
/// value with an altitude stays when the user does not move the pin.
///
/// The function first asks [`maps_locations`] about the server's map, as for the
/// recurrence properties. A second place has no line, and the user cannot edit a
/// property that was shown only in part.
fn diff_locations(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let empty = BTreeMap::new();
    let places = current.locations.as_ref().unwrap_or(&empty);
    if !maps_locations(places) {
        return;
    }
    let name = (drawn_name(baseline), drawn_name(edited));
    let pin = (drawn_coordinates(baseline), drawn_coordinates(edited));
    let moved = !same_pin(pin.0, pin.1);
    if name.0 == name.1 && !moved {
        return;
    }
    let Some((key, place)) = places.iter().next() else {
        // The event had no place. RFC 8620 §5.3 requires each path segment before
        // the last to exist, so write the full property.
        patch.insert(
            "locations".to_owned(),
            // Serialising a map from this crate's reader cannot fail: it holds
            // objects with strings only.
            serde_json::to_value(&edited.locations).unwrap_or(Value::Null),
        );
        return;
    };
    // The user cleared the place. If the entry holds only what the lines showed,
    // remove the property (`maps_locations` already makes sure that no second
    // place gets lost). Coordinates that the `GEO` line did not show must stay.
    let shown_only = place.as_object().is_some_and(|place| {
        place.keys().all(|member| match member.as_str() {
            "name" | "@type" => true,
            "coordinates" => pin.0.is_some(),
            _ => false,
        })
    });
    if name.1.is_none() && pin.1.is_none() && shown_only {
        patch.insert("locations".to_owned(), Value::Null);
        // RFC 8984 §4.2.5: `mainLocationId` names an entry of `locations`.
        if current.main_location_id.is_some() {
            patch.insert("mainLocationId".to_owned(), Value::Null);
        }
        return;
    }
    for (member, now, changed) in [
        ("name", name.1, name.0 != name.1),
        ("coordinates", pin.1, moved),
    ] {
        if changed {
            patch.insert(
                place_member(key, member),
                now.map_or(Value::Null, |text| Value::String(text.to_owned())),
            );
        }
    }
}

/// Returns the name of the one place on a component, or `None` if it has none.
fn drawn_name(event: &CalendarEvent) -> Option<&str> {
    drawn_member(event, "name")
}

/// Returns the `geo:` URI of the one place on a component, or `None` if it has
/// none.
fn drawn_coordinates(event: &CalendarEvent) -> Option<&str> {
    drawn_member(event, "coordinates")
}

/// Whether two `geo:` URIs name the same position as a `GEO` line shows it.
///
/// libical writes a `GEO` with six decimals, so Evolution can round a value on
/// each save. A difference below the last printed digit is no move.
fn same_pin(was: Option<&str>, now: Option<&str>) -> bool {
    let position = |uri| {
        let (latitude, longitude) = geo_uri_position(uri)?;
        Some((
            latitude.parse::<f64>().ok()?,
            longitude.parse::<f64>().ok()?,
        ))
    };
    match (was, now) {
        (Some(was), Some(now)) => match (position(was), position(now)) {
            (Some(a), Some(b)) => (a.0 - b.0).abs() <= 5e-7 && (a.1 - b.1).abs() <= 5e-7,
            _ => was == now,
        },
        (was, now) => was == now,
    }
}

fn drawn_member<'a>(event: &'a CalendarEvent, member: &str) -> Option<&'a str> {
    event
        .locations
        .iter()
        .flatten()
        .find_map(|(_, place)| place.get(member)?.as_str().filter(|text| !text.is_empty()))
}

/// Returns the patch path of one member of a place.
fn place_member(key: &str, member: &str) -> String {
    format!("locations/{}/{member}", escaped(key))
}

/// Returns a map key as a patch path segment. RFC 8620 §5.3 uses JSON pointer
/// segments, so a `~` or a `/` in a server key gets escaped (RFC 6901 §3).
fn escaped(key: &str) -> String {
    jmap_proto::text::escape_pointer_segment(key)
}

/// Patches the online places of the event. This is the second property that this
/// module patches *into*, for the same reason as [`diff_locations`].
///
/// RFC 8984 §4.2.6's VirtualLocation holds a `description`, and a `CONFERENCE`
/// line has no space for it. If the patch named `virtualLocations`, it would
/// delete a note that the user did not see. The save writes
/// `virtualLocations/<key>/uri`, `/name` and `/features` (the three members that
/// the line shows), one member at a time. All other members stay.
///
/// A component has one line for each entry (RFC 7986 §5.11). Each line carries
/// its key out and back in an `X-JMAP-KEY`. Position cannot identify the entry:
/// if an editor drops a line that it cannot show, each later conference moves to
/// the wrong entry.
///
/// This function does **not** do two things. A component that names a conference
/// that the server does not name is ambiguous, and a wrong reading causes data
/// loss:
///
/// - **A conference that the component no longer names stays.** A missing line
///   does not show who removed it. Evolution 3.52 has no UI for a conference.
///   Without a real Evolution, this repository cannot find if its editor writes
///   back a property that it does not know. A deletion here can destroy a link
///   that the user did not touch. The cost of the other reading is only that a
///   deletion from a different client comes back on the next sync.
/// - **A conference that the server does not hold is not created.** RFC 8620 §5.3
///   requires each path segment before the last to exist, so the patch cannot
///   write an entry without a server key. Also, a line with an unknown key can be
///   a rewrite of a server entry or a new place. Only the create path, which
///   writes the full property, adds a new conference.
///
/// The function first asks [`maps_virtual_locations`] about the server's map, as
/// for each conditionally mapped property. If the line cannot show an entry in
/// full, the user did not see it, so no difference is an edit by the user.
fn diff_virtual_locations(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let empty = BTreeMap::new();
    let places = current.virtual_locations.as_ref().unwrap_or(&empty);
    if !maps_virtual_locations(places) {
        return;
    }
    let was = baseline.virtual_locations.as_ref().unwrap_or(&empty);
    let now = edited.virtual_locations.as_ref().unwrap_or(&empty);

    for (key, before) in was {
        // The key must be a server key, not only a baseline key. A server key
        // outside RFC 8984 §1.4.4's `Id` grammar does not survive the round trip,
        // so the baseline holds an invented key, which names no entry to patch.
        let (Some(after), true) = (now.get(key), places.contains_key(key)) else {
            continue;
        };
        for member in ["uri", "name", "features"] {
            let before_val = before.get(member);
            let after_val = after.get(member);
            let before_norm = match before_val {
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::Object(m)) if m.is_empty() => None,
                _ => before_val,
            };
            let after_norm = match after_val {
                Some(Value::String(s)) if s.is_empty() => None,
                Some(Value::Object(m)) if m.is_empty() => None,
                _ => after_val,
            };
            if before_norm == after_norm {
                continue;
            }
            match after_norm {
                Some(value) => {
                    patch.insert(member_of(key, member), value.clone());
                }
                // Removing the member restores the RFC 8984 §4.2.6 default: the
                // empty string for `name`, no features for `features`. Never
                // remove `uri`: it is the one required member and the full line,
                // and this crate reads no place from a line without one.
                None if member != "uri" => {
                    patch.insert(member_of(key, member), Value::Null);
                }
                None => {}
            }
        }
    }
}

/// Returns the patch path of one member of one virtual location.
fn member_of(key: &str, member: &str) -> String {
    format!("virtualLocations/{}/{member}", escaped(key))
}

/// Patches the links of the event. This is the third property that this module
/// patches *into*, and the narrowest: only the address goes back.
///
/// A Link (RFC 8984 §1.4.11) holds a `cid` and a `title`, and neither an `ATTACH`
/// nor an `IMAGE` line has space for them. If the patch named `links`, it would
/// delete half of each resource. The save writes `links/<key>/href` under the key
/// of the line, and all other members stay.
///
/// The line shows `contentType` and `size` (as `FMTTYPE` and `SIZE`), but the
/// save does not write them back. This is the one difference from
/// [`diff_virtual_locations`]. They are the *server's* description of the
/// resource, not a field for the user (§1.4.11 calls the size an estimate). An
/// editor often rewrites a line without the parameters that it has no UI for. If
/// the save read this as "the media type was cleared", it would delete server
/// data on an unrelated edit. Thus they are read-only, like `created` and
/// `updated`. The same applies to `rel`, which the property name states, not the
/// line. Evolution does not let the user change the type of a resource, and a
/// picture that an editor without `IMAGE` support rewrites as an attachment must
/// not cause a patch.
///
/// The two limits of [`diff_virtual_locations`] apply for the same reasons: a
/// resource that the component no longer names stays, and a resource that the
/// server does not hold is not created. The second limit is more important here.
/// A file that the user attaches in Evolution is a `file:` URI into a local store.
/// Other clients cannot get it, so `jmap_ical` never reads it. As a Link, it would
/// put a path from the user's home directory in a record that all other clients
/// of the account can read. To send the file, a client must upload it as a blob,
/// and this crate does not do that.
///
/// The check applies to each entry, not to the full property. A patch of the
/// `href` of one entry cannot change a different entry, so a resource that was
/// not shown costs only its own display. The entry must be the one that the line
/// came from, and the server's address identifies it. See
/// [`the_servers_own_entry`].
fn diff_links(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let empty = BTreeMap::new();
    let held = current.links.as_ref().unwrap_or(&empty);
    let was = baseline.links.as_ref().unwrap_or(&empty);
    let now = edited.links.as_ref().unwrap_or(&empty);

    for (key, before) in was {
        // [`diff_web_page`] owns the `URL` line.
        if web_page_href(before).is_some() {
            continue;
        }
        let (Some(after), true) = (now.get(key), the_servers_own_entry(held, key, before)) else {
            continue;
        };
        if before.get("href") == after.get("href") {
            continue;
        }
        // RFC 8984 §1.4.11 requires `href`, and it is the full line. `jmap_ical`
        // reads no resource from a line without one, so no removal is possible.
        if let Some(href) = after.get("href") {
            patch.insert(format!("links/{}/href", escaped(key)), href.clone());
        }
    }
}

/// Patches the "Web Page" of the event: the one `URL` line (RFC 5545 §3.6.1),
/// which `jmap_ical` reads as a link with `rel: "describedby"`.
///
/// Evolution's editor has a field for this line, so a missing line is a removal
/// and a new line is an addition. This is the difference from the other links.
/// The editor writes the line again and can drop its `X-JMAP-KEY`. Thus the
/// server entry is the one with the shown address, not the one with the key.
/// Only `href` goes back, and the `title` and other members stay.
///
/// A second `describedby` link goes out as an `ATTACH` and reads back without
/// its `rel`, so [`diff_links`] handles it.
fn diff_web_page(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let was = shown_web_page(baseline);
    let now = shown_web_page(edited);
    if was.map(|(_, href)| href) == now.map(|(_, href)| href) {
        return;
    }
    let empty = BTreeMap::new();
    let held = current.links.as_ref().unwrap_or(&empty);
    let source = was.and_then(|(_, shown)| {
        held.iter()
            .find(|(_, link)| {
                !crate::attachments::has_blob_id(link) && web_page_href(link) == Some(shown)
            })
            .map(|(key, _)| key)
    });
    match (source, now) {
        (Some(key), Some((_, href))) => {
            patch.insert(
                format!("links/{}/href", escaped(key)),
                Value::String(href.to_owned()),
            );
        }
        // Remove the full property with its last entry, as for `locations`.
        (Some(_), None) if held.len() == 1 => {
            patch.insert("links".to_owned(), Value::Null);
        }
        (Some(key), None) => {
            patch.insert(format!("links/{}", escaped(key)), Value::Null);
        }
        (None, Some((key, href))) if was.is_none() => {
            let link = serde_json::json!({"@type": "Link", "href": href, "rel": DESCRIBEDBY_REL});
            let mut key = key.clone();
            let mut n = 0;
            while held.contains_key(&key) {
                n += 1;
                key = format!("url{n}");
            }
            // RFC 8620 §5.3 requires each path segment before the last to exist.
            match current.links.is_some() {
                true => {
                    patch.insert(format!("links/{}", escaped(&key)), link);
                }
                false => {
                    patch.insert("links".to_owned(), serde_json::json!({ key: link }));
                }
            }
        }
        // The shown line names no server entry, so no patch path is safe.
        _ => {}
    }
}

/// Returns the key and the address of the link that a component shows on its
/// `URL` line.
fn shown_web_page(event: &CalendarEvent) -> Option<(&String, &str)> {
    event
        .links
        .iter()
        .flatten()
        .find_map(|(key, link)| Some((key, web_page_href(link)?)))
}

/// Returns the address of a `describedby` link.
fn web_page_href(link: &Value) -> Option<&str> {
    if link.get("rel")?.as_str()? != DESCRIBEDBY_REL {
        return None;
    }
    link.get("href")?.as_str()
}

/// Returns true if the key of a shown resource is the key of the server entry
/// that it comes from. This check makes `links/<key>/href` safe to send.
///
/// The key alone is not sufficient. [`diff_virtual_locations`] only checks that
/// the server holds the key, because a key outside RFC 8984 §1.4.4's `Id` grammar
/// cannot go on the line and reads back as an invented key. Here an invented key
/// can *collide* with a server key of a different entry. (`jmap_ical` invents keys
/// that the document does not use, so the collision is with an entry that was not
/// shown: one without an address, or one with a `file:` URI that it does not
/// read.) A patch of the `href` of that entry would move a resource that the user
/// did not see and lose the edit of the user.
///
/// Thus the address decides. The baseline is the server's entry after the round
/// trip, and `href` does not change in either direction, so the correct entry is
/// the one with the same address. If the addresses are different, the edit is
/// dropped: as for a conference, this side cannot patch under a key that it
/// invented.
fn the_servers_own_entry(held: &BTreeMap<String, Value>, key: &str, before: &Value) -> bool {
    let Some(resource) = held.get(key) else {
        return false;
    };
    if crate::attachments::has_blob_id(resource) {
        return false;
    }
    resource.get("href") == before.get("href")
}

fn non_empty_map(map: Option<&BTreeMap<String, Value>>) -> Option<&BTreeMap<String, Value>> {
    map.filter(|m| !m.is_empty())
}

/// Patches the tags one at a time, so a tag that a different client added stays.
///
/// A `CATEGORIES` line holds a list of TEXT values, and a JSCalendar keyword is a
/// plain string. The keyword is the key of its entry: the patch sets
/// `keywords/<tag>` to `true` or to `null`. When the save removes each tag, the
/// patch sends `"keywords": null`, which is RFC 8984 §4.2.9's default of no tags
/// (see [`complete`]).
///
/// The baseline is what was shown. A tag that the `CATEGORIES` line cannot carry
/// (see [`jmap_ical::maps_keyword`]) is not in it, so its absence from the edited component
/// is not a removal. When the user adds the same tag, the user's value wins.
///
/// The *edited* side needs no check. Each of its tags comes from a content line,
/// and RFC 8984 accepts any string as a keyword.
///
/// This applies to the series only. An instance that the user edits alone states
/// its own set on its own component, and the override from [`diff_overrides`]
/// carries it. There [`sends_recurrence_override`] asks [`jmap_ical::maps_keyword`] about
/// each tag. If an override holds a refused tag, the save does not touch
/// `recurrenceOverrides` and does not copy the tag.
///
/// The line shows a tag with its spaces normalised. A removal names each key of
/// the server that shows as that tag.
fn diff_keywords(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let empty = BTreeMap::new();
    let was = baseline.keywords.as_ref().unwrap_or(&empty);
    let now = edited.keywords.as_ref().unwrap_or(&empty);
    let path = |tag: &str| format!("{KEYWORDS}/{}", escaped(tag));
    for tag in was.keys().filter(|tag| !now.contains_key(*tag)) {
        let shown_as = |(key, set): &(&String, &Value)| {
            maps_keyword(key, set) && normalize_keyword(key) == *tag
        };
        let mut held = current.keywords.iter().flatten().filter(shown_as);
        let first = held.next().map_or(tag, |(key, _)| key);
        patch.insert(path(first), Value::Null);
        for (key, _) in held {
            patch.insert(path(key), Value::Null);
        }
    }
    for (tag, set) in now {
        if !tag.is_empty() && was.get(tag) != Some(set) {
            patch.insert(path(tag), set.clone());
        }
    }
}

/// Patches each shown reminder by its key, like [`diff_locations`].
///
/// A `VALARM` states all the content of an RFC 8984 Alert that this mapping
/// carries (its action, its trigger and the lines of its `iCalendar` member). Thus
/// a changed reminder goes whole as `alerts/<key>`. A reminder that only a
/// different client changed keeps its value. When the save removes each reminder,
/// the patch sends `"alerts": null`, which is RFC 8984 §4.5.2's default of no
/// reminders (see [`complete`]).
///
/// Some alerts were not shown (one with a member this mapping does not draw, one
/// acknowledged at no UTC time). A reminder that was not shown is never touched.
/// When `useDefaultAlerts` is true, clients ignore the property, so nothing is
/// worth writing. The *edited* side needs no check: each of its alerts comes from
/// a `VALARM` that this crate writes again, key included.
///
/// This applies to the series only. An instance that the user edits alone states
/// its own `VALARM`s, and the override from [`diff_overrides`] carries them. The
/// same `VALARM` rule applies there through [`sends_recurrence_override`], which
/// gets the series so that `useDefaultAlerts` also applies to the reminders of an
/// occurrence.
fn diff_alerts(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    if uses_default_alerts(current) {
        return;
    }
    let edited_alerts = without_old_title(edited.alerts.as_ref(), baseline.title.as_deref());
    if non_empty_map(baseline.alerts.as_ref()) == non_empty_map(edited_alerts.as_ref()) {
        return;
    }
    // A reminder that was not shown stays on the server. Each other reminder is
    // patched by key (RFC 8620 §5.3); [`complete`] joins the entries when the
    // server's event has no reminders.
    let server = current.alerts.as_ref();
    let hidden = |key: &str| {
        server
            .and_then(|server| server.get(key))
            .is_some_and(|alert| drawn_alert(key, alert, None).is_none())
    };
    let shown = baseline.alerts.clone().unwrap_or_default();
    let mut wanted = edited_alerts.unwrap_or_default();
    // A new reminder under the key of a hidden one gets a free key of its own.
    let taken: BTreeSet<String> = server
        .into_iter()
        .flat_map(BTreeMap::keys)
        .chain(shown.keys())
        .chain(wanted.keys())
        .cloned()
        .collect();
    let mut free = (1..)
        .map(|n| format!("a{n}"))
        .filter(|key| !taken.contains(key));
    for key in wanted.keys().cloned().collect::<Vec<_>>() {
        if hidden(&key)
            && !shown.contains_key(&key)
            && let (Some(alert), Some(new_key)) = (wanted.remove(&key), free.next())
        {
            wanted.insert(new_key, alert);
        }
    }
    let keys: BTreeSet<&String> = shown.keys().chain(wanted.keys()).collect();
    for key in keys.into_iter().filter(|key| !hidden(key)) {
        match (shown.get(key), wanted.get(key)) {
            (was, now) if was == now => {}
            (_, Some(alert)) => {
                patch.insert(
                    format!("{ALERTS}/{}", escaped(key)),
                    kept_alert(key, alert, current, baseline),
                );
            }
            (Some(_), None) => {
                patch.insert(format!("{ALERTS}/{}", escaped(key)), Value::Null);
            }
            (None, None) => {}
        }
    }
}

/// The edited reminder `key`, with the server's text where the shown text is the same.
///
/// A `VALARM` shows a recipient name without its final backslashes, so a reminder
/// that goes back whole must not use the shown form. An unchanged reminder goes
/// back as the server has it. A changed reminder keeps each server recipient line
/// whose address and shown name did not change.
fn kept_alert(
    key: &str,
    edited: &Value,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
) -> Value {
    let Some(server) = current.alerts.as_ref().and_then(|alerts| alerts.get(key)) else {
        return edited.clone();
    };
    if baseline.alerts.as_ref().and_then(|alerts| alerts.get(key)) == Some(edited) {
        return server.clone();
    }
    let mut kept = edited.clone();
    let mut unused: Vec<&Value> = alarm_properties(server)
        .into_iter()
        .flatten()
        .filter(|line| recipient(line).is_some())
        .collect();
    if let Some(lines) = kept
        .pointer_mut("/iCalendar/properties")
        .and_then(Value::as_array_mut)
    {
        for line in lines.iter_mut() {
            let Some((name, address)) = recipient(line) else {
                continue;
            };
            let same = unused.iter().position(|server_line| {
                recipient(server_line).is_some_and(|(server_name, server_address)| {
                    server_address == address && server_name.and_then(safe_param_name) == name
                })
            });
            if let Some(index) = same {
                *line = unused.remove(index).clone();
            }
        }
    }
    kept
}

/// The `iCalendar` lines of an Alert.
fn alarm_properties(alert: &Value) -> Option<&Vec<Value>> {
    alert.pointer("/iCalendar/properties")?.as_array()
}

/// The `CN` and the address of an `ATTENDEE` line of an Alert, or `None` for
/// another line.
fn recipient(line: &Value) -> Option<(Option<&str>, &str)> {
    let [name, params, _, value] = line.as_array()?.as_slice() else {
        return None;
    };
    if !name.as_str()?.eq_ignore_ascii_case("attendee") {
        return None;
    }
    let cn = params.get("cn").and_then(Value::as_str);
    Some((cn, value.as_str()?))
}

/// The edited reminders without a reminder text that is the title before the edit.
///
/// The `VALARM` shows the title when the reminder has no text of its own. EDS
/// changes that text with the title, but a program that only changes `SUMMARY`
/// leaves the old title there, and the reader takes it as a text of its own.
/// Only the text goes: the subject and the recipients of a mail stay.
fn without_old_title(
    alerts: Option<&BTreeMap<String, Value>>,
    old_title: Option<&str>,
) -> Option<BTreeMap<String, Value>> {
    let mut alerts = alerts?.clone();
    for alert in alerts.values_mut() {
        let rest = match alert.get("iCalendar").and_then(alarm_lines) {
            Some(lines) if lines.description.is_some() && lines.description == old_title => {
                AlarmLines {
                    description: None,
                    ..lines
                }
                .member()
            }
            _ => continue,
        };
        let Some(alert) = alert.as_object_mut() else {
            continue;
        };
        match rest {
            Some(member) => alert.insert("iCalendar".to_owned(), member),
            None => alert.remove("iCalendar"),
        };
    }
    Some(alerts)
}

/// Replaces the recurrence whole or not at all. The function does not touch it
/// when either side holds a rule that the `RRULE` cannot carry: a server rule
/// would become narrower, and the server can refuse a rule from the save.
fn diff_recurrence(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    if !maps_recurrence(current) || !maps_recurrence(edited) {
        return;
    }
    let parts = |event: &CalendarEvent| event.recurrence_rule.as_ref().map(sorted_parts);
    // A `count` and the date of the last occurrence can be the same rule.
    if parts(baseline) == parts(edited) || parts(&for_eds(baseline)) == parts(&for_eds(edited)) {
        return;
    }
    patch.insert(
        // jscalendarbis §3.3.3: singular `recurrenceRule`, not RFC 8984's
        // plural `recurrenceRules` array.
        RECURRENCE_RULE.to_owned(),
        match &edited.recurrence_rule {
            // Serialising a rule from an `RRULE` cannot fail: it holds strings
            // and numbers.
            Some(rule) => serde_json::to_value(rule).unwrap_or(Value::Null),
            None => Value::Null,
        },
    );
}

/// The rule with each list in one order. The lists are sets, and libical sorts them.
pub(crate) fn sorted_parts(rule: &RecurrenceRule) -> RecurrenceRule {
    let mut rule = rule.clone();
    if let Some(days) = &mut rule.by_day {
        days.sort_by(|a, b| (&a.day, a.nth_of_period).cmp(&(&b.day, b.nth_of_period)));
    }
    for list in [
        &mut rule.by_month_day,
        &mut rule.by_year_day,
        &mut rule.by_week_no,
        &mut rule.by_set_position,
    ] {
        list.iter_mut().for_each(|list| list.sort_unstable());
    }
    for list in [&mut rule.by_second, &mut rule.by_minute, &mut rule.by_hour] {
        list.iter_mut().for_each(|list| list.sort_unstable());
    }
    rule.by_month.iter_mut().for_each(|months| months.sort());
    rule
}

/// Patches the separately named instances one instance at a time. The function
/// does not touch an instance of the save that the server can refuse. Into a
/// server override that the component shows only in part, it writes only the
/// properties that the user changed (see [`OccurrenceEdit`]).
///
/// The main use is the deletion of one occurrence of a recurring event. It reaches
/// EDS as an `EXDATE` on the component and must reach the server as an `excluded`
/// override. Each changed instance gets the entry `recurrenceOverrides/<id>`, so
/// an instance that only a different client changed keeps its value. The removal
/// of that line is a restore: the entry is `null`. [`complete`] joins the entries
/// when the server's event has no instances.
fn diff_overrides(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    // Check the save's overrides, for the same reason as the series'
    // `timeZone`. An instance states its zone with a `TZID`, which RFC 8984 §1.4.8
    // does not always accept as a name. The save skips such an instance, so that
    // the server does not refuse the whole save.
    //
    // Use [`sends_recurrence_override`], not `maps_recurrence_override`, because
    // this save *can* send a zone definition: [`diff_time_zones`] adds a
    // `timeZones` entry for each custom identifier in the patch. Thus §1.4.8
    // accepts an instance in a zone that the document defines.
    let blocked: BTreeSet<&String> = edited
        .recurrence_overrides
        .iter()
        .flatten()
        .filter(|(id, instance)| !sends_recurrence_override(edited, id, instance))
        .map(|(id, _)| id)
        .collect();
    let edited_overrides = overrides_to_send(current, edited);
    let was = non_empty_map(baseline.recurrence_overrides.as_ref());
    let now = non_empty_map(edited_overrides.as_ref());
    let keys: BTreeSet<&String> = was
        .into_iter()
        .chain(now)
        .flat_map(BTreeMap::keys)
        .collect();
    let series_guests = series_guests_after(current, patch);
    let empty = Value::Object(Map::new());
    for key in keys.into_iter().filter(|key| !blocked.contains(key)) {
        let before = was.and_then(|map| map.get(key));
        let after = now.and_then(|map| map.get(key));
        if before == after {
            continue;
        }
        let current_held = current
            .recurrence_overrides
            .as_ref()
            .and_then(|map| map.get(key));
        let value = match after {
            None => {
                if shown_in_part(current, key).is_some()
                    && !is_cut_off(patch, baseline, edited, key)
                {
                    continue;
                }
                Value::Null
            }
            Some(after_val) if excluded(after_val) => after_val.clone(),
            Some(_) => {
                let held = current_held
                    .filter(|held| !excluded(held))
                    .unwrap_or(&empty);
                let before_obj = before.filter(|before| !excluded(before)).unwrap_or(&empty);
                let edit = OccurrenceEdit {
                    current,
                    baseline,
                    edited,
                    before: Some(before_obj),
                    after,
                    series_guests: &series_guests,
                };
                match edit.merged_into(held) {
                    Some(merged) if Some(&merged) != current_held => merged,
                    _ => continue,
                }
            }
        };
        patch.insert(format!("{OVERRIDES}/{}", escaped(key)), value);
    }
}

/// Whether `patch` ends the series before the occurrence `id`, which `edited` no longer has.
///
/// An override outside of the rule is an additional occurrence (RFC 8984 section 4.3.5), so it
/// must go with the rule. A `count` gives no date, but EDS removes an occurrence from a shorter
/// series only if the user deletes it.
fn is_cut_off(
    patch: &Map<String, Value>,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
    id: &str,
) -> bool {
    if !patch.contains_key(RECURRENCE_RULE) {
        return false;
    }
    let count = |event: &CalendarEvent| event.recurrence_rule.as_ref()?.count;
    let rule = edited.recurrence_rule.as_ref();
    match rule.and_then(|rule| rule.until.as_deref()) {
        Some(until) => id > until,
        None => count(edited).is_some_and(|now| count(baseline).is_none_or(|was| now < was)),
    }
}

/// Removes each deletion of an occurrence that is not in `earlier`, if `edited` makes a single
/// event of the series.
///
/// Evolution removes each `EXDATE` that it knows with the rule and the additional dates. One that
/// stays at the start of the single event hides that event.
pub(crate) fn drop_unseen_deletions_of_single_event(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    earlier: &CalendarEvent,
    edited: &CalendarEvent,
) {
    // An `RDATE` reads as an override with no value.
    let repeats = |event: &CalendarEvent| {
        let mut own = event.recurrence_overrides.iter().flatten();
        event.recurrence_rule.is_some() || own.any(|(_, own)| *own == json!({}))
    };
    let keeps_rule = patch
        .get(RECURRENCE_RULE)
        .map_or(current.recurrence_rule.is_some(), |rule| !rule.is_null());
    if keeps_rule || !repeats(earlier) || repeats(edited) {
        return;
    }
    let unseen: Vec<&String> = overrides_left(patch, current)
        .filter(|(id, held)| excluded(held) && !own_value(earlier, id).is_some_and(excluded))
        .map(|(id, _)| id)
        .collect();
    for id in unseen {
        patch.insert(format!("{OVERRIDES}/{}", escaped(id)), Value::Null);
    }
    if let Some(held) = &current.recurrence_overrides {
        no_entries_left(patch, OVERRIDES, held);
    }
}

/// Removes each occurrence after the new end of the series that only a different client changed.
///
/// `base` is the event before the edit. An occurrence of `edited` stays, and one that the rule of
/// `base` does not give. `last` is the start of the last occurrence if the new rule has a `count`.
/// As [`is_cut_off`] says, a removed occurrence would stay as an additional one. For "this and
/// future", its day would then show two times.
///
/// `on_conflict` decides about a change that `shown`, the server's event in EDS, has. The result
/// is false if the save must fail.
#[must_use]
pub(crate) fn drop_unseen_after_end(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    [base, edited, shown]: [&CalendarEvent; 3],
    last: Option<&str>,
    on_conflict: OnConflict,
) -> bool {
    let (Some(was), Some(now)) = (&base.recurrence_rule, &edited.recurrence_rule) else {
        return true;
    };
    if !patch.contains_key(RECURRENCE_RULE) {
        return true;
    }
    if was
        .count
        .zip(now.count)
        .is_some_and(|(was, now)| now >= was)
    {
        return true;
    }
    let Some(end) = now.until.as_deref().or(last) else {
        return true;
    };
    // No other series has an additional occurrence, so its day would be lost.
    let of_rule = RuleOccurrences::of(base);
    let is_cut_off = |id: &str| id > end && of_rule.contains(id);
    let own = |event: &CalendarEvent, id: &str| own_value(event, id).cloned();
    let unseen: Vec<&String> = overrides_left(patch, current)
        .filter(|(id, held)| !excluded(held) && is_cut_off(id))
        .filter(|(id, _)| own(edited, id).is_none())
        .map(|(id, _)| id)
        .collect();
    for id in unseen {
        let is_visible = own(shown, id).is_some_and(|own| own != json!({}));
        match on_conflict {
            OnConflict::Fail if is_visible => return false,
            OnConflict::KeepServer if is_visible => {}
            _ => {
                patch.insert(format!("{OVERRIDES}/{}", escaped(id)), Value::Null);
            }
        }
    }
    if let Some(held) = &current.recurrence_overrides {
        no_entries_left(patch, OVERRIDES, held);
    }
    true
}

/// The server's override `id`, if the component shows it only in part. An
/// example is an override with the answer of one guest.
fn shown_in_part<'a>(current: &'a CalendarEvent, id: &str) -> Option<&'a Value> {
    let held = current.recurrence_overrides.as_ref()?.get(id)?;
    (!sends_recurrence_override(current, id, held)).then_some(held)
}

/// Applies the rules for a received message to the entries of `patch` for the occurrences.
///
/// `shown` is the event before the message, and `stated` is the event that the message states.
///
/// - An override that the component shows only in part keeps its guests, for example an answer.
///   It gets only the [`ORGANIZERS_VALUES`] that the message changes for that occurrence.
/// - A different occurrence gets the guest list that the message states for it. A guest that the
///   message adds to the series does not join, and a guest that leaves the series can stay.
/// - A removed occurrence stays removed: the organizer cancelled it.
/// - A smaller `COUNT` removes no override that the component shows only in part.
pub(crate) fn apply_received_occurrences(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    shown: Option<&CalendarEvent>,
    stated: &CalendarEvent,
) {
    keep_counted_occurrences(patch, current, stated);
    for (id, held) in overrides_left(patch, current) {
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let goes = |value: &Value| value.is_null() || excluded(value);
        if shown_in_part(current, id).is_none() || patch.get(&entry).is_some_and(goes) {
            continue;
        }
        // No component means that the occurrence follows the series again.
        let stated_here = stated
            .recurrence_overrides
            .as_ref()
            .is_some_and(|overrides| overrides.contains_key(id));
        let merged = match patch.remove(&entry) {
            Some(merged) => merged,
            None if stated_here => continue,
            None => Value::Object(Map::new()),
        };
        let changed = shown.map(|shown| changed_values(id, shown, stated));
        if let Some(kept) = changed.and_then(|names| with_values_of(held, &merged, &names))
            && kept != *held
        {
            patch.insert(entry, kept);
        }
    }
    state_guests_of_occurrences(patch, current, stated);
    drop_answers_of_removed_guests(patch, current);
}

/// Takes back what [`is_cut_off`] removed because of a smaller `COUNT` in a received message.
///
/// The organizer does not know the user's own values of an occurrence, for example an answer, so
/// the message has no component for it. The occurrence can still be in the series.
fn keep_counted_occurrences(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    stated: &CalendarEvent,
) {
    let rule = stated.recurrence_rule.as_ref();
    if rule.is_none_or(|rule| rule.count.is_none()) {
        return;
    }
    let entry = |id: &str| format!("{OVERRIDES}/{}", escaped(id));
    let ids = || {
        current
            .recurrence_overrides
            .iter()
            .flatten()
            .map(|(id, _)| id)
    };
    let is_kept = |id: &&String| shown_in_part(current, id).is_some();
    if patch.get(OVERRIDES) == Some(&Value::Null) && ids().any(|id| is_kept(&id)) {
        patch.remove(OVERRIDES);
        patch.extend(ids().map(|id| (entry(id), Value::Null)));
    }
    for id in ids().filter(is_kept) {
        if patch.get(&entry(id)) == Some(&Value::Null) {
            patch.remove(&entry(id));
        }
    }
}

/// The values of an occurrence that the organizer decides. A reminder or a tag is the user's own.
const ORGANIZERS_VALUES: [&str; 8] = [
    START,
    DURATION,
    "title",
    "description",
    "descriptionContentType",
    "status",
    LOCATIONS,
    "virtualLocations",
];

/// The [`ORGANIZERS_VALUES`] that the occurrence `id` has different in `stated` than in
/// `shown`. A new start also names the zone. A new zone beside a start of its own names both.
fn changed_values(id: &str, shown: &CalendarEvent, stated: &CalendarEvent) -> BTreeSet<String> {
    let parts = |event: &CalendarEvent| {
        let overrides = event.recurrence_overrides.as_ref();
        let own = overrides.and_then(|overrides| overrides.get(id)?.as_object().cloned());
        // Serialising an event cannot fail: it holds strings, numbers and JSON values.
        let series = serde_json::to_value(event).unwrap_or(Value::Null);
        (own.unwrap_or_default(), series)
    };
    let ((was, series_was), (now, series_now)) = (parts(shown), parts(stated));
    let mut names: BTreeSet<String> = ORGANIZERS_VALUES
        .into_iter()
        .filter(|name| {
            occurrence_value(id, &was, &series_was, name)
                != occurrence_value(id, &now, &series_now, name)
        })
        .map(str::to_owned)
        .collect();
    let zone = |own| occurrence_value(id, own, &series_now, TIME_ZONE);
    if names.contains(START) || (was.contains_key(START) && zone(&was) != zone(&now)) {
        names.extend([START, TIME_ZONE].map(str::to_owned));
    }
    names
}

/// The override `held` with the values `names` of `merged`, each whole or as paths.
fn with_values_of(held: &Value, merged: &Value, names: &BTreeSet<String>) -> Option<Value> {
    let named = |key: &String| names.contains(key.split('/').next().unwrap_or(key));
    let mut kept = held.as_object()?.clone();
    kept.retain(|key, _| !named(key));
    let new = merged.as_object()?.iter().filter(|(key, _)| named(key));
    kept.extend(new.map(|(key, value)| (key.clone(), value.clone())));
    Some(Value::Object(kept))
}

/// Writes the guest list of an occurrence whole, if `stated` names one and `patch` changes the
/// guests of the series. Without a list of its own, the occurrence would follow that change.
fn state_guests_of_occurrences(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    stated: &CalendarEvent,
) {
    let below = format!("{PARTICIPANTS}/");
    if !patch
        .keys()
        .any(|path| path == PARTICIPANTS || path.starts_with(&below))
    {
        return;
    }
    for (id, instance) in stated.recurrence_overrides.iter().flatten() {
        let held = current
            .recurrence_overrides
            .as_ref()
            .and_then(|overrides| overrides.get(id));
        let Some(guests) = instance.get(PARTICIPANTS) else {
            continue;
        };
        if shown_in_part(current, id).is_some() || !sends_recurrence_override(stated, id, instance)
        {
            continue;
        }
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let base = patch.get(&entry).or(held).and_then(Value::as_object);
        let mut fields = base.cloned().unwrap_or_default();
        fields.retain(|key, _| !key.starts_with(&below));
        fields.insert(PARTICIPANTS.to_owned(), guests.clone());
        patch.insert(entry, Value::Object(fields));
    }
}

/// An edit of an occurrence, merged into its server override so hidden fields
/// and participant pointer patches stay intact.
struct OccurrenceEdit<'a> {
    current: &'a CalendarEvent,
    baseline: &'a CalendarEvent,
    edited: &'a CalendarEvent,
    /// The override in `baseline` and in `edited`.
    before: Option<&'a Value>,
    after: Option<&'a Value>,
    /// The series `participants` after applying the series-level patch.
    series_guests: &'a BTreeMap<String, Value>,
}

impl OccurrenceEdit<'_> {
    /// The server's override `held` with only the properties that the user
    /// changed. `None` if the edit has no safe form.
    fn merged_into(&self, held: &Value) -> Option<Value> {
        let after = self.after?;
        if excluded(after) || excluded(held) {
            return Some(after.clone());
        }
        let (before, after) = (self.before?.as_object()?, after.as_object()?);
        // One path with no parent makes the whole override invalid, so it must not stay.
        // `shown` has each property that the override names, as a whole value.
        let UsableOverride {
            patch: mut merged,
            fields: shown,
        } = usable_override(self.current, held.as_object()?)?;
        let names: BTreeSet<&str> = before
            .keys()
            .chain(after.keys())
            .map(String::as_str)
            .chain([TIME_ZONE])
            .collect();
        let moved = before.get(START) != after.get(START);
        for name in names {
            // A new start is a time in the zone that the save states.
            let in_new_zone = name == TIME_ZONE && moved;
            if before.get(name) == after.get(name) && !in_new_zone {
                continue;
            }
            if name == PARTICIPANTS {
                let plain_without_series = self.series_guests.is_empty()
                    && shown.get(PARTICIPANTS).is_none_or(|value| {
                        draws_override_field(self.current, PARTICIPANTS, value)
                    });
                if !plain_without_series {
                    self.merge_guests(&mut merged, &shown);
                    continue;
                }
            }
            let hidden = shown.get(name).is_some_and(|value| match name {
                LOCATIONS => serde_json::from_value::<Option<_>>(value.clone())
                    .map_or(true, |places| {
                        places.is_some_and(|places| !maps_locations(&places))
                    }),
                TIME_ZONE => false,
                _ => !draws_override_field(self.current, name, value),
            });
            if hidden {
                continue;
            }
            let below = format!("{name}/");
            merged.retain(|key, _| key != name && !key.starts_with(&below));
            if let Some(value) = after.get(name) {
                merged.insert(name.to_owned(), value.clone());
            }
        }
        Some(Value::Object(merged))
    }

    /// Writes the changed guests into `merged`, under the keys of the server.
    /// `shown` has the properties of the server's override as whole values.
    fn merge_guests(&self, merged: &mut Map<String, Value>, shown: &Map<String, Value>) {
        let guests = |fields: Option<&Value>, series: &CalendarEvent| {
            let own = fields.and_then(|fields| fields.get(PARTICIPANTS));
            let mut event = CalendarEvent::default();
            event.participants = match own {
                Some(own) => serde_json::from_value(own.clone()).unwrap_or_default(),
                None => series.participants.clone(),
            };
            event
        };
        let mut held = CalendarEvent::default();
        held.participants = match shown.get(PARTICIPANTS) {
            Some(own) => serde_json::from_value(own.clone()).unwrap_or_default(),
            None => self.current.participants.clone(),
        };
        let mut extra_taken: BTreeSet<String> = self.series_guests.keys().cloned().collect();
        for path in merged.keys() {
            if let Some(segment) = guest_segment(path) {
                extra_taken.insert(unescaped(segment));
            }
        }
        let mut changes = Map::new();
        diff_participants_with_taken(
            &mut changes,
            &held,
            &guests(self.before, self.baseline),
            &guests(self.after, self.edited),
            &extra_taken,
        );
        // The whole value stays whole, and each other change is a path below
        // the guests of the series.
        if let Some(whole) = merged.get_mut(PARTICIPANTS) {
            let mut now = held.participants.unwrap_or_default();
            apply_to_guests(&mut now, changes);
            if now.is_empty() && self.series_guests.is_empty() {
                merged.remove(PARTICIPANTS);
            } else {
                *whole = match now.is_empty() {
                    true => Value::Null,
                    false => Value::Object(now.into_iter().collect()),
                };
            }
            return;
        }
        let old_series = self.current.participants.as_ref();
        for (path, value) in changes {
            // If this guest was also just added to the series in the same save,
            // inherit it from the series rather than duplicating it in the override.
            if !value.is_null()
                && guest_segment(&path)
                    .is_some_and(|seg| path.len() == PARTICIPANTS.len() + 1 + seg.len())
                && let Some(address) = calendar_address(&value)
                && !old_series.is_some_and(|held| holds(held, address))
                && let Some(series_key) = servers_key(self.series_guests, address)
            {
                let mut diff = Map::new();
                diff_participant(
                    &mut diff,
                    series_key,
                    &self.series_guests[series_key],
                    &self.series_guests[series_key],
                    &value,
                );
                for (member_path, member_value) in diff {
                    merged.insert(member_path, member_value);
                }
                continue;
            }
            if let Some(guest) = path.strip_suffix("/roles") {
                for member in ROLE_MEMBERS {
                    merged.remove(&format!("{guest}/{member}"));
                }
            }
            let below = format!("{path}/");
            // A path must not be a prefix of another one (RFC 8984 section 1.4.9).
            merged.retain(|key, _| !key.starts_with(&below));
            if value.is_null()
                && let Some(segment) = guest_segment(&path)
                && path.len() == PARTICIPANTS.len() + 1 + segment.len()
                && !self.series_guests.contains_key(&unescaped(segment))
            {
                merged.remove(&path);
                continue;
            }
            let whole = path
                .rsplit_once('/')
                .and_then(|(guest, member)| Some((merged.get_mut(guest)?, member)));
            match whole {
                Some((Value::Object(guest), member)) => set_member(guest, member, value),
                _ => {
                    merged.insert(path, value);
                }
            }
        }
        prune_redundant_guest_paths(merged, self.series_guests);
        if self.series_guests.is_empty() {
            whole_map(merged, PARTICIPANTS);
        }
    }
}

/// Drops participant member paths in `merged` that now match the series value.
fn prune_redundant_guest_paths(
    merged: &mut Map<String, Value>,
    series_guests: &BTreeMap<String, Value>,
) {
    merged.retain(|path, value| {
        let Some(rest) = path.strip_prefix("participants/") else {
            return true;
        };
        let Some((segment, member)) = rest.split_once('/') else {
            return true;
        };
        if member.contains('/') {
            return true;
        }
        let Some(Value::Object(series_guest)) = series_guests.get(&unescaped(segment)) else {
            return true;
        };
        let series_val = series_guest.get(member);
        let matches = (value.is_null() && series_val.is_none())
            || Some(&*value) == series_val
            || (member == "participationStatus"
                && value.as_str() == Some("needs-action")
                && series_val.is_none());
        !matches
    });
}

/// Rewrites whole `participants` maps in `event.recurrence_overrides` as
/// participant pointer patches against `event.participants` (RFC 8984 section 1.4.9).
pub(crate) fn override_guests_as_paths(event: &mut CalendarEvent) {
    let Some(series_guests) = event.participants.as_ref().filter(|map| !map.is_empty()) else {
        return;
    };
    let mut series_only = CalendarEvent::default();
    series_only.participants = Some(series_guests.clone());
    let mut taken: BTreeSet<String> = series_guests.keys().cloned().collect();
    let Some(overrides) = event.recurrence_overrides.as_mut() else {
        return;
    };
    for instance in overrides.values_mut() {
        let Some(fields) = instance.as_object_mut() else {
            continue;
        };
        let Some(Value::Object(own)) = fields.get(PARTICIPANTS) else {
            continue;
        };
        let Ok(own_map) =
            serde_json::from_value::<BTreeMap<String, Value>>(Value::Object(own.clone()))
        else {
            continue;
        };
        let mut edited = CalendarEvent::default();
        edited.participants = Some(own_map);
        let mut changes = Map::new();
        diff_participants_with_taken(&mut changes, &series_only, &series_only, &edited, &taken);
        if changes.is_empty() {
            continue;
        }
        fields.remove(PARTICIPANTS);
        for (path, value) in changes {
            if let Some(segment) = guest_segment(&path) {
                taken.insert(unescaped(segment));
            }
            fields.insert(path, value);
        }
    }
}

/// Adds guests newly added to the series into any unedited server override that
/// stores a whole `participants` map containing all earlier series guests.
///
/// Overrides that explicitly omitted a series guest or cleared `participants`
/// with `null` stay untouched.
pub(crate) fn propagate_new_series_guests(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    edited_guest_overrides: &BTreeSet<String>,
) {
    let series_guests = series_guests_after(current, patch);
    let empty = BTreeMap::new();
    let old_series = current.participants.as_ref().unwrap_or(&empty);
    let added: Vec<(&String, &Value)> = series_guests
        .iter()
        .filter(|(_, participant)| {
            calendar_address(participant).is_some_and(|address| !holds(old_series, address))
        })
        .collect();
    if added.is_empty() {
        return;
    }
    for (id, held) in overrides_left(patch, current) {
        if edited_guest_overrides.contains(id) {
            continue;
        }
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let base_override = patch.get(&entry).unwrap_or(held);
        let Some(base_fields) = base_override.as_object() else {
            continue;
        };
        let Some(Value::Object(own_guests)) = base_fields.get(PARTICIPANTS) else {
            continue;
        };
        let has_all_series_guests =
            old_series
                .iter()
                .all(|(key, guest)| match calendar_address(guest) {
                    Some(address) => own_guests.values().any(|other| {
                        calendar_address(other).is_some_and(|a| a.eq_ignore_ascii_case(address))
                    }),
                    None => own_guests.contains_key(key),
                });
        if !has_all_series_guests {
            continue;
        }
        let mut updated_guests = own_guests.clone();
        let mut changed = false;
        for (series_key, participant) in &added {
            let Some(address) = calendar_address(participant) else {
                continue;
            };
            let present = updated_guests.values().any(|other| {
                calendar_address(other).is_some_and(|a| a.eq_ignore_ascii_case(address))
            });
            if present {
                continue;
            }
            let key = if !updated_guests.contains_key(*series_key) {
                (*series_key).clone()
            } else {
                (1..)
                    .map(|n| format!("p{n}"))
                    .find(|candidate| !updated_guests.contains_key(candidate))
                    .expect("an unbounded range always has a free key")
            };
            updated_guests.insert(key, (*participant).clone());
            changed = true;
        }
        if changed {
            let mut updated_fields = base_fields.clone();
            updated_fields.insert(PARTICIPANTS.to_owned(), Value::Object(updated_guests));
            patch.insert(entry, Value::Object(updated_fields));
        }
    }
}

/// The series `participants` map after applying `patch` to `current`.
fn series_guests_after(
    current: &CalendarEvent,
    patch: &Map<String, Value>,
) -> BTreeMap<String, Value> {
    let mut guests = current.participants.clone().unwrap_or_default();
    match patch.get(PARTICIPANTS) {
        Some(whole) => {
            guests = serde_json::from_value(whole.clone()).unwrap_or_default();
        }
        None => {
            let below = format!("{PARTICIPANTS}/");
            let changes = patch
                .iter()
                .filter(|(path, _)| path.starts_with(&below))
                .map(|(path, value)| (path.clone(), value.clone()))
                .collect();
            apply_to_guests(&mut guests, changes);
        }
    }
    guests
}

/// Applies the paths of [`diff_participants`] to `guests`.
fn apply_to_guests(guests: &mut BTreeMap<String, Value>, changes: Map<String, Value>) {
    for (path, value) in changes {
        let mut segments = path.split('/').skip(1);
        let Some(key) = segments.next().map(unescaped) else {
            continue;
        };
        match (segments.next(), value) {
            (None, Value::Null) => {
                guests.remove(&key);
            }
            (None, guest) => {
                guests.insert(key, guest);
            }
            (Some(member), value) => {
                if let Some(Value::Object(guest)) = guests.get_mut(&key) {
                    set_member(guest, member, value);
                }
            }
        }
    }
}

fn set_member(guest: &mut Map<String, Value>, member: &str, value: Value) {
    if member == "roles" {
        for replaced in ROLE_MEMBERS {
            guest.remove(replaced);
        }
    }
    match value {
        Value::Null => {
            guest.remove(member);
        }
        value => {
            guest.insert(member.to_owned(), value);
        }
    }
}

/// Removes the paths of an override below a guest that is not in `series`, the
/// guests of the series. RFC 8984 section 1.4.9 makes such an override invalid.
///
/// With no guest in the series, a path cannot name a guest at all. The guests of
/// the occurrence then become one whole value.
fn drop_paths_to_missing_guests(
    fields: &mut Map<String, Value>,
    series: Option<&BTreeMap<String, Value>>,
) {
    fields.retain(|path, _| {
        guest_segment(path).is_none_or(|segment| {
            path.len() == PARTICIPANTS.len() + 1 + segment.len()
                || series.is_some_and(|guests| guests.contains_key(&unescaped(segment)))
        })
    });
    if series.is_none_or(BTreeMap::is_empty) {
        whole_map(fields, PARTICIPANTS);
    }
}

/// The escaped key of the guest that the path names, or is below.
fn guest_segment(path: &str) -> Option<&str> {
    path.strip_prefix(PARTICIPANTS)?
        .strip_prefix('/')?
        .split('/')
        .next()
}

/// The key that [`escaped`] gave the segment for.
pub(crate) fn unescaped(segment: &str) -> String {
    segment.replace("~1", "/").replace("~0", "~")
}

const OVERRIDES: &str = "recurrenceOverrides";

const RECURRENCE_RULE: &str = "recurrenceRule";

/// The server's overrides, or none if `patch` removes them all with one entry.
///
/// No patch path can be below another one (RFC 8620 section 5.3).
fn overrides_left<'a>(
    patch: &Map<String, Value>,
    current: &'a CalendarEvent,
) -> impl Iterator<Item = (&'a String, &'a Value)> + use<'a> {
    let held = current.recurrence_overrides.as_ref();
    let left = held.filter(|_| !patch.contains_key(OVERRIDES));
    left.into_iter().flatten()
}

/// Makes the patch of [`diff_mapped`] ready to send: one entry for a keyed map
/// that the event does not have, and the zone definitions.
pub(crate) fn complete(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    edited: &CalendarEvent,
) {
    drop_answers_of_removed_guests(patch, current);
    for (property, held) in [
        (OVERRIDES, &current.recurrence_overrides),
        (ALERTS, &current.alerts),
        (KEYWORDS, &current.keywords),
        (PARTICIPANTS, &current.participants),
    ] {
        match held {
            None => whole_map(patch, property),
            Some(held) => no_entries_left(patch, property, held),
        }
    }
    whole_set_for_star(patch, KEYWORDS, current.keywords.as_ref());
    state_values_without_parents(patch, current);
    diff_time_zones(patch, current, edited);
}

/// Makes a value of an occurrence whole if `patch` removes the parent of its path, for example the
/// place of the series. The occurrence then shows the same as before.
///
/// RFC 8984 section 1.4.9 makes a path with no parent invalid, and Stalwart refuses the update.
/// For guests, see [`drop_answers_of_removed_guests`].
fn state_values_without_parents(patch: &mut Map<String, Value>, current: &CalendarEvent) {
    let property = |path: &str| path.split('/').next().unwrap_or(path).to_owned();
    let of_series = |(path, _): &(&String, &Value)| property(path) != OVERRIDES;
    let series_patch: Map<String, Value> = patch
        .iter()
        .filter(of_series)
        .map(|(path, value)| (path.clone(), value.clone()))
        .collect();
    let Some(changed) = usable_override(current, &series_patch) else {
        return;
    };
    let mut whole = Vec::new();
    for (id, held) in overrides_left(patch, current) {
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let Some(fields) = patch.get(&entry).unwrap_or(held).as_object() else {
            continue;
        };
        let mut stated = fields.clone();
        for (name, after) in changed
            .fields
            .iter()
            .filter(|(name, _)| *name != PARTICIPANTS)
        {
            let below = format!("{name}/");
            let mut own = fields.clone();
            own.retain(|path, _| path.starts_with(&below));
            if own.is_empty() || has_parents(after, &own) {
                continue;
            }
            stated.retain(|path, _| !path.starts_with(&below));
            let own = usable_override(current, &own);
            match own.and_then(|mut own| own.fields.remove(name)) {
                Some(Value::Object(members)) if !members.is_empty() => {
                    stated.insert(name.clone(), Value::Object(members));
                }
                _ => {}
            }
        }
        if stated != *fields {
            whole.push((entry, Value::Object(stated)));
        }
    }
    patch.extend(whole);
}

/// Whether the parent of each path of `own` exists in `value`, the property that they are below.
fn has_parents(value: &Value, own: &Map<String, Value>) -> bool {
    own.keys().all(|path| {
        let mut segments = path.split('/').skip(1).map(unescaped).peekable();
        let mut parent = Some(value);
        while let Some(segment) = segments.next() {
            if segments.peek().is_some() {
                parent = parent.and_then(|parent| parent.get(&segment));
            }
        }
        parent.is_some_and(Value::is_object)
    })
}

/// Keeps each override valid when `patch` removes a guest from the series (see
/// [`drop_paths_to_missing_guests`]).
fn drop_answers_of_removed_guests(patch: &mut Map<String, Value>, current: &CalendarEvent) {
    let held = current.participants.clone().unwrap_or_default();
    let guests = series_guests_after(current, patch);
    if held.keys().all(|key| guests.contains_key(key)) {
        return;
    }
    for (id, held) in overrides_left(patch, current) {
        let entry = format!("{OVERRIDES}/{}", escaped(id));
        let Some(fields) = patch.get(&entry).unwrap_or(held).as_object() else {
            continue;
        };
        let mut kept = fields.clone();
        drop_paths_to_missing_guests(&mut kept, Some(&guests));
        if kept != *fields {
            patch.insert(entry, Value::Object(kept));
        }
    }
}

pub(crate) const ALERTS: &str = "alerts";
const KEYWORDS: &str = "keywords";

/// The fields of an occurrence whose entries each side can change on its own.
///
/// The guests are such a field too, but an override can name them by paths.
const ENTRY_LISTS: [&str; 2] = [KEYWORDS, ALERTS];
pub(crate) const PARTICIPANTS: &str = "participants";

/// The members that replace `roles` (jscalendarbis-25 §3.4.6). A save writes `roles`,
/// and the client adds these, so an old value must not stay.
const ROLE_MEMBERS: [&str; 2] = ["isOwner", "role"];
const LOCATIONS: &str = "locations";

/// Replaces the entries that remove each server entry of the map `property`
/// with one `null` for the property, its default (an empty map).
fn no_entries_left(patch: &mut Map<String, Value>, property: &str, held: &BTreeMap<String, Value>) {
    let paths: Vec<String> = held
        .keys()
        .map(|key| format!("{property}/{}", escaped(key)))
        .collect();
    let prefix = format!("{property}/");
    let only_removals = patch
        .iter()
        .filter(|(path, _)| path.starts_with(&prefix))
        .all(|(path, value)| value.is_null() && paths.contains(path));
    if !paths.is_empty()
        && only_removals
        && paths
            .iter()
            .all(|path| patch.get(path) == Some(&Value::Null))
    {
        for path in &paths {
            patch.remove(path);
        }
        patch.insert(property.to_owned(), Value::Null);
    }
}

/// Joins the entries for single members of the map `property` into one entry.
///
/// RFC 8620 §5.3: the parent of a patch path must exist. A server event with no
/// map has no member to remove, so a `null` entry is dropped.
fn whole_map(patch: &mut Map<String, Value>, property: &str) {
    let prefix = format!("{property}/");
    let keys: Vec<String> = patch
        .keys()
        .filter(|path| path.starts_with(&prefix))
        .cloned()
        .collect();
    let mut members = Map::new();
    for path in keys {
        let value = patch.remove(&path).unwrap_or(Value::Null);
        if !value.is_null() {
            let key = path[prefix.len()..].replace("~1", "/").replace("~0", "~");
            members.insert(key, value);
        }
    }
    if !members.is_empty() {
        patch.insert(property.to_owned(), Value::Object(members));
    }
}

/// The overrides of the save, without the `CLASS:PUBLIC` that the editor writes
/// on an occurrence of a series whose `privacy` no `CLASS` can show.
///
/// The series component has no `CLASS` line then, so each detached occurrence
/// seems to change the privacy to public. A server override that states a
/// privacy for the occurrence keeps the value of the save.
fn overrides_to_send(
    current: &CalendarEvent,
    edited: &CalendarEvent,
) -> Option<BTreeMap<String, Value>> {
    let mut overrides = edited.recurrence_overrides.clone()?;
    if !hides_privacy(current) {
        return Some(overrides);
    }
    let server = current.recurrence_overrides.as_ref();
    for (id, instance) in &mut overrides {
        let stated = server
            .and_then(|server| server.get(id))
            .is_some_and(|instance| instance.get("privacy").is_some());
        let Some(fields) = instance.as_object_mut() else {
            continue;
        };
        let public = fields
            .get("privacy")
            .and_then(Value::as_str)
            .is_some_and(|privacy| privacy.eq_ignore_ascii_case("public"));
        if public && !stated {
            fields.remove("privacy");
        }
    }
    Some(overrides)
}

/// Patches the guest list one guest and one member at a time, and also the
/// organizer.
///
/// The address identifies a guest. The reader gives invented keys (`p1`, `p2`,
/// ...) to the guests on a component, and the server uses its own keys. Thus the
/// function finds each shown address in the server's event and writes the change
/// into that entry: `participants/<key>/<member>` for the members that an
/// `ATTENDEE` line shows. A `sendTo`, an `invitedBy` or a scheduling sequence next
/// to them stays. An address that was not shown is a guest that the user added,
/// under a key that the server does not use. A shown address that the component no
/// longer names is a guest that the user removed. Unlike a conference (see
/// [`diff_virtual_locations`]), a missing line *is* a deletion here: the user edits
/// the guest list in Evolution's meeting editor.
///
/// The function compares roles in the way that Stalwart and Fastmail store them
/// (both tested live). No roles is RFC 8984 §4.4.6's default of `attendee`, and
/// `attendee` next to `owner` is dropped. Thus the organizer that Evolution also
/// lists as a guest matches the server's organizer with only `owner`. Without
/// this, each save would patch the roles back. The function ignores the
/// `ATTENDEE`-only members of a participant that the server holds with only
/// `owner`. The component shows such an organizer only as an `ORGANIZER` line, so
/// the values that Evolution writes on the guest line that it adds do not come
/// from the server. An organizer that the server holds with `owner` and
/// `attendee` has a guest line, and its own answer is patched.
///
/// When the roles change, the patch writes them whole. It keeps each server role
/// that no `ROLE` parameter can state.
/// It also keeps the `owner` role of a second owner, which the component shows
/// only as an `ATTENDEE` line.
///
/// The function ignores an address that the server has under more than one key:
/// the component merged them, so no single entry is the one that the user edited.
fn diff_participants(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
) {
    diff_participants_with_taken(patch, current, baseline, edited, &BTreeSet::new());
}

fn diff_participants_with_taken(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    baseline: &CalendarEvent,
    edited: &CalendarEvent,
    extra_taken: &BTreeSet<String>,
) {
    let empty = BTreeMap::new();
    let held = current.participants.as_ref().unwrap_or(&empty);
    let was = by_address(baseline);
    let now = by_address(edited);

    let mut changes = Map::new();
    for (address, before) in &was {
        let Some(key) = servers_key(held, address) else {
            continue;
        };
        match now
            .iter()
            .find(|(other, _)| other.eq_ignore_ascii_case(address))
        {
            Some((_, after)) => diff_participant(&mut changes, key, &held[key], before, after),
            None => {
                changes.insert(format!("participants/{}", escaped(key)), Value::Null);
            }
        }
    }
    // An occurrence can have a guest of its own under a key that the series does not use.
    let own_keys = current
        .recurrence_overrides
        .iter()
        .flat_map(BTreeMap::values)
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .filter_map(|path| Some(unescaped(guest_segment(path)?)));
    let mut taken: BTreeSet<String> = held
        .keys()
        .cloned()
        .chain(own_keys)
        .chain(extra_taken.iter().cloned())
        .collect();
    let added: Vec<&Value> = now
        .iter()
        .filter(|(address, after)| {
            let shown = was
                .iter()
                .any(|(other, _)| other.eq_ignore_ascii_case(address));
            // An organizer that is no participant can join the guest list.
            !shown || on_guest_list(after) && !holds(held, address)
        })
        .map(|(_, participant)| *participant)
        .collect();

    patch.extend(changes);
    for participant in added {
        let key = (1..)
            .map(|n| format!("p{n}"))
            .find(|key| !taken.contains(key))
            .expect("an unbounded range always has a free key");
        patch.insert(format!("{PARTICIPANTS}/{key}"), participant.clone());
        taken.insert(key);
    }

    let organizer = |event: &CalendarEvent| event.organizer_calendar_address.clone();
    if !organizer(baseline)
        .unwrap_or_default()
        .eq_ignore_ascii_case(&organizer(edited).unwrap_or_default())
    {
        patch.insert(
            "organizerCalendarAddress".to_owned(),
            organizer(edited).map_or(Value::Null, Value::String),
        );
    }
}

/// Adds an entry to `edits` for each organizer that is on the guest list only
/// in `edited`.
///
/// The `ORGANIZER` line gives `base` a participant that the server can lack, so
/// [`diff_participants`] alone does not see that the organizer is a new guest.
pub(crate) fn add_joined_organizer(
    edits: &mut Map<String, Value>,
    base: &CalendarEvent,
    edited: &CalendarEvent,
) {
    let now = by_address(edited);
    for (key, before) in base.participants.iter().flatten() {
        let joined = calendar_address(before).is_some_and(|address| {
            now.iter().any(|(other, after)| {
                other.eq_ignore_ascii_case(address)
                    && !on_guest_list(before)
                    && on_guest_list(after)
            })
        });
        if joined {
            // Only the roles: a different client can change the name.
            edits.insert(
                format!("{PARTICIPANTS}/{}/roles", escaped(key)),
                Value::Null,
            );
        }
    }
}

/// Writes the changed members of one guest as paths into the server entry `key`.
fn diff_participant(
    changes: &mut Map<String, Value>,
    key: &str,
    held: &Value,
    before: &Value,
    after: &Value,
) {
    let path = |member: &str| format!("participants/{}/{member}", escaped(key));
    let (roles_before, roles_after) = (roles_of(before), roles_of(after));
    if roles_before != roles_after {
        let mut roles: Map<String, Value> = participant_roles(held)
            .into_iter()
            .filter(|role| !spells(role) || hidden_owner(role, &roles_before))
            .map(|role| (role, Value::Bool(true)))
            .collect();
        roles.extend(
            after
                .get("roles")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .map(|(role, set)| (role.clone(), set.clone())),
        );
        changes.insert(path("roles"), Value::Object(roles));
    }
    let attends = on_guest_list(before) && on_guest_list(after);
    for member in [
        "name",
        "sentBy",
        "kind",
        "participationStatus",
        "expectReply",
    ] {
        // The ORGANIZER line also carries CN and SENT-BY.
        if !matches!(member, "name" | "sentBy") && !attends {
            continue;
        }
        let value = after.get(member);
        if before.get(member) != value {
            changes.insert(path(member), value.cloned().unwrap_or(Value::Null));
        }
    }
}

/// Whether `patch` changes a guest's `participationStatus`.
pub(crate) fn changes_a_participation_status(patch: &Map<String, Value>) -> bool {
    patch
        .keys()
        .any(|path| path.ends_with("/participationStatus"))
}

/// Removes from `patch` each change of a guest's answer back to "no answer yet".
pub(crate) fn keep_given_answers(patch: &mut Map<String, Value>) {
    patch.retain(|path, value| {
        !(path.starts_with("participants/")
            && path.ends_with("/participationStatus")
            && (value.is_null() || value == "needs-action"))
    });
}

/// States who actually answered for a guest, when this save changes a guest's
/// `participationStatus` and the guest's address is not one of `own` (a save on a
/// shared or delegated account, item 261(a)). `acting` is the address of the
/// identity that made the save; the patch names it as the guest's `sentBy`
/// (RFC 8984 §4.4.5), unless the save already states one. Evolution gives
/// delegated answers no `SENT-BY` of their own, so the organizer could not
/// otherwise tell the guest's own answer from one a delegate gave (RFC 5545
/// §3.2.18).
pub(crate) fn mark_delegated_answers(
    patch: &mut Map<String, Value>,
    current: &CalendarEvent,
    own: &[String],
    acting: &str,
) {
    let held = current.participants.as_ref();
    let keys: Vec<String> = patch
        .keys()
        .filter_map(|path| {
            let (key, member) = path.strip_prefix("participants/")?.rsplit_once('/')?;
            (member == "participationStatus").then(|| key.to_owned())
        })
        .collect();
    for escaped_key in keys {
        let sent_by_path = format!("participants/{escaped_key}/sentBy");
        if patch.contains_key(&sent_by_path) {
            continue;
        }
        let address = held
            .into_iter()
            .flatten()
            .find(|(key, _)| escaped(key) == escaped_key)
            .and_then(|(_, participant)| calendar_address(participant));
        let Some(address) = address else {
            continue;
        };
        if own.contains(&crate::address_key(address)) {
            continue;
        }
        patch.insert(sent_by_path, Value::String(acting.to_owned()));
    }
}

/// Returns the part of `event` that the patch entry `path` with `value` changes,
/// for the conflict check of a save with a base copy.
///
/// The key of a guest differs between the base copy and the server's event,
/// so a guest is named by its address: `participants/<address>/<member>`. A guest
/// with no address keeps its key. An entry of a different keyed map, for example
/// `locations`, keeps its path: the patch names it by the server's key. The start, its
/// zone and the all-day flag are one unit: each has a different meaning without the others.
/// Every other property is one unit.
pub(crate) fn conflict_unit(path: &str, value: &Value, event: &CalendarEvent) -> String {
    let mut segments = path.splitn(3, '/');
    let property = segments.next().unwrap_or(path);
    match property {
        "participants" => {
            let Some(segment) = segments.next() else {
                return path.to_owned();
            };
            let held = event
                .participants
                .iter()
                .flatten()
                .find(|(key, _)| escaped(key) == segment)
                .map(|(_, participant)| participant);
            let Some(address) = calendar_address(held.unwrap_or(value)) else {
                return path.to_owned();
            };
            let mut unit = format!("participants/{}", escaped(&address.to_ascii_lowercase()));
            if let Some(member) = segments.next() {
                unit.push('/');
                unit.push_str(member);
            }
            unit
        }
        "locations" | "virtualLocations" | "links" | ALERTS | OVERRIDES | KEYWORDS => {
            path.to_owned()
        }
        TIME_ZONE | ALL_DAY => START.to_owned(),
        _ => property.to_owned(),
    }
}

/// Returns the participants of an event by address, in the order of the event.
fn by_address(event: &CalendarEvent) -> Vec<(&str, &Value)> {
    event
        .participants
        .iter()
        .flatten()
        .filter_map(|(_, participant)| Some((calendar_address(participant)?, participant)))
        .collect()
}

/// Returns the server key for `address`, or `None` if the server has no key or
/// more than one key for it.
fn servers_key<'a>(held: &'a BTreeMap<String, Value>, address: &str) -> Option<&'a str> {
    let mut keys = held.iter().filter(|(_, participant)| {
        calendar_address(participant).is_some_and(|other| other.eq_ignore_ascii_case(address))
    });
    match (keys.next(), keys.next()) {
        (Some((key, _)), None) => Some(key),
        _ => None,
    }
}

/// Returns true if the server has at least one key for `address`.
fn holds(held: &BTreeMap<String, Value>, address: &str) -> bool {
    held.values().any(|participant| {
        calendar_address(participant).is_some_and(|other| other.eq_ignore_ascii_case(address))
    })
}

/// Returns the roles of a participant in the form that both known servers store:
/// no roles is `attendee`, and `attendee` next to `owner` is removed.
fn roles_of(participant: &Value) -> BTreeSet<String> {
    let mut roles = participant_roles(participant);
    if roles.is_empty() {
        roles.insert("attendee".to_owned());
    }
    if roles.contains(OWNER_ROLE) {
        roles.remove("attendee");
    }
    roles
}

/// Returns true if the component has an `ATTENDEE` line for the participant.
/// An organizer that also attends has one, so its own answer is a member edit.
fn on_guest_list(participant: &Value) -> bool {
    let roles = participant_roles(participant);
    roles.is_empty() || roles.iter().any(|role| role != OWNER_ROLE)
}

/// Returns true for the `owner` role of a guest that the component showed with no
/// `ORGANIZER` line. Only the first owner gets that line, so a second owner looks
/// like a plain guest.
fn hidden_owner(role: &str, shown: &BTreeSet<String>) -> bool {
    role == OWNER_ROLE && !shown.contains(OWNER_ROLE)
}

/// Returns true if the component can state the role: the role of the `ORGANIZER`
/// line, or a role that a `ROLE` parameter states.
fn spells(role: &str) -> bool {
    role == OWNER_ROLE
        || PARTICIPANT_ROLES
            .iter()
            .any(|(spelled, _)| *spelled == role)
}

fn set(patch: &mut Map<String, Value>, property: &str, value: Option<&str>) {
    patch.insert(
        property.to_owned(),
        value.map_or(Value::Null, |value| Value::String(value.to_owned())),
    );
}

/// The `COMMENT` and `X-` lines that Evolution shows from an `iCalendar` member, as name and value.
pub(crate) fn drawn_lines(member: Option<&Value>) -> Vec<(String, String)> {
    member_entries(member)
        .filter(|entry| is_drawn(entry))
        .filter_map(|entry| {
            Some((
                entry[0].as_str()?.to_ascii_lowercase(),
                entry[3].as_str()?.to_owned(),
            ))
        })
        .collect()
}

/// The `iCalendar` member with the lines of `edited` and the entries of `held` that Evolution
/// does not show. `null` when no entry is left.
pub(crate) fn member_with_lines(held: Option<&Value>, edited: Option<&Value>) -> Value {
    let properties: Vec<Value> = member_entries(held)
        .filter(|entry| !is_drawn(entry))
        .chain(member_entries(edited).filter(|entry| is_drawn(entry)))
        .cloned()
        .collect();
    let mut member = match held.and_then(Value::as_object) {
        Some(held) => held.clone(),
        None => Map::from_iter([
            ("@type".to_owned(), json!("ICalComponent")),
            ("name".to_owned(), json!("vevent")),
        ]),
    };
    let only_entries = member
        .keys()
        .all(|key| matches!(key.as_str(), "@type" | "name" | "properties"));
    if properties.is_empty() && only_entries {
        return Value::Null;
    }
    member.insert("properties".to_owned(), Value::Array(properties));
    Value::Object(member)
}

fn member_entries(member: Option<&Value>) -> impl Iterator<Item = &Value> {
    member
        .and_then(|member| member.get("properties"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Whether Evolution shows `entry` as a line. [`drawn_passthrough`] decides.
fn is_drawn(entry: &Value) -> bool {
    let mut probe = CalendarEvent::default();
    probe.extra.insert(
        "iCalendar".to_owned(),
        json!({"@type": "ICalComponent", "properties": [entry]}),
    );
    !drawn_passthrough(&probe).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stalwart refuses the path `keywords/*`.
    #[test]
    fn a_tag_that_is_a_star_goes_out_in_the_whole_set() {
        let event = |tags: Value| -> CalendarEvent {
            serde_json::from_value(serde_json::json!({
                "@type": "Event", "title": "T", "start": "2026-01-15T09:00:00", "keywords": tags
            }))
            .unwrap()
        };
        let patch = diff(
            &event(serde_json::json!({"work": true, "old": true})),
            &event(serde_json::json!({"work": true, "*": true})),
        );
        let whole = serde_json::json!({"keywords": {"work": true, "*": true}});
        assert_eq!(Value::Object(patch), whole);
    }

    #[test]
    fn libical_trims_each_value_after_the_first_colon_outside_quotes() {
        assert_eq!(through_libical("LOCATION: Room 42 "), "LOCATION:Room 42");
        assert_eq!(
            through_libical("LOCATION;ALTREP=\"http://x.example/\":  Room 42 "),
            "LOCATION;ALTREP=\"http://x.example/\":Room 42"
        );
    }

    #[test]
    fn libical_splits_a_category_at_an_escaped_comma_and_trims_each_part() {
        assert_eq!(through_libical("CATEGORIES:a\\, b, c "), "CATEGORIES:a,b,c");
    }

    #[test]
    fn libical_drops_carriage_return_backspace_and_form_feed() {
        assert_eq!(through_libical("SUMMARY:a\u{8}b\u{c}c\rd"), "SUMMARY:abcd");
        assert_eq!(through_libical("SUMMARY:a\\rb\\nc"), "SUMMARY:ab\\nc");
    }

    #[test]
    fn a_pin_moved_only_in_longitude_is_a_move() {
        assert!(!same_pin(Some("geo:52.1,13.1"), Some("geo:52.1,13.2")));
        assert!(!same_pin(Some("geo:52.1,13.1"), Some("geo:52.2,13.1")));
        assert!(same_pin(
            Some("geo:52.1234567,13"),
            Some("geo:52.123457,13.000000")
        ));
    }

    #[test]
    fn a_pin_that_names_no_position_is_compared_as_text() {
        assert!(same_pin(Some("geo:a,b"), Some("geo:a,b")));
        assert!(!same_pin(Some("geo:a,b"), Some("geo:a,c")));
    }

    #[test]
    fn an_empty_map_of_instances_gets_no_null_from_a_patch_without_instances() {
        let mut patch = Map::from_iter([("title".to_owned(), json!("a"))]);
        no_entries_left(&mut patch, OVERRIDES, &BTreeMap::new());
        assert_eq!(patch, Map::from_iter([("title".to_owned(), json!("a"))]));
    }

    #[test]
    fn the_removal_of_each_instance_of_the_server_is_one_null() {
        let held = BTreeMap::from([
            ("2026-01-16T09:00:00".to_owned(), json!({"excluded": true})),
            ("2026-01-17T09:00:00".to_owned(), json!({"title": "b"})),
        ]);
        let mut both = Map::from_iter([
            (format!("{OVERRIDES}/2026-01-16T09:00:00"), Value::Null),
            (format!("{OVERRIDES}/2026-01-17T09:00:00"), Value::Null),
        ]);
        no_entries_left(&mut both, OVERRIDES, &held);
        assert_eq!(both, Map::from_iter([(OVERRIDES.to_owned(), Value::Null)]));
        // One instance stays on the server, so each removal stays an entry.
        let mut one = Map::from_iter([(format!("{OVERRIDES}/2026-01-16T09:00:00"), Value::Null)]);
        no_entries_left(&mut one, OVERRIDES, &held);
        assert_eq!(one.len(), 1);
        assert!(one.contains_key(&format!("{OVERRIDES}/2026-01-16T09:00:00")));
    }

    #[test]
    fn instances_of_an_event_with_no_instances_are_one_entry() {
        let mut patch = Map::from_iter([
            (
                format!("{OVERRIDES}/2026-01-16T09:00:00"),
                json!({"excluded": true}),
            ),
            (format!("{OVERRIDES}/a~1b~0c"), Value::Null),
        ]);
        whole_map(&mut patch, OVERRIDES);
        assert_eq!(
            patch,
            Map::from_iter([(
                OVERRIDES.to_owned(),
                json!({"2026-01-16T09:00:00": {"excluded": true}})
            )])
        );
    }
}
