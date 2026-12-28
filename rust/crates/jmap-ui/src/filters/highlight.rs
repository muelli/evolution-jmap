// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The syntax highlighting of the text-mode Sieve editor.
//!
//! GtkSourceView searches its language and style files only in the user data
//! directory and in `XDG_DATA_DIRS`. In a Flatpak, the modules and these
//! files are in the prefix of the extension, which is in neither. Thus this
//! module adds the directories of the own prefix.

use std::cell::Cell;
use std::ffi::{CStr, CString, OsStr, c_char};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;

use evo_sys::{
    GtkSourceBuffer, GtkSourceLanguageManager, gtk_source_buffer_set_language,
    gtk_source_language_manager_get_default, gtk_source_language_manager_get_language,
    gtk_source_language_manager_get_search_path, gtk_source_language_manager_new,
    gtk_source_language_manager_set_search_path,
    gtk_source_style_scheme_manager_append_search_path,
    gtk_source_style_scheme_manager_get_default, gtk_source_style_scheme_manager_get_search_path,
};
use jmap_backend_core::i18n::LOCALE_DIR;

thread_local! {
    /// The language manager with the own prefix in its search path.
    /// It is never freed, because each language keeps a plain pointer to it.
    static OWN_MANAGER: Cell<*mut GtkSourceLanguageManager> = const { Cell::new(ptr::null_mut()) };
}

/// The GtkSourceView data directory in the install prefix of this project.
/// It is beside the locale directory: `cmake/Backends.cmake` puts it there.
pub fn own_data_dir() -> PathBuf {
    Path::new(OsStr::from_bytes(LOCALE_DIR.to_bytes())).with_file_name("gtksourceview-4")
}

/// Adds the style schemes of `data_dir` to the default scheme manager. A
/// buffer takes its scheme when it is made, so call this before that.
///
/// # Safety
///
/// Call it on the main thread.
pub unsafe fn add_style_schemes(data_dir: &Path) {
    let Some(dir) = c_path(&data_dir.join("styles")) else {
        return;
    };
    // SAFETY: GtkSourceView owns the default manager and its search path. The
    // path is copied before the manager changes, and `dir` outlives the call.
    unsafe {
        let manager = gtk_source_style_scheme_manager_get_default();
        let path = strings(gtk_source_style_scheme_manager_get_search_path(manager));
        if !path.contains(&dir) {
            gtk_source_style_scheme_manager_append_search_path(manager, dir.as_ptr());
        }
    }
}

/// Gives `buffer` the "sieve" language, from the default search path or else
/// from `data_dir`. Without the language, the editor works with no colours.
///
/// # Safety
///
/// `buffer` must be a live `GtkSourceBuffer`, on the main thread.
pub unsafe fn set_sieve_language(buffer: *mut GtkSourceBuffer, data_dir: &Path) {
    // SAFETY: both managers live as long as the process, and they own the
    // languages that they return. The caller promises the buffer.
    unsafe {
        let id = c"sieve".as_ptr();
        let mut language =
            gtk_source_language_manager_get_language(gtk_source_language_manager_get_default(), id);
        if language.is_null() {
            language = gtk_source_language_manager_get_language(own_manager(data_dir), id);
        }
        if language.is_null() {
            tracing::warn!(
                directory = %data_dir.display(),
                "sieve.lang is not installed; the script editor shows no colours"
            );
            return;
        }
        gtk_source_buffer_set_language(buffer, language);
    }
}

/// The language manager that also searches `data_dir`. The default manager
/// cannot do it: its search path is fixed after the first look-up.
///
/// # Safety
///
/// Call it on the main thread.
unsafe fn own_manager(data_dir: &Path) -> *mut GtkSourceLanguageManager {
    if !OWN_MANAGER.get().is_null() {
        return OWN_MANAGER.get();
    }
    // SAFETY: the manager is new, so its search path can still change. The
    // setter copies the array, and `path` owns each string until then.
    unsafe {
        let manager = gtk_source_language_manager_new();
        let mut path = strings(gtk_source_language_manager_get_search_path(manager));
        path.extend(c_path(&data_dir.join("language-specs")));
        let mut dirs: Vec<*mut c_char> = path.iter().map(|dir| dir.as_ptr().cast_mut()).collect();
        dirs.push(ptr::null_mut());
        gtk_source_language_manager_set_search_path(manager, dirs.as_mut_ptr());
        OWN_MANAGER.set(manager);
        manager
    }
}

fn c_path(path: &Path) -> Option<CString> {
    CString::new(path.as_os_str().as_bytes()).ok()
}

/// Copies a NULL-terminated array of C strings.
///
/// # Safety
///
/// `array` must be NULL or such an array, and it must live for the call.
unsafe fn strings(mut array: *const *const c_char) -> Vec<CString> {
    let mut copies = Vec::new();
    // SAFETY: the caller promises the array, and the loop stops at its end.
    unsafe {
        while !array.is_null() && !(*array).is_null() {
            copies.push(CStr::from_ptr(*array).to_owned());
            array = array.add(1);
        }
    }
    copies
}
