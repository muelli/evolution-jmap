// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for vCard 4.0 `RELATED` URI keys and multi-valued `TYPE` parameters.

use jmap_vcard::{card_to_vcard, states_assistant, states_manager, states_spouse, vcard_to_card};
use serde_json::Value;

fn unfolded(vcard: &str) -> String {
    vcard.replace("\r\n ", "").replace("\r\n\t", "")
}

#[test]
fn related_uri_keys_import_and_stay_off_eds_export() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Ada Lovelace\r\n",
        "RELATED;TYPE=spouse:urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6\r\n",
        "RELATED;VALUE=uri;TYPE=partner:urn:uuid:11111111-2222-4333-8444-555555555555\r\n",
        "RELATED;VALUE=URI;TYPE=\"spouse,manager\":urn:uuid:12121212-3434-4567-89ab-cdef01234567\r\n",
        "RELATED;TYPE=\"co-worker,\r\n friend\":mailto:bob@example.com\r\n",
        "RELATED;TYPE=manager;TYPE=emergency:https://example.com/cards/carol.vcf\r\n",
        "RELATED:cid:part1@example.com\r\n",
        "RELATED;TYPE=spouse:urn:uuid:22222222-3333-4444-8555-666666666666\r\n",
        "RELATED;TYPE=co-worker:urn:uuid:22222222-3333-4444-8555-666666666666\r\n",
        "item1.RELATED:urn:uuid:33333333-4444-4555-8666-777777777777\r\n",
        "item1.X-ABLabel:_$!<Assistant>!$_\r\n",
        "RELATED;VALUE=text;TYPE=spouse:Jane Spouse\r\n",
        "RELATED;TYPE=\"manager,assistant\":Eve Dual\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse vCard 4.0 RELATED URIs");
    let related = card.related_to.as_ref().expect("relatedTo map");

    let urn_spouse = related
        .get("urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6")
        .expect("urn:uuid spouse");
    assert_eq!(
        urn_spouse.relation.as_ref().unwrap().get("spouse"),
        Some(&Value::Bool(true))
    );
    assert!(!states_spouse(
        "urn:uuid:f81d4fae-7dec-11d0-a765-00a0c91e6bf6",
        urn_spouse
    ));

    let urn_partner = related
        .get("urn:uuid:11111111-2222-4333-8444-555555555555")
        .expect("VALUE=uri partner");
    assert_eq!(
        urn_partner.relation.as_ref().unwrap().get("spouse"),
        Some(&Value::Bool(true))
    );

    let urn_mixed = related
        .get("urn:uuid:12121212-3434-4567-89ab-cdef01234567")
        .expect("VALUE=URI quoted mixed TYPE");
    let mixed_types = urn_mixed.relation.as_ref().unwrap();
    assert_eq!(mixed_types.get("spouse"), Some(&Value::Bool(true)));
    assert_eq!(mixed_types.get("manager"), Some(&Value::Bool(true)));
    assert_eq!(mixed_types.len(), 2);

    let mailto_bob = related
        .get("mailto:bob@example.com")
        .expect("mailto co-worker and friend");
    let bob_types = mailto_bob.relation.as_ref().unwrap();
    assert_eq!(bob_types.get("co-worker"), Some(&Value::Bool(true)));
    assert_eq!(bob_types.get("friend"), Some(&Value::Bool(true)));
    assert_eq!(bob_types.len(), 2);

    let https_carol = related
        .get("https://example.com/cards/carol.vcf")
        .expect("https manager and emergency");
    let carol_types = https_carol.relation.as_ref().unwrap();
    assert_eq!(carol_types.get("manager"), Some(&Value::Bool(true)));
    assert_eq!(carol_types.get("emergency"), Some(&Value::Bool(true)));
    assert_eq!(carol_types.len(), 2);
    assert!(!states_manager(
        "https://example.com/cards/carol.vcf",
        https_carol
    ));

    let cid_contact = related
        .get("cid:part1@example.com")
        .expect("untyped cid URI");
    assert_eq!(
        cid_contact.relation.as_ref().unwrap().get("contact"),
        Some(&Value::Bool(true))
    );

    let merged_urn = related
        .get("urn:uuid:22222222-3333-4444-8555-666666666666")
        .expect("merged duplicate URI lines");
    let merged_types = merged_urn.relation.as_ref().unwrap();
    assert_eq!(merged_types.get("spouse"), Some(&Value::Bool(true)));
    assert_eq!(merged_types.get("co-worker"), Some(&Value::Bool(true)));
    assert_eq!(merged_types.len(), 2);

    let labeled_urn = related
        .get("urn:uuid:33333333-4444-4555-8666-777777777777")
        .expect("group-labeled URI");
    assert_eq!(
        labeled_urn.relation.as_ref().unwrap().get("assistant"),
        Some(&Value::Bool(true))
    );
    assert!(!states_assistant(
        "urn:uuid:33333333-4444-4555-8666-777777777777",
        labeled_urn
    ));

    let jane = related.get("Jane Spouse").expect("VALUE=text spouse");
    assert_eq!(
        jane.relation.as_ref().unwrap().get("spouse"),
        Some(&Value::Bool(true))
    );
    assert!(states_spouse("Jane Spouse", jane));

    let eve = related.get("Eve Dual").expect("multi-TYPE plain name");
    let eve_types = eve.relation.as_ref().unwrap();
    assert_eq!(eve_types.get("manager"), Some(&Value::Bool(true)));
    assert_eq!(eve_types.get("assistant"), Some(&Value::Bool(true)));
    assert_eq!(eve_types.len(), 2);

    // vCard 3.0 export for EDS omits URI keys and emits only plain-name EDS slots.
    let export1 = unfolded(&card_to_vcard(&card));
    assert!(!export1.contains("urn:uuid:"), "{export1}");
    assert!(!export1.contains("mailto:bob@example.com"), "{export1}");
    assert!(!export1.contains("https://example.com"), "{export1}");
    assert!(!export1.contains("cid:part1@example.com"), "{export1}");
    assert!(
        export1.contains("X-EVOLUTION-SPOUSE:Jane Spouse\r\n"),
        "{export1}"
    );
    assert!(
        export1.contains("X-EVOLUTION-MANAGER:Eve Dual\r\n"),
        "{export1}"
    );
    assert!(
        export1.contains("X-EVOLUTION-ASSISTANT:Eve Dual\r\n"),
        "{export1}"
    );

    // EDS fixed-point invariant holds after normalization.
    let card2 = vcard_to_card(&export1).expect("parse export1");
    let export2 = card_to_vcard(&card2);
    let card3 = vcard_to_card(&export2).expect("parse export2");
    let export3 = card_to_vcard(&card3);
    assert_eq!(card2, card3);
    assert_eq!(export2, export3);
}

