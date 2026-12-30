// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Blob upload, download, and 3-way diffing for calendar file attachments.
//!
//! File attachments are stored on the server as JSCalendar `links` entries
//! referencing JMAP blobs (`blobId`, `contentType`, `size`, `title`,
//! `rel: "enclosure"`, RFC 8984 section 4.2.7). Plain `href`-only links stay
//! untouched and continue to be handled by [`crate::patch`].

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::sync::{Mutex, PoisonError};

use jmap_client::Client;
use jmap_ical::{
    InlineAttachment, ResolvedAttachment, event_to_ical_with_attachments,
    read_detached_inline_attachments, read_inline_attachments, sanitize_filename, valid_media_type,
};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value, json};

use crate::file_merge::{Plan, plan, same_file};
use crate::occurrence_files::override_keys;
use crate::{Base, OnConflict, SyncError};

/// Link relation for file attachments (RFC 8984 section 4.2.7 / IANA Link Relations).
pub const ENCLOSURE_REL: &str = "enclosure";

/// Default upper bound for downloading a single attachment blob when the server
/// does not advertise `maxSizeUpload`.
const DEFAULT_MAX_DOWNLOAD_BYTES: u64 = 50 * 1024 * 1024;

/// Minimum download ceiling so reading an attachment from a server with a tiny
/// upload limit still works.
const MIN_DOWNLOAD_BYTES: u64 = 1024 * 1024;

/// Hard safety ceiling for downloading a single attachment blob into memory.
const HARD_MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024;

/// Maximum number of `blobId` file attachments downloaded for one event.
///
/// Bounding the count per event keeps a single event with hundreds or
/// thousands of `blobId` links from causing unbounded HTTP round-trips and
/// memory amplification when EDS stores every attachment inline as base64.
/// Links above this limit are skipped without retrying and stay untouched on
/// the server across unrelated edits. Plain `href` links do not count.
pub const MAX_ATTACHMENTS_PER_EVENT: usize = 32;

/// The size of the largest blob that this client downloads.
fn max_download_bytes(client: &Client) -> u64 {
    let limit = client.session().max_size_upload();
    limit
        .unwrap_or(DEFAULT_MAX_DOWNLOAD_BYTES)
        .clamp(MIN_DOWNLOAD_BYTES, HARD_MAX_DOWNLOAD_BYTES)
}

