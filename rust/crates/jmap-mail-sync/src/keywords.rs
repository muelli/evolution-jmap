// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A flag change on the wire: the difference between two keyword sets.
//!
//! [`crate::message`] converts a server's `keywords` object into
//! [`MessageFlags`] and a list of labels. This module does the reverse
//! mapping.
//!
//! ## A difference, not a state
//!
//! A `keywords` object holds the keywords of all clients: a label from the
//! user's phone, a `$phishing` mark from the server's filter, a keyword with
//! no name in this provider. A write of the full set removes each keyword that
//! arrived after the last listing. Thus, the provider sends only the
//! difference between the last listing and the row. Keywords that neither
//! side names stay as they are.
//!
//! Also, the two ends of the difference are easy to get, but the full server
//! set is not. Camel gives a folder the changed row, and the summary holds the
//! keywords from the last listing.
//!
//! ## Keys are pointers
//!
//! RFC 8620 §5.3 makes each `PatchObject` key a JSON Pointer (RFC 6901), so
//! `keywords/$seen` addresses one keyword. An RFC 5788 keyword is an IMAP
//! atom, and an atom can contain `/` and `~`, which have a meaning in a
//! pointer. Without escapes, a `home/todo` label addresses a `todo` member of
//! a `home` object. [`KeywordChange::patch`] escapes both characters.

use std::collections::BTreeMap;

use jmap_proto::mail::keyword;
use serde_json::{Map, Value};

use crate::message::MessageFlags;
use crate::pointer;

/// Keyword pairs that must never both be set on one message: each says the
/// opposite of the other about the same message. [`Keywords::patched`] uses
/// this to resolve a replay that would otherwise hold both.
const EXCLUSIVE_PAIRS: [(&str, &str); 1] = [(keyword::JUNK, keyword::NOT_JUNK)];

/// The keywords of one message: [`MessageFlags`] and the labels, as the single
/// set that a JMAP server keeps.
///
/// The set ignores case, because RFC 8621 §4.1.1 uses the RFC 5788 keywords,
/// and IMAP compares keywords without case. Thus, `Work` and `work` are the
/// same keyword, and a sync does not write it again. The key is the lowercase
/// name. The value is the original spelling, which a removal must use.
///
/// If one keyword arrives in two spellings, the set keeps the spelling that
/// it got first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Keywords(BTreeMap<String, String>);

impl Keywords {
    /// The keyword set of a summary row.
    ///
    /// The set ignores [`MessageFlags::attachments`]. That bit comes from
    /// `hasAttachment`, which the server calculates (RFC 8621 §4.1.1). As a
    /// keyword, it becomes a label that all other clients show.
    ///
    /// The tags stay verbatim, with any leading `$`, so that they match the
    /// server's labels.
    pub fn new(flags: &MessageFlags, tags: &[String]) -> Self {
        let mut keywords = Self::default();
        for (set, name) in [
            (flags.seen, keyword::SEEN),
            (flags.answered, keyword::ANSWERED),
            (flags.flagged, keyword::FLAGGED),
            (flags.draft, keyword::DRAFT),
            (flags.forwarded, keyword::FORWARDED),
            (flags.junk, keyword::JUNK),
            (flags.not_junk, keyword::NOT_JUNK),
        ] {
            if set {
                keywords.insert(name);
            }
        }
        for tag in tags {
            keywords.insert(tag);
        }
        keywords
    }

    /// The set as the two columns of a summary row: the reverse of
    /// [`Keywords::new`].
    ///
    /// A flag keyword must give a flag bit, not a label. The match uses the
    /// lowercase key, so `$Seen` also sets the seen bit.
    ///
    /// This never sets [`MessageFlags::attachments`], because `hasAttachment`
    /// is a server property, not a keyword. The listing must supply that bit.
    ///
    /// The labels come back in lowercase key order, not in arrival order.
    pub fn split(&self) -> (MessageFlags, Vec<String>) {
        let mut flags = MessageFlags::default();
        let mut tags = Vec::new();
        for (folded, name) in &self.0 {
            match folded.as_str() {
                keyword::SEEN => flags.seen = true,
                keyword::ANSWERED => flags.answered = true,
                keyword::FLAGGED => flags.flagged = true,
                keyword::DRAFT => flags.draft = true,
                keyword::FORWARDED => flags.forwarded = true,
                keyword::JUNK => flags.junk = true,
                keyword::NOT_JUNK => flags.not_junk = true,
                _ => tags.push(name.clone()),
            }
        }
        (flags, tags)
    }

