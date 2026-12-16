// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests the type of the extension that shows a bar for different service
// versions: its parent, and the shell view that it extends.

mod common;

use jmap_ui::version_mix::shell_ext::JmapVersionMixShellExtension;

#[test]
fn the_version_mix_extension_is_an_extension_of_the_shell_view() {
    common::assert_extends::<JmapVersionMixShellExtension>(
        // SAFETY: no arguments, and the type initialises itself.
        || unsafe { evo_sys::e_shell_view_get_type() },
        "EShellView",
    );
}
