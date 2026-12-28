// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// This build script follows the same pattern as eds-sys's build.rs, in the
// sibling crate one level up. It generates the bindings at build time and
// does not check them into git. Evolution's class structs change between
// releases. A stale checked-in binding would give a silently wrong ABI
// instead of a build failure. tests/layout.rs checks the generated result
// against the running GObject type system.

use std::env;
use std::path::PathBuf;

/// Evolution 3.56 (Ubuntu 26.04) is the minimum supported version. A lower
/// minimum would claim support for a release never tested against this crate.
const MIN_EVO: &str = "3.56";

/// This crate subclasses these classes, or reads fields from them. Bindgen
/// must generate their real layout. It must not leave them opaque.
///
/// `EMailConfigServiceBackend` backs the mail provider page.
/// `ESourceConfigBackend` backs the *New Address Book* and *New Calendar*
/// dialogs. It is the more load-bearing of the two classes: its
/// `class_init` writes four vfunc slots, and `tests/source_config.rs` checks
/// each one. `ESourceConfig` itself stays an [`EVO_HANDLES`] entry instead.
/// It is a `GtkBox`, and nothing here subclasses or allocates one.
///
/// `EConfigLookupWorker` is an interface this crate implements, for OAuth
/// 2.0 setup-time discovery. `jmap-config/src/oauth2_service.rs` uses the
/// same pattern for `EOAuth2Service`. Its vtable layout matters for this
/// reason. `EConfigLookup` does not join this allowlist: nothing here
/// subclasses it, so it stays an [`EVO_HANDLES`] entry. `EConfigLookupResult`
/// (and `EConfigLookupResultSimple`) is the worker's result type, built with
/// plain `g_object_new`. `EConfigLookupResultKind` is its constructor's enum
/// argument. Both facts come from reading `e-config-lookup-result-simple.c`
/// in EDS `master`, not from assumption.
const ALLOWED_TYPES: &[&str] = &[
    "EMailConfigServiceBackend.*",
    "EConfigLookupWorker.*",
    "EConfigLookupResult.*",
    // `e_config_lookup_get_source`'s argument type. It names which of the
    // assistant's sources a worker asks for. A plain C enum, like
    // `ECalClientSourceType`.
    "EConfigLookupSourceKind",
    "ESourceConfigBackend.*",
    // jmap-ui's vacation page implements this interface. `interface_init`
    // writes `submit` and `submit_finish` into its fields, so the layout
    // matters. This is an exact name, not a prefix. `EMailConfigPage` itself
    // stays opaque.
    "EMailConfigPageInterface",
    // `e_cal_source_config_get_source_type`'s return type. It is a plain C
    // enum. Unlike an object, a second generated copy cannot disagree in
    // layout.
    "ECalClientSourceType",
    // The EUIManager struct. jmap-ui builds an array of these by value
    // for `e_ui_manager_add_actions_with_eui_data`.
    "EUIActionEntry",
    // `atk_object_set_role`'s argument. A plain C enum from `atk/atkobject.h`,
    // reached through `gtkwidget.h`'s own include of it; no layout to
    // disagree about, the same reasoning as `ECalClientSourceType` above.
    "AtkRole",
];

/// Two sets of C `#define` constants, generated as `&CStr`. The first set,
/// from `e-config-lookup.h`, names the parameters `EConfigLookupWorker::run`
/// reads its email address and server list under. The second set, from
/// `e-config-lookup-result.h`, lists result priorities. `run()` derives its
/// own priority from these.
const ALLOWED_VARS: &[&str] = &[
    "E_CONFIG_LOOKUP_PARAM_.*",
    "E_CONFIG_LOOKUP_RESULT_PRIORITY_.*",
];

