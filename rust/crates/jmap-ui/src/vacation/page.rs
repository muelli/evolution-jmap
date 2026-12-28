// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapVacationPage`: a `GtkScrolledWindow` subclass that implements
//! `EMailConfigPage`. The interface requires `GtkScrolledWindow` as parent.
//!
//! This is the first widget subclass in this workspace. It is intentionally
//! as small as possible:
//!
//! - The parent sizes come from the running type system
//!   ([`TypeSizes::of_parent`]).
//! - The subclass adds no inline fields.
//! - All of its state is in one qdata box (`UiState`).
//!
//! Thus this file has no struct layout that a GTK release can contradict.
//!
//! Lifecycle: [`create`] makes an instance of the registered type.
//! `instance_init` has already built the widgets (they need no
//! configuration). Then `create` starts the asynchronous load (connect, get
//! the `VacationResponse`) through [`crate::dispatch::spawn_for`].
//! `page_load::apply_outcome` fills the widgets, or shows the problem in the
//! status label.
//!
//! Save follows the `EMailConfigPage` contract. The OK button of the account
//! editor calls the asynchronous `submit` of the interface. Here, `submit`
//! reads the widgets on the main thread and refuses a date range that is not
//! valid immediately. Then it runs the blocking `VacationResponse/set` on a
//! `GTask` worker thread.
//!
//! If the widgets are equal to the loaded values, the page submits nothing.
//! Evolution submits each page on each save, and a page without changes must
//! not write.

use std::cell::RefCell;
use std::ffi::{CStr, c_int};
#[cfg(test)]
use std::ptr;
use std::sync::{Arc, Mutex};

use eds_sys::ESource;
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GTK_ORIENTATION_VERTICAL, GtkTextBuffer, GtkWidget,
    e_date_edit_get_date, e_date_edit_get_entry, e_date_edit_new,
    e_date_edit_set_allow_no_date_set, e_date_edit_set_date, e_date_edit_set_show_time,
    e_date_edit_set_time, e_mail_config_page_get_type, gtk_box_new, gtk_box_pack_start,
    gtk_check_button_new_with_mnemonic, gtk_combo_box_get_type, gtk_container_add,
    gtk_container_get_children, gtk_entry_new, gtk_grid_attach, gtk_grid_new,
    gtk_grid_set_column_spacing, gtk_grid_set_row_spacing, gtk_label_get_text,
    gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget, gtk_label_set_xalign,
    gtk_scrolled_window_get_type, gtk_text_view_get_buffer, gtk_text_view_new,
    gtk_text_view_set_accepts_tab, gtk_widget_hide, gtk_widget_set_hexpand,
    gtk_widget_set_sensitive, gtk_widget_set_vexpand, gtk_widget_show_all,
};
use gio_sys::{
    GAsyncReadyCallback, GAsyncResult, GCancellable, GTask, g_io_error_quark, g_task_get_task_data,
    g_task_new, g_task_propagate_boolean, g_task_return_boolean, g_task_return_error,
    g_task_run_in_thread, g_task_set_task_data,
};
use glib_sys::{GError, GFALSE, GTRUE, GType, g_error_new_literal, gboolean, gpointer};
#[cfg(test)]
use gobject_sys::g_object_ref;
use gobject_sys::{
    GObject, GObjectClass, GTypeInstance, g_object_unref, g_signal_connect_data,
    g_type_check_instance_is_a,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_proto::State;

#[cfg(test)]
use crate::link::LoadOutcome;
use crate::link::{self, AccountLink, SendSource};
use crate::page_load::{self, LoadWait, LoadedPage, ShellChange};
use crate::status_bar::{StatusBar, StatusKind};
use crate::vacation::form::VacationForm;
use crate::vacation::io;
use crate::vacation::settings::{self, VacationSettings};
use crate::widget::{self, get_bool, get_text, set_bool, set_text};

const NAME: &CStr = c"JmapVacationPage";
const STATE: ObjectData<RefCell<UiState>> = ObjectData::new(c"jmap-vacation-page-state");

/// GTK's own `wrap-mode` value with the same meaning as
/// [`crate::widget::PANGO_WRAP_WORD_CHAR`], for the message text view
/// (`gtkenums.h`: NONE = 0, CHAR = 1, WORD = 2, WORD_CHAR = 3; a different
/// enum from Pango's, with different values).
const GTK_WRAP_WORD_CHAR: c_int = 3;
/// `GtkScrolledWindow`'s `hscrollbar-policy` value that keeps the page from
/// ever scrolling sideways; a wrapped label or message line gives up height
/// instead (`gtkscrolledwindow.h`: ALWAYS = 0, AUTOMATIC = 1, NEVER = 2).
const GTK_POLICY_NEVER: c_int = 2;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr = N_(c"This account’s server does not offer a vacation autoresponder.");
const OFFLINE: &CStr =
    N_(c"You are offline. The autoresponder cannot be read or changed until you reconnect.");
// TRANSLATORS: %1$s is the reason the mail server gave.
const LOAD_FAILED: &CStr = N_(c"The autoresponder could not be read: %1$s");

/// All page state, in a box as qdata. It holds the widget pointers (main
/// thread only) and the account link from the load. The `Arc` shares the
/// link with the `GTask` submit threads.
pub(crate) struct UiState {
    /// The account source, for a later load and for the settings of a save.
    load: LoadWait,
    link: Option<Arc<AccountLink>>,
    baseline: Option<VacationForm>,
    /// The `state` of the load's `VacationResponse/get`, sent as `ifInState`
    /// on save so that it does not overwrite a change of another program.
    state: Option<State>,
    enabled: *mut GtkWidget,
    from_date: *mut GtkWidget,
    to_date: *mut GtkWidget,
    subject: *mut GtkWidget,
    buffer: *mut GtkTextBuffer,
    status: StatusBar,
    grid: *mut GtkWidget,
    /// Item 180(c)'s "went offline while the page was open" half: true once
    /// [`page_load::apply_offline_change`] has made this page read-only. A
    /// page whose initial load never finished (`link` is still `None`) never
    /// sets this: it already shows its own offline message.
    offline: bool,
}

/// The qdata of the page, while the page is alive.
///
/// # Safety
///
/// `page` must be a live `JmapVacationPage`. The reference must not live
/// longer than the page (callers use it in one main-loop callback).
unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
    // SAFETY: per the contract. instance_init sets the data one time.
    unsafe { STATE.get(page) }
}

pub struct VacationPage;

// SAFETY: the parent is GtkScrolledWindow. type_sizes() gets its sizes from
// the running type system. The subclass adds no inline fields (the state is
// qdata). GTypeInstance and GObjectClass are prefixes of all GObject-derived
// structs, so the casts in the trampolines stay in bounds.
unsafe impl ObjectSubclass for VacationPage {
    const NAME: &'static CStr = NAME;
    type Instance = GTypeInstance;
    type Class = GObjectClass;

