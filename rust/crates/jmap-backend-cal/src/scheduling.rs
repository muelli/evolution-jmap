// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Determines who sends meeting invitations: the server always does.
//!
//! Evolution never sends them itself. The user can suppress the message for one change.

use std::ffi::CStr;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use eds_sys::{E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, ECalOperationFlags};
use jmap_backend_core::source::{ConnectTarget, SourceConfig};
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

/// Sidecar filename in the calendar cache directory holding the last resolved
/// `cal-email-address` scoped to the configured server and account.
///
/// Kept beside `cache.db` rather than inside `ECalCache` so `connect_sync`
/// (which runs under EDS's connect lock) never acquires the `ECalCache` lock
/// held by a concurrent `refresh_sync`.
pub const CAL_EMAIL_ADDRESS_CACHE_FILE: &str = "jmap-cal-email-address";

const CAL_EMAIL_CACHE_VERSION: &str = "v1";
const MAX_CAL_EMAIL_CACHE_BYTES: u64 = 4096;
static NEXT_CAL_EMAIL_TMP: AtomicU64 = AtomicU64::new(1);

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

/// Server and account identity that a cached `cal-email-address` belongs to.
///
/// Built solely from the account's `ESource` settings so the backend can check
/// it after an offline restart before any JMAP session exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAddressScope {
    target: String,
    user: Option<String>,
    account_id: Option<String>,
}

impl EmailAddressScope {
    /// Builds a scope from the parsed `ESource` configuration.
    pub fn from_config(config: &SourceConfig) -> Self {
        let target = match &config.target {
            ConnectTarget::Origin(origin) => format!("origin:{}", origin.to_ascii_lowercase()),
            ConnectTarget::Domain(domain) => format!("domain:{}", domain.to_ascii_lowercase()),
        };
        Self {
            target,
            user: config.user.clone(),
            account_id: config.account_id().map(str::to_owned),
        }
    }
}

fn write_len_prefixed(out: &mut String, value: &str) {
    let _ = write!(out, "{}:{value}", value.len());
}

fn write_opt_field(out: &mut String, value: Option<&str>) {
    match value {
        Some(v) => write_len_prefixed(out, v),
        None => out.push('-'),
    }
}

