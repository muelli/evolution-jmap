// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The contact editor writes back each field that it shows. That is not an edit.

use std::ffi::{CStr, CString};

use eds_sys::{
    E_CONTACT_ADDRESS_LABEL_WORK, E_CONTACT_ADDRESS_WORK, E_CONTACT_EMAIL_1, E_CONTACT_FULL_NAME,
    E_CONTACT_NICKNAME, E_CONTACT_NOTE, E_CONTACT_ORG, E_CONTACT_ORG_UNIT,
    E_CONTACT_PHONE_BUSINESS, E_CONTACT_ROLE, E_CONTACT_TITLE, EContactAddress, EContactField,
    e_contact_address_free, e_contact_get, e_contact_set,
};
use glib_sys::{g_free, g_strdup};
use jmap_backend_book::marshal;
use jmap_proto::contacts::ContactCard;
use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::{Value, json};

const FIELDS: [EContactField; 9] = [
    E_CONTACT_FULL_NAME,
    E_CONTACT_NICKNAME,
    E_CONTACT_EMAIL_1,
    E_CONTACT_PHONE_BUSINESS,
    E_CONTACT_ORG,
    E_CONTACT_ORG_UNIT,
    E_CONTACT_TITLE,
    E_CONTACT_ROLE,
    E_CONTACT_NOTE,
];

/// A card with `text` in each text property of the editor.
fn card_with(text: &str) -> ContactCard {
    serde_json::from_value(json!({
        "@type": "Card", "version": "1.0", "id": "C1", "uid": "urn:uid:1",
        "name": {
            "full": text, "fileAs": "Vera",
            "components": [{ "kind": "given", "value": "Vera" }]
        },
        "nicknames": { "k1": { "name": text } },
        "emails": { "e1": { "address": text } },
        "phones": { "p1": { "number": text, "contexts": { "work": true }, "features": { "voice": true } } },
        "organizations": { "o1": { "name": text, "units": [{ "name": text }] } },
        "titles": {
            "t1": { "name": text, "kind": "title" },
            "t2": { "name": text, "kind": "role" }
        },
        "notes": { "n1": { "note": text } }
    }))
    .unwrap()
}

/// The patch after the editor wrote back each field, with `value` in `edited`.
fn patch_of_editor(card: &ContactCard, edited: Option<(EContactField, &str)>) -> Value {
    // SAFETY: a live contact, and each string is freed after its use.
    let saved = unsafe {
        let contact = marshal::contact_from_vcard(&card_to_vcard(card));
        for field in FIELDS {
            let shown = e_contact_get(contact, field);
            if !shown.is_null() {
                e_contact_set(contact, field, shown);
                g_free(shown);
            }
        }
        if let Some((field, value)) = edited {
            let value = CString::new(value).unwrap();
            e_contact_set(contact, field, value.as_ptr().cast());
        }
        let saved = marshal::vcard_from_contact(contact).unwrap();
        marshal::contact_unref(contact);
        saved
    };
    Value::Object(jmap_book_sync::patch::diff(
        card,
        &vcard_to_card(&saved).unwrap(),
    ))
}

const TEXTS: [&str; 15] = [
    "Berlin",
    "Berlin ",
    "\tBerlin",
    "Berlin\n",
    "\r\nBerlin\r\n",
    "Berlin\u{c}",
    "Met in\r\nBerlin",
    "Met in\rBerlin",
    "a\r\r\nb",
    "a \r\n b",
    "\u{b}Berlin\u{b}",
    "\u{a0}Berlin\u{3000}",
    "a, b; \\n c",
    ";<p>leading semicolon</p>",
    ";",
];

#[test]
fn a_save_of_the_editor_without_an_edit_sends_nothing() {
    for text in TEXTS {
        assert_eq!(
            patch_of_editor(&card_with(text), None),
            json!({}),
            "{text:?}"
        );
    }
}

#[test]
fn an_edit_of_one_field_sends_only_that_field() {
    for text in TEXTS {
        let card = card_with(text);
        for (field, value, path) in [
            (E_CONTACT_NOTE, "Paris", "notes/n1/note"),
            (E_CONTACT_EMAIL_1, "vera@example.org", "emails/e1/address"),
        ] {
            assert_eq!(
                patch_of_editor(&card, Some((field, value))),
                json!({ path: value }),
                "{text:?}"
            );
        }
    }
}

