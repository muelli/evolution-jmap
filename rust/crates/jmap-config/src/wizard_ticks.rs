// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The results table of the collection account wizard shows only the parts
//! that the wizard makes.
//!
//! ## The problem
//!
//! The wizard of Evolution (`e-collection-account-wizard.c`) ticks the first
//! result of each kind. For a server that also serves CalDAV, CardDAV, IMAP
//! and SMTP, the table then shows these results as ticked next to the JMAP
//! result. But a JMAP account is JMAP only. [`crate::lookup_result`] keeps
//! the JMAP values in the collection and in the mail sources, so the other
//! results have no effect. The table promises parts that the wizard does not
//! make.
//!
//! ## The fix
//!
//! While a JMAP result is ticked, the other results of the Collection group
//! are not ticked, and the Mail Receive and Mail Send groups are not ticked.
//! When the user ticks one of them, the JMAP results are not ticked.
//!
//! The wizard is not extensible, and its table is private. Thus this module
//! adds an emission hook to the `switch-page` signal of `GtkNotebook` (the
//! wizard is a `GtkNotebook`). When the wizard shows its results page, the
//! hook finds the table and applies the rule. It also connects to the
//! `toggled` signal of the check box renderer, after the handler of the
//! wizard, to apply the rule to each click.
//!
//! The columns of the table are private to the wizard. This module uses the
//! columns of Evolution 3.56, and does nothing when the model has a different
//! set of column types.

use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::Once;

use eds_sys::{GList, g_list_free};
use evo_sys::{
    E_CONFIG_LOOKUP_RESULT_COLLECTION, E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
    E_CONFIG_LOOKUP_RESULT_MAIL_SEND, EConfigLookupResult, EConfigLookupResultKind, GtkCellLayout,
    GtkContainer, GtkTreeIter, GtkTreeModel, GtkTreePath, GtkTreeStore, GtkTreeView, GtkWidget,
    e_config_lookup_result_get_kind, gtk_cell_layout_get_cells, gtk_cell_renderer_toggle_get_type,
    gtk_container_get_children, gtk_container_get_type, gtk_notebook_get_type,
    gtk_tree_model_foreach, gtk_tree_model_get_column_type, gtk_tree_model_get_n_columns,
    gtk_tree_model_get_value, gtk_tree_path_get_indices_with_depth, gtk_tree_store_get_type,
    gtk_tree_store_set_value, gtk_tree_view_get_column, gtk_tree_view_get_model,
    gtk_tree_view_get_type,
};
use glib_sys::{GFALSE, GTRUE, GType, gboolean, gpointer};
use gobject_sys::{
    G_CONNECT_AFTER, G_TYPE_BOOLEAN, G_TYPE_STRING, GObject, GSignalInvocationHint, GTypeInstance,
    GValue, g_object_get_data, g_object_notify, g_object_set_data, g_signal_add_emission_hook,
    g_signal_connect_object, g_signal_lookup, g_type_check_instance_is_a, g_type_from_name,
    g_value_get_boolean, g_value_get_object, g_value_get_uint, g_value_init, g_value_set_boolean,
    g_value_unset,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::trampoline::guard;

use crate::lookup_result::TYPE_NAME as JMAP_RESULT_TYPE_NAME;

/// The type name of the wizard.
const WIZARD_TYPE_NAME: &CStr = c"ECollectionAccountWizard";

/// The page of the wizard that shows the results table.
const PARTS_PAGE: u32 = 1;

/// The key that marks a renderer that this module connected to.
const CONNECTED_KEY: &CStr = c"jmap-config-wizard-ticks";

// The columns of the results table in Evolution 3.56.
const COLUMN_ENABLED: i32 = 0;
const COLUMN_SENSITIVE: i32 = 3;
const COLUMN_IS_COLLECTION_GROUP: i32 = 4;
const COLUMN_RESULT: i32 = 9;
const COLUMN_COUNT: i32 = 10;

/// The kind of a row of the results table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// The Collection group.
    CollectionGroup,
    /// The Mail Receive or Mail Send group.
    MailGroup,
    /// Another group, for example Address Book.
    OtherGroup,
    /// A JMAP result in the Collection group.
    Jmap,
    /// Another result in the Collection group, for example CalDAV.
    OtherCollection,
    /// A result in the Mail Receive or Mail Send group.
    Mail,
    /// Another result.
    Other,
}

