// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

//! Calendar synchronisation, in the shape that `ECalMetaBackend` requires.
//!
//! One EDS calendar source is one JMAP calendar, and this crate contains all of
//! its synchronisation logic. It lists the events, renders an event as an
//! iCalendar object, and finds the changes since a state string. It also
//! converts an edit made in Evolution into a `CalendarEvent/set`. Each entry
//! point agrees with one vfunc: [`CalSync::list_existing`] with
//! `list_existing_sync`, [`CalSync::save_component`] with
//! `save_component_sync`, and so on.
//!
//! This crate intentionally has no knowledge of GObject or the Evolution
//! headers. Thus the tests of the important half of the backend can run against
//! `jmap-mockd` on any machine. The subclass above this crate does only
//! lifecycle and marshalling. This crate is the calendar counterpart of
//! `jmap-book-sync`, and has almost the same shape, so that the two crates show
//! one design.

mod answer;
pub mod attachments;
pub mod color;
mod counted_start;
pub mod error;
mod file_merge;
pub mod freebusy;
mod later_part;
mod moved_days;
mod moved_start;
mod new_alerts;
mod occurrence_files;
mod open_editor;
pub mod patch;
mod row_versions;
mod shown_end;
mod single_day;
mod transfer;
mod unstored;

pub use answer::{has_changed_days, is_reply};

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use jmap_client::{ChangeSet, Client, expect_created, expect_destroyed, expect_updated};
use jmap_ical::event::maps_recurrence;
use jmap_ical::{
    creation_metadata, event_to_ical_with_all_attachments, last_counted_start, maps_time_zone,
    prune_time_zones, read_occurrences, unstateable_until,
};
use jmap_object_sync::{ObjectKind, SyncTag, revision_of};
use jmap_proto::calendars::{
    CalendarEvent, CalendarEventQueryFilter, CalendarEventSetRequest, ParticipantIdentity,
    RecurrenceRule, calendar_event_set_error,
};
use jmap_proto::methods::SetRequest;
use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CORE};
use jmap_proto::{Id, State};
use serde_json::{Map, Value};

pub use counted_start::event_to_ical;
use counted_start::{for_eds, ical_to_event_preferring_zones, ical_to_event_with_iana_zones};
pub use error::{SyncError, Unscheduled, Unsendable};
pub use freebusy::FreeBusy;
pub use jmap_object_sync::{OnConflict, edit_base, retry_in_sync_tag};
pub use later_part::{ShownOccurrence, joined_part};
pub use moved_days::{
    occurrence_after_moves, occurrence_at_time_of, occurrence_in_later_version,
    occurrences_at_new_time, series_at_new_time, series_in_later_version,
    series_with_later_changes, with_id_of,
};
use moved_start::DaysInNewZone;
pub use moved_start::part_at_new_time;
pub use open_editor::{with_later_changes, with_values_of_others};
use row_versions::own_fields;
pub use row_versions::{
    base_of_rows, in_zone_of_series, in_zone_with_number, occurrence_in_zone_of_series,
    unknown_stamp_of_series,
};
pub use shown_end::with_shown_end;
pub use single_day::{SingleDay, uid_of_days};
pub use transfer::{Transfer, is_generated_uid};

pub use attachments::{occurrence_path_uid, with_links_of};
use occurrence_files::EventFiles;

/// One event in the form that the meta backend uses: an identifier, a change
/// token and the object.
///
/// This is the payload of an `ECalMetaBackendInfo`. `uid` is the JMAP id. The
/// crate docs of `jmap-ical` tell why EDS uses it as the key, and not the
/// JSCalendar `uid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentInfo {
    pub uid: String,
    pub revision: String,
    pub icalendar: String,
}

/// A rendered event together with whether a file download failed transiently and
/// should be retried on a later refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedComponent {
    pub info: ComponentInfo,
    /// True when at least one attachment failed to download and can succeed later.
    pub retry_files: bool,
    /// The titles of the occurrences whose edit is lost, because another client deleted them.
    pub lost_occurrences: Vec<String>,
}

/// The copy of an event that a local edit started from.
///
/// EDS keeps the `extra` string of a cached component through an offline edit.
/// Store [`ComponentInfo::icalendar`] there, and give it back here on the save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base<'a> {
    /// The iCalendar object of the event as the user saw it before the edit.
    pub icalendar: &'a str,
    /// What to do with a property that the server and the user both changed.
    pub on_conflict: OnConflict,
}

/// What changed in the calendar since a given state.
pub type Changes = jmap_object_sync::Changes<ComponentInfo>;

/// `CalendarEvent` for the shared synchronisation steps.
enum Events {}

impl ObjectKind for Events {
    type Object = CalendarEvent;
    const TYPE: &'static str = "CalendarEvent";
    const NOUN: &'static str = "event";
    const A_NOUN: &'static str = "an event";
    const MEMBERSHIP: &'static str = "calendarIds";

    fn id(event: &CalendarEvent) -> Option<&Id> {
        event.id.as_ref()
    }

    fn membership(event: &CalendarEvent) -> Option<&BTreeMap<Id, bool>> {
        event.calendar_ids.as_ref()
    }

    fn diff(current: &CalendarEvent, edited: &CalendarEvent) -> Map<String, Value> {
        patch::diff(current, edited)
    }

    fn diff_properties(current: &CalendarEvent, edited: &CalendarEvent) -> Map<String, Value> {
        patch::diff_mapped(current, edited)
    }

    fn edits(base: &CalendarEvent, edited: &CalendarEvent) -> Map<String, Value> {
        let mut edits = patch::diff_mapped(base, edited);
        patch::add_joined_organizer(&mut edits, base, edited);
        edits
    }

    fn complete(patch: &mut Map<String, Value>, current: &CalendarEvent, edited: &CalendarEvent) {
        patch::complete(patch, current, edited);
    }

    /// A guest is a unit of its own, named by address, because the server sets
    /// the keys. Each entry of the other keyed maps is a unit under its key.
    fn unit(path: &str, value: &Value, event: &CalendarEvent) -> String {
        patch::conflict_unit(path, value, event)
    }
}

/// Whether one change can tell the meeting guests about the change.
///
/// This is the per-change half of the scheduling rule in
/// `docs/MEETING-SCHEDULING.md`. [`Itip::Suppress`] is the EDS flag
/// `E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE`, which EDS sets when the user
/// chooses not to send an update. It has an effect only while the account
/// switch ([`CalSync::with_server_scheduling`]) is on. While the switch is off,
/// the server never gets the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Itip {
    /// The server sends the messages that the change requires.
    #[default]
    Send,
    /// Ask the server to send nothing for this change.
    ///
    /// A remove of a meeting that this account organises still sends the
    /// CANCEL: see [`CalSync::remove_component_with`]. An edit that removes one
    /// occurrence of such a meeting does the same.
    Suppress,
    /// The change comes from a received iTIP message or an import, not from the user.
    ///
    /// On a create or edit, the server sends at most the user's answer to
    /// another organizer, and only when `reply` is true. See
    /// [`CalSync::save_component_with`]. On a remove, the server never sends
    /// anything: [`CalSync::remove_component_with`] ignores `reply`. Such a
    /// removal comes from a declined invitation, whose answer goes out with a
    /// save first. For a received CANCEL, see [`CalSync::remove_cancelled`].
    Received {
        /// False when EDS set `E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE`.
        reply: bool,
    },
}

/// Whether `icalendar`'s top-level `METHOD` is absent or `PUBLISH`, the iTIP
/// shape of a plain import or backup restore (RFC 5546 1.4) rather than a
/// request, reply or cancellation that asks for a scheduling response.
///
/// An unparseable document is treated as an import too: the safer default
/// when this check cannot tell is never to schedule a reply the user did not
/// ask for.
pub fn is_import(icalendar: &str) -> bool {
    method(icalendar).is_none_or(|method| method.eq_ignore_ascii_case("PUBLISH"))
}

/// Whether `icalendar` is a `CANCEL` that says of each event that it does not take place.
///
/// Without `STATUS:CANCELLED`, a `CANCEL` can only take the user off the guest
/// list (RFC 5546 3.2.5), and the meeting still takes place.
pub fn is_cancellation(icalendar: &str) -> bool {
    if !method(icalendar).is_some_and(|method| method.eq_ignore_ascii_case("CANCEL")) {
        return false;
    }
    let Ok(calendar) = jmap_ical::event::parse_ical(icalendar) else {
        return false;
    };
    let mut events = calendar
        .components
        .iter()
        .filter(|component| component.component_type.as_str() == "VEVENT")
        .peekable();
    events.peek().is_some()
        && events.all(|event| {
            jmap_ical::event::component_entry(event, "STATUS").is_some_and(|entry| {
                jmap_ical::event::entry_text(entry).eq_ignore_ascii_case("CANCELLED")
            })
        })
}

/// The uid that a create of `icalendar` gives to the event, and the title of the event.
pub fn created_name(icalendar: &str) -> Option<(String, String)> {
    let event = ical_to_event_with_iana_zones(icalendar).ok()?;
    let uid = event.uid.or_else(|| event.id.map(|id| id.to_string()))?;
    Some((uid, event.title.unwrap_or_default()))
}

/// The top-level `METHOD` of `icalendar`.
fn method(icalendar: &str) -> Option<String> {
    let calendar = jmap_ical::event::parse_ical(icalendar).ok()?;
    let entry = jmap_ical::event::component_entry(calendar.components.first()?, "METHOD")?;
    Some(jmap_ical::event::entry_text(entry))
}

/// The values that the `X-JMAP-UID` lines of `icalendar` can have, for a fast first search.
///
/// Gives each value as written and without the TEXT escapes of RFC 5545 3.3.11, each also
/// without white space at its ends. The caller confirms a match with a real parser.
pub fn x_jmap_uid_values(icalendar: &str) -> Vec<String> {
    let unfolded = icalendar
        .replace("\r\n ", "")
        .replace("\r\n\t", "")
        .replace("\n ", "")
        .replace("\n\t", "");
    let mut values = Vec::new();
    for line in unfolded.lines() {
        let Some((name, rest)) = line.split_at_checked("X-JMAP-UID".len()) else {
            continue;
        };
        if !name.eq_ignore_ascii_case("X-JMAP-UID") || !rest.starts_with([':', ';']) {
            continue;
        }
        let Some((_, value)) = rest.split_once(':') else {
            continue;
        };
        let value = value.trim_end_matches('\r');
        let plain = unescaped_text(value);
        for found in [value, &plain, value.trim(), plain.trim()] {
            if !values.iter().any(|known| known == found) {
                values.push(found.to_owned());
            }
        }
    }
    values
}

/// `value` without the TEXT escapes of RFC 5545 3.3.11.
pub fn unescaped_text(value: &str) -> String {
    let mut plain = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match (c, chars.clone().next()) {
            ('\\', Some('n' | 'N')) => {
                plain.push('\n');
                chars.next();
            }
            ('\\', Some(next @ ('\\' | ';' | ','))) => {
                plain.push(next);
                chars.next();
            }
            _ => plain.push(c),
        }
    }
    plain
}

/// Returns `error` from a create, edit or delete as an [`Unscheduled`] refusal
/// when the call asked the server to schedule, or as
/// [`SyncError::TooManyParticipants`] when the server refused `participants`
/// over its `maxParticipantsPerEvent` capability. Other errors stay as they are.
///
/// `event` is the event that was sent, if there is one. It gives the guests
/// that the server cannot reach, and the participant count for the limit error.
/// `max_participants` is this account's `maxParticipantsPerEvent` capability
/// (see [`CalSync::max_participants_per_event`]), named in the limit error.
fn refused(
    error: jmap_client::Error,
    schedule: bool,
    event: Option<&CalendarEvent>,
    max_participants: Option<u64>,
) -> SyncError {
    if let Some(too_many) = too_many_participants(&error, event, max_participants) {
        return too_many;
    }
    if !schedule {
        return error.into();
    }
    match &error {
        jmap_client::Error::Set(set)
            if set.error_type == calendar_event_set_error::NO_SUPPORTED_SCHEDULE_METHODS =>
        {
            SyncError::Unscheduled(Unscheduled::Unreachable {
                addresses: event.map(unreachable_addresses).unwrap_or_default(),
            })
        }
        jmap_client::Error::Method(method)
            if method.error_type == jmap_proto::error::method::INVALID_ARGUMENTS =>
        {
            SyncError::Unscheduled(Unscheduled::NotImplemented)
        }
        _ => error.into(),
    }
}

