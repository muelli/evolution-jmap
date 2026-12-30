// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The base of an event that Evolution moves here from another calendar of the account.
//!
//! The cache of the other calendar has the server version that the user moves. Without it,
//! each difference from the server looks like an edit of the user, and the move overwrites
//! what another client changed. Thus the text of the moved event gets the version when it
//! arrives. The upload of an offline move can then use it after a restart.
//!
//! The version is a base only for the same event: the same id in the same account. For each
//! other event, the text would look like no edit, and the save would lose it. Thus the origin
//! of the version goes with it.
//!
//! A new event has no server version, but an earlier create of it can have landed with no
//! answer. Then the text gets what that create sent. The save here finds the event by its uid,
//! and sends only the difference.
//!
//! EDS runs all calendars of this backend in one process, so a list of them is sufficient.

use std::ffi::{CStr, CString};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use eds_sys::{
    E_CACHE_EXCLUDE_DELETED, ECalMetaBackend, e_cache_contains, e_cal_meta_backend_ref_cache,
};
use glib_sys::GFALSE;
use gobject_sys::GObject;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::origin;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_backend_core::refused_uploads::{self, Pending};
use jmap_backend_core::weak::WeakBackend;
use jmap_cal_sync::edit_base;

use crate::backend::{component_extra, instance, origin_of_rows, rows_text, shown_version};
use crate::ops::{self, GIVEN_BASE, GIVEN_SENT};

/// The live calendars of this process.
static CALENDARS: Mutex<Vec<Arc<WeakBackend>>> = Mutex::new(Vec::new());

/// Adds `backend` to the calendars that [`with_base`] reads.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`. The caller holds a reference to it.
pub(crate) unsafe fn register(backend: *mut GObject) {
    // SAFETY: the contract of this function.
    let backend = Arc::new(unsafe { WeakBackend::new(backend) });
    let mut calendars = lock(&CALENDARS);
    calendars.retain(|calendar| calendar.with_strong(|_| ()).is_some());
    calendars.push(backend);
}

/// The first answer of `read` for a live calendar of the account `here`, and its origin.
///
/// Reads no cache of another account, because a refresh there can lock it for a long time.
///
/// # Safety
///
/// `read` must be sound for each live calendar of this backend.
unsafe fn in_account<R>(
    here: Option<&str>,
    read: impl Fn(*mut ECalMetaBackend) -> Option<R>,
) -> Option<(R, String)> {
    let calendars = lock(&CALENDARS).clone();
    calendars.iter().find_map(|calendar| {
        calendar.with_strong(|calendar| {
            let calendar = calendar.cast();
            // SAFETY: `register` got a calendar, and `with_strong` keeps it alive.
            unsafe {
                if instance(calendar)?.is_settled_elsewhere(here) {
                    return None;
                }
                let origin = origin_of_rows(calendar)?;
                (!origin::is_other(here, &origin)).then_some(())?;
                Some((read(calendar)?, origin))
            }
        })?
    })
}

/// `text` with what the save needs from the calendar that the event moves from.
///
/// That is the server version that the stamp of `text` names, if only another calendar has
/// it. For a new event, it is the text of a create with no answer.
///
/// `given` is the text that Evolution gave, and `text` the one that goes to EDS.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`.
pub(crate) unsafe fn with_base(
    backend: *mut ECalMetaBackend,
    given: &CStr,
    text: &CStr,
) -> Option<CString> {
    // SAFETY: the contract of this function.
    unsafe {
        let based = with_version(backend, given, text);
        with_sent(backend, given, based.as_deref().unwrap_or(text)).or(based)
    }
}

/// `text` with the text that the calendar of a new event sent in a create with no answer.
///
/// The event can already have such a text from a calendar before that one. A copy of it is a
/// different event, so the text names the `UID` of its event, and a copy loses it here.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn with_sent(backend: *mut ECalMetaBackend, given: &CStr, text: &CStr) -> Option<CString> {
    let (text, earlier) = edit_base::without_property(&text.to_string_lossy(), GIVEN_SENT);
    // SAFETY: the contract of this function.
    let text = match unsafe { create_of(backend, given) } {
        Some(sent) => {
            let sent = Sent {
                row: uid_of(&text)?,
                ..sent
            };
            edit_base::with_property(&text, "VEVENT", GIVEN_SENT, &sent.encoded())
        }
        None if earlier.is_some() => text,
        None => return None,
    };
    CString::new(text).ok()
}

/// The uid in the create with no answer of the event `given`, which comes from another calendar.
///
/// # Safety
///
/// As [`with_base`].
pub(crate) unsafe fn created_uid(backend: *mut ECalMetaBackend, given: &CStr) -> Option<String> {
    // SAFETY: the contract of this function.
    let sent = unsafe { create_of(backend, given) }?;
    ops::sent_name(&sent.text).map(|(uid, _)| uid)
}

