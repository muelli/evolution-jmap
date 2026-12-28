// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapSubscriptionsPage`: the Subscriptions page of the account editor.
//!
//! The page shows one check box for each own address book and calendar. A
//! change of a box writes `isSubscribed` ([`crate::subscriptions::io`]), and
//! then asks the registry to refresh the account. The refresh runs a populate
//! of the collection backend, which adds or removes the source in the sidebar.

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int};
use std::ptr;
use std::sync::Arc;

use eds_sys::{
    ESource, e_source_get_uid, e_source_registry_refresh_backend,
    e_source_registry_refresh_backend_finish,
};
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GTK_ORIENTATION_VERTICAL, GtkWidget,
    e_mail_config_page_get_type, e_shell_get_default, e_shell_get_registry, gtk_box_new,
    gtk_box_pack_start, gtk_check_button_new_with_mnemonic, gtk_container_add,
    gtk_container_get_children, gtk_label_new, gtk_label_set_xalign, gtk_scrolled_window_get_type,
    gtk_widget_destroy, gtk_widget_set_sensitive, gtk_widget_show_all,
};
use gio_sys::GAsyncResult;
use glib_sys::{GError, GFALSE, GList, GType, g_error_free, g_list_free, gpointer};
use gobject_sys::{GObject, GObjectClass, GTypeInstance, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::guard;

use crate::dispatch;
#[cfg(test)]
use crate::link::LoadOutcome;
use crate::link::{self, AccountLink, SendSource};
use crate::page_load::{self, LoadWait, LoadedPage, ShellChange};
use crate::status_bar::{StatusBar, StatusKind};
use crate::subscriptions::io::{self, Loaded, Written};
use crate::subscriptions::model::{CollectionKind, Subscription};
use crate::widget;

const NAME: &CStr = c"JmapSubscriptionsPage";
const STATE: ObjectData<RefCell<UiState>> = ObjectData::new(c"jmap-subscriptions-page-state");
/// The row index of a check box in [`UiState::collections`].
const ROW: ObjectData<usize> = ObjectData::new(c"jmap-subscriptions-row");

const GTK_POLICY_NEVER: c_int = 2;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr = N_(c"This account’s server does not offer address books or calendars.");
const NO_COLLECTIONS: &CStr = N_(c"This account has no address books or calendars.");
const OFFLINE: &CStr = N_(c"You are offline. Subscriptions cannot be read until you reconnect.");
// TRANSLATORS: %1$s is the reason the server gave.
const LOAD_FAILED: &CStr = N_(c"Subscriptions could not be read: %1$s");
// TRANSLATORS: %1$s is the reason the server gave.
const WRITE_FAILED: &CStr = N_(c"The subscription could not be changed: %1$s");
// TRANSLATORS: %1$s is the reason the server gave.
const WRITTEN_RELOAD_FAILED: &CStr =
    N_(c"The subscription is changed, but the list could not be read again: %1$s");
const INTRO: &CStr = N_(c"Show these address books and calendars in Evolution:");
// TRANSLATORS: %1$s is the name of an address book.
const BOOK_ITEM_FORMAT: &CStr = N_(c"Address Book: %1$s");
// TRANSLATORS: %1$s is the name of a calendar.
const CALENDAR_ITEM_FORMAT: &CStr = N_(c"Calendar: %1$s");

/// The label of the check box of `row`. Underscores are doubled, because
/// the box reads its label as a mnemonic.
fn row_label(row: &Subscription) -> String {
    let format = match row.kind {
        CollectionKind::AddressBook => BOOK_ITEM_FORMAT,
        CollectionKind::Calendar => CALENDAR_ITEM_FORMAT,
    };
    translate_with(format, &[&row.name.replace('_', "__")])
}

pub(crate) struct UiState {
    /// The account source and the wait for the shell.
    load: LoadWait,
    link: Option<Arc<AccountLink>>,
    /// The uid of the account source. A write asks the registry to refresh it.
    source_uid: Option<String>,
    status: StatusBar,
    /// The box that holds one check box for each row.
    list: *mut GtkWidget,
    collections: Vec<Subscription>,
    /// True while [`fill_rows`] sets the boxes, so their signals do nothing.
    filling: bool,
    busy: bool,
    offline: bool,
}

unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
    // SAFETY: `page` is a live `JmapSubscriptionsPage`; STATE is set in instance_init.
    unsafe { STATE.get(page) }
}

pub struct SubscriptionsPage;

