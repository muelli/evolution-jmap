// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The account identity that an address can send through.
//!
//! [`Outgoing::identity`](crate::Outgoing::identity) is an id, but a
//! `CamelTransport` gets only an address: Camel's `from` argument, from the
//! account that the user selected in the composer. This module finds the
//! identity for that address among the account's identities (RFC 8621 §6).
//!
//! ## Not a permission check
//!
//! This module does not decide whether the user can send as an address. Under
//! RFC 8621 §7, the server refuses a submission whose `From` does not agree
//! with the identity. Only the server knows the account's permissions. Thus, a
//! match here is a proposal, and a too-generous match gives a refused send,
//! never mail from a different person. For this reason, the comparisons
//! prefer a match.
//!
//! ## The wildcard
//!
//! In RFC 8621 §6, an identity with the local part `*` (`*@example.com`)
//! means "any address in this domain". A server can publish only that
//! identity for a full domain, so an exact string comparison can find no
//! identity. The wildcard is a fallback: an identity with the exact address
//! has the user's name and signature, so it wins over the wildcard.
//!
//! ## No match
//!
//! A server can accept a sender address that no identity names. Thus, no match
//! is not a refusal: [`sender_for`] gives an identity to try, and the server
//! decides. The user can choose that identity: see [`Choice`].

use jmap_proto::Id;
use jmap_proto::mail::Identity;

use crate::SyncError;

/// The message header that carries a [`Choice`] from the composer to the
/// transport. It stays with a message in the Outbox. The transport removes it
/// before the upload.
///
/// The name does not start with `X-Evolution`: Evolution removes those headers
/// before it calls a transport.
pub const CHOICE_HEADER: &str = "X-JMAP-Identity";

/// The identity that the user chose for a message whose sender address no
/// identity covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The sender address of the message. The choice is for this address only.
    pub address: String,
    /// The address of the chosen identity.
    pub identity: String,
}

impl Choice {
    /// The value of [`CHOICE_HEADER`].
    pub fn to_header(&self) -> String {
        format!("<{}> <{}>", self.address, self.identity)
    }

    /// Reads a value of [`CHOICE_HEADER`]. `None` if it has a different form.
    pub fn from_header(value: &str) -> Option<Self> {
        let (address, identity) = value.trim().strip_prefix('<')?.split_once('>')?;
        let identity = identity.trim().strip_prefix('<')?.strip_suffix('>')?;
        (!address.is_empty() && !identity.is_empty()).then(|| Self {
            address: address.to_owned(),
            identity: identity.to_owned(),
        })
    }
}

/// The identity and the envelope sender of one submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sender {
    /// The identity for [`Outgoing::identity`](crate::Outgoing::identity).
    pub identity: Id,
    /// The address for `mailFrom` of the envelope.
    pub mail_from: String,
    /// Whether the identity covers the sender address of the message.
    pub matched: bool,
}

/// How to submit a message from `address`.
///
/// 1. An identity that covers the address. This is the usual case.
/// 2. The identity of `choice`, if the choice is for `address`. The envelope
///    sender is the address of that identity, because a server can refuse a
///    different one.
/// 3. The first identity. The envelope sender stays `address`, so nothing
///    changes without the user, and the server gives the answer.
///
/// [`SyncError::NoIdentity`] if there is no identity at all: RFC 8621 §7 has no
/// submission without one.
pub fn sender_for(
    identities: &[Identity],
    address: &str,
    choice: Option<&Choice>,
) -> Result<Sender, SyncError> {
    if let Some(found) = best_match(identities, address) {
        // RFC 8620 §5.1 gives each `/get` record an id. A submission cannot
        // name an identity without an id, so report the violation.
        let identity = found.id.clone().ok_or_else(|| {
            SyncError::protocol(format!(
                "Identity/get returned an identity for {address} without an id"
            ))
        })?;
        return Ok(Sender {
            identity,
            mail_from: address.to_owned(),
            matched: true,
        });
    }
    let chosen = choice
        .filter(|choice| choice.address.eq_ignore_ascii_case(address))
        .and_then(|choice| {
            identities.iter().find(|identity| {
                identity.id.is_some() && identity.email.eq_ignore_ascii_case(&choice.identity)
            })
        });
    let mail_from = chosen.map_or(address, |identity| &identity.email);
    chosen
        .into_iter()
        .chain(identities)
        .find_map(|identity| identity.id.clone())
        .map(|identity| Sender {
            identity,
            mail_from: mail_from.to_owned(),
            matched: false,
        })
        .ok_or(SyncError::NoIdentity)
}

