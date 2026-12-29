// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The base of an edit: the server version that the user started the edit from.
//!
//! An editor can stay open while a refresh replaces the cached object and its
//! extra. Thus the extra at save time is not always the base of the edit. Each
//! object that goes to EDS carries a stamp, the [`revision_of`] its server
//! version. The extra keeps the most recent server versions. A save uses the
//! version that the stamp names as the base.
//!
//! An update can get no answer. The server can have it, and it then looks like a
//! change of another client. Thus the extra also keeps the text of such an update.

pub use crate::revision_of;

use crate::OutOfSync;

/// The property that carries the stamp in the iCalendar or vCard text.
pub const STAMP: &str = "X-JMAP-BASE";

/// The number of server versions that an extra keeps.
pub const KEPT: usize = 4;

/// The number of updates with no answer that an extra keeps.
const KEPT_SENT: usize = 4;

/// The start of an entry of the extra with an update that got no answer.
///
/// The revision of its base and then the text follow, each after a line end. No server
/// version starts with this, because each one is an iCalendar or vCard text.
const SENT: &str = "sent\n";

/// Adds the stamp `revision` to each `kind` component (`VEVENT`, `VCARD`) of `text`.
pub fn stamp(text: &str, kind: &str, revision: &str) -> String {
    with_property(text, kind, STAMP, revision)
}

/// Adds the property `name` with `value` to each `kind` component of `text`.
pub fn with_property(text: &str, kind: &str, name: &str, value: &str) -> String {
    let end = format!("END:{kind}");
    let mut stamped = String::with_capacity(text.len() + 32);
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\r', '\n']);
        if content.eq_ignore_ascii_case(&end) {
            stamped.push_str(name);
            stamped.push(':');
            stamped.push_str(value);
            stamped.push_str(&line[content.len()..]);
            if line.len() == content.len() {
                stamped.push_str("\r\n");
            }
        }
        stamped.push_str(line);
    }
    stamped
}

/// Removes each stamp line from `text`. Also returns the first stamp.
pub fn unstamp(text: &str) -> (String, Option<String>) {
    without_property(text, STAMP)
}

/// Removes each property `name` from `text`. Also returns the first value.
pub fn without_property(text: &str, name: &str) -> (String, Option<String>) {
    let mut kept = String::with_capacity(text.len());
    let mut found: Option<String> = None;
    let mut in_property = false;
    let mut in_first = false;
    for line in text.split_inclusive('\n') {
        // A folded line continues the line before it (RFC 5545 section 3.1).
        if in_property && line.starts_with([' ', '\t']) {
            if in_first && let Some(value) = &mut found {
                value.push_str(line[1..].trim_end_matches(['\r', '\n']));
            }
            continue;
        }
        in_property = is_property(line, name);
        if in_property {
            in_first = found.is_none();
            if in_first {
                found = line
                    .split_once(':')
                    .map(|(_, value)| value.trim_end_matches(['\r', '\n']).to_owned());
            }
            continue;
        }
        kept.push_str(line);
    }
    (kept, found.map(|value| value.trim().to_owned()))
}

fn is_property(line: &str, name: &str) -> bool {
    line.get(..name.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(name))
        && matches!(line.as_bytes().get(name.len()), Some(b':' | b';'))
}

/// The extra for the server version `current`, after the extra `previous`.
///
/// The extra keeps `current` first, then the older versions of `previous`, at
/// most [`KEPT`] in total. One version is the plain text, as before the
/// stamps. More than one is a JSON array of texts.
///
/// An update with no answer stays as long as its base, because the user can still edit
/// that version.
pub fn extra(current: &str, previous: Option<&str>) -> String {
    let mut versions = vec![current.to_owned()];
    let (sent, earlier): (Vec<_>, Vec<_>) = previous
        .map(entries_of)
        .unwrap_or_default()
        .into_iter()
        .partition(|entry| entry.starts_with(SENT));
    for version in earlier {
        if versions.len() == KEPT {
            break;
        }
        if !versions.contains(&version) {
            versions.push(version);
        }
    }
    joined(versions, sent)
}

