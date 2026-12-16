// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for vCard 4.0 `ADR` parameters `CC` (`countryCode`), `GEO`
//! (`coordinates`), and `TZ` (`timeZone`).

use jmap_vcard::{card_to_vcard, states_address, vcard_to_card};

fn unfolded(vcard: &str) -> String {
    vcard.replace("\r\n ", "").replace("\r\n\t", "")
}

#[test]
fn adr_cc_geo_tz_parameters_import_and_normalize_cleanly() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Ada Lovelace\r\n",
        "ADR;TYPE=home;CC=de;GEO=\"GEO:52.5170,13.3889,34.5;crs=wgs84;u=15\";TZ=\"Europe/Berlin\":;;Unter den Linden 1;Berlin;;10117;Germany\r\n",
        "ADR;TYPE=work;CC=AR;GEO=\"geo:-34.6037,-58.3816\";TZ=America/Argentina/Buenos_Aires:;;Av. de Mayo 525;Buenos Aires;;C1084AAA;Argentina\r\n",
        "ADR;CC=US;GEO=\"geo:37.7749,-122.4194,-10.5\";TZ=Etc/GMT+8:;;1 Market St;San Francisco;CA;94105;USA\r\n",
        "ADR;CC=GB;TZ=UTC:;;10 Downing St;London;;SW1A 2AA;UK\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse vCard 4.0 ADR parameters");
    let addresses = card.addresses.as_ref().expect("addresses map");
    assert_eq!(addresses.len(), 4);

    let berlin = addresses.get("a1").expect("first address");
    assert_eq!(berlin.country_code.as_deref(), Some("DE"));
    assert_eq!(
        berlin.coordinates.as_deref(),
        Some("geo:52.5170,13.3889,34.5;crs=wgs84;u=15")
    );
    assert_eq!(berlin.time_zone.as_deref(), Some("Europe/Berlin"));
    assert!(states_address(berlin));

    let buenos_aires = addresses.get("a2").expect("second address");
    assert_eq!(buenos_aires.country_code.as_deref(), Some("AR"));
    assert_eq!(
        buenos_aires.coordinates.as_deref(),
        Some("geo:-34.6037,-58.3816")
    );
    assert_eq!(
        buenos_aires.time_zone.as_deref(),
        Some("America/Argentina/Buenos_Aires")
    );

    let sf = addresses.get("a3").expect("third address");
    assert_eq!(sf.country_code.as_deref(), Some("US"));
    assert_eq!(
        sf.coordinates.as_deref(),
        Some("geo:37.7749,-122.4194,-10.5")
    );
    assert_eq!(sf.time_zone.as_deref(), Some("Etc/GMT+8"));

    let london = addresses.get("a4").expect("fourth address");
    assert_eq!(london.country_code.as_deref(), Some("GB"));
    assert_eq!(london.coordinates, None);
    assert_eq!(london.time_zone.as_deref(), Some("UTC"));

    // vCard 3.0 export for EDS omits vCard 4.0 CC, GEO, and TZ parameters.
    let emitted = unfolded(&card_to_vcard(&card));
    assert!(!emitted.contains("CC="), "emitted must omit CC: {emitted}");
    assert!(
        !emitted.contains("GEO="),
        "emitted must omit GEO: {emitted}"
    );
    assert!(!emitted.contains("TZ="), "emitted must omit TZ: {emitted}");
    assert!(
        emitted.contains("ADR;X-JMAP-KEY=a1;TYPE=HOME:;;Unter den Linden 1;Berlin;;10117;Germany")
    );
}

