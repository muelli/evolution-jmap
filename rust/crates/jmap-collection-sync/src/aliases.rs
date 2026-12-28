// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which sender addresses of the server go into the alias list of the account.
//!
//! The server names the addresses that the account can send from: its
//! identities (RFC 8621 §6). Evolution has a list of aliases for each mail
//! account, and the user can edit it. The direction is server to Evolution
//! only: nothing here changes an identity on the server.
//!
//! The account remembers each entry that this module added. When the server
//! drops the address, the entry is removed only if the user did not change it.
//! An address that the user deleted from the list stays deleted, because it is
//! remembered too.

use std::borrow::Cow;

use jmap_proto::mail::Identity;

/// One entry of the alias list of Evolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alias {
    /// The name for the `From` header. Empty if the entry has none.
    pub name: String,
    pub address: String,
}

/// The new state of an account, from [`update`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// The full alias list.
    pub aliases: Vec<Alias>,
    /// The entries to remember as added by this module.
    pub added: Vec<Alias>,
}

/// The change that `identities` make to an account with the sender address
/// `own`, the alias list `aliases` and the remembered entries `added`.
/// `None` when nothing changes.
///
/// `as_read` gives an entry as Evolution reads it back from the list, and
/// `None` for one that Evolution reads as another address. `ascii` gives an
/// address with its domain in ASCII, as the server has it.
///
/// An empty list of identities changes nothing: an account that can send has
/// at least the identity of its own address.
pub fn update(
    own: &str,
    aliases: &[Alias],
    added: &[Alias],
    identities: &[Identity],
    as_read: impl Fn(&Alias) -> Option<Alias>,
    ascii: fn(&str) -> Cow<'_, str>,
) -> Option<Update> {
    if identities.is_empty() {
        return None;
    }
    let own = ascii(own);
    let mut offered: Vec<Alias> = Vec::new();
    for identity in identities {
        let address = identity.email.trim();
        if identity.may_send != Some(false)
            && is_one_address(address)
            && !address.eq_ignore_ascii_case(&own)
            && !offered.iter().any(|alias| alias.is(address))
        {
            offered.extend(as_read(&Alias {
                name: identity.name.trim().to_owned(),
                address: address.to_owned(),
            }));
        }
    }

    let remembered = |address: &str| added.iter().any(|alias| alias.is(address));
    let is_offered = |address: &str| offered.iter().any(|alias| alias.is(address));
    let mut new = Update {
        aliases: aliases
            .iter()
            .filter(|alias| !added.contains(alias) || is_offered(&alias.address))
            .cloned()
            .collect(),
        added: added
            .iter()
            .filter(|alias| is_offered(&alias.address))
            .cloned()
            .collect(),
    };
    for alias in &offered {
        let listed = |a: &Alias| alias.is(&a.address) || alias.is(&ascii(&a.address));
        if !remembered(&alias.address) && !aliases.iter().any(listed) {
            new.aliases.push(alias.clone());
            new.added.push(alias.clone());
        }
    }
    (new.aliases != aliases || new.added != added).then_some(new)
}

impl Alias {
    fn is(&self, address: &str) -> bool {
        self.address.eq_ignore_ascii_case(address)
    }
}

/// Whether `email` is one address to send from. `*@example.com` is not: it
/// stands for each address of the domain (RFC 8621 §6). The other characters
/// have a meaning in an address list.
fn is_one_address(email: &str) -> bool {
    let special = |c: char| c.is_whitespace() || c.is_control() || ",;:<>()\"".contains(c);
    match email.rsplit_once('@') {
        Some((local, domain)) => {
            !local.is_empty() && local != "*" && !domain.is_empty() && !email.contains(special)
        }
        None => false,
    }
}