// SAFETY: parent is GtkScrolledWindow, sizes come from the type system, and
// state lives in qdata.
unsafe impl ObjectSubclass for SubscriptionsPage {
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
        unsafe { build_widgets(instance.cast::<GObject>(), link::default_shell()) };
    }
}

struct PageInterface;

// SAFETY: fills `EMailConfigPageInterface` vtable slots for SubscriptionsPage.
unsafe impl InterfaceImpl for PageInterface {
    type Vtable = EMailConfigPageInterface;

    fn gtype() -> GType {
        // SAFETY: initializes EMailConfigPage GType.
        unsafe { e_mail_config_page_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: page copy of EMailConfigPageInterface.
        let vtable = unsafe { &mut *vtable };
        vtable.title = translate_static(N_(c"Subscriptions"));
        vtable.sort_order = 554;
        vtable.submit = Some(page_load::submit_nothing);
        vtable.submit_finish = Some(page_load::submit_nothing_finish);
    }
}

/// Builds the status bar, the intro line and the empty list box.
///
/// # Safety
///
/// `page` must be a freshly initialized `GtkScrolledWindow`, and `shell` NULL
/// or a live shell, on the main thread.
unsafe fn build_widgets(page: *mut GObject, shell: *mut GObject) {
    // SAFETY: the contract of this function.
    unsafe {
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = StatusBar::build(content.cast());
        status.set(&translate(CONTACTING), StatusKind::Info);

        let intro = gtk_label_new(translate_static(INTRO));
        gtk_label_set_xalign(intro.cast(), 0.0);
        gtk_box_pack_start(content.cast(), intro, GFALSE, GFALSE, 0);

        let list = gtk_box_new(GTK_ORIENTATION_VERTICAL, 3);
        gtk_box_pack_start(content.cast(), list, GFALSE, GFALSE, 0);

        gtk_widget_show_all(page.cast());

        page_load::connect_shell::<SubscriptionsPage>(page, shell);

        STATE.set(
            page,
            RefCell::new(UiState {
                load: LoadWait::default(),
                link: None,
                source_uid: None,
                status,
                list,
                collections: Vec::new(),
                filling: false,
                busy: false,
                offline: false,
            }),
        );
    }
}

/// The check boxes in the list box, in row order.
///
/// # Safety
///
/// `list` must be a live `GtkBox`, on the main thread.
unsafe fn check_boxes(list: *mut GtkWidget) -> Vec<*mut GtkWidget> {
    let mut boxes = Vec::new();
    // SAFETY: `list` is live. The list is a new GList of borrowed children,
    // which this function frees after the walk.
    unsafe {
        let children = gtk_container_get_children(list.cast());
        let mut node: *mut GList = children;
        while !node.is_null() {
            boxes.push((*node).data.cast::<GtkWidget>());
            node = (*node).next;
        }
        g_list_free(children);
    }
    boxes
}

/// Makes each check box sensitive when the page has a link and is not busy or
/// offline.
unsafe fn update_sensitivity(cell: &RefCell<UiState>) {
    let (list, active) = {
        let ui = cell.borrow();
        (ui.list, !ui.busy && !ui.offline && ui.link.is_some())
    };
    // SAFETY: the list box and its children are live; no borrow is held.
    unsafe {
        for check in check_boxes(list) {
            gtk_widget_set_sensitive(check, widget::flag(active));
        }
    }
}

/// Makes one check box for each row of `collections`, and shows the note for
/// an empty list.
///
/// # Safety
///
/// `page` must be the live page of `cell`, on the main thread. No borrow of
/// `cell` is held.
unsafe fn fill_rows(page: *mut GObject, cell: &RefCell<UiState>, collections: Vec<Subscription>) {
    let (list, status, offline) = {
        let mut ui = cell.borrow_mut();
        ui.collections = collections.clone();
        ui.filling = true;
        (ui.list, ui.status, ui.offline)
    };
    // SAFETY: the list box is live. Each new box is a child of it, and the
    // page outlives its children, so the signal data stays valid.
    unsafe {
        for old in check_boxes(list) {
            gtk_widget_destroy(old);
        }
        for (index, row) in collections.iter().enumerate() {
            let label = cstring_lossy(&row_label(row));
            let check = gtk_check_button_new_with_mnemonic(label.as_ptr());
            widget::set_bool(check.cast(), row.shown);
            ROW.set(check.cast(), index);
            g_signal_connect_data(
                check.cast(),
                c"toggled".as_ptr(),
                gcallback(on_toggled as unsafe extern "C" fn(*mut GObject, gpointer)),
                page.cast(),
                None,
                0,
            );
            gtk_box_pack_start(list.cast(), check, GFALSE, GFALSE, 0);
        }
        gtk_widget_show_all(list);
    }
    cell.borrow_mut().filling = false;
    let note = if offline {
        (translate(OFFLINE), StatusKind::Warning)
    } else if collections.is_empty() {
        (translate(NO_COLLECTIONS), StatusKind::Info)
    } else {
        (String::new(), StatusKind::Info)
    };
    // SAFETY: the bar and the boxes are live children of the page; no borrow is held.
    unsafe {
        status.set(&note.0, note.1);
        update_sensitivity(cell);
    }
}

unsafe extern "C" fn on_toggled(check: *mut GObject, page: gpointer) {
    guard("JmapSubscriptionsPage::toggled", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().filling {
            return;
        }
        // SAFETY: `check` is the live box that emitted, and it has its row.
        let (index, shown) = unsafe {
            let Some(&index) = ROW.get(check) else {
                return;
            };
            (index, widget::get_bool(check))
        };
        let (link, row) = {
            let ui = cell.borrow();
            let Some(link) = ui.link.clone() else {
                return;
            };
            let Some(row) = ui.collections.get(index).cloned() else {
                return;
            };
            (link, row)
        };
        if row.shown == shown {
            return;
        }
        if cell.borrow().busy {
            // A program toggled an insensitive box. Put it back; the running write refills the list.
            cell.borrow_mut().filling = true;
            // SAFETY: `check` is live; `filling` makes the nested signal return.
            unsafe { widget::set_bool(check, row.shown) };
            cell.borrow_mut().filling = false;
            return;
        }
        cell.borrow_mut().busy = true;
        // SAFETY: the widgets are live; no borrow is held.
        unsafe { update_sensitivity(cell) };
        tracing::trace!(id = row.id.as_str(), shown, "subscriptions: write started");
        let written = row.clone();
        let work = move || io::set_shown(&link, row.kind, &row.id, shown);
        let finish = move |page: *mut GObject, outcome: Result<Written, String>| {
            // SAFETY: `spawn_for` gives the live page, on the main loop.
            unsafe { apply_write_outcome(page, outcome, &written, shown) };
        };
        // SAFETY: the page is live.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

/// Shows the list after a write. On success, also refreshes the account, so
/// that the sidebar follows. On failure, the boxes go back to the last list.
/// When only the read of the list fails, `row` keeps the written `shown`.
///
/// # Safety
///
/// `page` must be a live `JmapSubscriptionsPage`, on the main loop.
unsafe fn apply_write_outcome(
    page: *mut GObject,
    outcome: Result<Written, String>,
    row: &Subscription,
    shown: bool,
) {
    // SAFETY: the page is live, per the contract.
    let Some(cell) = (unsafe { state(page) }) else {
        return;
    };
    cell.borrow_mut().busy = false;
    let mut reload_failure = None;
    let (collections, failure) = match outcome {
        Ok(Written::Reloaded(loaded)) => (loaded.collections, None),
        Ok(Written::ReloadFailed(message)) => {
            let mut collections = cell.borrow().collections.clone();
            for entry in &mut collections {
                if entry.kind == row.kind && entry.id == row.id {
                    entry.shown = shown;
                }
            }
            reload_failure = Some(message);
            (collections, None)
        }
        Err(message) => (cell.borrow().collections.clone(), Some(message)),
    };
    tracing::trace!(failed = failure.is_some(), "subscriptions: write done");
    let (status, uid) = {
        let ui = cell.borrow();
        (ui.status, ui.source_uid.clone())
    };
    // SAFETY: the page is live, on the main loop; no borrow is held.
    unsafe {
        fill_rows(page, cell, collections);
        match failure {
            Some(message) => status.set(
                &translate_with(WRITE_FAILED, &[&message]),
                StatusKind::Error,
            ),
            None => {
                if let Some(message) = reload_failure {
                    status.set(
                        &translate_with(WRITTEN_RELOAD_FAILED, &[&message]),
                        StatusKind::Warning,
                    );
                }
                if let Some(uid) = uid {
                    refresh_account(&uid);
                }
            }
        }
    }
}

/// Asks the registry to refresh the backend of the account source `uid`.
/// Its populate adds or removes the child sources. Nothing happens when no
/// shell runs, as in a unit test.
///
/// # Safety
///
/// Call on the main loop.
unsafe fn refresh_account(uid: &str) {
    let uid = cstring_lossy(uid);
    // SAFETY: the shell singleton is NULL or lives for the process, and it
    // owns its registry. The refresh call copies the uid.
    unsafe {
        let shell = e_shell_get_default();
        if shell.is_null() {
            return;
        }
        let registry = e_shell_get_registry(shell);
        if registry.is_null() {
            return;
        }
        tracing::trace!("subscriptions: account refresh requested");
        e_source_registry_refresh_backend(
            registry,
            uid.as_ptr(),
            ptr::null_mut(),
            Some(on_refreshed),
            ptr::null_mut(),
        );
    }
}

unsafe extern "C" fn on_refreshed(registry: *mut GObject, result: *mut GAsyncResult, _: gpointer) {
    guard("JmapSubscriptionsPage::refreshed", (), || {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: GIO gives the live registry of the refresh and its result.
        // This function frees the error that the finish call sets.
        unsafe {
            let done =
                e_source_registry_refresh_backend_finish(registry.cast(), result, &mut error);
            if done == GFALSE && !error.is_null() {
                let message = read_string((*error).message.cast::<c_char>().cast_const());
                tracing::warn!(
                    error = message.as_deref().unwrap_or(""),
                    "could not refresh the account after a subscription change"
                );
                g_error_free(error);
            }
        }
    });
}

/// Creates a `JmapSubscriptionsPage` for `connect_source` and starts its load.
///
/// # Safety
///
/// `connect_source` must be a live `ESource`. Call on the main loop.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: the contract of this function.
    unsafe { page_load::create::<SubscriptionsPage>(connect_source) }
}

impl LoadedPage for SubscriptionsPage {
    type State = UiState;
    type Loaded = (Arc<AccountLink>, Loaded);
    type Context = Option<String>;

    const NAME: &'static CStr = NAME;
    const LOG_NAME: &'static str = "subscriptions";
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

    unsafe fn context(source: &SendSource) -> Option<String> {
        // SAFETY: `source` keeps the source alive; the source owns its uid.
        unsafe { read_string(e_source_get_uid(source.as_ptr())) }
    }

    fn load(link: AccountLink) -> Result<Self::Loaded, String> {
        io::load(&link).map(|loaded| (Arc::new(link), loaded))
    }

    unsafe fn fill(
        page: *mut GObject,
        cell: &RefCell<UiState>,
        (link, loaded): Self::Loaded,
        source_uid: &Option<String>,
    ) -> bool {
        if !loaded.offered {
            return false;
        }
        {
            let mut ui = cell.borrow_mut();
            ui.link = Some(link);
            ui.source_uid = source_uid.clone();
        }
        // SAFETY: the page is live; no borrow is held.
        unsafe { fill_rows(page, cell, loaded.collections) };
        true
    }

    unsafe fn show_offline(_page: *mut GObject, cell: &RefCell<UiState>, offline: bool) {
        let status = cell.borrow().status;
        // SAFETY: the widgets are live; no borrow is held.
        unsafe {
            if offline {
                status.set(&translate(OFFLINE), StatusKind::Warning);
            } else {
                status.set("", StatusKind::Info);
            }
            update_sensitivity(cell);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_char;

    use evo_sys::gtk_scrolled_window_get_type;
    use gobject_sys::{g_object_ref_sink, g_object_unref, g_type_is_a};
    use jmap_backend_core::subclass::register_static;
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use serde_json::json;

    use super::*;
    use crate::gtk_test_main::pump_until;
    use crate::session_cache::AccountFeatures;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
        fn gtk_button_get_label(button: *mut GtkWidget) -> *const c_char;
        fn gtk_label_get_text(label: *mut GtkWidget) -> *const c_char;
    }

    fn link_to(server: &MockServer) -> Arc<AccountLink> {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        Arc::new(AccountLink::without_refresh(client, features))
    }

    /// A new page, sunk and owned by the caller.
    fn new_page() -> *mut GObject {
        // SAFETY: a display is present (the test checks gtk_init_check).
        unsafe {
            let gtype = register_static::<SubscriptionsPage>();
            let page =
                gobject_sys::g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            g_object_ref_sink(page.cast());
            page
        }
    }

    /// The label and state of each check box on `page`.
    fn rows(page: *mut GObject) -> Vec<(String, bool, bool)> {
        // SAFETY: the page is live and has its state.
        unsafe {
            let list = state(page).unwrap().borrow().list;
            check_boxes(list)
                .into_iter()
                .map(|check| {
                    let label = CStr::from_ptr(gtk_button_get_label(check))
                        .to_string_lossy()
                        .into_owned();
                    (
                        label,
                        widget::get_bool(check.cast()),
                        gtk_widget_get_sensitive(check) != GFALSE,
                    )
                })
                .collect()
        }
    }

    #[test]
    fn subscriptions_page_registers_and_implements_mail_config_page() {
        let gtype = register_static::<SubscriptionsPage>();
        assert_ne!(gtype, 0);
        // SAFETY: registered GTypes.
        unsafe {
            assert_ne!(g_type_is_a(gtype, gtk_scrolled_window_get_type()), 0);
            assert_ne!(g_type_is_a(gtype, e_mail_config_page_get_type()), 0);
        }
    }

    #[test]
    fn a_box_shows_each_collection_and_a_toggle_writes_is_subscribed() {
        crate::gtk_test_main::run(|| {
            // SAFETY: NULL argc/argv is allowed.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipping: no display");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let (book, calendar) = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                (
                    account.seed_address_book("Team_A", false),
                    account.seed_calendar("Holidays", false),
                )
            };
            let link = link_to(&server);
            link.client
                .address_book_update(&account_id, &book, json!({ "isSubscribed": false }))
                .unwrap();
            let loaded = io::load(&link).unwrap();
            let page = new_page();
            // SAFETY: the page is live, on this test's main loop.
            unsafe {
                page_load::apply_outcome::<SubscriptionsPage>(
                    page,
                    LoadOutcome::Loaded((Arc::clone(&link), loaded)),
                    &Some("account-uid".to_owned()),
                );
            }
            assert_eq!(
                rows(page),
                vec![
                    ("Address Book: Team__A".to_owned(), false, true),
                    ("Calendar: Holidays".to_owned(), true, true),
                ]
            );

            // SAFETY: the page and its first box are live.
            unsafe {
                let list = state(page).unwrap().borrow().list;
                widget::set_bool(check_boxes(list)[0].cast(), true);
            }
            assert!(
                rows(page).iter().all(|(_, _, sensitive)| !sensitive),
                "the boxes wait for the write"
            );
            let subscribed = || {
                link.client
                    .address_books(&account_id)
                    .unwrap()
                    .into_iter()
                    .find(|b| b.id.as_ref() == Some(&book))
                    .and_then(|b| b.is_subscribed)
            };
            pump_until(|| {
                // SAFETY: the page is live.
                !unsafe { state(page) }.unwrap().borrow().busy
            });
            assert_eq!(subscribed(), Some(true));
            assert_eq!(
                rows(page),
                vec![
                    ("Address Book: Team__A".to_owned(), true, true),
                    ("Calendar: Holidays".to_owned(), true, true),
                ]
            );
            let _ = calendar;
            // SAFETY: the reference of `new_page`.
            unsafe { g_object_unref(page) };
        });
    }

    #[test]
    fn a_toggle_while_a_write_runs_starts_no_second_write() {
        crate::gtk_test_main::run(|| {
            // SAFETY: NULL argc/argv is allowed.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipping: no display");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let (book, calendar) = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                (
                    account.seed_address_book("Team", false),
                    account.seed_calendar("Holidays", false),
                )
            };
            let link = link_to(&server);
            let loaded = io::load(&link).unwrap();
            let page = new_page();
            // SAFETY: the page is live, on this test's main loop.
            unsafe {
                page_load::apply_outcome::<SubscriptionsPage>(
                    page,
                    LoadOutcome::Loaded((Arc::clone(&link), loaded)),
                    &None,
                );
            }
            assert_eq!(
                rows(page),
                vec![
                    ("Address Book: Team".to_owned(), true, true),
                    ("Calendar: Holidays".to_owned(), true, true),
                ]
            );

            // A program toggles the second box while the write of the first runs.
            // SAFETY: the page and its boxes are live.
            unsafe {
                let list = state(page).unwrap().borrow().list;
                let boxes = check_boxes(list);
                widget::set_bool(boxes[0].cast(), false);
                widget::set_bool(boxes[1].cast(), false);
            }
            assert_eq!(
                rows(page)[1],
                ("Calendar: Holidays".to_owned(), true, false),
                "the second box goes back while the write runs"
            );
            pump_until(|| {
                // SAFETY: the page is live.
                !unsafe { state(page) }.unwrap().borrow().busy
            });
            let calendar_subscribed = link
                .client
                .calendars(&account_id)
                .unwrap()
                .into_iter()
                .find(|c| c.id.as_ref() == Some(&calendar))
                .and_then(|c| c.is_subscribed);
            assert_ne!(calendar_subscribed, Some(false), "no second write ran");
            assert_eq!(
                rows(page),
                vec![
                    ("Address Book: Team".to_owned(), false, true),
                    ("Calendar: Holidays".to_owned(), true, true),
                ]
            );
            let _ = book;
            // SAFETY: the reference of `new_page`.
            unsafe { g_object_unref(page) };
        });
    }

    /// The write reaches the server, but the read of the list after it
    /// fails. The box keeps the new value, and the page says that the write
    /// is done.
    #[test]
    fn a_write_whose_reload_fails_keeps_the_new_value() {
        crate::gtk_test_main::run(|| {
            // SAFETY: NULL argc/argv is allowed.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipping: no display");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let book = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                account.seed_address_book("Team", false)
            };
            let link = link_to(&server);
            let loaded = io::load(&link).unwrap();
            let page = new_page();
            // SAFETY: the page is live, on this test's main loop.
            unsafe {
                page_load::apply_outcome::<SubscriptionsPage>(
                    page,
                    LoadOutcome::Loaded((Arc::clone(&link), loaded)),
                    &None,
                );
            }
            server.fail_next_method_with_status("AddressBook/get", 500);

            // SAFETY: the page and its box are live.
            unsafe {
                let list = state(page).unwrap().borrow().list;
                widget::set_bool(check_boxes(list)[0].cast(), false);
            }
            pump_until(|| {
                // SAFETY: the page is live.
                !unsafe { state(page) }.unwrap().borrow().busy
            });
            let on_server = link
                .client
                .address_books(&account_id)
                .unwrap()
                .into_iter()
                .find(|b| b.id.as_ref() == Some(&book))
                .unwrap()
                .is_subscribed;
            assert_eq!(on_server, Some(false), "the write did not reach the server");
            // SAFETY: the page is live.
            let status = unsafe { state(page) }.unwrap().borrow().status;
            // SAFETY: the bar is live.
            let text = unsafe {
                CStr::from_ptr(gtk_label_get_text(status.label().cast()))
                    .to_string_lossy()
                    .into_owned()
            };
            assert_eq!(
                rows(page),
                vec![("Address Book: Team".to_owned(), false, true)],
                "the box went back to a value that the server no longer has; status: {text}"
            );
            assert!(
                !text.starts_with("The subscription could not be changed:"),
                "{text}"
            );
            // SAFETY: the reference of `new_page`.
            unsafe { g_object_unref(page) };
        });
    }

    #[test]
    fn a_failed_write_puts_the_box_back_and_shows_the_error() {
        crate::gtk_test_main::run(|| {
            // SAFETY: NULL argc/argv is allowed.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipping: no display");
                return;
            }
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let book = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                account.seed_address_book("Team", false)
            };
            let link = link_to(&server);
            let loaded = io::load(&link).unwrap();
            let page = new_page();
            // SAFETY: the page is live, on this test's main loop.
            unsafe {
                page_load::apply_outcome::<SubscriptionsPage>(
                    page,
                    LoadOutcome::Loaded((Arc::clone(&link), loaded)),
                    &None,
                );
            }
            // The book goes away on the server before the write.
            link.client
                .address_book_destroy(&account_id, &book)
                .unwrap();

            // SAFETY: the page and its box are live.
            unsafe {
                let list = state(page).unwrap().borrow().list;
                widget::set_bool(check_boxes(list)[0].cast(), false);
            }
            pump_until(|| {
                // SAFETY: the page is live.
                !unsafe { state(page) }.unwrap().borrow().busy
            });
            assert_eq!(
                rows(page),
                vec![("Address Book: Team".to_owned(), true, true)]
            );
            // SAFETY: the page is live.
            let status = unsafe { state(page) }.unwrap().borrow().status;
            // SAFETY: the bar is live.
            let text = unsafe {
                CStr::from_ptr(gtk_label_get_text(status.label().cast()))
                    .to_string_lossy()
                    .into_owned()
            };
            assert!(
                text.starts_with("The subscription could not be changed:"),
                "{text}"
            );
            // SAFETY: the reference of `new_page`.
            unsafe { g_object_unref(page) };
        });
    }
}
