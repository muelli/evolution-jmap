// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A SIP address (`X-SIP`) and a Twitter handle (`X-TWITTER`) that the user
//! adds, edits or removes in the Evolution contact editor reach the server as
//! `onlineServices` entries (RFC 9553 §2.3.2). A SIP address goes as a `sip:` URI.

mod common;

use common::Fixture;
use serde_json::json;

#[test]
fn a_new_contact_with_a_sip_address_and_a_twitter_handle_keeps_both() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Vera Oldenburg\r\nN:Oldenburg;Vera;;;\r\n\
                 X-SIP;TYPE=WORK:vera@example.com\r\n\
                 X-TWITTER;TYPE=HOME:@vera_tw\r\n\
                 END:VCARD\r\n";
    let saved = sync.save_contact(vcard, None).unwrap();

    let services = fixture
        .card(&saved.uid.as_str().into())
        .online_services
        .expect("onlineServices");
    let mut stated: Vec<_> = services
        .values()
        .map(|entry| (entry.service.clone(), entry.user.clone(), entry.uri.clone()))
        .collect();
    stated.sort();
    assert_eq!(
        stated,
        vec![
            (
                Some("SIP".into()),
                None,
                Some("sip:vera@example.com".into())
            ),
            (Some("Twitter".into()), Some("@vera_tw".into()), None),
        ]
    );
}

#[test]
fn editing_a_sip_address_and_a_twitter_handle_updates_both() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"onlineServices": {
            "s_sip": {"service": "SIP", "uri": "sip:vera@example.com", "label": "desk"},
            "s_tw": {"service": "Twitter", "user": "vera_tw"},
        }}),
    );
    let sync = fixture.sync();

    let vcard = sync.load_contact(id.as_str()).unwrap().vcard;
    assert!(vcard.contains("X-SIP;X-JMAP-KEY=s_sip;"), "{vcard}");
    assert!(vcard.contains("X-TWITTER;X-JMAP-KEY=s_tw;"), "{vcard}");
    let edited = vcard
        .replace(":vera@example.com\r\n", ":vera@sip.example.org\r\n")
        .replace(":vera_tw\r\n", ":vera_oldenburg\r\n");
    sync.save_contact(&edited, Some(id.as_str())).unwrap();

    let services = fixture.card(&id).online_services.expect("onlineServices");
    assert_eq!(
        services["s_sip"].uri.as_deref(),
        Some("sip:vera@sip.example.org")
    );
    assert_eq!(services["s_sip"].label.as_deref(), Some("desk"));
    assert_eq!(services["s_tw"].user.as_deref(), Some("vera_oldenburg"));
}

#[test]
fn adding_and_removing_sip_and_twitter_in_evolution_reaches_the_server() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"onlineServices": {"s_tw": {"service": "Twitter", "user": "vera_tw"}}}),
    );
    let sync = fixture.sync();

    let vcard = sync.load_contact(id.as_str()).unwrap().vcard;
    let edited = vcard
        .replace("X-TWITTER;X-JMAP-KEY=s_tw;TYPE=HOME:vera_tw\r\n", "")
        .replace(
            "END:VCARD",
            "X-SIP;TYPE=HOME:sip:vera@example.com\r\nEND:VCARD",
        );
    assert_ne!(edited, vcard);
    sync.save_contact(&edited, Some(id.as_str())).unwrap();

    let services = fixture.card(&id).online_services.expect("onlineServices");
    let entries: Vec<_> = services.values().collect();
    assert_eq!(entries.len(), 1, "{services:?}");
    assert_eq!(entries[0].service.as_deref(), Some("SIP"));
    assert_eq!(entries[0].uri.as_deref(), Some("sip:vera@example.com"));
}