/// The class's own accessors, plus the one function this crate calls on the
/// page it extends. This crate does not subclass the page, so it lists each
/// function by name instead of by prefix. The prefix
/// `e_mail_config_service_page_.*` would also pull in the page's scratch
/// sources, backend lookup, and auto-configuration functions.
const ALLOWED_FUNCTIONS: &[&str] = &[
    "e_mail_config_service_backend_.*",
    "e_mail_config_service_page_get_email_address",
    // `insert_widgets` calls this back on the page when an entry changes.
    // It asks the page to run `check_complete` again.
    "e_mail_config_page_changed",
    // `EConfigLookupWorker`'s own wrapper functions: `get_type`, the
    // display-name dispatch, and `run`.
    "e_config_lookup_worker_.*",
    // The `EConfigLookup` calls `JmapConfigLookup` needs. It registers
    // itself in `constructed()`, then hands back a result in `run()`.
    "e_config_lookup_get_type",
    "e_config_lookup_register_worker",
    "e_config_lookup_add_result",
    // The account a re-run lookup targets. `run()` seeds its probe from the
    // host that account already names.
    "e_config_lookup_get_source",
    // `EConfigLookupResultSimple`'s constructor, plus the setters `run()`
    // uses: a string setter for each `[Collection]`, `[Authentication]`,
    // `[Security]`, and `[JMAP OAuth2]` field; a boolean setter for the
    // three `*-enabled` flags; a uint setter for `[Authentication] port`.
    // No field of this worker's result is an int, double, enum, or
    // arbitrary value, so this list omits those setters.
    "e_config_lookup_result_simple_new",
    // The parent type of `jmap-config`'s own result class, which overrides
    // `configure_source`.
    "e_config_lookup_result_simple_get_type",
    "e_config_lookup_result_simple_add_string",
    "e_config_lookup_result_simple_add_boolean",
    "e_config_lookup_result_simple_add_uint",
    // The results table of the collection wizard groups results by kind.
    // `jmap-config` reads the kind to find the Mail Receive and Mail Send rows.
    "e_config_lookup_result_get_kind",
    // `ESourceConfigBackend`'s own wrappers: the class this crate subclasses.
    "e_source_config_backend_.*",
    // Only `get_type` is here. `tests/source_config.rs` uses it to confirm
    // that the [`EVO_HANDLES`] entry really is this `GtkBox`. The rest of
    // `ESourceConfig` can join this list once `insert_widgets` needs it.
    "e_source_config_get_type",
    // The two derived config classes. This crate uses the GType that
    // `class_init` writes into `EExtensionClass::extensible_type`, and one
    // vfunc call, `_get_source_type` (the whole content of `allow_creation`
    // on the calendar side). This list omits `_add_offline_toggle` and
    // `_add_autocomplete_check`: no vfunc here builds a widget.
    "e_book_source_config_get_type",
    "e_cal_source_config_get_type",
    "e_cal_source_config_get_source_type",
    // The notebook: its GType, a function to add a page, and the two
    // sources the vacation extension gates on (account) and connects with
    // (collection).
    "e_mail_config_notebook_get_type",
    "e_mail_config_notebook_add_page",
    "e_mail_config_notebook_get_account_source",
    "e_mail_config_notebook_get_collection_source",
    // The GType the vacation page registers itself as implementing.
    "e_mail_config_page_get_type",
    // The composer, for jmap-ui's scheduled send. This crate uses its
    // GType, the editor the UI merge goes through, the header table the
    // From gate reads, and the async function pair that builds the message
    // the same way Send itself does.
    "e_msg_composer_get_type",
    "e_msg_composer_get_editor",
    "e_msg_composer_get_header_table",
    "e_msg_composer_get_message",
    "e_msg_composer_get_message_finish",
    "e_html_editor_get_ui_manager",
    // The activity that locks the composer while a scheduled send uploads,
    // as `e_msg_composer_send` does for Send.
    "e_html_editor_new_activity",
    "e_activity_set_cancellable",
    "e_activity_set_text",
    // The From gate's registry, reached through the header table. The
    // header table has no registry accessor of its own (checked against
    // `e-composer-header-table.c`, which keeps an `EClientCache` instead).
    "e_composer_header_table_get_header",
    "e_composer_header_get_registry",
    // The identity the From line shows. This crate re-reads it on every
    // `notify::identity-uid` signal.
    "e_composer_header_table_dup_identity_uid",
    // The address the From line shows when the user typed one over the
    // address of the identity.
    "e_composer_header_table_get_from_address",
    "e_composer_from_header_get_override_visible",
    // The snooze surfaces. For the shell view: its GType and the name check
    // for "is this the mail view".
    "e_shell_view_get_type",
    "e_shell_view_get_name",
    "e_shell_view_get_shell_content",
    // Item 174: Ctrl+Z undoes a pending collection delete while its info
    // bar shows. The handler needs the view's own window (it connects the
    // key press there) and must act only for the view the window shows now.
    "e_shell_view_get_shell_window",
    "e_shell_view_is_active",
    // The shell view answers for its own `EUIManager`. Checked against
    // `e-rss-shell-view-extension.c`'s own use of it.
    "e_shell_view_get_ui_manager",
    // The mail view keeps the open folder selected after another client
    // renames it. The sidebar holds the folder tree as a property.
    "e_shell_view_get_shell_sidebar",
    "em_folder_tree_get_selected",
    "em_folder_tree_set_selected",
    "e_mail_folder_uri_build",
    // The registry the snooze gate resolves the folder's account source
    // against. The shell singleton is the one place certain to hold one.
    "e_shell_get_default",
    "e_shell_get_registry",
    // The clients that Evolution opened. Their capabilities hold the version
    // of the book and calendar backends.
    "e_shell_get_client_cache",
    "e_client_cache_ref_cached_client",
    "e_client_get_capabilities",
    // Whether the shell is offline, checked before a settings page's own
    // network call so it can report "you are offline" at once instead of
    // waiting out a connection timeout.
    "e_shell_get_online",
    "e_shell_get_network_available",
    // "Share…" on a book's context menu opens the account editor. The mail
    // backend owns the editor, and its `edit-account` signal opens it.
    "e_shell_get_backend_by_name",
    // The reader interface both surfaces hand the snooze action. This crate
    // reads the selection, its folder, and the `EUIManager` of its window.
    //
    // The interface is also the extensible type of the snooze extension, so
    // its accessor must be here too. `e_mail_reader_get_window` names the
    // window that owns a reader. One window can hold more than one reader,
    // so the extension keys its menu merge on the window.
    "e_mail_reader_get_type",
    "e_mail_reader_get_window",
    // The address book preview, which jmap-ui's external photo extension
    // extends. Evolution installs no header for `EABContactDisplay`, so the
    // extension names this public parent class as its extensible type and
    // tests the real type by name when it is constructed.
    "e_web_view_get_type",
    // Runs one script in the page the preview shows. The `_take` form frees
    // the script string with `g_free` after it starts the script, so the
    // caller must allocate that string with GLib.
    "e_web_view_jsc_run_script_take",
    // Calls back when an element of a given class is clicked. Evolution
    // forgets every registration on the next content load, so the extension
    // calls this again each time, after the script that creates the element.
    "e_web_view_register_element_clicked",
    "e_mail_reader_get_selected_uids",
    "e_mail_reader_ref_folder",
    "e_mail_reader_get_ui_manager",
    // The EUIManager-era call that registers a batch of actions and merges
    // `.eui` XML in one step. It needs no pre-existing action group and no
    // separate merge step. This crate then looks up the submenu's own
    // action, to set its sensitivity, tooltip, and label.
    "e_ui_manager_add_actions_with_eui_data",
    "e_ui_manager_get_action_group",
    "e_ui_action_group_get_action",
    "e_ui_action_set_sensitive",
    "e_ui_action_set_tooltip",
    "e_ui_action_set_label",
    // "Share…" shows only for an own JMAP address book.
    "e_ui_action_set_visible",
    // The vacation page's from/to fields. The key fact is "no date set":
    // this is how a nullable `fromDate`/`toDate` is expressed without the
    // page parsing typed text. This list is not `e_date_edit_.*`: a
    // date-only field leaves the class's time half, popup range, and
    // week-start setting untouched.
    "e_date_edit_get_type",
    "e_date_edit_new",
    "e_date_edit_get_date",
    "e_date_edit_set_date",
    "e_date_edit_set_show_time",
    "e_date_edit_set_allow_no_date_set",
    // Clears the field to "no date". This crate writes the `time_t` value
    // -1, the same value the getter returns, because there is no
    // `_set_date_to_none`.
    "e_date_edit_set_time",
    // The custom-time dialog's moment, as a `time_t` value (date and time
    // together).
    "e_date_edit_get_time",
    // The field's internal `GtkEntry`, so the custom-time dialog can make
    // Enter in it activate the dialog's default response.
    "e_date_edit_get_entry",
    // The info bar after a collection delete: an alert with an Undo button and
    // a timer, shown in the content of the shell view.
    "e_alert_new",
    "e_alert_set_primary_text",
    "e_alert_add_widget",
    "e_alert_start_timer",
    "e_alert_response",
    "e_alert_get_type",
    "e_alert_sink_get_type",
    "e_alert_sink_submit_alert",
    // Only for `tests/alert.rs`: the shell content is the sink of the alert.
    "e_shell_content_get_type",
];

