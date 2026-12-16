// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Blob upload, download, and 3-way diffing for calendar file attachments.
//!
//! File attachments are stored on the server as JSCalendar `links` entries
//! referencing JMAP blobs (`blobId`, `contentType`, `size`, `title`,
//! `rel: "enclosure"`, RFC 8984 section 4.2.7). Plain `href`-only links stay
//! untouched and continue to be handled by [`crate::patch`].

use std::collections::{BTreeMap, BTreeSet};

use jmap_client::Client;
use jmap_ical::{
    DEFAULT_FILENAME, InlineAttachment, ResolvedAttachment, read_inline_attachments,
    sanitize_filename, valid_media_type,
};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value, json};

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

/// Returns true if `link` carries a non-empty `blobId`.
pub fn has_blob_id(link: &Value) -> bool {
    link.get("blobId")
        .and_then(Value::as_str)
        .is_some_and(|id| !id.is_empty())
}

/// Downloads every `blobId` link of `event` for rendering as inline binary `ATTACH`.
///
/// A cancelled download returns [`SyncError::Client`] with
/// [`jmap_client::Error::Cancelled`] so an interrupted sync does not cache an
/// event missing its attachments. Other per-blob download failures are logged
/// and skipped so one broken blob does not prevent loading the calendar.
pub fn download_attachments(
    client: &Client,
    account_id: &Id,
    event: &CalendarEvent,
) -> Result<Vec<ResolvedAttachment>, SyncError> {
    let max_bytes = client
        .session()
        .max_size_upload()
        .unwrap_or(DEFAULT_MAX_DOWNLOAD_BYTES)
        .clamp(MIN_DOWNLOAD_BYTES, HARD_MAX_DOWNLOAD_BYTES);

    let mut resolved = Vec::new();
    for (key, link) in event.links.iter().flatten() {
        let Some(blob_id) = link
            .get("blobId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let filename = link
            .get("title")
            .and_then(Value::as_str)
            .map(sanitize_filename)
            .unwrap_or_else(|| DEFAULT_FILENAME.to_owned());
        let content_type = link
            .get("contentType")
            .and_then(Value::as_str)
            .map(str::to_owned);
        match client.download_blob(account_id, &Id::from(blob_id), &filename, max_bytes) {
            Ok(data) => {
                let size = data.len() as u64;
                resolved.push(ResolvedAttachment {
                    key: key.clone(),
                    filename,
                    content_type,
                    size,
                    data,
                });
            }
            Err(jmap_client::Error::Cancelled) => {
                return Err(SyncError::Client(jmap_client::Error::Cancelled));
            }
            Err(error) => {
                tracing::warn!(
                    account_id = account_id.as_str(),
                    key = key.as_str(),
                    blob_id,
                    %error,
                    "failed to download calendar attachment blob"
                );
            }
        }
    }
    Ok(resolved)
}

/// Uploads inline binary attachments from `icalendar` and adds them to `event.links`
/// for a `CalendarEvent/set` create.
pub fn upload_for_create(
    client: &Client,
    account_id: &Id,
    icalendar: &str,
    event: &mut CalendarEvent,
) -> Result<(), SyncError> {
    let inline = read_inline_attachments(icalendar)?;
    if inline.is_empty() {
        return Ok(());
    }
    let links = event.links.get_or_insert_with(BTreeMap::new);
    let mut used_keys: BTreeSet<String> = links.keys().cloned().collect();
    for attachment in &inline {
        let link = upload_one(client, account_id, attachment)?;
        let key = alloc_link_key(attachment.key.as_deref(), &mut used_keys);
        links.insert(key, link);
    }
    Ok(())
}

/// Computes `links` patch entries for added and removed file attachments on an edit.
///
/// Matches unchanged attachments by `(key, data, filename)` first, then by
/// `(data, filename)` because EDS strips `X-JMAP-KEY` and `FMTTYPE` when
/// converting inline attachments to local cache files and back.
///
/// With no base, a server file that `edited_icalendar` does not hold goes only
/// when `received` is true. A received copy is the whole event of the
/// organizer. A copy of the user can lack a file because its download failed.
///
/// A file that the user removed and a different client replaced or renamed
/// after the base (the same link key) is a conflict. The `on_conflict` of the
/// base decides it.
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
    let edited_inline = read_inline_attachments(edited_icalendar)?;
    let has_server_blobs = current
        .links
        .iter()
        .flatten()
        .any(|(_, link)| has_blob_id(link));
    if edited_inline.is_empty() && !has_server_blobs {
        return Ok(());
    }

    let server_blobs = download_attachments(client, account_id, current)?;
    let base_inline = base
        .map(|base| read_inline_attachments(base.icalendar))
        .transpose()?;

    let mut matched_server = vec![false; server_blobs.len()];
    let mut matched_edited = vec![false; edited_inline.len()];

    // Pass 1: exact key + data + effective filename.
    for (ei, att) in edited_inline.iter().enumerate() {
        let Some(key) = att.key.as_deref() else {
            continue;
        };
        let att_name = att.effective_filename();
        if let Some((si, _)) = server_blobs.iter().enumerate().find(|(si, sb)| {
            !matched_server[*si] && sb.key == key && sb.data == att.data && sb.filename == att_name
        }) {
            matched_server[si] = true;
            matched_edited[ei] = true;
        }
    }

    // Pass 2: data + effective filename (handles EDS stripping X-JMAP-KEY).
    for (ei, att) in edited_inline.iter().enumerate() {
        if matched_edited[ei] {
            continue;
        }
        let att_name = att.effective_filename();
        if let Some((si, _)) = server_blobs
            .iter()
            .enumerate()
            .find(|(si, sb)| !matched_server[*si] && sb.data == att.data && sb.filename == att_name)
        {
            matched_server[si] = true;
            matched_edited[ei] = true;
        }
    }

    // Each base file pairs with at most one server file. The matched pairs
    // take their base file first.
    let mut consumed_base = vec![false; base_inline.as_ref().map_or(0, Vec::len)];
    let mut take_base = |data: &[u8], name: &str| -> bool {
        let Some(base_list) = &base_inline else {
            return false;
        };
        let found = base_list.iter().enumerate().position(|(bi, b)| {
            !consumed_base[bi] && b.data == data && b.effective_filename() == name
        });
        if let Some(bi) = found {
            consumed_base[bi] = true;
        }
        found.is_some()
    };
    for (ei, att) in edited_inline.iter().enumerate() {
        if matched_edited[ei] {
            take_base(&att.data, &att.effective_filename());
        }
    }

    // Removals: unmatched server files that a base file of their own shows the
    // user. A file that another client added, replaced or renamed after base stays.
    let mut to_remove: Vec<String> = Vec::new();
    for (si, sb) in server_blobs.iter().enumerate() {
        if matched_server[si] {
            continue;
        }
        let shown = match &base_inline {
            None => received,
            Some(_) => take_base(&sb.data, &sb.filename),
        };
        if shown {
            to_remove.push(sb.key.clone());
        }
    }

    let mut to_add: Vec<&InlineAttachment> = Vec::new();
    for (ei, att) in edited_inline.iter().enumerate() {
        if matched_edited[ei] {
            continue;
        }
        // A file in base that the server no longer holds: another client removed it.
        if !take_base(&att.data, &att.effective_filename()) {
            to_add.push(att);
        }
    }

    // A base file that is not in the edited copy and not unchanged on the
    // server: the user removed it. A server file under its key that the loops
    // above kept is a replacement or a rename by a different client.
    let removed_keys: BTreeSet<&str> = base_inline
        .iter()
        .flatten()
        .zip(&consumed_base)
        .filter(|(_, consumed)| !**consumed)
        .filter_map(|(file, _)| file.key.as_deref())
        .collect();
    let changed_elsewhere: Vec<String> = server_blobs
        .iter()
        .enumerate()
        .filter(|(si, sb)| {
            !matched_server[*si]
                && !to_remove.contains(&sb.key)
                && removed_keys.contains(sb.key.as_str())
        })
        .map(|(_, sb)| sb.key.clone())
        .collect();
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
        return Ok(());
    }

    // Upload all new attachments before emitting any patch entries so an upload
    // error (such as exceeding maxSizeUpload) fails cleanly.
    let mut used_keys: BTreeSet<String> = current
        .links
        .iter()
        .flatten()
        .map(|(k, _)| k.clone())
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
    let mut uploaded: Vec<(String, Value)> = Vec::with_capacity(to_add.len());
    for att in to_add {
        let link = upload_one(client, account_id, att)?;
        let key = alloc_link_key(att.key.as_deref(), &mut used_keys);
        uploaded.push((key, link));
    }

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
        return Ok(());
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
    Ok(())
}

/// Uploads one inline attachment and builds its JSCalendar `Link` JSON object.
fn upload_one(
    client: &Client,
    account_id: &Id,
    attachment: &InlineAttachment,
) -> Result<Value, SyncError> {
    let filename = attachment.effective_filename();
    let content_type = content_type_for(attachment);
    let size = attachment.data.len() as u64;

    let uploaded = client
        .upload_blob_slice(account_id, &content_type, &attachment.data)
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

fn alloc_link_key(preferred: Option<&str>, used: &mut BTreeSet<String>) -> String {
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
