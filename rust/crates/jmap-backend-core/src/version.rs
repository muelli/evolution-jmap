// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The version of this build, and its log record when a module loads.
//!
//! Each module file holds [`STRING`], so `strings <module> | grep evolution-jmap`
//! tells which package version and commit is installed.

use std::sync::Once;

/// `evolution-jmap <version> (<commit>)`, with "-dirty" after the commit for a
/// changed tree. `build.rs` makes it.
pub const STRING: &str = env!("EVOLUTION_JMAP_VERSION_STRING");

/// The start of the capability that holds [`STRING`] in the `capabilities`
/// backend property of a book or calendar backend.
///
/// EDS clients read only the backend properties that EDS knows, so a
/// capability is the channel that tells the GUI the version of a service.
pub const CAPABILITY_PREFIX: &str = "jmap-version:";

/// The capability with the version of this build: [`CAPABILITY_PREFIX`] and [`STRING`].
pub fn capability() -> String {
    format!("{CAPABILITY_PREFIX}{STRING}")
}

/// Returns the version string from a comma-separated capability list, if the list has one.
pub fn from_capabilities(capabilities: &str) -> Option<&str> {
    capabilities
        .split(',')
        .find_map(|cap| cap.strip_prefix(CAPABILITY_PREFIX))
}

/// Logs the process, the module and [`STRING`] at info level, one time for
/// each module file. The message text also holds them, because journald
/// shows only the message by default.
///
/// Call it after [`crate::logging::init`]. The default filter of that
/// function lets this record through.
///
/// It also starts the check of the module file ([`crate::module_file`]).
pub fn log_loaded(module: &str) {
    static LOGGED: Once = Once::new();
    LOGGED.call_once(|| record(module));
    crate::module_file::start(module);
}

/// The file name of the executable of this process.
pub(crate) fn process_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "unknown".to_owned())
}

fn record(module: &str) {
    let process = process_name();
    tracing::info!(
        target: "evolution_jmap::version",
        process = process.as_str(),
        module,
        version = STRING,
        "{STRING}: {module} loaded in {process}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_string_names_the_package_version_and_a_commit() {
        let prefix = format!("evolution-jmap {} (", env!("CARGO_PKG_VERSION"));
        assert!(STRING.starts_with(&prefix), "{STRING:?}");
        assert!(STRING.ends_with(')'), "{STRING:?}");
        assert!(STRING.len() > prefix.len() + 1, "{STRING:?}");
    }

    #[test]
    fn the_capability_holds_the_string_and_no_comma() {
        assert_eq!(capability(), format!("jmap-version:{STRING}"));
        assert!(!capability().contains(','), "{}", capability());
    }

    #[test]
    fn the_version_comes_back_from_a_capability_list() {
        let list = format!("refresh-supported,{},contact-lists", capability());
        assert_eq!(from_capabilities(&list), Some(STRING));
        assert_eq!(
            from_capabilities("a,jmap-version:evolution-jmap 0.8.0 (abc),b"),
            Some("evolution-jmap 0.8.0 (abc)")
        );
    }

    #[test]
    fn a_list_with_no_version_gives_none() {
        assert_eq!(from_capabilities(""), None);
        assert_eq!(from_capabilities("refresh-supported,contact-lists"), None);
        assert_eq!(from_capabilities("jmap-version"), None);
    }
}
