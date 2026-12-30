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
//!
//! A stamp can also have a name for the text of an offline save, see [`with_edition`].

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

/// The stamp in `text` of the oldest version that `extra` keeps.
///
/// The text of a series has a stamp for each occurrence. After a refresh, an occurrence from an
/// open editor has an older one than the others. An occurrence from another calendar has a stamp
/// that `extra` does not know, which counts only if no other stamp is known.
pub fn oldest_stamp(text: &str, extra: &str) -> Option<String> {
    let mut stamps = without_properties(text, STAMP).1;
    let oldest = versions_of(extra).iter().rev().find_map(|version| {
        let revision = revision_of(version);
        stamps
            .iter()
            .position(|stamp| revision_in(stamp) == revision)
    });
    (!stamps.is_empty()).then(|| stamps.swap_remove(oldest.unwrap_or(0)))
}

/// Removes each property `name` from `text`. Also returns the first value.
pub fn without_property(text: &str, name: &str) -> (String, Option<String>) {
    let (kept, values) = without_properties(text, name);
    (kept, values.into_iter().next())
}

/// Removes each property `name` from `text`. Also returns the values.
fn without_properties(text: &str, name: &str) -> (String, Vec<String>) {
    let mut kept = String::with_capacity(text.len());
    let mut found: Vec<String> = Vec::new();
    let mut in_property = false;
    for line in text.split_inclusive('\n') {
        // A folded line continues the line before it (RFC 5545 section 3.1).
        if in_property && line.starts_with([' ', '\t']) {
            if let Some(value) = found.last_mut() {
                value.push_str(line[1..].trim_end_matches(['\r', '\n']));
            }
            continue;
        }
        in_property = is_property(line, name);
        if in_property {
            let value = line.split_once(':').map_or("", |(_, value)| value);
            found.push(value.trim_end_matches(['\r', '\n']).to_owned());
            continue;
        }
        kept.push_str(line);
    }
    let trimmed = found.iter().map(|value| value.trim().to_owned());
    (kept, trimmed.collect())
}

/// `text` with the name `edition` in the stamp of its first `kind` component.
///
/// `None` means that `text` has no stamp. An earlier name goes.
pub fn with_edition(text: &str, kind: &str, edition: &str) -> Option<String> {
    let (text, given) = unstamp(text);
    let given = given?;
    let base = revision_in(&given);
    Some(stamp(&text, kind, &format!("{base}.{edition}")))
}

/// The name that [`with_edition`] gave to the text with `stamp`.
pub fn edition_in(stamp: &str) -> Option<&str> {
    stamp.split_once('.').map(|(_, edition)| edition)
}

