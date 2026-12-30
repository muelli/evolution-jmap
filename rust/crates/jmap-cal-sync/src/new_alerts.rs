// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The keys of the reminders that the user adds to an event.
//!
//! A new `VALARM` has no name, so its reader calls it `a1`, `a2` and so on. The new reminder of
//! another client can have the same key. The two are not one reminder that both sides changed.

use std::collections::{BTreeMap, BTreeSet};

use jmap_ical::{event_to_ical, ical_to_event_with_iana_zones};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value};

use crate::patch::{ALERTS, unescaped};

const DISMISSED: &str = "acknowledged";

type Alerts = BTreeMap<String, Value>;

/// Gives each reminder of `edited` that is not in `base` a key that is free in `current`.
///
/// If `current` has an equal reminder, the two get one key. That reminder can come from an
/// earlier save with no answer, or the editor wrote it again with no name. If the user
/// dismissed it in the meantime, it stays dismissed.
pub(crate) fn name_new_alerts(
    edited: &mut CalendarEvent,
    base: &CalendarEvent,
    current: &CalendarEvent,
) {
    if !has_other_alert(edited, base) {
        return;
    }
    // The text does not show each value as the server has it.
    let shown = ical_to_event_with_iana_zones(&event_to_ical(current)).unwrap_or_default();
    if let Some(alerts) = &mut edited.alerts {
        let taken = current.alerts.iter().flat_map(BTreeMap::keys).cloned();
        rename(
            alerts,
            &alerts_of(base, None),
            &alerts_of(&shown, None),
            taken.collect(),
        );
    }
    for (id, own) in edited.recurrence_overrides.iter_mut().flatten() {
        let Some(own) = own.get_mut(ALERTS).and_then(Value::as_object_mut) else {
            continue;
        };
        let mut alerts = std::mem::take(own).into_iter().collect();
        rename(
            &mut alerts,
            &alerts_of(base, Some(id)),
            &alerts_of(&shown, Some(id)),
            keys_of(current, id),
        );
        *own = alerts.into_iter().collect();
    }
}

fn has_other_alert(edited: &CalendarEvent, base: &CalendarEvent) -> bool {
    let is_other = |id: Option<&str>| {
        let was = alerts_of(base, id);
        let now = alerts_of(edited, id);
        now.iter().any(|(key, alert)| was.get(key) != Some(alert))
    };
    let mut ids = edited.recurrence_overrides.iter().flat_map(BTreeMap::keys);
    is_other(None) || ids.any(|id| is_other(Some(id)))
}

/// The reminders of the occurrence `id`, or of the series.
fn alerts_of(event: &CalendarEvent, id: Option<&str>) -> Alerts {
    match id.and_then(|id| own_fields(event, id)?.get(ALERTS)) {
        Some(own) => own
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, alert)| (key.clone(), alert.clone()))
            .collect(),
        None => event.alerts.clone().unwrap_or_default(),
    }
}

fn own_fields<'a>(event: &'a CalendarEvent, id: &str) -> Option<&'a Map<String, Value>> {
    event.recurrence_overrides.as_ref()?.get(id)?.as_object()
}

/// Each key of a reminder in the series or in the occurrence `id`, which can name it in a path.
fn keys_of(event: &CalendarEvent, id: &str) -> BTreeSet<String> {
    let of_series = event.alerts.iter().flat_map(BTreeMap::keys).cloned();
    let own = own_fields(event, id);
    let whole = own.and_then(|own| own.get(ALERTS)?.as_object());
    let paths = own.into_iter().flat_map(Map::keys).filter_map(|path| {
        let key = path.strip_prefix(ALERTS)?.strip_prefix('/')?;
        key.split('/').next().map(unescaped)
    });
    let whole = whole.into_iter().flat_map(Map::keys).cloned();
    of_series.chain(whole).chain(paths).collect()
}

/// Renames the entries of `alerts` that are not in `was`. `taken` has the keys on the server.
fn rename(alerts: &mut Alerts, was: &Alerts, held: &Alerts, taken: BTreeSet<String>) {
    for (key, alert) in alerts.iter_mut() {
        if let Some(was) = was.get(key).filter(|was| is_dismissed_form(was, alert)) {
            alert.clone_from(was);
        }
    }
    let new = alerts.keys().filter(|key| !was.contains_key(*key));
    let new: Vec<String> = new.cloned().collect();
    let used: BTreeSet<String> = [was, alerts]
        .into_iter()
        .flat_map(Alerts::keys)
        .cloned()
        .collect();
    let mut free = (1..)
        .map(|n| format!("a{n}"))
        .filter(|key| !taken.contains(key) && !used.contains(key));
    let new: Vec<(String, Value)> = new
        .into_iter()
        .filter_map(|key| alerts.remove_entry(&key))
        .collect();
    for (key, alert) in new {
        let same = held.iter().find(|(other, held)| {
            let is_equal = **held == alert || is_dismissed_form(held, &alert);
            is_equal && !alerts.contains_key(*other)
        });
        let (key, alert) = match same {
            Some((other, held)) => (other.clone(), held.clone()),
            None if taken.contains(&key) || alerts.contains_key(&key) => {
                (free.next().expect("the range has no end"), alert)
            }
            None => (key, alert),
        };
        alerts.insert(key, alert);
    }
}

/// Whether `held` is `alert` after the user dismissed it.
fn is_dismissed_form(held: &Value, alert: &Value) -> bool {
    let mut held = held.clone();
    let dismissal = held.as_object_mut().and_then(|held| held.remove(DISMISSED));
    dismissal.is_some() && held == *alert
}