/// The GTK calls, named one at a time instead of by prefix. A prefix like
/// `gtk_(grid|label|entry)_.*` would pull in several hundred functions this
/// crate never calls. This list is the whole set M7's `insert_widgets`
/// needs to build its page: a grid in a box, with a right-aligned mnemonic
/// label beside an expanding entry for each setting. `tests/gtk.rs` names
/// each one back. Widget *property* bindings are not in this list
/// (`g_object_bind_property` on `CamelSettings`, already available from
/// gobject-sys): a `GtkEntry`'s `text` property needs no GTK call.
const ALLOWED_GTK_FUNCTIONS: &[&str] = &[
    // The container Evolution hands to `insert_widgets`, and the grid
    // placed in it.
    "gtk_box_pack_start",
    "gtk_grid_new",
    "gtk_grid_attach",
    "gtk_grid_set_row_spacing",
    "gtk_grid_set_column_spacing",
    // One label per setting. `_with_mnemonic` creates it with the
    // translated `_("_Server:")` shortcut. `set_mnemonic_widget` links it
    // to the entry beside it. `set_xalign` right-aligns it.
    "gtk_label_new_with_mnemonic",
    "gtk_label_set_mnemonic_widget",
    // Only for a test: confirms which widget a mnemonic relation targets.
    "gtk_label_get_mnemonic_widget",
    "gtk_label_set_xalign",
    "gtk_entry_new",
    "gtk_widget_set_hexpand",
    "gtk_widget_show_all",
    // The security toggle. It binds via property binding, like the
    // entries, so this crate needs no `gtk_toggle_button_.*` call.
    "gtk_check_button_new_with_mnemonic",
    // The status label. This crate fills it once, rewrites it on every
    // keystroke `on_extension_changed` reacts to, and hides it when there
    // is nothing to say. `_get_text` lets a test confirm what it says.
    "gtk_label_new",
    "gtk_label_set_text",
    "gtk_label_get_text",
    "gtk_widget_set_visible",
    // A status label's accessible role, so a screen reader announces a
    // later `gtk_label_set_text` instead of staying silent (item 174d).
    // `_get` lets a test confirm the role without a display.
    "gtk_widget_get_accessible",
    "atk_object_set_role",
    "atk_object_get_role",
    // A focusable widget's accessible name, for one with no label of its
    // own to supply it through a `labelled-by` relation (item 174d).
    // `_get` lets a test confirm the name without a display.
    "atk_object_set_name",
    "atk_object_get_name",
    // The authentication-method combo. Its choices are fixed: `"none"` and
    // this project's `EOAuth2Service` name. So `_append` is the only
    // mutator this crate needs.
    "gtk_combo_box_text_new",
    "gtk_combo_box_text_append",
    // The vacation page's multi-line body. Content goes through the
    // buffer's `text` property, so no `GtkTextIter` crosses the FFI
    // boundary.
    "gtk_text_view_new",
    "gtk_text_view_get_buffer",
    // The page is a `GtkScrolledWindow` subclass. Its one child is the
    // vertical box these two functions build and add. GTK3 wraps a
    // non-scrollable child in a viewport on its own.
    "gtk_scrolled_window_get_type",
    "gtk_box_new",
    "gtk_container_add",
    // The rule dialog's condition and action rows have no limit on their
    // count, unlike the plain boxes above. A `GtkScrolledWindow` of their
    // own, built rather than subclassed this time, keeps that growth from
    // widening or heightening the dialog past the window (item 174a).
    "gtk_scrolled_window_new",
    // A control for an absent or not-yet-known server feature is
    // desensitized, not hidden. Its tooltip says why.
    "gtk_widget_set_sensitive",
    "gtk_widget_set_tooltip_text",
    // The body takes the page's spare height. Everything else keeps its
    // natural size.
    "gtk_widget_set_vexpand",
    // The refusal dialog a failed scheduled send reports through, and its
    // teardown. This also closes a scheduled composer window on success.
    "gtk_message_dialog_new",
    "gtk_dialog_run",
    // The sender dialog closes itself when the server lists the address.
    "gtk_dialog_response",
    "gtk_widget_grab_focus",
    "gtk_widget_destroy",
    // The account editor pages' status bar. A page packs its label into the
    // content area, adds its own close button rather than the bar's built-in
    // one (that one stays sensitive once created, hidden or not, so a
    // disabled page would still have a usable control), and picks the
    // message type for the current state. `_get` lets a test confirm the
    // message type without a display.
    "gtk_info_bar_new",
    "gtk_info_bar_get_content_area",
    "gtk_info_bar_add_button",
    "gtk_info_bar_set_message_type",
    "gtk_info_bar_get_message_type",
    // A test's stand-in for a click on the close button.
    "gtk_info_bar_response",
    // The custom-time dialog. It is built via `_add_button`, not the
    // variadic `_new_with_buttons`.
    "gtk_dialog_new",
    "gtk_dialog_add_button",
    "gtk_dialog_get_content_area",
    "gtk_window_set_title",
    "gtk_window_set_transient_for",
    // GNOME HIG wants 12px between a dialog's content and its edges. The
    // custom-time, name, and rule dialogs (all three built by hand rather
    // than from a stock GtkMessageDialog) apply it to their content area.
    // `_get` lets a test confirm the value without a display.
    "gtk_container_set_border_width",
    "gtk_container_get_border_width",
    // The custom-time dialog's EDateEdit field never names its own time
    // combo's editable entry, only the combo itself: this walks the
    // field's children, then the combo's one child, to copy the name over.
    "gtk_container_get_children",
    // GNOME HIG wants 6px between related rows in a box. `_get` lets a
    // test confirm a box's spacing without a display.
    "gtk_box_get_spacing",
    // This module never calls these. `tests/gtk.rs` uses them to confirm
    // the opaque handles above really are these classes.
    "gtk_widget_get_type",
    "gtk_container_get_type",
    "gtk_box_get_type",
    "gtk_grid_get_type",
    "gtk_label_get_type",
    "gtk_entry_get_type",
    "gtk_check_button_get_type",
    "gtk_combo_box_text_get_type",
    "gtk_text_view_get_type",
    "gtk_text_buffer_get_type",
    "gtk_info_bar_get_type",
    // The Undo button of the info bar after a collection delete.
    "gtk_button_new_with_mnemonic",
    "gtk_button_get_type",
    // Item 174: Ctrl+Z clicks the button the same way a pointer click does.
    "gtk_button_clicked",
    // A dialog button's label, checked by HIG wording tests.
    "gtk_button_get_label",
    "gtk_widget_show",
    // The Server Filters page's script list. The list is a GtkTreeView over
    // a GtkListStore of two text columns, Name and Active.
    //
    // Every call here avoids a caller-allocated `GtkTreeIter`. `_newv` takes
    // an array of GTypes, `_insert_with_valuesv` takes arrays of column
    // numbers and `GValue`s and accepts NULL for its iterator, and the
    // selection is read as `GtkTreePath`s, not as an iterator. `GValue` and
    // the `GList` of paths come from gobject-sys and glib-sys, which own
    // those layouts. So this crate still generates no GTK struct layout
    // (see `BLOCKED_GTK_TYPES`).
    "gtk_list_store_newv",
    "gtk_list_store_clear",
    "gtk_list_store_insert_with_valuesv",
    "gtk_tree_view_new_with_model",
    "gtk_tree_view_append_column",
    "gtk_tree_view_get_column",
    "gtk_tree_view_get_selection",
    "gtk_tree_view_set_headers_visible",
    "gtk_tree_view_set_cursor",
    "gtk_tree_view_column_new",
    "gtk_tree_view_column_set_title",
    "gtk_tree_view_column_set_expand",
    "gtk_tree_view_column_pack_start",
    "gtk_tree_view_column_add_attribute",
    "gtk_cell_renderer_text_new",
    "gtk_tree_selection_get_selected_rows",
    "gtk_tree_selection_set_mode",
    "gtk_tree_path_new_from_indicesv",
    "gtk_tree_path_get_indices_with_depth",
    "gtk_tree_path_free",
    // The list keeps a height of its own inside the page's scrolled window.
    "gtk_widget_set_size_request",
    // The text-mode editor: monospace, and read-only for a script the
    // vacation responder owns.
    "gtk_text_view_set_editable",
    "gtk_text_view_set_monospace",
    // The Vacation Responder's message body: without this, Tab inserts a
    // tab character instead of moving focus to the next field.
    "gtk_text_view_set_accepts_tab",
    // A test reads the property back to confirm a setter reached it.
    "gtk_text_view_get_accepts_tab",
    // The Server Filters page's text mode (item 171a). GtkSourceView is a
    // GtkTextView subclass, so the calls above keep working against the
    // same pointer; only the constructor and the language lookup are new.
    "gtk_source_view_new",
    "gtk_source_language_manager_get_default",
    "gtk_source_language_manager_get_language",
    "gtk_source_buffer_set_language",
    // The language and style files of the extension's own prefix, which the
    // default search path does not have in a Flatpak.
    "gtk_source_language_manager_new",
    "gtk_source_language_manager_get_search_path",
    "gtk_source_language_manager_set_search_path",
    "gtk_source_style_scheme_manager_get_default",
    "gtk_source_style_scheme_manager_get_search_path",
    "gtk_source_style_scheme_manager_append_search_path",
    // Item 180(e): with no completion suggestion showing, Tab moves focus
    // out of the editor (`gtk_text_view_set_accepts_tab` above, FALSE), so
    // auto-indent takes over the indenting work Tab no longer does.
    "gtk_source_view_set_auto_indent",
    "gtk_source_view_get_auto_indent",
    // A test reads the language back to confirm `set_sieve_language` found
    // and applied it, without needing a display to inspect highlighting.
    "gtk_source_buffer_get_language",
    // A test highlights a buffer with no view, and thus with no display.
    "gtk_source_buffer_new",
    "gtk_source_buffer_get_style_scheme",
    "gtk_source_buffer_ensure_highlight",
    "gtk_source_buffer_iter_has_context_class",
    // Item 171b: a red underline on the line a local Sieve parse rejects.
    // One anonymous tag, created once and kept, applied to and removed from
    // a line range as the user types. `GtkTextIter` is the one struct this
    // crate gives a real layout, not a zero-sized handle: see the comment
    // on its `raw_line` definition.
    "gtk_text_tag_new",
    "gtk_text_buffer_get_tag_table",
    "gtk_text_tag_table_add",
    "gtk_text_buffer_get_start_iter",
    "gtk_text_buffer_get_end_iter",
    "gtk_text_buffer_get_iter_at_line",
    "gtk_text_iter_forward_to_line_end",
    "gtk_text_buffer_apply_tag",
    "gtk_text_buffer_remove_tag",
    // Test-only: `GtkTextBuffer` is a plain GObject, not a widget, so
    // `tests/text_iter.rs` builds one straight from this constructor
    // instead of going through a display-bound `GtkSourceView`, and reads
    // an iter's line and offset back to confirm the fields this crate
    // wrote are the fields GTK reads.
    "gtk_text_buffer_new",
    "gtk_text_iter_get_line",
    "gtk_text_iter_get_offset",
    // Item 171c: the completion popup. Finding the word under the cursor
    // reads the current line up to the cursor's own mark, then moves a
    // copy of that iter back by the word's own character count to find
    // where to delete from before inserting the chosen candidate.
    "gtk_text_buffer_get_insert",
    "gtk_text_buffer_get_iter_at_mark",
    "gtk_text_buffer_get_text",
    "gtk_text_iter_backward_chars",
    "gtk_text_buffer_delete",
    "gtk_text_buffer_insert",
    "gtk_text_buffer_place_cursor",
    // Item 171c: positioning the popup under the cursor's own line, in
    // screen coordinates. `GdkRectangle` is the one other struct (besides
    // `GtkTextIter`) this crate gives a real layout: see its `raw_line`
    // definition below.
    "gtk_text_view_get_iter_location",
    "gtk_text_view_buffer_to_window_coords",
    "gtk_widget_get_window",
    "gdk_window_get_origin",
    // A view on a hidden tab has no window to place the popup under.
    "gtk_widget_get_mapped",
    // Item 171c: a plain `GTK_WINDOW_POPUP`, moved under the cursor and
    // shown or hidden as the user asks for completion. Never focused, so
    // every key still reaches the source view's own handler below.
    "gtk_window_new",
    "gtk_window_move",
    "gtk_window_set_accept_focus",
    "gtk_widget_hide",
    // Item 171c: reads the key and modifier state of the source view's own
    // `key-press-event`, rather than the event struct's fields.
    "gdk_event_get_keyval",
    "gdk_event_get_state",
    // The parent window of the name dialog that Add and Rename open.
    "gtk_widget_get_toplevel",
    // The name dialog's OK button answers Enter too: a default response for
    // the dialog, and the entry that forwards Enter to it.
    "gtk_dialog_set_default_response",
    "gtk_entry_set_activates_default",
    // Item 179(e): the Delegates Add dialog's OK response stays insensitive
    // while the principal is empty or both levels grant nothing. The test
    // reads the response's own button back by its response id.
    "gtk_dialog_set_response_sensitive",
    "gtk_dialog_get_widget_for_response",
    // `jmap-ui`'s test reads the default widget back to confirm one is set.
    "gtk_window_get_default_widget",
    // The rule dialog of the Server Filters page. Each combo is a
    // GtkComboBoxText, built with the two calls above, and the dialog reads
    // and writes which item is chosen as the `active` index of its
    // GtkComboBox base class.
    //
    // These two calls, and not the `active` property, are what the dialog
    // uses. `GtkComboBox:active` is a gint, while the `active` property of
    // a GtkToggleButton (which `jmap-ui`'s widget helpers read and write)
    // is a gboolean. One helper for both would pass the wrong type through
    // the varargs of `g_object_get`.
    "gtk_combo_box_get_active",
    "gtk_combo_box_set_active",
    // The operator combo of a condition row offers different items for the
    // message size than for a header, so changing the field refills it.
    "gtk_combo_box_text_remove_all",
    // A condition row and an action row of the dialog each have a Remove
    // button that takes the row out of the box that holds it. The handler
    // reaches that row from the button it was pressed on.
    "gtk_container_remove",
    "gtk_widget_get_parent",
    // The rule dialog reserves the width of its widest row before it shows.
    "gtk_widget_get_preferred_width",
    // `status_bar` grows the toplevel window when a long message would
    // otherwise clip inside the `GtkScrolledWindow` of an account editor
    // page: these read the live sizes, and `gtk_window_resize` applies the
    // fix.
    "gtk_widget_get_preferred_height_for_width",
    "gtk_widget_get_allocated_width",
    "gtk_widget_get_allocated_height",
    "gtk_window_resize",
    // `status_bar` queues a full redraw of the bar's toplevel after a status
    // change: a partial redraw can leave a stale row where the previous,
    // shorter message used to end.
    "gtk_widget_queue_draw",
    // The results table of the collection wizard. `jmap-config` reads and
    // writes its `GtkTreeStore` through the iterator that
    // `gtk_tree_model_foreach` gives, so this crate allocates no
    // `GtkTreeIter`. It finds the check box renderer of the first column.
    "gtk_tree_view_get_model",
    "gtk_tree_model_foreach",
    "gtk_tree_model_get_value",
    "gtk_tree_model_get_n_columns",
    "gtk_tree_model_get_column_type",
    "gtk_tree_store_set_value",
    "gtk_cell_layout_get_cells",
    // `jmap-config` uses these types to find the wizard, its table and the
    // check box renderer. `tests/gtk.rs` checks them too.
    "gtk_notebook_get_type",
    // The Sharing page shows itself first when "Share…" opened the editor.
    "gtk_notebook_page_num",
    "gtk_notebook_set_current_page",
    "gtk_notebook_get_current_page",
    "gtk_tree_store_get_type",
    "gtk_cell_layout_get_type",
    "gtk_cell_renderer_toggle_get_type",
    // This module never calls these. `tests/gtk.rs` uses them to confirm
    // the opaque handles above really are these classes.
    "gtk_tree_view_get_type",
    "gtk_tree_view_column_get_type",
    "gtk_cell_renderer_get_type",
    "gtk_list_store_get_type",
    "gtk_tree_model_get_type",
    "gtk_tree_selection_get_type",
    "gtk_window_get_type",
    "gtk_combo_box_get_type",
];

