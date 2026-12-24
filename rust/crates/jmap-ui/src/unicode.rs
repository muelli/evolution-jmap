// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Comparison of texts that Unicode encodes in more than one way.

use std::ffi::CString;

use jmap_backend_core::marshal::take_string;

/// `text` with each letter and its accents in one character where Unicode has one (NFC).
pub fn composed(text: &str) -> String {
    let Ok(c_text) = CString::new(text) else {
        return text.to_owned();
    };
    // SAFETY: a NUL-terminated string. The result is NULL or a new string,
    // which `take_string` frees.
    unsafe {
        take_string(glib_sys::g_utf8_normalize(
            c_text.as_ptr(),
            -1,
            glib_sys::G_NORMALIZE_NFC,
        ))
    }
    .unwrap_or_else(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::composed;

    #[test]
    fn composed_joins_only_canonical_pairs() {
        assert_eq!(composed("Cafe\u{301}"), "Caf\u{e9}");
        assert_eq!(composed("\u{fb01} \u{b2}"), "\u{fb01} \u{b2}");
        assert_eq!(composed(""), "");
        assert_eq!(composed("a\0e\u{301}"), "a\0e\u{301}");
    }
}
