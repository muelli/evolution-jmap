// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Calendar methods (`Calendar/get`, `CalendarEvent/get|set|query`).
//! Include draft-ietf-jmap-calendars handlers and calendar seeding helpers.

use std::collections::{BTreeMap, BTreeSet};

use jmap_proto::Id;
use jmap_proto::calendars::{
    Calendar, CalendarEvent, CalendarEventNotification, CalendarEventNotificationQueryFilter,
    CalendarEventQueryFilter, CalendarEventSetRequest, ParticipantIdentity,
    ParticipantIdentitySetRequest, RecurrenceRule, calendar_event_notification_type,
    calendar_event_set_error, participant_identity_set_error,
};
use jmap_proto::error::{self, MethodError, SetError};
use jmap_proto::methods::{GetRequest, GetResponse, QueryRequest, QueryResponse, SetRequest};
use jmap_proto::state::UtcDate;
use serde_json::Value;

use crate::collection::{SharedCollection, collection_get, collection_set};
use crate::dispatch::{account_mut, parse_arguments, project_properties, to_result};
use crate::patch::missing_parent;
use crate::scheduling::EventChange;
use crate::setops::{
    SetOutcome, check_if_in_state, patched, plain_get, recipient_get, recipient_set,
    simple_set_with_validation,
};
use crate::state::{AccountState, ServerState};

/// Deterministic stand-in for "now". The mock has no clock.
const MOCK_NOW: &str = "2026-01-01T00:00:00Z";
const HOSTILE_CALENDAR_EVENT_LINK_URI: &str = "file:///dev/zero";

/// `None` means owner view. Foreign callers see shared calendars or `forbidden`.
pub fn calendar_get(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    collection_get::<Calendar>(state, arguments, caller)
}

/// `Calendar/set` (draft §4) has no hierarchy. It rejects create `id` and empty `name`.
pub fn calendar_set(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    if state.calendar_destroy_rejects_remove_contents
        && arguments.get("onDestroyRemoveContents").is_some()
    {
        return Err(
            MethodError::new(error::method::INVALID_ARGUMENTS).with_extra(BTreeMap::from([(
                "arguments".to_owned(),
                Value::Array(vec![Value::String("onDestroyRemoveContents".to_owned())]),
            )])),
        );
    }
    let request: SetRequest<Calendar> = parse_arguments(arguments)?;
    collection_set(state, request, caller, |_, _| Ok(()), |_, _| {})
}

pub fn calendar_event_get(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: GetRequest = parse_arguments(arguments)?;

    // Enforce `maxObjectsInGet` like other `/get` handlers.
    let limit = state.objects_in_get();
    if request
        .ids
        .as_ref()
        .is_some_and(|ids| ids.len() as u64 > limit)
    {
        return Err(MethodError::new(error::method::REQUEST_TOO_LARGE)
            .with_description(format!("CalendarEvent/get accepts at most {limit} ids")));
    }

    let calendar_event_link_uses_file_uri = state.calendar_event_link_uses_file_uri;
    let hide_alert_ical = state.alert_ical_only_when_named && request.properties.is_none();
    let hide_event_ical = state.event_ical_only_when_named && request.properties.is_none();
    let omits_foreign_ids = state.event_get_omits_foreign_ids;
    let finds_uids = state.event_get_finds_uids;
    let account = account_mut(state, &request.account_id)?;
    let is_owner =
        caller.is_none_or(|caller| account.current_user_principal_id.as_ref() == Some(caller));
    let own_addresses = crate::scheduling::own_addresses(account);

    let mut list = Vec::new();
    let mut not_found = Vec::new();
    match &request.ids {
        None => {
            for (_, event) in account.calendar_events.iter() {
                if !is_owner {
                    let caller_id = caller.expect("caller is Some for non-owner");
                    if !readable_calendar_event(account, event, caller_id)
                        || matches!(event.privacy.as_deref(), Some("secret"))
                    {
                        continue;
                    }
                }
                let mut event = event.clone();
                if !is_owner && matches!(event.privacy.as_deref(), Some("private")) {
                    event.title = None;
                    event.description = None;
                }
                list.push(event);
            }
        }
        Some(ids) => {
            for id in ids {
                let found = account.calendar_events.get(id).or_else(|| {
                    let mut events = account.calendar_events.iter().map(|(_, event)| event);
                    events.find(|event| finds_uids && event.uid.as_deref() == Some(id.as_str()))
                });
                match found {
                    Some(event) => {
                        if !is_owner {
                            let caller_id = caller.expect("caller is Some for non-owner");
                            if !readable_calendar_event(account, event, caller_id)
                                || matches!(event.privacy.as_deref(), Some("secret"))
                            {
                                not_found.push(id.clone());
                                continue;
                            }
                        }
                        let mut event = event.clone();
                        if !is_owner && matches!(event.privacy.as_deref(), Some("private")) {
                            event.title = None;
                            event.description = None;
                        }
                        list.push(event);
                    }
                    None if omits_foreign_ids && !is_event_id(id) => {}
                    None => not_found.push(id.clone()),
                }
            }
        }
    }
    // Recompute `isOrigin` on each fetch. Participant identities can change.
    for event in &mut list {
        event.is_origin = Some(crate::scheduling::is_origin(event, &own_addresses));
    }
    if calendar_event_link_uses_file_uri {
        for event in &mut list {
            rewrite_event_link_href_to_file_scheme(event);
        }
    }
    if hide_alert_ical {
        for alert in list
            .iter_mut()
            .flat_map(|event| event.alerts.iter_mut().flatten())
        {
            if let Some(alert) = alert.1.as_object_mut() {
                alert.remove("iCalendar");
            }
        }
        for patch in list
            .iter_mut()
            .flat_map(|event| event.recurrence_overrides.iter_mut().flatten())
            .filter_map(|(_, patch)| patch.as_object_mut())
        {
            hide_override_alert_ical(patch);
        }
    }
    if hide_event_ical {
        for event in &mut list {
            event.extra.remove("iCalendar");
        }
    }

    to_result(
        &GetResponse::new(request.account_id, account.calendar_events.state(), list)
            .with_not_found(not_found),
    )
}

