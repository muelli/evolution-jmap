// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! `JmapSharingPage`: the Sharing page of the account editor for per-collection
//! JMAP address book and calendar sharing (RFC 9670).
//!
//! Pure logic lives in [`crate::sharing::model`], JMAP round trips live in
//! [`crate::sharing::io`], and principal lookup / directory-off fallback are
//! reused from [`crate::delegation`] and [`crate::delegates::io`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{CStr, c_int};
use std::ptr;
use std::sync::Arc;

use eds_sys::ESource;
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_SELECTION_BROWSE,
    GtkCellRenderer, GtkListStore, GtkTreeModel, GtkTreePath, GtkTreeSelection, GtkWidget,
    GtkWindow, e_mail_config_page_get_type, e_shell_get_default, gtk_box_new, gtk_box_pack_start,
    gtk_button_new_with_mnemonic, gtk_cell_renderer_text_new, gtk_combo_box_get_active,
    gtk_combo_box_set_active, gtk_combo_box_text_append, gtk_combo_box_text_new,
    gtk_combo_box_text_remove_all, gtk_container_add, gtk_container_set_border_width,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run,
    gtk_dialog_set_default_response, gtk_dialog_set_response_sensitive, gtk_entry_new,
    gtk_entry_set_activates_default, gtk_label_new, gtk_label_new_with_mnemonic,
    gtk_label_set_mnemonic_widget, gtk_label_set_text, gtk_label_set_xalign, gtk_list_store_clear,
    gtk_list_store_insert_with_valuesv, gtk_list_store_newv, gtk_scrolled_window_get_type,
    gtk_scrolled_window_new, gtk_tree_path_free, gtk_tree_path_get_indices_with_depth,
    gtk_tree_selection_get_selected_rows, gtk_tree_selection_set_mode, gtk_tree_view_append_column,
    gtk_tree_view_column_add_attribute, gtk_tree_view_column_new, gtk_tree_view_column_pack_start,
    gtk_tree_view_column_set_expand, gtk_tree_view_column_set_title, gtk_tree_view_get_selection,
    gtk_tree_view_new_with_model, gtk_tree_view_set_headers_visible, gtk_widget_destroy,
    gtk_widget_get_toplevel, gtk_widget_set_hexpand, gtk_widget_set_sensitive,
    gtk_widget_set_size_request, gtk_widget_set_vexpand, gtk_widget_show_all, gtk_window_get_type,
    gtk_window_set_title, gtk_window_set_transient_for,
};
use gio_sys::{
    GAsyncReadyCallback, GAsyncResult, GCancellable, GTask, g_task_new, g_task_propagate_boolean,
    g_task_return_boolean,
};
use glib_sys::{GFALSE, GTRUE, GType, g_list_free_full, gpointer};
use gobject_sys::{
    G_CONNECT_DEFAULT, G_TYPE_STRING, GObject, GObjectClass, GTypeInstance, GValue, g_object_ref,
    g_object_unref, g_signal_connect_data, g_signal_connect_object, g_type_check_instance_is_a,
    g_type_from_name, g_value_init, g_value_set_string, g_value_unset,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::{guard, log_critical};
use jmap_proto::Id;

use crate::delegates::io as delegates_io;
use crate::delegation::PrincipalSearch;
use crate::dispatch;
use crate::hold::Hold;
use crate::link::{self, AccountLink, LoadOutcome, SendSource};
use crate::page_load::{self, LoadWait, Settled, ShellChange};
use crate::sharing::io::{self, Loaded};
use crate::sharing::model::{
    self, CollectionKey, CollectionKind, GrantAccess, ShareAccess, SharedCollection,
};
use crate::widget;

const NAME: &CStr = c"JmapSharingPage";
const STATE: ObjectData<RefCell<UiState>> = ObjectData::new(c"jmap-sharing-page-state");
const BROWSE_STATE: ObjectData<(Arc<AccountLink>, *mut GtkWidget)> =
    ObjectData::new(c"jmap-sharing-add-browse-state");
const DIALOG_ENTRY: ObjectData<*mut GtkWidget> = ObjectData::new(c"jmap-sharing-dialog-entry");
const PICKER_STATE: ObjectData<RefCell<PickerState>> =
    ObjectData::new(c"jmap-sharing-picker-state");

const GTK_POLICY_NEVER: c_int = 2;
const GTK_POLICY_AUTOMATIC: c_int = 1;
const GTK_TREE_VIEW_COLUMN_FIXED: c_int = 2;
const TEXT_COLUMN_WIDTH: c_int = 160;
const PICKER_HEIGHT: c_int = 180;

const COLUMN_PERSON: c_int = 0;
const COLUMN_ACCESS: c_int = 1;
const PICKER_COLUMN_NAME: c_int = 0;
const PICKER_COLUMN_EMAIL: c_int = 1;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr =
    N_(c"This account’s server does not offer address book or calendar sharing.");
const NO_COLLECTIONS: &CStr = N_(c"No address books or calendars to share.");
const NO_SHARES: &CStr = N_(c"Not shared with anyone yet.");
const CANNOT_SHARE: &CStr = N_(c"Sharing cannot be changed for this item.");
const OFFLINE: &CStr = N_(c"You are offline. Sharing cannot be read until you reconnect.");
// TRANSLATORS: %1$s is the reason the server gave.
const LOAD_FAILED: &CStr = N_(c"Sharing settings could not be read: %1$s");
// TRANSLATORS: %1$s is the reason the server gave.
const ADD_FAILED: &CStr = N_(c"The share could not be added: %1$s");
// TRANSLATORS: %1$s is the reason the server gave.
const CHANGE_FAILED: &CStr = N_(c"The share could not be changed: %1$s");
// TRANSLATORS: %1$s is the reason the server gave.
const REMOVE_FAILED: &CStr = N_(c"The share could not be removed: %1$s");

const COLLECTION_LABEL: &CStr = N_(c"_Address book or calendar:");
// TRANSLATORS: %1$s is the name of an address book.
const BOOK_ITEM_FORMAT: &CStr = N_(c"Address Book: %1$s");
// TRANSLATORS: %1$s is the name of a calendar.
const CALENDAR_ITEM_FORMAT: &CStr = N_(c"Calendar: %1$s");

const SHARES_LIST_NAME: &CStr = N_(c"Shared with");
const PERSON_COLUMN_TITLE: &CStr = N_(c"Person");
const ACCESS_COLUMN_TITLE: &CStr = N_(c"Access");

const ADD_LABEL: &CStr = N_(c"_Add…");
const ADD_CONFIRM_LABEL: &CStr = N_(c"_Add");
const ADD_DIALOG_TITLE: &CStr = N_(c"Add Share");
const CHANGE_LABEL: &CStr = N_(c"C_hange…");
const CHANGE_CONFIRM_LABEL: &CStr = N_(c"_Change");
const CHANGE_DIALOG_TITLE: &CStr = N_(c"Change Share");
const REMOVE_LABEL: &CStr = N_(c"_Remove");

const PERSON_LABEL: &CStr = N_(c"_Person:");
const ACCESS_LABEL: &CStr = N_(c"A_ccess:");
const FIND_LABEL: &CStr = N_(c"_Find…");

const PICKER_DIALOG_TITLE: &CStr = N_(c"Find Person");
const PICKER_SEARCH_LABEL: &CStr = N_(c"_Search:");
const PICKER_SEARCH_BUTTON: &CStr = N_(c"Search");
const PICKER_PICK_LABEL: &CStr = N_(c"Se_lect");
const PICKER_NAME_COLUMN_TITLE: &CStr = N_(c"Name");
const PICKER_EMAIL_COLUMN_TITLE: &CStr = N_(c"Email");
const PICKER_NO_RESULTS: &CStr = N_(c"No people matched.");
const PICKER_NOT_SUPPORTED: &CStr =
    N_(c"This server does not support directory search. Enter the person’s ID directly.");
const PICKER_SEARCHING: &CStr = N_(c"Searching…");
// TRANSLATORS: %1$s is the reason the server gave.
const PICKER_SEARCH_FAILED: &CStr = N_(c"The search failed: %1$s");

const GRANT_ACCESS_CHOICES: [GrantAccess; 2] = [GrantAccess::ReadOnly, GrantAccess::ReadWrite];

fn grant_access_label(access: GrantAccess) -> String {
    translate(match access {
        GrantAccess::ReadOnly => N_(c"Read-only"),
        GrantAccess::ReadWrite => N_(c"Read and write"),
    })
}

fn share_access_label(access: ShareAccess) -> String {
    translate(match access {
        ShareAccess::ReadOnly => N_(c"Read-only"),
        ShareAccess::ReadWrite => N_(c"Read and write"),
        ShareAccess::FreeBusyOnly => N_(c"Free/busy only"),
        ShareAccess::Other => N_(c"Custom"),
    })
}

fn collection_combo_label(collection: &SharedCollection) -> String {
    let format = match collection.kind {
        CollectionKind::AddressBook => BOOK_ITEM_FORMAT,
        CollectionKind::Calendar => CALENDAR_ITEM_FORMAT,
    };
    translate_with(format, &[&collection.name])
}

fn grant_access_at(index: c_int) -> GrantAccess {
    usize::try_from(index)
        .ok()
        .and_then(|i| GRANT_ACCESS_CHOICES.get(i))
        .copied()
        .unwrap_or(GrantAccess::ReadOnly)
}

fn grant_combo_index(access: GrantAccess) -> c_int {
    GRANT_ACCESS_CHOICES
        .iter()
        .position(|choice| *choice == access)
        .and_then(|i| c_int::try_from(i).ok())
        .unwrap_or(0)
}

struct ShareDraft {
    person: String,
    person_editable: bool,
    access: GrantAccess,
}

struct UiState {
    /// The account source and the wait for the shell.
    load: LoadWait,
    link: Option<Arc<AccountLink>>,
    status: *mut GtkWidget,
    collection_combo: *mut GtkWidget,
    view: *mut GtkWidget,
    store: *mut GtkListStore,
    add: *mut GtkWidget,
    change: *mut GtkWidget,
    remove: *mut GtkWidget,
    collections: Vec<SharedCollection>,
    labels: BTreeMap<Id, String>,
    selected_collection: Option<usize>,
    rebuilding_combo: bool,
    busy: bool,
    offline: bool,
}

struct PickerState {
    link: Arc<AccountLink>,
    status: *mut GtkWidget,
    view: *mut GtkWidget,
    store: *mut GtkListStore,
    search_entry: *mut GtkWidget,
    search_button: *mut GtkWidget,
    pick: *mut GtkWidget,
    principals: Vec<Id>,
}

unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
    // SAFETY: `page` is a live `JmapSharingPage`; STATE is set in instance_init.
    unsafe { STATE.get(page) }
}

