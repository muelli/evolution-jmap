// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! JSCalendar [`CalendarEvent`] and iCalendar `VEVENT` conversions.
//!
//! Maps core calendar properties between JSCalendar and iCalendar: UID,
//! SUMMARY, DESCRIPTION, DTSTART, DURATION, STATUS, TRANSP, PRIORITY,
//! CLASS, LOCATION, CATEGORIES, RRULE, VALARM, virtualLocations, links,
//! and recurrence exceptions (EXDATE, RDATE, RECURRENCE-ID).
//! Preserves unmodeled properties without data loss.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;

use calcard::common::{IanaParse, IanaString, PartialDateTime, timezone::Tz};
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarParameter,
    ICalendarParameterName, ICalendarParameterValue, ICalendarProperty, ICalendarValue,
    ICalendarValueType, Uri,
};
use calcard::{Entry, Parser};
use jmap_proto::calendars::{CalendarEvent, NDay, RecurrenceRule};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde_json::{Map, Value, json};

use crate::error::ICalError;
use crate::rule_cost::is_too_large;

/// Parameter carrying JSCalendar `uid` when iCalendar `UID` holds the JMAP ID.
const X_JMAP_UID: &str = "X-JMAP-UID";

/// Parameter carrying map keys to preserve patch-in-place semantics across conversions.
pub(crate) const X_JMAP_KEY: &str = "X-JMAP-KEY";

/// Default location key when `X-JMAP-KEY` is omitted.
const INVENTED_KEY: &str = "l1";

/// Key prefix for virtual locations without `X-JMAP-KEY`.
const INVENTED_CONFERENCE_KEY: &str = "v";

/// The line on which Google Calendar states the Google Meet link of an event.
const GOOGLE_CONFERENCE: &str = "X-GOOGLE-CONFERENCE";

/// The key of the virtual location read from an `X-GOOGLE-CONFERENCE` line.
/// The entry under this key goes back on that line too.
pub const GOOGLE_CONFERENCE_KEY: &str = "x-google-conference";

/// Key prefix for links without `X-JMAP-KEY`.
const INVENTED_LINK_KEY: &str = "k";

/// Key prefix for alerts without an explicit UID.
const INVENTED_ALERT_KEY: &str = "a";

/// The kinds of reminder this mapping reads and draws: the iCalendar `ACTION`
/// (RFC 5545 §3.8.6.1) of each. RFC 8984 §4.5.2 has `display` and `email`; a sound
/// is a `display` Alert with an `ACTION:AUDIO` line in its `iCalendar` member, as
/// Stalwart stores one. `PROCEDURE` and other actions are not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlarmAction {
    Display,
    Audio,
    Email,
}

/// The `PRODID` of every calendar this crate emits.
pub const PRODID: &str = "-//evolution-jmap//JMAP calendar backend//EN";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub component_type: ICalendarComponentType,
    pub entries: Vec<ICalendarEntry>,
    pub children: Vec<Component>,
}

impl Component {
    pub fn new(name: &str) -> Self {
        let component_type = ICalendarComponentType::parse(name.as_bytes())
            .unwrap_or_else(|| ICalendarComponentType::Other(name.to_ascii_uppercase()));
        Self {
            component_type,
            entries: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn with(mut self, entry: ICalendarEntry) -> Self {
        self.entries.push(entry);
        self
    }

    pub fn with_child(mut self, child: Component) -> Self {
        self.children.push(child);
        self
    }

    fn write_into(&self, out: &mut String) {
        write!(out, "BEGIN:{}\r\n", self.component_type.as_str()).unwrap();
        for entry in &self.entries {
            write_entry(entry, out);
        }
        for child in &self.children {
            child.write_into(out);
        }
        write!(out, "END:{}\r\n", self.component_type.as_str()).unwrap();
    }

    pub fn to_ics(&self) -> String {
        let mut out = String::new();
        self.write_into(&mut out);
        fold_overlong_lines(out)
    }
}

pub use jmap_proto::text::{MAX_LINE_OCTETS, caret_decoded, caret_encoded, fold_overlong_lines};

/// Write one content line. A URI value (RFC 5545 Section 3.3.13) is written
/// as is: calcard escapes it like TEXT, so `;` and `,` would get a
/// backslash that libical and Evolution keep in the URL.
fn write_entry(entry: &ICalendarEntry, out: &mut String) {
    let [ICalendarValue::Uri(Uri::Location(uri))] = entry.values.as_slice() else {
        entry.write_to(out).unwrap();
        return;
    };
    let mut bare = entry.clone();
    bare.values.clear();
    let mut line = String::new();
    bare.write_to(&mut line).unwrap();
    let head = line.strip_suffix("\r\n").unwrap_or(&line);
    out.push_str(head);
    if !head.ends_with(':') {
        out.push(':');
    }
    out.extend(uri.chars().filter(|c| !c.is_control()));
    out.push_str("\r\n");
}

/// A property with a URI value (RFC 5545 Section 3.3.13), written without
/// TEXT escapes.
pub fn make_uri_entry(name: &str, value: &str) -> ICalendarEntry {
    let prop = ICalendarProperty::parse(name.as_bytes())
        .unwrap_or_else(|| ICalendarProperty::Other(name.to_ascii_uppercase()));
    ICalendarEntry::new(prop).with_value(ICalendarValue::Uri(Uri::Location(value.to_owned())))
}

pub fn make_entry(name: &str, value: &str) -> ICalendarEntry {
    let prop = ICalendarProperty::parse(name.as_bytes())
        .unwrap_or_else(|| ICalendarProperty::Other(name.to_ascii_uppercase()));
    ICalendarEntry::new(prop).with_value(ICalendarValue::Text(value.to_owned()))
}

pub trait EntryExt {
    fn with_named_param(self, name: &str, value: &str) -> Self;
    fn with_named_params<I, S>(self, name: &str, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>;
    fn with_uri_params<I, S>(self, name: ICalendarParameterName, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>;
    fn with_sent_by(self, participant: &Value) -> Self;
}

impl EntryExt for ICalendarEntry {
    fn with_named_param(self, name: &str, value: &str) -> Self {
        self.with_named_params(name, [value])
    }

    fn with_named_params<I, S>(mut self, name: &str, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let param_name = ICalendarParameterName::try_parse(name.as_bytes())
            .unwrap_or_else(|| ICalendarParameterName::Other(name.to_ascii_uppercase()));
        for val in values {
            self.params.push(ICalendarParameter::new(
                param_name.clone(),
                ICalendarParameterValue::Text(caret_encoded(val.as_ref())),
            ));
        }
        self
    }

    fn with_uri_params<I, S>(mut self, name: ICalendarParameterName, values: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for uri in values {
            self.params.push(ICalendarParameter::new(
                name.clone(),
                ICalendarParameterValue::Uri(Uri::Location(uri.into())),
            ));
        }
        self
    }

    fn with_sent_by(mut self, participant: &Value) -> Self {
        if let Some(uri) = sent_by_uri(participant) {
            self.params.push(ICalendarParameter::new(
                ICalendarParameterName::SentBy,
                ICalendarParameterValue::Uri(Uri::Location(uri)),
            ));
        }
        self
    }
}

pub fn rrule_entry(rrule_str: &str) -> Option<ICalendarEntry> {
    let raw = format!("BEGIN:VEVENT\r\nRRULE:{rrule_str}\r\nEND:VEVENT\r\n");
    let mut parser = Parser::new(&raw);
    let Entry::ICalendar(mut calendar) = parser.entry() else {
        return None;
    };
    let mut component = calendar.components.pop()?;
    let idx = component
        .entries
        .iter()
        .position(|entry| entry.name == ICalendarProperty::Rrule)?;
    Some(component.entries.swap_remove(idx))
}

/// The JSCalendar spelling of `Etc/UTC`, the one the client and the mock use.
const UTC: &str = "Etc/UTC";

/// libical's record, on the `VTIMEZONE` it builds, of which IANA zone that
/// component describes. It is not standard, but it is universal in this
/// neighbourhood: libical writes it for every builtin zone, and libical is
/// what puts the components Evolution saves together in the first place.
const X_LIC_LOCATION: &str = "X-LIC-LOCATION";

/// The property that ties an edited instance to the series it belongs to: the
/// start of the occurrence it stands in for (RFC 5545 §3.8.4.4), which is
/// exactly the key of a JSCalendar `recurrenceOverrides` entry.
const RECURRENCE_ID: &str = "RECURRENCE-ID";

/// The weekdays a `BYDAY` names, in their iCalendar spelling (RFC 5545
/// §3.3.10). JSCalendar's `day` (RFC 8984 §4.3.3) is the same closed set in
/// lowercase, so the two differ only in case, and a value outside it is
/// dropped rather than passed through in the other format's clothes.
pub(crate) const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

/// JSCalendar `status` values and their iCalendar `STATUS` spelling. Both sets
/// are closed, so a value outside this table is dropped rather than passed
/// through in the other format's clothes.
pub const STATUSES: [(&str, &str); 3] = [
    ("confirmed", "CONFIRMED"),
    ("cancelled", "CANCELLED"),
    ("tentative", "TENTATIVE"),
];

/// JSCalendar `freeBusyStatus` values (RFC 8984 §4.4.2) and their iCalendar
/// `TRANSP` spelling (RFC 5545 §3.8.2.7): whether the event blocks the time it
/// occupies, which is Evolution's "Show Time as". Both sets are closed, so a
/// value outside this table is dropped rather than passed through in the other
/// format's clothes.
///
/// The two also agree about what a *missing* value means: RFC 8984 defaults the
/// property to `busy` and RFC 5545 defaults `TRANSP` to `OPAQUE`, which is the
/// same state. So a component with no line on it says exactly what an event with
/// no property does, and neither direction has to invent one.
pub const FREE_BUSY_STATUSES: [(&str, &str); 2] = [("free", "TRANSPARENT"), ("busy", "OPAQUE")];

/// The importances both formats admit: RFC 8984 §4.4.1's `priority` and RFC 5545
/// §3.8.1.9's `PRIORITY` are the same integer with the same meaning: 0
/// undefined, 1 highest, 9 lowest. This range crosses digit for digit and a
/// value outside it is dropped, as a value outside a closed vocabulary is.
///
/// The two also agree that 0 and no value at all are the same state. That does
/// *not* make 0 something to leave off: an event whose `priority` the server
/// states as 0 is written `PRIORITY:0` and read straight back, so the round trip
/// is the identity and the save path has nothing to explain. What it does mean is
/// that clearing the field (`"priority": null`) and setting it to 0 ask a server
/// for the same thing.
pub const PRIORITIES: std::ops::RangeInclusive<i64> = 0..=9;

/// JSCalendar `privacy` values (RFC 8984 §4.4.3) and their iCalendar `CLASS`
/// spelling (RFC 5545 §3.8.1.3): how much of the event may be shared with other
/// calendar users, which is Evolution's Options ▸ Classification.
///
/// The same three-step scale in both formats, in the same order: everything may
/// be shared, only the time may be, nothing may. Each value crosses to the
/// other format's spelling of itself. Neither vocabulary is *closed* (RFC 5545
/// admits an x-name or an iana-token, RFC 8984 a registered or vendor value) and
/// neither says how a value in one becomes a value in the other, so a value
/// outside this table is dropped rather than passed through in the other format's
/// clothes.
///
/// The two also agree about what a *missing* value means: both default to public.
/// That does not make public something to leave off: see [`PRIVACIES`]'s reader
/// [`read_privacy`] and the writer in `vevent_of`, where an event the server
/// states as public is written `CLASS:PUBLIC` and read straight back. Evolution's
/// appointment editor sets `CLASS` on *every* save from its Classification menu,
/// so a baseline rendered without the line would differ from what EDS hands back
/// on every save of such an event rather than once.
pub const PRIVACIES: [(&str, &str); 3] = [
    ("public", "PUBLIC"),
    ("private", "PRIVATE"),
    ("secret", "CONFIDENTIAL"),
];

/// The CSS3 colour names (Section 4.3 of CSS Color Module Level 3), the only
/// `color` values both RFC 7986 Section 5.9 and RFC 8984 Section 4.2.11 admit.
pub const CSS3_COLOR_NAMES: [&str; 147] = [
    "aliceblue",
    "antiquewhite",
    "aqua",
    "aquamarine",
    "azure",
    "beige",
    "bisque",
    "black",
    "blanchedalmond",
    "blue",
    "blueviolet",
    "brown",
    "burlywood",
    "cadetblue",
    "chartreuse",
    "chocolate",
    "coral",
    "cornflowerblue",
    "cornsilk",
    "crimson",
    "cyan",
    "darkblue",
    "darkcyan",
    "darkgoldenrod",
    "darkgray",
    "darkgreen",
    "darkgrey",
    "darkkhaki",
    "darkmagenta",
    "darkolivegreen",
    "darkorange",
    "darkorchid",
    "darkred",
    "darksalmon",
    "darkseagreen",
    "darkslateblue",
    "darkslategray",
    "darkslategrey",
    "darkturquoise",
    "darkviolet",
    "deeppink",
    "deepskyblue",
    "dimgray",
    "dimgrey",
    "dodgerblue",
    "firebrick",
    "floralwhite",
    "forestgreen",
    "fuchsia",
    "gainsboro",
    "ghostwhite",
    "gold",
    "goldenrod",
    "gray",
    "green",
    "greenyellow",
    "grey",
    "honeydew",
    "hotpink",
    "indianred",
    "indigo",
    "ivory",
    "khaki",
    "lavender",
    "lavenderblush",
    "lawngreen",
    "lemonchiffon",
    "lightblue",
    "lightcoral",
    "lightcyan",
    "lightgoldenrodyellow",
    "lightgray",
    "lightgreen",
    "lightgrey",
    "lightpink",
    "lightsalmon",
    "lightseagreen",
    "lightskyblue",
    "lightslategray",
    "lightslategrey",
    "lightsteelblue",
    "lightyellow",
    "lime",
    "limegreen",
    "linen",
    "magenta",
    "maroon",
    "mediumaquamarine",
    "mediumblue",
    "mediumorchid",
    "mediumpurple",
    "mediumseagreen",
    "mediumslateblue",
    "mediumspringgreen",
    "mediumturquoise",
    "mediumvioletred",
    "midnightblue",
    "mintcream",
    "mistyrose",
    "moccasin",
    "navajowhite",
    "navy",
    "oldlace",
    "olive",
    "olivedrab",
    "orange",
    "orangered",
    "orchid",
    "palegoldenrod",
    "palegreen",
    "paleturquoise",
    "palevioletred",
    "papayawhip",
    "peachpuff",
    "peru",
    "pink",
    "plum",
    "powderblue",
    "purple",
    "red",
    "rosybrown",
    "royalblue",
    "saddlebrown",
    "salmon",
    "sandybrown",
    "seagreen",
    "seashell",
    "sienna",
    "silver",
    "skyblue",
    "slateblue",
    "slategray",
    "slategrey",
    "snow",
    "springgreen",
    "steelblue",
    "tan",
    "teal",
    "thistle",
    "tomato",
    "turquoise",
    "violet",
    "wheat",
    "white",
    "whitesmoke",
    "yellow",
    "yellowgreen",
];

/// The RFC 8984 §4.4.6 `sendTo` method whose URI is what iCalendar puts on an
/// `ATTENDEE`: iMIP (RFC 6047) is scheduling by mail, and its address is the
/// `mailto:` an RFC 5545 §3.3.3 CAL-ADDRESS is in practice. A participant
/// reachable only some other way (a web form, a phone number) has no line to
/// go on, so it is left off.
const IMIP: &str = "imip";

/// The role that makes a participant the event's organizer. RFC 8984 §4.4.6 has
/// no `organizer` property: the owner of the event is a participant like any
/// other, holding this role, where RFC 5545 §3.8.4.3 states it on a line of its
/// own.
pub const OWNER_ROLE: &str = "owner";

/// What a participant has replied: RFC 8984 §4.4.6's `participationStatus` and
/// RFC 5545 §3.2.12's `PARTSTAT`, which for a `VEVENT` admit the same five
/// answers under the same names. A value outside them is dropped rather than
/// passed through in the other format's clothes.
pub const PARTICIPATION_STATUSES: [(&str, &str); 5] = [
    ("needs-action", "NEEDS-ACTION"),
    ("accepted", "ACCEPTED"),
    ("declined", "DECLINED"),
    ("tentative", "TENTATIVE"),
    ("delegated", "DELEGATED"),
];

/// The parts a participant plays that iCalendar has a `ROLE` for (RFC 8984
/// §4.4.6, RFC 5545 §3.2.16), **in precedence order**: RFC 8984's `roles` is a
/// set and a `ROLE` parameter is one value, so a guest who is both an attendee
/// and an optional one is written as the optional one: the narrower statement
/// is the one the user needs, and `attendee` is iCalendar's default anyway.
///
/// `owner` is not here: it is the [`ORGANIZER`](OWNER_ROLE) line rather than a
/// role on the guest list.
pub const PARTICIPANT_ROLES: [(&str, &str); 5] = [
    ("chair", "CHAIR"),
    ("informational", "NON-PARTICIPANT"),
    ("optional", "OPT-PARTICIPANT"),
    ("required", "REQ-PARTICIPANT"),
    ("attendee", "REQ-PARTICIPANT"),
];

/// The ways of taking part in an event held online: RFC 8984 §4.2.6's
/// `features` and RFC 7986 §6.3's `FEATURE` parameter, which name the same seven
/// things in the same words and differ only in case. So each crosses to the
/// other format's spelling of itself, and a value outside the table is dropped
/// rather than passed through in the other format's clothes.
///
/// In this order on the line, whatever order the Set holds them in, so that a
/// re-rendering is stable: the save path diffs against a re-rendering of what
/// the server holds.
pub const CONFERENCE_FEATURES: [(&str, &str); 7] = [
    ("audio", "AUDIO"),
    ("chat", "CHAT"),
    ("feed", "FEED"),
    ("moderator", "MODERATOR"),
    ("phone", "PHONE"),
    ("screen", "SCREEN"),
    ("video", "VIDEO"),
];

/// The `rel` (RFC 8288) that makes a link a picture of the event rather than a
/// document attached to it: RFC 8984 §1.4.11 lets `display` be set only when
/// the relation is this one, and it is what sends a link to `IMAGE` (RFC 7986
/// §5.10) instead of `ATTACH`.
pub const ICON_REL: &str = "icon";

/// The `rel` (RFC 8288) that makes a link the event's web address (`URL`,
/// RFC 5545 §3.8.4.6; draft-ietf-calext-jscalendar-icalendar §2.3.43 and §3.4).
pub const DESCRIBEDBY_REL: &str = "describedby";

/// What a picture of the event is for: RFC 8984 §1.4.11's `display` and RFC 7986
/// §6.1's `DISPLAY` parameter, which name the same four intentions in the same
/// words and differ only in case: another crossing where nothing is lost.
///
/// A value outside the table is dropped rather than passed through in the other
/// format's clothes, and dropping it is the *safe* direction here: §6.1 requires
/// a reader that meets a `DISPLAY` it does not know to show no image at all,
/// where the absent parameter means its default of `BADGE`.
pub const LINK_DISPLAYS: [(&str, &str); 4] = [
    ("badge", "BADGE"),
    ("graphic", "GRAPHIC"),
    ("fullsize", "FULLSIZE"),
    ("thumbnail", "THUMBNAIL"),
];

/// The characters RFC 6838 §4.2 admits in a media type's name after the first,
/// which is what RFC 5545 §3.2.8's `FMTTYPE` is made of. Everything outside
/// them: a `;` that would start another parameter, a `:` that would end them
/// all, a space, a line break: makes the type unwritable.
pub const RESTRICTED_NAME_CHARS: [char; 9] = ['!', '#', '$', '&', '-', '^', '_', '.', '+'];

/// What sort of participant it is: RFC 8984 §4.4.6's `kind` and RFC 5545
/// §3.2.3's `CUTYPE`. The two vocabularies say the same four things and differ
/// in one word: a JSCalendar `location` is iCalendar's `ROOM`. iCalendar's
/// `UNKNOWN` is not written: an event that says nothing about a participant's
/// kind gets no parameter, which is the same state.
pub const PARTICIPANT_KINDS: [(&str, &str); 4] = [
    ("individual", "INDIVIDUAL"),
    ("group", "GROUP"),
    ("resource", "RESOURCE"),
    ("location", "ROOM"),
];

/// The JSCalendar properties that this mapping covers. When you save an edited
/// iCalendar object, change only these properties on the server.
///
/// The mapping covers five of them only in part. [`maps_locations`],
/// [`maps_virtual_locations`], [`maps_alerts`], [`maps_recurrence_rule`] and
/// [`maps_recurrence_override`] say whether the iCalendar object showed the
/// value.
///
/// For `locations`, `virtualLocations`, `links` and `participants`, patch the
/// members of an entry (`locations/<key>/name`), not the whole entry. The entry
/// can have members that iCalendar does not show. An `X-JMAP-KEY` parameter
/// carries the key of the entry.
pub const MAPPED_PROPERTIES: &[&str] = &[
    "title",
    "description",
    "start",
    "timeZone",
    "duration",
    "showWithoutTime",
    "status",
    "freeBusyStatus",
    "priority",
    "privacy",
    "color",
    "locations",
    "virtualLocations",
    "links",
    "keywords",
    "alerts",
    "recurrenceRule",
    "recurrenceOverrides",
    "participants",
    "organizerCalendarAddress",
];

/// The event properties that one occurrence of a series can restate.
///
/// [`maps_recurrence_override`] accepts only these keys, and `excluded`, in a
/// `recurrenceOverrides` patch. An occurrence has its own `VEVENT`, which states
/// each of these properties again. `locations` and `participants` count only when
/// the `LOCATION` and `ATTENDEE` lines state the whole value.
///
/// `useDefaultAlerts` and `showWithoutTime` are not here, because they apply to
/// the whole series.
pub const OVERRIDE_PROPERTIES: &[&str] = &[
    "title",
    "description",
    "start",
    "timeZone",
    "duration",
    "status",
    "freeBusyStatus",
    "priority",
    "privacy",
    "color",
    "keywords",
    "alerts",
    "locations",
    "participants",
];

/// Whether an iCalendar object can show `locations` well enough to save an edit.
///
/// Returns true if the map has at most one non-empty string-named location entry.
pub fn maps_locations(locations: &BTreeMap<String, Value>) -> bool {
    let mut entries = locations.iter();
    let Some((key, location)) = entries.next() else {
        return true;
    };
    entries.next().is_none()
        && !key.is_empty()
        && location.is_object()
        && matches!(location.get("name"), None | Some(Value::String(_)))
}

/// Whether an iCalendar object can show `virtualLocations` well enough to save an edit.
///
/// Returns true if all entries have non-empty keys, valid conference URIs, and valid features.
pub fn maps_virtual_locations(locations: &BTreeMap<String, Value>) -> bool {
    locations.iter().all(|(key, location)| {
        !key.is_empty()
            && drawn_conference(key, location).is_some()
            && matches!(location.get("name"), None | Some(Value::String(_)))
            && match location.get("features") {
                None => true,
                Some(Value::Object(features)) => features.iter().all(|(feature, held)| {
                    held == &Value::Bool(true)
                        && CONFERENCE_FEATURES
                            .iter()
                            .any(|(jscalendar, _)| jscalendar == feature)
                }),
                Some(_) => false,
            }
    })
}

/// The entries of `event.locations`, yielding `event.main_location_id` first
/// when it names an existing entry, followed by the map in key order.
fn ordered_locations(event: &CalendarEvent) -> impl Iterator<Item = (&String, &Value)> {
    let locations = event.locations.as_ref();
    let main = locations
        .zip(event.main_location_id.as_ref())
        .and_then(|(map, id)| map.get_key_value(id.as_str()));
    main.into_iter().chain(locations.into_iter().flatten())
}

/// The place a component shows: the key of the entry it comes from, and the
/// name to write on the `LOCATION` line.
///
/// Prefers the entry named by `mainLocationId` (RFC 8984 4.2.5, jscalendarbis
/// 3.2.6) when it has a non-empty `name`, falling back to the first named entry
/// in key order.
pub fn drawn_place(event: &CalendarEvent) -> Option<(&String, &str)> {
    ordered_locations(event).find_map(|(key, location)| Some((key, place_name(location)?)))
}

/// The place whose coordinates a component writes on its `GEO` line: the key
/// of the entry, then latitude and longitude as the `geo:` URI spells them.
///
/// Prefers the entry named by `mainLocationId` when it has readable
/// coordinates, falling back to the first entry in key order with readable
/// coordinates, as `GEO` can occur only once (RFC 5545 3.6.1). Altitude and
/// URI parameters have no `GEO` form.
pub fn drawn_geo(event: &CalendarEvent) -> Option<(&String, &str, &str)> {
    ordered_locations(event).find_map(|(key, location)| {
        let (latitude, longitude) = geo_uri_position(location.get("coordinates")?.as_str()?)?;
        Some((key, latitude, longitude))
    })
}

/// Latitude and longitude of a `geo:` URI (RFC 5870), or `None` when the text
/// is not one or a value is out of range.
pub fn geo_uri_position(uri: &str) -> Option<(&str, &str)> {
    let scheme = uri.get(..4)?;
    if !scheme.eq_ignore_ascii_case("geo:") {
        return None;
    }
    let position = uri[4..].split(';').next()?;
    let mut parts = position.split(',');
    let (latitude, longitude) = (parts.next()?, parts.next()?);
    let third = parts.next();
    if parts.next().is_some() || third.is_some_and(|altitude| altitude.parse::<f64>().is_err()) {
        return None;
    }
    valid_position(latitude, longitude).then_some((latitude, longitude))
}

/// Whether two texts are a decimal latitude and longitude in range.
fn valid_position(latitude: &str, longitude: &str) -> bool {
    let number = |text: &str| {
        text.parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && !text.contains(['e', 'E', 'n', 'N', 'i', 'I']))
    };
    matches!(
        (number(latitude), number(longitude)),
        (Some(lat), Some(lon)) if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)
    )
}

/// The `name` of one Location, or `None` if absent, empty, or non-text.
pub fn place_name(location: &Value) -> Option<&str> {
    location
        .get("name")?
        .as_str()
        .filter(|name| !name.is_empty())
}

/// Whether a single keyword tag can be represented on a `CATEGORIES` line.
///
/// Refuses non-boolean values, empty/whitespace-only tags, and tags containing CR.
/// [`read_keywords`] reads an accepted tag back as [`normalize_keyword`] gives it.
pub fn maps_keyword(tag: &str, set: &Value) -> bool {
    set == &Value::Bool(true) && !tag.trim().is_empty() && !tag.contains('\r')
}

/// The tags to write on the `CATEGORIES` line, in sorted set order.
pub fn drawn_tags(event: &CalendarEvent) -> Vec<&str> {
    event
        .keywords
        .iter()
        .flatten()
        .filter(|(tag, set)| maps_keyword(tag, set))
        .map(|(tag, _)| tag.as_str())
        .collect()
}

/// Whether `alerts` can be faithfully represented as `VALARM` components.
///
/// Returns true if `useDefaultAlerts` is not set and every alert is drawable
/// (`display`, `audio`, or `email` with an `OffsetTrigger` or `AbsoluteTrigger`).
pub fn maps_alerts(event: &CalendarEvent) -> bool {
    !uses_default_alerts(event)
        && event
            .alerts
            .iter()
            .flatten()
            .all(|(key, alert)| drawn_alert(key, alert, None).is_some())
}

/// Whether the event says its reminders are the user's own defaults rather than
/// the ones it carries (RFC 8984 §4.5.1). Checks [`CalendarEvent::use_default_alerts`]
/// first and falls back to [`CalendarEvent::extra`]; nothing here writes it, and
/// the only question asked of it is whether it is `true`.
pub fn uses_default_alerts(event: &CalendarEvent) -> bool {
    event.use_default_alerts == Some(true)
        || event.extra.get("useDefaultAlerts") == Some(&Value::Bool(true))
}

/// One entry of `alerts` as the `VALARM` that states it, or `None` for a reminder
/// this mapping cannot put on the document. The single point [`maps_alerts`] and
/// [`drawn_alarms`] agree through, so an alert cannot be called covered and then
/// left off.
///
/// RFC 5545 §3.6.6 requires a `DESCRIPTION` on a DISPLAY and an EMAIL alarm, and
/// RFC 8984 gives an Alert no text. The text is the one in the Alert's `iCalendar`
/// member (see [`alarm_lines`]), else `summary`, the event's own title. An event
/// with no title and no reminder text writes no `DESCRIPTION`: the reminder still
/// fires. So the title puts no condition on whether the alert is covered, and
/// [`maps_alerts`] asks without it.
pub fn drawn_alert(key: &str, alert: &Value, summary: Option<&str>) -> Option<Component> {
    let alert = alert.as_object()?;
    if !names_map_entry(key) {
        return None;
    }
    // Every member of the object has to be one of the five drawn, because the
    // property goes back replaced whole: what is not on the document is what the
    // next save removes.
    if !alert.keys().all(|member| {
        matches!(
            member.as_str(),
            "@type" | "trigger" | "action" | "acknowledged" | "iCalendar"
        )
    }) {
        return None;
    }
    let lines = match alert.get("iCalendar") {
        None => AlarmLines::default(),
        Some(member) => alarm_lines(member)?,
    };
    // RFC 9074 §6.1 states a dismissal in UTC only, with whole-second
    // resolution. RFC 8984 §1.4.4 requires uppercase `Z` and permits fractional
    // seconds, which `to_utc_date_time` truncates to whole seconds.
    let acknowledged = match alert.get("acknowledged") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|value| value.ends_with('Z'))
                .and_then(to_utc_date_time)?,
        ),
    };
    if !is_type(alert.get("@type"), "Alert") {
        return None;
    }
    let action = match alert.get("action") {
        None => "display",
        Some(action) => action.as_str()?,
    };
    let action = lines.action_of(action)?;

    let trigger = alert.get("trigger")?;
    let trigger = match drawn_trigger(trigger) {
        Some((offset, related)) => {
            make_entry("TRIGGER", &offset).with_named_params("RELATED", related)
        }
        None => make_entry("TRIGGER", &drawn_absolute_trigger(trigger)?)
            .with_named_params("VALUE", ["DATE-TIME"]),
    };
    let mut valarm = Component::new("VALARM")
        // RFC 9074 §4 gives a VALARM a UID, which is where the key of the entry
        // rides so that a save states the reminder the server holds under the
        // name the server gave it.
        .with(make_entry("UID", key))
        .with(make_entry("ACTION", action.ical()))
        .with(trigger);
    // When the user dismissed it: RFC 8984 §4.5.2 and RFC 9074 §6.1 both mean
    // that a reminder triggered on or before this instant is not shown again,
    // and EDS's reminder watcher reads the property that way, so a series keeps
    // reminding at its later occurrences.
    if let Some(acknowledged) = acknowledged {
        valarm = valarm.with(make_entry("ACKNOWLEDGED", &acknowledged));
    }
    if action != AlarmAction::Audio
        && let Some(text) = lines
            .description
            .or(summary.filter(|summary| !summary.is_empty()))
    {
        valarm = valarm.with(make_entry("DESCRIPTION", text));
    }
    if let Some(subject) = lines.summary {
        valarm = valarm.with(make_entry("SUMMARY", subject));
    }
    for (name, address) in &lines.attendees {
        let mut line = make_uri_entry("ATTENDEE", address);
        if let Some(name) = name.and_then(safe_param_name) {
            line = line.with_named_param("CN", name);
        }
        valarm = valarm.with(line);
    }
    if let Some((media_type, uri)) = lines.attach {
        let mut line = make_uri_entry("ATTACH", uri);
        if let Some(media_type) = media_type.and_then(safe_param_name) {
            line = line.with_named_param("FMTTYPE", media_type);
        }
        valarm = valarm.with(line);
    }
    Some(valarm)
}

impl AlarmAction {
    /// The iCalendar `ACTION` value.
    fn ical(self) -> &'static str {
        match self {
            Self::Display => "DISPLAY",
            Self::Audio => "AUDIO",
            Self::Email => "EMAIL",
        }
    }
}

/// The `VALARM` lines that RFC 8984 has no property for, as the `iCalendar`
/// member of an Alert holds them (JSCalendar to iCalendar draft, jCal of RFC 7265
/// §3.4).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AlarmLines<'a> {
    /// The `DESCRIPTION`: the text of a display reminder, the body of a mail.
    pub description: Option<&'a str>,
    /// The `SUMMARY`: the subject of a mail.
    pub summary: Option<&'a str>,
    /// Each `ATTENDEE` of a mail, with its `CN`.
    pub attendees: Vec<(Option<&'a str>, &'a str)>,
    /// Whether an `ACTION:AUDIO` line makes the reminder a sound.
    pub audio: bool,
    /// The `ATTACH` of a sound, with its `FMTTYPE`.
    pub attach: Option<(Option<&'a str>, &'a str)>,
}

impl<'a> AlarmLines<'a> {
    /// The iCalendar action for an Alert `action` with these lines, or `None` when
    /// a line does not fit the action. RFC 5545 §3.6.6 gives a `SUMMARY` and an
    /// `ATTENDEE` to a mail only, an `ATTACH` here to a sound only, and no
    /// `DESCRIPTION` to a sound.
    fn action_of(&self, action: &str) -> Option<AlarmAction> {
        let mail_lines = self.summary.is_some() || !self.attendees.is_empty();
        match (action, self.audio) {
            ("display", false) if !mail_lines && self.attach.is_none() => {
                Some(AlarmAction::Display)
            }
            ("display", true) if !mail_lines && self.description.is_none() => {
                Some(AlarmAction::Audio)
            }
            ("email", false) if self.attach.is_none() => Some(AlarmAction::Email),
            _ => None,
        }
    }