/// The identities that the user can choose from for `address`, in the order of
/// the server. `None` if an identity covers the address.
///
/// A wildcard is not in the list: it has no address for the envelope sender.
/// Of several identities with the same address, only the first is in it.
pub fn choices_for<'a>(identities: &'a [Identity], address: &str) -> Option<Vec<&'a Identity>> {
    if best_match(identities, address).is_some() {
        return None;
    }
    let mut choices: Vec<&Identity> = Vec::new();
    for identity in identities {
        let usable = split(&identity.email).is_some_and(|(local, _)| local != "*");
        let listed = choices
            .iter()
            .any(|other| other.email.eq_ignore_ascii_case(&identity.email));
        if usable && !listed && identity.id.is_some() {
            choices.push(identity);
        }
    }
    Some(choices)
}

/// The account identity for a submission from `address`.
///
/// `None` if no identity covers the address. [`sender_for`] is the function for
/// a send.
///
/// If several matches are equally good, the first wins. Thus, each retry of one
/// message gets the same identity and signature.
pub fn best_match<'a>(identities: &'a [Identity], address: &str) -> Option<&'a Identity> {
    identities
        .iter()
        .filter_map(|identity| match_kind(&identity.email, address).map(|kind| (kind, identity)))
        // `max_by_key` returns the last maximum. The reversal makes it return
        // the first exact match, or else the first wildcard match.
        .rev()
        .max_by_key(|(kind, _)| *kind)
        .map(|(_, identity)| identity)
}

/// How well an identity's address covers the sender address. The variants go
/// from worst to best, so [`Ord`] is the preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum MatchKind {
    /// The identity is the domain wildcard, and the address is in that domain.
    Domain,
    /// The identity has this address.
    Address,
}

/// The comparison ignores ASCII case only, in the local part and the domain.
///
/// For the domain, this is correct: DNS ignores ASCII case, and a non-ASCII
/// domain arrives as an A-label.
///
/// For the local part, RFC 5321 §2.4 makes case significant, and only the
/// receiving host interprets it. But this is not a relay: both spellings are
/// the user's own address. A refused send because of a capital letter in the
/// identity helps nobody. Unicode case folding depends on the language, so the
/// comparison does not use it.
fn match_kind(identity: &str, address: &str) -> Option<MatchKind> {
    if identity.eq_ignore_ascii_case(address) {
        return Some(MatchKind::Address);
    }
    let (local, domain) = split(identity)?;
    // Only a local part of exactly `*` is a wildcard. `*alice@example.com` is
    // a usual address, not a wildcard.
    if local != "*" {
        return None;
    }
    // Compare the full domain, not a suffix: `example.com` does not cover
    // `notexample.com`.
    (split(address)?.1.eq_ignore_ascii_case(domain)).then_some(MatchKind::Domain)
}

/// An addr-spec's local part and domain.
///
/// The split is at the last `@` (RFC 5321 §4.1.2): a quoted local part can
/// contain `@`, but a domain cannot.
fn split(address: &str) -> Option<(&str, &str)> {
    let (local, domain) = address.rsplit_once('@')?;
    (!domain.is_empty()).then_some((local, domain))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(email: &str) -> Identity {
        Identity::new("", email)
    }

    #[test]
    fn an_address_with_no_domain_matches_nothing_but_itself() {
        // This provider's envelopes cannot hold this address, but a server can
        // publish it. SMTP accepts `postmaster` without a domain.
        let identities = [identity("*@example.com"), identity("postmaster")];
        assert_eq!(
            best_match(&identities, "postmaster").map(|found| found.email.as_str()),
            Some("postmaster")
        );
        assert!(best_match(&identities[..1], "postmaster").is_none());
    }

    #[test]
    fn an_identity_with_an_empty_domain_is_not_a_wildcard() {
        assert!(best_match(&[identity("*@")], "alice@").is_none());
    }

    #[test]
    fn a_choice_reads_back_from_its_header() {
        let choice = Choice {
            address: "bob@example.com".to_owned(),
            identity: "alice@example.com".to_owned(),
        };
        let header = choice.to_header();
        assert_eq!(Choice::from_header(&header), Some(choice.clone()));
        // Camel can fold the header between the two addresses.
        let folded = header.replace("> <", ">\n\t<");
        assert_eq!(Choice::from_header(&folded), Some(choice));
        for bad in [
            "",
            "bob@example.com",
            "<bob@example.com>",
            "<> <a@b>",
            "<a@b> <>",
        ] {
            assert_eq!(Choice::from_header(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_user_chooses_from_plain_addresses_only() {
        let with_id = |email: &str| {
            let mut identity = identity(email);
            identity.id = Some(Id::new(email));
            identity
        };
        let identities = [
            with_id("*@example.net"),
            with_id(""),
            with_id("alice@example.com"),
            with_id("ALICE@example.com"),
            identity("no-id@example.com"),
            with_id("carol@example.com"),
        ];
        let choices = choices_for(&identities, "bob@example.com").expect("no match");
        let emails: Vec<_> = choices.iter().map(|identity| &*identity.email).collect();
        assert_eq!(emails, ["alice@example.com", "carol@example.com"]);

        assert!(choices_for(&identities, "carol@example.com").is_none());
        assert!(choices_for(&identities, "bob@example.net").is_none());
    }
}
