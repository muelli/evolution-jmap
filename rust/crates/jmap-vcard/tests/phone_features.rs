// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Round-trip and precedence tests for all RFC 9553 §2.3.3 phone features and
//! Evolution's specialized `TEL` slots.

use std::collections::BTreeMap;

use jmap_proto::contacts::{ContactCard, ContactPhone};
use jmap_vcard::{card_to_vcard, maps_phone_feature, states_phone_feature, vcard_to_card};
use serde_json::json;

fn tel_line<'a>(vcard: &'a str, key: &str) -> &'a str {
    let prefix = format!("TEL;X-JMAP-KEY={key}");
    vcard
        .lines()
        .find(|line| line.starts_with(&prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?} in:\n{vcard}"))
}

fn single_phone_card(
    contexts: Option<serde_json::Value>,
    features: serde_json::Value,
) -> ContactCard {
    let mut phone = ContactPhone::new("+49 30 5550100");
    phone.contexts = contexts;
    phone.features = Some(features);

    let mut card = ContactCard::default();
    card.phones = Some(BTreeMap::from([("p1".to_owned(), phone)]));
    card
}

#[test]
fn maps_phone_feature_covers_rfc9553_standard_and_eds_vendor_features() {
    for feature in [
        "mobile",
        "pager",
        "fax",
        "textphone",
        "evolution-jmap.org:car",
        "evolution-jmap.org:isdn",
        "evolution-jmap.org:callback",
        "evolution-jmap.org:company",
        "evolution-jmap.org:radio",
        "evolution-jmap.org:telex",
        "evolution-jmap.org:assistant",
        "voice",
        "video",
        "text",
        "main-number",
    ] {
        assert!(
            maps_phone_feature(feature),
            "expected maps_phone_feature({feature:?}) to be true"
        );
    }

    for unmapped in [
        "cell",
        "car",
        "isdn",
        "callback",
        "company",
        "radio",
        "telex",
        "assistant",
        "modem",
        "bbs",
        "main",
        "primary",
        "work",
        "home",
        "",
    ] {
        assert!(
            !maps_phone_feature(unmapped),
            "expected maps_phone_feature({unmapped:?}) to be false"
        );
    }
}