/// Whether `id` has the form of the event ids that this server gives.
fn is_event_id(id: &Id) -> bool {
    id.as_str()
        .strip_prefix("CE")
        .is_some_and(|number| number.parse::<u64>().is_ok())
}

fn readable_calendar_event(account: &AccountState, event: &CalendarEvent, caller: &Id) -> bool {
    let Some(calendar_ids) = &event.calendar_ids else {
        return false;
    };
    calendar_ids.keys().any(|cal_id| {
        account
            .calendars
            .get(cal_id)
            .and_then(|cal| cal.rights_for(caller))
            .and_then(|r| r.may_read_items)
            .unwrap_or(false)
    })
}

fn rewrite_event_link_href_to_file_scheme(event: &mut CalendarEvent) {
    let Some(links) = event.links.as_mut() else {
        return;
    };

    for link in links.values_mut() {
        let Some(map) = link.as_object_mut() else {
            continue;
        };
        if map.get("href").is_some_and(Value::is_string) {
            map.insert(
                "href".to_owned(),
                Value::String(HOSTILE_CALENDAR_EVENT_LINK_URI.to_owned()),
            );
        }
    }
}

/// Refuses an event with no calendar or with a calendar that does not exist.
fn in_known_calendars(
    event: &CalendarEvent,
    calendars: &crate::state::Store<jmap_proto::calendars::Calendar>,
) -> Result<(), SetError> {
    let Some(calendar_ids) = event
        .calendar_ids
        .as_ref()
        .filter(|calendar_ids| !calendar_ids.is_empty())
    else {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description("calendarIds must name at least one calendar"));
    };
    if let Some(unknown) = calendar_ids
        .keys()
        .find(|calendar_id| !calendars.contains(calendar_id))
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("calendar {unknown} does not exist")));
    }
    Ok(())
}

/// JSCalendarbis and draft-ietf-jmap-calendars-28 require `version == "2.0"`.
fn version_is_2_0(event: &CalendarEvent) -> Result<(), SetError> {
    if event.version.as_deref() != Some("2.0") {
        return Err(SetError::new(error::set::INVALID_PROPERTIES).with_properties(["version"]));
    }
    Ok(())
}

/// Refuse an override with a path below a member that the series does not have.
/// RFC 8984 section 1.4.9 makes it invalid, and Stalwart 1.3.2 gives this error.
fn overrides_have_parents(event: &CalendarEvent) -> Result<(), SetError> {
    let series = serde_json::to_value(event).unwrap_or_default();
    for (id, fields) in event.recurrence_overrides.iter().flatten() {
        let missing = fields
            .as_object()
            .and_then(|fields| missing_parent(&series, fields));
        if let Some(path) = missing {
            let path = path.replace('~', "~0").replace('/', "~1");
            return Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description(
                    "The patch object could not be applied to the recurrence override.",
                )
                .with_properties([format!("recurrenceOverrides/{id}/{path}")]));
        }
    }
    Ok(())
}

/// Undoes what [`ServerState::drops_per_user_overrides`] names, and removes each title of an
/// occurrence that is the title of the series.
fn drop_per_user_overrides(before: &CalendarEvent, patched: &mut CalendarEvent) {
    let shared = |event: &CalendarEvent| {
        let mut event = event.clone();
        for own in event.recurrence_overrides.iter_mut().flatten() {
            if let Some(own) = own.1.as_object_mut() {
                own.retain(|name, _| !is_per_user(name));
            }
        }
        let overrides = event.recurrence_overrides.get_or_insert_default();
        overrides.retain(|_, own| own.as_object().is_none_or(|own| !own.is_empty()));
        event
    };
    let is_shared_change =
        !crate::scheduling::changed_shared_properties(&shared(before), &shared(patched)).is_empty();
    if !is_shared_change {
        let was = before.recurrence_overrides.clone().unwrap_or_default();
        let now = patched.recurrence_overrides.get_or_insert_default();
        // An empty override is a removed one here.
        let is_empty = |own: &Value| own.as_object().is_some_and(serde_json::Map::is_empty);
        now.retain(|id, own| was.contains_key(id) && !is_empty(own));
        for (id, own) in was {
            now.entry(id).or_insert(own);
        }
        if now.is_empty() {
            patched.recurrence_overrides = None;
        }
    }
    let title = patched.title.clone().map(Value::String);
    for own in patched.recurrence_overrides.iter_mut().flatten() {
        if let Some(own) = own.1.as_object_mut()
            && own.get("title") == title.as_ref()
        {
            own.remove("title");
        }
    }
}

/// Whether `path` in an override names a per-user property or a value below one.
fn is_per_user(path: &str) -> bool {
    let name = path.split('/').next().unwrap_or(path);
    jmap_proto::calendars::PER_USER_PROPERTIES.contains(&name)
}