/// Returns true if `link` carries a non-empty `blobId`.
pub fn has_blob_id(link: &Value) -> bool {
    link.get("blobId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

/// The `blobId` of `link`.
pub(crate) fn blob_id(link: &Value) -> Option<String> {
    link.get("blobId")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The sanitized title of `link`.
pub(crate) fn title_of(link: &Value) -> String {
    let title = link.get("title").and_then(Value::as_str);
    sanitize_filename(title.unwrap_or_default())
}

/// Result of downloading an event's attachment blobs.
#[derive(Default)]
pub(crate) struct DownloadedAttachments {
    /// Blobs that downloaded successfully, in link-key order.
    pub files: Vec<ResolvedAttachment>,
    /// Links whose blob download failed, with their computed local filename and metadata.
    pub failed: Vec<FailedAttachment>,
    /// First failure that can succeed on a later try (`can_download_later`).
    pub later: Option<jmap_client::Error>,
}

/// The content of the files that a save uploaded or downloaded.
#[derive(Clone, Default)]
pub(crate) struct FileContents {
    /// By `blobId`. A blob never changes (RFC 8620 section 6).
    by_blob: BTreeMap<String, Vec<u8>>,
    /// The links that the save writes, by key.
    written: BTreeMap<String, Value>,
}

impl FileContents {
    /// Adds the files that `event` had when they were downloaded.
    pub fn add_downloaded(&mut self, downloaded: DownloadedAttachments, event: &CalendarEvent) {
        for file in downloaded.files {
            let link = event.links.as_ref().and_then(|links| links.get(&file.key));
            if let Some(blob) = link.and_then(blob_id) {
                self.by_blob.insert(blob, file.data);
            }
        }
    }

    fn add_uploaded(&mut self, key: &str, link: &Value, data: Vec<u8>) {
        if let Some(blob) = blob_id(link) {
            self.by_blob.insert(blob, data);
            self.written.insert(key.to_owned(), link.clone());
        }
    }

    /// Adds the content of the blob of `link`.
    pub fn add_blob_of(&mut self, link: &Value, data: Vec<u8>) {
        if let Some(blob) = blob_id(link) {
            self.by_blob.insert(blob, data);
        }
    }

    /// Adds the blobs of `other`.
    pub fn add_blobs(&mut self, other: Self) {
        self.by_blob.extend(other.by_blob);
    }

    /// The content of `blob`.
    pub fn of_blob(&self, blob: &str) -> Option<&Vec<u8>> {
        self.by_blob.get(blob)
    }

    /// Forgets which links the save writes. Call this if the event was not read in the
    /// request of the write, because another client can have changed a link since.
    pub fn forget_written(&mut self) {
        self.written.clear();
    }

    /// The content of the link `key` of the stored `event`.
    ///
    /// Stalwart gives an uploaded blob a new id when it stores the event, so a written
    /// link also counts if only its `blobId` differs. It does not count if a second link
    /// looks the same: then only a download tells which content belongs to which link.
    fn get(&self, key: &str, event: &CalendarEvent) -> Option<&Vec<u8>> {
        let links = event.links.as_ref()?;
        let link = links.get(key)?;
        let same = |other: &&Value| {
            ["size", "title", "contentType"]
                .iter()
                .all(|name| other.get(name) == link.get(name))
        };
        self.by_blob.get(&blob_id(link)?).or_else(|| {
            let written = self.written.get(key).filter(same)?;
            let only = links.values().filter(same).count() == 1;
            self.by_blob.get(&blob_id(written).filter(|_| only)?)
        })
    }
}

/// Which blob each file has that this process gave to EDS.
///
/// The text that EDS shows has the content of the files, but not their `blobId`. With
/// both, a refresh does not download a file that EDS already shows.
#[derive(Default)]
pub(crate) struct ShownFiles {
    hasher: RandomState,
    /// The hash of the content by `blobId`, for each event with files.
    by_event: Mutex<BTreeMap<Id, BTreeMap<String, u64>>>,
}

impl ShownFiles {
    /// Notes that EDS gets `files` for `event`.
    ///
    /// `occurrences` has the content of the blobs that its occurrences show.
    pub fn note(
        &self,
        event: &CalendarEvent,
        files: &[ResolvedAttachment],
        occurrences: &BTreeMap<String, Vec<u8>>,
    ) {
        let Some(id) = &event.id else { return };
        let links = event.links.as_ref();
        let of_series = files.iter().filter_map(|file| {
            let blob = blob_id(links?.get(&file.key)?)?;
            Some((blob, self.hasher.hash_one(&file.data)))
        });
        let of_occurrences = occurrences.iter();
        let hashes: BTreeMap<String, u64> = of_occurrences
            .map(|(blob, data)| (blob.clone(), self.hasher.hash_one(data)))
            .chain(of_series)
            .collect();
        let mut by_event = self.by_event.lock().unwrap_or_else(PoisonError::into_inner);
        if hashes.is_empty() {
            by_event.remove(id);
        } else {
            by_event.insert(id.clone(), hashes);
        }
    }

    /// The content of the files of `event` that `shown`, the component in EDS, has.
    pub fn contents(&self, event: &CalendarEvent, shown: Option<&str>) -> FileContents {
        let mut contents = FileContents::default();
        let (Some(id), Some(shown)) = (&event.id, shown) else {
            return contents;
        };
        let by_event = self.by_event.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(hashes) = by_event.get(id).cloned() else {
            return contents;
        };
        drop(by_event);
        let of_occurrences = read_detached_inline_attachments(shown, None).unwrap_or_default();
        let of_series = read_inline_attachments(shown).unwrap_or_default();
        for file in of_series.iter().chain(of_occurrences.values().flatten()) {
            let hash = self.hasher.hash_one(&file.data);
            // Two blobs can have the same content.
            for (blob, _) in hashes.iter().filter(|(_, known)| **known == hash) {
                contents.by_blob.insert(blob.clone(), file.data.clone());
            }
        }
        contents
    }
}

/// What [`patch_attachments_with_downloaded`] learned about the files of an event.
#[derive(Default)]
pub(crate) struct SavedFiles {
    /// The files on the server, if the save does not change them.
    pub unchanged: Option<DownloadedAttachments>,
    /// The files that the user saw before the edit.
    pub base: Vec<InlineAttachment>,
    /// The content of the files after the save, if the save changes them.
    pub contents: FileContents,
}

/// Metadata of a link whose blob download failed, used to keep an existing
/// cached copy when a save writes no change to that link.
pub(crate) struct FailedAttachment {
    pub key: String,
    pub filename: String,
    pub title: Option<String>,
    pub content_type: Option<String>,
}

/// Downloads up to [`MAX_ATTACHMENTS_PER_EVENT`] `blobId` links of `event`
/// (in link-key order) for rendering as inline binary `ATTACH`.
///
/// A cancelled download returns [`SyncError::Client`] with
/// [`jmap_client::Error::Cancelled`] so an interrupted sync does not cache an
/// event missing its attachments. Other per-blob download failures are logged
/// and reported, so one broken blob does not prevent loading the calendar.
/// Links beyond [`MAX_ATTACHMENTS_PER_EVENT`] are logged and skipped without
/// triggering a retry on later refreshes.
///
/// This also downloads each file over the limit that has the key or the title of
/// a file in `known`. Without it, a save cannot tell what the user did with that
/// file, and adds it again. Only one link for each file in `known` can match by title.
///
/// A file in `contents` is not downloaded.
pub(crate) fn download_attachments_detailed(
    client: &Client,
    account_id: &Id,
    event: &CalendarEvent,
    known: &[&InlineAttachment],
    contents: &FileContents,
) -> Result<DownloadedAttachments, SyncError> {
    let max_bytes = max_download_bytes(client);

    let uid = event.id.as_ref().map_or("", |id| id.as_str());
    let blobs = || {
        let links = event.links.iter().flatten();
        links.filter(|(_, link)| has_blob_id(link))
    };
    let has_key = |key: &str| known.iter().any(|file| file.key.as_deref() == Some(key));
    let mut names: Vec<String> = known.iter().map(|file| file.effective_filename()).collect();
    let mut has_name = |link: &Value| {
        let title = title_of(link);
        let at = names.iter().position(|name| *name == title);
        at.map(|at| names.swap_remove(at)).is_some()
    };
    let links: Vec<(&str, &Value)> = blobs()
        .enumerate()
        .filter(|(at, (key, link))| {
            // Each link takes its name, also a link below the limit.
            let named = has_name(link);
            *at < MAX_ATTACHMENTS_PER_EVENT || has_key(key) || named
        })
        .map(|(_, (key, link))| (key.as_str(), link))
        .collect();
    let total_blobs = blobs().count();
    if total_blobs > links.len() {
        tracing::warn!(
            account_id = account_id.as_str(),
            uid,
            count = total_blobs,
            limit = MAX_ATTACHMENTS_PER_EVENT,
            skipped = total_blobs - links.len(),
            "event has more file attachments than the per-event download limit; skipping the rest"
        );
    }

    let titles: Vec<(&str, String)> = links
        .iter()
        .map(|(key, link)| (*key, title_of(link)))
        .collect();

    let mut files = Vec::new();
    let mut failed = Vec::new();
    let mut later = None;
    for (((key, link), (_, title)), filename) in links
        .into_iter()
        .zip(&titles)
        .zip(local_names(uid, &titles))
    {
        let blob_id = link["blobId"].as_str().unwrap_or_default();
        let content_type = link
            .get("contentType")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // A file over the limit does not download at the next refresh, so do not show it now.
        let held = contents
            .get(key, event)
            .filter(|data| data.len() as u64 <= max_bytes);
        let data = match held {
            Some(data) => Ok(data.clone()),
            None => client.download_blob(account_id, &Id::from(blob_id), &filename, max_bytes),
        };
        match data {
            Ok(data) => {
                let mut attachment = ResolvedAttachment::new(key, filename, data);
                attachment.content_type = content_type;
                attachment.title = (*title != attachment.filename).then(|| title.clone());
                files.push(attachment);
            }
            Err(jmap_client::Error::Cancelled) => {
                return Err(SyncError::Client(jmap_client::Error::Cancelled));
            }
            Err(error) => {
                tracing::warn!(
                    account_id = account_id.as_str(),
                    key,
                    blob_id,
                    %error,
                    "failed to download calendar attachment blob"
                );
                let title = (*title != filename).then(|| title.clone());
                failed.push(FailedAttachment {
                    key: key.to_owned(),
                    filename,
                    title,
                    content_type,
                });
                if jmap_object_sync::can_download_later(&error) {
                    later.get_or_insert(error);
                }
            }
        }
    }
    Ok(DownloadedAttachments {
        files,
        failed,
        later,
    })
}

/// The files of `base` after the updates `sent`, whose answers got lost.
///
/// The second value tells if the server shows a file change of these updates. Each file counts on
/// its own, because the texts do not tell which of the updates arrived.
pub(crate) fn files_after(
    client: &Client,
    account_id: &Id,
    current: &CalendarEvent,
    base: &str,
    sent: &[String],
    shown_files: &ShownFiles,
) -> (Vec<ResolvedAttachment>, bool) {
    let contents = shown_files.contents(current, Some(base));
    let base = read_inline_attachments(base).unwrap_or_default();
    let updates = sent
        .iter()
        .filter_map(|text| read_inline_attachments(text).ok());
    let updates: Vec<_> = updates.collect();
    let (files, is_changed) = files_since(client, account_id, current, base, updates, &contents);
    (resolved(files), is_changed)
}

/// As [`files_after`], for the files `base` of the series or of one occurrence, and the files
/// in each of the `updates`. `current` has the links that the server shows for them.
pub(crate) fn files_since(
    client: &Client,
    account_id: &Id,
    current: &CalendarEvent,
    base: Vec<InlineAttachment>,
    mut updates: Vec<Vec<InlineAttachment>>,
    contents: &FileContents,
) -> (Vec<InlineAttachment>, bool) {
    for files in &mut updates {
        restore_overwritten(files, &base);
        restore_links(files, &base, &[]);
    }
    let copies = |files: &[InlineAttachment], file: &InlineAttachment| {
        files.iter().filter(|other| same_file(other, file)).count()
    };

    let mut after = base.clone();
    let mut seen: Vec<&InlineAttachment> = Vec::new();
    for file in base.iter().chain(updates.iter().flatten()) {
        if seen.iter().any(|earlier| same_file(earlier, file)) {
            continue;
        }
        seen.push(file);
        let before = copies(&base, file);
        let counts = || updates.iter().map(|files| copies(files, file));
        let least = counts().chain([before]).min().unwrap_or(before);
        let most = counts().chain([before]).max().unwrap_or(before);
        if least == most {
            continue;
        }
        // The save reads the file again, and reports an error.
        let Ok(mut keys) = links_with(client, account_id, current, file, contents) else {
            continue;
        };
        let now = keys.len().clamp(least, most);
        let with_link = |other: &InlineAttachment| {
            let key = other.key.as_ref();
            key.is_some_and(|key| keys.contains(key))
        };
        // The next save knows a file by its name in EDS, so the copy that the user has stays.
        let is_shown = |copy: &InlineAttachment| {
            let same = |other: &InlineAttachment| {
                other.filename == copy.filename && other.data == copy.data
            };
            updates.first().is_some_and(|files| files.iter().any(same))
        };
        for _ in now..before {
            let copy = (0..after.len())
                .filter(|&at| same_file(&after[at], file))
                .min_by_key(|&at| (is_shown(&after[at]), with_link(&after[at])));
            if let Some(at) = copy {
                after.remove(at);
            }
        }
        let no_link: Vec<usize> = (0..after.len())
            .filter(|&at| now < before && same_file(&after[at], file) && !with_link(&after[at]))
            .collect();
        keys.retain(|key| !after.iter().any(|other| other.key.as_ref() == Some(key)));
        for (at, key) in no_link.into_iter().zip(keys.iter()) {
            after[at].key = Some(key.clone());
        }
        for key in keys.into_iter().take(now.saturating_sub(before)) {
            let mut added = file.clone();
            added.key = Some(key);
            after.push(added);
        }
    }
    let is_changed = after != base;
    (after, is_changed)
}

/// `files` in the form that a component shows.
pub(crate) fn resolved(files: Vec<InlineAttachment>) -> Vec<ResolvedAttachment> {
    files.into_iter().map(resolved_from_inline).collect()
}

/// The keys of the links of `event` that have the name and the content of `file`.
fn links_with(
    client: &Client,
    account_id: &Id,
    event: &CalendarEvent,
    file: &InlineAttachment,
    contents: &FileContents,
) -> Result<Vec<String>, jmap_client::Error> {
    let name = file.effective_filename();
    let length = file.data.len() as u64;
    let mut keys = Vec::new();
    for (key, link) in event.links.iter().flatten() {
        let size = link.get("size").and_then(Value::as_u64);
        let Some(blob) = blob_id(link).filter(|_| has_blob_id(link)) else {
            continue;
        };
        if title_of(link) != name || size.is_some_and(|size| size != length) {
            continue;
        }
        let is_equal = match contents.get(key, event) {
            Some(data) => *data == file.data,
            None => {
                let limit = max_download_bytes(client);
                client.download_blob(account_id, &Id::from(blob), &name, limit)? == file.data
            }
        };
        if is_equal {
            keys.push(key.clone());
        }
    }
    Ok(keys)
}

fn resolved_from_inline(file: InlineAttachment) -> ResolvedAttachment {
    let filename = file.filename.clone();
    let filename = filename.unwrap_or_else(|| file.effective_filename());
    let mut resolved = ResolvedAttachment::new(file.key.unwrap_or_default(), filename, file.data);
    resolved.title = file.title;
    resolved.content_type = file.content_type;
    resolved
}

fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_owned).collect()
}

/// `icalendar` with `files` in place of the files of its series. A link to a web page stays.
pub(crate) fn with_files(icalendar: &str, files: &[ResolvedAttachment]) -> String {
    let mut lines = split_lines(icalendar);
    let Some(series) = event_lines(&lines).into_iter().find(|e| !e.is_occurrence) else {
        return icalendar.to_owned();
    };
    replace_files(&mut lines, series, files);
    lines.concat()
}

/// `icalendar` with `files` in place of the files of its occurrence `id`.
///
/// If `icalendar` has no component for the occurrence, it gets the one of `donor`.
pub(crate) fn with_occurrence_files(
    icalendar: &str,
    id: &str,
    files: &[ResolvedAttachment],
    donor: Option<&str>,
) -> String {
    let mut lines = split_lines(icalendar);
    if let Some(occurrence) = occurrence_lines(&lines, id) {
        replace_files(&mut lines, occurrence, files);
        return lines.concat();
    }
    let mut given = split_lines(donor.unwrap_or_default());
    let end = event_lines(&lines).last().map(|event| event.lines.end);
    let (Some(end), Some(occurrence)) = (end, occurrence_lines(&given, id)) else {
        return icalendar.to_owned();
    };
    let whole = occurrence.lines.clone();
    replace_files(&mut given, occurrence, files);
    lines.insert(end, given[whole].concat());
    lines.concat()
}

/// `shown` with the link key and the title that each of its files has in `server`.
///
/// `shown` is the text of an open editor. EDS dropped the two when it stored the files, and with
/// no title, a file whose local name is a different one is not found on the server.
pub fn with_links_of(shown: &str, server: &str) -> String {
    let stored = read_inline_attachments(server).unwrap_or_default();
    let mut text = shown.to_owned();
    let mut files = read_inline_attachments(shown).unwrap_or_default();
    if take_links(&mut files, &stored) {
        text = with_files(&text, &resolved(files));
    }
    let of_occurrences = |text| read_detached_inline_attachments(text, None).unwrap_or_default();
    let stored_there = of_occurrences(server);
    for (id, mut files) in of_occurrences(shown) {
        // An occurrence with no component of its own has the files of the series.
        if take_links(&mut files, stored_there.get(&id).unwrap_or(&stored)) {
            text = with_occurrence_files(&text, &id, &resolved(files), None);
        }
    }
    text
}

/// Gives the files with no key and no title those of an equal file in `stored`. Returns
/// whether one changed.
fn take_links(files: &mut [InlineAttachment], stored: &[InlineAttachment]) -> bool {
    let is_known = |file: &InlineAttachment| file.key.is_some() || file.title.is_some();
    let used: Vec<_> = files.iter().filter_map(|file| file.key.clone()).collect();
    let mut free: Vec<_> = stored.iter().collect();
    free.retain(|own| own.key.as_ref().is_some_and(|key| !used.contains(key)));
    let mut is_changed = false;
    for file in files.iter_mut().filter(|file| !is_known(file)) {
        let same = |own: &&InlineAttachment| own.data == file.data && own.filename == file.filename;
        if let Some(at) = free.iter().position(same) {
            let own = free.remove(at);
            file.key = own.key.clone();
            file.title = own.title.clone();
            is_changed = true;
        }
    }
    is_changed
}

fn replace_files(lines: &mut [String], event: EventLines, files: &[ResolvedAttachment]) {
    let rendered = event_to_ical_with_attachments(&CalendarEvent::default(), files);
    let rendered = split_lines(&rendered);
    let new = event_lines(&rendered).into_iter().next();
    let new: String = new
        .into_iter()
        .flat_map(|event| event.files)
        .map(|property| rendered[property].concat())
        .collect();
    lines[event.lines.end - 1].insert_str(0, &new);
    for property in event.files {
        if is_inline_file(&lines[property.clone()].concat()) {
            lines[property].fill(String::new());
        }
    }
}

/// The lines of the changed occurrence `id`.
fn occurrence_lines(lines: &[String], id: &str) -> Option<EventLines> {
    let events = event_lines(lines);
    let without_files = |event: &EventLines| -> String {
        let has_file = |at: &usize| event.files.iter().any(|file| file.contains(at));
        let kept = event.lines.clone().filter(|at| !has_file(at));
        kept.map(|at| lines[at].as_str()).collect()
    };
    let first = events.first()?.lines.start;
    let last = events.last()?.lines.end;
    let (head, tail) = (lines[..first].concat(), lines[last..].concat());
    let series = events.iter().find(|event| !event.is_occurrence);
    let series = series.map(&without_files).unwrap_or_default();
    events
        .into_iter()
        .filter(|e| e.is_occurrence)
        .find(|event| {
            // The time zones and the series tell which key the `RECURRENCE-ID` means.
            let alone = format!("{head}{series}{}{tail}", without_files(event));
            read_detached_inline_attachments(&alone, None).is_ok_and(|all| all.contains_key(id))
        })
}

/// Whether the `ATTACH` property `line` has the content of a file.
fn is_inline_file(line: &str) -> bool {
    let event = format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n{line}END:VEVENT\r\nEND:VCALENDAR\r\n");
    read_inline_attachments(&event).is_ok_and(|files| !files.is_empty())
}

/// The lines of one `VEVENT`.
struct EventLines {
    lines: Range<usize>,
    is_occurrence: bool,
    /// The lines of each `ATTACH` property.
    files: Vec<Range<usize>>,
}

fn event_lines(lines: &[String]) -> Vec<EventLines> {
    let (mut open, mut events) = (Vec::new(), Vec::<EventLines>::new());
    let mut in_file = false;
    for (index, line) in lines.iter().enumerate() {
        // A folded line continues the line before it (RFC 5545 section 3.1).
        if line.starts_with([' ', '\t']) {
            let file = events.last_mut().and_then(|event| event.files.last_mut());
            if let (true, Some(file)) = (in_file, file) {
                file.end = index + 1;
            }
            continue;
        }
        in_file = false;
        let (name, rest) = line.split_at(line.find([':', ';']).unwrap_or(line.len()));
        let name = name.trim_end().to_ascii_uppercase();
        let in_event = open.last().is_some_and(|component| component == "VEVENT");
        if name == "BEGIN" {
            let component = rest.trim_start_matches(':').trim_end().to_ascii_uppercase();
            if component == "VEVENT" {
                events.push(EventLines {
                    lines: index..index + 1,
                    is_occurrence: false,
                    files: Vec::new(),
                });
            }
            open.push(component);
            continue;
        }
        if name == "END" {
            open.pop();
        }
        let Some(event) = events.last_mut().filter(|_| in_event) else {
            continue;
        };
        match name.as_str() {
            "END" => event.lines.end = index + 1,
            "RECURRENCE-ID" => event.is_occurrence = true,
            "ATTACH" => {
                in_file = true;
                event.files.push(index..index + 1);
            }
            _ => {}
        }
    }
    events
}

/// Keeps the base copy of any attachment whose server link is still present but
/// failed to download, returning the merged files in link-key order and whether
/// a transient failure still needs a later refresh retry.
pub(crate) fn keep_failed_from_base(
    downloaded: DownloadedAttachments,
    base: &[InlineAttachment],
) -> (Vec<ResolvedAttachment>, bool) {
    let retry_files = downloaded.later.is_some();
    if downloaded.failed.is_empty() || base.is_empty() {
        return (downloaded.files, retry_files);
    }
    let mut by_key: BTreeMap<String, ResolvedAttachment> = downloaded
        .files
        .into_iter()
        .map(|file| (file.key.clone(), file))
        .collect();
    for miss in downloaded.failed {
        if let Some(found) = base
            .iter()
            .find(|file| file.key.as_deref() == Some(miss.key.as_str()))
        {
            let mut attachment =
                ResolvedAttachment::new(miss.key.clone(), miss.filename, found.data.clone());
            attachment.content_type = miss.content_type.or_else(|| found.content_type.clone());
            attachment.title = miss.title;
            by_key.insert(miss.key, attachment);
        }
    }
    (by_key.into_values().collect(), retry_files)
}

/// The longest part of a link key that a file name shows.
const MAX_KEY_TAG: usize = 8;

/// The longest extension, with its dot, that stays when a name is cut.
const MAX_EXTENSION: usize = 16;

/// The longest file name on Linux, in bytes.
const MAX_FILE_NAME: usize = 255;

/// The random suffix (`.XXXXXX`) of the temporary file that GLib writes first.
const TEMPORARY_SUFFIX: usize = 7;

/// The longest `RECURRENCE-ID` in a local path, with the hyphen before it.
const OCCURRENCE: usize = "-20261211T100000Z".len();

/// The longest `uid` that a local path of an occurrence has as it is.
const MAX_UID_IN_PATH: usize = 64;

/// The name in place of `uid` in the local paths of the files of the occurrence `id`.
///
/// It is not longer than a long `uid`, so the file names of the event have the same space.
pub fn occurrence_path_uid(uid: &str, id: &str) -> String {
    if uid.len() > MAX_UID_IN_PATH {
        return format!("{}-{id}", jmap_object_sync::revision_of(uid));
    }
    format!("{uid}-{id}")
}

/// The bytes that a local file name can have after the `uid` of its event.
fn room_for_name(uid: &str) -> usize {
    let longest = uid.len().max(uid.len().min(MAX_UID_IN_PATH) + OCCURRENCE);
    MAX_FILE_NAME.saturating_sub(longest + "-".len() + TEMPORARY_SUFFIX)
}

/// The file of `link` with a local name that no other file in `shown` has.
pub(crate) fn local_name_beside(
    uid: &str,
    key: &str,
    link: &Value,
    data: Vec<u8>,
    shown: &[ResolvedAttachment],
) -> ResolvedAttachment {
    let title = title_of(link);
    let own_title = |file: &ResolvedAttachment| match &file.title {
        Some(title) => title.clone(),
        None => file.filename.clone(),
    };
    let same = |file: &&ResolvedAttachment| file.data == data && own_title(file) == title;
    let filename = shown.iter().find(same).map(|file| file.filename.clone());
    let filename = filename.unwrap_or_else(|| {
        let taken: BTreeSet<String> = shown.iter().map(|f| cache_name(&f.filename)).collect();
        let room = room_for_name(uid);
        let name = local_name(&title, "", room);
        if taken.contains(&cache_name(&name)) {
            tagged_name(&title, key, room, |name| !taken.contains(name))
        } else {
            name
        }
    });
    let mut file = ResolvedAttachment::new(key, filename, data);
    file.content_type = link
        .get("contentType")
        .and_then(Value::as_str)
        .map(str::to_owned);
    file.title = (title != file.filename).then_some(title);
    file
}

/// The first name for `title` with the link key `key` whose cache name is `free`.
fn tagged_name(
    title: &str,
    key: &str,
    room: usize,
    mut free: impl FnMut(&String) -> bool,
) -> String {
    let tag: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    let tag = &tag[tag.len().saturating_sub(MAX_KEY_TAG)..];
    let mut name = local_name(title, &format!(" ({tag})"), room);
    let mut count = 1;
    while !free(&cache_name(&name)) {
        count += 1;
        name = local_name(title, &format!(" ({tag}-{count})"), room);
    }
    name
}

/// The local file name for each `(key, title)`: the title, plus the link key if
/// EDS would write two files of the event to one path.
///
/// The key, and not the position, keeps a name on its file when another client
/// adds or removes a file. EDS puts `uid` and `-` before each name.
fn local_names(uid: &str, files: &[(&str, String)]) -> Vec<String> {
    let room = room_for_name(uid);
    let names: Vec<String> = files
        .iter()
        .map(|(_, title)| local_name(title, "", room))
        .collect();
    let mut uses: BTreeMap<String, usize> = BTreeMap::new();
    for name in &names {
        *uses.entry(cache_name(name)).or_default() += 1;
    }
    let mut taken: BTreeSet<String> = uses.keys().cloned().collect();
    files
        .iter()
        .zip(names)
        .map(|((key, title), name)| {
            if uses[&cache_name(&name)] == 1 {
                return name;
            }
            tagged_name(title, key, room, |name| taken.insert(name.clone()))
        })
        .collect()
}

/// `title` with `suffix` before the extension, cut to `room` bytes.
///
/// Evolution shows this name, so it has no character that changes the text
/// direction. With one, `invoice<U+202E>fdp.exe` looks like `invoiceexe.pdf`.
fn local_name(title: &str, suffix: &str, room: usize) -> String {
    let title = title.replace(changes_direction, "");
    let title = title.as_str();
    let (stem, extension) = match title.rfind('.') {
        Some(dot) if dot > 0 && title.len() - dot <= MAX_EXTENSION => title.split_at(dot),
        _ => (title, ""),
    };
    let end = stem.floor_char_boundary(room.saturating_sub(suffix.len() + extension.len()));
    sanitize_filename(&format!("{}{suffix}{extension}", &stem[..end]))
}

/// The name as EDS writes it to its cache: `e_filename_make_safe` puts `_` for
/// each byte of an unsafe or unprintable character.
///
/// This also replaces printable symbols that are not ASCII. That can only make
/// two names equal that EDS keeps apart. Use it to choose new names.
fn cache_name(name: &str) -> String {
    replace_unsafe(name, |c| c.is_alphanumeric())
}

/// The name as EDS surely writes it to its cache. Use it to find files that EDS overwrote.
///
/// This replaces only the characters that `g_unichar_isprint` surely refuses:
/// controls and format characters. Two names that are equal here are equal in EDS.
fn surely_cache_name(name: &str) -> String {
    replace_unsafe(name, |c| !c.is_control() && !is_format(c))
}

/// `name` with `_` for each byte of a character that EDS replaces.
///
/// `keep` tells if EDS keeps a character that is not ASCII.
fn replace_unsafe(name: &str, keep: impl Fn(char) -> bool) -> String {
    name.chars()
        .map(|c| {
            let safe = match c.is_ascii() {
                true => !c.is_ascii_control() && !" /'\"`&();|<>$%{}!#".contains(c),
                false => keep(c),
            };
            match safe {
                true => c.to_string(),
                false => "_".repeat(c.len_utf8()),
            }
        })
        .collect()
}

/// True for the characters with the Unicode property `Bidi_Control`.
fn changes_direction(c: char) -> bool {
    matches!(
        c,
        '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// True for a format character (Unicode category Cf) or an unassigned character
/// between two format characters.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// One attachment that [`upload_for_create_keeping`] uploaded for a new event.
///
/// Kept so a create can render its inline `ATTACH` lines without downloading the
/// blobs back, also when its follow-up read fails.
pub(crate) struct UploadedAttachment {
    key: String,
    link: Value,
    title: String,
    content_type: String,
    data: Vec<u8>,
}

/// Uploads inline binary attachments from `icalendar` and adds them to `event.links`
/// for a `CalendarEvent/set` create.
pub fn upload_for_create(
    client: &Client,
    account_id: &Id,
    icalendar: &str,
    event: &mut CalendarEvent,
) -> Result<(), SyncError> {
    upload_for_create_keeping(client, account_id, icalendar, event).map(|_| ())
}

/// As [`upload_for_create`], returning the uploaded bytes and metadata for local fallback rendering.
pub(crate) fn upload_for_create_keeping(
    client: &Client,
    account_id: &Id,
    icalendar: &str,
    event: &mut CalendarEvent,
) -> Result<Vec<UploadedAttachment>, SyncError> {
    let inline = read_inline_attachments(icalendar)?;
    if inline.is_empty() {
        return Ok(Vec::new());
    }
    let links = event.links.get_or_insert_with(BTreeMap::new);
    let mut used_keys: BTreeSet<String> = links.keys().cloned().collect();
    let mut uploaded = Vec::with_capacity(inline.len());
    for attachment in inline {
        let title = attachment.effective_filename();
        let content_type = content_type_for(&attachment);
        let link = upload_one(client, account_id, &attachment)?;
        let key = alloc_link_key(attachment.key.as_deref(), &mut used_keys);
        links.insert(key.clone(), link.clone());
        uploaded.push(UploadedAttachment {
            key,
            link,
            title,
            content_type,
            data: attachment.data,
        });
    }
    Ok(uploaded)
}

/// The content of the files in `uploaded`.
pub(crate) fn contents_of(uploaded: &[UploadedAttachment]) -> FileContents {
    let mut contents = FileContents::default();
    for file in uploaded {
        contents.add_uploaded(&file.key, &file.link, file.data.clone());
    }
    contents
}

/// Builds [`ResolvedAttachment`] entries for `uploaded` using the same local
/// filename rules as [`download_attachments_detailed`].
pub(crate) fn resolved_from_uploaded(
    uid: &str,
    uploaded: &[UploadedAttachment],
) -> Vec<ResolvedAttachment> {
    if uploaded.is_empty() {
        return Vec::new();
    }
    let titles: Vec<(&str, String)> = uploaded
        .iter()
        .map(|item| (item.key.as_str(), sanitize_filename(&item.title)))
        .collect();
    let names = local_names(uid, &titles);
    uploaded
        .iter()
        .zip(&titles)
        .zip(names)
        .map(|((item, (_, title)), filename)| {
            let mut attachment =
                ResolvedAttachment::new(item.key.clone(), filename, item.data.clone());
            attachment.content_type = Some(item.content_type.clone());
            attachment.title = (*title != attachment.filename).then(|| title.clone());
            attachment
        })
        .collect()
}

/// Gives each unchanged file the link key and the title that EDS dropped, and
/// a file with new content its title.
fn restore_links(
    edited: &mut [InlineAttachment],
    base: &[InlineAttachment],
    server: &[ResolvedAttachment],
) {
    let changed: Vec<&InlineAttachment> = base
        .iter()
        .filter(|shown| {
            !edited
                .iter()
                .any(|file| shown.data == file.data && shown.filename == file.filename)
        })
        .collect();
    for file in edited
        .iter_mut()
        .filter(|file| file.key.is_none() && file.title.is_none())
    {
        let mut same = base
            .iter()
            .filter(|shown| shown.data == file.data && shown.filename == file.filename);
        if let Some(shown) = same.next() {
            // With two such files, nobody can tell which one this is.
            file.key = shown.key.clone().filter(|_| same.next().is_none());
            file.title = shown.title.clone();
        } else if let Some(stored) = server.iter().find(|stored| {
            stored.data == file.data && Some(&stored.filename) == file.filename.as_ref()
        }) {
            file.key = Some(stored.key.clone());
            file.title = stored.title.clone();
        } else {
            // The user opened the file and saved it in the cache of EDS.
            // The cache name tells which file it was, so it keeps that key.
            let mut same = changed
                .iter()
                .filter(|shown| shown.filename == file.filename);
            if let Some(shown) = same.next() {
                file.key = shown.key.clone().filter(|_| same.next().is_none());
                file.title = shown.title.clone();
            }
        }
    }
}

/// Gives back the content of files that EDS overwrote in its cache.
///
/// Up to 0.8.2-rc3, a component could have two files with one cache file.
/// EDS then kept only the content of the last one, for both.
///
/// Up to 0.8.3, Evolution also wrote a new file over an older one with the same name. The event
/// then has more files with this name and content than the user saw with this name.
fn restore_overwritten(edited: &mut [InlineAttachment], base: &[InlineAttachment]) {
    let cached = |file: &InlineAttachment| file.filename.as_deref().map(surely_cache_name);
    let with_name = |name: &Option<String>| base.iter().filter(|f| f.filename == *name).count();
    let is_written_over = |file: &InlineAttachment| {
        let same =
            |other: &&InlineAttachment| other.filename == file.filename && other.data == file.data;
        edited.iter().filter(same).count() > with_name(&file.filename)
    };
    let written_over: Vec<bool> = edited.iter().map(is_written_over).collect();
    let mut unpaired: Vec<&InlineAttachment> = base.iter().collect();
    let mut changed = Vec::new();
    for (file, is_written_over) in edited.iter_mut().zip(written_over) {
        let same =
            |shown: &&InlineAttachment| shown.data == file.data && shown.filename == file.filename;
        match unpaired.iter().position(same) {
            Some(at) => drop(unpaired.remove(at)),
            None => changed.push((file, is_written_over)),
        }
    }
    for (file, is_written_over) in changed {
        let overwritten = is_written_over
            || base
                .iter()
                .any(|last| last.data == file.data && cached(last) == cached(file));
        let lost = unpaired
            .iter()
            .position(|shown| shown.filename == file.filename);
        if let (true, Some(at)) = (overwritten, lost) {
            file.data = unpaired.remove(at).data.clone();
        }
    }
}

/// Computes `links` patch entries for added and removed file attachments on an edit.
///
/// The `file_merge` module has the rule. The base gives the key and the title, because EDS
/// strips `X-JMAP-KEY` and `FMTTYPE` when it converts inline attachments to
/// local cache files and back.
///
/// With no base, a server file that `edited_icalendar` does not hold goes only
/// when `received` is true. A received copy is the whole event of the
/// organizer. A copy of the user can lack a file because its download failed.
///
/// A file that the user removed and a different client replaced or renamed
/// after the base (the same link key) is a conflict. The `on_conflict` of the
/// base decides it.
///
/// If a file of the server does not download now, it looks like a file that is
/// gone, and its removal by the user would have no effect. That is an error.
/// The removal of a different file does not wait for it.
#[allow(clippy::too_many_arguments)]
pub fn patch_attachments(
    client: &Client,
    account_id: &Id,
    uid: &str,
    current: &CalendarEvent,
    base: Option<Base<'_>>,
    edited_icalendar: &str,
    received: bool,
    patch: &mut Map<String, Value>,
) -> Result<(), SyncError> {
    patch_attachments_with_downloaded(
        client,
        account_id,
        uid,
        current,
        base,
        edited_icalendar,
        received,
        &ShownFiles::default(),
        patch,
    )
    .map(|_| ())
}

/// As [`patch_attachments`], returning the files that it read and uploaded, so that the
/// save can render the event without a second download and without the loss of a cached
/// file whose download failed.
///
/// A file that the base already has, as `shown_files` tells, is not downloaded.
#[allow(clippy::too_many_arguments)]
pub(crate) fn patch_attachments_with_downloaded(
    client: &Client,
    account_id: &Id,
    uid: &str,
    current: &CalendarEvent,
    base: Option<Base<'_>>,
    edited_icalendar: &str,
    received: bool,
    shown_files: &ShownFiles,
    patch: &mut Map<String, Value>,
) -> Result<SavedFiles, SyncError> {
    let mut edited_inline = read_inline_attachments(edited_icalendar)?;
    let has_server_blobs = current
        .links
        .iter()
        .flatten()
        .any(|(_, link)| has_blob_id(link));
    if edited_inline.is_empty() && !has_server_blobs {
        return Ok(SavedFiles::default());
    }

    let base_inline = base
        .map(|base| read_inline_attachments(base.icalendar))
        .transpose()?;
    let shown = base_inline.as_deref().unwrap_or_default();
    let known: Vec<&InlineAttachment> = shown.iter().chain(&edited_inline).collect();
    let contents = shown_files.contents(current, base.map(|base| base.icalendar));
    let mut downloaded =
        download_attachments_detailed(client, account_id, current, &known, &contents)?;
    restore_overwritten(&mut edited_inline, shown);
    restore_links(&mut edited_inline, shown, &downloaded.files);

    let has_link = |key: &str| current.links.iter().flatten().any(|(own, _)| own == key);
    let Plan {
        remove: mut to_remove,
        conflicts: changed_elsewhere,
        add,
        not_found,
    } = plan(
        base_inline.as_deref(),
        &edited_inline,
        &downloaded.files,
        has_link,
        received,
    );
    if not_found && let Some(error) = downloaded.later.take() {
        return Err(SyncError::Client(error));
    }
    let to_add: Vec<&InlineAttachment> = add.iter().map(|&at| &edited_inline[at]).collect();
    if !changed_elsewhere.is_empty() {
        let on_conflict = base.map(|base| base.on_conflict).unwrap_or_default();
        tracing::info!(uid, ?changed_elsewhere, ?on_conflict, "event file conflict");
        match on_conflict {
            OnConflict::KeepLocal => to_remove.extend(changed_elsewhere),
            OnConflict::KeepServer => {}
            OnConflict::Fail => return Err(SyncError::OutOfSync(uid.to_owned())),
        }
    }

    if to_remove.is_empty() && to_add.is_empty() {
        return Ok(SavedFiles {
            unchanged: Some(downloaded),
            base: base_inline.unwrap_or_default(),
            contents: FileContents::default(),
        });
    }

    // Upload all new attachments before emitting any patch entries so an upload
    // error (such as exceeding maxSizeUpload) fails cleanly.
    let mut used_keys: BTreeSet<String> = current
        .links
        .iter()
        .flatten()
        .map(|(k, _)| k.clone())
        .chain(override_keys(current))
        .collect();
    // Also skip the keys of links that the diff adds, for example a web page.
    used_keys.extend(
        patch
            .get("links")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|links| links.keys().cloned()),
    );
    used_keys.extend(
        patch
            .keys()
            .filter_map(|path| path.strip_prefix("links/"))
            .filter(|rest| !rest.contains('/'))
            // RFC 6901 §4: decode `~1` before `~0`.
            .map(|segment| segment.replace("~1", "/").replace("~0", "~")),
    );
    let mut contents = FileContents::default();
    contents.add_downloaded(downloaded, current);
    let mut uploaded: Vec<(String, Value)> = Vec::with_capacity(to_add.len());
    for att in to_add {
        let link = upload_one(client, account_id, att)?;
        let key = alloc_link_key(att.key.as_deref(), &mut used_keys);
        contents.add_uploaded(&key, &link, att.data.clone());
        uploaded.push((key, link));
    }

    let saved = SavedFiles {
        unchanged: None,
        base: base_inline.unwrap_or_default(),
        contents,
    };

    // The diff can already write the whole property. RFC 8620 section 5.3 forbids a
    // path next to its prefix, so add the files into that value.
    if let Some(whole) = patch.get_mut("links") {
        let mut links = whole.as_object().cloned().unwrap_or_default();
        for key in to_remove {
            links.remove(&key);
        }
        links.extend(uploaded);
        *whole = match links.is_empty() {
            true => Value::Null,
            false => Value::Object(links),
        };
        return Ok(saved);
    }
    // RFC 8620 section 5.3: the parent of a patch path must exist.
    if current.links.is_some() {
        for key in to_remove {
            patch.insert(
                format!("links/{}", escape_pointer_segment(&key)),
                Value::Null,
            );
        }
        for (key, link) in uploaded {
            patch.insert(format!("links/{}", escape_pointer_segment(&key)), link);
        }
    } else if !uploaded.is_empty() {
        let links_obj: Map<String, Value> = uploaded.into_iter().collect();
        patch.insert("links".to_owned(), Value::Object(links_obj));
    }
    Ok(saved)
}

/// What an edit does with the files of one occurrence.
pub(crate) struct FileChange {
    pub remove: Vec<String>,
    pub add: Vec<InlineAttachment>,
}

/// The change from `base` to `edited` for the server files of `event`. `None` if the user
/// changed no file.
pub(crate) fn merge_files(
    client: &Client,
    account_id: &Id,
    event: &CalendarEvent,
    base: Vec<InlineAttachment>,
    mut edited: Vec<InlineAttachment>,
    on_conflict: OnConflict,
    contents: &FileContents,
) -> Result<Option<FileChange>, SyncError> {
    restore_overwritten(&mut edited, &base);
    let copies = |files: &[InlineAttachment], file| {
        files.iter().filter(|other| same_file(other, file)).count()
    };
    restore_links(&mut edited, &base, &[]);
    let all = || base.iter().chain(&edited);
    if all().all(|file| copies(&base, file) == copies(&edited, file)) {
        return Ok(None);
    }
    let known: Vec<&InlineAttachment> = all().collect();
    let mut downloaded =
        download_attachments_detailed(client, account_id, event, &known, contents)?;
    restore_links(&mut edited, &base, &downloaded.files);
    let has_link = |key: &str| event.links.iter().flatten().any(|(own, _)| own == key);
    let mut plan = plan(Some(&base), &edited, &downloaded.files, has_link, false);
    if plan.not_found
        && let Some(error) = downloaded.later.take()
    {
        return Err(SyncError::Client(error));
    }
    if !plan.conflicts.is_empty() {
        match on_conflict {
            OnConflict::KeepLocal => plan.remove.append(&mut plan.conflicts),
            OnConflict::KeepServer => {}
            OnConflict::Fail => {
                let uid = event.id.as_ref().map(ToString::to_string);
                return Err(SyncError::OutOfSync(uid.unwrap_or_default()));
            }
        }
    }
    let add: Vec<InlineAttachment> = plan.add.iter().map(|&at| edited[at].clone()).collect();
    let change = FileChange {
        remove: plan.remove,
        add,
    };
    Ok((!change.remove.is_empty() || !change.add.is_empty()).then_some(change))
}

/// Downloads the content of `blob`.
pub(crate) fn download_one(
    client: &Client,
    account_id: &Id,
    blob: &str,
    title: &str,
) -> Result<Vec<u8>, jmap_client::Error> {
    client.download_blob(
        account_id,
        &Id::from(blob),
        title,
        max_download_bytes(client),
    )
}

/// Uploads one inline attachment and builds its JSCalendar `Link` JSON object.
pub(crate) fn upload_one(
    client: &Client,
    account_id: &Id,
    attachment: &InlineAttachment,
) -> Result<Value, SyncError> {
    let filename = attachment.effective_filename();
    let content_type = content_type_for(attachment);
    let size = attachment.data.len() as u64;

    let uploaded = client
        .upload_blob(account_id, &content_type, &attachment.data)
        .map_err(|error| map_upload_error(error, &filename, size, client))?;

    Ok(json!({
        "@type": "Link",
        "blobId": uploaded.blob_id.as_str(),
        "contentType": content_type,
        "size": size,
        "title": filename,
        "rel": ENCLOSURE_REL,
    }))
}

fn map_upload_error(
    error: jmap_client::Error,
    filename: &str,
    size: u64,
    client: &Client,
) -> SyncError {
    match &error {
        jmap_client::Error::TooLarge { size, limit } => SyncError::AttachmentTooLarge {
            filename: filename.to_owned(),
            size: *size,
            limit: Some(*limit),
        },
        jmap_client::Error::Http { status: 413, .. } => SyncError::AttachmentTooLarge {
            filename: filename.to_owned(),
            size,
            limit: client.session().max_size_upload(),
        },
        jmap_client::Error::Http {
            status: 400,
            problem: Some(problem),
        } if problem.error_type == "urn:ietf:params:jmap:error:limit"
            && problem.extra.get("limit").and_then(Value::as_str) == Some("maxSizeUpload") =>
        {
            SyncError::AttachmentTooLarge {
                filename: filename.to_owned(),
                size,
                limit: client.session().max_size_upload(),
            }
        }
        _ => error.into(),
    }
}

pub(crate) fn alloc_link_key(preferred: Option<&str>, used: &mut BTreeSet<String>) -> String {
    if let Some(key) = preferred
        && !key.is_empty()
        && !used.contains(key)
    {
        used.insert(key.to_owned());
        return key.to_owned();
    }
    let mut index = 1usize;
    loop {
        let candidate = format!("a{index}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        index += 1;
    }
}

/// Determines the MIME media type for an inline attachment: uses its valid
/// `FMTTYPE` when present, else guesses from filename extension or magic bytes,
/// falling back to `application/octet-stream`.
pub fn content_type_for(attachment: &InlineAttachment) -> String {
    if let Some(media) = attachment
        .content_type
        .as_deref()
        .and_then(valid_media_type)
    {
        return media.to_owned();
    }
    let filename = attachment.effective_filename();
    if let Some((_, ext)) = filename.rsplit_once('.') {
        let guessed = match ext.to_ascii_lowercase().as_str() {
            "pdf" => Some("application/pdf"),
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            "svg" => Some("image/svg+xml"),
            "txt" | "text" | "log" | "md" => Some("text/plain"),
            "html" | "htm" => Some("text/html"),
            "csv" => Some("text/csv"),
            "ics" | "ifb" => Some("text/calendar"),
            "vcf" | "vcard" => Some("text/vcard"),
            "json" => Some("application/json"),
            "xml" => Some("application/xml"),
            "zip" => Some("application/zip"),
            "gz" | "gzip" => Some("application/gzip"),
            "tar" => Some("application/x-tar"),
            "doc" => Some("application/msword"),
            "docx" => {
                Some("application/vnd.openxmlformats-officedocument.wordprocessingml.document")
            }
            "xls" => Some("application/vnd.ms-excel"),
            "xlsx" => Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"),
            "ppt" => Some("application/vnd.ms-powerpoint"),
            "pptx" => {
                Some("application/vnd.openxmlformats-officedocument.presentationml.presentation")
            }
            "odt" => Some("application/vnd.oasis.opendocument.text"),
            "ods" => Some("application/vnd.oasis.opendocument.spreadsheet"),
            "odp" => Some("application/vnd.oasis.opendocument.presentation"),
            _ => None,
        };
        if let Some(media) = guessed {
            return media.to_owned();
        }
    }
    let data = attachment.data.as_slice();
    if data.starts_with(b"%PDF-") {
        "application/pdf".to_owned()
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png".to_owned()
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg".to_owned()
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif".to_owned()
    } else if data.starts_with(b"PK\x03\x04") {
        "application/zip".to_owned()
    } else {
        "application/octet-stream".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_files_of_the_series_change() {
        let text = |series: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nRECURRENCE-ID:1\r\n\
                 ATTACH;VALUE=BINARY;ENCODING=BASE64:QQ==\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:1\r\nATTACH:http://a.example/VALUE=BINARY\r\n  folded\r\n\
                 BEGIN:VALARM\r\nATTACH;VALUE=BINARY;ENCODING=BASE64:QQ==\r\nEND:VALARM\r\n\
                 {series}END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let old = text("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=old:QQ\r\n ==\r\n");
        let mut file = stored("a1", "new.txt", "content");
        file.title = Some("title.txt".to_owned());

        let changed = with_files(&old, std::slice::from_ref(&file));

        let found = read_inline_attachments(&changed).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(resolved_from_inline(found[0].clone()), file);
        assert_eq!(with_files(&changed, &[]), text(""));
        assert_eq!(with_files("no event", &[file]), "no event");
    }

    #[track_caller]
    fn assert_names(files: &[(&str, &str, &str)]) {
        let titles: Vec<_> = files
            .iter()
            .map(|(key, title, _)| (*key, (*title).to_owned()))
            .collect();
        let expected: Vec<_> = files.iter().map(|(_, _, name)| *name).collect();
        assert_eq!(local_names("CE1", &titles), expected);
    }

    #[test]
    fn a_name_gets_the_link_key_only_if_eds_would_write_two_files_to_one_path() {
        assert_names(&[
            ("a1", "one.pdf", "one.pdf"),
            ("a2", "\u{fc}ber.pdf", "\u{fc}ber.pdf"),
            ("a3", "\u{f6}ber.pdf", "\u{f6}ber.pdf"),
        ]);
        assert_names(&[
            ("a1", "a b.pdf", "a b (a1).pdf"),
            ("a2", "a_b.pdf", "a_b (a2).pdf"),
            ("a3", "c", "c"),
        ]);
        assert_names(&[
            ("a1", "notes", "notes (a1)"),
            ("a/2", "notes", "notes (a2)"),
            ("0123456789", "notes", "notes (23456789)"),
        ]);
    }

    #[test]
    fn a_name_has_no_characters_that_change_the_direction_of_the_text() {
        assert_names(&[
            // Drawn as `invoiceexe.pdf`.
            ("a1", "invoice\u{202e}fdp.exe", "invoicefdp.exe"),
            ("a2", "\u{2067}a\u{2069}\u{200f}\u{61c}.pdf", "a.pdf"),
            ("a3", "\u{202e}", "attachment.dat"),
            // A joiner is part of the text.
            (
                "a4",
                "\u{645}\u{6cc}\u{200c}\u{62e}.pdf",
                "\u{645}\u{6cc}\u{200c}\u{62e}.pdf",
            ),
        ]);
        assert_names(&[
            ("a1", "one\u{202e}.pdf", "one (a1).pdf"),
            ("a2", "one.pdf", "one (a2).pdf"),
        ]);
    }

    #[test]
    fn a_name_with_a_link_key_is_not_the_name_of_a_different_file() {
        assert_names(&[
            ("a1", "scan.pdf", "scan (a1).pdf"),
            ("a2", "scan.pdf", "scan (a2-2).pdf"),
            ("a3", "scan (a2).pdf", "scan (a2).pdf"),
            ("a-1", "scan.pdf", "scan (a1-2).pdf"),
        ]);
    }

    #[test]
    fn a_long_name_leaves_space_for_the_uid_and_the_temporary_suffix() {
        for (uid, title) in [
            ("CE1", format!("{}.pdf", "\u{5831}".repeat(90))),
            (&*"i".repeat(200), format!("{}.pdf", "x".repeat(300))),
            ("CE1", format!("a.{}", "\u{1f600}".repeat(100))),
        ] {
            let names = local_names(uid, &[("a1", title.clone()), ("a2", title)]);
            let of_occurrence = occurrence_path_uid(uid, "20261211T100000Z");
            for name in &names {
                let bytes = uid.len().max(of_occurrence.len()) + 1 + name.len() + 7;
                assert!((250..=255).contains(&bytes), "{bytes}: {name}");
            }
            assert_ne!(cache_name(&names[0]), cache_name(&names[1]));
        }
        assert_eq!(
            local_names(
                &"i".repeat(231),
                &[("a1", "long name of a file.pdf".into())]
            ),
            ["long name of.pdf"]
        );
    }

    #[test]
    fn only_names_that_eds_surely_writes_to_one_file_are_equal() {
        let same = |a: &str, b: &str| surely_cache_name(a) == surely_cache_name(b);
        assert!(same("a b.txt", "a_b.txt"));
        assert!(same("a\u{200B}.txt", "a\u{2066}.txt"));
        assert!(same("a\u{85}.txt", "a__.txt"));
        assert!(!same("\u{2605}.txt", "\u{2600}.txt"));
        assert!(!same("\u{E9}.txt", "\u{E8}.txt"));
        assert!(!same("a\u{2028}.txt", "a___.txt"));
    }

    fn file(key: Option<&str>, name: &str, title: Option<&str>, data: &str) -> InlineAttachment {
        let mut file = InlineAttachment::new(data.as_bytes().to_vec());
        file.key = key.map(str::to_owned);
        file.filename = Some(name.to_owned());
        file.title = title.map(str::to_owned);
        file
    }

    fn stored(key: &str, name: &str, data: &str) -> ResolvedAttachment {
        let mut file = ResolvedAttachment::new(key, name, data.as_bytes().to_vec());
        file.title = Some(format!("title of {key}"));
        file
    }

    fn keys(files: &[InlineAttachment]) -> Vec<Option<&str>> {
        files.iter().map(|file| file.key.as_deref()).collect()
    }

    #[test]
    fn an_unchanged_file_gets_back_the_key_and_the_title_of_its_base_file() {
        let base = [
            file(Some("a1"), "x.pdf", Some("Report"), "A"),
            file(Some("a2"), "x.pdf", None, "B"),
            file(Some("a3"), "y.pdf", None, "A"),
        ];
        let mut edited = [
            file(None, "x.pdf", None, "A"),
            file(Some("k9"), "x.pdf", None, "B"),
        ];
        restore_links(&mut edited, &base, &[]);
        assert_eq!(keys(&edited), [Some("a1"), Some("k9")]);
        assert_eq!(edited[0].title.as_deref(), Some("Report"));
    }

    #[test]
    fn a_file_with_new_content_keeps_the_key_of_the_base_file_of_its_name() {
        // `x.pdf` has new content. `y.pdf` holds the old content under an other name.
        let base = [
            file(Some("a1"), "x.pdf", Some("Report"), "A"),
            file(Some("a2"), "y.pdf", None, "B"),
        ];
        let mut edited = [file(None, "x.pdf", None, "B")];
        restore_links(&mut edited, &base, &[]);
        assert_eq!(keys(&edited), [Some("a1")]);
        assert_eq!(edited[0].title.as_deref(), Some("Report"));

        let base = [file(Some("a1"), "x.pdf", None, "A")];
        let mut edited = [
            file(None, "x.pdf", None, "B"),
            file(None, "z.pdf", None, "A"),
        ];
        restore_links(&mut edited, &base, &[]);
        assert_eq!(keys(&edited), [Some("a1"), None]);
    }

    #[test]
    fn a_file_that_is_not_in_the_base_gets_the_key_of_the_same_server_file() {
        let server = [stored("s1", "y.pdf", "A"), stored("s2", "x.pdf", "A")];
        let mut edited = [
            file(None, "x.pdf", None, "A"),
            file(None, "x.pdf", None, "C"),
        ];
        restore_links(&mut edited, &[], &server);
        assert_eq!(keys(&edited), [Some("s2"), None]);
        assert_eq!(edited[0].title.as_deref(), Some("title of s2"));
    }

    #[test]
    fn a_file_that_eds_overwrote_with_a_file_of_the_same_cache_name_gets_its_content_back() {
        let base = [
            file(None, "a b.txt", None, "X"),
            file(None, "a_b.txt", None, "Y"),
        ];
        let mut edited = [
            file(None, "a b.txt", None, "Y"),
            file(None, "a_b.txt", None, "Y"),
        ];
        restore_overwritten(&mut edited, &base);
        assert_eq!(edited[0].data, b"X");
        assert_eq!(edited[1].data, b"Y");
    }

    #[test]
    fn a_name_starting_with_a_dot_or_with_a_long_last_part_has_no_extension() {
        assert_eq!(local_name(".bashrc", " (a1)", 100), ".bashrc (a1)");
        assert_eq!(local_name("notes.pdf", " (a1)", 100), "notes (a1).pdf");
        let long = format!("{}.{}", "s".repeat(10), "e".repeat(29));
        assert_eq!(local_name(&long, " (a1)", 100), format!("{long} (a1)"));
    }

    #[test]
    fn a_written_link_counts_only_in_the_read_of_its_write() {
        let link = |blob: &str, title: &str| json!({"blobId": blob, "size": 5, "title": title, "contentType": "text/plain"});
        let event = |links: Value| -> CalendarEvent {
            serde_json::from_value(json!({"links": links})).unwrap()
        };
        let mut contents = FileContents::default();
        contents.add_uploaded("a1", &link("up", "a.txt"), b"hello".to_vec());
        let hello = b"hello".to_vec();
        let stored = event(json!({"a1": link("stored", "a.txt"), "a2": link("other", "b.txt")}));
        assert_eq!(contents.get("a1", &stored), Some(&hello));
        assert_eq!(contents.get("a2", &stored), None);
        let renamed = event(json!({"a1": link("stored", "b.txt")}));
        assert_eq!(contents.get("a1", &renamed), None);
        let twice = event(json!({"a1": link("stored", "a.txt"), "a2": link("other", "a.txt")}));
        assert_eq!(contents.get("a1", &twice), None);

        contents.forget_written();

        assert_eq!(contents.get("a1", &stored), None);
        let uploaded = event(json!({"a2": link("up", "b.txt")}));
        assert_eq!(contents.get("a2", &uploaded), Some(&hello));
    }

    #[test]
    fn a_held_file_over_the_download_limit_is_not_shown() {
        let server = jmap_mock::MockServer::builder()
            .size_upload(MIN_DOWNLOAD_BYTES)
            .start();
        let client = Client::connect(server.origin(), jmap_client::Credentials::none()).unwrap();
        let link = |blob: &str| json!({"@type": "Link", "blobId": blob, "title": blob});
        let event: CalendarEvent =
            serde_json::from_value(json!({"links": {"a1": link("fits"), "a2": link("large")}}))
                .unwrap();
        let mut contents = FileContents::default();
        for (blob, size) in [
            ("fits", MIN_DOWNLOAD_BYTES),
            ("large", MIN_DOWNLOAD_BYTES + 1),
        ] {
            let data = vec![b'x'; size as usize];
            contents.by_blob.insert(blob.to_owned(), data);
        }

        let account = server.account_id();
        let loaded =
            download_attachments_detailed(&client, &account, &event, &[], &contents).unwrap();

        let names = |key: &str| loaded.files.iter().any(|file| file.key == key);
        assert!(names("a1"));
        assert!(!names("a2"));
        assert_eq!(loaded.failed.len(), 1, "the client asks the server for it");
    }

    #[test]
    fn a_file_under_a_new_one_with_the_same_name_gets_its_content_back() {
        let files = |files: &[(&str, &str)]| -> Vec<_> {
            let file = |(name, data): &(&str, &str)| {
                let mut file = InlineAttachment::new(data.as_bytes().to_vec());
                file.filename = Some((*name).to_owned());
                file
            };
            files.iter().map(file).collect()
        };
        let check = |base: &[(&str, &str)], edited: &[(&str, &str)], expected: &[(&str, &str)]| {
            let mut edited = files(edited);
            restore_overwritten(&mut edited, &files(base));
            assert_eq!(edited, files(expected));
        };
        let (old, new, other) = (("one", "old"), ("one", "new"), ("two", "new"));
        check(&[old], &[new, new], &[old, new]);
        check(&[old, other], &[new, other, new], &[old, other, new]);
        // The user put a new content in the place of the old one.
        check(&[old], &[new], &[new]);
        check(&[old, old], &[new, new], &[new, new]);
        // Only new files.
        check(&[other], &[other, new, new], &[other, new, new]);
        check(&[old], &[old, new], &[old, new]);
    }

    #[test]
    fn a_shown_file_gets_the_link_of_an_equal_server_file() {
        let event = |lines: &[&str]| {
            let files: String = lines
                .iter()
                .map(|line| format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;{line}\r\n"))
                .collect();
            format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:e\r\nDTSTART:20261228T100000Z\r\n\
                 {files}END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let server = event(&[
            "X-JMAP-KEY=a1;X-JMAP-TITLE=x.txt;FILENAME=x (a1).txt:b25l",
            "X-JMAP-KEY=a2;X-JMAP-TITLE=y.txt;FILENAME=x (a1).txt:b25l",
            "X-JMAP-KEY=a3;FILENAME=z.txt:dHdv",
        ]);
        let links = |shown: &[&str]| -> Vec<_> {
            let text = with_links_of(&event(shown), &server);
            let files = read_inline_attachments(&text).unwrap();
            let link = |file: InlineAttachment| (file.key, file.title);
            files.into_iter().map(link).collect()
        };
        let link = |key: &str, title: Option<&str>| (Some(key.into()), title.map(str::to_owned));

        // Each of two equal files gets a link of its own, and a third one gets none.
        let copy = "FILENAME=x (a1).txt:b25l";
        let (first, second) = (link("a1", Some("x.txt")), link("a2", Some("y.txt")));
        assert_eq!(
            links(&[copy, copy, copy]),
            [first.clone(), second, (None, None)]
        );
        // A link that a file has already is not given again.
        let known = "X-JMAP-KEY=a2;FILENAME=x (a1).txt:b25l";
        assert_eq!(links(&[known, copy]), [link("a2", None), first]);
        // Another name or another content is a different file.
        assert_eq!(links(&["FILENAME=z.txt:dHdv"]), [link("a3", None)]);
        assert_eq!(links(&["FILENAME=y.txt:dHdv"]), [(None, None)]);
        assert_eq!(links(&["FILENAME=z.txt:b25l"]), [(None, None)]);
    }

    #[test]
    fn only_an_upload_refused_for_its_size_is_too_large() {
        use jmap_client::{Credentials, Error};
        use jmap_proto::error::RequestError;

        let server = jmap_mock::MockServer::builder().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let problem = |error_type: &str, limit: &str| -> RequestError {
            serde_json::from_value(json!({ "type": error_type, "status": 400, "limit": limit }))
                .unwrap()
        };
        let too_large = |error: Error| {
            matches!(
                map_upload_error(error, "f.pdf", 7, &client),
                SyncError::AttachmentTooLarge { size: 7, .. }
            )
        };
        let limit = "urn:ietf:params:jmap:error:limit";
        assert!(too_large(Error::Http {
            status: 413,
            problem: None
        }));
        assert!(too_large(Error::Http {
            status: 400,
            problem: Some(problem(limit, "maxSizeUpload")),
        }));
        assert!(!too_large(Error::Http {
            status: 400,
            problem: Some(problem(limit, "maxCallsInRequest")),
        }));
        assert!(!too_large(Error::Http {
            status: 400,
            problem: Some(problem(
                "urn:ietf:params:jmap:error:notJSON",
                "maxSizeUpload"
            )),
        }));
    }
}
