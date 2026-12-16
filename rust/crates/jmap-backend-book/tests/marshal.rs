// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! C boundary tests for address book operations.
//!
//! Verifies list walking as `GSList` and freeing via EDS deallocators.

use std::collections::BTreeMap;
use std::ffi::CStr;

use eds_sys::{
    E_CONTACT_EMAIL_1, E_CONTACT_FULL_NAME, E_CONTACT_PGP_CERT, E_CONTACT_PHONE_ASSISTANT,
    E_CONTACT_PHONE_CALLBACK, E_CONTACT_PHONE_CAR, E_CONTACT_PHONE_COMPANY, E_CONTACT_PHONE_ISDN,
    E_CONTACT_PHONE_PRIMARY, E_CONTACT_PHONE_RADIO, E_CONTACT_PHONE_TELEX, E_CONTACT_PHONE_TTYTDD,
    E_CONTACT_UID, E_CONTACT_X509_CERT, EBookMetaBackendInfo, EContactCert,
    e_book_meta_backend_info_free, e_contact_cert_free, e_contact_get, e_contact_get_const,
    e_contact_set,
};
use glib_sys::{GSList, g_slist_free_full, g_slist_length, g_slist_nth_data};
use jmap_backend_book::marshal;
use jmap_book_sync::{ContactInfo, edit_base};
use jmap_proto::contacts::{ContactCard, ContactPhone, CryptoKey};
use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::json;

fn info(uid: &str, revision: &str, vcard: &str) -> ContactInfo {
    ContactInfo {
        uid: uid.to_owned(),
        revision: revision.to_owned(),
        vcard: vcard.to_owned(),
    }
}

/// Reads a `GSList` node as an `EBookMetaBackendInfo`, the way
/// `e_book_meta_backend_process_changes_sync` does.
unsafe fn nth_info(list: *mut GSList, n: u32) -> (String, String, String, Option<String>) {
    unsafe {
        let node = g_slist_nth_data(list, n).cast::<EBookMetaBackendInfo>();
        assert!(!node.is_null(), "no node {n}");
        let text = |p: *mut i8| CStr::from_ptr(p).to_string_lossy().into_owned();
        (
            text((*node).uid),
            text((*node).revision),
            text((*node).object),
            (!(*node).extra.is_null()).then(|| text((*node).extra)),
        )
    }
}

#[test]
fn an_info_list_carries_one_node_per_contact_in_order() {
    let infos = [
        info("K1", "r1", "BEGIN:VCARD\r\nEND:VCARD\r\n"),
        info("K2", "r2", "BEGIN:VCARD\r\nUID:K2\r\nEND:VCARD\r\n"),
    ];
    let list = marshal::info_list(&infos);

    unsafe {
        assert_eq!(g_slist_length(list), 2);
        assert_eq!(
            nth_info(list, 0),
            (
                "K1".to_owned(),
                "r1".to_owned(),
                // The object carries the stamp of its base; the extra does not.
                "BEGIN:VCARD\r\nX-JMAP-BASE:r1\r\nEND:VCARD\r\n".to_owned(),
                // EDS stores the extra as the base of a later edit.
                Some("BEGIN:VCARD\r\nEND:VCARD\r\n".to_owned())
            )
        );
        assert_eq!(nth_info(list, 1).0, "K2");
        g_slist_free_full(list, Some(e_book_meta_backend_info_free));
    }
}

#[test]
fn an_info_list_with_interior_nul_does_not_truncate_vcard_payload() {
    let vcard_with_nul = "BEGIN:VCARD\r\n\
                          VERSION:3.0\r\n\
                          FN:Alice\0Secret\r\n\
                          EMAIL:alice@example.com\r\n\
                          END:VCARD\r\n";
    let infos = [info("K1", "r1", vcard_with_nul)];
    let list = marshal::info_list(&infos);

    unsafe {
        let (_, _, object, extra) = nth_info(list, 0);
        assert!(
            object.contains("END:VCARD"),
            "object must not be truncated: {object}"
        );
        assert!(
            object.contains("Alice\u{fffd}Secret"),
            "object must contain replaced NUL: {object}"
        );
        let extra_str = extra.expect("extra must be present");
        assert!(
            extra_str.contains("END:VCARD"),
            "extra must not be truncated: {extra_str}"
        );
        assert!(
            extra_str.contains("Alice\u{fffd}Secret"),
            "extra must contain replaced NUL: {extra_str}"
        );
        g_slist_free_full(list, Some(e_book_meta_backend_info_free));
    }
}

