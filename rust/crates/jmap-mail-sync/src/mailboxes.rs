// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Message filing: the change that moves or copies a message to a mailbox.
//!
//! Camel has one vfunc for this: `transfer_messages_to_sync`, with a source
//! folder, a destination folder and a flag that removes the originals. In
//! JMAP, one property does both. `mailboxIds` (RFC 8621 §4.1.1) is the set of
//! mailboxes that contain a message. A copy adds a member. A move adds one
//! member and removes another. In one account, a mailbox is like a label: the
//! message is one object, and `Email/copy` copies only between accounts.
//!
//! ## A message is always in a mailbox
//!
//! RFC 8621 §4.1.1: an `Email` in the mail store belongs to one or more
//! mailboxes. Thus, a move is one patch, not two requests. If the first
//! request removes the source, the server refuses it. If the first request
//! adds the destination and the second fails, the message stays in both
//! mailboxes. The server applies one `Email/set` update as one change.
//!
//! For the same reason, [`Filing::moved`] into the current mailbox gives an
//! empty patch. Otherwise, one pointer must be both `true` and `null`, and
//! each result is wrong.
//!
//! ## What is not decided here
//!
//! The source mailbox comes from the caller, and this module does not check
//! it. A Camel folder knows its own mailbox id, so a check costs a round trip
//! for no new data. A `null` for an absent member is not an error: RFC 8620
//! §5.3 removes the member, and the member is already absent.

use jmap_proto::Id;
use serde_json::{Map, Value};

use crate::pointer;

/// The property a filing patches.
pub(crate) const MAILBOX_IDS: &str = "mailboxIds";

/// The patch that removes a message from one mailbox and adds it to none.
///
/// This is not a [`Filing`], because each filing has a destination mailbox.
/// The server accepts this patch only if the message stays in a different
/// mailbox (RFC 8621 §4.1.1). Otherwise, the server refuses the write.
///
/// [`MailSync::expunge_message`](crate::MailSync::expunge_message) adds the
/// check of which mailboxes contain the message.
pub(crate) fn out_of(mailbox: &Id) -> Value {
    let mut patch = Map::new();
    patch.insert(pointer::member(MAILBOX_IDS, mailbox.as_str()), Value::Null);
    Value::Object(patch)
}

/// Whether the patch of an `Email` puts the message into a mailbox.
pub(crate) fn adds_a_mailbox(patch: &Value) -> bool {
    patch.as_object().is_some_and(|members| {
        (members.iter()).any(|(path, value)| path.starts_with(MAILBOX_IDS) && !value.is_null())
    })
}

/// The account of a destination mailbox that is not in the account of the
/// message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OtherAccount {
    /// The own account of the store. The message is in a shared account.
    Own,
    /// A shared account.
    Shared(Id),
}

impl OtherAccount {
    /// From the owner of a folder: `None` is the own account of the store.
    pub fn of_owner(owner: Option<Id>) -> Self {
        owner.map_or(Self::Own, Self::Shared)
    }

    /// The owner as a folder gives it: `None` for the own account.
    pub fn owner(&self) -> Option<&Id> {
        match self {
            Self::Own => None,
            Self::Shared(id) => Some(id),
        }
    }
}

/// What has to happen on the server for a message to be filed somewhere else.
///
/// [`Filing::copied_into`] or [`Filing::moved`] makes it, and
/// [`MailSync::file_message`](crate::MailSync::file_message) sends it. Like
/// [`KeywordChange`](crate::KeywordChange), it is a difference, not a state.
/// A write of the full set removes mailboxes that another client added after
/// the last listing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Filing {
    /// The mailbox the message is filed into.
    into: Id,
    /// The mailbox it is filed out of, for a move.
    out_of: Option<Id>,
    /// The mailbox a copy came from, kept only so a later move out of
    /// `into` can rechain the row that holds the first filing
    /// (`transfer::queue_filing`). `None` for a move: `out_of` already
    /// names that mailbox. `patch` ignores this field; the server never
    /// removes a copy's source.
    ///
    /// Set this only when the row named here carries this exact `Filing`:
    /// a rechain rewrites that row on trust, with no check of what it
    /// already holds. A filing queued beside another row's own waiting
    /// filing (`transfer::queue_filing`'s "copy beside a waiting filing"
    /// case) must not carry that other row's mailbox here, because that
    /// row keeps its own filing, not this one.
    copy_source: Option<Id>,
    /// The account that owns `out_of` or `copy_source`, `None` for the
    /// store's own account. `out_of` and `copy_source` never both hold a
    /// value, so one field names the owner of whichever is set.
    ///
    /// A queued-filing rechain (`transfer::queue_filing`) opens the folder
    /// of `out_of`/`copy_source` by mailbox id alone unless it has this: a
    /// shared mailbox id that collides with one of the store's own account
    /// then opens the wrong folder (item 192 row R4).
    origin_owner: Option<Id>,
    /// The account of `into`, when `into` is not in the account of the
    /// message. `None` is the usual filing in one account.
    ///
    /// `Email/set` cannot do such a filing (RFC 8620 §5.3: one `accountId`
    /// for each call). [`MailSync::transfer_as`](crate::MailSync::transfer_as)
    /// copies the message into the other account instead, and
    /// [`Filing::patch`] is not for it.
    into_account: Option<OtherAccount>,
}

