// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The version of this build, and its log record when a module loads.
//!
//! Each module file holds [`STRING`], so `strings <module> | grep evolution-jmap`
//! tells which package version and commit is installed.

use std::sync::Once;

/// `evolution-jmap <version> (<commit>)`, with "-dirty" after the commit for a
/// changed tree. `build.rs` makes it.
pub const STRING: &str = env!("EVOLUTION_JMAP_VERSION_STRING");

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
}
