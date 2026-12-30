// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The files of single occurrences of a series.
//!
//! An override adds a file with the path `links/<key>`, and removes a file of the series
//! with `null` at that path (RFC 8984 section 4.3.5). Each other file of the series stays
//! in the occurrence, also a file that the series gets later. A path needs a parent, so
//! the override has the whole `links` property if the series has no links.

use std::collections::{BTreeMap, BTreeSet};

use jmap_client::Client;
use jmap_ical::event::{override_fields, usable_override};
use jmap_ical::{
    InlineAttachment, ResolvedAttachment, read_detached_inline_attachments, read_inline_attachments,
};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value};

use crate::attachments::{
    DownloadedAttachments, FileContents, MAX_ATTACHMENTS_PER_EVENT, alloc_link_key, blob_id,
    download_one, files_since, has_blob_id, local_name_beside, merge_files, resolved, title_of,
    upload_one, with_occurrence_files,
};
use crate::file_merge::same_file;
use crate::{Base, SyncError};

const LINKS: &str = "links";
const EXCLUDED: &str = "excluded";
const OVERRIDES: &str = "recurrenceOverrides";

type Links = BTreeMap<String, Value>;

/// The files that EDS shows for an event.
#[derive(Default)]
pub(crate) struct EventFiles {
    pub series: Vec<ResolvedAttachment>,
    pub occurrences: ByOccurrence,
}

/// The files of each occurrence whose override changes them, by the key of the override.
type ByOccurrence = BTreeMap<String, Vec<ResolvedAttachment>>;

/// The files of the occurrences of an event.
#[derive(Default)]
pub(crate) struct OccurrenceFiles {
    pub files: ByOccurrence,
    /// The content of the blobs of `files`.
    pub blobs: BTreeMap<String, Vec<u8>>,
    /// First failure that can succeed on a later try.
    pub later: Option<jmap_client::Error>,
}

/// Whether the member `name` of an override changes the links.
fn names_links(name: &str) -> bool {
    name == LINKS || name.starts_with("links/")
}