/// A refresh keeps the cached versions after the new one, for an editor that is still open.
#[test]
fn keep_versions_adds_the_cached_extra_to_each_node_that_has_one() {
    let infos = [
        info("K1", "r1", "BEGIN:VCARD\r\nFN:new\r\nEND:VCARD\r\n"),
        info("K2", "r2", "BEGIN:VCARD\r\nUID:K2\r\nEND:VCARD\r\n"),
    ];
    let list = marshal::info_list(&infos);

    unsafe {
        marshal::keep_versions(list, |uid| {
            (CStr::from_ptr(uid).to_bytes() == b"K1")
                .then(|| "BEGIN:VCARD\r\nFN:old\r\nEND:VCARD\r\n".to_owned())
        });
        assert_eq!(
            edit_base::versions_of(&nth_info(list, 0).3.unwrap()),
            [
                "BEGIN:VCARD\r\nFN:new\r\nEND:VCARD\r\n",
                "BEGIN:VCARD\r\nFN:old\r\nEND:VCARD\r\n"
            ]
        );
        assert_eq!(
            nth_info(list, 1).3.as_deref(),
            Some("BEGIN:VCARD\r\nUID:K2\r\nEND:VCARD\r\n")
        );
        g_slist_free_full(list, Some(e_book_meta_backend_info_free));
    }
}

/// The infos whose server version is the newest cached one leave the list.
#[test]
fn drop_cached_removes_the_infos_the_cache_already_holds() {
    const OLD: &str = "BEGIN:VCARD\r\nFN:old\r\nEND:VCARD\r\n";
    const NEW: &str = "BEGIN:VCARD\r\nFN:new\r\nEND:VCARD\r\n";
    let infos = [
        info("D1", "r1", NEW),
        info("D2", "r2", NEW),
        info("D3", "r3", NEW),
        info("D4", "r4", NEW),
    ];
    let list = marshal::info_list(&infos);
    // D1: newest cached version. D2: the cache holds an older one. D3: the same
    // version only as an older one. D4: not cached.
    let cached_d2 = serde_json::json!([OLD]).to_string();
    let cached_d3 = serde_json::json!([OLD, NEW]).to_string();

    unsafe {
        let list = marshal::drop_cached(list, |uid| match CStr::from_ptr(uid).to_str().unwrap() {
            "D1" => Some(NEW.to_owned()),
            "D2" => Some(cached_d2.clone()),
            "D3" => Some(cached_d3.clone()),
            _ => None,
        });

        let uids: Vec<_> = (0..g_slist_length(list))
            .map(|n| nth_info(list, n).0)
            .collect();
        assert_eq!(uids, ["D2", "D3", "D4"]);
        assert!(marshal::drop_cached(std::ptr::null_mut(), |_| None).is_null());

        g_slist_free_full(list, Some(e_book_meta_backend_info_free));
    }
}

/// EDS reads "no objects" as a NULL list, not as an empty allocation.
#[test]
fn an_empty_info_list_is_null() {
    assert!(marshal::info_list(&[]).is_null());
    assert!(marshal::removed_info_list(&[]).is_null());
}

/// Removals are represented as `EBookMetaBackendInfo` nodes rather than bare strings.
#[test]
fn removals_are_infos_and_not_bare_strings() {
    let uids = ["K1".to_owned(), "K2".to_owned()];
    let list = marshal::removed_info_list(&uids);

    unsafe {
        assert_eq!(g_slist_length(list), 2);
        for (index, expected) in ["K1", "K2"].into_iter().enumerate() {
            let node = g_slist_nth_data(list, index as u32).cast::<EBookMetaBackendInfo>();
            assert!(!node.is_null(), "no node {index}");
            assert_eq!(CStr::from_ptr((*node).uid).to_str().unwrap(), expected);
            // The other three are nullable and unused for removals.
            assert!((*node).object.is_null(), "a removal described an object");
            assert!((*node).extra.is_null(), "a removal invented extra state");
        }
        g_slist_free_full(list, Some(e_book_meta_backend_info_free));
    }
}