#[test]
fn eds_specialized_phone_types_round_trip_in_both_quoted_and_short_forms() {
    let cases = [
        (
            "p_tty_eds",
            "TYPE=\"X-EVOLUTION-TTYTDD\"",
            "textphone",
            "X-EVOLUTION-TTYTDD",
        ),
        (
            "p_tty_short",
            "TYPE=TTYTDD",
            "textphone",
            "X-EVOLUTION-TTYTDD",
        ),
        (
            "p_tty_v4",
            "TYPE=TEXTPHONE",
            "textphone",
            "X-EVOLUTION-TTYTDD",
        ),
        ("p_car", "TYPE=CAR", "evolution-jmap.org:car", "CAR"),
        ("p_isdn", "TYPE=ISDN", "evolution-jmap.org:isdn", "ISDN"),
        (
            "p_cb_eds",
            "TYPE=\"X-EVOLUTION-CALLBACK\"",
            "evolution-jmap.org:callback",
            "X-EVOLUTION-CALLBACK",
        ),
        (
            "p_cb_short",
            "TYPE=CALLBACK",
            "evolution-jmap.org:callback",
            "X-EVOLUTION-CALLBACK",
        ),
        (
            "p_co_eds",
            "TYPE=\"X-EVOLUTION-COMPANY\"",
            "evolution-jmap.org:company",
            "X-EVOLUTION-COMPANY",
        ),
        (
            "p_co_short",
            "TYPE=COMPANY",
            "evolution-jmap.org:company",
            "X-EVOLUTION-COMPANY",
        ),
        (
            "p_rad_eds",
            "TYPE=\"X-EVOLUTION-RADIO\"",
            "evolution-jmap.org:radio",
            "X-EVOLUTION-RADIO",
        ),
        (
            "p_rad_short",
            "TYPE=RADIO",
            "evolution-jmap.org:radio",
            "X-EVOLUTION-RADIO",
        ),
        (
            "p_tlx_eds",
            "TYPE=\"X-EVOLUTION-TELEX\"",
            "evolution-jmap.org:telex",
            "X-EVOLUTION-TELEX",
        ),
        (
            "p_tlx_short",
            "TYPE=TELEX",
            "evolution-jmap.org:telex",
            "X-EVOLUTION-TELEX",
        ),
        (
            "p_ast_eds",
            "TYPE=\"X-EVOLUTION-ASSISTANT\"",
            "evolution-jmap.org:assistant",
            "X-EVOLUTION-ASSISTANT",
        ),
        (
            "p_ast_short",
            "TYPE=ASSISTANT",
            "evolution-jmap.org:assistant",
            "X-EVOLUTION-ASSISTANT",
        ),
    ];

    let mut vcard = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Specialized Phones\r\n");
    for (idx, (key, param, _, _)) in cases.iter().enumerate() {
        vcard.push_str(&format!(
            "TEL;X-JMAP-KEY={key};{param}:+1-555-01{:02}\r\n",
            idx + 1
        ));
    }
    vcard.push_str("END:VCARD\r\n");

    let card = vcard_to_card(&vcard).expect("parse specialized phones");
    let phones = card.phones.as_ref().expect("phones");
    for (key, _, expected_feature, _) in cases {
        assert_eq!(
            phones[key].features,
            Some(json!({ expected_feature: true })),
            "wrong feature for {key}"
        );
    }

    let emitted = card_to_vcard(&card);
    for (idx, (key, _, _, expected_type)) in cases.iter().enumerate() {
        assert_eq!(
            tel_line(&emitted, key),
            format!(
                "TEL;X-JMAP-KEY={key};TYPE={expected_type}:+1-555-01{:02}",
                idx + 1
            ),
            "wrong emitted line for {key}"
        );
    }

    // Fixed-point stability after one pass.
    let reparsed = vcard_to_card(&emitted).expect("reparse");
    assert_eq!(card, reparsed);
    assert_eq!(emitted, card_to_vcard(&reparsed));
}

#[test]
fn rfc9553_text_and_main_number_and_primary_round_trip() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:RFC 9553 Phone Features\r\n",
        "TEL;X-JMAP-KEY=p_text;TYPE=text:+49 170 111111\r\n",
        "TEL;X-JMAP-KEY=p_main;TYPE=main-number:+49 30 222222\r\n",
        "TEL;X-JMAP-KEY=p_primary;TYPE=PRIMARY:+49 30 333333\r\n",
        "TEL;X-JMAP-KEY=p_pref;TYPE=PREF:+49 30 444444\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(vcard).expect("parse vCard 4.0 phone features");
    let phones = card.phones.as_ref().expect("phones");

    assert_eq!(phones["p_text"].features, Some(json!({"text": true})));
    assert_eq!(
        phones["p_main"].features,
        Some(json!({"main-number": true}))
    );
    assert_eq!(
        phones["p_primary"].features,
        Some(json!({"main-number": true}))
    );
    // TYPE=PREF remains preference rank (Evolution Primary Phone), not main-number.
    assert_eq!(phones["p_pref"].pref, Some(1));
    assert_eq!(phones["p_pref"].features, None);

    let emitted = card_to_vcard(&card);
    assert_eq!(
        tel_line(&emitted, "p_text"),
        "TEL;X-JMAP-KEY=p_text;TYPE=TEXT:+49 170 111111"
    );
    assert_eq!(
        tel_line(&emitted, "p_main"),
        "TEL;X-JMAP-KEY=p_main;TYPE=MAIN-NUMBER:+49 30 222222"
    );
    assert_eq!(
        tel_line(&emitted, "p_primary"),
        "TEL;X-JMAP-KEY=p_primary;TYPE=MAIN-NUMBER:+49 30 333333"
    );
    assert_eq!(
        tel_line(&emitted, "p_pref"),
        "TEL;X-JMAP-KEY=p_pref;TYPE=PREF:+49 30 444444"
    );

    let reparsed = vcard_to_card(&emitted).expect("reparse");
    assert_eq!(card, reparsed);
}

