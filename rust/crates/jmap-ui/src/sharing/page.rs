// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapSharingPage`: the Sharing page of the account editor for per-collection
//! JMAP mail folder, address book and calendar sharing (RFC 9670).
//!
//! Pure logic lives in [`crate::sharing::model`], JMAP round trips live in
//! [`crate::sharing::io`], and principal lookup / directory-off fallback are
//! reused from [`crate::delegation`] and [`crate::delegates::io`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{CStr, c_int};
use std::ptr;
use std::sync::Arc;

use eds_sys::{ESource, e_source_get_uid};
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_SELECTION_BROWSE,
    GtkListStore, GtkTreeModel, GtkTreePath, GtkWidget, GtkWindow, e_mail_config_page_get_type,
    gtk_box_new, gtk_box_pack_start, gtk_button_new_with_mnemonic, gtk_combo_box_get_active,
    gtk_combo_box_set_active, gtk_combo_box_text_append, gtk_combo_box_text_new,
    gtk_combo_box_text_remove_all, gtk_container_add, gtk_container_set_border_width,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_run,
    gtk_dialog_set_default_response, gtk_dialog_set_response_sensitive, gtk_entry_new,
    gtk_entry_set_activates_default, gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget,
    gtk_list_store_clear, gtk_list_store_newv, gtk_notebook_get_type, gtk_notebook_page_num,
    gtk_notebook_set_current_page, gtk_scrolled_window_get_type, gtk_tree_selection_set_mode,
    gtk_tree_view_get_selection, gtk_tree_view_new_with_model, gtk_tree_view_set_headers_visible,
    gtk_widget_get_parent, gtk_widget_get_toplevel, gtk_widget_set_hexpand,
    gtk_widget_set_sensitive, gtk_widget_set_vexpand, gtk_widget_show_all, gtk_window_get_type,
    gtk_window_set_title, gtk_window_set_transient_for,
};
use glib_sys::{GFALSE, GTRUE, GType, g_idle_add_full, gboolean, gpointer};
use gobject_sys::{
    G_TYPE_STRING, GObject, GObjectClass, GTypeInstance, g_object_unref, g_signal_connect_data,
    g_type_check_instance_is_a,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_proto::Id;

use crate::delegation::{WRITTEN_RELOAD_FAILED, WriteError};
use crate::dispatch;
use crate::hold::Hold;
#[cfg(test)]
use crate::link::LoadOutcome;
use crate::link::{self, AccountLink, SendSource};
use crate::page_load::{self, LoadWait, LoadedPage, ShellChange};
use crate::person_picker::{self, PickerTexts};
use crate::share_menu::request;
use crate::sharing::io::{self, Loaded};
use crate::sharing::model::{
    self, CollectionKey, CollectionKind, GrantAccess, ShareAccess, SharedCollection,
};
use crate::status_bar::{StatusBar, StatusKind};
use crate::tree_list::{add_text_column, append_text_row, selected_row};
use crate::widget;

const NAME: &CStr = c"JmapSharingPage";
const STATE: ObjectData<RefCell<UiState>> = ObjectData::new(c"jmap-sharing-page-state");
const DIALOG_ENTRY: ObjectData<*mut GtkWidget> = ObjectData::new(c"jmap-sharing-dialog-entry");

const GTK_POLICY_NEVER: c_int = 2;

const COLUMN_PERSON: c_int = 0;
const COLUMN_ACCESS: c_int = 1;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr =
    N_(c"This account’s server does not offer mail folder, address book or calendar sharing.");
const NO_COLLECTIONS: &CStr = N_(c"No mail folders, address books or calendars to share.");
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

const COLLECTION_LABEL: &CStr = N_(c"_Item to share:");
// TRANSLATORS: %1$s is the name of an address book.
const BOOK_ITEM_FORMAT: &CStr = N_(c"Address Book: %1$s");
// TRANSLATORS: %1$s is the name of a calendar.
const CALENDAR_ITEM_FORMAT: &CStr = N_(c"Calendar: %1$s");
// TRANSLATORS: %1$s is the path of a mail folder, for example "Inbox/Projects".
const MAIL_FOLDER_ITEM_FORMAT: &CStr = N_(c"Mail Folder: %1$s");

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
const PICKER_NO_RESULTS: &CStr = N_(c"No people matched.");
const PICKER_NOT_SUPPORTED: &CStr =
    N_(c"This server does not support directory search. Enter the person’s ID directly.");
static PICKER_TEXTS: PickerTexts = PickerTexts {
    title: PICKER_DIALOG_TITLE,
    no_results: PICKER_NO_RESULTS,
    not_supported: PICKER_NOT_SUPPORTED,
};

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
        CollectionKind::MailFolder => MAIL_FOLDER_ITEM_FORMAT,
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
    /// The principal that the user picked with Find.
    picked: Option<Id>,
    person_editable: bool,
    access: GrantAccess,
}