/// Types that already exist in eds-sys. This crate must not generate them a
/// second time: a regenerated `GObject` has the right layout but the wrong
/// identity. The `G*` entries are eds-sys's own blocklist, re-exported from
/// the gtk-rs sys crates. The `E*` and `Camel*` entries are
/// `EMailConfigServiceBackend`'s own `ESource`, `CamelProvider`, and
/// `CamelSettings` types. eds-sys generates these from the same headers and
/// re-exports them, so both crates share one type.
///
/// `ESourceConfigBackend` is the one `ESource*` name that is not eds-sys's.
/// [`blocked_source_types`] builds its exemption; this list does not name it
/// directly.
const BLOCKED_TYPES: &[&str] = &[
    "G[A-Z].*",
    "_G[A-Z].*",
    "g[a-z]+",
    "va_list",
    "__va_list_tag",
    "_?EExtension[A-Za-z]*",
    "Camel.*",
    "_Camel.*",
    // eds-sys already generates this type and allowlists it there. A
    // second copy here would disagree with every other EDS-facing crate's
    // copy.
    "_?ENamedParameters",
];

/// The one `ESource*` name eds-sys does not generate: Evolution's own
/// `ESourceConfigBackend`, from `libevolution-util`. This is a prefix, so
/// `*Class` and `*Private` are exempt too.
const EXEMPT_FROM_SOURCE_BLOCK: &str = "ESourceConfigBackend";

