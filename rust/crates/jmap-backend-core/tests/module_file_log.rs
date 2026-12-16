// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A module whose file on disk changed writes one warning with its version.
//!
//! This is a separate test binary: the capture subscriber must be the first
//! global dispatcher.

use jmap_backend_core::module_file::{Change, Watch};
use jmap_backend_core::version::STRING;
use jmap_tracing_capture::{capture, has};
use tracing::Level;

#[test]
fn a_replaced_module_file_gives_one_warning_with_the_version() {
    let dir = std::env::temp_dir().join(format!("jmap-module-file-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("libjmap-test.so");
    std::fs::write(&path, b"old build").unwrap();
    let watch = Watch::record("jmap-test-module", &path).unwrap();

    let (before, captured) = capture(|| watch.check());
    assert_eq!(before, None);
    assert!(
        !captured.iter().any(|(level, _, _)| *level == Level::WARN),
        "a warning for a file that did not change: {captured:?}"
    );

    let new = dir.join("libjmap-test.so.dpkg-new");
    std::fs::write(&new, b"new build").unwrap();
    std::fs::rename(&new, &path).unwrap();
    let (after, captured) = capture(|| watch.check());
    assert_eq!(after, Some(Change::Replaced));

    assert!(
        has(&captured, Level::WARN, "version", STRING),
        "{captured:?}"
    );
    assert!(
        has(&captured, Level::WARN, "module", "jmap-test-module"),
        "{captured:?}"
    );
    assert!(
        has(&captured, Level::WARN, "path", &path.display().to_string()),
        "{captured:?}"
    );
    let process = std::env::current_exe().unwrap();
    let process = process.file_name().unwrap().to_string_lossy();
    let message = format!(
        "{STRING}: the file {} of jmap-test-module was replaced after {process} loaded it. \
         {process} runs the old file until it starts again",
        path.display()
    );
    assert!(
        has(&captured, Level::WARN, "message", &message),
        "{captured:?}"
    );
    let messages = captured
        .iter()
        .filter(|(level, name, _)| *level == Level::WARN && name == "message")
        .count();
    assert_eq!(
        messages, 1,
        "the first check that finds the change warns once: {captured:?}"
    );

    let (again, captured) = capture(|| watch.check());
    assert_eq!(again, Some(Change::Replaced), "the result stays");
    assert!(
        !captured.iter().any(|(level, _, _)| *level == Level::WARN),
        "the second check logs again: {captured:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