/// `X-JMAP-KEY` parameters survive round-tripping through `EContact`.
#[test]
fn a_vcard_round_trips_through_econtact_keeping_its_jmap_parameters() {
    let vcard = "BEGIN:VCARD\r\n\
                 VERSION:3.0\r\n\
                 UID:K1\r\n\
                 FN:Vera Olden\r\n\
                 X-JMAP-UID:urn:uuid:1234\r\n\
                 EMAIL;TYPE=WORK;X-JMAP-KEY=e7:vera@example.com\r\n\
                 END:VCARD\r\n";

    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null());

    unsafe {
        let back = marshal::vcard_from_contact(contact).expect("rendered");
        assert!(back.contains("X-JMAP-KEY=e7"), "key lost: {back}");
        assert!(
            back.contains("X-JMAP-UID:urn:uuid:1234"),
            "uid lost: {back}"
        );
        assert!(back.contains("TYPE=WORK"), "type lost: {back}");

        let full_name = e_contact_get_const(contact, E_CONTACT_FULL_NAME).cast::<i8>();
        assert_eq!(CStr::from_ptr(full_name).to_str().unwrap(), "Vera Olden");
        let email = e_contact_get_const(contact, E_CONTACT_EMAIL_1).cast::<i8>();
        assert_eq!(CStr::from_ptr(email).to_str().unwrap(), "vera@example.com");
        let uid = e_contact_get_const(contact, E_CONTACT_UID).cast::<i8>();
        assert_eq!(CStr::from_ptr(uid).to_str().unwrap(), "K1");

        assert_eq!(marshal::contact_uid(contact).as_deref(), Some("K1"));
        marshal::contact_unref(contact);
    }
}

/// Verifies contact without a UID reports None.
#[test]
fn a_contact_without_a_uid_reports_none() {
    for vcard in [
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nobody\r\nEND:VCARD\r\n",
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:\r\nFN:Nobody\r\nEND:VCARD\r\n",
    ] {
        let contact = marshal::contact_from_vcard(vcard);
        unsafe {
            assert_eq!(marshal::contact_uid(contact), None, "for {vcard:?}");
            marshal::contact_unref(contact);
        }
    }
}

#[test]
fn a_malformed_vcard_is_refused_rather_than_yielding_an_empty_contact() {
    assert!(marshal::contact_from_vcard("not a vcard at all").is_null());
}

/// X.509 and PGP `cryptoKeys` emitted as `KEY` lines load into EDS certificate
/// fields without corrupting remote `VALUE=uri` keys, and round-trip back.
#[test]
fn eds_reads_and_preserves_x509_and_pgp_certificates() {
    let x509_bytes: &[u8] = &[0x30, 0x82, 0x01, 0x0a, 0x02, 0x82, 0x01, 0x01];
    let pgp_bytes: &[u8] =
        b"-----BEGIN PGP PUBLIC KEY BLOCK-----\nABC\n-----END PGP PUBLIC KEY BLOCK-----\n";

    let mut keys = BTreeMap::new();
    let mut cert = CryptoKey::default();
    cert.uri = "data:application/x-x509-user-cert;base64,MIIBCgKCAQE=".to_owned();
    cert.media_type = Some("application/x-x509-user-cert".to_owned());
    keys.insert("cert1".to_owned(), cert);

    let mut pgp = CryptoKey::default();
    pgp.uri = "data:application/pgp-keys;base64,LS0tLS1CRUdJTiBQR1AgUFVCTElDIEtFWSBCTE9DSy0tLS0tCkFCQwotLS0tLUVORCBQR1AgUFVCTElDIEtFWSBCTE9DSy0tLS0tCg==".to_owned();
    pgp.media_type = Some("application/pgp-keys".to_owned());
    keys.insert("pgp1".to_owned(), pgp);

    let mut remote = CryptoKey::default();
    remote.uri = "https://keys.example.com/alice.cer".to_owned();
    remote.media_type = Some("application/pkix-cert".to_owned());
    keys.insert("remote1".to_owned(), remote);

    let mut card = ContactCard::default();
    card.id = Some("K-CERT".into());
    card.crypto_keys = Some(keys);

    let vcard = card_to_vcard(&card);
    let contact = marshal::contact_from_vcard(&vcard);
    assert!(!contact.is_null());

    unsafe {
        let x509 = e_contact_get(contact, E_CONTACT_X509_CERT).cast::<EContactCert>();
        assert!(
            !x509.is_null(),
            "EDS did not expose E_CONTACT_X509_CERT from:\n{vcard}"
        );
        let got_x509 = std::slice::from_raw_parts((*x509).data.cast::<u8>(), (*x509).length);
        assert_eq!(got_x509, x509_bytes);
        e_contact_cert_free(x509);

        let pgp = e_contact_get(contact, E_CONTACT_PGP_CERT).cast::<EContactCert>();
        assert!(
            !pgp.is_null(),
            "EDS did not expose E_CONTACT_PGP_CERT from:\n{vcard}"
        );
        let got_pgp = std::slice::from_raw_parts((*pgp).data.cast::<u8>(), (*pgp).length);
        assert_eq!(got_pgp, pgp_bytes);
        e_contact_cert_free(pgp);

        let back_vcard = marshal::vcard_from_contact(contact).expect("render back");
        let parsed = vcard_to_card(&back_vcard).expect("re-parse EDS vcard");
        let parsed_keys = parsed.crypto_keys.expect("crypto_keys after EDS");
        assert_eq!(parsed_keys.len(), 3);
        assert_eq!(
            parsed_keys["cert1"].uri,
            "data:application/x-x509-user-cert;base64,MIIBCgKCAQE="
        );
        assert_eq!(
            parsed_keys["pgp1"].media_type.as_deref(),
            Some("application/pgp-keys")
        );
        assert_eq!(
            parsed_keys["remote1"].uri,
            "https://keys.example.com/alice.cer"
        );

        marshal::contact_unref(contact);
    }
}