/// Validate JSCalendar (RFC 8984) event properties for create and update.
fn validate_calendar_event_properties(event: &CalendarEvent) -> Result<(), SetError> {
    // RFC 8984 §4.1.5 showWithoutTime invariants.
    if event.show_without_time == Some(true) {
        if event.time_zone.is_some() {
            return Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description("showWithoutTime requires timeZone to be null or omitted")
                .with_properties(["showWithoutTime", "timeZone"]));
        }
        if let Some(start) = event.start.as_deref()
            && !start_has_midnight_time(start)
        {
            return Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description("showWithoutTime requires start time to be T00:00:00")
                .with_properties(["showWithoutTime", "start"]));
        }
        if let Some(duration) = event.duration.as_deref()
            && !duration_has_zero_time_components(duration)
        {
            return Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description("showWithoutTime requires duration to have zero time components")
                .with_properties(["showWithoutTime", "duration"]));
        }
    }

    // RFC 8984 §4.3.3 RecurrenceRule validation.
    if let Some(rrule) = &event.recurrence_rule {
        validate_recurrence_rule(rrule)?;
    }
    if let Some(rules) = event.extra.get("recurrenceRules").and_then(Value::as_array) {
        for rule in rules {
            validate_recurrence_rule_json(rule)?;
        }
    }

    // RFC 8984 §4.4.1 priority range validation (0..=9).
    if let Some(priority) = event.priority
        && !(0..=9).contains(&priority)
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("priority {priority} out of range 0..9"))
            .with_properties(["priority"]));
    }

    // RFC 8984 §4.4.2 freeBusyStatus vocabulary validation.
    if let Some(fbs) = event.free_busy_status.as_deref()
        && fbs != "free"
        && fbs != "busy"
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("invalid freeBusyStatus: {fbs}"))
            .with_properties(["freeBusyStatus"]));
    }

    // RFC 8984 §4.4.3 privacy vocabulary validation.
    if let Some(privacy) = event.privacy.as_deref()
        && privacy != "public"
        && privacy != "private"
        && privacy != "secret"
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("invalid privacy: {privacy}"))
            .with_properties(["privacy"]));
    }

    // RFC 8984 §5.1.3 event status vocabulary validation.
    if let Some(status) = event.status.as_deref()
        && status != "confirmed"
        && status != "tentative"
        && status != "cancelled"
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("invalid status: {status}"))
            .with_properties(["status"]));
    }

    Ok(())
}

/// Refuses `event` when `participants` has more entries than `limit`
/// (draft-ietf-jmap-calendars section 5.9 `maxParticipantsPerEvent`).
fn validate_participant_limit(event: &CalendarEvent, limit: Option<u64>) -> Result<(), SetError> {
    let Some(limit) = limit else {
        return Ok(());
    };
    let count = event.participants.iter().flatten().count() as u64;
    if count > limit {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!(
                "participants has {count} entries, more than the maxParticipantsPerEvent limit of {limit}"
            ))
            .with_properties(["participants"]));
    }
    Ok(())
}

fn start_has_midnight_time(start: &str) -> bool {
    if let Some((_date, time)) = start.split_once('T') {
        if time == "00:00:00" {
            return true;
        }
        if let Some(frac) = time.strip_prefix("00:00:00.") {
            return !frac.chars().any(|c| c.is_ascii_digit() && c != '0');
        }
    }
    false
}

fn duration_has_zero_time_components(duration: &str) -> bool {
    if let Some((_date_part, time_part)) = duration.split_once('T') {
        !time_part.chars().any(|c| c.is_ascii_digit() && c != '0')
    } else {
        true
    }
}

fn validate_recurrence_rule(rrule: &RecurrenceRule) -> Result<(), SetError> {
    const VALID_FREQUENCIES: &[&str] = &[
        "secondly", "minutely", "hourly", "daily", "weekly", "monthly", "yearly",
    ];
    if !VALID_FREQUENCIES.contains(&rrule.frequency.as_str()) {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("invalid recurrence frequency: {}", rrule.frequency))
            .with_properties(["recurrenceRule"]));
    }
    if let Some(0) = rrule.interval {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description("recurrence interval must be a non-zero positive integer")
            .with_properties(["recurrenceRule"]));
    }
    Ok(())
}

fn validate_recurrence_rule_json(rule: &Value) -> Result<(), SetError> {
    const VALID_FREQUENCIES: &[&str] = &[
        "secondly", "minutely", "hourly", "daily", "weekly", "monthly", "yearly",
    ];
    if let Some(freq) = rule.get("frequency").and_then(Value::as_str)
        && !VALID_FREQUENCIES.contains(&freq)
    {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description(format!("invalid recurrence frequency: {freq}"))
            .with_properties(["recurrenceRules"]));
    }
    if let Some(0) = rule.get("interval").and_then(Value::as_u64) {
        return Err(SetError::new(error::set::INVALID_PROPERTIES)
            .with_description("recurrence interval must be a non-zero positive integer")
            .with_properties(["recurrenceRules"]));
    }
    Ok(())
}

/// Draft §5.9.2 requires reachable recipients for scheduling messages.
fn schedulable(
    event: &CalendarEvent,
    own_addresses: &BTreeSet<String>,
    send_scheduling_messages: bool,
) -> Result<(), SetError> {
    if send_scheduling_messages
        && event.is_draft != Some(true)
        && !crate::scheduling::recipients_are_reachable(event, own_addresses)
    {
        return Err(SetError::new(
            calendar_event_set_error::NO_SUPPORTED_SCHEDULE_METHODS,
        ));
    }
    Ok(())
}