#[test]
fn invalid_related_uri_and_evolution_uri_lines_are_dropped() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Probe\r\n",
        "RELATED;TYPE=spouse:\r\n",
        "RELATED;TYPE=spouse:   \r\n",
        "RELATED;TYPE=spouse:urn:\r\n",
        "RELATED;TYPE=spouse:mailto:\r\n",
        "RELATED;TYPE=spouse:urn:uuid:abc def\r\n",
        "RELATED;TYPE=spouse: urn:uuid:leading\r\n",
        "RELATED;VALUE=uri;TYPE=spouse:Not A Uri\r\n",
        "RELATED;VALUE=integer;TYPE=spouse:42\r\n",
        "X-EVOLUTION-SPOUSE:urn:uuid:44444444-5555-4666-8777-888888888888\r\n",
        "X-EVOLUTION-MANAGER:mailto:boss@example.com\r\n",
        "X-EVOLUTION-ASSISTANT:https://example.com/assistant\r\n",
        "item2.X-ABRELATEDNAMES:urn:uuid:55555555-6666-4777-8888-999999999999\r\n",
        "item2.X-ABLabel:Spouse\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse invalid related probe");
    assert_eq!(card.related_to, None);
}

#[test]
fn related_type_pref_token_is_ignored_and_empty_type_defaults_to_contact() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Pref Probe\r\n",
        "RELATED;PREF=1;TYPE=spouse:urn:uuid:aaaa0000-0000-4000-8000-000000000001\r\n",
        "RELATED;TYPE=pref,friend:urn:uuid:aaaa0000-0000-4000-8000-000000000002\r\n",
        "RELATED;TYPE=:urn:uuid:aaaa0000-0000-4000-8000-000000000003\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse pref probe");
    let related = card.related_to.as_ref().expect("relatedTo map");

    let r1 = related["urn:uuid:aaaa0000-0000-4000-8000-000000000001"]
        .relation
        .as_ref()
        .unwrap();
    assert_eq!(r1.len(), 1);
    assert_eq!(r1.get("spouse"), Some(&Value::Bool(true)));

    let r2 = related["urn:uuid:aaaa0000-0000-4000-8000-000000000002"]
        .relation
        .as_ref()
        .unwrap();
    assert_eq!(r2.len(), 1);
    assert_eq!(r2.get("friend"), Some(&Value::Bool(true)));

    let r3 = related["urn:uuid:aaaa0000-0000-4000-8000-000000000003"]
        .relation
        .as_ref()
        .unwrap();
    assert_eq!(r3.len(), 1);
    assert_eq!(r3.get("contact"), Some(&Value::Bool(true)));
}
