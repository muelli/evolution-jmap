// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Events with too many occurrences for EDS, for the rows that are already in a cache.
//!
//! An older version stored such an event with its rule. EDS then stops each time that a window
//! shows the calendar, so no refresh can replace the row.

use eds_sys::ECalCache;
use jmap_cal_sync::edit_base;
use jmap_ical::rule_cost::has_large_rule;

use crate::old_zones::{all_or_nothing, for_each_row, store_changed};

/// Removes each rule that stops EDS from the rows of `cache`. The server keeps the rule.
///
/// # Safety
///
/// `cache` must be a live cache that no other thread uses yet.
pub(crate) unsafe fn remove(cache: *mut ECalCache) {
    let mut count = 0_usize;
    // SAFETY: the contract of this function.
    unsafe {
        for_each_row(cache, &mut |row| {
            count += usize::from(has_large_rule(row.text));
        });
        if count == 0 {
            return;
        }
        let is_done = all_or_nothing(cache, || {
            store_changed(cache, |text| {
                has_large_rule(text).then(|| edit_base::without_property(text, "RRULE").0)
            })
        });
        tracing::warn!(
            count,
            is_done,
            "removed recurrence rules with too many occurrences from the calendar cache"
        );
    }
}
