// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verification of publication readiness documentation and examples for `jmap-proto`.

use std::fs;
use std::path::Path;

#[test]
fn readme_exists_and_contains_required_sections() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let readme_path = Path::new(manifest_dir).join("README.md");
    let content = fs::read_to_string(&readme_path)
        .expect("README.md must exist in crate root for publication readiness");

    assert!(
        content.contains("# jmap-proto"),
        "README must identify the crate"
    );
    assert!(
        content.contains("## What you can use it for"),
        "README must say what the crate is for"
    );
    assert!(
        content.contains("## Feature flags"),
        "README must document feature flags"
    );
    assert!(
        content.contains("## Minimum Supported Rust Version") || content.contains("## MSRV"),
        "README must document MSRV"
    );
    assert!(
        content.contains("## License"),
        "README must document licensing"
    );
    assert!(
        content.contains("## Scope") || content.contains("Scope statement"),
        "README must document scope statement ('do whatever Stalwart does')"
    );
    assert!(
        content.contains("What is not implemented") || content.contains("what is not implemented"),
        "README must document what is not implemented"
    );
    assert!(
        content.contains("## Stability"),
        "README must state the semver policy for draft-backed types"
    );
}
