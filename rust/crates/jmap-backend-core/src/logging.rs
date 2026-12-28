// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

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
//! The journald layer also writes each field of an event into the message
//! text, as the stderr lines do. `journalctl` shows only `MESSAGE` by
//! default, and a bug report usually has only that text.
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

use std::io::IsTerminal;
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
    "jmap_blocking",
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
    "sieve_rules",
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
            let _ = registry.with(FieldsInMessage(layer)).try_init();
        }
        Err(_) => {
            let _ = registry.with(stderr_layer()).try_init();
        }
    }
}

/// The layer that writes to stderr.
fn stderr_layer<S>() -> impl tracing_subscriber::Layer<S>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    let layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    if std::io::stderr().is_terminal() {
        layer
    } else {
        layer.with_ansi(false)
    }
}

/// Wraps the journald layer: it adds the fields of each event to its message.
///
/// `journalctl --user -f` shows only `MESSAGE`. The `F_*` journal fields stay.
struct FieldsInMessage<L>(L);

impl<S, L> tracing_subscriber::Layer<S> for FieldsInMessage<L>
where
    S: tracing::Subscriber,
    L: tracing_subscriber::Layer<S>,
{
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::span::Id,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0.on_new_span(attrs, id, ctx);
    }

    fn on_record(
        &self,
        id: &tracing::span::Id,
        values: &tracing::span::Record<'_>,
        ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0.on_record(id, values, ctx);
    }

    fn on_event(&self, event: &tracing::Event<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
        let mut fields = FieldText::default();
        event.record(&mut fields);
        let metadata = event.metadata();
        let Some(message_field) = metadata.fields().field("message") else {
            return self.0.on_event(event, ctx);
        };
        if fields.others.is_empty() || fields.others.len() >= MAX_FIELDS {
            return self.0.on_event(event, ctx);
        }
        let mut message = fields.message.unwrap_or_default();
        for (field, text, is_str) in &fields.others {
            message.push(' ');
            message.push_str(field.name());
            message.push('=');
            if *is_str {
                message.push_str(&format!("{text:?}"));
            } else {
                message.push_str(text);
            }
        }
        let message = format_args!("{message}");
        let mut values: [(&tracing::field::Field, Option<&dyn tracing::Value>); MAX_FIELDS] =
            [(&message_field, None); MAX_FIELDS];
        values[0] = (&message_field, Some(&message));
        for (slot, (field, text, _)) in values[1..].iter_mut().zip(&fields.others) {
            *slot = (field, Some(text));
        }
        let value_set = metadata.fields().value_set(&values);
        let rewritten = if event.is_contextual() {
            tracing::Event::new(metadata, &value_set)
        } else {
            tracing::Event::new_child_of(event.parent().cloned(), metadata, &value_set)
        };
        self.0.on_event(&rewritten, ctx);
    }
}

/// The largest number of fields that a `tracing` macro accepts, plus one.
const MAX_FIELDS: usize = 33;

/// The text of each field of an event, in the order of the event.
#[derive(Default)]
struct FieldText {
    message: Option<String>,
    /// The field, its text, and whether the value was a string.
    others: Vec<(tracing::field::Field, String, bool)>,
}