pub(crate) struct UiState {
    /// The account source and the wait for the shell.
    load: LoadWait,
    link: Option<Arc<AccountLink>>,
    status: StatusBar,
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
    /// The collection that "Share…" asked for. The first load selects it.
    requested: Option<CollectionKey>,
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
        vtable.submit = Some(page_load::submit_nothing);
        vtable.submit_finish = Some(page_load::submit_nothing_finish);
    }
}

/// True when the page can start a write: it has a link, it is online, and no
/// other write is in flight.
fn writable(ui: &UiState) -> bool {
    ui.link.is_some() && !ui.offline && !ui.busy
}

unsafe fn update_sensitivity(cell: &RefCell<UiState>) {
    let (collection_combo, view, add, change, remove, interactive, can_add, can_edit) = {
        let ui = cell.borrow();
        let active = writable(&ui);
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
    let (store, status, rows, status_text, status_kind) = {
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
        let (status_text, status_kind) = if ui.offline {
            (translate(OFFLINE), StatusKind::Warning)
        } else {
            match collection {
                None => (translate(NO_COLLECTIONS), StatusKind::Info),
                Some(c) if !c.may_share => (translate(CANNOT_SHARE), StatusKind::Info),
                Some(c) if c.shares.is_empty() => (translate(NO_SHARES), StatusKind::Info),
                Some(_) => (String::new(), StatusKind::Info),
            }
        };
        (ui.store, ui.status, rows, status_text, status_kind)
    };
    // SAFETY: store and status are live children; no RefCell borrow is held.
    unsafe {
        gtk_list_store_clear(store);
        for (person, access) in rows {
            append_text_row(store, [&person, &access]);
        }
        if !preserve_status {
            status.set(&status_text, status_kind);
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
    unsafe { build_widgets_with(page, link::default_shell()) };
}

unsafe fn build_widgets_with(page: *mut GObject, shell: *mut GObject) {
    // SAFETY: page is a freshly initialized GtkScrolledWindow.
    unsafe {
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = StatusBar::build(content.cast());
        status.set(&translate(CONTACTING), StatusKind::Info);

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

        page_load::connect_shell::<SharingPage>(page, shell);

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
                requested: None,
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
        gtk_box_pack_start(content.cast(), person_row, GFALSE, GFALSE, 0);
        if !draft.person_editable {
            gtk_widget_set_sensitive(person_entry, GFALSE);
            gtk_widget_set_sensitive(find, GFALSE);
        } else if let Some(link) = state(page).and_then(|cell| cell.borrow().link.clone()) {
            person_picker::connect_find(dialog, find, person_entry, content, link, &PICKER_TEXTS);
        } else {
            gtk_widget_set_sensitive(find, GFALSE);
        }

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
        let hold = Hold::new(dialog.cast());
        gtk_widget_show_all(dialog);
        let response = gtk_dialog_run(dialog.cast());
        let result = (response == GTK_RESPONSE_OK)
            .then(|| widget::get_text(person_entry.cast()).trim().to_owned())
            .filter(|person| !person.is_empty())
            .map(|person| ShareDraft {
                person,
                picked: person_picker::picked(person_entry),
                person_editable: draft.person_editable,
                access: grant_access_at(gtk_combo_box_get_active(access_combo.cast())),
            });
        hold.destroy();
        result
    }
}

unsafe fn apply_write_outcome(
    page: *mut GObject,
    outcome: Result<Loaded, WriteError<Loaded>>,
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
        Err(error) => {
            let (text, kind) = match error {
                WriteError::Refused { reason, .. } => {
                    tracing::trace!(action, "sharing: action failed");
                    (translate_with(failed, &[&reason]), StatusKind::Error)
                }
                WriteError::ReloadFailed(reason) => {
                    tracing::trace!(action, "sharing: action written, reload failed");
                    (
                        translate_with(WRITTEN_RELOAD_FAILED, &[&reason]),
                        StatusKind::Warning,
                    )
                }
            };
            let status = cell.borrow().status;
            // SAFETY: widgets are live.
            unsafe {
                status.set(&text, kind);
                update_sensitivity(cell);
            }
        }
    }
}

unsafe extern "C" fn on_add(_button: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::add", (), || {
        // SAFETY: page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapSharingPage::add", |page| act_add(page))
        };
    });
}