/// The create with no answer of the event `given`, which comes from another calendar.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn create_of(backend: *mut ECalMetaBackend, given: &CStr) -> Option<Sent> {
    let (given, earlier) = edit_base::without_property(&given.to_string_lossy(), GIVEN_SENT);
    let row = uid_of(&given)?;
    // SAFETY: the contract of this function.
    unsafe {
        let here = origin_of_rows(backend);
        let earlier = earlier
            .and_then(|earlier| Sent::decoded(&earlier, here.as_deref()?))
            .filter(|sent| sent.row == row);
        match (unanswered_save(backend, here.as_deref(), &row), earlier) {
            // The event was not new in that calendar, so its row has no create.
            (Some(sent), Some(earlier)) if !ops::has_version(&sent.text) => {
                let text = edit_base::with_sent_of(&earlier.text, &sent.text);
                Some(Sent { text, ..earlier })
            }
            (Some(sent), _) => ops::sent_name(&sent.text).is_some().then_some(sent),
            (None, earlier) => earlier,
        }
    }
}

/// The saves with no answer of the new row `row` in another calendar of the account.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn unanswered_save(
    backend: *mut ECalMetaBackend,
    here: Option<&str>,
    row: &str,
) -> Option<Sent> {
    let read = |calendar: *mut ECalMetaBackend| {
        if std::ptr::eq(calendar, backend) {
            return None;
        }
        // SAFETY: a live calendar. This function owns the reference `cache`.
        unsafe {
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(calendar))?;
            let text = component_extra(cache.as_ptr(), row)?;
            let text = text.to_string_lossy().into_owned();
            match refused_uploads::pending(cache.as_ptr().cast(), row)? {
                Pending::Created => Some(text),
                Pending::Modified => ops::is_extra_of_return(&text).then_some(text),
            }
        }
    };
    // SAFETY: `read` needs only a live calendar.
    let (text, origin) = unsafe { in_account(here, read) }?;
    Some(Sent {
        origin,
        row: row.to_owned(),
        text,
    })
}

/// The value of a [`GIVEN_SENT`]: the lines are the origin, the `UID`, and then the text.
struct Sent {
    /// The server and the account.
    origin: String,
    /// The `UID` of the event that has the property.
    row: String,
    /// The extra of its row in the calendar before, which starts with the text of the create.
    text: String,
}

impl Sent {
    fn encoded(&self) -> String {
        encoded(&self.origin, &format!("{}\n{}", self.row, self.text))
    }

    /// The content of `value`, if it is from the account `here`.
    fn decoded(value: &str, here: &str) -> Option<Self> {
        let content = decoded(value, here)?;
        let (row, text) = content.split_once('\n')?;
        Some(Self {
            origin: here.to_owned(),
            row: row.to_owned(),
            text: text.to_owned(),
        })
    }
}

/// Whether `text` has a [`GIVEN_SENT`].
pub(crate) fn has_sent(text: &CStr) -> bool {
    let (_, sent) = edit_base::without_property(&text.to_string_lossy(), GIVEN_SENT);
    sent.is_some()
}

/// The extra of a create with no answer of the event `text`, and the uid in it.
pub(crate) fn sent_for(text: &str, here: &str) -> Option<(String, String)> {
    let (text, sent) = edit_base::without_property(text, GIVEN_SENT);
    let sent = Sent::decoded(&sent?, here)?;
    let (uid, _) = ops::sent_name(&sent.text)?;
    (uid_of(&text)? == sent.row).then_some((sent.text, uid))
}

/// The `UID` of the first event in `text`.
fn uid_of(text: &str) -> Option<String> {
    let (_, uid) = edit_base::without_property(text, "UID");
    uid.map(|uid| jmap_cal_sync::unescaped_text(&uid))
}

/// `text` with the server version that its stamp names, if only another calendar has it.
///
/// The updates of that version with no answer go with it.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn with_version(
    backend: *mut ECalMetaBackend,
    given: &CStr,
    text: &CStr,
) -> Option<CString> {
    let text = text.to_string_lossy();
    let (without, earlier) = edit_base::without_property(&text, GIVEN_BASE);
    if let Some(earlier) = earlier {
        // The event comes from a calendar to which it moved before. That row has the updates.
        let row = uid_of(&given.to_string_lossy())?;
        // SAFETY: the contract of this function.
        let sent = unsafe {
            let here = origin_of_rows(backend)?;
            let version = decoded(&earlier, &here)?;
            let read = |calendar: *mut ECalMetaBackend| {
                // The save reads the extra of its own row.
                if std::ptr::eq(calendar, backend) {
                    return None;
                }
                let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(calendar))?;
                let extra = component_extra(cache.as_ptr(), &row)?;
                let with_sent = edit_base::with_sent_of(&version, &extra.to_string_lossy());
                (with_sent != version).then_some(with_sent)
            };
            encoded(&here, &in_account(Some(&here), read)?.0)
        };
        let text = edit_base::with_property(&without, "VEVENT", GIVEN_BASE, &sent);
        return CString::new(text).ok();
    }
    let stamp = edit_base::unstamp(&text).1?;
    let own = uid_of(&text)?;
    let row = uid_of(&given.to_string_lossy())?;
    // SAFETY: the contract of this function.
    let (version, origin) = unsafe {
        let here = origin_of_rows(backend);
        match version(backend, &own, &stamp) {
            // The event takes the row of its own waiting deletion, and EDS keeps no extra there.
            Some(version) if !shows(backend, &own) => (version, here?),
            Some(_) => return None,
            None => match given_version(backend, &own, here.as_deref(), &stamp) {
                Some(version) => (version, here?),
                None => in_account(here.as_deref(), |calendar| version(calendar, &row, &stamp))?,
            },
        }
    };
    let base = encoded(&origin, &version);
    let text = edit_base::with_property(&text, "VEVENT", GIVEN_BASE, &base);
    CString::new(text).ok()
}

