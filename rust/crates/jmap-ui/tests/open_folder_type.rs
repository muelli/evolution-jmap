// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the type of the extension that keeps the open folder selected: its
// parent, and the shell view that it extends.

mod common;

use jmap_ui::open_folder::JmapOpenFolderShellExtension;

#[test]
fn the_open_folder_extension_is_an_extension_of_the_shell_view() {
    common::assert_extends::<JmapOpenFolderShellExtension>(
        // SAFETY: no arguments, and the type initialises itself.
        || unsafe { evo_sys::e_shell_view_get_type() },
        "EShellView",
    );
}
