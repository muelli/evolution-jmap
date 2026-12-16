// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The load record of a module tells the version, the module and the process.
//!
//! This is a separate test binary: `log_loaded` logs one time per process,
//! and the capture subscriber must be the first global dispatcher.

use jmap_backend_core::version::{STRING, log_loaded};
use jmap_tracing_capture::{capture, has};
use tracing::Level;

#[test]
fn the_load_record_names_the_version_the_module_and_the_process() {
    let ((), captured) = capture(|| {
        log_loaded("jmap-test-module");
        log_loaded("jmap-other-module");
    });
    assert!(
        has(&captured, Level::INFO, "version", STRING),
        "{captured:?}"
    );
    assert!(
        has(&captured, Level::INFO, "module", "jmap-test-module"),
        "{captured:?}"
    );
    let process = std::env::current_exe().unwrap();
    let process = process.file_name().unwrap().to_string_lossy();
    assert!(
        has(&captured, Level::INFO, "process", &process),
        "{captured:?}"
    );
    let message = format!("{STRING}: jmap-test-module loaded in {process}");
    assert!(
        has(&captured, Level::INFO, "message", &message),
        "{captured:?}"
    );
    assert!(
        !captured
            .iter()
            .any(|(_, _, value)| value == "jmap-other-module"),
        "a second load in the same module file logs again: {captured:?}"
    );
}