    /// The `iCalendar` member that states these lines, or `None` when there are
    /// none. The properties are in name order, as Stalwart returns them.
    pub fn member(&self) -> Option<Value> {
        let mut properties = Vec::new();
        if self.audio {
            properties.push(json!(["action", {}, "text", "AUDIO"]));
        }
        if let Some((media_type, uri)) = self.attach {
            let params = media_type.map_or_else(|| json!({}), |kind| json!({"fmttype": kind}));
            properties.push(json!(["attach", params, "uri", uri]));
        }
        for (name, address) in &self.attendees {
            let params = name.map_or_else(|| json!({}), |name| json!({"cn": name}));
            properties.push(json!(["attendee", params, "cal-address", address]));
        }
        if let Some(text) = self.description {
            properties.push(json!(["description", {}, "text", text]));
        }
        if let Some(subject) = self.summary {
            properties.push(json!(["summary", {}, "text", subject]));
        }
        (!properties.is_empty()).then(|| {
            json!({
                "@type": ICAL_COMPONENT,
                "name": "valarm",
                "properties": properties,
            })
        })
    }
}

/// The reminder text in the `iCalendar` member of an Alert: its `DESCRIPTION`, or
/// `None` when the member has none or holds a line this mapping does not read.
pub fn alert_text(member: &Value) -> Option<&str> {
    alarm_lines(member)?.description
}

/// The lines in the `iCalendar` member of an Alert, or `None` when the member
/// holds anything else.
///
/// Stalwart states the value types as `unknown` (and an address as
/// `CAL-ADDRESS`), so those are read too. A member with more is refused: the save
/// replaces `alerts` whole, and would remove what the `VALARM` omits.
pub fn alarm_lines(member: &Value) -> Option<AlarmLines<'_>> {
    let member = member.as_object()?;
    if !member
        .keys()
        .all(|key| matches!(key.as_str(), "@type" | "name" | "properties"))
        || !is_type(member.get("@type"), ICAL_COMPONENT)
        || !member.get("name").is_none_or(|name| {
            name.as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("valarm"))
        })
    {
        return None;
    }
    let mut lines = AlarmLines::default();
    for property in member.get("properties")?.as_array()? {
        let [name, params, kind, value] = property.as_array()?.as_slice() else {
            return None;
        };
        let (name, params, kind) = (name.as_str()?, params.as_object()?, kind.as_str()?);
        let value = value.as_str().filter(|value| !value.is_empty())?;
        let typed = |stated: &str| kind.eq_ignore_ascii_case(stated) || kind == "unknown";
        // The one parameter a line may have, or `None` when it has another.
        let only = |allowed: &str| -> Option<Option<&str>> {
            match params.iter().next() {
                None => Some(None),
                Some((key, value)) if params.len() == 1 && key == allowed => {
                    Some(Some(value.as_str()?))
                }
                Some(_) => None,
            }
        };
        let plain_text = typed("text") && params.is_empty();
        match name.to_ascii_lowercase().as_str() {
            "description" if plain_text && lines.description.is_none() => {
                lines.description = Some(value);
            }
            "summary" if plain_text && lines.summary.is_none() => lines.summary = Some(value),
            "action" if plain_text && !lines.audio && value.eq_ignore_ascii_case("AUDIO") => {
                lines.audio = true;
            }
            "attendee" if typed("cal-address") => lines.attendees.push((only("cn")?, value)),
            "attach" if typed("uri") && lines.attach.is_none() => {
                lines.attach = Some((only("fmttype")?, value));
            }
            _ => return None,
        }
    }
    Some(lines)
}

/// The `@type` of the draft's object for iCalendar lines with no JSCalendar property.
const ICAL_COMPONENT: &str = "ICalComponent";

/// When one alert fires, as the value of a `TRIGGER` and the `RELATED` parameter
/// it needs: none for the start, which both formats default to.
///
/// Only RFC 8984 §4.5.2's OffsetTrigger; see [`drawn_absolute_trigger`] for the
/// other kind. An offset is never guessed from an instant, since it would move the
/// reminder as soon as the event moved.
pub fn drawn_trigger(trigger: &Value) -> Option<(String, Vec<&'static str>)> {
    let trigger = trigger.as_object()?;
    if !trigger
        .keys()
        .all(|member| matches!(member.as_str(), "@type" | "offset" | "relativeTo"))
    {
        return None;
    }
    if !is_type(trigger.get("@type"), "OffsetTrigger") {
        return None;
    }
    let offset = stated_offset(trigger.get("offset")?.as_str()?)?;
    // The default said out loud is still the default, so `start` adds no
    // parameter; a value outside the two is a reminder this mapping would have to
    // guess the moment of, which is how a reminder ends up firing at the wrong
    // time.
    let related = match trigger.get("relativeTo") {
        None => Vec::new(),
        Some(value) => match value.as_str()? {
            "start" => Vec::new(),
            "end" => vec!["END"],
            _ => return None,
        },
    };
    Some((offset, related))
}

/// The value of a `TRIGGER;VALUE=DATE-TIME` that states an RFC 8984 §4.5.2
/// AbsoluteTrigger, or `None` when `when` is not an RFC 8984 UTC date-time.
/// Valid fractional seconds are truncated to RFC 5545 whole-second resolution.
pub fn drawn_absolute_trigger(trigger: &Value) -> Option<String> {
    let trigger = trigger.as_object()?;
    if !trigger
        .keys()
        .all(|member| matches!(member.as_str(), "@type" | "when"))
        || !is_type(trigger.get("@type"), "AbsoluteTrigger")
    {
        return None;
    }
    let when = trigger.get("when")?.as_str()?;
    when.ends_with('Z').then(|| to_utc_date_time(when))?
}

/// Whether an `@type` member is absent: RFC 8984 §1.4.1 makes it optional where
/// the type is implied by the property, or names the type it should.
pub fn is_type(value: Option<&Value>, name: &str) -> bool {
    value.is_none_or(|value| value.as_str() == Some(name))
}

/// The `VALARM`s to draw beside an event, one per reminder the document can
/// carry, in the order the map holds them, which is sorted, so a re-rendering is
/// stable; the save path diffs against a re-rendering of what the server holds.
pub fn drawn_alarms(event: &CalendarEvent) -> Vec<Component> {
    if uses_default_alerts(event) {
        return Vec::new();
    }
    event
        .alerts
        .iter()
        .flatten()
        .filter_map(|(key, alert)| drawn_alert(key, alert, event.title.as_deref()))
        .collect()
}

/// The guest list, as the lines a `VEVENT` states it on: an `ORGANIZER` for the
/// participant that owns the event, and an `ATTENDEE` for everyone attending it.
///
/// Orders invented `p1, p2, ...` keys numerically before other keys in map
/// order, so a document is stable across renderings even with ten or more
/// participants. Only the *first* owner gets an `ORGANIZER`: RFC 8984 §4.4.6
/// admits several: the role
/// is a set member like any other, where RFC 5545 §3.6.1 admits one line, and
/// showing the first is better than showing an event nobody called.
///
/// A participant whose only role this mapping can spell is `owner` gets the
/// `ORGANIZER` line alone: it called the meeting without coming to it, and an
/// `ATTENDEE` would say it is on the guest list. One that holds another role
/// besides (the usual shape of a meeting somebody called and comes to) gets
/// both, because iCalendar states the organizer beside the guest list rather
/// than instead of it.
///
/// With no owner, the organizer comes from `organizerCalendarAddress`, if the
/// event has a guest. Evolution makes the user the organizer of a meeting that
/// shows none, and it does not save an organizer with no guest. When one of the
/// guests matches that address case-insensitively, it moves to the front and
/// uses the organizer address casing on both lines so reading back reaches a
/// fixed point.
pub fn drawn_participants(event: &CalendarEvent) -> Vec<ICalendarEntry> {
    let mut participants: Vec<(&String, &Value, &str)> = event
        .participants
        .iter()
        .flatten()
        .filter_map(|(key, participant)| Some((key, participant, calendar_address(participant)?)))
        .collect();
    participants.sort_by_key(|(key, _, _)| participant_sort_key(key));

    let has_owner = participants
        .iter()
        .any(|(_, participant, _)| holds_role(participant, OWNER_ROLE));
    let fallback_organizer = (!has_owner && !participants.is_empty())
        .then(|| {
            event
                .organizer_calendar_address
                .as_deref()
                .filter(|address| names_a_uri(address) && !is_data_uri(address))
        })
        .flatten();

    let mut lines = Vec::new();
    let mut organizer_drawn = false;
    let mut promoted_index = None;
    if let Some(address) = fallback_organizer {
        organizer_drawn = true;
        if let Some(index) = participants
            .iter()
            .position(|(_, _, other)| other.eq_ignore_ascii_case(address))
        {
            let (_, participant, _) = participants[index];
            lines.push(
                make_uri_entry("ORGANIZER", address)
                    .with_named_params("CN", stated_name(participant))
                    .with_sent_by(participant),
            );
            lines.push(drawn_attendee(
                participant,
                address,
                stated_role(participant),
                event.participants.as_ref(),
            ));
            promoted_index = Some(index);
        } else {
            lines.push(make_uri_entry("ORGANIZER", address));
        }
    }

    for (index, (_, participant, address)) in participants.into_iter().enumerate() {
        if promoted_index == Some(index) {
            continue;
        }
        let owns = holds_role(participant, OWNER_ROLE);
        let role = stated_role(participant);
        if owns && !organizer_drawn {
            organizer_drawn = true;
            lines.push(
                make_uri_entry("ORGANIZER", address)
                    .with_named_params("CN", stated_name(participant))
                    .with_sent_by(participant),
            );
        }
        if owns && role.is_none() {
            continue;
        }
        lines.push(drawn_attendee(
            participant,
            address,
            role,
            event.participants.as_ref(),
        ));
    }
    lines
}

/// Draw one `ATTENDEE` property line for `participant` using `address`.
fn drawn_attendee(
    participant: &Value,
    address: &str,
    role: Option<&str>,
    participants: Option<&BTreeMap<String, Value>>,
) -> ICalendarEntry {
    make_uri_entry("ATTENDEE", address)
        .with_named_params("CN", stated_name(participant))
        .with_named_params(
            "CUTYPE",
            spelled(&PARTICIPANT_KINDS, participant.get("kind")),
        )
        .with_named_params("ROLE", role)
        .with_named_params(
            "PARTSTAT",
            spelled(
                &PARTICIPATION_STATUSES,
                participant.get("participationStatus"),
            ),
        )
        .with_named_params("RSVP", expects_reply(participant).then_some("TRUE"))
        .with_sent_by(participant)
        .with_uri_params(
            ICalendarParameterName::DelegatedFrom,
            participant_uri_set(participant, "delegatedFrom", participants),
        )
        .with_uri_params(
            ICalendarParameterName::DelegatedTo,
            participant_uri_set(participant, "delegatedTo", participants),
        )
        .with_uri_params(
            ICalendarParameterName::Member,
            participant_uri_set(participant, "memberOf", participants),
        )
}

/// Resolves a participant URI set (`delegatedFrom`, `delegatedTo`, `memberOf`)
/// into sorted calendar address URIs for RFC 5545 `ATTENDEE` parameters.
///
/// Accepts both JSCalendar 2.0 direct URI keys and RFC 8984 1.0 participant-id
/// keys resolved through `participants`.
fn participant_uri_set(
    participant: &Value,
    member: &str,
    participants: Option<&BTreeMap<String, Value>>,
) -> BTreeSet<String> {
    let mut uris = BTreeSet::new();
    let Some(entries) = participant.get(member).and_then(Value::as_object) else {
        return uris;
    };
    for (key, flag) in entries {
        if flag != &Value::Bool(true) {
            continue;
        }
        if names_a_uri(key) && !is_data_uri(key) && !key.contains('"') {
            uris.insert(key.clone());
        } else if let Some(addr) = participants
            .and_then(|map| map.get(key))
            .and_then(calendar_address)
            .filter(|addr| !addr.contains('"'))
        {
            uris.insert(addr.to_owned());
        }
    }
    uris
}

/// Sort key for participant map entries in [`drawn_participants`].
///
/// Orders invented keys (`p1`, `p2`, ..., `p10`) numerically before other
/// keys so events with ten or more participants preserve document order across
/// round trips instead of sorting `p10` before `p2`.
fn participant_sort_key(key: &str) -> (u8, usize, &str) {
    let Some(suffix) = key.strip_prefix(INVENTED_PARTICIPANT_KEY) else {
        return (1, 0, key);
    };
    if suffix.is_empty() || suffix.starts_with('0') || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return (1, 0, key);
    }
    match suffix.parse::<usize>() {
        Ok(n) => (0, n, ""),
        Err(_) => (1, 0, key),
    }
}

/// The places the event may be joined online at, as the `CONFERENCE` lines a
/// `VEVENT` states them on: one per entry the document can carry, in the map's
/// own order so that a document is stable across renderings.
///
/// Unlike `LOCATION`, which RFC 5545 §3.6.1 allows once and this mapping
/// therefore shows one of (see [`drawn_place`]), RFC 7986 §5.11 states that the
/// property "can be specified multiple times", so a map of several places needs
/// nothing left out and nothing patched in place.
///
/// The entry under [`GOOGLE_CONFERENCE_KEY`] also gets an `X-GOOGLE-CONFERENCE`
/// line, so that an export gives back the line that Google Calendar wrote.
pub fn drawn_conferences(event: &CalendarEvent) -> Vec<ICalendarEntry> {
    let mut lines = Vec::new();
    for (key, location) in event.virtual_locations.iter().flatten() {
        let Some(line) = drawn_conference(key, location) else {
            continue;
        };
        if key == GOOGLE_CONFERENCE_KEY {
            lines.push(make_uri_entry(GOOGLE_CONFERENCE, &entry_raw_value(&line)));
        }
        lines.push(line);
    }
    lines
}

/// One `CONFERENCE`, or `None` for a virtual location no line can name.
///
/// `VALUE=URI` is written because RFC 7986 §5.11's `confparam` makes it
/// REQUIRED: the one parameter in this mapping that says nothing the default
/// would not, and a reader that trusts the grammar is entitled to demand it.
///
/// `X_JMAP_KEY` rides along for the reason it does on a `LOCATION`: an edit
/// goes back as a patch of `virtualLocations/<key>`, so the line has to say
/// which entry of the server's map it is a drawing of. Position could not do
/// that job: an editor that drops a line it has no UI for would slide every
/// later conference onto the wrong entry.
///
/// The `uri` is the whole of the line, so a value that is not a URI leaves
/// nothing to write: RFC 8984 §4.2.6 makes it the one mandatory member of a
/// VirtualLocation, and a place with none is dropped rather than guessed at.
/// Such an entry is one the drawing left out, which is what
/// [`maps_virtual_locations`] refuses a save over.
pub fn drawn_conference(key: &str, location: &Value) -> Option<ICalendarEntry> {
    let uri = location
        .get("uri")?
        .as_str()
        .filter(|uri| names_a_uri(uri) && !fetched_locally(uri) && !is_data_uri(uri))?;
    Some(
        make_uri_entry("CONFERENCE", uri)
            .with_named_param("VALUE", "URI")
            .with_named_params("FEATURE", joining_features(location))
            .with_named_params("LABEL", stated_name(location))
            .with_named_params(X_JMAP_KEY, safe_jmap_key(key)),
    )
}

/// The ways of taking part this place offers, in [`CONFERENCE_FEATURES`] order.
/// The values of a set are `true` (RFC 8984 §4.2.9); anything else says nothing
/// was set.
pub fn joining_features(location: &Value) -> Vec<&'static str> {
    let features = location.get("features");
    CONFERENCE_FEATURES
        .iter()
        .filter(|(jscalendar, _)| {
            features.and_then(|features| features.get(jscalendar)) == Some(&Value::Bool(true))
        })
        .map(|(_, ical)| *ical)
        .collect()
}

/// The external resources the event points at, as the lines a `VEVENT` states
/// them on: one per entry the document can carry, in the map's own order so
/// that a document is stable across renderings.
///
/// Three properties, because RFC 8984 §4.2.7 keeps in one map what iCalendar
/// splits in three: a document attached to the event is RFC 5545 §3.8.1.1's
/// `ATTACH`, a *picture of* the event is RFC 7986 §5.10's `IMAGE`
/// ([`ICON_REL`]), and the event's web address is RFC 5545 §3.8.4.6's `URL`
/// ([`DESCRIBEDBY_REL`], draft-ietf-calext-jscalendar-icalendar §3.4). RFC 5545
/// §3.6.1 allows at most one `URL` per `VEVENT`, so a second `describedby` link
/// falls back to `ATTACH`.
pub fn drawn_links(event: &CalendarEvent) -> Vec<ICalendarEntry> {
    let mut emitted_url = false;
    event
        .links
        .iter()
        .flatten()
        .filter_map(|(key, link)| {
            let line = drawn_link_with_url(key, link, !emitted_url)?;
            if line.name.as_str().eq_ignore_ascii_case("URL") {
                emitted_url = true;
            }
            Some(line)
        })
        .collect()
}

/// One `ATTACH`, `IMAGE` or `URL`, or `None` for a link no line can name.
///
/// The `href` is the whole of the line, so a value that is not a URI leaves
/// nothing to write: RFC 8984 §1.4.11 makes it the one mandatory member of a
/// Link, and a resource with no address is dropped rather than guessed at. The
/// media type and the size are informational (§1.4.11 calls the size an
/// estimate), so one this mapping cannot spell costs the parameter and not the
/// resource: the user can still open what the line points at.
///
/// An `X_JMAP_KEY` rides along for the reason it does on a `CONFERENCE`: an
/// edit goes back as a patch of `links/<key>/href`, so the line has to say which
/// entry of the server's map it is a drawing of. Position could not do that job :
/// an editor that drops a line it has no URI for would slide every later
/// resource onto the wrong entry.
///
/// A `file:` link is dropped, as `read_links` drops it. Evolution and EDS read
/// that path on the local machine when they load or save the component.
pub fn drawn_link(key: &str, link: &Value) -> Option<ICalendarEntry> {
    drawn_link_with_url(key, link, true)
}

fn drawn_link_with_url(key: &str, link: &Value, allow_url: bool) -> Option<ICalendarEntry> {
    let href = link
        .get("href")?
        .as_str()
        .filter(|href| names_a_uri(href) && !fetched_locally(href) && !is_data_uri(href))?;
    let rel = link.get("rel").and_then(Value::as_str);
    if rel == Some(ICON_REL) {
        // `VALUE=URI` because RFC 7986 §5.10's `image` grammar makes it REQUIRED
        // on the URI alternative: the same demand §5.11 makes of a
        // `CONFERENCE`, and the reason both write a parameter that says only
        // what the default already says.
        return Some(
            make_uri_entry("IMAGE", href)
                .with_named_param("VALUE", "URI")
                .with_named_params("DISPLAY", link_displays(link))
                .with_named_params("FMTTYPE", media_type(link))
                .with_named_params(X_JMAP_KEY, safe_jmap_key(key)),
        );
    }
    if allow_url && rel == Some(DESCRIBEDBY_REL) {
        // RFC 5545 §3.8.4.6 defines no FMTTYPE, SIZE or DISPLAY parameters on
        // `URL`, and draft-ietf-calext-jscalendar-icalendar §3.4 chooses `URL`
        // only when no `URL` is set in the component yet.
        return Some(make_uri_entry("URL", href).with_named_params(X_JMAP_KEY, safe_jmap_key(key)));
    }
    // No `VALUE`: RFC 5545 §3.8.1.1 already makes `URI` the default value type
    // of an `ATTACH`, and nothing in its grammar demands the parameter be
    // stated. Also no `DISPLAY`: RFC 7986 §6.1 admits it on `IMAGE` alone, so a
    // link that asked to be displayed without saying it is an icon is taken at
    // its `rel`.
    Some(
        make_uri_entry("ATTACH", href)
            .with_named_params("FMTTYPE", media_type(link))
            .with_named_params("SIZE", stated_size(link))
            .with_named_params(X_JMAP_KEY, safe_jmap_key(key)),
    )
}

/// Returns every mapped `DISPLAY` token for an `IMAGE` link in [`LINK_DISPLAYS`]
/// order, accepting both JSCalendar 2.0 sets (`{"badge": true, "graphic": true}`)
/// and legacy RFC 8984 scalar strings (`"badge"`).
fn link_displays(link: &Value) -> Vec<&'static str> {
    match link.get("display") {
        Some(Value::String(value)) => LINK_DISPLAYS
            .iter()
            .find(|(jscalendar, _)| value.eq_ignore_ascii_case(jscalendar))
            .map(|(_, ical)| *ical)
            .into_iter()
            .collect(),
        Some(Value::Object(set)) => LINK_DISPLAYS
            .iter()
            .filter(|(jscalendar, _)| set.get(*jscalendar) == Some(&Value::Bool(true)))
            .map(|(_, ical)| *ical)
            .collect(),
        _ => Vec::new(),
    }
}

/// The media type of a linked resource, or `None` when no `FMTTYPE` can carry
/// it.
///
/// RFC 5545 §3.2.8's `fmttypeparam` is a type-name, a `/` and a subtype-name,
/// each an RFC 6838 §4.2 restricted-name, and nothing else, so a type carrying
/// media-type parameters of its own (`text/plain; charset=utf-8`) has no
/// spelling here. Checking the grammar rather than trusting the server is also
/// what keeps a `;` or a `:` out of a parameter value, and a CR or an LF out of
/// the line.
pub fn media_type(link: &Value) -> Option<&str> {
    let media_type = link.get("contentType")?.as_str()?;
    let (name, subtype) = media_type.split_once('/')?;
    [name, subtype]
        .iter()
        .all(|part| restricted_name(part))
        .then_some(media_type)
}

/// Whether a string is an RFC 6838 §4.2 restricted-name: an alphanumeric, then
/// any of the alphanumerics and [`RESTRICTED_NAME_CHARS`]. The length limit the
/// production also states is not checked: a name of 200 characters is odd, not
/// dangerous, and refusing it would drop a type a reader would have understood.
pub fn restricted_name(name: &str) -> bool {
    name.starts_with(|first: char| first.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || RESTRICTED_NAME_CHARS.contains(&c))
}

/// Validates an RFC 8984 §4.2.2 `text/*` media type and returns its lowercased
/// bare `text/<subtype>` form.
///
/// When `allow_params` is false (iCalendar `FMTTYPE`, RFC 5545 §3.2.8), media
/// type parameters are refused. When `allow_params` is true (JSCalendar
/// `descriptionContentType`, RFC 8984 §4.2.2), parameters are accepted as long
/// as they contain no control characters and any `charset` parameter is `utf-8`.
fn parse_text_media_type(raw: &str, allow_params: bool) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let (base, params) = match raw.split_once(';') {
        Some((base, params)) if allow_params => (base.trim(), Some(params)),
        Some(_) => return None,
        None => (raw.trim(), None),
    };
    let (kind, subtype) = base.split_once('/')?;
    if !kind.eq_ignore_ascii_case("text") || !restricted_name(subtype) {
        return None;
    }
    if let Some(params) = params {
        for param in params.split(';') {
            let param = param.trim();
            if param.is_empty() {
                continue;
            }
            let (name, value) = param.split_once('=')?;
            let name = name.trim();
            let value = value.trim();
            if !restricted_name(name) || value.is_empty() {
                return None;
            }
            if name.eq_ignore_ascii_case("charset") {
                let unquoted = value
                    .strip_prefix('"')
                    .and_then(|rest| rest.strip_suffix('"'))
                    .unwrap_or(value);
                if !unquoted.eq_ignore_ascii_case("utf-8") {
                    return None;
                }
            }
        }
    }
    Some(format!("text/{}", subtype.to_ascii_lowercase()))
}

/// Returns the normalized non-plain `text/*` media type of `event`'s
/// `descriptionContentType` (RFC 8984 §4.2.2), or `None` when omitted,
/// `"text/plain"`, or invalid.
///
/// Compare it with `event.extra.get("descriptionContentType")` to clear an old
/// `"text/html"` when an edit made the description plain text.
pub fn description_content_type(event: &CalendarEvent) -> Option<String> {
    let raw = event.extra.get("descriptionContentType")?.as_str()?;
    parse_text_media_type(raw, true).filter(|ct| ct != "text/plain")
}

/// Reads an event description and optional non-plain `descriptionContentType`
/// from RFC 9073 `STYLED-DESCRIPTION`, Outlook/Evolution `X-ALT-DESC`, and
/// standard `DESCRIPTION`.
fn read_description(vevent: &ICalendarComponent) -> (Option<String>, Option<String>) {
    let styled_entry = |entry: &ICalendarEntry| -> Option<(String, Option<String>, bool)> {
        // RFC 9073 §6.5 default value type for STYLED-DESCRIPTION is URI;
        // only inline VALUE=TEXT carries a description string.
        if !entry_param(entry, "VALUE").is_some_and(|v| v.eq_ignore_ascii_case("TEXT")) {
            return None;
        }
        let non_plain_ct = match entry_param(entry, "FMTTYPE") {
            Some(raw) => {
                let ct = parse_text_media_type(&raw, false)?;
                (ct != "text/plain").then_some(ct)
            }
            None => None,
        };
        let is_derived =
            entry_param(entry, "DERIVED").is_some_and(|v| v.eq_ignore_ascii_case("TRUE"));
        let text = entry_whole_text(entry);
        (!text.is_empty()).then_some((text, non_plain_ct, is_derived))
    };

    let alt_entry = |entry: &ICalendarEntry| -> Option<(String, Option<String>)> {
        if let Some(value_kind) = entry_param(entry, "VALUE")
            && !value_kind.eq_ignore_ascii_case("TEXT")
        {
            return None;
        }
        let ct = parse_text_media_type(&entry_param(entry, "FMTTYPE")?, false)?;
        let non_plain_ct = (ct != "text/plain").then_some(ct);
        let text = entry_whole_text(entry);
        (!text.is_empty()).then_some((text, non_plain_ct))
    };

    // 1. Authoritative (non-derived) RFC 9073 STYLED-DESCRIPTION with non-plain text/* FMTTYPE.
    if let Some((text, ct, _)) = component_entries(vevent, "STYLED-DESCRIPTION")
        .filter_map(styled_entry)
        .find(|(_, ct, derived)| ct.is_some() && !derived)
    {
        return (Some(text), ct);
    }

    // 2. Outlook / Evolution X-ALT-DESC with non-plain text/* FMTTYPE.
    if let Some((text, ct)) = component_entries(vevent, "X-ALT-DESC")
        .filter_map(alt_entry)
        .find(|(_, ct)| ct.is_some())
    {
        return (Some(text), ct);
    }

    // 3. Standard plain-text DESCRIPTION.
    if let Some(plain) = component_text(vevent, "DESCRIPTION").filter(|v| !v.is_empty()) {
        return (Some(plain), None);
    }

    // 4. Fall back to plain or derived STYLED-DESCRIPTION / text/plain X-ALT-DESC
    // when no DESCRIPTION is present.
    if let Some((text, ct, _)) = component_entries(vevent, "STYLED-DESCRIPTION")
        .filter_map(styled_entry)
        .find(|(_, _, derived)| !derived)
    {
        return (Some(text), ct);
    }
    if let Some((text, ct, _)) = component_entries(vevent, "STYLED-DESCRIPTION")
        .filter_map(styled_entry)
        .next()
    {
        return (Some(text), ct);
    }
    if let Some((text, ct)) = component_entries(vevent, "X-ALT-DESC")
        .filter_map(alt_entry)
        .next()
    {
        return (Some(text), ct);
    }

    (None, None)
}

/// The size of a linked resource in octets, as RFC 8607 §4.1's `SIZE` states it,
/// or `None` when the server named none this mapping can write.
///
/// RFC 8984 §1.4.11 makes `size` an UnsignedInt: the octets the user would
/// download, so a negative number, a fraction or a string is not one, and
/// stating it anyway would put a value outside §4.1's `1*DIGIT` on the line.
pub fn stated_size(link: &Value) -> Option<String> {
    Some(link.get("size")?.as_u64()?.to_string())
}

/// Whether a relation type is an RFC 5545 §3.2.15 `RELTYPE` token
/// (`iana-token` or `x-name`: one or more ASCII alphanumerics or `-`).
fn is_reltype_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Whether a related UID string can be carried on a `RELATED-TO` line without
/// injecting control characters.
fn is_related_uid(uid: &str) -> bool {
    !uid.is_empty() && !uid.chars().any(char::is_control)
}

/// Event relationships as `RELATED-TO` lines (RFC 5545 §3.8.4.5, RFC 8984 §4.1.3,
/// draft-ietf-calext-jscalendar-icalendar §2.3.32).
///
/// RFC 5545 §3.8.4.5 allows at most one `RELTYPE` parameter per `RELATED-TO`
/// line, so an entry with multiple `true` relation types emits one line per
/// type in sorted order. An entry with no `relation` map or an empty one emits
/// a bare `RELATED-TO:<uid>`.
pub fn drawn_related_to(event: &CalendarEvent) -> Vec<ICalendarEntry> {
    let Some(related) = event.extra.get("relatedTo").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for (uid, entry) in related {
        if !is_related_uid(uid) {
            continue;
        }
        let Some(entry_obj) = entry.as_object() else {
            continue;
        };
        match entry_obj.get("relation") {
            None => {
                lines.push(make_entry("RELATED-TO", uid));
            }
            Some(Value::Object(map)) if map.is_empty() => {
                lines.push(make_entry("RELATED-TO", uid));
            }
            Some(Value::Object(map)) => {
                let types: BTreeSet<String> = map
                    .iter()
                    .filter(|(rel, flag)| *flag == &Value::Bool(true) && is_reltype_token(rel))
                    .map(|(rel, _)| rel.to_ascii_uppercase())
                    .collect();
                for rel in types {
                    lines.push(make_entry("RELATED-TO", uid).with_named_param("RELTYPE", &rel));
                }
            }
            Some(_) => {}
        }
    }
    lines
}

/// The address to reach one participant at, or `None` for one no `ATTENDEE`
/// line can name.
///
/// A CAL-ADDRESS is a URI (RFC 5545 §3.3.3), so a value that is not one is left
/// off rather than written: there is nothing to invent in its place, and a line
/// libical refuses costs every other field of the event with it. An ORGANIZER
/// with no URI is dropped the same way on read ([`read_organizer`]). An
/// ATTENDEE with a bare email address reads as `mailto:` instead
/// ([`read_participants`]), so only a guest with no address at all is one
/// neither side can name.
pub fn calendar_address(participant: &Value) -> Option<&str> {
    participant
        .get("calendarAddress")
        .and_then(Value::as_str)
        .or_else(|| {
            participant
                .get("sendTo")
                .and_then(|send_to| send_to.get(IMIP))
                .and_then(Value::as_str)
        })
        .filter(|address| names_a_uri(address) && !is_data_uri(address))
}

/// Whether a value is a URI this mapping will put on a content line: RFC 3986
/// §3.1's scheme, a `:`, and something after it.
///
/// Whitespace is refused along with the rest (no URI holds any) which is also
/// what keeps a CR or an LF out of a value that skips `escape`. That
/// is belt and braces: `syntax::fold_into` drops both on the way out, for
/// exactly this reason.
pub fn names_a_uri(value: &str) -> bool {
    let Some((_, rest)) = jmap_proto::text::split_uri(value) else {
        return false;
    };
    !rest.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
}

/// Trim a text value for an iCalendar parameter (`CN`, `LABEL`, `TZID`, or
/// `FMTTYPE`) so it never ends in a backslash.
///
/// Both `libical` and `calcard` treat a trailing backslash in a parameter value
/// as an escape of the closing quote or the delimiter that follows it, which
/// drops the address and parameters of an `ORGANIZER`, `ATTENDEE`, or
/// `CONFERENCE` line, and `repair_line_param_backslashes` doubles trailing
/// backslash runs on import. Stripping trailing backslashes and exposed
/// whitespace or ASCII controls keeps the line valid through `libical`, keeps
/// round trips at a fixed point, and keeps an unedited entry unchanged on save
/// because the baseline is drawn the same way.
pub fn safe_param_name(name: &str) -> Option<&str> {
    let name = name
        .trim()
        .trim_end_matches(|c: char| c == '\\' || c.is_whitespace() || c.is_ascii_control());
    (!name.is_empty()).then_some(name)
}

/// Clean a time zone identifier for iCalendar emission so that `TZID`
/// parameters (`DTSTART`, `EXDATE`, `RDATE`, `RECURRENCE-ID`) and `VTIMEZONE`
/// `TZID` properties always spell the same name.
///
/// Strips control characters (`0x00..=0x1F`, `0x7F..=0x9F`) that RFC 5545
/// forbids in parameter values and that `calcard` drops or escapes differently
/// between parameters and text properties, then trims surrounding whitespace
/// and trailing backslashes via [`safe_param_name`].
fn clean_tzid(tzid: &str) -> Option<String> {
    let without_controls: String = tzid.chars().filter(|c| !c.is_control()).collect();
    safe_param_name(&without_controls).map(str::to_owned)
}

/// Returns `key` unchanged when it is safe to write on an `X-JMAP-KEY`
/// parameter without trimming. Trimming an identifier could alias another key.
fn safe_jmap_key(key: &str) -> Option<&str> {
    (safe_param_name(key) == Some(key)).then_some(key)
}

