// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Determines who sends meeting invitations: the server always does.
//!
//! Evolution never sends them itself. The user can suppress the message for one change.

use std::ffi::CStr;

use eds_sys::{E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, ECalOperationFlags};
use jmap_cal_sync::{Itip, is_cancellation, is_import, without_mailto};
use jmap_proto::calendars::ParticipantIdentity;

/// Static capability indicating the backend creates messages.
pub const CREATE_MESSAGES: &str = "create-messages";

/// Static capability indicating the backend saves schedules.
pub const SAVE_SCHEDULES: &str = "save-schedules";

/// Static capability indicating the backend supports suppression on removal.
pub const ITIP_SUPPRESS_ON_REMOVE_SUPPORTED: &str = "itip-suppress-on-remove-supported";

/// Static capability indicating repeating `VALARM`s (`REPEAT`/`DURATION`) are not supported.
pub const NO_ALARM_REPEAT: &str = "no-alarm-repeat";

/// Static capability indicating `ACTION:PROCEDURE` reminders are not supported.
pub const NO_PROCEDURE_ALARMS: &str = "no-procedure-alarms";

/// Static capability indicating `E_CAL_OBJ_MOD_THIS_AND_PRIOR` edits are not supported.
pub const NO_THISANDPRIOR: &str = "no-thisandprior";

/// Static capability indicating each event can have its own colour (`COLOR`).
pub const COMPONENT_COLOR: &str = "component-color";

/// Backend capabilities property name (`CLIENT_BACKEND_PROPERTY_CAPABILITIES`).
pub const CAPABILITIES_PROPERTY: &CStr = c"capabilities";

/// Backend calendar email address property name (`E_CAL_BACKEND_PROPERTY_CAL_EMAIL_ADDRESS`).
pub const CAL_EMAIL_ADDRESS_PROPERTY: &CStr = c"cal-email-address";

/// Static capabilities added by the JMAP calendar backend.
///
/// Server scheduling capabilities prevent Evolution from sending duplicate iTIP
/// messages. The `no-*` capabilities hide the program reminder, alarm repeats, and
/// `THISANDPRIOR` edits that JSCalendar and `ECalMetaBackend` do not support,
/// preventing silent data loss when saving. Sound and mail reminders are kept,
/// so the editor offers them. `no-thisandfuture` is intentionally
/// omitted because `ECalMetaBackend` splits recurring series on `THIS_AND_FUTURE`.
/// `component-color` makes the event editor show the colour of one event.
pub const BACKEND_CAPABILITIES: [&str; 7] = [
    CREATE_MESSAGES,
    SAVE_SCHEDULES,
    ITIP_SUPPRESS_ON_REMOVE_SUPPORTED,
    NO_ALARM_REPEAT,
    NO_PROCEDURE_ALARMS,
    NO_THISANDPRIOR,
    COMPONENT_COLOR,
];

/// Returns the inherited capability list with JMAP calendar capabilities and the
/// version capability ([`jmap_backend_core::version::capability`]) added.
pub fn capabilities(inherited: Option<&str>) -> String {
    let version = jmap_backend_core::version::capability();
    let mut caps: Vec<&str> = inherited
        .unwrap_or_default()
        .split(',')
        .filter(|cap| !cap.is_empty())
        .collect();
    for cap in BACKEND_CAPABILITIES {
        if !caps.contains(&cap) {
            caps.push(cap);
        }
    }
    caps.push(&version);
    caps.join(",")
}

/// Extracts a bare email address from a `mailto:` URI or email string.
///
/// Strips leading `mailto:` (case-insensitive), ignores RFC 6068 query parameters,
/// and rejects strings that are not email-shaped (such as bare login names).
pub fn normalize_calendar_email(raw: &str) -> Option<String> {
    let without_scheme = without_mailto(raw.trim());
    let address = without_scheme
        .split_once('?')
        .map_or(without_scheme, |(addr, _)| addr)
        .trim();
    let (local, domain) = address.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
        || address.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(address.to_owned())
}