/// The body of [`on_add`], after the signal returns.
///
/// # Safety
///
/// `page` must be a live `JmapSharingPage`, on the main thread.
unsafe fn act_add(page: *mut GObject) {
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
            picked: None,
            person_editable: true,
            access: GrantAccess::ReadOnly,
        };
        // SAFETY: page is live on the main thread.
        let answer =
            unsafe { ask_for_share(page.cast(), ADD_DIALOG_TITLE, ADD_CONFIRM_LABEL, &draft) };
        if hold.disposed() {
            return;
        }
        // The shell can go offline, or a write can start, while the dialog runs.
        if !writable(&cell.borrow()) {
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
        let work = move || match &result.picked {
            Some(id) => io::set_share(&link, key.kind, &key.id, id, result.access),
            None => io::add_share(&link, key.kind, &key.id, &result.person, result.access),
        };
        let finish = move |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
            // SAFETY: page is live via dispatch::spawn_for.
            unsafe { apply_write_outcome(page, outcome, preferred, ADD_FAILED, "add") };
        };
        // SAFETY: page is live.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

unsafe extern "C" fn on_change(_button: *mut GObject, page: gpointer) {
    guard("JmapSharingPage::change", (), || {
        // SAFETY: page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapSharingPage::change", |page| {
                act_change(page)
            })
        };
    });
}

unsafe extern "C" fn on_row_activated(
    _view: *mut GObject,
    _path: *mut GtkTreePath,
    _column: *mut evo_sys::GtkTreeViewColumn,
    page: gpointer,
) {
    guard("JmapSharingPage::row-activated", (), || {
        // SAFETY: page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapSharingPage::change", |page| {
                act_change(page)
            })
        };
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
        picked: None,
        person_editable: false,
        access,
    };
    // SAFETY: page is live on the main thread.
    let answer = unsafe { ask_for_share(page, CHANGE_DIALOG_TITLE, CHANGE_CONFIRM_LABEL, &draft) };
    if hold.disposed() {
        return;
    }
    // The shell can go offline, or a write can start, while the dialog runs.
    if !writable(&cell.borrow()) {
        return;
    }
    let Some(result) = answer else {
        return;
    };
    // The dialog shows free/busy, write-own and other rights as one of two
    // choices. An unchanged choice keeps the rights on the server.
    if result.access == access {
        return;
    }
    cell.borrow_mut().busy = true;
    // SAFETY: widgets are live.
    unsafe { update_sensitivity(cell) };
    tracing::trace!(action = "change", "sharing: action started");
    let preferred = key.clone();
    let work = move || io::set_share(&link, key.kind, &key.id, &principal_id, result.access);
    let finish = move |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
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
        let finish = move |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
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
/// `connect_source` must be a live `ESource`. Call on the main loop.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: the contract of this function.
    let page = unsafe { page_load::create::<SharingPage>(connect_source) };
    // SAFETY: the source is live, per the contract. It owns its uid.
    let uid = unsafe { read_string(e_source_get_uid(connect_source)) };
    let requested = uid.as_deref().and_then(request::take_for);
    if let Some(key) = requested
        && !page.is_null()
    {
        // SAFETY: `page` is the live new page, on the main loop.
        unsafe {
            if let Some(cell) = state(page.cast()) {
                cell.borrow_mut().requested = Some(key);
            }
            show_when_idle(page.cast());
        }
    }
    page
}

/// Makes `page` the current page of its notebook from an idle callback.
/// The editor adds the page to its notebook after `create` returns.
///
/// # Safety
///
/// `page` must be a live widget. Call on the main loop.
unsafe fn show_when_idle(page: *mut GObject) {
    // SAFETY: `page` is live, per the contract. The idle owns the box.
    unsafe {
        let weak = Box::new(WeakBackend::new(page));
        g_idle_add_full(
            glib_sys::G_PRIORITY_DEFAULT_IDLE,
            Some(show_page),
            Box::into_raw(weak).cast(),
            Some(drop_weak),
        );
    }
}

