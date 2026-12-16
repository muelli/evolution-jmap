// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Round-trip and import tests for vCard `KEY` and JSContact `cryptoKeys`
//! (RFC 9553 §2.6.1, RFC 9555 §2.12.1, and Evolution certificate fields).

use std::collections::BTreeMap;

use jmap_proto::contacts::{ContactCard, CryptoKey, crypto_key_kind};
use jmap_vcard::{card_to_vcard, same_crypto_key, states_crypto_key, vcard_to_card};
use serde_json::json;

/// Non-UTF-8 DER-like bytes (`0x30 0x82 0x01 0x0a 0x02 0x82 0x01 0x01`).
const DER_X509_B64: &str = "MIIBCgKCAQE=";

/// ASCII-armored PGP public key block (UTF-8 bytes with colons and newlines).
const PGP_BLOCK_B64: &str = "LS0tLS1CRUdJTiBQR1AgUFVCTElDIEtFWSBCTE9DSy0tLS0tClZlcnNpb246IEducVAKQ2VydDpBQkMKLS0tLS1FTkQgUEdQIFBVQkxJQyBLRVkgQkxPQ0stLS0tLQo=";

fn unfold(vcard: &str) -> String {
    let mut out = String::with_capacity(vcard.len());
    for line in vcard.split("\r\n") {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            out.push_str(rest);
        } else {
            if !out.is_empty() {
                out.push_str("\r\n");
            }
            out.push_str(line);
        }
    }
    out
}

fn key_lines(vcard: &str) -> Vec<String> {
    unfold(vcard)
        .lines()
        .filter(|line| line.starts_with("KEY;") || line.starts_with("KEY:"))
        .map(str::to_owned)
        .collect()
}

fn make_key(uri: impl Into<String>, media_type: Option<&str>) -> CryptoKey {
    let mut key = CryptoKey::default();
    key.uri = uri.into();
    key.media_type = media_type.map(str::to_owned);
    key
}

fn card_with_keys(keys: BTreeMap<String, CryptoKey>) -> ContactCard {
    let mut card = ContactCard::default();
    card.id = Some("C-CERT".into());
    card.crypto_keys = Some(keys);
    card
}

