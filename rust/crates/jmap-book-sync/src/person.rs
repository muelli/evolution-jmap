// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tells whether a contact list member or a contact from a file is the person of a card.
//!
//! A file from another account names its contacts by the ids of that account.
//! Server ids can be short, so such an id can name a different person here.

use jmap_proto::contacts::ContactCard;
use jmap_vcard::{card_to_vcard, states_group_kind, vcard_to_card};
use serde_json::{Value, json};

use crate::{NamedMember, content_key, default_file_as};

/// Whether `card` is a different person than the member `detail`, its name and address.
///
/// One equal value is enough for the same person, because a list keeps the old
/// name and the old address of a contact that changed. Nothing to compare gives `false`.
/// For a contact list, only the name counts, because it has the addresses of its members.
pub(crate) fn is_other_person(card: &ContactCard, detail: &Value) -> bool {
    let text = |key: &str| detail.get(key).and_then(Value::as_str);
    let Some(address) = text("email") else {
        return false;
    };
    // The user picked the member from the vCard, so compare with the texts of the vCard.
    let Ok(shown) = vcard_to_card(&card_to_vcard(&default_file_as(card))) else {
        return false;
    };
    let is_list = states_group_kind(shown.kind.as_deref());
    if !is_list && has_address(&shown, address) {
        return false;
    }
    match text("name") {
        Some(name) => !names(&shown).iter().any(|known| known == name.trim()),
        None => is_list || shown.emails.is_some(),
    }
}

/// Whether the contact `vcard` is a different person than the list member `member`.
pub fn is_other_than_member(vcard: &str, member: &NamedMember) -> bool {
    let Ok(card) = vcard_to_card(vcard) else {
        return false;
    };
    if let (Some(known), Some(uid)) = (card_uid(&card), &member.card_uid) {
        return known != uid;
    }
    let address = Some(&member.address).filter(|address| !address.is_empty());
    is_other_person(&card, &json!({ "name": member.name, "email": address }))
}

/// Whether the vCards `a` and `b`, which have the same `UID`, are different contacts.
///
/// Two exports of JMAP accounts name the uid of the card, and then only this uid counts.
/// Else one equal name or address is enough for the same contact, because each can change
/// after an export. For two contact lists, only the name counts.
pub fn is_other_contact(a: &str, b: &str) -> bool {
    let (Ok(card_a), Ok(card_b)) = (vcard_to_card(a), vcard_to_card(b)) else {
        return false;
    };
    if let (Some(uid_a), Some(uid_b)) = (card_uid(&card_a), card_uid(&card_b)) {
        return uid_a != uid_b;
    }
    let is_list = |card: &ContactCard| states_group_kind(card.kind.as_deref());
    if is_list(&card_a) != is_list(&card_b) {
        return true;
    }
    if content_key(a) == content_key(b) {
        return false;
    }
    let known = names(&card_a);
    if names(&card_b).iter().any(|name| known.contains(name)) {
        return false;
    }
    let mut addresses = card_b.emails.iter().flatten().map(|(_, email)| email);
    is_list(&card_a) || !addresses.any(|email| has_address(&card_a, &email.address))
}

/// The uid of `card`, a card from a vCard, if the vCard has it beside its `UID`.
fn card_uid(card: &ContactCard) -> Option<&str> {
    let uid = card.uid.as_deref()?;
    (card.id.as_ref().map(|id| id.as_str()) != Some(uid)).then_some(uid)
}

/// The names of `card`, a card from a vCard: the full name and the file-as.
fn names(card: &ContactCard) -> Vec<String> {
    let file_as = crate::stated_file_as(card).map(|(_, name)| name);
    let full = card.name.as_ref().and_then(|name| name.full.as_deref());
    full.map(|name| name.trim().to_owned())
        .into_iter()
        .chain(file_as)
        .filter(|name| !name.is_empty())
        .collect()
}

fn has_address(card: &ContactCard, address: &str) -> bool {
    let mut emails = card.emails.iter().flatten().map(|(_, email)| email);
    emails.any(|email| is_same_address(&email.address, address))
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

    /// Each case has the `UID` of the contact that is here already.
    #[test]
    fn a_contact_from_a_file_is_a_different_one_without_an_equal_name_or_address() {
        let vcard = |lines: &str| {
            format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:C1\r\n{lines}\r\nEND:VCARD\r\n")
        };
        let here = vcard("FN:Dora Dean\r\nEMAIL:dora@example.com");
        for (lines, is_other) in [
            ("FN:Dora Dean\r\nEMAIL:dora@example.com", false),
            ("FN:Dora Dean\r\nEMAIL:new@example.com", false),
            ("FN:Dora Smith\r\nEMAIL:Dora@example.com", false),
            ("FN:Eve Evans\r\nEMAIL:eve@example.com", true),
            ("FN:Eve Evans", true),
            ("TEL:123", true),
            (
                "FN:Friends\r\nX-EVOLUTION-LIST:TRUE\r\nEMAIL:dora@example.com",
                true,
            ),
        ] {
            assert_eq!(is_other_contact(&here, &vcard(lines)), is_other, "{lines}");
        }
        let phone = vcard("TEL:123");
        assert!(!is_other_contact(&phone, &phone));
        let list = |name: &str| {
            vcard(&format!(
                "FN:{name}\r\nX-EVOLUTION-LIST:TRUE\r\nEMAIL:dora@example.com"
            ))
        };
        assert!(is_other_contact(&list("Friends"), &list("Colleagues")));
        assert!(!is_other_contact(&list("Friends"), &list("Friends")));
    }
}