    /// This set with `change` applied to it.
    ///
    /// Use this when a refresh finds a row with a user change that is not sent
    /// yet. The row then holds the new listing with the change applied again.
    /// Thus, the refresh keeps the user's change and also shows the changes
    /// of other clients.
    ///
    /// Keywords that the change does not name stay as they are in this set.
    ///
    /// If an added keyword is already in this set, it keeps this set's
    /// spelling, because a later removal must use the server's name.
    ///
    /// An added keyword also clears its exclusive-pair partner, if it has
    /// one (`$junk` and `$notjunk` today). Without this, a user who marks a
    /// message Junk while this set already holds Not Junk from another
    /// client's meanwhile change (or the reverse) would keep both: `$junk`
    /// and `$notjunk` mean opposite things about one message, so a set that
    /// holds both is wrong however it was reached.
    pub fn patched(&self, change: &KeywordChange) -> Self {
        let mut keywords = self.clone();
        for name in &change.cleared {
            keywords.0.remove(&name.to_ascii_lowercase());
        }
        for name in &change.set {
            keywords.insert(name);
            let folded = name.to_ascii_lowercase();
            for (a, b) in EXCLUSIVE_PAIRS {
                if folded == a {
                    keywords.0.remove(b);
                } else if folded == b {
                    keywords.0.remove(a);
                }
            }
        }
        keywords
    }

    /// This set, but with the opposite of what `shown` has for each keyword in `unsure`.
    ///
    /// The change from the result to `shown` then writes each of these keywords.
    pub fn opposed_to(&self, shown: &Self, unsure: &Self) -> Self {
        let mut opposed = self.clone();
        for (folded, name) in &unsure.0 {
            if shown.0.contains_key(folded) {
                opposed.0.remove(folded);
            } else {
                (opposed.0.entry(folded.clone())).or_insert_with(|| name.clone());
            }
        }
        opposed
    }

    /// The keywords as they are spelled, in folded order.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.values().map(String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The number of keywords in the set, which is the number of names that
    /// [`Keywords::iter`] gives. Two spellings of one keyword count as one.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    fn insert(&mut self, name: &str) {
        self.0
            .entry(name.to_ascii_lowercase())
            .or_insert_with(|| name.to_owned());
    }
}

/// A set from a list of names, which the set folds to lowercase keys.
///
/// This is the reverse of [`Keywords::iter`]. The provider stores the names of
/// the last listing's keywords, and this converts them back into a set. A
/// stored list can name one keyword twice, so the set removes duplicates.
impl FromIterator<String> for Keywords {
    fn from_iter<I: IntoIterator<Item = String>>(names: I) -> Self {
        let mut keywords = Self::default();
        for name in names {
            keywords.insert(&name);
        }
        keywords
    }
}

/// What has to happen on the server for one keyword set to become another.
///
/// [`KeywordChange::between`] makes it, and
/// [`MailSync::set_keywords`](crate::MailSync::set_keywords) sends it. An
/// empty change is usual, because Camel marks rows as changed for other
/// reasons. The provider does not send an empty change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeywordChange {
    /// Keywords to add, spelled as the row spells them.
    set: Vec<String>,
    /// Keywords to remove, spelled as the server spells them, because the
    /// patch key must match the key on the server.
    cleared: Vec<String>,
}

impl KeywordChange {
    /// The change from `before` to `after`.
    ///
    /// A keyword in both sets is not in the result, also if the spellings are
    /// different. Thus, the change does not write a keyword that is already
    /// set.
    pub fn between(before: &Keywords, after: &Keywords) -> Self {
        Self {
            set: after
                .0
                .iter()
                .filter(|(folded, _)| !before.0.contains_key(*folded))
                .map(|(_, name)| name.clone())
                .collect(),
            cleared: before
                .0
                .iter()
                .filter(|(folded, _)| !after.0.contains_key(*folded))
                .map(|(_, name)| name.clone())
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.cleared.is_empty()
    }

    /// The keywords that the change writes, set or cleared.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.set.iter().chain(&self.cleared).map(String::as_str)
    }

