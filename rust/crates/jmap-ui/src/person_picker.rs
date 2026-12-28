// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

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
    ATK_ROLE_STATUSBAR, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL,
    GTK_RESPONSE_OK, GTK_SELECTION_BROWSE, GtkListStore, GtkTreeModel, GtkWidget, GtkWindow,
    gtk_box_new, gtk_box_pack_start, gtk_button_new_with_mnemonic, gtk_container_add,
    gtk_container_set_border_width, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_dialog_set_default_response, gtk_entry_new, gtk_label_new,
    gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget, gtk_label_set_text,
    gtk_label_set_xalign, gtk_list_store_clear, gtk_list_store_newv, gtk_scrolled_window_new,
    gtk_tree_selection_set_mode, gtk_tree_view_get_selection, gtk_tree_view_new_with_model,
    gtk_tree_view_set_headers_visible, gtk_widget_set_hexpand, gtk_widget_set_sensitive,
    gtk_widget_set_size_request, gtk_widget_set_visible, gtk_widget_show_all, gtk_window_set_title,
    gtk_window_set_transient_for,
};
use glib_sys::{GFALSE, GTRUE, gpointer};
use gobject_sys::{G_TYPE_STRING, GObject, g_object_unref, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_collection_sync::resources::{look, tell_names_apart, visible_address, visible_text};
use jmap_proto::Id;
use jmap_proto::principals::Principal;

use crate::delegates::io;
use crate::delegation::{PrincipalSearch, shown_label};
use crate::dispatch;
use crate::hold::Hold;
use crate::link::{AccountLink, shell_is_offline};
use crate::status_bar::{StatusBar, StatusKind};
use crate::tree_list::{add_ellipsized_column, append_text_row, selected_row};
use crate::unicode::composed;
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
/// The label that names the picked person, and the id of that person, on the person entry.
const PICKED: ObjectData<(*mut GtkWidget, RefCell<Option<Id>>)> =
    ObjectData::new(c"jmap-person-picker-picked");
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

const OFFLINE: &CStr =
    N_(c"You are offline. The directory cannot be searched until you reconnect.");

const NOT_COMPLETE: &CStr =
    N_(c"The list is not complete. Other people can match too, even with the same address.");

// TRANSLATORS: %1$s is the name and the address of a person.
const PICKED_WITH_FIND: &CStr = N_(c"Picked with Find: %1$s");

/// The state of one picker dialog, as qdata of that dialog.
struct PickerState {
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
    status: StatusBar,
    view: *mut GtkWidget,
    store: *mut GtkListStore,
    search_entry: *mut GtkWidget,
    search_button: *mut GtkWidget,
    pick: *mut GtkWidget,
    /// The person of each row of the store, in row order.
    people: Vec<Person>,
}

/// Connects the Find button `find` of `dialog` to the picker. A choice in the
/// picker writes the id of the chosen principal into `entry`. A new label at
/// the end of `content` names that person until the text of `entry` changes.
///
/// # Safety
///
/// `dialog`, `find`, `entry` and `content`, a `GtkBox`, must be live, on the
/// main thread, and the last three must be children of `dialog`.
pub unsafe fn connect_find(
    dialog: *mut GtkWidget,
    find: *mut GtkWidget,
    entry: *mut GtkWidget,
    content: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
) {
    // SAFETY: the widgets are live, per the contract. The qdata and the
    // connections end with the dialog, which holds the other widgets.
    unsafe {
        let note = gtk_label_new(ptr::null());
        gtk_label_set_xalign(note.cast(), 0.0);
        widget::set_bool_named(note.cast(), c"wrap", true);
        widget::set_enum_named(note.cast(), c"wrap-mode", widget::PANGO_WRAP_WORD_CHAR);
        widget::set_bool_named(note.cast(), c"no-show-all", true);
        // A screen reader reads a new text of a status bar.
        widget::set_accessible_role(note.cast(), ATK_ROLE_STATUSBAR);
        gtk_box_pack_start(content.cast(), note, GFALSE, GFALSE, 0);
        PICKED.set(entry.cast(), (note, RefCell::new(None)));
        g_signal_connect_data(
            entry.cast(),
            c"changed".as_ptr(),
            gcallback(on_person_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            ptr::null_mut(),
            None,
            0,
        );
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
/// name and email. Select stays insensitive until a row is selected. A
/// non-empty, trimmed `initial_query` seeds the search entry and starts that
/// search at once, so a person already typed into the opening dialog's entry
/// does not have to be retyped here.
///
/// # Safety
///
/// `parent_dialog` must be a live `GtkWindow`, on the main thread. The caller
/// owns the returned dialog and must destroy it.
pub(crate) unsafe fn build(
    parent_dialog: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
    initial_query: String,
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

        let status = StatusBar::build(content.cast());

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
        // The id that tells two people apart is at the end of the name.
        let middle = Some(widget::PANGO_ELLIPSIZE_MIDDLE);
        add_ellipsized_column(view, NAME_COLUMN_TITLE, COLUMN_NAME, middle);
        add_ellipsized_column(view, EMAIL_COLUMN_TITLE, COLUMN_EMAIL, middle);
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
                people: Vec::new(),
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

        if !initial_query.is_empty() {
            widget::set_text(search_entry.cast(), &initial_query);
            trigger_search(dialog.cast());
        }

        dialog
    }
}

/// Opens the picker, modal over `parent_dialog`, and returns the
/// chosen person. `None` on Cancel, a closed dialog, or no selection.
///
/// # Safety
///
/// `parent_dialog` must be a live `GtkWindow`, on the main thread.
unsafe fn ask_for_principal(
    parent_dialog: *mut GtkWidget,
    link: Arc<AccountLink>,
    texts: &'static PickerTexts,
    initial_query: String,
) -> Option<Person> {
    // SAFETY: `parent_dialog` is live, per the contract. This function owns
    // the picker dialog and destroys it before it returns.
    unsafe {
        let dialog = build(parent_dialog, link, texts, initial_query);
        let hold = Hold::new(dialog.cast());
        gtk_widget_show_all(dialog);
        let response = gtk_dialog_run(dialog.cast());
        let result = (response == GTK_RESPONSE_OK)
            .then(|| PICKER_STATE.get(dialog.cast()))
            .flatten()
            .and_then(|cell| {
                let ui = cell.borrow();
                let selection = gtk_tree_view_get_selection(ui.view.cast());
                selected_row(selection).and_then(|row| ui.people.get(row).cloned())
            });
        hold.destroy();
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
    // SAFETY: `entry` is a live child of `dialog`, which `with_strong` gave
    // before its dispose.
    let (initial_query, entry) = unsafe {
        let text = widget::get_text(entry.cast()).trim().to_owned();
        (text, WeakBackend::new(entry.cast()))
    };
    // SAFETY: the dialog is live. The picker is transient for the dialog and
    // is destroyed before this call returns.
    let chosen =
        unsafe { ask_for_principal(dialog.cast::<GtkWidget>(), link, texts, initial_query) };
    // The picker runs a main loop, so the dialog can close before the choice.
    if let Some(person) = chosen {
        let who = pick_label(&person);
        entry.with_strong(|entry| {
            // SAFETY: `with_strong` gives the entry only before its dispose.
            unsafe { write_pick(entry.cast(), person.id, &who) }
        });
    }
}

/// The text that names the picked `person` below the entry.
fn pick_label(person: &Person) -> String {
    shown_label(Some(person.name.clone()), Some(person.email.clone()))
        .unwrap_or_else(|| person.id.to_string())
}

/// Writes the picked `principal` into `entry`, keeps it for [`picked`] and
/// shows `who` it is.
///
/// # Safety
///
/// `entry` must be a live `GtkEntry` from [`connect_find`], on the main thread.
pub(crate) unsafe fn write_pick(entry: *mut GtkWidget, principal: Id, who: &str) {
    // SAFETY: the entry is live, per the contract.
    unsafe {
        widget::set_text(entry.cast(), principal.as_str());
        keep_pick(entry.cast(), Some((principal, who)));
    }
}

/// Keeps `pick` for `entry` and shows its name, or drops the old one.
///
/// # Safety
///
/// `entry` must be a live `GtkEntry`, on the main thread.
unsafe fn keep_pick(entry: *mut GObject, pick: Option<(Id, &str)>) {
    // SAFETY: the entry is live, per the contract. The label is a child of the same dialog.
    unsafe {
        let Some((note, picked)) = PICKED.get(entry) else {
            return;
        };
        let text = pick
            .as_ref()
            .map(|(_, who)| translate_with(PICKED_WITH_FIND, &[who]))
            .unwrap_or_default();
        gtk_label_set_text(note.cast(), cstring_lossy(&text).as_ptr());
        gtk_widget_set_visible(*note, widget::flag(pick.is_some()));
        *picked.borrow_mut() = pick.map(|(id, _)| id);
    }
}

/// The `changed` handler of the person entry: a typed text is not a pick.
///
/// # Safety
///
/// The GLib signal system calls this on the live entry.
unsafe extern "C" fn on_person_changed(entry: *mut GObject, _data: gpointer) {
    guard("JmapPersonPicker::person-changed", (), || {
        // SAFETY: the entry is live, because it just emitted.
        unsafe { keep_pick(entry, None) };
    });
}

/// The principal that the user picked for `entry`, if the text did not change since.
///
/// An id can look like an address, so the text alone does not tell a pick.
///
/// # Safety
///
/// `entry` must be a live `GtkEntry`, on the main thread.
pub(crate) unsafe fn picked(entry: *mut GtkWidget) -> Option<Id> {
    // SAFETY: the entry is live, per the contract.
    unsafe { PICKED.get(entry.cast()) }.and_then(|(_, picked)| picked.borrow().clone())
}

/// Runs [`io::search`] on a worker thread for the picker's current search
/// entry text, and fills the result list. Shared by [`on_search`] (the Search
/// button and Enter in the entry) and [`build`]'s seeded search.
///
/// # Safety
///
/// `dialog` must be a live picker dialog from [`build`].
unsafe fn trigger_search(dialog: *mut GObject) {
    // SAFETY: the picker dialog is live, per the contract.
    let Some(cell) = (unsafe { PICKER_STATE.get(dialog) }) else {
        return;
    };
    let (link, text, search_entry, search_button, status) = {
        let ui = cell.borrow();
        // SAFETY: the search entry is a live child of the picker.
        let text = unsafe { widget::get_text(ui.search_entry.cast()) };
        let text = text.trim().to_owned();
        (
            ui.link.clone(),
            text,
            ui.search_entry,
            ui.search_button,
            ui.status,
        )
    };
    // SAFETY: the three widgets are live children of the picker, on the main loop.
    unsafe {
        if shell_is_offline() {
            status.set(&translate(OFFLINE), StatusKind::Warning);
            return;
        }
        gtk_widget_set_sensitive(search_entry, GFALSE);
        gtk_widget_set_sensitive(search_button, GFALSE);
        status.set(&translate(SEARCHING), StatusKind::Info);
    }
    let work = move || io::search(&link, &text);
    let finish = |dialog: *mut GObject, outcome: Result<PrincipalSearch, String>| {
        // SAFETY: `with_strong` gives the live picker dialog.
        unsafe { apply_outcome(dialog, outcome) };
    };
    // SAFETY: `dialog` is the live picker, per the contract.
    unsafe { dispatch::spawn_for(dialog, work, finish) };
}

/// The `clicked` and `activate` handler of the Search button and the search
/// entry: runs [`trigger_search`] on the picker that emitted.
///
/// # Safety
///
/// The GLib signal system calls this. `dialog` is the data pointer of the
/// connection: the live picker dialog.
unsafe extern "C" fn on_search(_emitter: *mut GObject, dialog: gpointer) {
    guard("JmapPersonPicker::search", (), || {
        // SAFETY: the picker dialog is live, because one of its own children
        // just emitted.
        unsafe { trigger_search(dialog.cast::<GObject>()) };
    });
}

/// One row of the result list.
#[derive(Clone)]
struct Person {
    id: Id,
    name: String,
    email: String,
}

/// The rows for `principals`. Two rows that look the same show their ids.
/// A row with no readable name and address shows its id as the name.
fn people(principals: &[Principal]) -> Vec<Person> {
    let mut people: Vec<Person> = principals
        .iter()
        .filter_map(|principal| {
            let id = principal.id.clone()?;
            let email = principal.email.as_deref().and_then(visible_address);
            let name = match visible_text(&principal.name) {
                Some(name) => name,
                None if email.is_none() => id.to_string(),
                None => String::new(),
            };
            Some(Person {
                id,
                name,
                email: email.unwrap_or_default(),
            })
        })
        .collect();
    tell_names_apart(&mut people, composed, |person| {
        (composed(&look(&person.email)), &person.id, &mut person.name)
    });
    people
}

/// Applies the result of a search: the matches in the list, and a status that
/// tells why there are none or that there can be more. The search entry and
/// button stay insensitive only when the server refuses the search, because a
/// new search gets the same answer.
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
    let people = match &outcome {
        Ok(PrincipalSearch::Found(found) | PrincipalSearch::FoundPart(found)) => people(found),
        _ => vec![],
    };
    // SAFETY: the store is a live child of the picker, with two string
    // columns. No borrow of `cell` is held across these calls.
    unsafe {
        gtk_list_store_clear(store);
        for person in &people {
            append_text_row(store, [&person.name, &person.email]);
        }
    }
    let nobody = people.is_empty();
    cell.borrow_mut().people = people;
    let (text, kind, refused) = match outcome {
        Ok(PrincipalSearch::Found(_)) if nobody => {
            (translate(texts.no_results), StatusKind::Info, false)
        }
        Ok(PrincipalSearch::Found(_)) => (String::new(), StatusKind::Info, false),
        Ok(PrincipalSearch::FoundPart(_)) => {
            let mut text = translate(NOT_COMPLETE);
            if nobody {
                text = format!("{} {text}", translate(texts.no_results));
            }
            (text, StatusKind::Warning, false)
        }
        // The server will not answer the next search either, so this locks
        // the search controls the way being offline locks a page.
        Ok(PrincipalSearch::QueryRefused) => {
            (translate(texts.not_supported), StatusKind::Warning, true)
        }
        // A new search can still succeed, so the controls stay usable.
        Err(message) => (
            translate_with(SEARCH_FAILED, &[&message]),
            StatusKind::Error,
            false,
        ),
    };
    // SAFETY: the three widgets are live children of the picker.
    unsafe {
        status.set(&text, kind);
        gtk_widget_set_sensitive(search_entry, widget::flag(!refused));
        gtk_widget_set_sensitive(search_button, widget::flag(!refused));
    }
}

/// The status bar, the search entry and the search button of a picker.
///
/// # Safety
///
/// `dialog` must be a live picker dialog from [`build`].
#[cfg(test)]
pub(crate) unsafe fn search_widgets(
    dialog: *mut GtkWidget,
) -> (StatusBar, *mut GtkWidget, *mut GtkWidget) {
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

#[cfg(test)]
mod tests {
    use evo_sys::gtk_widget_destroy;
    use std::ffi::{CStr, c_char};

    use evo_sys::{
        GTK_MESSAGE_ERROR, GTK_MESSAGE_INFO, GTK_MESSAGE_WARNING, gtk_info_bar_get_message_type,
        gtk_label_get_text,
    };
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

    use std::ffi::c_void;

    use evo_sys::{GtkMessageType, GtkTreeSelection};
    use glib_sys::{
        G_SOURCE_CONTINUE, G_SOURCE_REMOVE, GList, g_idle_add, g_list_free, g_source_remove,
        gboolean,
    };
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;

    use super::*;
    use crate::delegates::io::tests::{link_to, rewritten_link_to, seed};
    use crate::session_cache::AccountFeatures;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> gboolean;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> gboolean;
        fn gtk_button_new() -> *mut GtkWidget;
        fn gtk_window_new(kind: c_int) -> *mut GtkWidget;
        fn gtk_button_clicked(button: *mut GtkWidget);
        fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
        fn gtk_tree_model_get_iter_first(
            model: *mut GtkTreeModel,
            iter: *mut GtkTreeIter,
        ) -> gboolean;
        fn gtk_tree_model_iter_next(model: *mut GtkTreeModel, iter: *mut GtkTreeIter) -> gboolean;
        fn gtk_tree_model_get_value(
            model: *mut GtkTreeModel,
            iter: *mut GtkTreeIter,
            column: c_int,
            value: *mut gobject_sys::GValue,
        );
        fn gtk_window_list_toplevels() -> *mut GList;
        fn gtk_tree_path_new_first() -> *mut c_void;
        fn gtk_tree_path_free(path: *mut c_void);
        fn gtk_tree_selection_select_path(selection: *mut GtkTreeSelection, path: *mut c_void);
    }

    /// The layout of `gtktreemodel.h`.
    #[repr(C)]
    struct GtkTreeIter {
        stamp: c_int,
        user_data: [gpointer; 3],
    }

    // Not wrapped in `N_`: these are test fixtures, not real UI text, and
    // the translation catalogue lint would otherwise expect them in it.
    const TEST_TITLE: &CStr = c"Find";
    const TEST_NO_RESULTS: &CStr = c"No matches.";
    const TEST_NOT_SUPPORTED: &CStr = c"This server does not support directory search.";
    static TEST_TEXTS: PickerTexts = PickerTexts {
        title: TEST_TITLE,
        no_results: TEST_NO_RESULTS,
        not_supported: TEST_NOT_SUPPORTED,
    };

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

    /// A picker dialog on a fresh mock account, and its parent dialog, or
    /// `None` with no display to build on. The caller destroys both.
    unsafe fn picker_for_test() -> Option<(*mut GtkWidget, *mut GtkWidget)> {
        // SAFETY: a fresh dialog, built on the test thread; no network call
        // happens here, the mock client's constructor makes none either.
        unsafe {
            if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                eprintln!("skipped: no display for GTK");
                return None;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features = AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let parent = gtk_dialog_new();
            let picker = build(parent, link, &TEST_TEXTS, String::new());
            Some((parent, picker))
        }
    }

    /// A server that refuses `Principal/query` locks the search controls the
    /// way being offline locks a page: a new search would get the same
    /// answer, so a close button would invite a retry that cannot work.
    #[test]
    fn a_refused_directory_search_locks_the_controls_with_a_warning_bar() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the picker is live until destroyed below.
            let Some((parent, picker)) = (unsafe { picker_for_test() }) else {
                return;
            };
            // SAFETY: as above.
            unsafe {
                apply_outcome(picker.cast(), Ok(PrincipalSearch::QueryRefused));
                let (status, search_entry, search_button) = search_widgets(picker);
                assert_eq!(
                    gtk_info_bar_get_message_type(status.bar().cast()),
                    GTK_MESSAGE_WARNING,
                    "a refused directory search is a warning, not a plain error"
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GFALSE);
                assert_eq!(gtk_widget_get_sensitive(search_entry), GFALSE);
                assert_eq!(gtk_widget_get_sensitive(search_button), GFALSE);
                gtk_widget_destroy(picker);
                gtk_widget_destroy(parent);
            }
        });
    }

    /// A search failure (for example a transport error) is recoverable: a
    /// new search can still succeed, so the controls stay usable and the
    /// user can dismiss the message.
    #[test]
    fn a_search_failure_names_the_reason_in_a_closable_bar_and_keeps_the_controls_usable() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the picker is live until destroyed below.
            let Some((parent, picker)) = (unsafe { picker_for_test() }) else {
                return;
            };
            // SAFETY: as above.
            unsafe {
                apply_outcome(picker.cast(), Err("server unavailable".to_string()));
                let (status, search_entry, search_button) = search_widgets(picker);
                assert_eq!(
                    gtk_info_bar_get_message_type(status.bar().cast()),
                    GTK_MESSAGE_ERROR
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GTRUE);
                let text = label_text(status.label());
                assert!(
                    text.contains("server unavailable"),
                    "the error bar does not name the reason: {text}"
                );
                assert_eq!(gtk_widget_get_sensitive(search_entry), GTRUE);
                assert_eq!(gtk_widget_get_sensitive(search_button), GTRUE);
                gtk_widget_destroy(picker);
                gtk_widget_destroy(parent);
            }
        });
    }

    /// A search that found nobody is not a failure: the server answered,
    /// there is just nothing to show.
    #[test]
    fn no_matches_is_plain_information_not_an_error() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the picker is live until destroyed below.
            let Some((parent, picker)) = (unsafe { picker_for_test() }) else {
                return;
            };
            // SAFETY: as above.
            unsafe {
                apply_outcome(picker.cast(), Ok(PrincipalSearch::Found(Vec::new())));
                let (status, _search_entry, _search_button) = search_widgets(picker);
                assert_eq!(
                    gtk_info_bar_get_message_type(status.bar().cast()),
                    GTK_MESSAGE_INFO
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GFALSE);
                assert_eq!(
                    label_text(status.label()),
                    translate(TEST_NO_RESULTS),
                    "the no-results text did not reach the bar"
                );
                gtk_widget_destroy(picker);
                gtk_widget_destroy(parent);
            }
        });
    }

    /// Finds `text` in a new picker. Gives the shown rows, the status and its kind.
    unsafe fn find(link: AccountLink, text: &str) -> (Vec<[String; 2]>, String, GtkMessageType) {
        // SAFETY: GTK is initialized on this thread, per the contract. The
        // picker and its store are live until the destroy below.
        unsafe {
            let parent = gtk_dialog_new();
            let picker = build(parent, Arc::new(link), &TEST_TEXTS, text.to_owned());
            let (status, search_entry, _) = search_widgets(picker);
            assert!(crate::gtk_test_main::pump_until(|| {
                gtk_widget_get_sensitive(search_entry) != GFALSE
            }));
            let store = PICKER_STATE.get(picker.cast()).unwrap().borrow().store;
            let mut rows = Vec::new();
            let mut iter: GtkTreeIter = std::mem::zeroed();
            let mut more = gtk_tree_model_get_iter_first(store.cast(), &mut iter);
            while more != GFALSE {
                rows.push([COLUMN_NAME, COLUMN_EMAIL].map(|column| {
                    let mut value: gobject_sys::GValue = std::mem::zeroed();
                    gtk_tree_model_get_value(store.cast(), &mut iter, column, &mut value);
                    let text = CStr::from_ptr(gobject_sys::g_value_get_string(&value));
                    let text = text.to_str().unwrap().to_owned();
                    gobject_sys::g_value_unset(&mut value);
                    text
                }));
                more = gtk_tree_model_iter_next(store.cast(), &mut iter);
            }
            let shown = label_text(status.label());
            let kind = gtk_info_bar_get_message_type(status.bar().cast());
            gtk_widget_destroy(picker);
            gtk_widget_destroy(parent);
            (rows, shown, kind)
        }
    }

    /// Runs `body` on the GTK thread, or not at all with no display.
    fn with_display(body: impl FnOnce() + Send + 'static) {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this thread.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            body();
        });
    }

    #[test]
    fn find_shows_every_spelling_of_an_address() {
        with_display(|| {
            for typed in ["bob@example.org", "BOB@example.org", "bob@"] {
                let server = MockServer::builder().start();
                seed(
                    &server,
                    &["bob@example.org", "BOB@example.org", "carl@x.org"],
                );
                // SAFETY: GTK is initialized on this thread.
                let (mut rows, status, _) = unsafe { find(link_to(&server), typed) };
                rows.sort();
                assert_eq!(
                    rows,
                    [
                        ["Someone", "BOB@example.org"],
                        ["Someone", "bob@example.org"]
                    ],
                    "{typed}"
                );
                assert_eq!(status, "", "{typed}");
            }
        });
    }

    #[test]
    fn find_tells_that_the_server_sent_only_a_part_of_the_matches() {
        with_display(|| {
            for hides_limit in [false, true] {
                let mut builder = MockServer::builder().query_page_size(2);
                if hides_limit {
                    builder = builder.query_hides_limit();
                }
                let server = builder.start();
                seed(&server, &["a@x.org", "b@x.org"]);
                // SAFETY: GTK is initialized on this thread.
                let (rows, status, _) = unsafe { find(link_to(&server), "Someone") };
                assert_eq!((rows.len(), status.as_str()), (2, ""));

                seed(&server, &["c@x.org"]);
                // SAFETY: as above.
                let (rows, status, kind) = unsafe { find(link_to(&server), "Someone") };
                assert_eq!(rows.len(), 2);
                assert!(status.contains("not complete"), "{status:?}");
                assert_eq!(kind, GTK_MESSAGE_WARNING);
            }
        });
    }

    #[test]
    fn find_tells_that_an_address_can_have_another_spelling() {
        with_display(|| {
            let server = MockServer::builder().start();
            seed(&server, &["bob@example.org", "BOB@example.org"]);
            let link = rewritten_link_to(
                &server,
                |call| {
                    if call[1]["filter"]["text"] == "@" {
                        call[1]["filter"] = serde_json::json!("too short");
                    }
                },
                |_| {},
            );
            // SAFETY: GTK is initialized on this thread.
            let (rows, status, kind) = unsafe { find(link, "bob@example.org") };
            assert_eq!(rows, [["Someone", "bob@example.org"]]);
            assert!(status.contains("not complete"), "{status:?}");
            assert_eq!(kind, GTK_MESSAGE_WARNING);

            let link = rewritten_link_to(
                &server,
                |call| {
                    if call[1]["filter"]["text"] == "@" {
                        call[1]["filter"] = serde_json::json!("too short");
                    }
                },
                |_| {},
            );
            // SAFETY: as above.
            let (rows, status, _) = unsafe { find(link, "nobody@example.org") };
            assert_eq!(rows.len(), 0);
            assert!(status.contains("not complete"), "{status:?}");
            let nobody = translate(TEST_NO_RESULTS);
            assert!(status.contains(&nobody), "{status:?}");
        });
    }

    #[test]
    fn find_shows_the_ids_of_two_people_who_look_the_same() {
        with_display(|| {
            let server = MockServer::builder().start();
            let ids = server.with_account_mut(server.account_id(), |account| {
                [
                    ("Bob", "bob@x.org"),
                    ("B\u{200b}ob", "bob@x.org"),
                    ("Bob", "bob@y.org"),
                    ("Bob", "bob@\u{200b}y.org"),
                ]
                .map(|(name, email)| account.seed_principal(Principal::new(name).with_email(email)))
            });
            // SAFETY: GTK is initialized on this thread.
            let (rows, ..) = unsafe { find(link_to(&server), "ob") };
            let [first, second, ..] = ids.map(|id| format!("Bob ({id})"));
            assert_eq!(
                rows,
                [
                    [first.as_str(), "bob@x.org"],
                    [second.as_str(), "bob@x.org"],
                    ["Bob", "bob@y.org"],
                    ["Bob", "bob@[U+200B]y.org"],
                ]
            );
        });
    }

    #[test]
    fn find_shows_the_ids_of_two_addresses_that_look_the_same() {
        with_display(|| {
            let server = MockServer::builder().start();
            let ids = seed(
                &server,
                &[
                    "\u{f6}\u{f6}@x.org",
                    "\u{f6}\u{200d}\u{f6}@x.org",
                    "o@x.org",
                ],
            );
            // SAFETY: GTK is initialized on this thread.
            let (rows, ..) = unsafe { find(link_to(&server), "Someone") };
            let names: Vec<String> = rows.into_iter().map(|[name, _]| name).collect();
            assert_eq!(
                names,
                [
                    format!("Someone ({})", ids[0]),
                    format!("Someone ({})", ids[1]),
                    "Someone".to_owned()
                ]
            );
        });
    }

    #[test]
    fn find_ignores_spaces_around_the_text() {
        with_display(|| {
            let server = MockServer::builder().start();
            seed(&server, &["bob@x.org"]);
            // SAFETY: GTK is initialized on this thread.
            let (rows, ..) = unsafe { find(link_to(&server), " bob@x.org ") };
            assert_eq!(rows.len(), 1);
        });
    }

    #[test]
    fn find_shows_the_id_of_a_person_with_no_readable_name_and_address() {
        with_display(|| {
            let server = MockServer::builder().start();
            let ids = seed(&server, &["a@x.org", "b@x.org", "c@x.org"]);
            let link = rewritten_link_to(
                &server,
                |_| {},
                |answer| {
                    if answer[0] != "Principal/get" {
                        return;
                    }
                    for principal in answer[1]["list"].as_array_mut().unwrap() {
                        match principal["email"].as_str() {
                            Some("b@x.org") => {
                                principal["name"] = serde_json::json!("\u{200b}");
                                principal["email"] = serde_json::json!(null);
                            }
                            Some("c@x.org") => {
                                principal["name"] = serde_json::json!(["C"]);
                                principal["email"] = serde_json::json!(" ");
                            }
                            _ => {}
                        }
                    }
                },
            );
            // SAFETY: GTK is initialized on this thread.
            let (rows, ..) = unsafe { find(link, "Someone") };
            assert_eq!(
                rows,
                [
                    ["Someone".to_owned(), "a@x.org".to_owned()],
                    [ids[1].to_string(), String::new()],
                    [ids[2].to_string(), String::new()],
                ]
            );

            let link = rewritten_link_to(
                &server,
                |_| {},
                |answer| {
                    if answer[0] == "Principal/get" {
                        let list = answer[1]["list"].as_array_mut().unwrap();
                        list.retain(|principal| principal["email"] == "b@x.org");
                        list[0]["name"] = serde_json::json!("");
                        list[0]["email"] = serde_json::json!("\u{2060}");
                    }
                },
            );
            // SAFETY: as above.
            let (rows, ..) = unsafe { find(link, "Someone") };
            assert_eq!(rows, [[ids[1].to_string(), String::new()]]);
        });
    }

    #[test]
    fn a_long_name_and_address_keep_their_ends() {
        unsafe extern "C" {
            fn gtk_cell_layout_get_cells(
                cell_layout: *mut evo_sys::GtkTreeViewColumn,
            ) -> *mut GList;
        }
        crate::gtk_test_main::run(|| {
            // SAFETY: the picker is live until destroyed below.
            let Some((parent, picker)) = (unsafe { picker_for_test() }) else {
                return;
            };
            // SAFETY: as above. The caller owns the list of the cells.
            unsafe {
                let view = PICKER_STATE.get(picker.cast()).unwrap().borrow().view;
                for column in [COLUMN_NAME, COLUMN_EMAIL] {
                    let cells = gtk_cell_layout_get_cells(evo_sys::gtk_tree_view_get_column(
                        view.cast(),
                        column,
                    ));
                    let mut ellipsize: c_int = -1;
                    gobject_sys::g_object_get(
                        (*cells).data.cast(),
                        c"ellipsize".as_ptr(),
                        &mut ellipsize as *mut c_int,
                        ptr::null::<c_char>(),
                    );
                    g_list_free(cells);
                    assert_eq!(ellipsize, 2, "PANGO_ELLIPSIZE_MIDDLE");
                }
                gtk_widget_destroy(picker);
                gtk_widget_destroy(parent);
            }
        });
    }

    /// The idle callback of the Find test answered the picker.
    static ANSWERED: AtomicBool = AtomicBool::new(false);

    /// Waits for the running picker, gives it one match, selects that match
    /// and clicks Select.
    unsafe extern "C" fn select_the_only_match(_data: gpointer) -> gboolean {
        // SAFETY: the list and its windows are live on this thread. The list
        // is freed below; GTK owns the windows. The picker runs, thus it is live.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut picker = ptr::null_mut::<GtkWidget>();
            let mut node = list;
            while !node.is_null() {
                let window = (*node).data.cast::<GtkWidget>();
                if PICKER_STATE.get(window.cast()).is_some() {
                    picker = window;
                }
                node = (*node).next;
            }
            g_list_free(list);
            if picker.is_null() {
                return G_SOURCE_CONTINUE;
            }
            let mut bob = Principal::default();
            bob.id = Some(Id::new("P-bob"));
            bob.name = "Bob".to_owned();
            bob.email = Some("bob@\u{200b}x.org".to_owned());
            apply_outcome(picker.cast(), Ok(PrincipalSearch::Found(vec![bob])));
            let view = PICKER_STATE
                .get(picker.cast())
                .map(|cell| cell.borrow().view)
                .expect("a picker from `build`");
            let path = gtk_tree_path_new_first();
            gtk_tree_selection_select_path(gtk_tree_view_get_selection(view.cast()), path);
            gtk_tree_path_free(path);
            ANSWERED.store(true, Ordering::SeqCst);
            gtk_dialog_response(picker, GTK_RESPONSE_OK);
        }
        G_SOURCE_REMOVE
    }

    /// The row of the picker shows the address in its escaped form. The
    /// note of the pick shows that same form, not a second escape of it.
    #[test]
    fn the_pick_label_shows_the_address_as_the_row_shows_it() {
        let mut bob = Principal::default();
        bob.id = Some(Id::new("P-bob"));
        bob.name = "Bob".to_owned();
        bob.email = Some("bob@\u{200b}x.org".to_owned());
        let mut literal = bob.clone();
        literal.id = Some(Id::new("P-lit"));
        literal.email = Some("bob@[U+200B]x.org".to_owned());
        let rows = people(&[bob, literal]);
        let labels: Vec<String> = rows.iter().map(pick_label).collect();
        assert_eq!(rows[0].email, "bob@[U+200B]x.org");
        assert_eq!(labels[0], format!("{} <{}>", rows[0].name, rows[0].email));
        assert_eq!(labels[1], format!("{} <{}>", rows[1].name, rows[1].email));
        assert_ne!(labels[0], labels[1]);
    }

    /// The shown text that names the picked person.
    unsafe fn pick_note(entry: *mut GtkWidget) -> String {
        // SAFETY: the entry and its label are live, per the test.
        unsafe {
            let (note, _) = PICKED.get(entry.cast()).unwrap();
            let text = label_text(*note);
            assert_eq!(gtk_widget_get_visible(*note) != GFALSE, !text.is_empty());
            text
        }
    }

    /// A click on Find opens the picker. The person that the user selects
    /// there goes into the entry of the dialog as a principal id.
    #[test]
    fn find_writes_the_selected_person_into_the_entry() {
        crate::gtk_test_main::run(|| {
            // SAFETY: a fresh dialog with its children, on the GTK thread; the
            // dialog is destroyed below.
            unsafe {
                if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = MockServer::builder().start();
                let client = Client::connect(server.origin(), Credentials::none()).unwrap();
                let features = AccountFeatures::from_session(&client.session()).unwrap();
                let link = Arc::new(AccountLink::without_refresh(client, features));
                let dialog = gtk_dialog_new();
                let find = gtk_button_new();
                let entry = gtk_entry_new();
                let area = gtk_dialog_get_content_area(dialog.cast());
                gtk_container_add(area.cast(), find);
                gtk_container_add(area.cast(), entry);
                connect_find(dialog, find, entry, area, link, &TEST_TEXTS);
                gtk_widget_show_all(area);
                let note_at_start = pick_note(entry);
                ANSWERED.store(false, Ordering::SeqCst);
                let source = g_idle_add(Some(select_the_only_match), ptr::null_mut());
                gtk_button_clicked(find);
                let filled =
                    crate::gtk_test_main::pump_until(|| !widget::get_text(entry.cast()).is_empty());
                if !ANSWERED.load(Ordering::SeqCst) {
                    g_source_remove(source);
                }
                let text = widget::get_text(entry.cast());
                let pick = picked(entry);
                let note = pick_note(entry);
                widget::set_text(entry.cast(), "");
                widget::set_text(entry.cast(), "P-bob");
                let typed = (picked(entry), pick_note(entry));
                write_pick(entry, Id::new("P-bob"), "Bob");
                let picked_again = (picked(entry), pick_note(entry));
                gtk_widget_destroy(dialog);
                assert!(filled, "the entry stayed empty after the choice");
                assert_eq!(text, "P-bob");
                assert_eq!(note_at_start, "");
                assert_eq!(pick, Some(Id::new("P-bob")));
                assert_eq!(note, "Picked with Find: Bob <bob@[U+200B]x.org>");
                assert_eq!(typed, (None, String::new()), "the user typed the text");
                assert_eq!(picked_again.0, Some(Id::new("P-bob")));
                assert_eq!(picked_again.1, "Picked with Find: Bob");
            }
        });
    }

    /// The dialog with the Find button, for [`close_the_dialog_then_select`].
    static FIND_DIALOG: AtomicPtr<GtkWidget> = AtomicPtr::new(ptr::null_mut());

    /// The open picker, or NULL.
    ///
    /// # Safety
    ///
    /// Call on the GTK thread.
    unsafe fn open_picker() -> *mut GtkWidget {
        // SAFETY: the list and its windows are live on this thread. The list
        // is freed below; GTK owns the windows.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut picker = ptr::null_mut::<GtkWidget>();
            let mut node = list;
            while !node.is_null() {
                let window = (*node).data.cast::<GtkWidget>();
                if PICKER_STATE.get(window.cast()).is_some() {
                    picker = window;
                }
                node = (*node).next;
            }
            g_list_free(list);
            picker
        }
    }

    /// Waits for the running picker, then destroys the dialog that opened
    /// it. Then gives the picker one match, selects it and clicks Select.
    unsafe extern "C" fn close_the_dialog_then_select(_data: gpointer) -> gboolean {
        // SAFETY: the picker runs, thus it is live. The test holds a
        // reference to the entry of the destroyed dialog.
        unsafe {
            let picker = open_picker();
            if picker.is_null() {
                return G_SOURCE_CONTINUE;
            }
            gtk_widget_destroy(FIND_DIALOG.load(Ordering::SeqCst));
            let mut bob = Principal::default();
            bob.id = Some(Id::new("P-bob"));
            bob.name = "Bob".to_owned();
            apply_outcome(picker.cast(), Ok(PrincipalSearch::Found(vec![bob])));
            let view = PICKER_STATE
                .get(picker.cast())
                .map(|cell| cell.borrow().view)
                .expect("a picker from `build`");
            let path = gtk_tree_path_new_first();
            gtk_tree_selection_select_path(gtk_tree_view_get_selection(view.cast()), path);
            gtk_tree_path_free(path);
            ANSWERED.store(true, Ordering::SeqCst);
            gtk_dialog_response(picker, GTK_RESPONSE_OK);
        }
        G_SOURCE_REMOVE
    }

    /// Something destroys the picker while it runs. The code then makes no
    /// call on the freed picker, and gives no choice.
    #[test]
    fn a_picker_destroyed_while_it_runs_is_not_destroyed_again() {
        crate::gtk_test_main::run(|| {
            // SAFETY: fresh widgets on the GTK thread. The idle runs in the
            // nested loop of the picker. The test destroys the parent below.
            unsafe {
                if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = MockServer::builder().start();
                let client = Client::connect(server.origin(), Credentials::none()).unwrap();
                let features = AccountFeatures::from_session(&client.session()).unwrap();
                let link = Arc::new(AccountLink::without_refresh(client, features));
                let parent = gtk_window_new(0);
                g_idle_add(Some(crate::gtk_test_main::destroy_dialogs), ptr::null_mut());
                let mut chosen = people(&[Principal::new("Bob").with_id("P-none")]).pop();
                let criticals = crate::gtk_test_main::criticals_from(|| {
                    chosen = ask_for_principal(parent, link, &TEST_TEXTS, String::new());
                });
                gtk_widget_destroy(parent);
                assert_eq!(criticals, 0, "a call on the destroyed picker");
                assert!(chosen.is_none(), "a destroyed picker gave a choice");
            }
        });
    }

    /// The dialog with the Find button closes while the picker runs. A
    /// choice in the picker must not write into the entry of that dialog.
    #[test]
    fn a_choice_after_the_dialog_closed_does_not_write_into_its_entry() {
        crate::gtk_test_main::run(|| {
            // SAFETY: fresh widgets on the GTK thread. The test keeps one
            // reference to the entry, so the entry stays a valid object
            // after the destroy of its dialog, and releases it below.
            unsafe {
                if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = MockServer::builder().start();
                let client = Client::connect(server.origin(), Credentials::none()).unwrap();
                let features = AccountFeatures::from_session(&client.session()).unwrap();
                let link = Arc::new(AccountLink::without_refresh(client, features));
                let dialog = gtk_dialog_new();
                let find = gtk_button_new();
                let entry = gtk_entry_new();
                gobject_sys::g_object_ref(entry.cast());
                let area = gtk_dialog_get_content_area(dialog.cast());
                gtk_container_add(area.cast(), find);
                gtk_container_add(area.cast(), entry);
                connect_find(dialog, find, entry, area, link, &TEST_TEXTS);
                FIND_DIALOG.store(dialog, Ordering::SeqCst);
                ANSWERED.store(false, Ordering::SeqCst);
                let source = g_idle_add(Some(close_the_dialog_then_select), ptr::null_mut());
                gtk_button_clicked(find);
                let done = crate::gtk_test_main::pump_until(|| {
                    ANSWERED.load(Ordering::SeqCst) && open_picker().is_null()
                });
                if !ANSWERED.load(Ordering::SeqCst) {
                    g_source_remove(source);
                }
                let text = widget::get_text(entry.cast());
                g_object_unref(entry.cast());
                assert!(done, "the picker never closed");
                assert_eq!(
                    text, "",
                    "the choice went into the entry of a closed dialog"
                );
            }
        });
    }

    /// What [`capture_seeded_search_result`] found in the open picker once
    /// its search reached a final state: the search entry's text, and the
    /// status label's text.
    static SEEDED: Mutex<Option<(String, String)>> = Mutex::new(None);

    /// Waits for the picker that `find_with_already_typed_text_...` opens,
    /// and for its search to reach a final status (not empty, not still
    /// "Searching…"). Captures the search entry text and the status text,
    /// then cancels the picker. Never clicks Search itself: the only way
    /// the status can change from here is the seeded search `build` starts.
    unsafe extern "C" fn capture_seeded_search_result(_data: gpointer) -> gboolean {
        // SAFETY: the list and its windows are live on this thread.
        unsafe {
            let list = gtk_window_list_toplevels();
            let mut picker = ptr::null_mut::<GtkWidget>();
            let mut node = list;
            while !node.is_null() {
                let window = (*node).data.cast::<GtkWidget>();
                if PICKER_STATE.get(window.cast()).is_some() {
                    picker = window;
                }
                node = (*node).next;
            }
            g_list_free(list);
            if picker.is_null() {
                return G_SOURCE_CONTINUE;
            }
            let (status, search_entry) = {
                let cell = PICKER_STATE
                    .get(picker.cast())
                    .expect("a picker from `build`");
                let ui = cell.borrow();
                (ui.status, ui.search_entry)
            };
            let status_text = label_text(status.label());
            if status_text.is_empty() || status_text == translate(SEARCHING) {
                return G_SOURCE_CONTINUE;
            }
            let entry_text = widget::get_text(search_entry.cast());
            *SEEDED.lock().unwrap_or_else(|e| e.into_inner()) = Some((entry_text, status_text));
            gtk_dialog_response(picker, GTK_RESPONSE_CANCEL);
        }
        G_SOURCE_REMOVE
    }

    /// Find seeds the picker's search field with the text already typed in
    /// the principal entry, trimmed, and starts that search at once: the
    /// user does not have to retype it and press Search again.
    #[test]
    fn find_with_already_typed_text_seeds_and_starts_the_search() {
        crate::gtk_test_main::run(|| {
            // SAFETY: a fresh dialog with its children, on the GTK thread; the
            // dialog is destroyed below.
            unsafe {
                if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = MockServer::builder().start();
                let client = Client::connect(server.origin(), Credentials::none()).unwrap();
                let features = AccountFeatures::from_session(&client.session()).unwrap();
                let link = Arc::new(AccountLink::without_refresh(client, features));
                let dialog = gtk_dialog_new();
                let find = gtk_button_new();
                let entry = gtk_entry_new();
                widget::set_text(entry.cast(), "  bob@example.com  ");
                let area = gtk_dialog_get_content_area(dialog.cast());
                gtk_container_add(area.cast(), find);
                gtk_container_add(area.cast(), entry);
                connect_find(dialog, find, entry, area, link, &TEST_TEXTS);
                *SEEDED.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let source = g_idle_add(Some(capture_seeded_search_result), ptr::null_mut());
                gtk_button_clicked(find);
                let captured = crate::gtk_test_main::pump_until(|| {
                    SEEDED.lock().unwrap_or_else(|e| e.into_inner()).is_some()
                });
                if !captured {
                    g_source_remove(source);
                }
                let seeded = SEEDED.lock().unwrap_or_else(|e| e.into_inner()).take();
                gtk_widget_destroy(dialog);
                assert!(
                    captured,
                    "no search of the picker ever reached a final status; Find did not \
                     start a search for the already-typed text"
                );
                let (text, status_text) = seeded.expect("captured implies Some");
                assert_eq!(
                    text, "bob@example.com",
                    "Find did not seed the search entry with the trimmed typed text"
                );
                assert_eq!(
                    status_text,
                    translate(TEST_NO_RESULTS),
                    "expected the seeded search for an unseeded principal to find no matches"
                );
            }
        });
    }

    /// The shell goes offline while the Find dialog is open. A search must
    /// send nothing and show the offline note, and it works again online.
    #[test]
    fn a_search_while_the_shell_is_offline_sends_nothing() {
        use crate::link::ShellOffline;

        with_display(|| {
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features = AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            // SAFETY: a parent and a picker on the GTK thread; both are destroyed below.
            unsafe {
                let parent = gtk_dialog_new();
                let shell = ShellOffline::set(true);
                let before = server.api_requests();
                let dialog = build(parent, link, &TEST_TEXTS, "bob".to_owned());
                let (status, button) = {
                    let ui = PICKER_STATE.get(dialog.cast()).unwrap().borrow();
                    (ui.status, ui.search_button)
                };
                let offline = label_text(status.label());
                let usable = gtk_widget_get_sensitive(button);

                drop(shell);
                let _shell = ShellOffline::set(false);
                let sent = server.api_requests() - before;
                gtk_button_clicked(button);
                let found = crate::gtk_test_main::pump_until(|| {
                    label_text(status.label()) == translate(TEST_NO_RESULTS)
                });
                gtk_widget_destroy(dialog);
                gtk_widget_destroy(parent);
                assert_eq!(offline, translate(OFFLINE));
                assert_eq!(usable, GTRUE, "the user cannot search again");
                assert_eq!(sent, 0, "an offline search sent a request");
                assert!(found, "the search did not work after the reconnect");
            }
        });
    }
}
