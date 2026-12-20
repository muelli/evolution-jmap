// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapShareMenuShellExtension`: "Share…" on the context menu of an address
//! book in the contacts view.
//!
//! The item shows only for an address book that a JMAP account owns. It opens
//! the account editor of that account through the `edit-account` signal of
//! the mail backend, as Edit > Accounts does. The Sharing page then selects
//! the book (see [`request`]).
//!
//! The book is the source that the user right-clicked: the `clicked-source`
//! property of `EBookShellView`. The view clears it only in an idle after the
//! menu closes, thus the activation can still read it.

use std::ffi::{CStr, c_int};
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_MAIL_ACCOUNT, E_SOURCE_EXTENSION_RESOURCE,
    EExtension, ESource, ESourceBackend, ESourceResource, e_extension_get_extensible,
    e_source_backend_get_backend_name, e_source_get_parent, e_source_registry_list_sources,
    e_source_resource_dup_identity,
};
use evo_sys::{
    EShellView, EUIAction, EUIActionEntry, GVariant, e_shell_get_backend_by_name,
    e_shell_get_default, e_shell_get_registry, e_shell_view_get_name,
    e_shell_view_get_shell_window, e_shell_view_get_type, e_shell_view_get_ui_manager,
    e_ui_action_group_get_action, e_ui_action_set_visible, e_ui_manager_add_actions_with_eui_data,
    e_ui_manager_get_action_group,
};
use glib_sys::{GFALSE, GTRUE, GType, g_list_free_full, gpointer};
use gobject_sys::{
    G_TYPE_OBJECT, GObject, GObjectClass, GValue, g_object_class_find_property,
    g_object_get_property, g_object_ref, g_object_unref, g_signal_connect_data,
    g_signal_emit_by_name, g_value_dup_object, g_value_init, g_value_unset,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::i18n::{N_, translate_static};
use jmap_backend_core::marshal::{extension_if_present, read_string, take_string};
use jmap_backend_core::trampoline::guard;

use crate::share_menu::request::{self, ShareRequest};
use crate::sharing::model::CollectionKind;

/// "Share…" on the address book context menu.
pub struct ShareMenuShell;

/// The registered `JmapShareMenuShellExtension` type.
pub type JmapShareMenuShellExtension = ExtensionObject<ShareMenuShell>;

impl Extension for ShareMenuShell {
    const TYPE_NAME: &'static CStr = c"JmapShareMenuShellExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EShellView";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_shell_view_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// The group of this extension under the `EUIManager` of the view.
const GROUP_NAME: &CStr = c"jmap-share-menu";

/// The name of the action.
const ACTION_NAME: &CStr = c"jmap-share-address-book";

/// The item goes in the placeholder for extra actions of the book menu.
const UI: &CStr = c"<eui>\
<menu id='address-book-popup'>\
<placeholder id='address-book-popup-actions'>\
<item action='jmap-share-address-book'/>\
</placeholder>\
</menu>\
</eui>";

/// The label of the item.
const LABEL: &CStr = N_(c"_Share…");

/// On the contacts view, merges the item and connects `update-actions`.
unsafe fn constructed(extension: *mut EExtension) {
    // SAFETY: `extension` is live. Its extensible is the shell view, which
    // owns its name and its manager.
    unsafe {
        let view: *mut EShellView = e_extension_get_extensible(extension).cast();
        if read_string(e_shell_view_get_name(view)).as_deref() != Some("addressbook") {
            return;
        }
        let manager = e_shell_view_get_ui_manager(view);
        if manager.is_null() {
            return;
        }
        let entries = [EUIActionEntry {
            name: ACTION_NAME.as_ptr(),
            icon_name: c"emblem-shared".as_ptr(),
            label: translate_static(LABEL),
            accel: ptr::null(),
            tooltip: ptr::null(),
            activate: Some(on_activate),
            parameter_type: ptr::null(),
            state: ptr::null(),
            change_state: None,
        }];
        e_ui_manager_add_actions_with_eui_data(
            manager,
            GROUP_NAME.as_ptr(),
            ptr::null(),
            entries.as_ptr(),
            entries.len() as c_int,
            view.cast(),
            UI.as_ptr(),
        );
        let action = share_action(view);
        if action.is_null() {
            tracing::error!("the Share item could not be merged into the address book menu");
            return;
        }
        e_ui_action_set_visible(action, GFALSE);
        // The view is the data and the instance, so the handler ends with it.
        g_signal_connect_data(
            view.cast(),
            c"update-actions".as_ptr(),
            gcallback(on_update_actions as unsafe extern "C" fn(*mut EShellView, gpointer)),
            ptr::null_mut(),
            None,
            0,
        );
    }
}

/// The action of the item in the manager of `view`, or NULL.
///
/// # Safety
///
/// `view` must be a live shell view. The action is borrowed from its manager.
unsafe fn share_action(view: *mut EShellView) -> *mut EUIAction {
    // SAFETY: the contract of this function.
    unsafe {
        let group =
            e_ui_manager_get_action_group(e_shell_view_get_ui_manager(view), GROUP_NAME.as_ptr());
        if group.is_null() {
            return ptr::null_mut();
        }
        e_ui_action_group_get_action(group, ACTION_NAME.as_ptr())
    }
}

/// Shows the item only when the clicked book has a share target.
unsafe extern "C" fn on_update_actions(view: *mut EShellView, _data: gpointer) {
    guard("JmapShareMenuShellExtension::update-actions", (), || {
        // SAFETY: GLib passes the live view that `constructed` connected.
        unsafe {
            let action = share_action(view);
            if action.is_null() {
                return;
            }
            let target = target_of(view);
            let visible = target.is_some();
            if let Some((_, account)) = target {
                g_object_unref(account.cast());
            }
            e_ui_action_set_visible(action, if visible { GTRUE } else { GFALSE });
        }
    });
}

/// Opens the account editor on the Sharing page of the clicked book.
unsafe extern "C" fn on_activate(
    _action: *mut EUIAction,
    _parameter: *mut GVariant,
    view: gpointer,
) {
    guard("JmapShareMenuShellExtension::activate", (), || {
        // SAFETY: `view` is the live view that `constructed` gave as the data.
        unsafe {
            let view: *mut EShellView = view.cast();
            let Some((share, account)) = target_of(view) else {
                return;
            };
            let shell = e_shell_get_default();
            let backend = if shell.is_null() {
                ptr::null_mut()
            } else {
                e_shell_get_backend_by_name(shell, c"mail".as_ptr())
            };
            if backend.is_null() {
                tracing::error!("no mail backend to open the account editor");
            } else {
                tracing::trace!(
                    collection = share.collection_uid.as_str(),
                    id = share.key.id.as_str(),
                    "opening the Sharing page for an address book"
                );
                let window = e_shell_view_get_shell_window(view);
                request::with_pending(share, || {
                    g_signal_emit_by_name(backend.cast(), c"edit-account".as_ptr(), window, account)
                });
            }
            g_object_unref(account.cast());
        }
    });
}

/// The share request of the clicked book and a reference to the mail
/// account source of its collection, or `None` if "Share…" does not apply.
///
/// # Safety
///
/// `view` must be a live shell view. Call on the main loop.
unsafe fn target_of(view: *mut EShellView) -> Option<(ShareRequest, *mut ESource)> {
    // SAFETY: the contract of this function. `clicked` is a reference that
    // this function owns and releases.
    unsafe {
        let clicked = clicked_source(view)?;
        let share = book_request(clicked);
        g_object_unref(clicked.cast());
        let share = share?;
        let account = mail_account_of(&share.collection_uid)?;
        Some((share, account))
    }
}

/// A reference to the `clicked-source` of the view, if it has one.
///
/// # Safety
///
/// `view` must be a live shell view.
unsafe fn clicked_source(view: *mut EShellView) -> Option<*mut ESource> {
    // SAFETY: the view is live. Only `EBookShellView` has the property, so
    // the code checks for it before the read.
    unsafe {
        let class = (*view.cast::<GObject>())
            .g_type_instance
            .g_class
            .cast::<GObjectClass>();
        if g_object_class_find_property(class, c"clicked-source".as_ptr()).is_null() {
            return None;
        }
        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_OBJECT);
        g_object_get_property(view.cast(), c"clicked-source".as_ptr(), &mut value);
        let source: *mut ESource = g_value_dup_object(&value).cast();
        g_value_unset(&mut value);
        (!source.is_null()).then_some(source)
    }
}

/// The share request for the address book `source`.
///
/// # Safety
///
/// `source` must be a live source.
unsafe fn book_request(source: *mut ESource) -> Option<ShareRequest> {
    // SAFETY: the source is live and owns its extensions and strings.
    unsafe {
        let backend =
            extension_if_present::<ESourceBackend>(source, E_SOURCE_EXTENSION_ADDRESS_BOOK)
                .and_then(|backend| read_string(e_source_backend_get_backend_name(backend)));
        let identity = extension_if_present::<ESourceResource>(source, E_SOURCE_EXTENSION_RESOURCE)
            .and_then(|resource| take_string(e_source_resource_dup_identity(resource)));
        let parent = read_string(e_source_get_parent(source));
        request::share_request(
            CollectionKind::AddressBook,
            backend.as_deref(),
            identity.as_deref(),
            parent.as_deref(),
        )
    }
}

/// A reference to the mail account source in the collection
/// `collection_uid`. The account editor edits that source.
///
/// # Safety
///
/// Call on the main loop.
unsafe fn mail_account_of(collection_uid: &str) -> Option<*mut ESource> {
    // SAFETY: the shell owns its registry. The list owns a reference to each
    // source; this function takes one more on the match and frees the list.
    unsafe {
        let shell = e_shell_get_default();
        if shell.is_null() {
            return None;
        }
        let registry = e_shell_get_registry(shell);
        if registry.is_null() {
            return None;
        }
        let sources =
            e_source_registry_list_sources(registry, E_SOURCE_EXTENSION_MAIL_ACCOUNT.as_ptr());
        let mut found = None;
        let mut link = sources;
        while !link.is_null() {
            let source: *mut ESource = (*link).data.cast();
            if read_string(e_source_get_parent(source)).as_deref() == Some(collection_uid) {
                found = Some(g_object_ref(source.cast()).cast());
                break;
            }
            link = (*link).next;
        }
        g_list_free_full(sources, Some(unref));
        found
    }
}

unsafe extern "C" fn unref(object: gpointer) {
    // SAFETY: a reference that the list owns.
    unsafe { g_object_unref(object.cast()) };
}

#[cfg(test)]
mod tests {
    use eds_sys::{EExtensionClass, e_extension_get_type};
    use evo_sys::e_shell_view_get_type;
    use gobject_sys::{g_type_class_ref, g_type_class_unref, g_type_is_a};
    use jmap_backend_core::subclass::register_static;

    use super::JmapShareMenuShellExtension;

    #[test]
    fn the_extension_registers_and_targets_the_shell_view() {
        let gtype = register_static::<JmapShareMenuShellExtension>();
        assert_ne!(gtype, 0);
        // SAFETY: registered GTypes and balanced class ref/unref.
        unsafe {
            assert_ne!(g_type_is_a(gtype, e_extension_get_type()), 0);
            let class = g_type_class_ref(gtype).cast::<EExtensionClass>();
            assert!(!class.is_null());
            assert_eq!((*class).extensible_type, e_shell_view_get_type());
            g_type_class_unref(class.cast());
        }
    }
}
