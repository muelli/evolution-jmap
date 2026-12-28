// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One outgoing message.
//!
//! In JMAP, a send is two writes to the account's own store. RFC 8621 §7
//! submits a message that is already an `Email`. No method takes bytes and
//! an envelope and sends them. Thus, the provider first puts the message into
//! the account, then submits it. This struct holds the data that
//! [`MailSync::send_message`](crate::MailSync::send_message) needs for the two
//! writes.
//!
//! ## Bytes, not properties
//!
//! [`Outgoing::source`] is the RFC 5322 message. Thus, a send uses
//! `Email/import`, not the `Email/set` create that
//! [`Client::send_email`](jmap_client::Client::send_email) uses. Evolution's
//! composer makes a complete MIME document, possibly with a signature over
//! all of it. If the client converts it into JMAP properties, the server
//! writes a different message. [`MailSync::import_message`](crate::MailSync::import_message)
//! uses the same rule.
//!
//! ## The envelope is not the headers
//!
//! [`Outgoing::envelope`] is a separate field, because the SMTP envelope
//! recipients and the message headers are different data. A `Bcc` recipient
//! is in the envelope and in no header. If the server derives one from the
//! other, it drops the blind recipient or shows that recipient to all others.
//! Evolution gives the recipients to a transport as a separate argument.
//!
//! ## Staged, then filed
//!
//! [`Outgoing::staging`] is the mailbox that holds the message during the
//! send (Drafts, if the account has one). [`Outgoing::destination`] is the
//! mailbox where the server files the message after it accepts the
//! submission. A message imported directly into Sent can stay in Sent and
//! never go out, so the send uses two mailboxes.
//!
//! The server applies the move through `onSuccessUpdateEmail` (RFC 8621 §7.5)
//! when it accepts the submission. Thus, a sent message never shows as a
//! draft.
//!
//! If the server refuses the submission, the message stays in the staging
//! mailbox with the `$draft` keyword. This is intentional: the unsent
//! message stays where the user looks for unsent mail, and the user's work
//! is not lost.
//!
//! ## How the provider finds the two mailboxes
//!
//! [`OutgoingMailboxes`] finds them. Camel's `send_to_sync` gets a message and
//! two address lists, but no folders. Thus, the provider finds the mailboxes
//! by *role* (RFC 8621 §2). Only the role identifies a mailbox across servers
//! and languages.

use std::collections::BTreeSet;
use std::fmt::{self, Display};

use jmap_client::Client;
use jmap_proto::Id;
use jmap_proto::mail::{EmailSubmission, Envelope, delivered, keyword};
use serde_json::{Map, Value, json};

use crate::folder::{FolderRole, FolderTree};
use crate::keywords::{KeywordChange, Keywords};
use crate::mailboxes::Filing;
use crate::message::MessageFlags;

/// A message to send, and everything sending it needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    /// The RFC 5322 bytes, exactly as the server must deliver them.
    pub source: Vec<u8>,
    /// The account identity for the submission, from `Identity/get`. Under
    /// RFC 8621 §7, the server checks the `From` header against this identity.
    pub identity: Id,
    /// The SMTP envelope. With `None`, the server derives the envelope from
    /// the headers. Callers from Camel get the recipients and set them here.
    pub envelope: Option<Envelope>,
    /// The mailbox that receives the imported message during the send.
    pub staging: Id,
    /// The mailbox where the server files the message after the send.
    /// `None` keeps the message in the staging mailbox, for example in an
    /// account without a Sent mailbox.
    pub destination: Option<Id>,
}

impl Outgoing {
    /// The keywords of the message during the send.
    ///
    /// `$draft` stays until the server accepts the submission. `$seen` is set
    /// because the user wrote the message: Sent must not show it as unread.
    pub(crate) fn staged_keywords() -> Keywords {
        Keywords::new(
            &MessageFlags {
                draft: true,
                seen: true,
                ..MessageFlags::default()
            },
            &[],
        )
    }