pub fn calendar_event_set(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: CalendarEventSetRequest = parse_arguments(arguments)?;
    if state.without_scheduling && request.send_scheduling_messages.is_some() {
        return Err(MethodError::new(error::method::INVALID_ARGUMENTS)
            .with_description("unknown argument: sendSchedulingMessages"));
    }
    let send_scheduling_messages = request.send_scheduling_messages.unwrap_or(false);
    let patch_needs_parents = state.calendar_event_patch_needs_parents;
    let drops_per_user_overrides = state.drops_per_user_overrides;
    let max_participants = state.calendar_max_participants_per_event;
    let itip_writer = state.mappers.itip.clone();
    let mut request = request.set;
    let account = account_mut(state, &request.account_id)?;

    // Keep pre-change events for notification recipients and scheduling deltas.
    let before: BTreeMap<Id, CalendarEvent> = request
        .update
        .iter()
        .flatten()
        .map(|(id, _)| id)
        .chain(request.destroy.iter().flatten())
        .filter_map(|id| {
            account
                .calendar_events
                .get(id)
                .map(|event| (id.clone(), event.clone()))
        })
        .collect();
    let own_addresses = crate::scheduling::own_addresses(account);
    // Stalwart keeps each `uid` unique per account.
    // A create that repeats a `uid` fails with
    // "An event with UID ... already exists".
    // This rejection blocks a guest's second copy of one delivered meeting.
    let taken: BTreeSet<String> = account
        .calendar_events
        .iter()
        .filter_map(|(_, event)| event.uid.clone())
        .collect();

    let is_owner =
        caller.is_none_or(|caller| account.current_user_principal_id.as_ref() == Some(caller));
    let mut forbidden_created: BTreeMap<String, SetError> = BTreeMap::new();
    let mut forbidden_updated: BTreeMap<Id, SetError> = BTreeMap::new();
    let mut forbidden_destroyed: BTreeMap<Id, SetError> = BTreeMap::new();

    if patch_needs_parents && let Some(update) = request.update.as_mut() {
        update.retain(|id, patch| {
            let existing = account
                .calendar_events
                .get(id)
                .and_then(|event| serde_json::to_value(event).ok());
            let missing = existing
                .zip(patch.as_object())
                .and_then(|(existing, patch)| missing_parent(&existing, patch).map(str::to_owned));
            let Some(path) = missing else {
                return true;
            };
            forbidden_updated.insert(
                id.clone(),
                SetError::new(error::set::INVALID_PATCH)
                    .with_description(format!("{path}: the parent does not exist")),
            );
            false
        });
    }

    if !is_owner {
        let caller_id = caller.expect("caller is Some for non-owner");
        if let Some(create) = request.create.take() {
            let mut allowed = BTreeMap::new();
            for (cid, event) in create {
                let has_write = event
                    .calendar_ids
                    .as_ref()
                    .map(|cids| {
                        !cids.is_empty()
                            && cids.keys().all(|cal_id| {
                                account
                                    .calendars
                                    .get(cal_id)
                                    .and_then(|cal| cal.rights_for(caller_id))
                                    .is_some_and(|r| {
                                        r.may_write_all == Some(true)
                                            || r.may_write_own == Some(true)
                                    })
                            })
                    })
                    .unwrap_or(false);
                if has_write {
                    allowed.insert(cid, event);
                } else {
                    forbidden_created.insert(
                        cid,
                        SetError::new(error::set::FORBIDDEN)
                            .with_description("you do not have write access to this calendar"),
                    );
                }
            }
            request.create = (!allowed.is_empty()).then_some(allowed);
        }

        if let Some(update) = request.update.take() {
            let mut allowed = BTreeMap::new();
            for (id, patch) in update {
                let has_write = account
                    .calendar_events
                    .get(&id)
                    .and_then(|event| event.calendar_ids.as_ref())
                    .map(|cids| {
                        !cids.is_empty()
                            && cids.keys().all(|cal_id| {
                                account
                                    .calendars
                                    .get(cal_id)
                                    .and_then(|cal| cal.rights_for(caller_id))
                                    .is_some_and(|r| {
                                        r.may_write_all == Some(true)
                                            || r.may_write_own == Some(true)
                                    })
                            })
                    })
                    .unwrap_or(false);
                if has_write {
                    allowed.insert(id, patch);
                } else {
                    forbidden_updated.insert(
                        id,
                        SetError::new(error::set::FORBIDDEN)
                            .with_description("you do not have write access to this calendar"),
                    );
                }
            }
            request.update = (!allowed.is_empty()).then_some(allowed);
        }

        if let Some(destroy) = request.destroy.take() {
            let mut allowed = Vec::new();
            for id in destroy {
                let has_write = account
                    .calendar_events
                    .get(&id)
                    .and_then(|event| event.calendar_ids.as_ref())
                    .map(|cids| {
                        !cids.is_empty()
                            && cids.keys().all(|cal_id| {
                                account
                                    .calendars
                                    .get(cal_id)
                                    .and_then(|cal| cal.rights_for(caller_id))
                                    .is_some_and(|r| {
                                        r.may_write_all == Some(true)
                                            || r.may_write_own == Some(true)
                                    })
                            })
                    })
                    .unwrap_or(false);
                if has_write {
                    allowed.push(id);
                } else {
                    forbidden_destroyed.insert(
                        id,
                        SetError::new(error::set::FORBIDDEN)
                            .with_description("you do not have write access to this calendar"),
                    );
                }
            }
            request.destroy = (!allowed.is_empty()).then_some(allowed);
        }
    }

    let AccountState {
        calendars,
        calendar_events,
        ..
    } = account;

    let mut response = simple_set_with_validation(
        calendar_events,
        request,
        |id, event| {
            in_known_calendars(event, calendars)?;
            if event.start.is_none() {
                return Err(SetError::new(error::set::INVALID_PROPERTIES)
                    .with_description("start is required"));
            }
            version_is_2_0(event)?;
            validate_calendar_event_properties(event)?;
            validate_participant_limit(event, max_participants)?;
            if let Some(uid) = event.uid.as_ref().filter(|uid| taken.contains(*uid)) {
                return Err(SetError::new(error::set::INVALID_PROPERTIES)
                    .with_description(format!("An event with UID {uid} already exists."))
                    .with_properties(["uid"]));
            }
            schedulable(event, &own_addresses, send_scheduling_messages)?;
            event.id = Some(id.clone());
            if event.event_type.is_none() {
                event.event_type = Some("Event".to_owned());
            }
            if event.uid.is_none() {
                event.uid = Some(format!("urn:example:event:{}", id.as_str()));
            }
            Ok(())
        },
        |_id, _before, patched| {
            // RFC 8984 has an event in at least one calendar at all times.
            in_known_calendars(patched, calendars)?;
            version_is_2_0(patched)?;
            validate_participant_limit(patched, max_participants)?;
            if patch_needs_parents {
                overrides_have_parents(patched)?;
            }
            schedulable(patched, &own_addresses, send_scheduling_messages)
        },
        |_id, existing| schedulable(existing, &own_addresses, send_scheduling_messages),
    )?;

    if drops_per_user_overrides {
        for id in response.updated.iter().flat_map(BTreeMap::keys) {
            if let Some(was) = before.get(id)
                && let Some(event) = account.calendar_events.get_mut(id)
            {
                drop_per_user_overrides(was, event);
            }
        }
    }

    // Draft §8 notifies other sharing principals.
    // Exclude `actor` (caller or owner).
    let actor = caller
        .or(account.current_user_principal_id.as_ref())
        .cloned();
    if let Some(created) = &response.created {
        for event in created.values() {
            if let Some(id) = event.id.clone() {
                let calendar_ids: Vec<Id> = event
                    .calendar_ids
                    .as_ref()
                    .map(|map| map.keys().cloned().collect())
                    .unwrap_or_default();
                record_event_change_notifications(
                    account,
                    &id,
                    &calendar_ids,
                    actor.as_ref(),
                    calendar_event_notification_type::CREATED,
                    Some(event),
                );
            }
        }
    }
    if let Some(updated) = &response.updated {
        for id in updated.keys() {
            let event = account.calendar_events.get(id).cloned();
            let calendar_ids: Vec<Id> = event
                .as_ref()
                .and_then(|event| event.calendar_ids.as_ref())
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            record_event_change_notifications(
                account,
                id,
                &calendar_ids,
                actor.as_ref(),
                calendar_event_notification_type::UPDATED,
                event.as_ref(),
            );
        }
    }
    if let Some(destroyed) = &response.destroyed {
        for id in destroyed {
            let calendar_ids: Vec<Id> = before
                .get(id)
                .and_then(|event| event.calendar_ids.as_ref())
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            record_event_change_notifications(
                account,
                id,
                &calendar_ids,
                actor.as_ref(),
                calendar_event_notification_type::DESTROYED,
                None,
            );
        }
    }

    // Draft §5.9.2: emit iTIP messages from applied create, update, and destroy sets.
    if send_scheduling_messages {
        let mut changes = Vec::new();
        for event in response.created.iter().flatten().map(|(_, event)| event) {
            if let Some(id) = event.id.clone() {
                changes.push(EventChange {
                    id,
                    before: None,
                    after: Some(event.clone()),
                });
            }
        }
        for id in response.updated.iter().flatten().map(|(id, _)| id) {
            if let (Some(was), Some(now)) = (before.get(id), account.calendar_events.get(id)) {
                changes.push(EventChange {
                    id: id.clone(),
                    before: Some(was.clone()),
                    after: Some(now.clone()),
                });
            }
        }
        for id in response.destroyed.iter().flatten() {
            if let Some(was) = before.get(id) {
                changes.push(EventChange {
                    id: id.clone(),
                    before: Some(was.clone()),
                    after: None,
                });
            }
        }
        crate::scheduling::record_scheduling_messages(account, &changes, itip_writer.as_deref());
    }

    if !forbidden_created.is_empty() {
        response
            .not_created
            .get_or_insert_with(BTreeMap::new)
            .extend(forbidden_created);
    }
    if !forbidden_updated.is_empty() {
        response
            .not_updated
            .get_or_insert_with(BTreeMap::new)
            .extend(forbidden_updated);
    }
    if !forbidden_destroyed.is_empty() {
        response
            .not_destroyed
            .get_or_insert_with(BTreeMap::new)
            .extend(forbidden_destroyed);
    }

    let mut result = to_result(&response)?;

    // RFC 8620 §5.3 terse mode keeps only `id` in each created event.
    if state.terse_calendar_event_create
        && let Some(created) = result.get_mut("created").and_then(Value::as_object_mut)
    {
        for object in created.values_mut() {
            if let Some(id) = object.get("id").cloned() {
                *object = Value::Object(serde_json::Map::from_iter([("id".to_owned(), id)]));
            }
        }
    }

    Ok(result)
}