pub struct SharingPage;

// SAFETY: parent is GtkScrolledWindow, sizes come from the type system, and
// state lives in qdata.
unsafe impl ObjectSubclass for SharingPage {
    const NAME: &'static CStr = NAME;
    type Instance = GTypeInstance;
    type Class = GObjectClass;

    fn parent_type() -> GType {
        // SAFETY: initializes GtkScrolledWindow GType.
        unsafe { gtk_scrolled_window_get_type() }
    }

    fn type_sizes() -> TypeSizes {
        TypeSizes::of_parent(Self::parent_type())
    }

    fn interfaces() -> Vec<InterfaceDecl> {
        vec![InterfaceDecl::filled_by::<PageInterface>()]
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: GObject passes a freshly initialized instance.
        unsafe { build_widgets(instance.cast::<GObject>()) };
    }
}

struct PageInterface;

// SAFETY: fills `EMailConfigPageInterface` vtable slots for SharingPage.
unsafe impl InterfaceImpl for PageInterface {
    type Vtable = EMailConfigPageInterface;

    fn gtype() -> GType {
        // SAFETY: initializes EMailConfigPage GType.
        unsafe { e_mail_config_page_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: page copy of EMailConfigPageInterface.
        let vtable = unsafe { &mut *vtable };
        vtable.title = translate_static(N_(c"Sharing"));
        vtable.sort_order = 553;
        vtable.submit = Some(submit);
        vtable.submit_finish = Some(submit_finish);
    }
}

unsafe fn add_text_column(view: *mut GtkWidget, title: &'static CStr, column: c_int, expand: bool) {
    // SAFETY: view is a live GtkTreeView; it takes ownership of column and renderer.
    unsafe {
        let renderer: *mut GtkCellRenderer = gtk_cell_renderer_text_new();
        let tree_column = gtk_tree_view_column_new();
        gtk_tree_view_column_set_title(tree_column, translate_static(title));
        gtk_tree_view_column_set_expand(tree_column, widget::flag(expand));
        if expand {
            widget::set_enum_named(tree_column.cast(), c"sizing", GTK_TREE_VIEW_COLUMN_FIXED);
            widget::set_int_named(tree_column.cast(), c"fixed-width", TEXT_COLUMN_WIDTH);
            widget::set_enum_named(renderer.cast(), c"ellipsize", widget::PANGO_ELLIPSIZE_END);
        }
        gtk_tree_view_column_pack_start(tree_column, renderer, GTRUE);
        gtk_tree_view_column_add_attribute(tree_column, renderer, c"text".as_ptr(), column);
        gtk_tree_view_append_column(view.cast(), tree_column);
    }
}

unsafe fn append_two_column_row(store: *mut GtkListStore, first: &str, second: &str) {
    let first = cstring_lossy(first);
    let second = cstring_lossy(second);
    let mut columns = [0, 1];
    // SAFETY: store is a live 2-string-column GtkListStore; GValues are initialized and unset.
    unsafe {
        let mut values: [GValue; 2] = [std::mem::zeroed(), std::mem::zeroed()];
        for (value, text) in values.iter_mut().zip([&first, &second]) {
            g_value_init(value, G_TYPE_STRING);
            g_value_set_string(value, text.as_ptr());
        }
        gtk_list_store_insert_with_valuesv(
            store,
            ptr::null_mut(),
            -1,
            columns.as_mut_ptr(),
            values.as_mut_ptr(),
            2,
        );
        for value in values.iter_mut() {
            g_value_unset(value);
        }
    }
}

unsafe fn row_of(path: *mut GtkTreePath) -> Option<usize> {
    let mut depth: c_int = 0;
    // SAFETY: path is a live GtkTreePath.
    let indices = unsafe { gtk_tree_path_get_indices_with_depth(path, &mut depth) };
    if indices.is_null() || depth < 1 {
        return None;
    }
    // SAFETY: depth >= 1 guarantees index 0 is in bounds.
    usize::try_from(unsafe { *indices }).ok()
}

unsafe extern "C" fn free_tree_path(data: gpointer) {
    // SAFETY: owns the GtkTreePath from gtk_tree_selection_get_selected_rows.
    unsafe { gtk_tree_path_free(data.cast::<GtkTreePath>()) };
}

unsafe fn selected_row(selection: *mut GtkTreeSelection) -> Option<usize> {
    let mut model: *mut GtkTreeModel = ptr::null_mut();
    // SAFETY: selection is live; list and paths are freed via g_list_free_full.
    unsafe {
        let rows = gtk_tree_selection_get_selected_rows(selection, &mut model);
        if rows.is_null() {
            return None;
        }
        let first = (*rows).data.cast::<GtkTreePath>();
        let row = (!first.is_null()).then(|| row_of(first)).flatten();
        g_list_free_full(rows, Some(free_tree_path));
        row
    }
}

unsafe fn set_status(status: *mut GtkWidget, text: &str) {
    let text = cstring_lossy(text);
    // SAFETY: status is a live GtkLabel.
    unsafe { gtk_label_set_text(status.cast(), text.as_ptr()) };
}

unsafe fn update_sensitivity(cell: &RefCell<UiState>) {
    let (collection_combo, view, add, change, remove, interactive, can_add, can_edit) = {
        let ui = cell.borrow();
        let active = !ui.busy && !ui.offline && ui.link.is_some();
        let collection = ui
            .selected_collection
            .and_then(|idx| ui.collections.get(idx));
        // SAFETY: ui.view is a live GtkTreeView child of the page.
        let selected = unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) };
        let has_link = ui.link.is_some() && !ui.busy;
        (
            ui.collection_combo,
            ui.view,
            ui.add,
            ui.change,
            ui.remove,
            active && !ui.collections.is_empty(),
            model::can_add_share(collection, has_link, ui.offline),
            model::can_edit_row(collection, selected, has_link, ui.offline),
        )
    };
    // SAFETY: all widgets are live children of the page; no RefCell borrow is held.
    unsafe {
        gtk_widget_set_sensitive(collection_combo, widget::flag(interactive));
        gtk_widget_set_sensitive(view, widget::flag(interactive));
        gtk_widget_set_sensitive(add, widget::flag(can_add));
        gtk_widget_set_sensitive(change, widget::flag(can_edit));
        gtk_widget_set_sensitive(remove, widget::flag(can_edit));
    }
}