/// The links that the override `fields` gives an occurrence. `None` if it changes none.
///
/// A path with no parent changes none (RFC 8984 section 1.4.9).
fn own_links(series: Option<&Links>, fields: &Map<String, Value>) -> Option<Links> {
    let mut event = CalendarEvent::default();
    event.links = series.cloned();
    let own: Map<String, Value> = fields
        .iter()
        .filter(|(name, _)| names_links(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    match usable_override(&event, &own)?.fields.remove(LINKS)? {
        Value::Object(links) => Some(links.into_iter().collect()),
        _ => Some(Links::new()),
    }
}

/// The links of an occurrence with the override `fields`.
fn links_with(series: Option<&Links>, fields: &Map<String, Value>) -> Links {
    own_links(series, fields).unwrap_or_else(|| series.cloned().unwrap_or_default())
}

/// The override `value`, if it changes an occurrence and does not remove it.
fn changed(value: &Value) -> Option<&Map<String, Value>> {
    let fields = value.as_object()?;
    (fields.get(EXCLUDED) != Some(&Value::Bool(true))).then_some(fields)
}

/// The files of each occurrence of `event` whose override changes its links.
///
/// `series` has the files that downloaded for the series. With no `client`, only `contents` gives data.
/// A file that does not download is left out, and a refresh or the next save reads it again.
pub(crate) fn load(
    client: Option<(&Client, &Id)>,
    event: &CalendarEvent,
    series: &DownloadedAttachments,
    contents: &FileContents,
) -> Result<OccurrenceFiles, SyncError> {
    let mut out = OccurrenceFiles::default();
    let names = |value: &Value| changed(value).is_some_and(|f| f.keys().any(|k| names_links(k)));
    let overrides = event.recurrence_overrides.iter().flatten();
    if !overrides.map(|(_, value)| value).any(names) {
        return Ok(out);
    }
    let mut known: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    for file in &series.files {
        let link = event.links.as_ref().and_then(|links| links.get(&file.key));
        if let Some(blob) = link.and_then(blob_id) {
            known.insert(blob, Some(file.data.clone()));
        }
    }
    let mut shown: Vec<ResolvedAttachment> = series.files.clone();
    // A file that did not download keeps its name.
    shown.extend(
        series.failed.iter().map(|file| {
            ResolvedAttachment::new(file.key.clone(), file.filename.clone(), Vec::new())
        }),
    );
    let uid = event.id.as_ref().map_or("", |id| id.as_str());
    let mut downloads = 0;
    for (id, value) in event.recurrence_overrides.iter().flatten() {
        let Some(fields) = changed(value).filter(|_| names(value)) else {
            continue;
        };
        let Some(links) = own_links(event.links.as_ref(), fields) else {
            continue;
        };
        let mut files = Vec::new();
        for (key, link) in links.iter().filter(|(_, link)| has_blob_id(link)) {
            let Some(blob) = blob_id(link) else { continue };
            let data = match known.get(&blob) {
                Some(data) => data.clone(),
                None => {
                    let data = match (contents.of_blob(&blob), client) {
                        (Some(data), _) => Some(data.clone()),
                        (None, Some((client, account_id))) => {
                            if downloads == MAX_ATTACHMENTS_PER_EVENT {
                                tracing::warn!(uid, id, key, "too many files in occurrences");
                                continue;
                            }
                            downloads += 1;
                            match download_one(client, account_id, &blob, &title_of(link)) {
                                Ok(data) => Some(data),
                                Err(jmap_client::Error::Cancelled) => {
                                    return Err(jmap_client::Error::Cancelled.into());
                                }
                                Err(error) => {
                                    tracing::warn!(uid, id, key, %error, "file did not download");
                                    if jmap_object_sync::can_download_later(&error) {
                                        out.later.get_or_insert(error);
                                    }
                                    None
                                }
                            }
                        }
                        (None, None) => None,
                    };
                    known.insert(blob, data.clone());
                    data
                }
            };
            let Some(data) = data else { continue };
            let file = local_name_beside(uid, key, link, data, &shown);
            if !shown.iter().any(|other| other.filename == file.filename) {
                shown.push(file.clone());
            }
            files.push(file);
        }
        out.files.insert(id.clone(), files);
    }
    out.blobs = known
        .into_iter()
        .filter_map(|(blob, data)| Some((blob, data?)))
        .collect();
    Ok(out)
}

/// The files that `edited` has and `without` does not have. Each file counts one time.
fn more_than(edited: &[InlineAttachment], without: &[InlineAttachment]) -> Vec<InlineAttachment> {
    let mut rest: Vec<&InlineAttachment> = without.iter().collect();
    let is_more = |file: &&InlineAttachment| match rest.iter().position(|o| same_file(o, file)) {
        Some(at) => {
            rest.swap_remove(at);
            false
        }
        None => true,
    };
    edited.iter().filter(is_more).cloned().collect()
}

/// The files of the series that an occurrence with `own` files had before the edit, when the
/// text of the base has no component for it.
///
/// `was` and `now` have the files of the series before and after the edit. A file that only
/// one of them has came or went with the series, so it is no change of the occurrence.
fn inherited(
    was: Option<&[InlineAttachment]>,
    now: &[InlineAttachment],
    own: &[InlineAttachment],
) -> Vec<InlineAttachment> {
    let was = was.unwrap_or_default();
    let not_in_both = more_than(was, now);
    let in_both = more_than(was, &not_in_both);
    let rest = more_than(own, &in_both);
    let new = more_than(now, &in_both);
    let others: Vec<InlineAttachment> = new.into_iter().chain(not_in_both).collect();
    let unknown = more_than(&rest, &others);
    in_both
        .into_iter()
        .chain(more_than(&rest, &unknown))
        .collect()
}

/// The links of the series after `patch`.
fn series_after(current: Option<&Links>, patch: &Map<String, Value>) -> Option<Links> {
    let mut event = CalendarEvent::default();
    event.links = current.cloned();
    let own: Map<String, Value> = patch
        .iter()
        .filter(|(name, _)| names_links(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    if own.is_empty() {
        return event.links;
    }
    match override_fields(&event, &Value::Object(own))?.remove(LINKS) {
        Some(Value::Object(links)) => Some(links.into_iter().collect()),
        _ => None,
    }
}

/// The keys of the links that the overrides of `current` have.
pub(crate) fn override_keys(current: &CalendarEvent) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for (name, value) in current
        .recurrence_overrides
        .iter()
        .flatten()
        .filter_map(|(_, value)| value.as_object())
        .flatten()
    {
        if name == LINKS {
            keys.extend(
                value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, _)| k.clone()),
            );
        } else if let Some(path) = name.strip_prefix("links/") {
            let key = path.split('/').next().unwrap_or(path);
            keys.insert(key.replace("~1", "/").replace("~0", "~"));
        }
    }
    keys
}

/// The override `id` as `patch` leaves it. `None` if the patch removes it.
fn after_patch(patch: &Map<String, Value>, current: &CalendarEvent, id: &str) -> Option<Value> {
    if let Some(all) = patch.get(OVERRIDES) {
        return all.get(id).cloned();
    }
    let entry = format!("{OVERRIDES}/{}", escape_pointer_segment(id));
    let held = current.recurrence_overrides.as_ref();
    let value = patch
        .get(&entry)
        .or_else(|| held.and_then(|held| held.get(id)));
    value.filter(|value| !value.is_null()).cloned()
}

fn write(patch: &mut Map<String, Value>, current: &CalendarEvent, id: &str, fields: Value) {
    match patch.get_mut(OVERRIDES) {
        Some(Value::Object(all)) => drop(all.insert(id.to_owned(), fields)),
        None if current.recurrence_overrides.is_some() => {
            let entry = format!("{OVERRIDES}/{}", escape_pointer_segment(id));
            patch.insert(entry, fields);
        }
        _ => {
            let all = Map::from_iter([(id.to_owned(), fields)]);
            patch.insert(OVERRIDES.to_owned(), Value::Object(all));
        }
    }
}

/// `fields` with the links that the occurrence has after `remove` and `add`.
///
/// `before` and `after` have the links of the series on the server now and after the save.
fn with_links(
    fields: &Map<String, Value>,
    before: Option<&Links>,
    after: Option<&Links>,
    remove: &[String],
    add: &[(String, Value)],
) -> Map<String, Value> {
    let had_links = before.is_some_and(|links| !links.is_empty());
    let mut kept = fields.clone();
    kept.retain(|name, _| !names_links(name));
    let whole = fields.get(LINKS).filter(|_| had_links);
    if let Some(whole) = whole {
        // The occurrence does not have the links of the series.
        let mut links = whole.as_object().cloned().unwrap_or_default();
        links.retain(|key, _| !remove.contains(key));
        links.extend(add.iter().cloned());
        kept.insert(LINKS.to_owned(), Value::Object(links));
        return kept;
    }
    let mut own: BTreeMap<String, Value> = BTreeMap::new();
    let links = links_with(before, fields);
    let series = before.cloned().unwrap_or_default();
    for (key, link) in &links {
        if series.get(key) != Some(link) {
            own.insert(key.clone(), link.clone());
        }
    }
    for key in series.keys().filter(|key| !links.contains_key(*key)) {
        own.insert(key.clone(), Value::Null);
    }
    own.extend(remove.iter().map(|key| (key.clone(), Value::Null)));
    own.extend(add.iter().cloned());
    let series = after.filter(|links| !links.is_empty());
    own.retain(|key, link| !link.is_null() || series.is_some_and(|links| links.contains_key(key)));
    if series.is_some() {
        for (key, link) in own {
            kept.insert(format!("links/{}", escape_pointer_segment(&key)), link);
        }
    } else if !own.is_empty() {
        kept.insert(LINKS.to_owned(), Value::Object(own.into_iter().collect()));
    }
    kept
}

/// Writes the files that the user added to or removed from an occurrence into `patch`, which
/// has all other changes of the save. Gives the content of the new files.
///
/// The files of the series are in `patch` already. An occurrence that the user did not
/// change stays as it is, but for the form of its links if the series gets its first link or
/// loses the last one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn patch_files(
    client: &Client,
    account_id: &Id,
    uid: &str,
    current: &CalendarEvent,
    base: Option<Base<'_>>,
    edited_icalendar: &str,
    received: bool,
    contents: &FileContents,
    patch: &mut Map<String, Value>,
) -> Result<FileContents, SyncError> {
    let mut uploaded = FileContents::default();
    let edited = read_detached_inline_attachments(edited_icalendar, None)?;
    let before = current.links.as_ref();
    let after = series_after(before, patch);
    let after = after.as_ref();
    let mut written = BTreeSet::new();
    if !edited.is_empty() {
        let series_now = read_inline_attachments(edited_icalendar)?;
        let base_text = base.map(|base| base.icalendar);
        let series_was = base_text.map(read_inline_attachments).transpose()?;
        let mut shown = match base_text {
            Some(text) => read_detached_inline_attachments(text, None)?,
            None => BTreeMap::new(),
        };
        let mut used = override_keys(current);
        used.extend(
            [before, after]
                .into_iter()
                .flatten()
                .flat_map(Links::keys)
                .cloned(),
        );
        for (id, files) in edited {
            let held = after_patch(patch, current, &id);
            let held = held.unwrap_or_else(|| Value::Object(Map::new()));
            let Some(fields) = changed(&held) else {
                continue;
            };
            let mut base_files = shown
                .remove(&id)
                .unwrap_or_else(|| inherited(series_was.as_deref(), &series_now, &files));
            if received {
                // The message can name only the files that differ, so no file goes.
                base_files = more_than(&base_files, &more_than(&base_files, &files));
            }
            let mut event = CalendarEvent::default();
            event.id = Some(Id::from(uid));
            event.links = Some(links_with(before, fields));
            let on_conflict = base.map(|base| base.on_conflict).unwrap_or_default();
            let Some(change) = merge_files(
                client,
                account_id,
                &event,
                base_files,
                files,
                on_conflict,
                contents,
            )?
            else {
                continue;
            };
            let mut add = Vec::with_capacity(change.add.len());
            for file in change.add {
                let link = upload_one(client, account_id, &file)?;
                uploaded.add_blob_of(&link, file.data.clone());
                add.push((alloc_link_key(file.key.as_deref(), &mut used), link));
            }
            let fields = with_links(fields, before, after, &change.remove, &add);
            write(patch, current, &id, Value::Object(fields));
            written.insert(id);
        }
    }
    let is_empty = |links: Option<&Links>| links.is_none_or(BTreeMap::is_empty);
    if is_empty(before) != is_empty(after) {
        let sent = patch.get(OVERRIDES).and_then(Value::as_object);
        let held = current.recurrence_overrides.iter().flatten();
        let ids: BTreeSet<String> = held
            .map(|(id, _)| id)
            .chain(sent.into_iter().flatten().map(|(id, _)| id))
            .filter(|id| !written.contains(*id))
            .cloned()
            .collect();
        for id in ids {
            let held = after_patch(patch, current, &id);
            let Some(fields) = held.as_ref().and_then(changed) else {
                continue;
            };
            let new = with_links(fields, before, after, &[], &[]);
            if new != *fields {
                write(patch, current, &id, Value::Object(new));
            }
        }
    }
    Ok(uploaded)
}