impl Filing {
    /// The message gains `into` and keeps every mailbox it is already in.
    /// No source is on record, so a later move out of `into` cannot find
    /// the row the message copied from; prefer [`Filing::copied_from`]
    /// when the source is known.
    pub fn copied_into(into: Id) -> Self {
        Self {
            into,
            out_of: None,
            copy_source: None,
            origin_owner: None,
            into_account: None,
        }
    }

    /// Like [`Filing::copied_into`], but remembers `source`, so
    /// `transfer::rechain` can find and rewrite that row if a later move
    /// takes the message out of `into` before this copy lands. The source
    /// is in the store's own account; use [`Filing::copied_from_account`]
    /// when it is in a shared account instead.
    pub fn copied_from(source: Id, into: Id) -> Self {
        Self {
            into,
            out_of: None,
            copy_source: Some(source),
            origin_owner: None,
            into_account: None,
        }
    }

    /// Like [`Filing::copied_from`], but also names the account that owns
    /// `source`, `None` for the store's own account. A later queued-filing
    /// rechain (item 192 row R4) needs this to open the right folder when a
    /// shared mailbox id collides with one of the store's own.
    pub fn copied_from_account(source: Id, owner: Option<Id>, into: Id) -> Self {
        Self {
            into,
            out_of: None,
            copy_source: Some(source),
            origin_owner: owner,
            into_account: None,
        }
    }

    /// The message gains `into` and loses `out_of`, in one change. `out_of`
    /// is in the store's own account; use [`Filing::moved_from_account`]
    /// when it is in a shared account instead.
    ///
    /// A move into the source mailbox is empty; see [`Filing::is_empty`].
    pub fn moved(out_of: Id, into: Id) -> Self {
        Self {
            into,
            out_of: Some(out_of),
            copy_source: None,
            origin_owner: None,
            into_account: None,
        }
    }

    /// Like [`Filing::moved`], but also names the account that owns
    /// `out_of`, `None` for the store's own account. A later queued-filing
    /// rechain (item 192 row R4) needs this to open the right folder when a
    /// shared mailbox id collides with one of the store's own.
    pub fn moved_from_account(out_of: Id, owner: Option<Id>, into: Id) -> Self {
        Self {
            into,
            out_of: Some(out_of),
            copy_source: None,
            origin_owner: owner,
            into_account: None,
        }
    }

    /// The same filing, into a mailbox of `account`. Use this only when the
    /// message is in a different account.
    pub fn into_other_account(mut self, account: OtherAccount) -> Self {
        self.into_account = Some(account);
        self
    }

    /// The account of [`Filing::into_mailbox`], when the message is in a
    /// different account. `None` for a filing in one account.
    pub fn other_account(&self) -> Option<&OtherAccount> {
        self.into_account.as_ref()
    }

    /// Whether this filing does not change the message's mailboxes. The
    /// provider does not send an empty filing.
    ///
    /// True for a move back into its own source, and also for a copy whose
    /// known source is the mailbox it is filed into: the message is already
    /// there, so there is nothing to ask the server for.
    ///
    /// A filing into a different account is never empty. A mailbox id is
    /// unique in one account only, so equal ids there name two mailboxes.
    pub fn is_empty(&self) -> bool {
        self.into_account.is_none()
            && (self.out_of.as_ref() == Some(&self.into)
                || self.copy_source.as_ref() == Some(&self.into))
    }

