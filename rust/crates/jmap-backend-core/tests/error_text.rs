// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The text of a `GError` when a server chose a part of it.

use std::ffi::CStr;

use jmap_backend_core::error::{invalid_arg_gerror, out_of_sync_gerror, to_gerror};
use jmap_client::Error;
use jmap_proto::error::SetError;

#[test]
fn the_text_of_a_gerror_shows_no_character_that_turns_it_around() {
    let refused =
        SetError::new("forbidden").with_description("locked\u{202e} by\nthe\0 owner\u{2066}");
    for (error, expected) in [
        (
            to_gerror(&Error::Set(refused)),
            "set error: forbidden (locked by the owner)",
        ),
        (invalid_arg_gerror("a file\u{202e}gpj.exe"), "a filegpj.exe"),
        (out_of_sync_gerror("changed\u{200f}"), "changed"),
    ] {
        // SAFETY: a newly allocated GError that this test owns.
        unsafe {
            let message = CStr::from_ptr((*error).message);
            assert_eq!(message.to_str(), Ok(expected));
            glib_sys::g_error_free(error);
        }
    }
}
