// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The editor of an event that stays open while the user changes the event offline.
//!
//! EDS stores the full text of an offline save. An older editor thus undoes each change that
//! the user made in the calendar since it opened, such as a deleted occurrence. To find these
//! changes, this module keeps the text that the editor showed.
//!
//! The name of an offline save tells an editor which text it shows, see [`Editions`]. EDS
//! changes some rows with no save, for example the series of a deleted occurrence. This module
//! gives these rows a name too.
//!
//! [`Editions`]: jmap_backend_core::editions::Editions

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, ECalCache, ECalComponent, ECalMetaBackend,
    I_CAL_RECURRENCEID_PROPERTY, ICalComponent, e_cache_lock, e_cache_unlock,
    e_cal_cache_get_offline_state, e_cal_component_get_icalcomponent, e_cal_meta_backend_ref_cache,
    i_cal_component_get_first_property, i_cal_component_get_uid, i_cal_component_remove_property,
    i_cal_component_take_property, i_cal_property_clone,
};
use gio_sys::GCancellable;
use glib_sys::{GSList, gchar};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::lock;
use jmap_backend_core::trampoline::guard;
use jmap_cal_sync::{
    edit_base, series_with_later_changes, with_later_changes, with_values_of_others,
};

use crate::backend::{
    X_JMAP_EDITION, cached_texts, component_extra, generated_uid, instance, objects_in,
    parsed_event, set_x_property, shown_version,
};
use crate::files::{events_of, occurrence_of};
use crate::missing_files::{Rows, put_waiting_row, waits};
use crate::moved_rows::day_after_moves;
use crate::{later_part, marshal, occurrence, ops};

/// The name of `text`: its edition, or the stamp of its server version.
fn name_of(text: &str) -> Option<String> {
    let edition = edit_base::without_property(text, ops::EDITION).1;
    edition.or_else(|| edit_base::unstamp(text).1)
}

fn has_edition(text: &str) -> bool {
    edit_base::without_property(text, ops::EDITION).1.is_some()
}

/// The `RECURRENCE-ID` in `text`.
fn occurrence_in(text: &str) -> Option<String> {
    // SAFETY: a valid string, and `Owned` frees the event.
    unsafe {
        let event = parsed_event(cstring_lossy(text).as_ptr())?;
        occurrence_of(event.as_ptr())
    }
}

/// The rows of some events before a change of a client.
pub(crate) struct Before(Vec<(String, Vec<String>)>);

impl Before {
    /// The rows of the events `uids`. `None` online, because the server then has each change.
    ///
    /// # Safety
    ///
    /// `backend` must be a live instance, and `cancellable` valid or NULL.
    pub(crate) unsafe fn of(
        backend: *mut ECalMetaBackend,
        uids: BTreeSet<String>,
        cancellable: *mut GCancellable,
    ) -> Option<Self> {
        // SAFETY: the contract of this function.
        unsafe {
            is_offline(backend).then_some(())?;
            let rows = uids.into_iter().map(|uid| {
                let texts = texts_of(backend, &uid, cancellable);
                (uid, texts)
            });
            Some(Self(rows.collect()))
        }
    }

    /// Keeps the texts that changed since [`Before::of`], and names the new ones.
    ///
    /// The clients get the events in `new`, a list of `ECalComponent`s, so these get the names too.
    ///
    /// # Safety
    ///
    /// As [`Before::of`]. `new` must be a valid list or NULL.
    pub(crate) unsafe fn keep(
        self,
        backend: *mut ECalMetaBackend,
        new: *const GSList,
        cancellable: *mut GCancellable,
    ) {
        // SAFETY: the contract of this function.
        unsafe {
            if !is_offline(backend) {
                return;
            }
            for (row, before) in self.0 {
                let named = name_changed_rows(backend, &row, &before, new);
                let now = texts_of(backend, &row, cancellable);
                let Some(editions) = instance(backend).and_then(|one| one.editions()) else {
                    return;
                };
                let mut editions = lock(editions);
                let is_named = |text: &&String| name_of(text).is_some_and(|n| named.contains(&n));
                let gone = before.iter().filter(|text| !now.contains(text));
                for text in gone.chain(now.iter().filter(is_named)) {
                    if let Some(name) = name_of(text) {
                        editions.add_shown(&name, &row, text);
                    }
                }
            }
        }
    }
}

