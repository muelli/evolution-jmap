// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feeds every checked-in vCard fixture through our mapping and through
//! `vcard-rs`, the independent oracle. Item 211(b): the harness, not the
//! triage; a fixture both sides can decode is a pass here even when the two
//! JSContact outputs differ, because telling an allowed difference from a
//! bug needs the RFC-backed row item 211(c) writes.

use std::{fs, path::PathBuf};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../jmap-vcard/tests/fixtures")
}

#[test]
fn both_oracles_decode_every_vcard_fixture() {
    let mut checked = 0;
    for entry in fs::read_dir(fixtures_dir()).expect("the fixtures directory exists") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("vcf") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");

        jmap_crosscheck::our_jscontact(&text)
            .unwrap_or_else(|err| panic!("our mapping rejects fixture {name}: {err}"));
        jmap_crosscheck::their_jscontact(&text)
            .unwrap_or_else(|err| panic!("vcard-rs rejects fixture {name}: {err}"));
        checked += 1;
    }
    assert!(
        checked > 0,
        "the fixtures directory has no .vcf file to check"
    );
}