/// The `name` an object states, or `None` where it has none to put in a `CN` or
/// a `LABEL`.
///
/// A name that is empty counts as none: RFC 8984 §4.2.6 defaults a
/// VirtualLocation's to the empty string, and a parameter carrying it would say
/// the place is named nothing, where leaving it off says only that the value
/// speaks for itself. Trailing backslashes are trimmed so `libical` does not
/// swallow the closing quote or following delimiter.
pub fn stated_name(value: &Value) -> Option<&str> {
    safe_param_name(value.get("name")?.as_str()?)
}

/// The roles of a participant as the RFC 8984 §4.4.6 set, from `roles` or from
/// the `isOwner` and `role` that replace it (jscalendarbis-25 §3.4.6).
///
/// The newer members win, because a server can keep an old `roles` next to them.
/// They have no word for an organizer that does not attend. An organizer with no
/// `role` and no `roles` thus attends if it has a member of an `ATTENDEE` line.
pub fn participant_roles(participant: &Value) -> BTreeSet<String> {
    let mut roles: BTreeSet<String> = participant
        .get("roles")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, held)| *held == &Value::Bool(true))
        .map(|(role, _)| role.clone())
        .collect();
    let has_roles = !roles.is_empty();
    let owns = participant.get("isOwner").and_then(Value::as_bool);
    match owns {
        Some(true) => {
            roles.insert(OWNER_ROLE.to_owned());
        }
        Some(false) => {
            roles.remove(OWNER_ROLE);
        }
        None => {}
    }
    if let Some(role) = participant.get("role").and_then(Value::as_str) {
        roles.retain(|held| PARTICIPANT_ROLES.iter().all(|(known, _)| known != held));
        let role = role.to_ascii_lowercase();
        if role != "informational" {
            roles.insert("attendee".to_owned());
        }
        if matches!(role.as_str(), "chair" | "informational" | "optional") {
            roles.insert(role);
        }
    } else if owns == Some(true) && !has_roles {
        let attends = ["participationStatus", "expectReply", "kind"]
            .iter()
            .any(|member| {
                participant
                    .get(member)
                    .is_some_and(|value| !value.is_null())
            });
        if attends {
            roles.insert("attendee".to_owned());
        }
    }
    roles
}

/// Replaces `isOwner` and `role` by the `roles` that [`read_participants`] gives.
fn use_roles(participant: &mut Value) {
    let roles = participant_roles(participant);
    let Some(members) = participant.as_object_mut() else {
        return;
    };
    let replaced = ["isOwner", "role"].map(|member| members.remove(member));
    if replaced.iter().any(Option::is_some) {
        let roles = roles.into_iter().map(|role| (role, Value::Bool(true)));
        members.insert("roles".to_owned(), Value::Object(roles.collect()));
    }
}

/// The `ROLE` of a participant, or `None` if it states none.
fn stated_role(participant: &Value) -> Option<&'static str> {
    let roles = participant_roles(participant);
    PARTICIPANT_ROLES
        .iter()
        .find(|(role, _)| roles.contains(*role))
        .map(|(_, ical)| *ical)
}

/// Whether a participant states this role, in either form (see [`participant_roles`]).
pub fn holds_role(participant: &Value, role: &str) -> bool {
    participant_roles(participant).contains(role)
}

/// Whether a reply is expected of a participant: RFC 8984 §4.4.6's
/// `expectReply`, which is RFC 5545 §3.2.17's `RSVP`. Both default to false, so
/// only a stated `true` is written.
pub fn expects_reply(participant: &Value) -> bool {
    participant.get("expectReply") == Some(&Value::Bool(true))
}

/// The octets RFC 6068 Section 2 percent-encodes in a `mailto` address.
const MAILTO_ENCODED: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b',')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Whether `address` is one email address: a local part, one `@` and a domain (bis 1.6.3).
pub fn is_email_address(address: &str) -> bool {
    let mut parts = address.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ','))
}

/// The `sentBy` of a `SENT-BY`: the decoded address of a `mailto` URI with no headers.
pub fn read_sent_by(line: &ICalendarEntry) -> Option<String> {
    let uri = entry_param(line, "SENT-BY")?;
    let (scheme, address) = uri.split_at_checked("mailto:".len())?;
    if !scheme.eq_ignore_ascii_case("mailto:") || address.contains(['?', '#', ',']) {
        return None;
    }
    let address = percent_decode_str(address).decode_utf8().ok()?;
    is_email_address(&address).then(|| address.into_owned())
}

/// The `SENT-BY` URI for a participant's `sentBy`, or `None` if it is no email address.
pub fn sent_by_uri(participant: &Value) -> Option<String> {
    let address = participant.get("sentBy")?.as_str()?;
    is_email_address(address)
        .then(|| format!("mailto:{}", utf8_percent_encode(address, MAILTO_ENCODED)))
}

/// The iCalendar spelling one of this mapping's tables gives a JSCalendar value,
/// or `None` for a value it does not know.
///
/// Two shapes of value reach here: a string, which is looked up as itself, and a
/// Set, whose *first* member the table names wins, which is what makes
/// [`PARTICIPANT_ROLES`] an order and not just a list.
pub fn spelled(table: &[(&str, &'static str)], value: Option<&Value>) -> Option<&'static str> {
    let stated = |name: &str| match value? {
        Value::String(value) => value.eq_ignore_ascii_case(name).then_some(()),
        set => (set.get(name) == Some(&Value::Bool(true))).then_some(()),
    };
    table
        .iter()
        .find(|(jscalendar, _)| stated(jscalendar).is_some())
        .map(|(_, ical)| *ical)
}

/// A stated offset as a JSCalendar SignedDuration (RFC 8984 §1.4.7), or `None`
/// when the value states no offset a reminder can have.
///
/// The signed sibling of [`stated_duration`], and the same trade: the two formats
/// spell a duration identically, so a value that is one is handed over as
/// written. What differs is the sign: RFC 5545 §3.8.6.3's `TRIGGER` is a
/// *negative* duration for the usual case of a reminder *before* the event, which
/// RFC 8984 §1.4.6's Duration has no room for and §1.4.7's SignedDuration is
/// there for. Zero has no sign, because libical writes `-PT0S` as `PT0S`.
fn stated_offset(value: &str) -> Option<String> {
    match value.strip_prefix('-') {
        Some(magnitude) if !magnitude.starts_with('+') => {
            stated_duration(magnitude).map(|duration| match duration.as_str() {
                "PT0S" => duration,
                _ => format!("-{duration}"),
            })
        }
        Some(_) => None,
        None => stated_duration(value),
    }
}

/// The reminders the component carries, as a JSCalendar `alerts` map.
///
/// Keyed by each `VALARM`'s RFC 9074 §4 `UID` where it has one this mapping would
/// draw back: that is the key the entry had server-side, so a round trip is the
/// identity. Evolution's appointment editor writes an `X-EVOLUTION-ALARM-UID`
/// instead, so a reminder the user has just added arrives with no key at all; the
/// ones invented for those are positional (`a1`, `a2`, …), skipping any a `UID`
/// already claimed so that two reminders cannot collapse into one entry.
///
/// Positional is what makes them *stable*, which is what a save needs: reading
/// the same component twice yields the same map, so an editor that strips the
/// `UID` costs one re-keying of the property and not one per save. Two `VALARM`s
/// naming the *same* `UID` do collapse: a map has one entry per key, and RFC 9074
/// §6 asks for the id to be unique, which loses a reminder no `alerts` map could
/// have held either.
///
/// `None` rather than an empty map for a component with no readable alarm, for the
/// reason [`read_locations`] gives: the save path reads an edit off a difference
/// from what was shown, and an empty map would claim the event reminds nobody
/// where the component made no claim at all.
pub fn read_alerts(
    vevent: &ICalendarComponent,
    components: &[ICalendarComponent],
    title: Option<&str>,
) -> Option<BTreeMap<String, Value>> {
    let mut alerts: BTreeMap<String, Value> = BTreeMap::new();
    let mut nameless: Vec<Value> = Vec::new();
    for valarm in vevent
        .component_ids
        .iter()
        .filter_map(|id| components.get(*id as usize))
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VALARM"))
    {
        let Some(alert) = read_alert(valarm, components, title) else {
            continue;
        };
        match component_text(valarm, "UID").filter(|uid| names_map_entry(uid)) {
            Some(uid) => {
                alerts.insert(uid, alert);
            }
            None => nameless.push(alert),
        }
    }
    let mut n = 0;
    for alert in nameless {
        let key = loop {
            n += 1;
            let key = format!("{INVENTED_ALERT_KEY}{n}");
            if !alerts.contains_key(&key) {
                break key;
            }
        };
        alerts.insert(key, alert);
    }
    (!alerts.is_empty()).then_some(alerts)
}

/// One `VALARM` as a JSCalendar Alert, or `None` for an alarm this mapping has
/// nothing to read it as: a program, a mail with an attachment, a sound that is
/// not a URI, or a trigger that names no moment. Dropped rather than guessed at,
/// like every other unreadable value.
///
/// The `action` and the trigger's `@type` are written out rather than left to
/// their defaults, and the `relativeTo` of a reminder before the start is left
/// off: both directions have to agree about which, or a save would read its own
/// rendering as an edit. What decides is [`drawn_alert`], which reads back exactly
/// this shape.
///
/// The lines RFC 8984 has no property for go in the `iCalendar` member (see
/// [`AlarmLines`]). A `DESCRIPTION` goes there only when it is not `title`.
/// Evolution writes the title as the text of a reminder with no message of its
/// own (with `X-EVOLUTION-NEEDS-DESCRIPTION` on an untitled event), and EDS
/// updates that text when the title changes. A sound has no text (RFC 5545
/// §3.6.6), so its `DESCRIPTION` is not read.
pub fn read_alert(
    valarm: &ICalendarComponent,
    components: &[ICalendarComponent],
    title: Option<&str>,
) -> Option<Value> {
    let stated = component_text(valarm, "ACTION")?;
    let action = [AlarmAction::Display, AlarmAction::Audio, AlarmAction::Email]
        .into_iter()
        .find(|action| stated.eq_ignore_ascii_case(action.ical()))?;
    let property = component_entry(valarm, "TRIGGER")?;
    let mut alert = json!({
        "@type": "Alert",
        "trigger": read_trigger(property, components)?,
        "action": if action == AlarmAction::Email { "email" } else { "display" },
    });
    // A dismissal in a zone, or one that names no instant, is not one RFC 9074
    // §6.1 admits. The reminder is read without it: firing again is a smaller
    // loss than losing the reminder.
    if let Some(acknowledged) = component_entry(valarm, "ACKNOWLEDGED")
        .filter(|entry| entry_param(entry, "TZID").is_none())
        .and_then(|entry| from_utc_date_time(&entry_raw_value(entry)))
    {
        alert["acknowledged"] = json!(acknowledged);
    }
    let description = component_text(valarm, "DESCRIPTION")
        .filter(|text| !text.is_empty() && Some(text.as_str()) != title)
        .filter(|_| component_entry(valarm, "X-EVOLUTION-NEEDS-DESCRIPTION").is_none())
        .filter(|_| action != AlarmAction::Audio);
    let mut lines = AlarmLines {
        description: description.as_deref(),
        audio: action == AlarmAction::Audio,
        ..AlarmLines::default()
    };
    let summary = component_text(valarm, "SUMMARY").filter(|text| !text.is_empty());
    let attendees: Vec<(Option<String>, String)> = component_entries(valarm, "ATTENDEE")
        .filter_map(|line| {
            let address = attendee_address(&entry_address(line))?;
            Some((
                entry_param(line, "CN").filter(|name| !name.is_empty()),
                address,
            ))
        })
        .collect();
    let attach: Vec<&ICalendarEntry> = component_entries(valarm, "ATTACH").collect();
    let sound = match (action, attach.as_slice()) {
        (AlarmAction::Audio, [line]) => Some(sound_of(line)?),
        // A mail attachment or a second sound has no place in the member.
        (AlarmAction::Audio, [_, _, ..]) | (AlarmAction::Email, [_, ..]) => return None,
        // RFC 5545 §3.6.6 gives a display reminder no `ATTACH`; it is not read.
        _ => None,
    };
    if action == AlarmAction::Email {
        lines.summary = summary.as_deref();
        lines.attendees = attendees
            .iter()
            .map(|(name, address)| (name.as_deref(), address.as_str()))
            .collect();
    }
    lines.attach = sound
        .as_ref()
        .map(|(media_type, uri)| (media_type.as_deref(), uri.as_str()));
    if let Some(member) = lines.member() {
        alert["iCalendar"] = member;
    }
    Some(alert)
}

/// The `FMTTYPE` and URI of the `ATTACH` of a sound, or `None` for inline data
/// (RFC 5545 §3.2.7 `ENCODING`) or a line with another parameter.
fn sound_of(line: &ICalendarEntry) -> Option<(Option<String>, String)> {
    let uri_valued = |param: &ICalendarParameter| {
        param.name.as_str().eq_ignore_ascii_case("VALUE")
            && param_text(&param.value).eq_ignore_ascii_case("URI")
    };
    if !line
        .params
        .iter()
        .all(|param| param.name.as_str().eq_ignore_ascii_case("FMTTYPE") || uri_valued(param))
    {
        return None;
    }
    // Apple names a sound of its own (`ATTACH;VALUE=URI:Basso`), not a URI, and
    // reads it back the same way, so the value is kept as it is.
    let uri = entry_raw_value(line);
    (!uri.is_empty()).then(|| {
        (
            entry_param(line, "FMTTYPE").filter(|kind| !kind.is_empty()),
            uri,
        )
    })
}

/// A `TRIGGER` as an OffsetTrigger, or as an AbsoluteTrigger when it is a
/// `DATE-TIME`; `None` for a moment this mapping cannot name.
fn read_trigger(property: &ICalendarEntry, components: &[ICalendarComponent]) -> Option<Value> {
    if entry_param(property, "VALUE").is_some_and(|kind| kind.eq_ignore_ascii_case("DATE-TIME")) {
        let when = absolute_instant(property, components)?;
        return Some(json!({"@type": "AbsoluteTrigger", "when": when}));
    }
    let offset = stated_offset(&entry_raw_value(property))?;
    let mut trigger = Map::from_iter([
        ("@type".to_owned(), json!("OffsetTrigger")),
        ("offset".to_owned(), json!(offset)),
    ]);
    // RFC 5545 §3.2.14 defaults `RELATED` to the start, and so does RFC 8984
    // §4.5.3's `relativeTo`, so only the end is stated. A value that is neither
    // is an alarm firing at a moment this mapping cannot name.
    match entry_param(property, "RELATED") {
        None => {}
        Some(related) if related.eq_ignore_ascii_case("START") => {}
        Some(related) if related.eq_ignore_ascii_case("END") => {
            trigger.insert("relativeTo".to_owned(), json!("end"));
        }
        Some(_) => return None,
    }
    Some(Value::Object(trigger))
}

/// The UTC instant a `TRIGGER;VALUE=DATE-TIME` names. RFC 5545 §3.8.6.3 wants UTC;
/// a time in a zone the document defines is converted, and a floating time or a
/// zone with no definition names no instant.
fn absolute_instant(
    property: &ICalendarEntry,
    components: &[ICalendarComponent],
) -> Option<String> {
    let value = entry_raw_value(property);
    let Some(tzid) = entry_param(property, "TZID") else {
        return from_utc_date_time(&value);
    };
    let zones = stated_zones(components);
    let zone = find_zone(&tzid, &zones)?;
    let local =
        to_local_date_time(&value).filter(|_| value.len() == 15 && !value.ends_with(['Z', 'z']))?;
    let offset = local_offset_in_zone(&zone.observances, &local)?;
    let utc = moved(&local, -offset)?;
    Some(format!("{utc}Z"))
}

/// Returns the UTC offset in seconds in force at `local` in `observances`.
///
/// Follows RFC 5545 Section 3.3.5: a repeated local time resolves to its first
/// occurrence, and a nonexistent local time in a spring-forward gap uses the
/// offset in force before the gap.
fn local_offset_in_zone(observances: &[&ICalendarComponent], local: &str) -> Option<i64> {
    let offset_near =
        |days: i64| crate::zone::offset_at(observances, &moved(local, days * 86_400)?);
    let (before, after) = (offset_near(-1)?, offset_near(1)?);
    let holds = |offset: i64| {
        let utc = moved(local, -offset)?;
        (crate::zone::offset_at(observances, &utc)? == offset).then_some(offset)
    };
    holds(before).or_else(|| holds(after)).or(Some(before))
}

/// Returns whether a recurrence rule can be losslessly mapped to iCalendar.
///
/// Returns `false` if `extra` is populated, `rscale` is set to anything other
/// than canonical `"gregorian"`, `skip` is set to anything other than canonical
/// `"omit"`, `interval` or `count` is zero, or any recurrence sub-part cannot
/// be represented in an RFC 5545 `RRULE`.
pub fn maps_recurrence_rule(rule: &RecurrenceRule) -> bool {
    rule.extra.is_empty()
        && rule
            .rscale
            .as_deref()
            .is_none_or(|scale| scale == "gregorian")
        && rule.skip.as_deref().is_none_or(|skip| skip == "omit")
        && writable(rule)
        && rule
            .by_day
            .as_ref()
            .is_none_or(|_| by_day_part(rule).is_some())
        && rule
            .by_month_day
            .as_ref()
            .is_none_or(|_| by_month_day_part(rule).is_some())
        && rule
            .by_year_day
            .as_ref()
            .is_none_or(|_| by_year_day_part(rule).is_some())
        && rule
            .by_week_no
            .as_ref()
            .is_none_or(|_| by_week_no_part(rule).is_some())
        && rule
            .by_month
            .as_ref()
            .is_none_or(|_| by_month_part(rule).is_some())
        && rule
            .by_second
            .as_ref()
            .is_none_or(|_| by_second_part(rule).is_some())
        && rule
            .by_minute
            .as_ref()
            .is_none_or(|_| by_minute_part(rule).is_some())
        && rule
            .by_hour
            .as_ref()
            .is_none_or(|_| by_hour_part(rule).is_some())
        // Only write BYSETPOS alongside another BYxxx recurrence part.
        && rule
            .by_set_position
            .as_ref()
            .is_none_or(|_| by_set_position_part(rule, !named_by_parts(rule).is_empty()).is_some())
        // Omit default WKST=MO deliberately (RFC 5545 3.3.10).
        && rule
            .first_day_of_week
            .as_deref()
            .is_none_or(|day| weekday_token(day).is_some())
}

/// Tells whether the recurrence rule of `event`, if there is one, can go to iCalendar and back.
///
/// The answer is `false` for a rule that [`maps_recurrence_rule`] refuses, and for one with so
/// many occurrences that a calendar program stops. [`event_to_ical`] leaves out the second kind.
pub fn maps_recurrence(event: &CalendarEvent) -> bool {
    let start = event.start.as_deref().unwrap_or_default();
    event
        .recurrence_rule
        .as_ref()
        .is_none_or(|rule| maps_recurrence_rule(rule) && !is_too_large(start, rule))
}

/// Returns the unstateable UNTIL value if the rule end cannot convert to DATE-TIME.
pub fn unstateable_until(rule: &RecurrenceRule) -> Option<&str> {
    rule.until
        .as_deref()
        .filter(|until| to_ical_date_time(until).is_none())
}

/// Returns whether a recurrence override can be losslessly mapped to iCalendar.
///
/// An override maps to an EXDATE (if excluded), RDATE (if added), or detached
/// VEVENT with RECURRENCE-ID (if modifying supported properties).
pub fn maps_recurrence_override(series: &CalendarEvent, id: &str, patch: &Value) -> bool {
    override_maps_by(series, id, patch, maps_override_field)
}

/// Returns whether an override maps when accompanied by time zone definitions.
pub fn sends_recurrence_override(series: &CalendarEvent, id: &str, patch: &Value) -> bool {
    override_maps_by(series, id, patch, draws_override_field)
}

/// Validates recurrence override patch fields against a predicate.
pub fn override_maps_by(
    series: &CalendarEvent,
    id: &str,
    patch: &Value,
    field: fn(&CalendarEvent, &str, &Value) -> bool,
) -> bool {
    let Some(fields) = patch.as_object() else {
        return false;
    };
    // Non-zero fractional override keys are still drawn on export so Evolution
    // displays them, but whole-map replacement must not rewrite them into
    // whole-second keys that no longer match the server's recurrence set.
    if to_ical_date_time(id).is_none() || has_nonzero_fraction(id) {
        return false;
    }
    if excluded(patch) {
        return fields.len() == 1;
    }
    override_fields(series, patch).is_some_and(|fields| {
        fields
            .iter()
            .all(|(name, value)| field(series, name, value))
    })
}

/// The override with each pointer key (RFC 8984 §1.4.9) applied to the series
/// value, so every key is a whole property. `None` for a patch §1.4.9 rejects.
pub fn override_fields(series: &CalendarEvent, patch: &Value) -> Option<Map<String, Value>> {
    let patch = patch.as_object()?;
    let usable = usable_override(series, patch)?;
    let is_same =
        usable.patch.len() == patch.len() && patch.keys().all(|key| usable.patch.contains_key(key));
    is_same.then_some(usable.fields)
}

/// An override without the pointers that RFC 8984 §1.4.9 rejects.
pub struct UsableOverride {
    /// The override in a form that §1.4.9 accepts.
    pub patch: Map<String, Value>,
    /// The same with each pointer applied, so every key is a whole property.
    /// If a pointer removed the last entry, the property is `null`.
    pub fields: Map<String, Value>,
}

/// The properties that are maps with one entry for each key.
const KEYED_PROPERTIES: [&str; 6] = [
    "alerts",
    "keywords",
    "links",
    "locations",
    "participants",
    "virtualLocations",
];

/// Leaves out each pointer of `patch` that has no parent in `series` or is below another key.
///
/// An example is the answer of a guest that is not in the series any more. An entry of a map
/// that the series does not have is no such pointer: the entries become the whole map.
/// `None` only if `series` does not serialise.
pub fn usable_override(
    series: &CalendarEvent,
    patch: &Map<String, Value>,
) -> Option<UsableOverride> {
    // §1.4.9 rule 3: no pointer may be the prefix of another.
    let is_below = |key: &str| {
        key.match_indices('/')
            .any(|(at, _)| patch.contains_key(&key[..at]))
    };
    let mut usable = Map::new();
    let mut fields = Map::new();
    let mut new_maps: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut whole = None;
    for (key, value) in patch {
        let Some((name, path)) = key.split_once('/') else {
            usable.insert(key.clone(), value.clone());
            fields.insert(key.clone(), value.clone());
            continue;
        };
        if is_below(key) {
            continue;
        }
        let name = unescaped_pointer(name);
        let before = fields.remove(&name);
        let is_new = before.is_none();
        let mut held = match before {
            Some(held) => held,
            None => {
                let series = whole.get_or_insert_with(|| serde_json::to_value(series).ok());
                series.as_ref()?.get(&name).cloned().unwrap_or(Value::Null)
            }
        };
        if held.is_null() && !path.contains('/') && KEYED_PROPERTIES.contains(&name.as_str()) {
            if !value.is_null() {
                let entries = new_maps.entry(name).or_default();
                entries.insert(unescaped_pointer(path), value.clone());
            }
            continue;
        }
        let is_applied = patch_at(&mut held, path, value).is_some();
        if is_applied {
            usable.insert(key.clone(), value.clone());
        }
        if is_applied || !is_new {
            fields.insert(name, held);
        }
    }
    for (name, entries) in new_maps {
        usable.insert(name.clone(), Value::Object(entries.clone()));
        fields.insert(name, Value::Object(entries));
    }
    for name in KEYED_PROPERTIES {
        if let Some(value) = fields.get_mut(name)
            && !patch.contains_key(name)
            && value.as_object().is_some_and(Map::is_empty)
        {
            *value = Value::Null;
        }
    }
    Some(UsableOverride {
        patch: usable,
        fields,
    })
}

/// One RFC 6901 reference token with `~1` and `~0` undone.
fn unescaped_pointer(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

/// Applies one patch below `property`, or `None` where §1.4.9 rules 1 and 2
/// make it invalid (a missing parent, or a parent that is not an object).
fn patch_at(property: &mut Value, path: &str, value: &Value) -> Option<()> {
    let tokens: Vec<String> = path.split('/').map(unescaped_pointer).collect();
    let (last, parents) = tokens.split_last()?;
    let mut parent = property;
    for token in parents {
        parent = parent.as_object_mut()?.get_mut(token)?;
    }
    let parent = parent.as_object_mut()?;
    match value {
        Value::Null => {
            parent.remove(last);
        }
        _ => {
            parent.insert(last.clone(), value.clone());
        }
    }
    Some(())
}

/// Returns whether an override patch field maps losslessly to iCalendar.
pub fn maps_override_field(series: &CalendarEvent, name: &str, value: &Value) -> bool {
    match name {
        "excluded" => value.is_boolean(),
        _ if !OVERRIDE_PROPERTIES.contains(&name) => false,
        // Rejects unmapped status strings.
        "status" => value.is_null() || value.as_str().is_some_and(known_status),
        // Maps freeBusyStatus to TRANSP. Null resets to default.
        "freeBusyStatus" => value.is_null() || value.as_str().is_some_and(known_transparency),
        // Maps priority to integer PRIORITY. Null resets to default.
        "priority" => value.is_null() || value.as_i64().is_some_and(known_priority),
        // Maps privacy to CLASS. Null resets to default.
        "privacy" => value.is_null() || value.as_str().is_some_and(known_privacy),
        // Maps color to COLOR: CSS3 names only.
        "color" => value.is_null() || value.as_str().is_some_and(known_color),
        // Maps keywords to CATEGORIES. Rejects empty map.
        "keywords" => {
            value.is_null()
                || value.as_object().is_some_and(|tags| {
                    !tags.is_empty() && tags.iter().all(|(tag, set)| maps_keyword(tag, set))
                })
        }
        // Maps alerts to VALARM when useDefaultAlerts is false.
        "alerts" => {
            !uses_default_alerts(series)
                && (value.is_null()
                    || value.as_object().is_some_and(|alerts| {
                        !alerts.is_empty()
                            && alerts
                                .iter()
                                .all(|(key, alert)| drawn_alert(key, alert, None).is_some())
                    }))
        }
        // The instance's own LOCATION and ATTENDEE lines state these whole.
        "locations" | "participants" => {
            value.is_null()
                || value
                    .as_object()
                    .is_some_and(|map| !map.is_empty() && restated_exactly(name, value))
        }
        // Validates start as an iCalendar DATE-TIME.
        "start" => value.as_str().and_then(to_ical_date_time).is_some(),
        // Validates timeZone against standard IANA names.
        "timeZone" => value.is_null() || value.as_str().is_some_and(names_time_zone),
        // Validates duration as an ISO 8601 duration.
        "duration" => value.is_null() || value.as_str().and_then(stated_duration).is_some(),
        // title, description.
        _ => value.is_null() || value.as_str().is_some_and(|text| !text.is_empty()),
    }
}

/// Whether an instance component carries `value` of `name` so that reading it
/// gives the same value back, keys included: nothing the lines leave out is lost.
pub fn restated_exactly(name: &str, value: &Value) -> bool {
    let Ok(mut map) = serde_json::from_value::<BTreeMap<String, Value>>(value.clone()) else {
        return false;
    };
    if name == "participants" {
        map.values_mut().for_each(use_roles);
    }
    let mut probe = CalendarEvent::default();
    probe.start = Some("2026-01-01T00:00:00".to_owned());
    let pick: fn(&mut CalendarEvent) -> &mut Option<BTreeMap<String, Value>> = match name {
        "locations" => |event| &mut event.locations,
        "participants" => |event| &mut event.participants,
        _ => return false,
    };
    *pick(&mut probe) = Some(map);
    let wanted = pick(&mut probe).clone();
    ical_to_event(&event_to_ical(&probe)).is_ok_and(|mut back| *pick(&mut back) == wanted)
}

/// Returns whether an override field can be drawn, admitting defined custom time zones.
pub fn draws_override_field(series: &CalendarEvent, name: &str, value: &Value) -> bool {
    match name {
        "timeZone" => {
            value.is_null()
                || value
                    .as_str()
                    .is_some_and(|tzid| names_time_zone(tzid) || defines_time_zone(series, tzid))
        }
        _ => maps_override_field(series, name, value),
    }
}

/// Returns whether an override patch excludes the instance (`"excluded": true`).
pub fn excluded(patch: &Value) -> bool {
    patch.get("excluded") == Some(&Value::Bool(true))
}

/// Returns whether the parts of a rule other than its end can be written.
fn repeats(rule: &RecurrenceRule) -> bool {
    !rule.frequency.is_empty()
        && rule.interval.is_none_or(|interval| interval >= 1)
        && rule.count.is_none_or(|count| count >= 1)
}

/// Returns whether an `RRULE` has a non-empty frequency, positive `interval`
/// and `count` (when set), and a valid `until` DATE-TIME (when set).
pub fn writable(rule: &RecurrenceRule) -> bool {
    repeats(rule)
        && rule
            .until
            .as_deref()
            .is_none_or(|until| to_ical_date_time(until).is_some())
}

/// Renders a [`CalendarEvent`] as an iCalendar `VCALENDAR` string.
///
/// The text leaves out data that iCalendar cannot carry. A recurrence rule with
/// an end date in a named time zone needs the time zone database of the system.
/// Without the database, the `UNTIL` of a JMAP event is in local time, not UTC.
pub fn event_to_ical(event: &CalendarEvent) -> String {
    event_calendar(event, None).to_ics()
}

/// Renders an event as iCalendar, embedding downloaded JMAP blob links as
/// inline binary `ATTACH` properties on the master `VEVENT`.
pub fn event_to_ical_with_attachments(
    event: &CalendarEvent,
    attachments: &[crate::attachments::ResolvedAttachment],
) -> String {
    let empty = BTreeMap::new();
    event_calendar_with_attachments(event, None, attachments, &empty).to_ics()
}

/// Renders an event as iCalendar, embedding downloaded JMAP blob links on both
/// the master `VEVENT` and any detached `RECURRENCE-ID` `VEVENT`s keyed by
/// their `recurrenceOverrides` local date-time key.
///
/// An occurrence with an empty list gets its own `VEVENT` with no file.
pub fn event_to_ical_with_all_attachments(
    event: &CalendarEvent,
    attachments: &[crate::attachments::ResolvedAttachment],
    occurrence_attachments: &BTreeMap<String, Vec<crate::attachments::ResolvedAttachment>>,
) -> String {
    event_calendar_with_attachments(event, None, attachments, occurrence_attachments).to_ics()
}

/// Renders an iTIP scheduling message payload (RFC 5546 3.2).
pub fn scheduling_ical(event: &CalendarEvent, method: &str, recurrence_id: Option<&str>) -> String {
    match recurrence_id {
        None => event_calendar(event, Some(method)).to_ics(),
        Some(recurrence_id) => instance_calendar(event, method, recurrence_id).to_ics(),
    }
}

pub fn event_calendar(event: &CalendarEvent, method: Option<&str>) -> Component {
    let empty = BTreeMap::new();
    event_calendar_with_attachments(event, method, &[], &empty)
}

fn event_calendar_with_attachments(
    event: &CalendarEvent,
    method: Option<&str>,
    attachments: &[crate::attachments::ResolvedAttachment],
    occurrence_attachments: &BTreeMap<String, Vec<crate::attachments::ResolvedAttachment>>,
) -> Component {
    let start = event.start.as_deref().and_then(to_ical_date_time);
    // Whether this event goes out as a date rather than a date-time, which is
    // the whole of `showWithoutTime` on this side. Decided once for the whole
    // document: `DTSTART`, `DURATION`, an `RRULE`'s `UNTIL`, the named instances
    // and every edited instance's own `RECURRENCE-ID` have to agree about it.
    let as_a_date = start
        .as_deref()
        .is_some_and(|start| shows_without_time(event, start));
    let zone = event.time_zone.as_deref();

    let mut vevent = vevent_of_with_attachments(event, as_a_date, zone, None, attachments);

    let cleaned_zone = zone.and_then(clean_tzid);
    for rule in event.recurrence_rule.iter() {
        if let Some(entry) = rule_to_rrule(
            rule,
            Ends::In(Zoned::named(cleaned_zone.as_deref())),
            as_a_date,
        )
        .filter(|_| !is_too_large(event.start.as_deref().unwrap_or_default(), rule))
        .and_then(|v| rrule_entry(&v))
        {
            vevent = vevent.with(entry);
        }
    }

    // Before the envelope, because which zones the document has to define is
    // decided by the components in it: an occurrence that moved into one of its
    // own names a second `TZID`. See `drawn_time_zones`.
    let instances = modified_instances_with_attachments(event, occurrence_attachments);
    let detached_ids: BTreeSet<&str> = instances
        .iter()
        .map(|(override_id, _, _)| override_id.as_str())
        .collect();

    // The instances named one at a time. Both properties take a list, so each
    // kind is one content line however many instances it holds.
    for (name, is_excluded) in [("EXDATE", true), ("RDATE", false)] {
        let dates: Vec<String> = event
            .recurrence_overrides
            .iter()
            .flatten()
            .filter(|(_, patch)| excluded(patch) == is_excluded)
            .filter(|(id, _)| !detached_ids.contains(id.as_str()))
            .filter_map(|(id, _)| to_ical_date_time(id))
            .collect();
        if !dates.is_empty() {
            vevent = vevent.with(dated(name, &dates, as_a_date, zone));
        }
    }

    let mut calendar = Component::new("VCALENDAR")
        .with(make_entry("VERSION", "2.0"))
        .with(make_entry("PRODID", PRODID));
    if let Some(method) = method {
        calendar = calendar.with(make_entry("METHOD", method));
    }
    // Ahead of the events that refer to them, which is where a reader resolving a
    // `TZID` as it walks wants them.
    let tz_instances: Vec<(String, CalendarEvent)> = instances
        .iter()
        .map(|(_, ical_id, instance)| (ical_id.clone(), instance.clone()))
        .collect();
    for vtimezone in drawn_time_zones(event, &tz_instances, as_a_date) {
        calendar = calendar.with_child(vtimezone);
    }
    calendar = calendar.with_child(vevent);
    for (override_id, ical_id, instance) in &instances {
        let occ_attachments = occurrence_attachments
            .get(override_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        calendar = calendar.with_child(vevent_of_with_attachments(
            instance,
            as_a_date,
            zone,
            Some(ical_id),
            occ_attachments,
        ));
    }
    calendar
}

/// [`event_calendar`]'s single-occurrence counterpart: one `VEVENT`, carrying
/// a `RECURRENCE-ID` rather than the series' own `RRULE`/`EXDATE`/`RDATE`,
/// since `event` here already stands for the one occurrence the message is
/// about rather than the whole series.
pub fn instance_calendar(event: &CalendarEvent, method: &str, recurrence_id: &str) -> Component {
    let start = event.start.as_deref().and_then(to_ical_date_time);
    let as_a_date = start
        .as_deref()
        .is_some_and(|start| shows_without_time(event, start));
    let zone = event.time_zone.as_deref();

    let rendered_recurrence_id =
        to_ical_date_time(recurrence_id).unwrap_or_else(|| recurrence_id.to_owned());
    let vevent = vevent_of(event, as_a_date, zone, Some(&rendered_recurrence_id));

    let mut calendar = Component::new("VCALENDAR")
        .with(make_entry("VERSION", "2.0"))
        .with(make_entry("PRODID", PRODID))
        .with(make_entry("METHOD", method));
    for vtimezone in drawn_time_zones(event, &[], as_a_date) {
        calendar = calendar.with_child(vtimezone);
    }
    calendar.with_child(vevent)
}

/// Returns document `VTIMEZONE` components for custom or solidus-prefixed time zones.
///
/// Standard IANA zones resolve from system tables. Custom zones require
/// in-document `VTIMEZONE` definitions (RFC 5545 3.2.19 and RFC 8984 1.4.8).
/// Emits each unique timezone definition once in occurrence order.
fn drawn_time_zones(
    event: &CalendarEvent,
    instances: &[(String, CalendarEvent)],
    as_a_date: bool,
) -> Vec<Component> {
    // A date-valued `DTSTART` takes no `TZID` at all (RFC 5545 3.2.19).
    if as_a_date {
        return Vec::new();
    }
    let Some(definitions) = event.time_zones.as_ref() else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut drawn = Vec::new();
    for tzid in std::iter::once(event.time_zone.as_deref())
        .chain(
            instances
                .iter()
                .map(|(_, instance)| instance.time_zone.as_deref()),
        )
        .flatten()
    {
        let Some(cleaned) = clean_tzid(tzid) else {
            continue;
        };
        if names_time_zone(&cleaned) || is_utc(&cleaned) || seen.contains(&cleaned) {
            continue;
        }
        if let Some(vtimezone) = definition_of(definitions, tzid)
            .and_then(|definition| vtimezone_of(&cleaned, definition))
        {
            seen.insert(cleaned);
            drawn.push(vtimezone);
        }
    }
    drawn
}

/// Retrieves a `timeZones` definition by identifier, handling solidus prefixes.
pub fn definition_of<'a>(
    definitions: &'a BTreeMap<String, Value>,
    tzid: &str,
) -> Option<&'a Value> {
    definitions
        .get(tzid)
        .or_else(|| definitions.get(tzid.trim_start_matches('/')))
}

/// Returns the RFC 8984 4.7.2 TimeZone entry for `tzid` if defined on `event`.
pub fn time_zone_definition<'a>(event: &'a CalendarEvent, tzid: &str) -> Option<&'a Value> {
    definition_of(event.time_zones.as_ref()?, tzid)
}

/// Returns whether the event time zone can be represented for server persistence.
///
/// Floating events and IANA names are valid. Custom solidus-prefixed identifiers
/// require a complete in-event `timeZones` definition (RFC 8984 1.4.8).
pub fn maps_time_zone(event: &CalendarEvent) -> bool {
    let Some(tzid) = event.time_zone.as_deref().filter(|s| !s.is_empty()) else {
        return true;
    };
    names_time_zone(tzid) || defines_time_zone(event, tzid)
}

/// Returns whether `event` defines custom timezone `tzid` with valid VTIMEZONE components.
pub fn defines_time_zone(event: &CalendarEvent, tzid: &str) -> bool {
    tzid.starts_with('/')
        && clean_tzid(tzid).as_deref() == Some(tzid)
        && event
            .time_zones
            .as_ref()
            .and_then(|definitions| definition_of(definitions, tzid))
            .and_then(|definition| vtimezone_of(tzid, definition))
            .is_some()
}

/// Converts an RFC 8984 4.7.2 TimeZone to a `VTIMEZONE` component.
///
/// Returns `None` if the definition contains unmappable observances or rules.
pub fn vtimezone_of(tzid: &str, definition: &Value) -> Option<Component> {
    let tzid = clean_tzid(tzid)?;
    let mut vtimezone = Component::new("VTIMEZONE").with(make_entry("TZID", &tzid));
    let mut observances = 0;
    for (name, member) in [("STANDARD", "standard"), ("DAYLIGHT", "daylight")] {
        let rules = match definition.get(member) {
            None | Some(Value::Null) => continue,
            Some(rules) => rules.as_array()?,
        };
        for rule in rules {
            vtimezone = vtimezone.with_child(observance(name, rule)?);
            observances += 1;
        }
    }
    (observances > 0).then_some(vtimezone)
}

/// Converts an RFC 8984 4.7.2 TimeZoneRule to a STANDARD or DAYLIGHT component.
pub fn observance(name: &str, rule: &Value) -> Option<Component> {
    let member = |name: &str| rule.get(name).and_then(Value::as_str);
    let offset_from = member("offsetFrom").and_then(utc_offset)?;
    let mut observance = Component::new(name)
        .with(make_entry(
            "DTSTART",
            &member("start").and_then(to_ical_date_time)?,
        ))
        .with(make_entry("TZOFFSETFROM", &offset_from))
        .with(make_entry(
            "TZOFFSETTO",
            &member("offsetTo").and_then(utc_offset)?,
        ));

    // Formats recurrence rules for the timezone observance.
    let rules_iter: Box<dyn Iterator<Item = &Value>> =
        if let Some(arr) = rule.get("recurrenceRules").and_then(Value::as_array) {
            Box::new(arr.iter())
        } else if let Some(arr) = rule.get("recurrenceRule").and_then(Value::as_array) {
            Box::new(arr.iter())
        } else if let Some(single) = rule.get("recurrenceRule").filter(|v| v.is_object()) {
            Box::new(std::iter::once(single))
        } else {
            Box::new(std::iter::empty())
        };

    for value in rules_iter {
        let recurrence: RecurrenceRule = serde_json::from_value(value.clone()).ok()?;
        if !maps_recurrence_rule(&recurrence) || is_too_large(member("start")?, &recurrence) {
            return None;
        }
        let rrule_str = rule_to_rrule(&recurrence, Ends::At(&offset_from), false)?;
        let entry = rrule_entry(&rrule_str)?;
        observance = observance.with(entry);
    }

    // Formats explicit transition dates (RFC 8984 Section 4.7.2 recurrenceOverrides)
    // as local RDATE lines relative to TZOFFSETFROM (RFC 5545 Section 3.6.5).
    if let Some(overrides_val) = rule.get("recurrenceOverrides")
        && !overrides_val.is_null()
    {
        let overrides = overrides_val.as_object()?;
        let mut rdates = BTreeSet::new();
        for (key, patch) in overrides {
            // RFC 8984 Section 4.7.2 requires every TimeZoneRule override patch
            // to be the empty JSON object `{}`.
            if !patch.as_object().is_some_and(Map::is_empty) {
                return None;
            }
            rdates.insert(to_ical_date_time(key)?);
        }
        for stamp in rdates {
            observance = observance.with(make_entry("RDATE", &stamp));
        }
    }

    // What a reader shows for the offset: `CET`, `CEST`. RFC 8984 §4.7.2 keys
    // the names by locale-independent name; RFC 5545 §3.8.3.2 admits several
    // `TZNAME`s and distinguishes them by `LANGUAGE`, which the JSCalendar side
    // does not carry, so each name is drawn plainly.
    for named in rule
        .get("names")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, wanted)| *wanted == &Value::Bool(true))
        .map(|(name, _)| name)
    {
        observance = observance.with(make_entry("TZNAME", named));
    }
    Some(observance)
}