/// Specialized phone features load into their dedicated EDS `E_CONTACT_PHONE_*`
/// slots and survive an EDS edit back through `vcard_to_card`.
#[test]
fn eds_reads_and_preserves_all_specialized_phone_slots() {
    let entries: &[(&str, &str, &str, u32)] = &[
        ("p_tty", "textphone", "+1-555-0201", E_CONTACT_PHONE_TTYTDD),
        (
            "p_car",
            "evolution-jmap.org:car",
            "+1-555-0202",
            E_CONTACT_PHONE_CAR,
        ),
        (
            "p_isdn",
            "evolution-jmap.org:isdn",
            "+1-555-0203",
            E_CONTACT_PHONE_ISDN,
        ),
        (
            "p_cb",
            "evolution-jmap.org:callback",
            "+1-555-0204",
            E_CONTACT_PHONE_CALLBACK,
        ),
        (
            "p_co",
            "evolution-jmap.org:company",
            "+1-555-0205",
            E_CONTACT_PHONE_COMPANY,
        ),
        (
            "p_rad",
            "evolution-jmap.org:radio",
            "+1-555-0206",
            E_CONTACT_PHONE_RADIO,
        ),
        (
            "p_tlx",
            "evolution-jmap.org:telex",
            "+1-555-0207",
            E_CONTACT_PHONE_TELEX,
        ),
        (
            "p_ast",
            "evolution-jmap.org:assistant",
            "+1-555-0208",
            E_CONTACT_PHONE_ASSISTANT,
        ),
    ];

    let mut phones = BTreeMap::new();
    for &(key, feature, number, _) in entries {
        phones.insert(
            key.to_owned(),
            ContactPhone::new(number).with_features(json!({ feature: true })),
        );
    }
    phones.insert(
        "p_pref".to_owned(),
        ContactPhone::new("+1-555-0200").with_pref(1),
    );

    let mut card = ContactCard::default();
    card.id = Some("K-PHONES".into());
    card.phones = Some(phones);

    let vcard = card_to_vcard(&card);
    let contact = marshal::contact_from_vcard(&vcard);
    assert!(!contact.is_null());

    unsafe {
        let primary = e_contact_get_const(contact, E_CONTACT_PHONE_PRIMARY);
        assert!(
            !primary.is_null(),
            "missing E_CONTACT_PHONE_PRIMARY:\n{vcard}"
        );
        assert_eq!(
            CStr::from_ptr(primary.cast()).to_str().unwrap(),
            "+1-555-0200"
        );

        for &(key, _, number, field) in entries {
            let value = e_contact_get_const(contact, field);
            assert!(
                !value.is_null(),
                "EDS did not populate slot for {key} from:\n{vcard}"
            );
            assert_eq!(CStr::from_ptr(value.cast()).to_str().unwrap(), number);
        }

        // Rewrite one specialized slot through EDS so EDS emits its quoted X-EVOLUTION-* form.
        e_contact_set(
            contact,
            E_CONTACT_PHONE_TTYTDD,
            c"+1-555-9201".as_ptr().cast(),
        );
        let back_vcard = marshal::vcard_from_contact(contact).expect("render back");
        let parsed = vcard_to_card(&back_vcard).expect("re-parse EDS vcard");
        let parsed_phones = parsed.phones.expect("phones after EDS");

        let tty_phone = parsed_phones
            .values()
            .find(|p| p.number == "+1-555-9201")
            .expect("edited TTY number");
        assert_eq!(tty_phone.features, Some(json!({"textphone": true})));

        for &(key, feature, number, _) in &entries[1..] {
            assert_eq!(
                parsed_phones[key].features,
                Some(json!({ feature: true })),
                "lost feature for {key} after EDS round-trip:\n{back_vcard}"
            );
            assert_eq!(parsed_phones[key].number, number);
        }

        marshal::contact_unref(contact);
    }
}