/// Refreshes the share list and status label for the currently selected
/// collection. Does not overwrite an error message when `preserve_status` is
/// true.
unsafe fn refresh_selected_collection(cell: &RefCell<UiState>, preserve_status: bool) {
    let (store, status, rows, status_text) = {
        let ui = cell.borrow();
        let collection = ui
            .selected_collection
            .and_then(|idx| ui.collections.get(idx));
        let rows: Vec<(String, String)> = match collection {
            Some(c) => c
                .shares
                .iter()
                .map(|entry| {
                    (
                        model::display_principal(&entry.principal_id, &ui.labels).to_owned(),
                        share_access_label(entry.access),
                    )
                })
                .collect(),
            None => Vec::new(),
        };
        let status_text = if ui.offline {
            translate(OFFLINE)
        } else {
            match collection {
                None => translate(NO_COLLECTIONS),
                Some(c) if !c.may_share => translate(CANNOT_SHARE),
                Some(c) if c.shares.is_empty() => translate(NO_SHARES),
                Some(_) => String::new(),
            }
        };
        (ui.store, ui.status, rows, status_text)
    };
    // SAFETY: store and status are live children; no RefCell borrow is held.
    unsafe {
        gtk_list_store_clear(store);
        for (person, access) in rows {
            append_two_column_row(store, &person, &access);
        }
        if !preserve_status {
            set_status(status, &status_text);
        }
        update_sensitivity(cell);
    }
}

/// Rebuilds the collection selector from `loaded`, preserving `preferred` when
/// still present, and refreshes the share list.
unsafe fn fill_loaded(cell: &RefCell<UiState>, loaded: &Loaded, preferred: Option<&CollectionKey>) {
    let selected = model::selected_index_for(&loaded.collections, preferred);
    let combo_items: Vec<String> = loaded
        .collections
        .iter()
        .map(collection_combo_label)
        .collect();
    let combo = {
        let mut ui = cell.borrow_mut();
        ui.collections = loaded.collections.clone();
        ui.labels = loaded.labels.clone();
        ui.selected_collection = selected;
        ui.rebuilding_combo = true;
        ui.collection_combo
    };
    // SAFETY: combo is a live GtkComboBoxText; rebuilding_combo guards signal reentry.
    unsafe {
        gtk_combo_box_text_remove_all(combo.cast());
        for label in &combo_items {
            let text = cstring_lossy(label);
            gtk_combo_box_text_append(combo.cast(), ptr::null(), text.as_ptr());
        }
        if let Some(index) = selected
            && let Ok(index) = c_int::try_from(index)
        {
            gtk_combo_box_set_active(combo.cast(), index);
        }
    }
    cell.borrow_mut().rebuilding_combo = false;
    // SAFETY: no borrow held; widgets are live.
    unsafe { refresh_selected_collection(cell, false) };
}

unsafe fn build_widgets(page: *mut GObject) {
    // SAFETY: page is freshly initialized; shell singleton is NULL or live.
    unsafe { build_widgets_with(page, e_shell_get_default().cast()) };
}

