// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapOpenFolderShellExtension`: the mail view keeps the open folder
//! selected when another client renames it.
//!
//! The folder tree model of Evolution removes the row of a renamed folder and
//! appends a new row. GTK then selects the next row, and Evolution opens that
//! folder. Evolution selects the new row only after its own rename.
//!
//! An emission hook on `CamelStore::folder-renamed` runs before the handler
//! of the model. It reads the selected folder of each mail view. If the
//! rename moves that folder, an idle callback selects the new path.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_ulong};
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    CamelFolderInfo, CamelStore, EExtension, camel_service_get_provider, camel_store_get_type,
    e_extension_get_extensible,
};
use evo_sys::{
    EMFolderTree, EShellView, e_mail_folder_uri_build, e_shell_view_get_name,
    e_shell_view_get_shell_sidebar, e_shell_view_get_type, em_folder_tree_get_selected,
    em_folder_tree_set_selected,
};
use glib_sys::{GFALSE, GTRUE, GType, g_idle_add_full, gboolean, gpointer};
use gobject_sys::{
    G_TYPE_OBJECT, GObject, GSignalInvocationHint, GValue, g_object_get_property, g_object_unref,
    g_signal_add_emission_hook, g_signal_lookup, g_type_class_ref, g_value_dup_object,
    g_value_get_boxed, g_value_get_object, g_value_get_string, g_value_init, g_value_unset,
};
use jmap_backend_core::BACKEND_NAME;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;

pub struct OpenFolderShell;

pub type JmapOpenFolderShellExtension = ExtensionObject<OpenFolderShell>;