#[test]
fn feature_slot_precedence_prefers_eds_slots_over_voice_and_voice_over_text_and_main_number() {
    // Specialized EDS slots beat generic VOICE so Evolution shows them in their own slot.
    for (feature, expected_type) in [
        ("textphone", "X-EVOLUTION-TTYTDD"),
        ("evolution-jmap.org:car", "CAR"),
        ("evolution-jmap.org:isdn", "ISDN"),
        ("evolution-jmap.org:callback", "X-EVOLUTION-CALLBACK"),
        ("evolution-jmap.org:company", "X-EVOLUTION-COMPANY"),
        ("evolution-jmap.org:radio", "X-EVOLUTION-RADIO"),
        ("evolution-jmap.org:telex", "X-EVOLUTION-TELEX"),
        ("evolution-jmap.org:assistant", "X-EVOLUTION-ASSISTANT"),
    ] {
        let features = json!({ feature: true, "voice": true });
        let vcard = card_to_vcard(&single_phone_card(None, features.clone()));
        assert_eq!(
            tel_line(&vcard, "p1"),
            format!("TEL;X-JMAP-KEY=p1;TYPE={expected_type}:+49 30 5550100")
        );
        assert!(states_phone_feature(Some(&features), feature));
        assert!(!states_phone_feature(Some(&features), "voice"));
    }

    // VOICE beats VIDEO, TEXT, and MAIN-NUMBER so Business/Home/Other Phone keeps its slot
    // while states_phone_feature keeps the secondary feature safe on save.
    for secondary in ["video", "text", "main-number"] {
        let features = json!({ "voice": true, secondary: true });
        let vcard = card_to_vcard(&single_phone_card(
            Some(json!({"work": true})),
            features.clone(),
        ));
        assert_eq!(
            tel_line(&vcard, "p1"),
            "TEL;X-JMAP-KEY=p1;TYPE=WORK,VOICE:+49 30 5550100"
        );
        assert!(states_phone_feature(Some(&features), "voice"));
        assert!(!states_phone_feature(Some(&features), secondary));
    }

    // CELL beats TEXT (the common smartphone voice+mobile+text combination).
    let mobile_text = json!({"mobile": true, "voice": true, "text": true});
    let vcard = card_to_vcard(&single_phone_card(None, mobile_text.clone()));
    assert_eq!(
        tel_line(&vcard, "p1"),
        "TEL;X-JMAP-KEY=p1;TYPE=CELL:+49 30 5550100"
    );
    assert!(states_phone_feature(Some(&mobile_text), "mobile"));
    assert!(!states_phone_feature(Some(&mobile_text), "voice"));
    assert!(!states_phone_feature(Some(&mobile_text), "text"));
}

#[test]
fn specialized_phone_types_preserve_context_and_pref_and_ignore_unknown_tokens() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Context And Pref\r\n",
        "TEL;X-JMAP-KEY=p1;TYPE=WORK,CAR,PREF,MODEM:+49 30 1001\r\n",
        "TEL;X-JMAP-KEY=p2;TYPE=HOME,X-EVOLUTION-TTYTDD,BBS:+49 30 1002\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(vcard).expect("parse");
    let phones = card.phones.as_ref().expect("phones");

    assert_eq!(phones["p1"].contexts, Some(json!({"work": true})));
    assert_eq!(
        phones["p1"].features,
        Some(json!({"evolution-jmap.org:car": true}))
    );
    assert_eq!(phones["p1"].pref, Some(1));

    assert_eq!(phones["p2"].contexts, Some(json!({"private": true})));
    assert_eq!(phones["p2"].features, Some(json!({"textphone": true})));
    assert_eq!(phones["p2"].pref, None);

    let emitted = card_to_vcard(&card);
    assert_eq!(
        tel_line(&emitted, "p1"),
        "TEL;X-JMAP-KEY=p1;TYPE=WORK,CAR,PREF:+49 30 1001"
    );
    assert_eq!(
        tel_line(&emitted, "p2"),
        "TEL;X-JMAP-KEY=p2;TYPE=HOME,X-EVOLUTION-TTYTDD:+49 30 1002"
    );
}