#[test]
fn a_removed_space_at_the_end_of_a_structured_address_is_an_edit() {
    let card: ContactCard = serde_json::from_value(json!({
        "@type": "Card", "version": "1.0", "name": { "full": "Vera" },
        "addresses": { "a1": {
            "contexts": { "work": true },
            "components": [{ "kind": "locality", "value": "Berlin " }]
        } }
    }))
    .unwrap();
    // SAFETY: a live contact. The getter returns a copy, and the test frees it.
    let saved = unsafe {
        let contact = marshal::contact_from_vcard(&card_to_vcard(&card));
        let address = e_contact_get(contact, E_CONTACT_ADDRESS_WORK).cast::<EContactAddress>();
        assert!(!address.is_null());
        assert_eq!(CStr::from_ptr((*address).locality), c"Berlin ");
        g_free((*address).locality.cast());
        (*address).locality = g_strdup(c"Berlin".as_ptr());
        e_contact_set(contact, E_CONTACT_ADDRESS_WORK, address.cast());
        e_contact_address_free(address);
        let saved = marshal::vcard_from_contact(contact).unwrap();
        marshal::contact_unref(contact);
        saved
    };
    let edited = vcard_to_card(&saved).unwrap();
    let patch = jmap_book_sync::patch::diff(&card, &edited);
    assert_eq!(
        patch.get("addresses/a1/components"),
        Some(&json!([{ "kind": "locality", "value": "Berlin" }])),
        "{patch:?} {saved}"
    );
}

/// A card with `label` and `street` in its work address.
fn card_with_address(label: &str, street: &str) -> ContactCard {
    serde_json::from_value(json!({
        "@type": "Card", "version": "1.0",
        "name": {
            "full": "Vera", "fileAs": "Vera",
            "components": [{ "kind": "given", "value": "Vera" }]
        },
        "addresses": { "a1": {
            "contexts": { "work": true }, "full": label,
            "components": [{ "kind": "name", "value": street }]
        } }
    }))
    .unwrap()
}

/// The patch after libebook wrote back the label and the fields of the work address.
fn patch_of_address(card: &ContactCard, label: Option<&str>) -> Value {
    // SAFETY: a live contact. Each getter returns a copy, and the test frees it.
    let saved = unsafe {
        let contact = marshal::contact_from_vcard(&card_to_vcard(card));
        let address = e_contact_get(contact, E_CONTACT_ADDRESS_WORK).cast::<EContactAddress>();
        assert!(!address.is_null());
        e_contact_set(contact, E_CONTACT_ADDRESS_WORK, address.cast());
        e_contact_address_free(address);
        let shown = e_contact_get(contact, E_CONTACT_ADDRESS_LABEL_WORK);
        if !shown.is_null() {
            e_contact_set(contact, E_CONTACT_ADDRESS_LABEL_WORK, shown);
            g_free(shown);
        }
        if let Some(label) = label {
            let label = CString::new(label).unwrap();
            e_contact_set(contact, E_CONTACT_ADDRESS_LABEL_WORK, label.as_ptr().cast());
        }
        let saved = marshal::vcard_from_contact(contact).unwrap();
        marshal::contact_unref(contact);
        saved
    };
    Value::Object(jmap_book_sync::patch::diff(
        card,
        &vcard_to_card(&saved).unwrap(),
    ))
}

#[test]
fn an_address_that_libebook_writes_back_is_no_edit() {
    for text in TEXTS {
        let card = card_with_address(text, text);
        assert_eq!(patch_of_address(&card, None), json!({}), "{text:?}");
        assert_eq!(patch_of_editor(&card, None), json!({}), "{text:?}");
        assert_eq!(
            patch_of_address(&card, Some("Paris")),
            json!({ "addresses/a1/full": "Paris" }),
            "{text:?}"
        );
    }
}

#[test]
fn a_second_work_address_that_the_editor_does_not_show_is_no_edit() {
    for text in TEXTS {
        let mut card = card_with_address(text, "Street 1");
        let addresses = card.addresses.as_mut().unwrap();
        let second = addresses["a1"].clone();
        addresses.insert("a2".to_owned(), second);
        assert_eq!(patch_of_address(&card, None), json!({}), "{text:?}");
    }
}