    /// The change as the `PatchObject` an `Email/set` update takes.
    ///
    /// `true` sets a keyword and `null` removes it. RFC 8621 §4.1.1 permits only
    /// `true` as a value, so a keyword that is not set is absent, not `false`.
    pub fn patch(&self) -> Value {
        let mut patch = Map::new();
        for name in &self.set {
            patch.insert(pointer::member(KEYWORDS, name), Value::Bool(true));
        }
        for name in &self.cleared {
            patch.insert(pointer::member(KEYWORDS, name), Value::Null);
        }
        Value::Object(patch)
    }

    /// Whether the change says that the message is junk.
    pub fn marks_junk(&self) -> bool {
        names(&self.set, keyword::JUNK)
    }

    /// Whether the change says that the message is not junk.
    pub fn marks_not_junk(&self) -> bool {
        !self.marks_junk()
            && (names(&self.set, keyword::NOT_JUNK) || names(&self.cleared, keyword::JUNK))
    }

    /// The part of this change that `row` shows: the set keywords that it has, and the
    /// cleared keywords that it does not have.
    pub fn shown_by(&self, row: &Keywords) -> Self {
        let kept = |names: &[String], has: bool| {
            let shows = |name: &&String| row.0.contains_key(&name.to_ascii_lowercase()) == has;
            names.iter().filter(shows).cloned().collect()
        };
        Self {
            set: kept(&self.set, true),
            cleared: kept(&self.cleared, false),
        }
    }

    /// This change without its junk mark, which can also move the message.
    pub fn without_junk(&self) -> Self {
        let other = |names: &[String]| {
            let marks = [keyword::JUNK, keyword::NOT_JUNK];
            let names = names
                .iter()
                .filter(|name| !marks.iter().any(|mark| name.eq_ignore_ascii_case(mark)));
            names.cloned().collect()
        };
        Self {
            set: other(&self.set),
            cleared: other(&self.cleared),
        }
    }

    /// The patch that also removes the opposite of the new junk mark. Another
    /// client can have set that keyword after the last listing.
    pub(crate) fn exclusive_patch(&self) -> Value {
        let mut patch = self.patch();
        let opposite = match (self.marks_junk(), self.marks_not_junk()) {
            (true, _) => keyword::NOT_JUNK,
            (_, true) => keyword::JUNK,
            _ => return patch,
        };
        if let Value::Object(members) = &mut patch
            && !names(&self.cleared, opposite)
        {
            members.insert(pointer::member(KEYWORDS, opposite), Value::Null);
        }
        patch
    }

    /// The part of this change that `Mailbox.myRights` (RFC 8621 §2) permits.
    ///
    /// `$seen` has its own right, `maySetSeen`. `maySetKeywords` is the right
    /// for each other keyword. `None` means allowed, as for every other reader
    /// of `myRights` in this crate.
    pub fn permitted(
        &self,
        may_set_seen: Option<bool>,
        may_set_keywords: Option<bool>,
    ) -> KeywordChange {
        let allowed = |names: &[String]| {
            let right = |name: &str| match name.eq_ignore_ascii_case(keyword::SEEN) {
                true => may_set_seen,
                false => may_set_keywords,
            };
            let names = names.iter().filter(|name| right(name) != Some(false));
            names.cloned().collect()
        };
        KeywordChange {
            set: allowed(&self.set),
            cleared: allowed(&self.cleared),
        }
    }
}

/// The property a keyword change patches.
const KEYWORDS: &str = "keywords";