/// An RFC 5545 §3.3.14 UTC-OFFSET (`±hhmm[ss]`) or `None` for a value that is
/// no offset.
///
/// The one place the two formats may spell the same thing differently: RFC 8984
/// §4.7.2 states the same value iCalendar does, and JSON in the wild puts colons
/// in it. Both are read; what is written is iCalendar's, which is the format the
/// property this feeds is defined in.
///
/// `-0000` is picked out by the grammar itself: §3.3.14 forbids it, because the
/// sign says which side of UTC the zone is on and there is no negative zero.
pub fn utc_offset(value: &str) -> Option<String> {
    let (sign, digits) = value.split_at_checked(1)?;
    if !matches!(sign, "+" | "-") {
        return None;
    }
    let digits: String = digits.replace(':', "");
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let field = |at: usize| digits.get(at..at + 2)?.parse::<u32>().ok();
    let (hours, minutes) = (field(0)?, field(2)?);
    let seconds = match digits.len() {
        4 => 0,
        6 => field(4)?,
        _ => return None,
    };
    if hours > 23 || minutes > 59 || seconds > 60 {
        return None;
    }
    if sign == "-" && (hours, minutes, seconds) == (0, 0, 0) {
        return None;
    }
    // The seconds are written only when there are any: a whole number of minutes
    // is the short form, whichever way the server stated it.
    match seconds {
        0 => Some(format!("{sign}{hours:02}{minutes:02}")),
        _ => Some(format!("{sign}{hours:02}{minutes:02}{seconds:02}")),
    }
}

/// One `VEVENT`: the properties an event and an edited instance of it spell the
/// same way, plus the `RECURRENCE-ID` that makes it the latter.
///
/// The recurrence itself is *not* here. A series states its rules and its named
/// instances; an instance edited on its own states neither, because it is one
/// occurrence and RFC 5545 §3.8.4.4 already says which.
///
/// The two date-times this writes are in **two different zones** whenever an
/// instance moved into one of its own. `DTSTART` is in the event's own zone,
/// which for an instance is what its override said; `RECURRENCE-ID` is in
/// `series_zone`, because it names the occurrence the recurrence rules generated
/// and those run on the series' clock (RFC 5545 §3.8.4.4: the value has to
/// match the series' `DTSTART`, or it points at an instant the series never
/// generated and the edit attaches to nothing). For the series itself the two
/// are the same zone.
fn vevent_of(
    event: &CalendarEvent,
    as_a_date: bool,
    series_zone: Option<&str>,
    recurrence_id: Option<&str>,
) -> Component {
    vevent_of_with_attachments(event, as_a_date, series_zone, recurrence_id, &[])
}

fn vevent_of_with_attachments(
    event: &CalendarEvent,
    as_a_date: bool,
    series_zone: Option<&str>,
    recurrence_id: Option<&str>,
    attachments: &[crate::attachments::ResolvedAttachment],
) -> Component {
    let mut vevent = Component::new("VEVENT");

    // EDS keys its cache on the iCalendar UID and passes it back to
    // load_component_sync()/remove_component_sync(), so it has to be the
    // identifier the JMAP methods take: the server-assigned id. The
    // JSCalendar uid, which is a different namespace, rides alongside; before
    // the first CalendarEvent/set there is no id and it stands in. An edited
    // instance carries the series' own, which is what ties the two together.
    if let Some(uid) = event
        .id
        .as_ref()
        .map(|id| id.as_str())
        .or(event.uid.as_deref())
    {
        vevent = vevent.with(make_entry("UID", uid));
    }
    if let Some(uid) = &event.uid {
        vevent = vevent.with(make_entry(X_JMAP_UID, uid));
    }
    if let Some(recurrence_id) = recurrence_id {
        vevent = vevent.with(dated(
            RECURRENCE_ID,
            std::slice::from_ref(&recurrence_id.to_owned()),
            as_a_date,
            series_zone,
        ));
    }

    // Timestamp properties CREATED, DTSTAMP, and LAST-MODIFIED.
    for (name, value) in [
        ("CREATED", &event.created),
        ("DTSTAMP", &event.updated),
        ("LAST-MODIFIED", &event.updated),
    ] {
        if let Some(stamp) = value.as_deref().and_then(to_utc_date_time) {
            vevent = vevent.with(make_entry(name, &stamp));
        }
    }
    // RFC 5545 §3.8.7.4: with no `SEQUENCE`, a reader assumes revision 0.
    if let Some(sequence) = event.sequence {
        vevent = vevent.with(make_entry("SEQUENCE", &sequence.to_string()));
    }

    if let Some(title) = event.title.as_deref().filter(|value| !value.is_empty()) {
        vevent = vevent.with(make_entry("SUMMARY", title));
    }
    if let Some(description) = event
        .description
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        vevent = vevent.with(make_entry("DESCRIPTION", description));
        if let Some(content_type) = description_content_type(event) {
            vevent = vevent.with(
                make_entry("X-ALT-DESC", description).with_named_param("FMTTYPE", &content_type),
            );
        }
    }

    if let Some(start) = event.start.as_deref().and_then(to_ical_date_time) {
        vevent = vevent.with(dated(
            "DTSTART",
            std::slice::from_ref(&start),
            as_a_date,
            event.time_zone.as_deref(),
        ));
    }

    // Only emit DURATION when validated by stated_duration.
    if let Some(duration) = event.duration.as_deref().and_then(stated_duration) {
        vevent = vevent.with(make_entry("DURATION", &duration));
    }

    if let Some(status) = event.status.as_deref().and_then(ical_status) {
        vevent = vevent.with(make_entry("STATUS", status));
    }

    // Emit TRANSP if specified (RFC 5545 3.8.2.7).
    if let Some(transparency) = event
        .free_busy_status
        .as_deref()
        .and_then(ical_transparency)
    {
        vevent = vevent.with(make_entry("TRANSP", transparency));
    }

    // Emit PRIORITY within the standard integer range (RFC 5545 3.8.1.9).
    if let Some(priority) = event.priority.filter(|priority| known_priority(*priority)) {
        vevent = vevent.with(
            ICalendarEntry::new(ICalendarProperty::Priority)
                .with_value(ICalendarValue::Integer(priority)),
        );
    }

    // Emit CLASS privacy classification (RFC 5545 3.8.1.3).
    if let Some(privacy) = event.privacy.as_deref().and_then(ical_privacy) {
        vevent = vevent.with(make_entry("CLASS", privacy));
    }

    // Emit COLOR for a CSS3 name only (RFC 7986 5.9).
    if let Some(color) = event.color.as_deref().filter(|color| known_color(color)) {
        vevent = vevent.with(make_entry("COLOR", color));
    }

    // Emit LOCATION with X-JMAP-KEY parameter.
    if let Some((key, name)) = drawn_place(event) {
        vevent = vevent
            .with(make_entry("LOCATION", name).with_named_params(X_JMAP_KEY, safe_jmap_key(key)));
    }

    // Emit GEO for the main or first place whose coordinates are a `geo:` URI
    // (RFC 5545 3.8.1.6, RFC 8984 4.2.5).
    if let Some((key, latitude, longitude)) = drawn_geo(event) {
        let entry = ICalendarEntry::new(ICalendarProperty::Geo)
            .with_value(ICalendarValue::Text(latitude.to_owned()))
            .with_value(ICalendarValue::Text(longitude.to_owned()))
            .with_named_params(X_JMAP_KEY, safe_jmap_key(key));
        vevent = vevent.with(entry);
    }

    // Emit CONFERENCE lines for virtual locations.
    for line in drawn_conferences(event) {
        vevent = vevent.with(line);
    }

    // Emit ATTACH, IMAGE and URL lines for external links not already emitted as binary blobs.
    let mut emitted_url = false;
    for (key, link) in event.links.iter().flatten() {
        if attachments.iter().any(|att| att.key == *key) {
            continue;
        }
        if let Some(line) = drawn_link_with_url(key, link, !emitted_url) {
            if line.name.as_str().eq_ignore_ascii_case("URL") {
                emitted_url = true;
            }
            vevent = vevent.with(line);
        }
    }
    for attachment in attachments {
        vevent = vevent.with(crate::attachments::drawn_inline_attachment(attachment));
    }

    // Emit RELATED-TO lines for event relationships (RFC 5545 §3.8.4.5, RFC 8984 §4.1.3).
    for line in drawn_related_to(event) {
        vevent = vevent.with(line);
    }

    // Emit COMMENT and unmodeled X- lines kept in the iCalendar member.
    for line in drawn_passthrough(event) {
        vevent = vevent.with(line);
    }

    // Emit CATEGORIES tag list.
    let tags = drawn_tags(event);
    if !tags.is_empty() {
        vevent = vevent.with(
            ICalendarEntry::new(ICalendarProperty::Categories).with_values(
                tags.into_iter()
                    .map(|t| ICalendarValue::Text(t.to_owned()))
                    .collect(),
            ),
        );
    }

    // Emit ORGANIZER and ATTENDEE lines.
    for line in drawn_participants(event) {
        vevent = vevent.with(line);
    }

    // Emit VALARM subcomponents.
    for valarm in drawn_alarms(event) {
        vevent = vevent.with_child(valarm);
    }

    vevent
}

/// Returns modified instances as separate VEVENTs with RECURRENCE-ID,
/// including overrides that carry resolved per-occurrence inline attachments.
fn modified_instances_with_attachments(
    event: &CalendarEvent,
    occurrence_attachments: &BTreeMap<String, Vec<crate::attachments::ResolvedAttachment>>,
) -> Vec<(String, String, CalendarEvent)> {
    event
        .recurrence_overrides
        .iter()
        .flatten()
        .filter_map(|(id, patch)| {
            if excluded(patch) {
                return None;
            }
            let ical_id = to_ical_date_time(id)?;
            // An empty list means that the occurrence does not have the files of the series.
            let has_attachments = occurrence_attachments.contains_key(id);
            let instance = modified_instance(event, id, patch)
                .or_else(|| has_attachments.then(|| inherited_instance(event, id)))?;
            Some((id.clone(), ical_id, instance))
        })
        .collect()
}

/// Builds a detached [`CalendarEvent`] instance inheriting all baseline series
/// properties for occurrence `id`.
fn inherited_instance(event: &CalendarEvent, id: &str) -> CalendarEvent {
    let mut instance = CalendarEvent::default();
    instance.id = event.id.clone();
    instance.uid = event.uid.clone();
    // Server-managed timestamps are inherited from the series.
    instance.created = event.created.clone();
    instance.updated = event.updated.clone();
    instance.sequence = event.sequence;
    instance.title = event.title.clone();
    instance.description = event.description.clone();
    instance.start = Some(id.to_owned());
    instance.time_zone = event.time_zone.clone();
    instance.duration = event.duration.clone();
    instance.show_without_time = event.show_without_time;
    instance.status = event.status.clone();
    instance.free_busy_status = event.free_busy_status.clone();
    instance.priority = event.priority;
    instance.privacy = event.privacy.clone();
    // Inherit baseline properties not modified by the override (RFC 8984 4.3.5).
    instance.locations = event.locations.clone();
    instance.main_location_id = event.main_location_id.clone();
    // Inherit virtual locations from the series.
    instance.virtual_locations = event.virtual_locations.clone();
    // Inherit external links from the series.
    instance.links = event.links.clone();
    instance.keywords = event.keywords.clone();
    instance.alerts = event.alerts.clone();
    // Inherit participants and the organizer from the series.
    instance.participants = event.participants.clone();
    instance.organizer_calendar_address = event.organizer_calendar_address.clone();
    // Inherit unmodeled properties and alert settings from the series.
    instance.use_default_alerts = event.use_default_alerts;
    instance.color = event.color.clone();
    instance.locale = event.locale.clone();
    instance.localizations = event.localizations.clone();
    instance.extra = event.extra.clone();
    instance
}

/// Builds a detached [`CalendarEvent`] instance from an override patch.
///
/// Inherits unmodified baseline properties from the series.
fn modified_instance(event: &CalendarEvent, id: &str, patch: &Value) -> Option<CalendarEvent> {
    if excluded(patch) {
        return None;
    }
    // A pointer that does not resolve hides no other key.
    let fields = usable_override(event, patch.as_object()?)?.fields;
    let mut instance = inherited_instance(event, id);

    let mut modified = false;
    let mut check_locations = false;
    let mut check_participants = false;
    for (name, value) in &fields {
        match name.as_str() {
            // Draw rich, multi-entry, or server-keyed location and participant
            // overrides for display even when `draws_override_field` refuses
            // them for whole-map save replacement (`restated_exactly`).
            "locations" => {
                if value.is_null() {
                    instance.locations = None;
                    if !fields.contains_key("mainLocationId") {
                        instance.main_location_id = None;
                    }
                    modified = true;
                } else if let Some(entries) = value.as_object() {
                    let map: BTreeMap<String, Value> = entries
                        .iter()
                        .map(|(key, entry)| (key.clone(), entry.clone()))
                        .collect();
                    instance.locations = (!map.is_empty()).then_some(map);
                    if draws_override_field(event, name, value) {
                        modified = true;
                    } else {
                        check_locations = true;
                    }
                }
                continue;
            }
            "mainLocationId" => {
                if value.is_null() {
                    instance.main_location_id = None;
                    check_locations = true;
                } else if let Some(main_id) = value.as_str().filter(|text| !text.is_empty()) {
                    instance.main_location_id = Some(main_id.into());
                    check_locations = true;
                }
                continue;
            }
            "participants" => {
                if value.is_null() {
                    instance.participants = None;
                    check_participants = true;
                } else if let Some(entries) = value.as_object() {
                    let map: BTreeMap<String, Value> = entries
                        .iter()
                        .map(|(key, entry)| (key.clone(), entry.clone()))
                        .collect();
                    instance.participants = (!map.is_empty()).then_some(map);
                    check_participants = true;
                }
                continue;
            }
            _ => {}
        }
        if !draws_override_field(event, name, value) {
            continue;
        }
        // The one restatable property that is not text. Checked above, so a null
        // clears the importance and anything else is an integer inside the range
        // both formats admit.
        if name == "priority" {
            instance.priority = value.as_i64();
            modified = true;
            continue;
        }
        // The one restatable property that is a set, and the one that replaces
        // rather than adds to what it inherited: a PatchObject sets the property to
        // the value it names, so an override naming one tag is an occurrence filed
        // under that tag alone. Checked above, so a null empties it and every entry
        // is one the `CATEGORIES` line carries.
        if name == "keywords" {
            instance.keywords = value.as_object().map(|tags| {
                tags.iter()
                    .map(|(tag, set)| (tag.clone(), set.clone()))
                    .collect()
            });
            modified = true;
            continue;
        }
        // The set that is drawn as components rather than as a line, replacing what
        // it inherited for the same reason: an override naming one reminder is an
        // occurrence with that reminder alone. Checked above, so a null leaves the
        // occurrence unreminded, every entry is one a `VALARM` states whole, and
        // the series does not hold the flag that would make all of them unread.
        if name == "alerts" {
            instance.alerts = value.as_object().map(|alerts| {
                alerts
                    .iter()
                    .map(|(key, alert)| (key.clone(), alert.clone()))
                    .collect()
            });
            modified = true;
            continue;
        }
        // Checked above: a null removes the property, and anything else here is
        // the non-empty string that sets it.
        let text = value.as_str().map(str::to_owned);
        match name.as_str() {
            "title" => instance.title = text,
            "description" => instance.description = text,
            "duration" => instance.duration = text,
            "status" => instance.status = text,
            "freeBusyStatus" => instance.free_busy_status = text,
            "privacy" => instance.privacy = text,
            "color" => instance.color = text,
            "start" => instance.start = text,
            "timeZone" => instance.time_zone = text,
            // `excluded: false`, which says only that the instance happens :
            // and it happening is what an override with no other content
            // already means.
            _ => continue,
        }
        modified = true;
    }
    if !modified && check_locations {
        modified = (drawn_place(&instance), drawn_geo(&instance))
            != (drawn_place(event), drawn_geo(event));
    }
    if !modified && check_participants {
        modified = drawn_participants(&instance) != drawn_participants(event);
    }
    modified.then_some(instance)
}

/// A property carrying date-times in the one form this event spells them in.
///
/// `DTSTART` decides that form, and RFC 5545 obliges the properties that name
/// instances of it to agree: an `EXDATE` or `RDATE` in a different value type or
/// a different zone (§3.8.5.1, §3.8.5.2) resolves against another clock than the
/// occurrences it is meant to add to or remove from, so the exclusion misses and
/// the deleted appointment comes back. One function for all three is how they
/// are kept from drifting apart.
///
/// Each value is a rendered `YYYYMMDDTHHMMSS`; the caller has already decided
/// whether the event is written as a date, which is the only case where the time
/// may be dropped.
pub fn dated(name: &str, values: &[String], as_a_date: bool, zone: Option<&str>) -> ICalendarEntry {
    let prop = ICalendarProperty::parse(name.as_bytes())
        .unwrap_or_else(|| ICalendarProperty::Other(name.to_ascii_uppercase()));
    let zone = zone.and_then(clean_tzid);
    match (as_a_date, zone.as_deref()) {
        // A DATE value, RFC 5545 §3.6.1's other form of an event. The parameter
        // is required: these properties are DATE-TIME by default, and libical
        // refuses the whole component over a value that is not one.
        (true, _) => {
            let vals = values
                .iter()
                .map(|value| {
                    let date_val = if value.len() >= 8 && value.is_char_boundary(8) {
                        &value[..8]
                    } else {
                        value.as_str()
                    };
                    ICalendarValue::Text(date_val.to_owned())
                })
                .collect();
            ICalendarEntry::new(prop)
                .with_values(vals)
                .with_named_param("VALUE", "DATE")
        }
        // Form 2: UTC instant ending in 'Z'.
        (false, Some(zone)) if is_utc(zone) => {
            let vals = values
                .iter()
                .map(|value| ICalendarValue::Text(format!("{value}Z")))
                .collect();
            ICalendarEntry::new(prop).with_values(vals)
        }
        // Form 3: Local time with TZID parameter (RFC 5545 3.2.19).
        (false, Some(zone)) => {
            let vals = values
                .iter()
                .map(|value| ICalendarValue::Text(value.clone()))
                .collect();
            ICalendarEntry::new(prop)
                .with_values(vals)
                .with_named_param("TZID", zone)
        }
        // Form 1, floating. Inventing UTC here would move the event.
        (false, None) => {
            let vals = values
                .iter()
                .map(|value| ICalendarValue::Text(value.clone()))
                .collect();
            ICalendarEntry::new(prop).with_values(vals)
        }
    }
}

/// The instances of `event` to name in an `EXDATE` (`is_excluded`) or an
/// `RDATE`, rendered and in chronological order.
///
/// An instance drawn as a component of its own is left out of the `RDATE`: the
/// component already places it, and the date would only repeat that it happens.
/// What is left in is every override with a writable id that
/// `modified_instance` found nothing to draw: a patch naming a property
/// outside [`OVERRIDE_PROPERTIES`], say. Placing that one at the series' title
/// is a narrowing of the same kind as an `RRULE` that had to drop its `byDay`,
/// and better than an occurrence the user cannot see at all. Where the rules
/// already generate that instant the `RDATE` is a duplicate, and RFC 5545
/// §3.8.5.2 has the recurrence set absorb it.
pub fn recurrence_dates(event: &CalendarEvent, is_excluded: bool) -> Vec<String> {
    event
        .recurrence_overrides
        .iter()
        .flatten()
        .filter(|(_, patch)| excluded(patch) == is_excluded)
        .filter(|(id, patch)| modified_instance(event, id, patch).is_none())
        .filter_map(|(id, _)| to_ical_date_time(id))
        .collect()
}

/// The iCalendar `STATUS` for a JSCalendar status, or `None` for one outside the
/// closed vocabulary the two share.
pub fn ical_status(status: &str) -> Option<&'static str> {
    STATUSES
        .iter()
        .find(|(jscalendar, _)| jscalendar.eq_ignore_ascii_case(status))
        .map(|(_, ical)| *ical)
}

pub fn known_status(status: &str) -> bool {
    ical_status(status).is_some()
}

/// The iCalendar `TRANSP` for a JSCalendar `freeBusyStatus`, or `None` for one
/// outside the closed vocabulary the two share.
pub fn ical_transparency(free_busy_status: &str) -> Option<&'static str> {
    FREE_BUSY_STATUSES
        .iter()
        .find(|(jscalendar, _)| jscalendar.eq_ignore_ascii_case(free_busy_status))
        .map(|(_, ical)| *ical)
}

pub fn known_transparency(free_busy_status: &str) -> bool {
    ical_transparency(free_busy_status).is_some()
}

/// The iCalendar `CLASS` for a JSCalendar `privacy`, or `None` for one outside
/// the three-value scale the two share: see [`PRIVACIES`].
pub fn ical_privacy(privacy: &str) -> Option<&'static str> {
    PRIVACIES
        .iter()
        .find(|(jscalendar, _)| jscalendar.eq_ignore_ascii_case(privacy))
        .map(|(_, ical)| *ical)
}

pub fn known_privacy(privacy: &str) -> bool {
    ical_privacy(privacy).is_some()
}

/// The JSCalendar `privacy` a `CLASS` states, or `None` where the component
/// states none this mapping can name, which is read as nothing said, like every
/// other unreadable value, rather than passed on for the server to reject.
///
/// Case is ignored, as it is for `STATUS` and `TRANSP`: RFC 5545 §3.1 makes an
/// enumerated property value case-insensitive, so `CLASS:confidential` is the
/// same classification as `CLASS:CONFIDENTIAL`. What it is *not* is a match for
/// JSCalendar's own spelling of a different value. The two vocabularies overlap
/// nowhere, so `CLASS:secret` is an x-name-shaped value this mapping has no
/// business reading as RFC 8984's `secret`.
pub fn read_privacy(vevent: &ICalendarComponent) -> Option<String> {
    let privacy = component_text(vevent, "CLASS")?;
    PRIVACIES
        .iter()
        .find(|(_, ical)| ical.eq_ignore_ascii_case(&privacy))
        .map(|(jscalendar, _)| (*jscalendar).to_owned())
}

/// Whether a colour is a CSS3 name, ignoring case: see [`CSS3_COLOR_NAMES`].
pub fn known_color(color: &str) -> bool {
    CSS3_COLOR_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(color))
}

/// The `color` a `COLOR` states, kept in its own case, or `None` for a value that is no CSS3 name.
pub fn read_color(vevent: &ICalendarComponent) -> Option<String> {
    component_text(vevent, "COLOR").filter(|color| known_color(color))
}

/// Whether an importance is one both formats admit: see [`PRIORITIES`].
pub fn known_priority(priority: i64) -> bool {
    PRIORITIES.contains(&priority)
}

/// The JSCalendar `priority` a `PRIORITY` states, or `None` where the component
/// states none this mapping can carry: an integer outside the shared range, or
/// something that is no integer at all, which is read as nothing said like every
/// other unreadable value rather than passed on for the server to reject.
///
/// `parse` is deliberately strict about what an integer is: it refuses leading
/// space, a fraction and a second value after a comma, none of which is the RFC
/// 5545 §3.3.8 INTEGER the property is defined to carry.
pub fn read_priority(vevent: &ICalendarComponent) -> Option<i64> {
    component_text(vevent, "PRIORITY")?
        .parse()
        .ok()
        .filter(|priority| known_priority(*priority))
}

/// The JSCalendar `freeBusyStatus` a `TRANSP` states, or `None` where the
/// component states none this mapping can name, which is read as nothing said,
/// like every other unreadable value, rather than passed on for the server to
/// reject.
pub fn read_transparency(vevent: &ICalendarComponent) -> Option<String> {
    let transparency = component_text(vevent, "TRANSP")?;
    FREE_BUSY_STATUSES
        .iter()
        .find(|(_, ical)| ical.eq_ignore_ascii_case(&transparency))
        .map(|(jscalendar, _)| (*jscalendar).to_owned())
}

/// How deep component nesting may go before a document is refused whole.
pub const MAX_DEPTH: usize = 32;

/// Parse an iCalendar string into calcard's `ICalendar` structure, validating
/// envelope boundaries and component nesting depth limits.
pub fn parse_ical(text: &str) -> Result<ICalendar, ICalError> {
    check_structure(text)?;
    let prepared = prepare_for_calcard(text);

    let mut parser = Parser::new(&prepared);
    let mut calendar = match parser.entry() {
        Entry::ICalendar(calendar) => calendar,
        _ => return Err(ICalError::NotACalendar),
    };
    match parser.entry() {
        Entry::Eof => {}
        Entry::InvalidLine(line) => return Err(ICalError::Trailing(line)),
        _ => return Err(ICalError::Trailing("BEGIN:VCALENDAR".to_owned())),
    }

    let components = &calendar.components;
    let root = components.first().ok_or(ICalError::NotACalendar)?;
    if !root
        .component_type
        .as_str()
        .eq_ignore_ascii_case("VCALENDAR")
    {
        return Err(ICalError::NotACalendar);
    }
    check_depth(components)?;
    restore_raw_rrules(&prepared, &mut calendar);

    Ok(calendar)
}