/// The position of a row: the index of its group, and the index in the group
/// for a result.
pub type Position = (usize, Option<usize>);

/// A row of the results table, as read from the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawRow {
    pub position: Position,
    pub enabled: bool,
    /// For a group: the value of its Collection group column.
    pub is_collection_group: bool,
    /// For a result: its kind, and if it is a JMAP result.
    pub result: Option<(EConfigLookupResultKind, bool)>,
}

/// A classified row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub position: Position,
    pub kind: RowKind,
    pub enabled: bool,
}

/// A change to one row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Enabled(Position, bool),
    Sensitive(Position, bool),
}

/// Gives each row its kind. A group takes the kind of its results.
pub fn classify(raw: &[RawRow]) -> Vec<Row> {
    let mail_kind = |kind| {
        kind == E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE || kind == E_CONFIG_LOOKUP_RESULT_MAIL_SEND
    };
    raw.iter()
        .map(|row| {
            let kind = match (row.position.1, row.result) {
                (Some(_), Some((_, true))) => RowKind::Jmap,
                (Some(_), Some((kind, false))) if kind == E_CONFIG_LOOKUP_RESULT_COLLECTION => {
                    RowKind::OtherCollection
                }
                (Some(_), Some((kind, false))) if mail_kind(kind) => RowKind::Mail,
                (Some(_), _) => RowKind::Other,
                (None, _) if row.is_collection_group => RowKind::CollectionGroup,
                (None, _) => {
                    let group = row.position.0;
                    let is_mail = raw.iter().any(|child| {
                        child.position.0 == group
                            && child.position.1.is_some()
                            && child.result.is_some_and(|(kind, _)| mail_kind(kind))
                    });
                    if is_mail {
                        RowKind::MailGroup
                    } else {
                        RowKind::OtherGroup
                    }
                }
            };
            Row {
                position: row.position,
                kind,
                enabled: row.enabled,
            }
        })
        .collect()
}

/// Returns the changes that apply the rule of this module.
///
/// `toggled` is the row that the user clicked, after the wizard changed it.
/// It is `None` when the wizard shows the results page.
pub fn plan(rows: &[Row], toggled: Option<Position>) -> Vec<Edit> {
    let group_enabled = |group: usize| {
        rows.iter()
            .any(|row| row.position == (group, None) && row.enabled)
    };
    let jmap_on = rows
        .iter()
        .any(|row| row.kind == RowKind::Jmap && row.enabled && group_enabled(row.position.0));
    let Some(toggled) = toggled else {
        return if jmap_on { jmap_wins(rows) } else { Vec::new() };
    };
    let Some(row) = rows.iter().find(|row| row.position == toggled) else {
        return Vec::new();
    };
    if !row.enabled {
        return Vec::new();
    }
    match row.kind {
        RowKind::Jmap | RowKind::CollectionGroup if jmap_on => jmap_wins(rows),
        RowKind::OtherCollection | RowKind::MailGroup => untick_jmap(rows),
        RowKind::Mail if group_enabled(row.position.0) => untick_jmap(rows),
        _ => Vec::new(),
    }
}

/// Unticks the other Collection results and the mail groups. The children of
/// a mail group become insensitive, as the wizard does for an unticked group.
fn jmap_wins(rows: &[Row]) -> Vec<Edit> {
    let mut edits = Vec::new();
    for row in rows {
        match row.kind {
            RowKind::OtherCollection if row.enabled => {
                edits.push(Edit::Enabled(row.position, false));
            }
            RowKind::MailGroup if row.enabled => {
                edits.push(Edit::Enabled(row.position, false));
                let group = row.position.0;
                edits.extend(
                    rows.iter()
                        .filter(|child| child.position.0 == group && child.position.1.is_some())
                        .map(|child| Edit::Sensitive(child.position, false)),
                );
            }
            _ => {}
        }
    }
    edits
}

