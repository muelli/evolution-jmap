// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Saves a message in a folder, as the "Save as Draft" of Evolution does.

use std::ptr;

use eds_sys::{
    CamelDataWrapper, CamelFolder, CamelFolderClass, camel_data_wrapper_construct_from_data_sync,
    camel_mime_message_new,
};
use glib_sys::{GError, GFALSE, g_free, gchar, gssize};
use gobject_sys::{g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_mail::folder::folder_type;
use jmap_proto::Id;

/// Appends `source` to `folder` through the pointer in the class, and gives
/// back the uid of the new row.
pub fn append_source(folder: *mut CamelFolder, source: &[u8]) -> Id {
    let mut uid: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a fresh message is a valid `CamelDataWrapper`, the buffer is
    // live for the call, referencing the class runs the class_init that
    // installs the vfunc, and both out-parameters are writable and NULL.
    let appended = unsafe {
        let message = camel_mime_message_new();
        assert_ne!(
            camel_data_wrapper_construct_from_data_sync(
                message.cast::<CamelDataWrapper>(),
                source.as_ptr().cast(),
                source.len() as gssize,
                ptr::null_mut(),
                &mut error,
            ),
            GFALSE,
            "the fixture message would not parse"
        );
        let class = g_type_class_ref(folder_type()).cast::<CamelFolderClass>();
        let vfunc = (*class)
            .append_message_sync
            .expect("the folder cannot append messages");
        let ok = vfunc(
            folder,
            message,
            ptr::null_mut(),
            &mut uid,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        g_object_unref(message.cast());
        ok
    };
    assert_ne!(appended, GFALSE, "the offline append failed");
    // SAFETY: a NUL-terminated string the vfunc gives to the caller.
    let text = unsafe { std::ffi::CStr::from_ptr(uid).to_string_lossy().into_owned() };
    // SAFETY: the same string, released the way Camel's own callers do.
    unsafe { g_free(uid.cast()) };
    Id::new(&text)
}