/// Prepare an iCalendar document for `calcard`:
/// 1. Escape trailing backslashes in parameter values and recover
///    `ORGANIZER`/`ATTENDEE` lines whose first `;` was turned into `:` by
///    `libical` after a quoted parameter ending in `\"`.
/// 2. Escape a leading `;` on unknown (`X-`) property values so `calcard`
///    does not drop leading empty tokens before the first non-empty value.
///
/// RFC 5545 Section 3.1 defines no backslash escape inside parameter values,
/// so a run of backslashes directly before a closing quote or unquoted
/// parameter delimiter is literal text. `calcard` reads `\\` as one backslash,
/// so each backslash of such a run is doubled. This crate never writes such a
/// run.
///
/// `libical` writes `X-` lines such as `X-ALT-DESC` and `X-JMAP-UID` without
/// escaping `;`. `calcard` splits `ICalendarProperty::Other(_)` on `;` and
/// discards empty tokens while `entry.values` is still empty, which loses every
/// leading `;` (or the whole value when it consists only of semicolons).
/// Escaping the first `;` makes the first token non-empty so `calcard` keeps
/// it and every following `;` token.
fn prepare_for_calcard(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    if !text.contains('\\') && !text.contains(';') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let mut pos = 0;

    while pos < bytes.len() {
        let line_start = pos;
        let line_end;
        let eol_end;
        loop {
            match bytes[pos..].iter().position(|&b| b == b'\n') {
                Some(off) => {
                    let idx = pos + off;
                    let next = idx + 1;
                    if bytes.get(next).is_some_and(|&b| b == b' ' || b == b'\t') {
                        pos = next + 1;
                        continue;
                    }
                    line_end = if idx > line_start && bytes[idx - 1] == b'\r' {
                        idx - 1
                    } else {
                        idx
                    };
                    eol_end = next;
                    pos = next;
                    break;
                }
                None => {
                    line_end = bytes.len();
                    eol_end = bytes.len();
                    pos = bytes.len();
                    break;
                }
            }
        }

        let raw_line = &text[line_start..line_end];
        if !raw_line.contains('\\') && !raw_line.contains(';') {
            if let Some(buf) = &mut out {
                buf.push_str(&text[line_start..eol_end]);
            }
            continue;
        }

        let unfolded = unfold_logical_line(raw_line);
        if let Some(repaired) = repair_line_for_calcard(&unfolded) {
            let buf = out.get_or_insert_with(|| {
                let mut s = String::with_capacity(text.len() + 16);
                s.push_str(&text[..line_start]);
                s
            });
            buf.push_str(&repaired);
            buf.push_str(&text[line_end..eol_end]);
        } else if let Some(buf) = &mut out {
            buf.push_str(&text[line_start..eol_end]);
        }
    }

    match out {
        Some(buf) => Cow::Owned(buf),
        None => Cow::Borrowed(text),
    }
}

fn repair_line_for_calcard(line: &str) -> Option<String> {
    use std::borrow::Cow;

    let after_bs = if line.contains('\\') {
        match repair_line_param_backslashes(line) {
            Some(fixed) => Cow::Owned(fixed),
            None => Cow::Borrowed(line),
        }
    } else {
        Cow::Borrowed(line)
    };
    if let Some(fixed) = escape_other_leading_semicolon(&after_bs) {
        Some(fixed)
    } else {
        match after_bs {
            Cow::Owned(fixed) => Some(fixed),
            Cow::Borrowed(_) => None,
        }
    }
}

fn escape_other_leading_semicolon(line: &str) -> Option<String> {
    let (header, value) = split_unquoted_colon(line)?;
    let trimmed = value.trim_start_matches('\r');
    if !trimmed.starts_with(';') {
        return None;
    }
    let name = header.split(';').next().unwrap_or("").trim();
    if name.is_empty() || ICalendarProperty::parse(name.as_bytes()).is_some() {
        return None;
    }
    if has_base64_encoding(header) {
        return None;
    }
    let semi_offset = value.len() - trimmed.len();
    let mut fixed = String::with_capacity(line.len() + 1);
    fixed.push_str(header);
    fixed.push(':');
    fixed.push_str(&value[..semi_offset]);
    fixed.push('\\');
    fixed.push_str(trimmed);
    Some(fixed)
}

fn has_base64_encoding(header: &str) -> bool {
    let Some(semi) = header.find(';') else {
        return false;
    };
    let params = &header[semi + 1..];
    let check = |seg: &str| {
        let seg = seg.trim();
        if let Some((name, val)) = seg.split_once('=') {
            let name = name.trim();
            let val = val.trim().trim_matches('"');
            name.eq_ignore_ascii_case("ENCODING")
                && (val.eq_ignore_ascii_case("BASE64") || val.eq_ignore_ascii_case("B"))
        } else {
            let seg = seg.trim_matches('"');
            seg.eq_ignore_ascii_case("BASE64") || seg.eq_ignore_ascii_case("B")
        }
    };
    let mut in_quotes = false;
    let mut seg_start = 0;
    for (idx, b) in params.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b';' if !in_quotes => {
                if check(&params[seg_start..idx]) {
                    return true;
                }
                seg_start = idx + 1;
            }
            _ => {}
        }
    }
    check(&params[seg_start..])
}

fn unfold_logical_line(raw: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    if !raw.contains('\n') {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    let mut lines = raw.split('\n');
    if let Some(first) = lines.next() {
        out.push_str(first.trim_end_matches('\r'));
    }
    for cont in lines {
        let cont = cont.trim_end_matches('\r');
        out.push_str(cont.strip_prefix([' ', '\t']).unwrap_or(cont));
    }
    Cow::Owned(out)
}

/// Recover an `ORGANIZER` or `ATTENDEE` line that `libical` damaged when a
/// quoted parameter ended in `\"`, turning the first `;` into `:`.
fn recover_libical_damaged_guest_line(line: &str) -> Option<String> {
    let (prop, rest) = line.split_once(':')?;
    let is_attendee = prop.eq_ignore_ascii_case("ATTENDEE");
    if !is_attendee && !prop.eq_ignore_ascii_case("ORGANIZER") {
        return None;
    }
    let (params, value) = split_unquoted_colon(rest)?;
    if !has_valid_params_with_quoted_trailing_backslash(params) {
        return None;
    }
    let addr = value.trim();
    let valid_addr =
        (names_a_uri(addr) && !is_data_uri(addr)) || (is_attendee && is_email_address(addr));
    if !valid_addr {
        return None;
    }
    Some(format!("{prop};{rest}"))
}

/// Return true if `params` is a valid `;`-separated list of `NAME=VALUE`
/// parameter assignments containing at least one quoted value that ends in `\`.
fn has_valid_params_with_quoted_trailing_backslash(params: &str) -> bool {
    if params.is_empty() {
        return false;
    }
    let mut saw_quoted_trailing_backslash = false;
    let mut in_quotes = false;
    let mut seg_start = 0;
    let bytes = params.as_bytes();
    let mut segments = Vec::new();
    for (idx, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b';' if !in_quotes => {
                segments.push(&params[seg_start..idx]);
                seg_start = idx + 1;
            }
            _ => {}
        }
    }
    if in_quotes {
        return false;
    }
    segments.push(&params[seg_start..]);

    for seg in segments {
        let Some((name, val)) = seg.split_once('=') else {
            return false;
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        let mut quoted = false;
        let mut prev_bs = false;
        for b in val.bytes() {
            if b == b'"' {
                if quoted && prev_bs {
                    saw_quoted_trailing_backslash = true;
                }
                quoted = !quoted;
                prev_bs = false;
            } else {
                prev_bs = b == b'\\';
            }
        }
        if quoted {
            return false;
        }
    }
    saw_quoted_trailing_backslash
}

fn repair_line_param_backslashes(line: &str) -> Option<String> {
    use std::borrow::Cow;

    let candidate = match recover_libical_damaged_guest_line(line) {
        Some(fixed) => Cow::Owned(fixed),
        None => Cow::Borrowed(line),
    };
    let Some((header, value)) = split_unquoted_colon(&candidate) else {
        return match candidate {
            Cow::Owned(fixed) => Some(fixed),
            Cow::Borrowed(_) => None,
        };
    };
    let Some(semi) = header.find(';') else {
        return match candidate {
            Cow::Owned(fixed) => Some(fixed),
            Cow::Borrowed(_) => None,
        };
    };
    let params = &header[semi + 1..];
    if !params.contains('\\') {
        return match candidate {
            Cow::Owned(fixed) => Some(fixed),
            Cow::Borrowed(_) => None,
        };
    }

    let mut fixed_header = String::with_capacity(header.len() + 4);
    fixed_header.push_str(&header[..=semi]);
    let mut in_quotes = false;
    let mut bs_run = 0usize;
    let mut changed = false;
    for ch in params.chars() {
        match ch {
            '"' => {
                if in_quotes {
                    changed |= double_run(&mut fixed_header, bs_run);
                }
                in_quotes = !in_quotes;
                bs_run = 0;
                fixed_header.push('"');
            }
            ';' | ',' if !in_quotes => {
                changed |= double_run(&mut fixed_header, bs_run);
                bs_run = 0;
                fixed_header.push(ch);
            }
            '\\' => {
                bs_run += 1;
                fixed_header.push('\\');
            }
            _ => {
                bs_run = 0;
                fixed_header.push(ch);
            }
        }
    }
    if !in_quotes {
        changed |= double_run(&mut fixed_header, bs_run);
    }

    if changed {
        fixed_header.push(':');
        fixed_header.push_str(value);
        Some(fixed_header)
    } else {
        match candidate {
            Cow::Owned(fixed) => Some(fixed),
            Cow::Borrowed(_) => None,
        }
    }
}

/// Add `run` backslashes after a run of `run` literal backslashes, so that
/// `calcard` reads each of them back. Gives whether it added any.
fn double_run(out: &mut String, run: usize) -> bool {
    out.extend(std::iter::repeat_n('\\', run));
    run > 0
}

/// Replace `calcard`'s parsed `RRULE` entries with their raw unfolded text so
/// non-strict coercions (dropping `COUNT=0`/`INTERVAL=0`, taking `abs()` of
/// negative counts or intervals, wrapping `u16` intervals, or injecting
/// `RSCALE=GREGORIAN` on bare `SKIP`) do not hide invalid or unmodeled parts.
fn restore_raw_rrules(text: &str, calendar: &mut ICalendar) {
    let mut raw_by_component: Vec<Vec<String>> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut current: Option<usize> = None;
    for line in unfold(text.strip_prefix('\u{feff}').unwrap_or(text)) {
        let Some((header, value)) = split_unquoted_colon(&line) else {
            continue;
        };
        let name = header.split(';').next().unwrap_or("");
        if name.eq_ignore_ascii_case("BEGIN") {
            if value.trim().is_empty() {
                continue;
            }
            if let Some(parent) = current {
                stack.push(parent);
            }
            let idx = raw_by_component.len();
            raw_by_component.push(Vec::new());
            current = Some(idx);
        } else if name.eq_ignore_ascii_case("END") {
            if value.trim().is_empty() {
                continue;
            }
            current = stack.pop();
        } else if name.eq_ignore_ascii_case("RRULE")
            && let Some(idx) = current
        {
            raw_by_component[idx].push(value.to_owned());
        }
    }
    if raw_by_component.len() != calendar.components.len() {
        return;
    }
    for (component, raws) in calendar.components.iter_mut().zip(raw_by_component) {
        if raws.is_empty() {
            continue;
        }
        let rrule_count = component
            .entries
            .iter()
            .filter(|entry| entry.name == ICalendarProperty::Rrule)
            .count();
        if rrule_count != raws.len() {
            continue;
        }
        let mut raw_iter = raws.into_iter();
        for entry in &mut component.entries {
            if entry.name == ICalendarProperty::Rrule
                && let Some(raw) = raw_iter.next()
                && entry_param(entry, "ENCODING").is_none()
            {
                entry.values = vec![ICalendarValue::Text(raw)];
            }
        }
    }
}

/// Split an iCalendar content line at the first `:` outside double quotes.
fn split_unquoted_colon(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (idx, byte) in line.bytes().enumerate() {
        match byte {
            b'"' => in_quotes = !in_quotes,
            b':' if !in_quotes => return Some((&line[..idx], &line[idx + 1..])),
            _ => {}
        }
    }
    None
}

pub fn check_structure(text: &str) -> Result<(), ICalError> {
    let mut open: Vec<String> = Vec::new();
    for line in unfold(text.strip_prefix('\u{feff}').unwrap_or(text)) {
        let Some((keyword, name)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_uppercase();
        if name.is_empty() {
            continue;
        }
        if keyword.eq_ignore_ascii_case("BEGIN") {
            open.push(name);
        } else if keyword.eq_ignore_ascii_case("END") {
            match open.pop() {
                Some(expected) if expected == name => {}
                Some(expected) => {
                    return Err(ICalError::Mismatched {
                        expected,
                        found: name,
                    });
                }
                None => {}
            }
        }
    }
    match open.pop() {
        Some(name) => Err(ICalError::Unterminated(name)),
        None => Ok(()),
    }
}

fn check_depth(components: &[ICalendarComponent]) -> Result<(), ICalError> {
    let mut pending = vec![(0usize, 1usize)];
    while let Some((index, depth)) = pending.pop() {
        let Some(component) = components.get(index) else {
            continue;
        };
        if depth > MAX_DEPTH {
            return Err(ICalError::TooDeep(
                component.component_type.as_str().to_ascii_uppercase(),
            ));
        }
        for child in &component.component_ids {
            pending.push((*child as usize, depth + 1));
        }
    }
    Ok(())
}

pub(crate) fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.replace("\r\n", "\n").split('\n') {
        match raw.strip_prefix([' ', '\t']) {
            Some(rest) if !lines.is_empty() => lines.last_mut().expect("non-empty").push_str(rest),
            _ => {
                let line = raw.trim_end_matches('\r');
                if !line.is_empty() {
                    lines.push(line.to_owned());
                }
            }
        }
    }
    lines
}

pub fn entry_text(entry: &ICalendarEntry) -> String {
    entry
        .values
        .iter()
        .filter_map(value_text_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// The text of a line with one value. libical writes an `X-` line without the
/// escape of `;`, and the parser then splits the value there.
fn entry_whole_text(entry: &ICalendarEntry) -> String {
    entry_texts(entry).join(";")
}

pub fn entry_texts(entry: &ICalendarEntry) -> Vec<String> {
    entry.values.iter().filter_map(value_text_str).collect()
}

pub fn entry_raw_value(entry: &ICalendarEntry) -> String {
    entry_text(entry)
}

pub fn entry_param(entry: &ICalendarEntry, name: &str) -> Option<String> {
    entry
        .params
        .iter()
        .find(|param| param.name.as_str().eq_ignore_ascii_case(name))
        .map(|param| param_text(&param.value))
}

pub fn entry_param_values(entry: &ICalendarEntry, name: &str) -> Vec<String> {
    entry
        .params
        .iter()
        .filter(|param| param.name.as_str().eq_ignore_ascii_case(name))
        .map(|param| param_text(&param.value))
        .collect()
}

pub fn component_entry<'a>(
    component: &'a ICalendarComponent,
    name: &str,
) -> Option<&'a ICalendarEntry> {
    component
        .entries
        .iter()
        .find(|entry| entry.name.as_str().eq_ignore_ascii_case(name))
}

pub fn component_entries<'a>(
    component: &'a ICalendarComponent,
    name: &'a str,
) -> impl Iterator<Item = &'a ICalendarEntry> {
    component
        .entries
        .iter()
        .filter(move |entry| entry.name.as_str().eq_ignore_ascii_case(name))
}

pub fn component_text(component: &ICalendarComponent, name: &str) -> Option<String> {
    component_entry(component, name).map(entry_text)
}

pub fn value_text_str(value: &ICalendarValue) -> Option<String> {
    value_text(value).map(|(s, _)| s)
}

pub fn value_text(value: &ICalendarValue) -> Option<(String, bool)> {
    let typed = |value: String| Some((value, false));
    match value {
        ICalendarValue::Text(text) => Some((text.clone(), true)),
        ICalendarValue::PartialDateTime(stamp) => typed(date_time_text(stamp)),
        ICalendarValue::Duration(duration) => typed(duration.to_string()),
        ICalendarValue::RecurrenceRule(rule) => typed(rule.to_string()),
        ICalendarValue::Period(period) => typed(period.to_string()),
        ICalendarValue::Uri(Uri::Location(uri)) => typed(uri.clone()),
        ICalendarValue::Integer(number) => typed(number.to_string()),
        ICalendarValue::Float(number) => typed(number.to_string()),
        ICalendarValue::Boolean(true) => typed("TRUE".to_owned()),
        ICalendarValue::Boolean(false) => typed("FALSE".to_owned()),
        ICalendarValue::CalendarScale(scale) => typed(scale.as_str().to_owned()),
        ICalendarValue::Method(method) => typed(method.as_str().to_owned()),
        ICalendarValue::Classification(class) => typed(class.as_str().to_owned()),
        ICalendarValue::Status(status) => typed(status.as_str().to_owned()),
        ICalendarValue::Transparency(transparency) => typed(transparency.as_str().to_owned()),
        ICalendarValue::Action(action) => typed(action.as_str().to_owned()),
        ICalendarValue::BusyType(kind) => typed(kind.as_str().to_owned()),
        ICalendarValue::ParticipantType(kind) => typed(kind.as_str().to_owned()),
        ICalendarValue::ResourceType(kind) => typed(kind.as_str().to_owned()),
        ICalendarValue::Proximity(proximity) => typed(proximity.as_str().to_owned()),
        ICalendarValue::Binary(_) | ICalendarValue::Uri(Uri::Data(_)) => None,
    }
}

pub fn date_time_text(stamp: &PartialDateTime) -> String {
    let kind = match (stamp.year.is_some(), stamp.hour.is_some()) {
        (true, true) => ICalendarValueType::DateTime,
        (true, false) => ICalendarValueType::Date,
        (false, true) => ICalendarValueType::Time,
        (false, false) => ICalendarValueType::UtcOffset,
    };
    let mut out = String::new();
    let _ = stamp.format_as_ical(&mut out, &kind);
    match out == "-0000" {
        true => "+0000".to_owned(),
        false => out,
    }
}

/// Strip ASCII control characters forbidden in iCalendar parameter values
/// (RFC 5545 Section 3.1 `CONTROL` except `CR`/`LF`, which RFC 6868 carries as
/// `^n`, and `HTAB`, which is `WSP`). `calcard`'s parameter writer drops the
/// same set (`0x00..=0x08`, `0x0B..=0x0C`, `0x0E..=0x1F`, `0x7F`), so removing
/// them on read keeps import and export at a fixed point.
fn strip_param_controls(text: &str) -> String {
    text.chars()
        .filter(|&ch| !ch.is_ascii_control() || matches!(ch, '\t' | '\n' | '\r'))
        .collect()
}

pub fn param_text(value: &ICalendarParameterValue) -> String {
    match value {
        ICalendarParameterValue::Text(text) => {
            strip_param_controls(&caret_decoded(text)).trim().to_owned()
        }
        ICalendarParameterValue::Integer(number) => number.to_string(),
        ICalendarParameterValue::Bool(true) => "TRUE".to_owned(),
        ICalendarParameterValue::Bool(false) => "FALSE".to_owned(),
        ICalendarParameterValue::Uri(Uri::Location(uri)) => uri.clone(),
        ICalendarParameterValue::Cutype(kind) => kind.as_str().to_owned(),
        ICalendarParameterValue::Fbtype(kind) => kind.as_str().to_owned(),
        ICalendarParameterValue::Partstat(status) => status.as_str().to_owned(),
        ICalendarParameterValue::Related(related) => related.as_str().to_owned(),
        ICalendarParameterValue::Reltype(kind) => kind.as_str().to_owned(),
        ICalendarParameterValue::Role(role) => role.as_str().to_owned(),
        ICalendarParameterValue::ScheduleAgent(agent) => agent.as_str().to_owned(),
        ICalendarParameterValue::ScheduleForceSend(send) => send.as_str().to_owned(),
        ICalendarParameterValue::Value(kind) => kind.as_str().to_owned(),
        ICalendarParameterValue::Display(display) => display.as_str().to_owned(),
        ICalendarParameterValue::Feature(feature) => feature.as_str().to_owned(),
        ICalendarParameterValue::Duration(duration) => duration.to_string(),
        ICalendarParameterValue::Linkrel(relation) => relation.as_str().to_owned(),
        ICalendarParameterValue::Uri(Uri::Data(_)) | ICalendarParameterValue::Null => String::new(),
    }
}

/// Reads an iCalendar object into a calendar event.
///
/// The series is the `VEVENT` without a `RECURRENCE-ID`, at any position. The
/// other `VEVENT`s become `recurrenceOverrides` entries. If all `VEVENT`s have a
/// `RECURRENCE-ID`, the first one is read as the event and the others are
/// dropped: use [`read_occurrences`] for such a document.
///
/// The `id` of the event is the `UID` of the component. For a component that did
/// not come from [`event_to_ical`], that is not a JMAP id, and `uid` is `None`.
/// Move the value from `id` to `uid` before you create the event on a server.
/// Without its `UID`, an invitation does not match its replies and updates.
///
/// # Errors
///
/// Returns an error if the text is not one complete iCalendar object, nests
/// components deeper than [`MAX_DEPTH`], or has no `VEVENT`.
pub fn ical_to_event(text: &str) -> Result<CalendarEvent, ICalError> {
    let calendar = parse_ical(text)?;
    read_event(&calendar.components, &stated_zones(&calendar.components))
}

/// As [`ical_to_event`], with an IANA name for each time zone that the text defines itself.
///
/// JSCalendar 2.0 permits only IANA names in `timeZone`, but an invitation can have a time
/// zone of its own, for example "Customized Time Zone" from Exchange. The event then gets an
/// IANA time zone with the same UTC offsets. A time zone with no such equivalent stays.
///
/// # Errors
///
/// Returns the same errors as [`ical_to_event`].
pub fn ical_to_event_with_iana_zones(text: &str) -> Result<CalendarEvent, ICalError> {
    ical_to_event_preferring_zones(text, None)
}

/// As [`ical_to_event_with_iana_zones`], but takes the IANA time zones of `held` if they are equal.
///
/// Several IANA time zones can have the same UTC offsets. With the names in the event that the
/// server has, a received message does not change the time zone of the event or an occurrence.
///
/// # Errors
///
/// Returns the same errors as [`ical_to_event`].
pub fn ical_to_event_preferring_zones(
    text: &str,
    held: Option<&CalendarEvent>,
) -> Result<CalendarEvent, ICalError> {
    let calendar = parse_ical(text)?;
    let components = &calendar.components;
    let zones = stated_zones(components);
    let mut event = read_event(components, &zones)?;
    if name_own_zones(&mut event, &zones, held) {
        event.time_zones = read_time_zones(components, &event);
    }
    Ok(event)
}

/// Gives an IANA name to each time zone of `event` that has none. Returns true after a change.
fn name_own_zones(event: &mut CalendarEvent, zones: &Zones, held: Option<&CalendarEvent>) -> bool {
    let rule = event.recurrence_rule.as_ref();
    let until = rule.and_then(|rule| rule.until.clone());
    let iana_name = |tzid: Option<&str>, start: Option<&str>, repeats, preferred: Option<&str>| {
        let tzid = tzid.filter(|tzid| !is_utc(tzid))?;
        let observances = &find_zone(tzid, zones)?.observances;
        let offset = |local: &str| local_offset_in_zone(observances, local);
        if crate::iana::is_correct_name(tzid, offset, start) {
            return None;
        }
        crate::iana::equivalent(offset, start?, repeats, until.as_deref(), preferred)
    };
    let mut changed = false;
    // A series can also consist of single dates (`RDATE`).
    let repeats = rule.is_some() || event.recurrence_overrides.is_some();
    let start = event.start.as_deref();
    let of_series = held.and_then(|held| held.time_zone.as_deref());
    if let Some(name) = iana_name(event.time_zone.as_deref(), start, repeats, of_series) {
        event.time_zone = Some(name);
        changed = true;
    }
    for (id, patch) in event.recurrence_overrides.iter_mut().flatten() {
        let start = patch.get("start").and_then(Value::as_str).unwrap_or(id);
        let tzid = patch.get("timeZone").and_then(Value::as_str);
        let of_occurrence = held
            .and_then(|held| held.recurrence_overrides.as_ref()?.get(id)?.get("timeZone"))
            .and_then(Value::as_str);
        if let Some(name) = iana_name(tzid, Some(start), false, of_occurrence.or(of_series)) {
            patch["timeZone"] = Value::String(name);
            changed = true;
        }
    }
    changed
}

fn read_event(
    components: &[ICalendarComponent],
    zones: &Zones,
) -> Result<CalendarEvent, ICalError> {
    let vevents: Vec<&ICalendarComponent> = components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    let series = *vevents
        .iter()
        .find(|vevent| component_entry(vevent, RECURRENCE_ID).is_none())
        .or_else(|| vevents.first())
        .ok_or(ICalError::NoEvent)?;

    let mut event = read_vevent(series, zones, components);
    // Top-level Event requires JSCalendar version "2.0" (jscalendarbis 3.1.2).
    // Embedded recurrence-override objects must not carry it.
    event.version = Some("2.0".to_owned());
    event.recurrence_overrides = read_overrides(series, &vevents, &event, zones, components);
    // Read time zones referenced by the series and any recurrence overrides.
    event.time_zones = read_time_zones(components, &event);
    Ok(event)
}

/// Reads the `CREATED` and `SEQUENCE` of the series (RFC 5545 §3.8.7.1, §3.8.7.4).
///
/// [`ical_to_event`] leaves both out, because the server owns them once it holds
/// the event. Use these values only when you create an event on a server.
///
/// # Errors
///
/// Returns the same errors as [`ical_to_event`].
pub fn creation_metadata(text: &str) -> Result<(Option<String>, Option<u32>), ICalError> {
    let calendar = parse_ical(text)?;
    let components = &calendar.components;
    let vevents: Vec<&ICalendarComponent> = components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    let series = *vevents
        .iter()
        .find(|vevent| component_entry(vevent, RECURRENCE_ID).is_none())
        .or_else(|| vevents.first())
        .ok_or(ICalError::NoEvent)?;
    let created = component_text(series, "CREATED")
        .filter(|value| !value.is_empty())
        .and_then(|value| from_utc_date_time(&value));
    let sequence = component_text(series, "SEQUENCE")
        .filter(|value| !value.is_empty())
        .and_then(|value| value.parse::<u32>().ok());
    Ok((created, sequence))
}

/// Reads a document that holds only occurrences of a series, such as an iTIP
/// REQUEST about one occurrence (RFC 5546 2.1.4).
///
/// Returns each occurrence's override key (the `RECURRENCE-ID` as a
/// LocalDateTime, as [`ical_to_event`] keys `recurrenceOverrides`) with the
/// occurrence read as an event. A document that holds a series returns an
/// empty list, because [`ical_to_event`] reads its occurrences. An occurrence
/// with a `RANGE` is skipped, as in [`ical_to_event`].
pub fn read_occurrences(text: &str) -> Result<Vec<(String, CalendarEvent)>, ICalError> {
    read_occurrences_in(text, None)
}

/// Like [`read_occurrences`], converting each `RECURRENCE-ID` into
/// `series_time_zone` when the document's `VTIMEZONE` definitions (or UTC)
/// resolve the source and target offsets.
///
/// When `series_time_zone` is `None` or an offset cannot be resolved from the
/// document, each `RECURRENCE-ID` keeps its own local digits.
pub fn read_occurrences_in(
    text: &str,
    series_time_zone: Option<&str>,
) -> Result<Vec<(String, CalendarEvent)>, ICalError> {
    let calendar = parse_ical(text)?;
    let components = &calendar.components;
    let vevents: Vec<&ICalendarComponent> = components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    if vevents
        .iter()
        .any(|vevent| component_entry(vevent, RECURRENCE_ID).is_none())
    {
        return Ok(Vec::new());
    }
    let zones = stated_zones(components);
    let series_zone = series_time_zone.and_then(|tz| find_zone(tz, &zones));
    Ok(vevents
        .iter()
        .filter_map(|vevent| {
            let property = component_entry(vevent, RECURRENCE_ID)?;
            if entry_param(property, "RANGE").is_some() {
                return None;
            }
            let tzid = entry_param(property, "TZID");
            let key = to_series_local_date_time(
                &entry_raw_value(property),
                tzid.as_deref(),
                series_time_zone,
                series_zone,
                &zones,
            )?;
            Some((key, read_vevent(vevent, &zones, components)))
        })
        .collect())
}

/// Returns whether `value` is a valid JSCalendar `TimeZoneId` (RFC 8984 1.4.8).
///
/// Matches standard IANA names with slash-separated alphanumeric segments.
pub fn names_time_zone(value: &str) -> bool {
    value.split('/').all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'+'))
    })
}

/// Standard Windows timezone display names mapped to their canonical IANA counterparts (CLDR windowsZones).
pub const WINDOWS_TIME_ZONES: &[(&str, &str)] = &[
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Argentina Standard Time", "America/Buenos_Aires"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Bahia Standard Time", "America/Bahia"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Canada Central Standard Time", "America/Regina"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Central Asia Standard Time", "Asia/Almaty"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Central Standard Time", "America/Chicago"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Cuba Standard Time", "America/Havana"),
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Eastern Standard Time", "America/New_York"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("GMT Standard Time", "Europe/London"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Greenland Standard Time", "America/Nuuk"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("Mountain Standard Time", "America/Denver"),
    ("Mountain Standard Time (Mexico)", "America/Chihuahua"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("US Eastern Standard Time", "America/Indianapolis"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("UTC", "Etc/UTC"),
    ("UTC-02", "Etc/GMT+2"),
    ("UTC-08", "Etc/GMT+8"),
    ("UTC-09", "Etc/GMT+9"),
    ("UTC-11", "Etc/GMT+11"),
    ("UTC+12", "Etc/GMT-12"),
    ("UTC+13", "Etc/GMT-13"),
    ("Ulyanovsk Standard Time", "Europe/Ulyanovsk"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Yukon Standard Time", "America/Whitehorse"),
];

/// Known IANA area prefixes for resolving globally unique TZIDs (RFC 5545 §3.8.3.1).
const IANA_AREAS: &[&str] = &[
    "Africa",
    "America",
    "Antarctica",
    "Arctic",
    "Asia",
    "Atlantic",
    "Australia",
    "Brazil",
    "Canada",
    "Chile",
    "Etc",
    "Europe",
    "Indian",
    "Mexico",
    "Pacific",
    "US",
];

/// Resolve a Windows time zone name to its canonical IANA counterpart (CLDR windowsZones).
pub fn windows_time_zone_to_iana(name: &str) -> Option<&'static str> {
    let trimmed = name.trim().trim_matches('"');
    WINDOWS_TIME_ZONES
        .iter()
        .find(|(win, _)| win.eq_ignore_ascii_case(trimmed))
        .map(|(_, iana)| *iana)
}

/// Resolve a globally unique TZID (`/...`) to an IANA zone name if its tail unambiguously names one.
pub fn unique_tzid_to_iana(tzid: &str) -> Option<&str> {
    if !tzid.starts_with('/') {
        return None;
    }
    let mut offset = 0;
    for part in tzid.split('/') {
        if offset > 0
            && (IANA_AREAS
                .iter()
                .any(|area| area.eq_ignore_ascii_case(part))
                || part.eq_ignore_ascii_case("UTC")
                || part.eq_ignore_ascii_case("GMT"))
        {
            let candidate = &tzid[offset..];
            if names_time_zone(candidate) {
                return Some(candidate);
            }
        }
        offset += part.len() + 1;
    }
    None
}

/// Resolve a raw TZID string to an unambiguous canonical IANA time zone if possible.
pub fn resolve_canonical_time_zone(tzid: &str) -> Option<&str> {
    if let Some(iana) = windows_time_zone_to_iana(tzid) {
        return Some(iana);
    }
    if names_time_zone(tzid) {
        return Some(tzid);
    }
    unique_tzid_to_iana(tzid)
}

/// What the document states about each zone it defines, by the `TZID` that
/// refers to it.
///
/// Two different questions are asked of the one map, which is why the whole
/// `VTIMEZONE` is kept rather than the answer to the first alone: which zone a
/// `TZID` names (see `zone_of`), and what the zone's offset was at a given
/// instant (see `zone`, and [`read_until`], its one caller).
type Zones<'a> = BTreeMap<String, Zone<'a>>;

/// One `VTIMEZONE`, and the zone it says it describes.
struct Zone<'a> {
    /// Only where the component answers the question: a `TZID` that already
    /// [`names_time_zone`] needs no translating, and an `X-LIC-LOCATION` that
    /// names no zone either is no better than what it would replace.
    name: Option<String>,
    observances: Vec<&'a ICalendarComponent>,
}