/// `text`, a base with the changes of the updates `sent` whose answers got lost, also with
/// the files of its occurrences. The second value tells if a file differs from `base`.
///
/// `sent` has the most recent update first.
pub(crate) fn with_files_after(
    client: &Client,
    account_id: &Id,
    current: &CalendarEvent,
    mut text: String,
    base: &str,
    sent: &[String],
    contents: &FileContents,
) -> (String, bool) {
    let detached = |text: &str| read_detached_inline_attachments(text, None).unwrap_or_default();
    let of_series = |text: &str| read_inline_attachments(text).unwrap_or_default();
    let (series_was, before) = (of_series(base), detached(base));
    let updates: Vec<_> = sent
        .iter()
        .map(|text| (text, of_series(text), detached(text)))
        .collect();
    let ids = updates.iter().flat_map(|(_, _, own)| own.keys());
    let ids: BTreeSet<&String> = ids.chain(before.keys()).collect();
    let in_text = detached(&text);
    let mut is_changed = false;
    for id in ids {
        let own = before.get(id);
        let base_files = own.unwrap_or(&series_was).clone();
        let files_in = |(_, series, files): &(_, Vec<_>, BTreeMap<String, Vec<_>>)| {
            let files = files.get(id)?;
            if own.is_some() {
                return Some(files.clone());
            }
            // The occurrence had the files of the series, so only its own changes count.
            let from = inherited(Some(&series_was), series, files);
            let kept = more_than(&base_files, &more_than(&from, files));
            Some(kept.into_iter().chain(more_than(files, &from)).collect())
        };
        let updates_of_id = updates.iter().filter_map(files_in).collect();
        let held = current.recurrence_overrides.as_ref();
        let held = held.and_then(|held| held.get(id)).cloned();
        let held = held.unwrap_or_else(|| Value::Object(Map::new()));
        let Some(fields) = changed(&held) else {
            continue;
        };
        let mut event = CalendarEvent::default();
        event.id = current.id.clone();
        event.links = Some(links_with(current.links.as_ref(), fields));
        let (files, differs) = files_since(
            client,
            account_id,
            &event,
            base_files,
            updates_of_id,
            contents,
        );
        is_changed |= differs;
        // `text` can come from the server with no files.
        let is_missing = own.is_some() && in_text.get(id) != Some(&files);
        if differs || is_missing {
            // The oldest update has the first form of a new occurrence.
            let donor = updates
                .iter()
                .rev()
                .find(|(_, _, own)| own.contains_key(id));
            let donor = own.map_or(donor.map(|(text, _, _)| text.as_str()), |_| Some(base));
            text = with_occurrence_files(&text, id, &resolved(files), donor);
        }
    }
    (text, is_changed)
}

