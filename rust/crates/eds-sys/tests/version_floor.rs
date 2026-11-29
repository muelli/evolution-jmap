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

/// Returns every file under `dir` (recursive) whose extension is in `extensions`.
fn files_under(dir: &PathBuf, extensions: &[&str], out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()))
    {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            files_under(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| extensions.contains(&ext))
        {
            out.push(path);
        }
    }
}

/// Evolution 3.55 brought `EUIManager`. Every supported release has it, so no
/// source may keep a switch for the older `GtkUIManager` path.
#[test]
fn no_source_keeps_the_switch_for_evolution_before_3_55() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut files = Vec::new();
    files_under(&root.join("rust/crates"), &["rs", "h", "c"], &mut files);
    files_under(&root.join("src"), &["c", "h", "txt"], &mut files);
    files.push(root.join("CMakeLists.txt"));
    // This file names the switch to look for it.
    let this_file = PathBuf::from(file!());
    let switches = [
        concat!("evolution_eui", "_manager"),
        concat!("EVO_EUI", "_MANAGER"),
    ];
    let found: Vec<String> = files
        .iter()
        .filter(|path| !path.ends_with(&this_file))
        .filter(|path| {
            let text = fs::read_to_string(path).unwrap_or_default();
            switches.iter().any(|switch| text.contains(switch))
        })
        .map(|path| {
            path.strip_prefix(&root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect();
    assert!(
        found.is_empty(),
        "these files still switch on Evolution before 3.55: {}",
        found.join(", ")
    );
}

/// No script or build container under `ci/`, and not the shared CI image, may
/// use Ubuntu 24.04. Its EDS 3.52 is older than the floor, so the build does not
/// configure there.
/// The Dovecot test server holds no EDS, so this check does not read it.
#[test]
fn no_ci_container_builds_on_ubuntu_24_04() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut files = Vec::new();
    files_under(&root.join("ci"), &["sh", "py", "tsan"], &mut files);
    for name in [
        "Containerfile.ci",
        "ci/functional/Containerfile",
        "ci/gui-scenario/Containerfile",
    ] {
        files.push(root.join(name));
    }
    let old = concat!("ubuntu:24", ".04");
    let found: Vec<String> = files
        .iter()
        .filter(|path| fs::read_to_string(path).unwrap_or_default().contains(old))
        .map(|path| {
            path.strip_prefix(&root)
                .unwrap_or(path)
                .display()
                .to_string()
        })
        .collect();
    assert!(
        found.is_empty(),
        "these files still build on {old}: {}",
        found.join(", ")
    );
}
