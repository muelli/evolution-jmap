// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `start` records the own file of the code, and `check` reads it again.
//!
//! This is a separate test binary: the test moves its own file away and back.

use std::path::PathBuf;

use jmap_backend_core::module_file::{self, Change};

/// Moves a file to a new name, and back at the drop.
struct Moved {
    from: PathBuf,
    to: PathBuf,
}

impl Moved {
    fn new(from: PathBuf) -> Self {
        let to = from.with_extension("moved-by-test");
        std::fs::rename(&from, &to).unwrap();
        Self { from, to }
    }
}

impl Drop for Moved {
    fn drop(&mut self) {
        std::fs::rename(&self.to, &self.from).unwrap();
    }
}

#[test]
fn check_finds_that_the_file_of_the_started_code_is_gone() {
    assert_eq!(module_file::check(), None, "no file before the start");
    module_file::start("jmap-test-module");
    assert_eq!(module_file::check(), None, "the file did not change");

    let own = module_file::own_path().expect("dladdr knows the test binary");
    let moved = Moved::new(own);
    let change = module_file::check();
    drop(moved);
    assert_eq!(change, Some(Change::Removed));
}