/// Whether `error` is the server's `invalidProperties` refusal of
/// `participants` (draft-ietf-jmap-calendars section 5.9), as a
/// [`SyncError::TooManyParticipants`] naming the count and `max_participants`
/// instead of the raw server error.
fn too_many_participants(
    error: &jmap_client::Error,
    event: Option<&CalendarEvent>,
    max_participants: Option<u64>,
) -> Option<SyncError> {
    let jmap_client::Error::Set(set) = error else {
        return None;
    };
    if set.error_type != jmap_proto::error::set::INVALID_PROPERTIES {
        return None;
    }
    if !set
        .properties
        .iter()
        .flatten()
        .any(|property| property == "participants")
    {
        return None;
    }
    let count = event
        .and_then(|event| event.participants.as_ref())
        .map(|participants| participants.len() as u64)?;
    Some(SyncError::TooManyParticipants {
        count,
        limit: max_participants,
    })
}

/// The calendar addresses of the participants and the organizer of `event` that
/// are not `mailto:`, sorted and without duplicates. A server that delivers
/// only by iMIP cannot reach these guests. A participant that an override adds
/// for one occurrence is not included.
fn unreachable_addresses(event: &CalendarEvent) -> Vec<String> {
    let participants = event
        .participants
        .iter()
        .flatten()
        .filter_map(|(_, participant)| participant.get("calendarAddress").and_then(Value::as_str));
    participants
        .chain(event.organizer_calendar_address.as_deref())
        .filter(|address| {
            !address
                .get(..7)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("mailto:"))
        })
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Whether `after` excludes an occurrence that `before` does not exclude.
fn excludes_occurrences(before: &CalendarEvent, after: &CalendarEvent) -> bool {
    let excluded = |event: &CalendarEvent, key: &str| {
        event
            .recurrence_overrides
            .as_ref()
            .and_then(|overrides| overrides.get(key))
            .and_then(|patch| patch.get("excluded"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    after
        .recurrence_overrides
        .iter()
        .flatten()
        .any(|(key, _)| excluded(after, key) && !excluded(before, key))
}

/// Whether this account is the scheduling origin of the stored `event`.
///
/// The server's `isOrigin` decides when it is present. Otherwise the account is
/// the origin when the event has no organizer or when `own` holds the organizer.
fn organised_here(event: &CalendarEvent, own: &[String]) -> bool {
    event.is_origin.unwrap_or_else(|| {
        event
            .organizer_calendar_address
            .as_deref()
            .is_none_or(|organizer| own.contains(&address_key(organizer)))
    })
}

/// Strips a leading `mailto:` scheme (case-insensitive), for a value that a
/// JSCalendar member such as `sentBy` holds as a bare address (RFC 8984 §4.4.5).
pub fn without_mailto(address: &str) -> &str {
    address
        .split_at_checked("mailto:".len())
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("mailto:"))
        .map_or(address, |(_, rest)| rest)
}

/// The form of a calendar address to compare: lower case, with one spelling of
/// the percent-encoding (RFC 3986 section 6.2.2). Never store it.
///
/// A reserved character such as `%40` stays encoded, so it cannot become a separator.
fn address_key(address: &str) -> String {
    let mut key = String::with_capacity(address.len());
    let mut rest = address.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        let octet = (byte == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .and_then(|digits| u8::from_str_radix(digits, 16).ok())
            .filter(|octet| octet.is_ascii_alphanumeric() || b"-._~".contains(octet));
        if let Some(octet) = octet {
            key.push(octet.to_ascii_lowercase().into());
            rest = &tail[2..];
        } else if byte.is_ascii() {
            key.push(byte.to_ascii_lowercase().into());
        } else {
            key.push_str(&format!("%{byte:02x}"));
        }
    }
    key
}

/// Whether a received `event` is an answer to an organizer that is not this account.
///
/// False when `own` is empty, because the client then cannot identify the origin.
fn answers(event: &CalendarEvent, own: &[String]) -> bool {
    event
        .organizer_calendar_address
        .as_deref()
        .is_some_and(|organizer| !own.is_empty() && !own.contains(&address_key(organizer)))
}

/// The participant of `event` whose `calendarAddress` is one of `own`, with its id.
fn own_participant<'a>(event: &'a CalendarEvent, own: &[String]) -> Option<(&'a str, &'a Value)> {
    event
        .participants
        .iter()
        .flatten()
        .find_map(|(id, participant)| {
            participant
                .get("calendarAddress")
                .and_then(Value::as_str)
                .filter(|address| own.contains(&address_key(address)))
                .map(|_| (id.as_str(), participant))
        })
}

/// Whether the user declined `event`, with each occurrence that has an answer of its own.
fn declined_here(event: &CalendarEvent, own: &[String]) -> bool {
    let Some((id, participant)) = own_participant(event, own) else {
        return false;
    };
    participant
        .get("participationStatus")
        .is_some_and(|status| status == "declined")
        && event
            .recurrence_overrides
            .iter()
            .flatten()
            .filter_map(|(_, entry)| pinned_status(entry.as_object()?, id))
            .all(|status| status == "declined")
}

/// The `participationStatus` of `participant` that the override PatchObject `entry` sets.
fn pinned_status<'a>(entry: &'a Map<String, Value>, participant: &str) -> Option<&'a Value> {
    let whole = format!(
        "participants/{}",
        jmap_proto::text::escape_pointer_segment(participant)
    );
    entry
        .get(&format!("{whole}/participationStatus"))
        .or_else(|| entry.get(&whole)?.get("participationStatus"))
        .or_else(|| {
            entry
                .get("participants")?
                .get(participant)?
                .get("participationStatus")
        })
}

/// What [`CalSync::remove_read`] removes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoveScope {
    /// The event goes out of this calendar only.
    Calendar,
    /// The event goes out of each calendar.
    Everywhere,
    /// As `Calendar`, but only while the user's status is `declined`.
    IfDeclined,
}

/// Sets `participationStatus` of `participant` in the override PatchObject `entry`.
///
/// RFC 8984 4.3.5 forbids a patch path that is the prefix of another path in the
/// same PatchObject. Thus a status inside an existing `participants` or
/// `participants/<id>` value changes there.
fn pin_status(entry: &mut Map<String, Value>, participant: &str, status: Value) {
    let segment = jmap_proto::text::escape_pointer_segment(participant);
    let whole = format!("participants/{segment}");
    if let Some(Value::Object(participants)) = entry.get_mut("participants")
        && let Some(Value::Object(value)) = participants.get_mut(participant)
    {
        value.insert("participationStatus".to_owned(), status);
        return;
    }
    if let Some(Value::Object(value)) = entry.get_mut(&whole) {
        value.insert("participationStatus".to_owned(), status);
        return;
    }
    entry.insert(format!("{whole}/participationStatus"), status);
}

/// Whether the patch entry `key` changes the guests or the organizer, also in an override.
fn names_guests(key: &str, value: &Value) -> bool {
    let guests = |key: &str| {
        key.split('/')
            .any(|segment| segment == "participants" || segment == "organizerCalendarAddress")
    };
    if guests(key) {
        return true;
    }
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| names_guests(key, value)),
        _ => false,
    }
}

/// The property of an occurrence in a [`Base`] that is older than its series.
///
/// The value is `1` if the occurrence showed only its series, so the server has no override
/// for it. Else it is a list of the fields that the occurrence had itself, and of what it
/// changed for each guest. The editor showed the others from the series, before another client
/// changed the series.
pub const SHOWN_OCCURRENCE: &str = "X-JMAP-SHOWN-OCCURRENCE";

/// What [`CalSync::write_update`] does.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Update {
    /// It changes an event of this calendar.
    Edit,
    /// As `Edit`, but it fails if the event is not in this calendar any more.
    EditHere,
    /// As `Edit`, but it adds the event to this calendar again if it is not there any more.
    Return,
    /// As `Return`, but only if the event is in no more than one calendar.
    Move,
    /// It also adds the event to this calendar.
    Join,
}

/// The tries of a save, an answer or a removal. The state covers all events of the account,
/// so each event that another client writes between the read and the write uses one try.
const WRITE_TRIES: u32 = 5;

/// The result of [`CalSync::own_identities`], read from the server at the first use only.
struct OwnIdentities<'a> {
    sync: &'a CalSync,
    read: OnceCell<(Vec<String>, Option<String>)>,
}

impl<'a> OwnIdentities<'a> {
    fn of(sync: &'a CalSync) -> Self {
        Self {
            sync,
            read: OnceCell::new(),
        }
    }

    fn get(&self) -> Result<&(Vec<String>, Option<String>), SyncError> {
        if let Some(read) = self.read.get() {
            return Ok(read);
        }
        let read = self.sync.own_identities()?;
        Ok(self.read.get_or_init(|| read))
    }
}

/// Synchronises one JMAP calendar.
pub struct CalSync {
    client: Client,
    account_id: Id,
    calendar_id: Id,
    server_schedules: bool,
    shown_files: attachments::ShownFiles,
}

impl CalSync {
    pub fn new(client: Client, account_id: Id, calendar_id: Id) -> Self {
        Self {
            client,
            account_id,
            calendar_id,
            server_schedules: false,
            shown_files: attachments::ShownFiles::default(),
        }
    }

    /// Lets the server send the iTIP messages. The calendar backend always turns this on.
    ///
    /// When on, each create, edit and delete sends `sendSchedulingMessages`
    /// (draft-ietf-jmap-calendars §5.9.2), unless the change is
    /// [`Itip::Suppress`]. The server then sends mail to the guests, or to the
    /// organizer when this account is only an attendee. When off (the
    /// default), the server never gets the request.
    ///
    /// The flag is sent also when the event has no participants. Such an event
    /// is not scheduled, so the server has nobody to send to. Thus a delete
    /// does not have to load the event first to examine it.
    pub fn with_server_scheduling(mut self, on: bool) -> Self {
        self.server_schedules = on;
        self
    }

    /// Whether the server is asked to send meeting invitations.
    pub fn server_schedules(&self) -> bool {
        self.server_schedules
    }