unsafe fn build_widgets_with(page: *mut GObject, shell: *mut GObject) {
    // SAFETY: page is a freshly initialized GtkScrolledWindow.
    unsafe {
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = gtk_label_new(ptr::null());
        gtk_label_set_xalign(status.cast(), 0.0);
        widget::set_bool_named(status.cast(), c"wrap", true);
        widget::set_enum_named(status.cast(), c"wrap-mode", widget::PANGO_WRAP_WORD_CHAR);
        widget::set_accessible_role(status.cast(), evo_sys::ATK_ROLE_STATUSBAR);
        gtk_box_pack_start(content.cast(), status, GFALSE, GFALSE, 0);
        set_status(status, &translate(CONTACTING));

        let selector_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let selector_label = gtk_label_new_with_mnemonic(translate_static(COLLECTION_LABEL));
        let collection_combo = gtk_combo_box_text_new();
        gtk_label_set_mnemonic_widget(selector_label.cast(), collection_combo);
        gtk_widget_set_hexpand(collection_combo, GTRUE);
        gtk_widget_set_sensitive(collection_combo, GFALSE);
        gtk_box_pack_start(selector_row.cast(), selector_label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(selector_row.cast(), collection_combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), selector_row, GFALSE, GFALSE, 0);

        let mut column_types = [G_TYPE_STRING, G_TYPE_STRING];
        let store = gtk_list_store_newv(2, column_types.as_mut_ptr());
        let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
        g_object_unref(store.cast());
        gtk_tree_view_set_headers_visible(view.cast(), GTRUE);
        widget::set_accessible_name(view.cast(), &translate(SHARES_LIST_NAME));
        add_text_column(view, PERSON_COLUMN_TITLE, COLUMN_PERSON, true);
        add_text_column(view, ACCESS_COLUMN_TITLE, COLUMN_ACCESS, false);
        gtk_widget_set_hexpand(view, GTRUE);
        gtk_widget_set_vexpand(view, GTRUE);
        gtk_widget_set_sensitive(view, GFALSE);
        gtk_box_pack_start(content.cast(), view, GTRUE, GTRUE, 0);

        let selection = gtk_tree_view_get_selection(view.cast());
        gtk_tree_selection_set_mode(selection, GTK_SELECTION_BROWSE);

        let buttons = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        gtk_box_pack_start(content.cast(), buttons, GFALSE, GFALSE, 0);

        let add = gtk_button_new_with_mnemonic(translate_static(ADD_LABEL));
        gtk_box_pack_start(buttons.cast(), add, GFALSE, GFALSE, 0);
        gtk_widget_set_sensitive(add, GFALSE);

        let change = gtk_button_new_with_mnemonic(translate_static(CHANGE_LABEL));
        gtk_box_pack_start(buttons.cast(), change, GFALSE, GFALSE, 0);
        gtk_widget_set_sensitive(change, GFALSE);

        let remove = gtk_button_new_with_mnemonic(translate_static(REMOVE_LABEL));
        gtk_box_pack_start(buttons.cast(), remove, GFALSE, GFALSE, 0);
        gtk_widget_set_sensitive(remove, GFALSE);

        gtk_widget_show_all(page.cast());

        if !shell.is_null() {
            for signal in [c"notify::online", c"notify::network-available"] {
                g_signal_connect_object(
                    shell.cast(),
                    signal.as_ptr(),
                    gcallback(
                        on_shell_online_changed
                            as unsafe extern "C" fn(*mut GObject, gpointer, gpointer),
                    ),
                    page.cast(),
                    G_CONNECT_DEFAULT,
                );
            }
        }

        STATE.set(
            page,
            RefCell::new(UiState {
                load: LoadWait::default(),
                link: None,
                status,
                collection_combo,
                view,
                store,
                add,
                change,
                remove,
                collections: Vec::new(),
                labels: BTreeMap::new(),
                selected_collection: None,
                rebuilding_combo: false,
                busy: false,
                offline: false,
            }),
        );

        g_signal_connect_data(
            collection_combo.cast(),
            c"changed".as_ptr(),
            gcallback(on_collection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            selection.cast(),
            c"changed".as_ptr(),
            gcallback(on_selection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            add.cast(),
            c"clicked".as_ptr(),
            gcallback(on_add as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            change.cast(),
            c"clicked".as_ptr(),
            gcallback(on_change as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            remove.cast(),
            c"clicked".as_ptr(),
            gcallback(on_remove as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            view.cast(),
            c"row-activated".as_ptr(),
            gcallback(
                on_row_activated
                    as unsafe extern "C" fn(
                        *mut GObject,
                        *mut GtkTreePath,
                        *mut evo_sys::GtkTreeViewColumn,
                        gpointer,
                    ),
            ),
            page.cast(),
            None,
            0,
        );
    }
}

/// Applies a change of the shell state. A page with no link that waits for
/// the shell starts its load when the shell goes online.
///
/// # Safety
///
/// `page` must be a live page. Call on the main loop.
unsafe fn apply_offline_change(page: *mut GObject, offline: bool) {
    // SAFETY: the page is live, per the contract of this function.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    let change = {
        let mut ui = cell.borrow_mut();
        let ui = &mut *ui;
        ui.load
            .shell_change(ui.link.is_some(), &mut ui.offline, offline)
    };
    match change {
        ShellChange::Ignore => return,
        ShellChange::Reload => {
            // SAFETY: the page is live, and this runs on the main loop.
            unsafe { start_load(page) };
            return;
        }
        ShellChange::Apply => {}
    }
    tracing::trace!(offline, "sharing: page offline state changed");
    // SAFETY: widgets are live and no borrow is held.
    unsafe { refresh_selected_collection(cell, false) };
}

unsafe extern "C" fn on_shell_online_changed(
    _shell: *mut GObject,
    _pspec: gpointer,
    page: gpointer,
) {
    guard("JmapSharingPage::shell-notify", (), || {
        // SAFETY: called on the GTK main loop.
        let offline = unsafe { link::shell_is_offline() };
        // SAFETY: page is live; dispose disconnects g_signal_connect_object.
        unsafe { apply_offline_change(page.cast(), offline) };
    });
}

unsafe extern "C" fn on_collection_changed(combo: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::collection-changed", (), || {
        // SAFETY: page is live because its child emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().rebuilding_combo {
            return;
        }
        // SAFETY: combo is the live GtkComboBoxText.
        let active = unsafe { gtk_combo_box_get_active(combo.cast()) };
        let selected = usize::try_from(active)
            .ok()
            .filter(|&i| i < cell.borrow().collections.len());
        cell.borrow_mut().selected_collection = selected;
        // SAFETY: widgets are live; no borrow is held.
        unsafe { refresh_selected_collection(cell, false) };
    });
}

unsafe extern "C" fn on_selection_changed(_selection: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::selection-changed", (), || {
        // SAFETY: page is live because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: widgets are live.
        unsafe { update_sensitivity(cell) };
    });
}