impl tracing::field::Visit for FieldText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_owned());
        } else {
            self.others.push((field.clone(), value.to_owned(), true));
        }
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}");
        if field.name() == "message" {
            self.message = Some(text);
        } else {
            self.others.push((field.clone(), text, false));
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

    /// The user sends stderr to a file for a bug report.
    #[test]
    fn a_log_that_goes_to_a_file_has_no_colour_codes() {
        const CHILD: &str = "JMAP_LOGGING_STDERR_CHILD";
        const NAME: &str = "logging::tests::a_log_that_goes_to_a_file_has_no_colour_codes";
        if std::env::var_os(CHILD).is_some() {
            let subscriber = tracing_subscriber::registry().with(stderr_layer());
            tracing::subscriber::with_default(subscriber, || tracing::warn!("a line for the log"));
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD, "1")
            .env_remove("NO_COLOR")
            .output()
            .unwrap();
        let log = String::from_utf8(output.stderr).unwrap();
        assert!(log.contains("a line for the log"), "{log}");
        assert!(!log.contains('\u{1b}'), "{log:?}");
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
        assert!(built.contains("jmap_blocking=trace"), "{built}");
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
                target: "jmap_blocking::client",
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

    /// Bridges `log`-crate output (tungstenite's WebSocket handshake trace,
    /// among others) into `tracing`, once per test binary. Without this, a
    /// scoped subscriber from [`tracing::subscriber::with_default`] never
    /// sees a foreign crate's `log` line, and a test could pass for the
    /// wrong reason: not because the line was filtered, but because it
    /// never reached any subscriber at all.
    fn install_log_bridge_once() {
        static INSTALLED: OnceLock<()> = OnceLock::new();
        INSTALLED.get_or_init(|| {
            let _ = tracing_log::LogTracer::init_with_filter(tracing_log::log::LevelFilter::Trace);
        });
    }

    /// A real mock session at the scoped trace directive, not a synthetic
    /// event: a session fetch over HTTP, then a method call over WebSocket
    /// (the default transport once the mock advertises it), once with a
    /// bearer token (OAuth 2.0) and once with a password (Basic). Neither
    /// credential, in text, in the base64 the Basic header sends, or in
    /// hex, must appear in the log.
    #[test]
    fn a_mock_session_at_trace_does_not_leak_a_token_or_a_password() {
        use base64::Engine as _;
        use jmap_mock::MockServer;
        use serde_json::json;

        install_log_bridge_once();

        let token = "oauth-bearer-c9f1b2a7e4";
        let user = "alice@example.test";
        let password = "swordfish-39a7";
        let using = [
            jmap_proto::session::CAPABILITY_CORE,
            jmap_proto::session::CAPABILITY_MAIL,
        ];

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
            let bearer_server = MockServer::builder()
                .with_websocket()
                .bearer_token(token)
                .start();
            let bearer_client = jmap_client::Client::connect(
                bearer_server.origin(),
                jmap_client::Credentials::bearer(token),
            )
            .expect("connect with a bearer token, websocket by default");
            bearer_client
                .single_call(
                    &using,
                    "Mailbox/get",
                    &json!({"accountId": bearer_server.account_id()}),
                )
                .expect("Mailbox/get with a bearer token");

            let basic_server = MockServer::builder()
                .with_websocket()
                .basic_auth(user, password)
                .start();
            let basic_client = jmap_client::Client::connect(
                basic_server.origin(),
                jmap_client::Credentials::basic(user, password),
            )
            .expect("connect with a password, websocket by default");
            basic_client
                .single_call(
                    &using,
                    "Mailbox/get",
                    &json!({"accountId": basic_server.account_id()}),
                )
                .expect("Mailbox/get with a password");
        });

        let output = String::from_utf8(buffer.lock().unwrap().clone()).expect("UTF-8 output");
        let basic_header =
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        for (name, secret) in [
            ("the bearer token", token.to_owned()),
            ("the password", password.to_owned()),
            ("the Basic header", basic_header),
        ] {
            let lower = output.to_lowercase();
            assert!(
                !output.contains(&secret),
                "{name} leaked as text:\n{output}"
            );
            assert!(
                !lower.contains(&hex_encode(secret.as_bytes())),
                "{name} leaked as hex:\n{output}"
            );
        }
    }

    /// Lowercase hex of `bytes`, to check the log for a hex dump of a secret.
    fn hex_encode(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    type Events = Vec<Vec<(String, String)>>;

    /// Records the text of each field of each event, as journald gets it.
    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Events>>);

    struct CaptureVisitor<'a>(&'a mut Vec<(String, String)>);

    impl tracing::field::Visit for CaptureVisitor<'_> {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.0.push((field.name().to_owned(), value.to_owned()));
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.0.push((field.name().to_owned(), format!("{value:?}")));
        }
    }

    impl<S> tracing_subscriber::Layer<S> for Capture
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Vec::new();
            event.record(&mut CaptureVisitor(&mut fields));
            if let Some(span) = ctx.event_span(event) {
                fields.push(("span".to_owned(), span.name().to_owned()));
            }
            self.0.lock().unwrap().push(fields);
        }
    }

    fn captured(emit: impl FnOnce()) -> Events {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry().with(FieldsInMessage(capture.clone()));
        tracing::subscriber::with_default(subscriber, emit);
        capture.0.lock().unwrap().clone()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    /// The journal shows only `MESSAGE` by default. A failed call must tell why there.
    #[test]
    fn the_message_text_has_each_field_and_the_journal_fields_stay() {
        let events = captured(|| {
            let error = std::io::Error::other("server is gone");
            let (method, call_id) = ("Mailbox/get", "c7");
            tracing::warn!(method, call_id, %error, attempt = 2, "JMAP method call failed");
        });
        assert_eq!(
            events,
            vec![pairs(&[
                (
                    "message",
                    "JMAP method call failed method=\"Mailbox/get\" call_id=\"c7\" \
                     error=server is gone attempt=2"
                ),
                ("method", "Mailbox/get"),
                ("call_id", "c7"),
                ("error", "server is gone"),
                ("attempt", "2"),
            ])]
        );
    }

    #[test]
    fn an_event_with_no_other_field_keeps_its_message() {
        let events = captured(|| tracing::warn!("plain"));
        assert_eq!(events, vec![pairs(&[("message", "plain")])]);
    }

    #[test]
    fn an_event_with_no_message_keeps_its_fields() {
        let events = captured(|| tracing::warn!(count = 3));
        assert_eq!(events, vec![pairs(&[("count", "3")])]);
    }

    #[test]
    fn the_event_stays_in_its_span() {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::registry().with(FieldsInMessage(capture.clone()));
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("sync", account = "a1");
            let _entered = span.enter();
            tracing::warn!(n = 1, "in span");
        });
        assert_eq!(
            capture.0.lock().unwrap().clone(),
            vec![pairs(&[
                ("message", "in span n=1"),
                ("n", "1"),
                ("span", "sync")
            ])]
        );
    }

    /// Records the fields of each new span and of each later record on a span.
    #[derive(Clone, Default)]
    struct SpanCapture(std::sync::Arc<std::sync::Mutex<Events>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SpanCapture {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::span::Id,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Vec::new();
            attrs.record(&mut CaptureVisitor(&mut fields));
            self.0.lock().unwrap().push(fields);
        }

        fn on_record(
            &self,
            _id: &tracing::span::Id,
            values: &tracing::span::Record<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Vec::new();
            values.record(&mut CaptureVisitor(&mut fields));
            self.0.lock().unwrap().push(fields);
        }
    }

    /// The journald layer keeps the fields of a span for the events in it.
    #[test]
    fn the_span_fields_reach_the_journal_layer() {
        let capture = SpanCapture::default();
        let subscriber = tracing_subscriber::registry().with(FieldsInMessage(capture.clone()));
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("sync", account = "a1", state = tracing::field::Empty);
            span.record("state", "s2");
        });
        assert_eq!(
            capture.0.lock().unwrap().clone(),
            vec![pairs(&[("account", "a1")]), pairs(&[("state", "s2")])]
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