/// Unticks each JMAP result.
///
/// The wizard shows no check box for the only result of a group. For such a
/// JMAP result, this unticks its group, as the wizard does for a click on it.
fn untick_jmap(rows: &[Row]) -> Vec<Edit> {
    let mut edits = Vec::new();
    for row in rows
        .iter()
        .filter(|row| row.kind == RowKind::Jmap && row.enabled)
    {
        let group = row.position.0;
        let results = rows
            .iter()
            .filter(|other| other.position.0 == group && other.position.1.is_some())
            .count();
        if results == 1 {
            let group_on = rows
                .iter()
                .any(|other| other.position == (group, None) && other.enabled);
            if group_on {
                edits.push(Edit::Enabled((group, None), false));
                edits.push(Edit::Sensitive(row.position, false));
            }
        } else {
            edits.push(Edit::Enabled(row.position, false));
        }
    }
    edits
}

/// Parses the path string of a `toggled` signal, for example "0:1".
pub fn parse_position(path: &str) -> Option<Position> {
    let mut parts = path.split(':').map(str::parse::<usize>);
    let group = parts.next()?.ok()?;
    let child = match parts.next() {
        None => None,
        Some(index) => Some(index.ok()?),
    };
    if parts.next().is_some() {
        return None;
    }
    Some((group, child))
}

/// Adds the emission hook. Call this in the process of the user interface.
/// A second call does nothing.
pub fn install() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        // SAFETY: the type of `GtkNotebook` initializes itself, and the name
        // is a NUL-terminated string.
        unsafe {
            let signal = g_signal_lookup(c"switch-page".as_ptr(), gtk_notebook_get_type());
            if signal != 0 {
                g_signal_add_emission_hook(signal, 0, Some(on_switch_page), ptr::null_mut(), None);
            }
        }
    });
}

/// Returns TRUE if `object` is an instance of `gtype`. A `gtype` of 0 gives
/// FALSE.
unsafe fn is_a(object: *mut c_void, gtype: GType) -> bool {
    // SAFETY: the caller gives a live GObject or NULL.
    !object.is_null()
        && gtype != 0
        && unsafe { g_type_check_instance_is_a(object.cast::<GTypeInstance>(), gtype) } == GTRUE
}

/// The emission hook of `GtkNotebook::switch-page`.
unsafe extern "C" fn on_switch_page(
    _hint: *mut GSignalInvocationHint,
    n_values: u32,
    values: *const GValue,
    _data: gpointer,
) -> gboolean {
    guard("wizard_ticks::on_switch_page", GTRUE, || {
        if n_values < 3 {
            return GTRUE;
        }
        // SAFETY: GLib gives the instance and the two arguments of the
        // signal: the page widget and the page number.
        unsafe {
            let wizard = g_value_get_object(values).cast::<c_void>();
            let wizard_type = g_type_from_name(WIZARD_TYPE_NAME.as_ptr());
            if is_a(wizard, wizard_type) && g_value_get_uint(values.add(2)) == PARTS_PAGE {
                on_parts_page(wizard);
            }
        }
        GTRUE
    })
}

/// Connects to the check box renderer of the table once, then applies the
/// rule.
unsafe fn on_parts_page(wizard: *mut c_void) {
    // SAFETY: `wizard` is the live wizard of the emission.
    unsafe {
        let Some(view) = find_table(wizard.cast()) else {
            return;
        };
        let column = gtk_tree_view_get_column(view, 0);
        if column.is_null() {
            return;
        }
        let cells = gtk_cell_layout_get_cells(column.cast::<GtkCellLayout>());
        let mut link: *mut GList = cells;
        while !link.is_null() {
            let renderer = (*link).data;
            if is_a(renderer, gtk_cell_renderer_toggle_get_type())
                && g_object_get_data(renderer.cast(), CONNECTED_KEY.as_ptr()).is_null()
            {
                g_object_set_data(renderer.cast(), CONNECTED_KEY.as_ptr(), 1 as gpointer);
                // `g_signal_connect_object` ends the connection with the wizard.
                g_signal_connect_object(
                    renderer.cast(),
                    c"toggled".as_ptr(),
                    gcallback(
                        on_toggled as unsafe extern "C" fn(*mut GObject, *const c_char, gpointer),
                    ),
                    wizard.cast(),
                    G_CONNECT_AFTER,
                );
            }
            link = (*link).next;
        }
        g_list_free(cells);
        apply(wizard, None);
    }
}

