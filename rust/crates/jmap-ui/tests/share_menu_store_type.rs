// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The share menu reads the folders of a JMAP store. The JMAP Camel provider
// registers the store type, so the menu must not register it. This binary has
// one test, because a type registration stays for the life of the process.

use std::ffi::c_char;
use std::ptr;

use eds_sys::{
    CamelProvider, CamelStore, CamelStoreClass, camel_session_get_type, camel_store_get_type,
};
use gobject_sys::{g_object_new, g_object_unref, g_type_from_name, g_type_register_static_simple};
use jmap_ui::share_menu::shell_ext::shareable_folders_of;

/// A store of another provider, with no JMAP account in the process. Then
/// the provider registers the type, and the lookup finds it.
#[test]
fn a_folder_of_another_store_does_not_register_the_jmap_store_type() {
    let dir = std::env::temp_dir().join(format!("jmap-share-menu-{}", std::process::id()));
    let dir = std::ffi::CString::new(dir.to_str().expect("UTF-8 path")).expect("no NUL");
    // SAFETY: a static type with the sizes of its parent, and variadic
    // construct calls with NUL-terminated property lists. Each new reference
    // is released at the end. The store only keeps the provider pointer.
    unsafe {
        let provider: &'static mut CamelProvider = Box::leak(Box::new(std::mem::zeroed()));
        provider.protocol = c"other".as_ptr();
        let other = g_type_register_static_simple(
            camel_store_get_type(),
            c"TestOtherStore".as_ptr(),
            u32::try_from(size_of::<CamelStoreClass>()).expect("class size"),
            None,
            u32::try_from(size_of::<CamelStore>()).expect("instance size"),
            None,
            0,
        );
        let session = g_object_new(
            camel_session_get_type(),
            c"user-data-dir".as_ptr(),
            dir.as_ptr(),
            c"user-cache-dir".as_ptr(),
            dir.as_ptr(),
            ptr::null::<c_char>(),
        );
        let store = g_object_new(
            other,
            c"session".as_ptr(),
            session,
            c"provider".as_ptr(),
            ptr::from_mut(provider),
            c"uid".as_ptr(),
            c"other-account".as_ptr(),
            ptr::null::<c_char>(),
        )
        .cast::<CamelStore>();
        assert!(!store.is_null(), "no store");

        assert!(
            shareable_folders_of(store).is_none(),
            "another store has JMAP folders"
        );
        assert_eq!(
            g_type_from_name(c"CamelJmapStore".as_ptr()),
            0,
            "the share menu registered the store type of the provider"
        );

        g_object_unref(store.cast());
        g_object_unref(session);
    }

    // Once the provider registered it, the lookup finds the same type.
    let registered = jmap_mail::store::store_type();
    assert_eq!(jmap_mail::store::registered_store_type(), Some(registered));
}
