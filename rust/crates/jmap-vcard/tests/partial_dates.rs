// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use jmap_vcard::{card_to_vcard, states_anniversary, vcard_to_card};
use serde_json::json;

#[test]
fn imports_yearless_month_day_in_extended_and_basic_forms_across_vcard_versions() {
    for version in ["3.0", "4.0"] {
        for (prop, value, expected_kind, expected_date) in [
            (
                "BDAY",
                "--05-20",
                "birth",
                json!({"@type": "PartialDate", "month": 5, "day": 20}),
            ),
            (
                "BDAY",
                "--0520",
                "birth",
                json!({"@type": "PartialDate", "month": 5, "day": 20}),
            ),
            (
                "BDAY",
                "--02-29",
                "birth",
                json!({"@type": "PartialDate", "month": 2, "day": 29}),
            ),
            (
                "BDAY",
                "--0229",
                "birth",
                json!({"@type": "PartialDate", "month": 2, "day": 29}),
            ),
            (
                "BDAY",
                "--05-20T14:30:00Z",
                "birth",
                json!({"@type": "PartialDate", "month": 5, "day": 20}),
            ),
            (
                "ANNIVERSARY",
                "--09-18",
                "wedding",
                json!({"@type": "PartialDate", "month": 9, "day": 18}),
            ),
            (
                "ANNIVERSARY",
                "--0918",
                "wedding",
                json!({"@type": "PartialDate", "month": 9, "day": 18}),
            ),
            (
                "X-EVOLUTION-ANNIVERSARY",
                "--11-03",
                "wedding",
                json!({"@type": "PartialDate", "month": 11, "day": 3}),
            ),
            (
                "DEATHDATE",
                "--01-15",
                "death",
                json!({"@type": "PartialDate", "month": 1, "day": 15}),
            ),
            (
                "DEATHDATE",
                "--0115",
                "death",
                json!({"@type": "PartialDate", "month": 1, "day": 15}),
            ),
        ] {
            let vcard = format!(
                "BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Test\r\n{prop}:{value}\r\nEND:VCARD\r\n"
            );
            let card = vcard_to_card(&vcard)
                .unwrap_or_else(|err| panic!("parse {version} {prop}:{value}: {err}"));
            let anniversaries = card
                .anniversaries
                .as_ref()
                .unwrap_or_else(|| panic!("missing anniversary for {version} {prop}:{value}"));
            assert_eq!(anniversaries.len(), 1, "{version} {prop}:{value}");
            let entry = anniversaries.values().next().unwrap();
            assert_eq!(entry.kind, expected_kind, "{version} {prop}:{value}");
            assert_eq!(entry.date, Some(expected_date), "{version} {prop}:{value}");
        }
    }
}

#[test]
fn imports_year_month_bare_year_bare_month_and_bare_day_partial_dates() {
    for version in ["3.0", "4.0"] {
        for (prop, value, expected_kind, expected_date) in [
            (
                "BDAY",
                "1984-05",
                "birth",
                json!({"@type": "PartialDate", "year": 1984, "month": 5}),
            ),
            (
                "BDAY",
                "1984",
                "birth",
                json!({"@type": "PartialDate", "year": 1984}),
            ),
            (
                "BDAY",
                "--05",
                "birth",
                json!({"@type": "PartialDate", "month": 5}),
            ),
            (
                "BDAY",
                "---20",
                "birth",
                json!({"@type": "PartialDate", "day": 20}),
            ),
            (
                "ANNIVERSARY",
                "2010-09",
                "wedding",
                json!({"@type": "PartialDate", "year": 2010, "month": 9}),
            ),
            (
                "ANNIVERSARY",
                "2010",
                "wedding",
                json!({"@type": "PartialDate", "year": 2010}),
            ),
            (
                "X-EVOLUTION-ANNIVERSARY",
                "1996-08",
                "wedding",
                json!({"@type": "PartialDate", "year": 1996, "month": 8}),
            ),
            (
                "DEATHDATE",
                "2020-01",
                "death",
                json!({"@type": "PartialDate", "year": 2020, "month": 1}),
            ),
            (
                "DEATHDATE",
                "2020",
                "death",
                json!({"@type": "PartialDate", "year": 2020}),
            ),
            (
                "BDAY;VALUE=date",
                "1984",
                "birth",
                json!({"@type": "PartialDate", "year": 1984}),
            ),
        ] {
            let vcard = format!(
                "BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Test\r\n{prop}:{value}\r\nEND:VCARD\r\n"
            );
            let card = vcard_to_card(&vcard)
                .unwrap_or_else(|err| panic!("parse {version} {prop}:{value}: {err}"));
            let anniversaries = card
                .anniversaries
                .as_ref()
                .unwrap_or_else(|| panic!("missing anniversary for {version} {prop}:{value}"));
            assert_eq!(anniversaries.len(), 1, "{version} {prop}:{value}");
            let entry = anniversaries.values().next().unwrap();
            assert_eq!(entry.kind, expected_kind, "{version} {prop}:{value}");
            assert_eq!(entry.date, Some(expected_date), "{version} {prop}:{value}");
        }
    }
}

