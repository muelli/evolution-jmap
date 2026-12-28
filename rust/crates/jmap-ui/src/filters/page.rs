// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapFiltersPage`: the Server Filters page of the account editor. It is a
//! `GtkScrolledWindow` subclass that implements `EMailConfigPage`, as
//! [`crate::vacation::page`] is, and it follows that page in every structural
//! decision. Read that file first: it explains the parent choice, the qdata
//! state box, the asynchronous load and the `GTask` submit.
//!
//! This page shows the account's Sieve scripts as a list, and the source of
//! the selected one in a text view. Every change stages in a [`FiltersForm`]
//! first; item 180(a)'s apply-at-once sweep (one action per commit) then
//! writes most of them at once instead of waiting for the account editor's
//! save: "Check" asks the server and writes nothing; "Activate",
//! "Deactivate", "Rename", "Add" and "Remove" write the account's current
//! plan and reload the list from the server; a script's text saves the same
//! way once it parses, after the debounce that also drives [`validate`] and
//! completion (`maybe_save_text`).
//!
//! The widgets hold no decisions. The form answers which buttons are usable
//! and what one submit writes, and it has unit tests. This file reads the
//! widgets, calls the form, and shows the answer.
//!
//! The list is a `GtkTreeView` over a `GtkListStore` of two text columns.
//! No `GtkTreeIter` is ever allocated here: rows go in through
//! `gtk_list_store_insert_with_valuesv`, which accepts NULL for its
//! iterator, and the selection comes back as `GtkTreePath`s.
//!
//! The text-mode editor's error underline (item 171b) is the one exception:
//! it allocates a `GtkTextIter` to find and tag the line a local Sieve parse
//! rejects. `evo-sys` gives that one struct a real layout instead of a
//! zero-sized handle; see the comment on its `build.rs` definition.

use std::cell::{Cell, RefCell};
use std::ffi::{CStr, c_int, c_uint, c_ulong};
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use eds_sys::{ESource, e_source_get_uid};
use evo_sys::{
    EMailConfigPage, EMailConfigPageInterface, GDK_CONTROL_MASK, GDK_KEY_Down, GDK_KEY_Escape,
    GDK_KEY_Return, GDK_KEY_Right, GDK_KEY_Tab, GDK_KEY_Up, GDK_KEY_space,
    GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL, GTK_RESPONSE_OK,
    GTK_SELECTION_BROWSE, GTK_TEXT_WINDOW_WIDGET, GTK_WINDOW_POPUP, GdkEventKey, GdkRectangle,
    GtkListStore, GtkTextBuffer, GtkTextIter, GtkTextTag, GtkTreeModel, GtkWidget, GtkWindow,
    e_mail_config_page_get_type, gdk_event_get_keyval, gdk_event_get_state, gdk_window_get_origin,
    gtk_box_new, gtk_box_pack_start, gtk_button_new_with_mnemonic,
    gtk_check_button_new_with_mnemonic, gtk_container_add, gtk_container_get_children,
    gtk_container_set_border_width, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_dialog_set_default_response, gtk_entry_new,
    gtk_entry_set_activates_default, gtk_label_new, gtk_label_new_with_mnemonic,
    gtk_label_set_mnemonic_widget, gtk_label_set_text, gtk_label_set_xalign, gtk_list_store_clear,
    gtk_list_store_insert_with_valuesv, gtk_list_store_newv, gtk_scrolled_window_get_type,
    gtk_source_view_new, gtk_source_view_set_auto_indent, gtk_text_buffer_apply_tag,
    gtk_text_buffer_delete, gtk_text_buffer_get_end_iter, gtk_text_buffer_get_insert,
    gtk_text_buffer_get_iter_at_line, gtk_text_buffer_get_iter_at_mark,
    gtk_text_buffer_get_start_iter, gtk_text_buffer_get_tag_table, gtk_text_buffer_get_text,
    gtk_text_buffer_insert, gtk_text_buffer_place_cursor, gtk_text_buffer_remove_tag,
    gtk_text_iter_backward_chars, gtk_text_iter_forward_to_line_end, gtk_text_iter_get_line,
    gtk_text_tag_new, gtk_text_tag_table_add, gtk_text_view_buffer_to_window_coords,
    gtk_text_view_get_buffer, gtk_text_view_get_iter_location, gtk_text_view_set_accepts_tab,
    gtk_text_view_set_editable, gtk_text_view_set_monospace, gtk_tree_path_free,
    gtk_tree_path_new_from_indicesv, gtk_tree_selection_set_mode, gtk_tree_view_get_selection,
    gtk_tree_view_new_with_model, gtk_tree_view_set_cursor, gtk_tree_view_set_headers_visible,
    gtk_widget_destroy, gtk_widget_get_mapped, gtk_widget_get_toplevel, gtk_widget_get_window,
    gtk_widget_hide, gtk_widget_set_hexpand, gtk_widget_set_sensitive, gtk_widget_set_size_request,
    gtk_widget_set_tooltip_text, gtk_widget_set_vexpand, gtk_widget_set_visible,
    gtk_widget_show_all, gtk_window_get_type, gtk_window_move, gtk_window_new,
    gtk_window_set_accept_focus, gtk_window_set_title, gtk_window_set_transient_for,
};
use gio_sys::{
    GAsyncReadyCallback, GAsyncResult, GCancellable, GTask, g_io_error_quark,
    g_task_get_source_object, g_task_get_task_data, g_task_new, g_task_propagate_boolean,
    g_task_return_boolean, g_task_return_error, g_task_run_in_thread, g_task_set_task_data,
};
use glib_sys::{
    G_SOURCE_CONTINUE, G_SOURCE_REMOVE, GError, GFALSE, GTRUE, GType, g_error_new_literal,
    g_list_free, g_source_remove, g_timeout_add, gboolean, gpointer,
};
use gobject_sys::{
    G_TYPE_STRING, GObject, GObjectClass, GTypeInstance, GValue, g_object_unref,
    g_signal_connect_data, g_signal_handler_disconnect, g_type_check_instance_is_a, g_value_init,
    g_value_set_string, g_value_unset,
};
#[cfg(test)]
use gobject_sys::{g_object_ref, g_type_from_name};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass, TypeSizes};
use jmap_backend_core::trampoline::guard;
use jmap_collection_sync::resources::visible_text;

use crate::dispatch;
use crate::filters::cache;
use crate::filters::completion;
use crate::filters::external_editor;
use crate::filters::form::{Buttons, FiltersForm, NO_SCRIPT_SELECTED, ScriptEntry};
use crate::filters::highlight;
use crate::filters::io::{self, ActivateOutcome, Loaded, SavePlan, Saved};
use crate::filters::rule_dialog;
use crate::filters::rule_form::{self, NO_RULE_SELECTED, RuleDraft, RulesEditor};
use crate::filters::rules::{self, Folder, MANAGED_SCRIPT_NAME, Rule};
use crate::filters::validate;
use crate::hold::Hold;
#[cfg(test)]
use crate::link::LoadOutcome;
use crate::link::{AccountLink, SendSource};
use crate::page_load::{self, LoadWait, LoadedPage, ShellChange};
use crate::status_bar::{StatusBar, StatusKind};
use crate::tree_list::{add_text_column, selected_row};
use crate::widget::{self, flag, get_bool, get_text, set_bool, set_text};

const NAME: &CStr = c"JmapFiltersPage";
const STATE: ObjectData<PageState> = ObjectData::new(c"jmap-filters-page-state");

/// The columns of the list store: the script name, and whether the account
/// runs it.
const COLUMN_NAME: c_int = 0;
const COLUMN_ACTIVE: c_int = 1;

/// GTK's own `wrap-mode` value with the same meaning as
/// [`crate::widget::PANGO_WRAP_WORD_CHAR`], for the script text view
/// (`gtkenums.h`: NONE = 0, CHAR = 1, WORD = 2, WORD_CHAR = 3; a different
/// enum from Pango's, with different values).
const GTK_WRAP_WORD_CHAR: c_int = 3;
/// `GtkScrolledWindow`'s `hscrollbar-policy` value that keeps the page from
/// ever scrolling sideways; a wrapped label or script line gives up height
/// instead (`gtkscrolledwindow.h`: ALWAYS = 0, AUTOMATIC = 1, NEVER = 2).
const GTK_POLICY_NEVER: c_int = 2;
/// How long the text view waits after the last keystroke before running the
/// local Sieve parse (item 171b). `SieveScript/validate` is a server round
/// trip and is out of scope here; this only bounds how often the parser
/// this crate runs locally reparses the whole script.
const VALIDATE_DEBOUNCE_MS: c_uint = 300;
/// How many matches the completion popup (item 171c) shows at once. A
/// short, fixed list rather than a scrollable one: this slice's own later
/// follow-up, not this one.
const MAX_COMPLETION_ROWS: usize = 15;
/// How often item 180(d)'s poll loop re-reads the external editor's temp
/// file while a session is open. A timer, not a file-system watch: GLib's
/// own `GFileMonitor` needs a `GMainContext` callback with the same shape
/// this already uses for the debounce above, and polling needs no new
/// signal connection for [`Drop`] to disconnect.
const EXTERNAL_EDITOR_POLL_MS: c_uint = 500;

const CONTACTING: &CStr = N_(c"Contacting the mail server…");
const NOT_OFFERED: &CStr = N_(c"Your server does not offer server-side filters.");
const OFFLINE: &CStr =
    N_(c"You are offline. Filters cannot be read or changed until you reconnect.");
