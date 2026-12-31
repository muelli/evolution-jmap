// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The text of an edited occurrence from which EDS makes a new event.
//!
//! See [`jmap_cal_sync::joined_part`].

use std::ffi::{CStr, CString};

use eds_sys::{
    ECalCache, I_CAL_VEVENT_COMPONENT, ICalComponent, i_cal_component_new_from_string,
    i_cal_time_compare,
};
use jmap_backend_core::owned::Owned;
use jmap_cal_sync::{ShownOccurrence, edit_base, joined_part};

use crate::ops::EDITION;
use crate::{files, marshal, occurrence};

/// The rows of one series.
pub(crate) struct Rows(Vec<Owned<ICalComponent>>);

impl Rows {
    /// The rows with the texts `rows`.
    pub(crate) fn of(rows: &[CString]) -> Self {
        let parsed = rows.iter().filter_map(|row| {
            // SAFETY: a valid string. `Owned` takes the new object.
            unsafe { Owned::from_raw(i_cal_component_new_from_string(row.as_ptr())) }
        });
        Self(parsed.collect())
    }

    /// The events of a server version of the series.
    fn of_version(version: &str) -> Option<Self> {
        // SAFETY: a new object that lives until the end of the block.
        unsafe {
            let calendar = Owned::from_raw(marshal::component_from_ical(version))?;
            let events = marshal::child_components(calendar.as_ptr(), I_CAL_VEVENT_COMPONENT);
            Some(Self(events))
        }
    }

    /// The occurrence that the edit `event` changes, if the series still has it, and its series.
    ///
    /// # Safety
    ///
    /// `cache` and `event` must be live.
    unsafe fn shown(&self, cache: *mut ECalCache, event: &Owned<ICalComponent>) -> Option<Shown> {
        // SAFETY: the contract of this function, and each row is live.
        unsafe {
            // The edit can have its time in UTC, and a row the local time of the series.
            let wanted = occurrence::time_of(cache, event.as_ptr())?;
            let is_wanted = |row: &&Owned<ICalComponent>| {
                occurrence::time_of(cache, row.as_ptr())
                    .is_some_and(|time| i_cal_time_compare(time.as_ptr(), wanted.as_ptr()) == 0)
            };
            let mut rows = self.0.iter();
            let series = rows.find(|row| files::occurrence_of(row.as_ptr()).is_none())?;
            occurrence::write_local_deletions(cache, series.as_ptr(), series.as_ptr());
            let text = |event: &Owned<ICalComponent>| marshal::ical_from_component(event.as_ptr());
            let own = match self.0.iter().find(is_wanted) {
                Some(own) => Some(text(own)?),
                None => occurrence::shown(cache, series, event, std::ptr::null_mut())
                    .and_then(|own| text(&own)),
            };
            let series = text(series)?;
            Some(Shown { event: own, series })
        }
    }
}

struct Shown {
    /// `None` if the series does not have the occurrence.
    event: Option<String>,
    series: String,
}

impl Shown {
    fn as_ref(&self) -> ShownOccurrence<'_> {
        ShownOccurrence {
            event: self.event.as_deref(),
            series: &self.series,
        }
    }
}

/// The edited occurrence `event` with what another client changed after its editor opened.
///
/// `before` is what the editor showed, if this computer had it only. If it is `None`, the stamp
/// of `event` names the version in `extra`, the extra of the series. `now` has the rows of today.
/// `shown` has the rows that the editor showed, if they were an offline edit.
/// `opened` is the edit with the id from its editor, if the series has a new time zone now.
/// `None` as the result means "no change".
///
/// # Safety
///
/// `cache` must be live.
pub(crate) unsafe fn joined(
    cache: *mut ECalCache,
    event: &Owned<ICalComponent>,
    before: Option<&Owned<ICalComponent>>,
    opened: Option<&Owned<ICalComponent>>,
    now: &Rows,
    shown: Option<&Rows>,
    extra: &CStr,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` has live objects.
    unsafe {
        for text in [Some(event), before].into_iter().flatten() {
            occurrence::write_local_deletions(cache, text.as_ptr(), text.as_ptr());
        }
        let edited = marshal::ical_from_component(event.as_ptr())?;
        let now = now.shown(cache, event)?;
        let was = if let Some(before) = before {
            let event = marshal::ical_from_component(before.as_ptr())?;
            let series = if event.contains("\nRRULE") {
                event.clone()
            } else {
                now.series.clone()
            };
            let event = Some(event);
            Shown { event, series }
        } else if let Some(shown) = shown {
            // The text of an offline edit has more than its version, so the version is no base.
            shown.shown(cache, opened.unwrap_or(event))?
        } else {
            let is_offline_edit = |text| edit_base::without_property(text, EDITION).1.is_some();
            let stamp = edit_base::unstamp(&edited).1?;
            let row = now.event.as_ref().unwrap_or(&now.series);
            let is_same = edit_base::unstamp(row).1.as_ref() == Some(&stamp);
            if is_same && !is_offline_edit(row) {
                return None;
            }
            let version = edit_base::base_for(Some(&extra.to_string_lossy()), Some(&stamp));
            Rows::of_version(&version.ok()??)?.shown(cache, opened.unwrap_or(event))?
        };
        CString::new(joined_part(&edited, was.as_ref(), now.as_ref())?).ok()
    }
}