#[test]
fn imports_apple_omit_year_and_grouped_x_abdate_partial_dates() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Apple Contact\r\n",
        "BDAY;X-APPLE-OMIT-YEAR=1604:1604-05-20\r\n",
        "item1.X-ABDATE;X-APPLE-OMIT-YEAR=1604:16040918\r\n",
        "item1.X-ABLabel:_$!<Anniversary>!$_\r\n",
        "item2.X-ABDATE:--11-03\r\n",
        "item2.X-ABLabel:death\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse Apple vCard");
    let anniversaries = card.anniversaries.expect("anniversaries");
    assert_eq!(anniversaries.len(), 3);

    let birth = anniversaries
        .values()
        .find(|a| a.kind == "birth")
        .expect("birth");
    assert_eq!(
        birth.date,
        Some(json!({"@type": "PartialDate", "month": 5, "day": 20}))
    );

    let wedding = anniversaries
        .values()
        .find(|a| a.kind == "wedding")
        .expect("wedding");
    assert_eq!(
        wedding.date,
        Some(json!({"@type": "PartialDate", "month": 9, "day": 18}))
    );

    let death = anniversaries
        .values()
        .find(|a| a.kind == "death")
        .expect("death");
    assert_eq!(
        death.date,
        Some(json!({"@type": "PartialDate", "month": 11, "day": 3}))
    );

    // When X-APPLE-OMIT-YEAR does not match the actual year, keep the year.
    let kept = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Kept Year\r\n",
        "BDAY;X-APPLE-OMIT-YEAR=1604:1984-05-20\r\n",
        "END:VCARD\r\n",
    );
    let kept_card = vcard_to_card(kept).expect("parse kept year");
    let kept_bday = kept_card
        .anniversaries
        .expect("anniversaries")
        .into_values()
        .next()
        .unwrap();
    assert_eq!(
        kept_bday.date,
        Some(json!({"@type": "PartialDate", "year": 1984, "month": 5, "day": 20}))
    );
}

#[test]
fn imports_deathdate_full_dates_and_timestamps_and_ignores_vendor_variants() {
    for version in ["3.0", "4.0"] {
        for line in [
            "DEATHDATE:2020-01-15",
            "DEATHDATE:20200115",
            "DEATHDATE;VALUE=date:2020-01-15",
            "DEATHDATE:2020-01-15T08:30:00Z",
            "DEATHDATE:20200115T083000Z",
            "DEATHDATE:2020-01-15T08:30:00+02:00",
            "DEATHDATE:2020-01-15T08:30:00-05:00",
            "DEATHDATE:20200115T083000+0200",
        ] {
            let vcard =
                format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Karl\r\n{line}\r\nEND:VCARD\r\n");
            let card = vcard_to_card(&vcard).unwrap_or_else(|e| panic!("{version} {line}: {e}"));
            let anniversaries = card
                .anniversaries
                .as_ref()
                .unwrap_or_else(|| panic!("missing deathdate for {version} {line}"));
            assert_eq!(anniversaries.len(), 1);
            let entry = anniversaries.values().next().unwrap();
            assert_eq!(entry.kind, "death");
            assert_eq!(
                entry.date,
                Some(json!({"@type": "PartialDate", "year": 2020, "month": 1, "day": 15}))
            );
        }
    }

    // Non-standard vendor variants remain ignored.
    let vendor_only = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Karl\r\n",
        "X-DEATHDATE:2020-01-15\r\n",
        "X-EVOLUTION-DEATH-DATE:2020-01-15\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vendor_only).expect("parse vendor");
    assert_eq!(card.anniversaries, None);
}

#[test]
fn rejects_value_text_invalid_partial_dates_and_spoofed_internal_params() {
    for version in ["3.0", "4.0"] {
        for line in [
            "BDAY;VALUE=text:1984",
            "BDAY;VALUE=text:--05-20",
            "BDAY;VALUE=text:circa 1800",
            "ANNIVERSARY;VALUE=text:2010-09",
            "DEATHDATE;VALUE=text:2020-01-15",
            "BDAY:198405",
            "BDAY:0000-05-20",
            "BDAY:0000",
            "BDAY:2020-00-15",
            "BDAY:2020-13-01",
            "BDAY:2020-05-32",
            "BDAY:--00-20",
            "BDAY:--13-20",
            "BDAY:--05-00",
            "BDAY:--05-32",
            "BDAY:--00",
            "BDAY:--13",
            "BDAY:---00",
            "BDAY:---32",
            "BDAY:1984Tomorrow",
            "BDAY;X-JMAP-DATE=--05-20:garbage",
            "BDAY;VALUE=text;X-JMAP-DATE=--05-20:1984",
        ] {
            let vcard =
                format!("BEGIN:VCARD\r\nVERSION:{version}\r\nFN:Bad\r\n{line}\r\nEND:VCARD\r\n");
            let card = vcard_to_card(&vcard).unwrap_or_else(|e| panic!("{version} {line}: {e}"));
            assert_eq!(
                card.anniversaries, None,
                "invalid or text date must not parse: {version} {line}"
            );
        }
    }
}