unsafe fn build_share_dialog(
    page: *mut GObject,
    title: &'static CStr,
    confirm_label: &'static CStr,
    draft: &ShareDraft,
) -> (
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
) {
    // SAFETY: page is live; caller owns and destroys returned dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(title));
        let toplevel = gtk_widget_get_toplevel(page.cast());
        if !toplevel.is_null()
            && g_type_check_instance_is_a(toplevel.cast::<GTypeInstance>(), gtk_window_get_type())
                != GFALSE
        {
            gtk_window_set_transient_for(dialog.cast(), toplevel.cast::<GtkWindow>());
        }
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Cancel")),
            GTK_RESPONSE_CANCEL,
        );
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(confirm_label),
            GTK_RESPONSE_OK,
        );
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let content_area = gtk_dialog_get_content_area(dialog.cast());
        gtk_container_set_border_width(content_area.cast(), 12);
        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(content_area.cast(), content);

        let person_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let person_label = gtk_label_new_with_mnemonic(translate_static(PERSON_LABEL));
        let person_entry = gtk_entry_new();
        gtk_entry_set_activates_default(person_entry.cast(), GTRUE);
        widget::set_text(person_entry.cast(), &draft.person);
        gtk_label_set_mnemonic_widget(person_label.cast(), person_entry);
        gtk_widget_set_hexpand(person_entry, GTRUE);
        gtk_box_pack_start(person_row.cast(), person_label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(person_row.cast(), person_entry, GTRUE, GTRUE, 0);

        let find = gtk_button_new_with_mnemonic(translate_static(FIND_LABEL));
        gtk_box_pack_start(person_row.cast(), find, GFALSE, GFALSE, 0);
        if !draft.person_editable {
            gtk_widget_set_sensitive(person_entry, GFALSE);
            gtk_widget_set_sensitive(find, GFALSE);
        } else if let Some(link) = state(page).and_then(|cell| cell.borrow().link.clone()) {
            BROWSE_STATE.set(dialog.cast(), (link, person_entry));
            g_signal_connect_data(
                find.cast(),
                c"clicked".as_ptr(),
                gcallback(on_browse as unsafe extern "C" fn(*mut GObject, gpointer)),
                dialog.cast(),
                None,
                0,
            );
        } else {
            gtk_widget_set_sensitive(find, GFALSE);
        }
        gtk_box_pack_start(content.cast(), person_row, GFALSE, GFALSE, 0);

        let access_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let access_label = gtk_label_new_with_mnemonic(translate_static(ACCESS_LABEL));
        let access_combo = gtk_combo_box_text_new();
        for choice in GRANT_ACCESS_CHOICES {
            let text = cstring_lossy(&grant_access_label(choice));
            gtk_combo_box_text_append(access_combo.cast(), ptr::null(), text.as_ptr());
        }
        gtk_combo_box_set_active(access_combo.cast(), grant_combo_index(draft.access));
        gtk_label_set_mnemonic_widget(access_label.cast(), access_combo);
        gtk_widget_set_hexpand(access_combo, GTRUE);
        gtk_box_pack_start(access_row.cast(), access_label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(access_row.cast(), access_combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), access_row, GFALSE, GFALSE, 0);

        DIALOG_ENTRY.set(dialog.cast(), person_entry);
        g_signal_connect_data(
            person_entry.cast(),
            c"changed".as_ptr(),
            gcallback(on_dialog_person_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        let valid = model::is_valid_person_input(&draft.person);
        gtk_dialog_set_response_sensitive(dialog.cast(), GTK_RESPONSE_OK, widget::flag(valid));

        (dialog, person_entry, access_combo, find)
    }
}

unsafe extern "C" fn on_dialog_person_changed(_entry: *mut GObject, dialog: gpointer) {
    guard("JmapSharingPage::dialog-person-changed", (), || {
        // SAFETY: dialog is live because its entry emitted.
        let Some(&entry) = (unsafe { DIALOG_ENTRY.get(dialog.cast::<GObject>()) }) else {
            return;
        };
        // SAFETY: entry and dialog are live.
        let valid = model::is_valid_person_input(&unsafe { widget::get_text(entry.cast()) });
        // SAFETY: the dialog is live, because its entry emitted.
        unsafe {
            gtk_dialog_set_response_sensitive(dialog.cast(), GTK_RESPONSE_OK, widget::flag(valid));
        }
    });
}

unsafe fn build_picker_dialog(
    parent_dialog: *mut GtkWidget,
) -> (
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkListStore,
    *mut GtkWidget,
) {
    // SAFETY: parent_dialog is live; caller owns and destroys returned dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(PICKER_DIALOG_TITLE));
        gtk_window_set_transient_for(dialog.cast(), parent_dialog.cast::<GtkWindow>());
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Cancel")),
            GTK_RESPONSE_CANCEL,
        );
        let pick = gtk_dialog_add_button(
            dialog.cast(),
            translate_static(PICKER_PICK_LABEL),
            GTK_RESPONSE_OK,
        );
        gtk_widget_set_sensitive(pick, GFALSE);
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let content_area = gtk_dialog_get_content_area(dialog.cast());
        gtk_container_set_border_width(content_area.cast(), 12);
        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(content_area.cast(), content);

        let search_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let search_label = gtk_label_new_with_mnemonic(translate_static(PICKER_SEARCH_LABEL));
        let search_entry = gtk_entry_new();
        gtk_label_set_mnemonic_widget(search_label.cast(), search_entry);
        gtk_widget_set_hexpand(search_entry, GTRUE);
        let search_button = gtk_button_new_with_mnemonic(translate_static(PICKER_SEARCH_BUTTON));
        gtk_box_pack_start(search_row.cast(), search_label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(search_row.cast(), search_entry, GTRUE, GTRUE, 0);
        gtk_box_pack_start(search_row.cast(), search_button, GFALSE, GFALSE, 0);
        gtk_box_pack_start(content.cast(), search_row, GFALSE, GFALSE, 0);

        let status = gtk_label_new(ptr::null());
        gtk_label_set_xalign(status.cast(), 0.0);
        widget::set_bool_named(status.cast(), c"wrap", true);
        widget::set_enum_named(status.cast(), c"wrap-mode", widget::PANGO_WRAP_WORD_CHAR);
        widget::set_accessible_role(status.cast(), evo_sys::ATK_ROLE_STATUSBAR);
        gtk_box_pack_start(content.cast(), status, GFALSE, GFALSE, 0);

        let scroller = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
        widget::set_enum_named(scroller.cast(), c"hscrollbar-policy", GTK_POLICY_NEVER);
        widget::set_enum_named(scroller.cast(), c"vscrollbar-policy", GTK_POLICY_AUTOMATIC);
        gtk_widget_set_size_request(scroller, -1, PICKER_HEIGHT);
        gtk_box_pack_start(content.cast(), scroller, GTRUE, GTRUE, 0);

        let mut column_types = [G_TYPE_STRING, G_TYPE_STRING];
        let store = gtk_list_store_newv(2, column_types.as_mut_ptr());
        let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
        g_object_unref(store.cast());
        gtk_tree_view_set_headers_visible(view.cast(), GTRUE);
        widget::set_accessible_name(view.cast(), &translate(PICKER_DIALOG_TITLE));
        add_text_column(view, PICKER_NAME_COLUMN_TITLE, PICKER_COLUMN_NAME, true);
        add_text_column(view, PICKER_EMAIL_COLUMN_TITLE, PICKER_COLUMN_EMAIL, true);
        let selection = gtk_tree_view_get_selection(view.cast());
        gtk_tree_selection_set_mode(selection, GTK_SELECTION_BROWSE);
        gtk_container_add(scroller.cast(), view);

        (
            dialog,
            search_entry,
            search_button,
            status,
            view,
            store,
            pick,
        )
    }
}

