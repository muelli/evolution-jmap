// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An Apple `X-ABLabel` reaches `label` on every RFC 9553 Resource type that
//! has one: `Calendar` (`CALURI`/`FBURL`), `SchedulingAddress` (`CALADRURI`),
//! and `OnlineService` (`IMPP` and EDS's slotted `X-` IM lines), not only on
//! `EmailAddress`, `Phone`, `Address`, and `Link`.

use jmap_vcard::vcard_to_card;

#[test]
fn a_custom_label_on_caluri_and_fburl_reaches_calendar_label() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Calendar Labels\r\n",
        "item1.CALURI:https://example.com/cal/team.ics\r\n",
        "item1.X-ABLabel:Team Calendar\r\n",
        "item2.FBURL:https://example.com/fb/team\r\n",
        "item2.X-ABLabel:_$!<Work>!$_\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse vCard");
    let calendars = card.calendars.expect("calendars");
    assert_eq!(calendars.len(), 2);

    let cal = calendars
        .values()
        .find(|c| c.uri == "https://example.com/cal/team.ics")
        .expect("CALURI entry");
    assert_eq!(cal.label.as_deref(), Some("Team Calendar"));

    let fb = calendars
        .values()
        .find(|c| c.uri == "https://example.com/fb/team")
        .expect("FBURL entry");
    assert_eq!(fb.label, None, "a recognized Apple type is not a label");
    assert_eq!(fb.contexts, Some(serde_json::json!({"work": true})));
}

#[test]
fn a_custom_label_on_caladruri_reaches_scheduling_address_label() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Scheduling Labels\r\n",
        "item1.CALADRURI:mailto:team-scheduling@example.com\r\n",
        "item1.X-ABLabel:Team Scheduling\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse vCard");
    let addresses = card.scheduling_addresses.expect("scheduling addresses");
    let entry = addresses.values().next().expect("one entry");
    assert_eq!(entry.label.as_deref(), Some("Team Scheduling"));
}

#[test]
fn a_custom_label_on_impp_reaches_online_service_label() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:IMPP Labels\r\n",
        "item1.IMPP:xmpp:pat@example.com\r\n",
        "item1.X-ABLabel:Gaming Account\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse vCard");
    let services = card.online_services.expect("online services");
    let entry = services.values().next().expect("one entry");
    assert_eq!(entry.label.as_deref(), Some("Gaming Account"));
}

#[test]
fn a_custom_label_on_a_slotted_x_property_reaches_online_service_label() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Slotted Labels\r\n",
        "item1.X-SKYPE:pat.example\r\n",
        "item1.X-ABLabel:Work Skype\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse vCard");
    let services = card.online_services.expect("online services");
    let entry = services.values().next().expect("one entry");
    assert_eq!(entry.label.as_deref(), Some("Work Skype"));
}