impl Extension for OpenFolderShell {
    const TYPE_NAME: &'static CStr = c"JmapOpenFolderShellExtension";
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

thread_local! {
    /// The mail views of this process. Only the main loop uses this list.
    static MAIL_VIEWS: RefCell<Vec<WeakBackend>> = const { RefCell::new(Vec::new()) };
}

/// Returns the new path of the selected folder `selected` after a rename of
/// `old` to `new`, or `None` if the rename does not move it.
pub fn renamed_path(selected: &str, old: &str, new: &str) -> Option<String> {
    if selected == old {
        return Some(new.to_owned());
    }
    let rest = selected.strip_prefix(old)?.strip_prefix('/')?;
    Some(format!("{new}/{rest}"))
}

unsafe fn constructed(extension: *mut EExtension) {
    // SAFETY: `extension` is live, and its extensible is the shell view.
    unsafe {
        let view: *mut EShellView = e_extension_get_extensible(extension).cast();
        if read_string(e_shell_view_get_name(view)).as_deref() != Some("mail") {
            return;
        }
        let weak = WeakBackend::new(view.cast());
        MAIL_VIEWS.with(|views| views.borrow_mut().push(weak));
    }
    install();
}

/// Adds the emission hook once. Returns the id of the hook, or 0 if the
/// store has no `folder-renamed` signal.
fn install() -> c_ulong {
    static HOOK: OnceLock<c_ulong> = OnceLock::new();
    *HOOK.get_or_init(|| {
        // SAFETY: the store type initialises itself, and the name is a
        // NUL-terminated string. The class reference is never released, as
        // for each static type.
        unsafe {
            // The class adds its signals when GLib makes the class. Before the
            // first store, the lookup finds no signal without this reference.
            g_type_class_ref(camel_store_get_type());
            let signal = g_signal_lookup(c"folder-renamed".as_ptr(), camel_store_get_type());
            if signal == 0 {
                return 0;
            }
            g_signal_add_emission_hook(signal, 0, Some(on_folder_renamed), ptr::null_mut(), None)
        }
    })
}

/// Returns TRUE if `store` belongs to this provider.
///
/// # Safety
///
/// `store` must be a live `CamelStore`.
unsafe fn is_jmap_store(store: *mut CamelStore) -> bool {
    // SAFETY: per the contract. The provider is borrowed from the store.
    unsafe {
        let provider = camel_service_get_provider(store.cast());
        !provider.is_null()
            && read_string((*provider).protocol).as_deref() == BACKEND_NAME.to_str().ok()
    }
}

/// The emission hook of `CamelStore::folder-renamed`. It runs before the
/// handler of the folder tree model.
unsafe extern "C" fn on_folder_renamed(
    _hint: *mut GSignalInvocationHint,
    n_values: u32,
    values: *const GValue,
    _data: gpointer,
) -> gboolean {
    guard("open_folder::on_folder_renamed", GTRUE, || {
        if n_values < 3 {
            return GTRUE;
        }
        // SAFETY: GLib gives the store and the two arguments of the signal:
        // the old path and the new `CamelFolderInfo`.
        unsafe {
            let store: *mut CamelStore = g_value_get_object(values).cast();
            if store.is_null() || !is_jmap_store(store) {
                return GTRUE;
            }
            let info: *const CamelFolderInfo = g_value_get_boxed(values.add(2)).cast();
            let (Some(old), false) = (
                read_string(g_value_get_string(values.add(1))),
                info.is_null(),
            ) else {
                return GTRUE;
            };
            let Some(new) = read_string((*info).full_name) else {
                return GTRUE;
            };
            MAIL_VIEWS.with(|views| {
                let mut views = views.borrow_mut();
                views.retain(|weak| weak.with_strong(|_| ()).is_some());
                for weak in views.iter() {
                    weak.with_strong(|view| keep_selection(view.cast(), store, &old, &new));
                }
            });
        }
        GTRUE
    })
}

/// Schedules the selection of the new path in the folder tree of `view` if
/// the rename moves its selected folder.
///
/// # Safety
///
/// `view` must be a live mail `EShellView`, and `store` a live `CamelStore`.
unsafe fn keep_selection(view: *mut EShellView, store: *mut CamelStore, old: &str, new: &str) {
    // SAFETY: per the contract. The tree reference from `folder_tree_of` is
    // released here, and so are the outputs of `em_folder_tree_get_selected`.
    unsafe {
        let Some(tree) = folder_tree_of(view) else {
            return;
        };
        let mut selected_store: *mut CamelStore = ptr::null_mut();
        let mut selected_name: *mut c_char = ptr::null_mut();
        let found = em_folder_tree_get_selected(tree, &mut selected_store, &mut selected_name);
        let selected = take_string(selected_name);
        let same_store = selected_store == store;
        if !selected_store.is_null() {
            g_object_unref(selected_store.cast());
        }
        let path = match selected {
            Some(selected) if found != GFALSE && same_store => renamed_path(&selected, old, new),
            _ => None,
        };
        if let Some(path) = path.and_then(|path| CString::new(path).ok()) {
            let uri = e_mail_folder_uri_build(store, path.as_ptr());
            if let Some(uri) = take_string(uri) {
                tracing::debug!("another client renamed the open folder; selecting it again");
                schedule_select(tree, uri);
            }
        }
        g_object_unref(tree.cast());
    }
}

/// Returns the folder tree of the sidebar of `view`, with a reference for
/// the caller.
///
/// # Safety
///
/// `view` must be a live mail `EShellView`.
pub(crate) unsafe fn folder_tree_of(view: *mut EShellView) -> Option<*mut EMFolderTree> {
    // SAFETY: per the contract. The sidebar of the mail view has the object
    // property "folder-tree"; the value holds its own reference until unset.
    unsafe {
        let sidebar = e_shell_view_get_shell_sidebar(view);
        if sidebar.is_null() {
            return None;
        }
        let mut value: GValue = std::mem::zeroed();
        g_value_init(&mut value, G_TYPE_OBJECT);
        g_object_get_property(sidebar.cast(), c"folder-tree".as_ptr(), &mut value);
        let tree: *mut EMFolderTree = g_value_dup_object(&value).cast();
        g_value_unset(&mut value);
        (!tree.is_null()).then_some(tree)
    }
}

/// A selection to make on the main loop after the model has the new row.
struct Select {
    tree: WeakBackend,
    uri: CString,
}

/// # Safety
///
/// `tree` must be a live `EMFolderTree`, on the main loop.
unsafe fn schedule_select(tree: *mut EMFolderTree, uri: String) {
    let Ok(uri) = CString::new(uri) else {
        return;
    };
    // SAFETY: per the contract. GLib calls `select` once and then `drop_select`.
    unsafe {
        let select = Box::new(Select {
            tree: WeakBackend::new(tree.cast::<GObject>()),
            uri,
        });
        g_idle_add_full(
            glib_sys::G_PRIORITY_DEFAULT_IDLE,
            Some(select_new_path),
            Box::into_raw(select).cast(),
            Some(drop_select),
        );
    }
}

unsafe extern "C" fn select_new_path(data: gpointer) -> gboolean {
    guard("open_folder::select_new_path", GFALSE, || {
        // SAFETY: `data` is the `Select` of `schedule_select`, alive until
        // `drop_select`.
        let select = unsafe { &*data.cast::<Select>() };
        select.tree.with_strong(|tree| {
            // SAFETY: `tree` is a live `EMFolderTree` under a strong reference.
            unsafe { em_folder_tree_set_selected(tree.cast(), select.uri.as_ptr(), GFALSE) };
        });
        GFALSE
    })
}

unsafe extern "C" fn drop_select(data: gpointer) {
    // SAFETY: `data` is the box of `schedule_select`, and GLib calls this once.
    drop(unsafe { Box::from_raw(data.cast::<Select>()) });
}

#[cfg(test)]
mod tests {
    use super::{install, renamed_path};

    /// Each mail view calls `install`. The hook goes on the
    /// `folder-renamed` signal of the store, and only one time.
    #[test]
    fn the_rename_hook_is_added_one_time() {
        let hook = install();
        assert_ne!(hook, 0, "no hook on CamelStore::folder-renamed");
        assert_eq!(install(), hook, "a second view added a second hook");
    }

    #[test]
    fn the_renamed_open_folder_gets_its_new_path() {
        assert_eq!(
            renamed_path("Projects", "Projects", "Done").as_deref(),
            Some("Done")
        );
    }

    #[test]
    fn a_subfolder_of_the_renamed_folder_moves_with_it() {
        assert_eq!(
            renamed_path("Work/Q4/Notes", "Work/Q4", "Work/Q1").as_deref(),
            Some("Work/Q1/Notes")
        );
    }

    #[test]
    fn a_different_folder_is_not_moved() {
        assert_eq!(renamed_path("Projects", "Other", "Other renamed"), None);
        assert_eq!(renamed_path("Projects2", "Projects", "Done"), None);
        assert_eq!(renamed_path("Projects", "Projects/Sub", "Done"), None);
    }
}
