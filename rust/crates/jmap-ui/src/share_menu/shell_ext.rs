// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapShareMenuShellExtension`: "Share…" on the context menu of an address
//! book in the contacts view, of a calendar in the calendar view and of a
//! folder in the mail view.
//!
//! The item shows only for a collection that a JMAP account owns and that
//! `myRights.mayShare` does not refuse. It opens the account editor of that
//! account through the `edit-account` signal of the mail backend, as Edit >
//! Accounts does. The Sharing page then selects the collection (see
//! [`request`]).
//!
//! The collection is the source that the user right-clicked: the
//! `clicked-source` property of `EBookShellView` and `ECalBaseShellView`. Each
//! view clears it only in an idle after the menu closes, thus the activation
//! can still read it.
//!
//! The mail view has no such property. A right-click there selects the row in
//! the folder tree before the menu opens, and the view selects the open
//! folder again only after the activation. Thus the collection is the
//! selected folder of the tree.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int};
use std::ptr;

use eds_sys::{
    CamelStore, E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_CALENDAR,
    E_SOURCE_EXTENSION_MAIL_ACCOUNT, E_SOURCE_EXTENSION_RESOURCE, EExtension, ESource,
    ESourceBackend, ESourceResource, camel_service_get_uid, e_extension_get_extensible,
    e_source_backend_get_backend_name, e_source_get_parent, e_source_registry_list_sources,
    e_source_registry_ref_source, e_source_resource_dup_identity,
};
use evo_sys::{
    EShellView, EUIAction, EUIActionEntry, GVariant, e_shell_get_backend_by_name,
    e_shell_get_default, e_shell_get_registry, e_shell_view_get_name,
    e_shell_view_get_shell_window, e_shell_view_get_type, e_shell_view_get_ui_manager,
    e_ui_action_group_get_action, e_ui_action_set_visible, e_ui_manager_add_actions_with_eui_data,
    e_ui_manager_get_action_group, em_folder_tree_get_selected,
};
use glib_sys::{
    GFALSE, GTRUE, GType, g_list_free_full, g_variant_get_child_value, g_variant_get_string,
    g_variant_is_of_type, g_variant_n_children, g_variant_type_free, g_variant_type_new,
    g_variant_unref, gpointer,
};
use gobject_sys::{
    G_TYPE_OBJECT, G_TYPE_VARIANT, GObject, GObjectClass, GValue, g_object_class_find_property,
    g_object_get_property, g_object_ref, g_object_unref, g_signal_connect_data,
    g_signal_emit_by_name, g_value_dup_object, g_value_get_variant, g_value_init, g_value_unset,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::i18n::{N_, translate_static};
use jmap_backend_core::marshal::{extension_if_present, read_string, take_string};
use jmap_backend_core::trampoline::guard;
use jmap_mail::shareable::{PROPERTY_NAME, VALUE_TYPE as SHAREABLE_TYPE};

use crate::open_folder::folder_tree_of;
use crate::share_menu::request::{self, ShareRequest};
use crate::sharing::model::CollectionKind;

/// "Share…" on the address book, calendar and mail folder context menus.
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

/// The label of the item.
const LABEL: &CStr = N_(c"_Share…");

/// The context menu of one shell view that gets the item.
#[derive(Debug)]
struct ViewMenu {
    /// The name of the shell view.
    view: &'static str,
    /// The name of the action.
    action: &'static CStr,
    /// The item in the placeholder for extra actions of the source menu.
    ui: &'static CStr,
    /// How the view names the clicked collection.
    target: Target,
    /// The kind of collection in "Item to share".
    kind: CollectionKind,
}

/// How a view names the collection of its context menu.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// The `clicked-source` of the view, a source with this extension.
    ClickedSource(&'static CStr),
    /// The selected folder of the folder tree in the sidebar.
    SelectedFolder,
}

/// The views whose source menu gets "Share…".
const MENUS: [ViewMenu; 3] = [
    ViewMenu {
        view: "addressbook",
        action: c"jmap-share-address-book",
        ui: c"<eui>\
<menu id='address-book-popup'>\
<placeholder id='address-book-popup-actions'>\
<item action='jmap-share-address-book'/>\
</placeholder>\
</menu>\
</eui>",
        target: Target::ClickedSource(E_SOURCE_EXTENSION_ADDRESS_BOOK),
        kind: CollectionKind::AddressBook,
    },
    ViewMenu {
        view: "calendar",
        action: c"jmap-share-calendar",
        ui: c"<eui>\
<menu id='calendar-popup'>\
<placeholder id='calendar-popup-actions'>\
<item action='jmap-share-calendar'/>\
</placeholder>\
</menu>\
</eui>",
        target: Target::ClickedSource(E_SOURCE_EXTENSION_CALENDAR),
        kind: CollectionKind::Calendar,
    },
    ViewMenu {
        view: "mail",
        action: c"jmap-share-mail-folder",
        ui: c"<eui>\
<menu id='mail-folder-popup'>\
<placeholder id='mail-folder-popup-actions'>\
<item action='jmap-share-mail-folder'/>\
</placeholder>\
</menu>\
</eui>",
        target: Target::SelectedFolder,
        kind: CollectionKind::MailFolder,
    },
];

/// The menu of the shell view named `view`, or `None` if it gets no item.
fn menu_for(view: &str) -> Option<&'static ViewMenu> {
    MENUS.iter().find(|menu| menu.view == view)
}