/// The extra of the server versions `versions` and the entries `sent`.
fn joined(mut versions: Vec<String>, mut sent: Vec<String>) -> String {
    if !sent.is_empty() {
        let kept: Vec<_> = versions
            .iter()
            .map(|version| revision_of(version))
            .collect();
        sent.retain(|entry| {
            sent_from(entry).is_some_and(|(base, _)| kept.iter().any(|k| k == base))
        });
        sent.truncate(KEPT_SENT);
        versions.append(&mut sent);
    }
    if versions.len() == 1 {
        versions.swap_remove(0)
    } else {
        serde_json::Value::from(versions).to_string()
    }
}

/// The revision of the base and the text in an entry with an update that got no answer.
fn sent_from(entry: &str) -> Option<(&str, &str)> {
    entry.strip_prefix(SENT)?.split_once('\n')
}

/// `extra` that also keeps `base`, the base of an edit that no version of `extra` names.
pub fn with_base(extra: &str, base: &str) -> String {
    let (sent, mut versions): (Vec<_>, Vec<_>) = entries_of(extra)
        .into_iter()
        .partition(|entry| entry.starts_with(SENT));
    if !versions.iter().any(|version| version == base) {
        versions.truncate(KEPT - 1);
        versions.push(base.to_owned());
    }
    joined(versions, sent)
}

/// `extra` with `sent`, the text of an update that got no answer.
///
/// `stamp` is the stamp of the edited object. `None` means that `extra` does not have the
/// base of the update.
pub fn with_sent(extra: &str, stamp: Option<&str>, sent: &str) -> Option<String> {
    let base = base_for(Some(extra), stamp).ok()??;
    let entry = format!("{SENT}{}\n{sent}", revision_of(&base));
    let (mut all_sent, versions): (Vec<_>, Vec<_>) = entries_of(extra)
        .into_iter()
        .partition(|other| other.starts_with(SENT));
    all_sent.retain(|other| *other != entry);
    all_sent.insert(0, entry);
    Some(joined(versions, all_sent))
}

/// The updates of the server version `base` that got no answer, the most recent first.
pub fn sent_after(extra: &str, base: &str) -> Vec<String> {
    let revision = revision_of(base);
    let entries = entries_of(extra);
    let sent = entries.iter().filter_map(|entry| sent_from(entry));
    sent.filter(|(base, _)| *base == revision)
        .map(|(_, text)| text.to_owned())
        .collect()
}

/// The server versions in `extra`, the most recent first.
pub fn versions_of(extra: &str) -> Vec<String> {
    let mut versions = entries_of(extra);
    versions.retain(|entry| !entry.starts_with(SENT));
    versions
}

fn entries_of(extra: &str) -> Vec<String> {
    if extra.starts_with('[') {
        serde_json::from_str(extra).unwrap_or_default()
    } else if extra.is_empty() {
        Vec::new()
    } else {
        vec![extra.to_owned()]
    }
}

