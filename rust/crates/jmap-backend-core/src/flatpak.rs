// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether this process runs in a Flatpak sandbox.
//!
//! In the sandbox, `evolution --force-shutdown` does not reach the services
//! of a sandbox that runs already. [`KILL_COMMAND`] stops all of them.

use std::path::Path;

/// The command on the host that stops Evolution and its services.
pub const KILL_COMMAND: &str = "flatpak kill org.gnome.Evolution";

/// Returns whether this process runs in a Flatpak sandbox.
pub fn is_sandbox() -> bool {
    is_sandbox_root(Path::new("/"))
}

/// Flatpak puts the file `.flatpak-info` into the root of each sandbox.
fn is_sandbox_root(root: &Path) -> bool {
    root.join(".flatpak-info").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_with_the_info_file_is_a_sandbox() {
        let root = std::env::temp_dir().join(format!("jmap-flatpak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(!is_sandbox_root(&root));
        std::fs::write(root.join(".flatpak-info"), b"[Application]\n").unwrap();
        assert!(is_sandbox_root(&root));
        std::fs::remove_dir_all(root).unwrap();
    }
}