/// Gives an edition to each row of `uid` that changed since `before` and kept its name.
///
/// # Safety
///
/// As [`Before::keep`].
unsafe fn name_changed_rows(
    backend: *mut ECalMetaBackend,
    uid: &str,
    before: &[String],
    new: *const GSList,
) -> BTreeSet<String> {
    let mut named = BTreeSet::new();
    let row = cstring_lossy(uid);
    let none = ptr::null_mut();
    // SAFETY: the contract of this function. `Rows` and `Owned` keep the objects alive.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return named;
        };
        let cache = cache.as_ptr();
        // The upload must not end between the read and the write.
        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        guard("name_changed_rows", (), || {
            let state = e_cal_cache_get_offline_state(
                cache,
                row.as_ptr(),
                ptr::null(),
                none,
                ptr::null_mut(),
            );
            if !waits(state) {
                return;
            }
            let extra = component_extra(cache, uid);
            let extra = extra.as_ref().map_or(ptr::null(), |extra| extra.as_ptr());
            let before: BTreeMap<_, _> = before
                .iter()
                .map(|text| (occurrence_in(text), text))
                .collect();
            for component in Rows::of(cache, &row).components() {
                let event = e_cal_component_get_icalcomponent(component);
                let text = marshal::ical_from_component(event).unwrap_or_default();
                let id = occurrence_of(event);
                let Some(old) = before.get(&id) else {
                    continue;
                };
                if **old == text || name_of(old) != name_of(&text) {
                    continue;
                }
                let name = generated_uid();
                set_x_property(event, X_JMAP_EDITION, &name);
                if !put_waiting_row(cache, &row, component, extra, ptr::null_mut()) {
                    tracing::warn!("could not name an offline change");
                    continue;
                }
                for one in objects_in(new).map(|one| one.cast_mut().cast::<ECalComponent>()) {
                    if one.is_null() {
                        continue;
                    }
                    let one = e_cal_component_get_icalcomponent(one);
                    if uid_of(one).as_deref() == Some(uid) && occurrence_of(one) == id {
                        set_x_property(one, X_JMAP_EDITION, &name);
                    }
                }
                named.insert(name);
            }
        });
        e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);
    }
    named
}

