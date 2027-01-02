// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Calendar operations (draft-ietf-jmap-calendars).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use jmap_proto::calendars::{
    Calendar, CalendarEvent, CalendarEventNotification, CalendarEventNotificationQueryFilter,
    CalendarEventParseRequest, CalendarEventParseResponse, CalendarEventQueryFilter,
    CalendarEventSetRequest, CalendarSetRequest, ParticipantIdentity,
    ParticipantIdentitySetRequest,
};
use jmap_proto::error::SetError;
use jmap_proto::methods::{
    ChangesResponse, CopyRequest, CopyResponse, GetRequest, GetResponse, InvalidObject,
    QueryChangesRequest, QueryChangesResponse, QueryRequest, QueryResponse, SetRequest,
    SetResponse,
};
use jmap_proto::request::Invocation;
use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CORE};
use jmap_proto::{Id, State};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::client::Client;
use crate::contacts::demote_multi_element_parsed_blobs;
use crate::error::Error;
use crate::listing::Listing;
use crate::participant_roles::{refuses_role_members, with_role_members};
use crate::set::{expect_created, expect_destroyed, expect_updated};

const CAPABILITY_CALENDARS_PARSE: &str = "urn:ietf:params:jmap:calendars:parse";
const USING: &[&str] = &[CAPABILITY_CORE, CAPABILITY_CALENDARS];

fn is_invalid_arguments(error: &Error) -> bool {
    matches!(
        error,
        Error::Method(method)
            if method.error_type == jmap_proto::error::method::INVALID_ARGUMENTS
    )
}

/// The properties of a get that gives the texts of reminders (see [`Client::event_get`]).
const REMINDER_TEXTS: &[&str] = &["id", "alerts", "recurrenceOverrides"];

/// The ids of the events that can have a reminder text.
fn with_reminder_texts(response: &GetResponse<CalendarEvent>) -> Vec<Id> {
    let has_entries =
        |map: Option<&BTreeMap<String, Value>>| map.is_some_and(|map| !map.is_empty());
    response
        .list
        .iter()
        .filter(|event| {
            has_entries(event.alerts.as_ref()) || has_entries(event.recurrence_overrides.as_ref())
        })
        .filter_map(|event| event.id.clone())
        .collect()
}

/// Put the reminder texts of `named`, a get of [`REMINDER_TEXTS`] for `alerted`, into `response`.
fn add_reminder_texts(
    mut response: GetResponse<CalendarEvent>,
    named: GetResponse<CalendarEvent>,
    alerted: Vec<Id>,
) -> GetResponse<CalendarEvent> {
    let alerted: BTreeSet<Id> = alerted.into_iter().collect();
    let texts: BTreeMap<&Id, &CalendarEvent> = named
        .list
        .iter()
        .filter_map(|event| Some((event.id.as_ref()?, event)))
        .collect();
    let same_state = named.state == response.state;
    for mut event in std::mem::take(&mut response.list) {
        let Some(id) = event.id.clone().filter(|id| alerted.contains(id)) else {
            response.list.push(event);
            continue;
        };
        if named.not_found.contains(&id) {
            response.not_found.push(id);
            continue;
        }
        // With the same state, an entry that is missing now is an error, not a change.
        let texts = texts.get(&id).filter(|named| {
            !same_state
                || (has_entries_of(named.alerts.as_ref(), event.alerts.as_ref())
                    && has_entries_of(
                        named.recurrence_overrides.as_ref(),
                        event.recurrence_overrides.as_ref(),
                    ))
        });
        let Some(texts) = texts else {
            let bad = named.invalid.iter().find(|bad| bad.id == event.id);
            let reason = bad.map_or("the get of its reminder texts gives none", |bad| {
                bad.reason.as_str()
            });
            tracing::warn!(id = id.as_str(), reason, "an event is left out");
            response.invalid.push(InvalidObject::new(Some(id), reason));
            continue;
        };
        if same_alerts_but_text(event.alerts.as_ref(), texts.alerts.as_ref()) {
            event.alerts = texts.alerts.clone();
        }
        if same_overrides_but_text(
            event.recurrence_overrides.as_ref(),
            texts.recurrence_overrides.as_ref(),
        ) {
            event.recurrence_overrides = texts.recurrence_overrides.clone();
        }
        response.list.push(event);
    }
    response
}