unsafe extern "C" fn show_page(data: gpointer) -> gboolean {
    guard("sharing::show_page", GFALSE, || {
        // SAFETY: `data` is the box of `show_when_idle`, alive until `drop_weak`.
        let weak = unsafe { &*data.cast::<WeakBackend>() };
        weak.with_strong(|page| {
            // SAFETY: `with_strong` holds a reference to the page for this call.
            unsafe {
                let page: *mut GtkWidget = page.cast();
                let notebook = gtk_widget_get_parent(page);
                if notebook.is_null()
                    || g_type_check_instance_is_a(notebook.cast(), gtk_notebook_get_type())
                        == GFALSE
                {
                    return;
                }
                let number = gtk_notebook_page_num(notebook.cast(), page);
                if number >= 0 {
                    gtk_notebook_set_current_page(notebook.cast(), number);
                }
            }
        });
        GFALSE
    })
}

unsafe extern "C" fn drop_weak(data: gpointer) {
    // SAFETY: the box of `show_when_idle`; GLib calls this once.
    drop(unsafe { Box::from_raw(data.cast::<WeakBackend>()) });
}

impl LoadedPage for SharingPage {
    type State = UiState;
    type Loaded = (Arc<AccountLink>, Loaded);
    type Context = ();

    const NAME: &'static CStr = NAME;
    const LOG_NAME: &'static str = "sharing";
    const NOT_OFFERED: &'static CStr = NOT_OFFERED;
    const OFFLINE: &'static CStr = OFFLINE;
    const LOAD_FAILED: &'static CStr = LOAD_FAILED;

    unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
        // SAFETY: the contract of this method.
        unsafe { state(page) }
    }

    fn load_wait(ui: &mut UiState) -> &mut LoadWait {
        &mut ui.load
    }

    fn shell_change(ui: &mut UiState, offline: bool) -> ShellChange {
        ui.load
            .shell_change(ui.link.is_some(), &mut ui.offline, offline)
    }

    fn status(ui: &UiState) -> StatusBar {
        ui.status
    }

    unsafe fn context(_source: &SendSource) {}

    fn load(link: AccountLink) -> Result<Self::Loaded, String> {
        io::load(&link).map(|loaded| (Arc::new(link), loaded))
    }

    unsafe fn fill(
        _page: *mut GObject,
        cell: &RefCell<UiState>,
        (link, loaded): Self::Loaded,
        _context: &(),
    ) -> bool {
        if !loaded.offered {
            return false;
        }
        let requested = {
            let mut ui = cell.borrow_mut();
            ui.link = Some(link);
            ui.requested.take()
        };
        // SAFETY: widgets are live; no borrow held.
        unsafe { fill_loaded(cell, &loaded, requested.as_ref()) };
        true
    }

    unsafe fn show_offline(_page: *mut GObject, cell: &RefCell<UiState>, _offline: bool) {
        // SAFETY: widgets are live and no borrow is held.
        unsafe { refresh_selected_collection(cell, false) };
    }
}

#[cfg(test)]
unsafe fn start_load(page: *mut GObject) {
    // SAFETY: the contract of `page_load::start_load`.
    unsafe { page_load::start_load::<SharingPage>(page) }
}

#[cfg(test)]
unsafe fn apply_outcome(page: *mut GObject, outcome: LoadOutcome<(Arc<AccountLink>, Loaded)>) {
    // SAFETY: the contract of `page_load::apply_outcome`.
    unsafe { page_load::apply_outcome::<SharingPage>(page, outcome, &()) }
}

#[cfg(test)]
unsafe fn apply_offline_change(page: *mut GObject, offline: bool) {
    // SAFETY: the contract of `page_load::apply_offline_change`.
    unsafe { page_load::apply_offline_change::<SharingPage>(page, offline) }
}

#[cfg(test)]
mod tests {
    use evo_sys::gtk_widget_destroy;
    use std::ffi::{CStr, c_char};

    use evo_sys::{
        GTK_MESSAGE_ERROR, GTK_MESSAGE_WARNING, gtk_container_get_border_width,
        gtk_dialog_get_content_area, gtk_dialog_get_widget_for_response,
        gtk_info_bar_get_message_type, gtk_label_get_text, gtk_scrolled_window_get_type,
        gtk_window_get_default_widget,
    };
    use gobject_sys::g_type_is_a;
    use jmap_backend_core::subclass::register_static;
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::principals::Principal;