fn identity_email(identity: &ParticipantIdentity) -> Option<String> {
    if let Some(addr) = identity
        .calendar_address
        .as_deref()
        .and_then(normalize_calendar_email)
    {
        return Some(addr);
    }
    let send_to = identity.send_to.as_ref()?;
    if let Some(addr) = send_to
        .get("imip")
        .map(String::as_str)
        .and_then(normalize_calendar_email)
    {
        return Some(addr);
    }
    send_to
        .values()
        .find_map(|value| normalize_calendar_email(value))
}

/// Resolves the calendar owner email address for `E_CAL_BACKEND_PROPERTY_CAL_EMAIL_ADDRESS`.
///
/// Prefers the default `ParticipantIdentity`, then any other `ParticipantIdentity`,
/// then an email-shaped JMAP session username, and finally an email-shaped source user.
pub fn preferred_email_address(
    identities: &[ParticipantIdentity],
    session_username: Option<&str>,
    source_user: Option<&str>,
) -> Option<String> {
    identities
        .iter()
        .filter(|id| id.is_default == Some(true))
        .find_map(identity_email)
        .or_else(|| {
            identities
                .iter()
                .filter(|id| id.is_default != Some(true))
                .find_map(identity_email)
        })
        .or_else(|| session_username.and_then(normalize_calendar_email))
        .or_else(|| source_user.and_then(normalize_calendar_email))
}

/// Marks a received change in its opflags. EDS defines bits 0 to 4 only.
///
/// EDS keeps the opflags of a queued offline change and uploads with them later.
const RECEIVED: ECalOperationFlags = 1 << 30;

/// Marks a received change whose iTip method is not a real invitation: absent
/// or `PUBLISH` (RFC 5546 1.4), the shape of a plain import or backup
/// restore. Such a change never earns a reply, whatever the other flags say.
const IMPORTED: ECalOperationFlags = 1 << 29;

/// Marks a received change from a CANCEL of the meeting ([`is_cancellation`]).
const CANCELLED: ECalOperationFlags = 1 << 28;

/// Determines whether an operation sends iTIP messages to guests.
///
/// Returns [`Itip::Send`] unless `opflags` suppresses the message.
/// Returns [`Itip::Received`] when [`received`] marked the opflags; its
/// `reply` is forced false when [`received`] also found the payload import-shaped.
pub fn itip(opflags: ECalOperationFlags) -> Itip {
    let send = opflags & E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE == 0;
    if opflags & RECEIVED != 0 {
        Itip::Received {
            reply: send && opflags & IMPORTED == 0,
        }
    } else if send {
        Itip::Send
    } else {
        Itip::Suppress
    }
}

/// Returns the flags that `receive_objects_sync` gives to the meta backend.
///
/// The mark stays with the change through EDS's offline queue. `calobj` is the
/// full iTip payload that `receive_objects_sync` received; [`is_import`] reads
/// its top-level `METHOD` to tell a plain import from a real invitation,
/// reply or cancellation.
pub fn received(opflags: ECalOperationFlags, calobj: &str) -> ECalOperationFlags {
    let opflags = opflags | RECEIVED;
    if is_import(calobj) {
        opflags | IMPORTED
    } else if is_cancellation(calobj) {
        opflags | CANCELLED
    } else {
        opflags
    }
}

/// How an event goes from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removal {
    /// [`CalSync::remove_component_with`](jmap_cal_sync::CalSync::remove_component_with).
    ThisCalendar(Itip),
    /// [`CalSync::remove_cancelled`](jmap_cal_sync::CalSync::remove_cancelled).
    Cancelled,
}

impl From<Itip> for Removal {
    fn from(itip: Itip) -> Self {
        Self::ThisCalendar(itip)
    }
}

/// Returns how `remove_component_sync` removes an event. A [`received`] CANCEL
/// removes it from each calendar.
pub fn removal(opflags: ECalOperationFlags) -> Removal {
    if opflags & CANCELLED != 0 {
        Removal::Cancelled
    } else {
        itip(opflags).into()
    }
}

/// Returns the flags for a reminder dismissal, which never sends iTIP.
///
/// A dismissal changes only the user's own alert, so the guests must not hear of it.
pub fn dismissal(opflags: ECalOperationFlags) -> ECalOperationFlags {
    opflags | E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE
}