/// The `toggled` handler of the check box renderer.
unsafe extern "C" fn on_toggled(_renderer: *mut GObject, path: *const c_char, wizard: gpointer) {
    guard("wizard_ticks::on_toggled", (), || {
        if path.is_null() {
            return;
        }
        // SAFETY: GTK gives a NUL-terminated path, and the connection gives
        // the live wizard.
        unsafe {
            if let Some(position) = parse_position(&CStr::from_ptr(path).to_string_lossy()) {
                apply(wizard, Some(position));
            }
        }
    });
}

/// Reads the table, plans the changes and writes them.
unsafe fn apply(wizard: *mut c_void, toggled: Option<Position>) {
    // SAFETY: `wizard` is the live wizard.
    unsafe {
        let Some(view) = find_table(wizard.cast()) else {
            return;
        };
        let model = gtk_tree_view_get_model(view);
        let mut raw: Vec<RawRow> = Vec::new();
        gtk_tree_model_foreach(model, Some(read_row), (&raw mut raw).cast());
        let edits = plan(&classify(&raw), toggled);
        if edits.is_empty() {
            return;
        }
        let mut pending = edits;
        gtk_tree_model_foreach(model, Some(write_row), (&raw mut pending).cast());
        g_object_notify(wizard.cast(), c"can-run".as_ptr());
    }
}

/// Finds the results table in the widgets of the wizard: a tree view whose
/// model has the columns of Evolution 3.56.
unsafe fn find_table(widget: *mut GtkWidget) -> Option<*mut GtkTreeView> {
    // SAFETY: `widget` is a live widget.
    unsafe {
        if is_a(widget.cast(), gtk_tree_view_get_type()) {
            let view = widget.cast::<GtkTreeView>();
            return has_wizard_columns(gtk_tree_view_get_model(view)).then_some(view);
        }
        if !is_a(widget.cast(), gtk_container_get_type()) {
            return None;
        }
        let children = gtk_container_get_children(widget.cast::<GtkContainer>());
        let mut found = None;
        let mut link: *mut GList = children;
        while !link.is_null() && found.is_none() {
            found = find_table((*link).data.cast());
            link = (*link).next;
        }
        g_list_free(children);
        found
    }
}

/// Returns TRUE if `model` is a tree store with the columns of the results
/// table of Evolution 3.56.
unsafe fn has_wizard_columns(model: *mut GtkTreeModel) -> bool {
    // SAFETY: `model` is a live model or NULL.
    unsafe {
        if !is_a(model.cast(), gtk_tree_store_get_type())
            || gtk_tree_model_get_n_columns(model) != COLUMN_COUNT
        {
            return false;
        }
        let result_type = g_type_from_name(c"EConfigLookupResult".as_ptr());
        (0..COLUMN_COUNT).all(|column| {
            let expected = match column {
                0..=5 => G_TYPE_BOOLEAN,
                6..=8 => G_TYPE_STRING,
                _ => result_type,
            };
            expected != 0 && gtk_tree_model_get_column_type(model, column) == expected
        })
    }
}

/// Returns the position of `path`, if it has a depth of 1 or 2.
unsafe fn position(path: *mut GtkTreePath) -> Option<Position> {
    let mut depth = 0;
    // SAFETY: `path` is live, and GTK gives `depth` indices.
    unsafe {
        let indices = gtk_tree_path_get_indices_with_depth(path, &mut depth);
        if indices.is_null() {
            return None;
        }
        let index = |at: usize| usize::try_from(*indices.add(at)).ok();
        match depth {
            1 => Some((index(0)?, None)),
            2 => Some((index(0)?, Some(index(1)?))),
            _ => None,
        }
    }
}

