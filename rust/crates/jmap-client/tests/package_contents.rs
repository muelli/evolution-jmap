// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Check the file set of the crates.io package of `jmap-blocking`.
//!
//! These checks read the workspace, so the package does not contain this file.

use std::fs;
use std::path::Path;
use std::process::Command;

/// Names of crates that are not on crates.io. Packaged code must not use them.
const UNPUBLISHED: &[&str] = &[
    "jmap_client",
    "evolution_jmap",
    "jmap_ical",
    "jmap_vcard",
    "jmap_tracing_capture",
];

fn packaged_files() -> Vec<String> {
    let output = Command::new(env!("CARGO"))
        .args([
            "package",
            "--list",
            "--offline",
            "--allow-dirty",
            "--manifest-path",
        ])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .output()
        .expect("run cargo package --list");
    assert!(
        output.status.success(),
        "cargo package --list failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("a UTF-8 file list")
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_package_contains_the_license_text() {
    let files = packaged_files();
    assert!(files.iter().any(|file| file == "LICENSE"), "{files:?}");
    let license = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("LICENSE"))
        .expect("read LICENSE");
    assert!(license.contains("GNU AFFERO GENERAL PUBLIC LICENSE"));
}

#[test]
fn the_package_has_no_internal_notes_fuzz_targets_or_probes() {
    let files = packaged_files();
    let internal: Vec<_> = files
        .iter()
        .filter(|file| {
            *file == "mutants-equivalent.md"
                || file.starts_with("fuzz/")
                || file.starts_with("examples/")
        })
        .collect();
    assert!(internal.is_empty(), "{internal:?}");
}

#[test]
fn packaged_code_and_readme_name_no_unpublished_crate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for file in packaged_files() {
        if !(file.ends_with(".rs") || file == "README.md") {
            continue;
        }
        let text = fs::read_to_string(root.join(&file)).expect("read a packaged file");
        for name in UNPUBLISHED {
            if text.contains(name) {
                offenders.push(format!("{file}: {name}"));
            }
        }
    }
    assert!(offenders.is_empty(), "{offenders:?}");
}

#[test]
fn the_changelog_has_an_entry_for_the_crate_version() {
    let changelog = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("CHANGELOG.md"))
        .expect("read CHANGELOG.md");
    let heading = format!("## [{}] - ", env!("CARGO_PKG_VERSION"));
    assert!(
        changelog.contains(&heading),
        "no {heading:?} in CHANGELOG.md"
    );
}