    use super::*;
    use crate::delegation::PrincipalSearch;
    use crate::gtk_test_main::{PAGE_KEPT_AND_NO_WRITE, close_editor_during_dialog, pump_until};
    use crate::link::ShellOffline;
    use crate::session_cache::AccountFeatures;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> glib_sys::gboolean;
        fn gtk_window_list_toplevels() -> *mut glib_sys::GList;
        fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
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
    fn a_mail_folder_shows_its_path_in_the_selector() {
        let folder = SharedCollection {
            kind: CollectionKind::MailFolder,
            id: Id::new("M-projects"),
            name: "Inbox/Projects".to_owned(),
            may_share: true,
            shares: Vec::new(),
        };
        assert_eq!(
            collection_combo_label(&folder),
            "Mail Folder: Inbox/Projects"
        );
    }

    /// The add and change dialog lists each access level with its own name.
    #[test]
    fn the_access_choices_of_the_dialog_have_their_own_names() {
        assert_eq!(grant_access_label(GrantAccess::ReadOnly), "Read-only");
        assert_eq!(grant_access_label(GrantAccess::ReadWrite), "Read and write");
    }

    /// The share list shows the access of each share with its own name.
    #[test]
    fn the_share_list_names_the_access_of_each_share() {
        assert_eq!(share_access_label(ShareAccess::ReadOnly), "Read-only");
        assert_eq!(share_access_label(ShareAccess::ReadWrite), "Read and write");
        assert_eq!(
            share_access_label(ShareAccess::FreeBusyOnly),
            "Free/busy only"
        );
        assert_eq!(share_access_label(ShareAccess::Other), "Custom");
    }

    #[test]
    fn grant_access_round_trips_through_combo_index() {
        for choice in GRANT_ACCESS_CHOICES {
            assert_eq!(grant_access_at(grant_combo_index(choice)), choice);
        }
        assert_eq!(grant_access_at(-1), GrantAccess::ReadOnly);
    }