    /// The `onSuccessUpdateEmail` patch (RFC 8621 §7.5) for an accepted
    /// submission. It removes `$draft` and, if there is a destination, moves
    /// the message there. `None` if the patch is empty.
    ///
    /// The server applies this patch when it accepts the submission. Thus, if
    /// the client stops after the send, no sent message stays marked as draft.
    ///
    /// The patch does not change `$seen`. The import sets it, so a message
    /// that a refused submission leaves behind is not unread.
    pub(crate) fn accepted_patch(&self) -> Option<Value> {
        let sent = KeywordChange::between(
            &Self::staged_keywords(),
            &Keywords::new(
                &MessageFlags {
                    seen: true,
                    ..MessageFlags::default()
                },
                &[],
            ),
        );

        let mut patch = Map::new();
        merge(&mut patch, sent.patch());
        if let Some(destination) = &self.destination {
            merge(
                &mut patch,
                Filing::moved(self.staging.clone(), destination.clone()).patch(),
            );
        }
        (!patch.is_empty()).then_some(Value::Object(patch))
    }
}

/// Files the sent email `uid` with `patch`, after the server accepted the
/// submission and did not apply this `onSuccessUpdateEmail` patch. `reason`
/// tells how the client knows this.
///
/// Tells if the server took the patch this time. If not, this removes only
/// `$draft`: a sent message must not look like an unsent one. It gives no
/// error, because an error would make the user send the message again.
pub fn file_sent(
    client: &Client,
    account_id: &Id,
    uid: &Id,
    patch: Value,
    reason: impl Display,
) -> bool {
    let uid_text = uid.as_str();
    tracing::warn!(uid = uid_text, %reason, "the sent message was not filed; trying again");
    let Err(error) = client.email_update(account_id, uid, patch) else {
        return true;
    };
    tracing::warn!(uid = uid_text, %error, "the sent message stays in its mailbox");
    let not_a_draft = json!({ format!("keywords/{}", keyword::DRAFT): null });
    if let Err(error) = client.email_update(account_id, uid, not_a_draft) {
        tracing::warn!(uid = uid_text, %error, "the sent message stays marked as a draft");
    }
    false
}

/// What the server did with a submission that it accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submitted {
    /// Whether the message is in the mailbox where [`Outgoing`] puts it.
    pub filed: bool,
    /// The recipients that do not get the message. The others get it.
    pub refused: Refusals,
}

/// The recipients that the server refused, from the `deliveryStatus` of a
/// submission (RFC 8621 §7).
///
/// A server can create a submission and refuse its recipients: Stalwart does
/// this for an unknown mailbox and for its rate limit, and sends no bounce.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Refusals {
    /// Each refused address with the SMTP reply for it.
    recipients: Vec<(String, String)>,
    everyone: bool,
}

/// The largest number of refused recipients in one text for the user.
const MOST_REFUSALS: usize = 10;

impl Refusals {
    /// The refusals in `submission`. `envelope` is the envelope of the client,
    /// for a server that leaves it out of its answer.
    pub fn of(submission: &EmailSubmission, envelope: Option<&Envelope>) -> Self {
        let statuses = submission.delivery_status.iter().flatten();
        let recipients: Vec<_> = statuses
            .filter(|(_, status)| status.delivered == delivered::NO)
            .map(|(address, status)| (address.clone(), status.smtp_reply.clone()))
            .collect();
        // A server can leave out a recipient. Then somebody can have the message.
        let addressed: BTreeSet<_> = submission
            .envelope
            .as_ref()
            .or(envelope)
            .into_iter()
            .flat_map(|envelope| &envelope.rcpt_to)
            .map(|recipient| recipient.email.to_lowercase())
            .collect();
        let listed = submission
            .delivery_status
            .as_ref()
            .map_or(0, |all| all.len());
        let everyone = !recipients.is_empty()
            && recipients.len() == listed
            && recipients.len() >= addressed.len();
        Self {
            recipients,
            everyone,
        }
    }

    /// Asks the server which recipients of `submission` it refused.
    ///
    /// Gives no error: the server has the message, and an error would make the
    /// user send it again.
    pub fn ask(
        client: &Client,
        account_id: &Id,
        submission: &EmailSubmission,
        envelope: Option<&Envelope>,
    ) -> Self {
        let Some(id) = &submission.id else {
            return Self::default();
        };
        match client.email_submission_get(account_id, [id.clone()]) {
            // A server can delete the record as soon as the message is out.
            Ok(found) => found
                .first()
                .map(|found| Self::of(found, envelope))
                .unwrap_or_default(),
            Err(error) => {
                tracing::warn!(submission = id.as_str(), %error, "the delivery status did not read");
                Self::default()
            }
        }
    }

