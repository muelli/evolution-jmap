// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save sends the certificates that the user adds or removes on the
//! Certificates tab of an existing contact (RFC 9553 §2.6.1 `cryptoKeys`).
//!
//! On each save, Evolution's contact editor removes every `KEY` line with
//! `TYPE=X509` or `TYPE=PGP` and writes the list again: X.509 first, then PGP,
//! with no `PREF` and no other parameter (`extract_certs` in
//! `e-contact-editor.c`). Thus the key of an entry does not survive the save.

mod common;

use common::Fixture;
use jmap_proto::Id;
use serde_json::{Value, json};

const PGP_A: &str = "AQIDBA==";
const PGP_B: &str = "BQYHCA==";
const X509_A: &str = "MIIBAAEC";

/// The `KEY` line that Evolution's editor writes for a certificate.
fn editor_line(kind: &str, base64: &str) -> String {
    format!("KEY;TYPE={kind};ENCODING=b:{base64}")
}

/// The vCard of the stored card after a save through the contact editor:
/// each `KEY` line with a type goes, and `lines` come in their place.
fn editor_save(fixture: &Fixture, id: &Id, lines: &[String]) -> String {
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap();
    let mut kept: Vec<&str> = loaded
        .vcard
        .split("\r\n")
        .filter(|line| {
            !(line.starts_with("KEY") && (line.contains("TYPE=X509") || line.contains("TYPE=PGP")))
        })
        .filter(|line| !line.is_empty() && *line != "END:VCARD")
        .collect();
    kept.extend(lines.iter().map(String::as_str));
    kept.push("END:VCARD");
    kept.join("\r\n") + "\r\n"
}

fn save(fixture: &Fixture, id: &Id, vcard: &str) {
    fixture
        .sync()
        .save_contact(vcard, Some(id.as_str()))
        .unwrap();
}

/// The stored `cryptoKeys` as JSON, or `null`.
fn stored_keys(fixture: &Fixture, id: &Id) -> Value {
    serde_json::to_value(fixture.card(id).crypto_keys).unwrap()
}

/// A contact with a preferred X.509 certificate and a labelled PGP key.
fn contact_with_two_keys(fixture: &Fixture) -> Id {
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"cryptoKeys": {
            "cert": {
                "@type": "CryptoKey",
                "uri": format!("data:application/pkix-cert;base64,{X509_A}"),
                "pref": 1,
            },
            "pgp": {
                "@type": "CryptoKey",
                "uri": format!("data:application/pgp-keys;base64,{PGP_A}"),
                "pref": 2,
                "label": "work key",
            },
        }}),
    );
    id
}

#[test]
fn a_certificate_added_to_an_existing_contact_is_sent() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");

    let vcard = editor_save(&fixture, &id, &[editor_line("PGP", PGP_A)]);
    save(&fixture, &id, &vcard);

    let keys = fixture
        .card(&id)
        .crypto_keys
        .expect("the added key is stored");
    let uris: Vec<&str> = keys.values().map(|key| key.uri.as_str()).collect();
    assert_eq!(uris, [format!("data:application/pgp-keys;base64,{PGP_A}")]);
}

#[test]
fn a_certificate_added_next_to_others_is_sent_and_the_others_stay() {
    let fixture = Fixture::start();
    let id = contact_with_two_keys(&fixture);
    let before = stored_keys(&fixture, &id);

    let vcard = editor_save(
        &fixture,
        &id,
        &[
            editor_line("X509", X509_A),
            editor_line("PGP", PGP_A),
            editor_line("PGP", PGP_B),
        ],
    );
    save(&fixture, &id, &vcard);

    let after = stored_keys(&fixture, &id);
    assert_eq!(after["cert"], before["cert"]);
    assert_eq!(after["pgp"], before["pgp"], "key, pref and label stay");
    let added: Vec<&Value> = after
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| *key != "cert" && *key != "pgp")
        .map(|(_, entry)| &entry["uri"])
        .collect();
    assert_eq!(
        added,
        [&json!(format!("data:application/pgp-keys;base64,{PGP_B}"))]
    );
}