// TRANSLATORS: %1$s is the reason the mail server gave.
const LOAD_FAILED: &CStr = N_(c"The filters could not be read: %1$s");
// TRANSLATORS: the Active column of the script list, for the one script
// the account runs. Every other row leaves the column empty.
const ACTIVE_MARK: &CStr = N_(c"Yes");
// TRANSLATORS: %1$s is the name of a filter script on the server.
const VACATION_NOTE: &CStr = N_(c"%1$s (used by the Vacation Responder)");
const ADD_TITLE: &CStr = N_(c"New Filter Script");
const RENAME_TITLE: &CStr = N_(c"Rename Filter Script");
// GNOME HIG: a button that opens a dialog gets a trailing ellipsis.
const ADD_LABEL: &CStr = N_(c"_Add…");
const RENAME_LABEL: &CStr = N_(c"_Rename…");
const NAME_LABEL: &CStr = N_(c"_Name:");
const CHECKING: &CStr = N_(c"Checking the script…");
const SCRIPT_VALID: &CStr = N_(c"The script is valid.");
const ACTIVATING: &CStr = N_(c"Activating…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const ACTIVATE_FAILED: &CStr = N_(c"The script could not be activated: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The activation
// already took effect; only the list on this page could not be refreshed.
const ACTIVATE_RELOAD_FAILED: &CStr = N_(c"Activated. The list could not be refreshed: %1$s");
const DEACTIVATING: &CStr = N_(c"Deactivating…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const DEACTIVATE_FAILED: &CStr = N_(c"The script could not be deactivated: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The deactivation
// already took effect; only the list on this page could not be refreshed.
const DEACTIVATE_RELOAD_FAILED: &CStr = N_(c"Deactivated. The list could not be refreshed: %1$s");
const RENAMING: &CStr = N_(c"Renaming…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const RENAME_FAILED: &CStr = N_(c"The script could not be renamed: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The rename already
// took effect; only the list on this page could not be refreshed.
const RENAME_RELOAD_FAILED: &CStr = N_(c"Renamed. The list could not be refreshed: %1$s");
const ADDING: &CStr = N_(c"Adding…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const ADD_FAILED: &CStr = N_(c"The script could not be added: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The script was
// already created; only the list on this page could not be refreshed.
const ADD_RELOAD_FAILED: &CStr = N_(c"Added. The list could not be refreshed: %1$s");
const REMOVING: &CStr = N_(c"Removing…");
// TRANSLATORS: %1$s is the reason the mail server gave.
const REMOVE_FAILED: &CStr = N_(c"The script could not be removed: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The script was
// already removed; only the list on this page could not be refreshed.
const REMOVE_RELOAD_FAILED: &CStr = N_(c"Removed. The list could not be refreshed: %1$s");
const SAVING_TEXT: &CStr = N_(c"Saving…");
// The answer of an earlier write changed the scripts while a dialog was open.
// The page drops the result of the dialog.
const CHANGED_DURING_DIALOG: &CStr =
    N_(c"The filter scripts changed while the dialog was open. Try again.");
// TRANSLATORS: %1$s is the reason the mail server gave. The text stays in
// the editor either way.
const SAVE_TEXT_FAILED: &CStr = N_(c"The script could not be saved: %1$s");
// TRANSLATORS: %1$s is the reason the mail server gave. The save already
// took effect; only the list on this page could not be refreshed.
const SAVE_TEXT_RELOAD_FAILED: &CStr = N_(c"Saved. The list could not be refreshed: %1$s");
// Neither list has a visible label of its own to name it for a screen
// reader through a `labelled-by` relation (item 174d), unlike the text
// view below, which has "_Script:".
const SCRIPT_LIST_NAME: &CStr = N_(c"Filter scripts");
const RULE_LIST_NAME: &CStr = N_(c"Rules of the selected script");
// Item 174(d): the completion popup is its own top-level window, a
// sibling of the account editor, not a child of it. A screen reader
// needs a name and a list role to announce it; GTK gives a plain
// `GTK_WINDOW_POPUP` neither.
const COMPLETION_LIST_NAME: &CStr = N_(c"Sieve completion suggestions");

/// The columns of the rules list: whether the rule runs, and its name.
const RULE_COLUMN_ENABLED: c_int = 0;
const RULE_COLUMN_NAME: c_int = 1;

const ADD_RULE_TITLE: &CStr = N_(c"New Rule");
const EDIT_RULE_TITLE: &CStr = N_(c"Edit Rule");
const EDIT_AS_TEXT_LABEL: &CStr = N_(c"_Edit as text");
// Mnemonic on "t", not "E": "_Edit as text" is shown at the same time and
// already owns Alt+E. GNOME HIG: a button that opens a dialog gets a
// trailing ellipsis.
const RULE_EDIT_LABEL: &CStr = N_(c"Edi_t…");
// Mnemonic on "i", not "D": the rules list's "A_dd" button is shown at the
// same time and already owns Alt+D.
const DEACTIVATE_LABEL: &CStr = N_(c"Deact_ivate");
// Mnemonic on "v", not "A" or "C": the script list's "_Add…" button already
// owns Alt+A, and the Account Editor dialog's own stock "_Cancel" button is
// shown in the same window and already owns Alt+C.
const ACTIVATE_LABEL: &CStr = N_(c"Acti_vate");
// GNOME HIG: a button that opens a dialog gets a trailing ellipsis.
const RULE_ADD_LABEL: &CStr = N_(c"A_dd…");
const EXTERNAL_EDIT: &CStr = N_(c"Not in Evolution's rules format, so it shows as text.");
// Mnemonic on "x", not "E": "_Edit as text" owns Alt+E already. No trailing
// ellipsis: the button spawns the editor and starts polling at once, with
// no Evolution dialog in between.
const EXTERNAL_EDITOR_LABEL: &CStr = N_(c"Edit in E_xternal Editor");
const NO_EXTERNAL_EDITOR: &CStr = N_(
    c"No external editor is configured. Set the External Editor plugin's command, or $VISUAL or $EDITOR.",
);
const EXTERNAL_EDITOR_BAD_COMMAND: &CStr =
    N_(c"The configured external editor command could not be parsed.");
// TRANSLATORS: %1$s is the operating-system error.
const EXTERNAL_EDITOR_WRITE_FAILED: &CStr =
    N_(c"The script could not be opened in an external editor: %1$s");
// TRANSLATORS: %1$s is the operating-system error.
const EXTERNAL_EDITOR_SPAWN_FAILED: &CStr = N_(c"The external editor could not be started: %1$s");
// TRANSLATORS: %1$s is the exit code of the editor, a number.
const EXTERNAL_EDITOR_FAILED: &CStr = N_(c"The external editor failed with exit code %1$s.");
const EXTERNAL_EDITOR_KILLED: &CStr = N_(c"The external editor stopped unexpectedly.");
const CHECK_LABEL: &CStr = N_(c"C_heck");

/// All page state, in a box as qdata. It holds the widget pointers (main
/// thread only), the staged scripts, and the account link from the load.
/// The `Arc` shares the link with the `GTask` submit threads.
pub(crate) struct UiState {
    link: Option<Arc<AccountLink>>,
    form: FiltersForm,
    /// The directory and the source UID of the cold-start cache.
    cache: Option<(PathBuf, String)>,
    /// The row whose source the text view or the rules list currently holds.
    showing: Option<usize>,
    /// The managed script's rules, while `showing` is it and rules mode is
    /// the one in view. `None` for every other script, and for the managed
    /// script while it fails to parse or the user forced text mode.
    rules: Option<RulesEditor>,
    /// True once the user ticks "Edit as text" for the script in `showing`.
    /// Reset whenever `showing` changes.
    force_text: bool,
    /// True while this page rewrites a list store or a toggle button. The
    /// selection and toggled handlers ignore the signals that rewrite emits.
    syncing: bool,
    store: *mut GtkListStore,
    view: *mut GtkWidget,
    source_label: *mut GtkWidget,
    source_view: *mut GtkWidget,
    buffer: *mut GtkTextBuffer,
    status: StatusBar,
    add: *mut GtkWidget,
    rename: *mut GtkWidget,
    remove: *mut GtkWidget,
    activate: *mut GtkWidget,
    deactivate: *mut GtkWidget,
    check: *mut GtkWidget,
    external_edit: *mut GtkWidget,
    edit_as_text: *mut GtkWidget,
    rules_box: *mut GtkWidget,
    rules_store: *mut GtkListStore,
    rules_view: *mut GtkWidget,
    rule_add: *mut GtkWidget,
    rule_edit: *mut GtkWidget,
    rule_remove: *mut GtkWidget,
    rule_up: *mut GtkWidget,
    rule_down: *mut GtkWidget,
    rule_enable: *mut GtkWidget,
    rule_disable: *mut GtkWidget,
    /// The generation of the last status-changing action: a Check click or
    /// an instant-apply text save (item 180(a)). A reply tagged with any
    /// other generation is stale and must not overwrite the status label.
    check_generation: u64,
    /// The tag item 171b applies to the line a local Sieve parse rejects.
    /// Created once, in [`build_widgets`], and kept for the page's whole
    /// life.
    error_tag: *mut GtkTextTag,
    /// The pending debounce timeout of the last buffer edit, or 0 if none is
    /// pending. [`Drop`] cancels it, so a page closed mid-debounce never runs
    /// the callback against a freed page.
    validate_timeout: c_uint,
    /// True while the script text's own debounce save (item 180(a)) is in
    /// flight. The debounce reschedules itself instead of starting a second
    /// write while this is set, the same way the Activate/Deactivate/Rename
    /// instant-apply writes rely on insensitive controls to block a second
    /// click.
    saving_text: bool,
    /// The save of the text came due while the shell was offline. It runs
    /// when the shell is online again.
    save_waits: bool,
    /// True while an Activate, Deactivate, Rename, Add or Remove write is in
    /// flight. [`show_selected`] keeps the list, the editor and every button
    /// insensitive while this is set.
    busy: bool,
    /// True from the start of the write of [`submit`] to [`submit_finish`].
    /// The debounce waits, so that it does not write the same text again.
    submitting: bool,
    /// True while a nested dialog of the page runs. The debounce waits, so
    /// that no write starts and no answer changes the form under the dialog.
    in_dialog: bool,
    /// Item 171c's completion popup: a standalone `GTK_WINDOW_POPUP`, never
    /// a child of this page's own widget tree, so [`Drop`] destroys it
    /// explicitly. Created once, in [`build_widgets`], and kept for the
    /// page's whole life, like `error_tag`.
    completion_window: *mut GtkWidget,
    /// The one child `completion_window` holds: a vertical box of labels,
    /// rebuilt from `completion_candidates` each time the list or the
    /// selection changes.
    completion_list: *mut GtkWidget,
    /// The candidates the popup currently shows. Empty means the popup is
    /// hidden: this is the one flag this page uses to ask "is it open".
    completion_candidates: Vec<&'static completion::Candidate>,
    /// The index into `completion_candidates` Up/Down moves, and Tab/Enter
    /// accepts.
    completion_selected: usize,
    /// Set by [`accept_completion`], right after it replaces the word under
    /// the cursor. That replacement is itself a buffer edit, so it arms the
    /// same debounce typing does; without this flag the debounce's own
    /// auto-complete step (item 180(e)) would see the word it just
    /// completed and reopen the popup on it. [`run_pending_validation`]
    /// clears the flag and skips that one reopen instead.
    suppress_next_auto_complete: bool,
    /// True once this page is read-only: set either by
    /// [`page_load::apply_offline_change`], item 180(c)'s "went offline
    /// while the page was open" half, or by [`page_load::apply_outcome`]
    /// finding a cold-start cache hit for a page whose initial load never ran at all (`link` stays
    /// `None` in that second case). A page whose initial load never ran and
    /// found no cache leaves this `false`: it shows its own offline message
    /// instead, with nothing to lock.
    offline: bool,
    /// The account source and the wait for the shell.
    load: LoadWait,
    /// The shell singleton [`build_widgets`] connected the two handlers
    /// below to, or null if none was running yet (a headless test, or no
    /// shell instance up). Kept only so [`Drop`] can disconnect from the
    /// same instance.
    shell: *mut GObject,
    /// The `notify::online` handler id on `shell`, or 0 if never connected.
    shell_online_handler: c_ulong,
    /// The `notify::network-available` handler id on `shell`, or 0 if never
    /// connected.
    shell_network_handler: c_ulong,
    /// Item 180(d)'s open external editor session, if any. At most one at a
    /// time: [`start_external_edit`] refuses to start a second one, and the
    /// button that starts it is insensitive while this is `Some`.
    external_editor_session: Option<ExternalEditorSession>,
}

/// Item 180(d): one open "Edit in External Editor" session. [`write_temp_file`]'s
/// path and the child process [`spawn`] started, plus the poll timeout that
/// watches the file for a change and the child for an exit.
///
/// [`write_temp_file`]: crate::filters::external_editor::write_temp_file
/// [`spawn`]: crate::filters::external_editor::spawn
struct ExternalEditorSession {
    /// The script the session edits. A Remove or a reload moves the rows, so
    /// each poll tick finds the row of this script again.
    script: EditedScript,
    path: PathBuf,
    snapshot: external_editor::FileSnapshot,
    child: Child,
    /// The `g_timeout_add` source id of the poll loop. [`Drop`] cancels it.
    poll_timeout: c_uint,
}

/// The script of an external editor session: the server id, or the name for
/// a script that has no id yet.
struct EditedScript {
    id: Option<jmap_proto::Id>,
    name: String,
}

impl EditedScript {
    fn of(entry: &ScriptEntry) -> Self {
        Self {
            id: entry.id.clone(),
            name: entry.name.clone(),
        }
    }

    /// Finds the row of the script in `form`, or `None` if the script is gone.
    /// Takes the newest id and name of the row, so a save or a rename does not lose it.
    fn find(&mut self, form: &FiltersForm) -> Option<usize> {
        let row = form.entries().iter().position(|entry| match &self.id {
            Some(id) => entry.id.as_ref() == Some(id),
            None => entry.name == self.name,
        })?;
        *self = Self::of(&form.entries()[row]);
        Some(row)
    }
}

/// A fresh generation for one status-changing action (a Check click or an
/// instant-apply text save), process-wide so it never repeats.
static CHECK_GENERATIONS: AtomicU64 = AtomicU64::new(0);

/// Writes the scripts of `form` to the cold-start cache.
fn save_cache((dir, uid): &(PathBuf, String), form: &FiltersForm) {
    let scripts: Vec<cache::CachedScript> = form
        .entries()
        .iter()
        .map(|entry| cache::CachedScript {
            name: entry.name.clone(),
            text: entry.text.clone(),
            active: entry.active,
        })
        .collect();
    if let Err(failure) = cache::save(dir, uid, &scripts) {
        tracing::debug!(%failure, "could not save the Server Filters cold-start cache");
    }
}

impl UiState {
    /// Takes the scripts of the server, also into the cold-start cache.
    fn show_loaded(&mut self, loaded: Loaded) {
        self.form = FiltersForm::from_loaded(loaded);
        if let Some(slot) = &self.cache {
            save_cache(slot, &self.form);
        }
    }

    /// Takes the result of a save with no reload, also into the cold-start cache.
    fn take_saved(&mut self, saved: Saved) {
        self.form.take_saved(saved);
        if let Some(slot) = &self.cache {
            save_cache(slot, &self.form);
        }
    }

    /// Marks a new Check or instant-apply save in flight. Returns the
    /// generation to tag its reply with.
    fn begin_check(&mut self) -> u64 {
        self.check_generation = CHECK_GENERATIONS.fetch_add(1, Ordering::SeqCst);
        self.check_generation
    }

    /// True if `generation` is the latest status-changing action this page
    /// started. A Check click or a text save started after it makes this
    /// one stale, whichever kind it is: both share one generation counter,
    /// so only the most recently started action's reply reaches the status
    /// label.
    fn check_is_current(&self, generation: u64) -> bool {
        self.check_generation == generation
    }
}

/// The qdata of a page: the state of its widgets, and a flag that tells the
/// shell destroyed it.
///
/// GObject frees qdata in finalize, not in dispose. A reference that outlives
/// the destroy (the account editor keeps one, and a [`crate::hold::Hold`]
/// keeps one across a dialog) thus leaves the qdata in place after the
/// destroy freed the children of the page. The flag closes that window.
struct PageState {
    /// Set by [`on_page_destroy`], before GTK destroys the children. From
    /// then on [`state`] answers `None`, so every handler stands down.
    destroyed: Cell<bool>,
    ui: RefCell<UiState>,
}

/// What a page holds outside its own widget tree: the armed sources, the
/// standalone popup window and the handlers on the shell singleton. Each of
/// these outlives the children of the page, so each needs an explicit
/// release. [`UiState::take_outside`] takes them, and [`Outside::release`]
/// gives them back to GLib.
struct Outside {
    validate_timeout: c_uint,
    completion_window: *mut GtkWidget,
    shell: *mut GObject,
    shell_online_handler: c_ulong,
    shell_network_handler: c_ulong,
    external_editor_session: Option<ExternalEditorSession>,
}

impl Outside {
    /// Cancels a pending debounce timeout, destroys the completion popup
    /// and disconnects from the shell singleton. Without the first, a
    /// timeout that is still pending would run against widgets the destroy
    /// of the page already freed. Without the second, the popup would leak:
    /// it is a standalone toplevel window, not a child this page's own
    /// container destroys for it. Without the third, the shell (which
    /// outlives this page) would call back into freed memory the next time
    /// it goes online or offline (item 180(c)).
    ///
    /// # Safety
    ///
    /// Call this with no borrow of the state of the page held: it destroys a
    /// window and disconnects handlers, and those calls can run other code.
    unsafe fn release(self) {
        if self.validate_timeout != 0 {
            // SAFETY: a source id this page itself added with `g_timeout_add`
            // and has not yet seen fire (it would have cleared the field).
            unsafe { g_source_remove(self.validate_timeout) };
        }
        if !self.completion_window.is_null() {
            // SAFETY: a window this page created in `build_widgets` and
            // never shares with anything else.
            unsafe { gtk_widget_destroy(self.completion_window) };
        }
        if !self.shell.is_null() {
            // SAFETY: `shell` is the live singleton `build_widgets` connected
            // these handlers to; it outlives this page. A 0 id was never
            // connected, and `g_signal_handler_disconnect` is only called
            // for the other case.
            unsafe {
                if self.shell_online_handler != 0 {
                    g_signal_handler_disconnect(self.shell, self.shell_online_handler);
                }
                if self.shell_network_handler != 0 {
                    g_signal_handler_disconnect(self.shell, self.shell_network_handler);
                }
            }
        }
        // Item 180(d): a page closed mid-edit cancels the poll loop (the
        // same reason as `validate_timeout` above) and best-effort removes
        // the temp file; the editor process itself, if still running, is
        // left alone rather than killed out from under the user, but still
        // needs reaping (see `reap_in_background`'s own doc).
        if let Some(session) = self.external_editor_session {
            if session.poll_timeout != 0 {
                // SAFETY: as `validate_timeout` above.
                unsafe { g_source_remove(session.poll_timeout) };
            }
            let _ = std::fs::remove_file(&session.path);
            external_editor::reap_in_background(session.child);
        }
    }
}

impl UiState {
    /// Takes everything the page holds outside its widget tree, and leaves
    /// the state with nothing more to release. A second call gives back an
    /// empty [`Outside`], so a destroy and the later finalize both work.
    fn take_outside(&mut self) -> Outside {
        Outside {
            validate_timeout: std::mem::take(&mut self.validate_timeout),
            completion_window: std::mem::replace(&mut self.completion_window, ptr::null_mut()),
            shell: std::mem::replace(&mut self.shell, ptr::null_mut()),
            shell_online_handler: std::mem::take(&mut self.shell_online_handler),
            shell_network_handler: std::mem::take(&mut self.shell_network_handler),
            external_editor_session: self.external_editor_session.take(),
        }
    }
}

impl Drop for UiState {
    /// The last chance to release what [`Outside`] holds. A page that the
    /// shell destroys releases it earlier, in [`on_page_destroy`]; a page
    /// that is finalized with no destroy releases it here.
    fn drop(&mut self) {
        // SAFETY: nothing can borrow the state of a page that is being
        // freed: `g_object_set_data_full` already took the qdata away.
        unsafe { self.take_outside().release() };
    }
}

/// Releases what the page holds outside its widget tree, as soon as the
/// shell destroys the page.
///
/// The children of the page are gone after the destroy, but the qdata that
/// points at them lives until the last reference to the page goes, which can
/// be later. A timeout that fires in that window reads freed widgets.
///
/// # Safety
///
/// `page` is the data pointer `build_widgets` gave the connection, and the
/// `destroy` signal of a live page is what calls this.
unsafe extern "C" fn on_page_destroy(_widget: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::destroy", (), || {
        let page = page.cast::<GObject>();
        // SAFETY: GTK emits `destroy` on a page that is still live.
        let Some(page_state) = (unsafe { STATE.get(page) }) else {
            return;
        };
        // Mark the page before anything else: the release below runs other
        // code, GTK destroys the children after this handler, and a late
        // answer can arrive later still. Each of those calls `state`, which
        // answers `None` from here on.
        page_state.destroyed.set(true);
        let outside = page_state.ui.borrow_mut().take_outside();
        // SAFETY: the borrow above ended, as `release` requires.
        unsafe { outside.release() };
    });
}

/// The qdata of the page, while the page is alive and not destroyed.
///
/// Answers `None` once the shell destroyed the page, because the children
/// the state points at are freed then. Every caller treats `None` as "do
/// nothing", so one check here stands every handler down.
///
/// # Safety
///
/// `page` must be a live `JmapFiltersPage`. The reference must not live
/// longer than the page (callers use it in one main-loop callback).
unsafe fn state<'a>(page: *mut GObject) -> Option<&'a RefCell<UiState>> {
    // SAFETY: per the contract. instance_init sets the data one time.
    let page_state = unsafe { STATE.get(page) }?;
    if page_state.destroyed.get() {
        return None;
    }
    Some(&page_state.ui)
}

pub struct FiltersPage;

// SAFETY: the parent is GtkScrolledWindow. type_sizes() gets its sizes from
// the running type system. The subclass adds no inline fields (the state is
// qdata). GTypeInstance and GObjectClass are prefixes of all GObject-derived
// structs, so the casts in the trampolines stay in bounds.
unsafe impl ObjectSubclass for FiltersPage {
    const NAME: &'static CStr = NAME;
    type Instance = GTypeInstance;
    type Class = GObjectClass;

    fn parent_type() -> GType {
        // `EMailConfigPage` requires GtkScrolledWindow, as the vacation page
        // explains.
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

// SAFETY: as in the vacation page. `EMailConfigPageInterface` is the bindgen
// binding of the interface struct of `e_mail_config_page_get_type`, and it
// starts with `GTypeInterface`.
unsafe impl InterfaceImpl for PageInterface {
    type Vtable = EMailConfigPageInterface;

    fn gtype() -> GType {
        // SAFETY: no arguments, and the type initializes itself.
        unsafe { e_mail_config_page_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: this is the page copy of the vtable. It contains the
        // interface defaults, so check_complete and commit_changes keep the
        // upstream defaults.
        let vtable = unsafe { &mut *vtable };
        vtable.title = translate_static(N_(c"Server Filters"));
        // Directly after the vacation page (550), the other page this
        // project adds.
        vtable.sort_order = 551;
        vtable.submit = Some(submit);
        vtable.submit_finish = Some(submit_finish);
    }
}

/// Builds the only child of the page and stores the [`UiState`]. Every
/// control starts insensitive; the load makes the usable ones sensitive.
///
/// # Safety
///
/// `page` must be a freshly initialised `JmapFiltersPage` instance.
unsafe fn build_widgets(page: *mut GObject) {
    // SAFETY: the instance is a GtkScrolledWindow that the parent
    // initialized, as the container cast requires. Each widget below is new,
    // and its container owns it.
    unsafe {
        // A long server error must not push the script list's own buttons
        // off screen; it wraps or grows the page's height instead.
        widget::set_enum_named(page, c"hscrollbar-policy", GTK_POLICY_NEVER);

        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_container_add(page.cast(), content);

        let status = StatusBar::build(content.cast());
        status.set(&translate(CONTACTING), StatusKind::Info);

        // The script list, beside a column of buttons that act on it.
        let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        gtk_box_pack_start(content.cast(), row, GFALSE, GFALSE, 0);

        let mut types = [G_TYPE_STRING, G_TYPE_STRING];
        let store = gtk_list_store_newv(2, types.as_mut_ptr());
        let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
        // A GtkListStore is a plain GObject, not a GInitiallyUnowned, so
        // this reference is owned and not floating. The view took its own
        // reference above, so release this one: the view then owns the
        // store, and the store lives exactly as long as the view does. The
        // pointer in `UiState` stays valid for that time. The column and
        // the renderer below need no such release, because both are
        // GInitiallyUnowned and the calls that take them sink them.
        g_object_unref(store.cast());
        gtk_tree_view_set_headers_visible(view.cast(), GTRUE);
        widget::set_accessible_name(view.cast(), &translate(SCRIPT_LIST_NAME));
        add_text_column(view, N_(c"Name"), COLUMN_NAME, true);
        add_text_column(view, N_(c"Active"), COLUMN_ACTIVE, false);
        // The page's own scrolled window scrolls the list; it needs a
        // height of its own so that it does not collapse to one row.
        gtk_widget_set_size_request(view, -1, 160);
        gtk_widget_set_hexpand(view, GTRUE);
        gtk_box_pack_start(row.cast(), view, GTRUE, GTRUE, 0);

        let selection = gtk_tree_view_get_selection(view.cast());
        gtk_tree_selection_set_mode(selection, GTK_SELECTION_BROWSE);

        let buttons = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_box_pack_start(row.cast(), buttons, GFALSE, GFALSE, 0);
        let add = add_button(page, buttons, ADD_LABEL, on_add);
        let rename = add_button(page, buttons, RENAME_LABEL, on_rename);
        let remove = add_button(page, buttons, N_(c"Re_move"), on_remove);
        let activate = add_button(page, buttons, ACTIVATE_LABEL, on_activate);
        let deactivate = add_button(page, buttons, DEACTIVATE_LABEL, on_deactivate);
        // Item 198: Check and Edit in External Editor sit in this column,
        // not after the rules list, so a short window still shows them
        // without scrolling (GNOME HIG: keep primary actions visible).
        let check = add_button(page, buttons, CHECK_LABEL, on_check);
        let external_edit = add_button(page, buttons, EXTERNAL_EDITOR_LABEL, on_external_edit);

        // Only the managed script offers rules mode; every other script
        // shows this unchecked and insensitive.
        let edit_as_text = gtk_check_button_new_with_mnemonic(translate_static(EDIT_AS_TEXT_LABEL));
        gtk_box_pack_start(content.cast(), edit_as_text, GFALSE, GFALSE, 0);

        // The text-mode editor (item 171a): a GtkSourceView, a GtkTextView
        // subclass, so every call below keeps working against the same
        // pointer. `highlight` tags its buffer for highlighting.
        let highlight_dir = highlight::own_data_dir();
        // Before the view: its buffer takes a style scheme when it is made.
        highlight::add_style_schemes(&highlight_dir);
        let source_view = gtk_source_view_new();
        gtk_text_view_set_monospace(source_view.cast(), GTRUE);
        // Item 180(e): with no completion suggestion showing, Tab moves
        // focus to the next field instead of inserting a tab character;
        // auto-indent takes over the indenting work Tab no longer does.
        gtk_text_view_set_accepts_tab(source_view.cast(), GFALSE);
        gtk_source_view_set_auto_indent(source_view.cast(), GTRUE);
        widget::set_enum_named(source_view.cast(), c"wrap-mode", GTK_WRAP_WORD_CHAR);
        gtk_widget_set_vexpand(source_view, GTRUE);
        let source_label = gtk_label_new_with_mnemonic(translate_static(N_(c"_Script:")));
        gtk_label_set_xalign(source_label.cast(), 0.0);
        gtk_label_set_mnemonic_widget(source_label.cast(), source_view);
        gtk_box_pack_start(content.cast(), source_label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(content.cast(), source_view, GTRUE, GTRUE, 0);
        let buffer = gtk_text_view_get_buffer(source_view.cast());
        highlight::set_sieve_language(buffer.cast(), &highlight_dir);

        // Item 171b: a themed error underline for the line a local Sieve
        // parse rejects. One anonymous tag, created once and kept for the
        // page's whole life; `on_script_changed` applies and removes it.
        let error_tag = gtk_text_tag_new(ptr::null());
        widget::set_enum_named(
            error_tag.cast(),
            c"underline",
            widget::PANGO_UNDERLINE_ERROR,
        );
        gtk_text_tag_table_add(gtk_text_buffer_get_tag_table(buffer), error_tag);
        // The tag table keeps its own reference, so the tag goes with the buffer.
        g_object_unref(error_tag.cast());
        g_signal_connect_data(
            buffer.cast(),
            c"changed".as_ptr(),
            gcallback(on_script_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );

        // Item 171c: the completion popup. A plain `GTK_WINDOW_POPUP`,
        // built once and kept hidden until Ctrl+Space. It never accepts
        // the window manager's own input focus, so every key still
        // reaches `on_source_key_press` below, the one place that reads
        // and writes the popup's own state.
        let completion_window = gtk_window_new(GTK_WINDOW_POPUP);
        gtk_window_set_accept_focus(completion_window.cast(), GFALSE);
        widget::set_accessible_role(completion_window.cast(), evo_sys::ATK_ROLE_LIST);
        widget::set_accessible_name(completion_window.cast(), &translate(COMPLETION_LIST_NAME));
        let completion_list = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
        gtk_container_add(completion_window.cast(), completion_list);
        g_signal_connect_data(
            source_view.cast(),
            c"key-press-event".as_ptr(),
            gcallback(
                on_source_key_press
                    as unsafe extern "C" fn(*mut GObject, *mut GdkEventKey, gpointer) -> gboolean,
            ),
            page.cast(),
            None,
            0,
        );

        // The managed script's rules (step B of D3), shown instead of the
        // text view while it parses and the user has not forced text mode.
        let rules_box = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        gtk_box_pack_start(content.cast(), rules_box, GTRUE, GTRUE, 0);

        let mut rule_types = [G_TYPE_STRING, G_TYPE_STRING];
        let rules_store = gtk_list_store_newv(2, rule_types.as_mut_ptr());
        let rules_view = gtk_tree_view_new_with_model(rules_store.cast::<GtkTreeModel>());
        // SAFETY: as for the script list's store above: the view owns the
        // only remaining reference once this one is released.
        g_object_unref(rules_store.cast());
        gtk_tree_view_set_headers_visible(rules_view.cast(), GTRUE);
        widget::set_accessible_name(rules_view.cast(), &translate(RULE_LIST_NAME));
        add_text_column(rules_view, N_(c"Enabled"), RULE_COLUMN_ENABLED, false);
        add_text_column(rules_view, N_(c"Name"), RULE_COLUMN_NAME, true);
        gtk_widget_set_size_request(rules_view, -1, 160);
        gtk_widget_set_hexpand(rules_view, GTRUE);
        gtk_widget_set_vexpand(rules_view, GTRUE);
        gtk_box_pack_start(rules_box.cast(), rules_view, GTRUE, GTRUE, 0);

        let rule_selection = gtk_tree_view_get_selection(rules_view.cast());
        gtk_tree_selection_set_mode(rule_selection, GTK_SELECTION_BROWSE);

        let rule_buttons = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
        gtk_box_pack_start(rules_box.cast(), rule_buttons, GFALSE, GFALSE, 0);
        let rule_add = add_button(page, rule_buttons, RULE_ADD_LABEL, on_rule_add);
        let rule_edit = add_button(page, rule_buttons, RULE_EDIT_LABEL, on_rule_edit);
        let rule_remove = add_button(page, rule_buttons, N_(c"Rem_ove"), on_rule_remove);
        let rule_up = add_button(page, rule_buttons, N_(c"Move _Up"), on_rule_up);
        let rule_down = add_button(page, rule_buttons, N_(c"Move Do_wn"), on_rule_down);
        let rule_enable = add_button(page, rule_buttons, N_(c"E_nable"), on_rule_enable);
        let rule_disable = add_button(page, rule_buttons, N_(c"Disa_ble"), on_rule_disable);

        for control in [
            add,
            rename,
            remove,
            activate,
            deactivate,
            check,
            external_edit,
            source_view,
            edit_as_text,
            rule_add,
            rule_edit,
            rule_remove,
            rule_up,
            rule_down,
            rule_enable,
            rule_disable,
        ] {
            gtk_widget_set_sensitive(control, GFALSE);
        }
        gtk_widget_show_all(page.cast());
        gtk_widget_set_visible(rules_box, GFALSE);

        g_signal_connect_data(
            selection.cast(),
            c"changed".as_ptr(),
            gcallback(on_selection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            rule_selection.cast(),
            c"changed".as_ptr(),
            gcallback(on_rule_selection_changed as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
        g_signal_connect_data(
            edit_as_text.cast(),
            c"toggled".as_ptr(),
            gcallback(on_edit_as_text_toggled as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );

        // Item 180(c): watch the shell's online state, so a page already
        // open and loaded notices the user going offline at once instead
        // of only on the next write. No shell instance (a headless test,
        // or none started yet) leaves both ids at 0: nothing to watch,
        // nothing for `Drop` to disconnect later.
        let shell = crate::link::default_shell();
        let (shell_online_handler, shell_network_handler) = if shell.is_null() {
            (0, 0)
        } else {
            (
                g_signal_connect_data(
                    shell.cast(),
                    c"notify::online".as_ptr(),
                    gcallback(
                        page_load::on_shell_online_changed::<FiltersPage>
                            as unsafe extern "C" fn(*mut GObject, gpointer, gpointer),
                    ),
                    page.cast(),
                    None,
                    0,
                ),
                g_signal_connect_data(
                    shell.cast(),
                    c"notify::network-available".as_ptr(),
                    gcallback(
                        page_load::on_shell_online_changed::<FiltersPage>
                            as unsafe extern "C" fn(*mut GObject, gpointer, gpointer),
                    ),
                    page.cast(),
                    None,
                    0,
                ),
            )
        };

        STATE.set(
            page,
            PageState {
                destroyed: Cell::new(false),
                ui: RefCell::new(UiState {
                    link: None,
                    form: FiltersForm::default(),
                    cache: None,
                    showing: None,
                    rules: None,
                    force_text: false,
                    syncing: false,
                    store,
                    view,
                    source_label,
                    source_view,
                    buffer,
                    status,
                    add,
                    rename,
                    remove,
                    activate,
                    deactivate,
                    check,
                    external_edit,
                    edit_as_text,
                    rules_box,
                    rules_store,
                    rules_view,
                    rule_add,
                    rule_edit,
                    rule_remove,
                    rule_up,
                    rule_down,
                    rule_enable,
                    rule_disable,
                    check_generation: 0,
                    error_tag,
                    validate_timeout: 0,
                    saving_text: false,
                    submitting: false,
                    save_waits: false,
                    busy: false,
                    in_dialog: false,
                    completion_window,
                    completion_list,
                    completion_candidates: Vec::new(),
                    completion_selected: 0,
                    suppress_next_auto_complete: false,
                    offline: false,
                    load: LoadWait::default(),
                    shell: shell.cast(),
                    shell_online_handler,
                    shell_network_handler,
                    external_editor_session: None,
                }),
            },
        );

        // The state above outlives the children of the page: it is qdata,
        // and GObject frees qdata in finalize, not in dispose. Thus the
        // destroy releases what points outside the widget tree.
        g_signal_connect_data(
            page.cast(),
            c"destroy".as_ptr(),
            gcallback(on_page_destroy as unsafe extern "C" fn(*mut GObject, gpointer)),
            page.cast(),
            None,
            0,
        );
    }
}

/// Adds one button to `box_` and connects `handler` to its `clicked`
/// signal. The data pointer of the connection is `page`, which GTK hands
/// back to the handler.
///
/// # Safety
///
/// `box_` must be a live `GtkBox` inside `page`, a live page. The button
/// is a descendant of the page, so the page outlives it.
unsafe fn add_button(
    page: *mut GObject,
    box_: *mut GtkWidget,
    label: &'static CStr,
    handler: unsafe extern "C" fn(*mut GObject, gpointer),
) -> *mut GtkWidget {
    // SAFETY: the button is new, and the box owns it.
    unsafe {
        let button = gtk_button_new_with_mnemonic(translate_static(label));
        gtk_box_pack_start(box_.cast(), button, GFALSE, GFALSE, 0);
        g_signal_connect_data(
            button.cast(),
            c"clicked".as_ptr(),
            gcallback(handler),
            page.cast(),
            None,
            0,
        );
        button
    }
}

/// Makes the registered page for the account of `connect_source` and starts
/// its load, as [`crate::vacation::page::create`] does.
///
/// # Safety
///
/// `connect_source` must be a valid `ESource`. Call on the main loop. The
/// page keeps a reference to the source.
pub unsafe fn create(connect_source: *mut ESource) -> *mut EMailConfigPage {
    // SAFETY: the contract of this function.
    unsafe { page_load::create::<FiltersPage>(connect_source) }
}

impl LoadedPage for FiltersPage {
    type State = UiState;
    type Loaded = (Arc<AccountLink>, Loaded);
    /// The slot of the cold-start cache: the cache directory and the UID of
    /// the account source. `None` for a source with no UID, which skips the
    /// cache.
    type Context = Option<(PathBuf, String)>;

    const NAME: &'static CStr = NAME;
    const LOG_NAME: &'static str = "filters";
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

    unsafe fn context(source: &SendSource) -> Self::Context {
        // SAFETY: `source` is a live source. The main loop reads the UID
        // before the worker thread gets the source.
        let uid = unsafe { read_string(e_source_get_uid(source.as_ptr())) };
        uid.map(|uid| (cache::cache_dir(), uid))
    }

    fn load(link: AccountLink) -> Result<Self::Loaded, String> {
        io::load(&link).map(|loaded| (Arc::new(link), loaded))
    }

    /// A successful load also saves the scripts to the cold-start cache.
    unsafe fn fill(
        _page: *mut GObject,
        cell: &RefCell<UiState>,
        (link, loaded): Self::Loaded,
        cache: &Self::Context,
    ) -> bool {
        if !link.features.sieve {
            return false;
        }
        {
            let mut ui = cell.borrow_mut();
            ui.cache.clone_from(cache);
            ui.show_loaded(loaded);
            ui.link = Some(link);
            // An earlier offline answer can have locked the page.
            ui.offline = false;
        }
        // SAFETY: the widgets are live children of the page, and no borrow
        // is held across the GTK calls inside.
        unsafe {
            set_status(cell, "", StatusKind::Info);
            refresh(cell);
        }
        true
    }

    /// Shows the scripts of the cold-start cache read-only, if the cache has
    /// them, with the offline note.
    unsafe fn show_offline_load(cell: &RefCell<UiState>, cache: &Self::Context) {
        let cached = cache.as_ref().and_then(|(dir, uid)| cache::load(dir, uid));
        // SAFETY: as `fill`.
        unsafe {
            if let Some(scripts) = cached {
                {
                    let mut ui = cell.borrow_mut();
                    ui.form = FiltersForm::from_cached(&scripts);
                    ui.offline = true;
                }
                set_status(cell, &translate(OFFLINE), StatusKind::Warning);
                refresh(cell);
            } else {
                set_status(cell, &translate(OFFLINE), StatusKind::Warning);
            }
        }
    }

    /// Flushes the buffer into the form first, so going offline never loses
    /// a keystroke made just before it. Then redraws through
    /// [`show_selected`], whose own sensitivity computation clears every
    /// control while [`UiState::offline`] is set, and sets or clears the
    /// offline note.
    unsafe fn show_offline(page: *mut GObject, cell: &RefCell<UiState>, offline: bool) {
        let (note, kind) = if offline {
            (translate(OFFLINE), StatusKind::Warning)
        } else {
            (String::new(), StatusKind::Info)
        };
        // SAFETY: as `show_selected`.
        unsafe {
            flush(cell);
            show_selected(cell);
            set_status(cell, &note, kind);
        }
        if !offline && std::mem::take(&mut cell.borrow_mut().save_waits) {
            // SAFETY: the page is live, per the contract of this method.
            unsafe { restart_validate_timeout(cell, page.cast()) };
        }
    }
}

#[cfg(test)]
unsafe fn start_load(page: *mut GObject) {
    // SAFETY: the contract of `page_load::start_load`.
    unsafe { page_load::start_load::<FiltersPage>(page) }
}

/// `cache` is the slot of the cold-start cache, or `None` for a test that
/// does not use it.
#[cfg(test)]
unsafe fn apply_outcome(
    page: *mut GObject,
    outcome: LoadOutcome<(Arc<AccountLink>, Loaded)>,
    cache: Option<(&Path, &str)>,
) {
    let cache = cache.map(|(dir, uid)| (dir.to_path_buf(), uid.to_owned()));
    // SAFETY: the contract of `page_load::apply_outcome`.
    unsafe { page_load::apply_outcome::<FiltersPage>(page, outcome, &cache) }
}

#[cfg(test)]
unsafe fn apply_offline_change(page: *mut GObject, offline: bool) {
    // SAFETY: the contract of `page_load::apply_offline_change`.
    unsafe { page_load::apply_offline_change::<FiltersPage>(page, offline) }
}

/// Rebuilds the list from the form, then shows the selected script.
///
/// # Safety
///
/// `cell` must be the state of a live page, on the main thread. No borrow
/// of it may be held.
unsafe fn refresh(cell: &RefCell<UiState>) {
    let (store, view, rows, selected) = {
        let ui = cell.borrow();
        let rows: Vec<(String, bool)> = ui
            .form
            .entries()
            .iter()
            .map(|entry| (row_label(entry), entry.active))
            .collect();
        (ui.store, ui.view, rows, ui.form.selected())
    };

    // Rewriting the store moves the cursor, which emits "changed" on the
    // selection. That handler would read the widgets back into the form in
    // the middle of this rebuild, so it stands down while this flag is set.
    cell.borrow_mut().syncing = true;
    // SAFETY: the store and the view are live children of the page, and no
    // borrow of `cell` is held here.
    unsafe {
        gtk_list_store_clear(store);
        for (name, active) in &rows {
            let active = if *active {
                translate(ACTIVE_MARK)
            } else {
                String::new()
            };
            append_row(store, COLUMN_NAME, name, COLUMN_ACTIVE, &active);
        }
        if let Some(row) = selected {
            set_cursor(view, row);
        }
    }
    cell.borrow_mut().syncing = false;

    // SAFETY: as above.
    unsafe { show_selected(cell) };
}

/// What one call to [`show_selected`] renders: computed once from the form
/// and the staged [`RulesEditor`], then applied to the widgets with no
/// borrow of the state held.
struct ShowPlan {
    script_text: String,
    buttons: Buttons,
    /// True when the managed script parses and the user has not forced text
    /// mode: the rules list replaces the text view.
    want_rules: bool,
    /// The "Edit as text" check button is shown for the managed script only.
    edit_as_text_visible: bool,
    /// Insensitive while the script does not parse: there is no rules view
    /// to switch back to.
    edit_as_text_sensitive: bool,
    edit_as_text_checked: bool,
    /// Set the first time the selection lands on a managed script that does
    /// not parse, so the user learns why rules mode is not available. Later
    /// redraws of the same script leave the status label to whatever the
    /// last action or Check wrote there. Never set once the user has edited
    /// this script's text in this page ([`ScriptEntry::edited_as_text`]): a
    /// text edit made here is not an edit from outside Evolution.
    status_note: Option<&'static CStr>,
    rule_rows: Vec<(String, String)>,
    rule_selected: Option<usize>,
    rule_buttons: rule_form::RuleButtons,
    /// Item 180(c): true while the shell is offline. Every sensitivity flag
    /// below is cleared when this is set, so a selection change made while
    /// offline (which runs this same plan) cannot re-enable a control
    /// [`page_load::apply_offline_change`] just disabled.
    offline: bool,
    /// True while a button write is in flight: as `offline`, and the list is
    /// insensitive too.
    busy: bool,
    /// True while the debounce save of the script text is in flight. The
    /// six script buttons are insensitive; the editor stays usable.
    saving_text: bool,
    /// Item 180(d): true while an external editor session is open on any
    /// row. The external editor button is insensitive while this is set, so
    /// only one session can ever be open at a time.
    external_editor_open: bool,
}

/// Item 180(b): true when the external-edit banner ([`EXTERNAL_EDIT`]) should
/// show. Only the first time the selection lands on a managed script that
/// does not parse as rules; a text edit made in this page clears it for
/// good, since that edit is not one from outside Evolution.
fn show_external_edit_note(
    script_changed: bool,
    is_managed: bool,
    can_parse: bool,
    edited_as_text: bool,
) -> bool {
    script_changed && is_managed && !can_parse && !edited_as_text
}

/// Puts the selected script's source in the text view, or the managed
/// script's rules in the rules list, and sets the sensitivity of every
/// control.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn show_selected(cell: &RefCell<UiState>) {
    let plan = {
        let mut ui = cell.borrow_mut();
        let row = ui.form.selected();
        let script_changed = ui.showing != row;
        ui.showing = row;
        if script_changed {
            ui.force_text = false;
            ui.rules = None;
        }

        let entry = row.and_then(|row| ui.form.entries().get(row));
        let script_text = entry.map(|entry| entry.text.clone()).unwrap_or_default();
        let is_managed =
            entry.is_some_and(|entry| entry.name == MANAGED_SCRIPT_NAME && !entry.protected);
        let edited_as_text = entry.is_some_and(|entry| entry.edited_as_text);
        let has_mailboxid = ui.form.has_mailboxid();
        let parsed = is_managed
            .then(|| rules::format(has_mailboxid).read(&script_text).ok())
            .flatten();
        let can_parse = parsed.is_some();
        if can_parse && !ui.force_text {
            // A reload can bring rules of another client into the same row.
            let stale = ui
                .rules
                .as_ref()
                .is_none_or(|editor| Some(editor.rules()) != parsed.as_deref());
            if stale {
                ui.rules = parsed.map(RulesEditor::from_rules);
            }
        } else {
            ui.rules = None;
        }
        let want_rules = ui.rules.is_some();

        let rule_rows = ui
            .rules
            .as_ref()
            .map(|editor| {
                editor
                    .rules()
                    .iter()
                    .map(|rule| {
                        let enabled = if rule.enabled {
                            translate(ACTIVE_MARK)
                        } else {
                            String::new()
                        };
                        (enabled, shown_name(&rule.name))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let rule_selected = ui.rules.as_ref().and_then(RulesEditor::selected);
        let rule_buttons = ui
            .rules
            .as_ref()
            .map(RulesEditor::buttons)
            .unwrap_or_default();

        ShowPlan {
            script_text,
            buttons: ui.form.buttons(),
            want_rules,
            edit_as_text_visible: is_managed,
            edit_as_text_sensitive: is_managed && can_parse,
            edit_as_text_checked: is_managed && (!can_parse || ui.force_text),
            status_note: (!ui.offline
                && show_external_edit_note(script_changed, is_managed, can_parse, edited_as_text))
            .then_some(EXTERNAL_EDIT),
            rule_rows,
            rule_selected,
            rule_buttons,
            offline: ui.offline,
            busy: ui.busy,
            saving_text: ui.saving_text,
            external_editor_open: ui.external_editor_session.is_some(),
        }
    };

    // A button write locks the page as offline does.
    let locked = plan.offline || plan.busy;
    let (
        view,
        buffer,
        source_label,
        source_view,
        external_edit,
        edit_as_text,
        rules_box,
        rules_store,
        rules_view,
        script_controls,
        rule_controls,
    ) = {
        let ui = cell.borrow();
        (
            ui.view,
            ui.buffer,
            ui.source_label,
            ui.source_view,
            ui.external_edit,
            ui.edit_as_text,
            ui.rules_box,
            ui.rules_store,
            ui.rules_view,
            [
                ui.add,
                ui.rename,
                ui.remove,
                ui.activate,
                ui.deactivate,
                ui.check,
            ],
            [
                ui.rule_add,
                ui.rule_edit,
                ui.rule_remove,
                ui.rule_up,
                ui.rule_down,
                ui.rule_enable,
                ui.rule_disable,
            ],
        )
    };

    // SAFETY: every widget above is a live child of the page, and no borrow
    // of `cell` is held across these calls.
    unsafe {
        let script_sensitive = [
            plan.buttons.add,
            plan.buttons.rename,
            plan.buttons.remove,
            plan.buttons.activate,
            plan.buttons.deactivate,
            plan.buttons.check,
        ];
        for (control, on) in script_controls.iter().zip(script_sensitive) {
            gtk_widget_set_sensitive(*control, flag(on && !locked && !plan.saving_text));
        }
        gtk_widget_set_sensitive(view, flag(!plan.busy));

        gtk_widget_set_visible(source_label, flag(!plan.want_rules));
        gtk_widget_set_visible(source_view, flag(!plan.want_rules));
        gtk_widget_set_sensitive(
            source_view,
            flag(!plan.want_rules && plan.buttons.edit && !locked),
        );
        gtk_text_view_set_editable(source_view.cast(), flag(plan.buttons.edit && !locked));
        gtk_widget_set_sensitive(
            external_edit,
            flag(!plan.want_rules && plan.buttons.edit && !locked && !plan.external_editor_open),
        );
        let wanted = if plan.want_rules {
            String::new()
        } else {
            editor_text(&plan.script_text)
        };
        // A write of the same text moves the cursor and emits "changed".
        if get_text(buffer.cast()) != wanted {
            set_text(buffer.cast(), &wanted);
        }

        gtk_widget_set_visible(rules_box, flag(plan.want_rules));
        gtk_widget_set_sensitive(rule_controls[0], flag(plan.want_rules && !locked));
        let rule_sensitive = [
            plan.want_rules,
            plan.want_rules && plan.rule_buttons.edit,
            plan.want_rules && plan.rule_buttons.remove,
            plan.want_rules && plan.rule_buttons.up,
            plan.want_rules && plan.rule_buttons.down,
            plan.want_rules && plan.rule_buttons.enable,
            plan.want_rules && plan.rule_buttons.disable,
        ];
        for (control, on) in rule_controls.iter().zip(rule_sensitive) {
            gtk_widget_set_sensitive(*control, flag(on && !locked));
        }

        gtk_widget_set_visible(edit_as_text, flag(plan.edit_as_text_visible));
        gtk_widget_set_sensitive(edit_as_text, flag(plan.edit_as_text_sensitive && !locked));

        // Rewriting the rules store moves its cursor, which emits "changed"
        // on its selection, and `set_bool` below emits "toggled" when the
        // value changes. Both handlers stand down while this flag is set, as
        // the script list's own rewrite in `refresh` already relies on.
        cell.borrow_mut().syncing = true;
        set_bool(edit_as_text.cast(), plan.edit_as_text_checked);
        gtk_list_store_clear(rules_store);
        for (enabled, name) in &plan.rule_rows {
            append_row(
                rules_store,
                RULE_COLUMN_ENABLED,
                enabled,
                RULE_COLUMN_NAME,
                name,
            );
        }
        if let Some(row) = plan.rule_selected {
            set_cursor(rules_view, row);
        }
        cell.borrow_mut().syncing = false;

        if let Some(note) = plan.status_note {
            set_status(cell, &translate(note), StatusKind::Info);
        }
    }
}

/// `text` as the editor shows it. GTK ends a text at a NUL, thus the editor
/// shows U+FFFD for each NUL.
fn editor_text(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

/// Copies the text view back into the script it belongs to. Every action
/// calls this first, because the page's own buffer signal (item 171b) only
/// debounces a local syntax check, not staging into the form. A no-op while
/// rules mode shows the managed script: its text is not the buffer's, and
/// the buffer holds nothing to lose.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn flush(cell: &RefCell<UiState>) {
    let (buffer, showing) = {
        let ui = cell.borrow();
        if ui.rules.is_some() {
            return;
        }
        (ui.buffer, ui.showing)
    };
    let Some(row) = showing else {
        return;
    };
    // SAFETY: the buffer is a live child of the page, and no borrow is held.
    let text = unsafe { get_text(buffer.cast()) };
    let unedited = |entry: &ScriptEntry| editor_text(&entry.text) == text;
    if cell.borrow().form.entries().get(row).is_some_and(unedited) {
        return;
    }
    // A script the vacation responder owns refuses the write, which is the
    // wanted answer: its text view is read-only anyway.
    let _ = cell.borrow_mut().form.set_text(row, &text);
}

/// The `changed` handler of the text-mode editor's buffer (item 171b). Every
/// edit restarts a debounce timeout; only the last edit in a burst runs the
/// local Sieve parse.
///
/// # Safety
///
/// The GLib signal system calls this with the page as the data pointer.
unsafe extern "C" fn on_script_changed(_buffer: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::script-changed", (), || {
        // SAFETY: the page is live, because its buffer emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the page is live, as above.
        unsafe { restart_validate_timeout(cell, page) };
    });
}

/// Starts the debounce timeout of [`on_validate_timeout`] again.
///
/// # Safety
///
/// `cell` is the state of the live page `page`. No borrow of it is held.
unsafe fn restart_validate_timeout(cell: &RefCell<UiState>, page: gpointer) {
    let pending = std::mem::replace(&mut cell.borrow_mut().validate_timeout, 0);
    // SAFETY: `pending` is a source id this page added, not yet fired (it
    // would have cleared the field itself). The page is live; the new timeout
    // fires on this same main loop, or this page's `Drop` cancels it first.
    let id = unsafe {
        if pending != 0 {
            g_source_remove(pending);
        }
        g_timeout_add(
            VALIDATE_DEBOUNCE_MS,
            Some(on_validate_timeout as unsafe extern "C" fn(gpointer) -> gboolean),
            page,
        )
    };
    cell.borrow_mut().validate_timeout = id;
}

/// The debounce timeout `on_script_changed` schedules. Runs the local Sieve
/// parse over the whole script and marks the line of its first problem, if
/// any, with a themed error underline and a tooltip of the message, drives
/// completion while typing (item 180(e)), and, on a script that parses,
/// saves its text (item 180(a), [`maybe_save_text`]). Fires at most once per
/// burst of edits.
///
/// # Safety
///
/// `page` is the data pointer `on_script_changed` gave `g_timeout_add`.
unsafe extern "C" fn on_validate_timeout(page: gpointer) -> gboolean {
    guard("JmapFiltersPage::validate-timeout", G_SOURCE_REMOVE, || {
        let page = page.cast::<GObject>();
        // SAFETY: the page is live: this callback runs on the main loop this
        // page's own `Drop` cancels it from before it is freed.
        let Some(cell) = (unsafe { state(page) }) else {
            return G_SOURCE_REMOVE;
        };
        // The timeout fired: it is no longer pending.
        cell.borrow_mut().validate_timeout = 0;
        // SAFETY: as `run_pending_validation`.
        unsafe { run_pending_validation(cell, page, AutoComplete::Drive) };
        G_SOURCE_REMOVE
    })
}

/// Whether [`run_pending_validation`] drives the completion popup.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AutoComplete {
    /// The debounce of typing fired: open or refresh the popup.
    Drive,
    /// A Check click ran the debounce: leave the popup as it is.
    Skip,
}

/// The local Sieve parse and, on a clean script, instant-apply save (item
/// 180(a)) that a fired debounce timeout runs. `on_check` (item 192 R7)
/// shares this: a Check click cancels the pending debounce timer, but runs
/// this at once instead of only dropping it, so the edit is not lost until
/// the next keystroke re-arms the debounce. With [`AutoComplete::Skip`], the
/// popup does not open, because a click is not typing.
///
/// # Safety
///
/// `cell` is the state of the live page `page` points to.
unsafe fn run_pending_validation(
    cell: &RefCell<UiState>,
    page: *mut GObject,
    auto_complete: AutoComplete,
) {
    let (buffer, source_view, error_tag) = {
        let ui = cell.borrow();
        (ui.buffer, ui.source_view, ui.error_tag)
    };
    // SAFETY: every widget is a live child of the page, and no borrow of
    // `cell` is held across these calls.
    let blocked = unsafe {
        let text = get_text(buffer.cast());
        let mut start = GtkTextIter::default();
        let mut end = GtkTextIter::default();
        gtk_text_buffer_get_start_iter(buffer, &mut start);
        gtk_text_buffer_get_end_iter(buffer, &mut end);
        gtk_text_buffer_remove_tag(buffer, error_tag, &start, &end);
        let problem = validate::find_problem(&text);
        match &problem {
            Some(problem) => {
                let line = problem.line.saturating_sub(1) as c_int;
                let mut line_start = GtkTextIter::default();
                gtk_text_buffer_get_iter_at_line(buffer, &mut line_start, line);
                let mut line_end = line_start;
                gtk_text_iter_forward_to_line_end(&mut line_end);
                gtk_text_buffer_apply_tag(buffer, error_tag, &line_start, &line_end);
                let message = cstring_lossy(&problem.message);
                gtk_widget_set_tooltip_text(source_view.cast(), message.as_ptr());
            }
            None => gtk_widget_set_tooltip_text(source_view.cast(), ptr::null()),
        }
        problem.is_some() && shown_text_is_edited(cell, &text)
    };
    // Item 180(e): the same debounce also drives completion while typing,
    // with no Ctrl+Space needed. `show_completion_for_word` refreshes the
    // popup for the word now under the cursor; if that word is too short or
    // matches nothing, close whatever the last edit left open rather than
    // show a stale list. `accept_completion`'s own replacement is a buffer
    // edit too, and arms this same debounce; its flag skips this one firing
    // so Tab or Enter does not reopen the popup on the word it just
    // completed.
    let suppress = std::mem::replace(&mut cell.borrow_mut().suppress_next_auto_complete, false);
    if !suppress && auto_complete == AutoComplete::Drive {
        // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
        unsafe {
            if !show_completion_for_word(cell, AUTO_COMPLETE_MIN_CHARS) {
                close_completion(cell);
            }
        }
    }
    // Item 180(a)'s last open row: a script that parses locally also gets
    // its text saved now, instead of only on the account editor's OK. The
    // debounce is the chosen trigger over "leaving the script": it needs no
    // new signal connection and already fires on every pause in typing, so
    // a script left open and untouched still saves.
    if !blocked {
        // SAFETY: `cell` is the state of the live page that `page` points to.
        unsafe { maybe_save_text(cell, page) };
    }
}

/// Whether `text`, the text of the editor, differs from the loaded text of
/// the shown script. A problem in a script that the user did not edit must
/// not stop the save of another script.
fn shown_text_is_edited(cell: &RefCell<UiState>, text: &str) -> bool {
    let ui = cell.borrow();
    ui.showing
        .and_then(|row| ui.form.entries().get(row))
        .is_none_or(|entry| editor_text(entry.original_text()) != text)
}

/// Saves the script text at the earliest safe point (item 180(a)) instead of
/// waiting for the account editor's OK: [`on_validate_timeout`] calls this
/// once the local Sieve parse finds no problem. The server's own validation
/// inside [`io::save`] (through [`io::activate_now`]) still decides whether
/// anything is written, so a script invalid only server-side (RFC 9661
/// Section 2.5) is refused the same way the Check button refuses it, and
/// the buffer keeps the user's text either way: nothing here reverts it.
///
/// Reuses [`io::activate_now`]'s write-and-reload round trip, the same one
/// the Activate, Deactivate, Rename, Add and Remove buttons use, so any
/// other change already staged on another row saves at the same time, same
/// as those buttons do today.
///
/// # Safety
///
/// `cell` is the state of the live page `page` points to.
unsafe fn maybe_save_text(cell: &RefCell<UiState>, page: *mut GObject) {
    let in_flight = {
        let ui = cell.borrow();
        ui.saving_text || ui.busy || ui.submitting || ui.in_dialog
    };
    if in_flight {
        // An earlier save, a button write or a submit is still in
        // flight, or a dialog is open: reschedule instead of dropping this
        // edit, so it is retried once that one answers.
        // SAFETY: `page` is live for the duration of this call; the timeout
        // either fires on this same main loop while it still is, or this
        // page's `Drop` cancels it first.
        let id = unsafe {
            g_timeout_add(
                VALIDATE_DEBOUNCE_MS,
                Some(on_validate_timeout as unsafe extern "C" fn(gpointer) -> gboolean),
                page.cast(),
            )
        };
        cell.borrow_mut().validate_timeout = id;
        return;
    }
    // SAFETY: the widgets are live, and no borrow is held.
    unsafe { flush(cell) };
    if cell.borrow().offline {
        // The text stays in the form. `show_offline` starts the save again.
        cell.borrow_mut().save_waits = true;
        return;
    }
    let Some(row) = cell.borrow().form.selected() else {
        return;
    };
    let planned = {
        let ui = cell.borrow();
        (ui.link.clone(), ui.form.plan())
    };
    let (link, plan) = match planned {
        (_, Ok(None)) | (None, Ok(Some(_))) => return,
        (_, Err(reason)) => {
            // SAFETY: as above.
            unsafe { set_status(cell, &reason, StatusKind::Error) };
            return;
        }
        (Some(link), Ok(Some(plan))) => (link, plan),
    };

    let name = cell
        .borrow()
        .form
        .entries()
        .get(row)
        .map(|entry| entry.name.clone())
        .unwrap_or_default();
    // Item 182(c): the script text passed its local parse and is about to
    // write (vs. staying only staged in the buffer, the earlier returns
    // above). The script's own body never appears in a trace line, only
    // its name.
    tracing::trace!(script = name, "filters: script text write started");

    // The texts that this save sends. The answer compares them with the form
    // to find an edit that the user made during the save.
    let sent: Vec<(String, String)> = cell
        .borrow()
        .form
        .entries()
        .iter()
        .map(|entry| (entry.name.clone(), entry.text.clone()))
        .collect();
    cell.borrow_mut().saving_text = true;
    // A Check click racing this same save must not have its own answer
    // overwritten by this save's reply landing later, and the reverse:
    // whichever of the two started last wins the status label.
    let generation = cell.borrow_mut().begin_check();
    // SAFETY: the widgets are live, and no borrow is held.
    unsafe {
        set_script_controls_sensitive(cell, false);
        set_status(cell, &translate(SAVING_TEXT), StatusKind::Info);
    }

    let work = move || io::activate_now(&link, &plan);
    let finish = move |page: *mut GObject, outcome: Result<ActivateOutcome, String>| {
        // SAFETY: `with_strong` gives the live page.
        let Some(cell) = (unsafe { state(page) }) else {
            return;
        };
        cell.borrow_mut().saving_text = false;
        // The user can type during the save. Put that text in the form
        // before a branch below draws the form again.
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        // A newer Check or save started after this one: its reply is stale.
        let current = cell.borrow().check_is_current(generation);
        match outcome {
            Ok(ActivateOutcome::Reloaded(loaded, saved)) => {
                tracing::trace!(script = name, "filters: script text written");
                // The selection and the edits that are newer than this save.
                let (selected_name, newer) = {
                    let ui = cell.borrow();
                    let entries = ui.form.entries();
                    let selected_name = ui
                        .form
                        .selected()
                        .and_then(|row| entries.get(row))
                        .map(|entry| entry.name.clone());
                    let newer: Vec<(String, String)> = entries
                        .iter()
                        .filter(|entry| {
                            sent.iter()
                                .any(|(name, text)| *name == entry.name && *text != entry.text)
                        })
                        .map(|entry| (entry.name.clone(), entry.text.clone()))
                        .collect();
                    (selected_name, newer)
                };
                let mut ui = cell.borrow_mut();
                ui.take_saved(saved);
                // Another client changed a script that the user edits. The
                // page keeps the state of its own save, thus the server
                // refuses the next save and nothing is lost.
                if !changed_elsewhere(&ui.form, &loaded, &newer) {
                    take_reload(&mut ui, loaded, selected_name, newer);
                }
                drop(ui);
                // SAFETY: as above.
                unsafe {
                    if current {
                        set_status(cell, "", StatusKind::Info);
                    }
                    refresh(cell);
                }
            }
            Ok(ActivateOutcome::WrittenReloadFailed { reason, saved }) => {
                cell.borrow_mut().take_saved(saved);
                tracing::trace!(script = name, "filters: script text written");
                let text = translate_with(SAVE_TEXT_RELOAD_FAILED, &[&reason]);
                // SAFETY: as above.
                unsafe {
                    if current {
                        set_status(cell, &text, StatusKind::Error);
                    }
                    refresh(cell);
                }
            }
            Err(reason) => {
                tracing::trace!(script = name, "filters: script text write failed");
                {
                    // The connection can end during the save. Then the text
                    // goes out after the reconnect.
                    let mut ui = cell.borrow_mut();
                    ui.save_waits |= ui.offline;
                }
                let text = translate_with(SAVE_TEXT_FAILED, &[&reason]);
                // SAFETY: as above.
                unsafe {
                    if current {
                        set_status(cell, &text, StatusKind::Error);
                    }
                    refresh(cell);
                }
            }
        }
    };
    // SAFETY: `page` is live, the same invariant `on_validate_timeout` relies
    // on: this page's own `Drop` cancels the debounce before freeing it, and
    // this call runs from that debounce.
    unsafe { dispatch::spawn_for(page, work, finish) };
}

/// Whether `loaded` holds a different text than `form` knows for one of the
/// scripts in `newer`, or does not hold that script.
fn changed_elsewhere(form: &FiltersForm, loaded: &Loaded, newer: &[(String, String)]) -> bool {
    newer.iter().any(|(name, _)| {
        let known = form.entries().iter().find(|entry| entry.name == *name);
        let theirs = loaded.scripts.iter().find(|s| s.script.name == *name);
        known.map(ScriptEntry::original_text) != theirs.map(|script| script.text.as_str())
    })
}

/// Puts the reload of a text save in the form. The selection follows the
/// script named `selected_name`, and `newer` holds the texts that the user
/// typed during the save.
fn take_reload(
    ui: &mut UiState,
    loaded: Loaded,
    selected_name: Option<String>,
    newer: Vec<(String, String)>,
) {
    ui.show_loaded(loaded);
    if let Some(name) = selected_name {
        let found = ui.form.entries().iter().position(|e| e.name == name);
        ui.form.select(found);
    }
    for (name, text) in newer {
        if let Some(found) = ui.form.entries().iter().position(|e| e.name == name) {
            // The form is dirty again: the next debounce saves it.
            let _ = ui.form.set_text(found, &text);
        }
    }
}

/// Item 171c's completion popup. The text before `iter` on `iter`'s own
/// line, the slice [`completion::word_under_cursor`] wants.
///
/// # Safety
///
/// `buffer` is a live buffer; `iter` is one of its own, valid iters.
unsafe fn line_prefix(buffer: *mut GtkTextBuffer, iter: &GtkTextIter) -> String {
    // SAFETY: per the contract. The returned string is a fresh GLib
    // allocation this call frees through `take_string`.
    unsafe {
        let mut line_start = GtkTextIter::default();
        gtk_text_buffer_get_iter_at_line(buffer, &mut line_start, gtk_text_iter_get_line(iter));
        let raw = gtk_text_buffer_get_text(buffer, &line_start, iter, GFALSE);
        take_string(raw).unwrap_or_default()
    }
}

/// Replaces the identifier word ending at `cursor` with `replacement`,
/// placing the cursor mark right after it (item 171c). The core of
/// [`accept_completion`], factored out so a test can drive it against a
/// bare `GtkTextBuffer` with no display.
///
/// # Safety
///
/// `buffer` is a live buffer; `cursor` is one of its own, valid iters, and
/// nothing else holds a borrow of it.
unsafe fn replace_word_at(buffer: *mut GtkTextBuffer, cursor: &GtkTextIter, replacement: &str) {
    // SAFETY: per the contract. `word`'s characters are all ASCII (see
    // `completion::word_under_cursor`), so its `char` count is exactly how
    // far back to move to reach its first character, with no byte/char
    // distinction to get wrong even though the rest of the line may hold
    // multi-byte UTF-8 this never has to measure.
    unsafe {
        let prefix = line_prefix(buffer, cursor);
        let word = completion::word_under_cursor(&prefix);
        let mut word_start = *cursor;
        gtk_text_iter_backward_chars(&mut word_start, word.chars().count() as c_int);
        let mut cursor_copy = *cursor;
        let text = cstring_lossy(replacement);
        gtk_text_buffer_delete(buffer, &mut word_start, &mut cursor_copy);
        gtk_text_buffer_insert(buffer, &mut word_start, text.as_ptr(), -1);
        gtk_text_buffer_place_cursor(buffer, &word_start);
    }
}

/// Rebuilds the popup's label list from `UiState`'s own candidate list and
/// selection (item 171c). Destroys the previous labels first: GTK has no
/// "replace all children" call, and the list is short enough (at most
/// [`MAX_COMPLETION_ROWS`]) that a full rebuild on every Up/Down keeps this
/// simple. The selected row is marked with a leading arrow, not a colour,
/// so the dark and High Contrast themes keep working (item 174c).
///
/// # Safety
///
/// As [`refresh`].
unsafe fn fill_completion_list(cell: &RefCell<UiState>) {
    let (list, candidates, selected) = {
        let ui = cell.borrow();
        (
            ui.completion_list,
            ui.completion_candidates.clone(),
            ui.completion_selected,
        )
    };
    // SAFETY: `list` is a live child of the page's own completion window;
    // no borrow of `cell` is held across these calls.
    unsafe {
        let children = gtk_container_get_children(list.cast());
        let mut node = children;
        while !node.is_null() {
            gtk_widget_destroy((*node).data.cast());
            node = (*node).next;
        }
        g_list_free(children);
        for (index, candidate) in candidates.iter().enumerate() {
            let marker = if index == selected { "▸ " } else { "  " };
            let label = gtk_label_new(ptr::null());
            gtk_label_set_xalign(label.cast(), 0.0);
            let text = cstring_lossy(&format!("{marker}{}", candidate.text));
            gtk_label_set_text(label.cast(), text.as_ptr());
            widget::set_accessible_role(label.cast(), evo_sys::ATK_ROLE_LIST_ITEM);
            gtk_box_pack_start(list.cast(), label, GFALSE, GFALSE, 0);
        }
        gtk_widget_show_all(list);
    }
}

/// Moves the popup to just below the line `cursor` is on, in screen
/// coordinates (item 171c).
///
/// # Safety
///
/// `source_view` must be mapped. [`show_completion_for_word`] checks this.
unsafe fn position_completion_window(
    window: *mut GtkWidget,
    source_view: *mut GtkWidget,
    cursor: &GtkTextIter,
) {
    // SAFETY: per the contract.
    unsafe {
        let mut location: GdkRectangle = std::mem::zeroed();
        gtk_text_view_get_iter_location(source_view.cast(), cursor, &mut location);
        let mut window_x: c_int = 0;
        let mut window_y: c_int = 0;
        gtk_text_view_buffer_to_window_coords(
            source_view.cast(),
            GTK_TEXT_WINDOW_WIDGET,
            location.x,
            location.y,
            &mut window_x,
            &mut window_y,
        );
        let mut origin_x: c_int = 0;
        let mut origin_y: c_int = 0;
        gdk_window_get_origin(
            gtk_widget_get_window(source_view),
            &mut origin_x,
            &mut origin_y,
        );
        gtk_window_move(
            window.cast(),
            origin_x + window_x,
            origin_y + window_y + location.height,
        );
    }
}

/// The word under the cursor must be at least this many characters before
/// typing on its own opens the completion popup (item 180(e)). Below this,
/// the popup only ever opens from the explicit Ctrl+Space trigger
/// ([`open_completion`], which passes 0 here instead).
const AUTO_COMPLETE_MIN_CHARS: usize = 2;

/// Shows the completion popup for the word under the cursor, if it has at
/// least `min_chars` characters and at least one candidate matches it.
/// Returns whether the popup now shows. Shared by [`open_completion`]
/// (item 171c, Ctrl+Space, `min_chars` 0: any word, even empty, that
/// matches something) and [`on_validate_timeout`] (item 180(e), typing,
/// [`AUTO_COMPLETE_MIN_CHARS`]: never steal keys while the word being typed
/// is still too short to narrow the list usefully).
///
/// # Safety
///
/// As [`refresh`].
unsafe fn show_completion_for_word(cell: &RefCell<UiState>, min_chars: usize) -> bool {
    let (buffer, source_view, extensions) = {
        let ui = cell.borrow();
        (ui.buffer, ui.source_view, ui.form.extensions().to_vec())
    };
    // SAFETY: both widgets are live children of the page; no borrow of
    // `cell` is held across these calls.
    unsafe {
        // A load can write the text while the page is on a hidden tab. The
        // view then has no window to place the popup under.
        if gtk_widget_get_mapped(source_view) == GFALSE {
            return false;
        }
        let mark = gtk_text_buffer_get_insert(buffer);
        let mut cursor = GtkTextIter::default();
        gtk_text_buffer_get_iter_at_mark(buffer, &mut cursor, mark);
        let prefix = line_prefix(buffer, &cursor);
        let word = completion::word_under_cursor(&prefix);
        if word.chars().count() < min_chars {
            return false;
        }
        let matches: Vec<&'static completion::Candidate> =
            completion::candidates(word, &extensions)
                .take(MAX_COMPLETION_ROWS)
                .collect();
        if matches.is_empty() {
            return false;
        }
        tracing::trace!(
            word,
            candidate_count = matches.len(),
            "sieve completion: popup opened"
        );
        {
            let mut ui = cell.borrow_mut();
            ui.completion_candidates = matches;
            ui.completion_selected = 0;
        }
        fill_completion_list(cell);
        let window = cell.borrow().completion_window;
        position_completion_window(window, source_view, &cursor);
        gtk_widget_show_all(window);
        true
    }
}

/// Opens the completion popup near the cursor (item 171c, Ctrl+Space).
/// Does nothing if no candidate matches the word being typed: an empty
/// popup would only be a key away from closing again anyway.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn open_completion(cell: &RefCell<UiState>) {
    // SAFETY: as `show_completion_for_word`'s own contract.
    unsafe { show_completion_for_word(cell, 0) };
}

/// Hides the popup and clears its candidate list (item 171c). Safe to call
/// when it is already hidden.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn close_completion(cell: &RefCell<UiState>) {
    let (window, was_open) = {
        let mut ui = cell.borrow_mut();
        let was_open = !ui.completion_candidates.is_empty();
        ui.completion_candidates.clear();
        ui.completion_selected = 0;
        (ui.completion_window, was_open)
    };
    if was_open {
        tracing::trace!("sieve completion: popup closed");
    }
    // SAFETY: a live child of the page.
    unsafe { gtk_widget_hide(window) };
}

/// Moves the popup's own selection by `delta` rows, wrapping at either end
/// (item 171c, Up/Down). Does nothing if the popup is closed.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn move_completion_selection(cell: &RefCell<UiState>, delta: i32) {
    {
        let mut ui = cell.borrow_mut();
        let len = ui.completion_candidates.len();
        if len == 0 {
            return;
        }
        let selected = ui.completion_selected as i32 + delta;
        ui.completion_selected = selected.rem_euclid(len as i32) as usize;
    }
    // SAFETY: as `fill_completion_list`'s own contract.
    unsafe { fill_completion_list(cell) };
}

/// Replaces the word under the cursor with the selected candidate and
/// closes the popup (item 171c, Tab/Enter).
///
/// # Safety
///
/// As [`refresh`].
unsafe fn accept_completion(cell: &RefCell<UiState>) {
    let accepted = {
        let ui = cell.borrow();
        let buffer = ui.buffer;
        ui.completion_candidates
            .get(ui.completion_selected)
            .map(|candidate| (buffer, candidate.text))
    };
    if let Some((buffer, text)) = accepted {
        tracing::trace!(accepted = text, "sieve completion: candidate accepted");
        cell.borrow_mut().suppress_next_auto_complete = true;
        // SAFETY: `buffer` is a live child of the page.
        unsafe {
            let mark = gtk_text_buffer_get_insert(buffer);
            let mut cursor = GtkTextIter::default();
            gtk_text_buffer_get_iter_at_mark(buffer, &mut cursor, mark);
            replace_word_at(buffer, &cursor, text);
        }
    }
    // SAFETY: as `close_completion`'s own contract.
    unsafe { close_completion(cell) };
}

/// What one key press asks the completion popup to do (item 171c, the
/// Right arrow row added by item 180(e)). Pure dispatch on the keyval and
/// modifiers alone, factored out of [`on_source_key_press`] so a test can
/// drive it with no live `GdkEventKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionKey {
    MoveSelection(i32),
    Accept,
    Close,
    /// Closes the popup and lets the keystroke still reach the buffer.
    CloseAndPropagate,
    Open,
    /// Not a completion key: let the buffer handle it as usual.
    Ignore,
}

// `GDK_KEY_*` are bindgen's own names for `gdk/gdkkeysyms.h`'s macros,
// matched as patterns below: GDK's own mixed-case spelling, not a local
// naming choice to fix.
#[allow(non_upper_case_globals)]
fn completion_key_action(keyval: c_uint, mod_state: c_uint, showing: bool) -> CompletionKey {
    if showing {
        match keyval {
            GDK_KEY_Up => CompletionKey::MoveSelection(-1),
            GDK_KEY_Down => CompletionKey::MoveSelection(1),
            // Right arrow accepts the same way Tab and Enter do (item
            // 180(e)): the popup only ever shows with the cursor right
            // after the word it matched, so there is no "elsewhere" case
            // to tell apart from this one while it is open.
            GDK_KEY_Tab | GDK_KEY_Return | GDK_KEY_Right => CompletionKey::Accept,
            GDK_KEY_Escape => CompletionKey::Close,
            _ => CompletionKey::CloseAndPropagate,
        }
    } else if keyval == GDK_KEY_space && (mod_state & GDK_CONTROL_MASK) != 0 {
        CompletionKey::Open
    } else {
        CompletionKey::Ignore
    }
}

/// The text-mode editor's own `key-press-event` handler (item 171c). While
/// the completion popup is open, Up/Down move its selection, Tab/Enter/
/// Right arrow accepts the selected candidate (item 180(e)), Escape closes
/// it, and any other key closes it without consuming the event, so the
/// keystroke still reaches the buffer normally. While it is closed,
/// Ctrl+Space opens it, and every other key reaches the buffer as usual,
/// Right arrow included.
///
/// # Safety
///
/// The GLib signal system calls this with the page as the data pointer and
/// a live `GdkEventKey` as the event.
unsafe extern "C" fn on_source_key_press(
    _widget: *mut GObject,
    event: *mut GdkEventKey,
    page: gpointer,
) -> gboolean {
    guard("JmapFiltersPage::key-press", GFALSE, || {
        // SAFETY: the view is live, because it emitted the signal.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return GFALSE;
        };
        let mut keyval: c_uint = 0;
        let mut mod_state: c_uint = 0;
        // SAFETY: `event` is the live `GdkEventKey` this signal emission
        // passed. `GdkEventKey` is one member of `GdkEvent`'s own C union,
        // sharing its common header fields, so this cast is the same one
        // every GTK application reading a key event this way makes.
        unsafe {
            gdk_event_get_keyval(event.cast(), &mut keyval);
            gdk_event_get_state(event.cast(), &mut mod_state);
        }
        let showing = !cell.borrow().completion_candidates.is_empty();
        match completion_key_action(keyval, mod_state, showing) {
            CompletionKey::MoveSelection(delta) => {
                // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
                unsafe { move_completion_selection(cell, delta) };
                GTRUE
            }
            CompletionKey::Accept => {
                // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
                unsafe { accept_completion(cell) };
                GTRUE
            }
            CompletionKey::Close => {
                // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
                unsafe { close_completion(cell) };
                GTRUE
            }
            CompletionKey::CloseAndPropagate => {
                // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
                unsafe { close_completion(cell) };
                GFALSE
            }
            CompletionKey::Open => {
                // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
                unsafe { open_completion(cell) };
                GTRUE
            }
            CompletionKey::Ignore => GFALSE,
        }
    })
}

/// `name` as one line, with no character that changes the order of the text.
/// Another client can write any name.
fn shown_name(name: &str) -> String {
    visible_text(name).unwrap_or_else(|| name.to_owned())
}

/// What the Name column shows: the script's name, and for the script the
/// vacation responder owns, a note that this page does not change it.
fn row_label(entry: &ScriptEntry) -> String {
    let name = shown_name(&entry.name);
    if entry.protected {
        translate_with(VACATION_NOTE, &[&name])
    } else {
        name
    }
}

/// Shows `text` in the status bar with the colour and icon of `kind`. An
/// empty `text` hides the bar.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn set_status(cell: &RefCell<UiState>, text: &str, kind: StatusKind) {
    let status = cell.borrow().status;
    // SAFETY: the bar is a live child of the page.
    unsafe { status.set(text, kind) };
}

/// Appends one row of two string columns to a list store: `first` in
/// `first_column`, `second` in `second_column`.
///
/// # Safety
///
/// `store` must be the live two-string-column store of a live page.
unsafe fn append_row(
    store: *mut GtkListStore,
    first_column: c_int,
    first: &str,
    second_column: c_int,
    second: &str,
) {
    let first = cstring_lossy(first);
    let second = cstring_lossy(second);
    let mut columns = [first_column, second_column];
    // SAFETY: a zeroed GValue is `G_VALUE_INIT`, the state `g_value_init`
    // requires. Both values are strings, which the store's two columns hold,
    // and both are released below. NULL as the iterator means "do not report
    // the new row back", which this caller does not need.
    unsafe {
        let mut values: [GValue; 2] = [std::mem::zeroed(), std::mem::zeroed()];
        g_value_init(&mut values[0], G_TYPE_STRING);
        g_value_set_string(&mut values[0], first.as_ptr());
        g_value_init(&mut values[1], G_TYPE_STRING);
        g_value_set_string(&mut values[1], second.as_ptr());
        gtk_list_store_insert_with_valuesv(
            store,
            ptr::null_mut(),
            -1,
            columns.as_mut_ptr(),
            values.as_mut_ptr(),
            2,
        );
        g_value_unset(&mut values[0]);
        g_value_unset(&mut values[1]);
    }
}

/// Moves the cursor of the list to `row`.
///
/// # Safety
///
/// `view` must be the live list of a page, and `row` must exist in it.
unsafe fn set_cursor(view: *mut GtkWidget, row: usize) {
    let Ok(row) = c_int::try_from(row) else {
        return;
    };
    let mut indices = [row];
    // SAFETY: a one-level path for a list store. The path is new, and this
    // function frees it.
    unsafe {
        let path = gtk_tree_path_new_from_indicesv(indices.as_mut_ptr(), 1);
        if path.is_null() {
            return;
        }
        gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
        gtk_tree_path_free(path);
    }
}

/// The `changed` handler of the list selection.
///
/// # Safety
///
/// The GLib signal system calls this. `selection` is the selection of the
/// page's list, and `page` is the data pointer of the connection.
unsafe extern "C" fn on_selection_changed(selection: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::selection-changed", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().syncing {
            return;
        }
        // SAFETY: the widgets are live, and no borrow is held across these.
        unsafe {
            flush(cell);
            let row = selected_row(selection.cast());
            cell.borrow_mut().form.select(row);
            show_selected(cell);
        }
    });
}

/// The `changed` handler of the rules list selection.
///
/// # Safety
///
/// As [`on_selection_changed`], for the rules list.
unsafe extern "C" fn on_rule_selection_changed(selection: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::rule-selection-changed", (), || {
        // SAFETY: the page is live, because its descendant emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().syncing {
            return;
        }
        // SAFETY: the selection is live, and no borrow of `cell` is held
        // across this call.
        let row = unsafe { selected_row(selection.cast()) };
        {
            let mut ui = cell.borrow_mut();
            if let Some(rules) = ui.rules.as_mut() {
                rules.select(row);
            }
        }
        // SAFETY: as above.
        unsafe { show_selected(cell) };
    });
}

