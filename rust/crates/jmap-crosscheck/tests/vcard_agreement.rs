// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Compares the values our vCard mapping and `vcard-rs` give for each fixture.
//!
//! The comparison ignores map keys, `@type`, `vCardParams` and the order of
//! name components. The producer chooses the map keys in JSContact.
//! A difference that the RFCs allow, or a `vcard-rs` defect, is a row in the
//! cross-check audit, not a failure here.

use std::{collections::BTreeSet, fs, path::PathBuf};

use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../jmap-vcard/tests/fixtures")
}

/// Each fixture's name, vCard text and the two JSContact outputs.
fn fixtures() -> Vec<(String, String, Value, Value)> {
    let mut all = Vec::new();
    for entry in fs::read_dir(fixtures_dir()).expect("the fixtures directory exists") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("vcf") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = fs::read_to_string(&path).expect("a fixture file reads as UTF-8");
        let ours = jmap_crosscheck::our_jscontact(&text)
            .unwrap_or_else(|err| panic!("our mapping rejects fixture {name}: {err}"));
        let theirs = jmap_crosscheck::their_jscontact(&text)
            .unwrap_or_else(|err| panic!("vcard-rs rejects fixture {name}: {err}"));
        all.push((name, text, ours, theirs));
    }
    assert!(!all.is_empty(), "the fixtures directory has no .vcf file");
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Removes `@type` and `vCardParams` at every level.
fn strip(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| *key != "@type" && *key != "vCardParams")
                .map(|(key, item)| (key.clone(), strip(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(strip).collect()),
        other => other.clone(),
    }
}

/// The values of a JSContact map property, with the keys removed.
fn values(card: &Value, property: &str, pick: fn(&Value) -> Value) -> BTreeSet<String> {
    card.get(property)
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|map| map.values())
        .map(|item| pick(&strip(item)).to_string())
        .collect()
}

/// The name components as a set. The order differs, see the audit row.
fn name_components(card: &Value) -> BTreeSet<String> {
    card.pointer("/name/components")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|component| strip(component).to_string())
        .collect()
}

/// A title with the default kind `title` made explicit.
fn title(value: &Value) -> Value {
    let mut title = value.clone();
    if let Some(map) = title.as_object_mut() {
        map.entry("kind").or_insert_with(|| "title".into());
    }
    title
}

fn whole(value: &Value) -> Value {
    value.clone()
}

fn field(name: &'static str) -> impl Fn(&Value) -> Value {
    move |value| value.get(name).cloned().unwrap_or(Value::Null)
}

/// Asserts one comparison and names the fixture and property on failure.
fn agree<T: PartialEq + std::fmt::Debug>(fixture: &str, what: &str, ours: T, theirs: T) {
    assert_eq!(
        ours, theirs,
        "{fixture}: our mapping and vcard-rs disagree on {what}"
    );
}

#[test]
fn both_oracles_agree_on_names_organizations_titles_and_keywords_in_every_fixture() {
    for (name, _, ours, theirs) in fixtures() {
        agree(
            &name,
            "the full name",
            ours.pointer("/name/full"),
            theirs.pointer("/name/full"),
        );
        agree(
            &name,
            "the name components",
            name_components(&ours),
            name_components(&theirs),
        );
        for property in ["organizations", "nicknames"] {
            agree(
                &name,
                property,
                values(&ours, property, whole),
                values(&theirs, property, whole),
            );
        }
        agree(
            &name,
            "titles",
            values(&ours, "titles", title),
            values(&theirs, "titles", title),
        );
        agree(
            &name,
            "keywords",
            ours.get("keywords"),
            theirs.get("keywords"),
        );
    }
}

/// RFC 9555 converts vCard 4.0 (RFC 6350). Older versions are out of its scope.
#[test]
fn both_oracles_agree_on_contact_values_in_every_vcard_4_fixture() {
    let mut checked = 0;
    for (name, text, ours, theirs) in fixtures() {
        if !text.lines().any(|line| line.trim_end() == "VERSION:4.0") {
            continue;
        }
        let address = field("address");
        let number = field("number");
        let components = field("components");
        let note = field("note");
        let uri = field("uri");
        let compared: [(&str, &dyn Fn(&Value) -> Value); 7] = [
            ("emails", &address),
            ("phones", &number),
            ("addresses", &components),
            ("notes", &note),
            ("anniversaries", &whole),
            ("media", &uri),
            ("links", &uri),
        ];
        for (property, pick) in compared {
            let collect = |card: &Value| -> BTreeSet<String> {
                card.get(property)
                    .and_then(Value::as_object)
                    .into_iter()
                    .flat_map(|map| map.values())
                    .map(|item| pick(&strip(item)).to_string())
                    .collect()
            };
            agree(&name, property, collect(&ours), collect(&theirs));
        }
        checked += 1;
    }
    assert!(checked > 0, "no vCard 4.0 fixture to compare");
}