fn revision_in(stamp: &str) -> &str {
    stamp.split_once('.').map_or(stamp, |(base, _)| base)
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
    // With no version, the base of `sent` is in the object. See [`with_sent_since`].
    if versions.is_empty() {
        sent.truncate(KEPT_SENT);
        versions = sent;
    } else if !sent.is_empty() {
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
///
/// It comes directly after the version of the server, so that the next refreshes keep it. It can
/// be one more than [`KEPT`], because the edit still needs the oldest version.
pub fn with_base(extra: &str, base: &str) -> String {
    let (sent, mut versions): (Vec<_>, Vec<_>) = entries_of(extra)
        .into_iter()
        .partition(|entry| entry.starts_with(SENT));
    if !versions.iter().any(|version| version == base) {
        versions.truncate(KEPT);
        versions.insert(versions.len().min(1), base.to_owned());
    }
    joined(versions, sent)
}

/// `extra` with `sent`, the text of an update that got no answer.
///
/// `stamp` is the stamp of the edited object. `None` means that `extra` does not have the
/// base of the update.
pub fn with_sent(extra: &str, stamp: Option<&str>, sent: &str) -> Option<String> {
    let base = base_for(Some(extra), stamp).ok()??;
    let sent = sent_entry(&base, sent);
    Some(with_entries(extra, vec![sent]))
}

/// The extra with `sent`, an update of `base` that got no answer. The object itself has `base`.
///
/// `extra` must have no server version. The result also has none.
pub fn with_sent_since(extra: &str, base: &str, sent: &str) -> String {
    with_entries(extra, vec![sent_entry(base, sent)])
}

/// `extra` that also keeps the updates with no answer in `later`, a more recent extra.
///
/// Only the updates of the versions in `extra` stay.
pub fn with_sent_of(extra: &str, later: &str) -> String {
    let mut sent = entries_of(later);
    sent.retain(|entry| entry.starts_with(SENT));
    with_entries(extra, sent)
}

/// The version of `extra` with the stamp `stamp`, and the updates of it with no answer.
pub fn only_version(extra: &str, stamp: &str) -> Option<String> {
    let mut versions = versions_of(extra).into_iter();
    let version = versions.find(|version| revision_of(version) == stamp)?;
    Some(with_sent_of(&version, extra))
}

/// An entry of the extra with `sent`, an update of `base` that got no answer.
fn sent_entry(base: &str, sent: &str) -> String {
    format!("{SENT}{}\n{sent}", revision_of(base))
}

/// `extra` with the entries `sent` before its other updates.
fn with_entries(extra: &str, mut sent: Vec<String>) -> String {
    let (earlier, versions): (Vec<_>, Vec<_>) = entries_of(extra)
        .into_iter()
        .partition(|entry| entry.starts_with(SENT));
    for entry in earlier {
        if !sent.contains(&entry) {
            sent.push(entry);
        }
    }
    joined(versions, sent)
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
            .find(|version| revision_of(version) == revision_in(stamp))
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
    fn the_oldest_stamp_is_the_base_of_a_text_with_two() {
        let extra = extra(V2, Some(V1));
        let (new, old) = (revision_of(V2), revision_of(V1));
        let text = |stamps: &[&str]| -> String {
            let line = |stamp: &&str| format!("BEGIN:VEVENT\r\n{STAMP}:{stamp}\r\nEND:VEVENT\r\n");
            stamps.iter().map(line).collect()
        };
        let edition = format!("{old}.e1");
        for (stamps, expected) in [
            (vec![], None),
            (vec![new.as_str(), &new], Some(&new)),
            (vec![&new, &old], Some(&old)),
            (vec![&old, &new], Some(&old)),
            (vec![&new, &edition], Some(&edition)),
            (vec![&edition, &old], Some(&edition)),
        ] {
            assert_eq!(oldest_stamp(&text(&stamps), &extra).as_ref(), expected);
        }
        for (stamps, expected) in [
            (vec!["0123", new.as_str()], new.as_str()),
            (vec![&new, "0123", &old], &old),
            (vec!["0123", "4567"], "0123"),
        ] {
            assert_eq!(oldest_stamp(&text(&stamps), &extra).unwrap(), expected);
        }
    }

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
        assert_eq!(versions_of(&all), ["v3", V2, "v2", "v1", "v0"]);
        assert_eq!(versions_of(&with_base(&all, "v4")).len(), KEPT + 1);
        assert_eq!(
            versions_of(&extra("v4", Some(&all))),
            ["v4", "v3", V2, "v2"]
        );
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
    fn updates_with_no_answer_can_wait_beside_no_version() {
        let one = with_sent_since("", V1, "first");
        assert_eq!(versions_of(&one), [""; 0]);
        assert_eq!(sent_after(&one, V1), ["first"]);
        let two = with_sent_since(&one, V1, "second");
        assert_eq!(sent_after(&two, V1), ["second", "first"]);
        assert_eq!(sent_after(&two, V2), [""; 0]);
        assert_eq!(base_for(Some(&two), None), Ok(None));
        // The first server version ends them, because their base is not in the extra.
        assert_eq!(extra(V2, Some(&two)), V2);

        let mut all = two;
        for text in ["a", "b", "c"] {
            all = with_sent_since(&all, V1, text);
        }
        assert_eq!(sent_after(&all, V1), ["c", "b", "a", "second"]);
    }

    #[test]
    fn with_sent_of_adds_only_the_updates_of_a_kept_version() {
        let given = with_sent(V1, None, "first").unwrap();
        let later = with_sent_since(&with_sent_since("", V2, "other"), V1, "second");
        let all = with_sent_of(&given, &later);
        assert_eq!(versions_of(&all), [V1]);
        assert_eq!(sent_after(&all, V1), ["second", "first"]);
        assert_eq!(sent_after(&all, V2), [""; 0]);
        assert_eq!(with_sent_of(&all, &all), all);
        assert_eq!(with_sent_of(V1, V2), V1);
    }

    #[test]
    fn only_version_keeps_the_updates_of_that_version() {
        let one = with_sent(V1, None, "first").unwrap();
        let two = with_sent(&extra(V2, Some(&one)), None, "second").unwrap();
        assert_eq!(only_version(&two, &revision_of(V1)), Some(one));
        let last = only_version(&two, &revision_of(V2)).unwrap();
        assert_eq!(versions_of(&last), [V2]);
        assert_eq!(sent_after(&last, V2), ["second"]);
        assert_eq!(only_version(&two, "0123"), None);
    }

    #[test]
    fn an_edition_in_the_stamp_does_not_change_the_base() {
        let revision = revision_of(V1);
        assert_eq!(with_edition(V1, "VEVENT", "a-1"), None);
        let mut text = stamp(V1, "VEVENT", &revision);
        for edition in ["a-1", "b-2"] {
            text = with_edition(&text, "VEVENT", edition).unwrap();
            let (plain, given) = unstamp(&text);
            assert_eq!(plain, V1);
            assert_eq!(edition_in(given.as_deref().unwrap()), Some(edition));
            assert_eq!(
                base_for(Some(V1), given.as_deref()),
                Ok(Some(V1.to_owned()))
            );
        }
        assert_eq!(edition_in(&revision), None);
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