/// Reads a boolean column of a row.
unsafe fn read_bool(model: *mut GtkTreeModel, iter: *mut GtkTreeIter, column: i32) -> bool {
    // SAFETY: an unset `GValue` is all zeros; GTK initializes it.
    unsafe {
        let mut value: GValue = std::mem::zeroed();
        gtk_tree_model_get_value(model, iter, column, &mut value);
        let result = g_value_get_boolean(&value) != GFALSE;
        g_value_unset(&mut value);
        result
    }
}

/// The `GtkTreeModelForeachFunc` that adds each row to a `Vec<RawRow>`.
unsafe extern "C" fn read_row(
    model: *mut GtkTreeModel,
    path: *mut GtkTreePath,
    iter: *mut GtkTreeIter,
    data: gpointer,
) -> gboolean {
    guard("wizard_ticks::read_row", GTRUE, || {
        // SAFETY: `data` is the `Vec` of `apply`, and GTK gives a live row.
        unsafe {
            let rows = &mut *data.cast::<Vec<RawRow>>();
            let Some(position) = position(path) else {
                return GFALSE;
            };
            let mut value: GValue = std::mem::zeroed();
            gtk_tree_model_get_value(model, iter, COLUMN_RESULT, &mut value);
            let object = g_value_get_object(&value).cast::<c_void>();
            let jmap_type = g_type_from_name(JMAP_RESULT_TYPE_NAME.as_ptr());
            let result = (!object.is_null()).then(|| {
                (
                    e_config_lookup_result_get_kind(object.cast::<EConfigLookupResult>()),
                    is_a(object, jmap_type),
                )
            });
            g_value_unset(&mut value);
            rows.push(RawRow {
                position,
                enabled: read_bool(model, iter, COLUMN_ENABLED),
                is_collection_group: read_bool(model, iter, COLUMN_IS_COLLECTION_GROUP),
                result,
            });
            GFALSE
        }
    })
}