/// The edit `text` with the offline changes that its editor does not show.
///
/// `given` is the text of the editor, before this backend changed it into `text`. EDS replaces
/// the series with `text` if `is_series` is true, also if `text` is its first occurrence. `None`
/// means "no change": the editor shows the row, or its text is not known any more.
///
/// # Safety
///
/// `backend` must be a live instance, `given` and `text` valid strings or NULL, and
/// `cancellable` valid or NULL.
pub(crate) unsafe fn with_offline_changes(
    backend: *mut ECalMetaBackend,
    given: *const gchar,
    text: *const gchar,
    is_series: bool,
    cancellable: *mut GCancellable,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let event = parsed_event(text)?;
        let row = uid_of(event.as_ptr())?;
        // EDS needs this name to find the first occurrence.
        let first = Owned::from_raw(i_cal_component_get_first_property(
            event.as_ptr(),
            I_CAL_RECURRENCEID_PROPERTY,
        ));
        let first = first.filter(|_| is_series);
        if let Some(first) = &first {
            i_cal_component_remove_property(event.as_ptr(), first.as_ptr());
        }
        let id = occurrence_of(event.as_ptr());
        let edited = marshal::ical_from_component(event.as_ptr())?;
        let rows = texts_of(backend, &row, cancellable);
        if !rows.iter().any(|row| has_edition(row)) {
            return None;
        }
        let of = |wanted: &Option<String>| {
            let mut rows = rows.iter();
            rows.find(|row| occurrence_in(row) == *wanted)
        };
        let now = of(&id).or_else(|| of(&None))?;
        let given = ptr::NonNull::new(given.cast_mut())?.as_ptr();
        let name = name_of(&CStr::from_ptr(given).to_string_lossy())?;
        if !has_edition(now) || name_of(now).as_ref() == Some(&name) {
            return None;
        }
        let mut shown = named_texts(backend, &row, &name, &rows);
        // Another client can have changed the event before the first offline change.
        shown.extend(version_rows(backend, &row, &name));
        let of_name = |wanted: &Option<String>| {
            let mut shown = shown.iter();
            shown.find(|text| occurrence_in(text) == *wanted)
        };
        let was = of_name(&id).or_else(|| of_name(&None))?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        // The joined text has the changes of this version too, so it is an edit of this version.
        let stamp = edit_base::unstamp(now).1;
        let base = stamp.and_then(|stamp| {
            let rows = version_rows(backend, &row, &stamp);
            let of_id = |wanted: &Option<String>| {
                let mut rows = rows.iter();
                rows.find(|text| occurrence_in(text) == *wanted)
            };
            let series = as_shown(cache.as_ptr(), of_id(&None)?, &event)?;
            Some((stamp, of_id(&id).cloned(), series))
        });
        // If the series moved since then, the editor showed the day at its old time.
        let opened = parsed_event(given).filter(|event| {
            let opened_id = occurrence_of(event.as_ptr());
            id.is_some() && opened_id != id
        });
        let before_move =
            opened.and_then(|day| day_before_move(backend, &cache, &day, &shown, &name));
        let was = before_move.or_else(|| as_shown(cache.as_ptr(), was, &event))?;
        let now = as_shown(cache.as_ptr(), now, &event)?;
        let join = if is_series && id.is_none() {
            series_with_later_changes
        } else {
            with_later_changes
        };
        let joined = if let Some((stamp, base, series)) = base {
            // An occurrence with no row, or with a value of its series, has no value of its own.
            let edited = match &base {
                Some(base) => {
                    let series = id.is_some().then_some(&*series);
                    with_values_of_others(&edited, &was, base, series, &now)
                }
                None => edited,
            };
            let joined = join(&edited, &was, &now).unwrap_or(edited);
            edit_base::stamp(&edit_base::unstamp(&joined).0, "VEVENT", &stamp)
        } else {
            join(&edited, &was, &now)?
        };
        tracing::debug!(row, "an editor was open during an offline change");
        let Some(first) = first else {
            return CString::new(joined).ok();
        };
        let joined = parsed_event(cstring_lossy(&joined).as_ptr())?;
        i_cal_component_take_property(joined.as_ptr(), i_cal_property_clone(first.as_ptr()));
        CString::new(marshal::ical_from_component(joined.as_ptr())?).ok()
    }
}

/// The day `opened` of an editor as it was in `shown`, but at the time that its series has now.
///
/// `shown` has the texts of the version `name`, from before the series moved. `None` means that
/// the series has the same time as in that version.
///
/// # Safety
///
/// `backend`, `cache` and `opened` must be live.
unsafe fn day_before_move(
    backend: *mut ECalMetaBackend,
    cache: &Owned<ECalCache>,
    opened: &Owned<ICalComponent>,
    shown: &[String],
    name: &str,
) -> Option<String> {
    let cache = cache.as_ptr();
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        // The editor can name the day in UTC, and the row has the zone of the series.
        let time = occurrence::time_of(cache, opened.as_ptr())?;
        let has_time = |text: &&String| {
            let row = parsed_event(cstring_lossy(text).as_ptr());
            row.is_some_and(|row| occurrence::is_at(cache, row.as_ptr(), &time))
        };
        let was = if let Some(row) = shown.iter().find(has_time) {
            row.clone()
        } else {
            let series = shown.iter().find(|text| occurrence_in(text).is_none())?;
            as_shown(cache, series, opened)?
        };
        let was = edit_base::stamp(&edit_base::unstamp(&was).0, "VEVENT", name);
        let opened = marshal::ical_from_component(opened.as_ptr())?;
        let was = jmap_cal_sync::with_id_of(&was, &opened).unwrap_or(was);
        let moved = day_after_moves(backend, cstring_lossy(&was).as_ptr(), false)?;
        Some(moved.to_string_lossy().into_owned())
    }
}