/// The base of an edit with the stamp `stamp`, from the cached `extra`.
///
/// An edit without a stamp started before the stamps, so its base is the most
/// recent version. A stamp that names no kept version is [`OutOfSync`]: any
/// base in its place can send old values back as the user's edit.
pub fn base_for(extra: Option<&str>, stamp: Option<&str>) -> Result<Option<String>, OutOfSync> {
    let Some(extra) = extra else {
        return Ok(None);
    };
    let mut versions = versions_of(extra).into_iter();
    match stamp {
        None => Ok(versions.next()),
        Some(stamp) => versions
            .find(|version| revision_of(version) == stamp)
            .map(Some)
            .ok_or(OutOfSync),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1: &str =
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:a\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    const V2: &str =
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:b\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn stamp_adds_one_line_before_each_end_of_the_kind() {
        assert_eq!(
            stamp(V1, "VEVENT", "0123"),
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:a\r\nX-JMAP-BASE:0123\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        assert_eq!(
            stamp("BEGIN:VCARD\nFN:a\nend:vcard", "VCARD", "9"),
            "BEGIN:VCARD\nFN:a\nX-JMAP-BASE:9\r\nend:vcard"
        );
    }

    #[test]
    fn unstamp_gives_back_the_text_and_the_first_stamp() {
        let stamped = stamp(V1, "VEVENT", "0123");
        assert_eq!(unstamp(&stamped), (V1.to_owned(), Some("0123".to_owned())));
        assert_eq!(unstamp(V1), (V1.to_owned(), None));
    }

    #[test]
    fn unstamp_removes_a_folded_stamp_and_a_stamp_with_parameters() {
        let text = "BEGIN:VCARD\r\nx-jmap-base;X=1:ab\r\n cd\r\nX-JMAP-BASE:ef\r\nX-JMAP-BASEMENT:1\r\nEND:VCARD\r\n";
        assert_eq!(
            unstamp(text),
            (
                "BEGIN:VCARD\r\nX-JMAP-BASEMENT:1\r\nEND:VCARD\r\n".to_owned(),
                Some("abcd".to_owned())
            )
        );
    }

    #[test]
    fn extra_keeps_the_recent_versions_first_without_duplicates() {
        assert_eq!(extra(V1, None), V1);
        assert_eq!(extra(V1, Some(V1)), V1);
        let two = extra(V2, Some(V1));
        assert_eq!(versions_of(&two), [V2, V1]);
        assert_eq!(versions_of(&extra(V1, Some(&two))), [V1, V2]);
        let mut all = String::new();
        for index in 0..10 {
            all = extra(&format!("v{index}"), Some(&all));
        }
        assert_eq!(versions_of(&all), ["v9", "v8", "v7", "v6"]);
    }

    #[test]
    fn an_update_with_no_answer_stays_as_long_as_its_base() {
        let v1 = revision_of(V1);
        let one = with_sent(V1, Some(&v1), "first").unwrap();
        let two = with_sent(&one, None, "second").unwrap();
        assert_eq!(versions_of(&two), [V1]);
        assert_eq!(sent_after(&two, V1), ["second", "first"]);
        assert_eq!(base_for(Some(&two), None), Ok(Some(V1.to_owned())));

        let mut later = extra(V2, Some(&two));
        assert_eq!(versions_of(&later), [V2, V1]);
        assert_eq!(sent_after(&later, V1), ["second", "first"]);
        assert_eq!(sent_after(&later, V2), [""; 0]);
        for index in 0..KEPT {
            later = extra(&format!("v{index}"), Some(&later));
        }
        assert!(!later.contains("second"), "{later}");
    }

    #[test]
    fn with_base_keeps_the_base_of_an_update_with_no_answer() {
        assert_eq!(with_base(V1, V1), V1);
        let mut all = V1.to_owned();
        for index in 0..KEPT {
            all = extra(&format!("v{index}"), Some(&all));
        }
        let all = with_base(&all, V2);
        assert_eq!(versions_of(&all), ["v3", "v2", "v1", V2]);
        let all = with_sent(&all, Some(&revision_of(V2)), "sent").unwrap();
        assert_eq!(sent_after(&all, V2), ["sent"]);
        assert_eq!(sent_after(&with_base(&all, V2), V2), ["sent"]);
    }

    #[test]
    fn with_sent_keeps_the_most_recent_updates_of_a_known_base() {
        let mut all = V1.to_owned();
        for text in ["a", "b", "c", "a", "d", "e"] {
            all = with_sent(&all, None, text).unwrap();
        }
        assert_eq!(sent_after(&all, V1), ["e", "d", "a", "c"]);
        assert_eq!(with_sent(V2, Some(&revision_of(V1)), "a"), None);
        assert_eq!(with_sent("", None, "a"), None);
    }

    #[test]
    fn base_for_picks_the_stamped_version() {
        let two = extra(V2, Some(V1));
        assert_eq!(
            base_for(Some(&two), Some(&revision_of(V1))),
            Ok(Some(V1.to_owned()))
        );
        assert_eq!(
            base_for(Some(&two), Some(&revision_of(V2))),
            Ok(Some(V2.to_owned()))
        );
        assert_eq!(base_for(Some(&two), None), Ok(Some(V2.to_owned())));
        assert_eq!(base_for(Some(V1), None), Ok(Some(V1.to_owned())));
        assert_eq!(base_for(None, Some("0123")), Ok(None));
    }

    #[test]
    fn base_for_refuses_a_stamp_that_names_no_kept_version() {
        assert_eq!(base_for(Some(V2), Some(&revision_of(V1))), Err(OutOfSync));
    }
}