unsafe fn ask_for_principal(parent_dialog: *mut GtkWidget, link: Arc<AccountLink>) -> Option<Id> {
    // SAFETY: parent_dialog is live; picker dialog is destroyed before return.
    unsafe {
        let (dialog, search_entry, search_button, status, view, store, pick) =
            build_picker_dialog(parent_dialog);
        PICKER_STATE.set(
            dialog.cast(),
            RefCell::new(PickerState {
                link,
                status,
                view,
                store,
                search_entry,
                search_button,
                pick,
                principals: Vec::new(),
            }),
        );
        g_signal_connect_data(
            search_button.cast(),
            c"clicked".as_ptr(),
            gcallback(on_picker_search as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            search_entry.cast(),
            c"activate".as_ptr(),
            gcallback(on_picker_search as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        let selection = gtk_tree_view_get_selection(view.cast());
        g_signal_connect_data(
            selection.cast(),
            c"changed".as_ptr(),
            gcallback(on_picker_selection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );

        gtk_widget_show_all(dialog);
        let response = gtk_dialog_run(dialog.cast());
        let result = (response == GTK_RESPONSE_OK)
            .then(|| PICKER_STATE.get(dialog.cast()))
            .flatten()
            .and_then(|cell| {
                let ui = cell.borrow();
                let selection = gtk_tree_view_get_selection(ui.view.cast());
                selected_row(selection).and_then(|row| ui.principals.get(row).cloned())
            });
        gtk_widget_destroy(dialog);
        result
    }
}

unsafe extern "C" fn on_browse(_button: *mut GObject, dialog: gpointer) {
    guard("JmapSharingPage::find", (), || {
        // SAFETY: dialog is live because its Find button emitted.
        let Some((link, entry)) = (unsafe { BROWSE_STATE.get(dialog.cast::<GObject>()) })
            .map(|(link, entry)| (link.clone(), *entry))
        else {
            return;
        };
        // SAFETY: picker is transient for dialog and destroys itself before return.
        if let Some(principal_id) = unsafe { ask_for_principal(dialog.cast::<GtkWidget>(), link) } {
            // SAFETY: entry is a live child of dialog.
            unsafe { widget::set_text(entry.cast(), principal_id.as_str()) };
        }
    });
}

unsafe extern "C" fn on_picker_search(_emitter: *mut GObject, dialog: gpointer) {
    guard("JmapSharingPicker::search", (), || {
        let dialog = dialog.cast::<GObject>();
        // SAFETY: picker dialog is live.
        let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
            return;
        };
        let (link, text, search_entry, search_button, status) = {
            let ui = cell.borrow();
            // SAFETY: search_entry is a live child of picker.
            let text = unsafe { widget::get_text(ui.search_entry.cast()) };
            (
                ui.link.clone(),
                text,
                ui.search_entry,
                ui.search_button,
                ui.status,
            )
        };
        // SAFETY: widgets are live.
        unsafe {
            gtk_widget_set_sensitive(search_entry, GFALSE);
            gtk_widget_set_sensitive(search_button, GFALSE);
            set_status(status, &translate(PICKER_SEARCHING));
        }
        // Reuses `delegates::io::search` for `Principal/query` and directory-off fallback.
        let work = move || delegates_io::search(&link, &text);
        let finish = |dialog: *mut GObject, outcome: Result<PrincipalSearch, String>| {
            // SAFETY: dialog is kept alive by dispatch::spawn_for.
            unsafe { apply_picker_outcome(dialog, outcome) };
        };
        // SAFETY: dialog is live.
        unsafe { dispatch::spawn_for(dialog, work, finish) };
    });
}

unsafe fn apply_picker_outcome(dialog: *mut GObject, outcome: Result<PrincipalSearch, String>) {
    // SAFETY: dialog is live.
    let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
        return;
    };
    let (store, status, search_entry, search_button) = {
        let ui = cell.borrow();
        (ui.store, ui.status, ui.search_entry, ui.search_button)
    };
    // SAFETY: store is live; no borrow held.
    unsafe { gtk_list_store_clear(store) };
    cell.borrow_mut().principals.clear();
    let (text, refused) = match outcome {
        Ok(PrincipalSearch::Found(principals)) => {
            for principal in principals {
                let Some(id) = principal.id.clone() else {
                    continue;
                };
                // SAFETY: store is live.
                unsafe {
                    append_two_column_row(
                        store,
                        &principal.name,
                        principal.email.as_deref().unwrap_or(""),
                    );
                }
                cell.borrow_mut().principals.push(id);
            }
            let text = if cell.borrow().principals.is_empty() {
                translate(PICKER_NO_RESULTS)
            } else {
                String::new()
            };
            (text, false)
        }
        Ok(PrincipalSearch::QueryRefused) => (translate(PICKER_NOT_SUPPORTED), true),
        Err(message) => (translate_with(PICKER_SEARCH_FAILED, &[&message]), false),
    };
    // SAFETY: widgets are live.
    unsafe {
        set_status(status, &text);
        gtk_widget_set_sensitive(search_entry, widget::flag(!refused));
        gtk_widget_set_sensitive(search_button, widget::flag(!refused));
    }
}

unsafe extern "C" fn on_picker_selection_changed(_selection: *mut GObject, dialog: gpointer) {
    guard("JmapSharingPicker::selection-changed", (), || {
        let dialog = dialog.cast::<GObject>();
        // SAFETY: picker dialog is live.
        let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
            return;
        };
        let (view, pick) = {
            let ui = cell.borrow();
            (ui.view, ui.pick)
        };
        // SAFETY: view and pick are live children.
        let selected = unsafe { selected_row(gtk_tree_view_get_selection(view.cast())) };
        // SAFETY: `pick` is a live child of the picker, which is live.
        unsafe { gtk_widget_set_sensitive(pick, widget::flag(selected.is_some())) };
    });
}

unsafe fn ask_for_share(
    page: *mut GObject,
    title: &'static CStr,
    confirm_label: &'static CStr,
    draft: &ShareDraft,
) -> Option<ShareDraft> {
    // SAFETY: page is live; dialog is destroyed before return.
    unsafe {
        let (dialog, person_entry, access_combo, _find) =
            build_share_dialog(page, title, confirm_label, draft);
        gtk_widget_show_all(dialog);
        let response = gtk_dialog_run(dialog.cast());
        let result = (response == GTK_RESPONSE_OK)
            .then(|| widget::get_text(person_entry.cast()).trim().to_owned())
            .filter(|person| !person.is_empty())
            .map(|person| ShareDraft {
                person,
                person_editable: draft.person_editable,
                access: grant_access_at(gtk_combo_box_get_active(access_combo.cast())),
            });
        gtk_widget_destroy(dialog);
        result
    }
}

unsafe fn apply_write_outcome(
    page: *mut GObject,
    outcome: Result<Loaded, String>,
    preferred: CollectionKey,
    failed: &CStr,
    action: &'static str,
) {
    // SAFETY: page is live.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    cell.borrow_mut().busy = false;
    match outcome {
        Ok(loaded) => {
            tracing::trace!(action, "sharing: action written");
            // SAFETY: widgets are live; no borrow held.
            unsafe { fill_loaded(cell, &loaded, Some(&preferred)) };
        }
        Err(message) => {
            tracing::trace!(action, "sharing: action failed");
            let text = translate_with(failed, &[&message]);
            let status = cell.borrow().status;
            // SAFETY: widgets are live.
            unsafe {
                set_status(status, &text);
                update_sensitivity(cell);
            }
        }
    }
}

unsafe extern "C" fn on_add(_button: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::add", (), || {
        // SAFETY: page is live; Hold keeps it alive across the modal dialog.
        let hold = unsafe { Hold::new(page.cast()) };
        // SAFETY: the page is live. `hold` keeps its state alive across the modal dialog,
        // and this code reads it after the dialog only when the page is not disposed.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        let (link, key) = {
            let ui = cell.borrow();
            let Some(link) = ui.link.clone() else {
                return;
            };
            let Some(collection) = ui
                .selected_collection
                .and_then(|idx| ui.collections.get(idx))
                .filter(|c| c.may_share)
            else {
                return;
            };
            (link, collection.key())
        };
        let draft = ShareDraft {
            person: String::new(),
            person_editable: true,
            access: GrantAccess::ReadOnly,
        };
        // SAFETY: page is live on the main thread.
        let answer =
            unsafe { ask_for_share(page.cast(), ADD_DIALOG_TITLE, ADD_CONFIRM_LABEL, &draft) };
        if hold.disposed() {
            return;
        }
        let Some(result) = answer else {
            return;
        };
        cell.borrow_mut().busy = true;
        // SAFETY: widgets are live.
        unsafe { update_sensitivity(cell) };
        tracing::trace!(action = "add", "sharing: action started");
        let preferred = key.clone();
        let work = move || io::add_share(&link, key.kind, &key.id, &result.person, result.access);
        let finish = move |page: *mut GObject, outcome: Result<Loaded, String>| {
            // SAFETY: page is live via dispatch::spawn_for.
            unsafe { apply_write_outcome(page, outcome, preferred, ADD_FAILED, "add") };
        };
        // SAFETY: page is live.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

unsafe extern "C" fn on_change(_button: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::change", (), || {
        // SAFETY: page is live.
        unsafe { act_change(page.cast()) };
    });
}

unsafe extern "C" fn on_row_activated(
    _view: *mut GObject,
    _path: *mut GtkTreePath,
    _column: *mut evo_sys::GtkTreeViewColumn,
    page: gpointer,
) {
    guard("JmapSharingPage::row-activated", (), || {
        // SAFETY: page is live.
        unsafe { act_change(page.cast()) };
    });
}

/// Asks for the new access of the selected share, then writes it.
///
/// # Safety
///
/// `page` must be a live `JmapSharingPage`, on the main thread.
unsafe fn act_change(page: *mut GObject) {
    // SAFETY: page is live; Hold keeps it alive across the modal dialog.
    let hold = unsafe { Hold::new(page) };
    // SAFETY: the page is live. `hold` keeps its state alive across the modal dialog,
    // and this code reads it after the dialog only when the page is not disposed.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    let (link, key, principal_id, person_display, access) = {
        let ui = cell.borrow();
        let Some(link) = ui.link.clone() else {
            return;
        };
        let Some(collection) = ui
            .selected_collection
            .and_then(|idx| ui.collections.get(idx))
            .filter(|c| c.may_share)
        else {
            return;
        };
        // SAFETY: ui.view is live.
        let Some(row) = (unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) })
        else {
            return;
        };
        let Some(entry) = collection.shares.get(row) else {
            return;
        };
        let person_display = model::display_principal(&entry.principal_id, &ui.labels).to_owned();
        (
            link,
            collection.key(),
            entry.principal_id.clone(),
            person_display,
            entry.access.default_grant(),
        )
    };
    let draft = ShareDraft {
        person: person_display,
        person_editable: false,
        access,
    };
    // SAFETY: page is live on the main thread.
    let answer = unsafe { ask_for_share(page, CHANGE_DIALOG_TITLE, CHANGE_CONFIRM_LABEL, &draft) };
    if hold.disposed() {
        return;
    }
    let Some(result) = answer else {
        return;
    };
    cell.borrow_mut().busy = true;
    // SAFETY: widgets are live.
    unsafe { update_sensitivity(cell) };
    tracing::trace!(action = "change", "sharing: action started");
    let preferred = key.clone();
    let work = move || io::set_share(&link, key.kind, &key.id, &principal_id, result.access);
    let finish = move |page: *mut GObject, outcome: Result<Loaded, String>| {
        // SAFETY: page is live via dispatch::spawn_for.
        unsafe { apply_write_outcome(page, outcome, preferred, CHANGE_FAILED, "change") };
    };
    // SAFETY: page is live.
    unsafe { dispatch::spawn_for(page, work, finish) };
}