/// The `GtkTreeModelForeachFunc` that writes each edit of a `Vec<Edit>` to
/// its row.
unsafe extern "C" fn write_row(
    model: *mut GtkTreeModel,
    path: *mut GtkTreePath,
    iter: *mut GtkTreeIter,
    data: gpointer,
) -> gboolean {
    guard("wizard_ticks::write_row", GTRUE, || {
        // SAFETY: `data` is the `Vec` of `apply`, and GTK gives a live row of
        // a tree store.
        unsafe {
            let edits = &*data.cast::<Vec<Edit>>();
            let Some(here) = position(path) else {
                return GFALSE;
            };
            for edit in edits {
                let (column, on) = match *edit {
                    Edit::Enabled(at, on) if at == here => (COLUMN_ENABLED, on),
                    Edit::Sensitive(at, on) if at == here => (COLUMN_SENSITIVE, on),
                    _ => continue,
                };
                let mut value: GValue = std::mem::zeroed();
                g_value_init(&mut value, G_TYPE_BOOLEAN);
                g_value_set_boolean(&mut value, if on { GTRUE } else { GFALSE });
                gtk_tree_store_set_value(model.cast::<GtkTreeStore>(), iter, column, &mut value);
                g_value_unset(&mut value);
            }
            GFALSE
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(index: usize, enabled: bool, is_collection_group: bool) -> RawRow {
        RawRow {
            position: (index, None),
            enabled,
            is_collection_group,
            result: None,
        }
    }

    fn result(at: Position, enabled: bool, kind: EConfigLookupResultKind, jmap: bool) -> RawRow {
        RawRow {
            position: at,
            enabled,
            is_collection_group: false,
            result: Some((kind, jmap)),
        }
    }

    /// The table after a lookup on a server with JMAP, CalDAV, IMAP and SMTP,
    /// with the ticks of the wizard.
    fn defaults() -> Vec<RawRow> {
        vec![
            group(0, true, true),
            result((0, Some(0)), true, E_CONFIG_LOOKUP_RESULT_COLLECTION, true),
            result((0, Some(1)), false, E_CONFIG_LOOKUP_RESULT_COLLECTION, true),
            result((0, Some(2)), true, E_CONFIG_LOOKUP_RESULT_COLLECTION, false),
            group(1, true, false),
            result(
                (1, Some(0)),
                true,
                E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
                false,
            ),
            group(2, true, false),
            result((2, Some(0)), true, E_CONFIG_LOOKUP_RESULT_MAIL_SEND, false),
        ]
    }

    fn set(rows: &mut [RawRow], at: Position, enabled: bool) {
        rows.iter_mut()
            .find(|row| row.position == at)
            .unwrap()
            .enabled = enabled;
    }

    #[test]
    fn each_row_gets_the_kind_of_its_group_and_result() {
        let kinds: Vec<RowKind> = classify(&defaults()).iter().map(|row| row.kind).collect();
        assert_eq!(
            kinds,
            [
                RowKind::CollectionGroup,
                RowKind::Jmap,
                RowKind::Jmap,
                RowKind::OtherCollection,
                RowKind::MailGroup,
                RowKind::Mail,
                RowKind::MailGroup,
                RowKind::Mail,
            ]
        );
    }

    #[test]
    fn a_group_of_other_results_is_not_a_mail_group() {
        let rows = vec![
            group(0, true, false),
            result(
                (0, Some(0)),
                true,
                evo_sys::E_CONFIG_LOOKUP_RESULT_CALENDAR,
                false,
            ),
        ];
        let kinds: Vec<RowKind> = classify(&rows).iter().map(|row| row.kind).collect();
        assert_eq!(kinds, [RowKind::OtherGroup, RowKind::Other]);
    }

    #[test]
    fn the_results_page_unticks_the_other_parts_when_jmap_is_ticked() {
        assert_eq!(
            plan(&classify(&defaults()), None),
            [
                Edit::Enabled((0, Some(2)), false),
                Edit::Enabled((1, None), false),
                Edit::Sensitive((1, Some(0)), false),
                Edit::Enabled((2, None), false),
                Edit::Sensitive((2, Some(0)), false),
            ]
        );
    }

    #[test]
    fn the_results_page_changes_nothing_when_no_jmap_result_is_ticked() {
        let mut rows = defaults();
        set(&mut rows, (0, Some(0)), false);
        assert_eq!(plan(&classify(&rows), None), []);
    }

    #[test]
    fn a_jmap_result_in_an_unticked_collection_group_is_not_on() {
        let mut rows = defaults();
        set(&mut rows, (0, None), false);
        assert_eq!(plan(&classify(&rows), None), []);
    }

    #[test]
    fn ticking_a_mail_group_unticks_each_jmap_result() {
        let mut rows = defaults();
        set(&mut rows, (0, Some(1)), true);
        assert_eq!(
            plan(&classify(&rows), Some((1, None))),
            [
                Edit::Enabled((0, Some(0)), false),
                Edit::Enabled((0, Some(1)), false),
            ]
        );
    }

    /// The table when the lookup finds only the password result, for example
    /// on a server with no OAuth 2.0. The result has no check box of its own.
    fn lone_jmap() -> Vec<RawRow> {
        vec![
            group(0, true, true),
            result((0, Some(0)), true, E_CONFIG_LOOKUP_RESULT_COLLECTION, true),
            group(1, false, false),
            result(
                (1, Some(0)),
                true,
                E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
                false,
            ),
        ]
    }

    #[test]
    fn ticking_a_mail_group_unticks_the_group_of_a_lone_jmap_result() {
        let mut rows = lone_jmap();
        set(&mut rows, (1, None), true);
        assert_eq!(
            plan(&classify(&rows), Some((1, None))),
            [
                Edit::Enabled((0, None), false),
                Edit::Sensitive((0, Some(0)), false),
            ]
        );
    }

    #[test]
    fn ticking_the_group_of_a_lone_jmap_result_again_unticks_the_mail_group() {
        let mut rows = lone_jmap();
        set(&mut rows, (1, None), true);
        let mut table = rows.clone();
        for edit in plan(&classify(&rows), Some((1, None))) {
            if let Edit::Enabled(at, enabled) = edit {
                set(&mut table, at, enabled);
            }
        }
        // The click of the user on the Collection group.
        set(&mut table, (0, None), true);
        assert_eq!(
            plan(&classify(&table), Some((0, None))),
            [
                Edit::Enabled((1, None), false),
                Edit::Sensitive((1, Some(0)), false),
            ]
        );
    }

    #[test]
    fn ticking_another_collection_result_unticks_jmap() {
        assert_eq!(
            plan(&classify(&defaults()), Some((0, Some(2)))),
            [Edit::Enabled((0, Some(0)), false)]
        );
    }

    #[test]
    fn a_mail_result_of_an_unticked_group_changes_nothing() {
        let mut rows = defaults();
        set(&mut rows, (1, None), false);
        assert_eq!(plan(&classify(&rows), Some((1, Some(0)))), []);
    }

    #[test]
    fn ticking_jmap_again_unticks_the_other_parts() {
        let mut rows = defaults();
        set(&mut rows, (1, None), false);
        set(&mut rows, (2, None), false);
        assert_eq!(
            plan(&classify(&rows), Some((0, Some(0)))),
            [Edit::Enabled((0, Some(2)), false)]
        );
    }

    #[test]
    fn ticking_the_collection_group_with_jmap_on_unticks_the_other_parts() {
        let mut rows = defaults();
        set(&mut rows, (0, Some(2)), false);
        assert_eq!(
            plan(&classify(&rows), Some((0, None))),
            [
                Edit::Enabled((1, None), false),
                Edit::Sensitive((1, Some(0)), false),
                Edit::Enabled((2, None), false),
                Edit::Sensitive((2, Some(0)), false),
            ]
        );
    }

    #[test]
    fn unticking_a_row_changes_nothing() {
        let mut rows = defaults();
        set(&mut rows, (0, Some(2)), false);
        assert_eq!(plan(&classify(&rows), Some((0, Some(2)))), []);
    }

    #[test]
    fn ticking_the_collection_group_with_no_jmap_result_on_changes_nothing() {
        let mut rows = defaults();
        set(&mut rows, (0, Some(0)), false);
        assert_eq!(plan(&classify(&rows), Some((0, None))), []);
    }

    #[test]
    fn ticking_a_second_mail_result_in_a_ticked_group_unticks_jmap() {
        let mut rows = defaults();
        rows.insert(
            6,
            result(
                (1, Some(1)),
                true,
                E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
                false,
            ),
        );
        assert_eq!(
            plan(&classify(&rows), Some((1, Some(1)))),
            [Edit::Enabled((0, Some(0)), false)]
        );
    }

    /// The table of a password-only server that also has IMAP and SMTP. The
    /// lone JMAP result has no check box of its own.
    fn lone_jmap_and_two_mail_groups() -> Vec<RawRow> {
        vec![
            group(0, true, true),
            result((0, Some(0)), true, E_CONFIG_LOOKUP_RESULT_COLLECTION, true),
            group(1, false, false),
            result(
                (1, Some(0)),
                true,
                E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE,
                false,
            ),
            group(2, false, false),
            result((2, Some(0)), true, E_CONFIG_LOOKUP_RESULT_MAIL_SEND, false),
        ]
    }

    #[test]
    fn a_lone_jmap_result_counts_only_the_results_of_its_own_group() {
        let mut rows = lone_jmap_and_two_mail_groups();
        set(&mut rows, (1, None), true);
        assert_eq!(
            plan(&classify(&rows), Some((1, None))),
            [
                Edit::Enabled((0, None), false),
                Edit::Sensitive((0, Some(0)), false),
            ]
        );
    }

    #[test]
    fn the_unticked_group_of_a_lone_jmap_result_gets_no_edit() {
        let mut rows = lone_jmap_and_two_mail_groups();
        set(&mut rows, (0, None), false);
        set(&mut rows, (1, None), true);
        set(&mut rows, (2, None), true);
        assert_eq!(plan(&classify(&rows), Some((2, None))), []);
    }

    #[test]
    fn a_toggled_path_is_a_group_or_a_result() {
        assert_eq!(parse_position("2"), Some((2, None)));
        assert_eq!(parse_position("0:3"), Some((0, Some(3))));
        assert_eq!(parse_position("0:1:2"), None);
        assert_eq!(parse_position("x"), None);
        assert_eq!(parse_position("1:"), None);
    }
}