/// Whether `list` has `keyword`, in any case.
fn names(list: &[String], keyword: &str) -> bool {
    list.iter().any(|name| name.eq_ignore_ascii_case(keyword))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen_change() -> KeywordChange {
        KeywordChange {
            set: vec![keyword::SEEN.to_owned()],
            cleared: Vec::new(),
        }
    }

    fn label_change() -> KeywordChange {
        KeywordChange {
            set: vec!["Work".to_owned()],
            cleared: Vec::new(),
        }
    }

    fn between(before: &[&str], after: &[&str]) -> KeywordChange {
        let set = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        KeywordChange::between(&set(before), &set(after))
    }

    /// Each click of the user is one of the two marks, and no other change is.
    #[test]
    fn a_change_tells_whether_it_marks_a_message_as_junk_or_as_not_junk() {
        for (before, after, junk, not_junk) in [
            (vec![], vec!["$Junk", "$seen"], true, false),
            (vec!["$notjunk"], vec!["$junk"], true, false),
            (vec!["$junk"], vec!["$notjunk"], false, true),
            (vec![], vec!["$notjunk"], false, true),
            (vec!["$junk"], vec![], false, true),
            (vec!["$junk"], vec!["$junk", "$seen"], false, false),
            (vec!["$notjunk"], vec![], false, false),
        ] {
            let change = between(&before, &after);
            assert_eq!(change.marks_junk(), junk, "{before:?} to {after:?}");
            assert_eq!(change.marks_not_junk(), not_junk, "{before:?} to {after:?}");
        }
    }

    #[test]
    fn a_change_writes_each_keyword_that_the_server_can_have_or_miss() {
        let set = |names: &[&str]| -> Keywords { names.iter().map(|n| (*n).to_owned()).collect() };
        let (listed, shown) = (set(&["$seen", "Work"]), set(&["$seen", "$flagged"]));
        let unsure = set(&["$SEEN", "$draft", "work"]);
        let change = KeywordChange::between(&listed.opposed_to(&shown, &unsure), &shown);
        let mut names: Vec<_> = change.names().collect();
        names.sort_unstable();
        assert_eq!(change.set, ["$flagged", "$seen"]);
        assert_eq!(names, ["$draft", "$flagged", "$seen", "Work"]);
    }

    #[test]
    fn a_row_shows_only_a_part_of_a_change() {
        let row = ["$SEEN".to_owned(), "work".to_owned()]
            .into_iter()
            .collect();
        assert_eq!(
            between(&["Work", "$draft"], &["$seen", "$flagged"]).shown_by(&row),
            between(&["$draft"], &["$seen"])
        );
    }

    #[test]
    fn a_change_without_its_junk_mark_keeps_the_other_keywords() {
        assert_eq!(
            between(&["$Junk", "Work"], &["$notjunk", "$seen"]).without_junk(),
            between(&["Work"], &["$seen"])
        );
    }

    #[test]
    fn a_junk_mark_removes_its_opposite_that_no_listing_showed() {
        assert_eq!(
            between(&[], &["$junk"]).exclusive_patch(),
            serde_json::json!({"keywords/$junk": true, "keywords/$notjunk": null})
        );
        assert_eq!(
            between(&["$junk"], &["$notjunk"]).exclusive_patch(),
            serde_json::json!({"keywords/$junk": null, "keywords/$notjunk": true})
        );
        assert_eq!(
            between(&[], &["$seen"]).exclusive_patch(),
            serde_json::json!({"keywords/$seen": true})
        );
    }

    const NO: Option<bool> = Some(false);

    /// `maySetSeen` is the right for `$seen` alone.
    #[test]
    fn maysetseen_false_refuses_only_the_seen_keyword() {
        assert!(seen_change().permitted(NO, None).is_empty());
        assert_eq!(label_change().permitted(NO, None), label_change());
    }

    /// `maySetKeywords` is the right for every other keyword.
    #[test]
    fn maysetkeywords_false_refuses_only_the_other_keywords() {
        assert!(label_change().permitted(None, NO).is_empty());
        assert_eq!(seen_change().permitted(None, NO), seen_change());
    }

    #[test]
    fn a_kelvin_sign_is_not_the_k_of_the_junk_keyword() {
        let name = "$jun\u{212a}".to_owned();
        let (flags, tags) = Keywords::from_iter([name.clone()]).split();
        assert!(!flags.junk);
        assert_eq!(tags, std::slice::from_ref(&name));

        let change = KeywordChange {
            set: Vec::new(),
            cleared: vec![name],
        };
        let junk = Keywords::from_iter([keyword::JUNK.to_owned()]);
        assert_eq!(junk.patched(&change), junk);
    }

    /// No `myRights` at all is read as allowed, like every other reader of
    /// `myRights` in this crate.
    #[test]
    fn no_rights_named_is_allowed() {
        assert_eq!(seen_change().permitted(None, None), seen_change());
        assert_eq!(label_change().permitted(None, None), label_change());
    }

    /// One missing right does not stop the keywords of the other right, set
    /// or cleared.
    #[test]
    fn a_mixed_change_keeps_its_permitted_part() {
        let change = KeywordChange {
            set: vec!["Work".to_owned()],
            cleared: vec![keyword::SEEN.to_owned()],
        };
        let only_seen = KeywordChange {
            set: Vec::new(),
            ..change.clone()
        };
        assert_eq!(change.permitted(NO, Some(true)), label_change());
        assert_eq!(change.permitted(Some(true), NO), only_seen);
        assert!(change.permitted(NO, NO).is_empty());
        assert_eq!(change.permitted(Some(true), Some(true)), change);
    }
}