/// `CalendarEvent/parse` (draft §5.7) uses JSON projection to filter `properties`.
pub fn calendar_event_parse(
    state: &mut ServerState,
    arguments: Value,
) -> Result<Value, MethodError> {
    let Some(ical_to_event) = state.mappers.ical.clone() else {
        return Err(MethodError::new(error::method::UNKNOWN_METHOD));
    };
    let request: jmap_proto::calendars::CalendarEventParseRequest = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;

    let mut parsed = serde_json::Map::new();
    let mut not_found = Vec::new();
    let mut not_parsable = Vec::new();
    for id in &request.blob_ids {
        let Some(blob) = account.blobs.get(id) else {
            not_found.push(id.clone());
            continue;
        };
        let Ok(text) = std::str::from_utf8(&blob.data) else {
            not_parsable.push(id.clone());
            continue;
        };
        match ical_to_event(text) {
            Some(event) => {
                parsed.insert(
                    id.to_string(),
                    project_properties(&event, request.properties.as_deref())?,
                );
            }
            None => not_parsable.push(id.clone()),
        }
    }

    to_result(&serde_json::json!({
        "accountId": request.account_id,
        "parsed": (!parsed.is_empty()).then_some(Value::Object(parsed)),
        "notParsable": (!not_parsable.is_empty()).then_some(not_parsable),
        "notFound": (!not_found.is_empty()).then_some(not_found),
    }))
}