/// Builds the `ESource` half of `E(Extension|Source)[A-Za-z]*`, minus
/// [`EXEMPT_FROM_SOURCE_BLOCK`].
///
/// bindgen's blocklist overrides its allowlist: a name matched by both
/// compiles to nothing. bindgen also matches the blocklist regex against
/// the whole name, and the `regex` crate has no negative lookahead. So the
/// exemption cannot be written as one more allowlist entry.
///
/// Instead, this function emits two regex alternatives for every proper
/// prefix of the exempt name, starting from `ESource`: the prefix by
/// itself, and the prefix followed by any character other than the one the
/// exempt name continues with. The union of these alternatives matches
/// every `ESource*` name except names that begin with the exempt name
/// itself. `ESourceConfig` is one such name: it differs from
/// `ESourceConfigBackend` at the next character, so it stays blocked here,
/// and joins [`EVO_HANDLES`] instead (it is a `GtkBox`).
fn blocked_source_types() -> Vec<String> {
    let exempt = EXEMPT_FROM_SOURCE_BLOCK;
    let mut out = Vec::new();
    for len in "ESource".len()..exempt.len() {
        let prefix = &exempt[..len];
        let next = &exempt[len..len + 1];
        for underscore in ["", "_"] {
            out.push(format!("{underscore}{prefix}"));
            out.push(format!("{underscore}{prefix}[^{next}][A-Za-z]*"));
        }
    }
    out
}

/// GTK's *types*. This crate does not generate them, even though it now
/// calls GTK functions. No gtk-rs `gtk-sys` version is compatible with this
/// workspace's `glib-sys` 0.22: GTK 3's sys crate is frozen at the 0.18
/// generation. Depending on both would put two incompatible `GObject`
/// implementations in one process.
///
/// Instead, this crate generates the widget calls in
/// [`ALLOWED_GTK_FUNCTIONS`] from these same headers, and declares their
/// classes opaque with [`GTK_HANDLES`]. No GTK class here is subclassed or
/// allocated. So a generated layout would be a claim about a struct that
/// nothing reads a field of. Unlike the EDS structs `tests/layout.rs`
/// cross-checks, nothing would hold such a claim accountable.
const BLOCKED_GTK_TYPES: &[&str] = &["Gtk.*", "_Gtk.*"];

/// `AtkObject`, for the same reason as [`BLOCKED_GTK_TYPES`]: this crate
/// never subclasses or allocates one, only passes the pointer
/// `gtk_widget_get_accessible` returns straight into `atk_object_set_role`
/// or `atk_object_set_name`. `AtkRole` stays out of this list: it is a
/// plain enum, not a class, so a generated copy carries no layout claim to
/// get wrong.
const BLOCKED_ATK_TYPES: &[&str] = &["AtkObject", "_AtkObject"];

/// WebKit's *types*, for the same reason as [`BLOCKED_GTK_TYPES`]. No
/// `webkit2gtk-sys` generation matches this workspace's `glib-sys`, and this
/// crate neither subclasses nor allocates a WebKit class. The one WebKit
/// class it names is an argument type, so [`WEBKIT_HANDLES`] declares it
/// opaque instead.
const BLOCKED_WEBKIT_TYPES: &[&str] = &["WebKit.*", "_WebKit.*"];

/// The WebKit class the calls above mention, as an opaque handle.
///
/// `e_web_view_jsc_run_script_take` takes a `WebKitWebView *`. An `EWebView`
/// is one, because `struct _EWebView` starts with a `WebKitWebView` field.
/// `tests/web_view.rs` asks the running type system to confirm that, which
/// is what licenses the pointer cast at the call site.
const WEBKIT_HANDLES: &[&str] = &["WebKitWebView"];

/// Evolution's own classes, reached only as a pointer. Nothing here
/// subclasses them, so a generated layout would be a claim about a struct
/// nobody reads a field of. `EMailConfigServicePage` is the clearest case:
/// it is a `GtkScrolledWindow` two classes down, so generating it would
/// pull in the GTK structs [`BLOCKED_GTK_TYPES`] keeps out. The backend
/// class next to it stays generated instead, because this crate does
/// subclass it, and `tests/layout.rs` checks its layout against
/// `g_type_query`.
const BLOCKED_EVO_TYPES: &[&str] = &[
    // Spelled exactly, with no wildcard tail, so `EMailConfigPageInterface`
    // stays generatable. That interface is the one piece of the page this
    // crate reads fields of.
    "_?EMailConfigPage",
    "_?EMailConfig(ActivityPage|ServicePage)[A-Za-z]*",
    // The account editor's notebook. It is a `GtkNotebook` two classes
    // down.
    "_?EMailConfigNotebook[A-Za-z]*",
    // The composer, and what its accessors return. The scheduled-send
    // extension reaches all of these only as pointers.
    "_?EMsgComposer[A-Za-z]*",
    "_?EHTMLEditor[A-Za-z]*",
    "_?EComposerHeaderTable[A-Za-z]*",
    // Spelled without a wildcard tail, so `EComposerHeaderType` (a value
    // type) stays generatable.
    "_?EComposerHeader",
    "_?EComposerHeader(Class|Private)",
    "_?EComposerFromHeader[A-Za-z]*",
    // Spelled exactly, so `EActivityState` stays generatable.
    "_?EActivity",
    "_?EActivity(Class|Private)",
    // The shell family and the two mail-window classes the snooze
    // extensions reach only as pointers. `EMailReader` appears twice,
    // spelled exactly, so `EMailReaderActionGroup` stays generatable.
    "_?EShell[A-Za-z]*",
    // The client cache and its EDS client: `EClient`, `EClientCache` and
    // their `Class` and `Private` structs.
    "_?EClient(Cache)?(Class|Private)?",
    "_?EMailBrowser[A-Za-z]*",
    "_?EMailReader",
    "_?EMailReaderInterface",
    // The folder tree of the mail view, reached only as a pointer.
    "_?EMFolderTree",
    "_?EMFolderTree(Class|Private)",
    // The EUIManager trio, reached only as pointers. Spelled exactly, so
    // `EUIActionEntry` stays generatable: jmap-ui writes its fields.
    "_?EUIManager",
    "_?EUIAction",
    "_?EUIActionGroup",
    // The preview class and the private struct beside it. Both reach
    // WebKit classes that [`WEBKIT_HANDLES`] keeps opaque.
    "_?EWebView[A-Za-z]*",
    // A `GtkHBox` subclass.
    "_?EDateEdit[A-Za-z]*",
    // The alert and the interface of its sink, reached only as pointers.
    "_?EAlert[A-Za-z]*",
    // The object an `EConfigLookupWorker` registers against. No wildcard
    // tail, so `EConfigLookupWorker` and
    // `EConfigLookupResult`/`EConfigLookupResultSimple` stay generatable.
    "_?EConfigLookup",
    // `EBookSourceConfig` and `ECalSourceConfig`. Each has an
    // `ESourceConfig` (`GtkBox`) parent, so generating either would
    // mislocate every field after it. The calendar class is only ever the
    // pointer `e_source_config_backend_get_config` returns.
    "_?E(Book|Cal)SourceConfig[A-Za-z]*",
];

