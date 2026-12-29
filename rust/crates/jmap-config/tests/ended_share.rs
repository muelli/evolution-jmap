// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the `[JMAP Ended Share]` extension on real `ESource`s.

use std::ffi::CStr;
use std::ptr;

use eds_sys::{e_source_has_extension, e_source_to_string};
use glib_sys::{GFALSE, g_free};
use jmap_backend_core::source::OwnedSource;
use jmap_config::ended_share::{EXTENSION_NAME, read, watch, write};

#[test]
fn a_source_with_no_mark_does_not_get_the_extension() {
    let source = OwnedSource::new("jmap-child-none");
    // SAFETY: a live source.
    let has = unsafe {
        assert_eq!(read(source.as_ptr()), None);
        write(source.as_ptr(), None);
        e_source_has_extension(source.as_ptr(), EXTENSION_NAME.as_ptr())
    };
    assert_eq!(has, GFALSE);
}

#[test]
fn a_watched_source_has_the_extension_and_no_mark() {
    let source = OwnedSource::new("jmap-child-watched");
    // SAFETY: a live source.
    let has = unsafe {
        watch(source.as_ptr());
        assert_eq!(read(source.as_ptr()), None);
        e_source_has_extension(source.as_ptr(), EXTENSION_NAME.as_ptr())
    };
    assert_ne!(has, GFALSE);
}

/// The registry can restart offline, so the mark must be in the file.
#[test]
fn the_mark_persists_into_the_keyfile_until_it_is_removed() {
    let source = OwnedSource::new("jmap-child-keyfile");
    // SAFETY: a live source. The text is `(transfer full)`.
    let text = unsafe {
        write(source.as_ptr(), Some(1_800_000_000));
        let text = e_source_to_string(source.as_ptr(), ptr::null_mut());
        let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
        g_free(text.cast());
        owned
    };
    assert!(text.contains("[JMAP Ended Share]"), "no group:\n{text}");
    assert!(text.contains("Since=1800000000"), "no time:\n{text}");

    // SAFETY: as above.
    unsafe {
        assert_eq!(read(source.as_ptr()), Some(1_800_000_000));
        write(source.as_ptr(), None);
        assert_eq!(read(source.as_ptr()), None);
    }
}