/// The `toggled` handler of the "Edit as text" check button.
///
/// # Safety
///
/// The GLib signal system calls this. `page` is the data pointer of the
/// connection: the page of the button.
unsafe extern "C" fn on_edit_as_text_toggled(_button: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::edit-as-text-toggled", (), || {
        // SAFETY: the page is live, because its child emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().syncing {
            return;
        }
        // SAFETY: the widgets are live, and no borrow is held. `flush`
        // writes back a hand edit the user made before the click; it is a
        // no-op while rules mode was showing, so this never overwrites the
        // managed script's text with the hidden, stale buffer.
        unsafe { flush(cell) };
        let checked = {
            let ui = cell.borrow();
            // SAFETY: the check button is a live child of the page.
            unsafe { get_bool(ui.edit_as_text.cast()) }
        };
        {
            let mut ui = cell.borrow_mut();
            ui.force_text = checked;
            // Forces a fresh parse of the current text: turning rules mode
            // back on must not keep an editor built before this toggle.
            ui.rules = None;
        }
        // SAFETY: as above.
        unsafe { show_selected(cell) };
    });
}

unsafe extern "C" fn on_add(_button: *mut GObject, page: gpointer) {
    // SAFETY: the page is live, because its button emitted.
    unsafe {
        dispatch::after_signal(page.cast(), "JmapFiltersPage::add", |page| {
            add_now(page.cast())
        })
    };
}

unsafe extern "C" fn on_rename(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe {
        dispatch::after_signal(page.cast(), "JmapFiltersPage::rename", |page| {
            rename_now(page.cast())
        })
    };
}

unsafe extern "C" fn on_remove(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { remove_now(page) };
}

unsafe extern "C" fn on_activate(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { activate_now(page) };
}

/// Activates the selected script at once instead of staging it for the
/// account editor's OK (item 180(a)): stages the activation, writes the
/// account's current plan on a worker thread, and reloads the list from the
/// server, the same worker round trip the Delegates page's Add and Revoke
/// use. The whole page stays insensitive meanwhile. A write the
/// server refuses restores the previous activation; nothing else staged is
/// touched either way.
///
/// # Safety
///
/// `page` must be the live page the Activate button belongs to.
unsafe fn activate_now(page: gpointer) {
    guard("JmapFiltersPage::activate", (), || {
        // SAFETY: the page is live, because its button emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        let Some(row) = cell.borrow().form.selected() else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        let previous_active = cell.borrow().form.active_row();
        if let Err(reason) = cell.borrow_mut().form.activate(row) {
            return refuse(cell, reason);
        }
        let script = script_name(cell, row);
        let undo = move |form: &mut FiltersForm| form.restore_active(previous_active);
        // SAFETY: the signal emission holds a reference to the page for all
        // of this call, and no borrow is held.
        unsafe { write_now(page, cell, &ACTIVATE, script, Reselect::Row(row), undo) };
    });
}

/// Sets every script-list control's sensitivity, overriding whatever the
/// form's own [`crate::filters::form::Buttons`] last computed. Used while an
/// instant-apply write (item 180(a)) is in flight; the next [`refresh`]
/// restores the real sensitivity once it answers.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn set_script_controls_sensitive(cell: &RefCell<UiState>, sensitive: bool) {
    let controls = {
        let ui = cell.borrow();
        [
            ui.add,
            ui.rename,
            ui.remove,
            ui.activate,
            ui.deactivate,
            ui.check,
        ]
    };
    for control in controls {
        // SAFETY: every widget is a live child of the page.
        unsafe { gtk_widget_set_sensitive(control, flag(sensitive)) };
    }
}

/// Locks the page for a button write: sets [`UiState::busy`] and makes the
/// list, the editor and every button insensitive. The finish of the write
/// clears the flag before its [`refresh`].
///
/// # Safety
///
/// As [`refresh`].
unsafe fn lock_for_write(cell: &RefCell<UiState>) {
    let (controls, source_view) = {
        let mut ui = cell.borrow_mut();
        ui.busy = true;
        (
            [
                ui.view,
                ui.add,
                ui.rename,
                ui.remove,
                ui.activate,
                ui.deactivate,
                ui.check,
                ui.source_view,
                ui.external_edit,
                ui.edit_as_text,
                ui.rule_add,
                ui.rule_edit,
                ui.rule_remove,
                ui.rule_up,
                ui.rule_down,
                ui.rule_enable,
                ui.rule_disable,
            ],
            ui.source_view,
        )
    };
    // SAFETY: every widget is a live child of the page, and no borrow of
    // `cell` is held across these calls.
    unsafe {
        for control in controls {
            gtk_widget_set_sensitive(control, GFALSE);
        }
        gtk_text_view_set_editable(source_view.cast(), GFALSE);
    }
}

unsafe extern "C" fn on_deactivate(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { deactivate_now(page) };
}

/// Deactivates the selected script at once instead of staging it for the
/// account editor's OK (item 180(a)): mirrors [`activate_now`] exactly,
/// down to the worker round trip and the control-disable while it runs. A
/// write the server refuses restores the previous activation; nothing else
/// staged is touched either way.
///
/// # Safety
///
/// `page` must be the live page the Deactivate button belongs to.
unsafe fn deactivate_now(page: gpointer) {
    guard("JmapFiltersPage::deactivate", (), || {
        // SAFETY: the page is live, because its button emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        let Some(row) = cell.borrow().form.selected() else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        let previous_active = cell.borrow().form.active_row();
        if let Err(reason) = cell.borrow_mut().form.deactivate(row) {
            return refuse(cell, reason);
        }
        let script = script_name(cell, row);
        let undo = move |form: &mut FiltersForm| form.restore_active(previous_active);
        // SAFETY: the signal emission holds a reference to the page for all
        // of this call, and no borrow is held.
        unsafe { write_now(page, cell, &DEACTIVATE, script, Reselect::Row(row), undo) };
    });
}

