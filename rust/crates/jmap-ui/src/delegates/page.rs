// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapDelegatesPage`: the Delegates page of the account editor. It is a
//! `GtkScrolledWindow` subclass that implements `EMailConfigPage`, as
//! [`crate::vacation::page`] is, and it follows that page in every
//! structural decision. Read that file first: it explains the parent
//! choice, the qdata state box and the asynchronous load.
//!
//! The page lists the delegates that [`crate::delegation::list_delegates`]
//! finds in the account's own calendars, address books and mail folders. Each
//! row shows the calendar, address book and mail level in its own column.
//! Add, Change and Revoke write at once, on their own click. `submit` always
//! succeeds with no server call. The Add dialog finds a person with
//! `Principal/query` through the `person_picker` module, or takes a typed id.
//!
//! The list is a `GtkTreeView` over a `GtkListStore` of four text columns,
//! the same construction as [`crate::filters::page`]: rows go in through
//! `gtk_list_store_insert_with_valuesv`, so this file never allocates a
//! `GtkTreeIter`. The selection is read back as a `GtkTreePath`, the same
//! way [`crate::filters::page`] reads its own list's selection; the
//! principal id of the selected row comes from a plain `Vec` kept parallel
//! to the store's rows, not from the store itself.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::{CStr, c_int};
use std::ptr;
use std::sync::Arc;

