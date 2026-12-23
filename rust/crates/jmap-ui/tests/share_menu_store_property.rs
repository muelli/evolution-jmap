// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The share menu reads the shareable folders of a store only through the
// `jmap-shareable-folders` property. The loaded provider can come from
// another build than this module, so the menu must not read the Rust fields
// of the store. The stores here are of other types, with only the property.

use std::ffi::{CStr, c_char};
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    CamelProvider, CamelStore, CamelStoreClass, camel_session_get_type, camel_store_get_type,
};
use glib_sys::{
    GType, GVariant, g_variant_new_array, g_variant_new_dict_entry, g_variant_new_string,
    g_variant_new_strv, g_variant_type_free, g_variant_type_new, gpointer,
};
use gobject_sys::{
    G_PARAM_READABLE, GObject, GObjectClass, GParamSpec, GValue, g_object_class_install_property,
    g_object_new, g_object_unref, g_param_spec_string, g_param_spec_variant,
    g_type_register_static_simple, g_value_set_string, g_value_take_variant,
};
use jmap_mail::shareable::PROPERTY_NAME;
use jmap_ui::share_menu::shell_ext::shareable_folders_of;

/// What the property of a test store gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// An `a{ss}` value with one folder.
    Folders,
    /// A NULL `a{ss}` value: no folder listing.
    NoListing,
    /// A value of type `as`, not `a{ss}`.
    WrongVariantType,
    /// A string property, not a variant property.
    NotAVariant,
}

/// A variant of type `type_string` with `children`.
///
/// # Safety
///
/// Each child must be a floating variant of the type `type_string`.
unsafe fn array(type_string: &CStr, mut children: Vec<*mut GVariant>) -> *mut GVariant {
    // SAFETY: the contract of this function. The array copies the type.
    unsafe {
        let child_type = g_variant_type_new(type_string.as_ptr());
        let array = g_variant_new_array(child_type, children.as_mut_ptr(), children.len());
        g_variant_type_free(child_type);
        array
    }
}

/// The answer of the test type `gtype`.
fn answer_of(gtype: GType) -> Answer {
    answers()
        .iter()
        .find(|(known, _)| *known == gtype)
        .map(|(_, answer)| *answer)
        .expect("a test type")
}

unsafe extern "C" fn get_property(
    object: *mut GObject,
    _id: u32,
    value: *mut GValue,
    _pspec: *mut GParamSpec,
) {
    // SAFETY: GObject calls this with a live instance of a test type and a
    // value of the property type.
    unsafe {
        match answer_of((*(*object).g_type_instance.g_class).g_type) {
            Answer::Folders => {
                let entry = g_variant_new_dict_entry(
                    g_variant_new_string(c"Inbox".as_ptr()),
                    g_variant_new_string(c"M-inbox".as_ptr()),
                );
                g_value_take_variant(value, array(c"{ss}", vec![entry]));
            }
            Answer::NoListing => {}
            Answer::WrongVariantType => {
                let strings = [c"Inbox".as_ptr(), c"M-inbox".as_ptr()];
                g_value_take_variant(value, g_variant_new_strv(strings.as_ptr(), 2));
            }
            Answer::NotAVariant => g_value_set_string(value, c"Inbox".as_ptr()),
        }
    }
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: the class of a type that derives from CamelStore, so it
    // derives from GObjectClass. The class init runs at the first
    // `g_object_new`, after `answers` registered the types.
    unsafe {
        let class = class.cast::<GObjectClass>();
        (*class).get_property = Some(get_property);
        let answer = answer_of((*class).g_type_class.g_type);
        let pspec = if let Answer::NotAVariant = answer {
            g_param_spec_string(
                PROPERTY_NAME.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                G_PARAM_READABLE,
            )
        } else {
            let type_string = if let Answer::WrongVariantType = answer {
                c"as"
            } else {
                c"a{ss}"
            };
            let value_type = g_variant_type_new(type_string.as_ptr());
            let pspec = g_param_spec_variant(
                PROPERTY_NAME.as_ptr(),
                ptr::null(),
                ptr::null(),
                value_type,
                ptr::null_mut(),
                G_PARAM_READABLE,
            );
            g_variant_type_free(value_type);
            pspec
        };
        g_object_class_install_property(class, 1, pspec);
    }
}

/// The test types and their answers. One registration per process.
fn answers() -> &'static [(GType, Answer)] {
    static TYPES: OnceLock<Vec<(GType, Answer)>> = OnceLock::new();
    TYPES.get_or_init(|| {
        [
            (c"TestFoldersStore", Answer::Folders),
            (c"TestNoListingStore", Answer::NoListing),
            (c"TestWrongVariantStore", Answer::WrongVariantType),
            (c"TestStringStore", Answer::NotAVariant),
        ]
        .into_iter()
        .map(|(name, answer)| {
            // SAFETY: a static type with the sizes of its parent. Its class
            // init runs at the first class reference.
            let gtype = unsafe {
                g_type_register_static_simple(
                    camel_store_get_type(),
                    name.as_ptr(),
                    u32::try_from(size_of::<CamelStoreClass>()).expect("class size"),
                    Some(class_init),
                    u32::try_from(size_of::<CamelStore>()).expect("instance size"),
                    None,
                    0,
                )
            };
            (gtype, answer)
        })
        .collect()
    })
}

/// The shareable folders of a new store with `answer`, read as the menu reads them.
fn read_from_store_of(answer: Answer) -> Option<Vec<(String, String)>> {
    let dir = std::env::temp_dir().join(format!("jmap-share-property-{}", std::process::id()));
    let dir = std::ffi::CString::new(dir.to_str().expect("UTF-8 path")).expect("no NUL");
    let gtype = answers()
        .iter()
        .find(|(_, known)| *known == answer)
        .map(|(gtype, _)| *gtype)
        .expect("a test type");
    // SAFETY: variadic construct calls with NUL-terminated property lists.
    // Each new reference is released at the end. The store only keeps the
    // provider pointer.
    unsafe {
        let provider: &'static mut CamelProvider = Box::leak(Box::new(std::mem::zeroed()));
        provider.protocol = c"test".as_ptr();
        let session = g_object_new(
            camel_session_get_type(),
            c"user-data-dir".as_ptr(),
            dir.as_ptr(),
            c"user-cache-dir".as_ptr(),
            dir.as_ptr(),
            ptr::null::<c_char>(),
        );
        let store = g_object_new(
            gtype,
            c"session".as_ptr(),
            session,
            c"provider".as_ptr(),
            ptr::from_mut(provider),
            c"uid".as_ptr(),
            c"test-account".as_ptr(),
            ptr::null::<c_char>(),
        )
        .cast::<CamelStore>();
        assert!(!store.is_null(), "no store");
        let folders = shareable_folders_of(store).map(|folders| folders.into_iter().collect());
        g_object_unref(store.cast());
        g_object_unref(session);
        folders
    }
}

#[test]
fn a_store_with_the_property_gives_its_shareable_folders() {
    assert_eq!(
        read_from_store_of(Answer::Folders),
        Some(vec![("Inbox".to_owned(), "M-inbox".to_owned())])
    );
}

#[test]
fn a_store_with_no_listing_gives_no_folders() {
    assert_eq!(read_from_store_of(Answer::NoListing), None);
}

#[test]
fn a_value_of_another_type_gives_no_folders() {
    assert_eq!(read_from_store_of(Answer::WrongVariantType), None);
    assert_eq!(read_from_store_of(Answer::NotAVariant), None);
}