fn photo_card(lines: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:p1\r\nFN:Pat\r\n{lines}END:VCARD\r\n")
}

#[test]
fn only_an_unreadable_local_photo_or_logo_is_dropped() {
    let card = photo_card(
        "PHOTO;VALUE=uri:file:///no/such/photo.jpg\r\n\
         LOGO;VALUE=uri:https://example.com/logo.png\r\n\
         URL:file:///no/such/page.html\r\n\
         PHOTO:file:///no/such/plain.jpg\r\n",
    );

    let kept = marshal::without_unreadable_local_photos(&card, None).expect("one photo dropped");

    assert!(!kept.contains("photo.jpg"), "{kept}");
    assert!(kept.contains("https://example.com/logo.png"), "{kept}");
    assert!(kept.contains("page.html"), "{kept}");
    assert!(kept.contains("plain.jpg"), "{kept}");
    assert!(kept.contains("FN:Pat"), "{kept}");
    let directory = photo_card("PHOTO;VALUE=uri:file:///tmp\r\n");
    assert!(marshal::without_unreadable_local_photos(&directory, None).is_some());
}

#[test]
fn a_card_with_no_photo_or_a_cached_photo_is_left_as_it_is() {
    assert_eq!(
        marshal::without_unreadable_local_photos(&photo_card(""), None),
        None
    );
    let cached = photo_card("PHOTO;VALUE=uri:file:///cache/dir/PHOTO-x-0.png\r\n");
    assert_eq!(
        marshal::without_unreadable_local_photos(&cached, Some(std::path::Path::new("/cache/dir"))),
        None
    );
}

/// A new contact of EDS 3.60 is vCard 4.0, and its text has the vCard 4.0
/// forms of photo and IM lines. Older EDS writes vCard 3.0 forms. The mapping
/// reads both.
#[test]
fn a_new_contact_reaches_the_card_on_each_eds_version() {
    let png = b"\x89PNG\r\n\x1a\n";
    for inline in [false, true] {
        // SAFETY: each call gets a live contact or photo made in this block.
        let text = unsafe {
            let contact = eds_sys::e_contact_new();
            e_contact_set(contact, E_CONTACT_FULL_NAME, c"Nina New".as_ptr().cast());
            e_contact_set(
                contact,
                E_CONTACT_EMAIL_1,
                c"nina@example.com".as_ptr().cast(),
            );
            e_contact_set(
                contact,
                eds_sys::E_CONTACT_IM_JABBER_HOME_1,
                c"nina@jabber.example".as_ptr().cast(),
            );
            let photo = eds_sys::e_contact_photo_new();
            if inline {
                eds_sys::e_contact_photo_set_inlined(photo, png.as_ptr(), png.len() as _);
                eds_sys::e_contact_photo_set_mime_type(photo, c"image/png".as_ptr());
            } else {
                (*photo).type_ = eds_sys::E_CONTACT_PHOTO_TYPE_URI;
                eds_sys::e_contact_photo_set_uri(photo, c"https://example.com/nina.jpg".as_ptr());
            }
            e_contact_set(contact, eds_sys::E_CONTACT_PHOTO, photo.cast());
            eds_sys::e_contact_photo_free(photo);
            let text = marshal::vcard_from_contact(contact).expect("rendered");
            marshal::contact_unref(contact);
            text
        };
        let card = vcard_to_card(&text).expect("mapped");

        let full = card.name.as_ref().and_then(|name| name.full.as_deref());
        assert_eq!(full, Some("Nina New"), "{text}");
        let emails = card.emails.as_ref().expect("emails");
        assert!(
            emails.values().any(|e| e.address == "nina@example.com"),
            "{text}"
        );
        let services = card.online_services.as_ref().expect("services");
        assert!(
            services
                .values()
                .any(|s| s.service.as_deref() == Some("Jabber")
                    && s.user.as_deref() == Some("nina@jabber.example")),
            "{text}"
        );
        let photo = card
            .media
            .as_ref()
            .and_then(|media| media.values().find(|m| m.kind.as_deref() == Some("photo")))
            .and_then(|m| m.uri.clone())
            .unwrap_or_else(|| panic!("no photo in {text}"));
        if inline {
            assert_eq!(photo, "data:image/png;base64,iVBORw0KGgo=", "{text}");
        } else {
            assert_eq!(photo, "https://example.com/nina.jpg", "{text}");
        }
    }
}