use eds_sys::ESource;
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GTK_ORIENTATION_HORIZONTAL,
    GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK, GTK_SELECTION_BROWSE,
    GtkListStore, GtkTreeModel, GtkTreePath, GtkWidget, GtkWindow, e_mail_config_page_get_type,
    gtk_box_new, gtk_box_pack_start, gtk_button_new_with_mnemonic, gtk_combo_box_get_active,
    gtk_combo_box_set_active, gtk_combo_box_text_append, gtk_combo_box_text_new, gtk_container_add,
    gtk_container_set_border_width, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_dialog_set_default_response,
    gtk_dialog_set_response_sensitive, gtk_entry_new, gtk_entry_set_activates_default,
    gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget, gtk_list_store_clear,
    gtk_list_store_newv, gtk_scrolled_window_get_type, gtk_tree_selection_set_mode,
    gtk_tree_view_get_selection, gtk_tree_view_new_with_model, gtk_tree_view_set_headers_visible,
    gtk_widget_get_toplevel, gtk_widget_set_hexpand, gtk_widget_set_sensitive,
    gtk_widget_set_vexpand, gtk_widget_show_all, gtk_window_get_type, gtk_window_set_title,
    gtk_window_set_transient_for,
};
use glib_sys::{GFALSE, GTRUE, GType, gpointer};
#[cfg(test)]
use gobject_sys::g_type_from_name;
use gobject_sys::{
    G_TYPE_STRING, GObject, GObjectClass, GTypeInstance, g_object_unref, g_signal_connect_data,
    g_type_check_instance_is_a,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::guard;
use jmap_proto::Id;

use crate::delegates::io::{self, Loaded};
use crate::delegation::{
    AddressBookDelegationLevel, CalendarDelegationLevel, Delegate, MailDelegationLevel,
    WRITTEN_RELOAD_FAILED, WriteError,
};
use crate::dispatch;
use crate::hold::Hold;
#[cfg(test)]
use crate::link::LoadOutcome;
use crate::link::{self, AccountLink, SendSource};
use crate::page_load::{self, LoadWait, LoadedPage, ShellChange};
use crate::person_picker::{self, PickerTexts};
use crate::status_bar::{StatusBar, StatusKind};
use crate::tree_list::{add_text_column, append_text_row, selected_row};
use crate::widget;

const NAME: &CStr = c"JmapDelegatesPage";
const STATE: ObjectData<RefCell<UiState>> = ObjectData::new(c"jmap-delegates-page-state");
/// The Add dialog's own principal entry and level combos, read back by
/// [`on_add_field_changed`] on each of their `changed` signals (item 179(e)).
const ADD_FIELDS: ObjectData<(
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
)> = ObjectData::new(c"jmap-delegates-add-fields");

/// `GtkScrolledWindow`'s `hscrollbar-policy`/`vscrollbar-policy` values
/// (`gtkscrolledwindow.h`: ALWAYS = 0, AUTOMATIC = 1, NEVER = 2), the same
/// constants [`crate::vacation::page`] defines.
const GTK_POLICY_NEVER: c_int = 2;

const COLUMN_PRINCIPAL: c_int = 0;
const COLUMN_CALENDAR: c_int = 1;
const COLUMN_BOOK: c_int = 2;
const COLUMN_MAIL: c_int = 3;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr =
    N_(c"This account’s server does not offer calendar or address book sharing.");
const NO_DELEGATES: &CStr = N_(c"No delegates yet.");
const OFFLINE: &CStr = N_(c"You are offline. Delegates cannot be read until you reconnect.");
// TRANSLATORS: %1$s is the reason the mail server gave.
const LOAD_FAILED: &CStr = N_(c"Delegates could not be read: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave.
const REVOKE_FAILED: &CStr = N_(c"The delegate could not be removed: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave.
const GRANT_FAILED: &CStr = N_(c"The delegate could not be added: %1$s");

const DELEGATE_COLUMN_TITLE: &CStr = N_(c"Delegate");
const CALENDAR_COLUMN_TITLE: &CStr = N_(c"Calendars");
const BOOK_COLUMN_TITLE: &CStr = N_(c"Address Books");
const MAIL_COLUMN_TITLE: &CStr = N_(c"Mail");

const REVOKE_LABEL: &CStr = N_(c"Re_voke");
const ADD_LABEL: &CStr = N_(c"_Add…");
// The Add dialog's own OK button completes the action with no further
// dialog, so HIG wording drops the ellipsis `ADD_LABEL` needs for the page
// button that opens this dialog.
const ADD_CONFIRM_LABEL: &CStr = N_(c"_Add");
const ADD_DIALOG_TITLE: &CStr = N_(c"Add Delegate");
// Item 193(a): the page button that opens the same dialog prefilled with
// the selected row's principal and levels, to change them. Mnemonic "h",
// distinct from Add's "a" and Revoke's "v".
const CHANGE_LABEL: &CStr = N_(c"C_hange…");
// As `ADD_CONFIRM_LABEL`: the dialog's own OK button needs no ellipsis.
const CHANGE_CONFIRM_LABEL: &CStr = N_(c"_Change");
const CHANGE_DIALOG_TITLE: &CStr = N_(c"Change Delegate");
// TRANSLATORS: %1$s is the reason the mail server gave.
const CHANGE_FAILED: &CStr = N_(c"The delegate could not be changed: %1$s");
const PRINCIPAL_LABEL: &CStr = N_(c"_Delegate:");
const CALENDAR_LEVEL_LABEL: &CStr = N_(c"Ca_lendar access:");
const BOOK_LEVEL_LABEL: &CStr = N_(c"Address _book access:");
const MAIL_LEVEL_LABEL: &CStr = N_(c"_Mail access:");

const FIND_LABEL: &CStr = N_(c"_Find…");
const PICKER_DIALOG_TITLE: &CStr = N_(c"Find Delegate");
const PICKER_NO_RESULTS: &CStr = N_(c"No delegates matched.");
const PICKER_NOT_SUPPORTED: &CStr =
    N_(c"This server does not support directory search. Enter the delegate’s ID directly.");
static PICKER_TEXTS: PickerTexts = PickerTexts {
    title: PICKER_DIALOG_TITLE,
    no_results: PICKER_NO_RESULTS,
    not_supported: PICKER_NOT_SUPPORTED,
};

/// The calendar level combo's items, in the order it offers them.
const CALENDAR_LEVELS: [CalendarDelegationLevel; 5] = [
    CalendarDelegationLevel::None,
    CalendarDelegationLevel::FreeBusyOnly,
    CalendarDelegationLevel::Reviewer,
    CalendarDelegationLevel::Author,
    CalendarDelegationLevel::Editor,
];

/// The address book level combo's items, in the order it offers them.
const BOOK_LEVELS: [AddressBookDelegationLevel; 3] = [
    AddressBookDelegationLevel::None,
    AddressBookDelegationLevel::Reviewer,
    AddressBookDelegationLevel::Author,
];

/// The mail level combo's items, in the order it offers them.
const MAIL_LEVELS: [MailDelegationLevel; 4] = [
    MailDelegationLevel::None,
    MailDelegationLevel::Reviewer,
    MailDelegationLevel::Author,
    MailDelegationLevel::Editor,
];

/// The item of `items` a combo's active index names. `gtk_combo_box_get_active`
/// answers -1 for "nothing chosen", which becomes `None` here, the same
/// contract `crate::filters::rule_dialog::item_at` gives its own combos.
fn level_at<T: Copy>(items: &[T], index: c_int) -> Option<T> {
    usize::try_from(index)
        .ok()
        .and_then(|at| items.get(at))
        .copied()
}

/// `level_at`'s inverse: the combo index `value` sits at in `items`. Falls
/// back to index 0 ("No access") if `value` is somehow not one of `items`,
/// which would mean [`CALENDAR_LEVELS`] or [`BOOK_LEVELS`] no longer lists
/// every value of its enum; `tests::every_level_round_trips_through_its_combo`
/// pins that this does not happen.
fn combo_index_of<T: Copy + PartialEq>(items: &[T], value: T) -> c_int {
    items
        .iter()
        .position(|item| *item == value)
        .and_then(|index| c_int::try_from(index).ok())
        .unwrap_or(0)
}

/// What the Add/Change dialog ([`build_add_dialog`]) asks for: a principal
/// and the two access levels to grant it. For an existing delegate (item
/// 193(a), [`act_change`]), the principal is fixed and shown read-only:
/// changing which principal a row names is Revoke then Add, not an edit of
/// the row's levels.
struct GrantDraft {
    principal: String,
    /// The principal that the user picked with Find.
    picked: Option<Id>,
    principal_editable: bool,
    calendar: CalendarDelegationLevel,
    book: AddressBookDelegationLevel,
    mail: MailDelegationLevel,
}

impl GrantDraft {
    /// The Add dialog's starting point: an empty, editable principal field
    /// and "No access" for all three levels.
    fn new_delegate() -> Self {
        GrantDraft {
            principal: String::new(),
            picked: None,
            principal_editable: true,
            calendar: CalendarDelegationLevel::None,
            book: AddressBookDelegationLevel::None,
            mail: MailDelegationLevel::None,
        }
    }

    /// The Change dialog's starting point: a fixed principal and its
    /// current levels.
    fn existing(
        principal_display: &str,
        calendar: CalendarDelegationLevel,
        book: AddressBookDelegationLevel,
        mail: MailDelegationLevel,
    ) -> Self {
        GrantDraft {
            principal: principal_display.to_owned(),
            picked: None,
            principal_editable: false,
            calendar,
            book,
            mail,
        }
    }
}

/// All page state, in a box as qdata.
pub(crate) struct UiState {
    link: Option<Arc<AccountLink>>,
    status: StatusBar,
    view: *mut GtkWidget,
    store: *mut GtkListStore,
    revoke: *mut GtkWidget,
    add: *mut GtkWidget,
    /// Item 193(a): a "Change…" button, next to Add and Revoke. Sensitive
    /// under the same condition as Revoke ([`update_sensitivity`]).
    change: *mut GtkWidget,
    /// Parallel to the store's rows: row `i`'s delegate. The selected row's
    /// principal and levels come from here, not from reading the store
    /// back, the same division [`crate::filters::page`]'s own form keeps
    /// between the widgets and the data they show.
    delegates: Vec<Delegate>,
    /// The kinds of a Change that did not end with a new list: calendars,
    /// address books, mail. The next Change of the person writes them also
    /// when the user keeps the shown level, because the row shows the highest
    /// level of a kind, and a part of its collections can have a different one.
    unfinished: BTreeMap<Id, [bool; 3]>,
    /// The best-effort name/email labels [`fill_list`] drew the rows from
    /// (item 179(f)), kept so [`act_change`] can show the same text in the
    /// Change dialog's read-only principal field instead of the raw id.
    labels: BTreeMap<Id, String>,
    /// Item 180(c)'s "went offline while the page was open" half: true once
    /// [`page_load::apply_offline_change`] has made this page read-only. A
    /// page whose initial load never finished (`link` is still `None`) never
    /// sets this: it already shows its own offline message.
    offline: bool,
    /// True from the start of a write until its answer arrives. The page is
    /// read-only meanwhile, so that a second write cannot start.
    busy: bool,
    /// The account source and the wait for the shell.
    load: LoadWait,
}

/// The qdata of the page, while the page is alive.
///
/// # Safety
///
/// `page` must be a live `JmapDelegatesPage`. The reference must not live
/// longer than the page (callers use it in one main-loop callback).
unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
    // SAFETY: per the contract. instance_init sets the data one time.
    unsafe { STATE.get(page) }
}

pub struct DelegatesPage;

// SAFETY: the parent is GtkScrolledWindow. type_sizes() gets its sizes from
// the running type system. The subclass adds no inline fields (the state is
// qdata). GTypeInstance and GObjectClass are prefixes of all GObject-derived
// structs, so the casts in the trampolines stay in bounds. Same reasoning as
// `crate::vacation::page::VacationPage`.
unsafe impl ObjectSubclass for DelegatesPage {
    const NAME: &'static CStr = NAME;
    type Instance = GTypeInstance;
    type Class = GObjectClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type initializes itself.
        unsafe { gtk_scrolled_window_get_type() }
    }

    fn type_sizes() -> TypeSizes {
        TypeSizes::of_parent(Self::parent_type())
    }

    fn interfaces() -> Vec<InterfaceDecl> {
        vec![InterfaceDecl::filled_by::<PageInterface>()]
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: GObject passes a live instance. The parent initialized its
        // scrolled-window part before this call.
        unsafe { build_widgets(instance.cast::<GObject>()) };
    }
}

/// Fills the copy of `EMailConfigPageInterface` for the page.
struct PageInterface;

// SAFETY: as `crate::vacation::page::PageInterface`.
unsafe impl InterfaceImpl for PageInterface {
    type Vtable = EMailConfigPageInterface;

    fn gtype() -> GType {
        // SAFETY: no arguments, and the type initializes itself.
        unsafe { e_mail_config_page_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: this is the page copy of the vtable.
        let vtable = unsafe { &mut *vtable };
        vtable.title = translate_static(N_(c"Delegates"));
        // After Server Filters (551); this page writes nothing yet.
        vtable.sort_order = 552;
        vtable.submit = Some(page_load::submit_nothing);
        vtable.submit_finish = Some(page_load::submit_nothing_finish);
    }
}

/// Rewrites the list from `loaded`, including the parallel `delegates` and
/// `labels` [`on_revoke`] and [`act_change`] read the selected row from, and
/// sets the status label and the list's sensitivity. Used both after the
/// initial load and after a successful [`on_revoke`]/[`act_change`] round
/// trip.
///
/// # Safety
///
/// `cell` must be the state of a live page, on the main thread. No borrow of
/// it may be held.
unsafe fn fill_list(cell: &RefCell<UiState>, loaded: &Loaded) {
    let (status, store, offline) = {
        let ui = cell.borrow();
        (ui.status, ui.store, ui.offline)
    };
    // SAFETY: these are live children of the page. No borrow of `cell` is
    // held during these calls.
    unsafe {
        gtk_list_store_clear(store);
        for delegate in &loaded.delegates {
            let principal_text = loaded
                .labels
                .get(&delegate.principal_id)
                .map(String::as_str)
                .unwrap_or_else(|| delegate.principal_id.as_str());
            append_text_row(
                store,
                [
                    principal_text,
                    &calendar_level_label(delegate.calendar_level),
                    &address_book_level_label(delegate.address_book_level),
                    &mail_level_label(delegate.mail_level),
                ],
            );
        }
        let (text, kind) = if offline {
            (translate(OFFLINE), StatusKind::Warning)
        } else if loaded.delegates.is_empty() {
            (translate(NO_DELEGATES), StatusKind::Info)
        } else {
            (String::new(), StatusKind::Info)
        };
        status.set(&text, kind);
    }
    {
        let mut ui = cell.borrow_mut();
        ui.delegates = loaded.delegates.clone();
        ui.labels = loaded.labels.clone();
    }
    // SAFETY: the widgets are live, and no borrow of `cell` is held.
    unsafe { update_sensitivity(cell) };
}

/// `delegates` with the levels of `written`. A person with no access is not in
/// the list, as after a load.
fn with_written(mut delegates: Vec<Delegate>, written: Delegate) -> Vec<Delegate> {
    let no_access = written.calendar_level == CalendarDelegationLevel::None
        && written.address_book_level == AddressBookDelegationLevel::None
        && written.mail_level == MailDelegationLevel::None;
    if no_access {
        delegates.retain(|delegate| delegate.principal_id != written.principal_id);
    } else if let Some(shown) = delegates
        .iter_mut()
        .find(|delegate| delegate.principal_id == written.principal_id)
    {
        *shown = written;
    }
    delegates
}

/// The text a calendar delegation level shows in its column.
fn calendar_level_label(level: CalendarDelegationLevel) -> String {
    translate(match level {
        CalendarDelegationLevel::None => N_(c"No access"),
        CalendarDelegationLevel::FreeBusyOnly => N_(c"Free/busy only"),
        CalendarDelegationLevel::Reviewer => N_(c"Reviewer"),
        CalendarDelegationLevel::Author => N_(c"Author"),
        CalendarDelegationLevel::Editor => N_(c"Editor"),
    })
}

/// The text an address book delegation level shows in its column.
fn address_book_level_label(level: AddressBookDelegationLevel) -> String {
    translate(match level {
        AddressBookDelegationLevel::None => N_(c"No access"),
        AddressBookDelegationLevel::Reviewer => N_(c"Reviewer"),
        AddressBookDelegationLevel::Author => N_(c"Author"),
    })
}

/// The text a mail delegation level shows in its column.
fn mail_level_label(level: MailDelegationLevel) -> String {
    translate(match level {
        MailDelegationLevel::None => N_(c"No access"),
        MailDelegationLevel::Reviewer => N_(c"Reviewer"),
        MailDelegationLevel::Author => N_(c"Author"),
        MailDelegationLevel::Editor => N_(c"Editor"),
    })
}

/// Builds the only child of the page (a vertical box with the widgets) and
/// stores the [`UiState`]. The list starts insensitive and empty. The load
/// fills it, or shows why not in the status label.
///
/// # Safety
///
/// `page` must be a freshly initialised `JmapDelegatesPage` instance.
unsafe fn build_widgets(page: *mut GObject) {
    // SAFETY: the contract of this function. The shell singleton is NULL or live.
    unsafe { build_widgets_with(page, link::default_shell()) };
}

/// [`build_widgets`] with the shell to watch, NULL for none.
///
/// # Safety
///
/// As [`build_widgets`]. `shell` must be NULL or a live GObject.
unsafe fn build_widgets_with(page: *mut GObject, shell: *mut GObject) {
    // SAFETY: the instance is a GtkScrolledWindow that the parent
    // initialized, as the container cast requires. GTK3 adds a viewport
    // around the box. Each widget below is new, and its container owns it.
    unsafe {
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = StatusBar::build(content.cast());
        status.set(&translate(CONTACTING), StatusKind::Info);

        let mut column_types = [G_TYPE_STRING, G_TYPE_STRING, G_TYPE_STRING, G_TYPE_STRING];
        let store = gtk_list_store_newv(4, column_types.as_mut_ptr());
        let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
        // SAFETY: the view owns the only remaining reference once this one
        // is released, the same pattern as the filters page's script list.
        g_object_unref(store.cast());
        gtk_tree_view_set_headers_visible(view.cast(), GTRUE);
        widget::set_accessible_name(view.cast(), &translate(DELEGATE_COLUMN_TITLE));
        add_text_column(view, DELEGATE_COLUMN_TITLE, COLUMN_PRINCIPAL, true);
        add_text_column(view, CALENDAR_COLUMN_TITLE, COLUMN_CALENDAR, false);
        add_text_column(view, BOOK_COLUMN_TITLE, COLUMN_BOOK, false);
        add_text_column(view, MAIL_COLUMN_TITLE, COLUMN_MAIL, false);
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

        let revoke = gtk_button_new_with_mnemonic(translate_static(REVOKE_LABEL));
        gtk_box_pack_start(buttons.cast(), revoke, GFALSE, GFALSE, 0);
        gtk_widget_set_sensitive(revoke, GFALSE);

        gtk_widget_show_all(page.cast());

        page_load::connect_shell::<DelegatesPage>(page, shell);

        STATE.set(
            page,
            RefCell::new(UiState {
                link: None,
                status,
                view,
                store,
                revoke,
                add,
                change,
                delegates: Vec::new(),
                labels: BTreeMap::new(),
                unfinished: BTreeMap::new(),
                offline: false,
                load: LoadWait::default(),
                busy: false,
            }),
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
            revoke.cast(),
            c"clicked".as_ptr(),
            gcallback(on_revoke as unsafe extern "C" fn(*mut GObject, gpointer)),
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
        // Item 193(a): a double-click or Enter on a row opens the same
        // Change dialog as the button, the usual GTK list-editing shape.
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

/// Sets the sensitivity of the list and of the Add, Revoke and Change
/// buttons. All four need a reachable account that is online, with no write
/// in flight. Revoke and Change also need a selected row.
///
/// Every path that changes one of these conditions calls this function. Thus
/// the order of the events (a write answer, an offline change) does not matter.
///
/// # Safety
///
/// `cell` must be the state of a live page, on the main thread. No borrow
/// of it may be held.
unsafe fn update_sensitivity(cell: &RefCell<UiState>) {
    let (view, add, revoke, change, selected, usable) = {
        let ui = cell.borrow();
        // SAFETY: the view is a live child of the page.
        let selected = unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) };
        let usable = writable(&ui);
        (ui.view, ui.add, ui.revoke, ui.change, selected, usable)
    };
    let row_action = flag(usable && selected.is_some());
    // SAFETY: all four are live children of the page.
    unsafe {
        gtk_widget_set_sensitive(view, flag(usable));
        gtk_widget_set_sensitive(add, flag(usable));
        gtk_widget_set_sensitive(revoke, row_action);
        gtk_widget_set_sensitive(change, row_action);
    }
}

/// True when the page can start a write: it has a link, it is online, and no
/// other write is in flight.
fn writable(ui: &UiState) -> bool {
    ui.link.is_some() && !ui.offline && !ui.busy
}

/// Marks the start of a write and makes the page read-only until
/// [`apply_write_outcome`].
///
/// # Safety
///
/// As [`update_sensitivity`].
unsafe fn begin_write(cell: &RefCell<UiState>) {
    cell.borrow_mut().busy = true;
    // SAFETY: per the contract of this function.
    unsafe { update_sensitivity(cell) };
}

/// `GFALSE`/`GTRUE` for a `bool`.
fn flag(value: bool) -> glib_sys::gboolean {
    if value { GTRUE } else { GFALSE }
}

/// The `changed` handler of the list selection: only the Revoke and Change
/// buttons' sensitivity depends on it, so this never touches the store.
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page the selection belongs to.
unsafe extern "C" fn on_selection_changed(_selection: *mut GObject, page: gpointer) {
    guard("JmapDelegatesPage::selection-changed", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: as above.
        unsafe { update_sensitivity(cell) };
    });
}

/// The `clicked` handler of the Revoke button: clears the selected
/// delegate's access and reloads the list, both on a worker thread (the
/// same `dispatch::spawn_for` shape [`create`] uses for the initial load).
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page the button belongs to.
unsafe extern "C" fn on_revoke(_button: *mut GObject, page: gpointer) {
    guard("JmapDelegatesPage::revoke", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        let (link, principal_id) = {
            let ui = cell.borrow();
            let Some(link) = ui.link.clone() else {
                return;
            };
            // SAFETY: the view is a live child of the page.
            let Some(row) = (unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) })
            else {
                return;
            };
            let Some(delegate) = ui.delegates.get(row).cloned() else {
                return;
            };
            (link, delegate.principal_id)
        };
        // SAFETY: the widgets are live, and no borrow of `cell` is held.
        unsafe { begin_write(cell) };
        tracing::trace!(action = "revoke", "delegates: action started");
        let work = move || io::revoke(&link, &principal_id);
        let finish = |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
            // SAFETY: `with_strong` gives the live page.
            unsafe { apply_write_outcome(page, outcome, REVOKE_FAILED, "revoke") };
        };
        // SAFETY: `page` is the live page handling this click.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

/// Builds the Add/Change dialog, unshown and not yet run, from `draft`
/// (item 193(a): [`GrantDraft::new_delegate`] for Add,
/// [`GrantDraft::existing`] for Change). Returns the dialog, the principal
/// entry, the calendar and address book level combo boxes, and the Find
/// button that opens the principal picker.
/// Split out from [`ask_for_grant`] so a test can check the dialog's
/// keyboard behaviour without running its nested main loop, the same split
/// `crate::filters::page::build_name_dialog`/`ask_for_name` uses.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn build_add_dialog(
    page: *mut GObject,
    title: &'static CStr,
    confirm_label: &'static CStr,
    draft: &GrantDraft,
) -> (
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
    *mut GtkWidget,
) {
    // SAFETY: the page is live, per the contract. Every widget is new, and
    // the caller owns the returned dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(title));
        let toplevel = gtk_widget_get_toplevel(page.cast());
        // As `build_name_dialog`: before the editor packs the page, its
        // toplevel is the page itself, which is no window.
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
        // GNOME HIG: 12px between a dialog's content and its edges.
        gtk_container_set_border_width(content_area.cast(), 12);
        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(content_area.cast(), content);

        let principal_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let principal_label = gtk_label_new_with_mnemonic(translate_static(PRINCIPAL_LABEL));
        let principal_entry = gtk_entry_new();
        gtk_entry_set_activates_default(principal_entry.cast(), GTRUE);
        widget::set_text(principal_entry.cast(), &draft.principal);
        gtk_label_set_mnemonic_widget(principal_label.cast(), principal_entry);
        gtk_box_pack_start(principal_row.cast(), principal_label, GFALSE, GFALSE, 0);
        gtk_widget_set_hexpand(principal_entry, GTRUE);
        gtk_box_pack_start(principal_row.cast(), principal_entry, GTRUE, GTRUE, 0);

        let find = gtk_button_new_with_mnemonic(translate_static(FIND_LABEL));
        gtk_box_pack_start(principal_row.cast(), find, GFALSE, GFALSE, 0);
        gtk_box_pack_start(content.cast(), principal_row, GFALSE, GFALSE, 0);
        if !draft.principal_editable {
            // Change (193(a)): the principal is fixed, so the entry neither
            // takes input nor offers Find to replace it.
            gtk_widget_set_sensitive(principal_entry, GFALSE);
            gtk_widget_set_sensitive(find, GFALSE);
        } else if let Some(link) = state(page).and_then(|cell| cell.borrow().link.clone()) {
            // The picker needs a live link to query with. The Add button
            // itself is only ever sensitive once the page has one
            // (`fill_list`), so `None` here only happens in a test building
            // this dialog on a bare page; disable Find rather than wire a
            // click that can never answer.
            person_picker::connect_find(
                dialog,
                find,
                principal_entry,
                content,
                link,
                &PICKER_TEXTS,
            );
        } else {
            gtk_widget_set_sensitive(find, GFALSE);
        }

        let calendar_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let calendar_label = gtk_label_new_with_mnemonic(translate_static(CALENDAR_LEVEL_LABEL));
        let calendar_combo = gtk_combo_box_text_new();
        for level in CALENDAR_LEVELS {
            let text = cstring_lossy(&calendar_level_label(level));
            gtk_combo_box_text_append(calendar_combo.cast(), ptr::null(), text.as_ptr());
        }
        gtk_combo_box_set_active(
            calendar_combo.cast(),
            combo_index_of(&CALENDAR_LEVELS, draft.calendar),
        );
        gtk_label_set_mnemonic_widget(calendar_label.cast(), calendar_combo);
        gtk_box_pack_start(calendar_row.cast(), calendar_label, GFALSE, GFALSE, 0);
        gtk_widget_set_hexpand(calendar_combo, GTRUE);
        gtk_box_pack_start(calendar_row.cast(), calendar_combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), calendar_row, GFALSE, GFALSE, 0);

        let book_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let book_label = gtk_label_new_with_mnemonic(translate_static(BOOK_LEVEL_LABEL));
        let book_combo = gtk_combo_box_text_new();
        for level in BOOK_LEVELS {
            let text = cstring_lossy(&address_book_level_label(level));
            gtk_combo_box_text_append(book_combo.cast(), ptr::null(), text.as_ptr());
        }
        gtk_combo_box_set_active(book_combo.cast(), combo_index_of(&BOOK_LEVELS, draft.book));
        gtk_label_set_mnemonic_widget(book_label.cast(), book_combo);
        gtk_box_pack_start(book_row.cast(), book_label, GFALSE, GFALSE, 0);
        gtk_widget_set_hexpand(book_combo, GTRUE);
        gtk_box_pack_start(book_row.cast(), book_combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), book_row, GFALSE, GFALSE, 0);

        let mail_row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let mail_label = gtk_label_new_with_mnemonic(translate_static(MAIL_LEVEL_LABEL));
        let mail_combo = gtk_combo_box_text_new();
        for level in MAIL_LEVELS {
            let text = cstring_lossy(&mail_level_label(level));
            gtk_combo_box_text_append(mail_combo.cast(), ptr::null(), text.as_ptr());
        }
        gtk_combo_box_set_active(mail_combo.cast(), combo_index_of(&MAIL_LEVELS, draft.mail));
        gtk_label_set_mnemonic_widget(mail_label.cast(), mail_combo);
        gtk_box_pack_start(mail_row.cast(), mail_label, GFALSE, GFALSE, 0);
        gtk_widget_set_hexpand(mail_combo, GTRUE);
        gtk_box_pack_start(mail_row.cast(), mail_combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), mail_row, GFALSE, GFALSE, 0);

        // 179(e): OK must not close the dialog on an empty or no-access
        // delegate. Each field's own `changed` keeps the response's
        // sensitivity at `add_is_valid`'s answer, read back by its key on
        // the dialog rather than captured, so one handler serves all four.
        ADD_FIELDS.set(
            dialog.cast(),
            (principal_entry, calendar_combo, book_combo, mail_combo),
        );
        for field in [principal_entry, calendar_combo, book_combo, mail_combo] {
            g_signal_connect_data(
                field.cast(),
                c"changed".as_ptr(),
                gcallback(on_add_field_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
                dialog.cast(),
                None,
                0,
            );
        }
        gtk_dialog_set_response_sensitive(
            dialog.cast(),
            GTK_RESPONSE_OK,
            if add_is_valid(principal_entry, calendar_combo, book_combo, mail_combo) {
                GTRUE
            } else {
                GFALSE
            },
        );

        (
            dialog,
            principal_entry,
            calendar_combo,
            book_combo,
            mail_combo,
            find,
        )
    }
}