/// Read the `TZID` of a `VTIMEZONE` component with the same control stripping
/// and edge trimming that [`param_text`] applies to `TZID` parameters, so a
/// `VTIMEZONE` matches its `DTSTART;TZID=` when an imported document carried
/// control characters in both.
fn vtimezone_tzid(vtimezone: &ICalendarComponent) -> Option<String> {
    let raw = component_text(vtimezone, "TZID")?;
    let cleaned = strip_param_controls(&raw).trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Every `VTIMEZONE` the document carries, by the `TZID` that refers to it.
fn stated_zones<'a>(components: &'a [ICalendarComponent]) -> Zones<'a> {
    let mut zones = BTreeMap::new();
    for vtimezone in components.iter().filter(|child| {
        child
            .component_type
            .as_str()
            .eq_ignore_ascii_case("VTIMEZONE")
    }) {
        let Some(tzid) = vtimezone_tzid(vtimezone) else {
            continue;
        };
        // Keep the first VTIMEZONE for each TZID so stated_zones and
        // read_time_zones always inspect the same component.
        zones.entry(tzid).or_insert_with_key(|tzid| {
            let name = component_text(vtimezone, X_LIC_LOCATION)
                .filter(|location| !names_time_zone(tzid) && names_time_zone(location))
                .or_else(|| resolve_canonical_time_zone(tzid).map(str::to_owned));
            let observances: Vec<&'a ICalendarComponent> = vtimezone
                .component_ids
                .iter()
                .filter_map(|id| components.get(*id as usize))
                .collect();
            Zone { name, observances }
        });
    }
    zones
}

/// The definitions of the zones the event refers to, as the RFC 8984 §4.7.2
/// `timeZones` map that carries them: the inverse of `drawn_time_zones`.
///
/// "Refers to" is the series' zone *and* every occurrence that moved into one of
/// its own: RFC 5545 §3.2.19 puts the zone on the property, so a detached
/// instance states its own `TZID` and need not share the series'. Looking for the
/// series' alone sent the server an occurrence naming a zone nothing defined :
/// a dangling `TimeZoneId` §1.4.8 does not admit, which a server may reject
/// outright and which a server that keeps it shows as one floating occurrence.
///
/// Only a custom identifier gets one, and only when the document defines it.
/// Which is the whole of the case: an IANA name resolves out of any zone
/// database, so a definition beside it is the reader's copy and not ours to
/// carry: see `zone_of`, which translates what it can *into* a name and so
/// never reaches here. What is left is RFC 8984 §1.4.8's other form, the
/// solidus-prefixed identifier that resolves nowhere but the object it came in,
/// and there the definition is the zone: without it the identifier dangles and
/// the appointment is a wall clock time in no particular zone.
///
/// A `TZID` that is neither (Windows' `W. Europe Standard Time`) is left
/// undefined however complete the `VTIMEZONE` beside it, because there is no
/// identifier to file the definition under. Inventing one would mean this crate
/// deciding which zone Exchange meant, and the two honest answers are the
/// server's own zone (on an edit) or a floating event (on a create). See
/// [`maps_time_zone`], which is where that answer is given.
///
/// The definition is read only if it can be *drawn again*, which is
/// [`vtimezone_of`]'s judgement asked directly rather than duplicated: half a
/// zone is a different zone, so a `VTIMEZONE` this mapping cannot state whole is
/// read as no definition at all. It also makes the round trip exact: what comes
/// back out is byte for byte what came in.
pub fn read_time_zones(
    components: &[ICalendarComponent],
    event: &CalendarEvent,
) -> Option<BTreeMap<String, Value>> {
    let mut zones: BTreeMap<String, Value> = BTreeMap::new();
    for tzid in referred_zones(event) {
        if names_time_zone(tzid) || !tzid.starts_with('/') || zones.contains_key(tzid) {
            continue;
        }
        let Some(definition) = components
            .iter()
            .filter(|child| {
                child
                    .component_type
                    .as_str()
                    .eq_ignore_ascii_case("VTIMEZONE")
            })
            .find(|vtimezone| vtimezone_tzid(vtimezone).as_deref() == Some(tzid))
            .and_then(|vtimezone| read_definition(vtimezone, components))
        else {
            continue;
        };
        // Half a zone is a different zone, so one this mapping could not draw
        // again is read as no definition at all: for that identifier alone,
        // leaving whatever the other components named still defined.
        if vtimezone_of(tzid, &definition).is_none() {
            continue;
        }
        zones.insert(tzid.to_owned(), definition);
    }
    (!zones.is_empty()).then_some(zones)
}

/// Every `TimeZoneId` the event names: the series' own, and one per occurrence
/// that moved into a zone of its own.
///
/// Naming and *defining* are different questions: this lists what is referred to,
/// whatever form the identifier takes, and leaves [`defines_time_zone`] to say which
/// of those references the event answers. [`read_time_zones`] collects the
/// definitions for them; [`prune_time_zones`] drops the definitions for
/// everything else.
pub fn referred_zones(event: &CalendarEvent) -> impl Iterator<Item = &str> {
    std::iter::once(event.time_zone.as_deref())
        .chain(
            event
                .recurrence_overrides
                .iter()
                .flatten()
                .map(|(_, patch)| patch.get("timeZone").and_then(Value::as_str)),
        )
        .flatten()
}

/// Drops every `timeZones` entry that the event and its occurrences do not use.
///
/// Call it after you clear a [`CalendarEvent::time_zone`] that
/// [`maps_time_zone`] refuses. An occurrence can use a time zone that the series
/// does not use, and RFC 8984 §1.4.8 needs the definition of that zone.
///
/// An empty map becomes `None`.
pub fn prune_time_zones(event: &mut CalendarEvent) {
    let referred: BTreeSet<String> = referred_zones(event).map(str::to_owned).collect();
    let Some(definitions) = event.time_zones.as_mut() else {
        return;
    };
    // Under either spelling of the key, for the reason [`definition_of`] reads
    // both: an entry kept under one and looked up under the other is a zone that
    // silently stops resolving.
    definitions.retain(|tzid, _| {
        referred
            .iter()
            .any(|referred| referred == tzid || referred.trim_start_matches('/') == tzid)
    });
    if definitions.is_empty() {
        event.time_zones = None;
    }
}

/// Clears unmapped `timeZone` values from `event` and its `recurrence_overrides`,
/// then prunes any unreferenced entries from `event.time_zones`.
///
/// A zone is mapped when it is an IANA name ([`names_time_zone`]) or a
/// solidus-prefixed custom identifier defined in `event.time_zones`
/// ([`defines_time_zone`]). When an override carries an unmapped `timeZone`,
/// it is set to `null` (floating) if the series keeps a mapped zone, or
/// removed if the series itself is floating.
pub fn strip_unmapped_time_zones(event: &mut CalendarEvent) {
    if !maps_time_zone(event) {
        event.time_zone = None;
    }
    let series_has_zone = event.time_zone.as_deref().is_some_and(|tz| !tz.is_empty());
    let valid_overrides: Vec<(String, bool)> = event
        .recurrence_overrides
        .iter()
        .flatten()
        .filter_map(|(id, patch)| {
            let tzid = patch
                .as_object()?
                .get("timeZone")?
                .as_str()
                .filter(|s| !s.is_empty())?;
            let mapped = names_time_zone(tzid) || defines_time_zone(event, tzid);
            (!mapped).then(|| (id.clone(), series_has_zone))
        })
        .collect();
    if let Some(overrides) = event.recurrence_overrides.as_mut() {
        for (id, set_null) in valid_overrides {
            if let Some(map) = overrides.get_mut(&id).and_then(Value::as_object_mut) {
                if set_null {
                    map.insert("timeZone".to_owned(), Value::Null);
                } else {
                    map.remove("timeZone");
                }
            }
        }
    }
    prune_time_zones(event);
}

/// One `VTIMEZONE` as the RFC 8984 §4.7.2 TimeZone it describes, or `None` for
/// one this mapping cannot read: the inverse of [`vtimezone_of`].
///
/// Only the members [`vtimezone_of`] draws are read, because those are the ones
/// the document can hold: `aliases`, `url`, `validUntil`, and `comments` have
/// no iCalendar spelling this crate writes, so a value invented for them here
/// would be this side making a claim about the zone rather than reporting one.
pub fn read_definition(
    vtimezone: &ICalendarComponent,
    components: &[ICalendarComponent],
) -> Option<Value> {
    let mut zone = Map::new();
    zone.insert("@type".to_owned(), json!("TimeZone"));
    zone.insert("tzId".to_owned(), json!(vtimezone_tzid(vtimezone)?));
    let mut observances = 0;
    for (name, member) in [("STANDARD", "standard"), ("DAYLIGHT", "daylight")] {
        let rules = vtimezone
            .component_ids
            .iter()
            .filter_map(|id| components.get(*id as usize))
            .filter(|child| child.component_type.as_str().eq_ignore_ascii_case(name))
            .map(read_observance)
            .collect::<Option<Vec<Value>>>()?;
        if rules.is_empty() {
            continue;
        }
        observances += rules.len();
        zone.insert(member.to_owned(), Value::Array(rules));
    }
    // RFC 5545 §3.6.5 requires at least one subcomponent, and a zone that states
    // no observance says nothing about what time it is in it.
    (observances > 0).then_some(Value::Object(zone))
}

/// One `STANDARD` or `DAYLIGHT` subcomponent as the RFC 8984 §4.7.2
/// TimeZoneRule it is: the inverse of [`observance`].
///
/// The three properties RFC 5545 §3.6.5 makes REQUIRED are the three JSCalendar
/// makes mandatory, so an observance missing one is not read. `DTSTART` is a
/// local time here and carries no `TZID`: §3.6.5 resolves it against
/// `TZOFFSETFROM`, which is how an observance dates itself in the zone it is
/// defining, and it is why the value is read as a local date-time rather than
/// through the zone lookup every other `DTSTART` in the document goes through.
pub fn read_observance(component: &ICalendarComponent) -> Option<Value> {
    let mut rule = Map::new();
    rule.insert("@type".to_owned(), json!("TimeZoneRule"));
    rule.insert(
        "start".to_owned(),
        json!(to_local_date_time(&entry_raw_value(component_entry(
            component, "DTSTART"
        )?))?),
    );
    // Through `utc_offset` rather than verbatim: it is the same grammar on both
    // sides, so a value it refuses is one no reader resolves, and a zone
    // described by an offset nobody can read is not a zone.
    let offset_from = utc_offset(&component_text(component, "TZOFFSETFROM")?)?;
    rule.insert("offsetFrom".to_owned(), json!(offset_from));
    rule.insert(
        "offsetTo".to_owned(),
        json!(utc_offset(&component_text(component, "TZOFFSETTO")?)?),
    );

    let rules = component_entries(component, "RRULE")
        .map(|property| {
            let raw = entry_raw_value(property);
            // Half a zone is a different zone: refuse any observance RRULE with
            // malformed, unknown, duplicate, or unemittable parts (such as
            // RSCALE or SKIP) rather than silently dropping them on write.
            if !observance_rrule_parts_valid(&raw) {
                return None;
            }
            // Not a zone but the offset beside it: an observance dates itself in
            // the zone it is defining rather than in one it refers to, so a UTC
            // `UNTIL` here converts with nothing but arithmetic: see
            // [`Ends::At`].
            let recurrence = rrule_to_rule(&raw, Ends::At(&offset_from))?;
            // A rule that survives this but not the trip back: an end this
            // could not restate, a month `month_token` will not write: costs
            // the whole definition, and does so at [`read_time_zones`], which
            // draws every definition it reads and keeps only what came back.
            // Asking it a second time here would be the same question twice.
            serde_json::to_value(recurrence).ok()
        })
        .collect::<Option<Vec<Value>>>()?;
    if !rules.is_empty() {
        rule.insert("recurrenceRules".to_owned(), Value::Array(rules));
    }

    // Explicit transition dates (RFC 5545 Section 3.6.5 RDATE -> RFC 8984
    // Section 4.7.2 TimeZoneRule.recurrenceOverrides).
    let mut overrides = Map::new();
    for property in component_entries(component, "RDATE") {
        // RFC 5545 Section 3.6.5 requires VTIMEZONE RDATE values to be local
        // date-times relative to TZOFFSETFROM (not DATE-only, PERIOD, or TZID).
        if entry_param(property, "TZID").is_some()
            || entry_param(property, "VALUE").is_some_and(|v| !v.eq_ignore_ascii_case("DATE-TIME"))
            || property.values.is_empty()
        {
            return None;
        }
        for value in &property.values {
            let raw = value_text_str(value)?;
            if raw.contains('/') || !raw.contains('T') {
                return None;
            }
            let local = to_local_date_time(&raw)?;
            let key = if raw.ends_with(['Z', 'z']) {
                at_offset(&local, &offset_from)?
            } else {
                local
            };
            overrides.insert(key, Value::Object(Map::new()));
        }
    }
    if !overrides.is_empty() {
        rule.insert("recurrenceOverrides".to_owned(), Value::Object(overrides));
    }

    // What a reader shows for the offset: `CET`, `CEST`. RFC 8984 §4.7.2 keys
    // the names by locale-independent name and holds each as a `true`; RFC 5545
    // §3.8.3.2 distinguishes several `TZNAME`s by `LANGUAGE`, which has nowhere
    // to go, so each name is read plainly and a second spelling of one name is
    // one key.
    let names: Map<String, Value> = component_entries(component, "TZNAME")
        .map(entry_text)
        .filter(|name| !name.is_empty())
        .map(|name| (name, json!(true)))
        .collect();
    if !names.is_empty() {
        rule.insert("names".to_owned(), Value::Object(names));
    }
    Some(Value::Object(rule))
}

/// Returns whether every non-empty part in a `VTIMEZONE` observance `RRULE` is
/// a single, non-duplicate, emittable RFC 5545 rule part.
fn observance_rrule_parts_valid(raw: &str) -> bool {
    let mut seen = BTreeSet::new();
    for part in raw.split(';').filter(|part| !part.is_empty()) {
        let Some((key, _)) = part.split_once('=') else {
            return false;
        };
        let key = key.to_ascii_uppercase();
        if !matches!(
            key.as_str(),
            "FREQ"
                | "INTERVAL"
                | "COUNT"
                | "UNTIL"
                | "BYDAY"
                | "BYMONTHDAY"
                | "BYYEARDAY"
                | "BYWEEKNO"
                | "BYMONTH"
                | "BYSECOND"
                | "BYMINUTE"
                | "BYHOUR"
                | "BYSETPOS"
                | "WKST"
        ) || !seen.insert(key)
        {
            return false;
        }
    }
    true
}

/// Return the `TimeZoneId` for a `TZID`.
///
/// Known zone names take precedence over document `VTIMEZONE` definitions.
/// Unknown identifiers return unchanged to preserve unresolved zones.
fn zone_of(tzid: &str, zones: &Zones) -> String {
    let tzid = normalize_keyword(tzid);
    if let Some(name) = zones.get(&tzid).and_then(|zone| zone.name.clone()) {
        return name;
    }
    if names_time_zone(&tzid) {
        return tzid;
    }
    if let Some(iana) = unique_tzid_to_iana(&tzid) {
        return iana.to_owned();
    }
    tzid
}

/// Look up a `VTIMEZONE` definition by raw `TZID` or its canonical IANA name.
fn find_zone<'a>(tzid: &str, zones: &'a Zones<'a>) -> Option<&'a Zone<'a>> {
    let normalized = normalize_keyword(tzid);
    zones.get(&normalized).or_else(|| {
        let canonical = zone_of(&normalized, zones);
        zones.values().find(|zone| {
            zone.name.as_deref() == Some(normalized.as_str())
                || zone.name.as_deref() == Some(canonical.as_str())
        })
    })
}

/// The zone in which the end of a rule of `vevent` is read. `time_zone` is that of its start.
fn ends_of<'a>(
    vevent: &ICalendarComponent,
    zones: &'a Zones<'a>,
    time_zone: Option<&'a str>,
) -> Ends<'a> {
    // Only resolve zones for non-DATE components (RFC 5545 §3.2.19).
    let definition = time_zone
        .and_then(|_| component_entry(vevent, "DTSTART"))
        .and_then(|property| entry_param(property, "TZID"))
        .and_then(|tzid| find_zone(&tzid, zones));
    Ends::In(Zoned {
        name: time_zone,
        observances: definition.map(|zone| zone.observances.as_slice()),
    })
}

/// Convert one `VEVENT` into a JSCalendar event without named instances.
fn read_vevent(
    vevent: &ICalendarComponent,
    zones: &Zones,
    components: &[ICalendarComponent],
) -> CalendarEvent {
    let text = |name: &str| component_text(vevent, name).filter(|value| !value.is_empty());
    let (start, time_zone, show_without_time) = read_start(vevent, zones);

    let ends = ends_of(vevent, zones, time_zone.as_deref());
    let as_a_date = show_without_time == Some(true);
    // Keep only the first readable RRULE (jscalendarbis §3.3.3).
    let rule: Option<RecurrenceRule> = component_entries(vevent, "RRULE")
        .filter_map(|property| rrule_to_rule_in(&entry_raw_value(property), ends, as_a_date))
        .next();

    let mut event = CalendarEvent::default();
    event.id = text("UID").map(Into::into);
    // The backend populates calendar IDs on create.
    event.calendar_ids = None;
    event.event_type = Some("Event".to_owned());
    // Top-level version is set in [`ical_to_event`] (jscalendarbis §3.1.2).
    event.version = None;
    event.uid = component_entry(vevent, X_JMAP_UID).map(entry_whole_text);
    // Server metadata fields are not read from the document.
    event.created = None;
    event.updated = None;
    event.title = text("SUMMARY");
    let (description, desc_content_type) = read_description(vevent);
    event.description = description;
    event.start = start;
    event.time_zone = time_zone;
    event.duration = read_duration_in(vevent, zones);
    event.show_without_time = show_without_time;
    event.status = component_text(vevent, "STATUS").and_then(|status| {
        STATUSES
            .iter()
            .find(|(_, ical)| ical.eq_ignore_ascii_case(&status))
            .map(|(jscalendar, _)| (*jscalendar).to_owned())
    });
    event.free_busy_status = read_transparency(vevent);
    event.priority = read_priority(vevent);
    event.privacy = read_privacy(vevent);
    event.color = read_color(vevent);
    event.locations = read_locations(vevent);
    // Preserve original keys for patch stability. See [`read_virtual_locations`].
    event.virtual_locations = read_virtual_locations(vevent);
    event.keywords = read_keywords(vevent);
    event.alerts = read_alerts(vevent, components, event.title.as_deref());
    // Preserve participants across synchronization. See [`read_participants`].
    event.participants = read_participants(vevent);
    event.organizer_calendar_address = read_organizer(vevent);
    // Preserve link keys for patch updates. See [`read_links`].
    event.links = read_links(vevent);
    event.recurrence_rule = rule;
    event.recurrence_overrides = None;
    // [`ical_to_event`] populates time zones once the event zone is known.
    event.time_zones = None;
    event.extra = Default::default();
    if let Some(content_type) = desc_content_type {
        event.extra.insert(
            "descriptionContentType".to_owned(),
            Value::String(content_type),
        );
    }
    if let Some(related_to) = read_related_to(vevent) {
        event.extra.insert("relatedTo".to_owned(), related_to);
    }
    if let Some(passthrough) = read_passthrough(vevent) {
        event.extra.insert("iCalendar".to_owned(), passthrough);
    }
    event
}

/// Default key prefix for generated participant identifiers.
const INVENTED_PARTICIPANT_KEY: &str = "p";

/// Extract the organizer calendar address from a component (RFC 5545 §3.3.3).
pub fn read_organizer(vevent: &ICalendarComponent) -> Option<String> {
    component_entry(vevent, "ORGANIZER")
        .map(entry_address)
        .filter(|address| names_a_uri(address) && !is_data_uri(address))
}

/// The address on an `ORGANIZER` or `ATTENDEE` line, without the spaces that a
/// paste can leave around it. No URI holds one.
fn entry_address(line: &ICalendarEntry) -> String {
    let value = entry_raw_value(line);
    let value = value.trim();
    match jmap_proto::text::split_uri(value) {
        Some((scheme, address)) => format!("{scheme}:{}", address.trim_start()),
        None => value.to_owned(),
    }
}

/// The CAL-ADDRESS an `ATTENDEE` line names, or `None` for a line that names
/// nobody.
///
/// RFC 5545 §3.3.3 wants a URI, but a sender that writes a plain email
/// address still names somebody real, so the guest is read as if the line
/// had said `mailto:` rather than dropped.
fn attendee_address(address: &str) -> Option<String> {
    if names_a_uri(address) && !is_data_uri(address) {
        return Some(address.to_owned());
    }
    is_email_address(address)
        .then(|| format!("mailto:{}", utf8_percent_encode(address, MAILTO_ENCODED)))
}

/// Parse component participants into a JSCalendar participant map.
///
/// Case-insensitively merges duplicate addresses into single entries. An
/// `ATTENDEE` with a bare email address reads as if it named a `mailto:`
/// URI. Returns `None` when the component contains no valid participants.
pub fn read_participants(vevent: &ICalendarComponent) -> Option<BTreeMap<String, Value>> {
    let mut people: Vec<(String, Map<String, Value>)> = Vec::new();
    fn entry(
        people: &mut Vec<(String, Map<String, Value>)>,
        address: String,
    ) -> &mut Map<String, Value> {
        let at = match people
            .iter()
            .position(|(known, _)| known.eq_ignore_ascii_case(&address))
        {
            Some(at) => at,
            None => {
                let mut participant = Map::new();
                participant.insert("@type".to_owned(), json!("Participant"));
                participant.insert("calendarAddress".to_owned(), json!(address));
                people.push((address, participant));
                people.len() - 1
            }
        };
        &mut people[at].1
    }
    let named = |line: &ICalendarEntry, participant: &mut Map<String, Value>| {
        if let Some(name) = entry_param(line, "CN").filter(|name| !name.is_empty()) {
            let name = normalize_keyword(&name);
            if !name.is_empty() {
                participant.entry("name").or_insert(Value::String(name));
            }
        }
    };

    if let Some(line) = component_entry(vevent, "ORGANIZER") {
        let address = entry_address(line);
        if names_a_uri(&address) && !is_data_uri(&address) {
            let participant = entry(&mut people, address);
            named(line, participant);
            participant.insert("roles".to_owned(), json!({ OWNER_ROLE: true }));
            if let Some(sent_by) = read_sent_by(line) {
                participant.insert("sentBy".to_owned(), Value::String(sent_by));
            }
        }
    }
    for line in component_entries(vevent, "ATTENDEE") {
        let address = entry_address(line);
        let Some(address) = attendee_address(&address) else {
            continue;
        };
        let participant = entry(&mut people, address);
        named(line, participant);
        let roles = participant
            .entry("roles")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .expect("roles are only ever written as an object here");
        let role = entry_param(line, "ROLE").and_then(|role| {
            PARTICIPANT_ROLES
                .iter()
                .find(|(_, ical)| ical.eq_ignore_ascii_case(&role))
                .map(|(jscalendar, _)| *jscalendar)
        });
        match role {
            Some("informational") => {}
            _ => {
                roles.insert("attendee".to_owned(), Value::Bool(true));
            }
        }
        if let Some(role) = role.filter(|role| !matches!(*role, "attendee" | "required")) {
            roles.insert(role.to_owned(), Value::Bool(true));
        }
        let read = |name: &str, table: &[(&'static str, &str)]| {
            entry_param(line, name).and_then(|value| {
                table
                    .iter()
                    .find(|(_, ical)| ical.eq_ignore_ascii_case(&value))
                    .map(|(jscalendar, _)| Value::String((*jscalendar).to_owned()))
            })
        };
        if let Some(kind) = read("CUTYPE", &PARTICIPANT_KINDS) {
            participant.insert("kind".to_owned(), kind);
        }
        if let Some(status) = read("PARTSTAT", &PARTICIPATION_STATUSES) {
            participant.insert("participationStatus".to_owned(), status);
        }
        if entry_param(line, "RSVP").is_some_and(|rsvp| rsvp.eq_ignore_ascii_case("TRUE")) {
            participant.insert("expectReply".to_owned(), Value::Bool(true));
        }
        if let Some(sent_by) = read_sent_by(line) {
            participant.insert("sentBy".to_owned(), Value::String(sent_by));
        }
        for (param_name, member) in [
            ("DELEGATED-FROM", "delegatedFrom"),
            ("DELEGATED-TO", "delegatedTo"),
            ("MEMBER", "memberOf"),
        ] {
            let uris: Vec<String> = entry_param_values(line, param_name)
                .into_iter()
                .filter(|uri| names_a_uri(uri) && !is_data_uri(uri) && !uri.contains('"'))
                .collect();
            if !uris.is_empty() {
                let set = participant
                    .entry(member.to_owned())
                    .or_insert_with(|| Value::Object(Map::new()))
                    .as_object_mut()
                    .expect("delegation and member sets are only written as objects here");
                for uri in uris {
                    set.insert(uri, Value::Bool(true));
                }
            }
        }
    }

    let participants: BTreeMap<String, Value> = people
        .into_iter()
        .enumerate()
        .map(|(n, (_, participant))| {
            (
                format!("{INVENTED_PARTICIPANT_KEY}{}", n + 1),
                Value::Object(participant),
            )
        })
        .collect();
    (!participants.is_empty()).then_some(participants)
}

/// Parse component `LOCATION` into a one-entry locations map.
///
/// Use `X_JMAP_KEY` when valid; otherwise use `INVENTED_KEY`.
/// Return `None` when the component defines no location.
pub fn read_locations(vevent: &ICalendarComponent) -> Option<BTreeMap<String, Value>> {
    let key_of = |entry: &ICalendarEntry| {
        entry_param(entry, X_JMAP_KEY)
            .filter(|key| names_map_entry(key))
            .unwrap_or_else(|| INVENTED_KEY.to_owned())
    };
    let mut places = BTreeMap::new();
    if let Some(property) = component_entry(vevent, "LOCATION") {
        let name = entry_text(property);
        if !name.is_empty() {
            places.insert(key_of(property), json!({"@type": "Location", "name": name}));
        }
    }
    if let Some((property, coordinates)) =
        component_entry(vevent, "GEO").and_then(|property| Some((property, read_geo(property)?)))
    {
        // A GEO without its own key belongs to the place of the LOCATION line.
        let key = match entry_param(property, X_JMAP_KEY).filter(|key| names_map_entry(key)) {
            Some(key) => key,
            None => places
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| INVENTED_KEY.to_owned()),
        };
        let place = places
            .entry(key)
            .or_insert_with(|| json!({"@type": "Location"}));
        place["coordinates"] = Value::String(coordinates);
    }
    (!places.is_empty()).then_some(places)
}

/// The `geo:` URI (RFC 5870) of a `GEO` line, or `None` when its values are
/// not a latitude and longitude in range.
fn read_geo(property: &ICalendarEntry) -> Option<String> {
    let [latitude, longitude] = property.values.as_slice() else {
        return None;
    };
    let text = |value: &ICalendarValue| match value {
        ICalendarValue::Float(number) => Some(number.to_string()),
        ICalendarValue::Text(text) => Some(text.trim().to_owned()),
        _ => None,
    };
    let (latitude, longitude) = (text(latitude)?, text(longitude)?);
    valid_position(&latitude, &longitude).then(|| format!("geo:{latitude},{longitude}"))
}

/// Parse `CONFERENCE` properties into a virtual locations map (RFC 7986 §5.11).
///
/// Read URI, label, and feature parameters for each conference entry.
/// Drop invalid URIs and local `file:` schemes, returning `None` when no entries exist.
/// An `X-GOOGLE-CONFERENCE` link is the same place as a `CONFERENCE` line with
/// no key and the same URI; that line takes [`GOOGLE_CONFERENCE_KEY`]. With no
/// such line, the link is a place of its own under that key.
pub fn read_virtual_locations(vevent: &ICalendarComponent) -> Option<BTreeMap<String, Value>> {
    let lines: Vec<&ICalendarEntry> = component_entries(vevent, "CONFERENCE").collect();
    let mut keys: Vec<Option<String>> = lines
        .iter()
        .map(|line| entry_param(line, X_JMAP_KEY).filter(|key| names_map_entry(key)))
        .collect();
    let google = component_entry(vevent, GOOGLE_CONFERENCE)
        .map(entry_raw_value)
        .filter(|uri| names_a_uri(uri) && !fetched_locally(uri) && !is_data_uri(uri))
        .filter(|_| {
            !keys
                .iter()
                .any(|key| key.as_deref() == Some(GOOGLE_CONFERENCE_KEY))
        });
    let mut google_alone = google.clone();
    if let Some(uri) = &google {
        let same = lines
            .iter()
            .zip(&keys)
            .position(|(line, key)| key.is_none() && entry_raw_value(line) == *uri);
        if let Some(index) = same {
            keys[index] = Some(GOOGLE_CONFERENCE_KEY.to_owned());
            google_alone = None;
        } else if lines.iter().any(|line| entry_raw_value(line) == *uri) {
            google_alone = None;
        }
    }

    let mut places = BTreeMap::new();
    let mut invented = 0;
    for (line, key) in lines.iter().zip(&keys) {
        let value = entry_raw_value(line);
        if !names_a_uri(&value) || fetched_locally(&value) || is_data_uri(&value) {
            continue;
        }
        let key = match key {
            Some(key) => key.clone(),
            None => loop {
                invented += 1;
                let key = format!("{INVENTED_CONFERENCE_KEY}{invented}");
                if !keys.iter().any(|k| k.as_deref() == Some(key.as_str())) {
                    break key;
                }
            },
        };
        let mut place = json!({"@type": "VirtualLocation", "uri": value});
        if let Some(name) = entry_param(line, "LABEL").filter(|name| !name.is_empty()) {
            place["name"] = Value::String(name);
        }
        // libical puts two features in one quoted value.
        let features: Map<String, Value> = entry_param_values(line, "FEATURE")
            .iter()
            .flat_map(|raw| raw.split(','))
            .filter_map(|feature| {
                CONFERENCE_FEATURES
                    .iter()
                    .find(|(_, ical)| ical.eq_ignore_ascii_case(feature.trim()))
                    .map(|(jscalendar, _)| ((*jscalendar).to_owned(), Value::Bool(true)))
            })
            .collect();
        if !features.is_empty() {
            place["features"] = Value::Object(features);
        }
        places.insert(key, place);
    }
    if let Some(uri) = google_alone {
        places.insert(
            GOOGLE_CONFERENCE_KEY.to_owned(),
            json!({"@type": "VirtualLocation", "uri": uri}),
        );
    }
    (!places.is_empty()).then_some(places)
}

/// Parse `ATTACH`, `IMAGE` and `URL` properties into a links map (RFC 8984 §4.2.7).
///
/// Preserve original `X_JMAP_KEY` values or generate new identifiers.
/// Ignore invalid URIs, inline binary payloads, and local `file:` schemes.
pub fn read_links(vevent: &ICalendarComponent) -> Option<BTreeMap<String, Value>> {
    let lines: Vec<&ICalendarEntry> = vevent
        .entries
        .iter()
        .filter(|entry| {
            let name = entry.name.as_str();
            name.eq_ignore_ascii_case("ATTACH")
                || name.eq_ignore_ascii_case("IMAGE")
                || name.eq_ignore_ascii_case("URL")
        })
        .collect();
    let keys: Vec<Option<String>> = lines
        .iter()
        .map(|line| entry_param(line, X_JMAP_KEY).filter(|key| names_map_entry(key)))
        .collect();

    let mut links = BTreeMap::new();
    let mut invented = 0;
    for (line, key) in lines.iter().zip(&keys) {
        if entry_param(line, "VALUE").is_some_and(|value| value.eq_ignore_ascii_case("BINARY")) {
            continue;
        }
        let href = entry_raw_value(line);
        if !names_a_uri(&href) || fetched_locally(&href) || is_data_uri(&href) {
            continue;
        }
        let key = match key {
            Some(key) => key.clone(),
            None => loop {
                invented += 1;
                let key = format!("{INVENTED_LINK_KEY}{invented}");
                if !keys.iter().any(|k| k.as_deref() == Some(key.as_str())) {
                    break key;
                }
            },
        };
        let mut link = json!({"@type": "Link", "href": href});
        if line.name.as_str().eq_ignore_ascii_case("URL") {
            // Map URL to rel: "describedby" (draft-ietf-calext-jscalendar-icalendar §2.3.43).
            link["rel"] = Value::String(DESCRIBEDBY_REL.to_owned());
        } else if line.name.as_str().eq_ignore_ascii_case("IMAGE") {
            // Identify IMAGE properties with the icon relation.
            link["rel"] = Value::String(ICON_REL.to_owned());
            let displays: Map<String, Value> = entry_param_values(line, "DISPLAY")
                .into_iter()
                .flat_map(|raw| {
                    raw.split(',')
                        .map(|part| part.trim().to_owned())
                        .collect::<Vec<_>>()
                })
                .filter_map(|display| {
                    LINK_DISPLAYS
                        .iter()
                        .find(|(_, ical)| ical.eq_ignore_ascii_case(&display))
                        .map(|(jscalendar, _)| ((*jscalendar).to_owned(), Value::Bool(true)))
                })
                .collect();
            if !displays.is_empty() {
                link["display"] = Value::Object(displays);
            }
            if let Some(media_type) = entry_param(line, "FMTTYPE").filter(|name| !name.is_empty()) {
                link["contentType"] = Value::String(media_type);
            }
        } else {
            if let Some(size) = entry_param(line, "SIZE").and_then(|size| size.parse::<u64>().ok())
            {
                // Parse SIZE parameter on ATTACH properties (RFC 8607 §4.1).
                link["size"] = Value::from(size);
            }
            if let Some(media_type) = entry_param(line, "FMTTYPE").filter(|name| !name.is_empty()) {
                link["contentType"] = Value::String(media_type);
            }
            if let Some(filename) = entry_param(line, "FILENAME")
                .or_else(|| entry_param(line, "X-APPLE-FILENAME"))
                .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
            {
                // Parse FILENAME parameter on URI ATTACH properties (RFC 8607 §4.2).
                link["title"] = Value::String(filename);
            }
        }
        links.insert(key, link);
    }
    (!links.is_empty()).then_some(links)
}