#[test]
fn a_certificate_removed_from_an_existing_contact_is_removed_on_the_server() {
    let fixture = Fixture::start();
    let id = contact_with_two_keys(&fixture);
    let before = stored_keys(&fixture, &id);

    let vcard = editor_save(&fixture, &id, &[editor_line("PGP", PGP_A)]);
    save(&fixture, &id, &vcard);

    assert_eq!(stored_keys(&fixture, &id), json!({"pgp": before["pgp"]}));
}

#[test]
fn removing_the_last_certificate_removes_the_keys() {
    let fixture = Fixture::start();
    let id = contact_with_two_keys(&fixture);

    let vcard = editor_save(&fixture, &id, &[]);
    save(&fixture, &id, &vcard);

    assert_eq!(stored_keys(&fixture, &id), Value::Null);
}

#[test]
fn a_replaced_certificate_takes_the_place_of_the_old_one() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    // The editor's read-back names its keyless line `k1` too.
    fixture.patch(
        &id,
        json!({"cryptoKeys": {"k1": {
            "@type": "CryptoKey",
            "uri": format!("data:application/pgp-keys;base64,{PGP_A}"),
            "label": "old key",
        }}}),
    );

    let vcard = editor_save(&fixture, &id, &[editor_line("PGP", PGP_B)]);
    save(&fixture, &id, &vcard);

    let keys = stored_keys(&fixture, &id);
    let entries: Vec<&Value> = keys.as_object().unwrap().values().collect();
    assert_eq!(entries.len(), 1, "{keys}");
    assert_eq!(
        entries[0]["uri"],
        json!(format!("data:application/pgp-keys;base64,{PGP_B}"))
    );
    assert_eq!(entries[0].get("label"), None, "the old key's label goes");
}

#[test]
fn a_save_through_the_editor_keeps_unchanged_certificates_as_they_are() {
    let fixture = Fixture::start();
    let id = contact_with_two_keys(&fixture);
    let before = stored_keys(&fixture, &id);

    // The editor writes X.509 first, with no key, no `PREF` and no label.
    let vcard = editor_save(
        &fixture,
        &id,
        &[editor_line("X509", X509_A), editor_line("PGP", PGP_A)],
    );
    let vcard = vcard.replace("FN:Vera Oldenburg", "FN:Vera Oldenburg-Lenz");
    save(&fixture, &id, &vcard);

    assert_eq!(stored_keys(&fixture, &id), before);
    assert_eq!(
        fixture.card(&id).name.and_then(|name| name.full).as_deref(),
        Some("Vera Oldenburg-Lenz")
    );
}

#[test]
fn a_key_at_a_remote_address_stays_when_a_certificate_is_added() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"cryptoKeys": {"remote": {
            "@type": "CryptoKey",
            "uri": "https://keys.example.com/vera.asc",
        }}}),
    );
    let before = stored_keys(&fixture, &id);

    // The editor keeps a `KEY` line with no type as it is.
    let vcard = editor_save(&fixture, &id, &[editor_line("PGP", PGP_A)]);
    assert!(
        vcard.contains("https://keys.example.com/vera.asc"),
        "{vcard}"
    );
    save(&fixture, &id, &vcard);

    let after = stored_keys(&fixture, &id);
    assert_eq!(after["remote"], before["remote"]);
    assert_eq!(after.as_object().unwrap().len(), 2, "{after}");
}

#[test]
fn a_key_the_vcard_cannot_show_stays_when_the_last_certificate_goes() {
    let fixture = Fixture::start();
    let id = contact_with_two_keys(&fixture);
    fixture.patch(
        &id,
        json!({"cryptoKeys/blob": {"@type": "CryptoKey", "uri": "", "blobId": "B1"}}),
    );
    let hidden = stored_keys(&fixture, &id)["blob"].clone();

    let vcard = editor_save(&fixture, &id, &[]);
    save(&fixture, &id, &vcard);

    assert_eq!(stored_keys(&fixture, &id), json!({"blob": hidden}));
}
