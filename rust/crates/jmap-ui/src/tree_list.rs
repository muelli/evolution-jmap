// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Helpers for a `GtkTreeView` over a flat `GtkListStore` of text columns.
//!
//! The Delegates, Sharing and Filters pages and the person picker use them.

use std::ffi::{CStr, c_int};
use std::ptr;

use evo_sys::{
    GtkCellRenderer, GtkListStore, GtkTreeModel, GtkTreePath, GtkTreeSelection, GtkWidget,
    gtk_cell_renderer_text_new, gtk_list_store_insert_with_valuesv, gtk_tree_path_free,
    gtk_tree_path_get_indices_with_depth, gtk_tree_selection_get_selected_rows,
    gtk_tree_view_append_column, gtk_tree_view_column_add_attribute, gtk_tree_view_column_new,
    gtk_tree_view_column_pack_start, gtk_tree_view_column_set_expand,
    gtk_tree_view_column_set_title,
};
use glib_sys::{GTRUE, g_list_free_full, gpointer};
use gobject_sys::{G_TYPE_STRING, GValue, g_value_init, g_value_set_string, g_value_unset};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::translate_static;

use crate::widget;

/// The `sizing` value of `GtkTreeViewColumn` that keeps the width of a column
/// fixed (`gtktreeviewcolumn.h`: GROW_ONLY = 0, AUTOSIZE = 1, FIXED = 2).
pub const GTK_TREE_VIEW_COLUMN_FIXED: c_int = 2;

/// The start width of an expanding text column. `expand` still lets the
/// column use the free width of the view.
pub const TEXT_COLUMN_WIDTH: c_int = 160;

/// Adds one text column that reads `column` of the list store.
///
/// An expanding column has a fixed width and ellipsizes its text. Thus a long
/// value cannot make the page wider than the window, and "…" shows the cut.
///
/// # Safety
///
/// `view` must be a live `GtkTreeView` with a model that has `column`.
pub unsafe fn add_text_column(
    view: *mut GtkWidget,
    title: &'static CStr,
    column: c_int,
    expand: bool,
) {
    let ellipsize = expand.then_some(widget::PANGO_ELLIPSIZE_END);
    // SAFETY: the contract of this function.
    unsafe { add_ellipsized_column(view, title, column, ellipsize) }
}

/// [`add_text_column`] that expands if `ellipsize` gives the part of a long
/// value that "…" replaces.
///
/// # Safety
///
/// As [`add_text_column`].
pub unsafe fn add_ellipsized_column(
    view: *mut GtkWidget,
    title: &'static CStr,
    column: c_int,
    ellipsize: Option<c_int>,
) {
    // SAFETY: the column and the renderer are new, and the view takes the
    // column, which takes the renderer.
    unsafe {
        let renderer: *mut GtkCellRenderer = gtk_cell_renderer_text_new();
        let tree_column = gtk_tree_view_column_new();
        gtk_tree_view_column_set_title(tree_column, translate_static(title));
        gtk_tree_view_column_set_expand(tree_column, widget::flag(ellipsize.is_some()));
        if let Some(part) = ellipsize {
            widget::set_enum_named(tree_column.cast(), c"sizing", GTK_TREE_VIEW_COLUMN_FIXED);
            widget::set_int_named(tree_column.cast(), c"fixed-width", TEXT_COLUMN_WIDTH);
            widget::set_enum_named(renderer.cast(), c"ellipsize", part);
        }
        gtk_tree_view_column_pack_start(tree_column, renderer, GTRUE);
        gtk_tree_view_column_add_attribute(tree_column, renderer, c"text".as_ptr(), column);
        gtk_tree_view_append_column(view.cast(), tree_column);
    }
}

/// Appends one row to `store`: `texts[i]` goes into column `i`.
///
/// # Safety
///
/// `store` must be a live `GtkListStore` with at least `N` string columns.
pub unsafe fn append_text_row<const N: usize>(store: *mut GtkListStore, texts: [&str; N]) {
    let texts = texts.map(cstring_lossy);
    let mut columns: [c_int; N] = std::array::from_fn(|i| i as c_int);
    let count = c_int::try_from(N).expect("a list row has few columns");
    // SAFETY: a zeroed GValue is `G_VALUE_INIT`, the state that `g_value_init`
    // requires. Each value is a string, as each of the first `N` columns of
    // the store, and the loop below releases each value. A NULL iterator
    // tells the store not to report the new row.
    unsafe {
        let mut values: [GValue; N] = std::array::from_fn(|_| std::mem::zeroed());
        for (value, text) in values.iter_mut().zip(&texts) {
            g_value_init(value, G_TYPE_STRING);
            g_value_set_string(value, text.as_ptr());
        }
        gtk_list_store_insert_with_valuesv(
            store,
            ptr::null_mut(),
            -1,
            columns.as_mut_ptr(),
            values.as_mut_ptr(),
            count,
        );
        for value in values.iter_mut() {
            g_value_unset(value);
        }
    }
}

/// The row that a `GtkTreePath` of the selection names.
///
/// # Safety
///
/// `path` must be a live path of the model of a list store.
unsafe fn row_of(path: *mut GtkTreePath) -> Option<usize> {
    let mut depth: c_int = 0;
    // SAFETY: the path is live, per the contract. The returned array belongs
    // to the path and has `depth` entries.
    let indices = unsafe { gtk_tree_path_get_indices_with_depth(path, &mut depth) };
    if indices.is_null() || depth < 1 {
        return None;
    }
    // SAFETY: `depth` is at least one, so the first entry is in bounds. A
    // list store has one level, so that entry is the row.
    let row = unsafe { *indices };
    usize::try_from(row).ok()
}

/// Frees one `GtkTreePath` of the list that
/// `gtk_tree_selection_get_selected_rows` returns.
///
/// # Safety
///
/// `data` must be a `GtkTreePath *` that the caller owns.
unsafe extern "C" fn free_tree_path(data: gpointer) {
    // SAFETY: the caller owns the path, per the contract.
    unsafe { gtk_tree_path_free(data.cast::<GtkTreePath>()) };
}

/// The selected row, or `None` when no row is selected.
///
/// # Safety
///
/// `selection` must be the live selection of a view over a list store.
pub unsafe fn selected_row(selection: *mut GtkTreeSelection) -> Option<usize> {
    let mut model: *mut GtkTreeModel = ptr::null_mut();
    // SAFETY: the selection is live. The caller owns the list and each path
    // in it, and the free below releases them together.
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