pub fn calendar_event_query(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: QueryRequest<CalendarEventQueryFilter> = parse_arguments(arguments)?;
    let paging = state.query_paging();
    let account = account_mut(state, &request.account_id)?;
    let is_owner =
        caller.is_none_or(|caller| account.current_user_principal_id.as_ref() == Some(caller));

    let filter = request.filter.unwrap_or_default();
    let mut matches: Vec<(&Id, &CalendarEvent)> = account
        .calendar_events
        .iter()
        .filter(|(_, event)| {
            if !is_owner {
                let caller_id = caller.expect("caller is Some for non-owner");
                if !readable_calendar_event(account, event, caller_id)
                    || matches!(event.privacy.as_deref(), Some("secret"))
                {
                    return false;
                }
            }
            event_matches(event, &filter)
        })
        .collect();

    if let Some(sort) = &request.sort {
        for comparator in sort.iter().rev() {
            let ascending = comparator.is_ascending;
            match comparator.property.as_str() {
                "start" => {
                    matches.sort_by(|(_, a), (_, b)| {
                        let ord = a.start.cmp(&b.start);
                        if ascending { ord } else { ord.reverse() }
                    });
                }
                other => {
                    return Err(MethodError::new(error::method::UNSUPPORTED_SORT)
                        .with_description(format!("mock cannot sort calendar events by {other}")));
                }
            }
        }
    } else {
        matches.sort_by(|(_, a), (_, b)| a.start.cmp(&b.start));
    }

    let total = matches.len() as u64;
    let (ids, limit) = paging.page(
        matches.into_iter().map(|(id, _)| id.clone()),
        request.position,
        request.limit,
    );

    let mut response = QueryResponse::new(request.account_id, account.calendar_events.state(), ids)
        .with_position(request.position.max(0) as u64);
    if request.calculate_total {
        response = response.with_total(total);
    }
    if let Some(limit) = limit {
        response = response.with_limit(limit);
    }
    to_result(&response)
}

/// Mock simplification: compare local `start` textually. This is correct for `Etc/UTC` test data.
fn event_matches(event: &CalendarEvent, filter: &CalendarEventQueryFilter) -> bool {
    if let Some(calendar_id) = &filter.in_calendar
        && !event
            .calendar_ids
            .as_ref()
            .is_some_and(|ids| ids.get(calendar_id).copied().unwrap_or(false))
    {
        return false;
    }
    if let Some(list) = &filter.in_calendar_list
        && !event.calendar_ids.as_ref().is_some_and(|ids| {
            list.iter()
                .any(|cid| ids.get(cid).copied().unwrap_or(false))
        })
    {
        return false;
    }
    if let Some(excluded) = &filter.excluded_from_calendar
        && event
            .calendar_ids
            .as_ref()
            .is_some_and(|ids| ids.get(excluded).copied().unwrap_or(false))
    {
        return false;
    }
    if let Some(status) = &filter.participation_status
        && !event.participants.as_ref().is_some_and(|parts| {
            parts.values().any(|p| {
                p.as_object()
                    .and_then(|obj| obj.get("participationStatus"))
                    .and_then(|val| val.as_str())
                    == Some(status.as_str())
            })
        })
    {
        return false;
    }
    if let Some(uid) = &filter.uid
        && event.uid.as_ref() != Some(uid)
    {
        return false;
    }
    let start = event.start.as_deref().unwrap_or("");
    if let Some(after) = &filter.after
        && start < after.trim_end_matches('Z')
    {
        return false;
    }
    if let Some(before) = &filter.before
        && start >= before.trim_end_matches('Z')
    {
        return false;
    }
    if let Some(title) = &filter.title
        && !event
            .title
            .as_ref()
            .is_some_and(|value| value.contains(title.as_str()))
    {
        return false;
    }
    if let Some(text) = &filter.text {
        let title = event.title.as_deref().unwrap_or("");
        let description = event.description.as_deref().unwrap_or("");
        if !(title.contains(text.as_str()) || description.contains(text.as_str())) {
            return false;
        }
    }
    true
}

/// Record draft §8 notifications for owners and shared principals. Exclude `actor`.
fn record_event_change_notifications(
    account: &mut AccountState,
    event_id: &Id,
    calendar_ids: &[Id],
    actor: Option<&Id>,
    notification_type: &str,
    event: Option<&CalendarEvent>,
) {
    let mut recipients: BTreeSet<Id> = BTreeSet::new();
    if let Some(owner) = &account.current_user_principal_id {
        recipients.insert(owner.clone());
    }
    for calendar_id in calendar_ids {
        if let Some(share_with) = account
            .calendars
            .get(calendar_id)
            .and_then(|calendar| calendar.share_with.as_ref())
        {
            recipients.extend(share_with.keys().cloned());
        }
    }
    if let Some(actor) = actor {
        recipients.remove(actor);
    }
    if recipients.is_empty() {
        return;
    }

    let to_create: Vec<(Id, CalendarEventNotification)> = recipients
        .into_iter()
        .map(|recipient| {
            let mut notification =
                CalendarEventNotification::new(UtcDate::new(MOCK_NOW), event_id.clone())
                    .with_notification_type(notification_type);
            if let Some(event) = event {
                notification = notification.with_event(event.clone());
            }
            (recipient, notification)
        })
        .collect();

    account.calendar_event_notifications.transaction(|txn| {
        for (recipient, notification) in to_create {
            let id = txn.alloc_id();
            txn.create(id.clone(), (recipient, notification.with_id(id)));
        }
    });
}

/// `CalendarEventNotification/get` (draft §8) filters visibility by recipient principal.
pub fn calendar_event_notification_get(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: GetRequest = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;
    let viewer = caller.or(account.current_user_principal_id.as_ref());
    recipient_get(&account.calendar_event_notifications, request, viewer)
}

