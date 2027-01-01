// SPDX-FileCopyrightText: 2027 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The suppressions of one test program for a leak in Camel. See
//! `ci/lsan-camel-rekey.supp`.

/// LeakSanitizer asks each program for its own suppressions.
#[unsafe(no_mangle)]
pub extern "C" fn __lsan_default_suppressions() -> *const std::ffi::c_char {
    concat!(
        include_str!("../../../../../ci/lsan-camel-rekey.supp"),
        "\0"
    )
    .as_ptr()
    .cast()
}
