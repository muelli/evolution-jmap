// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the `[JMAP Server Name]` extension on real `ESource`s.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use eds_sys::{e_source_get_extension, e_source_has_extension, e_source_to_string};
use glib_sys::{GFALSE, g_free};
use gobject_sys::{GObject, GParamSpec, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::source::OwnedSource;
use jmap_config::server_name::{EXTENSION_NAME, ensure_registered, read, write};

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
fn a_source_without_the_extension_has_no_server_name_and_a_read_adds_none() {
    let source = OwnedSource::new("jmap-child-none");
    // SAFETY: a live source.
    assert_eq!(unsafe { read(source.as_ptr()) }, None);
    // SAFETY: as above.
    let has = unsafe { e_source_has_extension(source.as_ptr(), EXTENSION_NAME.as_ptr()) };
    assert_eq!(has, GFALSE);
}

#[test]
fn the_server_name_is_read_back_and_persists_into_the_keyfile() {
    let source = OwnedSource::new("jmap-child-keyfile");
    // SAFETY: a live source.
    unsafe { write(source.as_ptr(), "Work and home") };
    // SAFETY: as above.
    assert_eq!(
        unsafe { read(source.as_ptr()) }.as_deref(),
        Some("Work and home")
    );
    let text = serialised(&source);
    assert!(text.contains("[JMAP Server Name]"), "no group:\n{text}");
    assert!(text.contains("Name=Work and home"), "no name:\n{text}");
}

static NOTIFIES: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn count_notify(_: *mut GObject, _: *mut GParamSpec, _: *mut c_void) {
    NOTIFIES.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn only_a_new_server_name_raises_notify() {
    ensure_registered();
    let source = OwnedSource::new("jmap-child-notify");
    // SAFETY: a live source.
    unsafe { write(source.as_ptr(), "Personal") };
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
        write(source.as_ptr(), "Personal");
    }
    assert_eq!(
        NOTIFIES.load(Ordering::SeqCst),
        0,
        "the same name made the registry write the source again"
    );
    // SAFETY: as above.
    unsafe { write(source.as_ptr(), "Home") };
    assert_eq!(NOTIFIES.load(Ordering::SeqCst), 1);
}