unsafe extern "C" fn on_remove(_button: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::remove", (), || {
        // SAFETY: page is live.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        let (link, key, principal_id) = {
            let ui = cell.borrow();
            let Some(link) = ui.link.clone() else {
                return;
            };
            let Some(collection) = ui
                .selected_collection
                .and_then(|idx| ui.collections.get(idx))
                .filter(|c| c.may_share)
            else {
                return;
            };
            // SAFETY: ui.view is live.
            let Some(row) = (unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) })
            else {
                return;
            };
            let Some(entry) = collection.shares.get(row) else {
                return;
            };
            (link, collection.key(), entry.principal_id.clone())
        };
        cell.borrow_mut().busy = true;
        // SAFETY: widgets are live.
        unsafe { update_sensitivity(cell) };
        tracing::trace!(action = "remove", "sharing: action started");
        let preferred = key.clone();
        let work = move || io::remove_share(&link, key.kind, &key.id, &principal_id);
        let finish = move |page: *mut GObject, outcome: Result<Loaded, String>| {
            // SAFETY: page is live via dispatch::spawn_for.
            unsafe { apply_write_outcome(page, outcome, preferred, REMOVE_FAILED, "remove") };
        };
        // SAFETY: page is live.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

/// Creates a `JmapSharingPage` for `connect_source` and starts its initial
/// asynchronous load.
///
/// # Safety
///
/// `connect_source` must be a live `ESource`.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: NAME is a static NUL-terminated C string.
    let gtype = unsafe { g_type_from_name(NAME.as_ptr()) };
    if gtype == 0 {
        log_critical("JmapSharingPage: not registered; was the module loaded?");
        return ptr::null_mut();
    }
    // SAFETY: type is registered; floating ref is sunk by notebook_add_page.
    let page = unsafe {
        gobject_sys::g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null())
    };
    if page.is_null() {
        return ptr::null_mut();
    }

    // SAFETY: source is live; SendSource releases the ref when dropped.
    let page_source = unsafe { SendSource::adopt(g_object_ref(connect_source.cast()).cast()) };
    // SAFETY: page is live.
    if let Some(cell) = unsafe { state(page) } {
        cell.borrow_mut().load.set_source(page_source);
    }
    // SAFETY: page is live, and `create` runs on the main loop.
    unsafe { start_load(page) };

    page.cast()
}

/// Starts the load of the page from its source. If the shell is offline, the
/// answer is [`LoadOutcome::Offline`] and no network call runs.
///
/// # Safety
///
/// `page` must be a live page. Call on the main loop.
unsafe fn start_load(page: *mut GObject) {
    // SAFETY: the page is live, per the contract of this function.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    let Some(source) = cell.borrow().load.source() else {
        return;
    };
    let load = |link: AccountLink| io::load(&link).map(|loaded| (Arc::new(link), loaded));
    let finish = |page: *mut GObject, outcome| {
        // SAFETY: `with_strong` gives the live page.
        unsafe { apply_outcome(page, outcome) };
    };
    // SAFETY: `page` is live, and this runs on the main loop, per the contract.
    unsafe { page_load::spawn_load(page, source, load, finish) };
}

unsafe fn apply_outcome(page: *mut GObject, outcome: LoadOutcome<(Arc<AccountLink>, Loaded)>) {
    // SAFETY: page is live.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    // SAFETY: the load answer arrives on the main loop.
    match unsafe { page_load::settle(outcome) } {
        Settled::Loaded((link, loaded)) if loaded.offered => {
            cell.borrow_mut().link = Some(link);
            // SAFETY: widgets are live; no borrow held.
            unsafe { fill_loaded(cell, &loaded, None) };
            // The shell can go offline during the load. Its handler finds
            // no link then, so read the state again.
            // SAFETY: this runs on the main loop, and the page is live.
            unsafe {
                let offline = link::shell_is_offline();
                apply_offline_change(page, offline);
            }
        }
        Settled::Loaded(_) => {
            let status = cell.borrow().status;
            // SAFETY: status is live.
            unsafe { set_status(status, &translate(NOT_OFFERED)) };
        }
        Settled::Retry => {
            // SAFETY: page is live, and this runs on the main loop.
            unsafe { start_load(page) };
        }
        Settled::Offline => {
            let status = {
                let mut ui = cell.borrow_mut();
                ui.load.wait();
                ui.status
            };
            // SAFETY: status is live.
            unsafe { set_status(status, &translate(OFFLINE)) };
        }
        Settled::Failed(message) => {
            let text = translate_with(LOAD_FAILED, &[&message]);
            let status = cell.borrow().status;
            // SAFETY: status is live.
            unsafe { set_status(status, &text) };
        }
    }
}

unsafe extern "C" fn submit(
    page: *mut EMailConfigPage,
    cancellable: *mut GCancellable,
    callback: GAsyncReadyCallback,
    user_data: gpointer,
) {
    guard("JmapSharingPage::submit", (), || {
        // SAFETY: page is live; completes the GTask immediately.
        let task = unsafe { g_task_new(page.cast(), cancellable, callback, user_data) };
        // SAFETY: `task` is the new task. This completes it and releases the local reference.
        unsafe {
            g_task_return_boolean(task, GTRUE);
            g_object_unref(task.cast());
        }
    });
}