/// Whether the Add dialog's current fields grant anything: a non-empty,
/// non-whitespace principal, and at least one level above "No access"
/// (179(e)). A grant of no level would write nothing, so it is treated the
/// same as an empty principal.
///
/// # Safety
///
/// `entry`, `calendar_combo`, `book_combo` and `mail_combo` must be live
/// children of an open Add dialog.
unsafe fn add_is_valid(
    entry: *mut GtkWidget,
    calendar_combo: *mut GtkWidget,
    book_combo: *mut GtkWidget,
    mail_combo: *mut GtkWidget,
) -> bool {
    // SAFETY: per the contract.
    unsafe {
        if widget::get_text(entry.cast()).trim().is_empty() {
            return false;
        }
        let calendar_level = level_at(
            &CALENDAR_LEVELS,
            gtk_combo_box_get_active(calendar_combo.cast()),
        )
        .unwrap_or(CalendarDelegationLevel::None);
        let book_level = level_at(&BOOK_LEVELS, gtk_combo_box_get_active(book_combo.cast()))
            .unwrap_or(AddressBookDelegationLevel::None);
        let mail_level = level_at(&MAIL_LEVELS, gtk_combo_box_get_active(mail_combo.cast()))
            .unwrap_or(MailDelegationLevel::None);
        calendar_level != CalendarDelegationLevel::None
            || book_level != AddressBookDelegationLevel::None
            || mail_level != MailDelegationLevel::None
    }
}

/// The `changed` handler of the Add dialog's principal entry and its three
/// level combos: keeps the OK response's sensitivity at [`add_is_valid`]'s
/// answer, so Enter and the button cannot close the dialog on a delegate
/// that grants nothing (179(e)).
///
/// # Safety
///
/// The GLib signal system calls this. `dialog` is the data pointer of each
/// connection: the live Add dialog the changed field belongs to.
unsafe extern "C" fn on_add_field_changed(_widget: *mut GObject, dialog: gpointer) {
    guard("JmapDelegatesPage::add_field_changed", (), || {
        // SAFETY: the Add dialog is live, because one of its own fields
        // just emitted.
        let Some(&(entry, calendar_combo, book_combo, mail_combo)) =
            (unsafe { ADD_FIELDS.get(dialog.cast::<GObject>()) })
        else {
            return;
        };
        // SAFETY: as above.
        let valid = unsafe { add_is_valid(entry, calendar_combo, book_combo, mail_combo) };
        // SAFETY: `dialog` is the live Add dialog.
        unsafe {
            gtk_dialog_set_response_sensitive(
                dialog.cast(),
                GTK_RESPONSE_OK,
                if valid { GTRUE } else { GFALSE },
            )
        };
    });
}

/// Asks for a new delegate's principal (an id, or an address `on_add`
/// resolves to one) and the two access levels to grant it, in a modal
/// dialog. `None` means the user cancelled, or left the principal field
/// empty.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn ask_for_grant(
    page: *mut GObject,
    title: &'static CStr,
    confirm_label: &'static CStr,
    draft: &GrantDraft,
) -> Option<GrantDraft> {
    // SAFETY: the page is live, per the contract. The dialog owns its
    // children, and this function destroys the dialog.
    unsafe {
        let (dialog, entry, calendar_combo, book_combo, mail_combo, _find) =
            build_add_dialog(page, title, confirm_label, draft);
        let hold = Hold::new(dialog.cast());
        gtk_widget_show_all(dialog);

        let response = gtk_dialog_run(dialog.cast());
        let result = (response == GTK_RESPONSE_OK)
            .then(|| widget::get_text(entry.cast()).trim().to_owned())
            .filter(|text| !text.is_empty())
            .map(|principal| {
                let calendar = level_at(
                    &CALENDAR_LEVELS,
                    gtk_combo_box_get_active(calendar_combo.cast()),
                )
                .unwrap_or(CalendarDelegationLevel::None);
                let book = level_at(&BOOK_LEVELS, gtk_combo_box_get_active(book_combo.cast()))
                    .unwrap_or(AddressBookDelegationLevel::None);
                let mail = level_at(&MAIL_LEVELS, gtk_combo_box_get_active(mail_combo.cast()))
                    .unwrap_or(MailDelegationLevel::None);
                GrantDraft {
                    principal,
                    picked: person_picker::picked(entry),
                    principal_editable: draft.principal_editable,
                    calendar,
                    book,
                    mail,
                }
            });
        hold.destroy();
        result
    }
}

/// The `clicked` handler of the Add button: asks for a principal and the
/// levels to grant it, then writes and reloads the list, the same worker
/// shape [`on_revoke`] uses. Asking is a nested main loop; nothing here
/// disables a widget until the user confirms, so Cancel leaves the page
/// exactly as it was.
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page the button belongs to.
unsafe extern "C" fn on_add(_button: *mut GObject, page: gpointer) {
    guard("JmapDelegatesPage::add", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapDelegatesPage::add", |page| act_add(page))
        };
    });
}

/// The body of [`on_add`], after the signal returns.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn act_add(page: *mut GObject) {
    guard("JmapDelegatesPage::add", (), || {
        // SAFETY: the page is live, per the contract. The hold keeps the page
        // and its state alive through the dialog below.
        let hold = unsafe { Hold::new(page.cast()) };
        // SAFETY: as above.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        let Some(link) = cell.borrow().link.clone() else {
            return;
        };
        // SAFETY: the page is live, and this runs on the main thread, per
        // the signal handler contract.
        let answer = unsafe {
            ask_for_grant(
                page.cast(),
                ADD_DIALOG_TITLE,
                ADD_CONFIRM_LABEL,
                &GrantDraft::new_delegate(),
            )
        };
        // The shell can destroy the page while the dialog runs. Its children
        // are then gone.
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
        // SAFETY: the widgets are live, and no borrow of `cell` is held.
        unsafe { begin_write(cell) };
        tracing::trace!(action = "grant", "delegates: action started");
        let work = move || {
            let principal_id = match result.picked {
                Some(id) => id,
                None => io::resolve_principal(&link, &result.principal)?,
            };
            io::add(
                &link,
                &principal_id,
                result.calendar,
                result.book,
                result.mail,
            )
        };
        let finish = |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
            // SAFETY: `with_strong` gives the live page.
            unsafe { apply_write_outcome(page, outcome, GRANT_FAILED, "grant") };
        };
        // SAFETY: `page` is the live page handling this click.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

/// Applies the result of [`on_revoke`]'s, [`on_add`]'s or [`act_change`]'s
/// round trip: the fresh list on success, or `failed` (with the server's
/// reason) on the status label otherwise, with the list after the part that
/// the server took. Either way the write is over, and
/// [`update_sensitivity`] decides what is usable again. `action` is `"grant"`,
/// `"revoke"` or `"change"`, for the item 182(c) trace line only; it never
/// carries the principal id or the server's reason text.
///
/// # Safety
///
/// `page` must be the live page of the write.
unsafe fn apply_write_outcome(
    page: *mut GObject,
    outcome: Result<Loaded, WriteError<Loaded>>,
    failed: &CStr,
    action: &'static str,
) {
    // SAFETY: the page is live, per the contract. The reference ends with this call.
    let Some(cell) = (unsafe { state(page.cast()) }) else {
        return;
    };
    cell.borrow_mut().busy = false;
    match outcome {
        Ok(loaded) => {
            tracing::trace!(action, "delegates: action written");
            // SAFETY: no borrow of `cell` is held across this call.
            unsafe { fill_list(cell, &loaded) };
        }
        Err(error) => {
            let (text, kind, loaded) = match error {
                WriteError::Refused { reason, loaded } => {
                    tracing::trace!(action, "delegates: action failed");
                    let text = translate_with(failed, &[&reason]);
                    (text, StatusKind::Error, loaded)
                }
                WriteError::ReloadFailed(reason) => {
                    tracing::trace!(action, "delegates: action written, reload failed");
                    let text = translate_with(WRITTEN_RELOAD_FAILED, &[&reason]);
                    (text, StatusKind::Warning, None)
                }
            };
            let status = cell.borrow().status;
            // SAFETY: the bar is a live child of the page, and no borrow of
            // `cell` is held.
            unsafe {
                if let Some(loaded) = loaded {
                    fill_list(cell, &loaded);
                }
                status.set(&text, kind);
            }
        }
    }
    // SAFETY: the widgets are live, and no borrow of `cell` is held.
    unsafe { update_sensitivity(cell) };
}

/// The `clicked` handler of the Change button: opens the Add dialog
/// prefilled with the selected row (item 193(a)).
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page the button belongs to.
unsafe extern "C" fn on_change(_button: *mut GObject, page: gpointer) {
    guard("JmapDelegatesPage::change", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapDelegatesPage::change", |page| {
                act_change(page)
            })
        };
    });
}