/// The menu of the view with the name `name`, as `e_shell_view_get_name` reads.
fn menu_named(name: Option<String>) -> Option<&'static ViewMenu> {
    menu_for(name.as_deref()?)
}

/// On a view of [`MENUS`], merges the item and connects `update-actions`.
unsafe fn constructed(extension: *mut EExtension) {
    // SAFETY: `extension` is live. Its extensible is the shell view, which
    // owns its name and its manager.
    unsafe {
        let view: *mut EShellView = e_extension_get_extensible(extension).cast();
        let Some(menu) = menu_named(read_string(e_shell_view_get_name(view))) else {
            return;
        };
        let manager = e_shell_view_get_ui_manager(view);
        if manager.is_null() {
            return;
        }
        let entries = [EUIActionEntry {
            name: menu.action.as_ptr(),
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
            menu.ui.as_ptr(),
        );
        let action = share_action(view);
        if action.is_null() {
            tracing::error!(
                view = menu.view,
                "the Share item could not be merged into the menu"
            );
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
        let Some(menu) = menu_named(read_string(e_shell_view_get_name(view))) else {
            return ptr::null_mut();
        };
        let group =
            e_ui_manager_get_action_group(e_shell_view_get_ui_manager(view), GROUP_NAME.as_ptr());
        if group.is_null() {
            return ptr::null_mut();
        }
        e_ui_action_group_get_action(group, menu.action.as_ptr())
    }
}

/// Shows the item only when the clicked collection has a share target.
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

/// Opens the account editor on the Sharing page of the clicked collection.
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
                    kind = ?share.key.kind,
                    "opening the Sharing page for a collection"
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

/// The share request of the clicked collection and a reference to the mail
/// account source of its account, or `None` if "Share…" does not apply.
///
/// # Safety
///
/// `view` must be a live shell view. Call on the main loop.
unsafe fn target_of(view: *mut EShellView) -> Option<(ShareRequest, *mut ESource)> {
    // SAFETY: the contract of this function. `clicked` is a reference that
    // this function owns and releases.
    unsafe {
        let menu = menu_named(read_string(e_shell_view_get_name(view)))?;
        let Target::ClickedSource(extension) = menu.target else {
            return selected_folder_target(view);
        };
        let clicked = clicked_source(view)?;
        let share = source_request(clicked, extension, menu.kind);
        g_object_unref(clicked.cast());
        let share = share?;
        let account = mail_account_of(&share.collection_uid)?;
        Some((share, account))
    }
}

/// The share request of the selected folder in the mail view and a
/// reference to the mail account source of its store. The folder must be in
/// a JMAP store.
///
/// # Safety
///
/// `view` must be a live mail shell view. Call on the main loop.
unsafe fn selected_folder_target(view: *mut EShellView) -> Option<(ShareRequest, *mut ESource)> {
    // SAFETY: the contract of this function. This code releases the tree,
    // the store and the outputs of `em_folder_tree_get_selected`. The store
    // is live until its release. The shell owns its registry. The caller
    // owns the returned account reference.
    unsafe {
        let tree = folder_tree_of(view)?;
        let mut store: *mut CamelStore = ptr::null_mut();
        let mut name: *mut c_char = ptr::null_mut();
        let found = em_folder_tree_get_selected(tree, &mut store, &mut name);
        g_object_unref(tree.cast());
        let path = take_string(name).filter(|_| found != GFALSE);
        if store.is_null() {
            return None;
        }
        let folders = shareable_folders_of(store);
        let uid =
            read_string(camel_service_get_uid(store.cast())).and_then(|uid| CString::new(uid).ok());
        g_object_unref(store.cast());
        let (path, folders, uid) = (path?, folders?, uid?);
        let shell = e_shell_get_default();
        let registry = if shell.is_null() {
            ptr::null_mut()
        } else {
            e_shell_get_registry(shell)
        };
        if registry.is_null() {
            return None;
        }
        let account = e_source_registry_ref_source(registry, uid.as_ptr());
        if account.is_null() {
            return None;
        }
        let parent = read_string(e_source_get_parent(account));
        let share = request::mail_folder_request(&folders, &path, parent.as_deref());
        if share.is_none() {
            g_object_unref(account.cast());
        }
        share.map(|share| (share, account))
    }
}

/// The shareable folders of `store`: the Camel path and the mailbox id of
/// each. `None` if it is not a JMAP store or it has no folder listing.
///
/// The store gives them in its `jmap-shareable-folders` property. The
/// provider can come from another build than this module, so this code
/// reads only that property, not the Rust fields of the store.
///
/// # Safety
///
/// `store` must be NULL or a live `CamelStore`. Call on the main loop.
pub unsafe fn shareable_folders_of(store: *mut CamelStore) -> Option<BTreeMap<String, String>> {
    if store.is_null() {
        return None;
    }
    let object = store.cast::<GObject>();
    // SAFETY: the contract of this function. The code checks the name and
    // the type of the property before the read. The value owns one variant
    // reference, which `g_value_unset` releases after the copy.
    unsafe {
        let class = (*object).g_type_instance.g_class.cast::<GObjectClass>();
        let pspec = g_object_class_find_property(class, PROPERTY_NAME.as_ptr());
        if pspec.is_null() || (*pspec).value_type != G_TYPE_VARIANT {
            return None;
        }
        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_VARIANT);
        g_object_get_property(object, PROPERTY_NAME.as_ptr(), &mut value);
        let folders = string_pairs(g_value_get_variant(&value));
        g_value_unset(&mut value);
        folders
    }
}

/// The pairs of an `a{ss}` variant, or `None` if `variant` is NULL or of
/// another type.
///
/// # Safety
///
/// `variant` must be NULL or a live variant.
unsafe fn string_pairs(variant: *mut glib_sys::GVariant) -> Option<BTreeMap<String, String>> {
    if variant.is_null() {
        return None;
    }
    // SAFETY: the contract of this function. Each child is a new reference,
    // which the code releases after it copies the strings.
    unsafe {
        let pairs_type = g_variant_type_new(SHAREABLE_TYPE.as_ptr());
        let matches = g_variant_is_of_type(variant, pairs_type);
        g_variant_type_free(pairs_type);
        if matches == GFALSE {
            return None;
        }
        let mut pairs = BTreeMap::new();
        for index in 0..g_variant_n_children(variant) {
            let entry = g_variant_get_child_value(variant, index);
            let path = string_child(entry, 0);
            let id = string_child(entry, 1);
            g_variant_unref(entry);
            pairs.insert(path, id);
        }
        Some(pairs)
    }
}

/// A copy of the string child at `index` of `entry`.
///
/// # Safety
///
/// `entry` must be a live variant with a string child at `index`.
unsafe fn string_child(entry: *mut glib_sys::GVariant, index: usize) -> String {
    // SAFETY: the contract of this function. The string belongs to the
    // child, which the code releases after the copy.
    unsafe {
        let child = g_variant_get_child_value(entry, index);
        let text = read_string(g_variant_get_string(child, ptr::null_mut())).unwrap_or_default();
        g_variant_unref(child);
        text
    }
}

/// A reference to the `clicked-source` of the view, if it has one.
///
/// # Safety
///
/// `view` must be a live shell view.
unsafe fn clicked_source(view: *mut EShellView) -> Option<*mut ESource> {
    // SAFETY: the view is live. Not every view has the property, so the
    // code checks for it before the read.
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

/// The share request for `source`, a collection of `kind` with the source
/// extension `extension`.
///
/// # Safety
///
/// `source` must be a live source.
unsafe fn source_request(
    source: *mut ESource,
    extension: &CStr,
    kind: CollectionKind,
) -> Option<ShareRequest> {
    // SAFETY: the source is live and owns its extensions and strings.
    unsafe {
        let backend = extension_if_present::<ESourceBackend>(source, extension)
            .and_then(|backend| read_string(e_source_backend_get_backend_name(backend)));
        let identity = extension_if_present::<ESourceResource>(source, E_SOURCE_EXTENSION_RESOURCE)
            .and_then(|resource| take_string(e_source_resource_dup_identity(resource)));
        let parent = read_string(e_source_get_parent(source));
        request::share_request(
            kind,
            backend.as_deref(),
            identity.as_deref(),
            parent.as_deref(),
            jmap_config::share_rights::may_share(source),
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

    use super::{JmapShareMenuShellExtension, Target, menu_for};
    use crate::sharing::model::CollectionKind;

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

    #[test]
    fn the_calendar_contacts_and_mail_views_get_the_item_in_their_source_menu() {
        for (view, kind, popup) in [
            (
                "addressbook",
                CollectionKind::AddressBook,
                "address-book-popup",
            ),
            ("calendar", CollectionKind::Calendar, "calendar-popup"),
            ("mail", CollectionKind::MailFolder, "mail-folder-popup"),
        ] {
            let menu = menu_for(view).unwrap_or_else(|| panic!("{view} has no menu"));
            assert_eq!(menu.kind, kind, "{view}");
            let ui = menu.ui.to_str().expect("UTF-8");
            assert!(ui.contains(&format!("<menu id='{popup}'>")), "{view}: {ui}");
            assert!(
                ui.contains(&format!("<placeholder id='{popup}-actions'>")),
                "{view}: {ui}"
            );
            let action = menu.action.to_str().expect("UTF-8");
            assert!(
                ui.contains(&format!("<item action='{action}'/>")),
                "{view}: {ui}"
            );
        }
    }

    #[test]
    fn only_the_mail_view_reads_the_folder_tree() {
        for view in ["addressbook", "calendar", "mail"] {
            let menu = menu_for(view).unwrap_or_else(|| panic!("{view} has no menu"));
            assert_eq!(
                menu.target == Target::SelectedFolder,
                view == "mail",
                "{view}"
            );
        }
    }

    #[test]
    fn views_without_own_jmap_collections_get_no_item() {
        // The collection account makes no task or memo list children.
        for view in ["tasks", "memos", ""] {
            assert!(menu_for(view).is_none(), "{view:?}");
        }
    }
}
