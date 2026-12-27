// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which sender addresses of the server go into the alias list of the account.
//!
//! The server names the addresses that the account can send from: its
//! identities (RFC 8621 §6). Evolution has a list of aliases for each mail
//! account, and the user can edit it. The direction is server to Evolution
//! only: nothing here changes an identity on the server.
//!
//! The account remembers each address that this module added. Only such an
//! address is removed when the server drops it. An address that the user
//! deleted from the list stays deleted, because it is remembered too.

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
    /// The addresses to remember as added by this module.
    pub added: Vec<String>,
}

/// The change that `identities` make to an account with the sender address
/// `own`, the alias list `aliases` and the remembered addresses `added`.
/// `None` when nothing changes.
///
/// An empty list of identities changes nothing: an account that can send has
/// at least the identity of its own address.
pub fn update(
    own: &str,
    aliases: &[Alias],
    added: &[String],
    identities: &[Identity],
) -> Option<Update> {
    if identities.is_empty() {
        return None;
    }
    let mut offered: Vec<Alias> = Vec::new();
    for identity in identities {
        let address = identity.email.trim();
        if identity.may_send != Some(false)
            && is_one_address(address)
            && !address.eq_ignore_ascii_case(own)
            && !offered.iter().any(|alias| alias.is(address))
        {
            offered.push(Alias {
                name: identity.name.trim().to_owned(),
                address: address.to_owned(),
            });
        }
    }

    let remembered = |address: &str| added.iter().any(|a| a.eq_ignore_ascii_case(address));
    let is_offered = |address: &str| offered.iter().any(|alias| alias.is(address));
    let mut new = Update {
        aliases: aliases
            .iter()
            .filter(|alias| !remembered(&alias.address) || is_offered(&alias.address))
            .cloned()
            .collect(),
        added: added.iter().filter(|a| is_offered(a)).cloned().collect(),
    };
    for alias in &offered {
        if !remembered(&alias.address) && !aliases.iter().any(|a| a.is(&alias.address)) {
            new.aliases.push(alias.clone());
            new.added.push(alias.address.clone());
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