/// The text of the event `given` that the editor of Evolution showed.
///
/// That is the server version that its stamp names, in a calendar of the account. An event that
/// the server does not know has only its rows. Each other event can have the id of a different
/// one here.
///
/// # Safety
///
/// As [`with_base`].
pub(crate) unsafe fn shown_text(backend: *mut ECalMetaBackend, given: &CStr) -> Option<String> {
    let given = given.to_string_lossy();
    let row = uid_of(&given)?;
    let stamp = edit_base::unstamp(&given).1;
    let is_new = jmap_cal_sync::is_generated_uid(&row);
    let read = |calendar: *mut ECalMetaBackend| {
        // SAFETY: a live calendar.
        unsafe {
            let version = stamp
                .as_deref()
                .and_then(|stamp| shown_version(calendar, &row, Some(stamp)));
            version.or_else(|| is_new.then(|| rows_text(calendar, &row))?)
        }
    };
    // SAFETY: the contract of this function, and `read` needs only a live calendar.
    unsafe {
        let here = origin_of_rows(backend);
        Some(in_account(here.as_deref(), read)?.0)
    }
}

/// Whether another calendar of the account, open in this process, shows the row `id`.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`.
pub(crate) unsafe fn is_shown_elsewhere(backend: *mut ECalMetaBackend, id: &str) -> bool {
    // SAFETY: the contract of this function, and `shows` needs only a live calendar.
    unsafe {
        let here = origin_of_rows(backend);
        in_account(here.as_deref(), |calendar| {
            shows(calendar, id).then_some(())
        })
        .is_some()
    }
}

/// Whether `calendar` has the row `id`, and the row does not wait for its deletion.
///
/// # Safety
///
/// `calendar` must be a live `ECalMetaBackend`.
unsafe fn shows(calendar: *mut ECalMetaBackend, id: &str) -> bool {
    let row = cstring_lossy(id);
    // SAFETY: a live calendar and a valid string. This function owns the reference `cache`.
    unsafe {
        Owned::from_raw(e_cal_meta_backend_ref_cache(calendar)).is_some_and(|cache| {
            let cache = cache.as_ptr().cast();
            e_cache_contains(cache, row.as_ptr(), E_CACHE_EXCLUDE_DELETED) != GFALSE
        })
    }
}

/// The server version with the stamp `stamp` that `calendar` keeps for the row `row`, as an
/// extra that also has the updates of it with no answer.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn version(calendar: *mut ECalMetaBackend, row: &str, stamp: &str) -> Option<String> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    let extra = unsafe {
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(calendar))?;
        component_extra(cache.as_ptr(), row)?
    };
    edit_base::only_version(&extra.to_string_lossy(), stamp)
}

/// The version with the stamp `stamp` in the [`GIVEN_BASE`] of the row `row`.
///
/// An editor that stays open gives its text again, without the property.
///
/// # Safety
///
/// As [`with_base`].
unsafe fn given_version(
    backend: *mut ECalMetaBackend,
    row: &str,
    here: Option<&str>,
    stamp: &str,
) -> Option<String> {
    // SAFETY: the contract of this function.
    let rows = unsafe { rows_text(backend, row) }?;
    let given = edit_base::without_property(&rows, GIVEN_BASE).1?;
    edit_base::only_version(&decoded(&given, here?)?, stamp)
}

/// The value of a [`GIVEN_BASE`]: the origin of the version, and then an extra with the version.
pub(crate) fn encoded(origin: &str, version: &str) -> String {
    STANDARD.encode(format!("{origin}\n{version}"))
}

/// The extra in the value of a [`GIVEN_BASE`], if it is from the account `here`.
pub(crate) fn decoded(value: &str, here: &str) -> Option<String> {
    let text = String::from_utf8(STANDARD.decode(value).ok()?).ok()?;
    let (origin, version) = text.split_once('\n')?;
    origin::same(origin, here).then(|| version.to_owned())
}

/// Whether `version` is a server version of the event `id`.
pub(crate) fn is_version_of(version: &str, id: &str) -> bool {
    uid_of(version).is_some_and(|uid| uid == id)
}