/// Renames the selected script at once instead of staging it for the
/// account editor's OK (item 180(a)): asks for the new name in the same
/// modal dialog the staged rename used, then writes the account's current
/// plan on a worker thread and reloads the list from the server, the same
/// round trip [`activate_now`] uses. The script list and buttons stay
/// insensitive meanwhile. A write the server refuses restores the previous
/// name; nothing else staged is touched either way.
///
/// # Safety
///
/// `page` must be the live page the Rename button belongs to.
unsafe fn rename_now(page: gpointer) {
    guard("JmapFiltersPage::rename", (), || {
        // SAFETY: the page is live, per the contract. The hold keeps the
        // page and its state alive through the dialog below.
        let hold = unsafe { Hold::new(page.cast()) };
        // SAFETY: as above.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        let Some(row) = cell.borrow().form.selected() else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        let previous_name = script_name(cell, row);
        let script_before = script_at(cell, row);

        // The name dialog runs a nested main loop, so it must run with no
        // borrow of the state held: the handlers it lets through take their
        // own.
        // SAFETY: the page is live, per the contract.
        let typed =
            unsafe { ask_for_name_in_dialog(cell, page.cast(), RENAME_TITLE, &previous_name) };
        // The shell can destroy the page while the dialog runs. Its children
        // are then gone.
        if hold.disposed() {
            return;
        }
        let Some(name) = typed else {
            return;
        };
        // An answer can reload the list during the dialog. Then `row` can
        // hold another script.
        if script_at(cell, row) != script_before {
            return refuse(cell, CHANGED_DURING_DIALOG);
        }
        if let Err(reason) = cell.borrow_mut().form.rename(row, &name) {
            return refuse(cell, reason);
        }
        let undo = move |form: &mut FiltersForm| form.restore_name(row, previous_name);
        // SAFETY: the hold keeps a reference to the page for all of this
        // call, and no borrow is held.
        unsafe {
            write_now(
                page,
                cell,
                &RENAME,
                name.clone(),
                Reselect::Name(name),
                undo,
            )
        };
    });
}

/// Adds a new script at once instead of staging it for the account
/// editor's OK (item 180(a)): asks for the name in the same modal dialog
/// the staged add used, then writes the account's current plan on a
/// worker thread and reloads the list from the server, the same round
/// trip [`rename_now`] uses. The script list and buttons stay insensitive
/// meanwhile. A write the server refuses removes the added script again;
/// nothing else staged is touched either way.
///
/// # Safety
///
/// `page` must be the live page the Add button belongs to.
unsafe fn add_now(page: gpointer) {
    guard("JmapFiltersPage::add", (), || {
        // SAFETY: the page is live, per the contract. The hold keeps the
        // page and its state alive through the dialog below.
        let hold = unsafe { Hold::new(page.cast()) };
        // SAFETY: as above.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };

        // Suggests the managed name so that naming a script this opens it
        // straight into rules mode (`FiltersForm::add`), unless a script
        // already has that name.
        let unused = cell
            .borrow()
            .form
            .entries()
            .iter()
            .all(|entry| entry.name != MANAGED_SCRIPT_NAME);
        let suggested = if unused { MANAGED_SCRIPT_NAME } else { "" };

        // The name dialog runs a nested main loop, so it must run with no
        // borrow of the state held: the handlers it lets through take their
        // own.
        // SAFETY: the page is live, per the contract.
        let typed = unsafe { ask_for_name_in_dialog(cell, page.cast(), ADD_TITLE, suggested) };
        // The shell can destroy the page while the dialog runs. Its children
        // are then gone.
        if hold.disposed() {
            return;
        }
        let Some(name) = typed else {
            return;
        };
        let row = match cell.borrow_mut().form.add(&name) {
            Ok(row) => row,
            Err(reason) => return refuse(cell, reason),
        };
        let undo = move |form: &mut FiltersForm| form.restore_added(row);
        // SAFETY: the hold keeps a reference to the page for all of this
        // call, and no borrow is held.
        unsafe { write_now(page, cell, &ADD, name.clone(), Reselect::Name(name), undo) };
    });
}

/// Removes the selected script at once instead of staging it for the
/// account editor's OK (item 180(a)): writes the account's current plan
/// on a worker thread and reloads the list from the server, the same
/// round trip [`rename_now`] uses. The script list and buttons stay
/// insensitive meanwhile. A write the server refuses puts the script back;
/// nothing else staged is touched either way.
///
/// # Safety
///
/// `page` must be the live page the Remove button belongs to.
unsafe fn remove_now(page: gpointer) {
    guard("JmapFiltersPage::remove", (), || {
        // SAFETY: the page is live, because its button emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        let Some(row) = cell.borrow().form.selected() else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        let Some(removed) = cell.borrow().form.entries().get(row).cloned() else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        if let Err(reason) = cell.borrow_mut().form.remove(row) {
            return refuse(cell, reason);
        }
        let script = removed.name.clone();
        let undo = move |form: &mut FiltersForm| form.restore_removed(row, removed);
        // SAFETY: the signal emission holds a reference to the page for all
        // of this call, and no borrow is held.
        unsafe { write_now(page, cell, &REMOVE, script, Reselect::Keep, undo) };
    });
}

/// The trace verbs and the status texts of one instant script write.
struct WriteTexts {
    verb: &'static str,
    done: &'static str,
    busy: &'static CStr,
    failed: &'static CStr,
    reload_failed: &'static CStr,
}

const ACTIVATE: WriteTexts = WriteTexts {
    verb: "activate",
    done: "activated",
    busy: ACTIVATING,
    failed: ACTIVATE_FAILED,
    reload_failed: ACTIVATE_RELOAD_FAILED,
};
const DEACTIVATE: WriteTexts = WriteTexts {
    verb: "deactivate",
    done: "deactivated",
    busy: DEACTIVATING,
    failed: DEACTIVATE_FAILED,
    reload_failed: DEACTIVATE_RELOAD_FAILED,
};
const RENAME: WriteTexts = WriteTexts {
    verb: "rename",
    done: "renamed",
    busy: RENAMING,
    failed: RENAME_FAILED,
    reload_failed: RENAME_RELOAD_FAILED,
};
const ADD: WriteTexts = WriteTexts {
    verb: "add",
    done: "added",
    busy: ADDING,
    failed: ADD_FAILED,
    reload_failed: ADD_RELOAD_FAILED,
};
const REMOVE: WriteTexts = WriteTexts {
    verb: "remove",
    done: "removed",
    busy: REMOVING,
    failed: REMOVE_FAILED,
    reload_failed: REMOVE_RELOAD_FAILED,
};

/// The script that the list selects after the reload of an instant write.
enum Reselect {
    /// The script at this row before the reload.
    Row(usize),
    /// The script with this name.
    Name(String),
    /// The selection of the reload.
    Keep,
}

/// The name of the script at `row`, or an empty name.
fn script_name(cell: &RefCell<UiState>, row: usize) -> String {
    let ui = cell.borrow();
    ui.form
        .entries()
        .get(row)
        .map(|e| e.name.clone())
        .unwrap_or_default()
}

/// The server id and the name of the script in row `row`.
fn script_at(cell: &RefCell<UiState>, row: usize) -> Option<(Option<jmap_proto::Id>, String)> {
    let ui = cell.borrow();
    ui.form
        .entries()
        .get(row)
        .map(|e| (e.id.clone(), e.name.clone()))
}

/// Writes the change that a script button staged in the form at once
/// (item 180(a)): writes the plan on a worker thread and reloads the list.
/// The page stays locked meanwhile. `undo` puts the form back when there is
/// no plan or the server refuses the write.
///
/// # Safety
///
/// `page` is the live page of `cell`, with a reference held for all of this
/// call. No borrow of `cell` is held.
unsafe fn write_now(
    page: gpointer,
    cell: &RefCell<UiState>,
    texts: &'static WriteTexts,
    script: String,
    reselect: Reselect,
    undo: impl FnOnce(&mut FiltersForm) + Send + 'static,
) {
    // The shell can go offline while the name dialog is open.
    if cell.borrow().offline {
        undo(&mut cell.borrow_mut().form);
        // SAFETY: as the contract of this function.
        unsafe {
            set_status(cell, &translate(OFFLINE), StatusKind::Warning);
            refresh(cell);
        }
        return;
    }
    let planned = {
        let ui = cell.borrow();
        (ui.link.clone(), ui.form.plan())
    };
    let (link, plan) = match planned {
        // The staged change always makes the form dirty, so a `None` plan
        // or link is not expected; leave nothing written either way.
        (_, Ok(None)) | (None, Ok(Some(_))) => {
            undo(&mut cell.borrow_mut().form);
            // SAFETY: as the contract of this function.
            unsafe { refresh(cell) };
            return;
        }
        (_, Err(reason)) => {
            undo(&mut cell.borrow_mut().form);
            let text = translate_with(texts.failed, &[&reason]);
            // SAFETY: as the contract of this function.
            unsafe {
                set_status(cell, &text, StatusKind::Error);
                refresh(cell);
            }
            return;
        }
        (Some(link), Ok(Some(plan))) => (link, plan),
    };

    tracing::trace!(script, "filters: script {} started", texts.verb);
    // SAFETY: as the contract of this function.
    unsafe {
        lock_for_write(cell);
        set_status(cell, &translate(texts.busy), StatusKind::Info);
    }

    let work = move || io::activate_now(&link, &plan);
    let finish = move |page: *mut GObject, outcome: Result<ActivateOutcome, String>| {
        // SAFETY: `with_strong` gives the live page.
        let Some(cell) = (unsafe { state(page) }) else {
            return;
        };
        cell.borrow_mut().busy = false;
        let (text, kind) = match outcome {
            Ok(ActivateOutcome::Reloaded(loaded, _)) => {
                let name = match reselect {
                    Reselect::Row(row) => cell
                        .borrow()
                        .form
                        .entries()
                        .get(row)
                        .map(|e| e.name.clone()),
                    Reselect::Name(name) => Some(name),
                    Reselect::Keep => None,
                };
                {
                    let mut ui = cell.borrow_mut();
                    ui.show_loaded(loaded);
                    if let Some(name) = name {
                        let found = ui.form.entries().iter().position(|e| e.name == name);
                        ui.form.select(found);
                    }
                }
                tracing::trace!(script, "filters: script {}", texts.done);
                (String::new(), StatusKind::Info)
            }
            Ok(ActivateOutcome::WrittenReloadFailed { reason, saved }) => {
                cell.borrow_mut().take_saved(saved);
                tracing::trace!(
                    script,
                    reason,
                    "filters: script {} reload failed",
                    texts.verb
                );
                (
                    translate_with(texts.reload_failed, &[&reason]),
                    StatusKind::Error,
                )
            }
            Err(reason) => {
                undo(&mut cell.borrow_mut().form);
                tracing::trace!(script, reason, "filters: script {} failed", texts.verb);
                (translate_with(texts.failed, &[&reason]), StatusKind::Error)
            }
        };
        // SAFETY: `with_strong` gives the live page, and no borrow is held.
        unsafe {
            set_status(cell, &text, kind);
            refresh(cell);
        }
    };
    // SAFETY: as the contract of this function.
    unsafe { dispatch::spawn_for(page.cast(), work, finish) };
}

/// What one rules-mode button press asks [`RulesEditor`] to do.
enum RuleAction {
    Add,
    Edit,
    Remove,
    Up,
    Down,
    Enable,
    Disable,
}

unsafe extern "C" fn on_rule_add(_button: *mut GObject, page: gpointer) {
    // SAFETY: the page is live, because its button emitted.
    unsafe {
        dispatch::after_signal(page.cast(), "JmapFiltersPage::rule-add", |page| {
            act_rule(page.cast(), RuleAction::Add)
        })
    };
}

unsafe extern "C" fn on_rule_edit(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe {
        dispatch::after_signal(page.cast(), "JmapFiltersPage::rule-edit", |page| {
            act_rule(page.cast(), RuleAction::Edit)
        })
    };
}

unsafe extern "C" fn on_rule_remove(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { act_rule(page, RuleAction::Remove) };
}

unsafe extern "C" fn on_rule_up(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { act_rule(page, RuleAction::Up) };
}

unsafe extern "C" fn on_rule_down(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { act_rule(page, RuleAction::Down) };
}

unsafe extern "C" fn on_rule_enable(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { act_rule(page, RuleAction::Enable) };
}

unsafe extern "C" fn on_rule_disable(_button: *mut GObject, page: gpointer) {
    // SAFETY: as above.
    unsafe { act_rule(page, RuleAction::Disable) };
}

/// Runs one staged rules-mode action and shows the lists again. A refusal
/// goes to the status label; nothing reaches the server here.
///
/// # Safety
///
/// `page` must be the live page the button belongs to.
unsafe fn act_rule(page: gpointer, action: RuleAction) {
    guard("JmapFiltersPage::rule-action", (), || {
        // SAFETY: the page is live, per the contract. The hold keeps the
        // page and its state alive through the dialog below.
        let hold = unsafe { Hold::new(page.cast()) };
        // SAFETY: as above.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        if cell.borrow().rules.is_none() {
            return;
        }
        let selected = cell.borrow().rules.as_ref().and_then(RulesEditor::selected);
        let shown_before = shown_script(cell);

        // The rule dialog runs a nested main loop, so it must run with no
        // borrow of the state held. An answer can change the script during it.
        let changed = match action {
            RuleAction::Add => {
                let (folders, extensions) = {
                    let ui = cell.borrow();
                    (ui.form.folders().to_vec(), ui.form.extensions().to_vec())
                };
                let draft = RuleDraft::new();
                // SAFETY: the page is live, per the contract.
                match unsafe {
                    edit_rule_in_dialog(
                        cell,
                        page.cast(),
                        ADD_RULE_TITLE,
                        &draft,
                        &folders,
                        &extensions,
                    )
                } {
                    None => Ok(false),
                    Some(_) if shown_script(cell) != shown_before => Err(CHANGED_DURING_DIALOG),
                    Some(rule) => with_rules(cell, |rules| {
                        rules.add(rule);
                        Ok(())
                    }),
                }
            }
            RuleAction::Edit => {
                let Some(index) = selected else {
                    return refuse(cell, NO_RULE_SELECTED);
                };
                let (folders, extensions, draft) = {
                    let ui = cell.borrow();
                    let Some(rule) = ui.rules.as_ref().and_then(|rules| rules.rules().get(index))
                    else {
                        return refuse(cell, NO_RULE_SELECTED);
                    };
                    (
                        ui.form.folders().to_vec(),
                        ui.form.extensions().to_vec(),
                        RuleDraft::from_rule(rule),
                    )
                };
                // SAFETY: as above.
                match unsafe {
                    edit_rule_in_dialog(
                        cell,
                        page.cast(),
                        EDIT_RULE_TITLE,
                        &draft,
                        &folders,
                        &extensions,
                    )
                } {
                    None => Ok(false),
                    Some(_) if shown_script(cell) != shown_before => Err(CHANGED_DURING_DIALOG),
                    Some(rule) => with_rules(cell, |rules| rules.replace(index, rule)),
                }
            }
            RuleAction::Remove => match selected {
                None => return refuse(cell, NO_RULE_SELECTED),
                Some(index) => with_rules(cell, |rules| rules.remove(index)),
            },
            RuleAction::Up => match selected {
                None => return refuse(cell, NO_RULE_SELECTED),
                Some(index) => with_rules(cell, |rules| rules.move_up(index)),
            },
            RuleAction::Down => match selected {
                None => return refuse(cell, NO_RULE_SELECTED),
                Some(index) => with_rules(cell, |rules| rules.move_down(index)),
            },
            RuleAction::Enable | RuleAction::Disable => match selected {
                None => return refuse(cell, NO_RULE_SELECTED),
                Some(index) => with_rules(cell, |rules| rules.toggle_enabled(index)),
            },
        };
        // As in `act`.
        if hold.disposed() {
            return;
        }

        match changed {
            Ok(false) => {}
            Ok(true) => {
                // SAFETY: the widgets are live, and no borrow is held.
                unsafe { write_back_rules(cell) };
            }
            Err(reason) => refuse(cell, reason),
        }
    });
}

/// Regenerates the managed script's text from the staged rules (keeping the
/// round trip `Format::read` relies on), writes it into the form, and
/// redraws every list.
///
/// # Safety
///
/// As [`refresh`].
unsafe fn write_back_rules(cell: &RefCell<UiState>) {
    let Some(row) = cell.borrow().showing else {
        return;
    };
    let written = {
        let ui = cell.borrow();
        let Some(editor) = &ui.rules else {
            return;
        };
        rules::format(ui.form.has_mailboxid()).write(editor.rules())
    };
    let generated = match written {
        Ok(generated) => generated,
        Err(error) => return refuse(cell, rules::describe(error)),
    };
    let _ = cell.borrow_mut().form.set_text(row, &generated);
    // SAFETY: the widgets are live, and no borrow is held.
    unsafe {
        set_status(cell, "", StatusKind::Info);
        refresh(cell);
    }
}

/// The name and the text of the script that the page shows. A change after a
/// dialog shows that an answer changed the form during the dialog.
fn shown_script(cell: &RefCell<UiState>) -> Option<(String, String)> {
    let ui = cell.borrow();
    let row = ui.showing?;
    ui.form
        .entries()
        .get(row)
        .map(|entry| (entry.name.clone(), entry.text.clone()))
}

/// Runs `change` on the staged rules. `Ok(true)` means that the rules changed.
fn with_rules(
    cell: &RefCell<UiState>,
    change: impl FnOnce(&mut RulesEditor) -> Result<(), &'static CStr>,
) -> Result<bool, &'static CStr> {
    match cell.borrow_mut().rules.as_mut() {
        Some(rules) => change(rules).map(|()| true),
        None => Err(CHANGED_DURING_DIALOG),
    }
}

/// Runs the rule dialog with [`UiState::in_dialog`] set.
///
/// # Safety
///
/// As [`rule_dialog::edit_rule`]. No borrow of `cell` may be held.
unsafe fn edit_rule_in_dialog(
    cell: &RefCell<UiState>,
    page: *mut GObject,
    title: &'static CStr,
    draft: &RuleDraft,
    folders: &[Folder],
    extensions: &[String],
) -> Option<Rule> {
    cell.borrow_mut().in_dialog = true;
    // SAFETY: per the contract.
    let rule = unsafe { rule_dialog::edit_rule(page, title, draft, folders, extensions) };
    cell.borrow_mut().in_dialog = false;
    rule
}

/// Runs [`ask_for_name`] with [`UiState::in_dialog`] set.
///
/// # Safety
///
/// As [`ask_for_name`]. No borrow of `cell` may be held.
unsafe fn ask_for_name_in_dialog(
    cell: &RefCell<UiState>,
    page: *mut GObject,
    title: &'static CStr,
    initial: &str,
) -> Option<String> {
    cell.borrow_mut().in_dialog = true;
    // SAFETY: per the contract.
    let typed = unsafe { ask_for_name(page, title, initial) };
    cell.borrow_mut().in_dialog = false;
    typed
}

/// Shows why the page did not do what the button asked.
fn refuse(cell: &RefCell<UiState>, reason: &CStr) {
    // SAFETY: the status label is a live child of the page, and no borrow is
    // held across the call.
    unsafe { set_status(cell, &translate(reason), StatusKind::Error) };
}

/// Builds the name dialog, unshown and not yet run. Returns the dialog and
/// its name entry.
///
/// Split out from [`ask_for_name`] so a test can check the dialog's
/// keyboard behaviour without running its nested main loop.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn build_name_dialog(
    page: *mut GObject,
    title: &'static CStr,
    initial: &str,
) -> (*mut GtkWidget, *mut GtkWidget) {
    // SAFETY: the page is live, per the contract. Every widget is new, and
    // the caller owns the returned dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(title));
        let toplevel = gtk_widget_get_toplevel(page.cast());
        // Before the editor packs the page, its toplevel is the page itself,
        // which is no window. Then the dialog has no parent, which GTK
        // allows.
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
        gtk_dialog_add_button(dialog.cast(), translate_static(N_(c"_OK")), GTK_RESPONSE_OK);
        // The OK button answers Enter too, as GNOME HIG expects of a
        // single-field dialog: a default response for the dialog, and the
        // entry forwards Enter to it.
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let label = gtk_label_new_with_mnemonic(translate_static(NAME_LABEL));
        let entry = gtk_entry_new();
        set_text(entry.cast(), initial);
        gtk_entry_set_activates_default(entry.cast(), GTRUE);
        gtk_label_set_mnemonic_widget(label.cast(), entry);
        gtk_box_pack_start(row.cast(), label, GFALSE, GFALSE, 0);
        gtk_widget_set_hexpand(entry, GTRUE);
        gtk_box_pack_start(row.cast(), entry, GTRUE, GTRUE, 0);
        let content_area = gtk_dialog_get_content_area(dialog.cast());
        // GNOME HIG: 12px between a dialog's content and its edges.
        gtk_container_set_border_width(content_area.cast(), 12);
        gtk_container_add(content_area.cast(), row);

        (dialog, entry)
    }
}

/// Asks for a script name in a modal dialog. `None` means the user
/// cancelled.
///
/// # Safety
///
/// `page` must be the live page, on the main thread.
unsafe fn ask_for_name(page: *mut GObject, title: &'static CStr, initial: &str) -> Option<String> {
    // SAFETY: the page is live, per the contract. The dialog owns its
    // entry. The hold keeps both across the nested loop, and destroys the
    // dialog at the end.
    unsafe {
        let (dialog, entry) = build_name_dialog(page, title, initial);
        let hold = Hold::new(dialog.cast());
        gtk_widget_show_all(dialog);

        let response = gtk_dialog_run(dialog.cast());
        let typed = (response == GTK_RESPONSE_OK).then(|| get_text(entry.cast()));
        hold.destroy();
        typed
    }
}

/// The data one "Check" needs on its worker thread.
struct CheckJob {
    link: Arc<AccountLink>,
    text: String,
}

/// The `clicked` handler of the Check button. It is the one action that
/// reaches the server before OK, and it writes nothing (decision D4).
///
/// # Safety
///
/// The GLib signal system calls this with the page as the data pointer.
unsafe extern "C" fn on_check(_button: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::check", (), || {
        // SAFETY: the page is live, because its button emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { flush(cell) };
        // A debounce save armed by the edit just flushed, but not yet
        // fired, must not go on to start after this Check and steal the
        // status label with its own, different-shaped answer to the same
        // validation. The same cancel `on_script_changed` uses to replace
        // its own earlier timeout.
        let pending = std::mem::replace(&mut cell.borrow_mut().validate_timeout, 0);
        if pending != 0 {
            // SAFETY: a source id this page added, not yet fired (it would
            // have cleared the field itself).
            unsafe { g_source_remove(pending) };
            // Item 192 R7: cancelling the timer must not drop the edit it
            // would have saved. Running the debounce's own logic now, before
            // `begin_check` below takes the newer generation, so any save it
            // starts is older than this Check and its own reply cannot win
            // the status label over Check's answer.
            // SAFETY: as `run_pending_validation`.
            unsafe { run_pending_validation(cell, page.cast(), AutoComplete::Skip) };
        }
        let job = {
            let ui = cell.borrow();
            let link = ui.link.clone();
            let text = ui
                .form
                .selected()
                .and_then(|row| ui.form.entries().get(row))
                .map(|entry| entry.text.clone());
            link.zip(text).map(|(link, text)| CheckJob { link, text })
        };
        let Some(job) = job else {
            return refuse(cell, NO_SCRIPT_SELECTED);
        };
        let generation = cell.borrow_mut().begin_check();
        // SAFETY: the widgets are live, and no borrow is held.
        unsafe { set_status(cell, &translate(CHECKING), StatusKind::Info) };

        let work = move || io::check(&job.link, &job.text);
        let finish = move |page: *mut GObject, answer: Result<Option<String>, String>| {
            // SAFETY: `with_strong` gives the live page.
            let Some(cell) = (unsafe { state(page) }) else {
                return;
            };
            // A newer Check started after this one: its answer is stale.
            if !cell.borrow().check_is_current(generation) {
                return;
            }
            let (text, kind) = match answer {
                Ok(None) => (translate(SCRIPT_VALID), StatusKind::Info),
                Ok(Some(detail)) | Err(detail) => (detail, StatusKind::Error),
            };
            // SAFETY: as above.
            unsafe { set_status(cell, &text, kind) };
        };
        // SAFETY: the page is live and the signal emission holds a
        // reference to it for all of this call.
        unsafe { dispatch::spawn_for(page.cast(), work, finish) };
    });
}

unsafe extern "C" fn on_external_edit(_button: *mut GObject, page: gpointer) {
    guard("JmapFiltersPage::external-edit", (), || {
        // SAFETY: the page is live, because its button emitted.
        let Some(cell) = (unsafe { state(page.cast()) }) else {
            return;
        };
        // SAFETY: as `on_check`.
        unsafe { start_external_edit(cell, page.cast()) };
    });
}

/// Starts item 180(d)'s external editor session on the selected script:
/// writes its text to a private temp file (mode 600), picks and starts the
/// editor command, and begins the poll loop [`on_external_editor_poll`]
/// runs. Does nothing if a session is already open: the button is
/// insensitive then, so this only guards a stale event.
///
/// # Safety
///
/// `cell` is the state of the live page `page` points to.
unsafe fn start_external_edit(cell: &RefCell<UiState>, page: *mut GObject) {
    let command = external_editor::choose_command(
        external_editor::gsettings_command().as_deref(),
        std::env::var("VISUAL").ok().as_deref(),
        std::env::var("EDITOR").ok().as_deref(),
    );
    // SAFETY: as this function's own contract.
    unsafe { start_external_edit_with_command(cell, page, command) };
}

/// [`start_external_edit`]'s own logic, with the editor command already
/// chosen: split out so a test can supply a known command instead of
/// depending on this host's own GSettings, `$VISUAL` and `$EDITOR`.
///
/// # Safety
///
/// As [`start_external_edit`].
unsafe fn start_external_edit_with_command(
    cell: &RefCell<UiState>,
    page: *mut GObject,
    command: external_editor::EditorCommand,
) {
    if cell.borrow().external_editor_session.is_some() {
        return;
    }
    // SAFETY: the widgets are live, and no borrow is held.
    unsafe { flush(cell) };
    let found = {
        let ui = cell.borrow();
        ui.form.selected().and_then(|row| {
            ui.form
                .entries()
                .get(row)
                .map(|entry| (EditedScript::of(entry), entry.text.clone()))
        })
    };
    let Some((script, text)) = found else {
        return refuse(cell, NO_SCRIPT_SELECTED);
    };

    let external_editor::EditorCommand::Command(command) = command else {
        // No command is configured anywhere. This refuses instead of
        // falling back to the desktop's default handler for text, by
        // design: a default-handler launch gives no child process of
        // ours to poll, so we have no way to notice when editing ends.
        // SAFETY: as above.
        return unsafe { set_status(cell, &translate(NO_EXTERNAL_EDITOR), StatusKind::Error) };
    };

    let written =
        external_editor::script_dir().and_then(|dir| external_editor::write_temp_file(&dir, &text));
    let path = match written {
        Ok(path) => path,
        Err(failure) => {
            // SAFETY: as above.
            return unsafe {
                set_status(
                    cell,
                    &translate_with(EXTERNAL_EDITOR_WRITE_FAILED, &[&failure.to_string()]),
                    StatusKind::Error,
                )
            };
        }
    };
    let Some(argv) = external_editor::build_argv(&command, &path) else {
        let _ = std::fs::remove_file(&path);
        // SAFETY: as above.
        return unsafe {
            set_status(
                cell,
                &translate(EXTERNAL_EDITOR_BAD_COMMAND),
                StatusKind::Error,
            )
        };
    };
    let snapshot = match external_editor::snapshot_file(&path) {
        Ok(snapshot) => snapshot,
        Err(failure) => {
            let _ = std::fs::remove_file(&path);
            // SAFETY: as above.
            return unsafe {
                set_status(
                    cell,
                    &translate_with(EXTERNAL_EDITOR_WRITE_FAILED, &[&failure.to_string()]),
                    StatusKind::Error,
                )
            };
        }
    };
    let child = match external_editor::spawn(&argv) {
        Ok(child) => child,
        Err(failure) => {
            let _ = std::fs::remove_file(&path);
            // SAFETY: as above.
            return unsafe {
                set_status(
                    cell,
                    &translate_with(EXTERNAL_EDITOR_SPAWN_FAILED, &[&failure.to_string()]),
                    StatusKind::Error,
                )
            };
        }
    };

    // SAFETY: `page` is live for the duration of this call; the timeout
    // either fires on this same main loop while it still is, or this page's
    // `Drop` cancels it first, the same contract `validate_timeout` relies
    // on.
    let poll_timeout = unsafe {
        g_timeout_add(
            EXTERNAL_EDITOR_POLL_MS,
            Some(on_external_editor_poll as unsafe extern "C" fn(gpointer) -> gboolean),
            page.cast(),
        )
    };
    let external_edit = {
        let mut ui = cell.borrow_mut();
        ui.external_editor_session = Some(ExternalEditorSession {
            script,
            path,
            snapshot,
            child,
            poll_timeout,
        });
        ui.external_edit
    };
    // SAFETY: the button is a live child of the page.
    unsafe { gtk_widget_set_sensitive(external_edit, GFALSE) };
}

/// Item 180(d)'s poll loop: re-reads the open session's temp file, applies a
/// change to the buffer when the session's row is still the one shown (so
/// the local check and item 180(a)'s save apply, as a keystroke would
/// trigger them) or straight to the form when the user has since selected
/// another row, and ends the session once the editor process exits. A
/// change for a script that is gone is dropped.
///
/// # Safety
///
/// `page` is the data pointer [`start_external_edit`] gave `g_timeout_add`.
unsafe extern "C" fn on_external_editor_poll(page: gpointer) -> gboolean {
    guard(
        "JmapFiltersPage::external-editor-poll",
        G_SOURCE_REMOVE,
        || {
            let page = page.cast::<GObject>();
            // SAFETY: the page is live: this callback runs on the main loop
            // this page's own `Drop` cancels it from before it is freed.
            let Some(cell) = (unsafe { state(page) }) else {
                return G_SOURCE_REMOVE;
            };

            // This comes before the read, so that the read gets the last save
            // of an editor that ends now.
            let ended = cell
                .borrow_mut()
                .external_editor_session
                .as_mut()
                .and_then(|session| session.child.try_wait().ok().flatten());

            let read = {
                let ui = cell.borrow();
                match ui.external_editor_session.as_ref() {
                    Some(session) => {
                        external_editor::read_if_changed(&session.path, &session.snapshot)
                    }
                    // Another tick already ended the session (should not
                    // happen: `Drop` and the end of this function both
                    // cancel the timeout first) or this ran after a `Drop`
                    // that could not reach it in time.
                    None => return G_SOURCE_REMOVE,
                }
            };
            // The file briefly missing or unreadable is left for the next
            // tick rather than treated as a reason to end the session; only
            // the child exiting below does that.
            if let Ok(Some(new_text)) = read {
                let row = {
                    let mut ui = cell.borrow_mut();
                    let ui = &mut *ui;
                    ui.external_editor_session
                        .as_mut()
                        .and_then(|session| session.script.find(&ui.form))
                };
                if row.is_none() {
                    tracing::debug!("filters: the script of the external editor is gone");
                }
                if let Some(row) = row {
                    let _ = cell.borrow_mut().form.set_text(row, &new_text);
                    let shown = cell.borrow().showing == Some(row);
                    if shown {
                        let buffer = cell.borrow().buffer;
                        // SAFETY: the buffer is a live child of the page,
                        // and no borrow of `cell` is held across the call.
                        unsafe { set_text(buffer.cast(), &editor_text(&new_text)) };
                    }
                }
                let path = cell
                    .borrow()
                    .external_editor_session
                    .as_ref()
                    .map(|session| session.path.clone());
                if let Some(path) = path
                    && let Ok(snapshot) = external_editor::snapshot_file(&path)
                    && let Some(session) = cell.borrow_mut().external_editor_session.as_mut()
                {
                    session.snapshot = snapshot;
                }
            }

            let Some(ended) = ended else {
                return G_SOURCE_CONTINUE;
            };

            if let Some(session) = cell.borrow_mut().external_editor_session.take() {
                let _ = std::fs::remove_file(&session.path);
            }
            // SAFETY: the widgets are live, and no borrow of `cell` is held.
            unsafe { show_selected(cell) };
            if !ended.success() {
                let text = match ended.code() {
                    Some(code) => translate_with(EXTERNAL_EDITOR_FAILED, &[&code.to_string()]),
                    None => translate(EXTERNAL_EDITOR_KILLED),
                };
                // SAFETY: as above.
                unsafe { set_status(cell, &text, StatusKind::Error) };
            }
            G_SOURCE_REMOVE
        },
    )
}

/// The data that one submit writes, for the `GTask` thread. The link keeps
/// the client alive. The plan is already checked against the server limits.
struct SubmitJob {
    link: Arc<AccountLink>,
    plan: SavePlan,
    /// [`io::save`]; a test gives another function.
    save: fn(&AccountLink, &SavePlan) -> Result<Saved, String>,
    /// The result of `save`, for [`submit_finish`].
    saved: Mutex<Option<Saved>>,
}

