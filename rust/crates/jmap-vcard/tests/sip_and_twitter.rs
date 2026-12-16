// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Evolution contact editor has a "SIP Address" section (`X-SIP`) and a
//! Twitter entry in its instant messaging list (`X-TWITTER`). Both map to
//! JSContact `onlineServices` (RFC 9553 §2.3.2). A SIP address keeps its
//! `sip:` URI on the server. EDS shows the address without the scheme.

use jmap_proto::contacts::{ContactCard, OnlineService};
use jmap_vcard::{card_to_vcard, vcard_to_card};

fn read(lines: &str) -> ContactCard {
    let vcard =
        format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Vera\r\nN:;Vera;;;\r\n{lines}END:VCARD\r\n");
    vcard_to_card(&vcard).expect("parse")
}

fn only_service(card: &ContactCard) -> &OnlineService {
    let services = card.online_services.as_ref().expect("onlineServices");
    assert_eq!(services.len(), 1, "{services:?}");
    services.values().next().unwrap()
}

fn service(name: &str, user: Option<&str>, uri: Option<&str>) -> ContactCard {
    let mut entry = OnlineService::default();
    entry.service = Some(name.to_owned());
    entry.user = user.map(str::to_owned);
    entry.uri = uri.map(str::to_owned);
    let mut card = ContactCard::default();
    card.online_services = Some([("s1".to_owned(), entry)].into());
    card
}

#[test]
fn a_sip_address_from_evolution_reads_as_a_sip_uri() {
    let card = read("X-SIP;TYPE=WORK:vera@example.com\r\n");
    let sip = only_service(&card);
    assert_eq!(sip.service.as_deref(), Some("SIP"));
    assert_eq!(sip.uri.as_deref(), Some("sip:vera@example.com"));
    assert_eq!(sip.user, None);
}

#[test]
fn a_sip_address_typed_with_its_scheme_keeps_that_scheme() {
    for uri in ["sip:vera@example.com", "sips:vera@example.com"] {
        let card = read(&format!("X-SIP;TYPE=HOME:{uri}\r\n"));
        assert_eq!(only_service(&card).uri.as_deref(), Some(uri));
    }
}

#[test]
fn a_twitter_handle_from_evolution_reads_as_a_user() {
    let card = read("X-TWITTER;TYPE=HOME:@vera_tw\r\n");
    let twitter = only_service(&card);
    assert_eq!(twitter.service.as_deref(), Some("Twitter"));
    assert_eq!(twitter.user.as_deref(), Some("@vera_tw"));
    assert_eq!(twitter.uri, None);
}

#[test]
fn a_sip_uri_on_the_server_shows_in_the_sip_section() {
    for uri in ["sip:vera@example.com", "SIPS:vera@example.com"] {
        let vcard = card_to_vcard(&service("SIP", None, Some(uri)));
        assert!(
            vcard.contains("X-SIP;X-JMAP-KEY=s1;TYPE=HOME:vera@example.com\r\n"),
            "{vcard}"
        );
    }
}

#[test]
fn a_twitter_user_on_the_server_shows_in_the_im_list() {
    let vcard = card_to_vcard(&service("twitter", Some("vera_tw"), None));
    assert!(
        vcard.contains("X-TWITTER;X-JMAP-KEY=s1;TYPE=HOME:vera_tw\r\n"),
        "{vcard}"
    );
}

#[test]
fn a_twitter_profile_page_with_no_user_gets_no_line() {
    let vcard = card_to_vcard(&service(
        "Twitter",
        None,
        Some("https://twitter.com/vera_tw"),
    ));
    assert!(!vcard.contains("X-TWITTER"), "{vcard}");
}

#[test]
fn a_vcard_4_sip_impp_line_keeps_its_uri() {
    let card = read("IMPP:sip:vera@example.com\r\n");
    let sip = only_service(&card);
    assert_eq!(sip.service.as_deref(), Some("SIP"));
    assert_eq!(sip.uri.as_deref(), Some("sip:vera@example.com"));
    assert_eq!(sip.user, None);
}

#[test]
fn sip_and_twitter_reach_a_fixed_point() {
    let card = read("X-SIP;TYPE=WORK:sip:vera@example.com\r\nX-TWITTER;TYPE=HOME:vera_tw\r\n");
    let once = card_to_vcard(&card);
    let again = card_to_vcard(&vcard_to_card(&once).expect("parse"));
    assert_eq!(once, again);
    assert!(once.contains(":vera@example.com\r\n"), "{once}");
    assert!(once.contains(":vera_tw\r\n"), "{once}");
}
