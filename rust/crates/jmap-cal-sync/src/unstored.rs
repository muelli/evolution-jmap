// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Changes of single occurrences that a server accepts and does not store.
//!
//! Each user has their own reminders, categories, colour and free/busy status of an event. If an
//! update changes only these, Stalwart 1.3.2 stores no new override and keeps a removed one,
//! and still answers `updated`. With one more property in the override, it does both.

use std::collections::{BTreeMap, BTreeSet};

use jmap_proto::calendars::{CalendarEvent, PER_USER_PROPERTIES};
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value};

const OVERRIDES: &str = "recurrenceOverrides";
const TITLE: &str = "title";

/// The update that repeats the changes of occurrences in `patch` that the server did not store.
///
/// `before` is the event before the update `patch`, and `after` is the event after it. Each
/// override gets the title that the occurrence shows already. `None` if nothing is missing.
pub(crate) fn repeated(
    before: &CalendarEvent,
    patch: &Map<String, Value>,
    after: &CalendarEvent,
) -> Option<Value> {
    let empty = BTreeMap::new();
    let was = before.recurrence_overrides.as_ref().unwrap_or(&empty);
    let now = after.recurrence_overrides.as_ref().unwrap_or(&empty);
    let mut missing = Map::new();
    for (id, sent) in sent_overrides(was, patch) {
        let is_unstored = match (was.get(&id), sent, now.get(&id)) {
            (None, Some(sent), None) => is_per_user(sent),
            (Some(was), None, Some(now)) => was == now && is_per_user(was),
            _ => false,
        };
        if is_unstored {
            let mut own = sent.and_then(Value::as_object).cloned().unwrap_or_default();
            let title = after.title.clone().unwrap_or_default();
            own.insert(TITLE.to_owned(), Value::String(title));
            missing.insert(id, Value::Object(own));
        }
    }
    if missing.is_empty() {
        return None;
    }
    // RFC 8620 section 5.3: the parent of a patch path must exist.
    Some(Value::Object(match after.recurrence_overrides {
        Some(_) => missing
            .into_iter()
            .map(|(id, own)| (format!("{OVERRIDES}/{}", escape_pointer_segment(&id)), own))
            .collect(),
        None => Map::from_iter([(OVERRIDES.to_owned(), Value::Object(missing))]),
    }))
}

/// The overrides that `patch` writes as a whole. `None` is a removed or an empty one.
fn sent_overrides<'a>(
    was: &BTreeMap<String, Value>,
    patch: &'a Map<String, Value>,
) -> BTreeMap<String, Option<&'a Value>> {
    let changes = |own: &&Value| own.as_object().is_some_and(|own| !own.is_empty());
    if let Some(sent) = patch.get(OVERRIDES) {
        let sent = sent.as_object();
        let ids: BTreeSet<&String> = was
            .keys()
            .chain(sent.into_iter().flat_map(Map::keys))
            .collect();
        return ids
            .into_iter()
            .map(|id| {
                (
                    id.clone(),
                    sent.and_then(|sent| sent.get(id)).filter(changes),
                )
            })
            .collect();
    }
    patch
        .iter()
        .filter_map(|(path, own)| {
            let id = path.strip_prefix(OVERRIDES)?.strip_prefix('/')?;
            // An occurrence id has no character that a path escapes.
            (!id.contains('/')).then(|| (id.to_owned(), Some(own).filter(changes)))
        })
        .collect()
}

/// Whether `own` changes something, and only what each user has for themselves.
fn is_per_user(own: &Value) -> bool {
    let mut names = own.as_object().into_iter().flat_map(Map::keys).peekable();
    names.peek().is_some()
        && names.all(|path| {
            let name = path.split('/').next().unwrap_or(path);
            PER_USER_PROPERTIES.contains(&name)
        })
}
