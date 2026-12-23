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

    /// Whether `Mailbox.myRights` (RFC 8621 §2) refuses to let this change
    /// reach the server.
    ///
    /// `$seen` has its own right, `maySetSeen`, separate from every other
    /// keyword's `maySetKeywords`. A change touching only `$seen` is refused
    /// by `may_set_seen` alone; a change touching any other keyword is
    /// refused by `may_set_keywords` alone, even if it also touches `$seen`.
    /// `None` is read as allowed, the same as every other reader of
    /// `myRights` in this crate: a server that sends no `myRights` for a
    /// mailbox the caller owns gives no reason to refuse.
    pub fn forbidden_by(&self, may_set_seen: Option<bool>, may_set_keywords: Option<bool>) -> bool {
        let mut touches_seen = false;
        let mut touches_other = false;
        for name in self.set.iter().chain(&self.cleared) {
            if name.eq_ignore_ascii_case(keyword::SEEN) {
                touches_seen = true;
            } else {
                touches_other = true;
            }
        }
        (touches_seen && may_set_seen == Some(false))
            || (touches_other && may_set_keywords == Some(false))
    }
}

/// The property a keyword change patches.
const KEYWORDS: &str = "keywords";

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

    /// `maySetSeen: false` refuses a change that only touches `$seen`.
    #[test]
    fn maysetseen_false_refuses_a_seen_only_change() {
        assert!(seen_change().forbidden_by(Some(false), None));
    }

    /// `maySetKeywords: false` does not refuse a change that only touches
    /// `$seen`: that keyword has its own right.
    #[test]
    fn maysetkeywords_false_does_not_refuse_a_seen_only_change() {
        assert!(!seen_change().forbidden_by(None, Some(false)));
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

    /// `maySetKeywords: false` refuses a change to any other keyword.
    #[test]
    fn maysetkeywords_false_refuses_a_label_change() {
        assert!(label_change().forbidden_by(None, Some(false)));
    }

    /// `maySetSeen: false` does not refuse a change to a keyword that is not
    /// `$seen`.
    #[test]
    fn maysetseen_false_does_not_refuse_a_label_change() {
        assert!(!label_change().forbidden_by(Some(false), None));
    }

    /// No `myRights` at all is read as allowed, like every other reader of
    /// `myRights` in this crate.
    #[test]
    fn no_rights_named_is_allowed() {
        assert!(!seen_change().forbidden_by(None, None));
        assert!(!label_change().forbidden_by(None, None));
    }

    /// A change naming both `$seen` and another keyword is refused if either
    /// right is missing, even though the other right is granted.
    #[test]
    fn a_mixed_change_is_refused_if_either_right_is_missing() {
        let change = KeywordChange {
            set: vec![keyword::SEEN.to_owned(), "Work".to_owned()],
            cleared: Vec::new(),
        };
        assert!(change.forbidden_by(Some(false), Some(true)));
        assert!(change.forbidden_by(Some(true), Some(false)));
        assert!(!change.forbidden_by(Some(true), Some(true)));
    }
}
