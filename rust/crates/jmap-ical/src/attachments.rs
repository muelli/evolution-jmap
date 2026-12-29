// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Binary inline `ATTACH` reading and writing for file attachments.
//!
//! JSCalendar stores file attachments as `links` entries referencing JMAP blobs
//! (`blobId`, RFC 8984 section 4.2.7), whereas EDS exchanges file attachments
//! with backends as inline base64 `ATTACH;VALUE=BINARY;ENCODING=BASE64`
//! properties (converted to and from local `file:` cache URIs by
//! `e_cal_meta_backend_inline_local_attachments_sync` and
//! `e_cal_meta_backend_store_inline_attachments_sync`).
//!
//! This module stays pure iCalendar text processing: the sync layer handles
//! blob upload and download.

use std::collections::BTreeMap;

use calcard::icalendar::{
    ICalendarComponent, ICalendarEntry, ICalendarParameter, ICalendarParameterName,
    ICalendarParameterValue, ICalendarProperty, ICalendarValue, ICalendarValueType,
};

use crate::ICalError;
use crate::event::{
    EntryExt, X_JMAP_KEY, component_entry, entry_param, names_map_entry, occurrence_key_in,
    parse_ical, restricted_name,
};

/// The filename of an attachment that states none. Evolution uses the same name.
pub const DEFAULT_FILENAME: &str = "attachment.dat";

/// Holds the title of the link when `FILENAME` differs from it.
const X_JMAP_TITLE: &str = "X-JMAP-TITLE";

/// One inline binary `ATTACH` extracted from an iCalendar `VEVENT`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InlineAttachment {
    /// Original `X-JMAP-KEY` parameter, when present and valid as a JSCalendar id.
    pub key: Option<String>,
    /// `FILENAME` (or `X-APPLE-FILENAME` fallback) parameter, if stated.
    pub filename: Option<String>,
    /// JMAP `title`, if the line states one that differs from `filename`.
    pub title: Option<String>,
    /// `FMTTYPE` parameter, if stated.
    pub content_type: Option<String>,
    /// Decoded raw attachment octets.
    pub data: Vec<u8>,
}

impl InlineAttachment {
    /// An attachment with this content and no key, filename, or media type.
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            key: None,
            filename: None,
            title: None,
            content_type: None,
            data,
        }
    }

    /// Safe filename for JMAP `title` and matching: `title`, or else `filename`.
    pub fn effective_filename(&self) -> String {
        self.title
            .as_deref()
            .or(self.filename.as_deref())
            .map(sanitize_filename)
            .unwrap_or_else(|| DEFAULT_FILENAME.to_owned())
    }
}

/// One JMAP `blobId` link whose bytes have been downloaded for rendering as an
/// inline binary `ATTACH` property.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedAttachment {
    /// Key in `CalendarEvent.links`.
    pub key: String,
    /// Filename to write as `FILENAME` (sanitized before emission).
    pub filename: String,
    /// JMAP `title` of the link, if it differs from `filename`.
    pub title: Option<String>,
    /// Media type to write as `FMTTYPE` when it is a bare `type/subtype`.
    pub content_type: Option<String>,
    /// Raw attachment octets.
    pub data: Vec<u8>,
}

impl ResolvedAttachment {
    /// The content of the link `key` in `CalendarEvent.links`, with no media type.
    pub fn new(key: impl Into<String>, filename: impl Into<String>, data: Vec<u8>) -> Self {
        Self {
            key: key.into(),
            filename: filename.into(),
            title: None,
            content_type: None,
            data,
        }
    }

