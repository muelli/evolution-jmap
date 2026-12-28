// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The store gives its shareable folders as a GObject property. The share menu
// of the configuration module reads that property. Thus the menu uses only C
// types and does not read the Rust fields of the store.

mod common;

use std::ffi::CStr;

use common::{Account, sync_against};
use glib_sys::{
    GVariant, g_variant_get_child_value, g_variant_get_string, g_variant_get_type_string,
    g_variant_n_children, g_variant_unref,
};
use gobject_sys::{
    G_TYPE_VARIANT, GObjectClass, GTypeInstance, GValue, g_object_class_find_property,
    g_object_get_property, g_value_get_variant, g_value_init, g_value_unset,
};
use jmap_mock::MockServer;
use jmap_proto::mail::role;

const PROPERTY: &CStr = c"jmap-shareable-folders";

/// The value of the property: `None` for a NULL variant, otherwise the type
/// string and the pairs.
fn shareable_folders(account: &Account) -> Option<(String, Vec<(String, String)>)> {
    let object = account.store.cast::<gobject_sys::GObject>();
    // SAFETY: a live store. The code checks the property before the read,
    // and releases the value. Each child is a new reference, released after
    // its strings are copied.
    unsafe {
        let class = (*object.cast::<GTypeInstance>())
            .g_class
            .cast::<GObjectClass>();
        let pspec = g_object_class_find_property(class, PROPERTY.as_ptr());
        assert!(!pspec.is_null(), "the store has no {PROPERTY:?} property");
        assert_eq!((*pspec).value_type, G_TYPE_VARIANT, "not a variant");

        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_VARIANT);
        g_object_get_property(object, PROPERTY.as_ptr(), &mut value);
        let variant = g_value_get_variant(&value);
        let result = (!variant.is_null()).then(|| {
            let kind = CStr::from_ptr(g_variant_get_type_string(variant))
                .to_string_lossy()
                .into_owned();
            let pairs = (0..g_variant_n_children(variant))
                .map(|index| {
                    let entry = g_variant_get_child_value(variant, index);
                    let pair = (string_at(entry, 0), string_at(entry, 1));
                    g_variant_unref(entry);
                    pair
                })
                .collect();
            (kind, pairs)
        });
        g_value_unset(&mut value);
        result
    }
}

/// The string child at `index` of `entry`.
///
/// # Safety
///
/// `entry` must be a live variant with a string child at `index`.
unsafe fn string_at(entry: *mut GVariant, index: usize) -> String {
    // SAFETY: the contract of this function. The string belongs to the
    // child, which this code releases after the copy.
    unsafe {
        let child = g_variant_get_child_value(entry, index);
        let text = CStr::from_ptr(g_variant_get_string(child, std::ptr::null_mut()))
            .to_string_lossy()
            .into_owned();
        g_variant_unref(child);
        text
    }
}

#[test]
fn a_store_with_a_listing_gives_its_shareable_folders() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let (inbox, work) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        let work = account.seed_mailbox("Work", None);
        (inbox, work)
    };
    let account = Account::open();
    account.connect(sync_against(&server));
    account.jmap().folders(0).expect("listed");

    let (kind, mut pairs) = shareable_folders(&account).expect("a value");
    pairs.sort();
    assert_eq!(kind, "a{ss}");
    assert_eq!(
        pairs,
        [
            ("Inbox".to_owned(), inbox.as_str().to_owned()),
            ("Work".to_owned(), work.as_str().to_owned()),
        ]
    );
}

/// With no listing, the store does not know its folders. The read makes no
/// request.
#[test]
fn a_store_with_no_listing_gives_no_value() {
    let account = Account::open();

    assert_eq!(shareable_folders(&account), None);
}
