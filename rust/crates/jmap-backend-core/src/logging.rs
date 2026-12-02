// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where the `tracing` events of this project go.
//!
//! Every module in this repository is dlopened into a process that it does
//! not own. The global dispatcher of `tracing` is state of a statically
//! linked crate, and the OS does not share it across separately linked `.so`
//! files. Thus, exactly as for the gettext binding of [`crate::i18n`], the
//! copy of this crate in each module must configure its *own* dispatcher.
//! It must also accept more than one request to do this.
//!
//! ## Where events go
//!
//! [`init`] tries [`tracing_journald::layer`] first. Thus the events of a
//! factory process go to `journalctl`, with the same structure as the events
//! of the rest of the system. This fails when there is no journald socket
//! (a container, or a dev shell with no systemd). This fact is worth a
//! record, but not a panic. Thus [`init`] then uses plain formatted lines on
//! stderr. The launcher of each Evolution factory process already captures
//! stderr.
//!
//! ## What is *not* here
//!
//! The conversion of each call site from the ad-hoc, `g_log`-based
//! [`crate::trampoline::log_critical`] to structured `tracing` events with
//! real fields (account id, JMAP method, object type, request id). This
//! module is the infrastructure for that conversion, not the conversion.
//! `log_critical` already emits a `tracing::error!` event and its `g_log`
//! call. Thus all of its existing call sites go to journald immediately
//! after a module calls [`init`]. Structured fields for each call site are
//! later work.

use std::sync::OnceLock;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

/// The env var that raises or lowers the level, e.g. `EVOLUTION_JMAP_LOG=trace`.
///
/// Read one time, by [`init`]. As for every other EDS module setting, do not
/// change it while a factory process runs.
pub const LOG_ENV_VAR: &str = "EVOLUTION_JMAP_LOG";

/// The directive that `init` uses when [`LOG_ENV_VAR`] is unset, empty, or
/// not a directive that `EnvFilter` accepts. It lets through the load record
/// of [`crate::version::log_loaded`], so the log always tells the version.
const DEFAULT_DIRECTIVE: &str = "warn,evolution_jmap::version=info";

/// The `tracing` target of each crate of this workspace (its `[lib] name`,
/// or its package name with `-` replaced by `_`), plus `evolution_jmap`, the
/// explicit target of [`crate::version::log_loaded`].
///
/// [`directive`] raises only these targets when [`LOG_ENV_VAR`] names a bare
/// level. Every other target, including the network and TLS crates this
/// project links (`tungstenite`, `rustls`, `hyper`, `reqwest`, `h2`), stays
/// at `warn`. `tungstenite` in particular logs a WebSocket upgrade request in
/// full at `trace`, with the sign-in token in its `Authorization` header; a
/// bare `EVOLUTION_JMAP_LOG=trace` must not raise it. A user who writes an
/// explicit per-target directive (one with `=`) takes that choice, and the
/// risk, themselves; the user guide says so.
///
/// `tests::own_crate_targets_cover_the_workspace` keeps this list matched to
/// `crates/*`.
const OWN_CRATE_TARGETS: &[&str] = &[
    "eds_sys",
    "evo_sys",
    "evolution_jmap",
    "jmap_backend_book",
    "jmap_backend_book_module",
    "jmap_backend_cal",
    "jmap_backend_cal_module",
    "jmap_backend_collection",
    "jmap_backend_collection_module",
    "jmap_backend_core",
    "jmap_book_sync",
    "jmap_cal_sync",
    "jmap_client",
    "jmap_collection_sync",
    "jmap_config",
    "jmap_config_module",
    "jmap_crosscheck",
    "jmap_functional",
    "jmap_ical",
    "jmap_mail",
    "jmap_mail_sync",
    "jmap_mock",
    "jmap_object_sync",
    "jmap_proto",
    "jmap_test_support",
    "jmap_tracing_capture",
    "jmap_ui",
    "jmap_vcard",
    "po_compile",
];

static INIT: OnceLock<()> = OnceLock::new();

/// Configures the `tracing` dispatcher of this process (more precisely, of
/// this linked copy), one time.
///
/// Call it from the entry point of a module, before code can emit a useful
/// event. [`crate::i18n::bind`] has the same location and the same reason.
/// It accepts more than one call, because EDS can use and unuse a module more
/// than one time, and a process can hold more than one module of this
/// repository.
///
/// A second or later call intentionally does nothing. It is not a retry: a
/// process that already has a dispatcher (its own, or one from a host
/// application) keeps it.
pub fn init() {
    INIT.get_or_init(|| {
        install(&directive(std::env::var(LOG_ENV_VAR).ok().as_deref()));
    });
}

/// The `EnvFilter` directive that [`init`] builds from the value of
/// [`LOG_ENV_VAR`].
///
/// This is separate from [`init`], so that a test can examine the decision
/// (the meaning of the env var) without a change to the process-global
/// dispatcher. A test process shares that dispatcher across all tests in the
/// same binary.
fn directive(env_value: Option<&str>) -> String {
    match env_value {
        Some(value) if !value.trim().is_empty() => scope_to_own_crates(value.trim()),
        _ => DEFAULT_DIRECTIVE.to_owned(),
    }
}

