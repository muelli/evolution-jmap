// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An event that the user moves or copies here from another calendar.
//!
//! A server can permit a uid only one time in an account (Stalwart does). Thus a second
//! calendar of the same account cannot get a new event with the uid of the first one.
//! A moved event joins this calendar: it gets one more entry in `calendarIds`. The removal
//! from the old calendar then changes that entry only. A copied event gets a new uid.

use std::collections::BTreeMap;

use jmap_client::expect_updated;
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarEventQueryFilter, CalendarsCapability};
use jmap_proto::methods::SetRequest;
use jmap_proto::session::CAPABILITY_CALENDARS;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value, json};

use crate::{CalSync, Itip, SyncError, WRITE_TRIES};

/// How a moved or copied event gets into this calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transfer {
    /// The event of the account with this id joins this calendar.
    Join(String),
    /// The event is a new one with this uid.
    Copy(String),
    /// The account does not have the event, or a different one has its uid.
    Create,
}

/// Whether a program made `uid` for a copy, as `e_util_generate_uid` does.
pub fn is_generated_uid(uid: &str) -> bool {
    uid.len() == 40 && uid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl CalSync {
    /// Finds out how the event `uid` gets into this calendar.
    ///
    /// `given` is the `UID` that Evolution used: the id of a moved event, or a new uid for a
    /// copy. `sent` is the uid in an earlier create of the event that got no answer. The server
    /// can have that event. It has the uid of the original if the original was gone.
    pub fn transfer(
        &self,
        uid: &str,
        given: &str,
        sent: Option<&str>,
    ) -> Result<Transfer, SyncError> {
        if is_generated_uid(given)
            && let Some(sent) = sent
            && self.holding(sent)?.is_some()
        {
            return Ok(Transfer::Copy(sent.to_owned()));
        }
        let filter = CalendarEventQueryFilter::default().uid(uid);
        let ids = self.client.event_query(&self.account_id, filter)?.ids;
        Ok(match ids.as_slice() {
            [] => Transfer::Create,
            [id] if id.as_str() == given => Transfer::Join(given.to_owned()),
            _ if is_generated_uid(given) => Transfer::Copy(given.to_owned()),
            _ => Transfer::Create,
        })
    }

    /// The id of the only event of the account with the uid `uid`.
    pub fn in_account(&self, uid: &str) -> Result<Option<String>, SyncError> {
        let filter = CalendarEventQueryFilter::default().uid(uid);
        let ids = self.client.event_query(&self.account_id, filter)?.ids;
        Ok(match ids.as_slice() {
            [id] => Some(id.to_string()),
            _ => None,
        })
    }

    /// Removes the event `id` from this calendar when it waits to join the calendar `to`.
    ///
    /// An offline move is a new event there and a deletion here. If the deletion goes to the
    /// server first, it must not destroy the event: the guests get a CANCEL then. Thus this
    /// moves the event, and the upload of the other calendar finds it there.
    pub fn remove_moved(&self, id: &str, to: &str, itip: Itip) -> Result<(), SyncError> {
        for tries in (0..WRITE_TRIES).rev() {
            let (event, state) = match self.fetch_with_state(id) {
                Err(SyncError::NotFound(_)) => break,
                read => read?,
            };
            let calendars = event.calendar_ids.iter().flatten();
            let mut held = calendars.filter(|(_, held)| **held).map(|(id, _)| id);
            // In another calendar, the event stays without this change.
            if held.any(|id| *id != self.calendar_id) {
                break;
            }
            tracing::debug!(id, to, "moving the event to the calendar that waits for it");
            let id = Id::from(id);
            let set = SetRequest::<CalendarEvent>::new(self.account_id.clone())
                .update(id.clone(), json!({ "calendarIds": { to: true } }))
                .if_in_state(state);
            let moved = self
                .client
                .event_set_with_scheduling(&set, false)
                .and_then(|response| expect_updated(&response, &id));
            match moved {
                Err(error) if tries > 0 && error.is_state_mismatch() => {}
                moved => return Ok(moved?),
            }
        }
        self.remove_component_with(id, itip)
    }

    /// Whether the event `id` is in this calendar and in no other one.
    pub fn is_only_here(&self, id: &str) -> Result<bool, SyncError> {
        let event = match self.fetch_with_state(id) {
            Err(SyncError::NotFound(_)) => return Ok(false),
            read => read?.0,
        };
        let calendars = event.calendar_ids.iter().flatten();
        let mut held = calendars.filter(|(_, held)| **held).map(|(id, _)| id);
        Ok(held.next() == Some(&self.calendar_id) && held.next().is_none())
    }

    /// The change of `calendarIds` that adds this calendar to `current`.
    pub(crate) fn join_calendar(&self, patch: &mut Map<String, Value>, current: &CalendarEvent) {
        let calendars = current.calendar_ids.as_ref();
        if calendars.and_then(|ids| ids.get(&self.calendar_id)) == Some(&true) {
            return;
        }
        let id = self.calendar_id.as_str();
        if calendars.is_none() || self.max_calendars_per_event() == Some(1) {
            patch.insert("calendarIds".to_owned(), json!({ id: true }));
        } else {
            let path = format!("calendarIds/{}", escape_pointer_segment(id));
            patch.insert(path, Value::Bool(true));
        }
    }

    /// The server's `maxCalendarsPerEvent` for this account.
    fn max_calendars_per_event(&self) -> Option<u64> {
        let session = self.client.session();
        let account = session.accounts.get(&self.account_id)?;
        let capability = account.account_capabilities.get(CAPABILITY_CALENDARS)?;
        serde_json::from_value::<CalendarsCapability>(capability.clone())
            .ok()?
            .max_calendars_per_event
    }
}

/// `moved` with the occurrences of `shown` that its text does not have. `shown` is the event
/// as iCalendar gives it.
///
/// Evolution first gives the series alone, and then each changed occurrence. A series with a
/// different time or rule has other dates, so it does not get them.
pub(crate) fn with_occurrences_of(
    shown: &CalendarEvent,
    moved: &CalendarEvent,
) -> Option<CalendarEvent> {
    if shown.start != moved.start
        || shown.time_zone != moved.time_zone
        || shown.recurrence_rule != moved.recurrence_rule
    {
        return None;
    }
    let mut overrides: BTreeMap<_, _> = shown.recurrence_overrides.clone()?;
    overrides.extend(moved.recurrence_overrides.clone().unwrap_or_default());
    let mut whole = moved.clone();
    whole.recurrence_overrides = Some(overrides);
    Some(whole)
}

/// Whether `id` is in `calendar`, as far as `event` tells.
pub(crate) fn is_in(event: &CalendarEvent, calendar: &Id) -> bool {
    event
        .calendar_ids
        .as_ref()
        .is_none_or(|ids| ids.get(calendar) == Some(&true))
}