    /// Sets the media type to write as `FMTTYPE`.
    #[must_use]
    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

/// Returns a safe single-component filename for `FILENAME` and JMAP `title`.
///
/// Strips directory prefixes (`/` and `\`), removes ASCII control characters
/// (including CR, LF and NUL), trims surrounding whitespace, and falls back to
/// [`DEFAULT_FILENAME`] when nothing usable remains.
pub fn sanitize_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        DEFAULT_FILENAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Returns `media_type` when it is a valid RFC 6838 bare `type/subtype`
/// suitable for an iCalendar `FMTTYPE` parameter.
pub fn valid_media_type(media_type: &str) -> Option<&str> {
    let (name, subtype) = media_type.split_once('/')?;
    [name, subtype]
        .iter()
        .all(|part| restricted_name(part))
        .then_some(media_type)
}

/// Extracts every inline binary `ATTACH` from the master `VEVENT` of `icalendar`.
///
/// Recognizes `ATTACH` lines carrying `VALUE=BINARY` or a binary value.
/// Plain URI `ATTACH` lines (`https:`, `file:`, `data:`) are ignored here.
///
/// # Errors
///
/// Returns the same errors as [`ical_to_event`](crate::ical_to_event).
pub fn read_inline_attachments(icalendar: &str) -> Result<Vec<InlineAttachment>, ICalError> {
    let calendar = parse_ical(icalendar)?;
    let vevents: Vec<_> = calendar
        .components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    let series = *vevents
        .iter()
        .find(|vevent| component_entry(vevent, "RECURRENCE-ID").is_none())
        .or_else(|| vevents.first())
        .ok_or(ICalError::NoEvent)?;

    Ok(extract_inline_attachments(series))
}

/// Extracts every inline binary `ATTACH` from detached `RECURRENCE-ID` `VEVENT`s
/// in `icalendar`, keyed by each occurrence's `recurrenceOverrides` local
/// date-time key in the series's time zone.
///
/// When `series_time_zone` is `None`, the series time zone is inferred from the
/// master `VEVENT`'s `DTSTART`. Occurrences without inline binary attachments
/// are omitted from the returned map.
pub fn read_occurrence_inline_attachments(
    icalendar: &str,
    series_time_zone: Option<&str>,
) -> Result<BTreeMap<String, Vec<InlineAttachment>>, ICalError> {
    let mut by_occurrence = read_detached_inline_attachments(icalendar, series_time_zone)?;
    by_occurrence.retain(|_, attachments| !attachments.is_empty());
    Ok(by_occurrence)
}

/// As [`read_occurrence_inline_attachments`], also with each detached occurrence that has
/// no inline binary attachment.
///
/// An occurrence with an empty list has its own `VEVENT` with no file. An occurrence that
/// is not in the map has the files of the series.
///
/// # Errors
///
/// Returns the same errors as [`ical_to_event`](crate::ical_to_event).
pub fn read_detached_inline_attachments(
    icalendar: &str,
    series_time_zone: Option<&str>,
) -> Result<BTreeMap<String, Vec<InlineAttachment>>, ICalError> {
    let calendar = parse_ical(icalendar)?;
    let vevents: Vec<_> = calendar
        .components
        .iter()
        .filter(|child| child.component_type.as_str().eq_ignore_ascii_case("VEVENT"))
        .collect();
    if vevents.is_empty() {
        return Err(ICalError::NoEvent);
    }
    let series = vevents
        .iter()
        .copied()
        .find(|vevent| component_entry(vevent, "RECURRENCE-ID").is_none());

    let mut by_occurrence = BTreeMap::new();
    for vevent in vevents {
        if component_entry(vevent, "RECURRENCE-ID").is_none() {
            continue;
        }
        let attachments = extract_inline_attachments(vevent);
        if let Some(key) = occurrence_key_in(vevent, series, series_time_zone, &calendar.components)
        {
            by_occurrence.insert(key, attachments);
        }
    }
    Ok(by_occurrence)
}

fn extract_inline_attachments(vevent: &ICalendarComponent) -> Vec<InlineAttachment> {
    let mut attachments = Vec::new();
    for entry in &vevent.entries {
        if !entry.name.as_str().eq_ignore_ascii_case("ATTACH") {
            continue;
        }
        let is_binary_param =
            entry_param(entry, "VALUE").is_some_and(|value| value.eq_ignore_ascii_case("BINARY"));
        let is_binary_value = matches!(entry.values.first(), Some(ICalendarValue::Binary(_)));
        if !is_binary_param && !is_binary_value {
            continue;
        }
        let data = match entry.values.first() {
            Some(ICalendarValue::Binary(bytes)) => bytes.clone(),
            // calcard decodes valid UTF-8 base64 payloads into ICalendarValue::Text
            // even when VALUE=BINARY is set; recover the exact UTF-8 octets.
            Some(ICalendarValue::Text(text)) => text.as_bytes().to_vec(),
            None if is_binary_param => Vec::new(),
            _ => continue,
        };
        let key = entry_param(entry, X_JMAP_KEY).filter(|key| names_map_entry(key));
        let filename = entry_param(entry, "FILENAME")
            .or_else(|| entry_param(entry, "X-APPLE-FILENAME"))
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        let title = entry_param(entry, X_JMAP_TITLE).filter(|title| !title.is_empty());
        let content_type = entry_param(entry, "FMTTYPE")
            .map(|media| media.trim().to_owned())
            .filter(|media| !media.is_empty());
        attachments.push(InlineAttachment {
            key,
            filename,
            title,
            content_type,
            data,
        });
    }
    attachments
}

/// Builds an inline binary `ATTACH` entry for a downloaded JMAP blob link.
///
/// `calcard` emits `;ENCODING=BASE64` automatically when the value is
/// [`ICalendarValue::Binary`], so this adds `VALUE=BINARY`, `FILENAME`,
/// optional `FMTTYPE`, `SIZE`, and optional `X-JMAP-KEY` and `X-JMAP-TITLE`.
pub fn drawn_inline_attachment(attachment: &ResolvedAttachment) -> ICalendarEntry {
    let mut entry = ICalendarEntry::new(ICalendarProperty::Attach);
    entry.params.push(ICalendarParameter::new(
        ICalendarParameterName::Value,
        ICalendarParameterValue::Value(ICalendarValueType::Binary),
    ));
    let filename = sanitize_filename(&attachment.filename);
    entry = entry.with_named_param("FILENAME", &filename);
    if let Some(media) = attachment
        .content_type
        .as_deref()
        .and_then(valid_media_type)
    {
        entry = entry.with_named_param("FMTTYPE", media);
    }
    entry = entry.with_named_param("SIZE", &attachment.data.len().to_string());
    if names_map_entry(&attachment.key) {
        entry = entry.with_named_param(X_JMAP_KEY, &attachment.key);
    }
    if let Some(title) = &attachment.title {
        entry = entry.with_named_param(X_JMAP_TITLE, &sanitize_filename(title));
    }
    entry.with_value(ICalendarValue::Binary(attachment.data.clone()))
}
