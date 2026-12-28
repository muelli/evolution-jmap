// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The Sieve editor has colours when the language and style files are only in
// the prefix of the modules, as in a Flatpak. This is a test binary with one
// test: GLib reads `XDG_DATA_DIRS` one time for each process.

use std::ffi::{CStr, c_char, c_int};
use std::path::Path;
use std::ptr;

use evo_sys::{
    GtkTextIter, gtk_source_buffer_ensure_highlight, gtk_source_buffer_get_language,
    gtk_source_buffer_get_style_scheme, gtk_source_buffer_iter_has_context_class,
    gtk_source_buffer_new, gtk_source_language_manager_get_default,
    gtk_source_language_manager_get_language, gtk_text_buffer_get_end_iter,
    gtk_text_buffer_get_iter_at_line, gtk_text_buffer_get_start_iter, gtk_text_buffer_insert,
};
use glib_sys::gboolean;
use jmap_ui::filters::highlight;

unsafe extern "C" {
    fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
}

const SCRIPT: &CStr = c"keep;\n# a comment\n";

#[test]
fn a_prefix_outside_of_the_search_path_gives_colours() {
    let system = Path::new("/usr/share/gtksourceview-4");
    assert!(system.is_dir(), "GtkSourceView has no data in {system:?}");
    let root = std::env::temp_dir().join(format!("jmap-ui-highlight-{}", std::process::id()));
    let own = root.join("own/gtksourceview-4");
    let languages = own.join("language-specs");
    std::fs::create_dir_all(&languages).unwrap();
    std::os::unix::fs::symlink(system.join("styles"), own.join("styles")).unwrap();
    for file in ["def.lang", "language.dtd", "language.rng", "language2.rng"] {
        std::fs::copy(
            system.join("language-specs").join(file),
            languages.join(file),
        )
        .unwrap();
    }
    let sieve = Path::new(env!("CARGO_MANIFEST_DIR")).join("sieve.lang");
    std::fs::copy(sieve, languages.join("sieve.lang")).unwrap();

    // SAFETY: this is the only test of the process, and GLib did not start.
    unsafe {
        std::env::set_var("XDG_DATA_DIRS", root.join("none"));
        std::env::set_var("XDG_DATA_HOME", root.join("none"));
    }

    // SAFETY: GtkSourceView stays on this thread. The buffer is live until
    // the unref at the end, and the text has the length that the call gets.
    unsafe {
        // With no display this fails, and GTK only logs more warnings.
        gtk_init_check(ptr::null_mut(), ptr::null_mut());
        let manager = gtk_source_language_manager_get_default();
        assert!(
            gtk_source_language_manager_get_language(manager, c"sieve".as_ptr()).is_null(),
            "the default search path has sieve.lang, so this test shows nothing"
        );

        highlight::add_style_schemes(&own);
        let buffer = gtk_source_buffer_new(ptr::null_mut());
        highlight::set_sieve_language(buffer, &own);
        assert!(
            !gtk_source_buffer_get_language(buffer).is_null(),
            "no language"
        );
        assert!(
            !gtk_source_buffer_get_style_scheme(buffer).is_null(),
            "no style scheme"
        );

        let (mut start, mut end): (GtkTextIter, GtkTextIter) =
            (std::mem::zeroed(), std::mem::zeroed());
        gtk_text_buffer_get_end_iter(buffer.cast(), &mut end);
        let length = SCRIPT.to_bytes().len().try_into().unwrap();
        gtk_text_buffer_insert(buffer.cast(), &mut end, SCRIPT.as_ptr(), length);
        gtk_text_buffer_get_start_iter(buffer.cast(), &mut start);
        gtk_text_buffer_get_end_iter(buffer.cast(), &mut end);
        gtk_source_buffer_ensure_highlight(buffer, &start, &end);
        let mut comment: GtkTextIter = std::mem::zeroed();
        gtk_text_buffer_get_iter_at_line(buffer.cast(), &mut comment, 1);
        assert_ne!(
            gtk_source_buffer_iter_has_context_class(buffer, &comment, c"comment".as_ptr()),
            0,
            "the comment is not highlighted"
        );
        gobject_sys::g_object_unref(buffer.cast());
    }
    std::fs::remove_dir_all(&root).unwrap();
}