/// The `row-activated` handler of the delegate list: a double-click or
/// Enter on a row does the same as the Change button (item 193(a)).
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page the view belongs to.
unsafe extern "C" fn on_row_activated(
    _view: *mut GObject,
    _path: *mut GtkTreePath,
    _column: *mut evo_sys::GtkTreeViewColumn,
    page: gpointer,
) {
    guard("JmapDelegatesPage::row-activated", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        unsafe {
            dispatch::after_signal(page.cast(), "JmapDelegatesPage::change", |page| {
                act_change(page)
            })
        };
    });
}

/// Opens the Add dialog prefilled with the selected row's principal and
/// levels, and writes the result the same worker shape [`on_revoke`] uses.
/// Does nothing without a reachable account or a selected row: the Change
/// button is insensitive then, and a double-click or Enter on an empty
/// list has no row to activate. Asking is a nested main loop; nothing here
/// disables a widget until the user confirms, so Cancel leaves the page
/// exactly as it was.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn act_change(page: *mut GObject) {
    // SAFETY: the page is live, per the contract. The hold keeps the page and
    // its state alive through the dialog below.
    let hold = unsafe { Hold::new(page) };
    // SAFETY: the page is live, per the contract.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    let (link, principal_id, principal_display, calendar, book, mail) = {
        let ui = cell.borrow();
        let Some(link) = ui.link.clone() else {
            return;
        };
        // SAFETY: the view is a live child of the page.
        let Some(row) = (unsafe { selected_row(gtk_tree_view_get_selection(ui.view.cast())) })
        else {
            return;
        };
        let Some(delegate) = ui.delegates.get(row).cloned() else {
            return;
        };
        let principal_display = ui
            .labels
            .get(&delegate.principal_id)
            .cloned()
            .unwrap_or_else(|| delegate.principal_id.as_str().to_owned());
        (
            link,
            delegate.principal_id,
            principal_display,
            delegate.calendar_level,
            delegate.address_book_level,
            delegate.mail_level,
        )
    };
    let draft = GrantDraft::existing(&principal_display, calendar, book, mail);
    // SAFETY: the page is live, and this runs on the main thread, per the
    // signal handler contract.
    let answer = unsafe { ask_for_grant(page, CHANGE_DIALOG_TITLE, CHANGE_CONFIRM_LABEL, &draft) };
    // The shell can destroy the page while the dialog runs. Its children are
    // then gone.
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
    // SAFETY: the widgets are live, and no borrow of `cell` is held.
    unsafe { begin_write(cell) };
    tracing::trace!(action = "change", "delegates: action started");
    // Write only the kinds that the user changed, and the kinds of a Change
    // that failed. The levels of the dialog
    // come from the last load, and another page can have changed the others.
    let unfinished = cell.borrow().unfinished.get(&principal_id).copied();
    let [old_calendar, old_book, old_mail] = unfinished.unwrap_or_default();
    let kinds = [
        old_calendar || result.calendar != calendar,
        old_book || result.book != book,
        old_mail || result.mail != mail,
    ];
    let person = principal_id.clone();
    let work = move || {
        io::change(
            &link,
            &principal_id,
            kinds[0].then_some(result.calendar),
            kinds[1].then_some(result.book),
            kinds[2].then_some(result.mail),
        )
    };
    let finish = move |page: *mut GObject, outcome: Result<Loaded, WriteError<Loaded>>| {
        // SAFETY: `with_strong` gives the live page. The reference ends with this block.
        if let Some(cell) = unsafe { state(page) } {
            if let Err(WriteError::Refused { .. }) = &outcome {
                cell.borrow_mut().unfinished.insert(person, kinds);
            } else {
                cell.borrow_mut().unfinished.remove(&person);
                if outcome.is_err() {
                    // The server has the levels of the dialog, but gave no new list.
                    let written = Delegate {
                        principal_id: person,
                        calendar_level: result.calendar,
                        address_book_level: result.book,
                        mail_level: result.mail,
                    };
                    let loaded = {
                        let ui = cell.borrow();
                        Loaded {
                            delegates: with_written(ui.delegates.clone(), written),
                            offered: true,
                            labels: ui.labels.clone(),
                        }
                    };
                    // SAFETY: the widgets are live, and no borrow of `cell` is held.
                    unsafe { fill_list(cell, &loaded) };
                }
            }
        }
        // SAFETY: `with_strong` gives the live page.
        unsafe { apply_write_outcome(page, outcome, CHANGE_FAILED, "change") };
    };
    // SAFETY: `page` is the live page handling this click.
    unsafe { dispatch::spawn_for(page, work, finish) };
}

/// Makes the Delegates page for the account of `connect_source` and starts
/// its load, as [`crate::vacation::page::create`] does.
///
/// # Safety
///
/// `connect_source` must be a valid `ESource`. Call on the main loop.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: the contract of this function.
    unsafe { page_load::create::<DelegatesPage>(connect_source) }
}

impl LoadedPage for DelegatesPage {
    type State = UiState;
    type Loaded = (Arc<AccountLink>, Loaded);
    type Context = ();

    const NAME: &'static CStr = NAME;
    const LOG_NAME: &'static str = "delegates";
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
        cell.borrow_mut().link = Some(link);
        // SAFETY: no borrow of `cell` is held across this call.
        unsafe { fill_list(cell, &loaded) };
        true
    }

    /// Keeps the list and the parallel `delegates` vector. Only the
    /// sensitivity of the list and its buttons, and the status note, change.
    unsafe fn show_offline(_page: *mut GObject, cell: &RefCell<UiState>, offline: bool) {
        let status = cell.borrow().status;
        let (text, kind) = if offline {
            (translate(OFFLINE), StatusKind::Warning)
        } else {
            (String::new(), StatusKind::Info)
        };
        // SAFETY: the bar is a live child of the page. No borrow of `cell` is
        // held during these calls.
        unsafe {
            status.set(&text, kind);
            update_sensitivity(cell);
        }
    }
}

#[cfg(test)]
unsafe fn start_load(page: *mut GObject) {
    // SAFETY: the contract of `page_load::start_load`.
    unsafe { page_load::start_load::<DelegatesPage>(page) }
}

#[cfg(test)]
unsafe fn apply_outcome(page: *mut GObject, outcome: LoadOutcome<(Arc<AccountLink>, Loaded)>) {
    // SAFETY: the contract of `page_load::apply_outcome`.
    unsafe { page_load::apply_outcome::<DelegatesPage>(page, outcome, &()) }
}

#[cfg(test)]
unsafe fn apply_offline_change(page: *mut GObject, offline: bool) {
    // SAFETY: the contract of `page_load::apply_offline_change`.
    unsafe { page_load::apply_offline_change::<DelegatesPage>(page, offline) }
}

#[cfg(test)]
mod tests {
    use evo_sys::gtk_widget_destroy;
    use std::ffi::{c_char, c_int, c_void};
    use std::time::{Duration, Instant};

    use evo_sys::gtk_tree_view_get_column;
    use glib_sys::{GList, g_list_free, g_main_context_iteration};
    use gobject_sys::g_object_get;
    use jmap_backend_core::marshal::read_string;
    use jmap_tracing_capture::{capture, has};
    use tracing::Level;

    use super::*;
    use crate::tree_list::{GTK_TREE_VIEW_COLUMN_FIXED, TEXT_COLUMN_WIDTH};

