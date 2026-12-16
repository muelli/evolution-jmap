// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The parent class of a registered extension is initialised before the
//! first test starts.
//!
//! This binary has one test, so no other test can initialise `ESourceExtension`
//! first. `initialise_parents_before_main!` runs in a `.init_array` entry,
//! before `main`, on the one thread that exists then.

use std::ffi::CStr;

use gobject_sys::{g_type_class_peek, g_type_from_name};
use jmap_backend_core::setting_extension::{Setting, SettingExtension};

struct Marker;

impl Setting for Marker {
    const TYPE_NAME: &'static CStr = c"JmapTestParentsBeforeMainSetting";
    const EXTENSION_NAME: &'static CStr = c"JMAP Test Parents Before Main";
    const PROPERTY: &'static CStr = c"marker";
    type Value = bool;
}

jmap_backend_core::initialise_parents_before_main!(SettingExtension<Marker>);

#[test]
fn the_extension_parent_is_ready_before_any_test_runs() {
    // SAFETY: a NUL-terminated name. A peek takes no reference.
    let initialised = unsafe {
        let gtype = g_type_from_name(c"ESourceExtension".as_ptr());
        gtype != 0 && !g_type_class_peek(gtype).is_null()
    };
    assert!(initialised, "ESourceExtension's class is not ready yet");
}