/// Evolution's classes reached only through a pointer, as opaque handles.
/// This crate gives them the same zero-sized `#[repr(C)]` treatment as
/// [`GTK_HANDLES`]: nothing here subclasses any of them, or reads a field of
/// one.
const EVO_HANDLES: &[&str] = &[
    // The client cache of the shell, and the EDS client that it gives. This
    // crate reads only the capabilities of a client.
    "EClientCache",
    "EClient",
    // The subject of `tests/page.rs`. It is what
    // `e_mail_config_service_backend_get_page` and
    // `e_mail_config_service_page_get_email_address` work with.
    "EMailConfigServicePage",
    // The interface `insert_widgets` calls `e_mail_config_page_changed` on.
    // Every config page implements it, not only this provider's subclass.
    // See `e-mail-config-service-page.c`'s `G_IMPLEMENT_INTERFACE`, tag
    // 3.52.3.
    "EMailConfigPage",
    // What `EConfigLookupWorker::run` receives, and calls back onto.
    "EConfigLookup",
    // A `GtkBox`. `e_source_config_backend_get_config` hands it to a
    // backend's vfuncs, the same way the page is handed to the mail one.
    // `tests/source_config.rs` confirms this against the running type
    // system.
    "ESourceConfig",
    // The account editor's page container. It is a `GtkNotebook` two
    // classes down.
    "EMailConfigNotebook",
    // The mail backend, whose `edit-account` signal opens the account editor.
    "EShellBackend",
    // Both are `ESourceConfig`s, so both are `GtkBox`es.
    // `tests/source_config.rs` confirms they derive from it. That is the
    // one fact `allow_creation`'s `E_CAL_SOURCE_CONFIG()`-shaped cast
    // assumes.
    "EBookSourceConfig",
    "ECalSourceConfig",
    // The composer trio the scheduled-send extension reaches only as
    // pointers. This crate reads `identity-uid` and `registry` as plain
    // properties.
    "EMsgComposer",
    "EHTMLEditor",
    "EComposerHeaderTable",
    "EComposerHeader",
    "EComposerFromHeader",
    // The activity of the editor, reached only as a pointer.
    "EActivity",
    // The snooze surfaces: the shell singleton, its view chain, the
    // detached message window, and the reader interface both surfaces
    // share.
    "EShell",
    "EShellView",
    "EShellWindow",
    "EShellContent",
    "EShellSidebar",
    "EMFolderTree",
    "EMailBrowser",
    "EMailReader",
    // The EUIManager menu/action trio.
    "EUIManager",
    "EUIAction",
    "EUIActionGroup",
    // The address book preview. It is a `WebKitWebView` three classes down,
    // so its layout belongs to WebKit, not to this crate.
    "EWebView",
    // The vacation page's date fields.
    "EDateEdit",
    // The info bar after a collection delete.
    "EAlert",
    "EAlertSink",
];

/// The GTK classes the calls above mention, as opaque handles. Each is one
/// zero-sized `#[repr(C)]` struct with a private field, so a pointer to any
/// of these is only ever handed straight back to GTK. `tests/gtk.rs`
/// confirms they stay zero-sized.
///
/// This crate uses separate types rather than one `c_void` alias. Passing a
/// `GtkBox` where `gtk_grid_attach` wants a `GtkGrid` is then a type error at
/// the `.cast()` call site, not undefined behaviour. `tests/gtk.rs` confirms
/// GTK really does relate the classes the way those casts assume.
const GTK_HANDLES: &[&str] = &[
    "GtkWidget",
    "GtkBox",
    "GtkGrid",
    "GtkLabel",
    "GtkEntry",
    "GtkComboBoxText",
    // The base class of GtkComboBoxText. The rule dialog constructs the
    // text subclass and reads the chosen item from this class.
    "GtkComboBox",
    "GtkTextView",
    "GtkTextBuffer",
    "GtkContainer",
    // The refusal dialog. This crate constructs, runs, and parents it
    // through three names for the same pointer.
    "GtkMessageDialog",
    "GtkDialog",
    "GtkWindow",
    // The Undo button of the info bar after a collection delete, and the
    // account editor pages' own status bar.
    "GtkButton",
    "GtkInfoBar",
    // The account editor's page container, as GTK sees it.
    "GtkNotebook",
    // `EWebViewElementClickedFunc`'s click-position argument. A plain
    // `typedef GdkRectangle GtkAllocation` in the real header, not a class;
    // this crate never reads a field of it, only passes the pointer on.
    "GtkAllocation",
    // The Server Filters page's script list, and the model behind it.
    "GtkTreeView",
    "GtkTreeViewColumn",
    "GtkCellRenderer",
    "GtkTreeModel",
    "GtkListStore",
    // The model of the results table of the collection wizard, and the
    // interface of a column that lists its renderers.
    "GtkTreeStore",
    "GtkCellLayout",
    "GtkTreeSelection",
    // A row of the model, as a path of indices. The calls that make and
    // read one give and take a pointer, so this stays a handle too.
    "GtkTreePath",
    // The row cursor of the model. This is the one name here that is a
    // real struct in GTK, not a class. It stays opaque because nothing in
    // this workspace allocates one: the two calls that take it get NULL,
    // the selection is read through `GtkTreePath`, and
    // `gtk_tree_model_foreach` gives a pointer to its own iterator.
    "GtkTreeIter",
    // The rule dialog's own scroller for its condition and action rows.
    // `gtk_scrolled_window_new` takes two of these; this crate always
    // passes NULL for both, so it names the type only to let the function
    // itself exist.
    "GtkAdjustment",
    "GtkScrolledWindow",
    // The Server Filters page's text mode (item 171a). `GtkSource.*` already
    // matches `BLOCKED_GTK_TYPES`'s `Gtk.*` blocklist entry, so these need
    // no separate blocklisting; this crate still subclasses none of them,
    // only constructs a view and looks up a language, so they stay opaque
    // handles like every other GTK class here.
    "GtkSourceView",
    "GtkSourceBuffer",
    "GtkSourceLanguageManager",
    "GtkSourceLanguage",
    "GtkSourceStyleScheme",
    "GtkSourceStyleSchemeManager",
    // Item 171b's error tag and its table. This crate never reads a field
    // of either, only creates the tag once, adds it to the table
    // `gtk_text_buffer_get_tag_table` returns, and later hands the same
    // tag pointer back to `gtk_text_buffer_apply_tag`/`remove_tag`.
    "GtkTextTag",
    "GtkTextTagTable",
    // Not a GTK type: ATK's accessible object, what `gtk_widget_get_accessible`
    // returns. `gtkwidget.h` includes `atk/atk.h`, so clang sees it in the
    // same translation unit as everything else here. A status label marks
    // its accessible object with a role (`atk_object_set_role`) so a screen
    // reader treats a later text change as an announcement; an unlabelled
    // widget gets a name (`atk_object_set_name`) the same way.
    "AtkObject",
    // Item 171c's completion popup. The text-mode editor's own insert
    // mark, found back from the buffer and handed straight to
    // `gtk_text_buffer_get_iter_at_mark`; this crate never reads a field
    // of it. `GdkWindow`, `GdkEvent`, `GdkEventKey` and `GdkRectangle`
    // need no such entry here: `Gdk.*` is not in `BLOCKED_GTK_TYPES`
    // (only `Gtk.*` is), so bindgen already generates their real,
    // header-derived layout once any allowlisted function's signature
    // reaches them.
    "GtkTextMark",
];