    /// The mailbox this filing adds the message to.
    ///
    /// A provider that could not send a filing while offline uses this, with
    /// [`Filing::out_of_mailbox`], to persist the filing on the row that
    /// carries it and rebuild it once the store reconnects.
    pub fn into_mailbox(&self) -> &Id {
        &self.into
    }

    /// The mailbox this filing removes the message from, for a move.
    /// `None` for a copy.
    pub fn out_of_mailbox(&self) -> Option<&Id> {
        self.out_of.as_ref()
    }

    /// The mailbox a copy came from, if [`Filing::copied_from`] set one.
    /// `None` for a move: use [`Filing::out_of_mailbox`] instead.
    pub fn copy_source(&self) -> Option<&Id> {
        self.copy_source.as_ref()
    }

    /// The account that owns [`Filing::out_of_mailbox`] or
    /// [`Filing::copy_source`], `None` for the store's own account.
    pub fn origin_owner(&self) -> Option<&Id> {
        self.origin_owner.as_ref()
    }

    /// The filing as the `PatchObject` an `Email/set` update takes.
    ///
    /// `true` adds the message to a mailbox and `null` removes it. RFC 8621
    /// §4.1.1 permits only `true` as a value, so "not in it" is an absent
    /// member, not `false`.
    ///
    /// Both members go in one object. RFC 8620 §5.3 defines the result of a
    /// `PatchObject`, not an order of steps. Thus, no intermediate state has
    /// zero mailboxes, and the server has no reason to refuse it.
    pub fn patch(&self) -> Value {
        let mut patch = Map::new();
        if self.is_empty() {
            return Value::Object(patch);
        }
        patch.insert(
            pointer::member(MAILBOX_IDS, self.into.as_str()),
            Value::Bool(true),
        );
        if let Some(out_of) = &self.out_of {
            patch.insert(pointer::member(MAILBOX_IDS, out_of.as_str()), Value::Null);
        }
        Value::Object(patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`Filing::into_mailbox`] names the filing's target.
    #[test]
    fn into_mailbox_is_the_filing_target() {
        let into = Id::from("mbx-into");
        let filing = Filing::moved(Id::from("mbx-out"), into.clone());

        assert_eq!(filing.into_mailbox(), &into);
    }

    /// [`Filing::out_of_mailbox`] names the move's source.
    #[test]
    fn out_of_mailbox_is_the_move_source() {
        let out_of = Id::from("mbx-out");
        let filing = Filing::moved(out_of.clone(), Id::from("mbx-into"));

        assert_eq!(filing.out_of_mailbox(), Some(&out_of));
    }

    /// A copy has no move source.
    #[test]
    fn out_of_mailbox_is_none_for_a_copy() {
        let filing = Filing::copied_into(Id::from("mbx-into"));

        assert_eq!(filing.out_of_mailbox(), None);
    }

    /// [`Filing::origin_owner`] names the account that owns the move
    /// source, when it is a shared account.
    #[test]
    fn origin_owner_names_the_shared_account() {
        let owner = Id::from("acct-bob");
        let filing = Filing::moved_from_account(
            Id::from("mbx-out"),
            Some(owner.clone()),
            Id::from("mbx-into"),
        );

        assert_eq!(filing.origin_owner(), Some(&owner));
    }

    /// Two accounts can give two mailboxes the same id. A filing between
    /// them is not a move into the source mailbox.
    #[test]
    fn a_filing_into_a_different_account_is_not_empty_when_the_ids_collide() {
        let same = Filing::moved(Id::from("M1"), Id::from("M1"));
        assert!(same.is_empty());

        let across = same.into_other_account(OtherAccount::Shared(Id::from("acct-bob")));
        assert!(!across.is_empty());
        assert_eq!(
            across.other_account().and_then(OtherAccount::owner),
            Some(&Id::from("acct-bob"))
        );
    }

    /// `None` means the store's own account, not "no filing".
    #[test]
    fn origin_owner_is_none_for_the_stores_own_account() {
        let filing = Filing::moved(Id::from("mbx-out"), Id::from("mbx-into"));

        assert_eq!(filing.origin_owner(), None);
    }
}