unsafe extern "C" fn drop_job(data: gpointer) {
    // SAFETY: this frees the box that `submit` leaked. The task calls this
    // one time, when it drops its task data.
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
    let outcome = guard("JmapFiltersPage::submit_thread", None, || {
        // SAFETY: `submit` attached the job. This is a borrow; the task frees it.
        let job = unsafe { &*task_data.cast::<SubmitJob>() };
        Some((job.save)(&job.link, &job.plan).map(|saved| {
            if let Ok(mut slot) = job.saved.lock() {
                *slot = Some(saved);
            }
        }))
    })
    .unwrap_or_else(|| Err(dispatch::worker_panicked_message()));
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

/// How often a submit looks if the write in flight has ended.
const SUBMIT_WAIT_MS: c_uint = 50;

/// `EMailConfigPage.submit`: the save button of the account editor.
///
/// A write of the page in flight changes the state that a second write
/// checks, so the submit waits for its answer. That answer can also leave
/// nothing to write.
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
    guard("JmapFiltersPage::submit", (), || {
        // SAFETY: the page is live, per the vfunc contract. `submit_task`
        // releases the task after hand-off (GTask stays alive until it
        // returns). While the timeout waits, it owns this reference, and the
        // task keeps the page alive.
        unsafe {
            let task = g_task_new(page.cast(), cancellable, callback, user_data);
            if write_in_flight(page.cast()) {
                g_timeout_add(SUBMIT_WAIT_MS, Some(on_submit_wait), task.cast());
            } else {
                submit_task(page.cast(), task);
            }
        }
    });
}

/// Whether a text save or a button write of the page waits for its answer.
/// A destroyed page has none.
///
/// # Safety
///
/// `page` must be a live `JmapFiltersPage`.
unsafe fn write_in_flight(page: *mut GObject) -> bool {
    // SAFETY: per the contract.
    // A borrow that fails here also fails in the plan, which reports it.
    unsafe { state(page) }
        .is_some_and(|cell| cell.try_borrow().is_ok_and(|ui| ui.saving_text || ui.busy))
}

/// The timeout of a [`submit`] that waits for a write in flight.
///
/// # Safety
///
/// `task` is the task of the submit. The timeout owns one reference to it
/// until this returns `G_SOURCE_REMOVE`.
unsafe extern "C" fn on_submit_wait(task: gpointer) -> gboolean {
    guard("JmapFiltersPage::submit_wait", G_SOURCE_REMOVE, || {
        let task = task.cast::<GTask>();
        // SAFETY: the live task keeps its source object, the page, alive.
        unsafe {
            let page = g_task_get_source_object(task).cast::<GObject>();
            if write_in_flight(page) {
                return G_SOURCE_CONTINUE;
            }
            submit_task(page, task);
        }
        G_SOURCE_REMOVE
    })
}