/// Returns `value` unchanged if it already names a target (it has an `=`).
/// Otherwise `value` is a bare level with no target, and this raises only
/// [`OWN_CRATE_TARGETS`] to it, with `warn` as the default for every other
/// target.
fn scope_to_own_crates(value: &str) -> String {
    if value.contains('=') {
        return value.to_owned();
    }
    let mut built = String::from("warn");
    for target in OWN_CRATE_TARGETS {
        built.push(',');
        built.push_str(target);
        built.push('=');
        built.push_str(value);
    }
    built
}

/// Builds the filtered subscriber and installs it. Journald is the first
/// choice.
///
/// The function ignores errors from the journald connection and from
/// `try_init` (a dispatcher that is already set, for example by a host
/// application, or by a different copy of this crate in this process that
/// races `init`). This function must only try. A module must continue to
/// work without logging.
fn install(directive: &str) {
    let filter =
        EnvFilter::try_new(directive).unwrap_or_else(|_| EnvFilter::new(DEFAULT_DIRECTIVE));
    let registry = tracing_subscriber::registry().with(filter);
    match tracing_journald::layer() {
        Ok(layer) => {
            let _ = registry.with(layer).try_init();
        }
        Err(_) => {
            let fallback = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
            let _ = registry.with(fallback).try_init();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::prelude::*;

    use super::*;

    #[test]
    fn the_default_directive_parses_and_lets_the_load_record_through() {
        let filter = EnvFilter::try_new(DEFAULT_DIRECTIVE).expect("the default directive parses");
        assert!(
            filter.to_string().contains("evolution_jmap::version=info"),
            "{filter}"
        );
    }

    #[test]
    fn unset_falls_back_to_the_default() {
        assert_eq!(directive(None), DEFAULT_DIRECTIVE);
    }

    #[test]
    fn empty_or_blank_falls_back_to_the_default() {
        assert_eq!(directive(Some("")), DEFAULT_DIRECTIVE);
        assert_eq!(directive(Some("   ")), DEFAULT_DIRECTIVE);
    }

    #[test]
    fn a_bare_level_raises_only_our_own_crates() {
        let built = directive(Some("trace"));
        assert!(built.starts_with("warn,"), "{built}");
        assert!(built.contains("jmap_client=trace"), "{built}");
        assert!(built.contains("eds_sys=trace"), "{built}");
        assert!(!built.contains("tungstenite"), "{built}");
    }

    #[test]
    fn a_per_target_directive_is_passed_through_verbatim() {
        assert_eq!(
            directive(Some("evolution_jmap=debug,warn")),
            "evolution_jmap=debug,warn"
        );
    }

    #[test]
    fn own_crate_targets_cover_the_workspace() {
        let crates_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../");
        for entry in std::fs::read_dir(crates_dir).expect("read crates/*") {
            let path = entry.expect("dir entry").path();
            let manifest = path.join("Cargo.toml");
            let Ok(text) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            let target = lib_name(&text);
            assert!(
                OWN_CRATE_TARGETS.contains(&target.as_str()),
                "{target} (from {manifest:?}) is missing from OWN_CRATE_TARGETS"
            );
        }
    }

    /// Returns the `[lib] name`, or the `[package] name` with `-` replaced by
    /// `_` when there is no override. Good enough for this test's own
    /// `Cargo.toml` files, not a general TOML parser.
    fn lib_name(manifest: &str) -> String {
        if let Some(after) = manifest.split("[lib]").nth(1) {
            for line in after.lines() {
                if let Some(name) = line.strip_prefix("name = \"") {
                    return name.trim_end_matches('"').to_owned();
                }
            }
        }
        manifest
            .lines()
            .find_map(|line| line.strip_prefix("name = \""))
            .expect("Cargo.toml has a package name")
            .trim_end_matches('"')
            .replace('-', "_")
    }

    #[derive(Clone)]
    struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A server such as Stalwart answers a lookup over plain HTTP too; its
    /// WebSocket upgrade request carries the same bearer token in its
    /// `Authorization` header, which `tungstenite` (a `log`, not `tracing`,
    /// crate; `tracing-subscriber` bridges it) logs in full at `trace`. A
    /// bare `EVOLUTION_JMAP_LOG=trace` must not raise that target.
    #[test]
    fn a_bare_trace_level_does_not_let_a_foreign_crate_log_a_token() {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = SharedBuffer(Arc::clone(&buffer));
        let filter =
            EnvFilter::try_new(directive(Some("trace"))).expect("the scoped directive parses");
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_writer(move || sink.clone())
            .with_ansi(false)
            .without_time();
        let subscriber = tracing_subscriber::registry().with(filter).with(fmt_layer);

        tracing::subscriber::with_default(subscriber, || {
            tracing::event!(
                target: "tungstenite::handshake::client",
                tracing::Level::TRACE,
                "Request: GET /jmap/ws HTTP/1.1\r\nAuthorization: Bearer leaked-secret-token\r\n"
            );
            tracing::event!(
                target: "jmap_client::client",
                tracing::Level::TRACE,
                "our own trace line"
            );
        });

        let output = String::from_utf8(buffer.lock().unwrap().clone()).expect("UTF-8 output");
        assert!(
            !output.contains("leaked-secret-token"),
            "the foreign target's trace line leaked:\n{output}"
        );
        assert!(
            output.contains("our own trace line"),
            "our own crate's trace line is missing:\n{output}"
        );
    }

    /// More than one call to `init` must be safe. The entry point of each
    /// module is in this situation: EDS can use and unuse a module, and a
    /// process can hold more than one module of this repository. Each module
    /// assumes that it is possibly the first.
    #[test]
    fn init_twice_does_not_panic() {
        init();
        init();
    }
}
