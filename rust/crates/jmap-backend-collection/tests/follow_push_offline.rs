// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The push subscription of the collection backend follows its online state.

use std::ffi::CString;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eds_sys::{
    E_SOURCE_EXTENSION_COLLECTION, ECollectionBackend, ESource, ESourceCollection,
    ESourceRegistryServer, e_backend_set_online, e_server_side_source_new,
    e_source_collection_set_calendar_enabled, e_source_collection_set_contacts_enabled,
    e_source_get_extension, e_source_registry_server_new, g_file_new_for_path,
};
use glib_sys::{GError, GFALSE, GTRUE, gchar};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_ref, g_type_class_unref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_collection::follow_push::{
    Fire, MAX_DELAY, Watch, follow, follow_of, unfollow, watch_of,
};
use jmap_backend_core::subclass::register_static;
use jmap_client::{Client, Credentials, WebSocketTransportConfig};
use jmap_collection_sync::{CollectionLayout, Fanout, Parts, ServiceAccount};
use jmap_mock::MockServer;

const LIMIT: Duration = Duration::from_secs(10);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One cache directory for the process, set before the first use of EDS.
fn scratch() -> &'static PathBuf {
    static SCRATCH: OnceLock<PathBuf> = OnceLock::new();
    SCRATCH.get_or_init(|| {
        let dir =
            std::env::temp_dir().join(format!("jmap-follow-push-offline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the scratch directory");
        // SAFETY: each test comes here before it calls EDS or GLib, and the
        // `OnceLock` holds the other tests back.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &dir) };
        dir
    })
}

/// The client and the watch of a fan-out with `credentials`.
fn login(server: &MockServer, credentials: &Credentials) -> (Client, Watch) {
    let account = ServiceAccount {
        id: server.account_id(),
        name: "user@example.com".to_owned(),
        read_only: false,
    };
    let fanout = Fanout {
        parts: Parts::ALL,
        layout: CollectionLayout {
            mail: None,
            contacts: Some(account.clone()),
            calendars: Some(account),
        },
        address_books: Vec::new(),
        calendars: Vec::new(),
        shared: Vec::new(),
    };
    let config = WebSocketTransportConfig {
        initial_backoff: Duration::from_millis(30),
        max_backoff: Duration::from_millis(120),
        ..WebSocketTransportConfig::default()
    };
    let client = Client::builder()
        .use_websocket(true)
        .websocket_config(config)
        .connect(server.origin(), credentials.clone())
        .expect("connect");
    let watch = watch_of(&fanout, credentials).expect("a watch");
    (client, watch)
}

/// A real collection backend after its first populate, online.
struct Backend {
    registry: *mut ESourceRegistryServer,
    source: *mut ESource,
    backend: *mut ECollectionBackend,
}

impl Backend {
    fn new() -> Self {
        static NUMBER: AtomicUsize = AtomicUsize::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let path = scratch().join(format!("account-{number}.source"));
        let path = CString::new(path.into_os_string().into_encoded_bytes()).expect("no NUL");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a new registry server that is not on the bus, a source of
        // it, and a backend with its two construct-only properties.
        let new = unsafe {
            let registry = e_source_registry_server_new().cast::<ESourceRegistryServer>();
            let file = g_file_new_for_path(path.as_ptr());
            let source: *mut ESource = e_server_side_source_new(registry, file, &mut error);
            g_object_unref(file.cast());
            assert!(error.is_null() && !source.is_null(), "create the source");
            let backend = g_object_new(
                register_static::<JmapCollectionBackend>(),
                c"server".as_ptr(),
                registry,
                c"source".as_ptr(),
                source,
                ptr::null::<gchar>(),
            )
            .cast::<ECollectionBackend>();
            assert!(!backend.is_null(), "create the backend");
            Self {
                registry,
                source,
                backend,
            }
        };
        new.set_online(true);
        new.populate();
        new
    }

    fn set_online(&self, online: bool) {
        // SAFETY: a live backend.
        unsafe { e_backend_set_online(self.backend.cast(), if online { GTRUE } else { GFALSE }) };
    }

    fn populate(&self) {
        // SAFETY: a live backend and the vfunc of its own class.
        unsafe {
            let class = g_type_class_ref(register_static::<JmapCollectionBackend>())
                .cast::<JmapCollectionBackendClass>();
            let populate = (*class).parent_class.populate.expect("a populate vfunc");
            populate(self.backend);
            g_type_class_unref(class.cast());
        }
    }

    fn turn_contacts_and_calendars_off(&self) {
        // SAFETY: a live source, which owns its extension.
        unsafe {
            let collection =
                e_source_get_extension(self.source, E_SOURCE_EXTENSION_COLLECTION.as_ptr())
                    .cast::<ESourceCollection>();
            e_source_collection_set_contacts_enabled(collection, GFALSE);
            e_source_collection_set_calendar_enabled(collection, GFALSE);
        }
    }

    /// Follows as a fan-out with `credentials` does.
    fn follow(&self, server: &MockServer, credentials: &Credentials) {
        let (client, watch) = login(server, credentials);
        // SAFETY: a live backend after its first populate.
        unsafe { follow(self.backend.cast(), client, watch) };
    }

