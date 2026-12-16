// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the `[JMAP Registry Module]` extension on real `ESource`s: the registry
// writes the version of its module, and Evolution reads it.

use std::ffi::CStr;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use eds_sys::{e_source_get_extension, e_source_parameter_to_key, e_source_to_string};
use glib_sys::{g_free, gpointer};
use gobject_sys::{GObject, GParamSpec, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::version;
use jmap_config::registry_version::{
    EXTENSION_NAME, PROPERTY_VERSION, ensure_registered, read, record, write_if_changed,
};

/// The source as EDS writes it to its `.source` file.
fn serialised(source: &OwnedSource) -> String {
    // SAFETY: a live source. The result is `(transfer full)` and NUL-terminated.
    unsafe {
        let text = e_source_to_string(source.as_ptr(), ptr::null_mut());
        assert!(!text.is_null(), "e_source_to_string returned NULL");
        let owned = CStr::from_ptr(text).to_string_lossy().into_owned();
        g_free(text.cast());
        owned
    }
}

/// The keyfile key that EDS writes for `property`.
fn key_of(property: &CStr) -> String {
    // SAFETY: a NUL-terminated name. The result is `(transfer full)`.
    unsafe {
        let raw = e_source_parameter_to_key(property.as_ptr());
        let key = CStr::from_ptr(raw).to_string_lossy().into_owned();
        g_free(raw.cast());
        key
    }
}

#[test]
fn a_source_without_the_group_has_no_version_and_a_read_adds_no_group() {
    let source = OwnedSource::new("jmap-registry-version-absent");

    // SAFETY: a live source.
    assert_eq!(unsafe { read(source.as_ptr()) }, None);
    let text = serialised(&source);
    assert!(
        !text.contains("[JMAP Registry Module]"),
        "a read added the group:\n{text}"
    );
}

#[test]
fn record_writes_the_version_of_this_build() {
    let source = OwnedSource::new("jmap-registry-version-record");

    // SAFETY: a live source.
    assert!(unsafe { record(source.as_ptr()) });

    // SAFETY: a live source.
    assert_eq!(
        unsafe { read(source.as_ptr()) }.as_deref(),
        Some(version::STRING)
    );
}

#[test]
fn the_version_persists_into_the_keyfile() {
    let source = OwnedSource::new("jmap-registry-version-keyfile");

    // SAFETY: a live source.
    unsafe { record(source.as_ptr()) };

    let text = serialised(&source);
    let expected = format!("{}={}", key_of(PROPERTY_VERSION), version::STRING);
    assert!(
        text.contains("[JMAP Registry Module]"),
        "no group in the keyfile:\n{text}"
    );
    assert!(
        text.contains(&expected),
        "no {expected} in the keyfile:\n{text}"
    );
}

#[test]
fn an_older_version_is_replaced() {
    let source = OwnedSource::new("jmap-registry-version-older");

    // SAFETY: a live source.
    unsafe {
        assert!(write_if_changed(
            source.as_ptr(),
            "evolution-jmap 0.8.0 (0000000)"
        ));
        assert!(record(source.as_ptr()));
    }

    // SAFETY: a live source.
    assert_eq!(
        unsafe { read(source.as_ptr()) }.as_deref(),
        Some(version::STRING)
    );
}

#[test]
fn an_empty_value_reads_as_no_version() {
    let source = OwnedSource::new("jmap-registry-version-empty");
    ensure_registered();
    // SAFETY: the type is registered, and the source is alive and owns the result.
    unsafe { e_source_get_extension(source.as_ptr(), EXTENSION_NAME.as_ptr()) };

    // SAFETY: a live source.
    assert_eq!(unsafe { read(source.as_ptr()) }, None);
}

static NOTIFIED: AtomicU32 = AtomicU32::new(0);

unsafe extern "C" fn count_notify(_object: *mut GObject, _pspec: *mut GParamSpec, _data: gpointer) {
    NOTIFIED.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn the_same_version_again_writes_nothing() {
    // Each write emits `notify`, and the registry then saves the source and
    // sends it to each client. A populate that runs again must not do that.
    let source = OwnedSource::new("jmap-registry-version-again");
    // SAFETY: a live source.
    assert!(unsafe { record(source.as_ptr()) });
    // SAFETY: the type is registered by `record`, and the source owns the result.
    let extension = unsafe { e_source_get_extension(source.as_ptr(), EXTENSION_NAME.as_ptr()) };
    // SAFETY: a live object, and a handler with the `notify` signature. The
    // handler uses no data. The source and its extension die at the end of the test.
    unsafe {
        g_signal_connect_data(
            extension.cast(),
            c"notify::version".as_ptr(),
            gcallback(
                count_notify as unsafe extern "C" fn(*mut GObject, *mut GParamSpec, gpointer),
            ),
            ptr::null_mut(),
            None,
            0,
        );
    }

    // SAFETY: a live source.
    assert!(!unsafe { record(source.as_ptr()) });
    assert_eq!(NOTIFIED.load(Ordering::SeqCst), 0);
}