    /// Before, a refused share showed its error as plain status text, the
    /// same look as "contacting the server".
    #[test]
    fn a_failed_add_shows_an_error_bar_that_names_the_refused_id() {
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
                let preferred = CollectionKey {
                    kind: CollectionKind::AddressBook,
                    id: Id::new("book-1"),
                };
                apply_write_outcome(
                    page,
                    Err("No user with the id carol@example.com on this server"
                        .to_owned()
                        .into()),
                    preferred,
                    ADD_FAILED,
                    "add",
                );
                let status = state(page).unwrap().borrow().status;
                let text = label_text(status.label());
                assert!(
                    text.contains("carol@example.com"),
                    "the error did not name the refused id: {text}"
                );
                assert_eq!(
                    gtk_info_bar_get_message_type(status.bar().cast()),
                    GTK_MESSAGE_ERROR
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GTRUE);
                assert_eq!(gtk_widget_get_sensitive(status.close_button()), GTRUE);
                gtk_widget_destroy(page.cast());
            }
        });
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
                    picked: None,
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
                    picked: None,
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
                    (ui.collection_combo, ui.status.label(), ui.add)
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
                let picker = person_picker::build(parent, link, &PICKER_TEXTS, String::new());
                let (picker_status, search_entry, search_button) =
                    person_picker::search_widgets(picker);
                person_picker::apply_outcome(picker.cast(), Ok(PrincipalSearch::QueryRefused));
                assert_eq!(
                    label_text(picker_status.label()),
                    translate(PICKER_NOT_SUPPORTED)
                );
                assert_eq!(
                    gtk_info_bar_get_message_type(picker_status.bar().cast()),
                    GTK_MESSAGE_WARNING,
                    "a refused directory search is a warning, not a plain error"
                );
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
                let status = cell.borrow().status.label();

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
                    (ui.status.label(), ui.add)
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
    /// "Share…" on a book opens the Sharing page with that book in "Item to
    /// share", and the editor shows the Sharing page first.
    #[test]
    fn a_share_request_selects_its_collection_and_shows_the_page() {
        use crate::link::connect_account_tests::{account_source, mock_port};
        use crate::share_menu::request::{ShareRequest, with_pending};

        unsafe extern "C" {
            fn gtk_notebook_new() -> *mut GtkWidget;
            fn gtk_notebook_append_page(
                notebook: *mut GtkWidget,
                child: *mut GtkWidget,
                tab_label: *mut GtkWidget,
            ) -> c_int;
            fn gtk_notebook_get_current_page(notebook: *mut GtkWidget) -> c_int;
            fn gtk_notebook_page_num(notebook: *mut GtkWidget, child: *mut GtkWidget) -> c_int;
            fn gtk_label_new(text: *const c_char) -> *mut GtkWidget;
            fn gtk_widget_show(widget: *mut GtkWidget);
        }

        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let beta = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&server.account_id()).unwrap();
                account.seed_address_book("Alpha", false);
                account.seed_address_book("Beta", false)
            };
            let uid = "token:sharing-request";
            let source = account_source(
                uid,
                Some("127.0.0.1"),
                mock_port(&server),
                None,
                "plain/password",
            );
            let request = ShareRequest {
                collection_uid: uid.to_owned(),
                key: CollectionKey {
                    kind: CollectionKind::AddressBook,
                    id: beta,
                },
            };
            register_static::<SharingPage>();
            // SAFETY: the widgets are live until `gtk_widget_destroy` below.
            unsafe {
                let notebook = gtk_notebook_new();
                let first = gtk_label_new(c"first".as_ptr());
                gtk_widget_show(first);
                gtk_notebook_append_page(notebook, first, ptr::null_mut());
                let page: *mut GtkWidget = with_pending(request, || create(source.as_ptr())).cast();
                assert!(!page.is_null(), "no page");
                gtk_widget_show(page);
                gtk_notebook_append_page(notebook, page, ptr::null_mut());

                let cell = state(page.cast()).unwrap();
                let combo = cell.borrow().collection_combo;
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let shown = pump_until(|| {
                    gtk_notebook_get_current_page(notebook) == gtk_notebook_page_num(notebook, page)
                });
                let active = gtk_combo_box_get_active(combo.cast());
                gtk_widget_destroy(notebook);
                assert!(loaded, "the page did not load");
                assert_eq!(active, 1, "\"Item to share\" is not the requested book");
                assert!(shown, "the editor does not show the Sharing page");
            }
        });
    }

    /// Returns the first combo box under `container`, or null.
    ///
    /// # Safety
    ///
    /// `container` must be a live `GtkContainer`, on the GTK thread.
    unsafe fn first_combo(container: *mut GtkWidget) -> *mut GtkWidget {
        // SAFETY: per the contract. The list is freed before the return.
        unsafe {
            let list = evo_sys::gtk_container_get_children(container.cast());
            let mut found: *mut GtkWidget = ptr::null_mut();
            let mut node = list;
            while !node.is_null() && found.is_null() {
                let child: *mut GtkWidget = (*node).data.cast();
                let instance = child.cast::<GTypeInstance>();
                if g_type_check_instance_is_a(instance, evo_sys::gtk_combo_box_get_type()) != GFALSE
                {
                    found = child;
                } else if g_type_check_instance_is_a(instance, evo_sys::gtk_container_get_type())
                    != GFALSE
                {
                    found = first_combo(child);
                }
                node = (*node).next;
            }
            glib_sys::g_list_free(list);
            found
        }
    }

    /// Takes the shell offline, then answers as [`change_then_answer_ok`].
    unsafe extern "C" fn go_offline_then_answer_ok(page: gpointer) -> glib_sys::gboolean {
        // SAFETY: the test passes the live page. The dialog is live inside its nested loop.
        unsafe {
            apply_offline_change(page.cast(), true);
            change_then_answer_ok(ptr::null_mut())
        }
    }

    /// Answers the open share dialog with OK. An empty person entry gets a
    /// person first. The access changes to read and write, so that the Change
    /// dialog has a change to write.
    unsafe extern "C" fn change_then_answer_ok(_data: gpointer) -> glib_sys::gboolean {
        // SAFETY: the dialog is live inside its nested loop. The list is freed
        // below; GTK owns the windows.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut node = list;
            while !node.is_null() {
                let window: *mut GObject = (*node).data.cast();
                if let Some(&entry) = DIALOG_ENTRY.get(window) {
                    if widget::get_text(entry.cast()).is_empty() {
                        widget::set_text(entry.cast(), "P-carol");
                    }
                    let content = gtk_dialog_get_content_area(window.cast());
                    let access = first_combo(content);
                    assert!(!access.is_null(), "the share dialog has no access choice");
                    gtk_combo_box_set_active(
                        access.cast(),
                        grant_combo_index(GrantAccess::ReadWrite),
                    );
                    gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                }
                node = (*node).next;
            }
            glib_sys::g_list_free(list);
        }
        glib_sys::GFALSE
    }

    /// Runs `act` on a loaded page with one share selected, with `idle` in
    /// the nested loop of its dialog. Returns true when a write started.
    /// `None` without a display.
    fn write_after_dialog(
        act: unsafe fn(*mut GObject),
        idle: unsafe extern "C" fn(gpointer) -> glib_sys::gboolean,
    ) -> Option<bool> {
        // SAFETY: GTK stays on this test thread.
        if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
            eprintln!("skipped: no display for GTK");
            return None;
        }
        let server = MockServer::builder().start();
        // SAFETY: the page is live until the destroy below. The idle runs
        // inside the dialog's nested loop.
        unsafe {
            let page = page_with_a_share_selected(&server);
            glib_sys::g_idle_add(Some(idle), page.cast());
            act(page);
            let busy = state(page).unwrap().borrow().busy;
            gtk_widget_destroy(page.cast());
            Some(busy)
        }
    }

    /// A loaded page on an address book with one share, which is selected.
    ///
    /// # Safety
    ///
    /// Call on the GTK thread, after `gtk_init_check`. The caller destroys the page.
    unsafe fn page_with_a_share_selected(server: &MockServer) -> *mut GObject {
        let account_id = server.account_id();
        let (book_id, bob_id) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let book_id = account.seed_address_book("Personal", false);
            let bob_id = account.seed_principal(Principal::new("Bob Jones"));
            (book_id, bob_id)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let loaded = io::set_share(
            &link,
            CollectionKind::AddressBook,
            &book_id,
            &bob_id,
            GrantAccess::ReadOnly,
        )
        .unwrap();
        let gtype = register_static::<SharingPage>();
        // SAFETY: the page is new, and GTK is initialized, per the contract.
        unsafe {
            let page =
                gobject_sys::g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            apply_outcome(page, LoadOutcome::Loaded((link, loaded)));
            let view = state(page).unwrap().borrow().view;
            let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
            evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
            evo_sys::gtk_tree_path_free(path);
            assert!(!state(page).unwrap().borrow().offline);
            page
        }
    }

    /// Picks a person whose id looks like an address, then answers OK.
    unsafe extern "C" fn pick_then_answer_ok(_data: gpointer) -> glib_sys::gboolean {
        // SAFETY: the dialog is live inside its nested loop. The list is freed
        // below; GTK owns the windows.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut node = list;
            while !node.is_null() {
                let window: *mut GObject = (*node).data.cast();
                if let Some(&entry) = DIALOG_ENTRY.get(window) {
                    person_picker::write_pick(entry, Id::new("bob@example.org"), "Bob");
                    gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                }
                node = (*node).next;
            }
            glib_sys::g_list_free(list);
        }
        glib_sys::GFALSE
    }

    #[test]
    fn a_picked_person_gets_access_by_an_id_that_looks_like_an_address() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            // SAFETY: the page is live until the destroy below.
            unsafe {
                let page = page_with_a_share_selected(&server);
                glib_sys::g_idle_add(Some(pick_then_answer_ok), ptr::null_mut());
                act_add(page);
                let cell = state(page).unwrap();
                assert!(pump_until(|| !cell.borrow().busy));
                let shared = cell.borrow().collections[0]
                    .shares
                    .iter()
                    .any(|share| share.principal_id.as_str() == "bob@example.org");
                let status = label_text(cell.borrow().status.label());
                gtk_widget_destroy(page.cast());
                assert!(shared, "{status}");
            }
        });
    }

    /// The shell goes offline while the Change dialog is open. OK then
    /// writes nothing: an offline page is read-only.
    #[test]
    fn a_change_confirmed_after_the_shell_went_offline_writes_nothing() {
        crate::gtk_test_main::run(|| {
            if let Some(busy) = write_after_dialog(act_change, go_offline_then_answer_ok) {
                assert!(!busy, "the change went to the server while offline");
            }
        });
    }

    /// As above, for the Add dialog.
    #[test]
    fn an_add_confirmed_after_the_shell_went_offline_writes_nothing() {
        crate::gtk_test_main::run(|| {
            if let Some(busy) = write_after_dialog(act_add, go_offline_then_answer_ok) {
                assert!(!busy, "the share went to the server while offline");
            }
        });
    }

    /// The shell destroys the account editor while the dialog runs. OK then writes
    /// nothing, and the page stays alive until the action ends.
    #[test]
    fn destroying_the_page_during_a_dialog_keeps_it_until_the_action_ends() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            for act in [act_change, act_add] {
                let server = MockServer::builder().start();
                // SAFETY: the window sinks the floating page and owns its only reference.
                let events = unsafe {
                    let page = page_with_a_share_selected(&server);
                    let window = evo_sys::gtk_window_new(0);
                    gtk_container_add(window.cast(), page.cast());
                    gtk_widget_show_all(window);
                    let act = || act(page);
                    close_editor_during_dialog(window, page, act, change_then_answer_ok)
                };
                assert_eq!(events, PAGE_KEPT_AND_NO_WRITE);
            }
        });
    }

    /// Something destroys the Change dialog while it runs. The page then makes
    /// no call on the freed dialog, and writes nothing.
    #[test]
    fn a_change_dialog_destroyed_while_it_runs_is_not_destroyed_again() {
        crate::gtk_test_main::run(|| {
            let mut busy = None;
            let criticals = crate::gtk_test_main::criticals_from(|| {
                busy = write_after_dialog(act_change, crate::gtk_test_main::destroy_dialogs);
            });
            if let Some(busy) = busy {
                assert_eq!(criticals, 0, "a call on the destroyed dialog");
                assert!(!busy, "the share went to the server with no answer");
            }
        });
    }

    /// As above, for the Add dialog.
    #[test]
    fn an_add_dialog_destroyed_while_it_runs_is_not_destroyed_again() {
        crate::gtk_test_main::run(|| {
            let mut busy = None;
            let criticals = crate::gtk_test_main::criticals_from(|| {
                busy = write_after_dialog(act_add, crate::gtk_test_main::destroy_dialogs);
            });
            if let Some(busy) = busy {
                assert_eq!(criticals, 0, "a call on the destroyed dialog");
                assert!(!busy, "the share went to the server with no answer");
            }
        });
    }

    /// Answers each open share dialog with OK and changes nothing.
    unsafe extern "C" fn answer_ok(_data: gpointer) -> glib_sys::gboolean {
        // SAFETY: the dialog is live inside its nested loop. The list is freed
        // below; GTK owns the windows.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut node = list;
            while !node.is_null() {
                let window: *mut GObject = (*node).data.cast();
                if DIALOG_ENTRY.get(window).is_some() {
                    gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                }
                node = (*node).next;
            }
            glib_sys::g_list_free(list);
        }
        glib_sys::GFALSE
    }

    /// A share for free/busy only shows as read-only in the Change dialog.
    /// OK with no change of the choice must not give full read access.
    #[test]
    fn an_unchanged_change_keeps_a_share_for_free_busy_only() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let (calendar_id, bob_id) = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                let calendar_id = account.seed_calendar("Work", false);
                let bob_id = account.seed_principal(Principal::new("Bob Jones"));
                (calendar_id, bob_id)
            };
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            client
                .calendar_update(
                    &account_id,
                    &calendar_id,
                    serde_json::json!({
                        format!("shareWith/{}", bob_id.as_str()): {"mayReadFreeBusy": true}
                    }),
                )
                .unwrap();
            let features = AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = io::load(&link).unwrap();
            let shown_access = |loaded: &Loaded| {
                loaded
                    .collections
                    .iter()
                    .find(|collection| collection.id == calendar_id)
                    .and_then(|collection| collection.shares.first())
                    .map(|share| share.access)
            };
            assert_eq!(shown_access(&loaded), Some(ShareAccess::FreeBusyOnly));
            let index = loaded
                .collections
                .iter()
                .position(|collection| collection.id == calendar_id)
                .unwrap();
            let gtype = register_static::<SharingPage>();
            // SAFETY: the page is live until the destroy below. The idle runs
            // inside the dialog's nested loop.
            unsafe {
                let page = gobject_sys::g_object_new_with_properties(
                    gtype,
                    0,
                    ptr::null_mut(),
                    ptr::null(),
                );
                apply_outcome(page, LoadOutcome::Loaded((link.clone(), loaded)));
                let combo = state(page).unwrap().borrow().collection_combo;
                gtk_combo_box_set_active(combo.cast(), c_int::try_from(index).unwrap());
                let view = state(page).unwrap().borrow().view;
                let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                evo_sys::gtk_tree_path_free(path);
                glib_sys::g_idle_add(Some(answer_ok), ptr::null_mut());
                act_change(page);
                let cell = state(page).unwrap();
                assert!(pump_until(|| !cell.borrow().busy));
                gtk_widget_destroy(page.cast());
            }
            let after = io::load(&link).unwrap();
            assert_eq!(
                shown_access(&after),
                Some(ShareAccess::FreeBusyOnly),
                "an OK with no change gave the person more access"
            );
        });
    }

    fn seed_one_book(server: &MockServer) {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&server.account_id()).unwrap();
        account.seed_address_book("Personal", false);
    }
}