    /// Waits for the push action, and ends its burst.
    fn wait_for_fan_out(&self) {
        // SAFETY: a live backend, for the whole call.
        let follow = unsafe { follow_of(self.backend.cast()) }.expect("a follower");
        wait_until("a push gives a fan-out", || {
            follow.fire(Instant::now() + MAX_DELAY) == Fire::Repopulate
        });
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        // SAFETY: the three references of `new`.
        unsafe {
            g_object_unref(self.backend.cast());
            g_object_unref(self.source.cast());
            g_object_unref(self.registry.cast());
        }
    }
}

fn wait_for_no_push(server: &MockServer) {
    wait_until("the push socket closes", || {
        server.active_websocket_connections() == 0
    });
    let attempts = server.websocket_upgrade_attempts();
    // Longer than the longest reconnect pause of the test.
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(server.websocket_upgrade_attempts(), attempts, "a reconnect");
    assert_eq!(server.active_websocket_connections(), 0);
}

fn wait_for_push(server: &MockServer) {
    wait_until("push subscribes", || {
        server.websocket_push_subscribers() == 1
    });
    assert_eq!(server.active_websocket_connections(), 1);
}

#[test]
fn the_push_stops_while_offline_and_starts_again_with_a_fan_out() {
    scratch();
    let server = MockServer::builder().with_websocket().start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    wait_for_push(&server);
    backend.wait_for_fan_out();

    for _ in 0..2 {
        backend.set_online(false);
        wait_for_no_push(&server);
        backend.set_online(true);
        wait_for_push(&server);
        // The changes of the offline time gave no push.
        backend.wait_for_fan_out();
    }
}

#[test]
fn an_event_source_push_starts_again_after_the_offline_time() {
    scratch();
    let server = MockServer::builder().start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    server.wait_for_event_source_subscriber(LIMIT);
    backend.wait_for_fan_out();

    backend.set_online(false);
    std::thread::sleep(Duration::from_millis(400));
    backend.set_online(true);
    backend.wait_for_fan_out();
}

#[test]
fn a_login_that_ends_while_offline_subscribes_when_online() {
    scratch();
    let server = MockServer::builder().with_websocket().start();
    let backend = Backend::new();
    backend.set_online(false);
    backend.follow(&server, &Credentials::none());
    wait_for_no_push(&server);

    backend.set_online(true);
    wait_for_push(&server);
}

#[test]
fn a_quick_change_to_offline_and_back_keeps_one_push() {
    scratch();
    let server = MockServer::builder().with_websocket().start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    wait_for_push(&server);
    for _ in 0..5 {
        backend.set_online(false);
        backend.set_online(true);
    }
    // The threads of the changes end, then one subscription stays.
    std::thread::sleep(Duration::from_millis(400));
    wait_for_push(&server);
}

#[test]
fn a_populate_with_contacts_and_calendars_off_stops_the_push() {
    scratch();
    let server = MockServer::builder().with_websocket().start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    wait_for_push(&server);

    backend.turn_contacts_and_calendars_off();
    backend.populate();
    wait_for_no_push(&server);
    backend.set_online(false);
    backend.set_online(true);
    wait_for_no_push(&server);
}

/// A listener that answers no new connection, as a server behind a lost network.
struct Unreachable {
    listener: TcpListener,
    _queue: Vec<TcpStream>,
}

impl Unreachable {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("an address");
        // Nobody accepts, so the kernel drops each connect after the queue is full.
        let mut queue = Vec::new();
        while let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_millis(100)) {
            queue.push(stream);
            assert!(queue.len() < 10_000, "the queue of the listener has no end");
        }
        Self {
            listener,
            _queue: queue,
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.listener.local_addr().expect("an address"))
    }
}

/// The stop of a push that connects waits about 1 s. A populate on the main
/// thread must not wait for that stop.
#[test]
fn turning_the_parts_off_does_not_wait_for_a_push_that_stops() {
    scratch();
    let unreachable = Unreachable::new();
    let server = MockServer::builder()
        .advertise_origin(unreachable.origin())
        .start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    // The push connects now, and gets no answer.
    std::thread::sleep(Duration::from_millis(300));

    backend.set_online(false);
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    // SAFETY: a live backend after its first populate.
    unsafe { unfollow(backend.backend.cast()) };
    let took = start.elapsed();
    assert!(took < Duration::from_millis(300), "waited for {took:?}");
}

/// The stop runs on its own thread, so it can come after the next login.
#[test]
fn a_login_directly_after_the_parts_were_off_keeps_its_push() {
    scratch();
    let server = MockServer::builder().with_websocket().start();
    let backend = Backend::new();
    backend.follow(&server, &Credentials::none());
    wait_for_push(&server);

    let (client, watch) = login(&server, &Credentials::bearer("a new login"));
    // SAFETY: a live backend after its first populate.
    unsafe {
        unfollow(backend.backend.cast());
        follow(backend.backend.cast(), client, watch);
    }
    std::thread::sleep(Duration::from_millis(400));
    wait_for_push(&server);

    // SAFETY: as above.
    unsafe { unfollow(backend.backend.cast()) };
    wait_for_no_push(&server);
}