unsafe extern "C" fn submit_finish(
    _page: *mut EMailConfigPage,
    result: *mut GAsyncResult,
    error: *mut *mut glib_sys::GError,
) -> glib_sys::gboolean {
    guard("JmapSharingPage::submit_finish", GFALSE, || {
        // SAFETY: result is the GTask created by submit.
        unsafe { g_task_propagate_boolean(result.cast::<GTask>(), error) }
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, c_char};

    use evo_sys::{
        gtk_container_get_border_width, gtk_dialog_get_content_area,
        gtk_dialog_get_widget_for_response, gtk_label_get_text, gtk_scrolled_window_get_type,
        gtk_window_get_default_widget,
    };
    use gobject_sys::g_type_is_a;
    use jmap_backend_core::subclass::register_static;
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::principals::Principal;

    use super::*;
    use crate::gtk_test_main::pump_until;
    use crate::link::ShellOffline;
    use crate::session_cache::AccountFeatures;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
    }

    fn label_text(label: *mut GtkWidget) -> String {
        // SAFETY: label is a live GtkLabel.
        let ptr = unsafe { gtk_label_get_text(label.cast()) };
        if ptr.is_null() {
            String::new()
        } else {
            // SAFETY: NUL-terminated string owned by GtkLabel.
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    }

    #[test]
    fn sharing_page_registers_and_implements_mail_config_page() {
        let gtype = register_static::<SharingPage>();
        assert_ne!(gtype, 0);
        // SAFETY: registered GTypes.
        unsafe {
            assert_ne!(g_type_is_a(gtype, gtk_scrolled_window_get_type()), 0);
            assert_ne!(g_type_is_a(gtype, e_mail_config_page_get_type()), 0);
        }
    }

    #[test]
    fn grant_access_round_trips_through_combo_index() {
        for choice in GRANT_ACCESS_CHOICES {
            assert_eq!(grant_access_at(grant_combo_index(choice)), choice);
        }
        assert_eq!(grant_access_at(-1), GrantAccess::ReadOnly);
    }

    #[test]
    fn share_dialog_validates_person_and_enforces_hig_layout() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<SharingPage>();
            // SAFETY: widgets created and destroyed on the GTK thread.
            unsafe {
                let page = gobject_sys::g_object_new_with_properties(
                    gtype,
                    0,
                    ptr::null_mut(),
                    ptr::null(),
                );
                let add_draft = ShareDraft {
                    person: String::new(),
                    person_editable: true,
                    access: GrantAccess::ReadOnly,
                };
                let (dialog, entry, access_combo, _find) =
                    build_share_dialog(page, ADD_DIALOG_TITLE, ADD_CONFIRM_LABEL, &add_draft);
                let content_area = gtk_dialog_get_content_area(dialog.cast());
                assert_eq!(gtk_container_get_border_width(content_area.cast()), 12);
                let ok_button = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);
                assert_eq!(gtk_window_get_default_widget(dialog.cast()), ok_button);
                assert_eq!(gtk_widget_get_sensitive(ok_button), GFALSE);

                widget::set_text(entry.cast(), "bob@example.com");
                assert_eq!(gtk_widget_get_sensitive(ok_button), GTRUE);
                assert_eq!(
                    grant_access_at(gtk_combo_box_get_active(access_combo.cast())),
                    GrantAccess::ReadOnly
                );
                gtk_widget_destroy(dialog);

                let change_draft = ShareDraft {
                    person: "Bob <bob@example.com>".to_string(),
                    person_editable: false,
                    access: GrantAccess::ReadWrite,
                };
                let (dialog, entry, access_combo, find) = build_share_dialog(
                    page,
                    CHANGE_DIALOG_TITLE,
                    CHANGE_CONFIRM_LABEL,
                    &change_draft,
                );
                let ok_button = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);
                assert_eq!(gtk_widget_get_sensitive(entry), GFALSE);
                assert_eq!(gtk_widget_get_sensitive(find), GFALSE);
                assert_eq!(gtk_widget_get_sensitive(ok_button), GTRUE);
                assert_eq!(
                    grant_access_at(gtk_combo_box_get_active(access_combo.cast())),
                    GrantAccess::ReadWrite
                );
                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page.cast());
            }
        });
    }

    #[test]
    fn page_switches_collections_and_picker_handles_directory_off_fallback() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let (book_id, cal_id, bob_id) = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                let book_id = account.seed_address_book("Personal", false);
                let cal_id = account.seed_calendar("Work", false);
                let bob_id = account
                    .seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
                (book_id, cal_id, bob_id)
            };
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features = AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = io::set_share(
                &link,
                CollectionKind::AddressBook,
                &book_id,
                &bob_id,
                GrantAccess::ReadWrite,
            )
            .unwrap();
            let _ = cal_id;

            let gtype = register_static::<SharingPage>();
            // SAFETY: GTK widgets constructed and destroyed on test thread.
            unsafe {
                let page = gobject_sys::g_object_new_with_properties(
                    gtype,
                    0,
                    ptr::null_mut(),
                    ptr::null(),
                );
                apply_outcome(page, LoadOutcome::Loaded((link.clone(), loaded)));
                let cell = state(page).unwrap();
                let (combo, status, add) = {
                    let ui = cell.borrow();
                    (ui.collection_combo, ui.status, ui.add)
                };
                assert_eq!(label_text(status), "");
                assert_eq!(gtk_widget_get_sensitive(add), GTRUE);

                // Switch to the unshared Work calendar (index 1).
                gtk_combo_box_set_active(combo.cast(), 1);
                assert_eq!(label_text(status), translate(NO_SHARES));

                // Going offline disables Add and updates status.
                apply_offline_change(page, true);
                assert_eq!(gtk_widget_get_sensitive(add), GFALSE);
                assert_eq!(label_text(status), translate(OFFLINE));

                // Picker handles directory-off fallback cleanly.
                let parent = gtk_dialog_new();
                let (picker, search_entry, search_button, picker_status, view, store, pick) =
                    build_picker_dialog(parent);
                PICKER_STATE.set(
                    picker.cast(),
                    RefCell::new(PickerState {
                        link,
                        status: picker_status,
                        view,
                        store,
                        search_entry,
                        search_button,
                        pick,
                        principals: Vec::new(),
                    }),
                );
                apply_picker_outcome(picker.cast(), Ok(PrincipalSearch::QueryRefused));
                assert_eq!(label_text(picker_status), translate(PICKER_NOT_SUPPORTED));
                assert_eq!(gtk_widget_get_sensitive(search_entry), GFALSE);
                assert_eq!(gtk_widget_get_sensitive(search_button), GFALSE);

                gtk_widget_destroy(picker);
                gtk_widget_destroy(parent);
                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// A page for an account on `server`, with its source and no load.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn page_for(server: &MockServer, uid: &str) -> *mut GObject {
        use crate::link::connect_account_tests::{account_source, mock_port};

        let source = account_source(
            uid,
            Some("127.0.0.1"),
            mock_port(server),
            None,
            "plain/password",
        );
        let gtype = register_static::<SharingPage>();
        // SAFETY: the type is registered, and the page is new.
        unsafe {
            let page =
                gobject_sys::g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            state(page).unwrap().borrow_mut().load.set_source(source);
            page
        }
    }

    /// A page that the user opened offline loads when the shell goes online.
    /// Before, it showed the offline note until the user closed the editor.
    #[test]
    fn a_page_opened_offline_loads_when_the_shell_goes_online() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            seed_one_book(&server);
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:sharing-cold-offline");
                let cell = state(page).unwrap();
                let status = cell.borrow().status;

                let shell = ShellOffline::set(true);
                start_load(page);
                assert!(
                    pump_until(|| label_text(status) == translate(OFFLINE)),
                    "no offline note on a page opened offline"
                );

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let text = label_text(status);
                let add = gtk_widget_get_sensitive(cell.borrow().add);
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the page did not load after the shell went online");
                assert_ne!(text, translate(OFFLINE), "the offline note stayed");
                assert_eq!(add, GTRUE, "Add stayed locked after the load");
            }
        });
    }

    /// A load that ends after the shell went offline gives a locked page.
    /// Before, Add was usable and a click gave a network error.
    #[test]
    fn a_load_that_ends_after_the_shell_went_offline_locks_the_page() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            seed_one_book(&server);
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:sharing-offline-during-load");
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(false);
                start_load(page);
                drop(shell);
                let _shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let (status, add) = {
                    let ui = cell.borrow();
                    (ui.status, ui.add)
                };
                let text = label_text(status);
                let add = gtk_widget_get_sensitive(add);
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the load did not end");
                assert_eq!(add, GFALSE, "Add is usable while the shell is offline");
                assert_eq!(text, translate(OFFLINE), "no offline note after the load");
            }
        });
    }

    /// One address book, so that the server offers something to share.
    fn seed_one_book(server: &MockServer) {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_address_book("Personal", false);
    }
}