#[test]
fn partial_dates_and_deathdate_stay_hidden_from_eds_and_reach_fixpoint() {
    let vcard1 = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Ada Lovelace\r\n",
        "BDAY:--12-10\r\n",
        "ANNIVERSARY:1835-07\r\n",
        "DEATHDATE:1852-11-27\r\n",
        "END:VCARD\r\n",
    );
    let card1 = vcard_to_card(vcard1).expect("parse vcard1");
    let anniversaries = card1.anniversaries.as_ref().expect("anniversaries");
    assert_eq!(anniversaries.len(), 3);
    for entry in anniversaries.values() {
        assert!(
            !states_anniversary(entry),
            "partial dates and death must remain unstated for EDS 3.56: {entry:?}"
        );
    }

    // Output hides partial dates and DEATHDATE so EDS 3.56 cannot clamp them.
    let vcard2 = card_to_vcard(&card1);
    assert!(!vcard2.contains("BDAY"), "{vcard2}");
    assert!(!vcard2.contains("ANNIVERSARY"), "{vcard2}");
    assert!(!vcard2.contains("DEATHDATE"), "{vcard2}");

    // Fixed point holds from step 2 onward.
    let card2 = vcard_to_card(&vcard2).expect("parse vcard2");
    let vcard3 = card_to_vcard(&card2);
    let card3 = vcard_to_card(&vcard3).expect("parse vcard3");
    assert_eq!(vcard2, vcard3);
    assert_eq!(card2, card3);
}

#[test]
fn deduplicates_identical_partial_anniversaries_and_keeps_distinct_kinds() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Merge Check\r\n",
        "BDAY:--05-20\r\n",
        "ANNIVERSARY:--05-20\r\n",
        "X-EVOLUTION-ANNIVERSARY:--05-20\r\n",
        "DEATHDATE:--05-20\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse");
    let anniversaries = card.anniversaries.expect("anniversaries");
    assert_eq!(anniversaries.len(), 3);
    let kinds: Vec<&str> = anniversaries.values().map(|a| a.kind.as_str()).collect();
    assert!(kinds.contains(&"birth"));
    assert!(kinds.contains(&"wedding"));
    assert!(kinds.contains(&"death"));
}

/// A custom Apple `X-ABDATE` label (not `birth`, `death`, or `wedding`) has no
/// home on `Anniversary.kind` (RFC 9553 Section 2.8.1 allows only those three).
/// Keep the label text in a vendor property instead of sending the server an
/// invalid `kind`, which it would refuse or silently strip, losing the name.
#[test]
fn a_custom_x_abdate_label_keeps_its_text_off_kind() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:Custom Date\r\n",
        "item1.X-ABDATE:2024-05-01\r\n",
        "item1.X-ABLabel:First Date\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse Apple vCard");
    let anniversaries = card.anniversaries.expect("anniversaries");
    assert_eq!(anniversaries.len(), 1);
    let entry = anniversaries.values().next().unwrap();
    assert_eq!(entry.kind, "wedding", "kind must be a valid RFC 9553 token");
    assert_eq!(
        entry.extra.get("evolution-jmap.org:label"),
        Some(&json!("First Date")),
        "the label text must survive off kind"
    );
}

/// An `X-ABDATE` with no resolvable group label still becomes an anniversary
/// (a prior bug dropped the date whenever the label lookup failed) instead of
/// silently losing the date along with the name.
#[test]
fn an_x_abdate_with_no_group_label_still_keeps_its_date() {
    let vcard = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:3.0\r\n",
        "FN:No Label\r\n",
        "X-ABDATE:2024-05-01\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(vcard).expect("parse vCard");
    let anniversaries = card.anniversaries.expect("anniversaries");
    assert_eq!(anniversaries.len(), 1);
    let entry = anniversaries.values().next().unwrap();
    assert_eq!(entry.kind, "wedding");
    assert_eq!(
        entry.date,
        Some(json!({"@type": "PartialDate", "year": 2024, "month": 5, "day": 1}))
    );
}