    fn parent_type() -> GType {
        // `EMailConfigPage` requires GtkScrolledWindow. Evolution 3.52 refuses
        // the interface on other parents. Tests with GtkBox and GtkBin gave a
        // CRITICAL that names the first missing ancestor.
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

// SAFETY: `EMailConfigPageInterface` is the bindgen binding of the interface
// struct of `e_mail_config_page_get_type`. Bindgen generated it from the same
// 3.52 headers. It starts with `GTypeInterface`.
unsafe impl InterfaceImpl for PageInterface {
    type Vtable = EMailConfigPageInterface;

    fn gtype() -> GType {
        // SAFETY: no arguments, and the type initializes itself.
        unsafe { e_mail_config_page_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: this is the page copy of the vtable. It contains the
        // interface defaults, so check_complete and commit_changes keep the
        // upstream defaults. No other code uses it yet.
        let vtable = unsafe { &mut *vtable };
        vtable.title = translate_static(N_(c"Vacation Responder"));
        // The page sorts after identity (100), receiving (200), sending (400)
        // and defaults (500). Composing also uses 550; security (600) is after.
        vtable.sort_order = 550;
        vtable.submit = Some(submit);
        vtable.submit_finish = Some(submit_finish);
    }
}

/// Puts a `GtkLabel` and its input on row `row` of `grid`.
///
/// # Safety
///
/// `grid` must be a live grid and `input` must be a live widget. Use both on
/// the main thread.
unsafe fn attach_row(grid: *mut GtkWidget, row: c_int, label: &CStr, input: *mut GtkWidget) {
    // SAFETY: forwarded; `input` is also the right mnemonic target here.
    unsafe { attach_row_targeted(grid, row, label, input, input) }
}

/// Like [`attach_row`], but points the label's mnemonic relation at
/// `mnemonic_target` instead of `input`.
///
/// An `EDateEdit` is not itself the accessible object a screen reader lands
/// keyboard focus on; its internal `GtkEntry` is. A mnemonic relation set on
/// the `EDateEdit` container leaves that entry with no accessible name at
/// all, even though the visible label and the Alt-key shortcut both work.
///
/// `mnemonic_target` also gets the caption as its own accessible name,
/// not just the mnemonic relation: a live AT-SPI walk of the page before
/// its first load found the relation alone does not resolve to a name for
/// an `EDateEdit`'s nested entry there, even though the relation itself
/// already targets the right widget.
///
/// # Safety
///
/// `grid` must be a live grid; `input` and `mnemonic_target` must be live
/// widgets. Use all three on the main thread.
unsafe fn attach_row_targeted(
    grid: *mut GtkWidget,
    row: c_int,
    label: &CStr,
    input: *mut GtkWidget,
    mnemonic_target: *mut GtkWidget,
) {
    let text = translate(label);
    let text = cstring_lossy(&text);
    // SAFETY: the label is new; the grid, input and mnemonic target are live,
    // per the contract.
    unsafe {
        let label = gtk_label_new_with_mnemonic(text.as_ptr());
        let caption = read_string(gtk_label_get_text(label.cast())).unwrap_or_default();
        widget::set_accessible_name(mnemonic_target.cast(), &caption);
        gtk_label_set_xalign(label.cast(), 1.0);
        gtk_label_set_mnemonic_widget(label.cast(), mnemonic_target);
        gtk_grid_attach(grid.cast(), label, 0, row, 1, 1);
        gtk_widget_set_hexpand(input, GTRUE);
        gtk_grid_attach(grid.cast(), input, 1, row, 1, 1);
    }
}

/// Builds the only child of the page (a vertical box with the widgets) and
/// stores the [`UiState`]. The check button and the grid start insensitive.
/// The load makes them sensitive.
///
/// # Safety
///
/// `page` must be a freshly initialised `JmapVacationPage` instance.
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
    // SAFETY: the instance is a GtkScrolledWindow that the parent initialized,
    // as the container cast requires. GTK3 adds a viewport around the box.
    // Each widget below is new, and its container owns it.
    unsafe {
        // A long auto-reply message must not push the page into scrolling
        // sideways; it wraps or grows the page's height instead.
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = StatusBar::build(content.cast());
        status.set(&translate(CONTACTING), StatusKind::Info);

        let enabled = gtk_check_button_new_with_mnemonic({
            static LABEL: &CStr = N_(c"Send _automatic replies");
            translate_static(LABEL)
        });
        gtk_widget_set_sensitive(enabled, GFALSE);
        gtk_box_pack_start(content.cast(), enabled, GFALSE, GFALSE, 6);

        let grid = gtk_grid_new();
        gtk_grid_set_row_spacing(grid.cast(), 6);
        gtk_grid_set_column_spacing(grid.cast(), 12);
        gtk_widget_set_sensitive(grid, GFALSE);
        gtk_box_pack_start(content.cast(), grid, GTRUE, GTRUE, 0);

        // The Evolution date field, not a GtkEntry. It has a calendar popup
        // and a "no date set" state. That state agrees with the nullable
        // `fromDate`/`toDate` of RFC 8621 §8. The page shows days only, no
        // time.
        let from_date = new_date_field();
        attach_row_targeted(
            grid,
            0,
            N_(c"_First day:"),
            from_date,
            e_date_edit_get_entry(from_date.cast()).cast(),
        );
        let to_date = new_date_field();
        attach_row_targeted(
            grid,
            1,
            N_(c"_Last day:"),
            to_date,
            e_date_edit_get_entry(to_date.cast()).cast(),
        );
        let subject = gtk_entry_new();
        attach_row(grid, 2, N_(c"_Subject:"), subject);
        let body = gtk_text_view_new();
        gtk_widget_set_vexpand(body, GTRUE);
        // Keyboard (item 174(b)): a plain Tab must move focus to the next
        // field, not insert a tab character into the message.
        gtk_text_view_set_accepts_tab(body.cast(), GFALSE);
        widget::set_enum_named(body.cast(), c"wrap-mode", GTK_WRAP_WORD_CHAR);
        attach_row(grid, 3, N_(c"_Message:"), body);
        let buffer = gtk_text_view_get_buffer(body.cast());

        gtk_widget_show_all(page.cast());
        // See `hide_time_combo`: `show_all` just re-showed both fields'
        // time combos, and the `show-time` property is already off, so
        // setting it again here would not hide them again.
        hide_time_combo(from_date);
        hide_time_combo(to_date);

        // After a successful load, the check button controls the grid.
        g_signal_connect_data(
            enabled.cast(),
            c"toggled".as_ptr(),
            gcallback(on_toggled as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );

        page_load::connect_shell::<VacationPage>(page, shell);

        let ui = RefCell::new(UiState {
            load: LoadWait::default(),
            link: None,
            baseline: None,
            state: None,
            enabled,
            from_date,
            to_date,
            subject,
            buffer,
            status,
            grid,
            offline: false,
        });
        STATE.set(page, ui);
    }
}

/// The `toggled` handler of the check button. The grid is editable only
/// while automatic replies are on and the page is live.
///
/// # Safety
///
/// The GLib signal system calls this function. `page` is the data pointer
/// of the connection: the page of the button. The page is alive, because its
/// child emitted the signal.
unsafe extern "C" fn on_toggled(_button: *mut GObject, page: gpointer) {
    guard("JmapVacationPage::toggled", (), || {
        // SAFETY: the page is live, per the contract of this function.
        let Some(ui) = (unsafe { state(page.cast()) }) else {
            return;
        };
        let ui = ui.borrow();
        let live = ui.link.as_ref().is_some_and(|link| link.features.vacation);
        // SAFETY: the grid and the check button are live children of the page.
        unsafe {
            let on = live && get_bool(ui.enabled.cast());
            gtk_widget_set_sensitive(ui.grid, if on { GTRUE } else { GFALSE });
        }
    });
}

/// Makes the registered page for the account of `connect_source` and starts
/// its load. Returns NULL if the type or the instance is missing.
///
/// # Safety
///
/// `connect_source` must be a valid `ESource`. Call on the main loop. The
/// page keeps a reference to the source.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: the contract of this function.
    unsafe { page_load::create::<VacationPage>(connect_source) }
}

impl LoadedPage for VacationPage {
    type State = UiState;
    type Loaded = (Arc<AccountLink>, VacationForm, State);
    type Context = ();

    const NAME: &'static CStr = NAME;
    const LOG_NAME: &'static str = "vacation";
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
        let loaded = io::load(&link)?;
        let form = VacationForm::from_response(&loaded.response);
        Ok((Arc::new(link), form, loaded.state))
    }

    unsafe fn fill(
        _page: *mut GObject,
        cell: &RefCell<UiState>,
        (link, form, load_state): Self::Loaded,
        _context: &(),
    ) -> bool {
        if !link.features.vacation {
            return false;
        }
        // Copy the widget pointers in a short borrow, and release it before a
        // widget call. `set_bool` on `enabled` emits `"toggled"`
        // synchronously when the value changes (an enabled responder does
        // this). Then `on_toggled` borrows this `RefCell` again. A
        // `borrow_mut` held across that call causes a panic ("already
        // mutably borrowed").
        let (enabled, from_date, to_date, subject, buffer, status, grid) = {
            let ui = cell.borrow();
            (
                ui.enabled,
                ui.from_date,
                ui.to_date,
                ui.subject,
                ui.buffer,
                ui.status,
                ui.grid,
            )
        };
        // SAFETY: these are live children of the page. No mutable borrow of
        // `cell` is held during these calls.
        let baseline = unsafe {
            set_bool(enabled.cast(), form.enabled);
            set_date(from_date, &form.from_date);
            set_date(to_date, &form.to_date);
            set_text(subject.cast(), &form.subject);
            set_text(buffer.cast(), &form.body);
            status.set("", StatusKind::Info);
            gtk_widget_set_sensitive(enabled, GTRUE);
            gtk_widget_set_sensitive(grid, if form.enabled { GTRUE } else { GFALSE });
            // A widget can change the text that it gets, for example cut it at a NUL.
            snapshot(&cell.borrow())
        };
        let mut ui = cell.borrow_mut();
        ui.baseline = Some(baseline);
        ui.link = Some(link);
        ui.state = Some(load_state);
        true
    }

    unsafe fn show_offline(_page: *mut GObject, cell: &RefCell<UiState>, offline: bool) {
        let (enabled, grid, status) = {
            let ui = cell.borrow();
            (ui.enabled, ui.grid, ui.status)
        };
        // SAFETY: these are live children of the page. No borrow of `cell` is
        // held during these calls.
        unsafe {
            if offline {
                gtk_widget_set_sensitive(enabled, GFALSE);
                gtk_widget_set_sensitive(grid, GFALSE);
                status.set(&translate(OFFLINE), StatusKind::Warning);
            } else {
                gtk_widget_set_sensitive(enabled, GTRUE);
                let on = get_bool(enabled.cast());
                gtk_widget_set_sensitive(grid, if on { GTRUE } else { GFALSE });
                status.set("", StatusKind::Info);
            }
        }
    }
}

#[cfg(test)]
unsafe fn start_load(page: *mut GObject) {
    // SAFETY: the contract of `page_load::start_load`.
    unsafe { page_load::start_load::<VacationPage>(page) }
}

#[cfg(test)]
unsafe fn apply_outcome(
    page: *mut GObject,
    outcome: LoadOutcome<(Arc<AccountLink>, VacationForm, State)>,
) {
    // SAFETY: the contract of `page_load::apply_outcome`.
    unsafe { page_load::apply_outcome::<VacationPage>(page, outcome, &()) }
}

#[cfg(test)]
unsafe fn apply_offline_change(page: *mut GObject, offline: bool) {
    // SAFETY: the contract of `page_load::apply_offline_change`.
    unsafe { page_load::apply_offline_change::<VacationPage>(page, offline) }
}

/// The data that one submit writes, for the `GTask` thread. The link keeps
/// the client alive. The patch is already validated.
struct SubmitJob {
    link: Arc<AccountLink>,
    edit: io::Edit,
    /// The form that `edit` leads to.
    form: VacationForm,
    source: Option<SendSource>,
    /// The result of a good save, for [`submit_finish`].
    saved: Mutex<Option<io::Saved>>,
    /// The page. Its dispose clears this reference, and frees its widgets.
    page: WeakBackend,
    /// Sends `source` to the registry after the save changed its remembered
    /// script. The editor commits its sources before the submit of a page.
    write_source: fn(&SendSource) -> Result<(), String>,
}

unsafe extern "C" fn drop_job(data: gpointer) {
    // SAFETY: this frees the box that `submit` leaked. The task calls this one
    // time, when it drops its task data.
    drop(unsafe { Box::from_raw(data.cast::<SubmitJob>()) });
}

/// The blocking part, on the worker thread of the task.
unsafe extern "C" fn submit_thread(
    task: *mut GTask,
    _source_object: *mut GObject,
    task_data: gpointer,
    _cancellable: *mut GCancellable,
) {
    // A panic gives an error too. A task with no value tells the editor that
    // the save worked.
    let outcome = guard("JmapVacationPage::submit_thread", None, || {
        // SAFETY: `submit` attached the job. This is a borrow; the task frees it.
        let job = unsafe { &*task_data.cast::<SubmitJob>() };
        // SAFETY: the job keeps a reference to the source.
        let on_source = job
            .source
            .as_ref()
            .map(|s| unsafe { settings::SourceSettings::new(s.as_ptr()) });
        let in_memory = settings::InMemorySettings::new();
        let settings: &dyn VacationSettings = match &on_source {
            Some(on_source) => on_source,
            None => &in_memory,
        };
        let saved = io::save_with_settings(&job.link, &job.edit, settings);
        // The editor committed the source before this submit. Send the
        // remembered script to the registry, also after a failed save.
        if let (Some(source), Some(on_source)) = (&job.source, &on_source)
            && let Err(reason) = on_source.write_stored(source, job.write_source)
        {
            tracing::warn!(%reason, "the remembered filter script did not get to the registry");
        }
        Some(saved.map(|saved| {
            if let Ok(mut slot) = job.saved.lock() {
                *slot = Some(saved);
            }
        }))
    })
    .unwrap_or_else(|| Err(crate::dispatch::worker_panicked_message()));
    // SAFETY: `task` is the live task of this thread function, with no value yet.
    unsafe {
        match outcome {
            Ok(()) => g_task_return_boolean(task, GTRUE),
            Err(message) => {
                let text = cstring_lossy(&message);
                // The task gets the ownership of the new error.
                g_task_return_error(
                    task,
                    g_error_new_literal(g_io_error_quark(), 0, text.as_ptr()),
                );
            }
        }
    }
}

/// `EMailConfigPage.submit`: the save button of the account editor.
///
/// # Safety
///
/// The interface vtable calls this with a live page. `cancellable` is NULL
/// or valid. `callback` and `user_data` are the usual GIO pair.
unsafe extern "C" fn submit(
    page: *mut EMailConfigPage,
    cancellable: *mut GCancellable,
    callback: GAsyncReadyCallback,
    user_data: gpointer,
) {
    guard("JmapVacationPage::submit", (), || {
        // SAFETY: the page is live, per the vfunc contract. This function
        // releases the task after hand-off (GTask stays alive until it returns).
        let task = unsafe { g_task_new(page.cast(), cancellable, callback, user_data) };

        // A panic in the read of the form gives an error too. A task with no
        // value never calls back, and the editor waits.
        let panicked = Err(crate::dispatch::worker_panicked_message());
        let job = guard("JmapVacationPage::submit form", panicked, || {
            // SAFETY: the page is live, per the vfunc contract. The reference ends in this statement.
            let job = unsafe { state(page.cast()) }.and_then(|ui| {
                let ui = ui.borrow();
                let link = ui.link.clone()?;
                if !link.features.vacation {
                    return None;
                }
                // SAFETY: live children of the page, read on the main thread.
                let form = unsafe { snapshot(&ui) };
                let baseline = ui.baseline.clone()?;
                if baseline == form {
                    return None; // no changes: nothing to write
                }
                let source = ui.load.source();
                Some((link, form, baseline, ui.state.clone(), source, ui.offline))
            });
            Ok(
                job.map(|(link, form, baseline, if_in_state, source, offline)| {
                    let patch = if offline {
                        Err(translate(OFFLINE))
                    } else {
                        form.patch_from(&baseline).map_err(translate)
                    };
                    let edit = patch.map(|patch| io::Edit {
                        patch,
                        baseline,
                        if_in_state,
                    });
                    (link, edit, form, source)
                }),
            )
        });

        match job {
            Ok(None) => {
                // SAFETY: completes the new task and releases the local reference.
                unsafe {
                    g_task_return_boolean(task, GTRUE);
                    g_object_unref(task.cast());
                }
            }
            Err(message) | Ok(Some((_, Err(message), _, _))) => {
                let text = cstring_lossy(&message);
                // SAFETY: as above. The task gets the ownership of the error.
                unsafe {
                    let error = g_error_new_literal(g_io_error_quark(), 0, text.as_ptr());
                    g_task_return_error(task, error);
                    g_object_unref(task.cast());
                }
            }
            Ok(Some((link, Ok(edit), form, source))) => {
                let job = Box::new(SubmitJob {
                    link,
                    edit,
                    form,
                    source,
                    saved: Mutex::new(None),
                    // SAFETY: the page is live during its own vfunc.
                    page: unsafe { WeakBackend::new(page.cast()) },
                    write_source: settings::write_to_registry,
                });
                // SAFETY: the task is live and gets the ownership of the
                // data (drop_job). run_in_thread keeps its own reference,
                // so this releases the local reference.
                unsafe {
                    g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
                    g_task_run_in_thread(task, Some(submit_thread));
                    g_object_unref(task.cast());
                }
            }
        }
    });
}

/// `EMailConfigPage.submit_finish`.
///
/// # Safety
///
/// The interface vtable calls this. `result` is the `GTask` that [`submit`]
/// made for this page. `error` is NULL or writable.
unsafe extern "C" fn submit_finish(
    page: *mut EMailConfigPage,
    result: *mut GAsyncResult,
    error: *mut *mut GError,
) -> gboolean {
    guard("JmapVacationPage::submit_finish", GFALSE, || {
        let task = result.cast::<GTask>();
        // SAFETY: `result` is the task that `submit` made, per the vfunc contract.
        let task_data = unsafe { g_task_get_task_data(task) };
        // SAFETY: `submit` attached the job, and the task owns it.
        let job = (!task_data.is_null()).then(|| unsafe { &*task_data.cast::<SubmitJob>() });
        // The user can close the editor during the save. Then the label is freed.
        let saved = job
            .filter(|job| job.page.with_strong(|_| ()).is_some())
            .and_then(|job| Some((job.saved.lock().ok()?.take()?, &job.form)));
        // SAFETY: the task holds a reference to the page, so the page is live.
        if let (Some((saved, form)), Some(cell)) = (saved, unsafe { state(page.cast()) }) {
            {
                // A different page can fail, and then the user can click OK again.
                let mut ui = cell.borrow_mut();
                ui.baseline = Some(form.clone());
                if saved.state.is_some() {
                    ui.state = saved.state;
                }
            }
            if let io::SaveOutcome::ScriptGoneNotice(notice)
            | io::SaveOutcome::ScriptOffNotice(notice) = saved.outcome
            {
                // SAFETY: dispose did not run, so the bar is live.
                unsafe { cell.borrow().status.set(&notice, StatusKind::Info) };
            }
        }
        // SAFETY: `result` is the task from submit. The GIO contract gives
        // finish the same result that the callback received.
        unsafe { g_task_propagate_boolean(task, error) }
    })
}

/// Reads the widget values on the main thread.
///
/// # Safety
///
/// The widgets of the `UiState` must be alive (they are alive while the page
/// is alive).
unsafe fn snapshot(ui: &UiState) -> VacationForm {
    // SAFETY: the widgets are live, per the contract.
    unsafe {
        VacationForm {
            enabled: get_bool(ui.enabled.cast()),
            from_date: get_date(ui.from_date),
            to_date: get_date(ui.to_date),
            subject: get_text(ui.subject.cast()),
            body: get_text(ui.buffer.cast()),
        }
    }
}

/// Hides `field`'s time combo, bypassing `e_date_edit_set_show_time`.
///
/// A later `gtk_widget_show_all` on an ancestor (`build_widgets`'s own, on
/// the whole page) re-shows every descendant it did not itself hide,
/// including this combo: `show-time` turning it off only calls
/// `gtk_widget_hide` once, on the value's first change, from `GtkWidget`'s
/// default-visible state to hidden. Calling the setter again after
/// `show_all` with the same value it already holds is a no-op: the
/// property's own change guard skips the call that would hide it again.
/// Walking to the combo directly and hiding it is unconditional.
///
/// # Safety
///
/// `field` must be a live `EDateEdit` widget, on the main thread.
unsafe fn hide_time_combo(field: *mut GtkWidget) {
    // SAFETY: per the contract. The list is freed right after, never past
    // this call.
    unsafe {
        let children = gtk_container_get_children(field.cast());
        let mut node = children;
        while !node.is_null() {
            let child = (*node).data as *mut GtkWidget;
            if g_type_check_instance_is_a(child.cast::<GTypeInstance>(), gtk_combo_box_get_type())
                != GFALSE
            {
                gtk_widget_hide(child);
            }
            node = (*node).next;
        }
        glib_sys::g_list_free(children);
    }
}

/// A date-only [`EDateEdit`] that can have no date. This agrees with the
/// nullable date bounds of RFC 8621 §8.
///
/// # Safety
///
/// Use on the main thread only. The new widget is floating, and a container
/// must sink it.
unsafe fn new_date_field() -> *mut GtkWidget {
    // SAFETY: the widget is new, and both setters receive it.
    unsafe {
        let field = e_date_edit_new();
        e_date_edit_set_show_time(field.cast(), GFALSE);
        e_date_edit_set_allow_no_date_set(field.cast(), GTRUE);
        field
    }
}

/// The value of a date field in the [`VacationForm`] format: `YYYY-MM-DD`,
/// or empty for "no date set".
///
/// # Safety
///
/// `field` must be a live `EDateEdit`, on the main thread.
unsafe fn get_date(field: *mut GtkWidget) -> String {
    let (mut year, mut month, mut day) = (0, 0, 0);
    // SAFETY: the field is live, per the contract. The three out-parameters
    // are writable. FALSE means "no date set", which becomes the empty string.
    let is_set =
        unsafe { e_date_edit_get_date(field.cast(), &mut year, &mut month, &mut day) } != GFALSE;
    if is_set {
        format!("{year:04}-{month:02}-{day:02}")
    } else {
        String::new()
    }
}

/// The inverse of `get_date`. An empty or unparseable string clears the field.
///
/// # Safety
///
/// `field` must be a live `EDateEdit`, on the main thread.
unsafe fn set_date(field: *mut GtkWidget, value: &str) {
    let parsed = {
        let mut parts = value.split('-');
        let year = parts.next().and_then(|p| p.parse::<c_int>().ok());
        let month = parts.next().and_then(|p| p.parse::<c_int>().ok());
        let day = parts.next().and_then(|p| p.parse::<c_int>().ok());
        match (year, month, day, parts.next()) {
            (Some(year), Some(month), Some(day), None) => Some((year, month, day)),
            _ => None,
        }
    };
    // SAFETY: the field is live, per the contract. This class uses
    // `set_time(-1)` for "no date set". There is no `_set_date_to_none`.
    unsafe {
        match parsed {
            Some((year, month, day)) => e_date_edit_set_date(field.cast(), year, month, day),
            None => e_date_edit_set_time(field.cast(), -1),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::{c_char, c_void};

    use evo_sys::{gtk_label_get_mnemonic_widget, gtk_widget_destroy};
    use gobject_sys::g_object_get;
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::Id;

    use super::*;
    use crate::gtk_test_main::pump_until;
    use crate::link::ShellOffline;
    use crate::session_cache::AccountFeatures;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> glib_sys::gboolean;
        fn gtk_scrolled_window_new(
            hadjustment: *mut c_void,
            vadjustment: *mut c_void,
        ) -> *mut GtkWidget;
        /// The message row's column (`attach_row`'s `input`), row 3.
        fn gtk_grid_get_child_at(grid: *mut GtkWidget, left: c_int, top: c_int) -> *mut GtkWidget;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> glib_sys::gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> glib_sys::gboolean;
    }

    /// Layout (item 174 (a)): the message body must not force the page to
    /// scroll sideways. `GTK_WRAP_NONE` (the GtkTextView default) never
    /// wraps, so an unbroken long line in the auto-reply message would
    /// otherwise widen the page past the window. Needs a display; skips
    /// without one.
    #[test]
    fn the_message_body_wraps_instead_of_scrolling_sideways() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain `GtkScrolledWindow` stands in for the registered
            // `JmapVacationPage` instance; `build_widgets` only uses it as a
            // `GtkContainer` (`gtk_container_add`) and a qdata target, both of
            // which any `GObject` instance supports.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let grid = state(page.cast()).unwrap().borrow().grid;
                let body = gtk_grid_get_child_at(grid, 1, 3);
                let mut wrap_mode: c_int = -1;
                g_object_get(
                    body.cast(),
                    c"wrap-mode".as_ptr(),
                    &mut wrap_mode as *mut c_int,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    wrap_mode, GTK_WRAP_WORD_CHAR,
                    "the message body does not break an overlong word"
                );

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

                gtk_widget_destroy(page);
            }
        });
    }

    /// Keyboard (item 174 (b)): a plain Tab in the message body must move
    /// focus to the next field, not insert a tab character. GTK's own
    /// `GtkTextView` default (`accepts-tab: TRUE`) traps keyboard-only
    /// users, who would need the undiscoverable Ctrl+Tab to escape. Needs
    /// a display; skips without one.
    #[test]
    fn the_message_body_lets_tab_move_focus() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see `the_message_body_wraps_instead_of_scrolling_sideways`.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let grid = state(page.cast()).unwrap().borrow().grid;
                let body = gtk_grid_get_child_at(grid, 1, 3);
                let mut accepts_tab: gboolean = GTRUE;
                g_object_get(
                    body.cast(),
                    c"accepts-tab".as_ptr(),
                    &mut accepts_tab as *mut gboolean,
                    ptr::null::<c_char>(),
                );
                assert_eq!(
                    accepts_tab, GFALSE,
                    "Tab in the message body inserts a tab character instead of moving focus"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// Accessibility (item 174 (d)): the "First day" and "Last day" labels'
    /// mnemonic relation must target each `EDateEdit` field's internal
    /// `GtkEntry`, the widget AT-SPI actually reports as focusable, not the
    /// `EDateEdit` container. The container is not itself a screen reader's
    /// landing point, so a relation aimed at it leaves the entry unnamed.
    /// Needs a display; skips without one.
    #[test]
    fn the_date_field_labels_target_the_entry_not_the_container() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the test above; the same stand-in instance works here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let grid = state(page.cast()).unwrap().borrow().grid;
                for (row, name) in [(0, "First day"), (1, "Last day")] {
                    let label = gtk_grid_get_child_at(grid, 0, row);
                    let field = gtk_grid_get_child_at(grid, 1, row);
                    let target = gtk_label_get_mnemonic_widget(label.cast());
                    let entry = e_date_edit_get_entry(field.cast()).cast();
                    assert_eq!(
                        target, entry,
                        "the {name} label's mnemonic relation targets the EDateEdit \
                     container instead of its entry"
                    );
                }

                gtk_widget_destroy(page);
            }
        });
    }

    /// Accessibility (item 174, read-only offline state): the date field's
    /// own accessible name must not depend only on the mnemonic relation.
    /// A live AT-SPI walk of the page before its first load (the state it
    /// stays in while offline) found the relation does not resolve to a
    /// name there, even though `gtk_label_get_mnemonic_widget` already
    /// targets the right entry; a direct name is a name either way. Needs
    /// a display; skips without one.
    #[test]
    fn the_date_field_entries_have_their_own_accessible_name() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the test above; the same stand-in instance works here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let grid = state(page.cast()).unwrap().borrow().grid;
                for (row, name) in [(0, "First day:"), (1, "Last day:")] {
                    let field = gtk_grid_get_child_at(grid, 1, row);
                    let entry = e_date_edit_get_entry(field.cast()).cast();
                    assert_eq!(
                        widget::get_accessible_name(entry),
                        name,
                        "the {name} entry has no accessible name of its own"
                    );
                }

                gtk_widget_destroy(page);
            }
        });
    }

    /// Layout (item 174, read-only offline state): the date fields must
    /// stay date-only, as the module comment on their construction already
    /// promises. A live AT-SPI walk of the offline page, then a screenshot,
    /// found a "Time" combo visibly showing next to each date, even though
    /// `new_date_field` already turns `show-time` off: `build_widgets`'s own
    /// later `gtk_widget_show_all` re-shows every descendant `show-time`
    /// hid, because turning it off only calls `gtk_widget_hide`, it does
    /// not mark the combo `no-show-all`. Needs a display; skips without
    /// one.
    #[test]
    fn the_date_fields_stay_date_only_after_the_page_is_shown() {
        crate::gtk_test_main::run(|| {
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the tests above; the same stand-in instance works here.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let grid = state(page.cast()).unwrap().borrow().grid;
                for (row, name) in [(0, "First day"), (1, "Last day")] {
                    let field = gtk_grid_get_child_at(grid, 1, row);
                    let children = gtk_container_get_children(field.cast());
                    let mut node = children;
                    let mut found_combo = false;
                    while !node.is_null() {
                        let child = (*node).data as *mut GtkWidget;
                        if g_type_check_instance_is_a(
                            child.cast::<GTypeInstance>(),
                            gtk_combo_box_get_type(),
                        ) != GFALSE
                        {
                            found_combo = true;
                            assert_eq!(
                                gtk_widget_get_visible(child),
                                GFALSE,
                                "the {name} field's time combo is visible after the page is shown"
                            );
                        }
                        node = (*node).next;
                    }
                    glib_sys::g_list_free(children);
                    assert!(found_combo, "the {name} field has no time combo to check");
                }

                gtk_widget_destroy(page);
            }
        });
    }

    /// Offline (item 176): the page must say so at once instead of showing
    /// the generic transport-error sentence a timed-out connection attempt
    /// would otherwise produce. Needs a display; skips without one.
    #[test]
    fn offline_shows_an_offline_message_not_a_generic_load_failure() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the tests above; the same stand-in instance works here.
            // No network call happens: `LoadOutcome::Offline` is applied directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let _shell = ShellOffline::set(true);
                apply_outcome(page.cast(), LoadOutcome::Offline);

                let status = state(page.cast()).unwrap().borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(OFFLINE),
                    "the status label does not say the account is offline"
                );

                gtk_widget_destroy(page);
            }
        });
    }

    /// A failed load locks the whole page, so its error bar has no close
    /// button: closing it would not free up anything else to use.
    #[test]
    fn a_failed_load_shows_an_error_bar_with_no_close_button() {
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

                apply_outcome(
                    page.cast(),
                    LoadOutcome::Failed("server unreachable".to_owned()),
                );

                let status = state(page.cast()).unwrap().borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert!(
                    text.contains("server unreachable"),
                    "the error did not name the reason: {text}"
                );
                assert_eq!(
                    evo_sys::gtk_info_bar_get_message_type(status.bar().cast()),
                    evo_sys::GTK_MESSAGE_ERROR
                );
                assert_eq!(
                    gtk_widget_get_visible(status.close_button()),
                    GFALSE,
                    "a failed load let the user close its error and use the rest of the page"
                );
                assert_eq!(gtk_widget_get_sensitive(status.close_button()), GFALSE);

                gtk_widget_destroy(page);
            }
        });
    }

    /// `widget`'s `sensitive` property, the same way
    /// `filters::page::get_sensitive` reads it.
    ///
    /// # Safety
    ///
    /// `widget` must be a live `GObject` with a `sensitive` property.
    unsafe fn get_sensitive(widget: *mut GtkWidget) -> bool {
        let mut sensitive: gboolean = GTRUE;
        // SAFETY: as the contract of this function.
        unsafe {
            g_object_get(
                widget.cast(),
                c"sensitive".as_ptr(),
                &mut sensitive as *mut gboolean,
                ptr::null::<c_char>(),
            );
        }
        sensitive == GTRUE
    }

    /// Item 180(c)'s "went offline while the page was open" half: going
    /// offline leaves the check button and the grid insensitive, with the
    /// offline note, and does not touch the message buffer; coming back
    /// online restores both. Needs a display; skips without one.
    #[test]
    fn going_offline_locks_the_page_without_touching_the_buffer() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&server.account_id()).unwrap();
                account
                    .vacation_response
                    .get_mut(&Id::new("singleton"))
                    .unwrap()
                    .is_enabled = true;
            }
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features = AccountFeatures::from_session(&client.session()).unwrap();
            let link = AccountLink::without_refresh(client, features);
            let loaded = io::load(&link).unwrap();
            let form = VacationForm::from_response(&loaded.response);

            // SAFETY: a plain `GtkScrolledWindow` stands in for the registered
            // `JmapVacationPage` instance, as the tests above do.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                apply_outcome(
                    page.cast(),
                    LoadOutcome::Loaded((Arc::new(link), form, loaded.state)),
                );

                let (enabled, grid, status, buffer) = {
                    let ui = state(page.cast()).unwrap().borrow();
                    (ui.enabled, ui.grid, ui.status, ui.buffer)
                };

                assert!(
                    get_sensitive(enabled),
                    "the check button stayed insensitive before going offline"
                );
                assert!(
                    get_sensitive(grid),
                    "the grid stayed insensitive before going offline"
                );
                let text_before = get_text(buffer.cast());

                apply_offline_change(page.cast(), true);

                assert!(
                    !get_sensitive(enabled),
                    "the check button stayed usable after the shell went offline"
                );
                assert!(
                    !get_sensitive(grid),
                    "the grid stayed usable after the shell went offline"
                );
                assert_eq!(
                    get_text(buffer.cast()),
                    text_before,
                    "going offline changed the message buffer"
                );
                let offline_text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    offline_text,
                    translate(OFFLINE),
                    "the status label does not say the shell is offline"
                );

                apply_offline_change(page.cast(), false);

                assert!(
                    get_sensitive(enabled),
                    "the check button stayed insensitive after reconnecting"
                );
                assert!(
                    get_sensitive(grid),
                    "the grid stayed insensitive after reconnecting"
                );
                assert_eq!(
                    get_text(buffer.cast()),
                    text_before,
                    "reconnecting changed the message buffer"
                );
                let online_text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    online_text, "",
                    "the offline note stayed after reconnecting"
                );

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
        // SAFETY: a new stand-in instance, as in the tests above.
        unsafe {
            let page: *mut GObject =
                gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()).cast();
            build_widgets(page);
            state(page).unwrap().borrow_mut().load.set_source(source);
            page
        }
    }

    /// A page that the user opened offline loads when the shell goes online.
    /// Before, it showed the offline note until the user closed the editor.
    #[test]
    fn a_page_opened_offline_loads_when_the_shell_goes_online() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:vacation-cold-offline");
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(true);
                start_load(page);
                let status = cell.borrow().status;
                let text =
                    || read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert!(
                    pump_until(|| text() == translate(OFFLINE)),
                    "no offline note on a page opened offline"
                );

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let status_text = text();
                let sensitive = get_sensitive(cell.borrow().enabled);
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the page did not load after the shell went online");
                assert_eq!(status_text, "", "the offline note stayed after the load");
                assert!(sensitive, "the check button stayed locked after the load");
            }
        });
    }

    /// A load that ends after the shell went offline gives a locked page.
    /// Before, the page was usable and a save gave a network error.
    #[test]
    fn a_load_that_ends_after_the_shell_went_offline_locks_the_page() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:vacation-offline-during-load");
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(false);
                start_load(page);
                // The shell goes offline while the worker runs. The handler
                // finds no link and changes nothing.
                drop(shell);
                let _shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let loaded = pump_until(|| cell.borrow().link.is_some());

                let (enabled, status) = {
                    let ui = cell.borrow();
                    (ui.enabled, ui.status)
                };
                let sensitive = get_sensitive(enabled);
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                gtk_widget_destroy(page.cast());
                assert!(loaded, "the load did not end");
                assert!(!sensitive, "the page is usable while the shell is offline");
                assert_eq!(text, translate(OFFLINE), "no offline note after the load");
            }
        });
    }

    /// A page whose load ended with no link for a different cause (a load
    /// that failed online, or a server that does not offer the feature)
    /// keeps its message when the shell state changes.
    /// Needs a display; skips without one.
    #[test]
    fn a_page_with_no_link_ignores_a_shell_online_change() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: see the tests above; the same stand-in instance works here.
            // No network call happens: `LoadOutcome::Failed` is applied directly.
            unsafe {
                let page = gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut());
                build_widgets(page.cast());

                let cell = state(page.cast()).unwrap();
                let label = cell.borrow().status.label();
                let text = || read_string(gtk_label_get_text(label.cast())).unwrap_or_default();
                let online = ShellOffline::set(false);
                let failed = LoadOutcome::Failed("no route to host".to_owned());
                apply_outcome(page.cast(), failed);
                drop(online);
                let shown = text();
                assert!(shown.contains("no route to host"), "{shown}");

                for offline in [true, false] {
                    let _shell = ShellOffline::set(offline);
                    apply_offline_change(page.cast(), offline);
                    assert!(!cell.borrow().offline, "a page with no link has no lock");
                    assert_eq!(text(), shown, "the message changed: offline = {offline}");
                }

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// A destroyed page that something still holds must not get calls from
    /// the shell, because its children are freed.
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

    /// The change `patch` of an empty form.
    fn edit(patch: serde_json::Value) -> io::Edit {
        io::Edit {
            patch,
            baseline: VacationForm::default(),
            if_in_state: None,
        }
    }

    /// The job of a save with a notice, as `submit_thread` leaves it.
    ///
    /// # Safety
    ///
    /// `page` must be a live GObject.
    unsafe fn job_with_notice(
        page: *mut GObject,
        link: Arc<AccountLink>,
        notice: &str,
    ) -> SubmitJob {
        SubmitJob {
            link,
            edit: edit(serde_json::Value::Null),
            form: VacationForm::default(),
            source: None,
            saved: Mutex::new(Some(io::Saved {
                outcome: io::SaveOutcome::ScriptOffNotice(notice.to_owned()),
                state: None,
            })),
            // SAFETY: the contract of this function.
            page: unsafe { WeakBackend::new(page) },
            write_source: |_| Ok(()),
        }
    }

    /// Builds a page, finishes a save with a notice and returns the text of
    /// the status label. With `destroy`, the user closes the editor before the
    /// save ends. The test keeps a reference to the label, so it can read it.
    fn status_after_a_notice(destroy: bool) -> String {
        let server = MockServer::builder().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        // SAFETY: GTK stays on this thread. The test owns one reference to the
        // page, one to the label and one to the task, and releases each.
        unsafe {
            let page: *mut GObject =
                gtk_scrolled_window_new(ptr::null_mut(), ptr::null_mut()).cast();
            gobject_sys::g_object_ref_sink(page.cast());
            build_widgets_with(page, ptr::null_mut());
            let status = state(page).expect("page state").borrow().status;
            let label = status.label();
            g_object_ref(label.cast());
            evo_sys::gtk_label_set_text(label.cast(), c"before".as_ptr());

            let task = g_task_new(page.cast(), ptr::null_mut(), None, ptr::null_mut());
            let job = Box::new(job_with_notice(page, link, "the script is gone"));
            g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
            g_task_return_boolean(task, GTRUE);
            if destroy {
                gtk_widget_destroy(page.cast());
            }
            let mut error: *mut GError = ptr::null_mut();
            let saved = submit_finish(page.cast(), task.cast(), &mut error);
            let text = CStr::from_ptr(evo_sys::gtk_label_get_text(label.cast()))
                .to_string_lossy()
                .into_owned();
            g_object_unref(task.cast());
            g_object_unref(label.cast());
            g_object_unref(page.cast());
            assert_eq!(saved, GTRUE);
            text
        }
    }

    /// A save that cannot restore the filter script tells it on the page.
    #[test]
    fn a_notice_of_a_save_shows_on_the_page() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            assert_eq!(status_after_a_notice(false), "the script is gone");
        });
    }

    /// The user can close the account editor while a save runs. Then the
    /// label of the page is freed, and the notice must not go into it.
    #[test]
    fn a_notice_after_the_page_is_destroyed_leaves_its_label_alone() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            assert_eq!(status_after_a_notice(true), "before");
        });
    }

    /// What [`record_submit`] got: the result and whether it had an error.
    type SubmitAnswer = std::cell::Cell<Option<(gboolean, bool)>>;

    unsafe extern "C" fn record_submit(
        _page: *mut GObject,
        result: *mut GAsyncResult,
        answer: gpointer,
    ) {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `result` is the task of `submit`, and `answer` is the
        // test's `SubmitAnswer`, live until the callback ran.
        unsafe {
            let saved = g_task_propagate_boolean(result.cast(), &mut error);
            let has_error = !error.is_null();
            if has_error {
                glib_sys::g_error_free(error);
            }
            (*answer.cast::<SubmitAnswer>()).set(Some((saved, has_error)));
        }
    }

    /// A panic while `submit` reads the form must reach the editor as an
    /// error. A task with no value never calls back, and the editor waits.
    /// Needs a display; skips without one.
    #[test]
    fn a_panic_while_submit_reads_the_form_fails_the_save() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let answer: SubmitAnswer = std::cell::Cell::new(None);
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            // `answer` outlives the pump.
            unsafe {
                let page = page_for(&server, "token:vacation-submit-panic");
                let cell = state(page).unwrap();
                // A held borrow makes the read panic, as any bug there would.
                let held = cell.borrow_mut();
                submit(
                    page.cast(),
                    ptr::null_mut(),
                    Some(record_submit),
                    ptr::from_ref(&answer).cast_mut().cast(),
                );
                drop(held);
                let answered = pump_until(|| answer.get().is_some());
                gtk_widget_destroy(page.cast());
                assert!(answered, "the editor got no answer from the submit");
                assert_eq!(
                    answer.get(),
                    Some((GFALSE, true)),
                    "a submit that panicked must fail with an error"
                );
            }
        });
    }

    /// The text widget cuts a text at a NUL character. A save must not send
    /// that cut text for a message that the user did not edit.
    /// Needs a display; skips without one.
    #[test]
    fn a_save_keeps_a_message_that_the_widget_cuts() {
        const MESSAGE: &str = "Away until May.\u{0}Call Bob.";
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            let singleton = Id::new("singleton");
            let on_server = || {
                let state = server.state();
                let state = state.lock().unwrap();
                let account = state.account(&server.account_id()).unwrap();
                account.vacation_response.get(&singleton).unwrap().clone()
            };
            {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&server.account_id()).unwrap();
                let response = account.vacation_response.get_mut(&singleton).unwrap();
                response.text_body = Some(MESSAGE.into());
            }
            // SAFETY: the page is live until `gtk_widget_destroy` below. Each
            // `answer` outlives its pump.
            unsafe {
                let page = page_for(&server, "token:vacation-cut-message");
                let cell = state(page).unwrap();
                let _shell = ShellOffline::set(false);
                start_load(page);
                assert!(pump_until(|| cell.borrow().link.is_some()), "no load");
                for subject in ["", "Away"] {
                    let entry = cell.borrow().subject;
                    set_text(entry.cast(), subject);
                    let answer: SubmitAnswer = std::cell::Cell::new(None);
                    submit(
                        page.cast(),
                        ptr::null_mut(),
                        Some(record_submit),
                        ptr::from_ref(&answer).cast_mut().cast(),
                    );
                    assert!(pump_until(|| answer.get().is_some()), "no answer");
                    assert_eq!(answer.get(), Some((GTRUE, false)));
                    let response = on_server();
                    assert_eq!(response.subject.unwrap_or_default(), subject);
                    assert_eq!(response.text_body.as_deref(), Some(MESSAGE), "{subject:?}");
                }
                gtk_widget_destroy(page.cast());
            }
        });
    }

    fn panicking_write(_: &SendSource) -> Result<(), String> {
        panic!("a bug in the write of the source");
    }

    /// A panic on the save thread must reach the editor as an error. A task
    /// with no value gives FALSE and no error, and the editor reads that as
    /// a good save.
    #[test]
    fn a_panic_on_the_save_thread_fails_the_save() {
        use jmap_backend_core::source::OwnedSource;
        use jmap_proto::sieve::SieveScript;

        let server = MockServer::builder().sieve_vacation_script().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let account = link.features.account_id.clone();
        let blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        let script = link
            .call(|client| {
                client.sieve_script_create(&account, &SieveScript::new("my-rules", blob.clone()))
            })
            .unwrap();
        let script_id = script.id.expect("id");
        link.call(|client| client.sieve_script_activate(&account, &script_id))
            .unwrap();

        let scratch = OwnedSource::new("jmap-vacation-submit-panic");
        // SAFETY: a plain object stands in for the page. The test owns one
        // reference to it, one to the task and one to the source, and
        // releases each. The test frees the error.
        unsafe {
            let page = gobject_sys::g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            );
            let job = Box::new(SubmitJob {
                link,
                edit: edit(serde_json::json!({"isEnabled": true, "subject": "Away"})),
                form: VacationForm::default(),
                source: Some(SendSource::adopt(
                    g_object_ref(scratch.as_ptr().cast()).cast(),
                )),
                saved: Mutex::new(None),
                page: WeakBackend::new(page),
                write_source: panicking_write,
            });
            let task = g_task_new(page.cast(), ptr::null_mut(), None, ptr::null_mut());
            g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
            gio_sys::g_task_run_in_thread_sync(task, Some(submit_thread));
            let mut error: *mut GError = ptr::null_mut();
            let saved = g_task_propagate_boolean(task, &mut error);
            let has_error = !error.is_null();
            if has_error {
                glib_sys::g_error_free(error);
            }
            g_object_unref(task.cast());
            g_object_unref(page);
            assert_eq!(saved, GFALSE, "a save that panicked must fail");
            assert!(has_error, "a failed save must give the editor an error");
        }
    }

    /// The data of each source that `record_write` gets.
    static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn record_write(source: &SendSource) -> Result<(), String> {
        // SAFETY: `SendSource` keeps the source alive. The string is new.
        let data = unsafe {
            let raw = eds_sys::e_source_to_string(source.as_ptr(), ptr::null_mut());
            let data = read_string(raw).unwrap_or_default();
            glib_sys::g_free(raw.cast());
            data
        };
        WRITTEN.lock().unwrap().push(data);
        Ok(())
    }

    /// The account editor commits its scratch sources before it submits the
    /// pages. So the remembered script must go to the registry after the save.
    #[test]
    fn turning_vacation_on_sends_the_remembered_script_to_the_registry() {
        use jmap_backend_core::source::OwnedSource;
        use jmap_proto::sieve::SieveScript;

        let server = MockServer::builder().sieve_vacation_script().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let account = link.features.account_id.clone();
        let blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        let script = link
            .call(|client| {
                client.sieve_script_create(&account, &SieveScript::new("my-rules", blob.clone()))
            })
            .unwrap();
        let script_id = script.id.expect("id");
        link.call(|client| client.sieve_script_activate(&account, &script_id))
            .unwrap();

        let scratch = OwnedSource::new("jmap-vacation-submit");
        // SAFETY: a plain object stands in for the page. The test owns one
        // reference to it, one to the task and one to the source, and
        // releases each.
        unsafe {
            let page = gobject_sys::g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            );
            let job = Box::new(SubmitJob {
                link,
                edit: edit(serde_json::json!({"isEnabled": true, "subject": "Away"})),
                form: VacationForm::default(),
                source: Some(SendSource::adopt(
                    g_object_ref(scratch.as_ptr().cast()).cast(),
                )),
                saved: Mutex::new(None),
                page: WeakBackend::new(page),
                write_source: record_write,
            });
            let task = g_task_new(page.cast(), ptr::null_mut(), None, ptr::null_mut());
            g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
            gio_sys::g_task_run_in_thread_sync(task, Some(submit_thread));
            let mut error: *mut GError = ptr::null_mut();
            assert_eq!(g_task_propagate_boolean(task, &mut error), GTRUE);
            g_object_unref(task.cast());
            g_object_unref(page);
        }

        let written = WRITTEN.lock().unwrap().clone();
        assert_eq!(
            written.len(),
            1,
            "the source was not sent to the registry: {written:?}"
        );
        assert!(
            written[0].contains("[JMAP Vacation]") && written[0].contains(script_id.as_str()),
            "the registry did not get the remembered script: {}",
            written[0]
        );
    }

    /// A server with the active user script "my-rules", a link to it and the
    /// id of the script.
    fn server_with_active_rules() -> (MockServer, Arc<AccountLink>, Id) {
        use jmap_proto::sieve::SieveScript;

        let server = MockServer::builder().sieve_vacation_script().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let account = link.features.account_id.clone();
        let blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        let script_id = link
            .call(|client| {
                client.sieve_script_create(&account, &SieveScript::new("my-rules", blob.clone()))
            })
            .unwrap()
            .id
            .expect("id");
        link.call(|client| client.sieve_script_activate(&account, &script_id))
            .unwrap();
        (server, link, script_id)
    }

    /// Runs the submit that turns vacation on, with `write_source` as the registry.
    fn submit_turning_vacation_on(
        link: Arc<AccountLink>,
        source: *mut ESource,
        write_source: fn(&SendSource) -> Result<(), String>,
    ) {
        // SAFETY: a plain object stands in for the page. The test owns one
        // reference to it, one to the task and one to the source, and
        // releases each. `source` is live, per the caller.
        unsafe {
            let page = gobject_sys::g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            );
            let job = Box::new(SubmitJob {
                link,
                edit: edit(serde_json::json!({"isEnabled": true, "subject": "Away"})),
                form: VacationForm::default(),
                source: Some(SendSource::adopt(g_object_ref(source.cast()).cast())),
                saved: Mutex::new(None),
                page: WeakBackend::new(page),
                write_source,
            });
            let task = g_task_new(page.cast(), ptr::null_mut(), None, ptr::null_mut());
            g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
            gio_sys::g_task_run_in_thread_sync(task, Some(submit_thread));
            let mut error: *mut GError = ptr::null_mut();
            assert_eq!(g_task_propagate_boolean(task, &mut error), GTRUE);
            g_object_unref(task.cast());
            g_object_unref(page);
        }
    }

    /// Does what a late reload of EDS 3.61.2 and later does to a source whose
    /// file has no remembered script: it sets both properties to their default.
    ///
    /// # Safety
    ///
    /// `source` must be a live `ESource`.
    unsafe fn reload_without_remembered_script(source: *mut ESource) {
        // SAFETY: the contract of this function.
        let late_reload = unsafe { settings::SourceSettings::new(source) };
        late_reload.store_remembered_script(None);
    }

    /// The source data, as `e_source_write_sync` sends it to the registry.
    fn serialized(source: &SendSource) -> String {
        // SAFETY: `SendSource` keeps the source alive. The string is new.
        unsafe {
            let raw = eds_sys::e_source_to_string(source.as_ptr(), ptr::null_mut());
            let data = read_string(raw).unwrap_or_default();
            glib_sys::g_free(raw.cast());
            data
        }
    }

    static WRITTEN_AFTER_RELOAD_IN_SET: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// The editor commits the source just before the submit. EDS 3.61.2 and
    /// later reload it later, in an idle, and this reload can come while the
    /// server works on `VacationResponse/set`.
    #[test]
    fn a_late_reload_during_the_vacation_save_does_not_lose_the_remembered_script() {
        use jmap_backend_core::source::OwnedSource;

        let (server, link, script_id) = server_with_active_rules();
        let scratch = OwnedSource::new("jmap-vacation-reload-in-set");
        let gate = server.hold_next_method("VacationResponse/set");
        let reloader = {
            // SAFETY: the test keeps `scratch` until after the join.
            let source = unsafe { SendSource::adopt(g_object_ref(scratch.as_ptr().cast()).cast()) };
            std::thread::spawn(move || {
                gate.wait_until_held(std::time::Duration::from_secs(10));
                // SAFETY: `source` keeps the source alive.
                unsafe { reload_without_remembered_script(source.as_ptr()) };
                gate.release();
            })
        };

        submit_turning_vacation_on(link, scratch.as_ptr(), |source| {
            WRITTEN_AFTER_RELOAD_IN_SET
                .lock()
                .unwrap()
                .push(serialized(source));
            Ok(())
        });
        reloader.join().unwrap();

        let written = WRITTEN_AFTER_RELOAD_IN_SET.lock().unwrap().clone();
        let last = written.last().expect("the source was sent to the registry");
        assert!(
            last.contains(script_id.as_str()) && last.contains("my-rules"),
            "the registry did not get the remembered script: {last}"
        );
    }

    static WRITTEN_AFTER_RELOAD_IN_WRITE: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// A late reload can also come between the store of the remembered script
    /// and the moment that the write reads the source.
    #[test]
    fn a_late_reload_just_before_the_write_does_not_lose_the_remembered_script() {
        use jmap_backend_core::source::OwnedSource;

        let (_server, link, script_id) = server_with_active_rules();
        let scratch = OwnedSource::new("jmap-vacation-reload-in-write");

        submit_turning_vacation_on(link, scratch.as_ptr(), |source| {
            let mut written = WRITTEN_AFTER_RELOAD_IN_WRITE.lock().unwrap();
            if written.is_empty() {
                // SAFETY: `source` keeps the source alive.
                unsafe { reload_without_remembered_script(source.as_ptr()) };
            }
            written.push(serialized(source));
            Ok(())
        });

        let written = WRITTEN_AFTER_RELOAD_IN_WRITE.lock().unwrap().clone();
        let last = written.last().expect("the source was sent to the registry");
        assert!(
            last.contains(script_id.as_str()) && last.contains("my-rules"),
            "the registry did not get the remembered script: {written:?}"
        );
    }

    /// A different page of the account editor fails after this page saved.
    /// The user changes the subject and clicks OK again.
    #[test]
    fn a_second_submit_after_a_saved_one_saves_the_newer_subject() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:vacation-second-save");
                let cell = state(page).unwrap();
                let _shell = ShellOffline::set(false);
                start_load(page);
                assert!(pump_until(|| cell.borrow().link.is_some()), "no load");
                let submit = || crate::gtk_test_main::submit(submit, submit_finish, page);
                let subject = cell.borrow().subject;

                set_text(subject.cast(), "Away");
                assert_eq!(submit(), None, "the first save failed");
                let before = server.api_requests();
                assert_eq!(submit(), None, "a save with no change failed");
                assert_eq!(server.api_requests(), before, "it sent a request");
                set_text(subject.cast(), "Away until Monday");
                assert_eq!(submit(), None, "the second save failed");
                assert_eq!(server.api_requests(), before + 1);
                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// The shell goes offline while the page has a change. The save must fail
    /// with the offline note and send nothing, also when the network works.
    /// A page with no change must not stop the save of the editor.
    /// Needs a display; skips without one.
    #[test]
    fn a_save_after_the_shell_went_offline_is_refused_and_sends_nothing() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let page = page_for(&server, "token:vacation-offline-save");
                let cell = state(page).unwrap();
                let shell = ShellOffline::set(false);
                start_load(page);
                assert!(pump_until(|| cell.borrow().link.is_some()), "no load");

                drop(shell);
                let shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let before = server.api_requests();
                let unchanged = crate::gtk_test_main::submit(submit, submit_finish, page);
                let subject = cell.borrow().subject;
                set_text(subject.cast(), "Away");
                let changed = crate::gtk_test_main::submit(submit, submit_finish, page);
                let sent = server.api_requests() - before;

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                let online = crate::gtk_test_main::submit(submit, submit_finish, page);
                gtk_widget_destroy(page.cast());
                assert_eq!(unchanged, None, "a page with no change stopped the save");
                assert_eq!(changed, Some(translate(OFFLINE)));
                assert_eq!(sent, 0, "an offline save sent a request");
                assert_eq!(online, None, "the save did not work online");
            }
        });
    }
}
