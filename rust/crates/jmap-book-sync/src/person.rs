// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tells whether a contact list member and a card are the same person.
//!
//! A list from another account names its members by the ids of that account.
//! Server ids can be short, so such an id can name a different person here.

use jmap_proto::contacts::ContactCard;
use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::{Value, json};

use crate::{NamedMember, default_file_as};

/// Whether `card` is a different person than the member `detail`, its name and address.
///
/// One equal value is enough for the same person, because a list keeps the old
/// name and the old address of a contact that changed. Nothing to compare gives `false`.
pub(crate) fn is_other_person(card: &ContactCard, detail: &Value) -> bool {
    let text = |key: &str| detail.get(key).and_then(Value::as_str);
    let Some(address) = text("email") else {
        return false;
    };
    // The user picked the member from the vCard, so compare with the texts of the vCard.
    let Ok(shown) = vcard_to_card(&card_to_vcard(&default_file_as(card))) else {
        return false;
    };
    let mut addresses = shown.emails.iter().flatten().map(|(_, email)| email);
    if addresses.any(|email| is_same_address(&email.address, address)) {
        return false;
    }
    let file_as = crate::stated_file_as(&shown).map(|(_, name)| name);
    let full = shown.name.and_then(|name| name.full);
    let names: Vec<String> = full.into_iter().chain(file_as).collect();
    match text("name") {
        Some(name) => !names.iter().any(|known| known.trim() == name.trim()),
        None => shown.emails.is_some(),
    }
}

/// Whether the contact `vcard` is a different person than the list member `member`.
pub fn is_other_than_member(vcard: &str, member: &NamedMember) -> bool {
    let detail = json!({ "name": member.name, "email": member.address });
    vcard_to_card(vcard).is_ok_and(|card| is_other_person(&card, &detail))
}

/// Compares two addresses, each also in the form `Name <address>`.
///
/// Evolution writes the domain of a list member in ASCII, but not that of a contact.
/// Two international domains count as equal if the local parts are equal.
fn is_same_address(a: &str, b: &str) -> bool {
    let (a, b) = (bare_address(a), bare_address(b));
    if a.to_lowercase() == b.to_lowercase() {
        return true;
    }
    match (a.rsplit_once('@'), b.rsplit_once('@')) {
        (Some((local_a, domain_a)), Some((local_b, domain_b))) => {
            local_a.to_lowercase() == local_b.to_lowercase()
                && is_international(domain_a)
                && is_international(domain_b)
        }
        _ => false,
    }
}

fn bare_address(text: &str) -> &str {
    let text = text.trim();
    let inside = text
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'));
    inside.map_or(text, |(_, address)| address.trim())
}

fn is_international(domain: &str) -> bool {
    !domain.is_ascii() || domain.to_ascii_lowercase().contains("xn--")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_address_has_more_than_one_spelling() {
        for (a, b) in [
            ("Dora@Example.com", "dora@example.com"),
            ("Dora Dean <dora@example.com>", "dora@example.com"),
            ("dora@bücher.example", "dora@xn--bcher-kva.example"),
        ] {
            assert!(is_same_address(a, b), "{a} {b}");
            assert!(is_same_address(b, a), "{b} {a}");
        }
    }

    #[test]
    fn a_similar_address_is_a_different_one() {
        for (a, b) in [
            ("ann@example.com", "n@example.com"),
            ("dora@example.org", "dora@example.com"),
            ("dora@bücher.example", "dora@example.com"),
            ("eve@bücher.example", "dora@xn--bcher-kva.example"),
            ("dora", "eve"),
        ] {
            assert!(!is_same_address(a, b), "{a} {b}");
            assert!(!is_same_address(b, a), "{b} {a}");
        }
    }
}