    /// Whether this change goes out with `sendSchedulingMessages`.
    fn schedules(&self, itip: Itip) -> bool {
        self.server_schedules && itip == Itip::Send
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn account_id(&self) -> &Id {
        &self.account_id
    }

    pub fn calendar_id(&self) -> &Id {
        &self.calendar_id
    }

    /// The server's `maxParticipantsPerEvent` capability, if advertised
    /// (draft-ietf-jmap-calendars section 5.9).
    fn max_participants_per_event(&self) -> Option<u64> {
        self.client
            .session()
            .calendars_capability()
            .and_then(|capability| capability.max_participants_per_event)
    }

    /// Returns every event in this calendar and the state of that list
    /// (`list_existing_sync`).
    ///
    /// No time range applies. `ECalMetaBackend` keeps a full local cache and
    /// answers range queries from it, so a range here would hide events and not
    /// decrease work.
    ///
    /// The state is from before the query. A later state could hide an event that is
    /// created after the query, because no `get_changes` would report it. An
    /// earlier state only repeats a harmless lookup on the next delta.
    pub fn list_existing(&self) -> Result<(State, Vec<ComponentInfo>), SyncError> {
        self.list_existing_with_earlier(&|_| None)
    }

    /// [`CalSync::list_existing`], with `earlier`, the component that EDS shows now for an id.
    ///
    /// An event that does not parse is not in the list, unless `earlier` has a
    /// component for it: then the list has that component, so EDS keeps it.
    /// The returned tag names the event, so that the next delta asks for it again.
    /// It also names each event with a file that did not download.
    pub fn list_existing_with_earlier(
        &self,
        earlier: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(State, Vec<ComponentInfo>), SyncError> {
        let listing = self.client.event_list(
            &self.account_id,
            CalendarEventQueryFilter::in_calendar(self.calendar_id.clone()),
        )?;
        let (state, ids, response) = (listing.state, listing.ids, listing.objects);
        let mut retry = jmap_object_sync::unparsed::<Events>(&ids, &response);
        let mut events = kept_copies(&retry, earlier);
        for event in &response.list {
            let (info, missing) = self.render_since(event, earlier)?;
            events.push(info);
            retry.extend(missing);
        }
        Ok((SyncTag { state, retry }.to_state(), events))
    }

    /// Returns one event by identifier (`load_component_sync`).
    ///
    /// An event that is only in another calendar is [`SyncError::NotFound`]. Evolution asks
    /// for the id of a moved event here first. If it gets the event, it does not create it
    /// here, and then deletes the original.
    ///
    /// When the server gives no event with `uid` as its id, this loads the event of this calendar
    /// with `uid` as its JSCalendar `uid`. Evolution looks up the event of an
    /// invitation mail by the iCalendar `UID` of the mail. The answer names the
    /// event by its id, and EDS keeps it under that id.
    pub fn load_component(&self, uid: &str) -> Result<ComponentInfo, SyncError> {
        self.load_component_with_earlier(uid, None)
    }

    /// [`CalSync::load_component`], with `earlier`, the component that EDS shows now.
    ///
    /// With `earlier`, the event can also be in another calendar: [`CalSync::get_changes`]
    /// reports an event that moved out as removed.
    pub fn load_component_with_earlier(
        &self,
        uid: &str,
        earlier: Option<&str>,
    ) -> Result<ComponentInfo, SyncError> {
        self.load_component_status(uid, earlier)
            .map(|loaded| loaded.info)
    }

    /// As [`CalSync::load_component_with_earlier`], also reporting whether an
    /// attachment failed to download transiently and should be retried later.
    pub fn load_component_status(
        &self,
        uid: &str,
        earlier: Option<&str>,
    ) -> Result<LoadedComponent, SyncError> {
        tracing::trace!(uid, "load_component_sync");
        let here = |event: CalendarEvent| {
            if earlier.is_some() || transfer::is_in(&event, &self.calendar_id) {
                Ok(event)
            } else {
                Err(SyncError::NotFound(uid.to_owned()))
            }
        };
        let event = match self.fetch(uid).and_then(here) {
            // Stalwart and Cyrus do not name an iCalendar `UID` in `notFound`.
            Err(
                missing @ (SyncError::NotFound(_)
                | SyncError::Client(jmap_client::Error::Protocol(_))),
            ) => {
                let id = self.holding(uid)?.ok_or(missing)?;
                self.fetch(&id)?
            }
            fetched => fetched?,
        };
        self.render_keeping_status(&event, earlier)
    }

    /// Renders the event that a save just wrote, with the `iCalendar` member from `kept`.
    ///
    /// `read` is the event that the request of the save read. Without one, this loads the event.
    /// The save already has the files in `contents`, so this does not download them.
    /// Any attachment link still present on the server whose download fails keeps its copy from
    /// `base_files` while still flagging a transient failure for retry on the next refresh.
    fn load_saved(
        &self,
        uid: &str,
        read: Option<CalendarEvent>,
        kept: Kept<'_>,
        base_files: &[jmap_ical::InlineAttachment],
        mut contents: attachments::FileContents,
    ) -> Result<LoadedComponent, SyncError> {
        let event = match read {
            Some(event) => event,
            None => {
                contents.forget_written();
                self.fetch(uid)?
            }
        };
        let downloaded = attachments::download_attachments_detailed(
            &self.client,
            &self.account_id,
            &event,
            &[],
            &contents,
        )?;
        self.render_downloaded(&event, downloaded, base_files, &contents, kept)
    }

    /// Renders `event` with the files `downloaded` of the series and the files of its occurrences.
    fn render_downloaded(
        &self,
        event: &CalendarEvent,
        downloaded: attachments::DownloadedAttachments,
        base_files: &[jmap_ical::InlineAttachment],
        contents: &attachments::FileContents,
        kept: Kept<'_>,
    ) -> Result<LoadedComponent, SyncError> {
        let from = Some((&self.client, &self.account_id));
        let own = occurrence_files::load(from, event, &downloaded, contents)?;
        self.shown_files.note(event, &downloaded.files, &own.blobs);
        let (series, retry_files) = attachments::keep_failed_from_base(downloaded, base_files);
        let files = EventFiles {
            series,
            occurrences: own.files,
        };
        let info = ComponentInfo::render_with_files(event, &files, kept)?;
        Ok(LoadedComponent {
            info,
            retry_files: retry_files || own.later.is_some(),
            lost_occurrences: Vec::new(),
        })
    }

    /// Renders `event`, with the lines of the component that `earlier` gives for its id.
    ///
    /// The second value is its id if a file did not download and can do so later.
    fn render_since(
        &self,
        event: &CalendarEvent,
        earlier: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(ComponentInfo, Option<Id>), SyncError> {
        let earlier = event.id.as_ref().and_then(|id| earlier(id.as_str()));
        let loaded = self.render_keeping_status(event, earlier.as_deref())?;
        let retry = event.id.clone().filter(|_| loaded.retry_files);
        Ok((loaded.info, retry))
    }

    /// Renders `event`, with the lines and the files that `earlier`, the component in EDS, has.
    fn render_keeping_status(
        &self,
        event: &CalendarEvent,
        earlier: Option<&str>,
    ) -> Result<LoadedComponent, SyncError> {
        let contents = self.shown_files.contents(event, earlier);
        let downloaded = attachments::download_attachments_detailed(
            &self.client,
            &self.account_id,
            event,
            &[],
            &contents,
        )?;
        self.render_downloaded(event, downloaded, &[], &contents, Kept::Earlier(earlier))
    }

    /// Stores an iCalendar object (`save_component_sync`).
    ///
    /// With no `existing_uid`, this is a create, unless this calendar already
    /// holds an event with the same JSCalendar `uid` (then it is an edit of
    /// that event). On a create, the component `UID` is a name that Evolution
    /// made locally, never a JMAP id, so it does not become the id. It goes to
    /// the JSCalendar `uid`, which has the same meaning as an iCalendar `UID`.
    /// Thus the server keeps the identity that iTIP messages already use. With
    /// `existing_uid`, this is an edit: a PatchObject that names only what the
    /// round trip kept (see [`patch`]).
    ///
    /// Only a create can fail because of the component itself, because the
    /// server has no value to use in its place. Thus a recurrence rule that
    /// this mapping cannot state causes [`SyncError::Unsendable`], and the
    /// event is not filed without the rule. See the comment on that check.
    pub fn save_component(
        &self,
        icalendar: &str,
        existing_uid: Option<&str>,
    ) -> Result<ComponentInfo, SyncError> {
        self.save_component_with(icalendar, existing_uid, Itip::Send)
    }

    /// [`CalSync::save_component`], with a value that tells if the guests can
    /// get messages.
    ///
    /// If the server cannot reach a guest, it refuses the full change
    /// (`noSupportedScheduleMethods`, §5.9.2) and stores nothing. That refusal
    /// is the error of this save. Evolution knows that the server sends the
    /// messages, so a save without scheduling would leave the guests without an
    /// invitation.
    ///
    /// [`Itip::Received`] applies stricter rules, because the data comes from
    /// another person. The server schedules only the user's answer to an
    /// organizer that is known not to be this account. The change never sets the
    /// organizer. A change to the guests or the organizer, or a removed date, of a
    /// meeting that this account organises fails with [`SyncError::OwnMeeting`].
    pub fn save_component_with(
        &self,
        icalendar: &str,
        existing_uid: Option<&str>,
        itip: Itip,
    ) -> Result<ComponentInfo, SyncError> {
        self.save_component_since(None, icalendar, existing_uid, itip)
    }

    /// [`CalSync::save_component_with`] for an edit of `base`, the component that the user edited.
    ///
    /// The edit patches only the properties that differ from `base`. Each other
    /// property keeps the value on the server, also when a different client changed it.
    /// A property that both changed follows [`Base::on_conflict`].
    pub fn save_component_since(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        existing_uid: Option<&str>,
        itip: Itip,
    ) -> Result<ComponentInfo, SyncError> {
        self.save_component_since_status(base, icalendar, existing_uid, itip)
            .map(|loaded| loaded.info)
    }

    /// As [`CalSync::save_component_since`], also reporting whether an attachment
    /// failed to download transiently and should be retried on a later refresh.
    pub fn save_component_since_status(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        existing_uid: Option<&str>,
        itip: Itip,
    ) -> Result<LoadedComponent, SyncError> {
        let how = Update::Edit;
        self.save(base, icalendar, existing_uid, itip, how, &mut || ())
    }

    /// The version of the event `uid` that the server had after an update with no answer.
    ///
    /// `sent` has the texts of such updates of `base`, the most recent first. The user edited
    /// the event after them, so this version is the base of the next save. `None` means that
    /// the server shows none of them.
    pub fn version_after(&self, uid: &str, base: &str, sent: &[String]) -> Option<String> {
        if sent.is_empty() {
            return None;
        }
        // The save reads the event again, and reports an error.
        let (current, _) = self.fetch_with_state(uid).ok()?;
        let old = ical_to_event_with_iana_zones(base).ok()?;
        let texts = sent.iter().map(|text| ical_to_event_with_iana_zones(text));
        let current = moved_start::with_days_before(current, &old, texts.flatten());
        let now = ical_to_event_with_iana_zones(&event_to_ical(&current)).ok();
        let none = EventFiles::default();
        let shown = sent.iter().find_map(|text| {
            let mut sent = ical_to_event_with_iana_zones(text).ok()?;
            // The update gave its new reminders these keys.
            new_alerts::name_new_alerts(&mut sent, &old, &current);
            let landed = jmap_object_sync::after_update::<Events>(&old, &current, &sent);
            let event = match &now {
                Some(now) => patch::with_landed_occurrences(landed, &old, now, &sent)?,
                None => landed?,
            };
            let info = ComponentInfo::render_with_files(&event, &none, Kept::Held(&sent)).ok()?;
            Some(info.icalendar)
        });
        // The differences of two events do not name the files.
        let (client, account_id) = (&self.client, &self.account_id);
        let (files, is_changed) =
            attachments::files_after(client, account_id, &current, base, sent, &self.shown_files);
        let text = attachments::with_files(shown.as_deref().unwrap_or(base), &files);
        let contents = self.shown_files.contents(&current, Some(base));
        let (text, is_own_changed) = occurrence_files::with_files_after(
            client, account_id, &current, text, base, sent, &contents,
        );
        (is_changed || is_own_changed || shown.is_some()).then_some(text)
    }

    /// [`CalSync::save_component_since_status`] for a client that waits for the result.
    ///
    /// Fails with [`SyncError::OutOfSync`] if another client took the event `uid` out of this
    /// calendar. Evolution can move the event here from its new calendar. It then changes the
    /// old copy, and after a success it removes the event from the only calendar that has it.
    pub fn save_shown_component_status(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        uid: &str,
        itip: Itip,
    ) -> Result<LoadedComponent, SyncError> {
        let how = Update::EditHere;
        self.save(base, icalendar, Some(uid), itip, how, &mut || ())
    }

    /// [`CalSync::save_component_since_status`] for an event that came back to this calendar
    /// before its deletion here had an answer. The server can have it in another calendar only.
    pub fn save_returned_component_status(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        uid: &str,
        itip: Itip,
    ) -> Result<LoadedComponent, SyncError> {
        let how = Update::Return;
        self.save(base, icalendar, Some(uid), itip, how, &mut || ())
    }

    /// [`CalSync::save_component_since_status`] for an event whose deletion from its only calendar
    /// waits. If the event is in two calendars, the deletion does not destroy it.
    pub fn save_moved_component_status(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        uid: &str,
        itip: Itip,
    ) -> Result<LoadedComponent, SyncError> {
        let how = Update::Move;
        self.save(base, icalendar, Some(uid), itip, how, &mut || ())
    }

    /// [`CalSync::save_component_with`] for a new event whose earlier upload can have
    /// landed with no answer.
    ///
    /// `sent` has the text of that upload. If the event is on the server, only the
    /// difference to `sent` goes there, as an edit. Thus a guest's answer and a
    /// change of a different client stay. `on_conflict` in `sent` decides about a property that
    /// both changed.
    ///
    /// `on_create` runs before the request that creates the event.
    pub fn save_new_component(
        &self,
        sent: Option<Base<'_>>,
        icalendar: &str,
        itip: Itip,
        on_create: &mut dyn FnMut(),
    ) -> Result<ComponentInfo, SyncError> {
        self.save_new_component_status(sent, icalendar, itip, on_create)
            .map(|loaded| loaded.info)
    }

    /// As [`CalSync::save_new_component`], also reporting whether an attachment
    /// failed to download transiently and should be retried on a later refresh.
    pub fn save_new_component_status(
        &self,
        sent: Option<Base<'_>>,
        icalendar: &str,
        itip: Itip,
        on_create: &mut dyn FnMut(),
    ) -> Result<LoadedComponent, SyncError> {
        self.save(sent, icalendar, None, itip, Update::Edit, on_create)
    }

    fn save(
        &self,
        base: Option<Base<'_>>,
        icalendar: &str,
        existing_uid: Option<&str>,
        itip: Itip,
        how: Update,
        on_create: &mut dyn FnMut(),
    ) -> Result<LoadedComponent, SyncError> {
        tracing::trace!(existing_uid, icalendar, "iCalendar text from EDS");
        // An answer about occurrences of a series that this calendar holds, as
        // EDS creates it for an accepted occurrence: only the user's status changes.
        if let (true, None, Itip::Received { reply }) = (base.is_none(), existing_uid, itip) {
            match self.answer_occurrences_with(icalendar, reply) {
                Ok(Some(loaded)) => return Ok(loaded),
                Ok(None) | Err(SyncError::NotFound(_)) => {}
                Err(failure) => return Err(failure),
            }
        }
        let schedule = self.schedules(itip);
        let mut event = match itip {
            // `COUNT` includes the start there (RFC 5545 section 3.3.10).
            Itip::Received { .. } => jmap_ical::ical_to_event_with_iana_zones(icalendar)?,
            Itip::Send | Itip::Suppress => ical_to_event_with_iana_zones(icalendar)?,
        };
        tracing::trace!(event = ?event, "iCalendar text parsed as a CalendarEvent");
        // A create of a meeting that this calendar already holds: the
        // invitation that a guest accepts from their mail. Evolution sends it
        // with the meeting `UID`, which its cache (keyed by JMAP id) does not
        // know. But the server already delivered the meeting here, and it holds
        // a `uid` only once (Stalwart refuses a second copy with
        // `invalidProperties`). Thus this is an edit of that copy. The edit
        // also sends the guest's answer to the organizer.
        let held;
        let existing_uid = match existing_uid {
            Some(uid) => Some(uid),
            None => {
                let named = event.uid.as_deref().or(event.id.as_ref().map(Id::as_str));
                held = match named {
                    Some(named) => self.holding(named)?,
                    None => None,
                };
                held.as_deref()
            }
        };
        let Some(uid) = existing_uid else {
            let schedule = match itip {
                // Schedule only an answer to an organizer that is not this account.
                Itip::Received { reply } => {
                    reply && self.server_schedules && answers(&event, &self.own_addresses()?)
                }
                Itip::Send | Itip::Suppress => schedule,
            };
            let local = event.id.take();
            event.uid = event.uid.take().or_else(|| local.map(|id| id.to_string()));
            event.calendar_ids = Some(BTreeMap::from([(self.calendar_id.clone(), true)]));
            // A recurrence that this mapping cannot state is the only thing
            // that a create refuses fully and does not file without.
            //
            // The zone below is removed and not refused, because a wall-clock
            // time without a zone still shows the appointment that the user
            // typed. A recurrence has no such alternative. An event created
            // without its recurrence is a different event (one occurrence
            // instead of a series), and no message tells the user. To send the
            // rule unchanged is worse, because a server does not have to accept
            // the property. A strict server refuses the full
            // `CalendarEvent/set`. A lenient server stores an `until` that is
            // not an RFC 8984 §4.3.3 LocalDateTime, which [`event_to_ical`]
            // cannot draw. Then Evolution shows one appointment, but the server
            // runs the series, invites its guests and fires its alarms.
            //
            // Thus the save fails and Evolution tells the user. The user can
            // then state the series in a form that maps: a repeat count, not an
            // end date. This is less good than a recurrence that works, but
            // better than a meeting series that occurs only once without a
            // message. The affected rule is `UNTIL` with a `TZID` that the
            // document does not define, or defines in a shape that the zone
            // evaluator of `jmap-ical` does not accept. RFC 5545 §3.3.10
            // requires a UTC instant there, and RFC 8984 §4.3.3 requires a
            // local time in the event zone. Only the document's own `VTIMEZONE`
            // converts between them, if the document has one. See
            // [`maps_recurrence`], [`unsendable_recurrence`] for the
            // message to the user, and [`patch::diff`] for the edit, which does
            // not change the property.
            if let Some(rule) = &event.recurrence_rule
                && !maps_recurrence(&event)
            {
                return Err(SyncError::Unsendable(unsendable_recurrence(
                    rule,
                    event.time_zone.as_deref(),
                )));
            }
            // A zone for which the document gives no JSCalendar spelling. On an
            // edit, the server zone stays (see [`patch`]). On a create, there
            // is no server zone, so the appointment is filed floating. A
            // floating wall-clock time shows correctly for the user who typed
            // it. An event that the server refused shows nothing.
            //
            // This applies only when no spelling exists. A zone that the
            // document *defines*, for example in an Exchange invitation, has
            // the name of an equal IANA zone here. If no IANA zone is equal,
            // the RFC 8984 §1.4.8 custom identifier goes with its §4.7.2
            // `timeZones` entry, but a server for JSCalendar 2.0 refuses it.
            // See [`maps_time_zone`] and `ical_to_event_with_iana_zones`.
            if !maps_time_zone(&event) {
                event.time_zone = None;
                prune_time_zones(&mut event);
            }
            // The document may bring a `CREATED` and a `SEQUENCE` from a user
            // import or another client; there is no server copy yet to defer
            // to, so this create sends them instead of letting the server
            // start the event's history over.
            if let Ok((created, sequence)) = creation_metadata(icalendar) {
                event.created = created;
                event.sequence = sequence;
            }
            patch::override_guests_as_paths(&mut event);
            let uploaded = attachments::upload_for_create_keeping(
                &self.client,
                &self.account_id,
                icalendar,
                &mut event,
            )?;
            let of_occurrences = occurrence_files::upload_for_create(
                &self.client,
                &self.account_id,
                icalendar,
                &mut event,
            )?;
            let account_id = self.account_id().to_string();
            let calendar_id = self.calendar_id().to_string();
            tracing::debug!(account_id, calendar_id, schedule, "creating calendar event");
            let set = SetRequest::new(self.account_id.clone()).create("new", event.clone());
            let request = CalendarEventSetRequest::new(set).send_scheduling_messages(schedule);
            on_create();
            let outcome = self
                .client
                .event_set_and_get(&request)
                .and_then(|(response, read)| Ok((expect_created(&response, "new")?, read)));
            let (stored, read) = match outcome {
                Ok(done) => done,
                Err(error) => {
                    tracing::warn!(
                        account_id,
                        calendar_id,
                        %error,
                        "calendar event create failed"
                    );
                    return Err(refused(
                        error,
                        schedule,
                        Some(&event),
                        self.max_participants_per_event(),
                    ));
                }
            };
            // RFC 8620 §5.3 requires the server to report only the properties
            // that it set itself, so `stored` can contain only `id` (a real
            // deployment does this, see `tests/terse_create.rs`). Thus render
            // from a read, not from `stored`, so that EDS gets what the
            // server filed, not only what the server echoed. If that read
            // fails, the event is already on the server, so return the sent
            // event with its server id rather than reporting a failure.
            let id = stored
                .id
                .as_ref()
                .ok_or_else(|| {
                    SyncError::protocol("CalendarEvent/set created an event without an id")
                })?
                .to_string();
            let mut contents = attachments::contents_of(&uploaded);
            contents.add_blobs(of_occurrences.clone());
            return match self.load_saved(&id, read, Kept::Held(&event), &[], contents) {
                Ok(loaded) => Ok(loaded),
                Err(error) => {
                    tracing::warn!(
                        account_id,
                        calendar_id,
                        id,
                        %error,
                        "reading back created calendar event failed; rendering sent event"
                    );
                    // The files come from the text of the user.
                    let info = render_created_event(event, stored, &uploaded, &of_occurrences)?;
                    Ok(LoadedComponent {
                        info,
                        retry_files: false,
                        lost_occurrences: Vec::new(),
                    })
                }
            };
        };

        self.write_update(uid, base, icalendar, itip, schedule, how, WRITE_TRIES)
    }

    /// Adds the event `id` of another calendar to this one, with the text that the user moved.
    ///
    /// See [`CalSync::transfer`]. The event stays in the other calendar. `base` is the version
    /// that the user moved, if it is known.
    pub fn save_joined_component_status(
        &self,
        base: Option<Base<'_>>,
        id: &str,
        icalendar: &str,
        itip: Itip,
    ) -> Result<LoadedComponent, SyncError> {
        let schedule = self.schedules(itip);
        self.write_update(
            id,
            base,
            icalendar,
            itip,
            schedule,
            Update::Join,
            WRITE_TRIES,
        )
    }

    /// Computes and sends the update for `uid`, guarded by `ifInState`.
    ///
    /// An event both the user and another client changed inside the same
    /// round trip is a real conflict that the state read at [`Self::fetch`]
    /// alone cannot see (A2-2 of the race/TOCTOU audit): the patch, the
    /// `Itip::Received` organizer check and the conflict check it runs are
    /// only as fresh as that one read. `ifInState` turns a change that landed
    /// in that window into a `stateMismatch` instead of a silent overwrite.
    /// On a mismatch this refetches and recomputes the patch, up to `tries`
    /// times in all: a conflict that was invisible at the first read is real
    /// against the fresh copy, and `on_conflict` decides it as it would have
    /// from the start.
    #[allow(clippy::too_many_arguments)]
    fn write_update(
        &self,
        uid: &str,
        base: Option<Base<'_>>,
        icalendar: &str,
        itip: Itip,
        default_schedule: bool,
        how: Update,
        tries: u32,
    ) -> Result<LoadedComponent, SyncError> {
        let (held, state) = self.fetch_with_state(uid)?;
        if how == Update::EditHere && !transfer::is_in(&held, &self.calendar_id) {
            tracing::debug!(uid, "the event is not in this calendar any more");
            return Err(SyncError::OutOfSync(uid.to_owned()));
        }
        let identities = OwnIdentities::of(self);
        // A zone that the text defines itself gets the name on the server, if that zone is equal.
        let read = |text| ical_to_event_preferring_zones(text, Some(&held));
        // With no base, the lines on the server are unknown.
        let kept_from = base.and_then(|base| read(base.icalendar).ok());
        // EDS saves the series first, with the changed days as the cache has them.
        let answered = match itip {
            Itip::Received { .. } if answer::has_series_and_days(icalendar) => {
                let own = &identities.get()?.0;
                answer::on_days_of_new_answer(icalendar, kept_from.as_ref(), &held, own)
            }
            _ => None,
        };
        let icalendar = answered.as_deref().unwrap_or(icalendar);
        let mut event = match itip {
            Itip::Received { .. } => {
                jmap_ical::ical_to_event_preferring_zones(icalendar, Some(&held))?
            }
            Itip::Send | Itip::Suppress => read(icalendar)?,
        };
        // Until the patch is complete, the ids name the days as the user saw them.
        let edited_from = kept_from
            .as_ref()
            .filter(|_| !matches!(itip, Itip::Received { .. }));
        let shown_days = edited_from.and_then(|was| moved_start::with_shown_days(&held, was));
        let current = shown_days.as_ref().unwrap_or(&held);
        if let Some(earlier) = &kept_from
            && !matches!(itip, Itip::Received { .. })
        {
            new_alerts::name_new_alerts(&mut event, earlier, current);
        }
        let new_zone = edited_from.map(|was| DaysInNewZone::of(was, &event));
        let new_zone = new_zone.unwrap_or_default();
        if let Some(was) = edited_from {
            new_zone.drop_old_times(&mut event, was);
        }
        let event = &event;
        let whole = match (how, &kept_from) {
            (Update::Edit | Update::EditHere | Update::Return | Update::Move, _) => None,
            (Update::Join, Some(moved_from)) => transfer::with_occurrences_of(moved_from, event),
            (Update::Join, None) => ical_to_event_with_iana_zones(&event_to_ical(current))
                .ok()
                .and_then(|shown| transfer::with_occurrences_of(&shown, event)),
        };
        let event = whole.as_ref().unwrap_or(event);
        let mut restated =
            patch::with_restated_length(event, icalendar, [kept_from.as_ref(), Some(current)])
                .unwrap_or_else(|| event.clone());
        // A received message states each occurrence in full, so there an old value is meant.
        let kept_occurrences = if !matches!(itip, Itip::Received { .. })
            && event.recurrence_overrides.is_some()
        {
            let shown = ical_to_event_with_iana_zones(&event_to_ical(current)).ok();
            if let Some(earlier) = kept_from.as_ref().or(shown.as_ref()) {
                let own_fields = base.map_or_else(BTreeMap::new, |base| own_fields(base.icalendar));
                let earlier_there = new_zone.rename_in(earlier, event);
                let shown_there = shown
                    .as_ref()
                    .and_then(|shown| new_zone.rename_in(shown, event));
                let kept = patch::keep_unedited_occurrences(
                    &mut restated,
                    event,
                    icalendar,
                    earlier_there.as_ref().unwrap_or(earlier),
                    shown_there.as_ref().or(shown.as_ref()),
                    &new_zone.rename(own_fields),
                    base.map(|base| base.on_conflict).unwrap_or_default(),
                );
                if let (Some(was), Some(now)) = (&earlier_there, &shown_there) {
                    new_zone.keep_newer(&mut restated, [was, now]);
                }
                kept
            } else {
                patch::KeptOccurrences::default()
            }
        } else {
            patch::KeptOccurrences::default()
        };
        if kept_occurrences.refused {
            return Err(SyncError::OutOfSync(uid.to_owned()));
        }
        // A received message can bring an occurrence back.
        if let Some(earlier) = &kept_from
            && !matches!(itip, Itip::Received { .. })
        {
            patch::keep_deleted_occurrences(&mut restated, earlier, current);
        }
        // The editor writes the end again. Another client can have changed the rule since then.
        if let Some(was) = edited_from
            && was.recurrence_rule != current.recurrence_rule
            && shown_end::keeps_rule(was, &restated)
        {
            restated.recurrence_rule = was.recurrence_rule.clone();
        }
        let event = &restated;
        let lines_now = self.lines_after_save(uid, base, kept_from.as_ref(), event)?;
        let kept = match (&lines_now, &kept_from) {
            (Some((lines, _)), _) => Kept::Held(lines),
            (None, Some(base)) => Kept::Held(base),
            (None, None) => Kept::Earlier(None),
        };
        let mut patch = match base {
            Some(base) => jmap_object_sync::patch_since::<Events>(
                read(base.icalendar),
                base.on_conflict,
                current,
                event,
                &kept_occurrences.joined,
                uid,
            )
            .map_err(|_| SyncError::OutOfSync(uid.to_owned()))?,
            None => patch::diff(current, event),
        };
        let shown = kept_from
            .clone()
            .or_else(|| ical_to_event_with_iana_zones(&event_to_ical(current)).ok());
        if let (Some(base), Some(was)) = (&base, &kept_from)
            && !matches!(itip, Itip::Received { .. })
        {
            let on_server = ical_to_event_with_iana_zones(&event_to_ical(current)).ok();
            patch::drop_unseen_deletions_of_single_event(&mut patch, current, was, event);
            let events = [was, event, on_server.as_ref().unwrap_or(current)];
            let last = last_counted_start(icalendar);
            let (last, how) = (last.as_deref(), base.on_conflict);
            if !patch::drop_unseen_after_end(&mut patch, current, events, last, how) {
                return Err(SyncError::OutOfSync(uid.to_owned()));
            }
        }
        if matches!(itip, Itip::Received { .. }) {
            // A received message does not replace the answers that an occurrence has.
            patch::apply_received_occurrences(&mut patch, current, shown.as_ref(), event);
            if let Some(was) = &kept_from
                && answer::has_days_with_guests(current)
            {
                let own = &identities.get()?.0;
                answer::pin_new_answers(&mut patch, current, [was, event], own);
            }
        } else {
            patch::propagate_new_series_guests(
                &mut patch,
                current,
                &kept_occurrences.edited_guests,
            );
            if base.is_none() {
                // With no base, "no answer yet" in the text can be older than the answer of the guest.
                patch::keep_given_answers(&mut patch);
            }
        }
        if let Some(base) = &kept_from {
            patch::keep_length_with_all_day_flag(&mut patch, current, base, event);
        }
        patch::name_zones_of_starts(&mut patch, current, shown.as_ref(), event);
        if let Some((_, Some(member))) = &lines_now {
            patch.insert(ICALENDAR_MEMBER.to_owned(), member.clone());
        }
        let mut files = attachments::patch_attachments_with_downloaded(
            &self.client,
            &self.account_id,
            uid,
            current,
            base,
            icalendar,
            matches!(itip, Itip::Received { .. }),
            &self.shown_files,
            &mut patch,
        )?;
        let shown_contents = self
            .shown_files
            .contents(current, base.map(|base| base.icalendar));
        let of_occurrences = occurrence_files::patch_files(
            &self.client,
            &self.account_id,
            uid,
            current,
            base,
            icalendar,
            matches!(itip, Itip::Received { .. }),
            &shown_contents,
            &mut patch,
        )?;
        files.contents.add_blobs(of_occurrences);
        files.contents.add_blobs(shown_contents.clone());
        if patch::changes_a_participation_status(&patch) {
            let (own, acting) = identities.get()?;
            if let Some(acting) = acting {
                patch::mark_delegated_answers(&mut patch, current, own, acting);
            }
        }
        let calendars = current.calendar_ids.iter().flatten();
        let joins = match how {
            Update::Edit | Update::EditHere => false,
            Update::Join | Update::Return => true,
            Update::Move => calendars.filter(|(_, held)| **held).count() < 2,
        };
        if joins {
            self.join_calendar(&mut patch, current);
        }
        let schedule = match itip {
            Itip::Received { reply } => {
                let organised = match current.is_origin {
                    Some(origin) => origin,
                    None => organised_here(current, &identities.get()?.0),
                };
                if organised {
                    // A removed date is also a change for each guest.
                    if excludes_occurrences(current, event)
                        || patch.iter().any(|(key, value)| names_guests(key, value))
                    {
                        return Err(SyncError::OwnMeeting);
                    }
                    false
                } else {
                    // Received data never changes the organizer.
                    patch.remove("organizerCalendarAddress");
                    reply && self.server_schedules && !identities.get()?.0.is_empty()
                }
            }
            // Evolution deletes one occurrence as an edit with the flag, also
            // after "Delete and Send Notice". RFC 5546 3.2.5 requires the CANCEL.
            Itip::Suppress if self.server_schedules && excludes_occurrences(current, event) => {
                self.organises_event(current)?
            }
            Itip::Send | Itip::Suppress => default_schedule,
        };
        let lost_occurrences = kept_occurrences.titles_of_lost(&patch);
        if let Some(was) = edited_from {
            let texts = base.map(|base| [base.icalendar, icalendar]);
            let edit = [was, event];
            moved_start::move_days_with_start(&mut patch, &held, shown_days.as_ref(), edit, texts);
        }
        let current = held;
        let with_lost = |loaded| LoadedComponent {
            lost_occurrences,
            ..loaded
        };
        if patch.is_empty() {
            let downloaded = files.unchanged.unwrap_or_default();
            let loaded =
                self.render_downloaded(&current, downloaded, &files.base, &shown_contents, kept);
            return loaded.map(with_lost);
        }
        let account_id = self.account_id().to_string();
        let calendar_id = self.calendar_id().to_string();
        tracing::debug!(
            account_id,
            calendar_id,
            uid,
            schedule,
            "updating calendar event"
        );
        let update = |patch, state, schedule| {
            let mut set = SetRequest::<CalendarEvent>::new(self.account_id.clone())
                .update(Id::from(uid), patch);
            set.if_in_state = state;
            let mut request = CalendarEventSetRequest::new(set);
            if schedule {
                request = request.send_scheduling_messages(true);
            }
            let (response, read) = self.client.event_set_and_get(&request)?;
            expect_updated(&response, &Id::from(uid)).map(|()| (read, response.new_state))
        };
        let sent = Value::Object(patch.clone());
        let outcome = update(sent, Some(state), schedule).and_then(|(read, state)| {
            let after = read.as_ref();
            match after.and_then(|after| unstored::repeated(&current, &patch, after)) {
                Some(again) => {
                    tracing::debug!(uid, "the server did not store a change of an occurrence");
                    // The guests have the message of the first update.
                    update(again, state, false).map(|(read, _)| read)
                }
                None => Ok(read),
            }
        });
        match outcome {
            Ok(read) => {
                let mut contents = files.contents;
                if let Some(unchanged) = files.unchanged {
                    contents.add_downloaded(unchanged, &current);
                }
                self.load_saved(uid, read, kept, &files.base, contents)
                    .map(with_lost)
            }
            Err(error) if tries > 1 && error.is_state_mismatch() => {
                self.write_update(uid, base, icalendar, itip, default_schedule, how, tries - 1)
            }
            Err(error) => {
                tracing::warn!(
                    account_id,
                    calendar_id,
                    uid,
                    %error,
                    "calendar event update failed"
                );
                Err(refused(
                    error,
                    schedule,
                    Some(event),
                    self.max_participants_per_event(),
                ))
            }
        }
    }

    /// The server's `COMMENT` and `X-` lines after the save, and the `iCalendar` member to send,
    /// when the user changed the shown lines.
    ///
    /// The event holds only the member. Lines that the server changed since `base` follow
    /// `on_conflict`. Entries that Evolution does not show stay.
    fn lines_after_save(
        &self,
        uid: &str,
        base: Option<Base<'_>>,
        shown: Option<&CalendarEvent>,
        event: &CalendarEvent,
    ) -> Result<Option<(CalendarEvent, Option<Value>)>, SyncError> {
        let (Some(base), Some(shown)) = (base, shown) else {
            return Ok(None);
        };
        let shown = patch::drawn_lines(shown.extra.get(ICALENDAR_MEMBER));
        let edited = event.extra.get(ICALENDAR_MEMBER);
        let edited_lines = patch::drawn_lines(edited);
        if edited_lines == shown {
            return Ok(None);
        }
        let held = self
            .client
            .event_icalendar_member(&self.account_id, &Id::from(uid))?;
        let held_lines = patch::drawn_lines(held.as_ref());
        let (member, send) = if held_lines == edited_lines {
            (held.unwrap_or(Value::Null), false)
        } else if held_lines == shown || base.on_conflict == OnConflict::KeepLocal {
            (patch::member_with_lines(held.as_ref(), edited), true)
        } else if base.on_conflict == OnConflict::KeepServer {
            (held.unwrap_or(Value::Null), false)
        } else {
            return Err(SyncError::OutOfSync(uid.to_owned()));
        };
        let to_send = send.then(|| member.clone());
        let mut lines = CalendarEvent::default();
        if !member.is_null() {
            lines.extra.insert(ICALENDAR_MEMBER.to_owned(), member);
        }
        Ok(Some((lines, to_send)))
    }

    /// Sends the user's answer to occurrences of a series that a different account organises.
    ///
    /// `icalendar` holds only occurrences, as an iTIP REQUEST about one occurrence
    /// (RFC 5546 2.1.4). [`CalSync::save_component_with`] reads such a document as the
    /// full series, so the answer would apply to each occurrence. Here only the user's
    /// participation status goes into the series' override of each occurrence.
    ///
    /// Returns `Ok(None)` when `icalendar` holds a series. Fails with
    /// [`SyncError::NotFound`] when this calendar holds no series with the `UID`, and
    /// with [`SyncError::OwnMeeting`] when this account organises the series.
    pub fn answer_occurrences(&self, icalendar: &str) -> Result<Option<ComponentInfo>, SyncError> {
        self.answer_occurrences_with(icalendar, true)
            .map(|loaded| loaded.map(|loaded| loaded.info))
    }

    /// [`CalSync::answer_occurrences`]; the server sends the answer only if `reply`.
    fn answer_occurrences_with(
        &self,
        icalendar: &str,
        reply: bool,
    ) -> Result<Option<LoadedComponent>, SyncError> {
        let occurrences = read_occurrences(icalendar)?;
        let Some((_, first)) = occurrences.first() else {
            return Ok(None);
        };
        let named = first
            .uid
            .clone()
            .or_else(|| first.id.as_ref().map(Id::to_string))
            .unwrap_or_default();
        let id = self
            .holding(&named)?
            .ok_or_else(|| SyncError::NotFound(named.clone()))?;
        self.write_answers(&id, icalendar, &occurrences, reply, WRITE_TRIES)
            .map(Some)
    }

    /// Gives the changed days in `message` the user's answer to their series.
    ///
    /// `shown` has the texts that the calendar shows for the series and its changed days. A day
    /// for which the user has a different answer keeps it, also if only the server has that
    /// answer. `None` means "no change".
    pub fn answer_changed_days(
        &self,
        message: &str,
        shown: &[String],
    ) -> Result<Option<String>, SyncError> {
        if !has_changed_days(message) {
            return Ok(None);
        }
        let own = self.own_addresses()?;
        let answered = answer::on_changed_days(message, shown, &own);
        let Some(id) = shown.first().and_then(|text| answer::uid_of(text)) else {
            return Ok(answered);
        };
        match self.fetch_with_state(&id) {
            Ok((held, _)) => Ok(answer::on_changed_days(
                message,
                &answer::texts_of(&held),
                &own,
            )),
            // The save tells the user about it.
            Err(SyncError::NotFound(_)) => Ok(answered),
            Err(failure) => Err(failure),
        }
    }

    /// Sends the user's answer in `icalendar` to the organizer of an event that the server has.
    ///
    /// The `UID` in `icalendar` is the id of the event if the event is `cached`. Only the status
    /// of the user goes to the server, because the other values can be older than those on the
    /// server. The answer also counts for each day that the user left open.
    ///
    /// Returns the id of the event. `None` means that the server does not have the event, or
    /// that the user is not one of its guests.
    pub fn answer_known(&self, icalendar: &str, cached: bool) -> Result<Option<String>, SyncError> {
        let event = moved_days::series_lines(icalendar).unwrap_or_default();
        let uid = event.iter().find_map(|line| line.strip_prefix("UID:"));
        let uid = uid.unwrap_or_default().trim_end();
        let id = if cached {
            Some(uid.to_owned())
        } else {
            self.holding(uid)?
        };
        let Some(id) = id.as_deref() else {
            return Ok(None);
        };
        let answer = later_part::event_of(&event).unwrap_or_default();
        let own = self.own_addresses()?;
        let mut tries = WRITE_TRIES;
        loop {
            let (current, state) = self.fetch_with_state(id)?;
            if organised_here(&current, &own) {
                return Err(SyncError::OwnMeeting);
            }
            let (Some(status), Some((participant, _))) = (
                answer::status_of(&answer, &own),
                own_participant(&current, &own),
            ) else {
                return Ok(None);
            };
            let segment = jmap_proto::text::escape_pointer_segment(participant);
            let path = format!("participants/{segment}/participationStatus");
            let mut patch = Map::new();
            if answer::status_of(&current, &own) != Some(status) {
                patch.insert(path, Value::from(status));
            }
            answer::pin_on_open_days(&mut patch, &current, &answer, &own);
            if patch.is_empty() {
                return Ok(Some(id.to_owned()));
            }
            let schedule = self.server_schedules;
            tracing::debug!(id, schedule, status, "answering a calendar event");
            let set = SetRequest::<CalendarEvent>::new(self.account_id.clone())
                .update(Id::from(id), Value::Object(patch))
                .if_in_state(state);
            let mut request = CalendarEventSetRequest::new(set);
            if schedule {
                request = request.send_scheduling_messages(true);
            }
            let outcome = self
                .client
                .event_set_and_get(&request)
                .and_then(|(response, _)| expect_updated(&response, &Id::from(id)));
            match outcome {
                Ok(_) => return Ok(Some(id.to_owned())),
                Err(error) if tries > 1 && error.is_state_mismatch() => tries -= 1,
                Err(error) => return Err(refused(error, schedule, None, None)),
            }
        }
    }

    /// Pins the user's status from each of `occurrences` in the overrides of event `id`.
    fn write_answers(
        &self,
        id: &str,
        icalendar: &str,
        occurrences: &[(String, CalendarEvent)],
        reply: bool,
        tries: u32,
    ) -> Result<LoadedComponent, SyncError> {
        let (current, state) = self.fetch_with_state(id)?;
        let own = self.own_addresses()?;
        if organised_here(&current, &own) {
            return Err(SyncError::OwnMeeting);
        }
        let mut answers = Map::new();
        for (key, occurrence) in occurrences {
            let Some(status) = own_participant(occurrence, &own)
                .and_then(|(_, value)| value.get("participationStatus").cloned())
            else {
                continue;
            };
            let key = answer::key_in_series(key, icalendar, &current);
            let stored = current
                .recurrence_overrides
                .as_ref()
                .and_then(|overrides| overrides.get(&key))
                .and_then(Value::as_object);
            let mut entry = stored.cloned().unwrap_or_default();
            let participant = answer::participant_in(&entry, &current, &own);
            let Some(participant) = participant.map(str::to_owned) else {
                continue;
            };
            pin_status(&mut entry, &participant, status);
            // The answer is on the server: a second write could send it a second time.
            if stored == Some(&entry) {
                continue;
            }
            answers.insert(key, Value::Object(entry));
        }
        if answers.is_empty() {
            return self.render_keeping_status(&current, None);
        }
        // RFC 8620 section 5.3: the parent of a patch path must exist.
        let patch: Map<String, Value> = if current.recurrence_overrides.is_some() {
            answers
                .into_iter()
                .map(|(key, entry)| {
                    let segment = jmap_proto::text::escape_pointer_segment(&key);
                    (format!("recurrenceOverrides/{segment}"), entry)
                })
                .collect()
        } else {
            Map::from_iter([("recurrenceOverrides".to_owned(), Value::Object(answers))])
        };
        let schedule = reply && self.server_schedules && !own.is_empty();
        tracing::debug!(id, schedule, "answering occurrences of a calendar event");
        let set = SetRequest::<CalendarEvent>::new(self.account_id.clone())
            .update(Id::from(id), Value::Object(patch))
            .if_in_state(state);
        let mut request = CalendarEventSetRequest::new(set);
        if schedule {
            request = request.send_scheduling_messages(true);
        }
        let outcome = self
            .client
            .event_set_and_get(&request)
            .and_then(|(response, read)| expect_updated(&response, &Id::from(id)).map(|()| read));
        match outcome {
            Ok(read) => self.load_saved(id, read, Kept::Earlier(None), &[], Default::default()),
            Err(error) if tries > 1 && error.is_state_mismatch() => {
                self.write_answers(id, icalendar, occurrences, reply, tries - 1)
            }
            Err(error) => Err(refused(error, schedule, None, None)),
        }
    }

    /// The calendar addresses of this account's participant identities, as [`address_key`]s.
    fn own_addresses(&self) -> Result<Vec<String>, SyncError> {
        Ok(self.own_identities()?.0)
    }

    /// The [`address_key`]s of this account's own addresses, and the address of the identity
    /// to state as `sentBy` when a save on this account answers for a guest
    /// whose address is not among them: the default identity's, or the first
    /// identity's if none is default.
    fn own_identities(&self) -> Result<(Vec<String>, Option<String>), SyncError> {
        let identities = self.client.participant_identities(&self.account_id)?;
        let own = identities
            .iter()
            .flat_map(|identity| {
                let send_to = identity.send_to.iter().flat_map(|map| map.values());
                identity.calendar_address.iter().chain(send_to)
            })
            .map(|address| address_key(address))
            .collect();
        let address_of = |identity: &ParticipantIdentity| {
            identity
                .calendar_address
                .as_deref()
                .or_else(|| {
                    identity
                        .send_to
                        .as_ref()?
                        .values()
                        .next()
                        .map(String::as_str)
                })
                .map(|address| without_mailto(address).to_owned())
        };
        let acting = identities
            .iter()
            .find(|identity| identity.is_default == Some(true))
            .and_then(address_of)
            .or_else(|| identities.iter().find_map(address_of));
        Ok((own, acting))
    }

    /// Whether the event with the server id `id` is in this calendar.
    pub fn has_event(&self, id: &str) -> Result<bool, SyncError> {
        let event = self.fetch_calendars(id)?;
        Ok(event.is_some_and(|(event, _)| transfer::is_in(&event, &self.calendar_id)))
    }

    /// The JMAP id of the event in this calendar whose JSCalendar `uid` is
    /// `uid`, if such an event exists.
    ///
    /// Only this calendar: this calendar does not edit an event in a different
    /// calendar. Thus the create continues, and the server decides.
    /// A `uid` that two events have names neither of them, so the create also continues.
    pub fn holding(&self, uid: &str) -> Result<Option<String>, SyncError> {
        let filter = CalendarEventQueryFilter::in_calendar(self.calendar_id.clone()).uid(uid);
        let ids = self.client.event_query(&self.account_id, filter)?.ids;
        Ok(match ids.as_slice() {
            [id] => Some(id.to_string()),
            _ => None,
        })
    }

    /// Destroys an event (`remove_component_sync`).
    pub fn remove_component(&self, uid: &str) -> Result<(), SyncError> {
        self.remove_component_with(uid, Itip::Send)
    }

    /// [`CalSync::remove_component`], with a value that tells if the guests can
    /// get messages.
    ///
    /// [`Itip::Suppress`] stops only the answer of a guest. Evolution sets it on
    /// each delete by the organizer, also after "Delete and Send Notice", and
    /// sends no CANCEL itself. RFC 5546 3.2.5 requires the CANCEL, and the EDS
    /// CalDAV backend also sends it (`Schedule-Reply`, RFC 6638 8.1, is for guests).
    pub fn remove_component_with(&self, uid: &str, itip: Itip) -> Result<(), SyncError> {
        self.remove_read(uid, itip, RemoveScope::Calendar, WRITE_TRIES)
    }

    /// Destroys a declined invitation that an earlier try left on the server.
    ///
    /// The event stays if the user's status is not `declined` now: the user, or
    /// another client, answered again.
    pub fn remove_declined(&self, uid: &str) -> Result<(), SyncError> {
        let itip = Itip::Received { reply: false };
        self.remove_read(uid, itip, RemoveScope::IfDeclined, WRITE_TRIES)
    }

    /// Destroys an event that its organizer cancelled, also when another
    /// calendar holds it: the meeting does not take place.
    ///
    /// If the server refuses that, because the user may not change the other
    /// calendar, the event goes out of this calendar only.
    pub fn remove_cancelled(&self, uid: &str) -> Result<(), SyncError> {
        let itip = Itip::Received { reply: false };
        match self.remove_read(uid, itip, RemoveScope::Everywhere, WRITE_TRIES) {
            Err(SyncError::Client(jmap_client::Error::Set(refusal)))
                if refusal.error_type == jmap_proto::error::set::FORBIDDEN =>
            {
                self.remove_component_with(uid, itip)
            }
            result => result,
        }
    }

    /// One try of [`CalSync::remove_component_with`]: read the event, then destroy it
    /// with `ifInState` of the read (RFC 8620 5.3). On `stateMismatch` with `tries` left, read again.
    ///
    /// The condition keeps an event that another client adds to a second calendar after the read.
    /// `scope` tells from which calendars the event goes.
    fn remove_read(
        &self,
        uid: &str,
        itip: Itip,
        scope: RemoveScope,
        tries: u32,
    ) -> Result<(), SyncError> {
        let received = matches!(itip, Itip::Received { .. });
        // A failed read stops the delete: a different calendar can also hold the event.
        let read = if received || (itip == Itip::Suppress && self.server_schedules) {
            match self.fetch_with_state(uid) {
                Err(SyncError::NotFound(_)) if !received => None,
                read => Some(read?),
            }
        } else {
            self.fetch_calendars(uid)?
        };
        let schedule = match itip {
            Itip::Suppress if self.server_schedules => match &read {
                Some((event, _)) => self.organises_event(event)?,
                None => false,
            },
            // A received CANCEL (RFC 5546 has no answer to it) or a declined
            // invitation, whose answer the calendar backend sent before.
            Itip::Received { .. } => {
                let own = self.own_addresses()?;
                if read
                    .as_ref()
                    .is_some_and(|(event, _)| organised_here(event, &own))
                {
                    return Err(SyncError::OwnMeeting);
                }
                if scope == RemoveScope::IfDeclined
                    && let Some((event, _)) = &read
                    && !declined_here(event, &own)
                {
                    tracing::debug!(uid, "the invitation is not declined any more, so it stays");
                    return Ok(());
                }
                false
            }
            Itip::Send | Itip::Suppress => self.schedules(itip),
        };
        let account_id = self.account_id().to_string();
        let calendar_id = self.calendar_id().to_string();
        tracing::debug!(
            account_id,
            calendar_id,
            uid,
            schedule,
            "removing calendar event"
        );
        let mut set =
            SetRequest::<CalendarEvent>::new(self.account_id.clone()).destroy(Id::from(uid));
        if let Some((event, state)) = read {
            if scope != RemoveScope::Everywhere
                && let Some(left) = self.leave_other_calendars(uid, &event)
            {
                return left;
            }
            set = set.if_in_state(state);
        }
        let outcome = self
            .client
            .event_set_with_scheduling(&set, schedule)
            .and_then(|response| expect_destroyed(&response, &Id::from(uid)));
        match outcome {
            Ok(()) => Ok(()),
            // Another client changed an event after the read: it can be in a second calendar now.
            Err(error) if tries > 1 && error.is_state_mismatch() => {
                self.remove_read(uid, itip, scope, tries - 1)
            }
            // RFC 8620 5.3: the event is gone already, as the user wanted. A
            // local iCalendar UID of an event that the server holds stays an error.
            Err(jmap_client::Error::Set(refusal))
                if refusal.error_type == jmap_proto::error::set::NOT_FOUND
                    && matches!(self.holding(uid), Ok(None)) =>
            {
                tracing::debug!(
                    account_id,
                    calendar_id,
                    uid,
                    "calendar event was gone already"
                );
                Ok(())
            }
            Err(error) => {
                tracing::warn!(
                    account_id,
                    calendar_id,
                    uid,
                    %error,
                    "calendar event destroy failed"
                );
                Err(refused(error, schedule, None, None))
            }
        }
    }

    /// Takes the event `uid` out of this calendar only, when another calendar
    /// also holds it. `None` when no other calendar holds it in `event`, the read
    /// of the caller: then the caller destroys the event.
    fn leave_other_calendars(
        &self,
        uid: &str,
        event: &CalendarEvent,
    ) -> Option<Result<(), SyncError>> {
        match self.leave_calendar_of(uid, event)? {
            // Another client took the event out of the other calendar after
            // the read, so the patch left it in no calendar. Read again.
            Err(SyncError::Client(jmap_client::Error::Set(refusal)))
                if refusal.error_type == jmap_proto::error::set::INVALID_PROPERTIES =>
            {
                match self.fetch(uid) {
                    Ok(event) => self.leave_calendar_of(uid, &event),
                    Err(SyncError::NotFound(_)) => None,
                    // The other calendar can still hold the event: keep the refusal.
                    Err(_) => Some(Err(SyncError::Client(jmap_client::Error::Set(refusal)))),
                }
            }
            result => Some(result),
        }
    }

    /// One patch of [`CalSync::leave_other_calendars`], from the read `event`.
    fn leave_calendar_of(&self, uid: &str, event: &CalendarEvent) -> Option<Result<(), SyncError>> {
        let calendar_ids = event.calendar_ids.as_ref()?;
        if !calendar_ids
            .iter()
            .any(|(id, &held)| held && *id != self.calendar_id)
        {
            return None;
        }
        // Another client moved the event: it is not in this calendar now.
        if calendar_ids.get(&self.calendar_id) != Some(&true) {
            return Some(Ok(()));
        }
        let patch = serde_json::json!({ format!("calendarIds/{}", self.calendar_id): null });
        Some(
            self.client
                .event_update(&self.account_id, &Id::from(uid), patch)
                .map_err(|error| {
                    tracing::warn!(
                        account_id = self.account_id.as_str(),
                        calendar_id = self.calendar_id.as_str(),
                        uid,
                        %error,
                        "taking the event out of this calendar failed"
                    );
                    SyncError::from(error)
                }),
        )
    }

    /// Whether this account organises `event`.
    fn organises_event(&self, event: &CalendarEvent) -> Result<bool, SyncError> {
        match event.is_origin {
            Some(origin) => Ok(origin),
            None => Ok(organised_here(event, &self.own_addresses()?)),
        }
    }

    /// What changed since `since` (`get_changes_sync`).
    ///
    /// If the state is too old for the server, this fails with a
    /// [`SyncError::is_cannot_calculate_changes`] error. The caller then lists
    /// the full calendar.
    ///
    /// Refreshes the session first if a prior call already marked it stale
    /// (RFC 8620 §2.0, ROADMAP item 166 row C1-26).
    pub fn get_changes(&self, since: &State) -> Result<Changes, SyncError> {
        self.get_changes_with_earlier(since, &|_| None)
    }

    /// [`CalSync::get_changes`], with `earlier`, the component that EDS shows now for an id.
    pub fn get_changes_with_earlier(
        &self,
        since: &State,
        earlier: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Changes, SyncError> {
        if self.client.is_session_stale() {
            self.client.refresh_session()?;
        }
        let tag = SyncTag::parse(since);
        self.classify(
            self.client
                .all_changes(&self.account_id, "CalendarEvent", &tag.state)?,
            &tag,
            earlier,
        )
    }

    /// Converts a raw `/changes` delta into the two lists that the meta backend
    /// uses (see [`jmap_object_sync::classify`]).
    fn classify(
        &self,
        delta: ChangeSet,
        tag: &SyncTag,
        earlier: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Changes, SyncError> {
        jmap_object_sync::classify::<Events, _, _>(
            delta,
            &tag.retry,
            &self.calendar_id,
            |ids| self.client.event_get(&self.account_id, ids),
            |event| self.render_since(event, earlier),
        )
        .map(jmap_object_sync::retry_missing_files)
    }

    /// The event with only its calendars, and the `state` of the answer. `None` when the
    /// server does not have it. An event with a different property that does not parse is usable.
    fn fetch_calendars(&self, uid: &str) -> Result<Option<(CalendarEvent, State)>, SyncError> {
        let id = Id::from(uid);
        let response = self.client.get_chunked_each(
            &[CAPABILITY_CORE, CAPABILITY_CALENDARS],
            "CalendarEvent/get",
            &self.account_id,
            std::slice::from_ref(&id),
            Some(&["id", "calendarIds"]),
            |event: &CalendarEvent| event.id.as_ref(),
        )?;
        let state = response.state.clone();
        let event = jmap_object_sync::object_to_remove::<Events>(&id, response)?;
        Ok(event.map(|event| (event, state)))
    }

    fn fetch(&self, uid: &str) -> Result<CalendarEvent, SyncError> {
        self.fetch_with_state(uid).map(|(event, _state)| event)
    }

    /// As [`Self::fetch`], with the `state` the `CalendarEvent/get` answered.
    fn fetch_with_state(&self, uid: &str) -> Result<(CalendarEvent, State), SyncError> {
        let id = Id::from(uid);
        let response = self
            .client
            .event_get(&self.account_id, std::slice::from_ref(&id))?;
        let state = response.state.clone();
        let event = jmap_object_sync::only_object::<Events>(&id, response)?
            .ok_or_else(|| SyncError::NotFound(uid.to_owned()))?;
        Ok((event, state))
    }
}

/// Renders a newly created event from what was sent and what `CalendarEvent/set`
/// echoed, without any further server requests.
///
/// Used when `CalendarEvent/set` already created the event and returned its `id`,
/// so the save does not report a failure when only the follow-up read fails.
fn render_created_event(
    mut sent: CalendarEvent,
    stored: CalendarEvent,
    uploaded: &[attachments::UploadedAttachment],
    of_occurrences: &attachments::FileContents,
) -> Result<ComponentInfo, SyncError> {
    let id = stored
        .id
        .clone()
        .expect("caller verified CalendarEvent/set returned an id");
    sent.id = Some(id.clone());
    if stored.uid.is_some() {
        sent.uid = stored.uid;
    }
    if stored.version.is_some() {
        sent.version = stored.version;
    }
    if stored.created.is_some() {
        sent.created = stored.created;
    }
    if stored.updated.is_some() {
        sent.updated = stored.updated;
    }
    if stored.sequence.is_some() {
        sent.sequence = stored.sequence;
    }
    if stored.is_origin.is_some() {
        sent.is_origin = stored.is_origin;
    }
    if sent.organizer_calendar_address.is_none() && stored.organizer_calendar_address.is_some() {
        sent.organizer_calendar_address = stored.organizer_calendar_address;
    }
    let series = attachments::resolved_from_uploaded(id.as_str(), uploaded);
    let series = attachments::DownloadedAttachments {
        files: series,
        ..Default::default()
    };
    let own = occurrence_files::load(None, &sent, &series, of_occurrences)?;
    let files = EventFiles {
        series: series.files,
        occurrences: own.files,
    };
    ComponentInfo::render_with_files(&sent, &files, Kept::Held(&sent))
}

/// The components that `earlier` has for the events in `unparsed`, as EDS shows them now.
fn kept_copies(
    unparsed: &BTreeSet<Id>,
    earlier: &dyn Fn(&str) -> Option<String>,
) -> Vec<ComponentInfo> {
    unparsed
        .iter()
        .filter_map(|id| {
            let icalendar = earlier(id.as_str())?;
            Some(ComponentInfo {
                uid: id.to_string(),
                revision: revision_of(&icalendar),
                icalendar,
            })
        })
        .collect()
}

/// Why a create was refused because of its recurrence.
///
/// Two answers exist, because only one of the two possible statements gives the
/// user an action. When the end of the rule cannot be stated (see
/// [`unstateable_until`]), the reason contains the instant and the zone.
/// Together they identify the appointment to change and the `VTIMEZONE` to
/// examine. Each other refusal is the general one: the mapping knows that it
/// cannot write the rule back, but no detail helps a person who reads a dialog.
///
/// The zone name is important. The document's own `VTIMEZONE` does the
/// conversion, so an end date as a UTC instant is the case that *works*. The
/// remaining case is an entry whose zone is missing or not readable. Without
/// the zone name, the user cannot tell this error from the error that this code
/// gave before for the ordinary case.
///
/// `jmap_backend_cal::ops` makes the sentence for the user from these two
/// values. Gettext is bound there, so only there can the string be translated.
/// That is why this function returns a reason and not text.
fn unsendable_recurrence(rule: &RecurrenceRule, time_zone: Option<&str>) -> Unsendable {
    match (unstateable_until(rule), time_zone) {
        (Some(until), Some(zone)) => Unsendable::RecurrenceEnd {
            until: until.to_owned(),
            zone: zone.to_owned(),
        },
        _ => Unsendable::Recurrence,
    }
}

/// The source of the event `iCalendar` member when a get leaves it out.
///
/// Stalwart sends the member (the `COMMENT` and vendor `X-` lines) only to a
/// `CalendarEvent/get` that names it. A get on each refresh doubles the
/// requests, so the lines that EDS shows stay while nothing tells that they changed.
#[derive(Clone, Copy)]
enum Kept<'a> {
    /// An event whose member the server holds: the event that a create sent,
    /// or the base of an update.
    Held(&'a CalendarEvent),
    /// The component that EDS shows now. Its lines stay only if the server
    /// copy draws the same component with them.
    Earlier(Option<&'a str>),
}

impl ComponentInfo {
    /// Renders `event` with the downloaded `files` and calculates its revision.
    fn render_with_files(
        event: &CalendarEvent,
        files: &EventFiles,
        kept: Kept<'_>,
    ) -> Result<Self, SyncError> {
        let uid = jmap_object_sync::id_of::<Events>(event)?.to_string();
        let render = |event: &CalendarEvent| {
            // EDS keeps C strings, so a NUL becomes U+FFFD there. The revision must hash that same text.
            let icalendar = event_to_ical_with_all_attachments(
                &for_eds(event),
                &files.series,
                &files.occurrences,
            )
            .replace('\0', "\u{fffd}");
            tracing::trace!(uid = uid.as_str(), icalendar = %icalendar, "iCalendar text for EDS");
            Self {
                revision: revision_of(&icalendar),
                uid: uid.clone(),
                icalendar,
            }
        };
        if event.extra.contains_key(ICALENDAR_MEMBER) {
            return Ok(render(event));
        }
        let member = match kept {
            Kept::Held(sent) => sent.extra.get(ICALENDAR_MEMBER).cloned(),
            Kept::Earlier(earlier) => earlier
                .and_then(|earlier| ical_to_event_with_iana_zones(earlier).ok())
                .and_then(|mut earlier| earlier.extra.remove(ICALENDAR_MEMBER)),
        };
        let Some(member) = member else {
            return Ok(render(event));
        };
        let mut with_member = event.clone();
        with_member
            .extra
            .insert(ICALENDAR_MEMBER.to_owned(), member);
        let info = render(&with_member);
        match kept {
            Kept::Earlier(Some(earlier)) if info.icalendar != earlier => Ok(render(event)),
            _ => Ok(info),
        }
    }
}

/// The event member that holds the iCalendar lines with no JSCalendar property.
const ICALENDAR_MEMBER: &str = "iCalendar";

#[cfg(test)]
mod tests {
    use super::*;
    use jmap_proto::error::{MethodError, SetError};

    fn organised_by(organizer: Option<&str>) -> CalendarEvent {
        {
            let mut event_out = CalendarEvent::default();
            event_out.organizer_calendar_address = organizer.map(str::to_owned);
            event_out
        }
    }

    #[test]
    fn only_a_marked_occurrence_shows_its_series() {
        let event = |lines: &str| {
            let start = "DTSTART:20260115T090000Z\r\nDURATION:PT1H\r\nSUMMARY:A\r\n";
            format!("BEGIN:VEVENT\r\nUID:CE1\r\n{start}{lines}END:VEVENT\r\n")
        };
        let own = event("RECURRENCE-ID:20260116T090000Z\r\nDESCRIPTION:B\r\n");
        let marked = own.replace("0116", "0117");
        let marked = marked.replace("DESC", &format!("{SHOWN_OCCURRENCE}:1\r\nDESC"));
        let series = event("RRULE:FREQ=DAILY\r\n");
        let text = |events: &str| {
            format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{series}{events}END:VCALENDAR\r\n")
        };
        let expected = |fields: &[&str]| {
            let fields = fields.iter().map(|field| (*field).to_owned()).collect();
            BTreeMap::from([("2026-01-17T09:00:00".to_owned(), fields)])
        };
        assert_eq!(own_fields(&text(&format!("{own}{marked}"))), expected(&[]));
        assert_eq!(own_fields(&text(&format!("{marked}{own}"))), expected(&[]));
        assert!(own_fields(&text(&own)).is_empty());
        let marked = marked.replace(":1\r\n", ":description,title\r\n");
        let fields = expected(&["description", "title"]);
        assert_eq!(own_fields(&text(&format!("{own}{marked}"))), fields);
    }

    #[test]
    fn a_status_pin_never_adds_a_path_under_one_the_override_already_sets() {
        let mut empty = Map::new();
        pin_status(&mut empty, "p/1", Value::from("declined"));
        assert_eq!(
            Value::Object(empty),
            serde_json::json!({"participants/p~11/participationStatus": "declined"})
        );
        let mut whole =
            serde_json::json!({"participants": {"p1": {"participationStatus": "accepted"}}})
                .as_object()
                .cloned()
                .unwrap();
        pin_status(&mut whole, "p1", Value::from("declined"));
        assert_eq!(
            Value::Object(whole),
            serde_json::json!({"participants": {"p1": {"participationStatus": "declined"}}})
        );
        let mut one = serde_json::json!({"title": "Moved", "participants/p1": {"participationStatus": "accepted"}})
            .as_object()
            .cloned()
            .unwrap();
        pin_status(&mut one, "p1", Value::from("declined"));
        assert_eq!(
            Value::Object(one),
            serde_json::json!({"title": "Moved", "participants/p1": {"participationStatus": "declined"}})
        );
    }

    #[test]
    fn an_answer_to_one_occurrence_ends_a_declined_series() {
        let own = vec!["mailto:olga@example.com".to_owned()];
        let series = |status: &str, entry: Value| {
            let mut event = CalendarEvent::default();
            let olga = serde_json::json!({
                "calendarAddress": "mailto:olga@example.com",
                "participationStatus": status,
            });
            event.participants = Some([("p/1".to_owned(), olga)].into());
            event.recurrence_overrides = Some([("2026-11-17T09:00:00".to_owned(), entry)].into());
            event
        };
        for status in ["accepted", "tentative"] {
            for entry in [
                serde_json::json!({"participants/p~11/participationStatus": status}),
                serde_json::json!({"participants/p~11": {"participationStatus": status}}),
                serde_json::json!({"participants": {"p/1": {"participationStatus": status}}}),
            ] {
                let event = series("declined", entry);
                assert!(!declined_here(&event, &own), "{event:?}");
            }
        }
        for entry in [
            serde_json::json!({"excluded": true}),
            serde_json::json!({"participants/p~11/participationStatus": "declined"}),
            serde_json::json!({"participants/p2/participationStatus": "accepted"}),
        ] {
            assert!(declined_here(&series("declined", entry.clone()), &own));
            assert!(!declined_here(&series("accepted", entry), &own));
        }
    }

    #[test]
    fn a_received_event_answers_only_an_organizer_known_not_to_be_this_account() {
        let own = vec!["mailto:olga@example.com".to_owned()];
        let vera = organised_by(Some("mailto:vera@example.com"));
        assert!(answers(&vera, &own));
        assert!(!answers(&vera, &[]), "no identity: the origin is unknown");
        assert!(!answers(
            &organised_by(Some("MAILTO:Olga@Example.com")),
            &own
        ));
        assert!(!answers(&organised_by(None), &own));
    }

    #[test]
    fn x_jmap_uid_values_reads_folded_and_escaped_lines() {
        let text = "BEGIN:VEVENT\r\nUID:CE1\r\nx-jmap-uid:a\\;b\r\n \\,c\r\nX-JMAP-UIDS:no\r\n\
                    X-JMAP-UID;X-A=1:d\r\nSUMMARY:X-JMAP-UID:no\r\nX-JMAP-UID: e\\n\r\nEND:VEVENT\r\n";
        assert_eq!(
            x_jmap_uid_values(text),
            [r"a\;b\,c", "a;b,c", "d", r" e\n", " e\n", r"e\n", "e"].map(str::to_owned)
        );
    }

    #[test]
    fn the_servers_is_origin_decides_who_organises_a_stored_event() {
        let own = vec!["mailto:olga@example.com".to_owned()];
        let mut vera = organised_by(Some("mailto:vera@example.com"));
        assert!(!organised_here(&vera, &own));
        assert!(!organised_here(&vera, &[]));
        assert!(organised_here(&organised_by(None), &own));
        vera.is_origin = Some(true);
        assert!(organised_here(&vera, &own));
    }

    #[test]
    fn a_guest_or_organizer_change_is_found_also_inside_an_override() {
        assert!(names_guests("participants/p2", &Value::Null));
        assert!(names_guests("organizerCalendarAddress", &Value::Null));
        let inner = serde_json::json!({"2026-09-29T11:00:00": {"participants/p1/roles": {}}});
        assert!(names_guests("recurrenceOverrides", &inner));
        assert!(!names_guests(
            "title",
            &Value::String("participants".to_owned())
        ));
    }

    #[test]
    fn a_set_error_other_than_no_supported_schedule_methods_stays_a_client_error() {
        let error = jmap_client::Error::Set(SetError::new("forbidden"));
        let result = refused(error, true, None, None);
        assert!(
            matches!(result, SyncError::Client(_)),
            "only noSupportedScheduleMethods is a scheduling refusal: {result:?}"
        );
    }

    #[test]
    fn a_method_error_other_than_invalid_arguments_stays_a_client_error() {
        let error = jmap_client::Error::Method(MethodError::new("forbidden"));
        let result = refused(error, true, None, None);
        assert!(
            matches!(result, SyncError::Client(_)),
            "only invalidArguments reads as sendSchedulingMessages not implemented: {result:?}"
        );
    }

    #[test]
    fn an_invalid_properties_refusal_of_participants_names_the_count_and_the_limit() {
        let mut event = CalendarEvent::default();
        event.participants = Some(BTreeMap::from([
            ("p1".to_owned(), serde_json::json!({})),
            ("p2".to_owned(), serde_json::json!({})),
            ("p3".to_owned(), serde_json::json!({})),
        ]));
        let error = jmap_client::Error::Set(
            SetError::new(jmap_proto::error::set::INVALID_PROPERTIES)
                .with_properties(["participants"]),
        );
        let result = refused(error, false, Some(&event), Some(2));
        assert!(
            matches!(
                result,
                SyncError::TooManyParticipants {
                    count: 3,
                    limit: Some(2)
                }
            ),
            "expected a participant limit refusal: {result:?}"
        );
    }

    #[test]
    fn an_invalid_properties_refusal_of_a_different_property_stays_a_client_error() {
        let event = CalendarEvent::default();
        let error = jmap_client::Error::Set(
            SetError::new(jmap_proto::error::set::INVALID_PROPERTIES).with_properties(["title"]),
        );
        let result = refused(error, false, Some(&event), Some(2));
        assert!(
            matches!(result, SyncError::Client(_)),
            "only a participants refusal is a participant limit error: {result:?}"
        );
    }
}