/// The texts with the name `name` that the event `row` had, also those in `rows`, its rows.
///
/// # Safety
///
/// `backend` must be a live instance.
unsafe fn named_texts(
    backend: *mut ECalMetaBackend,
    row: &str,
    name: &str,
    rows: &[String],
) -> Vec<String> {
    // SAFETY: the contract of this function.
    let editions = unsafe { instance(backend) }.and_then(|one| one.editions());
    let kept = editions.map(|editions| {
        let editions = lock(editions);
        editions.shown(name, row).map(str::to_owned).collect()
    });
    let mut texts: Vec<_> = kept.unwrap_or_default();
    let is_named = |text: &&String| name_of(text).as_deref() == Some(name);
    texts.extend(rows.iter().filter(is_named).cloned());
    texts
}

/// The rows that the editor of the offline edit `event` showed.
///
/// `None` means that `event` has no edition.
///
/// # Safety
///
/// `backend` and `event` must be live.
pub(crate) unsafe fn shown_rows(
    backend: *mut ECalMetaBackend,
    event: *mut ICalComponent,
) -> Option<later_part::Rows> {
    // SAFETY: the contract of this function.
    unsafe {
        let name = edit_base::without_property(&marshal::ical_from_component(event)?, ops::EDITION);
        let (name, row) = (name.1?, uid_of(event)?);
        let rows = texts_of(backend, &row, ptr::null_mut());
        let texts = named_texts(backend, &row, &name, &rows).into_iter();
        let texts: Vec<_> = texts.map(|text| cstring_lossy(&text)).collect();
        Some(later_part::Rows::of(&texts))
    }
}

/// The texts of the event and its occurrences in the server version with the stamp `stamp`.
///
/// # Safety
///
/// `backend` must be a live instance.
unsafe fn version_rows(backend: *mut ECalMetaBackend, row: &str, stamp: &str) -> Vec<String> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let version = shown_version(backend, row, Some(stamp));
        let version =
            version.and_then(|version| Owned::from_raw(marshal::component_from_ical(&version)));
        let events = version.map(|version| events_of(version.as_ptr()));
        let events = events.unwrap_or_default().into_iter();
        events
            .filter_map(|event| marshal::ical_from_component(event.as_ptr()))
            .collect()
    }
}

/// `text` as an editor of the occurrence `event` shows it. `text` can be of its series.
///
/// # Safety
///
/// `cache` must be live.
unsafe fn as_shown(
    cache: *mut ECalCache,
    text: &str,
    event: &Owned<ICalComponent>,
) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        if occurrence_in(text) == occurrence_of(event.as_ptr()) {
            return Some(text.to_owned());
        }
        let series = parsed_event(cstring_lossy(text).as_ptr())?;
        let shown = occurrence::shown(cache, &series, event, ptr::null_mut())?;
        marshal::ical_from_component(shown.as_ptr())
    }
}

/// # Safety
///
/// `event` must be live.
unsafe fn uid_of(event: *mut ICalComponent) -> Option<String> {
    // SAFETY: the contract of this function. `event` owns the string.
    unsafe { read_string(i_cal_component_get_uid(event)) }
}

/// # Safety
///
/// `backend` must be a live instance.
unsafe fn is_offline(backend: *mut ECalMetaBackend) -> bool {
    // SAFETY: the contract of this function.
    unsafe { instance(backend) }.is_some_and(|one| !one.state.is_connected())
}

/// # Safety
///
/// As [`Before::of`].
unsafe fn texts_of(
    backend: *mut ECalMetaBackend,
    row: &str,
    cancellable: *mut GCancellable,
) -> Vec<String> {
    // SAFETY: the contract of this function. NULL means "no error".
    let texts = unsafe { cached_texts(backend, row, cancellable, ptr::null_mut()) };
    let texts = texts.unwrap_or_default().into_iter();
    texts
        .map(|text| text.to_string_lossy().into_owned())
        .collect()
}
