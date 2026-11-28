// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The declared minimum Evolution and EDS version in every build file.
//!
//! Ubuntu 26.04 ships Evolution and EDS 3.56. It is the oldest supported
//! platform, so each build file must ask for at least 3.56.

use std::fs;
use std::path::PathBuf;

/// The oldest supported Evolution and EDS release, as major.minor.
const FLOOR: &str = "3.56";

fn read(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let path = root.join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// Returns the text between `prefix` and the next `terminator` on the line with `prefix`.
fn value_after<'a>(text: &'a str, prefix: &str, terminator: char) -> &'a str {
    let start = text
        .find(prefix)
        .unwrap_or_else(|| panic!("no `{prefix}` found"))
        + prefix.len();
    let rest = &text[start..];
    &rest[..rest.find(terminator).unwrap_or(rest.len())]
}

fn major_minor(version: &str) -> String {
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}

#[test]
fn every_build_file_asks_for_the_ubuntu_2604_release() {
    let found = [
        (
            "eds-sys build.rs MIN_EDS",
            value_after(
                &read("rust/crates/eds-sys/build.rs"),
                "const MIN_EDS: &str = \"",
                '"',
            )
            .to_owned(),
        ),
        (
            "evo-sys build.rs MIN_EVO",
            value_after(
                &read("rust/crates/evo-sys/build.rs"),
                "const MIN_EVO: &str = \"",
                '"',
            )
            .to_owned(),
        ),
        (
            "example-module build.rs min_evo",
            value_after(
                &read("rust/crates/example-module/build.rs"),
                "let min_evo = \"",
                '"',
            )
            .to_owned(),
        ),
        (
            "CMakeLists.txt REQUIRE_EVOLUTION_VERSION",
            value_after(
                &read("CMakeLists.txt"),
                "set(REQUIRE_EVOLUTION_VERSION ",
                ')',
            )
            .to_owned(),
        ),
        (
            "debian/control evolution-data-server",
            value_after(&read("debian/control"), "evolution-data-server (>= ", ')').to_owned(),
        ),
        (
            "debian/control evolution",
            value_after(&read("debian/control"), "evolution (>= ", ')').to_owned(),
        ),
    ];
    let wrong: Vec<String> = found
        .iter()
        .filter(|(_, version)| major_minor(version) != FLOOR)
        .map(|(place, version)| format!("{place} = {version}"))
        .collect();
    assert!(
        wrong.is_empty(),
        "these minimums are not {FLOOR}: {}",
        wrong.join(", ")
    );
}
