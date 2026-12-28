// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local colour of a new calendar that has no colour on the server.
//!
//! Without a colour, EDS shows the default `#62a0ea` of `ESourceSelectable`,
//! and all such calendars look the same. A new calendar without a server
//! colour gets the first colour of [`PALETTE`] that no other calendar, task
//! list or memo list uses. The colour stays local: the calendar backend sets
//! its colour baseline from the source or from [`remember_local_color`], so it does
//! not send this colour.

use std::ffi::CStr;

use eds_sys::{
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_MEMO_LIST, E_SOURCE_EXTENSION_TASK_LIST,
    ESource, ESourceRegistryServer, ESourceSelectable, e_source_get_extension,
    e_source_registry_server_list_sources, e_source_selectable_dup_color,
    e_source_selectable_set_color,
};
use glib_sys::{GList, g_free, g_list_free_full};
use gobject_sys::g_object_unref;
use jmap_backend_core::marshal::take_string;
use jmap_config::server_color;

/// The colours that Evolution offers for a new calendar, in its order
/// (`choose_initial_color` in `e-cal-source-config.c`, the GNOME HIG palette).
pub const PALETTE: [&CStr; 12] = [
    c"#62a0ea", // Blue 2
    c"#1c71d8", // Blue 4
    c"#57e389", // Green 2
    c"#2ec27e", // Green 4
    c"#f8e45c", // Yellow 2
    c"#f5c211", // Yellow 4
    c"#ffbe6f", // Orange 1
    c"#ff7800", // Orange 3
    c"#ed333b", // Red 2
    c"#c01c28", // Red 4
    c"#c061cb", // Purple 2
    c"#813d9c", // Purple 4
];

/// The first colour of [`PALETTE`] that `used` does not hold.
///
/// When all colours are in use, the result is the first colour with the
/// fewest uses. The comparison ignores case.
pub fn pick(used: &[String]) -> &'static CStr {
    let uses = |color: &CStr| {
        let color = color.to_str().unwrap_or_default();
        used.iter()
            .filter(|u| u.eq_ignore_ascii_case(color))
            .count()
    };
    PALETTE
        .iter()
        .copied()
        .min_by_key(|color| uses(color))
        .unwrap_or(PALETTE[0])
}

/// Sets `color` on the calendar extension of `source`.
///
/// # Safety
///
/// `source` must be a live `ESource`.
pub unsafe fn set_calendar_color(source: *mut ESource, color: &CStr) {
    // SAFETY: a live source. The "Calendar" extension derives from
    // `ESourceSelectable`, and the setter copies the string.
    unsafe {
        let selectable: *mut ESourceSelectable =
            e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr()).cast();
        e_source_selectable_set_color(selectable, color.as_ptr());
    }
}

/// Stores the present colour of `source` as the known colour, if none is stored.
///
/// A later colour of the user then differs from it, also after a restart.
///
/// # Safety
///
/// `source` must be a live `ESource`.
pub unsafe fn remember_local_color(source: *mut ESource) {
    // SAFETY: as in `set_calendar_color`. The getter returns a copy that
    // `take_string` frees.
    unsafe {
        if server_color::read(source).is_some() {
            return;
        }
        let selectable: *mut ESourceSelectable =
            e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr()).cast();
        if let Some(color) = take_string(e_source_selectable_dup_color(selectable)) {
            server_color::write(source, &color);
        }
    }
}

/// The colours of all calendars, task lists and memo lists of `server`.
///
/// # Safety
///
/// `server` must be a live `ESourceRegistryServer`.
pub unsafe fn registry_colors(server: *mut ESourceRegistryServer) -> Vec<String> {
    let mut colors = Vec::new();
    for extension in [
        E_SOURCE_EXTENSION_CALENDAR,
        E_SOURCE_EXTENSION_TASK_LIST,
        E_SOURCE_EXTENSION_MEMO_LIST,
    ] {
        // SAFETY: a live server. The list and each source in it are
        // `(transfer full)`, and `g_list_free_full` releases both.
        unsafe {
            let list = e_source_registry_server_list_sources(server, extension.as_ptr());
            let mut node: *mut GList = list;
            while !node.is_null() {
                let source = (*node).data.cast::<ESource>();
                let selectable: *mut ESourceSelectable =
                    e_source_get_extension(source, extension.as_ptr()).cast();
                let color = e_source_selectable_dup_color(selectable);
                if !color.is_null() {
                    colors.push(CStr::from_ptr(color).to_string_lossy().into_owned());
                    g_free(color.cast());
                }
                node = (*node).next;
            }
            g_list_free_full(list, Some(unref));
        }
    }
    colors
}

unsafe extern "C" fn unref(object: glib_sys::gpointer) {
    // SAFETY: each list item is a source with one reference for the caller.
    unsafe { g_object_unref(object.cast()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(colors: &[&str]) -> Vec<String> {
        colors.iter().map(|c| (*c).to_owned()).collect()
    }

    #[test]
    fn with_nothing_used_the_pick_is_the_first_colour() {
        assert_eq!(pick(&[]), c"#62a0ea");
    }

    #[test]
    fn the_pick_skips_each_used_colour_in_any_case() {
        assert_eq!(pick(&used(&["#62A0EA", "#1c71d8"])), c"#57e389");
    }

    #[test]
    fn when_all_colours_are_used_the_pick_is_the_least_used() {
        let mut all: Vec<String> = PALETTE
            .iter()
            .map(|c| c.to_str().unwrap().to_owned())
            .collect();
        all.extend(used(&["#62a0ea", "#1c71d8"]));
        assert_eq!(pick(&all), c"#57e389");
    }

    #[test]
    fn a_colour_outside_the_palette_takes_no_palette_colour() {
        assert_eq!(pick(&used(&["#ff8800"])), c"#62a0ea");
    }
}