    /// Whether the server refused no recipient.
    pub fn is_empty(&self) -> bool {
        self.recipients.is_empty()
    }

    /// Whether nobody gets the message.
    pub fn is_everyone(&self) -> bool {
        self.everyone
    }
}

/// One line for each recipient: the address and the reply of the server.
impl Display for Refusals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (address, reply)) in self.recipients.iter().take(MOST_REFUSALS).enumerate() {
            let separator = if index == 0 { "" } else { "\n" };
            write!(f, "{separator}{address}: {}", reply.trim())?;
        }
        if self.recipients.len() > MOST_REFUSALS {
            f.write_str("\n…")?;
        }
        Ok(())
    }
}

/// Makes the email `uid` a draft in `staging` again, after the server filed it
/// in `destination` and then sent it to nobody.
pub fn take_back(
    client: &Client,
    account_id: &Id,
    uid: &Id,
    staging: &Id,
    destination: Option<&Id>,
) {
    let mut patch = Map::new();
    patch.insert(format!("keywords/{}", keyword::DRAFT), Value::Bool(true));
    if let Some(destination) = destination {
        let back = Filing::moved(destination.clone(), staging.clone());
        merge(&mut patch, back.patch());
    }
    if let Err(error) = client.email_update(account_id, uid, Value::Object(patch)) {
        tracing::warn!(uid = uid.as_str(), %error, "the unsent message stays in its mailbox");
    }
}

/// What an earlier send of the same message left in the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EarlierSend {
    /// The server sent this email, but not to the refused recipients.
    Submitted(Id, Refusals),
    /// This draft has the same bytes, and the server did not send it.
    Staged(Id),
}

/// The two mailboxes for a send, found in the account by role (see the module
/// docs). They fill [`Outgoing::staging`] and [`Outgoing::destination`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMailboxes {
    /// The mailbox that receives the imported message during the send.
    pub staging: Id,
    /// The mailbox where the server files the message after it accepts the
    /// submission. `None` if this is the staging mailbox.
    pub destination: Option<Id>,
    /// Whether the sent copy goes into the account's Sent mailbox.
    ///
    /// This is the value for Camel's `out_sent_message_saved`. If it is
    /// `false`, the caller saves its own copy.
    ///
    /// The caller cannot derive this from [`Self::destination`]. The
    /// destination is `None` for an account that stages in Sent (copy saved)
    /// and for an account with only Drafts (copy not saved). A wrong reading
    /// gives a duplicate sent copy or no sent copy.
    pub saves_sent_copy: bool,
}

impl OutgoingMailboxes {
    /// The two mailboxes of this account for a send, or `None` if no mailbox
    /// can hold an outgoing message.
    ///
    /// ## Drafts, then Sent, then nothing
    ///
    /// If the account has Drafts, Drafts is the staging mailbox. A refused
    /// submission then leaves the message where the user looks for it.
    ///
    /// Without Drafts, the staging mailbox is Sent. A refused send then leaves
    /// an unsent message in Sent. That message keeps `$draft`, because only
    /// `Outgoing::accepted_patch` removes it, and only on success.
    ///
    /// Without Drafts and Sent, the function returns `None`. The Inbox is not
    /// a fallback: the server delivers incoming mail there, and outgoing mail
    /// in the Inbox looks like new mail. The caller can then refuse the send
    /// before the upload.
    ///
    /// ## No destination when it is the staging mailbox
    ///
    /// This follows the rule of [`Filing::is_empty`]: a move from a mailbox
    /// into the same mailbox would set one pointer to both `true` and `null`.
    ///
    /// ## Whether the copy counts as saved
    ///
    /// [`Self::saves_sent_copy`] is true if the account has a Sent mailbox.
    /// The message gets to Sent by the move from Drafts or by staging there.
    /// No destination means only that no move is necessary.
    pub fn of(tree: &FolderTree) -> Option<Self> {
        let sent = tree.role(FolderRole::Sent).map(|folder| folder.id.clone());
        let drafts = tree
            .role(FolderRole::Drafts)
            .map(|folder| folder.id.clone());

        let staging = drafts.or_else(|| sent.clone())?;
        let saves_sent_copy = sent.is_some();
        let destination = sent.filter(|sent| *sent != staging);
        Some(Self {
            staging,
            destination,
            saves_sent_copy,
        })
    }
}