impl Client {
    /// Fetch all calendars (`Calendar/get` with `ids: null`).
    pub fn calendars(&self, account_id: &Id) -> Result<Vec<Calendar>, Error> {
        let arguments =
            self.single_call(USING, "Calendar/get", &GetRequest::all(account_id.clone()))?;
        let response: GetResponse<Calendar> = serde_json::from_value(arguments)?;
        Ok(response.list)
    }

    /// Fetch calendars by ID (`Calendar/get`, draft-ietf-jmap-calendars-33 §4.2).
    pub fn calendar_get(
        &self,
        account_id: &Id,
        ids: &[Id],
    ) -> Result<GetResponse<Calendar>, Error> {
        let request = GetRequest::ids(account_id.clone(), ids.to_vec());
        let arguments = self.single_call(USING, "Calendar/get", &request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Create a calendar; returns the stored calendar (with server-set id).
    pub fn calendar_create(&self, account_id: &Id, calendar: &Calendar) -> Result<Calendar, Error> {
        let request =
            SetRequest::<Calendar>::new(account_id.clone()).create("new", calendar.clone());
        let response = self.calendar_set(&request)?;
        expect_created(&response, "new")
    }

    /// Destroy a calendar.
    pub fn calendar_destroy(&self, account_id: &Id, id: &Id) -> Result<(), Error> {
        let request = SetRequest::<Calendar>::new(account_id.clone()).destroy(id.clone());
        let response = self.calendar_set(&request)?;
        expect_destroyed(&response, id)
    }

    /// Apply a patch to a calendar (RFC 8620 PatchObject).
    pub fn calendar_update(&self, account_id: &Id, id: &Id, patch: Value) -> Result<(), Error> {
        let request = SetRequest::<Calendar>::new(account_id.clone()).update(id.clone(), patch);
        let response = self.calendar_set(&request)?;
        expect_updated(&response, id)
    }

    /// Modify calendars (`Calendar/set`, draft §4.3).
    pub fn calendar_set(
        &self,
        request: &SetRequest<Calendar>,
    ) -> Result<SetResponse<Calendar>, Error> {
        self.set_chunked(USING, "Calendar/set", request)
    }

    /// Modify calendars (`Calendar/set`, draft-ietf-jmap-calendars-33 §4.3, §4.4) with
    /// extra options such as `onDestroyRemoveContents` and `onSuccessSetIsDefault`.
    pub fn calendar_set_custom(
        &self,
        request: &CalendarSetRequest,
    ) -> Result<SetResponse<Calendar>, Error> {
        let arguments = self.single_call(USING, "Calendar/set", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Create a calendar event and return the stored record.
    pub fn event_create(
        &self,
        account_id: &Id,
        event: &CalendarEvent,
    ) -> Result<CalendarEvent, Error> {
        self.event_create_with_scheduling(account_id, event, false)
    }

    /// Create a calendar event and request participant invitations.
    ///
    /// Sends scheduling messages when `send_scheduling_messages` is true.
    /// Returns a [`SetError`] when the server refuses scheduling.
    pub fn event_create_with_scheduling(
        &self,
        account_id: &Id,
        event: &CalendarEvent,
        send_scheduling_messages: bool,
    ) -> Result<CalendarEvent, Error> {
        let request =
            SetRequest::<CalendarEvent>::new(account_id.clone()).create("new", event.clone());
        let response = self.event_set_with_scheduling(&request, send_scheduling_messages)?;
        expect_created(&response, "new")
    }

    /// Fetch calendar events by ID (RFC 8620 §2).
    ///
    /// Splits requests into chunks when IDs exceed `maxSizeRequest` or `maxObjectsInGet`.
    /// Executes at least one call when `ids` is empty.
    ///
    /// Stalwart leaves the `iCalendar` member of each alert (the text of a
    /// reminder) out when `properties` is null. It also leaves out the override
    /// keys below such a member, such as `alerts/k1/iCalendar`. Thus a second
    /// get names `alerts` and `recurrenceOverrides` for the events that have
    /// either, and its values replace the first ones if only the texts differ.
    /// An event for which the second get gives no usable answer goes to
    /// [`GetResponse::invalid`], because a save could remove the texts.
    ///
    /// Each event is parsed on its own: one that does not parse or has no id
    /// goes to [`GetResponse::invalid`], and the others stay usable.
    pub fn event_get(
        &self,
        account_id: &Id,
        ids: &[Id],
    ) -> Result<GetResponse<CalendarEvent>, Error> {
        let response = self.get_chunked_each(
            &[CAPABILITY_CORE, CAPABILITY_CALENDARS],
            "CalendarEvent/get",
            account_id,
            ids,
            None,
            |event: &CalendarEvent| event.id.as_ref(),
        )?;
        self.read_reminder_texts(account_id, response)
    }

    /// Adds the texts of reminders to `response` (see [`Self::event_get`]).
    fn read_reminder_texts(
        &self,
        account_id: &Id,
        response: GetResponse<CalendarEvent>,
    ) -> Result<GetResponse<CalendarEvent>, Error> {
        let alerted = with_reminder_texts(&response);
        if alerted.is_empty() {
            return Ok(response);
        }
        let named: GetResponse<CalendarEvent> = self.get_chunked_each(
            &[CAPABILITY_CORE, CAPABILITY_CALENDARS],
            "CalendarEvent/get",
            account_id,
            &alerted,
            Some(REMINDER_TEXTS),
            |event: &CalendarEvent| event.id.as_ref(),
        )?;
        Ok(add_reminder_texts(response, named, alerted))
    }

    /// Fetch the `iCalendar` member of one event. Stalwart sends it only to a get that names it.
    ///
    /// `None` means that the event has no such member or is gone. An answer
    /// that does not tell is an error, so that a save does not replace the member.
    pub fn event_icalendar_member(&self, account_id: &Id, id: &Id) -> Result<Option<Value>, Error> {
        let response: GetResponse<CalendarEvent> = self.get_chunked(
            &[CAPABILITY_CORE, CAPABILITY_CALENDARS],
            "CalendarEvent/get",
            account_id,
            std::slice::from_ref(id),
            Some(&["id", "iCalendar"]),
            |event: &CalendarEvent| event.id.as_ref(),
        )?;
        let found = response
            .list
            .into_iter()
            .find(|event| event.id.as_ref() == Some(id));
        let member = match found {
            Some(mut event) => event.extra.remove("iCalendar"),
            None if response.not_found.contains(id) => None,
            None => {
                return Err(Error::Protocol(format!(
                    "CalendarEvent/get did not answer for {id}"
                )));
            }
        };
        match member {
            None | Some(Value::Null | Value::Object(_)) => Ok(member),
            Some(_) => Err(Error::Protocol(format!(
                "CalendarEvent/get returned {id} with an iCalendar member that is not an object"
            ))),
        }
    }

    /// Fetch all calendar events in the account (`CalendarEvent/get` with `ids: null`, RFC 8620 §5.1, RFC 8984).
    pub fn events(&self, account_id: &Id) -> Result<Vec<CalendarEvent>, Error> {
        let arguments = self.single_call(
            USING,
            "CalendarEvent/get",
            &GetRequest::all(account_id.clone()),
        )?;
        let response: GetResponse<CalendarEvent> = serde_json::from_value(arguments)?;
        Ok(response.list)
    }

    /// Fetch the current `CalendarEvent` state string.
    pub fn calendar_event_state(&self, account_id: &Id) -> Result<jmap_proto::State, Error> {
        Ok(self.event_get(account_id, &[])?.state)
    }

    /// Apply a patch to a calendar event (RFC 8620 PatchObject).
    pub fn event_update(&self, account_id: &Id, id: &Id, patch: Value) -> Result<(), Error> {
        self.event_update_with_scheduling(account_id, id, patch, false)
    }

    /// Update a calendar event and request participant notifications.
    ///
    /// Sends scheduling updates when `send_scheduling_messages` is true.
    pub fn event_update_with_scheduling(
        &self,
        account_id: &Id,
        id: &Id,
        patch: Value,
        send_scheduling_messages: bool,
    ) -> Result<(), Error> {
        let request =
            SetRequest::<CalendarEvent>::new(account_id.clone()).update(id.clone(), patch);
        let response = self.event_set_with_scheduling(&request, send_scheduling_messages)?;
        expect_updated(&response, id)
    }

    /// Destroy a calendar event.
    pub fn event_destroy(&self, account_id: &Id, id: &Id) -> Result<(), Error> {
        self.event_destroy_with_scheduling(account_id, id, false)
    }

    /// Destroy a calendar event and request cancellation messages.
    ///
    /// Sends cancellation notices when `send_scheduling_messages` is true.
    pub fn event_destroy_with_scheduling(
        &self,
        account_id: &Id,
        id: &Id,
        send_scheduling_messages: bool,
    ) -> Result<(), Error> {
        let request = SetRequest::<CalendarEvent>::new(account_id.clone()).destroy(id.clone());
        let response = self.event_set_with_scheduling(&request, send_scheduling_messages)?;
        expect_destroyed(&response, id)
    }

    /// Parse an uploaded iCalendar blob into a [`CalendarEvent`] (draft-ietf-jmap-calendars §5.7).
    ///
    /// Accepts single-element array responses.
    /// Marks blobs with multiple distinct events as not parsable.
    pub fn event_parse(
        &self,
        request: &CalendarEventParseRequest,
    ) -> Result<CalendarEventParseResponse, Error> {
        let mut using = vec![CAPABILITY_CORE, CAPABILITY_CALENDARS];
        if self
            .session()
            .capabilities
            .contains_key(CAPABILITY_CALENDARS_PARSE)
        {
            using.push(CAPABILITY_CALENDARS_PARSE);
        }
        let mut arguments = self.single_call(&using, "CalendarEvent/parse", request)?;
        demote_multi_element_parsed_blobs(&mut arguments);
        Ok(serde_json::from_value(arguments)?)
    }

    /// `CalendarEvent/query`: matching event ids (sorted by start).
    pub fn event_query(
        &self,
        account_id: &Id,
        filter: CalendarEventQueryFilter,
    ) -> Result<QueryResponse, Error> {
        let request = QueryRequest::new(account_id.clone()).filter(filter);
        let arguments = self.single_call(USING, "CalendarEvent/query", &request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Query calendar events with full query parameters (filter, sort, position, limit, calculateTotal).
    pub fn event_query_request(
        &self,
        request: &QueryRequest<CalendarEventQueryFilter>,
    ) -> Result<QueryResponse, Error> {
        let arguments = self.single_call(USING, "CalendarEvent/query", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// `CalendarEvent/query`: all matching event ids, on all pages of the server.
    pub fn event_query_every_id(
        &self,
        account_id: &Id,
        filter: CalendarEventQueryFilter,
    ) -> Result<Vec<Id>, Error> {
        self.query_every_id(USING, "CalendarEvent/query", account_id, filter, None)
    }

    /// Lists every event that matches `filter`, with the state from before the list.
    ///
    /// The objects are as from [`Self::event_get`]. A list of up to `maxObjectsInGet` events
    /// needs one request, and one more when an event can have a reminder.
    pub fn event_list(
        &self,
        account_id: &Id,
        filter: CalendarEventQueryFilter,
    ) -> Result<Listing<CalendarEvent>, Error> {
        let mut listing = self.list_with_objects(
            USING,
            "CalendarEvent",
            account_id,
            filter,
            |event: &CalendarEvent| event.id.as_ref(),
        )?;
        listing.objects = self.read_reminder_texts(account_id, listing.objects)?;
        Ok(listing)
    }

    /// Copy calendar events across accounts (`CalendarEvent/copy`, draft-ietf-jmap-calendars-33 §5.7).
    pub fn event_copy(
        &self,
        request: &CopyRequest<CalendarEvent>,
    ) -> Result<CopyResponse<CalendarEvent>, Error> {
        let arguments = self.single_call(USING, "CalendarEvent/copy", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Query changes for calendar events (`CalendarEvent/queryChanges`, draft-ietf-jmap-calendars-33 §5.6).
    pub fn event_query_changes(
        &self,
        request: &QueryChangesRequest<CalendarEventQueryFilter>,
    ) -> Result<QueryChangesResponse, Error> {
        let arguments = self.single_call(USING, "CalendarEvent/queryChanges", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Modify calendar events (`CalendarEvent/set`, draft-ietf-jmap-calendars §5.9).
    ///
    /// Supports the `sendSchedulingMessages` parameter for iTIP scheduling.
    pub fn event_set(
        &self,
        request: &CalendarEventSetRequest,
    ) -> Result<SetResponse<CalendarEvent>, Error> {
        let limit = self
            .session()
            .max_objects_in_set()
            .and_then(|l| usize::try_from(l).ok());

        crate::set::execute_set_chunked(&request.set, limit, |chunk_set, created_ids| {
            let chunk_req = if let Some(send) = request.send_scheduling_messages {
                CalendarEventSetRequest::new(chunk_set.clone()).send_scheduling_messages(send)
            } else {
                CalendarEventSetRequest::new(chunk_set.clone())
            };
            let arguments = self.single_call_with_created_ids(
                USING,
                "CalendarEvent/set",
                &chunk_req,
                created_ids,
            )?;
            Ok(serde_json::from_value(arguments)?)
        })
    }

    /// Modify calendar events (`CalendarEvent/set`, draft-ietf-jmap-calendars §5.9)
    /// with explicit control over `sendSchedulingMessages`.
    ///
    /// When `send_scheduling_messages` is true, every chunk sends
    /// `"sendSchedulingMessages": true` and returns any server refusal as an error.
    /// When false, sends `"sendSchedulingMessages": false` explicitly so servers that
    /// schedule when the argument is absent (such as Cyrus 3.13) stay quiet. If a
    /// server without scheduling refuses the argument with `invalidArguments`
    /// (RFC 8620 §3.9), retries the chunk once without `sendSchedulingMessages` and
    /// caches that refusal for subsequent quiet calls on this client.
    ///
    /// Each `roles` of a participant goes out with the `isOwner` and `role` that replace it
    /// (jscalendarbis-25 §3.4.6). If the server refuses these, the call goes out again without
    /// them, and later calls on this client leave them out.
    pub fn event_set_with_scheduling(
        &self,
        request: &SetRequest<CalendarEvent>,
        send_scheduling_messages: bool,
    ) -> Result<SetResponse<CalendarEvent>, Error> {
        let limit = self
            .session()
            .max_objects_in_set()
            .and_then(|l| usize::try_from(l).ok());

        crate::set::execute_set_chunked(request, limit, |chunk_set, created_ids| {
            let (arguments, _) =
                self.event_set_call(chunk_set, Some(send_scheduling_messages), created_ids, &[])?;
            Ok(serde_json::from_value(arguments)?)
        })
    }

    /// One `CalendarEvent/set` call, with `reads` after it in the same request.
    ///
    /// See [`Self::event_set_with_scheduling`] for what a server can refuse.
    fn event_set_call(
        &self,
        set: &SetRequest<CalendarEvent>,
        send_scheduling_messages: Option<bool>,
        created_ids: &BTreeMap<Id, Id>,
        reads: &[Invocation],
    ) -> Result<(Value, Vec<Invocation>), Error> {
        let send = |set: &_| self.event_set_once(set, send_scheduling_messages, created_ids, reads);
        if self.role_members_refused.load(Ordering::Relaxed) {
            return send(set);
        }
        let Some(both_forms) = with_role_members(set) else {
            return send(set);
        };
        let answer = send(&both_forms)?;
        if !refuses_role_members(&answer.0) {
            return Ok(answer);
        }
        tracing::debug!("server refused isOwner or role of a participant; retrying without them");
        self.role_members_refused.store(true, Ordering::Relaxed);
        send(set)
    }

    fn event_set_once(
        &self,
        set: &SetRequest<CalendarEvent>,
        send_scheduling_messages: Option<bool>,
        created_ids: &BTreeMap<Id, Id>,
        reads: &[Invocation],
    ) -> Result<(Value, Vec<Invocation>), Error> {
        let mut request = CalendarEventSetRequest::new(set.clone());
        request.send_scheduling_messages = send_scheduling_messages;
        let method = "CalendarEvent/set";
        if send_scheduling_messages != Some(false) {
            return self.call_with_reads(USING, method, &request, created_ids, reads, |_| false);
        }
        if !self
            .send_scheduling_messages_refused
            .load(Ordering::Relaxed)
        {
            match self.call_with_reads(
                USING,
                method,
                &request,
                created_ids,
                reads,
                is_invalid_arguments,
            ) {
                Err(error) if is_invalid_arguments(&error) => tracing::debug!(
                    %error,
                    "server refused sendSchedulingMessages: false; retrying without it"
                ),
                answer => return answer,
            }
        }
        request.send_scheduling_messages = None;
        let answer =
            self.call_with_reads(USING, method, &request, created_ids, reads, |_| false)?;
        self.send_scheduling_messages_refused
            .store(true, Ordering::Relaxed);
        Ok(answer)
    }

    /// Create or update one event, and read it back in the same request (RFC 8620 §3.7).
    ///
    /// The event is `None` when the request does not have exactly one create or update, when the
    /// server does not take the calls in one request, or when the read gives no usable answer.
    /// The write is then still done, and the caller reads the event with [`Self::event_get`].
    ///
    /// Unlike [`Self::event_set`], it does not split a request with more objects than the
    /// `maxObjectsInSet` of the server.
    ///
    /// With `sendSchedulingMessages: false` this follows [`Self::event_set_with_scheduling`].
    pub fn event_set_and_get(
        &self,
        request: &CalendarEventSetRequest,
    ) -> Result<(SetResponse<CalendarEvent>, Option<CalendarEvent>), Error> {
        let set = &request.set;
        let uid_of = |event: &CalendarEvent| event.uid.clone();
        let read_back = self
            .read_back("CalendarEvent", set, uid_of, &[None, Some(REMINDER_TEXTS)])
            .unwrap_or_default();
        let (arguments, answers) = self.event_set_call(
            set,
            request.send_scheduling_messages,
            &BTreeMap::new(),
            &read_back.calls,
        )?;
        let response: SetResponse<CalendarEvent> = serde_json::from_value(arguments)?;
        let event = read_back
            .object_of(0, &answers, &response, |event| event.id.as_ref())
            .and_then(|full| {
                let alerted = with_reminder_texts(&full);
                if alerted.is_empty() {
                    return Some(full);
                }
                let named =
                    read_back.object_of(1, &answers, &response, |event| event.id.as_ref())?;
                Some(add_reminder_texts(full, named, alerted))
            })
            .and_then(|mut full| full.list.pop());
        Ok((response, event))
    }

    /// Fetch all calendar event notifications for this account (draft-ietf-jmap-calendars §8).
    ///
    /// Notifications report remote changes on shared calendars.
    pub fn calendar_event_notifications(
        &self,
        account_id: &Id,
    ) -> Result<Vec<CalendarEventNotification>, Error> {
        let arguments = self.single_call(
            USING,
            "CalendarEventNotification/get",
            &GetRequest::all(account_id.clone()),
        )?;
        let response: GetResponse<CalendarEventNotification> = serde_json::from_value(arguments)?;
        Ok(response.list)
    }

    /// Resolve `CalendarEventNotification` ids matching `filter`
    /// (`CalendarEventNotification/query`, draft §8).
    pub fn calendar_event_notification_query(
        &self,
        account_id: &Id,
        filter: CalendarEventNotificationQueryFilter,
    ) -> Result<Vec<Id>, Error> {
        let request = QueryRequest::new(account_id.clone()).filter(filter);
        let arguments = self.single_call(USING, "CalendarEventNotification/query", &request)?;
        let response: QueryResponse = serde_json::from_value(arguments)?;
        Ok(response.ids)
    }

    /// Dismiss a calendar event notification.
    ///
    /// Destroy is the only supported mutation on notifications (draft §8).
    pub fn calendar_event_notification_destroy(
        &self,
        account_id: &Id,
        id: &Id,
    ) -> Result<(), Error> {
        let request =
            SetRequest::<CalendarEventNotification>::new(account_id.clone()).destroy(id.clone());
        let arguments = self.single_call(USING, "CalendarEventNotification/set", &request)?;
        let response: SetResponse<CalendarEventNotification> = serde_json::from_value(arguments)?;
        if response
            .destroyed
            .as_ref()
            .is_some_and(|destroyed| destroyed.contains(id))
        {
            return Ok(());
        }
        if let Some(err) = response.not_destroyed.as_ref().and_then(|map| map.get(id)) {
            return Err(Error::Set(err.clone()));
        }
        // Treat omitted IDs as notFound.
        Err(Error::Set(SetError::new("notFound")))
    }

    /// Request changes for calendars (`Calendar/changes`, draft-ietf-jmap-calendars-33 §4.3).
    pub fn calendar_changes(
        &self,
        account_id: &Id,
        since_state: &State,
    ) -> Result<ChangesResponse, Error> {
        self.changes(account_id, "Calendar", since_state)
    }

    /// Request changes for calendar events (`CalendarEvent/changes`, draft-ietf-jmap-calendars-33 §5.4).
    pub fn event_changes(
        &self,
        account_id: &Id,
        since_state: &State,
    ) -> Result<ChangesResponse, Error> {
        self.changes(account_id, "CalendarEvent", since_state)
    }

    /// Request changes for participant identities (`ParticipantIdentity/changes`, draft-ietf-jmap-calendars-33 §3.3).
    pub fn participant_identity_changes(
        &self,
        account_id: &Id,
        since_state: &State,
    ) -> Result<ChangesResponse, Error> {
        self.changes(account_id, "ParticipantIdentity", since_state)
    }

    /// Request changes for calendar event notifications (`CalendarEventNotification/changes`, draft-ietf-jmap-calendars-33 §7.3).
    pub fn calendar_event_notification_changes(
        &self,
        account_id: &Id,
        since_state: &State,
    ) -> Result<ChangesResponse, Error> {
        self.changes(account_id, "CalendarEventNotification", since_state)
    }

    /// Fetch all participant identities (`ParticipantIdentity/get`, draft-ietf-jmap-calendars §3.1).
    ///
    /// Returns an empty list if the server answers `unknownMethod`.
    pub fn participant_identities(
        &self,
        account_id: &Id,
    ) -> Result<Vec<ParticipantIdentity>, Error> {
        let arguments = match self.single_call_expecting(
            USING,
            "ParticipantIdentity/get",
            &GetRequest::all(account_id.clone()),
            Error::is_unknown_method,
        ) {
            Ok(arguments) => arguments,
            Err(err) if err.is_unknown_method() => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let response: ParticipantIdentityGetResponse = serde_json::from_value(arguments)?;
        Ok(response.list)
    }

    /// Create a participant identity; returns the stored identity (with
    /// server-set `id` and `isDefault`).
    pub fn participant_identity_create(
        &self,
        account_id: &Id,
        identity: &ParticipantIdentity,
    ) -> Result<ParticipantIdentity, Error> {
        let request = ParticipantIdentitySetRequest::new(
            SetRequest::<ParticipantIdentity>::new(account_id.clone())
                .create("new", identity.clone()),
        );
        let response = self.participant_identity_set(&request)?;
        expect_created(&response, "new")
    }

    /// Apply a patch to a participant identity (RFC 8620 PatchObject).
    pub fn participant_identity_update(
        &self,
        account_id: &Id,
        id: &Id,
        patch: Value,
    ) -> Result<(), Error> {
        let request = ParticipantIdentitySetRequest::new(
            SetRequest::<ParticipantIdentity>::new(account_id.clone()).update(id.clone(), patch),
        );
        let response = self.participant_identity_set(&request)?;
        expect_updated(&response, id)
    }

    /// Destroy a participant identity.
    ///
    /// Fails with `cannotDestroyDefault` if the identity is default.
    pub fn participant_identity_destroy(&self, account_id: &Id, id: &Id) -> Result<(), Error> {
        let request = ParticipantIdentitySetRequest::new(
            SetRequest::<ParticipantIdentity>::new(account_id.clone()).destroy(id.clone()),
        );
        let response = self.participant_identity_set(&request)?;
        expect_destroyed(&response, id)
    }

    /// Make an identity the default participant identity (draft-ietf-jmap-calendars §3.2).
    ///
    /// Demotes the previous default identity.
    pub fn participant_identity_set_default(&self, account_id: &Id, id: &Id) -> Result<(), Error> {
        let request = ParticipantIdentitySetRequest::new(SetRequest::new(account_id.clone()))
            .setting_default(id.to_string());
        self.participant_identity_set(&request)?;
        Ok(())
    }

    fn participant_identity_set(
        &self,
        request: &ParticipantIdentitySetRequest,
    ) -> Result<SetResponse<ParticipantIdentity>, Error> {
        let limit = self
            .session()
            .max_objects_in_set()
            .and_then(|l| usize::try_from(l).ok());

        crate::set::execute_set_chunked(&request.set, limit, |chunk_set, created_ids| {
            let mut chunk_req = ParticipantIdentitySetRequest::new(chunk_set.clone());
            chunk_req.on_success_set_is_default = request.on_success_set_is_default.clone();
            let arguments = self.single_call_with_created_ids(
                USING,
                "ParticipantIdentity/set",
                &chunk_req,
                created_ids,
            )?;
            Ok(serde_json::from_value(arguments)?)
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParticipantIdentityGetResponse {
    #[serde(default)]
    list: Vec<ParticipantIdentity>,
}

/// Whether `named` has each entry of `first`, as an object if it is one in `first`.
fn has_entries_of(
    named: Option<&BTreeMap<String, Value>>,
    first: Option<&BTreeMap<String, Value>>,
) -> bool {
    first.into_iter().flatten().all(|(key, value)| {
        named
            .and_then(|named| named.get(key))
            .is_some_and(|named| named.is_object() || !value.is_object())
    })
}

/// Whether `named` holds the alerts of `first` and differs from it only in
/// `iCalendar` members. A change between the two gets keeps the first alerts,
/// which match the rest of the event and the state of the response.
fn same_alerts_but_text(
    first: Option<&BTreeMap<String, Value>>,
    named: Option<&BTreeMap<String, Value>>,
) -> bool {
    let without_text = |alerts: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
        alerts
            .iter()
            .map(|(key, alert)| {
                let mut alert = alert.clone();
                if let Some(alert) = alert.as_object_mut() {
                    alert.remove("iCalendar");
                }
                (key.clone(), alert)
            })
            .collect()
    };
    match (first, named) {
        (Some(first), Some(named)) => without_text(first) == without_text(named),
        _ => false,
    }
}

/// Whether `named` holds the recurrence overrides of `first` and differs from
/// it only in the texts of reminders: override keys below an alert's
/// `iCalendar` member, and the `iCalendar` member of an alert that an override
/// states whole.
fn same_overrides_but_text(
    first: Option<&BTreeMap<String, Value>>,
    named: Option<&BTreeMap<String, Value>>,
) -> bool {
    let without_text = |overrides: &BTreeMap<String, Value>| -> BTreeMap<String, Value> {
        overrides
            .iter()
            .map(|(id, patch)| {
                let mut patch = patch.clone();
                if let Some(patch) = patch.as_object_mut() {
                    remove_alert_texts(patch);
                }
                (id.clone(), patch)
            })
            .collect()
    };
    match (first, named) {
        (Some(first), Some(named)) => without_text(first) == without_text(named),
        _ => false,
    }
}

/// Removes the reminder texts from one override patch (RFC 8984 §4.3.5).
fn remove_alert_texts(patch: &mut Map<String, Value>) {
    patch.retain(|key, _| {
        let mut tokens = key.split('/');
        !(tokens.next() == Some("alerts") && tokens.nth(1) == Some("iCalendar"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn overrides(patch: Value) -> BTreeMap<String, Value> {
        [("2026-01-22T09:00:00".to_owned(), patch)].into()
    }

    #[test]
    fn overrides_that_differ_only_in_a_reminder_text_are_the_same() {
        let first = overrides(json!({"start": "2026-01-22T10:00:00"}));
        let named = overrides(json!({
            "start": "2026-01-22T10:00:00",
            "alerts/k1/iCalendar": {"name": "valarm", "properties": []},
        }));
        assert!(same_overrides_but_text(Some(&first), Some(&named)));

        let first = overrides(json!({"alerts": {"k1": {"action": "display"}}}));
        let named = overrides(json!({"alerts": {"k1": {"action": "display", "iCalendar": {}}}}));
        assert!(same_overrides_but_text(Some(&first), Some(&named)));

        let first = overrides(json!({"alerts/k1": {"action": "display"}}));
        let named = overrides(json!({"alerts/k1": {"action": "display", "iCalendar": {}}}));
        assert!(same_overrides_but_text(Some(&first), Some(&named)));
    }

    #[test]
    fn overrides_that_differ_in_more_than_a_reminder_text_are_not_the_same() {
        // A change between the two gets keeps the first overrides.
        let first = overrides(json!({"start": "2026-01-22T10:00:00"}));
        let named = overrides(json!({
            "start": "2026-01-22T11:00:00",
            "alerts/k1/iCalendar": {"name": "valarm", "properties": []},
        }));
        assert!(!same_overrides_but_text(Some(&first), Some(&named)));
        let named = overrides(json!({"title": "Moved", "start": "2026-01-22T10:00:00"}));
        assert!(!same_overrides_but_text(Some(&first), Some(&named)));
        let named = overrides(json!({"start": "2026-01-22T10:00:00", "alerts/k1/action": "email"}));
        assert!(!same_overrides_but_text(Some(&first), Some(&named)));
        assert!(!same_overrides_but_text(Some(&first), None));
    }
}
