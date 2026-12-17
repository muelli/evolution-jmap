// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trace coverage for the vCard/`ContactCard` conversion boundary:
//! `BookSync` logged no trace line with the vCard text EDS gives and gets,
//! or the `ContactCard` it maps to, so `trace` could not help debug a
//! mapping problem.

mod common;

use common::Fixture;
use jmap_tracing_capture::capture;
use tracing::Level;

const NEW_CONTACT: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
UID:pas-id-68A2F1C400000000\r\n\
FN:Vera Oldenburg\r\n\
N:Oldenburg;Vera;;;\r\n\
EMAIL;TYPE=WORK:vera@example.com\r\n\
END:VCARD\r\n";

fn trace_field<'a>(captured: &'a [(Level, String, String)], name: &str) -> Vec<&'a str> {
    captured
        .iter()
        .filter(|(level, n, _)| *level == Level::TRACE && n == name)
        .map(|(_, _, v)| v.as_str())
        .collect()
}

#[test]
fn saving_a_contact_traces_the_vcard_text_eds_gives() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_contact(NEW_CONTACT, None).unwrap());

    let vcard = trace_field(&captured, "vcard");
    assert!(
        vcard
            .iter()
            .any(|v| v.contains("UID:pas-id-68A2F1C400000000")),
        "expected a TRACE vcard field with the text EDS sent, got {captured:?}"
    );
}

#[test]
fn saving_a_contact_traces_the_contactcard_it_maps_to() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_contact(NEW_CONTACT, None).unwrap());

    let card = trace_field(&captured, "card");
    assert!(
        card.iter().any(|v| v.contains("Vera Oldenburg")),
        "expected a TRACE card field with the parsed ContactCard, got {captured:?}"
    );
}

#[test]
fn saving_a_contact_traces_the_vcard_text_eds_gets_back() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| sync.save_contact(NEW_CONTACT, None).unwrap());

    let vcard = trace_field(&captured, "vcard");
    assert!(
        vcard.iter().any(|v| v.contains("FN:Vera Oldenburg")),
        "expected a TRACE vcard field with the text EDS gets back, got {captured:?}"
    );
}

#[test]
fn loading_a_contact_traces_its_uid_and_the_vcard_text_eds_gets() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let (saved, _) = capture(|| sync.save_contact(NEW_CONTACT, None).unwrap());

    let (_, captured) = capture(|| sync.load_contact(&saved.uid).unwrap());

    assert!(
        trace_field(&captured, "uid").contains(&saved.uid.as_str()),
        "expected a TRACE uid field for the load, got {captured:?}"
    );
    let vcard = trace_field(&captured, "vcard");
    assert!(
        vcard.iter().any(|v| v.contains("FN:Vera Oldenburg")),
        "expected a TRACE vcard field with the loaded text, got {captured:?}"
    );
}