/// Merges one patch object into another. The callers merge patches with
/// disjoint keys (`keywords/…` and `mailboxIds/…`), so no key is overwritten.
fn merge(patch: &mut Map<String, Value>, other: Value) {
    if let Value::Object(members) = other {
        patch.extend(members);
    }
}

#[cfg(test)]
mod tests {
    use jmap_proto::mail::{DeliveryStatus, EnvelopeAddress};

    use super::*;

    fn envelope(recipients: &[&str]) -> Envelope {
        Envelope::new(
            EnvelopeAddress::new("alice@example.com"),
            recipients
                .iter()
                .map(|address| EnvelopeAddress::new(*address)),
        )
    }

    fn submission(statuses: &[(&str, &str)]) -> EmailSubmission {
        let mut submission = EmailSubmission::new("I1", "E1");
        let status = |delivered: &str| DeliveryStatus::new("reply").with_delivered(delivered);
        submission.delivery_status = Some(
            statuses
                .iter()
                .map(|(address, delivered)| ((*address).to_owned(), status(delivered)))
                .collect(),
        );
        submission
    }

    #[test]
    fn everyone_is_refused_only_if_the_server_says_so_for_each_recipient() {
        let two = envelope(&["bob@example.com", "carol@example.com"]);
        for (statuses, refused, everyone) in [
            (&[][..], 0, false),
            (
                &[("bob@example.com", "no"), ("carol@example.com", "no")],
                2,
                true,
            ),
            (
                &[("bob@example.com", "no"), ("carol@example.com", "queued")],
                1,
                false,
            ),
            (
                &[("bob@example.com", "yes"), ("carol@example.com", "unknown")],
                0,
                false,
            ),
            // The server says nothing about carol.
            (&[("bob@example.com", "no")], 1, false),
        ] {
            let refusals = Refusals::of(&submission(statuses), Some(&two));
            assert_eq!(refusals.recipients.len(), refused, "{statuses:?}");
            assert_eq!(refusals.is_everyone(), everyone, "{statuses:?}");
        }
    }

    #[test]
    fn a_recipient_that_is_named_two_times_counts_one_time() {
        let twice = envelope(&["Bob@example.com", "bob@example.com"]);
        let refusals = Refusals::of(&submission(&[("bob@example.com", "no")]), Some(&twice));
        assert!(refusals.is_everyone());
    }

    #[test]
    fn the_envelope_of_the_server_comes_first() {
        let mut submission = submission(&[("bob@example.com", "no")]);
        submission.envelope = Some(envelope(&["bob@example.com", "carol@example.com"]));
        let refusals = Refusals::of(&submission, Some(&envelope(&["bob@example.com"])));
        assert!(!refusals.is_everyone());
    }

    /// A server can leave the envelope out of its answer.
    #[test]
    fn a_queued_recipient_counts_without_an_envelope() {
        let some = submission(&[("bob@example.com", "no"), ("carol@example.com", "queued")]);
        assert!(!Refusals::of(&some, None).is_everyone());
        let all = submission(&[("bob@example.com", "no")]);
        assert!(Refusals::of(&all, None).is_everyone());
    }

    #[test]
    fn a_long_list_of_refusals_is_cut() {
        let addresses: Vec<_> = (0..12).map(|n| format!("u{n:02}@example.com")).collect();
        let statuses: Vec<_> = addresses.iter().map(|a| (a.as_str(), "no")).collect();
        let text = Refusals::of(&submission(&statuses), None).to_string();
        assert_eq!(text.lines().count(), MOST_REFUSALS + 1);
        assert_eq!(text.lines().next(), Some("u00@example.com: reply"));
        assert_eq!(text.lines().last(), Some("…"));
    }
}