fn main() {
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");

    let mut clang_args = Vec::new();
    let mut link_paths: Vec<String> = Vec::new();
    for pkg in ["evolution-shell-3.0", "evolution-mail-3.0"] {
        let lib = pkg_config::Config::new()
            .atleast_version(MIN_EVO)
            .probe(pkg)
            .unwrap_or_else(|e| panic!("{pkg} >= {MIN_EVO} not found: {e}"));
        clang_args.extend(
            lib.include_paths
                .iter()
                .map(|p| format!("-I{}", p.display())),
        );
        // Evolution's libraries live in `/usr/lib/evolution`, not a system
        // directory. A linking binary needs its RUNPATH recorded, or it
        // will not start. Both `.pc` files carry `-Wl,-R<libdir>` for this.
        // `pkg_config` forwards it as a link argument.
        //
        // That forwarding stops at this crate. `rustc-link-arg` is scoped
        // to the crate that emits it, so a dependent crate links fine but
        // gets no RUNPATH. This crate republishes the directories as
        // build-script metadata, `DEP_EVOLUTION_SHELL_LIBDIRS`, through its
        // own `links` key. `jmap-config`'s own `build.rs` turns them back
        // into an rpath.
        //
        // This loop reads `lib.ld_args`, the actual `-Wl,...` arguments the
        // `.pc` files specify. It does not read `lib.link_paths`, every `-L`
        // that pkg-config's recursive `Requires:` resolution finds: that
        // list also included `/usr/lib` in the RUNPATH. lintian's
        // `custom-library-search-path` check flags `/usr/lib` regardless of
        // whether the directory is also a default one.
        for arg in &lib.ld_args {
            let mut words = arg.iter();
            while let Some(word) = words.next() {
                let dir = if let Some(dir) = word.strip_prefix("-R") {
                    Some(dir)
                } else if let Some(dir) = word.strip_prefix("-rpath=") {
                    Some(dir)
                } else if word == "-rpath" {
                    words.next().map(String::as_str)
                } else {
                    None
                };
                if let Some(dir) = dir.filter(|dir| !dir.is_empty()) {
                    let dir = dir.to_string();
                    if !link_paths.contains(&dir) {
                        link_paths.push(dir);
                    }
                }
            }
        }
    }

    // Colon-separated, like every other library path in the loader's world.
    println!("cargo:libdirs={}", link_paths.join(":"));

    // The Server Filters page's text mode. GtkSourceView installs into a
    // directory that the loader already searches, unlike Evolution's own
    // libraries. The default link metadata of `probe` is therefore enough,
    // and this probe needs no RUNPATH bookkeeping like the loop above.
    // The Flatpak extension is no exception. It builds GtkSourceView into
    // the extension's own `lib/`, and the Evolution runtime declares
    // `add-ld-path=lib` for its extension point, so flatpak puts that
    // directory in the loader cache.
    //
    // The package name has no ".0" suffix, unlike most GNOME `.pc` files
    // (confirmed by reading the installed `gtksourceview-4.pc` directly, not
    // assumed from the GNOME naming convention).
    let gtksourceview = pkg_config::Config::new()
        .probe("gtksourceview-4")
        .unwrap_or_else(|e| panic!("gtksourceview-4 not found: {e}"));
    clang_args.extend(
        gtksourceview
            .include_paths
            .iter()
            .map(|p| format!("-I{}", p.display())),
    );

    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_args(clang_args)
        .clang_arg("-Wno-deprecated-declarations")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        // Reproducible builds, as in eds-sys.
        .generate_comments(false)
        .layout_tests(false)
        .derive_default(false)
        .prepend_enum_name(false)
        .default_enum_style(bindgen::EnumVariation::Consts)
        .generate_cstr(true)
        .wrap_unsafe_ops(true)
        // This is one glob import, not four. eds-sys re-exports glib-sys,
        // gobject-sys, and gio-sys itself. Taking its whole namespace is
        // what makes an `ESource *` here the same Rust type as an `ESource
        // *` in the backends.
        .raw_line("pub use eds_sys::*;");

    // The GTK classes these headers mention, as opaque handles. See
    // `GTK_HANDLES`.
    for t in GTK_HANDLES {
        builder = builder.raw_line(format!(
            "#[repr(C)]\npub struct {t} {{\n    _opaque: [u8; 0],\n}}"
        ));
    }

    // Two GTK *value* types, supplied here rather than generated. `Gtk.*`
    // is blocklisted wholesale, but a plain C enum has no layout to
    // disagree about. `GtkAssistantPageType` is a field of
    // `EMailConfigPageInterface`; this crate never writes it.
    // `GtkOrientation` is what `gtk_box_new` takes.
    builder = builder
        .raw_line("pub type GtkAssistantPageType = ::std::os::raw::c_uint;")
        .raw_line("pub type GtkOrientation = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_ORIENTATION_HORIZONTAL: GtkOrientation = 0;")
        .raw_line("pub const GTK_ORIENTATION_VERTICAL: GtkOrientation = 1;")
        // `gtk_message_dialog_new`'s three enum arguments. This crate names
        // only the values the refusal dialog passes.
        .raw_line("pub type GtkDialogFlags = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_DIALOG_MODAL: GtkDialogFlags = 1;")
        .raw_line("pub const GTK_DIALOG_DESTROY_WITH_PARENT: GtkDialogFlags = 2;")
        .raw_line("pub type GtkMessageType = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_MESSAGE_INFO: GtkMessageType = 0;")
        .raw_line("pub const GTK_MESSAGE_WARNING: GtkMessageType = 1;")
        .raw_line("pub const GTK_MESSAGE_ERROR: GtkMessageType = 3;")
        .raw_line("pub type GtkButtonsType = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_BUTTONS_CLOSE: GtkButtonsType = 2;")
        // `gtk_dialog_run`'s answer, for the custom-time dialog.
        .raw_line("pub const GTK_RESPONSE_OK: ::std::os::raw::c_int = -5;")
        .raw_line("pub const GTK_RESPONSE_CANCEL: ::std::os::raw::c_int = -6;")
        // The response that closes an alert in the info bar.
        .raw_line("pub const GTK_RESPONSE_CLOSE: ::std::os::raw::c_int = -7;")
        // `gtk_tree_selection_set_mode`'s argument. The script list takes
        // one row at a time, `GTK_SELECTION_BROWSE`, so a list with rows
        // always has one selected.
        .raw_line("pub type GtkSelectionMode = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_SELECTION_BROWSE: GtkSelectionMode = 2;")
        // Item 171c's completion popup: `gtk_window_new`'s argument.
        // Copied from `/usr/include/gtk-3.0/gtk/gtkwindow.h`'s own
        // `GtkWindowType` (`GTK_WINDOW_TOPLEVEL` is 0, unused here).
        .raw_line("pub type GtkWindowType = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_WINDOW_POPUP: GtkWindowType = 1;")
        // `gtk_text_view_buffer_to_window_coords`'s argument, naming the
        // view's own main editing area rather than a border window.
        // Copied from `gtk/gtktextview.h`'s own `GtkTextWindowType`.
        .raw_line("pub type GtkTextWindowType = ::std::os::raw::c_uint;")
        .raw_line("pub const GTK_TEXT_WINDOW_WIDGET: GtkTextWindowType = 1;")
        // `GdkModifierType` and `GDK_CONTROL_MASK` need no `raw_line`
        // here: `Gdk.*` is not in `BLOCKED_GTK_TYPES`, so bindgen already
        // generates both from the installed `gdk/gdktypes.h`.
        //
        // The `GDK_KEY_*` keysym values `on_source_key_press` compares
        // against are different: `gdk/gdkkeysyms.h`, the header that
        // `#define`s them, is never included here (`gdk/gdk.h` does not
        // pull it in on its own, and nothing else in `wrapper.h` needs
        // it), so bindgen never sees these macros to generate them.
        // Copied from the installed header, not from memory: every GDK
        // application compares against these same X11 keysym values,
        // unchanged since X11.
        .raw_line("pub const GDK_KEY_space: ::std::os::raw::c_uint = 0x020;")
        .raw_line("pub const GDK_KEY_Tab: ::std::os::raw::c_uint = 0xff09;")
        .raw_line("pub const GDK_KEY_Return: ::std::os::raw::c_uint = 0xff0d;")
        .raw_line("pub const GDK_KEY_Escape: ::std::os::raw::c_uint = 0xff1b;")
        .raw_line("pub const GDK_KEY_Up: ::std::os::raw::c_uint = 0xff52;")
        .raw_line("pub const GDK_KEY_Right: ::std::os::raw::c_uint = 0xff53;")
        .raw_line("pub const GDK_KEY_Down: ::std::os::raw::c_uint = 0xff54;")
        .raw_line("pub const GDK_KEY_z: ::std::os::raw::c_uint = 0x07a;")
        // `e_web_view_register_element_clicked`'s callback type. Bindgen
        // will not generate this on its own: its signature names
        // `GtkAllocation`, a blocklisted type, so bindgen drops the typedef
        // but still names it at the one call site that takes it.
        .raw_line(
            "pub type EWebViewElementClickedFunc = ::std::option::Option<\n\
             unsafe extern \"C\" fn(\n\
             web_view: *mut EWebView,\n\
             iframe_id: *const ::std::os::raw::c_char,\n\
             element_id: *const ::std::os::raw::c_char,\n\
             element_class: *const ::std::os::raw::c_char,\n\
             element_value: *const ::std::os::raw::c_char,\n\
             element_position: *const GtkAllocation,\n\
             user_data: *mut ::std::os::raw::c_void,\n\
             ),\n\
             >;",
        )
        // The callback type of `gtk_tree_model_foreach`. Its signature names
        // blocklisted `Gtk*` types, so bindgen does not generate it.
        .raw_line(
            "pub type GtkTreeModelForeachFunc = ::std::option::Option<\n\
             unsafe extern \"C\" fn(\n\
             model: *mut GtkTreeModel,\n\
             path: *mut GtkTreePath,\n\
             iter: *mut GtkTreeIter,\n\
             data: *mut ::std::os::raw::c_void,\n\
             ) -> gboolean,\n\
             >;",
        )
        // `GtkTextIter` (item 171b). Unlike every other `Gtk.*` type, this
        // one is not reached only as a pointer: `gtk_text_buffer_get_start_
        // iter` and its siblings fill a struct the caller allocates, so this
        // crate must give it GTK's real layout, not the zero-sized handle
        // `GTK_HANDLES` gives every class. `gtk/gtktextiter.h`'s own struct
        // comment calls the fields "opaque, ignore them", but their count,
        // order and type is the public ABI a caller's own allocation relies
        // on: GTK has kept this struct's layout unchanged since GTK 2, for
        // exactly this reason. Copied field for field from the installed
        // `/usr/include/gtk-3.0/gtk/gtktextiter.h`. `tests/text_iter.rs`
        // exercises every field path this crate uses, so a wrong size here
        // fails a test instead of corrupting a stack frame silently.
        .raw_line(
            "#[repr(C)]\n\
             #[derive(Clone, Copy)]\n\
             pub struct GtkTextIter {\n\
             dummy1: *mut ::std::os::raw::c_void,\n\
             dummy2: *mut ::std::os::raw::c_void,\n\
             dummy3: ::std::os::raw::c_int,\n\
             dummy4: ::std::os::raw::c_int,\n\
             dummy5: ::std::os::raw::c_int,\n\
             dummy6: ::std::os::raw::c_int,\n\
             dummy7: ::std::os::raw::c_int,\n\
             dummy8: ::std::os::raw::c_int,\n\
             dummy9: *mut ::std::os::raw::c_void,\n\
             dummy10: *mut ::std::os::raw::c_void,\n\
             dummy11: ::std::os::raw::c_int,\n\
             dummy12: ::std::os::raw::c_int,\n\
             dummy13: ::std::os::raw::c_int,\n\
             dummy14: *mut ::std::os::raw::c_void,\n\
             }\n\
             impl ::std::default::Default for GtkTextIter {\n\
             fn default() -> Self {\n\
             unsafe { ::std::mem::zeroed() }\n\
             }\n\
             }",
        );
    // `GdkRectangle` (item 171c, `gtk_text_view_get_iter_location`'s
    // out-parameter) needs no `raw_line` either: `Gdk.*` is not blocked,
    // so bindgen generates it from `gdk/gdktypes.h` directly, aliased to
    // `cairo_rectangle_int_t` with its real `x`/`y`/`width`/`height`
    // fields, the same type the installed header itself aliases it to.

    // Evolution's handles need the struct tag as well as the typedef. A
    // blocklisted `EMailConfigServicePage` comes through as
    // `_EMailConfigServicePage`, the header's own `typedef struct` spelling.
    // So this defines the handle under the tag, then aliases it to the
    // public name.
    for t in EVO_HANDLES.iter().chain(WEBKIT_HANDLES) {
        builder = builder.raw_line(format!(
            "#[repr(C)]\npub struct _{t} {{\n    _opaque: [u8; 0],\n}}\npub type {t} = _{t};"
        ));
    }

    for t in ALLOWED_TYPES {
        builder = builder.allowlist_type(t);
    }
    for f in ALLOWED_FUNCTIONS.iter().chain(ALLOWED_GTK_FUNCTIONS) {
        builder = builder.allowlist_function(f);
    }
    for v in ALLOWED_VARS {
        builder = builder.allowlist_var(v);
    }
    let source_types = blocked_source_types();
    for t in BLOCKED_TYPES
        .iter()
        .copied()
        .chain(BLOCKED_GTK_TYPES.iter().copied())
        .chain(BLOCKED_ATK_TYPES.iter().copied())
        .chain(BLOCKED_EVO_TYPES.iter().copied())
        .chain(BLOCKED_WEBKIT_TYPES.iter().copied())
        .chain(source_types.iter().map(String::as_str))
    {
        builder = builder.blocklist_type(t);
    }

    let bindings = builder
        .generate()
        .expect("bindgen failed on the Evolution headers");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR unset"));
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("could not write bindings.rs");
}