/// Parse `RELATED-TO` properties into a JSCalendar `relatedTo` map
/// (RFC 5545 §3.8.4.5, RFC 8984 §1.4.10 and §4.1.3,
/// draft-ietf-calext-jscalendar-icalendar §2.3.32).
///
/// Multiple `RELATED-TO` lines for the same UID merge their `RELTYPE` values
/// into one `Relation` object. A line with no `RELTYPE` parameter omits the
/// `relation` member. A line whose explicit `RELTYPE` parameters are all
/// invalid is dropped instead of being read as an implicit parent relation.
pub fn read_related_to(vevent: &ICalendarComponent) -> Option<Value> {
    let mut related: Map<String, Value> = Map::new();
    for line in component_entries(vevent, "RELATED-TO") {
        // RFC 5545 §3.8.4.5 allows TEXT; RFC 9253 §9.1 also allows UID and URI.
        if let Some(kind) = entry_param(line, "VALUE")
            && !kind.eq_ignore_ascii_case("TEXT")
            && !kind.eq_ignore_ascii_case("UID")
            && !kind.eq_ignore_ascii_case("URI")
        {
            continue;
        }
        let uid = entry_text(line);
        if !is_related_uid(&uid) {
            continue;
        }
        let raw_reltypes = entry_param_values(line, "RELTYPE");
        let valid_reltypes: BTreeSet<String> = raw_reltypes
            .iter()
            .filter(|rel| is_reltype_token(rel))
            .map(|rel| rel.to_ascii_lowercase())
            .collect();
        if !raw_reltypes.is_empty() && valid_reltypes.is_empty() {
            continue;
        }
        let entry = related
            .entry(uid)
            .or_insert_with(|| json!({ "@type": "Relation" }));
        if !valid_reltypes.is_empty() {
            let entry_obj = entry
                .as_object_mut()
                .expect("relatedTo entry is always created as an object");
            let relation = entry_obj
                .entry("relation")
                .or_insert_with(|| Value::Object(Map::new()))
                .as_object_mut()
                .expect("relation is always created as an object");
            for rel in valid_reltypes {
                relation.insert(rel, Value::Bool(true));
            }
        }
    }
    (!related.is_empty()).then_some(Value::Object(related))
}

/// `X-` names this mapping already reads into a JSCalendar member of their own,
/// so a generic sweep must skip them rather than storing them twice.
const MODELED_X_NAMES: &[&str] = &[
    X_JMAP_UID,
    X_JMAP_KEY,
    X_LIC_LOCATION,
    "X-APPLE-FILENAME",
    "X-ALT-DESC",
    GOOGLE_CONFERENCE,
];

/// Whether a property name is an `X-` name with no JSCalendar member of its own
/// (RFC 5545 §3.1 / §3.8.8.2 `x-name`: `"X-"` followed by ASCII letters, digits,
/// or `-`), so [`read_passthrough`] and [`drawn_passthrough`] read and draw it
/// through the Event's `iCalendar` member (draft-ietf-calext-jscalendar-icalendar
/// §5.1).
fn is_passthrough_x_name(name: &str) -> bool {
    name.len() > 2
        && name.as_bytes()[..2].eq_ignore_ascii_case(b"X-")
        && name[2..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && !MODELED_X_NAMES
            .iter()
            .any(|modeled| name.eq_ignore_ascii_case(modeled))
}

/// Whether a property name is one [`read_passthrough`] and [`drawn_passthrough`]
/// carry through the Event's `iCalendar` member: `COMMENT` or an unmodeled `X-`
/// name.
fn is_passthrough_property_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("COMMENT") || is_passthrough_x_name(name)
}

/// Read `COMMENT` (RFC 5545 §3.8.1.4) and unmodeled `X-` properties into the
/// Event's `iCalendar` member (draft-ietf-calext-jscalendar-icalendar §5.1,
/// Appendix A.1.2.4), so a save elsewhere does not drop them. Every other
/// unmapped property keeps its prior behavior (section 9.2 of the mapping
/// document): this sweep only ever adds `comment` and `x-` entries, in document
/// order, never the properties this mapping models itself.
pub fn read_passthrough(vevent: &ICalendarComponent) -> Option<Value> {
    let properties: Vec<Value> = vevent
        .entries
        .iter()
        .filter_map(|entry| {
            let name = entry.name.as_str();
            if !is_passthrough_property_name(name) {
                return None;
            }
            let kind = if name.eq_ignore_ascii_case("COMMENT") {
                "text"
            } else {
                "unknown"
            };
            Some(json!([
                name.to_ascii_lowercase(),
                {},
                kind,
                entry_raw_value(entry)
            ]))
        })
        .collect();
    (!properties.is_empty()).then(|| {
        json!({
            "@type": ICAL_COMPONENT,
            "name": "vevent",
            "properties": properties,
        })
    })
}

/// Draw the `COMMENT` and `X-` properties of [`read_passthrough`] back
/// (`event.extra["iCalendar"]`). Only a `comment` or unmodeled `x-` entry with no
/// parameters and a `text` or `unknown` value type is drawn, so a forged or
/// hand-edited member cannot restate a property this mapping writes itself (an
/// entry named, say, `dtstart`).
pub fn drawn_passthrough(event: &CalendarEvent) -> Vec<ICalendarEntry> {
    let Some(member) = event.extra.get("iCalendar").and_then(Value::as_object) else {
        return Vec::new();
    };
    if !is_type(member.get("@type"), ICAL_COMPONENT)
        || !member.get("name").is_none_or(|name| {
            name.as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("vevent"))
        })
    {
        return Vec::new();
    }
    let Some(properties) = member.get("properties").and_then(Value::as_array) else {
        return Vec::new();
    };
    properties
        .iter()
        .filter_map(|property| {
            let [name, params, kind, value] = property.as_array()?.as_slice() else {
                return None;
            };
            let name = name.as_str()?;
            if !is_passthrough_property_name(name)
                || !params.as_object()?.is_empty()
                || !matches!(kind.as_str()?, "text" | "unknown")
            {
                return None;
            }
            Some(make_entry(name, value.as_str()?))
        })
        .collect()
}

/// Return true if the URI uses the `file:` scheme (RFC 8089, RFC 3986 §3.1).
pub fn fetched_locally(href: &str) -> bool {
    href.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
}

/// Return true if the URI uses the `data:` scheme (RFC 2397).
pub fn is_data_uri(href: &str) -> bool {
    href.split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("data"))
}

/// Normalize a category keyword tag by trimming leading and trailing whitespace
/// and collapsing consecutive spaces or tabs to match calcard's tokenizer folding rules.
pub fn normalize_keyword(tag: &str) -> String {
    let trimmed = tag.trim_matches(|c| c == ' ' || c == '\t');
    let mut out = String::with_capacity(trimmed.len());
    let mut last_space = false;
    let mut last_tab = false;
    for c in trimmed.chars() {
        if c == ' ' {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
            last_tab = false;
        } else if c == '\t' {
            if !last_tab {
                out.push('\t');
                last_tab = true;
            }
            last_space = false;
        } else {
            out.push(c);
            last_space = false;
            last_tab = false;
        }
    }
    out
}

/// Parse `CATEGORIES` properties into a JSCalendar keywords set.
///
/// Split comma-separated values, trim and normalize whitespace, and discard empty entries.
/// Return `None` when no keywords exist.
pub fn read_keywords(vevent: &ICalendarComponent) -> Option<BTreeMap<String, Value>> {
    let tags: BTreeMap<String, Value> = component_entries(vevent, "CATEGORIES")
        .flat_map(entry_texts)
        .map(|tag| normalize_keyword(&tag))
        .filter(|tag| !tag.is_empty())
        .map(|tag| (tag, Value::Bool(true)))
        .collect();
    (!tags.is_empty()).then_some(tags)
}

