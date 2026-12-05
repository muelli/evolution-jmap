// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The "Find" dialog that searches the directory of the server for a person.
//!
//! The add and change dialogs of the Delegates and Sharing pages open it from
//! their Find button. It runs `Principal/query` through
//! [`crate::delegates::io::search`] and writes the id of the chosen person into
//! the person entry of the dialog that opened it.

use std::cell::RefCell;
use std::ffi::{CStr, c_int};
use std::ptr;
use std::sync::Arc;

use evo_sys::{
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK,
    GTK_SELECTION_BROWSE, GtkListStore, GtkTreeModel, GtkWidget, GtkWindow, gtk_box_new,
    gtk_box_pack_start, gtk_button_new_with_mnemonic, gtk_container_add,
    gtk_container_set_border_width, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_dialog_set_default_response, gtk_entry_new, gtk_label_new,
    gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget, gtk_label_set_text,
    gtk_label_set_xalign, gtk_list_store_clear, gtk_list_store_newv, gtk_scrolled_window_new,
    gtk_tree_selection_set_mode, gtk_tree_view_get_selection, gtk_tree_view_new_with_model,
    gtk_tree_view_set_headers_visible, gtk_widget_destroy, gtk_widget_set_hexpand,
    gtk_widget_set_sensitive, gtk_widget_set_size_request, gtk_widget_show_all,
    gtk_window_set_title, gtk_window_set_transient_for,
};
use glib_sys::{GFALSE, GTRUE, gpointer};
use gobject_sys::{G_TYPE_STRING, GObject, g_object_unref, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::trampoline::guard;
use jmap_proto::Id;

use crate::delegates::io;
use crate::delegation::PrincipalSearch;
use crate::dispatch;
use crate::link::AccountLink;
use crate::tree_list::{add_text_column, append_text_row, selected_row};
use crate::widget;

/// The texts that name the person in the words of the page that opens the
/// picker.
pub struct PickerTexts {
    /// The title of the picker and the accessible name of its result list.
    pub title: &'static CStr,
    /// The status when the search found nobody.
    pub no_results: &'static CStr,
    /// The status when the server refuses a directory search.
    pub not_supported: &'static CStr,
}

/// The link, the person entry and the texts, on the dialog with the Find button.
const BROWSE_STATE: ObjectData<(Arc<AccountLink>, *mut GtkWidget, &'static PickerTexts)> =
    ObjectData::new(c"jmap-person-picker-browse-state");
const PICKER_STATE: ObjectData<RefCell<PickerState>> = ObjectData::new(c"jmap-person-picker-state");

/// `GtkScrolledWindow` scrollbar policies (`gtkscrolledwindow.h`).
const GTK_POLICY_NEVER: c_int = 2;
const GTK_POLICY_AUTOMATIC: c_int = 1;

const COLUMN_NAME: c_int = 0;
const COLUMN_EMAIL: c_int = 1;

/// The fixed height of the result list. Thus the dialog does not grow with
/// the number of matches.
const LIST_HEIGHT: c_int = 180;

const SEARCH_LABEL: &CStr = N_(c"_Search:");
const SEARCH_BUTTON: &CStr = N_(c"Search");
const PICK_LABEL: &CStr = N_(c"Se_lect");
const NAME_COLUMN_TITLE: &CStr = N_(c"Name");
const EMAIL_COLUMN_TITLE: &CStr = N_(c"Email");
const SEARCHING: &CStr = N_(c"Searching…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const SEARCH_FAILED: &CStr = N_(c"The search failed: %1$s");

/// The state of one picker dialog, as qdata of that dialog.
struct PickerState {
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
    status: *mut GtkWidget,
    view: *mut GtkWidget,
    store: *mut GtkListStore,
    search_entry: *mut GtkWidget,
    search_button: *mut GtkWidget,
    pick: *mut GtkWidget,
    /// The principal id of each row of the store, in row order.
    principals: Vec<Id>,
}

/// Connects the Find button `find` of `dialog` to the picker. A choice in the
/// picker writes the id of the chosen principal into `entry`.
///
/// # Safety
///
/// `dialog`, `find` and `entry` must be live, on the main thread. `find` and
/// `entry` must be children of `dialog`.
pub unsafe fn connect_find(
    dialog: *mut GtkWidget,
    find: *mut GtkWidget,
    entry: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
) {
    // SAFETY: `dialog` and `find` are live, per the contract. The qdata and the
    // connection end with the dialog, and the button is a child of the dialog.
    unsafe {
        BROWSE_STATE.set(dialog.cast(), (link, entry, texts));
        g_signal_connect_data(
            find.cast(),
            c"clicked".as_ptr(),
            gcallback(on_browse as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
    }
}

/// Builds the picker dialog with its state, unshown and not yet run: a search
/// entry and button, a status label, and a list of matches with the columns
/// name and email. Select stays insensitive until a row is selected.
///
/// # Safety
///
/// `parent_dialog` must be a live `GtkWindow`, on the main thread. The caller
/// owns the returned dialog and must destroy it.
pub(crate) unsafe fn build(
    parent_dialog: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
) -> *mut GtkWidget {
    // SAFETY: `parent_dialog` is live, per the contract. Each widget below is
    // new, and the returned dialog holds them. The qdata and the signal
    // connections end with the dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(texts.title));
        gtk_window_set_transient_for(dialog.cast(), parent_dialog.cast::<GtkWindow>());
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Cancel")),
            GTK_RESPONSE_CANCEL,
        );
        let pick =
            gtk_dialog_add_button(dialog.cast(), translate_static(PICK_LABEL), GTK_RESPONSE_OK);
        gtk_widget_set_sensitive(pick, GFALSE);
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let content_area = gtk_dialog_get_content_area(dialog.cast());
        gtk_container_set_border_width(content_area.cast(), 12);
        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(content_area.cast(), content);

        let search_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let search_label = gtk_label_new_with_mnemonic(translate_static(SEARCH_LABEL));
        let search_entry = gtk_entry_new();
        gtk_label_set_mnemonic_widget(search_label.cast(), search_entry);
        gtk_widget_set_hexpand(search_entry, GTRUE);
        let search_button = gtk_button_new_with_mnemonic(translate_static(SEARCH_BUTTON));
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
        gtk_widget_set_size_request(scroller, -1, LIST_HEIGHT);
        gtk_box_pack_start(content.cast(), scroller, GTRUE, GTRUE, 0);

        let mut column_types = [G_TYPE_STRING, G_TYPE_STRING];
        let store = gtk_list_store_newv(2, column_types.as_mut_ptr());
        let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
        // The view now holds a reference of its own, so this one can go.
        g_object_unref(store.cast());
        gtk_tree_view_set_headers_visible(view.cast(), GTRUE);
        widget::set_accessible_name(view.cast(), &translate(texts.title));
        add_text_column(view, NAME_COLUMN_TITLE, COLUMN_NAME, true);
        add_text_column(view, EMAIL_COLUMN_TITLE, COLUMN_EMAIL, true);
        let selection = gtk_tree_view_get_selection(view.cast());
        gtk_tree_selection_set_mode(selection, GTK_SELECTION_BROWSE);
        gtk_container_add(scroller.cast(), view);

        PICKER_STATE.set(
            dialog.cast(),
            RefCell::new(PickerState {
                link,
                texts,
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
            gcallback(on_search as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            search_entry.cast(),
            c"activate".as_ptr(),
            gcallback(on_search as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            selection.cast(),
            c"changed".as_ptr(),
            gcallback(on_selection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            dialog.cast(),
            None,
            0,
        );
        dialog
    }
}

/// Opens the picker, modal over `parent_dialog`, and returns the id of the
/// chosen principal. `None` on Cancel, a closed dialog, or no selection.
///
/// # Safety
///
/// `parent_dialog` must be a live `GtkWindow`, on the main thread.
unsafe fn ask_for_principal(
    parent_dialog: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
) -> Option<Id> {
    // SAFETY: `parent_dialog` is live, per the contract. This function owns
    // the picker dialog and destroys it before it returns.
    unsafe {
        let dialog = build(parent_dialog, link, texts);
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

/// The `clicked` handler of the Find button: opens the picker and, on a
/// choice, writes the id of the chosen principal into the person entry.
///
/// # Safety
///
/// The GLib signal system calls this. `dialog` is the data pointer of the
/// connection: the live dialog that holds the Find button.
unsafe extern "C" fn on_browse(_button: *mut GObject, dialog: gpointer) {
    guard("JmapPersonPicker::find", (), || {
        // SAFETY: the dialog is live, because its own Find button just emitted.
        unsafe { dispatch::after_signal(dialog.cast(), "JmapPersonPicker::find", browse_now) };
    });
}

/// The body of [`on_browse`], after the signal returns.
fn browse_now(dialog: *mut GObject) {
    // SAFETY: `after_signal` holds a strong reference to the dialog.
    let Some((link, entry, texts)) = (unsafe { BROWSE_STATE.get(dialog) })
        .map(|(link, entry, texts)| (link.clone(), *entry, *texts))
    else {
        return;
    };
    // SAFETY: as above. The picker is transient for the dialog and is
    // destroyed before this call returns.
    let chosen = unsafe { ask_for_principal(dialog.cast::<GtkWidget>(), link, texts) };
    if let Some(principal_id) = chosen {
        // SAFETY: `entry` is a live child of the dialog, which is still open.
        unsafe { widget::set_text(entry.cast(), principal_id.as_str()) };
    }
}

/// The `clicked` and `activate` handler of the Search button and the search
/// entry: runs [`io::search`] on a worker thread and fills the result list.
///
/// # Safety
///
/// The GLib signal system calls this. `dialog` is the data pointer of the
/// connection: the live picker dialog.
unsafe extern "C" fn on_search(_emitter: *mut GObject, dialog: gpointer) {
    guard("JmapPersonPicker::search", (), || {
        let dialog = dialog.cast::<GObject>();
        // SAFETY: the picker dialog is live, because one of its own children
        // just emitted.
        let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
            return;
        };
        let (link, text, search_entry, search_button, status) = {
            let ui = cell.borrow();
            // SAFETY: the search entry is a live child of the picker.
            let text = unsafe { widget::get_text(ui.search_entry.cast()) };
            (
                ui.link.clone(),
                text,
                ui.search_entry,
                ui.search_button,
                ui.status,
            )
        };
        let searching = cstring_lossy(&translate(SEARCHING));
        // SAFETY: the three widgets are live children of the picker.
        unsafe {
            gtk_widget_set_sensitive(search_entry, GFALSE);
            gtk_widget_set_sensitive(search_button, GFALSE);
            gtk_label_set_text(status.cast(), searching.as_ptr());
        }
        let work = move || io::search(&link, &text);
        let finish = |dialog: *mut GObject, outcome: Result<PrincipalSearch, String>| {
            // SAFETY: `with_strong` gives the live picker dialog.
            unsafe { apply_outcome(dialog, outcome) };
        };
        // SAFETY: `dialog` is the live picker of this click.
        unsafe { dispatch::spawn_for(dialog, work, finish) };
    });
}

/// Applies the result of a search: the matches in the list, or a status that
/// tells why there are none. The search entry and button stay insensitive
/// only when the server refuses the search, because a new search gets the
/// same answer.
///
/// # Safety
///
/// `dialog` must be a live picker dialog from [`build`], on the main thread.
pub(crate) unsafe fn apply_outcome(dialog: *mut GObject, outcome: Result<PrincipalSearch, String>) {
    // SAFETY: the dialog is live, per the contract. The reference ends with this call.
    let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
        return;
    };
    let (store, status, search_entry, search_button, texts) = {
        let ui = cell.borrow();
        (
            ui.store,
            ui.status,
            ui.search_entry,
            ui.search_button,
            ui.texts,
        )
    };
    // SAFETY: the store is a live child of the picker. No borrow of `cell`
    // is held across this call.
    unsafe { gtk_list_store_clear(store) };
    cell.borrow_mut().principals.clear();
    let (text, refused) = match outcome {
        Ok(PrincipalSearch::Found(principals)) => {
            for principal in principals {
                let Some(id) = principal.id.clone() else {
                    continue;
                };
                let email = principal.email.as_deref().unwrap_or("");
                // SAFETY: the store is a live child of the picker, with two
                // string columns.
                unsafe { append_text_row(store, [&principal.name, email]) };
                cell.borrow_mut().principals.push(id);
            }
            let text = if cell.borrow().principals.is_empty() {
                translate(texts.no_results)
            } else {
                String::new()
            };
            (text, false)
        }
        Ok(PrincipalSearch::QueryRefused) => (translate(texts.not_supported), true),
        Err(message) => (translate_with(SEARCH_FAILED, &[&message]), false),
    };
    let text = cstring_lossy(&text);
    // SAFETY: the three widgets are live children of the picker.
    unsafe {
        gtk_label_set_text(status.cast(), text.as_ptr());
        gtk_widget_set_sensitive(search_entry, widget::flag(!refused));
        gtk_widget_set_sensitive(search_button, widget::flag(!refused));
    }
}

/// The status label, the search entry and the search button of a picker.
///
/// # Safety
///
/// `dialog` must be a live picker dialog from [`build`].
#[cfg(test)]
pub(crate) unsafe fn search_widgets(
    dialog: *mut GtkWidget,
) -> (*mut GtkWidget, *mut GtkWidget, *mut GtkWidget) {
    // SAFETY: the dialog is live, per the contract.
    let cell = unsafe { PICKER_STATE.get(dialog.cast()) }.expect("a picker from `build`");
    let ui = cell.borrow();
    (ui.status, ui.search_entry, ui.search_button)
}

/// The `changed` handler of the selection of the result list: only the
/// sensitivity of the Select button depends on it.
///
/// # Safety
///
/// The GLib signal system calls this. `dialog` is the data pointer of the
/// connection: the live picker dialog that holds the selection.
unsafe extern "C" fn on_selection_changed(_selection: *mut GObject, dialog: gpointer) {
    guard("JmapPersonPicker::selection-changed", (), || {
        let dialog = dialog.cast::<GObject>();
        // SAFETY: the picker dialog is live, because its own list selection
        // just emitted.
        let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
            return;
        };
        let (view, pick) = {
            let ui = cell.borrow();
            (ui.view, ui.pick)
        };
        // SAFETY: the view is a live child of the picker.
        let selected = unsafe { selected_row(gtk_tree_view_get_selection(view.cast())) };
        // SAFETY: `pick` is a live child of the picker, which is live.
        unsafe { gtk_widget_set_sensitive(pick, widget::flag(selected.is_some())) };
    });
}