#[test]
fn invalid_adr_cc_geo_tz_parameters_are_dropped_without_losing_address() {
    let cases = [
        // Invalid CC values
        "ADR;CC=:;;Street 1;City;;10000;Country",
        "ADR;CC=D:;;Street 1;City;;10000;Country",
        "ADR;CC=DEU:;;Street 1;City;;10000;Country",
        "ADR;CC=Germany:;;Street 1;City;;10000;Country",
        "ADR;CC=12:;;Street 1;City;;10000;Country",
        // Invalid GEO values
        "ADR;GEO=\"https://example.test/map\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:90.1,8.5\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:-91,8.5\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,180.1\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,-181\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,8.5,10,20\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:1e1,8.5\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:+47.3,8.5\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,8.5;\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,8.5;;u=10\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,8.5;u=\":;;Street 1;City;;10000;Country",
        "ADR;GEO=\"geo:47.3,8.5; u=10\":;;Street 1;City;;10000;Country",
        // Invalid TZ values (offsets, URIs, display names, malformed paths)
        "ADR;TZ=-0500:;;Street 1;City;;10000;Country",
        "ADR;TZ=+0200:;;Street 1;City;;10000;Country",
        "ADR;TZ=\"-05:00\":;;Street 1;City;;10000;Country",
        "ADR;TZ=Z:;;Street 1;City;;10000;Country",
        "ADR;TZ=\"https://example.test/tz/berlin\":;;Street 1;City;;10000;Country",
        "ADR;TZ=\"Eastern Standard Time\":;;Street 1;City;;10000;Country",
        "ADR;TZ=\"/Europe/Berlin\":;;Street 1;City;;10000;Country",
        "ADR;TZ=\"Europe//Berlin\":;;Street 1;City;;10000;Country",
        "ADR;TZ=\"Europe/Berlin/\":;;Street 1;City;;10000;Country",
        "ADR;TZ=\"Europe/123\":;;Street 1;City;;10000;Country",
    ];

    for adr in cases {
        let source = format!("BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Probe\r\n{adr}\r\nEND:VCARD\r\n");
        let card = vcard_to_card(&source).expect("parse invalid param probe");
        let addresses = card
            .addresses
            .as_ref()
            .expect("ADR components still mapped");
        let entry = addresses.get("a1").expect("a1 address");
        assert_eq!(
            entry.country_code, None,
            "unexpected country_code for {adr}"
        );
        assert_eq!(entry.coordinates, None, "unexpected coordinates for {adr}");
        assert_eq!(entry.time_zone, None, "unexpected time_zone for {adr}");
        assert!(
            entry.components.is_some(),
            "ADR components must survive invalid param on {adr}"
        );
    }
}

#[test]
fn metadata_only_adr_imports_as_unstated_and_merges_label() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Metadata Only\r\n",
        "ADR;TYPE=home;CC=CH;GEO=\"geo:47.3769,8.5417\";TZ=Europe/Zurich:;;;;;;\r\n",
        "ADR;TYPE=work;CC=DE;TZ=Europe/Berlin:;;;;;;\r\n",
        "LABEL;TYPE=work:Unter den Linden 1\\nBerlin\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse metadata-only ADR");
    let addresses = card.addresses.as_ref().expect("addresses map");
    assert_eq!(addresses.len(), 2);

    let home = addresses.get("a1").expect("home metadata-only address");
    assert_eq!(home.components, None);
    assert_eq!(home.full, None);
    assert_eq!(home.country_code.as_deref(), Some("CH"));
    assert_eq!(home.coordinates.as_deref(), Some("geo:47.3769,8.5417"));
    assert_eq!(home.time_zone.as_deref(), Some("Europe/Zurich"));
    assert!(
        !states_address(home),
        "metadata-only address stays unstated for EDS"
    );

    let work = addresses.get("a2").expect("work address with label");
    assert_eq!(work.components, None);
    assert_eq!(work.full.as_deref(), Some("Unter den Linden 1\nBerlin"));
    assert_eq!(work.country_code.as_deref(), Some("DE"));
    assert_eq!(work.time_zone.as_deref(), Some("Europe/Berlin"));
    assert!(states_address(work));

    let emitted = unfolded(&card_to_vcard(&card));
    assert!(
        !emitted.contains("ADR;"),
        "no empty ADR lines should be emitted: {emitted}"
    );
    assert!(emitted.contains("LABEL;X-JMAP-KEY=a2;TYPE=WORK:"));
}

#[test]
fn card_level_geo_and_tz_lines_do_not_attach_to_adr() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Card Level Geo TZ\r\n",
        "ADR;TYPE=work:;;1 Infinite Loop;Cupertino;CA;95014;USA\r\n",
        "GEO:geo:37.3317,-122.0307\r\n",
        "TZ:America/Los_Angeles\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse card-level GEO/TZ");
    let addr = card
        .addresses
        .as_ref()
        .and_then(|a| a.get("a1"))
        .expect("a1 address");
    assert_eq!(addr.country_code, None);
    assert_eq!(addr.coordinates, None);
    assert_eq!(addr.time_zone, None);
}