#[test]
fn maps_inline_x509_and_pgp_certificates_round_trip() {
    let mut keys = BTreeMap::new();
    keys.insert(
        "cert1".to_owned(),
        make_key(
            format!("data:application/x-x509-user-cert;base64,{DER_X509_B64}"),
            Some("application/x-x509-user-cert"),
        ),
    );
    keys.insert(
        "pgp1".to_owned(),
        make_key(
            format!("data:application/pgp-keys;base64,{PGP_BLOCK_B64}"),
            Some("application/pgp-keys"),
        ),
    );

    let card = card_with_keys(keys);
    let vcard = card_to_vcard(&card);
    let lines = key_lines(&vcard);
    assert_eq!(
        lines,
        vec![
            format!("KEY;X-JMAP-KEY=cert1;TYPE=X509;ENCODING=b:{DER_X509_B64}"),
            format!("KEY;X-JMAP-KEY=pgp1;TYPE=PGP;ENCODING=b:{PGP_BLOCK_B64}"),
        ]
    );

    let back = vcard_to_card(&vcard).expect("parse emitted vcard");
    let back_keys = back.crypto_keys.as_ref().expect("crypto_keys present");
    assert_eq!(back_keys.len(), 2);
    assert_eq!(
        back_keys["cert1"].media_type.as_deref(),
        Some("application/x-x509-user-cert")
    );
    assert_eq!(
        back_keys["cert1"].uri,
        format!("data:application/x-x509-user-cert;base64,{DER_X509_B64}")
    );
    assert_eq!(back_keys["cert1"].kind, None);
    assert_eq!(
        back_keys["pgp1"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(
        back_keys["pgp1"].uri,
        format!("data:application/pgp-keys;base64,{PGP_BLOCK_B64}")
    );
    assert_eq!(back_keys["pgp1"].kind, None);

    // Second round-trip reaches an exact fixed point.
    let vcard2 = card_to_vcard(&back);
    assert_eq!(vcard2, vcard);
    let back2 = vcard_to_card(&vcard2).expect("re-parse");
    assert_eq!(back2, back);
}

#[test]
fn inline_key_bytes_that_look_like_a_uri_stay_inline() {
    // Base64 of "https://example.com/not-a-uri" is "aHR0cHM6Ly9leGFtcGxlLmNvbS9ub3QtYS11cmk=".
    let b64 = "aHR0cHM6Ly9leGFtcGxlLmNvbS9ub3QtYS11cmk=";
    let mut keys = BTreeMap::new();
    keys.insert(
        "k1".to_owned(),
        make_key(
            format!("data:application/pgp-keys;base64,{b64}"),
            Some("application/pgp-keys"),
        ),
    );

    let vcard = card_to_vcard(&card_with_keys(keys));
    let back = vcard_to_card(&vcard).expect("parse");
    let parsed = &back.crypto_keys.expect("crypto_keys")["k1"];
    assert_eq!(
        parsed.uri,
        format!("data:application/pgp-keys;base64,{b64}")
    );
    assert_eq!(parsed.media_type.as_deref(), Some("application/pgp-keys"));
}

#[test]
fn maps_x509_and_pgp_mime_aliases_to_eds_types() {
    for (mime, expected_type) in [
        ("application/x-x509-user-cert", "X509"),
        ("application/x-x509-ca-cert", "X509"),
        ("application/x-x509-cert", "X509"),
        ("application/pkix-cert", "X509"),
        ("APPLICATION/PKIX-CERT; charset=binary", "X509"),
        ("application/pgp-keys", "PGP"),
        ("application/pgp", "PGP"),
    ] {
        let mut keys = BTreeMap::new();
        let mut key = make_key(format!("data:{mime};base64,{DER_X509_B64}"), None);
        key.kind = Some(crypto_key_kind::CERT.to_owned());
        keys.insert("k1".to_owned(), key);
        let vcard = card_to_vcard(&card_with_keys(keys));
        assert_eq!(
            key_lines(&vcard),
            vec![format!(
                "KEY;X-JMAP-KEY=k1;TYPE={expected_type};ENCODING=b:{DER_X509_B64}"
            )],
            "for media type {mime}"
        );
    }

    // Unknown or absent media type emits without TYPE so EDS does not misclassify it.
    for (uri, media_type) in [
        (
            format!("data:application/pkcs7-mime;base64,{DER_X509_B64}"),
            Some("application/pkcs7-mime"),
        ),
        (format!("data:;base64,{DER_X509_B64}"), None),
    ] {
        let mut keys = BTreeMap::new();
        keys.insert("k1".to_owned(), make_key(uri, media_type));
        let vcard = card_to_vcard(&card_with_keys(keys));
        assert_eq!(
            key_lines(&vcard),
            vec![format!("KEY;X-JMAP-KEY=k1;ENCODING=b:{DER_X509_B64}")]
        );
        let back = vcard_to_card(&vcard).expect("parse untyped inline key");
        let parsed = &back.crypto_keys.expect("crypto_keys")["k1"];
        assert_eq!(parsed.uri, format!("data:;base64,{DER_X509_B64}"));
        assert_eq!(parsed.media_type, None);
    }
}

#[test]
fn maps_remote_uris_and_rfc9553_examples() {
    // RFC 9553 §2.6.1 Figure 34 (external) and Figure 35 (embedded), plus openpgp4fpr and ldap.
    let card: ContactCard = serde_json::from_value(json!({
        "id": "C-RFC",
        "cryptoKeys": {
            "mykey1": {
                "uri": "https://www.example.com/keys/jdoe.cer",
                "mediaType": "application/pkix-cert"
            },
            "mykey2": {
                "uri": format!("data:application/pgp-keys;base64,{PGP_BLOCK_B64}")
            },
            "mykey3": {
                "uri": "openpgp4fpr:7F9470E6346C424D5B8B9E8A9B2F1D0E4C3B2A10"
            },
            "mykey4": {
                "uri": "ldap://ldap.example.com/cn=Alice?userCertificate;binary"
            }
        }
    }))
    .expect("deserialize ContactCard");

    let vcard = card_to_vcard(&card);
    // Remote URIs emit VALUE=uri without TYPE=X509/PGP so EDS does not parse URL bytes as DER/PGP.
    assert_eq!(
        key_lines(&vcard),
        vec![
            "KEY;X-JMAP-KEY=mykey1;VALUE=uri:https://www.example.com/keys/jdoe.cer".to_owned(),
            format!("KEY;X-JMAP-KEY=mykey2;TYPE=PGP;ENCODING=b:{PGP_BLOCK_B64}"),
            "KEY;X-JMAP-KEY=mykey3;VALUE=uri:openpgp4fpr:7F9470E6346C424D5B8B9E8A9B2F1D0E4C3B2A10"
                .to_owned(),
            "KEY;X-JMAP-KEY=mykey4;VALUE=uri:ldap://ldap.example.com/cn=Alice?userCertificate;binary"
                .to_owned(),
        ]
    );

    let back = vcard_to_card(&vcard).expect("parse emitted vcard");
    let keys = back.crypto_keys.expect("crypto_keys");
    assert_eq!(keys["mykey1"].uri, "https://www.example.com/keys/jdoe.cer");
    assert_eq!(
        keys["mykey2"].uri,
        format!("data:application/pgp-keys;base64,{PGP_BLOCK_B64}")
    );
    assert_eq!(
        keys["mykey2"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(
        keys["mykey3"].uri,
        "openpgp4fpr:7F9470E6346C424D5B8B9E8A9B2F1D0E4C3B2A10"
    );
    assert_eq!(
        keys["mykey4"].uri,
        "ldap://ldap.example.com/cn=Alice?userCertificate;binary"
    );
}

#[test]
fn imports_vcard21_vcard40_folded_and_evolution_keys() {
    let long_key = "k".repeat(70);
    let vcard = format!(
        concat!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\n",
            "FN:Import Certs\r\n",
            // Evolution style (no X-JMAP-KEY)
            "KEY;ENCODING=b;TYPE=X509:{der}\r\n",
            "KEY;ENCODING=b;TYPE=PGP:{pgp}\r\n",
            // vCard 2.1 bare type and ENCODING=BASE64
            "KEY;X509;ENCODING=BASE64:{der}\r\n",
            "KEY;PGP;ENCODING=BASE64:{pgp}\r\n",
            // vCard 4.0 data: URI (base64 and RFC 2397 non-base64) and MEDIATYPE remote URI
            "KEY:data:application/pgp-keys;base64,{pgp}\r\n",
            "KEY:data:application/pgp-keys,PGP%20TEXT\r\n",
            "KEY;MEDIATYPE=application/pgp-keys:https://keys.example.com/alice.asc\r\n",
            // Multi-token TYPE with WORK and PREF
            "KEY;TYPE=WORK,X509,PREF;ENCODING=b:{der}\r\n",
            // Folded header (long X-JMAP-KEY folded before ENCODING=b) with UTF-8 URI-like bytes
            "KEY;X-JMAP-KEY={long_key};\r\n TYPE=PGP;ENCODING=b:aHR0cHM6Ly9leGFtcGxlLmNvbQ==\r\n",
            "END:VCARD\r\n"
        ),
        der = DER_X509_B64,
        pgp = PGP_BLOCK_B64,
        long_key = long_key,
    );

    let card = vcard_to_card(&vcard).expect("parse multi-format keys");
    let keys = card.crypto_keys.expect("crypto_keys present");
    assert_eq!(keys.len(), 9);

    assert_eq!(
        keys["k1"].media_type.as_deref(),
        Some("application/x-x509-user-cert")
    );
    assert_eq!(
        keys["k1"].uri,
        format!("data:application/x-x509-user-cert;base64,{DER_X509_B64}")
    );
    assert_eq!(
        keys["k2"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(
        keys["k3"].media_type.as_deref(),
        Some("application/x-x509-user-cert")
    );
    assert_eq!(
        keys["k4"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(
        keys["k5"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(
        keys["k6"].uri,
        "data:application/pgp-keys;base64,UEdQIFRFWFQ="
    );
    assert_eq!(
        keys["k6"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(keys["k7"].uri, "https://keys.example.com/alice.asc");
    assert_eq!(
        keys["k7"].media_type.as_deref(),
        Some("application/pgp-keys")
    );
    assert_eq!(keys["k8"].pref, Some(1));
    assert_eq!(
        keys["k8"].media_type.as_deref(),
        Some("application/x-x509-user-cert")
    );
    assert_eq!(
        keys[&long_key].uri,
        "data:application/pgp-keys;base64,aHR0cHM6Ly9leGFtcGxlLmNvbQ=="
    );
}

#[test]
fn emits_crypto_keys_sorted_by_pref_then_key() {
    let mut keys = BTreeMap::new();
    let mut second = make_key(
        format!("data:application/x-x509-user-cert;base64,{DER_X509_B64}"),
        Some("application/x-x509-user-cert"),
    );
    second.pref = Some(2);
    keys.insert("a_second".to_owned(), second);

    let mut primary = make_key(
        format!("data:application/x-x509-user-cert;base64,{DER_X509_B64}"),
        Some("application/x-x509-user-cert"),
    );
    primary.pref = Some(1);
    keys.insert("z_primary".to_owned(), primary);

    let vcard = card_to_vcard(&card_with_keys(keys));
    let lines = key_lines(&vcard);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("X-JMAP-KEY=z_primary"), "{lines:?}");
    assert!(lines[1].contains("X-JMAP-KEY=a_second"), "{lines:?}");
}

#[test]
fn rejects_hostile_empty_and_malformed_crypto_keys() {
    let bad_lines = [
        "KEY:",
        "KEY;TYPE=X509;ENCODING=b:",
        "KEY;TYPE=X509;ENCODING=b:!!!not-valid-base64!!!",
        "KEY:bare-untyped-key-payload-string",
        "KEY;VALUE=uri:file:///etc/passwd",
        "KEY:file:///home/user/.gnupg/secring.gpg",
        "KEY;VALUE=uri:ftp://files.example.com/alice.asc",
        "KEY;VALUE=uri:javascript:alert(1)",
        "KEY;VALUE=uri:://empty-scheme.example/key.asc",
        "KEY:data:application/pgp-keys;base64,",
        "KEY:data:application/pgp-keys;base64,!!!invalid!!!",
        "KEY:data:no-comma-at-all",
    ];
    for bad in bad_lines {
        let vcard = format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Hostile\r\n{bad}\r\nEND:VCARD\r\n");
        let parsed = vcard_to_card(&vcard).expect("parse hostile vcard");
        assert!(
            parsed.crypto_keys.is_none(),
            "bad KEY line must be dropped: {bad} -> {:?}",
            parsed.crypto_keys
        );
    }

    // Outbound refusal via states_crypto_key and card_to_vcard.
    for bad_uri in [
        "",
        "file:///etc/passwd",
        "ftp://files.example.com/alice.asc",
        "javascript:alert(1)",
        "://empty-scheme.example/key.asc",
        "bare-untyped-string",
        "data:application/pgp-keys,plain-not-base64",
        "data:application/pgp-keys;base64,",
        "data:application/pgp-keys;base64,!!!invalid!!!",
        "data:no-comma",
        " https://example.com/leading-space.asc",
        "https://example.com/crlf\r\n.asc",
    ] {
        let key = make_key(bad_uri, None);
        assert!(
            !states_crypto_key(&key),
            "bad uri must not be stateable: {bad_uri:?}"
        );
        let mut keys = BTreeMap::new();
        keys.insert("bad".to_owned(), key);
        let vcard = card_to_vcard(&card_with_keys(keys));
        assert!(
            key_lines(&vcard).is_empty(),
            "bad uri must not emit KEY: {bad_uri:?} -> {vcard}"
        );
    }
}

#[test]
fn states_crypto_key_and_same_crypto_key_compare_rendered_forms() {
    let x509_pkix = make_key(
        format!("data:application/pkix-cert;base64,{DER_X509_B64}"),
        Some("application/pkix-cert"),
    );
    let x509_user_unpadded = make_key(
        format!(
            "data:application/x-x509-user-cert;base64,{}",
            DER_X509_B64.trim_end_matches('=')
        ),
        Some("application/x-x509-user-cert"),
    );
    let pgp = make_key(
        format!("data:application/pgp-keys;base64,{DER_X509_B64}"),
        Some("application/pgp-keys"),
    );
    let remote = make_key(
        "https://example.com/alice.cer",
        Some("application/pkix-cert"),
    );
    let remote_no_mt = make_key("https://example.com/alice.cer", None);
    let mut blob_only = make_key("", Some("application/pgp-keys"));
    blob_only.extra = BTreeMap::from([("blobId".to_owned(), json!("B1"))]);

    assert!(states_crypto_key(&x509_pkix));
    assert!(states_crypto_key(&x509_user_unpadded));
    assert!(states_crypto_key(&pgp));
    assert!(states_crypto_key(&remote));
    assert!(!states_crypto_key(&blob_only));

    assert!(same_crypto_key(&x509_pkix, &x509_user_unpadded));
    assert!(!same_crypto_key(&x509_pkix, &pgp));
    assert!(same_crypto_key(&remote, &remote_no_mt));
    assert!(!same_crypto_key(&x509_pkix, &remote));
    assert!(same_crypto_key(&blob_only, &blob_only));
    assert!(!same_crypto_key(&x509_pkix, &blob_only));
}
