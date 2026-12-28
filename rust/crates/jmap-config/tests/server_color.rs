// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the `[JMAP Server Color]` extension on real `ESource`s.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use eds_sys::{e_source_get_extension, e_source_has_extension, e_source_to_string};
use glib_sys::{GFALSE, g_free};
use gobject_sys::{GObject, GParamSpec, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::source::OwnedSource;
use jmap_config::server_color::{EXTENSION_NAME, ensure_registered, read, write};

fn serialised(source: &OwnedSource) -> String {
    // SAFETY: a live source. The result is `(transfer full)`.
    unsafe {
        let text = e_source_to_string(source.as_ptr(), ptr::null_mut());
        assert!(!text.is_null(), "e_source_to_string returned NULL");
        let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
        g_free(text.cast());
        owned
    }
}

#[test]
fn a_source_without_the_extension_has_no_server_color_and_a_read_adds_none() {
    let source = OwnedSource::new("jmap-child-none");
    // SAFETY: a live source.
    assert_eq!(unsafe { read(source.as_ptr()) }, None);
    // SAFETY: as above.
    let has = unsafe { e_source_has_extension(source.as_ptr(), EXTENSION_NAME.as_ptr()) };
    assert_eq!(has, GFALSE);
}

#[test]
fn the_server_color_is_read_back_and_persists_into_the_keyfile() {
    let source = OwnedSource::new("jmap-child-keyfile");
    // SAFETY: a live source.
    unsafe { write(source.as_ptr(), "#ff8800") };
    // SAFETY: as above.
    assert_eq!(unsafe { read(source.as_ptr()) }.as_deref(), Some("#ff8800"));
    let text = serialised(&source);
    assert!(text.contains("[JMAP Server Color]"), "no group:\n{text}");
    assert!(text.contains("Color=#ff8800"), "no colour:\n{text}");
}

static NOTIFIES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn count_notify(_: *mut GObject, _: *mut GParamSpec, _: *mut c_void) {
    NOTIFIES.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn only_a_new_server_color_raises_notify() {
    ensure_registered();
    let source = OwnedSource::new("jmap-child-notify");
    // SAFETY: a live source.
    unsafe { write(source.as_ptr(), "#ff8800") };
    let handler: unsafe extern "C" fn(*mut GObject, *mut GParamSpec, *mut c_void) = count_notify;
    // SAFETY: a live source with the registered extension. The handler has the
    // signature of `notify` and needs no data.
    unsafe {
        let extension = e_source_get_extension(source.as_ptr(), EXTENSION_NAME.as_ptr());
        g_signal_connect_data(
            extension.cast(),
            c"notify".as_ptr(),
            gcallback(handler),
            ptr::null_mut(),
            None,
            0,
        );
        write(source.as_ptr(), "#ff8800");
    }
    assert_eq!(
        NOTIFIES.load(Ordering::SeqCst),
        0,
        "the same colour made the registry write the source again"
    );
    // SAFETY: as above.
    unsafe { write(source.as_ptr(), "#33d17a") };
    assert_eq!(NOTIFIES.load(Ordering::SeqCst), 1);
}