/// Uploads the files that the changed occurrences of the new `event` have and its series
/// does not have, and gives their content.
///
/// A file of the series that an occurrence does not have stays in it: the text does not tell
/// if the user removed it there or added it to the series later.
pub(crate) fn upload_for_create(
    client: &Client,
    account_id: &Id,
    icalendar: &str,
    event: &mut CalendarEvent,
) -> Result<FileContents, SyncError> {
    let mut uploaded = FileContents::default();
    let series = read_inline_attachments(icalendar)?;
    let mut used: BTreeSet<String> = event
        .links
        .iter()
        .flatten()
        .map(|(k, _)| k.clone())
        .collect();
    for (id, files) in read_detached_inline_attachments(icalendar, None)? {
        let new = more_than(&files, &series);
        if new.is_empty() {
            continue;
        }
        let held = event.recurrence_overrides.as_ref();
        let held = held.and_then(|overrides| overrides.get(&id)).cloned();
        let held = held.unwrap_or_else(|| Value::Object(Map::new()));
        let Some(fields) = changed(&held) else {
            continue;
        };
        let mut add = Vec::with_capacity(new.len());
        for file in new {
            let link = upload_one(client, account_id, &file)?;
            uploaded.add_blob_of(&link, file.data.clone());
            add.push((alloc_link_key(file.key.as_deref(), &mut used), link));
        }
        let links = event.links.as_ref();
        let fields = with_links(fields, links, links, &[], &add);
        event
            .recurrence_overrides
            .get_or_insert_with(BTreeMap::new)
            .insert(id, Value::Object(fields));
    }
    Ok(uploaded)
}