/// Return true if the value is a valid RFC 8984 §1.4.1 identifier.
pub fn names_map_entry(value: &str) -> bool {
    (1..=255).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Read start time, time zone, and `showWithoutTime` flag from `DTSTART`.
///
/// All-day events (`VALUE=DATE`) set `showWithoutTime` to true without a zone.
/// Timed events set `showWithoutTime` to `None` (RFC 8984 default).
fn read_start(
    vevent: &ICalendarComponent,
    zones: &Zones,
) -> (Option<String>, Option<String>, Option<bool>) {
    let Some(property) = component_entry(vevent, "DTSTART") else {
        return (None, None, None);
    };
    let value = entry_raw_value(property);
    let Some(start) = to_local_date_time(&value) else {
        return (None, None, None);
    };
    // Date values lack a time separator.
    if !value.contains(['T', 't']) {
        return (Some(start), None, Some(true));
    }
    let zone = match value.ends_with(['Z', 'z']) {
        true => Some(UTC.to_owned()),
        false => entry_param(property, "TZID")
            .filter(|zone| !zone.is_empty())
            .map(|zone| zone_of(&zone, zones)),
    };
    (Some(start), zone, None)
}

/// Resolves a detached `VEVENT`'s `RECURRENCE-ID` into its `recurrenceOverrides`
/// local date-time key in the series's time zone.
pub(crate) fn occurrence_key_in(
    vevent: &ICalendarComponent,
    series: Option<&ICalendarComponent>,
    series_time_zone: Option<&str>,
    components: &[ICalendarComponent],
) -> Option<String> {
    let property = component_entry(vevent, RECURRENCE_ID)?;
    let zones = stated_zones(components);
    let inferred_tz = match series_time_zone.filter(|tz| !tz.is_empty()) {
        Some(tz) => Some(tz.to_owned()),
        None => series.and_then(|master| read_start(master, &zones).1),
    };
    let series_tz = inferred_tz.as_deref();
    let series_zone = series_tz.and_then(|tz| {
        series
            .and_then(|master| component_entry(master, "DTSTART"))
            .and_then(|dtstart| entry_param(dtstart, "TZID"))
            .and_then(|tzid| find_zone(&tzid, &zones))
            .or_else(|| find_zone(tz, &zones))
    });
    let tzid = entry_param(property, "TZID");
    to_series_local_date_time(
        &entry_raw_value(property),
        tzid.as_deref(),
        series_tz,
        series_zone,
        &zones,
    )
}

/// Convert an iCalendar `DATE-TIME` or `DATE` value into a local date-time in
/// `series_time_zone` (RFC 8984 Section 4.3.5 `recurrenceOverrides` key).
///
/// Date-only values, floating times, and values already in `series_time_zone`
/// keep their local digits. When a UTC (`Z`) or zoned value names a different
/// time zone from the series and both zones resolve to UTC offsets (via `Z`,
/// `Etc/UTC`, or `VTIMEZONE` observances), the instant converts through UTC
/// into the series's time zone. If the series is floating or either zone has
/// no resolvable offset, fall back to the value's own local digits.
fn to_series_local_date_time(
    value: &str,
    prop_tzid: Option<&str>,
    series_time_zone: Option<&str>,
    series_zone: Option<&Zone>,
    zones: &Zones,
) -> Option<String> {
    let local = to_local_date_time(value)?;
    // Date-only values carry no time zone (RFC 5545 Section 3.2.19).
    if !value.contains(['T', 't']) {
        return Some(local);
    }
    let Some(series_tz) = series_time_zone.filter(|tz| !tz.is_empty()) else {
        return Some(local);
    };
    let series_is_utc = is_utc(series_tz);

    let utc = if value.ends_with(['Z', 'z']) {
        if series_is_utc {
            return Some(local);
        }
        local.clone()
    } else {
        let Some(tzid) = prop_tzid.filter(|id| !id.is_empty()) else {
            // Floating value: no UTC instant to convert.
            return Some(local);
        };
        let prop_canonical = zone_of(tzid, zones);
        let prop_is_utc = is_utc(tzid) || is_utc(&prop_canonical);
        if prop_canonical == series_tz || (prop_is_utc && series_is_utc) {
            return Some(local);
        }
        let Some(src_offset) = utc_offset_of(value, Some(tzid), zones) else {
            return Some(local);
        };
        let Some(utc) = moved(&local, -src_offset) else {
            return Some(local);
        };
        utc
    };

    if series_is_utc {
        return Some(utc);
    }
    let Some(target_zone) = series_zone else {
        return Some(local);
    };
    let Some(dst_offset) = crate::zone::offset_at(&target_zone.observances, &utc) else {
        return Some(local);
    };
    Some(moved(&utc, dst_offset).unwrap_or(local))
}

/// The instances the document names one at a time, as `recurrenceOverrides`.
///
/// Parse `RDATE`, `EXDATE`, and detached components into recurrence overrides.
///
/// `EXDATE` entries set `excluded: true`.
/// Detached components override series properties via patch objects.
/// Return `None` when no overrides exist.
fn read_overrides(
    series: &ICalendarComponent,
    vevents: &[&ICalendarComponent],
    event: &CalendarEvent,
    zones: &Zones,
    components: &[ICalendarComponent],
) -> Option<BTreeMap<String, Value>> {
    let series_tz = event.time_zone.as_deref();
    let series_zone = series_tz.and_then(|tz| {
        component_entry(series, "DTSTART")
            .and_then(|property| entry_param(property, "TZID"))
            .and_then(|tzid| find_zone(&tzid, zones))
            .or_else(|| find_zone(tz, zones))
    });

    let mut overrides: BTreeMap<String, Value> = BTreeMap::new();
    for property in component_entries(series, "RDATE") {
        let tzid = entry_param(property, "TZID");
        for value in entry_texts(property) {
            // Periods contain a slash separator.
            let (start, length) = match value.split_once('/') {
                Some((start, end)) => (
                    start,
                    Some(period_length_in(start, end, tzid.as_deref(), zones)),
                ),
                None => (value.as_str(), None),
            };
            let Some(date) =
                to_series_local_date_time(start, tzid.as_deref(), series_tz, series_zone, zones)
            else {
                continue;
            };
            // Only record duration if it differs from the series duration.
            let patch = match length.filter(|length| *length != event.duration) {
                Some(length) => json!({ "duration": length }),
                None => Value::Object(Default::default()),
            };
            overrides.insert(date, patch);
        }
    }
    for property in component_entries(series, "EXDATE") {
        let tzid = entry_param(property, "TZID");
        for value in entry_texts(property) {
            if let Some(date) =
                to_series_local_date_time(&value, tzid.as_deref(), series_tz, series_zone, zones)
            {
                overrides.insert(date, json!({"excluded": true}));
            }
        }
    }

    for vevent in vevents {
        if std::ptr::eq(*vevent, series) {
            continue;
        }
        let Some(property) = component_entry(vevent, RECURRENCE_ID) else {
            continue;
        };
        if entry_param(property, "RANGE").is_some() {
            continue;
        }
        let tzid = entry_param(property, "TZID");
        let Some(id) = to_series_local_date_time(
            &entry_raw_value(property),
            tzid.as_deref(),
            series_tz,
            series_zone,
            zones,
        ) else {
            continue;
        };
        let patch = instance_patch(event, &read_vevent(vevent, zones, components), &id);
        overrides.insert(id, patch);
    }

    (!overrides.is_empty()).then_some(overrides)
}

/// Build a patch object for differences between instance and series (RFC 8984 §4.3.4).
///
/// Missing instance properties generate `null` patch values.
pub fn instance_patch(series: &CalendarEvent, instance: &CalendarEvent, id: &str) -> Value {
    let mut patch = Map::new();
    for (name, was, now) in [
        ("title", &series.title, &instance.title),
        ("description", &series.description, &instance.description),
        // Time zone is property-specific and does not inherit from series.
        ("timeZone", &series.time_zone, &instance.time_zone),
        ("duration", &series.duration, &instance.duration),
        ("status", &series.status, &instance.status),
        (
            "freeBusyStatus",
            &series.free_busy_status,
            &instance.free_busy_status,
        ),
        ("privacy", &series.privacy, &instance.privacy),
        ("color", &series.color, &instance.color),
    ] {
        if was != now {
            patch.insert(
                (*name).to_owned(),
                now.clone().map_or(Value::Null, Value::String),
            );
        }
    }
    // Omitted priority generates null.
    if series.priority != instance.priority {
        patch.insert(
            "priority".to_owned(),
            instance.priority.map_or(Value::Null, Value::from),
        );
    }
    // Keywords are replaced as a whole set.
    if series.keywords != instance.keywords {
        patch.insert(
            "keywords".to_owned(),
            match &instance.keywords {
                // Keyword serialization cannot fail.
                Some(tags) => serde_json::to_value(tags).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
    }
    // Places and guests are replaced as whole maps, like keywords.
    for (name, was, now) in [
        ("locations", &series.locations, &instance.locations),
        ("participants", &series.participants, &instance.participants),
    ] {
        if was != now {
            let map = now.as_ref().and_then(|map| serde_json::to_value(map).ok());
            patch.insert(name.to_owned(), map.unwrap_or(Value::Null));
        }
    }
    // Alert sets are replaced as a whole map.
    if series.alerts != instance.alerts {
        patch.insert(
            "alerts".to_owned(),
            match &instance.alerts {
                // Alert serialization cannot fail.
                Some(alerts) => serde_json::to_value(alerts).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
    }
    if let Some(start) = instance.start.as_deref().filter(|start| *start != id) {
        patch.insert("start".to_owned(), Value::String(start.to_owned()));
    }
    Value::Object(patch)
}

/// Read event duration as a JSCalendar Duration string.
///
/// Return explicit `DURATION` if present.
/// Otherwise compute the difference between `DTEND` and `DTSTART` on wall-clock
/// time (without document `VTIMEZONE` definitions).
pub fn read_duration(vevent: &ICalendarComponent) -> Option<String> {
    read_duration_in(vevent, &Zones::new())
}

/// Read event duration using `VTIMEZONE` definitions from `zones` when
/// computing `DTEND - DTSTART`.
fn read_duration_in(vevent: &ICalendarComponent, zones: &Zones) -> Option<String> {
    if let Some(duration) = component_entry(vevent, "DURATION")
        .map(entry_raw_value)
        .and_then(|value| stated_duration(&value))
    {
        return Some(duration);
    }
    let start_entry = component_entry(vevent, "DTSTART")?;
    let end_entry = component_entry(vevent, "DTEND")?;
    span_duration(
        &entry_raw_value(start_entry),
        entry_param(start_entry, "TZID").as_deref(),
        &entry_raw_value(end_entry),
        entry_param(end_entry, "TZID").as_deref(),
        zones,
    )
}

/// Return the UTC offset in seconds for an iCalendar `DATE-TIME` value,
/// or `None` for date-only values, floating times, or unresolved `TZID`s.
fn utc_offset_of(value: &str, tzid: Option<&str>, zones: &Zones) -> Option<i64> {
    // Date-only values carry no time zone (RFC 5545 Section 3.2.19).
    if !value.contains(['T', 't']) {
        return None;
    }
    if value.ends_with(['Z', 'z']) {
        return Some(0);
    }
    let tzid = tzid.filter(|id| !id.is_empty())?;
    if is_utc(tzid) || is_utc(&zone_of(tzid, zones)) {
        return Some(0);
    }
    let zone = find_zone(tzid, zones)?;
    let local = to_local_date_time(value)?;
    local_offset_in_zone(&zone.observances, &local)
}

/// Compute the JSCalendar duration from `start_val` to `end_val`.
///
/// When both endpoints resolve to UTC offsets, subtract their UTC instants.
/// When the two offsets differ (across a DST transition or across zones), emit
/// an exact `PT...` duration without nominal `D` days (RFC 8984 Section 1.4.6).
/// Otherwise fall back to wall-clock subtraction.
fn span_duration(
    start_val: &str,
    start_tzid: Option<&str>,
    end_val: &str,
    end_tzid: Option<&str>,
    zones: &Zones,
) -> Option<String> {
    let start = instant(start_val)?;
    let end = instant(end_val)?;
    if let (Some(start_offset), Some(end_offset)) = (
        utc_offset_of(start_val, start_tzid, zones),
        utc_offset_of(end_val, end_tzid, zones),
    ) {
        let start_utc = start.checked_sub(start_offset)?;
        let end_utc = end.checked_sub(end_offset)?;
        let elapsed = end_utc.checked_sub(start_utc)?;
        return if start_offset == end_offset {
            to_duration(elapsed)
        } else {
            to_exact_duration(elapsed)
        };
    }
    to_duration(end.checked_sub(start)?)
}

/// Format a positive exact elapsed duration using only `H`, `M`, and `S` units.
fn to_exact_duration(seconds: i64) -> Option<String> {
    if seconds <= 0 {
        return None;
    }
    let hours = seconds / 3_600;
    let minutes = seconds / 60 % 60;
    let secs = seconds % 60;
    // Match `stated_duration`'s u32 unit limit so the emitted value round-trips.
    let _ = u32::try_from(hours).ok()?;
    let mut duration = String::from("PT");
    for (amount, unit) in [(hours, 'H'), (minutes, 'M'), (secs, 'S')] {
        if amount > 0 {
            duration.push_str(&format!("{amount}{unit}"));
        }
    }
    Some(duration)
}

/// Validate and normalize an ISO 8601 duration string for JSCalendar.
///
/// Discard leading plus signs, strip leading zeros, omit zero components,
/// and reject negative lengths or unit counts above `u32::MAX`.
/// Return `None` if the input is not a valid duration.
pub fn stated_duration(value: &str) -> Option<String> {
    let value = value.strip_prefix('+').unwrap_or(value);
    let mut rest = value.strip_prefix(['P', 'p'])?;
    let mut out = String::from("P");
    let mut measured = false;
    let mut in_time = false;
    let mut time_part = false;
    let mut has_non_zero = false;
    for unit in ['W', 'D', 'T', 'H', 'M', 'S'] {
        if unit == 'T' {
            // Time designator separates date units from time units.
            if let Some(after) = rest.strip_prefix(['T', 't']) {
                rest = after;
                measured = false;
                time_part = true;
                in_time = true;
            }
            continue;
        }
        if matches!(unit, 'H' | 'M' | 'S') && !in_time {
            continue;
        }
        let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            continue;
        }
        let Some(after) = rest[digits..].strip_prefix([unit, unit.to_ascii_lowercase()]) else {
            continue;
        };
        let num_str = &rest[..digits];
        let trimmed = num_str.trim_start_matches('0');
        if !trimmed.is_empty() {
            // calcard::ICalendarDuration stores each unit count as u32 and saturates on
            // overflow, so reject values above u32::MAX here to keep roundtrips stable.
            let _: u32 = trimmed.parse().ok()?;
            has_non_zero = true;
            if time_part {
                out.push('T');
                time_part = false;
            }
            out.push_str(trimmed);
            out.push(unit);
        }
        rest = after;
        measured = true;
    }
    if !measured || !rest.is_empty() {
        return None;
    }
    if !has_non_zero {
        return Some("PT0S".to_owned());
    }
    Some(out)
}

/// Tells whether the series in `text` states its end with `DTEND`, `duration`
/// after its start on the wall clock.
///
/// Evolution's editor replaces `DURATION` with `DTEND`. libical adds the length
/// on the wall clock. Across a change of the clock, [`ical_to_event`] reads that
/// end in exact time (RFC 5545 §3.8.5.3), so the `duration` differs although the
/// user changed no time. Compare with this to keep the length of the server.
pub fn ends_after_on_the_wall_clock(text: &str, duration: &str) -> bool {
    let Ok(calendar) = parse_ical(text) else {
        return false;
    };
    let vevents: Vec<&ICalendarComponent> = calendar
        .components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    let Some(series) = vevents
        .iter()
        .find(|vevent| component_entry(vevent, RECURRENCE_ID).is_none())
        .or_else(|| vevents.first())
    else {
        return false;
    };
    spans_on_the_wall_clock(series, duration)
}

/// [`ends_after_on_the_wall_clock`] for the occurrence with the
/// `recurrenceOverrides` key `id`.
pub fn occurrence_ends_after_on_the_wall_clock(text: &str, id: &str, duration: &str) -> bool {
    let Ok(calendar) = parse_ical(text) else {
        return false;
    };
    let vevents = || {
        calendar
            .components
            .iter()
            .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
    };
    let series = vevents().find(|vevent| component_entry(vevent, RECURRENCE_ID).is_none());
    vevents()
        .find(|vevent| {
            occurrence_key_in(vevent, series, None, &calendar.components).as_deref() == Some(id)
        })
        .is_some_and(|vevent| spans_on_the_wall_clock(vevent, duration))
}

/// The local start of the last occurrence of a series with a `COUNT`, if EDS wrote it.
///
/// EDS adds the parameter `X-EVOLUTION-ENDDATE`, in UTC, to such a rule when it ends the
/// series earlier. The result compares with the keys of `recurrenceOverrides`.
pub fn last_counted_start(text: &str) -> Option<String> {
    let calendar = parse_ical(text).ok()?;
    let series = calendar.components.iter().find(|child| {
        child.component_type.as_str().eq_ignore_ascii_case("VEVENT")
            && component_entry(child, RECURRENCE_ID).is_none()
    })?;
    let last = entry_param(component_entry(series, "RRULE")?, "X-EVOLUTION-ENDDATE")?;
    let zones = stated_zones(&calendar.components);
    let (_, time_zone, show_without_time) = read_start(series, &zones);
    let ends = ends_of(series, &zones, time_zone.as_deref());
    let local = read_until_in(&last, ends, show_without_time == Some(true));
    // With an unknown zone, the time stays in UTC.
    (local.len() == "2026-12-30T10:00:00".len()).then_some(local)
}

/// The number of occurrences that a function reads at most.
const MAX_OCCURRENCES: usize = 100_000;

/// The number of set positions that a function reads at most.
const MAX_POSITIONS: usize = 100;

/// The occurrences that the rule of an event gives.
///
/// It keeps the times that it made, so that a question for each day of a long series is fast.
pub struct RuleOccurrences<'a> {
    event: &'a CalendarEvent,
    /// The occurrences up to a local time.
    known: RefCell<Option<(String, HashSet<String>)>>,
}

impl<'a> RuleOccurrences<'a> {
    pub fn of(event: &'a CalendarEvent) -> Self {
        Self {
            event,
            known: RefCell::default(),
        }
    }

    /// Tells whether the rule gives an occurrence at `id`, a key of `recurrenceOverrides`.
    ///
    /// The answer is also `false` for a rule that iCalendar does not have, for one with too many
    /// occurrences before `id`, and for one with too many times in a day.
    pub fn contains(&self, id: &str) -> bool {
        let Some(rule) = &self.event.recurrence_rule else {
            return false;
        };
        if rule.until.as_deref().is_some_and(|until| until < id) {
            return false;
        }
        let Some(year) = id.split('-').next().and_then(|year| year.parse().ok()) else {
            return false;
        };
        let mut known = self.known.borrow_mut();
        let known = match known.take() {
            Some((end, starts)) if id <= end.as_str() => known.insert((end, starts)),
            _ => {
                // The next questions are usually about days that are a little later.
                let end = format!("{:04}-12-31T23:59:59", u16::min(year, 9_996) + 3);
                let starts = self.starts_until(rule, &end).unwrap_or_default();
                known.insert((end, starts.into_iter().collect()))
            }
        };
        known.1.contains(id)
    }

    fn starts_until(&self, rule: &RecurrenceRule, end: &str) -> Option<Vec<String>> {
        let mut rule = rule.clone();
        match rule.count {
            Some(1) if starts_off_rule(self.event) => return None,
            Some(count) if starts_off_rule(self.event) => rule.count = Some(count - 1),
            Some(_) => {}
            None => {
                rule.until = rule
                    .until
                    .filter(|until| until.as_str() < end)
                    .or(Some(end.to_owned()))
            }
        }
        starts_of(self.event.start.as_deref()?, &rule)
    }
}

/// Tells whether `event` starts at a time that its rule does not give.
///
/// Such a start is still the first occurrence, and `count` includes it (RFC 8984 section 4.3.3).
/// Some iCalendar programs, for example libical, do not include it in `COUNT`. The answer is
/// `false` for a rule with too many times in a day.
pub fn starts_off_rule(event: &CalendarEvent) -> bool {
    let first = || {
        let mut rule = event.recurrence_rule.clone()?;
        // A rule with no such part repeats the start.
        if named_by_parts(&rule).is_empty() {
            return None;
        }
        (rule.count, rule.until) = (Some(1), None);
        let start = event.start.as_deref()?;
        let first = starts_of(start, &rule)?.into_iter().next()?;
        Some(first != to_local_date_time(&to_ical_date_time(start)?)?)
    };
    first().unwrap_or(false)
}

/// The local start of the last occurrence, if [`starts_off_rule`] and the rule has a `count`.
///
/// The result is `None` for a rule with too many occurrences.
pub fn last_start_off_rule(event: &CalendarEvent) -> Option<String> {
    let mut rule = event.recurrence_rule.clone()?;
    let after_start = rule.count?.checked_sub(1)?;
    if !starts_off_rule(event) {
        return None;
    }
    let start = event.start.as_deref()?;
    if after_start == 0 {
        return to_local_date_time(&to_ical_date_time(start)?);
    }
    rule.count = Some(after_start);
    let mut starts = starts_of(start, &rule)?;
    (starts.len() == usize::try_from(after_start).ok()?).then(|| starts.pop())?
}

/// The local times that `rule` gives from `start` on, at most [`MAX_OCCURRENCES`].
///
/// The result is `None` for a rule that iCalendar does not have, or one that [`is_too_large`].
fn starts_of(start: &str, rule: &RecurrenceRule) -> Option<Vec<String>> {
    // The reader makes all times of one period, up to a year, and looks at each position for them.
    let positions = rule.by_set_position.as_ref().map_or(0, Vec::len);
    if is_too_large(start, rule) || positions > MAX_POSITIONS {
        return None;
    }
    let start = to_ical_date_time(start)?;
    // The result has local times, so the time zone makes no difference.
    let local = Ends::In(Zoned {
        name: None,
        observances: None,
    });
    let rule = rule_to_rrule(rule, local, false)?;
    let text = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:{start}\r\nRRULE:{rule}\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    // `parse_ical` keeps a rule as text.
    let series = ICalendar::parse(&text).ok()?;
    let all = series.expand_dates(Tz::Floating, MAX_OCCURRENCES).events;
    let starts = all.iter().map(|one| one.start.naive_local());
    let text = starts.map(|start| start.format("%Y-%m-%dT%H:%M:%S").to_string());
    Some(text.collect())
}

/// Tells whether `vevent` has a `DTEND`, `duration` after its start on the wall clock.
fn spans_on_the_wall_clock(vevent: &ICalendarComponent, duration: &str) -> bool {
    if component_entry(vevent, "DURATION").is_some() {
        return false;
    }
    let (Some(start), Some(end)) = (
        component_entry(vevent, "DTSTART"),
        component_entry(vevent, "DTEND"),
    ) else {
        return false;
    };
    let zone = |entry| entry_param(entry, "TZID").map(|tzid| tzid.to_ascii_lowercase());
    if zone(start) != zone(end) {
        return false;
    }
    let span = instant(&entry_raw_value(end))
        .zip(instant(&entry_raw_value(start)))
        .and_then(|(end, start)| end.checked_sub(start));
    span.is_some() && span == wall_clock_seconds(duration)
}

/// The seconds of a duration with a day of 24 hours and a week of 7 days.
fn wall_clock_seconds(duration: &str) -> Option<i64> {
    let normalized = stated_duration(duration)?;
    let mut total: i64 = 0;
    let mut digits = String::new();
    for c in normalized.chars().skip(1) {
        let unit = match c {
            '0'..='9' => {
                digits.push(c);
                continue;
            }
            'T' => continue,
            'W' => 604_800,
            'D' => 86_400,
            'H' => 3_600,
            // `stated_duration` puts no `M` before the `T`: RFC 8984 has no months.
            'M' => 60,
            'S' => 1,
            _ => return None,
        };
        let count: i64 = digits.parse().ok()?;
        total = total.checked_add(count.checked_mul(unit)?)?;
        digits.clear();
    }
    Some(total)
}

/// How long a period lasts, as a JSCalendar Duration, given its two halves.
///
/// RFC 5545 §3.3.9 spells a period either way: `19960403T020000Z/PT3H` or
/// `19960403T020000Z/19960403T050000Z`, and the two halves of this mapping
/// answer them exactly as [`read_duration`] answers `DURATION` and `DTEND`: a
/// stated duration goes through [`stated_duration`], because both formats spell
/// an ISO 8601 duration identically but not the same set of them, and a stated
/// end is measured on the wall clock.
///
/// `None` is "this period states no length an occurrence could have": a period
/// that ends at or before it starts, and a half that is not a length: RFC 5545
/// §3.3.9 requires the end to be after the start, and RFC 8984 §1.4.6 has no
/// negative duration to map one onto. The negative case falls out of the second
/// branch for free: `-PT1H` is not a `P`, and it is not a date-time either.
///
/// A duration stated as zero is *not* caught, because catching it would mean
/// parsing the value rather than passing it through: `PT0S`, `P0D` and
/// `PT0H0M0S` all spell it. It comes back as written, which RFC 8984 §5.1.2
/// reads as the same zero length the `None` answer leaves behind; the two
/// spellings differ on paper and not in the calendar.
pub fn period_length(start: &str, end: &str) -> Option<String> {
    period_length_in(start, end, None, &Zones::new())
}

fn period_length_in(start: &str, end: &str, tzid: Option<&str>, zones: &Zones) -> Option<String> {
    if end.starts_with(['P', 'p']) {
        return stated_duration(end);
    }
    span_duration(start, tzid, end, tzid, zones)
}

/// A `DTSTART`/`DTEND` value as seconds from 1970-01-01T00:00:00 on its own
/// wall clock: a number to subtract, not an instant on any timeline.
pub fn instant(value: &str) -> Option<i64> {
    let local = to_local_date_time(value)?;
    let fields: Vec<i64> = local
        .split(['-', 'T', ':'])
        .filter_map(|field| field.parse().ok())
        .collect();
    // Six fields, and each parses, because `to_local_date_time` wrote them.
    let [year, month, day, hour, minute, second] = fields[..] else {
        return None;
    };
    days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(hour.checked_mul(3_600)?)?
        .checked_add(minute.checked_mul(60)?)?
        .checked_add(second)
}

/// Days from 1970-01-01 to a proleptic Gregorian date, by Howard Hinnant's
/// `days_from_civil`. Exact for every year either format can spell.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    // Count the year as starting in March, which puts a leap day at the end of
    // it and so needs no special case.
    let year = year.saturating_sub(i64::from(month <= 2));
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 {
        i128::from(month) - 3
    } else {
        i128::from(month) + 9
    };
    let day_of_year = (153 * shifted_month + 2).div_euclid(5) + i128::from(day) - 1;
    let day_of_era = i128::from(year_of_era) * 365 + i128::from(year_of_era) / 4
        - i128::from(year_of_era) / 100
        + day_of_year;
    let total_days = i128::from(era) * 146_097 + day_of_era - 719_468;
    total_days.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

/// Format non-negative seconds as an ISO 8601 duration string.
///
/// Return `None` for zero or negative values.
pub fn to_duration(seconds: i64) -> Option<String> {
    if seconds <= 0 {
        return None;
    }
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let mut duration = String::from("P");
    if days > 0 {
        duration.push_str(&format!("{days}D"));
    }
    if rest > 0 {
        duration.push('T');
        for (amount, unit) in [(rest / 3_600, 'H'), (rest / 60 % 60, 'M'), (rest % 60, 'S')] {
            if amount > 0 {
                duration.push_str(&format!("{amount}{unit}"));
            }
        }
    }
    Some(duration)
}

/// Return true if the event qualifies for an iCalendar DATE representation.
///
/// Requires `showWithoutTime`, midnight start, no time zone, and whole-day duration.
pub fn shows_without_time(event: &CalendarEvent, start: &str) -> bool {
    event.show_without_time == Some(true)
        && event.time_zone.is_none()
        && at_midnight(start)
        && !event.start.as_deref().is_some_and(has_nonzero_fraction)
        && event
            .duration
            .as_deref()
            .filter(|duration| !duration.is_empty())
            .is_none_or(whole_days)
        && event
            .recurrence_rule
            .iter()
            .filter(|rule| writable(rule))
            .all(|rule| {
                rule.until
                    .as_deref()
                    .and_then(|until| to_ical_date_time(until).map(|stamp| (until, stamp)))
                    .is_none_or(|(until, stamp)| {
                        at_midnight(&stamp) && !has_nonzero_fraction(until)
                    })
                    // Rules with times cannot pair with DATE start values (RFC 5545 §3.3.10).
                    && !names_a_time_of_day(rule)
            })
        // Verify recurrence overrides also qualify as date-only events.
        && event
            .recurrence_overrides
            .iter()
            .flatten()
            .all(|(id, patch)| instance_shows_without_time(event, id, patch))
}

/// Return true if the recurrence rule specifies hour, minute, or second parts.
pub fn names_a_time_of_day(rule: &RecurrenceRule) -> bool {
    by_second_part(rule).is_some() || by_minute_part(rule).is_some() || by_hour_part(rule).is_some()
}

/// Return true if a recurrence override instance qualifies as a date-only event.
pub fn instance_shows_without_time(event: &CalendarEvent, id: &str, patch: &Value) -> bool {
    let Some(rendered) = to_ical_date_time(id) else {
        return true;
    };
    if !at_midnight(&rendered) || has_nonzero_fraction(id) {
        return false;
    }
    let Some(instance) = modified_instance(event, id, patch) else {
        return true;
    };
    instance.time_zone.is_none()
        && instance
            .start
            .as_deref()
            .and_then(|start| to_ical_date_time(start).map(|stamp| (start, stamp)))
            .is_none_or(|(start, stamp)| at_midnight(&stamp) && !has_nonzero_fraction(start))
        && instance
            .duration
            .as_deref()
            .filter(|duration| !duration.is_empty())
            .is_none_or(whole_days)
}

/// Return true if the timestamp represents midnight.
pub fn at_midnight(value: &str) -> bool {
    value.ends_with("T000000")
}

/// Return true if the duration specifies only weeks or days.
pub fn whole_days(duration: &str) -> bool {
    let Some(parts) = duration.strip_prefix(['P', 'p']) else {
        return false;
    };
    !parts.is_empty() && !parts.contains(['T', 't'])
}

pub fn is_utc(zone: &str) -> bool {
    zone.eq_ignore_ascii_case(UTC) || zone.eq_ignore_ascii_case("UTC")
}

/// Convert an ISO UTC timestamp to iCalendar format (`20260115T130000Z`).
///
/// Valid RFC 8984 fractional seconds (`.1*DIGIT`) are truncated to whole seconds.
pub fn to_utc_date_time(value: &str) -> Option<String> {
    let local = value.strip_suffix(['Z', 'z'])?;
    to_ical_date_time(local).map(|stamp| format!("{stamp}Z"))
}

/// Convert an iCalendar UTC timestamp to ISO format (`2026-01-15T13:00:00Z`).
pub fn from_utc_date_time(value: &str) -> Option<String> {
    let local = value.strip_suffix(['Z', 'z'])?;
    if local.len() != 15 || local.as_bytes()[8] != b'T' {
        return None;
    }
    to_local_date_time(local).map(|stamp| format!("{stamp}Z"))
}

/// Return true if a JSCalendar timestamp carries any non-zero fractional digit.
fn has_nonzero_fraction(value: &str) -> bool {
    let value = value.strip_suffix(['Z', 'z']).unwrap_or(value);
    value
        .split_once('.')
        .is_some_and(|(_, fraction)| fraction.bytes().any(|b| b != b'0'))
}

/// Convert an ISO local timestamp to iCalendar format (`20260115T130000`).
///
/// Valid RFC 8984 fractional seconds (`.1*DIGIT`) are truncated to match
/// RFC 5545 Section 3.3.5 whole-second `DATE-TIME` resolution.
pub fn to_ical_date_time(local: &str) -> Option<String> {
    let (date, time) = local.split_once('T')?;
    let time = match time.split_once('.') {
        Some((whole, fraction)) => {
            if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            whole
        }
        None => time,
    };
    let date: String = strip(date, '-', 8)?;
    let time: String = strip(time, ':', 6)?;
    exists(&date, &time).then(|| format!("{date}T{time}"))
}

/// Split valid date and time digit components from a timestamp string.
pub fn date_time_digits(value: &str) -> Option<(&str, &str)> {
    let value = value.strip_suffix(['Z', 'z']).unwrap_or(value);
    let (date, time) = match value.split_once(['T', 't']) {
        Some((date, time)) => (date, time),
        None => (value, "000000"),
    };
    if date.len() != 8 || time.len() < 6 || !date.is_char_boundary(8) || !time.is_char_boundary(6) {
        return None;
    }
    // Truncate sub-second digits to match standard DATE-TIME precision.
    let time = &time[..6];
    if !date.bytes().chain(time.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((date, time))
}

/// Convert an iCalendar timestamp or date into an ISO local date-time string.
pub fn to_local_date_time(value: &str) -> Option<String> {
    let (date, time) = date_time_digits(value)?;
    if !exists(date, time) {
        return None;
    }
    Some(format!(
        "{}-{}-{}T{}:{}:{}",
        &date[..4],
        &date[4..6],
        &date[6..],
        &time[..2],
        &time[2..4],
        &time[4..],
    ))
}

/// Remove `separator` and check that exactly `digits` digits are left.
pub fn strip(value: &str, separator: char, digits: usize) -> Option<String> {
    let stripped: String = value.chars().filter(|c| *c != separator).collect();
    (stripped.len() == digits && stripped.bytes().all(|b| b.is_ascii_digit())).then_some(stripped)
}

/// Return true if date and time digit strings represent a valid calendar instant.
pub fn exists(date: &str, time: &str) -> bool {
    if date.len() != 8 || time.len() != 6 || !date.is_ascii() || !time.is_ascii() {
        return false;
    }
    let field = |value: &str| value.parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (field(&date[..4]), field(&date[4..6]), field(&date[6..8]));
    let (hour, minute, second) = (field(&time[..2]), field(&time[2..4]), field(&time[4..6]));
    (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour <= 23
        && minute <= 59
        // Accept leap second (RFC 5545 §3.3.12, RFC 3339 §5.6).
        && second <= 60
}

/// The length of a month, in the proleptic Gregorian calendar both formats use.
pub fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

/// Adjust a UTC date-time by a fixed UTC offset string.
pub fn at_offset(utc: &str, offset: &str) -> Option<String> {
    moved(utc, offset_seconds(offset)?)
}

/// The inverse: the UTC date-time a local time in a fixed-offset zone names.
pub fn from_offset(local: &str, offset: &str) -> Option<String> {
    moved(local, -offset_seconds(offset)?)
}

/// An RFC 5545 §3.3.14 UTC offset as a count of seconds east of UTC, through
/// [`utc_offset`] so that only a spelling both formats admit is read at all.
pub fn offset_seconds(offset: &str) -> Option<i64> {
    let offset = utc_offset(offset)?;
    let (sign, digits) = offset.split_at_checked(1)?;
    let field = |at: usize| digits.get(at..at + 2)?.parse::<i64>().ok();
    let magnitude = field(0)? * 3600 + field(2)? * 60 + field(4).unwrap_or(0);
    Some(match sign {
        "-" => -magnitude,
        _ => magnitude,
    })
}

/// A LocalDateTime moved by `seconds`, in the proleptic Gregorian calendar both
/// formats count in.
///
/// The carry is a day either way and no more, because [`utc_offset`] holds an
/// offset under 24 hours, which is why this is [`days_in_month`] and a borrow
/// rather than a conversion to a count of days since some epoch and back. A
/// leap second is carried into the following minute, the shift being arithmetic
/// on the instant; and a result outside the four-digit years RFC 5545 §3.3.4
/// admits is no date-time either format can state, so it is refused rather than
/// written with a year no reader would parse.
pub fn moved(local: &str, seconds: i64) -> Option<String> {
    let (date, time) = local.split_once('T')?;
    let field = |value: Option<&str>| value?.parse::<i64>().ok();
    let (mut year, mut month, mut day) = (
        field(date.get(..4))?,
        field(date.get(5..7))?,
        field(date.get(8..10))?,
    );
    let of_day =
        field(time.get(..2))? * 3600 + field(time.get(3..5))? * 60 + field(time.get(6..8))?;

    const DAY: i64 = 24 * 60 * 60;
    let shifted = of_day.checked_add(seconds)?;
    let of_day = match shifted {
        moved if moved < 0 => {
            (year, month, day) = match (month, day) {
                (1, 1) => (year.checked_sub(1)?, 12, 31),
                (_, 1) => (year, month - 1, days_in_month_of(year, month - 1)?),
                _ => (year, month, day - 1),
            };
            moved + DAY
        }
        moved if moved >= DAY => {
            (year, month, day) = match day == days_in_month_of(year, month)? {
                false => (year, month, day + 1),
                true if month == 12 => (year.checked_add(1)?, 1, 1),
                true => (year, month + 1, 1),
            };
            moved - DAY
        }
        moved => moved,
    };
    if !(0..DAY).contains(&of_day) {
        return None;
    }

    (0..=9999).contains(&year).then(|| {
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
            of_day / 3600,
            of_day / 60 % 60,
            of_day % 60,
        )
    })
}

/// Return the number of days in the month for signed year and month values.
pub fn days_in_month_of(year: i64, month: i64) -> Option<i64> {
    let length = days_in_month(u32::try_from(year).ok()?, u32::try_from(month).ok()?);
    (length > 0).then_some(i64::from(length))
}

/// Convert a JSCalendar recurrence rule to an iCalendar `RRULE` string.
///
/// Returns `None` if the rule cannot be represented in iCalendar format.
pub fn rule_to_rrule(rule: &RecurrenceRule, ends: Ends, as_a_date: bool) -> Option<String> {
    // The end that `read_until` could not convert. It is still a correct `UNTIL`.
    // Any other form is a malformed value that `read_until` kept as it was.
    let utc_until = rule
        .until
        .as_deref()
        .filter(|_| !as_a_date)
        .and_then(|until| {
            let local = until.strip_suffix('Z')?;
            let stated = to_ical_date_time(local)?;
            (to_local_date_time(&stated).as_deref() == Some(local)).then_some(stated)
        });
    if !writable(rule) && (utc_until.is_none() || !repeats(rule)) {
        return None;
    }
    let mut parts = vec![format!("FREQ={}", rule.frequency.to_ascii_uppercase())];
    // Write COUNT and UNTIL before INTERVAL to match libical output order.
    if let Some(count) = rule.count {
        parts.push(format!("COUNT={count}"));
    }
    if let Some(until) = utc_until {
        parts.push(format!("UNTIL={until}Z"));
    } else if let Some(until) = rule.until.as_deref() {
        // Format UNTIL based on event timezone or offset (RFC 5545 §3.3.10).
        let (stated, suffix) = match ends {
            Ends::At(offset) => (from_offset(until, offset), "Z"),
            Ends::In(zone) if zone.name.is_some_and(is_utc) => (Some(until.to_owned()), "Z"),
            Ends::In(zone) => match zone.utc_of_local(until) {
                Some(utc) => (Some(utc), "Z"),
                // A floating event, or a zone with no IANA name, keeps the local form.
                None => (Some(until.to_owned()), ""),
            },
        };
        // Drop rule if UNTIL conversion fails to prevent unbounded recurrence.
        let until = stated.as_deref().and_then(to_ical_date_time)?;
        parts.push(match as_a_date {
            true => format!("UNTIL={}", &until[..8]),
            false => format!("UNTIL={until}{suffix}"),
        });
    }
    // INTERVAL=1 is the RFC 5545 default and can be omitted.
    if let Some(interval) = rule.interval.filter(|interval| *interval != 1) {
        parts.push(format!("INTERVAL={interval}"));
    }
    // Emit BYxxx parts in libical canonical order.
    let named = named_by_parts(rule);
    // BYSETPOS requires preceding BYxxx expansion parts (RFC 5545 §3.3.10).
    let selects_from_a_set = !named.is_empty();
    parts.extend(named);
    parts.extend(by_set_position_part(rule, selects_from_a_set));
    parts.extend(first_day_of_week_part(rule));
    Some(parts.join(";"))
}

/// Collect all `BYxxx` date and time parts in libical order.
pub fn named_by_parts(rule: &RecurrenceRule) -> Vec<String> {
    [
        by_second_part(rule),
        by_minute_part(rule),
        by_hour_part(rule),
        by_day_part(rule),
        by_month_day_part(rule),
        by_year_day_part(rule),
        by_week_no_part(rule),
        by_month_part(rule),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Build the `BYHOUR` rule part if valid (RFC 5545 §3.3.10).
pub fn by_hour_part(rule: &RecurrenceRule) -> Option<String> {
    time_of_day_part("BYHOUR", rule.by_hour.as_deref(), 23)
}

/// Build the `BYMINUTE` rule part if valid (RFC 5545 §3.3.10).
pub fn by_minute_part(rule: &RecurrenceRule) -> Option<String> {
    time_of_day_part("BYMINUTE", rule.by_minute.as_deref(), 59)
}

/// Build the `BYSECOND` rule part if valid, accepting leap seconds (0..=60).
pub fn by_second_part(rule: &RecurrenceRule) -> Option<String> {
    time_of_day_part("BYSECOND", rule.by_second.as_deref(), 60)
}

/// Format a time-of-day rule part (`BYSECOND`, `BYMINUTE`, `BYHOUR`).
///
/// Reject empty sets or values exceeding the maximum boundary.
pub fn time_of_day_part(name: &str, values: Option<&[u32]>, largest: u32) -> Option<String> {
    let values = values?;
    // Reject empty sets or out-of-range values.
    if values.is_empty() || values.iter().any(|value| *value > largest) {
        return None;
    }
    let tokens: Vec<String> = values.iter().map(u32::to_string).collect();
    Some(format!("{name}={}", tokens.join(",")))
}

/// Build the `BYDAY` rule part from rule days.
///
/// Returns `None` if any day token cannot be formatted.
pub fn by_day_part(rule: &RecurrenceRule) -> Option<String> {
    let days = rule.by_day.as_ref()?;
    // An empty day list is invalid.
    if days.is_empty() {
        return None;
    }
    let tokens: Option<Vec<String>> = days
        .iter()
        .map(|day| by_day_token(day, &rule.frequency))
        .collect();
    Some(format!("BYDAY={}", tokens?.join(",")))
}

/// Format an `NDay` into an `RRULE` day token (`TH`, `2WE`, `-1FR`).
///
/// Ordinals are only permitted for MONTHLY or YEARLY frequencies (RFC 5545 §3.3.10).
pub fn by_day_token(day: &NDay, frequency: &str) -> Option<String> {
    if !day.extra.is_empty() {
        return None;
    }
    let weekday = WEEKDAYS
        .iter()
        .find(|weekday| weekday.eq_ignore_ascii_case(&day.day))?;
    match day.nth_of_period {
        None => Some((*weekday).to_owned()),
        // Ordinals must not be zero (RFC 8984 §4.3.3).
        Some(0) => None,
        Some(nth) if counts_within_a_period(frequency) => Some(format!("{nth}{weekday}")),
        Some(_) => None,
    }
}

/// Return true if the frequency allows ordinals in `BYDAY` (RFC 5545 §3.3.10).
pub fn counts_within_a_period(frequency: &str) -> bool {
    ["monthly", "yearly"]
        .iter()
        .any(|period| period.eq_ignore_ascii_case(frequency))
}

/// Build the `BYMONTHDAY` rule part from rule month days.
pub fn by_month_day_part(rule: &RecurrenceRule) -> Option<String> {
    let days = rule.by_month_day.as_ref()?;
    // BYMONTHDAY is forbidden when frequency is WEEKLY (RFC 5545 §3.3.10).
    if days.is_empty() || "weekly".eq_ignore_ascii_case(&rule.frequency) {
        return None;
    }
    let tokens: Option<Vec<String>> = days.iter().copied().map(month_day_token).collect();
    Some(format!("BYMONTHDAY={}", tokens?.join(",")))
}

/// Format a day of the month for `BYMONTHDAY` (-31..=-1 | 1..=31).
pub fn month_day_token(day: i32) -> Option<String> {
    match day {
        // Valid month days range from -31 to -1 and 1 to 31 (RFC 5545 §3.3.10).
        -31..=-1 | 1..=31 => Some(day.to_string()),
        _ => None,
    }
}

/// Build the `BYYEARDAY` rule part from rule year days.
pub fn by_year_day_part(rule: &RecurrenceRule) -> Option<String> {
    let days = rule.by_year_day.as_ref()?;
    // BYYEARDAY requires a frequency that accommodates year days.
    if days.is_empty() || !holds_a_year(&rule.frequency) {
        return None;
    }
    let tokens: Option<Vec<String>> = days.iter().copied().map(year_day_token).collect();
    Some(format!("BYYEARDAY={}", tokens?.join(",")))
}

/// Return true if the frequency allows `BYYEARDAY` (RFC 5545 §3.3.10).
pub fn holds_a_year(frequency: &str) -> bool {
    !["daily", "weekly", "monthly"]
        .iter()
        .any(|period| period.eq_ignore_ascii_case(frequency))
}

/// Format a day of the year for `BYYEARDAY` (-366..=-1 | 1..=366).
pub fn year_day_token(day: i32) -> Option<String> {
    match day {
        // Valid year days range from -366 to -1 and 1 to 366 (RFC 5545 §3.3.10).
        -366..=-1 | 1..=366 => Some(day.to_string()),
        _ => None,
    }
}

/// Build the `BYWEEKNO` rule part from rule week numbers.
///
/// Only permitted when frequency is YEARLY (RFC 5545 §3.3.10).
pub fn by_week_no_part(rule: &RecurrenceRule) -> Option<String> {
    let weeks = rule.by_week_no.as_ref()?;
    // BYWEEKNO requires a non-empty list and YEARLY frequency.
    if weeks.is_empty() || !"yearly".eq_ignore_ascii_case(&rule.frequency) {
        return None;
    }
    let tokens: Option<Vec<String>> = weeks.iter().copied().map(week_no_token).collect();
    Some(format!("BYWEEKNO={}", tokens?.join(",")))
}

/// One week of the year as an `RRULE` writes it (`20`, `-1`) or `None` for a
/// value no `BYWEEKNO` can carry.
pub fn week_no_token(week: i32) -> Option<String> {
    match week {
        // RFC 5545's `ordwk` is 1 to 53: 53 for the week a long year has and a
        // short one does not, which RFC 8984 §4.3.3 counts backwards from the
        // end of the year as well. Zero is no week of any year, and neither
        // format admits it.
        -53..=-1 | 1..=53 => Some(week.to_string()),
        _ => None,
    }
}

/// The `BYMONTH` part of a rule's `RRULE`, or `None` when the rule names no
/// months of the year, and, as with [`by_day_part`], when it names ones this
/// mapping will not write.
///
/// It is all the months or none of them, for the same reason: a `BYMONTH`
/// holding a subset is a different recurrence, not a narrower view of one.
///
/// There is no frequency gate. RFC 5545 §3.3.10 defines `BYMONTH` at every
/// frequency: limiting the occurrences a shorter period expands to, rather than
/// expanding them: unlike `BYMONTHDAY`, which a week has no room for.
pub fn by_month_part(rule: &RecurrenceRule) -> Option<String> {
    let months = rule.by_month.as_ref()?;
    // `BYMONTH=` names no month and is not a rule part any reader can use.
    if months.is_empty() {
        return None;
    }
    let tokens: Option<Vec<&str>> = months.iter().map(|month| month_token(month)).collect();
    Some(format!("BYMONTH={}", tokens?.join(",")))
}

/// One month of the year as an `RRULE` writes it, or `None` for a value no
/// `BYMONTH` this mapping is willing to write can carry.
///
/// The value that comes back is the caller's own string, because the only
/// spelling accepted is the one iCalendar writes back unchanged: RFC 5545's
/// `monthnum` also admits a leading zero (`03`), which both libical and calcard
/// re-render as `3`: a rule written that way would return spelled differently
/// and read as an edit the user never made.
///
/// A leap month: RFC 8984 §4.3.3's `5L`, the reason `byMonth` holds strings at
/// all: is refused rather than written: iCalendar can only name one under
/// RFC 7529's `RSCALE`, and this mapping does not model an event's calendar
/// system, so `BYMONTH=5L` beside a Gregorian series would name a month that
/// series does not have.
///
/// Every other refusal is a month no year has, and libical answers those two
/// ways: dropping the whole `RRULE`, or keeping a rule that can never occur.
/// `jmap-backend-cal/tests/marshal.rs` records which is which.
pub fn month_token(month: &str) -> Option<&str> {
    match month.parse::<u32>() {
        Ok(number @ 1..=12) if month == number.to_string() => Some(month),
        _ => None,
    }
}

/// Build the `BYSETPOS` rule part from rule set positions.
///
/// Only emit `BYSETPOS` when preceding `BYxxx` parts provide an expansion set.
pub fn by_set_position_part(rule: &RecurrenceRule, selects_from_a_set: bool) -> Option<String> {
    let positions = rule.by_set_position.as_ref()?;
    // Reject empty positions or missing expansion sets.
    if positions.is_empty() || !selects_from_a_set {
        return None;
    }
    let tokens: Option<Vec<String>> = positions.iter().copied().map(set_position_token).collect();
    Some(format!("BYSETPOS={}", tokens?.join(",")))
}

/// Format a set position for `BYSETPOS` (-366..=-1 | 1..=366).
pub fn set_position_token(position: i32) -> Option<String> {
    match position {
        // Set positions range from -366 to -1 and 1 to 366 (RFC 5545 §3.3.10).
        -366..=-1 | 1..=366 => Some(position.to_string()),
        _ => None,
    }
}

/// Build the `WKST` rule part, omitting default Monday (`MO`).
pub fn first_day_of_week_part(rule: &RecurrenceRule) -> Option<String> {
    let day = weekday_token(rule.first_day_of_week.as_deref()?)?;
    (day != "MO").then(|| format!("WKST={day}"))
}

/// Format a lowercase weekday string into an uppercase `RRULE` weekday token.
pub fn weekday_token(day: &str) -> Option<&'static str> {
    if !day.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return None;
    }
    WEEKDAYS
        .iter()
        .copied()
        .find(|weekday| weekday.eq_ignore_ascii_case(day))
}

/// Parse an `UNTIL` property into a JSCalendar local date-time string.
///
/// Converts UTC values to local time using the provided zone or offset.
/// Preserves unparseable values verbatim to prevent unbounded recurrence.
pub fn read_until(value: &str, ends: Ends) -> String {
    read_until_in(value, ends, false)
}

/// Like [`read_until`], keeping only the calendar date at midnight when the
/// event's `DTSTART` is a `DATE` (all-day).
///
/// RFC 5545 §3.3.10 requires `UNTIL` to be a `DATE` beside a `DATE` `DTSTART`,
/// but some producers (such as Evolution's iTIP writer) emit a UTC `DATE-TIME`.
/// libical expands such a rule by the date of `UNTIL` alone, so truncating to
/// midnight keeps the same occurrences and preserves `showWithoutTime` on write.
fn read_until_in(value: &str, ends: Ends, as_a_date: bool) -> String {
    let Some(local) = to_local_date_time(value) else {
        return value.to_owned();
    };
    if as_a_date {
        return format!("{}T00:00:00", &local[..10]);
    }
    if !value.ends_with(['Z', 'z']) {
        return local;
    }
    match ends {
        Ends::At(offset) => at_offset(&local, offset).unwrap_or_else(|| value.to_owned()),
        Ends::In(zone) => match zone.offset_at(&local) {
            Some(offset) => moved(&local, offset).unwrap_or_else(|| value.to_owned()),
            None if zone.name.is_some_and(|name| !is_utc(name)) => format!("{local}Z"),
            None => local,
        },
    }
}

/// The zone a component's own times are in, as much of it as is known: the
/// `TimeZoneId` `read_start` resolved, and, where the document defines the
/// zone rather than merely naming it: the `VTIMEZONE` that says when its
/// offset changes.
///
/// The definition is what [`read_until`] needs and nothing else does, so it is
/// `None` on the drawing side, which has only a name to go on.
#[derive(Clone, Copy)]
pub struct Zoned<'a> {
    pub name: Option<&'a str>,
    pub observances: Option<&'a [&'a ICalendarComponent]>,
}

impl<'a> Zoned<'a> {
    /// A zone named and not defined: what the drawing side has, and what a
    /// document carrying no `VTIMEZONE` for it gives the reading side.
    pub fn named(name: Option<&'a str>) -> Self {
        Self {
            name,
            observances: None,
        }
    }

    /// Return the UTC offset in seconds at the specified instant.
    ///
    /// A `VTIMEZONE` of the document is the only source, also when `zone.rs` refuses it.
    /// With no definition, the IANA data for the name applies.
    fn offset_at(&self, utc: &str) -> Option<i64> {
        match self.observances {
            Some(observances) => crate::zone::offset_at(observances, utc),
            None => crate::iana::offset_at(self.name?, utc),
        }
    }

    /// Return the UTC instant of a local time in the IANA zone of the name.
    fn utc_of_local(&self, local: &str) -> Option<String> {
        let offset = crate::iana::offset_of_local(self.name?, local)?;
        moved(local, -offset)
    }
}

/// The offset from UTC in force at `utc` in the zone described by `observances`.
pub fn zone_offset_at(observances: &[&ICalendarComponent], utc: &str) -> Option<i64> {
    crate::zone::offset_at(observances, utc)
}

/// Recurrence rule end time reference zone or fixed offset.
#[derive(Clone, Copy)]
pub enum Ends<'a> {
    /// Evaluated in the event's named time zone.
    In(Zoned<'a>),
    /// Evaluated at a fixed UTC offset string.
    At(&'a str),
}

/// Parse an `RRULE` string into a JSCalendar `RecurrenceRule`.
pub fn rrule_to_rule(value: &str, ends: Ends) -> Option<RecurrenceRule> {
    rrule_to_rule_in(value, ends, false)
}

fn rrule_to_rule_in(value: &str, ends: Ends, as_a_date: bool) -> Option<RecurrenceRule> {
    let mut rule = RecurrenceRule::default();
    for part in value.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.to_ascii_uppercase().as_str() {
            "FREQ" => rule.frequency = value.to_ascii_lowercase(),
            "INTERVAL" => rule.interval = Some(to_positive_u32(value)),
            "COUNT" => rule.count = Some(to_positive_u32(value)),
            "UNTIL" => rule.until = Some(read_until_in(value, ends, as_a_date)),
            "BYDAY" => rule.by_day = Some(value.split(',').map(to_nday).collect()),
            "BYMONTHDAY" => {
                rule.by_month_day = Some(value.split(',').map(to_month_day).collect());
            }
            // Parse BYYEARDAY using the same token parser as BYMONTHDAY.
            "BYYEARDAY" => {
                rule.by_year_day = Some(value.split(',').map(to_month_day).collect());
            }
            // Parse BYWEEKNO using the same token parser as BYMONTHDAY.
            "BYWEEKNO" => {
                rule.by_week_no = Some(value.split(',').map(to_month_day).collect());
            }
            // Canonicalize valid leading-zero month numbers (`03` -> `3`) and
            // keep leap months or invalid tokens verbatim so `month_token` rejects them.
            "BYMONTH" => rule.by_month = Some(value.split(',').map(to_month).collect()),
            // Parse time-of-day parts with sentinel values. See [`to_time_of_day`].
            "BYSECOND" => rule.by_second = Some(value.split(',').map(to_time_of_day).collect()),
            "BYMINUTE" => rule.by_minute = Some(value.split(',').map(to_time_of_day).collect()),
            "BYHOUR" => rule.by_hour = Some(value.split(',').map(to_time_of_day).collect()),
            // Parse BYSETPOS tokens using the month-day token parser.
            "BYSETPOS" => {
                rule.by_set_position = Some(value.split(',').map(to_month_day).collect());
            }
            // Normalize WKST weekday token to lowercase (RFC 8984 §4.3.3).
            "WKST" => rule.first_day_of_week = Some(value.to_ascii_lowercase()),
            // Normalize RSCALE and SKIP tokens to lowercase (RFC 7529, RFC 8984 §4.3.3).
            "RSCALE" => rule.rscale = Some(value.to_ascii_lowercase()),
            "SKIP" => rule.skip = Some(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    if !matches!(
        rule.frequency.as_str(),
        "secondly" | "minutely" | "hourly" | "daily" | "weekly" | "monthly" | "yearly"
    ) {
        return None;
    }
    rule.rule_type = Some("RecurrenceRule".to_owned());
    Some(rule)
}

/// Parse an `RRULE` `BYDAY` token into a JSCalendar `NDay`.
///
/// Retains unparseable tokens as raw strings to signal unmapped data.
pub fn to_nday(token: &str) -> NDay {
    let unsigned = token.strip_prefix(['+', '-']).unwrap_or(token);
    let digits = unsigned.len()
        - unsigned
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .len();
    if digits == 0 {
        return NDay::new(&token.to_ascii_lowercase());
    }
    let (ordinal, weekday) = token.split_at(token.len() - unsigned.len() + digits);
    match ordinal.parse::<i32>() {
        // Ordinal must be non-zero (RFC 8984 §4.3.3).
        Ok(nth) if nth != 0 => NDay::new(&weekday.to_ascii_lowercase()).with_nth_of_period(nth),
        _ => NDay::new(&token.to_ascii_lowercase()),
    }
}

/// Parse a `BYMONTHDAY` token into an integer day number.
///
/// Returns zero for unparseable tokens to indicate an invalid day.
pub fn to_month_day(token: &str) -> i32 {
    token.parse().unwrap_or(0)
}

/// Parse a `BYSECOND`, `BYMINUTE`, or `BYHOUR` token into a numeric value.
///
/// Returns `u32::MAX` for invalid tokens to distinguish them from valid zero values.
pub fn to_time_of_day(token: &str) -> u32 {
    token.parse().unwrap_or(u32::MAX)
}

/// Parse an `INTERVAL` or `COUNT` token into a positive integer.
///
/// Returns `0` for empty, non-digit, zero, or overflowing tokens so
/// [`writable`] and [`maps_recurrence_rule`] refuse the rule rather than
/// turning a bounded or malformed rule into an unbounded or default one.
fn to_positive_u32(token: &str) -> u32 {
    if !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_digit()) {
        token.parse().unwrap_or(0)
    } else {
        0
    }
}

/// Canonicalize a valid RFC 5545 `monthnum` (`1*2DIGIT` in `1..=12`), stripping
/// a single leading zero such as `03` -> `3`. Leap months (`5L`) and invalid
/// tokens stay verbatim so [`month_token`] refuses them.
fn to_month(token: &str) -> String {
    if (1..=2).contains(&token.len())
        && token.bytes().all(|byte| byte.is_ascii_digit())
        && let Ok(month @ 1..=12) = token.parse::<u32>()
    {
        return month.to_string();
    }
    token.to_owned()
}
