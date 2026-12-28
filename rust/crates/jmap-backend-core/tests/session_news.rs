// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The decisions of `session_news::notice`, and the request that it sends to a
//! real `evolution-source-registry`.

use std::path::Path;
use std::process::Command;
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{EBackend, EBackendClass, ESourceRegistry, e_backend_get_type, e_source_set_parent};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_backend_core::session_news::{Notice, notice};
use jmap_backend_core::source::OwnedSource;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use serde_json::json;

fn never() -> *mut eds_sys::ESourceRegistry {
    panic!("the registry was read with nothing to ask")
}

#[test]
fn an_unchanged_state_asks_nothing() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    client.echo(json!({})).unwrap();

    // SAFETY: a NULL backend satisfies `backend_source`.
    let done = unsafe { notice(ptr::null_mut(), &client, never) };

    assert_eq!(done, Notice::Quiet);
}

#[test]
fn a_new_state_without_an_account_reads_no_registry() {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    server.state().lock().unwrap().session_state = 2;
    client.echo(json!({})).unwrap();

    // SAFETY: as above.
    let done = unsafe { notice(ptr::null_mut(), &client, never) };

    assert_eq!(done, Notice::NoAccount);
    // SAFETY: as above.
    let again = unsafe { notice(ptr::null_mut(), &client, never) };
    assert_eq!(again, Notice::Quiet, "the same state was told two times");
}

/// A backend for a source with `parent`. `EBackend` is abstract, so this uses a
/// subclass with no code.
struct Backend(*mut EBackend);

impl Backend {
    fn new(parent: Option<&std::ffi::CStr>) -> Self {
        static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
        let source = OwnedSource::new("child");
        // SAFETY: the struct sizes of the parent type, a live source, and a
        // NUL-terminated property list. The backend takes its own source reference.
        unsafe {
            let gtype = *TYPE.get_or_init(|| {
                g_type_register_static_simple(
                    e_backend_get_type(),
                    c"JmapTestPlainBackend".as_ptr(),
                    size_of::<EBackendClass>() as u32,
                    None,
                    size_of::<EBackend>() as u32,
                    None,
                    0,
                )
            });
            if let Some(parent) = parent {
                e_source_set_parent(source.as_ptr(), parent.as_ptr());
            }
            let backend = g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                ptr::null::<std::ffi::c_char>(),
            );
            assert!(!backend.is_null());
            Self(backend.cast())
        }
    }

    /// The result of [`notice`] after a response with a new session state.
    fn notice(&self, registry: impl FnOnce() -> *mut ESourceRegistry) -> Notice {
        let server = MockServer::builder().start();
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        server.state().lock().unwrap().session_state = 2;
        client.echo(json!({})).unwrap();
        // SAFETY: a live backend, and a NULL or live registry from the caller.
        unsafe { notice(self.0, &client, registry) }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: the one reference that `new` took.
        unsafe { g_object_unref(self.0.cast::<GObject>()) };
    }
}

#[test]
fn a_source_with_no_parent_has_no_account_to_ask() {
    assert_eq!(Backend::new(None).notice(never), Notice::NoAccount);
}

#[test]
fn a_backend_with_no_registry_asks_nobody() {
    let backend = Backend::new(Some(c"account"));
    assert_eq!(backend.notice(ptr::null_mut), Notice::NoRegistry);
}

/// Set for the process that has its own session bus and registry.
const PRIVATE_BUS: &str = "JMAP_TEST_PRIVATE_REGISTRY";

/// The child part of the test below.
#[test]
#[ignore = "the test below runs it on its own session bus"]
fn on_a_private_bus() {
    if std::env::var_os(PRIVATE_BUS).is_none() {
        return;
    }
    let mut error = ptr::null_mut();
    // SAFETY: a NULL cancellable and a writable error. The process keeps the registry.
    let registry = unsafe { eds_sys::e_source_registry_new_sync(ptr::null_mut(), &mut error) };
    assert!(!registry.is_null(), "no source registry on the private bus");

    let account = Backend::new(Some(c"account")).notice(|| registry);
    assert_eq!(account, Notice::Asked("account".to_owned()));

    // The registry names the uid that it got.
    let refused = Backend::new(Some(c"plain")).notice(|| registry);
    assert!(
        matches!(&refused, Notice::Failed(message)
            if message.contains("plain") && message.contains("not a collection source")),
        "{refused:?}"
    );
}

/// The registry populates the parent account of the source, and a refusal gives
/// its reason.
#[test]
#[ignore = "needs dbus-run-session and evolution-source-registry"]
fn the_registry_is_asked_for_the_parent_account() {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("session-news");
    let sources = root.join("config/evolution/sources");
    std::fs::create_dir_all(&sources).expect("create the sources directory");
    for (uid, group) in [
        ("account", "[Collection]\nBackendName=none\n"),
        ("plain", ""),
    ] {
        std::fs::write(
            sources.join(format!("{uid}.source")),
            format!("[Data Source]\nDisplayName={uid}\nEnabled=true\nParent=\n\n{group}"),
        )
        .expect("write a source");
    }
    let output = Command::new("dbus-run-session")
        .arg("--")
        .arg(std::env::current_exe().expect("this test binary"))
        .args(["--exact", "on_a_private_bus", "--ignored", "--nocapture"])
        .env(PRIVATE_BUS, "1")
        .env("LC_ALL", "C.UTF-8")
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .output()
        .expect("run dbus-run-session");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