fn read_len_prefixed(input: &str) -> Option<(&str, &str)> {
    let (len_str, rest) = input.split_once(':')?;
    let len: usize = len_str.parse().ok()?;
    if len > rest.len() || !rest.is_char_boundary(len) {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

fn read_opt_field(input: &str) -> Option<(Option<&str>, &str)> {
    if let Some(rest) = input.strip_prefix('-') {
        Some((None, rest))
    } else {
        let (value, rest) = read_len_prefixed(input)?;
        Some((Some(value), rest))
    }
}

/// Encodes a resolved `cal-email-address` bound to `scope` for `ECalCache`.
///
/// Returns `None` when `email` is not a valid calendar email address.
pub fn encode_cached_email_address(scope: &EmailAddressScope, email: &str) -> Option<String> {
    let normalized = normalize_calendar_email(email)?;
    let mut out = String::from(CAL_EMAIL_CACHE_VERSION);
    out.push('\n');
    write_len_prefixed(&mut out, &scope.target);
    out.push('\n');
    write_opt_field(&mut out, scope.user.as_deref());
    out.push('\n');
    write_opt_field(&mut out, scope.account_id.as_deref());
    out.push('\n');
    write_len_prefixed(&mut out, &normalized);
    Some(out)
}

/// Decodes a persisted `cal-email-address` only when it matches `expected_scope`
/// and holds a valid calendar email address.
pub fn decode_cached_email_address(
    raw: &str,
    expected_scope: &EmailAddressScope,
) -> Option<String> {
    let rest = raw
        .strip_prefix(CAL_EMAIL_CACHE_VERSION)?
        .strip_prefix('\n')?;
    let (target, rest) = read_len_prefixed(rest)?;
    let rest = rest.strip_prefix('\n')?;
    let (user, rest) = read_opt_field(rest)?;
    let rest = rest.strip_prefix('\n')?;
    let (account_id, rest) = read_opt_field(rest)?;
    let rest = rest.strip_prefix('\n')?;
    let (email, trailing) = read_len_prefixed(rest)?;
    if !trailing.is_empty() {
        return None;
    }
    if target != expected_scope.target
        || user != expected_scope.user.as_deref()
        || account_id != expected_scope.account_id.as_deref()
    {
        return None;
    }
    normalize_calendar_email(email)
}

/// Derives the sidecar path beside `cache_db_path`, or `None` if `cache_db_path`
/// has no parent directory (for example an in-memory SQLite path).
pub fn cached_email_path(cache_db_path: &Path) -> Option<PathBuf> {
    let dir = cache_db_path.parent()?;
    if dir.as_os_str().is_empty() {
        return None;
    }
    Some(dir.join(CAL_EMAIL_ADDRESS_CACHE_FILE))
}

/// Reads and validates the persisted `cal-email-address` from `path` for `expected_scope`.
pub fn read_cached_email_file(path: &Path, expected_scope: &EmailAddressScope) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut raw = String::new();
    let read = file
        .take(MAX_CAL_EMAIL_CACHE_BYTES + 1)
        .read_to_string(&mut raw)
        .ok()?;
    if read as u64 > MAX_CAL_EMAIL_CACHE_BYTES {
        return None;
    }
    decode_cached_email_address(&raw, expected_scope)
}

/// Atomically persists `email` (bound to `scope`) at `path`, or removes `path`
/// when `email` is `None` or not a valid calendar email address.
pub fn write_cached_email_file(
    path: &Path,
    scope: &EmailAddressScope,
    email: Option<&str>,
) -> io::Result<()> {
    let Some(encoded) = email.and_then(|addr| encode_cached_email_address(scope, addr)) else {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        };
    };
    let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cache file has no parent directory",
        ));
    };
    let seq = NEXT_CAL_EMAIL_TMP.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{CAL_EMAIL_ADDRESS_CACHE_FILE}.{}.{seq}.tmp",
        std::process::id()
    ));
    let write_result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(encoded.as_bytes())?;
        file.flush()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// [`CalSync::remove_component_with`](jmap_cal_sync::CalSync::remove_component_with).
    ThisCalendar(Itip),
    /// [`CalSync::remove_cancelled`](jmap_cal_sync::CalSync::remove_cancelled).
    Cancelled,
    /// [`CalSync::remove_moved`](jmap_cal_sync::CalSync::remove_moved), with the new calendar.
    Moved(String, Itip),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(
        target: ConnectTarget,
        user: Option<&str>,
        resource_id: Option<&str>,
    ) -> EmailAddressScope {
        EmailAddressScope::from_config(&SourceConfig {
            target,
            user: user.map(str::to_owned),
            resource_id: resource_id.map(str::to_owned),
            rebase_urls: false,
        })
    }

    #[test]
    fn cached_email_roundtrips_for_origin_and_domain_and_ignores_host_case() {
        let saved_scope = scope(
            ConnectTarget::Origin("https://Mail.Example.COM:8443".to_owned()),
            Some("plain-login"),
            Some("cal-1"),
        );
        let same_other_cal = scope(
            ConnectTarget::Origin("https://mail.example.com:8443".to_owned()),
            Some("plain-login"),
            Some("cal-2"),
        );
        let encoded = encode_cached_email_address(&saved_scope, "mailto:alice@example.com")
            .expect("valid email encodes");
        assert_eq!(
            decode_cached_email_address(&encoded, &same_other_cal).as_deref(),
            Some("alice@example.com")
        );

        let domain_scope = scope(
            ConnectTarget::Domain("Example.COM".to_owned()),
            None,
            Some("acct-a/cal-1"),
        );
        let domain_lower = scope(
            ConnectTarget::Domain("example.com".to_owned()),
            None,
            Some("acct-a/cal-9"),
        );
        let encoded_domain =
            encode_cached_email_address(&domain_scope, "alice@example.com").unwrap();
        assert_eq!(
            decode_cached_email_address(&encoded_domain, &domain_lower).as_deref(),
            Some("alice@example.com")
        );
    }

    #[test]
    fn cached_email_handles_special_characters_in_user_and_account() {
        let s = scope(
            ConnectTarget::Origin("https://mail.example.com".to_owned()),
            Some("-user\nwith:colons\nand-ümlaut"),
            Some("acct-1/cal-1"),
        );
        let encoded = encode_cached_email_address(&s, "alice@example.com").unwrap();
        assert_eq!(
            decode_cached_email_address(&encoded, &s).as_deref(),
            Some("alice@example.com")
        );

        let no_user = scope(
            ConnectTarget::Origin("https://mail.example.com".to_owned()),
            None,
            Some("acct-1/cal-1"),
        );
        assert_eq!(decode_cached_email_address(&encoded, &no_user), None);
    }

    #[test]
    fn cached_email_rejects_mismatched_scope_and_corrupt_records() {
        let base = scope(
            ConnectTarget::Origin("https://mail.example.com".to_owned()),
            Some("alice"),
            Some("acct-1/cal-1"),
        );
        let encoded = encode_cached_email_address(&base, "alice@example.com").unwrap();

        for other in [
            scope(
                ConnectTarget::Domain("mail.example.com".to_owned()),
                Some("alice"),
                Some("acct-1/cal-1"),
            ),
            scope(
                ConnectTarget::Origin("https://other.example.com".to_owned()),
                Some("alice"),
                Some("acct-1/cal-1"),
            ),
            scope(
                ConnectTarget::Origin("https://mail.example.com".to_owned()),
                Some("bob"),
                Some("acct-1/cal-1"),
            ),
            scope(
                ConnectTarget::Origin("https://mail.example.com".to_owned()),
                Some("alice"),
                Some("acct-2/cal-1"),
            ),
            scope(
                ConnectTarget::Origin("https://mail.example.com".to_owned()),
                Some("alice"),
                None,
            ),
        ] {
            assert_eq!(decode_cached_email_address(&encoded, &other), None);
        }

        assert_eq!(
            decode_cached_email_address(&format!("{encoded}\nextra"), &base),
            None
        );
        assert_eq!(decode_cached_email_address("v1\n5:ab", &base), None);
        assert_eq!(encode_cached_email_address(&base, "plain-login"), None);
    }
}