    /// Iterates the default main context, blocking between rounds, until
    /// `done` is true or `timeout` elapses. [`on_revoke`]'s round trip
    /// finishes on a worker thread and reports back through the default
    /// context, the same shape `crate::filters::page` tests pump.
    fn pump_until(done: impl Fn() -> bool, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "main loop never delivered the worker's answer"
            );
            // SAFETY: the default context; this test owns the thread.
            unsafe { g_main_context_iteration(ptr::null_mut(), GTRUE) };
        }
    }

    #[test]
    fn level_at_reads_back_every_valid_index() {
        for (index, level) in CALENDAR_LEVELS.iter().enumerate() {
            assert_eq!(level_at(&CALENDAR_LEVELS, index as c_int), Some(*level));
        }
    }

    #[test]
    fn level_at_is_none_for_no_selection_or_an_out_of_range_index() {
        assert_eq!(level_at(&CALENDAR_LEVELS, -1), None, "no selection");
        assert_eq!(
            level_at(&CALENDAR_LEVELS, CALENDAR_LEVELS.len() as c_int),
            None,
            "one past the end"
        );
    }

    /// Item 193(a): the Change dialog starts each combo at the delegate's
    /// current level, [`combo_index_of`]'s job. Every level must round-trip
    /// through it and back through [`level_at`], or a future variant added
    /// to one enum with no matching combo entry would silently prefill the
    /// wrong level.
    #[test]
    fn every_level_round_trips_through_its_combo_index() {
        for level in CALENDAR_LEVELS {
            let index = combo_index_of(&CALENDAR_LEVELS, level);
            assert_eq!(
                level_at(&CALENDAR_LEVELS, index),
                Some(level),
                "{level:?} does not round-trip through its combo index"
            );
        }
        for level in BOOK_LEVELS {
            let index = combo_index_of(&BOOK_LEVELS, level);
            assert_eq!(
                level_at(&BOOK_LEVELS, index),
                Some(level),
                "{level:?} does not round-trip through its combo index"
            );
        }
        for level in MAIL_LEVELS {
            let index = combo_index_of(&MAIL_LEVELS, level);
            assert_eq!(
                level_at(&MAIL_LEVELS, index),
                Some(level),
                "{level:?} does not round-trip through its combo index"
            );
        }
    }

    #[test]
    fn calendar_levels_each_have_their_own_label() {
        let labels: Vec<String> = [
            CalendarDelegationLevel::None,
            CalendarDelegationLevel::FreeBusyOnly,
            CalendarDelegationLevel::Reviewer,
            CalendarDelegationLevel::Author,
            CalendarDelegationLevel::Editor,
        ]
        .into_iter()
        .map(calendar_level_label)
        .collect();
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len(), "every level needs its own text");
    }

    #[test]
    fn address_book_levels_each_have_their_own_label() {
        let labels: Vec<String> = [
            AddressBookDelegationLevel::None,
            AddressBookDelegationLevel::Reviewer,
            AddressBookDelegationLevel::Author,
        ]
        .into_iter()
        .map(address_book_level_label)
        .collect();
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len(), "every level needs its own text");
    }

    #[test]
    fn mail_levels_each_have_their_own_label() {
        let labels: Vec<String> = MAIL_LEVELS.into_iter().map(mail_level_label).collect();
        let mut unique = labels.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), labels.len(), "every level needs its own text");
    }

    /// Layout (item 174 (a)): a long principal name or email must not force
    /// the page to scroll sideways. Without a fixed sizing mode, a tree view
    /// column's width request grows with its longest cell, and the page
    /// cannot scroll horizontally (`hscrollbar-policy` is `NEVER`), so the
    /// Delegate column would otherwise widen the whole page past the
    /// window. Needs a display; skips without one.
    #[test]
    fn an_expanding_text_column_does_not_grow_with_its_content() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain list store and tree view, both destroyed (the
            // store's one reference moves to the view) before returning.
            unsafe {
                let mut types = [G_TYPE_STRING];
                let store = gtk_list_store_newv(1, types.as_mut_ptr());
                let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
                g_object_unref(store.cast());
                add_text_column(view, c"Delegate", 0, true);

                let column = gtk_tree_view_get_column(view.cast(), 0);
                assert!(!column.is_null(), "the column was not appended");

                let mut sizing: c_int = -1;
                g_object_get(
                    column.cast(),
                    c"sizing".as_ptr(),
                    &mut sizing as *mut c_int,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    sizing, GTK_TREE_VIEW_COLUMN_FIXED,
                    "the column grows with its content instead of staying a fixed width"
                );

                let mut fixed_width: c_int = -1;
                g_object_get(
                    column.cast(),
                    c"fixed-width".as_ptr(),
                    &mut fixed_width as *mut c_int,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    fixed_width, TEXT_COLUMN_WIDTH,
                    "the column has no fixed width to cap its size request at"
                );

                gtk_widget_destroy(view);
            }
        });
    }

    /// GNOME HIG (item 174 (c)): a text column fixed to [`TEXT_COLUMN_WIDTH`]
    /// clips a longer name or email with no visual cue that it was cut off.
    /// The renderer needs `ellipsize` set to mark the cut with "…". Needs a
    /// display; skips without one.
    #[test]
    fn an_expanding_text_column_ellipsizes_a_clipped_value() {
        unsafe extern "C" {
            fn gtk_cell_layout_get_cells(
                cell_layout: *mut evo_sys::GtkTreeViewColumn,
            ) -> *mut GList;
        }

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain list store and tree view, both destroyed (the
            // store's one reference moves to the view) before returning.
            unsafe {
                let mut types = [G_TYPE_STRING];
                let store = gtk_list_store_newv(1, types.as_mut_ptr());
                let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
                g_object_unref(store.cast());
                add_text_column(view, c"Delegate", 0, true);

                let column = gtk_tree_view_get_column(view.cast(), 0);
                assert!(!column.is_null(), "the column was not appended");

                let cells = gtk_cell_layout_get_cells(column);
                assert!(!cells.is_null(), "the column has no cell renderer");
                let renderer = (*cells).data;
                g_list_free(cells);

                let mut ellipsize: c_int = -1;
                g_object_get(
                    renderer.cast(),
                    c"ellipsize".as_ptr(),
                    &mut ellipsize as *mut c_int,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    ellipsize,
                    widget::PANGO_ELLIPSIZE_END,
                    "the renderer does not mark a clipped value with an ellipsis"
                );

                gtk_widget_destroy(view);
            }
        });
    }

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
        fn gtk_scrolled_window_new(
            hadjustment: *mut c_void,
            vadjustment: *mut c_void,
        ) -> *mut GtkWidget;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> glib_sys::gboolean;
    }

    /// Layout and accessibility: the list starts insensitive, contacting
    /// status shown, four named columns, no sideways scrolling, the same
    /// shape `crate::vacation::page`'s own first test checks. Needs a
    /// display; skips without one.
    #[test]
    fn the_list_starts_insensitive_with_four_named_columns() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain `GtkScrolledWindow` stands in for the registered
            // `JmapDelegatesPage` instance; `build_widgets` only uses it as a
            // `GtkContainer` and a qdata target, both of which any `GObject`
            // instance supports.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let mut hscrollbar_policy: c_int = -1;
                g_object_get(
                    page.cast(),
                    c"hscrollbar-policy".as_ptr(),
                    &mut hscrollbar_policy as *mut c_int,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    hscrollbar_policy, GTK_POLICY_NEVER,
                    "the page can still scroll sideways"
                );

                let ui = state(page.cast()).unwrap().borrow();
                let text = read_string(evo_sys::gtk_label_get_text(ui.status.label().cast()))
                    .unwrap_or_default();
                assert_eq!(text, translate(CONTACTING));

                assert!(!evo_sys::gtk_tree_view_get_column(ui.view.cast(), 0).is_null());
                assert!(!evo_sys::gtk_tree_view_get_column(ui.view.cast(), 1).is_null());
                assert!(!evo_sys::gtk_tree_view_get_column(ui.view.cast(), 2).is_null());
                assert!(!evo_sys::gtk_tree_view_get_column(ui.view.cast(), 3).is_null());
                assert!(
                    evo_sys::gtk_tree_view_get_column(ui.view.cast(), 4).is_null(),
                    "the list has more than four columns"
                );
                assert_eq!(
                    widget::get_accessible_name(ui.view.cast()),
                    translate(DELEGATE_COLUMN_TITLE)
                );

                let mut sensitive: glib_sys::gboolean = GTRUE;
                g_object_get(
                    ui.view.cast(),
                    c"sensitive".as_ptr(),
                    &mut sensitive as *mut glib_sys::gboolean,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    sensitive, GFALSE,
                    "the list is usable before the load answers"
                );
                assert!(
                    !get_sensitive(ui.revoke),
                    "Revoke is usable before any row is selected"
                );
                assert!(
                    !get_sensitive(ui.add),
                    "Add is usable before the load answers"
                );

                drop(ui);
                gtk_widget_destroy(page);
            }
        });
    }

    /// `widget`'s `sensitive` property.
    ///
    /// # Safety
    ///
    /// `widget` must be a live `GObject` with a `sensitive` property.
    unsafe fn get_sensitive(widget: *mut GtkWidget) -> bool {
        let mut sensitive: glib_sys::gboolean = GTRUE;
        // SAFETY: per the contract.
        unsafe {
            g_object_get(
                widget.cast(),
                c"sensitive".as_ptr(),
                &mut sensitive as *mut glib_sys::gboolean,
                ptr::null::<c_char>(),
            );
        }
        sensitive == GTRUE
    }

    /// A page for an account on `server`, with its source and no load.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn page_for(server: &jmap_mock::MockServer, uid: &str) -> *mut GObject {
        use crate::link::connect_account_tests::{account_source, mock_port};

        let source = account_source(
            uid,
            Some("127.0.0.1"),
            mock_port(server),
            None,
            "plain/password",
        );
        // SAFETY: a new stand-in instance, as in the tests above.
        unsafe {
            let page: *mut GObject =
                gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()).cast();
            build_widgets(page);
            state(page).unwrap().borrow_mut().load.set_source(source);
            page
        }
    }

    /// The text of the status label of `page`.
    ///
    /// # Safety
    ///
    /// `page` must be a live page.
    unsafe fn status_text(page: *mut GObject) -> String {
        // SAFETY: the bar is a live child of the page.
        unsafe {
            let status = state(page).unwrap().borrow().status;
            read_string(evo_sys::gtk_label_get_text(status.label().cast())).unwrap_or_default()
        }
    }

    /// A page that the user opened offline loads when the shell goes online.
    /// Before, it showed the offline note until the user closed the editor.
    #[test]
    fn a_page_opened_offline_loads_when_the_shell_goes_online() {
        use crate::gtk_test_main::pump_until;
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:delegates-cold-offline");
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(true);
                start_load(page);
                assert!(
                    pump_until(|| status_text(page) == translate(OFFLINE)),
                    "no offline note on a page opened offline"
                );

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let text = status_text(page);
                let add = get_sensitive(cell.borrow().add);
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the page did not load after the shell went online");
                assert_ne!(text, translate(OFFLINE), "the offline note stayed");
                assert!(add, "Add stayed locked after the load");
            }
        });
    }

    /// A load that ends after the shell went offline gives a locked page.
    /// Before, Add was usable and a click gave a network error.
    #[test]
    fn a_load_that_ends_after_the_shell_went_offline_locks_the_page() {
        use crate::gtk_test_main::pump_until;
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:delegates-offline-during-load");
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(false);
                start_load(page);
                drop(shell);
                let _shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let text = status_text(page);
                let add = get_sensitive(cell.borrow().add);
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the load did not end");
                assert!(!add, "Add is usable while the shell is offline");
                assert_eq!(text, translate(OFFLINE), "no offline note after the load");
            }
        });
    }

    /// The offline message, not a generic load-failure sentence: the same
    /// check `crate::vacation::page`'s own test makes. Needs a display;
    /// skips without one.
    #[test]
    fn offline_shows_an_offline_message_not_a_generic_load_failure() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the test above; the same stand-in instance works here.
            // No network call happens: `LoadOutcome::Offline` is applied directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let _shell = crate::link::ShellOffline::set(true);
                apply_outcome(page.cast(), LoadOutcome::Offline);

                let status = state(page.cast()).unwrap().borrow().status;
                let text = read_string(evo_sys::gtk_label_get_text(status.label().cast()))
                    .unwrap_or_default();
                assert_eq!(
                    text,
                    translate(OFFLINE),
                    "the status label does not say the account is offline"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Selecting a delegate's row makes Revoke and Change usable (item
    /// 193(a): both depend on the same selection); the buttons are
    /// insensitive again as soon as the list starts a fresh load, before
    /// anything is selected in it. Needs a display; skips without one.
    #[test]
    fn selecting_a_delegate_enables_revoke_and_change() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![crate::delegation::Delegate {
                    principal_id: Id::new("P-bob"),
                    calendar_level: CalendarDelegationLevel::Reviewer,
                    address_book_level: AddressBookDelegationLevel::None,
                    mail_level: crate::delegation::MailDelegationLevel::None,
                }],
                offered: true,
                labels: Default::default(),
            };

            // SAFETY: as the test above; no network call happens here, the
            // mock client above never makes one outside its own constructor.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                let (view, revoke, change) = {
                    let ui = state(page.cast()).unwrap().borrow();
                    (ui.view, ui.revoke, ui.change)
                };
                assert!(
                    !get_sensitive(revoke),
                    "Revoke is usable before any row is selected"
                );
                assert!(
                    !get_sensitive(change),
                    "Change is usable before any row is selected"
                );

                // Moving the list's cursor to row 0 also selects it (single
                // selection mode), which emits "changed" on the selection
                // synchronously, the same way a real click does.
                let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                evo_sys::gtk_tree_path_free(path);

                assert!(
                    get_sensitive(revoke),
                    "Revoke stays insensitive after a row is selected"
                );
                assert!(
                    get_sensitive(change),
                    "Change stays insensitive after a row is selected"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// A successful load makes Add usable too, not only the list, so a user
    /// can grant a first delegate on an account that has none yet. Needs a
    /// display; skips without one.
    #[test]
    fn loading_delegates_enables_add() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![],
                offered: true,
                labels: Default::default(),
            };

            // SAFETY: as the test above; no network call happens here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let add = state(page.cast()).unwrap().borrow().add;
                assert!(!get_sensitive(add), "Add is usable before the load answers");

                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                assert!(
                    get_sensitive(add),
                    "Add stays insensitive after a load with no delegates"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Item 180(c)'s "went offline while the page was open" half: going
    /// offline leaves the list, Add, Change and Revoke insensitive, with the
    /// offline note, and does not drop the loaded rows or the selection;
    /// coming back online restores all four. Needs a display; skips
    /// without one.
    #[test]
    fn going_offline_locks_the_page_without_losing_the_loaded_rows() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![crate::delegation::Delegate {
                    principal_id: Id::new("P-bob"),
                    calendar_level: CalendarDelegationLevel::Reviewer,
                    address_book_level: AddressBookDelegationLevel::None,
                    mail_level: crate::delegation::MailDelegationLevel::None,
                }],
                offered: true,
                labels: Default::default(),
            };

            // SAFETY: as the tests above; no network call happens here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                let (view, add, revoke, change, status) = {
                    let ui = state(page.cast()).unwrap().borrow();
                    (ui.view, ui.add, ui.revoke, ui.change, ui.status)
                };

                let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                evo_sys::gtk_tree_path_free(path);
                assert!(get_sensitive(revoke), "Revoke did not enable on selection");
                assert!(get_sensitive(change), "Change did not enable on selection");

                apply_offline_change(page.cast(), true);

                assert!(!get_sensitive(view), "the list stayed usable while offline");
                assert!(!get_sensitive(add), "Add stayed usable while offline");
                assert!(!get_sensitive(revoke), "Revoke stayed usable while offline");
                assert!(!get_sensitive(change), "Change stayed usable while offline");
                let offline_text = read_string(evo_sys::gtk_label_get_text(status.label().cast()))
                    .unwrap_or_default();
                assert_eq!(
                    offline_text,
                    translate(OFFLINE),
                    "the status label does not say the account is offline"
                );
                assert!(
                    !evo_sys::gtk_tree_view_get_column(view.cast(), 0).is_null(),
                    "going offline dropped the list's columns"
                );

                apply_offline_change(page.cast(), false);

                assert!(
                    get_sensitive(view),
                    "the list stayed insensitive after reconnecting"
                );
                assert!(
                    get_sensitive(add),
                    "Add stayed insensitive after reconnecting"
                );
                assert!(
                    get_sensitive(revoke),
                    "Revoke did not restore after reconnecting with a row still selected"
                );
                assert!(
                    get_sensitive(change),
                    "Change did not restore after reconnecting with a row still selected"
                );
                let online_text = read_string(evo_sys::gtk_label_get_text(status.label().cast()))
                    .unwrap_or_default();
                assert_eq!(
                    online_text, "",
                    "the offline note stayed after reconnecting"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// A page whose initial load never finished (offline from a cold start,
    /// a load that failed, or a server that does not offer the feature) has
    /// no link, so a later shell online/offline change must not touch it.
    /// Needs a display; skips without one.
    #[test]
    fn a_page_with_no_link_ignores_a_shell_online_change() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the tests above; the same stand-in instance works
            // here. No network call happens: `LoadOutcome::Offline` is applied
            // directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let _shell = crate::link::ShellOffline::set(true);
                apply_outcome(page.cast(), LoadOutcome::Offline);

                let cell = state(page.cast()).unwrap();
                apply_offline_change(page.cast(), true);
                assert!(
                    !cell.borrow().offline,
                    "a page with no link must not record a shell offline change"
                );

                let text = read_string(evo_sys::gtk_label_get_text(
                    state(page.cast()).unwrap().borrow().status.label().cast(),
                ))
                .unwrap_or_default();
                assert_eq!(
                    text,
                    translate(OFFLINE),
                    "the cold-start offline message changed"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Item 182(c): going offline while the page is open is invisible to
    /// AT-SPI beyond the status label text, which a screen reader already
    /// announces; the trace line is for a log-based check. Needs a
    /// display; skips without one.
    #[test]
    fn apply_offline_change_traces_the_new_state() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![],
                offered: true,
                labels: Default::default(),
            };

            // SAFETY: no network call happens here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());
                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                let (_, captured) = capture(|| apply_offline_change(page.cast(), true));
                assert!(
                    has(&captured, Level::TRACE, "offline", "true"),
                    "expected an offline=true trace line, got {captured:?}"
                );

                let (_, captured) = capture(|| apply_offline_change(page.cast(), false));
                assert!(
                    has(&captured, Level::TRACE, "offline", "false"),
                    "expected an offline=false trace line, got {captured:?}"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Item 182(c): the AT-SPI driver cannot see a Revoke round trip start
    /// or land; both now trace, the same convention `filters::page` uses
    /// for its own worker round trips. Needs a display; skips without one.
    #[test]
    fn revoking_a_delegate_traces_the_action_started_and_written() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![crate::delegation::Delegate {
                    principal_id: Id::new("P-bob"),
                    calendar_level: CalendarDelegationLevel::Reviewer,
                    address_book_level: AddressBookDelegationLevel::None,
                    mail_level: crate::delegation::MailDelegationLevel::None,
                }],
                offered: true,
                labels: Default::default(),
            };

            // SAFETY: a real worker thread runs `io::revoke` against the mock
            // server below; the test pumps the default main context for its
            // answer, the way `crate::filters::page`'s own worker tests do.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());
                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                let (view, add) = {
                    let ui = state(page.cast()).unwrap().borrow();
                    (ui.view, ui.add)
                };
                let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                evo_sys::gtk_tree_path_free(path);

                let (_, captured) = capture(|| {
                    on_revoke(ptr::null_mut(), page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "delegates: action started"
                    ),
                    "expected an action-started trace line, got {captured:?}"
                );
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "delegates: action written"
                    ),
                    "expected an action-written trace line, got {captured:?}"
                );
                assert!(
                    has(&captured, Level::TRACE, "action", "revoke"),
                    "expected the trace lines to name the revoke action, got {captured:?}"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// A loaded page with one delegate, its row selected. Needs a display.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn page_with_bob_selected(server: &jmap_mock::MockServer) -> *mut GtkWidget {
        use jmap_client::{Client, Credentials};

        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let loaded = Loaded {
            delegates: vec![crate::delegation::Delegate {
                principal_id: Id::new("P-bob"),
                calendar_level: CalendarDelegationLevel::Reviewer,
                address_book_level: AddressBookDelegationLevel::None,
                mail_level: crate::delegation::MailDelegationLevel::None,
            }],
            offered: true,
            labels: Default::default(),
        };
        // SAFETY: GTK is initialized on this thread, per the contract.
        unsafe {
            let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
            build_widgets(page.cast());
            apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));
            let view = state(page.cast()).unwrap().borrow().view;
            let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
            evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
            evo_sys::gtk_tree_path_free(path);
            page
        }
    }

    /// The network drops and returns while a write is in flight. The page
    /// stays locked until the answer of the write arrives: a second write
    /// must not start beside the first.
    #[test]
    fn an_offline_flap_during_a_write_keeps_the_page_locked() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: a worker thread runs `io::revoke` against the mock. Its
            // answer waits in the main context until `pump_until` runs.
            unsafe {
                let page = page_with_bob_selected(&server);
                let cell = state(page.cast()).unwrap();
                let (view, add, revoke, change) = {
                    let ui = cell.borrow();
                    (ui.view, ui.add, ui.revoke, ui.change)
                };

                on_revoke(ptr::null_mut(), page.cast());
                apply_offline_change(page.cast(), true);
                apply_offline_change(page.cast(), false);

                assert!(!get_sensitive(view), "the list is usable during the write");
                assert!(!get_sensitive(add), "Add is usable during the write");
                assert!(!get_sensitive(revoke), "Revoke is usable during the write");
                assert!(!get_sensitive(change), "Change is usable during the write");

                pump_until(|| get_sensitive(add), Duration::from_secs(5));
                assert!(
                    get_sensitive(view),
                    "the list stayed locked after the write"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// The account goes offline while a write is in flight. The answer of the
    /// write fills the list, but the page stays locked and says offline.
    #[test]
    fn a_write_that_ends_while_offline_leaves_the_page_locked() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as the test above.
            unsafe {
                let page = page_with_bob_selected(&server);
                let cell = state(page.cast()).unwrap();
                let (view, add, status) = {
                    let ui = cell.borrow();
                    (ui.view, ui.add, ui.status)
                };

                on_revoke(ptr::null_mut(), page.cast());
                apply_offline_change(page.cast(), true);
                // The mock has no delegate, so the answer empties the list.
                pump_until(
                    || cell.borrow().delegates.is_empty(),
                    Duration::from_secs(5),
                );

                assert!(!get_sensitive(view), "the list is usable while offline");
                assert!(!get_sensitive(add), "Add is usable while offline");
                let text = read_string(evo_sys::gtk_label_get_text(status.label().cast()))
                    .unwrap_or_default();
                assert_eq!(text, translate(OFFLINE), "the status does not say offline");

                apply_offline_change(page.cast(), false);
                assert!(get_sensitive(add), "Add stayed locked after reconnecting");

                gtk_widget_destroy(page);
            }
        });
    }

    /// Item 182(c): a failed Grant or Revoke also traces, so the driver can
    /// tell a refused write from one that never reached the server. Checked
    /// directly against [`apply_write_outcome`]: no display needed, since
    /// the write never shows a dialog of its own.
    #[test]
    fn apply_write_outcome_traces_a_failed_grant_and_revoke() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain `GtkScrolledWindow` stands in for the page, as
            // the tests above use it; no network call happens, the outcome is
            // applied directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let (_, captured) = capture(|| {
                    apply_write_outcome(
                        page.cast(),
                        Err("boom".to_string().into()),
                        GRANT_FAILED,
                        "grant",
                    )
                });
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "delegates: action failed"
                    ),
                    "expected an action-failed trace line, got {captured:?}"
                );
                assert!(
                    has(&captured, Level::TRACE, "action", "grant"),
                    "expected the trace line to name the grant action, got {captured:?}"
                );

                let (_, captured) = capture(|| {
                    apply_write_outcome(
                        page.cast(),
                        Err("boom".to_string().into()),
                        REVOKE_FAILED,
                        "revoke",
                    )
                });
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "delegates: action failed"
                    ),
                    "expected an action-failed trace line, got {captured:?}"
                );
                assert!(
                    has(&captured, Level::TRACE, "action", "revoke"),
                    "expected the trace line to name the revoke action, got {captured:?}"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Before, a refused grant showed its error as plain status text, the
    /// same look as "contacting the server".
    #[test]
    fn a_failed_grant_shows_an_error_bar_that_names_the_refused_id() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain `GtkScrolledWindow` stands in for the page; no
            // network call happens, the outcome is applied directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                apply_write_outcome(
                    page.cast(),
                    Err("No user with the id carol@example.com on this server"
                        .to_owned()
                        .into()),
                    GRANT_FAILED,
                    "grant",
                );
                let status = state(page.cast()).unwrap().borrow().status;
                let text = read_string(evo_sys::gtk_label_get_text(status.label().cast()))
                    .unwrap_or_default();
                assert!(
                    text.contains("carol@example.com"),
                    "the error did not name the refused id: {text}"
                );
                assert_eq!(
                    evo_sys::gtk_info_bar_get_message_type(status.bar().cast()),
                    evo_sys::GTK_MESSAGE_ERROR
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GTRUE);
                assert_eq!(gtk_widget_get_sensitive(status.close_button()), GTRUE);

                gtk_widget_destroy(page);
            }
        });
    }

    /// The Add dialog offers "No access" first for both levels (the
    /// combo's own order, [`CALENDAR_LEVELS`]/[`BOOK_LEVELS`] index 0), so
    /// a user who only wants one kind of access does not have to touch the
    /// other combo. The principal entry starts empty and activates the
    /// default response, the same as the name dialog's entry. Needs a
    /// display; skips without one.
    #[test]
    fn the_add_dialog_defaults_to_no_access_for_both_levels() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain `GtkScrolledWindow` stands in for the registered
            // `JmapDelegatesPage` instance, the same stand-in the other widget
            // tests in this file use; `build_add_dialog` only uses it as the
            // source of `gtk_widget_get_toplevel`.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                let (dialog, entry, calendar_combo, book_combo, mail_combo, find) =
                    build_add_dialog(
                        page.cast(),
                        ADD_DIALOG_TITLE,
                        ADD_CONFIRM_LABEL,
                        &GrantDraft::new_delegate(),
                    );

                assert!(
                    !get_sensitive(find),
                    "Find is usable with no link to query with"
                );
                assert_eq!(
                    widget::get_text(entry.cast()),
                    "",
                    "the principal entry is not empty by default"
                );
                let mut activates_default: glib_sys::gboolean = GFALSE;
                g_object_get(
                    entry.cast(),
                    c"activates-default".as_ptr(),
                    &mut activates_default as *mut glib_sys::gboolean,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    activates_default, GTRUE,
                    "Enter in the principal entry does not confirm the dialog"
                );
                assert_eq!(
                    gtk_combo_box_get_active(calendar_combo.cast()),
                    0,
                    "the calendar level combo does not default to No access"
                );
                assert_eq!(
                    gtk_combo_box_get_active(book_combo.cast()),
                    0,
                    "the address book level combo does not default to No access"
                );
                assert_eq!(
                    gtk_combo_box_get_active(mail_combo.cast()),
                    0,
                    "the mail level combo does not default to No access"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page);
            }
        });
    }

    /// GNOME HIG: a button with an ellipsis promises a further dialog
    /// before the action completes. The Add dialog's own OK button adds
    /// the delegate and closes the dialog right away, so it must read
    /// "_Add" with no ellipsis, unlike the page's own button that opens
    /// this dialog. Needs a display; skips without one.
    #[test]
    fn the_add_dialog_ok_button_has_no_ellipsis() {
        use evo_sys::{gtk_button_get_label, gtk_dialog_get_widget_for_response};

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: as `the_add_dialog_defaults_to_no_access_for_both_levels`.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                let (dialog, ..) = build_add_dialog(
                    page.cast(),
                    ADD_DIALOG_TITLE,
                    ADD_CONFIRM_LABEL,
                    &GrantDraft::new_delegate(),
                );
                let ok = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);

                let label = read_string(gtk_button_get_label(ok.cast())).unwrap_or_default();
                assert_eq!(
                    label, "_Add",
                    "the Add dialog's OK button wrongly promises a further dialog"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page);
            }
        });
    }

    /// 179(e): the Add dialog's OK response stays insensitive while the
    /// principal is empty, whitespace-only, or every level is "No
    /// access", so Enter and the button cannot close it on a delegate
    /// that grants nothing. A mail-only grant counts the same as a
    /// calendar-only or address-book-only one. Needs a display; skips
    /// without one.
    #[test]
    fn the_add_dialog_refuses_an_empty_or_no_access_delegate() {
        use evo_sys::gtk_dialog_get_widget_for_response;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: as `the_add_dialog_defaults_to_no_access_for_both_levels`.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                let (dialog, entry, calendar_combo, _book_combo, mail_combo, _find) =
                    build_add_dialog(
                        page.cast(),
                        ADD_DIALOG_TITLE,
                        ADD_CONFIRM_LABEL,
                        &GrantDraft::new_delegate(),
                    );
                let ok = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);

                assert!(
                    !get_sensitive(ok),
                    "OK is usable with an empty principal and no access granted"
                );

                widget::set_text(entry.cast(), "bob@example.com");
                assert!(
                    !get_sensitive(ok),
                    "OK is usable for a principal with no access granted"
                );

                gtk_combo_box_set_active(calendar_combo.cast(), 1);
                assert!(
                    get_sensitive(ok),
                    "OK stays insensitive once a principal and a level are set"
                );

                gtk_combo_box_set_active(calendar_combo.cast(), 0);
                assert!(
                    !get_sensitive(ok),
                    "OK is usable once the only level set is cleared again"
                );

                gtk_combo_box_set_active(mail_combo.cast(), 1);
                assert!(
                    get_sensitive(ok),
                    "OK stays insensitive on a mail-only grant"
                );

                widget::set_text(entry.cast(), "  ");
                assert!(
                    !get_sensitive(ok),
                    "OK is usable for a whitespace-only principal"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page);
            }
        });
    }

    /// The Find button needs a link to query principals with, the same
    /// gate [`loading_delegates_enables_add`] checks for Add. Needs a
    /// display; skips without one.
    #[test]
    fn the_add_dialog_find_button_is_usable_once_the_page_has_a_link() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));

            // SAFETY: as the tests above; no network call happens here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let (dialog, _entry, _calendar_combo, _book_combo, _mail_combo, find) =
                    build_add_dialog(
                        page.cast(),
                        ADD_DIALOG_TITLE,
                        ADD_CONFIRM_LABEL,
                        &GrantDraft::new_delegate(),
                    );
                assert!(
                    !get_sensitive(find),
                    "Find is usable before the page has a link"
                );
                gtk_widget_destroy(dialog);

                let loaded = Loaded {
                    delegates: vec![],
                    offered: true,
                    labels: Default::default(),
                };
                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));

                let (dialog, _entry, _calendar_combo, _book_combo, _mail_combo, find) =
                    build_add_dialog(
                        page.cast(),
                        ADD_DIALOG_TITLE,
                        ADD_CONFIRM_LABEL,
                        &GrantDraft::new_delegate(),
                    );
                assert!(
                    get_sensitive(find),
                    "Find stays insensitive once the page has a link"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page);
            }
        });
    }

    /// Item 193(a): the Change dialog shows the delegate's current
    /// principal and levels, with the principal field and Find fixed (not
    /// this feature: changing a row's principal is Revoke then Add), and
    /// reads "Change Delegate"/"_Change" rather than Add's own wording.
    /// Needs a display; skips without one.
    #[test]
    fn the_change_dialog_prefills_the_selected_delegate_and_fixes_its_principal() {
        use evo_sys::{gtk_button_get_label, gtk_dialog_get_widget_for_response};

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let draft = GrantDraft::existing(
                "Bob <bob@example.com>",
                CalendarDelegationLevel::Author,
                AddressBookDelegationLevel::Reviewer,
                MailDelegationLevel::Editor,
            );
            // SAFETY: as `the_add_dialog_defaults_to_no_access_for_both_levels`.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                let (dialog, entry, calendar_combo, book_combo, mail_combo, find) =
                    build_add_dialog(
                        page.cast(),
                        CHANGE_DIALOG_TITLE,
                        CHANGE_CONFIRM_LABEL,
                        &draft,
                    );

                assert_eq!(
                    widget::get_text(entry.cast()),
                    "Bob <bob@example.com>",
                    "the principal entry does not show the selected delegate"
                );
                assert!(
                    !get_sensitive(entry),
                    "the principal entry is editable in the Change dialog"
                );
                assert!(
                    !get_sensitive(find),
                    "Find offers to replace the principal in the Change dialog"
                );
                assert_eq!(
                    gtk_combo_box_get_active(calendar_combo.cast()),
                    combo_index_of(&CALENDAR_LEVELS, CalendarDelegationLevel::Author),
                    "the calendar level combo does not start at the delegate's own level"
                );
                assert_eq!(
                    gtk_combo_box_get_active(book_combo.cast()),
                    combo_index_of(&BOOK_LEVELS, AddressBookDelegationLevel::Reviewer),
                    "the address book level combo does not start at the delegate's own level"
                );
                assert_eq!(
                    gtk_combo_box_get_active(mail_combo.cast()),
                    combo_index_of(&MAIL_LEVELS, MailDelegationLevel::Editor),
                    "the mail level combo does not start at the delegate's own level"
                );

                let ok = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);
                assert!(
                    get_sensitive(ok),
                    "OK stays insensitive on a delegate that already grants access"
                );
                let label = read_string(gtk_button_get_label(ok.cast())).unwrap_or_default();
                assert_eq!(
                    label, "_Change",
                    "the Change dialog's OK button does not read \"_Change\""
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(page);
            }
        });
    }

    /// Two buttons in the same row cannot share a mnemonic letter, or
    /// Alt+<letter> opens only one of them and the other needs a mouse
    /// (the same rule `crate::filters::page` tests for its own rows).
    /// Item 193(a) added Change between Add and Revoke.
    #[test]
    fn add_change_and_revoke_keep_different_mnemonics() {
        fn mnemonic(label: &CStr) -> char {
            let text = label.to_str().unwrap();
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                if c == '_' {
                    return chars.next().unwrap().to_ascii_lowercase();
                }
            }
            panic!("no mnemonic in {text:?}");
        }

        let letters = [ADD_LABEL, CHANGE_LABEL, REVOKE_LABEL].map(mnemonic);
        let mut unique = letters.to_vec();
        unique.sort();
        unique.dedup();
        assert_eq!(
            unique.len(),
            letters.len(),
            "Add, Change and Revoke do not each have their own mnemonic: {letters:?}"
        );
    }

    /// A page destroyed while a nested dialog runs, the way the shell
    /// destroys every window on quit: the probes below record the order.
    mod modal {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use glib_sys::{G_SOURCE_REMOVE, GList, g_idle_add, g_list_free};
        use gobject_sys::g_object_set_data_full;

        use super::*;

        unsafe extern "C" {
            fn gtk_window_new(kind: c_int) -> *mut GtkWidget;
            fn gtk_window_list_toplevels() -> *mut GList;
            fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
            fn gtk_container_get_children(container: *mut GtkWidget) -> *mut GList;
        }

        static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

        fn note(event: &'static str) {
            EVENTS.lock().unwrap().push(event);
        }

        unsafe extern "C" fn page_finalized(_data: gpointer) {
            note("page finalized");
        }

        unsafe extern "C" fn close_window(window: gpointer) -> glib_sys::gboolean {
            // SAFETY: the test window is live until this call destroys it.
            unsafe { gtk_widget_destroy(window.cast()) };
            note("window destroyed");
            G_SOURCE_REMOVE
        }

        /// The first `GtkEntry` below `widget`, or NULL.
        ///
        /// # Safety
        ///
        /// `widget` must be a live widget on this thread.
        unsafe fn find_entry(widget: *mut GtkWidget) -> *mut GtkWidget {
            // SAFETY: per the contract. Every list is freed once walked; GTK
            // owns the widgets.
            unsafe {
                let entry_type = g_type_from_name(c"GtkEntry".as_ptr());
                if g_type_check_instance_is_a(widget.cast(), entry_type) != GFALSE {
                    return widget;
                }
                let container_type = g_type_from_name(c"GtkContainer".as_ptr());
                if g_type_check_instance_is_a(widget.cast(), container_type) == GFALSE {
                    return ptr::null_mut();
                }
                let list = gtk_container_get_children(widget);
                let mut found: *mut GtkWidget = ptr::null_mut();
                let mut node = list;
                while !node.is_null() && found.is_null() {
                    found = find_entry((*node).data.cast());
                    node = (*node).next;
                }
                g_list_free(list);
                found
            }
        }

        /// Types a principal into the open grant dialog if its entry is
        /// empty, then answers OK.
        unsafe extern "C" fn answer_ok(_data: gpointer) -> glib_sys::gboolean {
            // SAFETY: the dialog is live on this thread, inside the nested
            // main loop this idle runs in. The list is freed below.
            unsafe {
                let dialog_type = g_type_from_name(c"GtkDialog".as_ptr());
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window: *mut GtkWidget = (*node).data.cast();
                    if g_type_check_instance_is_a(window.cast(), dialog_type) != GFALSE {
                        let entry = find_entry(gtk_dialog_get_content_area(window.cast()));
                        if !entry.is_null() && widget::get_text(entry.cast()).is_empty() {
                            widget::set_text(entry.cast(), "P-carol");
                        }
                        note("dialog answered");
                        gtk_dialog_response(window, GTK_RESPONSE_OK);
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
            G_SOURCE_REMOVE
        }

        /// Puts a loaded page with one selected delegate into a shown window
        /// that owns the page's only reference, as the account editor does,
        /// and queues the destroy and the answer for the dialog's own loop.
        /// Then runs `act` on the page. `None` without a display.
        fn destroy_during_dialog(act: unsafe fn(*mut GObject)) -> Option<Vec<&'static str>> {
            use jmap_client::{Client, Credentials};
            use jmap_mock::MockServer;

            EVENTS.lock().unwrap().clear();
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return None;
            }
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = Arc::new(AccountLink::without_refresh(client, features));
            let loaded = Loaded {
                delegates: vec![Delegate {
                    principal_id: Id::new("P-bob"),
                    calendar_level: CalendarDelegationLevel::Reviewer,
                    address_book_level: AddressBookDelegationLevel::None,
                    mail_level: MailDelegationLevel::None,
                }],
                offered: true,
                labels: Default::default(),
            };
            // SAFETY: the window sinks the floating page and owns its only
            // reference. Both idles run inside the dialog's nested loop.
            unsafe {
                let window = gtk_window_new(0);
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());
                apply_outcome(page.cast(), LoadOutcome::Loaded((link, loaded)));
                // GObject frees qdata in finalize, not in dispose. A NULL value
                // would remove the key, so the probe stores a dummy one.
                g_object_set_data_full(
                    page.cast(),
                    c"probe".as_ptr(),
                    page.cast(),
                    Some(page_finalized),
                );
                gtk_container_add(window.cast(), page);
                gtk_widget_show_all(window);
                let view = state(page.cast()).unwrap().borrow().view;
                let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                evo_sys::gtk_tree_path_free(path);

                g_idle_add(Some(close_window), window.cast());
                g_idle_add(Some(answer_ok), ptr::null_mut());
                act(page.cast());
            }
            note("action returned");
            Some(EVENTS.lock().unwrap().clone())
        }

        const KEPT_UNTIL_THE_ACTION_ENDS: [&str; 4] = [
            "window destroyed",
            "dialog answered",
            "page finalized",
            "action returned",
        ];

        #[test]
        fn destroying_the_page_during_the_change_dialog_keeps_it_until_the_action_ends() {
            crate::gtk_test_main::run(|| {
                if let Some(events) = destroy_during_dialog(act_change) {
                    assert_eq!(events, KEPT_UNTIL_THE_ACTION_ENDS);
                }
            });
        }

        /// Takes the shell offline, then answers the open grant dialog with OK.
        unsafe extern "C" fn go_offline_then_answer_ok(page: gpointer) -> glib_sys::gboolean {
            // SAFETY: the test passes the live page. The dialog is live inside its nested loop.
            unsafe {
                apply_offline_change(page.cast(), true);
                answer_ok(ptr::null_mut())
            }
        }

        /// Runs `act` on a loaded page, with `idle` in the nested loop of its
        /// dialog. Returns true when a write started. `None` without a display.
        fn write_after_dialog(
            act: unsafe fn(*mut GObject),
            idle: unsafe extern "C" fn(gpointer) -> glib_sys::gboolean,
        ) -> Option<bool> {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return None;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: the page is live until the destroy below. The idle runs
            // inside the dialog's nested loop.
            unsafe {
                let page = page_with_bob_selected(&server);
                g_idle_add(Some(idle), page.cast());
                act(page.cast());
                let busy = state(page.cast()).unwrap().borrow().busy;
                gtk_widget_destroy(page);
                Some(busy)
            }
        }

        /// Picks a person whose id looks like an address, then answers OK.
        unsafe extern "C" fn pick_then_answer_ok(_data: gpointer) -> glib_sys::gboolean {
            // SAFETY: the dialog is live on this thread, inside the nested
            // main loop this idle runs in. The list is freed below.
            unsafe {
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window: *mut GObject = (*node).data.cast();
                    if let Some(&(entry, calendar, ..)) = ADD_FIELDS.get(window) {
                        person_picker::write_pick(entry, Id::new("bob@example.org"), "Bob");
                        gtk_combo_box_set_active(calendar.cast(), 1);
                        gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
            G_SOURCE_REMOVE
        }

        #[test]
        fn a_picked_person_gets_access_by_an_id_that_looks_like_an_address() {
            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder().start();
                server.with_account_mut(server.account_id(), |a| a.seed_calendar("Work", false));
                // SAFETY: the page is live until the destroy below.
                unsafe {
                    let page = page_with_bob_selected(&server);
                    g_idle_add(Some(pick_then_answer_ok), ptr::null_mut());
                    act_add(page.cast());
                    let cell = state(page.cast()).unwrap();
                    assert!(crate::gtk_test_main::pump_until(|| !cell.borrow().busy));
                    let shared: Vec<Id> = cell
                        .borrow()
                        .delegates
                        .iter()
                        .map(|delegate| delegate.principal_id.clone())
                        .collect();
                    gtk_widget_destroy(page);
                    assert_eq!(shared, [Id::new("bob@example.org")]);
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
                    assert!(!busy, "the grant went to the server while offline");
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
                    assert!(!busy, "the grant went to the server with no answer");
                }
            });
        }

        /// Picks the person whose boxed id is `data`, gives calendar access
        /// only, then answers OK.
        unsafe extern "C" fn pick_for_calendar_then_answer_ok(
            data: gpointer,
        ) -> glib_sys::gboolean {
            // SAFETY: the test boxed the id for this one idle. The dialog is
            // live inside its nested loop. The list is freed below.
            unsafe {
                let picked = Box::from_raw(data.cast::<Id>());
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window: *mut GObject = (*node).data.cast();
                    if let Some(&(entry, calendar, ..)) = ADD_FIELDS.get(window) {
                        person_picker::write_pick(entry, (*picked).clone(), "Bob");
                        gtk_combo_box_set_active(calendar.cast(), 1);
                        gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
            G_SOURCE_REMOVE
        }

        /// The Sharing tab gave Bob one address book. Add of Bob with
        /// calendar access only must keep that address book share.
        #[test]
        fn an_add_with_no_access_for_a_kind_keeps_the_shares_of_that_kind() {
            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder().start();
                let account_id = server.account_id();
                let (book_id, bob_id) = server.with_account_mut(account_id.clone(), |a| {
                    a.seed_calendar("Work", false);
                    let book_id = a.seed_address_book("Personal", false);
                    let bob_id = a.seed_principal(jmap_proto::principals::Principal::new("Bob"));
                    (book_id, bob_id)
                });
                // SAFETY: the page is live until the destroy below.
                unsafe {
                    let page = page_with_bob_selected(&server);
                    let link = state(page.cast()).unwrap().borrow().link.clone().unwrap();
                    link.call(|client| {
                        client.address_book_update(
                            &account_id,
                            &book_id,
                            serde_json::json!({
                                format!("shareWith/{}", bob_id.as_str()): {"mayRead": true}
                            }),
                        )
                    })
                    .unwrap();
                    let picked = Box::into_raw(Box::new(bob_id.clone()));
                    g_idle_add(Some(pick_for_calendar_then_answer_ok), picked.cast());
                    act_add(page.cast());
                    let cell = state(page.cast()).unwrap();
                    assert!(crate::gtk_test_main::pump_until(|| !cell.borrow().busy));
                    let label = cell.borrow().status.label();
                    let status =
                        read_string(evo_sys::gtk_label_get_text(label.cast())).unwrap_or_default();
                    gtk_widget_destroy(page);
                    let after = io::load(&link).unwrap();
                    let bob = after
                        .delegates
                        .iter()
                        .find(|delegate| delegate.principal_id == bob_id)
                        .unwrap_or_else(|| panic!("Bob is gone: {status}"));
                    assert_eq!(bob.calendar_level, CalendarDelegationLevel::FreeBusyOnly);
                    assert_eq!(
                        bob.address_book_level,
                        AddressBookDelegationLevel::Reviewer,
                        "the Add removed the address book share"
                    );
                }
            });
        }

        /// Answers the Change dialog with free/busy calendar access, the
        /// other two kinds as they are.
        unsafe extern "C" fn change_calendar_then_answer_ok(_data: gpointer) -> glib_sys::gboolean {
            // SAFETY: the dialog is live inside its nested loop. The list is
            // freed below.
            unsafe {
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window: *mut GObject = (*node).data.cast();
                    if let Some(&(_, calendar, ..)) = ADD_FIELDS.get(window) {
                        gtk_combo_box_set_active(calendar.cast(), 1);
                        gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
            G_SOURCE_REMOVE
        }

        /// The Sharing tab gave Bob an address book after the page loaded.
        /// A Change of his calendar access only must keep that share.
        #[test]
        fn a_change_of_one_kind_keeps_a_share_of_another_kind_made_after_the_load() {
            use jmap_client::{Client, Credentials};

            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder().start();
                let account_id = server.account_id();
                let (book_id, bob_id) = server.with_account_mut(account_id.clone(), |a| {
                    a.seed_calendar("Work", false);
                    let book_id = a.seed_address_book("Personal", false);
                    let bob_id = a.seed_principal(jmap_proto::principals::Principal::new("Bob"));
                    (book_id, bob_id)
                });
                let client = Client::connect(server.origin(), Credentials::none()).unwrap();
                let features =
                    crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
                let link = Arc::new(AccountLink::without_refresh(client, features));
                let loaded = io::add(
                    &link,
                    &bob_id,
                    CalendarDelegationLevel::Reviewer,
                    AddressBookDelegationLevel::None,
                    crate::delegation::MailDelegationLevel::None,
                )
                .unwrap();
                // SAFETY: GTK is initialized on this thread. The page is live
                // until the destroy below.
                unsafe {
                    let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                    build_widgets(page.cast());
                    apply_outcome(
                        page.cast(),
                        LoadOutcome::Loaded((Arc::clone(&link), loaded)),
                    );
                    let view = state(page.cast()).unwrap().borrow().view;
                    let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                    evo_sys::gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                    evo_sys::gtk_tree_path_free(path);
                    // The Sharing tab, after the load of this page.
                    link.call(|client| {
                        client.address_book_update(
                            &account_id,
                            &book_id,
                            serde_json::json!({
                                format!("shareWith/{}", bob_id.as_str()): {"mayRead": true}
                            }),
                        )
                    })
                    .unwrap();
                    g_idle_add(Some(change_calendar_then_answer_ok), ptr::null_mut());
                    act_change(page.cast());
                    let cell = state(page.cast()).unwrap();
                    assert!(crate::gtk_test_main::pump_until(|| !cell.borrow().busy));
                    gtk_widget_destroy(page);
                    let after = io::load(&link).unwrap();
                    let bob = after
                        .delegates
                        .iter()
                        .find(|delegate| delegate.principal_id == bob_id)
                        .expect("Bob is gone");
                    assert_eq!(bob.calendar_level, CalendarDelegationLevel::FreeBusyOnly);
                    assert_eq!(
                        bob.address_book_level,
                        AddressBookDelegationLevel::Reviewer,
                        "the Change removed the address book share"
                    );
                }
            });
        }

        /// Answers the Change dialog with the calendar access at index `data`,
        /// the other two kinds as they are.
        unsafe extern "C" fn change_calendar_to_then_answer_ok(
            data: gpointer,
        ) -> glib_sys::gboolean {
            // SAFETY: the dialog is live inside its nested loop. The list is
            // freed below.
            unsafe {
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window: *mut GObject = (*node).data.cast();
                    if let Some(&(_, calendar, ..)) = ADD_FIELDS.get(window) {
                        gtk_combo_box_set_active(calendar.cast(), data.addr() as c_int);
                        gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
            G_SOURCE_REMOVE
        }

        /// The number of `Calendar/set` calls that the test link saw.
        static CALENDAR_SETS: AtomicUsize = AtomicUsize::new(0);

        /// Refuses the fourth `Calendar/set`: the second calendar of the Change.
        fn refuse_the_fourth_calendar_set(call: &mut serde_json::Value) {
            if call[0] == "Calendar/set" && CALENDAR_SETS.fetch_add(1, Ordering::SeqCst) == 3 {
                call[0] = "Refused/set".into();
            }
        }

        /// The server takes a new level for the first of two calendars and
        /// refuses the second. The list then shows the new level, and a second
        /// Change with that level still writes both calendars.
        #[test]
        fn a_change_that_stopped_in_the_middle_shows_it_and_can_be_repeated() {
            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder().start();
                let account_id = server.account_id();
                let bob_id = server.with_account_mut(account_id.clone(), |a| {
                    a.seed_calendar("Work", false);
                    a.seed_calendar("Home", false);
                    a.seed_principal(jmap_proto::principals::Principal::new("Bob"))
                });
                let link = Arc::new(io::tests::rewritten_link_to(
                    &server,
                    refuse_the_fourth_calendar_set,
                    |_| (),
                ));
                let loaded = io::add(
                    &link,
                    &bob_id,
                    CalendarDelegationLevel::FreeBusyOnly,
                    AddressBookDelegationLevel::None,
                    MailDelegationLevel::None,
                )
                .unwrap();
                let reviewer = combo_index_of(&CALENDAR_LEVELS, CalendarDelegationLevel::Reviewer);
                // SAFETY: GTK is initialized on this thread. The page is live
                // until the destroy below.
                unsafe {
                    let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                    build_widgets(page.cast());
                    let outcome = LoadOutcome::Loaded((Arc::clone(&link), loaded));
                    apply_outcome(page.cast(), outcome);
                    let cell = state(page.cast()).unwrap();
                    let change = || {
                        let view = cell.borrow().view;
                        let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                        let no_column = ptr::null_mut();
                        evo_sys::gtk_tree_view_set_cursor(view.cast(), path, no_column, GFALSE);
                        evo_sys::gtk_tree_path_free(path);
                        let data = ptr::without_provenance_mut(reviewer as usize);
                        g_idle_add(Some(change_calendar_to_then_answer_ok), data);
                        act_change(page.cast());
                        assert!(crate::gtk_test_main::pump_until(|| !cell.borrow().busy));
                        let label = cell.borrow().status.label();
                        read_string(evo_sys::gtk_label_get_text(label.cast())).unwrap_or_default()
                    };
                    let status = change();
                    assert!(status.contains("could not be changed"), "{status:?}");
                    assert_eq!(
                        cell.borrow().delegates[0].calendar_level,
                        CalendarDelegationLevel::Reviewer,
                        "the list hides the calendar that the person can read now"
                    );
                    assert_eq!(change(), "", "the second Change failed");
                    gtk_widget_destroy(page);
                }
                let calendars = link.call(|client| client.calendars(&account_id)).unwrap();
                for calendar in calendars {
                    let rights = &calendar.share_with.as_ref().unwrap()[&bob_id];
                    assert_eq!(
                        CalendarDelegationLevel::from_rights(rights),
                        CalendarDelegationLevel::Reviewer,
                        "{} kept the old level",
                        calendar.name
                    );
                }
            });
        }

        #[test]
        fn a_written_level_replaces_one_row_and_no_access_removes_it() {
            let row = |id: &str, calendar_level| Delegate {
                principal_id: Id::new(id),
                calendar_level,
                address_book_level: AddressBookDelegationLevel::None,
                mail_level: MailDelegationLevel::None,
            };
            let (none, reviewer) = (
                CalendarDelegationLevel::None,
                CalendarDelegationLevel::Reviewer,
            );
            let editor = CalendarDelegationLevel::Editor;
            let shown = vec![row("amy", editor), row("bob", editor)];
            assert_eq!(
                with_written(shown.clone(), row("bob", reviewer)),
                [row("amy", editor), row("bob", reviewer)]
            );
            assert_eq!(with_written(shown, row("bob", none)), [row("amy", editor)]);
        }

        /// Refuses the read of the list. The writes to calendars do not use it.
        fn refuse_the_address_books(call: &mut serde_json::Value) {
            if call[0] == "AddressBook/get" {
                call[0] = "Refused/get".into();
            }
        }

        /// The first Change takes access away, and the list cannot be read
        /// again. The next Change must not give the old access back.
        #[test]
        fn a_change_after_a_saved_change_with_no_new_list_keeps_the_saved_level() {
            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder().start();
                let account_id = server.account_id();
                let bob_id = server.with_account_mut(account_id.clone(), |a| {
                    a.seed_calendar("Work", false);
                    a.seed_principal(jmap_proto::principals::Principal::new("Bob"))
                });
                let loaded = io::add(
                    &io::tests::link_to(&server),
                    &bob_id,
                    CalendarDelegationLevel::Editor,
                    AddressBookDelegationLevel::None,
                    MailDelegationLevel::None,
                )
                .unwrap();
                let link = io::tests::rewritten_link_to(&server, refuse_the_address_books, |_| ());
                let link = Arc::new(link);
                let reviewer = combo_index_of(&CALENDAR_LEVELS, CalendarDelegationLevel::Reviewer);
                // SAFETY: GTK is initialized on this thread. The page is live
                // until the destroy below.
                unsafe {
                    let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                    build_widgets(page.cast());
                    let outcome = LoadOutcome::Loaded((Arc::clone(&link), loaded));
                    apply_outcome(page.cast(), outcome);
                    let cell = state(page.cast()).unwrap();
                    let change = |answer, data| {
                        let view = cell.borrow().view;
                        let path = evo_sys::gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                        let no_column = ptr::null_mut();
                        evo_sys::gtk_tree_view_set_cursor(view.cast(), path, no_column, GFALSE);
                        evo_sys::gtk_tree_path_free(path);
                        g_idle_add(Some(answer), data);
                        act_change(page.cast());
                        assert!(crate::gtk_test_main::pump_until(|| !cell.borrow().busy));
                        let label = cell.borrow().status.label();
                        read_string(evo_sys::gtk_label_get_text(label.cast())).unwrap_or_default()
                    };
                    let data = ptr::without_provenance_mut(reviewer as usize);
                    let status = change(change_calendar_to_then_answer_ok, data);
                    assert!(status.contains("is saved"), "{status:?}");
                    // The user confirms the dialog with the levels that it shows.
                    change(answer_ok, ptr::null_mut());
                    assert_eq!(
                        cell.borrow().delegates[0].calendar_level,
                        CalendarDelegationLevel::Reviewer,
                        "the list shows the old level"
                    );
                    gtk_widget_destroy(page);
                }
                let calendars = link.call(|client| client.calendars(&account_id)).unwrap();
                let rights = &calendars[0].share_with.as_ref().unwrap()[&bob_id];
                assert_eq!(
                    CalendarDelegationLevel::from_rights(rights),
                    CalendarDelegationLevel::Reviewer,
                    "the second Change gave the old access back"
                );
            });
        }

        /// A write whose list cannot be read again is not a failed write.
        #[test]
        fn a_saved_change_with_no_new_list_says_so() {
            crate::gtk_test_main::run(|| {
                // SAFETY: no arguments. GTK stays on this thread for the whole test.
                if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                // SAFETY: a plain `GtkScrolledWindow` stands in for the page.
                let text = unsafe {
                    let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                    build_widgets(page.cast());
                    let outcome = Err(WriteError::ReloadFailed("boom".to_owned()));
                    apply_write_outcome(page.cast(), outcome, CHANGE_FAILED, "change");
                    let label = state(page.cast()).unwrap().borrow().status.label();
                    let text =
                        read_string(evo_sys::gtk_label_get_text(label.cast())).unwrap_or_default();
                    gtk_widget_destroy(page);
                    text
                };
                assert!(
                    text.contains("is saved") && text.contains("boom"),
                    "{text:?}"
                );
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
                    assert!(!busy, "the grant went to the server with no answer");
                }
            });
        }

        #[test]
        fn destroying_the_page_during_the_add_dialog_keeps_it_until_the_action_ends() {
            unsafe fn add(page: *mut GObject) {
                // SAFETY: the caller passes the live page.
                unsafe { act_add(page.cast()) };
            }
            crate::gtk_test_main::run(|| {
                if let Some(events) = destroy_during_dialog(add) {
                    assert_eq!(events, KEPT_UNTIL_THE_ACTION_ENDS);
                }
            });
        }
    }
    /// A hold keeps a destroyed page alive, for example through the Add
    /// dialog. The shell must then not reach the freed children of the page.
    #[test]
    fn destroying_the_page_disconnects_it_from_the_shell() {
        use gobject_sys::{
            G_SIGNAL_MATCH_DATA, G_TYPE_OBJECT, g_object_new_with_properties, g_object_ref_sink,
            g_signal_handler_find,
        };

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain object stands in for the shell. The test owns
            // one reference to it and one to the page, and releases both.
            unsafe {
                let shell =
                    g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null());
                let page: *mut GObject =
                    gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()).cast();
                g_object_ref_sink(page.cast());
                build_widgets_with(page, shell);
                let watches = || {
                    g_signal_handler_find(
                        shell.cast(),
                        G_SIGNAL_MATCH_DATA,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        page.cast(),
                    ) != 0
                };
                assert!(watches(), "the page does not watch the shell");
                gtk_widget_destroy(page.cast());
                let after_destroy = watches();
                g_object_unref(page.cast());
                g_object_unref(shell);
                assert!(!after_destroy, "the shell still calls a destroyed page");
            }
        });
    }
}