/// `CalendarEventNotification/query` (draft §8) reuses `get` visibility and filters.
pub fn calendar_event_notification_query(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: QueryRequest<CalendarEventNotificationQueryFilter> = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;
    let viewer = caller.or(account.current_user_principal_id.as_ref());
    let filter = request.filter.unwrap_or_default();

    let visible = |recipient: &Id, notification: &CalendarEventNotification| {
        Some(recipient) == viewer && notification_matches(notification, &filter)
    };

    let mut matching: Vec<(&Id, &CalendarEventNotification)> = account
        .calendar_event_notifications
        .iter()
        .filter(|(_, (recipient, notification))| visible(recipient, notification))
        .map(|(id, (_, notification))| (id, notification))
        .collect();

    if let Some(sort) = &request.sort {
        for comparator in sort.iter().rev() {
            let ascending = comparator.is_ascending;
            match comparator.property.as_str() {
                "created" => {
                    matching.sort_by(|(_, a), (_, b)| {
                        let ord = a.created.cmp(&b.created);
                        if ascending { ord } else { ord.reverse() }
                    });
                }
                other => {
                    return Err(MethodError::new(error::method::UNSUPPORTED_SORT)
                        .with_description(format!(
                            "mock cannot sort calendar event notifications by {other}"
                        )));
                }
            }
        }
    }

    let total = matching.len() as u64;
    let ids: Vec<Id> = matching
        .into_iter()
        .map(|(id, _)| id.clone())
        .skip(request.position.max(0) as usize)
        .take(request.limit.unwrap_or(u64::MAX) as usize)
        .collect();

    let mut response = QueryResponse::new(
        request.account_id,
        account.calendar_event_notifications.state(),
        ids,
    )
    .with_position(request.position.max(0) as u64);
    if request.calculate_total {
        response = response.with_total(total);
    }
    to_result(&response)
}

fn notification_matches(
    notification: &CalendarEventNotification,
    filter: &CalendarEventNotificationQueryFilter,
) -> bool {
    if let Some(after) = &filter.after
        && notification.created.as_str() < after.as_str()
    {
        return false;
    }
    if let Some(before) = &filter.before
        && notification.created.as_str() >= before.as_str()
    {
        return false;
    }
    if let Some(types) = &filter.types
        && !notification
            .notification_type
            .as_ref()
            .is_some_and(|kind| types.contains(kind))
    {
        return false;
    }
    true
}

/// `CalendarEventNotification/set` (draft §8) forbids create and update.
pub fn calendar_event_notification_set(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: SetRequest<CalendarEventNotification> = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;
    let viewer = caller
        .or(account.current_user_principal_id.as_ref())
        .cloned();
    let store = &mut account.calendar_event_notifications;
    recipient_set(store, request, viewer.as_ref(), "CalendarEventNotification")
}

impl AccountState {
    /// Seed a draft-ietf-jmap-calendars-28 `ParticipantIdentity` without a state bump.
    pub fn seed_participant_identity(
        &mut self,
        name: &str,
        calendar_address: &str,
        is_default: bool,
    ) -> Id {
        let id = self.participant_identities.alloc_id();
        let identity = ParticipantIdentity::new(name)
            .with_id(id.clone())
            .with_calendar_address(calendar_address)
            .is_default(is_default);
        self.participant_identities
            .seed_with_id(id.clone(), identity);
        id
    }

    /// Seed a calendar and return its id. Do not bump state.
    pub fn seed_calendar(&mut self, name: &str, is_default: bool) -> Id {
        let id = self.calendars.alloc_id();
        let calendar = Calendar::new(name)
            .with_id(id.clone())
            .is_default(is_default)
            .is_subscribed(true);
        self.calendars.seed_with_id(id.clone(), calendar);
        id
    }

    /// Seed a calendar event and return its id. Do not bump state.
    pub fn seed_calendar_event(&mut self, mut event: CalendarEvent) -> Id {
        let id = self.calendar_events.alloc_id();
        event.id = Some(id.clone());
        if event.uid.is_none() {
            event.uid = Some(format!("urn:example:event:{}", id.as_str()));
        }
        self.calendar_events.seed_with_id(id.clone(), event);
        id
    }
}

/// `ParticipantIdentity/get` (draft-ietf-jmap-calendars-28 §3.1): `ids: null` returns all identities.
pub fn participant_identity_get(
    state: &mut ServerState,
    arguments: Value,
) -> Result<Value, MethodError> {
    plain_get(state, arguments, |account| &account.participant_identities)
}