/// Plans the save and gives it to the thread of `task`.
///
/// # Safety
///
/// `page` is the live page of `task`, on the main thread. This takes the
/// reference to `task` of the caller.
unsafe fn submit_task(page: *mut GObject, task: *mut GTask) {
    // A panic in the plan gives an error too. A task with no value never
    // calls back, and the editor waits.
    let panicked = Err(dispatch::worker_panicked_message());
    let planned = guard("JmapFiltersPage::submit plan", panicked, || {
        // SAFETY: the page is live, and the text view is its live child.
        Ok(unsafe { state(page) }.map(|cell| {
            // SAFETY: a live page on the main thread, and no borrow of `cell` is held.
            unsafe { flush(cell) };
            let ui = cell.borrow();
            let plan = match ui.form.plan() {
                Ok(Some(_)) if ui.offline => Err(translate(OFFLINE)),
                plan => plan,
            };
            (ui.link.clone(), plan)
        }))
    });

    match planned {
        // No link, no plan, or nothing changed: Evolution submits every
        // page on every save, and a page without changes must not write.
        Ok(None | Some((None, _)) | Some((_, Ok(None)))) => {
            // SAFETY: completes the new task and releases the local reference.
            unsafe {
                g_task_return_boolean(task, GTRUE);
                g_object_unref(task.cast());
            }
        }
        Err(reason) | Ok(Some((_, Err(reason)))) => {
            let text = cstring_lossy(&reason);
            // SAFETY: as above. The task gets the ownership of the error.
            unsafe {
                let error = g_error_new_literal(g_io_error_quark(), 0, text.as_ptr());
                g_task_return_error(task, error);
                g_object_unref(task.cast());
            }
        }
        Ok(Some((Some(link), Ok(Some(plan))))) => {
            // SAFETY: the page is live, per the contract.
            if let Some(cell) = unsafe { state(page) } {
                cell.borrow_mut().submitting = true;
            }
            let job = Box::new(SubmitJob {
                link,
                plan,
                save: io::save,
                saved: Mutex::new(None),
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
    guard("JmapFiltersPage::submit_finish", GFALSE, || {
        // SAFETY: `result` is the task from submit. The GIO contract gives
        // finish the same result that the callback received.
        let saved = unsafe { g_task_propagate_boolean(result.cast::<GTask>(), error) };
        // SAFETY: as above. A task of `submit` with data has a `SubmitJob`, and owns it.
        let written = unsafe {
            let job = g_task_get_task_data(result.cast::<GTask>()).cast::<SubmitJob>();
            job.as_ref().and_then(|job| job.saved.lock().ok()?.take())
        };
        // SAFETY: the page is live, per the vfunc contract.
        if let Some(cell) = unsafe { state(page.cast()) } {
            let pending = {
                let mut ui = cell.borrow_mut();
                // A different page can fail, and then the user can click OK again.
                if let Some(written) = written {
                    ui.take_saved(written);
                }
                let submitted = std::mem::take(&mut ui.submitting);
                if submitted && saved != GFALSE {
                    std::mem::take(&mut ui.validate_timeout)
                } else {
                    0
                }
            };
            if pending != 0 {
                // The text is on the server, so the debounce has no work.
                // SAFETY: a source id of this page that did not fire yet.
                unsafe { g_source_remove(pending) };
            }
        }
        saved
    })
}

#[cfg(test)]
mod tests {
    use std::os::raw::c_char;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use evo_sys::{
        GTK_MESSAGE_ERROR, gtk_container_get_border_width, gtk_info_bar_get_message_type,
        gtk_label_get_text, gtk_source_buffer_get_language, gtk_source_view_get_auto_indent,
        gtk_text_buffer_new, gtk_text_view_get_accepts_tab, gtk_tree_view_get_column,
        gtk_window_get_default_widget,
    };
    use glib_sys::{
        G_LOG_LEVEL_CRITICAL, G_LOG_LEVEL_WARNING, G_SOURCE_REMOVE, GList, GLogLevelFlags,
        g_idle_add, g_list_free, g_log_set_default_handler, g_main_context_iteration,
    };
    use gobject_sys::{g_object_get, g_object_new_with_properties};
    use jmap_backend_core::marshal::read_string;
    use jmap_backend_core::subclass::register_static;
    use jmap_tracing_capture::{capture, has};
    use tracing::Level;

    use super::*;
    use crate::gtk_test_main::{PAGE_KEPT_AND_NO_WRITE, close_editor_during_dialog};
    use crate::tree_list::{GTK_TREE_VIEW_COLUMN_FIXED, TEXT_COLUMN_WIDTH as NAME_COLUMN_WIDTH};
    use jmap_proto::Id;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
        fn gtk_window_new(kind: c_int) -> *mut GtkWidget;
        fn gtk_window_list_toplevels() -> *mut GList;
        fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> gboolean;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> gboolean;
        fn gtk_text_view_get_editable(view: *mut GtkWidget) -> gboolean;
    }

    unsafe extern "C" fn answer_ok(_data: gpointer) -> gboolean {
        // SAFETY: the list and its windows are live on this thread. The
        // list is freed below; GTK owns the windows.
        unsafe {
            let dialog_type = g_type_from_name(c"GtkDialog".as_ptr());
            let list = gtk_window_list_toplevels();
            let mut node = list;
            while !node.is_null() {
                let window = (*node).data;
                if g_type_check_instance_is_a(window.cast(), dialog_type) != GFALSE {
                    gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                }
                node = (*node).next;
            }
            g_list_free(list);
        }
        G_SOURCE_REMOVE
    }

    /// Types a new name into the name dialog [`rename_now`] opened, then
    /// answers OK, the way [`answer_ok`] answers a dialog whose initial
    /// text needs no change. The entry is the dialog content area's one
    /// row's second child, the layout [`build_name_dialog`] builds.
    unsafe extern "C" fn answer_rename(_data: gpointer) -> gboolean {
        // SAFETY: the dialog `rename_now` opened is live on this thread,
        // inside the nested main loop this idle runs in. Every list is
        // freed once walked; GTK owns the windows and their children.
        unsafe {
            let dialog_type = g_type_from_name(c"GtkDialog".as_ptr());
            let list = gtk_window_list_toplevels();
            let mut node = list;
            while !node.is_null() {
                let window = (*node).data;
                if g_type_check_instance_is_a(window.cast(), dialog_type) != GFALSE {
                    let content = gtk_dialog_get_content_area(window.cast());
                    let rows = gtk_container_get_children(content.cast());
                    if !rows.is_null() {
                        let fields = gtk_container_get_children((*rows).data.cast());
                        if !fields.is_null() && !(*fields).next.is_null() {
                            set_text((*(*fields).next).data.cast(), "Renamed");
                        }
                        g_list_free(fields);
                    }
                    g_list_free(rows);
                    gtk_dialog_response(window.cast(), GTK_RESPONSE_OK);
                }
                node = (*node).next;
            }
            g_list_free(list);
        }
        G_SOURCE_REMOVE
    }

    /// The mnemonic underscore marks one letter per label. Panics if a
    /// label has none, which would be a test bug, not a product one.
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

    /// The rules list's "_Edit" button and the "_Edit as text" checkbox can
    /// show at the same time: `want_rules` (which shows the rules box) only
    /// holds when `is_managed` (which shows the checkbox) also holds. Two
    /// controls in the same window cannot share a mnemonic letter, or
    /// Alt+E opens only one of them and the other needs a mouse.
    #[test]
    fn rule_edit_and_edit_as_text_keep_different_mnemonics() {
        assert_ne!(mnemonic(RULE_EDIT_LABEL), mnemonic(EDIT_AS_TEXT_LABEL));
    }

    /// Item 180(b): the banner shows the first time the selection lands on a
    /// managed script that does not parse as rules.
    #[test]
    fn external_edit_note_shows_for_a_freshly_selected_unparseable_managed_script() {
        assert!(show_external_edit_note(true, true, false, false));
    }

    /// Item 180(b): a later redraw of the same script (no new selection)
    /// leaves the status label alone, so the banner is not forced again.
    #[test]
    fn external_edit_note_does_not_show_on_a_later_redraw_of_the_same_script() {
        assert!(!show_external_edit_note(false, true, false, false));
    }

    /// Item 180(b): a script that parses as rules is not "changed outside
    /// Evolution".
    #[test]
    fn external_edit_note_does_not_show_for_a_parseable_script() {
        assert!(!show_external_edit_note(true, true, true, false));
    }

    /// Item 180(b): the note is for the managed script only.
    #[test]
    fn external_edit_note_does_not_show_for_an_unmanaged_script() {
        assert!(!show_external_edit_note(true, false, false, false));
    }

    /// Item 180(b): a text edit made in this page is not an edit from
    /// outside Evolution, so it clears the note for good.
    #[test]
    fn external_edit_note_does_not_show_once_the_user_edited_this_script_as_text() {
        assert!(!show_external_edit_note(true, true, false, true));
    }

    /// "Deactivate" and the rules list's "Add" button can show at the same
    /// time: deactivate is sensitive whenever the selected script is active,
    /// and the rules box (which holds rule add) shows whenever the selected
    /// script is the managed one and parses, regardless of active state. An
    /// active, managed, parseable script shows both at once. Two controls
    /// in the same window cannot share a mnemonic letter, or Alt+D opens
    /// only one of them and the other needs a mouse.
    #[test]
    fn deactivate_and_rule_add_keep_different_mnemonics() {
        assert_ne!(mnemonic(DEACTIVATE_LABEL), mnemonic(RULE_ADD_LABEL));
    }

    /// "Activate" and the Account Editor dialog's own stock "Cancel" button
    /// are shown in the same window at the same time: the Server Filters
    /// page never hides the dialog's own button row. Found live by
    /// `ci/gui-scenario/scenarios/a11y-audit.py`'s `audit_mnemonics` check,
    /// both bound Alt+C. GNOME's stock Cancel button mnemonic is always
    /// "c" (every Evolution dialog agrees on it; not ours to change), so
    /// this checks our own label directly rather than through a stock
    /// GTK dialog built just for the test.
    #[test]
    fn activate_does_not_take_the_dialogs_own_cancel_mnemonic() {
        assert_ne!(mnemonic(ACTIVATE_LABEL), 'c');
    }

    /// Item 180(d): "Edit in External Editor" and "Check" are always shown
    /// together in the script section, and "Edit as text" whenever the
    /// managed script is selected; none of the three may share a mnemonic.
    #[test]
    fn external_editor_keeps_its_own_mnemonic() {
        assert_ne!(mnemonic(EXTERNAL_EDITOR_LABEL), mnemonic(CHECK_LABEL));
        assert_ne!(
            mnemonic(EXTERNAL_EDITOR_LABEL),
            mnemonic(EDIT_AS_TEXT_LABEL)
        );
        assert_ne!(mnemonic(EXTERNAL_EDITOR_LABEL), 'c');
    }

    /// GNOME HIG: a button that opens a dialog carries a trailing ellipsis,
    /// like `send_later`'s "_Custom Time…" already does. "_Add" and
    /// "_Rename" open the New/Rename Filter Script dialog; the rules list's
    /// "A_dd" and "Edi_t" open the New/Edit Rule dialog.
    #[test]
    fn dialog_opening_buttons_show_an_ellipsis() {
        for label in [ADD_LABEL, RENAME_LABEL, RULE_ADD_LABEL, RULE_EDIT_LABEL] {
            assert!(label.to_str().unwrap().ends_with('…'), "{label:?}");
        }
    }

    /// GNOME HIG: the ellipsis is for a button that opens a dialog before
    /// the action completes. "Edit in External Editor" spawns the
    /// configured editor and starts polling at once, with no Evolution
    /// dialog in between, the same wrong-ellipsis shape the Add dialog's
    /// own OK button had.
    #[test]
    fn the_external_editor_button_has_no_ellipsis() {
        assert!(
            !EXTERNAL_EDITOR_LABEL.to_str().unwrap().ends_with('…'),
            "the External Editor button wrongly promises a further dialog"
        );
    }

    /// GNOME HIG: every flow works with the keyboard only. The name dialog
    /// has one field, so Enter after typing it should confirm, the same as
    /// clicking OK. Needs a display; skips without one.
    #[test]
    fn the_name_dialog_lets_enter_confirm_it() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain toplevel window stands in for the live page;
            // `build_name_dialog` only passes it to `gtk_widget_get_toplevel`.
            // Both widgets are destroyed before returning.
            unsafe {
                let window = gtk_window_new(0);
                let (dialog, entry) = build_name_dialog(window.cast(), c"Test", "x");

                assert!(
                    !gtk_window_get_default_widget(dialog.cast()).is_null(),
                    "the dialog has no default response: Enter would do nothing"
                );
                let mut activates_default: gboolean = GFALSE;
                g_object_get(
                    entry.cast(),
                    c"activates-default".as_ptr(),
                    &mut activates_default as *mut gboolean,
                    ptr::null::<c_char>(),
                );
                assert_ne!(
                    activates_default, GFALSE,
                    "the name entry does not activate the default: Enter would do nothing"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(window);
            }
        });
    }

    /// Something destroys the name dialog while it runs. The code then makes
    /// no call on the freed dialog, and gives no name. Needs a display.
    #[test]
    fn a_name_dialog_destroyed_while_it_runs_is_not_destroyed_again() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain toplevel window stands in for the live page.
            // The idle runs in the nested loop of the dialog. The test
            // destroys the window below.
            unsafe {
                let window = gtk_window_new(0);
                // High priority: the nested loop runs only this source, and
                // no stray source of an earlier test.
                glib_sys::g_idle_add_full(
                    glib_sys::G_PRIORITY_HIGH,
                    Some(crate::gtk_test_main::destroy_dialogs),
                    ptr::null_mut(),
                    None,
                );
                let mut typed = Some(String::from("none"));
                let criticals = crate::gtk_test_main::criticals_from(|| {
                    typed = ask_for_name(window.cast(), c"Test", "x");
                });
                gtk_widget_destroy(window);
                assert_eq!(criticals, 0, "a call on the destroyed name dialog");
                assert_eq!(typed, None, "a destroyed name dialog gave a name");
            }
        });
    }

    /// Item 171a: the text-mode editor is a GtkSourceView, and its buffer
    /// carries the "sieve" language once `sieve.lang` is installed where
    /// GtkSourceView looks for it (`cmake/Backends.cmake`'s install rule).
    /// Needs a display; skips without one.
    #[test]
    fn the_script_view_gets_the_sieve_language() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: `gtk_source_view_new` returns a live, unowned widget; its
            // buffer is borrowed from it and outlives this call. Both are
            // destroyed before returning.
            unsafe {
                let view = gtk_source_view_new();
                let buffer = gtk_text_view_get_buffer(view.cast());
                highlight::set_sieve_language(buffer.cast(), &highlight::own_data_dir());
                assert!(
                    !gtk_source_buffer_get_language(buffer.cast()).is_null(),
                    "the script view's buffer has no \"sieve\" language; is \
                 sieve.lang installed in GtkSourceView's search path?"
                );
                gtk_widget_destroy(view);
            }
        });
    }

    /// Item 180(e): with no completion suggestion showing, Tab must move
    /// focus to the next field, not insert a tab character; auto-indent
    /// takes over the indenting work Tab no longer does. Needs a display;
    /// skips without one.
    #[test]
    fn the_script_view_lets_tab_move_focus_instead_of_indenting() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                let source_view = state(page).unwrap().borrow().source_view;

                assert_eq!(
                    gtk_text_view_get_accepts_tab(source_view.cast()),
                    GFALSE,
                    "Tab inserts a tab character instead of moving focus"
                );
                assert_eq!(
                    gtk_source_view_get_auto_indent(source_view.cast()),
                    GTRUE,
                    "auto-indent is off, so Tab was the only way to indent"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// A fresh buffer holding `text`, cursor at its very end. Needs a
    /// display because `gtk_text_buffer_new` registers rich text
    /// serialization formats with GDK.
    fn buffer_ending_with(text: &str) -> (*mut GtkTextBuffer, GtkTextIter) {
        // SAFETY: a fresh buffer and a fresh iter, both local to the caller.
        unsafe {
            let buffer = gtk_text_buffer_new(ptr::null_mut());
            let mut start = GtkTextIter::default();
            gtk_text_buffer_get_start_iter(buffer, &mut start);
            let c_text = cstring_lossy(text);
            gtk_text_buffer_insert(buffer, &mut start, c_text.as_ptr(), -1);
            let mut end = GtkTextIter::default();
            gtk_text_buffer_get_end_iter(buffer, &mut end);
            (buffer, end)
        }
    }

    /// Item 171c's own core: replacing the word the cursor sits at the end
    /// of with the chosen candidate, leaving everything before it alone.
    /// Needs a display; skips without one.
    #[test]
    fn replace_word_at_swaps_only_the_trailing_word() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a fresh, private buffer; destroyed before returning.
            unsafe {
                let (buffer, end) = buffer_ending_with("if header :con");
                replace_word_at(buffer, &end, ":contains");
                let mut start = GtkTextIter::default();
                let mut new_end = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_get_end_iter(buffer, &mut new_end);
                let result =
                    take_string(gtk_text_buffer_get_text(buffer, &start, &new_end, GFALSE))
                        .unwrap_or_default();
                assert_eq!(result, "if header :contains");
                g_object_unref(buffer.cast());
            }
        });
    }

    /// A word right after whitespace, with nothing to replace yet: the
    /// candidate is inserted, nothing before the cursor is touched.
    /// Needs a display; skips without one.
    #[test]
    fn replace_word_at_inserts_after_whitespace_with_no_partial_word() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: as above.
            unsafe {
                let (buffer, end) = buffer_ending_with("if ");
                replace_word_at(buffer, &end, "header");
                let mut start = GtkTextIter::default();
                let mut new_end = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_get_end_iter(buffer, &mut new_end);
                let result =
                    take_string(gtk_text_buffer_get_text(buffer, &start, &new_end, GFALSE))
                        .unwrap_or_default();
                assert_eq!(result, "if header");
                g_object_unref(buffer.cast());
            }
        });
    }

    /// Item 171c: Ctrl+Space opens a matching list, Up/Down moves the
    /// selection, and accepting a candidate replaces the word under the
    /// cursor and closes the popup again. Builds a live page, unlike the
    /// two tests above, because the popup's own widgets live on the
    /// page's `UiState`, not on a bare buffer. "e" matches three base
    /// Sieve candidates ("elsif", "else", "exists"), RFC 5228 syntax a
    /// freshly built page's default (extension-less) form already
    /// offers, so Up/Down has more than one row to move between. Needs a
    /// display; skips without one.
    #[test]
    fn completion_opens_navigates_and_accepts_a_candidate() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; the window sinks the floating
            // page and owns its only reference, as the account editor does.
            // Both are destroyed before returning.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("e");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                open_completion(cell);
                {
                    let ui = cell.borrow();
                    let texts: Vec<&str> =
                        ui.completion_candidates.iter().map(|c| c.text).collect();
                    assert_eq!(
                        texts,
                        vec!["elsif", "else", "exists"],
                        "\"e\" should match these three base candidates, in table order"
                    );
                }

                move_completion_selection(cell, 1);
                assert_eq!(
                    cell.borrow().completion_selected,
                    1,
                    "Down did not move the selection to the second candidate"
                );
                move_completion_selection(cell, -1);
                assert_eq!(
                    cell.borrow().completion_selected,
                    0,
                    "Up did not move the selection back to the first candidate"
                );

                accept_completion(cell);
                assert!(
                    cell.borrow().completion_candidates.is_empty(),
                    "accepting a candidate did not close the popup"
                );
                let result = get_text(buffer.cast());
                assert_eq!(
                    result, "elsif",
                    "accept did not replace the partial word with the selected candidate"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// Item 192 R12: `accept_completion`'s own replacement of the word under
    /// the cursor is a buffer edit, which arms the same debounce typing
    /// does. Before this fix, the debounce's own auto-complete step saw the
    /// word it had just completed, matched it again, and reopened the
    /// popup; this drives that debounce firing directly, instead of waiting
    /// on a real timeout, to confirm it now leaves the popup closed. Needs a
    /// display; skips without one.
    #[test]
    fn accepting_a_candidate_does_not_reopen_the_popup_once_the_debounce_fires() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: as `completion_opens_navigates_and_accepts_a_candidate`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("e");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                open_completion(cell);
                assert!(
                    !cell.borrow().completion_candidates.is_empty(),
                    "setup: the popup did not open for \"e\""
                );

                accept_completion(cell);
                assert!(
                    cell.borrow().completion_candidates.is_empty(),
                    "accept did not close the popup"
                );

                run_pending_validation(cell, page.cast(), AutoComplete::Drive);
                assert!(
                    cell.borrow().completion_candidates.is_empty(),
                    "the debounce reopened the popup on the word accept just completed"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// Accessibility (item 174 (d)): the completion popup is its own
    /// top-level AT-SPI window, a sibling of the account editor rather
    /// than a child of it (confirmed live, 2026-11-16: a dump of the
    /// `evolution` application's own AT-SPI tree showed it next to the
    /// "Mail" frame and the "Account Editor" dialog). A screen reader
    /// walking from the editor never reaches it, so it needs a name and a
    /// list role of its own, and each row needs a list-item role. Needs a
    /// display; skips without one.
    #[test]
    fn the_completion_popup_and_its_rows_have_accessible_roles_and_a_name() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: as `completion_opens_navigates_and_accepts_a_candidate`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("e");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                open_completion(cell);
                let (completion_window, completion_list) = {
                    let ui = cell.borrow();
                    (ui.completion_window, ui.completion_list)
                };
                assert_eq!(
                    widget::get_accessible_role(completion_window.cast()),
                    evo_sys::ATK_ROLE_LIST,
                    "the completion popup keeps no role a screen reader can announce"
                );
                assert_eq!(
                    widget::get_accessible_name(completion_window.cast()),
                    translate(COMPLETION_LIST_NAME),
                    "the completion popup keeps no name a screen reader can announce"
                );
                let rows = gtk_container_get_children(completion_list.cast());
                assert!(!rows.is_null(), "the open popup has no row");
                let row = (*rows).data.cast::<GObject>();
                assert_eq!(
                    widget::get_accessible_role(row),
                    evo_sys::ATK_ROLE_LIST_ITEM,
                    "a completion row keeps no role a screen reader can announce"
                );
                g_list_free(rows);

                close_completion(cell);
                gtk_widget_destroy(window);
            }
        });
    }

    /// Item 180(e): while the popup is open, Right arrow accepts the
    /// selected candidate the same way Tab and Enter do. No display
    /// needed: `completion_key_action` is a pure function.
    #[test]
    fn right_arrow_accepts_like_tab_and_enter_while_the_popup_is_open() {
        assert_eq!(
            completion_key_action(GDK_KEY_Right, 0, true),
            CompletionKey::Accept
        );
        assert_eq!(
            completion_key_action(GDK_KEY_Tab, 0, true),
            CompletionKey::Accept
        );
        assert_eq!(
            completion_key_action(GDK_KEY_Return, 0, true),
            CompletionKey::Accept
        );
    }

    /// While the popup is open, Up and Down move its selection, Escape
    /// closes it, and another key closes it and still reaches the buffer.
    #[test]
    fn up_down_and_escape_drive_the_open_popup() {
        assert_eq!(
            completion_key_action(GDK_KEY_Up, 0, true),
            CompletionKey::MoveSelection(-1)
        );
        assert_eq!(
            completion_key_action(GDK_KEY_Down, 0, true),
            CompletionKey::MoveSelection(1)
        );
        assert_eq!(
            completion_key_action(GDK_KEY_Escape, 0, true),
            CompletionKey::Close
        );
        assert_eq!(
            completion_key_action(GDK_KEY_space, 0, true),
            CompletionKey::CloseAndPropagate
        );
    }

    /// With no popup, only Ctrl+Space opens it. Space alone and another
    /// key with Ctrl are left to the buffer.
    #[test]
    fn only_ctrl_space_opens_the_popup() {
        assert_eq!(
            completion_key_action(GDK_KEY_space, GDK_CONTROL_MASK, false),
            CompletionKey::Open
        );
        assert_eq!(
            completion_key_action(GDK_KEY_space, 0, false),
            CompletionKey::Ignore
        );
        assert_eq!(
            completion_key_action(GDK_KEY_Tab, GDK_CONTROL_MASK, false),
            CompletionKey::Ignore
        );
    }

    /// The Name column marks the script of the vacation responder and
    /// shows the name of another script as it is.
    #[test]
    fn the_name_column_marks_only_the_vacation_script() {
        let form = FiltersForm::from_cached(&[
            crate::filters::cache::CachedScript {
                name: "vacation".to_owned(),
                text: String::new(),
                active: true,
            },
            crate::filters::cache::CachedScript {
                name: "work".to_owned(),
                text: String::new(),
                active: false,
            },
        ]);
        assert_eq!(
            row_label(&form.entries()[0]),
            "vacation (used by the Vacation Responder)"
        );
        assert_eq!(row_label(&form.entries()[1]), "work");
        assert_eq!(shown_name("wo\u{202e}kr\nx"), "wokr x");
    }

    /// Item 180(e): with the popup closed, Right arrow is not a completion
    /// key, so the buffer moves the cursor as usual.
    #[test]
    fn right_arrow_with_no_popup_is_left_to_the_buffer() {
        assert_eq!(
            completion_key_action(GDK_KEY_Right, 0, false),
            CompletionKey::Ignore
        );
    }

    /// Iterates the default main context, blocking between rounds, until
    /// `done` is true or `timeout` elapses. The validate debounce (180(e)'s
    /// typing-triggered completion included) only fires on a real
    /// `g_timeout_add` source, so a test that waits for it must pump the
    /// loop itself; nothing else in this process does.
    fn pump_until(done: impl Fn() -> bool, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while !done() {
            assert!(
                Instant::now() < deadline,
                "main loop never fired the debounce"
            );
            // SAFETY: the default context; this test owns the thread.
            unsafe { g_main_context_iteration(ptr::null_mut(), GTRUE) };
        }
    }

    /// Item 180(e): typing two or more characters of a matching word opens
    /// the completion popup on its own, once the existing validate debounce
    /// fires, with no Ctrl+Space needed. Needs a display; skips without one.
    #[test]
    fn typing_two_characters_of_a_match_opens_completion_after_the_debounce() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; the window sinks the floating
            // page and owns its only reference, as the account editor does.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("el");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                pump_until(
                    || !cell.borrow().completion_candidates.is_empty(),
                    Duration::from_secs(5),
                );
                let texts: Vec<&str> = cell
                    .borrow()
                    .completion_candidates
                    .iter()
                    .map(|c| c.text)
                    .collect();
                assert_eq!(
                    texts,
                    vec!["elsif", "else"],
                    "typing \"el\" should auto-open the same matches an explicit trigger would"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// A load writes the script text into the page while the page sits on
    /// a hidden tab. The debounce of that write must not open the popup:
    /// the view has no window, so the popup would show at the top left of
    /// the screen. Needs a display; skips without one.
    #[test]
    fn the_debounce_does_not_open_completion_on_a_hidden_page() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; the window sinks the floating
            // page and owns its only reference. The window is never shown.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("keep;\n# todo: add el");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                assert_ne!(
                    cell.borrow().validate_timeout,
                    0,
                    "the edit armed no debounce"
                );

                pump_until(
                    || cell.borrow().validate_timeout == 0,
                    Duration::from_secs(5),
                );
                let window_shows = gtk_widget_get_visible(cell.borrow().completion_window);
                assert!(
                    cell.borrow().completion_candidates.is_empty() && window_shows == GFALSE,
                    "the popup opened for a page with no window"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// Item 180(e): typing a single character never auto-opens the popup
    /// (the "2+ characters" gate), even once the debounce fires. Needs a
    /// display; skips without one.
    #[test]
    fn typing_one_character_does_not_auto_open_completion() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: as the test above.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("e");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                // Wait past the debounce with no predicate to reach: there is
                // nothing to pump_until for here, so iterate a fixed stretch.
                // SAFETY: the default context; this test owns the thread.
                let deadline =
                    Instant::now() + Duration::from_millis(VALIDATE_DEBOUNCE_MS as u64 * 3);
                while Instant::now() < deadline {
                    g_main_context_iteration(ptr::null_mut(), GFALSE);
                }
                assert!(
                    cell.borrow().completion_candidates.is_empty(),
                    "a single typed character must not auto-open the popup"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// A Check click runs the pending debounce at once, but it does not open
    /// the completion popup. Needs a display; skips without one.
    #[test]
    fn a_check_click_inside_the_debounce_window_does_not_open_completion() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: as the tests above.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("el");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);
                assert_ne!(
                    cell.borrow().validate_timeout,
                    0,
                    "the edit did not arm the debounce"
                );

                on_check(ptr::null_mut(), page.cast());

                assert_eq!(
                    cell.borrow().validate_timeout,
                    0,
                    "Check did not run the debounce"
                );
                assert!(
                    cell.borrow().completion_candidates.is_empty(),
                    "a Check click opened the completion popup"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// Item 182(c): the completion popup's open/close/accept states are
    /// invisible to AT-SPI, so they trace instead. Needs a display; skips
    /// without one.
    #[test]
    fn completion_open_close_and_accept_trace_their_state() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: as `completion_opens_navigates_and_accepts_a_candidate`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                let cell = state(page.cast()).expect("a freshly built page has state");
                let buffer = cell.borrow().buffer;
                let text = cstring_lossy("e");
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, text.as_ptr(), -1);
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_place_cursor(buffer, &end);

                let (_, captured) = capture(|| {
                    open_completion(cell);
                    accept_completion(cell);
                });

                assert!(
                    has(&captured, Level::TRACE, "word", "e"),
                    "expected a traced word=\"e\" on open, got {captured:?}"
                );
                assert!(
                    has(&captured, Level::TRACE, "candidate_count", "3"),
                    "expected a traced candidate_count=3 on open, got {captured:?}"
                );
                assert!(
                    has(&captured, Level::TRACE, "accepted", "elsif"),
                    "expected a traced accepted=\"elsif\" on accept, got {captured:?}"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// GNOME HIG: 12px between a dialog's content and its edges. Needs a
    /// display; skips without one.
    #[test]
    fn the_name_dialog_has_a_hig_content_margin() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain toplevel window stands in for the live page;
            // `build_name_dialog` only passes it to `gtk_widget_get_toplevel`.
            // Both widgets are destroyed before returning.
            unsafe {
                let window = gtk_window_new(0);
                let (dialog, _entry) = build_name_dialog(window.cast(), c"Test", "x");

                let content_area = gtk_dialog_get_content_area(dialog.cast());
                assert_eq!(
                    gtk_container_get_border_width(content_area.cast()),
                    12,
                    "the content area has no HIG margin: content touches the dialog's edges"
                );

                gtk_widget_destroy(dialog);
                gtk_widget_destroy(window);
            }
        });
    }

    /// A fresh [`UiState`], not tied to any real widget.
    fn fresh_state() -> UiState {
        UiState {
            link: None,
            form: FiltersForm::default(),
            cache: None,
            showing: None,
            rules: None,
            force_text: false,
            syncing: false,
            store: ptr::null_mut(),
            view: ptr::null_mut(),
            source_label: ptr::null_mut(),
            source_view: ptr::null_mut(),
            buffer: ptr::null_mut(),
            status: StatusBar::null(),
            add: ptr::null_mut(),
            rename: ptr::null_mut(),
            remove: ptr::null_mut(),
            activate: ptr::null_mut(),
            deactivate: ptr::null_mut(),
            check: ptr::null_mut(),
            external_edit: ptr::null_mut(),
            edit_as_text: ptr::null_mut(),
            rules_box: ptr::null_mut(),
            rules_store: ptr::null_mut(),
            rules_view: ptr::null_mut(),
            rule_add: ptr::null_mut(),
            rule_edit: ptr::null_mut(),
            rule_remove: ptr::null_mut(),
            rule_up: ptr::null_mut(),
            rule_down: ptr::null_mut(),
            rule_enable: ptr::null_mut(),
            rule_disable: ptr::null_mut(),
            check_generation: 0,
            error_tag: ptr::null_mut(),
            validate_timeout: 0,
            saving_text: false,
            submitting: false,
            save_waits: false,
            busy: false,
            in_dialog: false,
            completion_window: ptr::null_mut(),
            completion_list: ptr::null_mut(),
            completion_candidates: Vec::new(),
            completion_selected: 0,
            suppress_next_auto_complete: false,
            offline: false,
            load: LoadWait::default(),
            shell: ptr::null_mut(),
            shell_online_handler: 0,
            shell_network_handler: 0,
            external_editor_session: None,
        }
    }

    /// A rule edit after a dialog changes the staged rules. It is refused
    /// when an answer took the rules away during the dialog.
    #[test]
    fn a_rule_edit_needs_the_staged_rules() {
        let cell = RefCell::new(fresh_state());
        assert_eq!(with_rules(&cell, |_| Ok(())), Err(CHANGED_DURING_DIALOG));
        cell.borrow_mut().rules = Some(RulesEditor::from_rules(Vec::new()));
        assert_eq!(with_rules(&cell, |_| Ok(())), Ok(true));
        assert_eq!(
            with_rules(&cell, |_| Err(rule_form::ALREADY_FIRST)),
            Err(rule_form::ALREADY_FIRST)
        );
    }

    /// Two Check clicks before the first answers: the first click's reply
    /// must not overwrite the second click's, once it lands later.
    #[test]
    fn a_stale_check_answer_is_not_current() {
        let mut state = fresh_state();

        let first = state.begin_check();
        let second = state.begin_check();

        assert!(
            !state.check_is_current(first),
            "a stale Check answer looked current"
        );
        assert!(
            state.check_is_current(second),
            "the latest Check answer was rejected"
        );
    }

    /// The shell destroys the account editor while a dialog runs. The page must
    /// stay alive until the action ends, and the action must not write or
    /// touch the destroyed page. Needs a display; skips without one.
    #[test]
    fn destroying_the_page_during_a_dialog_keeps_it_until_the_action_ends() {
        type Case = (unsafe fn(gpointer), Idle);
        type Idle = unsafe extern "C" fn(gpointer) -> gboolean;

        unsafe fn edit_rule(page: gpointer) {
            // SAFETY: the caller passes the live page.
            unsafe { act_rule(page, RuleAction::Edit) }
        }
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let cases: [(&str, Case); 3] = [
                ("add", (add_now, answer_rename)),
                ("rename", (rename_now, answer_rename)),
                ("edit rule", (edit_rule, answer_ok)),
            ];
            for (name, (act, answer)) in cases {
                let server = jmap_mock::MockServer::builder().start();
                // SAFETY: the window owns the only reference to the page.
                let events = unsafe {
                    let (window, page, _) = shown_page_in_rules_mode(&server);
                    let act = || act(page.cast());
                    close_editor_during_dialog(window, page, act, answer)
                };
                assert_eq!(events, PAGE_KEPT_AND_NO_WRITE, "{name}");
            }
        });
    }

    /// Layout (item 174 (a)): a long script or rule name must not force the
    /// page to scroll sideways. Without a fixed sizing mode, a tree view
    /// column's width request grows with its longest cell, and the page
    /// cannot scroll horizontally (`hscrollbar-policy` is `NEVER`), so the
    /// name column would otherwise widen the whole page past the window.
    /// Needs a display; skips without one.
    #[test]
    fn a_name_column_does_not_grow_with_its_content() {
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
                add_text_column(view, c"Name", 0, true);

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
                    fixed_width, NAME_COLUMN_WIDTH,
                    "the column has no fixed width to cap its size request at"
                );

                gtk_widget_destroy(view);
            }
        });
    }

    /// GNOME HIG (item 174 (c)): a name column fixed to [`NAME_COLUMN_WIDTH`]
    /// clips a longer name with no visual cue that it was cut off. The
    /// renderer needs `ellipsize` set to mark the cut with "…". Needs a
    /// display; skips without one.
    #[test]
    fn a_name_column_ellipsizes_a_clipped_name() {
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
                add_text_column(view, c"Name", 0, true);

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
                    "the renderer does not mark a clipped name with an ellipsis"
                );

                gtk_widget_destroy(view);
            }
        });
    }

    /// Accessibility (item 174 (d)): the script list and the rules list have
    /// no preceding label to name them for a screen reader through a
    /// `labelled-by` relation, unlike every other field on this page, so
    /// each needs its own accessible name. Needs a display; skips without
    /// one.
    #[test]
    fn the_script_and_rule_lists_have_accessible_names() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: two plain tree views, both destroyed before returning.
            unsafe {
                let mut types = [G_TYPE_STRING];
                let store = gtk_list_store_newv(1, types.as_mut_ptr());
                let view = gtk_tree_view_new_with_model(store.cast::<GtkTreeModel>());
                g_object_unref(store.cast());
                widget::set_accessible_name(view.cast(), &translate(SCRIPT_LIST_NAME));
                assert_eq!(
                    widget::get_accessible_name(view.cast()),
                    translate(SCRIPT_LIST_NAME),
                    "the script list keeps no name a screen reader can announce"
                );
                gtk_widget_destroy(view);

                let mut rule_types = [G_TYPE_STRING];
                let rules_store = gtk_list_store_newv(1, rule_types.as_mut_ptr());
                let rules_view = gtk_tree_view_new_with_model(rules_store.cast::<GtkTreeModel>());
                g_object_unref(rules_store.cast());
                widget::set_accessible_name(rules_view.cast(), &translate(RULE_LIST_NAME));
                assert_eq!(
                    widget::get_accessible_name(rules_view.cast()),
                    translate(RULE_LIST_NAME),
                    "the rules list keeps no name a screen reader can announce"
                );
                assert_ne!(
                    translate(SCRIPT_LIST_NAME),
                    translate(RULE_LIST_NAME),
                    "the two lists must not share one name"
                );
                gtk_widget_destroy(rules_view);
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
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens: `LoadOutcome::Offline` is applied directly.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                let _shell = crate::link::ShellOffline::set(true);
                apply_outcome(page, LoadOutcome::Offline, None);

                let status = state(page).unwrap().borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(OFFLINE),
                    "the status label does not say the account is offline"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// A private directory for one test's cache files, removed again when
    /// the test ends.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "evolution-jmap-filters-page-cache-test-{name}-{}-{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Item 180(c)'s cold-start half: a page built already offline, with a
    /// cache hit for its account, shows the cached script read-only instead
    /// of the plain offline message. Needs a display; skips without one.
    #[test]
    fn a_cold_start_cache_hit_shows_the_cached_script_read_only() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let dir = TempDir::new("cold-start-hit");
            cache::save(
                &dir.0,
                "account-1",
                &[cache::CachedScript {
                    name: "evolution-jmap".to_owned(),
                    text: "keep;\n".to_owned(),
                    active: true,
                }],
            )
            .unwrap();

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens: `LoadOutcome::Offline` is applied directly.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                let _shell = crate::link::ShellOffline::set(true);
                apply_outcome(page, LoadOutcome::Offline, Some((&dir.0, "account-1")));

                let cell = state(page).unwrap();
                assert_eq!(
                    cell.borrow().form.entries().len(),
                    1,
                    "the cached script must show in the list"
                );
                assert!(
                    cell.borrow().offline,
                    "a cache hit must lock the page like any other offline state"
                );

                let status = cell.borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(text, translate(OFFLINE));

                let source_view = cell.borrow().source_view;
                assert!(
                    !get_editable(source_view),
                    "a cached script must not be editable offline"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(c)'s cold-start half: a successful online load saves what it
    /// found, so a later cold start while offline can show it. Needs a
    /// display; skips without one.
    #[test]
    fn a_successful_load_saves_the_scripts_to_the_cache() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let dir = TempDir::new("save-on-load");
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = AccountLink::without_refresh(client, features);

            // Seeds one active script, the same way
            // `deactivating_disables_the_controls_before_the_worker_answers` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Activate(io::ActivationTarget::Created(
                        "new".to_owned(),
                    )),
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the active script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(
                    page,
                    LoadOutcome::Loaded((Arc::new(link), loaded)),
                    Some((&dir.0, "account-1")),
                );

                gtk_widget_destroy(page.cast());
            }

            let cached =
                cache::load(&dir.0, "account-1").expect("a successful load must write the cache");
            assert_eq!(cached.len(), 1);
            assert_eq!(cached[0].name, "evolution-jmap");
            assert_eq!(cached[0].text, "keep;\n");
            assert!(cached[0].active);
        });
    }

    /// A page started offline shows the cache, so a write of the page itself
    /// must reach it too. Needs a display; skips without one.
    #[test]
    fn a_write_of_the_page_updates_the_cache() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let dir = TempDir::new("save-on-write");
            let server = MockServer::builder().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = AccountLink::without_refresh(client, features);
            let seed = SavePlan {
                writes: vec![io::ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "work".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                activation: io::ActivationChange::Activate(io::ActivationTarget::Created(
                    "new".to_owned(),
                )),
                ..SavePlan::default()
            };
            io::save(&link, &seed).unwrap();
            let loaded = io::load(&link).unwrap();
            let cached = || cache::load(&dir.0, "account-1").unwrap();

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // The page lives until the destroy below, on this thread.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                apply_outcome(
                    page,
                    LoadOutcome::Loaded((Arc::new(link), loaded)),
                    Some((&dir.0, "account-1")),
                );
                assert!(cached()[0].active);
                let (view, add) = {
                    let ui = state(page).unwrap().borrow();
                    (ui.view, ui.add)
                };
                set_cursor(view, 0);

                deactivate_now(page.cast());
                pump_until(|| get_sensitive(add), Duration::from_secs(60));
                assert!(!cached()[0].active, "the cache still has the old scripts");

                set_cursor(view, 0);
                let cell = state(page).unwrap();
                let buffer = cell.borrow().buffer;
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_insert(buffer, &mut start, c"stop;\n".as_ptr(), -1);
                maybe_save_text(cell, page);
                pump_until(
                    || !state(page).unwrap().borrow().saving_text,
                    Duration::from_secs(60),
                );
                assert_eq!(cached()[0].text, "stop;\nkeep;\n");

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// `widget`'s `sensitive` property, the same way
    /// `delegates::page::get_sensitive` reads it.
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

    /// A `GtkTextView`'s own `editable` property, for item 180(c)'s tests.
    ///
    /// # Safety
    ///
    /// `view` must be a live `GtkTextView`.
    unsafe fn get_editable(view: *mut GtkWidget) -> bool {
        let mut editable: gboolean = GTRUE;
        // SAFETY: as the contract of this function.
        unsafe {
            g_object_get(
                view.cast(),
                c"editable".as_ptr(),
                &mut editable as *mut gboolean,
                ptr::null::<c_char>(),
            );
        }
        editable == GTRUE
    }

    /// Item 180(a)'s Deactivate mirrors Activate exactly: clicking it writes
    /// at once instead of waiting for the account editor's OK, and every
    /// script-list control stays insensitive, with a progress status, while
    /// that write is in flight. Needs a display; skips without one.
    #[test]
    fn deactivating_disables_the_controls_before_the_worker_answers() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one already-active script, the same way the io-level test
            // `activate_now_deactivates_and_reloads_in_one_call` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Activate(io::ActivationTarget::Created(
                        "new".to_owned(),
                    )),
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the active script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (view, status, add, rename, remove, activate, deactivate, check) = {
                    let ui = state(page).unwrap().borrow();
                    (
                        ui.view,
                        ui.status,
                        ui.add,
                        ui.rename,
                        ui.remove,
                        ui.activate,
                        ui.deactivate,
                        ui.check,
                    )
                };

                // Moving the list's cursor to row 0 also selects it (single
                // selection mode), the same way `selecting_a_delegate_enables_
                // revoke` (delegates/page.rs) selects a row with no real click.
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                deactivate_now(page.cast());

                for control in [add, rename, remove, activate, deactivate, check] {
                    assert!(
                        !get_sensitive(control),
                        "a control stayed usable while Deactivate's write was in flight"
                    );
                }
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(DEACTIVATING),
                    "the status label does not show progress while Deactivate's write is in flight"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 182(c): Activate and Deactivate trace the script name and the
    /// outcome of their write, since nothing on screen tells an AT-SPI
    /// client the write started or succeeded until the status label clears.
    /// Needs a display; skips without one.
    #[test]
    fn activate_now_and_deactivate_now_trace_the_script_name() {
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
            let link = AccountLink::without_refresh(client, features);

            // One inactive script: Activate needs a target, Deactivate then
            // reuses it once it is active.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (view, add) = {
                    let ui = state(page).unwrap().borrow();
                    (ui.view, ui.add)
                };
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let (_, activate_trace) = capture(|| {
                    activate_now(page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(&activate_trace, Level::TRACE, "script", "evolution-jmap"),
                    "expected activate to trace the script name, got {activate_trace:?}"
                );
                assert!(
                    has(
                        &activate_trace,
                        Level::TRACE,
                        "message",
                        "filters: script activate started"
                    ),
                    "expected an activate-started trace line, got {activate_trace:?}"
                );
                assert!(
                    has(
                        &activate_trace,
                        Level::TRACE,
                        "message",
                        "filters: script activated"
                    ),
                    "expected an activate-succeeded trace line, got {activate_trace:?}"
                );

                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let (_, deactivate_trace) = capture(|| {
                    deactivate_now(page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(&deactivate_trace, Level::TRACE, "script", "evolution-jmap"),
                    "expected deactivate to trace the script name, got {deactivate_trace:?}"
                );
                assert!(
                    has(
                        &deactivate_trace,
                        Level::TRACE,
                        "message",
                        "filters: script deactivate started"
                    ),
                    "expected a deactivate-started trace line, got {deactivate_trace:?}"
                );
                assert!(
                    has(
                        &deactivate_trace,
                        Level::TRACE,
                        "message",
                        "filters: script deactivated"
                    ),
                    "expected a deactivate-succeeded trace line, got {deactivate_trace:?}"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(a)'s Rename mirrors Activate/Deactivate once the name
    /// dialog answers: it writes at once instead of waiting for the account
    /// editor's OK, with every script-list control insensitive and a
    /// progress status while that write is in flight. Needs a display;
    /// skips without one.
    #[test]
    fn renaming_asks_for_a_name_then_disables_the_controls_before_the_worker_answers() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script, the same way
            // `deactivating_disables_the_controls_before_the_worker_answers`
            // seeds an active one: a rename needs no active script.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (view, status, add, rename, remove, activate, deactivate, check) = {
                    let ui = state(page).unwrap().borrow();
                    (
                        ui.view,
                        ui.status,
                        ui.add,
                        ui.rename,
                        ui.remove,
                        ui.activate,
                        ui.deactivate,
                        ui.check,
                    )
                };

                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                // Runs inside the dialog's own nested main loop: types a new
                // name, then answers OK.
                g_idle_add(Some(answer_rename), ptr::null_mut());
                rename_now(page.cast());

                for control in [add, rename, remove, activate, deactivate, check] {
                    assert!(
                        !get_sensitive(control),
                        "a control stayed usable while Rename's write was in flight"
                    );
                }
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(RENAMING),
                    "the status label does not show progress while Rename's write is in flight"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(a)'s last open row: editing a script's text saves it at
    /// once, once the local Sieve parse accepts it and the same debounce
    /// that drives that parse (item 171b) and completion (item 180(e))
    /// fires, instead of waiting for the account editor's OK. Verifies
    /// through a second, independent connection that the server actually
    /// holds the new text, not only that the page's own copy of it changed.
    /// Needs a display; skips without one.
    #[test]
    fn editing_the_script_text_saves_it_once_the_debounce_fires() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script under a name other than
            // `MANAGED_SCRIPT_NAME`, so the page stays in text mode: rules mode
            // (item 171a) replaces the text view the debounce save needs.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran. The
            // window gives the page a real `GdkWindow`, the same as the
            // completion tests need for their buffer edits.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let cell = state(page.cast()).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;

                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let (_, captured) = capture(|| {
                    let mut end = GtkTextIter::default();
                    gtk_text_buffer_get_end_iter(buffer, &mut end);
                    let added = cstring_lossy("stop;\n");
                    gtk_text_buffer_insert(buffer, &mut end, added.as_ptr(), -1);

                    pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                    pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                });
                // Item 182(c): the debounce save is invisible outside a trace
                // line, since nothing on screen distinguishes "staged" from
                // "written" at the moment it happens.
                assert!(
                    has(&captured, Level::TRACE, "script", "custom"),
                    "expected the write to trace the script's name, got {captured:?}"
                );
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "filters: script text write started"
                    ),
                    "expected a write-started trace line, got {captured:?}"
                );
                assert!(
                    has(
                        &captured,
                        Level::TRACE,
                        "message",
                        "filters: script text written"
                    ),
                    "expected a write-succeeded trace line, got {captured:?}"
                );

                gtk_widget_destroy(window);
            }

            // A second, independent connection: the save must have reached the
            // server, not only the page's own form.
            let verify_client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let verify_features =
                crate::session_cache::AccountFeatures::from_session(&verify_client.session())
                    .unwrap();
            let verify_link = AccountLink::without_refresh(verify_client, verify_features);
            let reloaded =
                io::load(&verify_link).expect("the server still answers SieveScript/get");
            let saved = reloaded
                .scripts
                .iter()
                .find(|script| script.script.name == "custom")
                .expect("the seeded script is still there");
            assert_eq!(
                saved.text, "keep;\nstop;\n",
                "the debounce must have saved the appended line to the server"
            );
        });
    }

    /// The user types again while the save of the earlier text is in flight.
    /// The answer of that save must not put the saved text back in the
    /// editor: the new text stays, the cursor stays, and the next save
    /// writes it. Needs a display; skips without one.
    /// Seeds one script `custom` on `server` and shows a loaded page with it
    /// selected, in a shown window. Returns the window and the page.
    ///
    /// # Safety
    ///
    /// GTK is initialised on this thread.
    unsafe fn shown_page_with_one_script(
        server: &jmap_mock::MockServer,
    ) -> (*mut GtkWidget, *mut GObject) {
        use jmap_client::{Client, Credentials};

        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = AccountLink::without_refresh(client, features);
        let seed = SavePlan {
            writes: vec![io::ScriptWrite::Create {
                key: "new".to_owned(),
                name: "custom".to_owned(),
                text: "keep;\n".to_owned(),
            }],
            destroys: Vec::new(),
            activation: io::ActivationChange::Keep,
            deactivate_first: false,
            if_in_state: None,
            baseline: io::Baseline::default(),
        };
        let loaded = match io::activate_now(&link, &seed).unwrap() {
            ActivateOutcome::Reloaded(loaded, _) => loaded,
            ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                panic!("seeding the script failed: {reason}")
            }
        };
        let gtype = register_static::<FiltersPage>();
        // SAFETY: the type is registered, and GTK runs on this thread.
        unsafe {
            let window = gtk_window_new(0);
            let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            gtk_container_add(window.cast(), page.cast());
            gtk_widget_show_all(window);
            apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);
            let cell = state(page.cast()).expect("a loaded page has state");
            let view = cell.borrow().view;
            let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
            gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
            gtk_tree_path_free(path);
            (window, page)
        }
    }

    /// The names of the controls that the user can still use.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live.
    unsafe fn usable_controls(cell: &RefCell<UiState>) -> Vec<&'static str> {
        let ui = cell.borrow();
        let controls = [
            ("list", ui.view),
            ("add", ui.add),
            ("rename", ui.rename),
            ("remove", ui.remove),
            ("activate", ui.activate),
            ("deactivate", ui.deactivate),
            ("check", ui.check),
            ("external edit", ui.external_edit),
        ];
        // SAFETY: every widget is a live child of the page.
        unsafe {
            let mut usable: Vec<&'static str> = controls
                .iter()
                .filter(|(_, widget)| gtk_widget_get_sensitive(*widget) == GTRUE)
                .map(|(name, _)| *name)
                .collect();
            if gtk_widget_get_sensitive(ui.source_view) == GTRUE
                && gtk_text_view_get_editable(ui.source_view) == GTRUE
            {
                usable.push("editor");
            }
            usable
        }
    }

    /// Pumps the main loop until the status label no longer shows `busy`.
    fn pump_until_status_is_not(cell: &RefCell<UiState>, busy: &CStr) {
        let status = cell.borrow().status;
        pump_until(
            || {
                // SAFETY: the label is a live child of the page.
                let text = unsafe { read_string(gtk_label_get_text(status.label().cast())) };
                text.unwrap_or_default() != translate(busy)
            },
            Duration::from_secs(5),
        );
    }

    fn panicking_save(_: &AccountLink, _: &SavePlan) -> Result<Saved, String> {
        panic!("a bug in the save of the scripts");
    }

    /// A panic on the save thread must reach the editor as an error. A task
    /// with no value gives FALSE and no error, and the editor reads that as
    /// a good save.
    #[test]
    fn a_panic_on_the_save_thread_fails_the_save() {
        use jmap_client::{Client, Credentials};

        let server = jmap_mock::MockServer::builder().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = Arc::new(AccountLink::without_refresh(client, features));
        let plan = SavePlan {
            writes: vec![io::ScriptWrite::Create {
                key: "new".to_owned(),
                name: "custom".to_owned(),
                text: "keep;\n".to_owned(),
            }],
            destroys: Vec::new(),
            activation: io::ActivationChange::Keep,
            deactivate_first: false,
            if_in_state: None,
            baseline: io::Baseline::default(),
        };
        // SAFETY: a plain object stands in for the page. The test owns one
        // reference to it and one to the task, and releases each. The test
        // frees the error.
        unsafe {
            let page = g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            );
            let job = Box::new(SubmitJob {
                link,
                plan,
                save: panicking_save,
                saved: Mutex::new(None),
            });
            let task = g_task_new(page.cast(), ptr::null_mut(), None, ptr::null_mut());
            gio_sys::g_task_set_task_data(task, Box::into_raw(job).cast(), Some(drop_job));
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

    /// The tag table of the buffer keeps the error tag. Before, the page kept
    /// a second reference, and each opened account editor leaked one tag.
    /// Needs a display; skips without one.
    #[test]
    fn the_error_tag_goes_with_the_page() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered, and GTK runs on this thread.
            // The weak pointer lives on this stack until the end of the test.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                let mut tag: gpointer = state(page)
                    .expect("a new page has state")
                    .borrow()
                    .error_tag
                    .cast();
                gobject_sys::g_object_add_weak_pointer(tag.cast(), &mut tag);
                gtk_widget_destroy(window);
                while g_main_context_iteration(ptr::null_mut(), GFALSE) != GFALSE {}
                let leaked = !tag.is_null();
                if leaked {
                    gobject_sys::g_object_remove_weak_pointer(tag.cast(), &mut tag);
                }
                assert!(!leaked, "the error tag outlived its page");
            }
        });
    }

    /// What [`record_submit`] got: the result and whether it had an error.
    type SubmitAnswer = Cell<Option<(gboolean, bool)>>;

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

    /// A panic while `submit` makes the plan must reach the editor as an
    /// error. A task with no value never calls back, and the editor waits.
    /// Needs a display; skips without one.
    #[test]
    fn a_panic_while_submit_plans_fails_the_save() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            let answer: SubmitAnswer = Cell::new(None);
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end. `answer` outlives the pump.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                // A held borrow makes the plan panic, as any bug there would.
                let held = cell.borrow_mut();
                submit(
                    page.cast(),
                    ptr::null_mut(),
                    Some(record_submit),
                    ptr::from_ref(&answer).cast_mut().cast(),
                );
                drop(held);
                pump_until(|| answer.get().is_some(), Duration::from_secs(5));
                assert_eq!(
                    answer.get(),
                    Some((GFALSE, true)),
                    "a submit that panicked must fail with an error"
                );
                gtk_widget_destroy(window);
            }
        });
    }

    #[test]
    fn a_button_write_locks_the_list_and_the_editor_until_it_answers() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                assert!(usable_controls(cell).contains(&"editor"));

                activate_now(page.cast());
                assert_eq!(
                    usable_controls(cell),
                    Vec::<&str>::new(),
                    "a control stays usable while Activate writes"
                );

                // The answer gives the controls back.
                pump_until_status_is_not(cell, ACTIVATING);
                let usable = usable_controls(cell);
                assert!(usable.contains(&"list"), "{usable:?}");
                assert!(usable.contains(&"editor"), "{usable:?}");
                assert!(usable.contains(&"deactivate"), "{usable:?}");

                gtk_widget_destroy(window);
            }
        });
    }

    /// A page for an account on `server` in a window, with its source and
    /// no load. The cache of the page is in `dir` until the guard drops.
    ///
    /// # Safety
    ///
    /// Call on the GTK test thread, after `gtk_init_check`.
    unsafe fn shown_page_for(
        server: &jmap_mock::MockServer,
        uid: &str,
        dir: &TempDir,
    ) -> (*mut GtkWidget, *mut GObject, CacheDirGuard) {
        use crate::link::connect_account_tests::{account_source, mock_port};

        cache::CACHE_DIR_IN_TEST.set(Some(dir.0.clone()));
        let source = account_source(
            uid,
            Some("127.0.0.1"),
            mock_port(server),
            None,
            "plain/password",
        );
        let gtype = register_static::<FiltersPage>();
        // SAFETY: the type is registered, and GTK runs on this thread.
        unsafe {
            let window = gtk_window_new(0);
            let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            gtk_container_add(window.cast(), page.cast());
            gtk_widget_show_all(window);
            state(page).unwrap().borrow_mut().load.set_source(source);
            (window, page, CacheDirGuard)
        }
    }

    /// Gives the cache directory of the user back to this thread on drop.
    struct CacheDirGuard;

    impl Drop for CacheDirGuard {
        fn drop(&mut self) {
            cache::CACHE_DIR_IN_TEST.set(None);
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
            let dir = TempDir::new("cold-offline-then-online");
            cache::save(
                &dir.0,
                "token:filters-cold-offline",
                &[cache::CachedScript {
                    name: "cached".to_owned(),
                    text: "keep;\n".to_owned(),
                    active: true,
                }],
            )
            .unwrap();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let (window, page, _cache) =
                    shown_page_for(&server, "token:filters-cold-offline", &dir);
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(true);
                start_load(page);
                assert!(
                    pump_until(|| status_text(cell) == translate(OFFLINE)),
                    "no offline note on a page opened offline"
                );
                assert_eq!(cell.borrow().form.entries().len(), 1, "no cached script");

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let text = status_text(cell);
                let scripts = cell.borrow().form.entries().len();
                let usable = usable_controls(cell);
                gtk_widget_destroy(window);
                assert!(loaded, "the page did not load after the shell went online");
                assert_eq!(text, "", "the offline note stayed after the load");
                assert_eq!(scripts, 0, "the cached script stayed after the load");
                assert!(
                    usable.contains(&"add"),
                    "the page stayed locked: {usable:?}"
                );
            }
        });
    }

    /// The page shows the cached rules offline, and the server holds a rule
    /// that another client added later. After the shell goes online, a rule
    /// action must start from the rules of the server. Needs a display; skips
    /// without one.
    #[test]
    fn a_rule_action_after_going_online_keeps_the_rule_of_another_client() {
        use crate::gtk_test_main::pump_until;
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            let both = [flag_rule("first", "one"), flag_rule("theirs", "two")];
            write_as_another_client(
                &server,
                &plan_of(
                    vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: MANAGED_SCRIPT_NAME.to_owned(),
                        text: rules::format(false).write(&both).unwrap(),
                    }],
                    Vec::new(),
                ),
            );
            let dir = TempDir::new("cold-offline-rules-then-online");
            let uid = "token:filters-cold-offline-rules";
            cache::save(
                &dir.0,
                uid,
                &[cache::CachedScript {
                    name: MANAGED_SCRIPT_NAME.to_owned(),
                    text: rules::format(false).write(&both[..1]).unwrap(),
                    active: false,
                }],
            )
            .unwrap();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let (window, page, _cache) = shown_page_for(&server, uid, &dir);
                let cell = state(page).unwrap();
                let shell = ShellOffline::set(true);
                start_load(page);
                assert!(pump_until(|| status_text(cell) == translate(OFFLINE)));
                assert!(
                    cell.borrow().rules.is_some(),
                    "the cached rules are not shown"
                );

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                assert!(pump_until(|| cell.borrow().link.is_some()));
                let rules_view = cell.borrow().rules_view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(rules_view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                act_rule(page.cast(), RuleAction::Disable);

                let mut expected = both.clone();
                expected[0].enabled = false;
                let text = cell.borrow().form.entries()[0].text.clone();
                gtk_widget_destroy(window);
                assert_eq!(
                    text,
                    rules::format(false).write(&expected).unwrap(),
                    "the rule action wrote the cached rules"
                );
            }
        });
    }

    /// A load that ends after the shell went offline gives a locked page.
    /// Before, the page was usable and a save gave a network error.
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
            let dir = TempDir::new("offline-during-load");
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let (window, page, _cache) =
                    shown_page_for(&server, "token:filters-offline-during-load", &dir);
                let cell = state(page).unwrap();

                let shell = ShellOffline::set(false);
                start_load(page);
                drop(shell);
                let _shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let loaded = pump_until(|| cell.borrow().link.is_some());
                let text = status_text(cell);
                let usable = usable_controls(cell);
                gtk_widget_destroy(window);
                assert!(loaded, "the load did not end");
                // The list stays usable offline, to read the scripts.
                assert_eq!(usable, ["list"], "usable while offline");
                assert_eq!(text, translate(OFFLINE), "no offline note after the load");
            }
        });
    }

    #[test]
    fn an_offline_flap_during_a_button_write_keeps_the_page_locked() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");

                activate_now(page.cast());
                apply_offline_change(page, true);
                apply_offline_change(page, false);
                assert_eq!(
                    usable_controls(cell),
                    Vec::<&str>::new(),
                    "the offline change made a control usable during the write"
                );

                // The offline change cleared the status label: wait on the flag.
                pump_until(|| !cell.borrow().busy, Duration::from_secs(5));
                assert!(usable_controls(cell).contains(&"deactivate"));

                gtk_widget_destroy(window);
            }
        });
    }

    #[test]
    fn an_offline_flap_during_a_text_save_keeps_the_buttons_locked() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;

                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let text = cstring_lossy("stop;\n");
                gtk_text_buffer_insert(buffer, &mut end, text.as_ptr(), -1);
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));

                apply_offline_change(page, true);
                apply_offline_change(page, false);
                // The editor stays usable during a text save; the buttons do not.
                assert_eq!(
                    usable_controls(cell),
                    vec!["list", "external edit", "editor"],
                    "the offline change made a button usable during the save"
                );

                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                gtk_widget_destroy(window);
            }
        });
    }

    #[test]
    fn a_debounce_that_fires_during_a_button_write_waits_for_it() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");

                activate_now(page.cast());
                // The debounce of an earlier edit fires before the answer.
                on_validate_timeout(page.cast());
                assert!(
                    !cell.borrow().saving_text,
                    "the debounce started a second write during the Activate write"
                );
                assert_ne!(
                    cell.borrow().validate_timeout,
                    0,
                    "the debounce did not try again later"
                );

                pump_until_status_is_not(cell, ACTIVATING);
                gtk_widget_destroy(window);
            }
        });
    }

    /// Replaces the script text in the editor, as typing does.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live.
    unsafe fn type_text(cell: &RefCell<UiState>, text: &str) {
        let buffer = cell.borrow().buffer;
        // SAFETY: a live buffer, and no borrow of `cell` is held.
        unsafe { set_text(buffer.cast(), text) };
    }

    /// The scripts of `server`: name, text and whether the script is active.
    fn scripts_on(server: &jmap_mock::MockServer) -> Vec<(String, String, bool)> {
        use jmap_client::{Client, Credentials};

        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = AccountLink::without_refresh(client, features);
        let loaded = io::load(&link).expect("the server answers SieveScript/get");
        loaded
            .scripts
            .into_iter()
            .map(|found| (found.script.name, found.text, found.script.is_active))
            .collect()
    }

    /// The count of `SieveScript/set` calls that got to `server`.
    fn sets_on(server: &jmap_mock::MockServer) -> usize {
        let calls = server.method_calls();
        calls.iter().filter(|m| *m == "SieveScript/set").count()
    }

    /// Submits `page` while the next `SieveScript/set` waits on the server
    /// for 1500 ms, longer than the debounce. `start` starts that write; the
    /// submit follows when `start` returns.
    ///
    /// # Safety
    ///
    /// `page` is a live, loaded page on the GTK test thread.
    unsafe fn submit_with_slow_set(
        server: &jmap_mock::MockServer,
        page: *mut GObject,
        start: impl FnOnce(),
    ) -> Option<String> {
        let hold = server.hold_next_method("SieveScript/set");
        start();
        let release = std::thread::spawn(move || {
            hold.wait_until_held(Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1500));
            hold.release();
        });
        // SAFETY: a live page, per the contract.
        let answer = unsafe { crate::gtk_test_main::submit(submit, submit_finish, page) };
        release.join().unwrap();
        answer
    }

    /// OK in the account editor during an Activate: the page wrote the
    /// activation a second time, and the server refused one of the two.
    #[test]
    fn a_submit_during_a_button_write_waits_for_it() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let before = sets_on(&server);
                let answer = submit_with_slow_set(&server, page, || activate_now(page.cast()));
                assert_eq!(answer, None, "the save of the editor failed");
                assert_eq!(sets_on(&server) - before, 1, "the page wrote two times");
                gtk_widget_destroy(window);
            }
            assert_eq!(
                scripts_on(&server),
                [("custom".to_owned(), "keep;\n".to_owned(), true)]
            );
        });
    }

    /// A different page of the account editor fails after this page saved.
    /// The user changes the script and clicks OK again.
    #[test]
    fn each_submit_saves_only_what_is_newer_than_the_last_one() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder()
                .sieve_vacation_script()
                .start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let before = sets_on(&server);
                let submit = || crate::gtk_test_main::submit(submit, submit_finish, page);
                cell.borrow_mut().form.add("second").unwrap();
                cell.borrow_mut().form.activate(1).unwrap();
                refresh(cell);
                assert_eq!(submit(), None, "the first save failed");
                assert_eq!(submit(), None, "a save with no change failed");
                assert_eq!(sets_on(&server) - before, 1, "a save wrote no change");

                cell.borrow_mut().form.remove(1).unwrap();
                refresh(cell);
                assert_eq!(submit(), None, "the save of the removal failed");
                assert_eq!(submit(), None, "the script was removed two times");
                type_text(cell, "discard;\n");
                assert_eq!(submit(), None, "the save of the text failed");

                // The vacation responder has the active script now.
                let link = cell.borrow().link.clone().unwrap();
                let on = serde_json::json!({ "isEnabled": true });
                link.call(|client| {
                    client.vacation_response_update(&link.features.account_id, on.clone())
                })
                .unwrap();
                type_text(cell, "stop;\n");
                assert_eq!(submit(), None, "the save beside the responder failed");
                cell.borrow_mut().form.activate(0).unwrap();
                let refused = submit().expect("the save turned the responder off");
                assert_eq!(refused, translate(io::SCRIPTS_CHANGED));
                gtk_widget_destroy(window);
            }
            let scripts = scripts_on(&server);
            assert_eq!(
                scripts[0],
                ("custom".to_owned(), "stop;\n".to_owned(), false)
            );
            assert!(scripts[1].2, "the responder is off");
        });
    }

    /// The text is on the server, but the page could not read the scripts
    /// again. OK must not write the same text with the old state.
    #[test]
    fn a_submit_after_a_text_save_with_a_failed_reload_works() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let before = sets_on(&server);
                server.fail_next_method_with_status("SieveScript/get", 403);
                type_text(cell, "discard;\n");
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                let submit = || crate::gtk_test_main::submit(submit, submit_finish, page);
                assert_eq!(submit(), None, "the save of the editor failed");
                assert_eq!(sets_on(&server) - before, 1, "the page wrote two times");

                type_text(cell, "stop;\n");
                assert_eq!(submit(), None, "the save of the newer text failed");
                gtk_widget_destroy(window);
            }
            assert_eq!(
                scripts_on(&server),
                [("custom".to_owned(), "stop;\n".to_owned(), false)]
            );
        });
    }

    /// OK in the account editor during the save of the typed text.
    #[test]
    fn a_submit_during_a_text_save_waits_for_it() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let before = sets_on(&server);
                let answer = submit_with_slow_set(&server, page, || {
                    type_text(cell, "discard;\n");
                    pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                    // The user types more, then clicks OK.
                    type_text(cell, "discard;\nstop;\n");
                });
                assert_eq!(answer, None, "the save of the editor failed");
                assert_eq!(sets_on(&server) - before, 2, "one save for each text");
                gtk_widget_destroy(window);
            }
            assert_eq!(
                scripts_on(&server),
                [("custom".to_owned(), "discard;\nstop;\n".to_owned(), false)]
            );
        });
    }

    /// The editor closes while a submit waits for a button write.
    #[test]
    fn a_submit_that_waits_ends_when_the_page_is_destroyed() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above. The window is live until the idle destroys it.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let answer = submit_with_slow_set(&server, page, || {
                    activate_now(page.cast());
                    dispatch::after_signal(page, "test", move |_| gtk_widget_destroy(window));
                });
                assert_eq!(answer, None);
            }
        });
    }

    /// The user types and clicks OK before the debounce fires. The debounce
    /// then wrote the same text during the save of the editor, and that save
    /// failed because the scripts on the server had changed.
    #[test]
    fn a_debounce_that_fires_during_a_submit_writes_nothing() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let before = sets_on(&server);
                let answer = submit_with_slow_set(&server, page, || type_text(cell, "discard;\n"));
                assert_eq!(answer, None, "the save of the editor failed");
                assert!(!cell.borrow().submitting, "the page stays locked");
                assert_eq!(
                    cell.borrow().validate_timeout,
                    0,
                    "the debounce writes the saved text one more time"
                );
                assert_eq!(sets_on(&server) - before, 1, "the page wrote two times");
                gtk_widget_destroy(window);
            }
            assert_eq!(
                scripts_on(&server),
                [("custom".to_owned(), "discard;\n".to_owned(), false)]
            );
        });
    }

    #[test]
    fn text_typed_during_a_save_stays_in_the_editor_and_is_saved_next() {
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
            let link = AccountLink::without_refresh(client, features);
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered. The window gives the page a
            // real `GdkWindow`, as the other buffer tests need.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let cell = state(page.cast()).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let first = cstring_lossy("stop;\n");
                gtk_text_buffer_insert(buffer, &mut end, first.as_ptr(), -1);
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));

                // The save is in flight. Its answer waits for the next pump.
                // Type at the start, so that the cursor is not at the end.
                let mut start = GtkTextIter::default();
                gtk_text_buffer_get_start_iter(buffer, &mut start);
                let second = cstring_lossy("discard;\n");
                gtk_text_buffer_insert(buffer, &mut start, second.as_ptr(), -1);
                gtk_text_buffer_place_cursor(buffer, &start);
                let typed = "discard;\nkeep;\nstop;\n";
                assert_eq!(get_text(buffer.cast()), typed);

                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                assert_eq!(
                    get_text(buffer.cast()),
                    typed,
                    "the answer of the save replaced the text typed during the save"
                );
                let mut cursor = GtkTextIter::default();
                gtk_text_buffer_get_iter_at_mark(
                    buffer,
                    &mut cursor,
                    gtk_text_buffer_get_insert(buffer),
                );
                assert_eq!(
                    evo_sys::gtk_text_iter_get_line(&cursor),
                    1,
                    "the answer of the save moved the cursor"
                );

                // The debounce that the second edit armed saves the new text.
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                assert_eq!(get_text(buffer.cast()), typed);

                gtk_widget_destroy(window);
            }

            let verify_client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let verify_features =
                crate::session_cache::AccountFeatures::from_session(&verify_client.session())
                    .unwrap();
            let verify_link = AccountLink::without_refresh(verify_client, verify_features);
            let reloaded = io::load(&verify_link).expect("the server answers SieveScript/get");
            let saved = reloaded
                .scripts
                .iter()
                .find(|script| script.script.name == "custom")
                .expect("the seeded script is still there");
            assert_eq!(
                saved.text, "discard;\nkeep;\nstop;\n",
                "the text typed during the first save did not reach the server"
            );
        });
    }

    /// Another client changes the script between the save of the page and the
    /// reload after it, while the user types. The next save must not replace
    /// the change of the other client. Needs a display; skips without one.
    #[test]
    fn text_typed_during_a_save_does_not_replace_a_newer_script_of_another_client() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).unwrap();
                let id = cell.borrow().form.entries()[0].id.clone().unwrap();

                let hold = server.hold_next_method("SieveScript/get");
                type_text(cell, "keep;\nstop;\n");
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                hold.wait_until_held(Duration::from_secs(10));
                type_text(cell, "discard;\nkeep;\nstop;\n");
                let theirs = io::ScriptWrite::Update {
                    id,
                    name: "custom".to_owned(),
                    text: "redirect \"other@example.com\";\n".to_owned(),
                };
                write_as_another_client(&server, &plan_of(vec![theirs], Vec::new()));
                hold.release();
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));

                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                let text = get_text(cell.borrow().buffer.cast());
                let status = status_text(cell);
                gtk_widget_destroy(window);

                assert_eq!(
                    scripts_on(&server)[0].1,
                    "redirect \"other@example.com\";\n",
                    "the save replaced the script of the other client"
                );
                assert_eq!(text, "discard;\nkeep;\nstop;\n", "the typed text is gone");
                assert!(
                    status.contains(&translate(io::SCRIPTS_CHANGED)),
                    "the page does not name the conflict: {status}"
                );
            }
        });
    }

    /// GTK ends a text at a NUL. The page must not save the part before it.
    /// Needs a display; skips without one.
    #[test]
    fn a_script_with_a_nul_is_shown_whole_and_not_saved_without_an_edit() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: the page is live until `gtk_widget_destroy` below.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).unwrap();
                let stored = "keep;\n# a\0b\nstop;\n";
                {
                    let mut ui = cell.borrow_mut();
                    let mut saved = Saved::default();
                    let id = ui.form.entries()[0].id.clone().unwrap();
                    saved.scripts.push(io::SavedScript {
                        key: None,
                        blob_id: id.clone(),
                        id,
                        name: "custom".to_owned(),
                        text: stored.to_owned(),
                    });
                    ui.form.set_text(0, stored).unwrap();
                    ui.form.take_saved(saved);
                }
                refresh(cell);

                let shown = get_text(cell.borrow().buffer.cast());
                flush(cell);
                let kept = cell.borrow().form.entries()[0].text.clone();
                let planned = cell.borrow().form.plan().unwrap().is_some();
                let edited = shown_text_is_edited(cell, &shown);
                gtk_widget_destroy(window);

                assert_eq!(shown, "keep;\n# a\u{fffd}b\nstop;\n");
                assert_eq!(kept, stored);
                assert!(!planned, "the page saves a script that nobody edited");
                assert!(!edited, "the page takes the shown text for an edit");
            }
        });
    }

    /// A Check click can race the instant-apply debounce save of the same
    /// text (item 180(a)): both validate the same script text with the
    /// server. Before this fix, `maybe_save_text`'s finish handler had no
    /// generation guard, so a save reply landing after a newer Check's own
    /// reply overwrote the status label with its own, stale, answer. The
    /// shared generation counter ([`UiState::begin_check`]) now makes the
    /// Check's answer win, since it starts after the save. Needs a
    /// display; skips without one.
    #[test]
    fn a_check_click_wins_over_a_racing_debounce_save_reply() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::MockServer;

        // The mock's canned long refusal for this marker (jmap-mock's own
        // `sieve::LONG_ERROR_TRIGGER`/`LONG_ERROR_DETAIL`, private to that
        // crate): a comment, so the local Sieve parser accepts it and the
        // debounce save fires.
        const TRIGGER_TEXT: &str = "keep;\n# trigger-long-error\n";
        const LONG_ERROR_DETAIL: &str = "rate limit exceeded (HTTP 429 / limit) on upload, retry \
after 265s: you have exceeded the number of requests this account may make in the current \
time window. Wait for the window to reset, or ask an administrator to raise the limit.";

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().sieve_validate_long_error().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script under a name other than
            // `MANAGED_SCRIPT_NAME`, so the page stays in text mode, as
            // `editing_the_script_text_saves_it_once_the_debounce_fires` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let cell = state(page.cast()).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let status = cell.borrow().status;

                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let added = cstring_lossy("# trigger-long-error\n");
                gtk_text_buffer_insert(buffer, &mut end, added.as_ptr(), -1);
                assert_eq!(get_text(buffer.cast()), TRIGGER_TEXT);

                // Catches the debounce save right as it starts: `saving_text`
                // is set synchronously, before the network round trip, so no
                // reply has landed yet. The Check click starts right after,
                // a later generation than the save's own.
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                on_check(ptr::null_mut(), page.cast());

                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(
                    || {
                        let text = read_string(gtk_label_get_text(status.label().cast()))
                            .unwrap_or_default();
                        text != translate(SAVING_TEXT) && text != translate(CHECKING)
                    },
                    Duration::from_secs(5),
                );

                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text, LONG_ERROR_DETAIL,
                    "a stale debounce-save reply overwrote the Check click's own answer"
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// The answer of an old Check arrives after the answer of a newer Check.
    /// The status keeps the newer answer. Needs a display; skips without one.
    #[test]
    fn the_answer_of_an_old_check_does_not_replace_a_newer_one() {
        use jmap_client::{Client, Credentials};
        use jmap_mock::{HoldPoint, MockServer};

        const TRIGGER_TEXT: &str = "keep;\n# trigger-long-error\n";

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = MockServer::builder().sieve_validate_long_error().start();
            let client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let features =
                crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
            let link = AccountLink::without_refresh(client, features);
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);
                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);
                let cell = state(page.cast()).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let status = cell.borrow().status;
                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);
                let shown =
                    || read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let added = cstring_lossy("# trigger-long-error\n");
                gtk_text_buffer_insert(buffer, &mut end, added.as_ptr(), -1);
                assert_eq!(get_text(buffer.cast()), TRIGGER_TEXT);
                // The debounce save of the edit is refused. Wait for its end.
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));

                // The first Check gets its refusal, but the answer waits.
                let hold =
                    server.hold_next_method_at("SieveScript/validate", HoldPoint::BeforeResponse);
                on_check(ptr::null_mut(), page.cast());
                hold.wait_until_held(Duration::from_secs(10));

                // The user makes the script valid and checks again.
                let mut start = GtkTextIter::default();
                let mut end = GtkTextIter::default();
                evo_sys::gtk_text_buffer_get_start_iter(buffer, &mut start);
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                evo_sys::gtk_text_buffer_delete(buffer, &mut start, &mut end);
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let valid = cstring_lossy("keep;\n");
                gtk_text_buffer_insert(buffer, &mut end, valid.as_ptr(), -1);
                on_check(ptr::null_mut(), page.cast());
                pump_until(
                    || shown() == translate(SCRIPT_VALID),
                    Duration::from_secs(5),
                );
                assert_eq!(shown(), translate(SCRIPT_VALID));

                // The old answer arrives now.
                hold.release();
                let deadline = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < deadline {
                    glib_sys::g_main_context_iteration(ptr::null_mut(), GFALSE);
                    std::thread::sleep(Duration::from_millis(10));
                }
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                assert_eq!(
                    shown(),
                    translate(SCRIPT_VALID),
                    "the answer of the old Check replaced the newer one"
                );
                gtk_widget_destroy(window);
            }
        });
    }

    /// A Check click inside the debounce window (item 192 R7) must not lose
    /// the edit it preempts. `on_check` cancels the pending debounce timer
    /// before it fires; this verifies the save it would have made still
    /// happens, through a second, independent connection, and that Check's
    /// own answer still reaches the status label. Needs a display; skips
    /// without one.
    #[test]
    fn a_check_click_inside_the_debounce_window_still_saves_the_edit() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script under a name other than
            // `MANAGED_SCRIPT_NAME`, so the page stays in text mode, as
            // `editing_the_script_text_saves_it_once_the_debounce_fires` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let cell = state(page.cast()).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let status = cell.borrow().status;

                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let added = cstring_lossy("stop;\n");
                gtk_text_buffer_insert(buffer, &mut end, added.as_ptr(), -1);

                // The edit above armed the debounce timer but the main loop
                // has not iterated, so it has not fired yet: Check races it
                // on purpose, inside the window `on_script_changed` opens.
                assert_ne!(
                    cell.borrow().validate_timeout,
                    0,
                    "the edit did not arm the debounce"
                );
                on_check(ptr::null_mut(), page.cast());

                pump_until(
                    || {
                        let text = read_string(gtk_label_get_text(status.label().cast()))
                            .unwrap_or_default();
                        text != translate(CHECKING) && !cell.borrow().saving_text
                    },
                    Duration::from_secs(5),
                );

                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(SCRIPT_VALID),
                    "Check's own answer must still reach the status label"
                );

                gtk_widget_destroy(window);
            }

            // A second, independent connection: the save the debounce would
            // have made must have reached the server, not only Check's own
            // read-only validation.
            let verify_client = Client::connect(server.origin(), Credentials::none()).unwrap();
            let verify_features =
                crate::session_cache::AccountFeatures::from_session(&verify_client.session())
                    .unwrap();
            let verify_link = AccountLink::without_refresh(verify_client, verify_features);
            let reloaded =
                io::load(&verify_link).expect("the server still answers SieveScript/get");
            let saved = reloaded
                .scripts
                .iter()
                .find(|script| script.script.name == "custom")
                .expect("the seeded script is still there");
            assert_eq!(
                saved.text, "keep;\nstop;\n",
                "a Check click inside the debounce window must not lose the edit"
            );
        });
    }

    /// A page that the shell destroys while something else still holds a
    /// reference to it must not keep a timer armed. The children of the page
    /// are gone after the destroy, but the qdata, and with it the state that
    /// points at those children, lives until the last reference goes. A
    /// debounce that fires in that window reads freed widgets.
    /// Needs a display; skips without one.
    #[test]
    fn destroying_the_page_cancels_the_pending_debounce() {
        use glib_sys::g_main_context_find_source_by_id;
        use gobject_sys::g_object_ref;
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
            let link = AccountLink::without_refresh(client, features);

            // One inactive script under a name other than `MANAGED_SCRIPT_NAME`
            // keeps the page in text mode, as the debounce save test needs.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs
            // `build_widgets`. The window sinks the floating page, as the
            // account editor does, and the extra reference below stands for
            // whatever else can hold a page across its destroy.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let view = state(page).expect("a loaded page has state").borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let buffer = state(page)
                    .expect("a loaded page has state")
                    .borrow()
                    .buffer;
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let added = cstring_lossy("stop;\n");
                gtk_text_buffer_insert(buffer, &mut end, added.as_ptr(), -1);

                let armed = state(page)
                    .expect("a loaded page has state")
                    .borrow()
                    .validate_timeout;
                assert_ne!(armed, 0, "the edit did not arm the debounce");

                g_object_ref(page);
                gtk_widget_destroy(window);
                assert!(
                    g_main_context_find_source_by_id(ptr::null_mut(), armed).is_null(),
                    "a destroyed page kept its debounce armed over its freed widgets"
                );
                g_object_unref(page);
            }
        });
    }

    /// Item 180(d): clicking the button with no script selected refuses
    /// instead of writing a temp file, the same guard [`on_check`] uses for
    /// [`NO_SCRIPT_SELECTED`]. Needs a display; skips without one.
    #[test]
    fn external_edit_with_no_selection_refuses() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs
            // `build_widgets`. No network call happens: nothing is ever loaded
            // into the form.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                let cell = state(page).expect("a freshly built page has state");

                start_external_edit_with_command(
                    cell,
                    page,
                    external_editor::EditorCommand::Command("true".to_owned()),
                );

                assert!(cell.borrow().external_editor_session.is_none());
                let status = cell.borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(text, translate(NO_SCRIPT_SELECTED));

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(d): with no editor command configured anywhere, the button
    /// shows a status note instead of guessing at the desktop's default
    /// handler for text, which [`start_external_edit_with_command`]'s own
    /// doc comment explains is a separate follow-up (that path starts no
    /// child process of ours to poll for completion). Needs a display;
    /// skips without one.
    #[test]
    fn external_edit_with_no_configured_command_shows_a_status_note() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs
            // `build_widgets`. No network call happens: the form is filled
            // directly, the same way a cold-start cache hit (item 180(c)) does.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                let cell = state(page).expect("a freshly built page has state");
                {
                    let mut ui = cell.borrow_mut();
                    ui.form = FiltersForm::from_cached(&[cache::CachedScript {
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                        active: false,
                    }]);
                    ui.form.select(Some(0));
                }

                start_external_edit_with_command(
                    cell,
                    page,
                    external_editor::EditorCommand::Default,
                );

                assert!(cell.borrow().external_editor_session.is_none());
                let status = cell.borrow().status;
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(text, translate(NO_EXTERNAL_EDITOR));

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(d): clicking "Edit in External Editor" writes the selected
    /// script to a private temp file and starts the chosen command; once
    /// that command changes the file and exits, the poll loop loads the new
    /// text into the buffer (so the existing debounce save applies to it,
    /// as a keystroke would) and removes the temp file. The command is a
    /// real `sh` subprocess, not a mock, so this exercises `write_temp_file`,
    /// `spawn` and `read_if_changed` together; [`start_external_edit_with_command`]
    /// takes the command directly so the test does not depend on this
    /// host's own GSettings, `$VISUAL` or `$EDITOR`. Needs a display; skips
    /// without one.
    #[test]
    fn external_edit_reloads_the_buffer_once_the_command_changes_the_file() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script under a name other than
            // `MANAGED_SCRIPT_NAME`, so the page stays in text mode, as
            // `editing_the_script_text_saves_it_once_the_debounce_fires` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "custom".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            // The fixture the fake "editor" command copies over the real temp
            // file once started, standing in for a user's edit and save.
            let dir = std::env::temp_dir();
            let fixture = dir.join(format!(
                "jmap-ui-external-edit-fixture-{}-{}.sieve",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::write(&fixture, "keep;\nstop;\n").unwrap();
            // `build_argv` appends the real temp file path as the command's
            // last argument; for `sh -c script arg0`, that path becomes `$0`
            // inside the script.
            let command = external_editor::EditorCommand::Command(format!(
                "sh -c 'sleep 0.05 && cat {} > \"$0\"'",
                fixture.display()
            ));

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let cell = state(page.cast()).expect("a loaded page has state");
                let view = cell.borrow().view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                start_external_edit_with_command(cell, page.cast(), command);
                let temp_path = cell
                    .borrow()
                    .external_editor_session
                    .as_ref()
                    .expect("a session starts when a command and a selection are present")
                    .path
                    .clone();
                assert!(temp_path.exists(), "the script is written to a temp file");
                assert_eq!(
                    std::fs::read_to_string(&temp_path).unwrap(),
                    "keep;\n",
                    "the temp file starts with the script's current text"
                );
                pump_until(
                    || cell.borrow().external_editor_session.is_none(),
                    Duration::from_secs(5),
                );

                let buffer = cell.borrow().buffer;
                assert_eq!(
                    get_text(buffer.cast()),
                    "keep;\nstop;\n",
                    "the buffer picks up the command's change once it exits"
                );
                assert!(
                    !temp_path.exists(),
                    "the temp file is removed once the session ends"
                );

                // Lets the debounce save this reload triggered finish before the
                // window (and the page's qdata) is torn down, the same
                // ordering `editing_the_script_text_saves_it_once_the_debounce_fires`
                // uses, so no timeout fires against a page mid-teardown.
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));

                gtk_widget_destroy(window);
            }
            std::fs::remove_file(&fixture).ok();
        });
    }

    /// Runs `command` as the external editor of one script, and returns the
    /// status text of the page after the editor ended.
    fn status_after_external_editor(command: &str) -> Option<String> {
        // SAFETY: no arguments. GTK stays on this thread for the whole test.
        if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
            eprintln!("skipped: no display for GTK");
            return None;
        }
        let gtype = register_static::<FiltersPage>();
        // SAFETY: the type is registered; `instance_init` runs
        // `build_widgets`. The page has no account, so no request goes out.
        unsafe {
            let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            let cell = state(page).expect("a freshly built page has state");
            {
                let mut ui = cell.borrow_mut();
                ui.form = FiltersForm::from_cached(&[cache::CachedScript {
                    name: "custom".to_owned(),
                    text: "keep;\n".to_owned(),
                    active: false,
                }]);
                ui.form.select(Some(0));
            }
            show_selected(cell);
            set_status(cell, "", StatusKind::Info);

            start_external_edit_with_command(
                cell,
                page,
                external_editor::EditorCommand::Command(command.to_owned()),
            );
            assert!(cell.borrow().external_editor_session.is_some());
            pump_until(
                || cell.borrow().external_editor_session.is_none(),
                Duration::from_secs(5),
            );

            let status = cell.borrow().status;
            let text = read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
            gtk_widget_destroy(page.cast());
            Some(text)
        }
    }

    /// `flatpak-spawn --host` without its permission ends this way.
    #[test]
    fn an_external_editor_that_fails_shows_its_exit_code() {
        crate::gtk_test_main::run(|| {
            if let Some(text) = status_after_external_editor("sh -c 'exit 7'") {
                assert_eq!(text, translate_with(EXTERNAL_EDITOR_FAILED, &["7"]));
            }
        });
    }

    #[test]
    fn an_external_editor_that_a_signal_ends_shows_a_message() {
        crate::gtk_test_main::run(|| {
            if let Some(text) = status_after_external_editor("sh -c 'kill -9 $$'") {
                assert_eq!(text, translate(EXTERNAL_EDITOR_KILLED));
            }
        });
    }

    #[test]
    fn an_external_editor_that_ends_well_shows_no_message() {
        crate::gtk_test_main::run(|| {
            if let Some(text) = status_after_external_editor("true") {
                assert_eq!(text, "");
            }
        });
    }

    #[test]
    fn an_edited_script_with_no_id_is_found_by_name_or_is_gone() {
        let scripts = |names: &[&str]| {
            let cached: Vec<_> = names
                .iter()
                .map(|name| cache::CachedScript {
                    name: (*name).to_owned(),
                    text: String::new(),
                    active: false,
                })
                .collect();
            FiltersForm::from_cached(&cached)
        };
        let mut script = EditedScript::of(&scripts(&["a", "b"]).entries()[1]);
        assert_eq!(script.find(&scripts(&["b"])), Some(0));
        assert_eq!(script.find(&scripts(&["a", "c"])), None);
    }

    /// A Remove of a row above the script in the external editor moves the
    /// rows. The text of the editor must still go into its own script.
    /// Needs a display; skips without one.
    #[test]
    fn external_edit_keeps_its_script_when_a_row_above_is_removed() {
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
            let link = AccountLink::without_refresh(client, features);

            let create = |key: &str, name: &str| io::ScriptWrite::Create {
                key: key.to_owned(),
                name: name.to_owned(),
                text: format!("# {name}\nkeep;\n"),
            };
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![
                        create("a", "first"),
                        create("b", "second"),
                        create("c", "third"),
                    ],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the scripts failed: {reason}")
                }
            };

            // The "editor" waits for `gate`, then writes the fixture into the temp file.
            let dir = std::env::temp_dir();
            let unique = format!(
                "{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let fixture = dir.join(format!("jmap-ui-external-edit-row-{unique}.sieve"));
            let gate = dir.join(format!("jmap-ui-external-edit-row-{unique}.gate"));
            std::fs::write(&fixture, "# edited\ndiscard;\n").unwrap();
            let command = external_editor::EditorCommand::Command(format!(
                "sh -c 'while [ ! -e {} ]; do sleep 0.02; done; cat {} > \"$0\"'",
                gate.display(),
                fixture.display()
            ));

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);
                let cell = state(page.cast()).expect("a loaded page has state");
                let row_of = |name: &str| {
                    cell.borrow()
                        .form
                        .entries()
                        .iter()
                        .position(|entry| entry.name == name)
                        .unwrap_or_else(|| panic!("no script {name}"))
                };
                let text_of = |name: &str| cell.borrow().form.entries()[row_of(name)].text.clone();
                assert!(row_of("first") < row_of("second") && row_of("second") < row_of("third"));

                let view = cell.borrow().view;
                let select = |row: usize| {
                    let path = gtk_tree_path_new_from_indicesv([row as i32].as_mut_ptr(), 1);
                    gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                    gtk_tree_path_free(path);
                };
                select(row_of("second"));
                start_external_edit_with_command(cell, page.cast(), command);
                assert!(cell.borrow().external_editor_session.is_some());

                select(row_of("first"));
                remove_now(page.cast());
                pump_until(|| !cell.borrow().busy, Duration::from_secs(5));
                assert_eq!(
                    cell.borrow().form.entries().len(),
                    2,
                    "the first script is gone"
                );

                std::fs::write(&gate, "").unwrap();
                pump_until(
                    || cell.borrow().external_editor_session.is_none(),
                    Duration::from_secs(5),
                );

                assert_eq!(
                    text_of("third"),
                    "# third\nkeep;\n",
                    "the text of the editor went into a different script"
                );
                assert_eq!(text_of("second"), "# edited\ndiscard;\n");

                // Lets the debounce save of the new text end before the teardown.
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));

                gtk_widget_destroy(window);
            }
            std::fs::remove_file(&fixture).ok();
            std::fs::remove_file(&gate).ok();
        });
    }

    /// Item 180(a)'s Add mirrors Rename once the name dialog answers: it
    /// writes at once instead of waiting for the account editor's OK, with
    /// every script-list control insensitive and a progress status while
    /// that write is in flight. Needs a display; skips without one.
    #[test]
    fn adding_asks_for_a_name_then_disables_the_controls_before_the_worker_answers() {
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
            let link = AccountLink::without_refresh(client, features);

            // Loads with no script at all: Add needs none, unlike Rename and
            // Deactivate's seeded fixtures.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: Vec::new(),
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the empty account failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (status, add, rename, remove, activate, deactivate, check) = {
                    let ui = state(page).unwrap().borrow();
                    (
                        ui.status,
                        ui.add,
                        ui.rename,
                        ui.remove,
                        ui.activate,
                        ui.deactivate,
                        ui.check,
                    )
                };

                // Runs inside the dialog's own nested main loop: answers OK with
                // the suggested name left as is, the way `answer_ok` answers
                // every other dialog with no change needed.
                g_idle_add(Some(answer_ok), ptr::null_mut());
                add_now(page.cast());

                for control in [add, rename, remove, activate, deactivate, check] {
                    assert!(
                        !get_sensitive(control),
                        "a control stayed usable while Add's write was in flight"
                    );
                }
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(ADDING),
                    "the status label does not show progress while Add's write is in flight"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 180(a)'s Remove mirrors Deactivate exactly: clicking it writes
    /// at once instead of waiting for the account editor's OK, and every
    /// script-list control stays insensitive, with a progress status, while
    /// that write is in flight. Needs a display; skips without one.
    #[test]
    fn removing_disables_the_controls_before_the_worker_answers() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one inactive script, the same way `renaming_asks_for_a_name_
            // then_disables_the_controls_before_the_worker_answers` does: a
            // removal needs no active script.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (view, status, add, rename, remove, activate, deactivate, check) = {
                    let ui = state(page).unwrap().borrow();
                    (
                        ui.view,
                        ui.status,
                        ui.add,
                        ui.rename,
                        ui.remove,
                        ui.activate,
                        ui.deactivate,
                        ui.check,
                    )
                };

                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                remove_now(page.cast());

                for control in [add, rename, remove, activate, deactivate, check] {
                    assert!(
                        !get_sensitive(control),
                        "a control stayed usable while Remove's write was in flight"
                    );
                }
                let text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    text,
                    translate(REMOVING),
                    "the status label does not show progress while Remove's write is in flight"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Item 182(c): Add, Rename and Remove each trace the script name and
    /// the outcome of their write, the same gap Activate and Deactivate had.
    /// Needs a display; skips without one.
    #[test]
    fn add_now_rename_now_and_remove_now_trace_the_script_name() {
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
            let link = AccountLink::without_refresh(client, features);

            // Loads with no script at all, the way `adding_asks_for_a_name_
            // then_disables_the_controls_before_the_worker_answers` does.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: Vec::new(),
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the empty account failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let add = { state(page).unwrap().borrow().add };

                // Runs inside the dialog's own nested main loop, the way
                // `adding_asks_for_a_name_then_disables_the_controls_before_
                // the_worker_answers` answers Add's dialog: keeps the
                // suggested name, `MANAGED_SCRIPT_NAME`.
                let (_, add_trace) = capture(|| {
                    g_idle_add(Some(answer_ok), ptr::null_mut());
                    add_now(page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(&add_trace, Level::TRACE, "script", MANAGED_SCRIPT_NAME),
                    "expected add to trace the script name, got {add_trace:?}"
                );
                assert!(
                    has(
                        &add_trace,
                        Level::TRACE,
                        "message",
                        "filters: script add started"
                    ),
                    "expected an add-started trace line, got {add_trace:?}"
                );
                assert!(
                    has(&add_trace, Level::TRACE, "message", "filters: script added"),
                    "expected an add-succeeded trace line, got {add_trace:?}"
                );

                let view = { state(page).unwrap().borrow().view };
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                // `answer_rename` types "Renamed" over whatever name is
                // suggested, the same dialog Add just answered with `answer_ok`.
                let (_, rename_trace) = capture(|| {
                    g_idle_add(Some(answer_rename), ptr::null_mut());
                    rename_now(page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(&rename_trace, Level::TRACE, "script", "Renamed"),
                    "expected rename to trace the new script name, got {rename_trace:?}"
                );
                assert!(
                    has(
                        &rename_trace,
                        Level::TRACE,
                        "message",
                        "filters: script rename started"
                    ),
                    "expected a rename-started trace line, got {rename_trace:?}"
                );
                assert!(
                    has(
                        &rename_trace,
                        Level::TRACE,
                        "message",
                        "filters: script renamed"
                    ),
                    "expected a rename-succeeded trace line, got {rename_trace:?}"
                );

                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                let (_, remove_trace) = capture(|| {
                    remove_now(page.cast());
                    pump_until(|| get_sensitive(add), Duration::from_secs(5));
                });
                assert!(
                    has(&remove_trace, Level::TRACE, "script", "Renamed"),
                    "expected remove to trace the script name, got {remove_trace:?}"
                );
                assert!(
                    has(
                        &remove_trace,
                        Level::TRACE,
                        "message",
                        "filters: script remove started"
                    ),
                    "expected a remove-started trace line, got {remove_trace:?}"
                );
                assert!(
                    has(
                        &remove_trace,
                        Level::TRACE,
                        "message",
                        "filters: script removed"
                    ),
                    "expected a remove-succeeded trace line, got {remove_trace:?}"
                );

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// The name of the selected script.
    fn selected_name(cell: &RefCell<UiState>) -> Option<String> {
        let ui = cell.borrow();
        let row = ui.form.selected()?;
        ui.form.entries().get(row).map(|entry| entry.name.clone())
    }

    /// The names of the listed scripts.
    fn script_names(cell: &RefCell<UiState>) -> Vec<String> {
        let ui = cell.borrow();
        ui.form.entries().iter().map(|e| e.name.clone()).collect()
    }

    /// Selects the script `name` in the list.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live, and no borrow of `cell` is held.
    unsafe fn select_script(cell: &RefCell<UiState>, name: &str) {
        let (view, row) = {
            let ui = cell.borrow();
            let row = ui.form.entries().iter().position(|e| e.name == name);
            (ui.view, row.expect("the script is in the list"))
        };
        // SAFETY: the view is live, and `row` is one of its rows.
        unsafe { set_cursor(view, row) };
        assert_eq!(selected_name(cell).as_deref(), Some(name));
    }

    /// Each button write selects its script and clears the status when the
    /// reload answers. Needs a display; skips without one.
    #[test]
    fn a_button_write_selects_its_script_and_clears_the_status() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");

                g_idle_add(Some(answer_ok), ptr::null_mut());
                add_now(page.cast());
                pump_until_status_is_not(cell, ADDING);
                assert_eq!(status_text(cell), "");
                assert_eq!(selected_name(cell).as_deref(), Some(MANAGED_SCRIPT_NAME));

                select_script(cell, "custom");
                activate_now(page.cast());
                pump_until_status_is_not(cell, ACTIVATING);
                assert_eq!(status_text(cell), "");
                assert_eq!(selected_name(cell).as_deref(), Some("custom"));
                let active = cell.borrow().form.active_row();
                assert_eq!(active, cell.borrow().form.selected());

                g_idle_add(Some(answer_rename), ptr::null_mut());
                rename_now(page.cast());
                pump_until_status_is_not(cell, RENAMING);
                assert_eq!(status_text(cell), "");
                assert_eq!(selected_name(cell).as_deref(), Some("Renamed"));

                deactivate_now(page.cast());
                pump_until_status_is_not(cell, DEACTIVATING);
                assert_eq!(status_text(cell), "");
                assert_eq!(selected_name(cell).as_deref(), Some("Renamed"));
                assert_eq!(cell.borrow().form.active_row(), None);

                remove_now(page.cast());
                pump_until_status_is_not(cell, REMOVING);
                assert_eq!(status_text(cell), "");
                assert_eq!(script_names(cell), [MANAGED_SCRIPT_NAME]);

                gtk_widget_destroy(window);
            }
        });
    }

    /// Waits for the write of one button to fail. Checks that the form is
    /// as `before` and that the status starts with `failed`.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live, and no borrow of `cell` is held.
    unsafe fn assert_refused(
        cell: &RefCell<UiState>,
        busy: &CStr,
        failed: &CStr,
        before: &[ScriptEntry],
        active: Option<usize>,
    ) {
        pump_until_status_is_not(cell, busy);
        let prefix = translate_with(failed, &[""]);
        // SAFETY: as the contract of this function.
        let text = unsafe { status_text(cell) };
        assert!(
            text.len() > prefix.len() && text.starts_with(&prefix),
            "{text:?}"
        );
        assert_eq!(cell.borrow().form.entries(), before);
        assert_eq!(cell.borrow().form.active_row(), active);
    }

    /// The server fails each Sieve method. Each button write fails, puts the
    /// form back and names its action in the status. Needs a display; skips
    /// without one.
    #[test]
    fn a_failed_button_write_undoes_its_change_and_names_its_action() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                // Two scripts, "custom" active, so that each button has work.
                g_idle_add(Some(answer_ok), ptr::null_mut());
                add_now(page.cast());
                pump_until_status_is_not(cell, ADDING);
                select_script(cell, "custom");
                activate_now(page.cast());
                pump_until_status_is_not(cell, ACTIVATING);
                // A dropped mock keeps the open connection and does not
                // answer on it, so the next call waits for its timeout.
                server
                    .state()
                    .lock()
                    .unwrap()
                    .hostile_scenarios
                    .insert(jmap_mock::HostileScenario::FailingAdvertisedCapability);
                let before = cell.borrow().form.entries().to_vec();
                let active = cell.borrow().form.active_row();
                assert!(active.is_some());

                select_script(cell, "custom");
                deactivate_now(page.cast());
                assert_refused(cell, DEACTIVATING, DEACTIVATE_FAILED, &before, active);

                select_script(cell, "custom");
                g_idle_add(Some(answer_rename), ptr::null_mut());
                rename_now(page.cast());
                assert_refused(cell, RENAMING, RENAME_FAILED, &before, active);

                select_script(cell, "custom");
                remove_now(page.cast());
                assert_refused(cell, REMOVING, REMOVE_FAILED, &before, active);

                select_script(cell, MANAGED_SCRIPT_NAME);
                activate_now(page.cast());
                assert_refused(cell, ACTIVATING, ACTIVATE_FAILED, &before, active);

                g_idle_add(Some(answer_rename), ptr::null_mut());
                add_now(page.cast());
                assert_refused(cell, ADDING, ADD_FAILED, &before, active);

                gtk_widget_destroy(window);
            }
        });
    }

    /// Before, a refused write showed its error as plain status text, the
    /// same look as "contacting the server". Needs a display; skips without
    /// one.
    #[test]
    fn a_failed_button_write_shows_an_error_bar_with_a_close_button() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                // The seed creates "custom" inactive; activate it first, so
                // Deactivate below has an active script to turn off.
                select_script(cell, "custom");
                activate_now(page.cast());
                pump_until_status_is_not(cell, ACTIVATING);
                assert!(cell.borrow().form.active_row().is_some());

                server
                    .state()
                    .lock()
                    .unwrap()
                    .hostile_scenarios
                    .insert(jmap_mock::HostileScenario::FailingAdvertisedCapability);

                select_script(cell, "custom");
                deactivate_now(page.cast());
                pump_until_status_is_not(cell, DEACTIVATING);

                let status = cell.borrow().status;
                let text = status_text(cell);
                let prefix = translate_with(DEACTIVATE_FAILED, &[""]);
                assert!(text.starts_with(&prefix), "{text:?}");
                assert_eq!(
                    gtk_info_bar_get_message_type(status.bar().cast()),
                    GTK_MESSAGE_ERROR
                );
                assert_eq!(gtk_widget_get_visible(status.close_button()), GTRUE);
                assert_eq!(gtk_widget_get_sensitive(status.close_button()), GTRUE);

                gtk_widget_destroy(window);
            }
        });
    }

    /// Item 180(c)'s "went offline while the page was open" half: going
    /// offline leaves every control insensitive and the buffer unchanged
    /// and non-editable, with the offline note; coming back online restores
    /// both the buffer's editability and the status label. Needs a
    /// display; skips without one.
    #[test]
    fn going_offline_locks_the_page_without_touching_the_buffer() {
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
            let link = AccountLink::without_refresh(client, features);

            // Seeds one editable, inactive script: the same create-only plan
            // `activate_now_deactivates_and_reloads_in_one_call` seeds, minus
            // its activation.
            let loaded = match io::activate_now(
                &link,
                &SavePlan {
                    writes: vec![io::ScriptWrite::Create {
                        key: "new".to_owned(),
                        name: "evolution-jmap".to_owned(),
                        text: "keep;\n".to_owned(),
                    }],
                    destroys: Vec::new(),
                    activation: io::ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: io::Baseline::default(),
                },
            )
            .unwrap()
            {
                ActivateOutcome::Reloaded(loaded, _) => loaded,
                ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                    panic!("seeding the script failed: {reason}")
                }
            };

            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens here: the load above already ran.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);

                let (
                    view,
                    status,
                    add,
                    rename,
                    remove,
                    activate,
                    deactivate,
                    check,
                    source_view,
                    buffer,
                ) = {
                    let ui = state(page).unwrap().borrow();
                    (
                        ui.view,
                        ui.status,
                        ui.add,
                        ui.rename,
                        ui.remove,
                        ui.activate,
                        ui.deactivate,
                        ui.check,
                        ui.source_view,
                        ui.buffer,
                    )
                };

                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                assert!(
                    get_sensitive(activate),
                    "the script's own button stayed insensitive before going offline"
                );
                let text_before = get_text(buffer.cast());

                let (_, captured) = capture(|| apply_offline_change(page, true));
                // Item 182(c): going offline while the page is open is invisible
                // to AT-SPI beyond the status label text, which a screen reader
                // already announces; the trace line is for a log-based check.
                assert!(
                    has(&captured, Level::TRACE, "offline", "true"),
                    "expected an offline=true trace line, got {captured:?}"
                );

                for control in [
                    add,
                    rename,
                    remove,
                    activate,
                    deactivate,
                    check,
                    source_view,
                ] {
                    assert!(
                        !get_sensitive(control),
                        "a control stayed usable after the shell went offline"
                    );
                }
                assert!(
                    !get_editable(source_view),
                    "the script stayed editable after the shell went offline"
                );
                assert_eq!(
                    get_text(buffer.cast()),
                    text_before,
                    "going offline changed the buffer text"
                );
                let offline_text =
                    read_string(gtk_label_get_text(status.label().cast())).unwrap_or_default();
                assert_eq!(
                    offline_text,
                    translate(OFFLINE),
                    "the status label does not say the shell is offline"
                );

                let (_, captured) = capture(|| apply_offline_change(page, false));
                assert!(
                    has(&captured, Level::TRACE, "offline", "false"),
                    "expected an offline=false trace line, got {captured:?}"
                );

                assert!(
                    get_sensitive(activate),
                    "the script's own button stayed insensitive after reconnecting"
                );
                assert!(
                    get_editable(source_view),
                    "the script stayed read-only after reconnecting"
                );
                assert_eq!(
                    get_text(buffer.cast()),
                    text_before,
                    "reconnecting changed the buffer text"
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

    /// A page whose first load failed has no link, so a later change of the
    /// shell state must not touch it. Needs a display; skips without one.
    #[test]
    fn a_page_with_no_link_ignores_a_shell_online_change() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered; `instance_init` runs `build_widgets`.
            // No network call happens: `LoadOutcome::Failed` is applied directly.
            unsafe {
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());

                let cell = state(page).unwrap();
                let label = cell.borrow().status.label();
                let text = || read_string(gtk_label_get_text(label.cast())).unwrap_or_default();
                let online = crate::link::ShellOffline::set(false);
                let failed = LoadOutcome::Failed("no route to host".to_owned());
                apply_outcome(page, failed, None);
                drop(online);
                let shown = text();
                assert!(shown.contains("no route to host"), "{shown}");

                for offline in [true, false] {
                    let _shell = crate::link::ShellOffline::set(offline);
                    apply_offline_change(page, offline);
                    assert!(!cell.borrow().offline, "a page with no link has no lock");
                    assert_eq!(text(), shown, "the message changed: offline = {offline}");
                }

                gtk_widget_destroy(page.cast());
            }
        });
    }

    /// Counts the GLib criticals that `body` logs. A critical is how GTK
    /// reports a call on something that is not the widget it expects, which
    /// is what a freed child looks like.
    fn criticals_from(body: impl FnOnce()) -> usize {
        static COUNT: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn count_one(
            _domain: *const c_char,
            level: GLogLevelFlags,
            _message: *const c_char,
            _data: gpointer,
        ) {
            if level & (G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING) != 0 {
                COUNT.fetch_add(1, Ordering::SeqCst);
            }
        }

        COUNT.store(0, Ordering::SeqCst);
        // SAFETY: the handler is a plain counter, and the previous one goes
        // back before this function returns.
        let previous = unsafe { g_log_set_default_handler(Some(count_one), ptr::null_mut()) };
        body();
        // SAFETY: `previous` is the handler this call replaced.
        unsafe { g_log_set_default_handler(previous, ptr::null_mut()) };
        COUNT.load(Ordering::SeqCst)
    }

    /// An answer that arrives after the shell destroyed the page must do
    /// nothing.
    ///
    /// [`crate::dispatch::spawn_for`] holds a weak reference, which only
    /// tells that the page is not finalized. The account editor, and a
    /// [`crate::hold::Hold`] across a dialog, both keep a reference over a
    /// destroy, so a load answer can still reach a page whose children the
    /// destroy already freed. Needs a display; skips without one.
    #[test]
    fn an_answer_after_the_destroy_leaves_the_freed_children_alone() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let gtype = register_static::<FiltersPage>();
            // SAFETY: the type is registered. The window sinks the floating
            // page, and the extra reference below stands for the one the
            // account editor keeps over a destroy.
            unsafe {
                let window = gtk_window_new(0);
                let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
                gtk_container_add(window.cast(), page.cast());
                gtk_widget_show_all(window);

                g_object_ref(page);
                gtk_widget_destroy(window);

                let criticals = criticals_from(|| {
                    apply_outcome(page, LoadOutcome::Failed("late answer".to_owned()), None);
                });
                assert_eq!(
                    criticals, 0,
                    "the late answer worked on the children the destroy freed"
                );
                assert!(
                    state(page).is_none(),
                    "a destroyed page must answer no state, so every handler stands down"
                );
                g_object_unref(page);
            }
        });
    }

    thread_local! {
        /// The step that [`run_step_then_answer_ok`] runs inside the nested
        /// main loop of a dialog.
        static DURING_DIALOG: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Runs the step in [`DURING_DIALOG`], then answers OK to the dialog.
    unsafe extern "C" fn run_step_then_answer_ok(data: gpointer) -> gboolean {
        if let Some(step) = DURING_DIALOG.with(|slot| slot.borrow_mut().take()) {
            step();
        }
        // SAFETY: this idle runs inside the nested loop of the dialog.
        unsafe { answer_ok(data) }
    }

    /// Runs the step in [`DURING_DIALOG`], then types a new name into the
    /// name dialog and answers OK, as [`answer_rename`] does.
    unsafe extern "C" fn run_step_then_answer_rename(data: gpointer) -> gboolean {
        if let Some(step) = DURING_DIALOG.with(|slot| slot.borrow_mut().take()) {
            step();
        }
        // SAFETY: this idle runs inside the nested loop of the dialog.
        unsafe { answer_rename(data) }
    }

    /// A rule with one condition on the subject that flags the message.
    fn flag_rule(name: &str, subject: &str) -> Rule {
        Rule {
            name: name.to_owned(),
            enabled: true,
            combine: crate::filters::rules::Combine::All,
            conditions: vec![crate::filters::rules::Condition {
                field: crate::filters::rules::Field::Subject,
                op: crate::filters::rules::Op::Contains,
                value: subject.to_owned(),
            }],
            actions: vec![crate::filters::rules::Action::Flag],
            stop: false,
        }
    }

    /// Writes `plan` through a second client of `server` and returns the
    /// reload, as the answer of a text save brings it.
    fn write_as_another_client(server: &jmap_mock::MockServer, plan: &SavePlan) -> Loaded {
        use jmap_client::{Client, Credentials};

        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = AccountLink::without_refresh(client, features);
        match io::activate_now(&link, plan).unwrap() {
            ActivateOutcome::Reloaded(loaded, _) => loaded,
            ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                panic!("the write failed: {reason}")
            }
        }
    }

    /// A plan that changes only the scripts in `writes` and `destroys`.
    fn plan_of(writes: Vec<io::ScriptWrite>, destroys: Vec<Id>) -> SavePlan {
        SavePlan {
            writes,
            destroys,
            activation: io::ActivationChange::Keep,
            deactivate_first: false,
            if_in_state: None,
            baseline: io::Baseline::default(),
        }
    }

    /// Shows a loaded page in rules mode: the managed script holds the rule
    /// "first", and the rule is selected. Returns the window, the page and
    /// the server id of the managed script.
    ///
    /// # Safety
    ///
    /// GTK is initialised on this thread.
    unsafe fn shown_page_in_rules_mode(
        server: &jmap_mock::MockServer,
    ) -> (*mut GtkWidget, *mut GObject, Id) {
        use jmap_client::{Client, Credentials};

        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features =
            crate::session_cache::AccountFeatures::from_session(&client.session()).unwrap();
        let link = AccountLink::without_refresh(client, features);
        let text = rules::format(false)
            .write(&[flag_rule("first", "one")])
            .unwrap();
        let loaded = match io::activate_now(
            &link,
            &plan_of(
                vec![io::ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: MANAGED_SCRIPT_NAME.to_owned(),
                    text,
                }],
                Vec::new(),
            ),
        )
        .unwrap()
        {
            ActivateOutcome::Reloaded(loaded, _) => loaded,
            ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                panic!("seeding the script failed: {reason}")
            }
        };
        let id = loaded.scripts[0]
            .script
            .id
            .clone()
            .expect("a stored script has an id");
        let gtype = register_static::<FiltersPage>();
        // SAFETY: the type is registered, and GTK runs on this thread.
        unsafe {
            let window = gtk_window_new(0);
            let page = g_object_new_with_properties(gtype, 0, ptr::null_mut(), ptr::null());
            gtk_container_add(window.cast(), page.cast());
            gtk_widget_show_all(window);
            apply_outcome(page, LoadOutcome::Loaded((Arc::new(link), loaded)), None);
            let cell = state(page.cast()).expect("a loaded page has state");
            let (view, rules_view) = {
                let ui = cell.borrow();
                (ui.view, ui.rules_view)
            };
            for tree in [view, rules_view] {
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(tree.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);
            }
            assert_eq!(
                cell.borrow().rules.as_ref().and_then(RulesEditor::selected),
                Some(0),
                "the page is not in rules mode with the rule selected"
            );
            (window, page, id)
        }
    }

    /// The text of the status label.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live.
    unsafe fn status_text(cell: &RefCell<UiState>) -> String {
        let status = cell.borrow().status;
        // SAFETY: the label is a live child of the page.
        unsafe { read_string(gtk_label_get_text(status.label().cast())) }.unwrap_or_default()
    }

    /// Another client removes the managed script, and the answer of a text
    /// save brings that reload while the rule dialog is open. The OK must
    /// not panic, and the page says why it did nothing. Needs a display;
    /// skips without one.
    #[test]
    fn a_reload_without_the_script_during_the_rule_dialog_is_refused() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: GTK is initialised, and the page stays live until the
            // window is destroyed at the end.
            unsafe {
                let (window, page, id) = shown_page_in_rules_mode(&server);
                let cell = state(page).expect("a loaded page has state");
                let reload = write_as_another_client(&server, &plan_of(Vec::new(), vec![id]));
                let page_for_step = page as usize;
                DURING_DIALOG.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        let cell = state(page_for_step as *mut GObject).unwrap();
                        let name = Some(MANAGED_SCRIPT_NAME.to_owned());
                        take_reload(&mut cell.borrow_mut(), reload, name, Vec::new());
                        refresh(cell);
                    }));
                });
                g_idle_add(Some(run_step_then_answer_ok), ptr::null_mut());
                act_rule(page.cast(), RuleAction::Edit);

                assert_eq!(
                    status_text(cell),
                    translate(CHANGED_DURING_DIALOG),
                    "the page did not say why the edit did nothing"
                );
                assert!(cell.borrow().form.entries().is_empty());
                gtk_widget_destroy(window);
            }
        });
    }

    /// Another client changes the rule of the managed script, and the
    /// answer of a text save brings that reload while the rule dialog is
    /// open. The OK must not write the old rule over the new one. Needs a
    /// display; skips without one.
    #[test]
    fn a_reload_with_a_new_rule_during_the_rule_dialog_keeps_the_new_rule() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page, id) = shown_page_in_rules_mode(&server);
                let cell = state(page).expect("a loaded page has state");
                let theirs = rules::format(false)
                    .write(&[flag_rule("theirs", "two")])
                    .unwrap();
                let reload = write_as_another_client(
                    &server,
                    &plan_of(
                        vec![io::ScriptWrite::Update {
                            id,
                            name: MANAGED_SCRIPT_NAME.to_owned(),
                            text: theirs.clone(),
                        }],
                        Vec::new(),
                    ),
                );
                let page_for_step = page as usize;
                DURING_DIALOG.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        let cell = state(page_for_step as *mut GObject).unwrap();
                        let name = Some(MANAGED_SCRIPT_NAME.to_owned());
                        take_reload(&mut cell.borrow_mut(), reload, name, Vec::new());
                        refresh(cell);
                    }));
                });
                g_idle_add(Some(run_step_then_answer_ok), ptr::null_mut());
                act_rule(page.cast(), RuleAction::Edit);

                assert_eq!(
                    cell.borrow().form.entries()[0].text,
                    theirs,
                    "the old rule of the dialog went over the rule of the other client"
                );
                assert_eq!(status_text(cell), translate(CHANGED_DURING_DIALOG));
                gtk_widget_destroy(window);
            }
        });
    }

    /// Another client adds a rule to the managed script, and the answer of a
    /// text save brings that reload. A later rule action must start from the
    /// new rules, not write the old ones over them. Needs a display; skips
    /// without one.
    #[test]
    fn a_rule_action_after_a_reload_keeps_the_rule_of_another_client() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page, id) = shown_page_in_rules_mode(&server);
                let cell = state(page).expect("a loaded page has state");
                let both = [flag_rule("first", "one"), flag_rule("theirs", "two")];
                let reload = write_as_another_client(
                    &server,
                    &plan_of(
                        vec![io::ScriptWrite::Update {
                            id,
                            name: MANAGED_SCRIPT_NAME.to_owned(),
                            text: rules::format(false).write(&both).unwrap(),
                        }],
                        Vec::new(),
                    ),
                );
                let name = Some(MANAGED_SCRIPT_NAME.to_owned());
                take_reload(&mut cell.borrow_mut(), reload, name, Vec::new());
                refresh(cell);
                let rules_view = cell.borrow().rules_view;
                let path = gtk_tree_path_new_from_indicesv([0].as_mut_ptr(), 1);
                gtk_tree_view_set_cursor(rules_view.cast(), path, ptr::null_mut(), GFALSE);
                gtk_tree_path_free(path);

                act_rule(page.cast(), RuleAction::Disable);

                let mut expected = both.clone();
                expected[0].enabled = false;
                let text = cell.borrow().form.entries()[0].text.clone();
                gtk_widget_destroy(window);
                assert_eq!(
                    text,
                    rules::format(false).write(&expected).unwrap(),
                    "the rule action wrote the rules from before the reload"
                );
            }
        });
    }

    /// The debounce of an earlier edit fires while the Rename dialog is
    /// open. It must not start a write, because the rename starts its own
    /// write after the dialog. Needs a display; skips without one.
    #[test]
    fn a_debounce_that_fires_during_the_name_dialog_waits() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                let text = cstring_lossy("stop;\n");
                gtk_text_buffer_insert(buffer, &mut end, text.as_ptr(), -1);
                let saved_during_dialog = Rc::new(Cell::new(false));
                let seen = Rc::clone(&saved_during_dialog);
                let page_for_step = page as usize;
                DURING_DIALOG.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        let page = page_for_step as *mut GObject;
                        on_validate_timeout(page.cast());
                        seen.set(state(page).unwrap().borrow().saving_text);
                    }));
                });
                g_idle_add(Some(run_step_then_answer_ok), ptr::null_mut());
                rename_now(page.cast());

                assert!(
                    !saved_during_dialog.get(),
                    "the debounce started a write while the name dialog was open"
                );
                pump_until(
                    || {
                        let ui = cell.borrow();
                        !ui.busy && !ui.saving_text
                    },
                    Duration::from_secs(5),
                );
                gtk_widget_destroy(window);
            }
        });
    }

    /// Another client renames the selected script, and the answer of a text
    /// save brings that reload while the Rename dialog is open. The OK must
    /// not rename the script that now sits at the old row. Needs a display;
    /// skips without one.
    #[test]
    fn a_reload_during_the_rename_dialog_is_refused() {
        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let id = cell.borrow().form.entries()[0]
                    .id
                    .clone()
                    .expect("a stored script has an id");
                let reload = write_as_another_client(
                    &server,
                    &plan_of(
                        vec![io::ScriptWrite::Update {
                            id,
                            name: "theirs".to_owned(),
                            text: "discard;\n".to_owned(),
                        }],
                        Vec::new(),
                    ),
                );
                let page_for_step = page as usize;
                DURING_DIALOG.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        let cell = state(page_for_step as *mut GObject).unwrap();
                        take_reload(&mut cell.borrow_mut(), reload, None, Vec::new());
                        refresh(cell);
                    }));
                });
                g_idle_add(Some(run_step_then_answer_rename), ptr::null_mut());
                rename_now(page.cast());

                assert_eq!(
                    script_names(cell),
                    vec!["theirs".to_owned()],
                    "the rename went to the script of the other client"
                );
                assert_eq!(status_text(cell), translate(CHANGED_DURING_DIALOG));
                pump_until(|| !cell.borrow().busy, Duration::from_secs(5));
                gtk_widget_destroy(window);
            }
        });
    }

    /// Adds a line to the shown script, as typing does.
    ///
    /// # Safety
    ///
    /// The widgets of `cell` are live, and no borrow of `cell` is held.
    unsafe fn type_stop(cell: &RefCell<UiState>) {
        let buffer = cell.borrow().buffer;
        let mut end = GtkTextIter::default();
        // SAFETY: the buffer is a live child of the page, per the contract.
        unsafe {
            gtk_text_buffer_get_end_iter(buffer, &mut end);
            gtk_text_buffer_insert(buffer, &mut end, c"stop;\n".as_ptr(), -1);
        }
    }

    /// The shell goes offline just after an edit. The save of the text and the
    /// save button must send nothing, and the text goes out after the
    /// reconnect with no new edit. Needs a display; skips without one.
    #[test]
    fn a_text_edited_before_the_shell_went_offline_is_saved_after_the_reconnect() {
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let shell = ShellOffline::set(false);
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                type_stop(cell);

                drop(shell);
                let shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                let before = server.api_requests();
                pump_until(
                    || cell.borrow().validate_timeout == 0,
                    Duration::from_secs(5),
                );
                let saving = cell.borrow().saving_text;
                let submitted = crate::gtk_test_main::submit(submit, submit_finish, page);
                let sent = server.api_requests() - before;
                let note = status_text(cell);

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                pump_until(
                    || {
                        let ui = cell.borrow();
                        !ui.saving_text && matches!(ui.form.plan(), Ok(None))
                    },
                    Duration::from_secs(5),
                );
                let saved = matches!(cell.borrow().form.plan(), Ok(None));
                let text = cell.borrow().form.entries()[0].text.clone();
                gtk_widget_destroy(window);

                assert!(!saving, "the text save started while offline");
                assert_eq!(submitted, Some(translate(OFFLINE)));
                assert_eq!(sent, 0, "an offline page sent a request");
                assert_eq!(note, translate(OFFLINE));
                assert!(saved, "the text was not saved after the reconnect");
                assert_eq!(text, "keep;\nstop;\n");
            }
        });
    }

    /// The shell goes offline while the Rename dialog is open. The OK must
    /// send nothing, and the script keeps its name. Needs a display; skips
    /// without one.
    #[test]
    fn a_name_dialog_answered_after_the_shell_went_offline_sends_nothing() {
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let _shell = ShellOffline::set(true);
                let page_for_step = page as usize;
                DURING_DIALOG.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        apply_offline_change(page_for_step as *mut GObject, true);
                    }));
                });
                let before = server.api_requests();
                g_idle_add(Some(run_step_then_answer_rename), ptr::null_mut());
                rename_now(page.cast());

                let busy = cell.borrow().busy;
                pump_until(|| !cell.borrow().busy, Duration::from_secs(5));
                let sent = server.api_requests() - before;
                let names = script_names(cell);
                let note = status_text(cell);
                let usable = usable_controls(cell);
                gtk_widget_destroy(window);
                assert!(!busy, "the rename started a write while offline");
                assert_eq!(sent, 0, "an offline page sent a request");
                assert_eq!(names, vec!["custom".to_owned()]);
                assert_eq!(note, translate(OFFLINE));
                assert_eq!(
                    usable,
                    vec!["list"],
                    "a control other than the list is usable"
                );
            }
        });
    }

    /// The text of the script "custom" on the server.
    fn custom_on_server(server: &jmap_mock::MockServer) -> String {
        // An empty plan writes nothing and returns the scripts.
        let loaded = write_as_another_client(server, &plan_of(Vec::new(), Vec::new()));
        let custom = loaded.scripts.iter().find(|s| s.script.name == "custom");
        custom.expect("the script is on the server").text.clone()
    }

    /// Pumps the main loop until the page has no save to do.
    fn pump_saves(cell: &RefCell<UiState>) {
        crate::gtk_test_main::pump_until(|| {
            let ui = cell.borrow();
            ui.validate_timeout == 0 && !ui.saving_text && matches!(ui.form.plan(), Ok(None))
        });
    }

    /// The user looks at another script while offline, and that script has a
    /// problem of its own. The text that waits is still saved after the
    /// reconnect. Needs a display; skips without one.
    #[test]
    fn a_waiting_text_is_saved_while_a_script_with_a_problem_is_shown() {
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let shell = ShellOffline::set(false);
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let other = io::ScriptWrite::Create {
                    key: "other".to_owned(),
                    name: "other".to_owned(),
                    text: "keep;\n".to_owned(),
                };
                let mut loaded =
                    write_as_another_client(&server, &plan_of(vec![other], Vec::new()));
                for script in &mut loaded.scripts {
                    if script.script.name == "other" {
                        script.text = "if {\n".to_owned();
                    }
                }
                cell.borrow_mut().form = FiltersForm::from_loaded(loaded);
                refresh(cell);
                select_script(cell, "custom");
                type_stop(cell);

                drop(shell);
                let shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                pump_until(|| cell.borrow().save_waits, Duration::from_secs(5));
                select_script(cell, "other");

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                pump_saves(cell);
                let text = custom_on_server(&server);
                gtk_widget_destroy(window);
                assert_eq!(text, "keep;\nstop;\n");
            }
        });
    }

    /// The connection ends during the save of a text. The page saves the text
    /// after the reconnect. Needs a display; skips without one.
    #[test]
    fn a_text_save_that_fails_offline_runs_again_after_the_reconnect() {
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let shell = ShellOffline::set(false);
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                server.fail_next_method_with_status("SieveScript/set", 503);
                type_stop(cell);
                pump_until(|| cell.borrow().saving_text, Duration::from_secs(5));

                drop(shell);
                let shell = ShellOffline::set(true);
                apply_offline_change(page, true);
                pump_until(|| !cell.borrow().saving_text, Duration::from_secs(5));
                let after_failure = custom_on_server(&server);

                drop(shell);
                let _shell = ShellOffline::set(false);
                apply_offline_change(page, false);
                pump_saves(cell);
                let text = custom_on_server(&server);
                gtk_widget_destroy(window);
                assert_eq!(after_failure, "keep;\n", "the first save did not fail");
                assert_eq!(text, "keep;\nstop;\n");
            }
        });
    }

    /// A text that the user typed and that has a problem stays in the editor.
    /// The page sends nothing. Needs a display; skips without one.
    #[test]
    fn a_typed_text_with_a_problem_is_not_sent() {
        use crate::link::ShellOffline;

        crate::gtk_test_main::run(|| {
            // SAFETY: no arguments. GTK stays on this thread for the whole test.
            if unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            let server = jmap_mock::MockServer::builder().start();
            // SAFETY: as above.
            unsafe {
                let _shell = ShellOffline::set(false);
                let (window, page) = shown_page_with_one_script(&server);
                let cell = state(page).expect("a loaded page has state");
                let buffer = cell.borrow().buffer;
                let mut end = GtkTextIter::default();
                gtk_text_buffer_get_end_iter(buffer, &mut end);
                gtk_text_buffer_insert(buffer, &mut end, c"if {\n".as_ptr(), -1);
                pump_until(
                    || cell.borrow().validate_timeout == 0,
                    Duration::from_secs(5),
                );
                let saving = cell.borrow().saving_text;
                gtk_widget_destroy(window);
                assert!(!saving, "a script with a problem was sent");
            }
        });
    }
}
