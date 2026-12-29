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
use jmap_backend_core::weak::WeakBackend;
use jmap_cal_sync::edit_base;

use crate::backend::{component_extra, origin_of_rows};
use crate::ops::GIVEN_BASE;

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

/// `text` with the server version that its stamp names, if only another calendar has it.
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
    let text = text.to_string_lossy();
    if edit_base::without_property(&text, GIVEN_BASE).1.is_some() {
        return None;
    }
    let stamp = edit_base::unstamp(&text).1?;
    let uid = |text: &str| {
        let (_, uid) = edit_base::without_property(text, "UID");
        uid.map(|uid| jmap_cal_sync::unescaped_text(&uid))
    };
    // SAFETY: the contract of this function.
    if unsafe { version(backend, &uid(&text)?, &stamp) }.is_some() {
        return None;
    }
    let row = uid(&given.to_string_lossy())?;
    // SAFETY: the contract of this function.
    let here = unsafe { origin_of_rows(backend) };
    let calendars = lock(&CALENDARS).clone();
    let base = calendars.iter().find_map(|calendar| {
        calendar.with_strong(|calendar| {
            // SAFETY: `register` got a calendar, and `with_strong` keeps it alive.
            unsafe {
                let version = version(calendar.cast(), &row, &stamp)?;
                let origin = origin_of_rows(calendar.cast())?;
                (!origin::is_other(here.as_deref(), &origin)).then(|| encoded(&origin, &version))
            }
        })?
    })?;
    let text = edit_base::with_property(&text, "VEVENT", GIVEN_BASE, &base);
    CString::new(text).ok()
}

/// Whether another calendar of the account, open in this process, shows the event `id`.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`, whose own row `id` waits for its deletion.
pub(crate) unsafe fn is_shown_elsewhere(backend: *mut ECalMetaBackend, id: &str) -> bool {
    // SAFETY: the contract of this function.
    let here = unsafe { origin_of_rows(backend) };
    let row = cstring_lossy(id);
    let calendars = lock(&CALENDARS).clone();
    calendars.iter().any(|calendar| {
        let shown = calendar.with_strong(|calendar| {
            // SAFETY: `register` got a calendar, and `with_strong` keeps it alive. This
            // function owns the reference `cache`, and `row` is a valid string.
            unsafe {
                let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(calendar.cast()))?;
                let origin = origin_of_rows(calendar.cast())?;
                let is_shown =
                    e_cache_contains(cache.as_ptr().cast(), row.as_ptr(), E_CACHE_EXCLUDE_DELETED)
                        != GFALSE;
                Some(is_shown && !origin::is_other(here.as_deref(), &origin))
            }
        });
        shown.flatten() == Some(true)
    })
}

/// The server version with the stamp `stamp` that `calendar` keeps for the row `row`.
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
    let versions = edit_base::versions_of(&extra.to_string_lossy());
    let mut versions = versions.into_iter();
    versions.find(|version| edit_base::revision_of(version) == stamp)
}

/// The value of a [`GIVEN_BASE`]: the origin of the version, and then the version.
fn encoded(origin: &str, version: &str) -> String {
    STANDARD.encode(format!("{origin}\n{version}"))
}

/// The server version in the value of a [`GIVEN_BASE`], if it is from the account `here`.
pub(crate) fn decoded(value: &str, here: &str) -> Option<String> {
    let text = String::from_utf8(STANDARD.decode(value).ok()?).ok()?;
    let (origin, version) = text.split_once('\n')?;
    origin::same(origin, here).then(|| version.to_owned())
}

/// Whether `version` is a server version of the event `id`.
pub(crate) fn is_version_of(version: &str, id: &str) -> bool {
    let (_, uid) = edit_base::without_property(version, "UID");
    uid.is_some_and(|uid| jmap_cal_sync::unescaped_text(&uid) == id)
}