/// `ParticipantIdentity/set` keeps server-set `id` and `isDefault` values.
pub fn participant_identity_set(
    state: &mut ServerState,
    arguments: Value,
) -> Result<Value, MethodError> {
    let request: ParticipantIdentitySetRequest = parse_arguments(arguments)?;
    let ParticipantIdentitySetRequest {
        set,
        on_success_set_is_default,
        ..
    } = request;
    let account_id = set.account_id.clone();
    let account = account_mut(state, &account_id)?;

    let old_state = account.participant_identities.state();
    check_if_in_state(set.if_in_state.as_ref(), &old_state)?;

    let has_default = account
        .participant_identities
        .iter()
        .any(|(_, identity)| identity.is_default == Some(true));
    let mut assigned_default = has_default;

    let mut created: BTreeMap<String, ParticipantIdentity> = BTreeMap::new();
    let mut not_created: BTreeMap<String, SetError> = BTreeMap::new();
    let mut to_create: Vec<(Id, ParticipantIdentity)> = Vec::new();
    let mut created_here: BTreeMap<String, Id> = BTreeMap::new();
    for (creation_id, mut identity) in set.create.unwrap_or_default() {
        if identity.id.is_some() {
            not_created.insert(
                creation_id,
                SetError::new(error::set::INVALID_PROPERTIES)
                    .with_description("id is set by the server and must not be given in a create"),
            );
            continue;
        }
        if identity.is_default.is_some() {
            not_created.insert(
                creation_id,
                SetError::new(error::set::INVALID_PROPERTIES).with_description(
                    "isDefault is set by the server; set via onSuccessSetIsDefault",
                ),
            );
            continue;
        }
        if let Some(addr) = identity.calendar_address.as_deref() {
            let in_use = account
                .participant_identities
                .iter()
                .any(|(_, existing)| existing.calendar_address.as_deref() == Some(addr))
                || to_create
                    .iter()
                    .any(|(_, c)| c.calendar_address.as_deref() == Some(addr));
            if in_use {
                not_created.insert(
                    creation_id,
                    SetError::new(participant_identity_set_error::CALENDAR_ADDRESS_IN_USE)
                        .with_description(
                            "calendarAddress is already in use by another ParticipantIdentity",
                        ),
                );
                continue;
            }
        }
        let id = account.participant_identities.alloc_id();
        identity.id = Some(id.clone());
        identity.is_default = Some(!assigned_default);
        assigned_default = true;
        created_here.insert(creation_id.clone(), id.clone());
        created.insert(creation_id, identity.clone());
        to_create.push((id, identity));
    }

    let mut updated: BTreeMap<Id, Option<ParticipantIdentity>> = BTreeMap::new();
    let mut not_updated: BTreeMap<Id, SetError> = BTreeMap::new();
    let mut to_update: Vec<(Id, ParticipantIdentity)> = Vec::new();
    for (id, patch) in set.update.unwrap_or_default() {
        let Some(existing) = account.participant_identities.get(&id) else {
            not_updated.insert(id, SetError::new(error::set::NOT_FOUND));
            continue;
        };
        let patched = match patched(existing, &patch)? {
            Ok(patched) => patched,
            Err(set_error) => {
                not_updated.insert(id, set_error);
                continue;
            }
        };
        if patched.id.as_ref() != Some(&id) {
            not_updated.insert(
                id,
                SetError::new(error::set::INVALID_PROPERTIES).with_description("id is immutable"),
            );
            continue;
        }
        if patched.is_default != existing.is_default {
            not_updated.insert(
                id,
                SetError::new(error::set::INVALID_PROPERTIES).with_description(
                    "isDefault is set by the server; set via onSuccessSetIsDefault",
                ),
            );
            continue;
        }
        if let Some(addr) = patched.calendar_address.as_deref() {
            let in_use = account
                .participant_identities
                .iter()
                .any(|(existing_id, existing)| {
                    existing_id != &id && existing.calendar_address.as_deref() == Some(addr)
                })
                || to_create
                    .iter()
                    .any(|(_, c)| c.calendar_address.as_deref() == Some(addr))
                || to_update.iter().any(|(other_id, u)| {
                    other_id != &id && u.calendar_address.as_deref() == Some(addr)
                });
            if in_use {
                not_updated.insert(
                    id,
                    SetError::new(participant_identity_set_error::CALENDAR_ADDRESS_IN_USE)
                        .with_description(
                            "calendarAddress is already in use by another ParticipantIdentity",
                        ),
                );
                continue;
            }
        }
        to_update.push((id, patched));
    }

    let default_id = account
        .participant_identities
        .iter()
        .find(|(_, identity)| identity.is_default == Some(true))
        .map(|(id, _)| id.clone());

    let mut destroyed: Vec<Id> = Vec::new();
    let mut not_destroyed: BTreeMap<Id, SetError> = BTreeMap::new();
    for id in set.destroy.unwrap_or_default() {
        if !account.participant_identities.contains(&id) {
            not_destroyed.insert(id, SetError::new(error::set::NOT_FOUND));
        } else if default_id.as_ref() == Some(&id) {
            not_destroyed.insert(
                id,
                SetError::new(participant_identity_set_error::CANNOT_DESTROY_DEFAULT),
            );
        } else {
            destroyed.push(id);
        }
    }

    account.participant_identities.transaction(|transaction| {
        for (id, identity) in to_create {
            transaction.create(id, identity);
        }
        for (id, identity) in to_update {
            transaction.update(&id, identity);
            updated.insert(id, None);
        }
        for id in &destroyed {
            transaction.destroy(id);
        }
    });

    // Draft-ietf-jmap-calendars-28 §3.2: ignore unresolved ids.
    if let Some(reference) = on_success_set_is_default {
        let id = match reference.strip_prefix('#') {
            Some(creation_id) => created_here.get(creation_id).cloned(),
            None => Some(Id::new(reference)),
        };
        if let Some(id) = id
            && account.participant_identities.contains(&id)
        {
            set_default(account, &id);
        }
    }

    let outcome = SetOutcome {
        created,
        updated,
        destroyed,
        not_created,
        not_updated,
        not_destroyed,
    };
    let new_state = account.participant_identities.state();
    to_result(&outcome.into_response(account_id, old_state, new_state))
}

/// Make `target` the sole default identity (`onSuccessSetIsDefault`).
fn set_default(account: &mut AccountState, target: &Id) {
    let ids: Vec<Id> = account
        .participant_identities
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    account.participant_identities.transaction(|transaction| {
        for id in &ids {
            let Some(identity) = transaction.get(id) else {
                continue;
            };
            let should_be_default = id == target;
            if identity.is_default != Some(should_be_default) {
                let mut updated = identity.clone();
                updated.is_default = Some(should_be_default);
                transaction.update(id, updated);
            }
        }
    });
}

/// Leaves the reminder texts out of one override patch, as Stalwart does for a
/// get with `properties` null: a key below an alert's `iCalendar` member, and
/// the member of each alert the patch states whole.
fn hide_override_alert_ical(patch: &mut serde_json::Map<String, Value>) {
    patch.retain(|key, _| {
        !(key.starts_with("alerts/") && key.split('/').nth(2) == Some("iCalendar"))
    });
    for (key, value) in patch.iter_mut() {
        let alerts: Vec<&mut Value> = match key.split('/').collect::<Vec<_>>().as_slice() {
            ["alerts"] => value
                .as_object_mut()
                .map(|alerts| alerts.values_mut().collect())
                .unwrap_or_default(),
            ["alerts", _] => vec![value],
            _ => continue,
        };
        for alert in alerts.into_iter().filter_map(Value::as_object_mut) {
            alert.remove("iCalendar");
        }
    }
}
