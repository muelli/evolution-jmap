// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A store that Evolution disconnected opens its folders again.
//!
//! The account editor of Evolution disconnects the store after each save
//! (`mail_shell_backend_changes_committed_cb`, 3.52). The session stays
//! online, and Evolution does not connect the store again. Camel connects
//! again before a folder listing and before each folder operation, but not
//! before `camel_store_get_folder_sync`. Thus the store must connect itself
//! when it opens a folder.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::time::Duration;

use common::Account;
use common::race::StorePtr;
use common::signals::Context;
use eds_sys::{
    CAMEL_NETWORK_SECURITY_METHOD_NONE, CAMEL_SERVICE_CONNECTED, CAMEL_SERVICE_CONNECTING,
    CAMEL_SERVICE_DISCONNECTING, CAMEL_STORE_SETUP_DRAFTS_FOLDER, CAMEL_STORE_SETUP_SENT_FOLDER,
    CamelFolder, CamelNetworkSettings, CamelOfflineStore, CamelService, CamelStore,
    camel_folder_refresh_info_sync, camel_network_settings_set_host,
    camel_network_settings_set_port, camel_network_settings_set_security_method,
    camel_offline_store_set_online_sync, camel_service_connect_sync, camel_service_disconnect,
    camel_service_disconnect_sync, camel_service_get_connection_status, camel_service_ref_session,
    camel_service_ref_settings, camel_session_set_online, camel_store_get_folder_sync,
    camel_store_get_inbox_folder_sync, camel_store_initial_setup_sync,
};
use gio_sys::{g_cancellable_cancel, g_cancellable_new};
use glib_sys::{
    G_PRIORITY_DEFAULT, GError, GFALSE, GHashTable, GTRUE, g_error_free, g_hash_table_destroy,
    g_hash_table_lookup,
};
use gobject_sys::{GObject, g_object_unref};
use jmap_backend_core::source::ConnectTarget;
use jmap_client::Credentials;
use jmap_client::transport::{CancelFlag, CancelScope};
use jmap_mail::connect::StoreError;
use jmap_mail::push::{Work, refresh_open_folders};
use jmap_mail::server::ServerConfig;
use jmap_mail::service::authenticate;
use jmap_mail::store::JmapStore;
use jmap_mock::MockServer;
use jmap_proto::mail::role;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Instant;

/// Points `service`'s settings at `127.0.0.1:port` with no security, and
/// takes its session online. The default session authenticates with no
/// password, and the mock asks for none.
fn set_host_port(service: *mut CamelService, port: u16) {
    // SAFETY: a live service. The setters copy the host string. Each
    // reference this takes, it releases.
    unsafe {
        let settings = camel_service_ref_settings(service);
        let network = settings.cast::<CamelNetworkSettings>();
        let host = CString::new("127.0.0.1").unwrap();
        camel_network_settings_set_host(network, host.as_ptr());
        camel_network_settings_set_port(network, port);
        camel_network_settings_set_security_method(network, CAMEL_NETWORK_SECURITY_METHOD_NONE);
        g_object_unref(settings.cast());

        let session = camel_service_ref_session(service);
        camel_session_set_online(session, GTRUE);
        g_object_unref(session.cast());
    }
}

/// A mock with an inbox, and an online account that has connected to it
/// through Camel and then disconnected, as after a save in the account editor.
fn disconnected_account() -> (MockServer, Account) {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Inbox", Some(role::INBOX));
    let port = server.origin().rsplit(':').next().unwrap().parse().unwrap();

    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    set_host_port(service, port);
    // SAFETY: a live store.
    unsafe {
        let mut error: *mut GError = ptr::null_mut();
        let connected = camel_service_connect_sync(service, ptr::null_mut(), &mut error);
        assert_eq!(connected, GTRUE, "connect: {}", message(error));
        let disconnected =
            camel_service_disconnect_sync(service, GTRUE, ptr::null_mut(), &mut error);
        assert_eq!(disconnected, GTRUE, "disconnect: {}", message(error));
    }
    assert!(!account.jmap().is_connected());
    (server, account)
}

/// The message of `error`, or an empty string. Frees the error.
fn message(error: *mut GError) -> String {
    if error.is_null() {
        return String::new();
    }
    // SAFETY: an owned, live GError with a NUL-terminated message.
    unsafe {
        let text = CStr::from_ptr((*error).message)
            .to_string_lossy()
            .into_owned();
        g_error_free(error);
        text
    }
}

/// Fails with the error unless `folder` is a folder. Releases the folder.
fn expect_folder(folder: *mut CamelFolder, error: *mut GError) {
    assert!(!folder.is_null(), "no folder: {}", message(error));
    // SAFETY: a transfer-full reference from Camel.
    unsafe { g_object_unref(folder.cast()) };
}

#[test]
fn a_folder_opens_after_a_disconnect() {
    let (_server, account) = disconnected_account();

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store and a NUL-terminated path.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            c"Inbox".as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        )
    };

    expect_folder(folder, error);
    assert!(account.jmap().is_connected());
}

#[test]
fn the_inbox_opens_by_purpose_after_a_disconnect() {
    let (_server, account) = disconnected_account();

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store.
    let folder =
        unsafe { camel_store_get_inbox_folder_sync(account.store, ptr::null_mut(), &mut error) };

    expect_folder(folder, error);
    assert!(account.jmap().is_connected());
}

#[test]
fn a_store_that_cannot_connect_opens_no_folder_and_says_why() {
    // Online, but the account names no server.
    let account = Account::open();

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store and a NUL-terminated path.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            c"Inbox".as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        )
    };

    assert!(folder.is_null(), "a store with no server opened a folder");
    assert!(!message(error).is_empty(), "no reason given");
    assert!(!account.jmap().is_connected());
}

/// ROADMAP item 176(a): a process that starts online (no Work Offline, no
/// GNetworkMonitor change) but whose server does not answer must still open
/// a folder from the last listing it cached, the same as a store that never
/// tries to reconnect at all. A GUI scenario
/// (`ci/gui-scenario/scenarios/no-network-at-startup.py`) found this the
/// hard way: a fresh Evolution process against a dead server hung in an
/// endless reconnect-and-fail loop instead of ever showing the cached
/// folder tree, because `reconnect_if_dropped` treated a failed connect
/// attempt as fatal rather than falling through to
/// `JmapStore::folders`'s disk cache like the already-offline branch does.
#[test]
fn a_store_that_cannot_reconnect_serves_its_cached_folder_tree() {
    // Pushed before the account opens: `camel_session_ref_main_context`
    // captures the thread-default context at construction, and
    // `camel_folder_changed`'s save of the folder summary (below) queues
    // onto that captured context, not onto whatever is thread-default later.
    let context = Context::push();

    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Inbox", Some(role::INBOX));
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();

    // Connect once, open the inbox (which lists the account and writes the
    // 176(b) on-disk folder-tree cache), then disconnect, as a save in the
    // account editor does.
    let first = Account::open().keep_directory();
    let service = first.store.cast::<CamelService>();
    set_host_port(service, port);
    unsafe {
        let mut error: *mut GError = ptr::null_mut();
        let connected = camel_service_connect_sync(service, ptr::null_mut(), &mut error);
        assert_eq!(connected, GTRUE, "connect: {}", message(error));
        let folder = camel_store_get_folder_sync(
            first.store,
            c"Inbox".as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        );
        expect_folder(folder, error);
        // Flushes `camel_folder_changed`'s deferred idle, whose default
        // handler saves the folder summary (`CamelFolderSummary`'s own
        // state, separate from the 176(b) folder-tree cache above) to the
        // disk database at `first`'s cache directory. A real, continuously
        // running Evolution process does this on its own; this synchronous
        // test has no main loop, so without this pump the summary never
        // reaches disk and `restarted` below sees an empty one, the same
        // gap `jmap-functional`'s restart-offline tests hit and drained for.
        context.pump();
        let disconnected =
            camel_service_disconnect_sync(service, GTRUE, ptr::null_mut(), &mut error);
        assert_eq!(disconnected, GTRUE, "disconnect: {}", message(error));
    }
    let directory = first.directory();
    drop(first);
    // Nothing listens on `port` any more: every later connect attempt fails.
    drop(server);

    // A fresh store at the same directory, online by default, pointed at
    // the now-dead server: what a restarted process sees with no network.
    let restarted = Account::open_at(directory);
    set_host_port(restarted.store.cast::<CamelService>(), port);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store and a NUL-terminated path.
    let folder = unsafe {
        camel_store_get_folder_sync(
            restarted.store,
            c"Inbox".as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        )
    };

    expect_folder(folder, error);
    assert!(
        !restarted.jmap().is_connected(),
        "a dead server must not look connected"
    );
}

/// Security audit item 167(a), row S7-3: the 176(b) folder-tree cache file
/// and its directory must not be world- or group-readable, matching
/// Camel's own `camel_data_cache` directories (0700) and files (0600).
///
/// On a real account, `CamelStore`'s own `GInitable::init` already makes the
/// directory at 0700 (`store_initable_init`, `S_IRWXU`) before this test's
/// `user-data-dir` and `user-cache-dir` properties, equal in this harness,
/// ever let `persist_folders_to_disk` see an empty directory. Loosening the
/// permissions here first, the way a directory inherited from an older
/// release or a stray `umask` could arrive, proves `persist_folders_to_disk`
/// restores 0700 on its own rather than relying on that earlier call.
#[test]
fn the_folder_tree_cache_is_not_readable_by_other_users() {
    use std::os::unix::fs::PermissionsExt;

    let server = MockServer::builder().start();
    let account = Account::open();
    account.connect(common::sync_against(&server));

    let cache_dir = std::path::PathBuf::from(account.cache_dir());
    std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o775))
        .expect("the cache directory exists and is writable");

    account.jmap().folders(0).expect("the initial listing");

    let dir_mode = std::fs::metadata(&cache_dir)
        .expect("the cache directory exists")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        dir_mode, 0o700,
        "the cache directory must not be group- or world-accessible"
    );

    let cache_file = cache_dir.join("folder-tree.json");
    let file_mode = std::fs::metadata(&cache_file)
        .expect("the folder-tree cache file exists")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        file_mode, 0o600,
        "the folder-tree cache file must not be group- or world-readable"
    );
}

/// Two listings of one account can write the folder-tree cache at the same
/// time, for example a pushed folder change and a refresh from a window. A
/// write must use a temporary file of its own. A shared name lets one write
/// truncate or rename the file of the other.
#[test]
fn a_folder_tree_write_leaves_the_temporary_file_of_another_write() {
    let server = MockServer::builder().start();
    let account = Account::open();
    account.connect(common::sync_against(&server));

    let cache_dir = std::path::PathBuf::from(account.cache_dir());
    std::fs::create_dir_all(&cache_dir).expect("the cache directory can be made");
    let other = cache_dir.join("folder-tree.json.tmp");
    std::fs::write(&other, "the half-written tree of another write")
        .expect("the test can write in the cache directory");

    account.jmap().folders(0).expect("the initial listing");

    assert_eq!(
        std::fs::read_to_string(&other).ok().as_deref(),
        Some("the half-written tree of another write"),
        "the write took the temporary file of another write"
    );
    let written = std::fs::read_to_string(cache_dir.join("folder-tree.json"))
        .expect("the folder-tree cache file exists");
    assert!(
        written.starts_with('{'),
        "the cache file holds the tree: {written}"
    );
}

/// ROADMAP item 176(b): a `GNetworkMonitor` change (cable back) must
/// reconnect the store and restart push, with no process restart. Evolution
/// drives this at the Camel level with `camel_offline_store_set_online_sync`:
/// a network-changed handler takes every service offline when the network
/// goes away, and online again when it returns, through the same calls this
/// test makes by hand.
#[test]
fn going_back_online_restarts_the_store_and_its_push_subscription() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Inbox", Some(role::INBOX));
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();

    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    let offline_store = account.store.cast::<CamelOfflineStore>();
    set_host_port(service, port);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live service.
    unsafe {
        let connected = camel_service_connect_sync(service, ptr::null_mut(), &mut error);
        assert_eq!(connected, GTRUE, "connect: {}", message(error));
    }
    server.wait_for_event_source_subscriber(Duration::from_secs(2));
    assert!(
        account.jmap().is_pushing(),
        "a connected store must subscribe to push"
    );

    // The cable is pulled: the network monitor reports no network, and
    // Evolution takes every service offline.
    // SAFETY: a live offline store.
    let offline = unsafe {
        camel_offline_store_set_online_sync(offline_store, GFALSE, ptr::null_mut(), &mut error)
    };
    assert_eq!(offline, GTRUE, "go offline: {}", message(error));
    assert!(
        !account.jmap().is_pushing(),
        "an offline store must not keep listening for push"
    );

    // The cable is back: the network monitor reports a network again, and
    // Evolution takes the service online, with no restart of the process.
    // SAFETY: a live offline store.
    let online = unsafe {
        camel_offline_store_set_online_sync(offline_store, GTRUE, ptr::null_mut(), &mut error)
    };
    assert_eq!(online, GTRUE, "go online: {}", message(error));
    assert!(
        account.jmap().is_connected(),
        "going online must reconnect the store"
    );
    assert!(
        account.jmap().is_pushing(),
        "going online must restart the push subscription"
    );
}

/// Sets the flag at `data` when the disconnect of the test ends.
unsafe extern "C" fn disconnect_done(
    _source: *mut GObject,
    _result: *mut gio_sys::GAsyncResult,
    data: glib_sys::gpointer,
) {
    // SAFETY: `data` is the `AtomicBool` of the test, which outlives the wait.
    unsafe { (*data.cast::<AtomicBool>()).store(true, Ordering::SeqCst) };
}

/// Evolution can connect a store while a disconnect still runs, for example
/// a folder refresh just after a save in the account editor. Camel then
/// cancels the disconnect and runs the connect at the same time. The old
/// disconnect must not take the connection that Camel now calls connected.
#[test]
fn a_connect_during_a_disconnect_keeps_the_connection_that_camel_reports() {
    let context = Context::push();
    let server = MockServer::builder().start();
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    set_host_port(service, port);

    for round in 0..5 {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live service.
        let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
        assert_eq!(connected, GTRUE, "connect: {}", message(error));
        server.wait_for_event_source_subscriber(Duration::from_secs(2));

        let done = AtomicBool::new(false);
        // SAFETY: a live service; `done` outlives the wait below.
        unsafe {
            camel_service_disconnect(
                service,
                GTRUE,
                G_PRIORITY_DEFAULT,
                ptr::null_mut(),
                Some(disconnect_done),
                ptr::from_ref(&done).cast_mut().cast(),
            );
        }
        // SAFETY: a live service.
        let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
        assert_eq!(
            connected,
            GTRUE,
            "connect during disconnect: {}",
            message(error)
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        while !done.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the disconnect did not end");
            context.pump();
            std::thread::sleep(Duration::from_millis(5));
        }

        // SAFETY: a live service.
        let status = unsafe { camel_service_get_connection_status(service) };
        assert_eq!(status, CAMEL_SERVICE_CONNECTED, "round {round}");
        assert!(
            account.jmap().is_connected(),
            "round {round}: Camel says connected, but the store has no connection"
        );
        assert!(
            account.jmap().is_pushing(),
            "round {round}: the connected store does not listen for push"
        );
    }
}

/// Work Offline can cancel a connect after its network part. Camel then starts
/// the disconnect at once, and the connect waits for that disconnect to end.
/// The cancelled connect must not install its connection and push after it.
#[test]
fn a_connect_that_camel_cancelled_during_a_disconnect_installs_nothing() {
    let server = MockServer::builder().start();
    let account = Account::open();
    let config = ServerConfig {
        target: ConnectTarget::Origin(server.origin().to_owned()),
        user: None,
        rebase_urls: false,
    };
    let flag = CancelFlag::new();

    let outcome = std::thread::scope(|scope| {
        let connect = std::sync::OnceLock::new();
        // The disconnect holds the transition lock of the store while this
        // closure runs. The connect opens its session and then waits for it.
        account.jmap().drop_connection_unless(&|| {
            connect.get_or_init(|| {
                // SAFETY: the scope joins the connect thread before `account` drops.
                let store = unsafe { StorePtr::new(account.jmap()) };
                let (flag, config) = (&flag, &config);
                let handle = scope.spawn(move || {
                    let _scope = CancelScope::install(flag);
                    authenticate(store.borrow(), config, Credentials::none())
                });
                std::thread::sleep(Duration::from_secs(1));
                // Camel cancels the connect when the disconnect starts.
                flag.cancel();
                handle
            });
            false
        });
        connect
            .into_inner()
            .expect("the disconnect asked once")
            .join()
            .expect("the connect thread panicked")
    });

    assert!(
        matches!(
            outcome,
            Err(StoreError::Client(jmap_client::Error::Cancelled))
        ),
        "the cancelled connect answered {outcome:?}"
    );
    assert!(
        !account.jmap().is_connected(),
        "the store keeps the connection of a cancelled connect"
    );
    assert!(
        !account.jmap().is_pushing(),
        "the store listens for push after the disconnect"
    );
}

/// A folder listing with no connection reads the folder tree from the disk
/// cache. A connect can install its connection during that read. The disk
/// tree must then not become the listing of the new connection: the new
/// connection can be a different server, and the disk tree has no request
/// over it behind it.
#[test]
fn a_disk_tree_read_during_a_connect_is_not_the_listing_of_the_connection() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Inbox", Some(role::INBOX));

    let account = Account::open();
    account.connect(common::sync_against(&server));
    account.jmap().folders(0).expect("the first listing");
    let cache_file = std::path::PathBuf::from(account.cache_dir()).join("folder-tree.json");
    let cached = std::fs::read_to_string(&cache_file).expect("the listing wrote the cache file");
    assert!(account.jmap().drop_connection(), "the store was connected");

    // The server gets a folder that the disk tree does not have.
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Fresh", None);

    // A named pipe holds the disk read open until the test writes the tree.
    std::fs::remove_file(&cache_file).expect("the cache file can be removed");
    let status = std::process::Command::new("mkfifo")
        .arg(&cache_file)
        .status()
        .expect("mkfifo runs");
    assert!(status.success(), "mkfifo made the pipe");

    // SAFETY: the test joins the thread below before `account` drops.
    let store = unsafe { StorePtr::new(account.jmap()) };
    let listing = std::thread::spawn(move || store.borrow().folders(0).map(|_| ()));

    // The open of the write end returns when the listing opened the read end.
    let (opened, writer) = std::sync::mpsc::channel();
    let pipe = cache_file.clone();
    std::thread::spawn(move || {
        let _ = opened.send(std::fs::OpenOptions::new().write(true).open(pipe));
    });
    let mut writer = writer
        .recv_timeout(Duration::from_secs(10))
        .expect("the listing must read the disk cache")
        .expect("the write end of the pipe opens");

    account.connect(common::sync_against(&server));
    std::io::Write::write_all(&mut writer, cached.as_bytes()).expect("the tree is written");
    drop(writer);
    let _ = listing.join().expect("the listing thread ends");

    let tree = account
        .jmap()
        .folders(0)
        .expect("a listing on the new connection");
    let paths: Vec<&str> = tree.iter().map(|folder| folder.path.as_str()).collect();
    assert!(
        paths.contains(&"Fresh"),
        "the listing of the new connection is the disk tree: {paths:?}"
    );
}

/// A mock with Sent and Drafts, and an account that points at `port`.
fn account_with_sent_and_drafts(server: &MockServer, port: u16) -> Account {
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Sent", Some(role::SENT));
        account.seed_mailbox("Drafts", Some(role::DRAFTS));
    }
    let account = Account::open();
    set_host_port(account.store.cast::<CamelService>(), port);
    account
}

/// Runs `camel_store_initial_setup_sync` on `store`. Returns the saved Sent
/// and Drafts paths, or the error message.
fn initial_setup(store: *mut CamelStore) -> Result<(Option<String>, Option<String>), String> {
    let mut save: *mut GHashTable = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store; both out-parameters are writable and NULL. A
    // value of the table is a NUL-terminated string that the table owns.
    unsafe {
        if camel_store_initial_setup_sync(store, &mut save, ptr::null_mut(), &mut error) == GFALSE {
            return Err(message(error));
        }
        let get = |key: &CStr| {
            if save.is_null() {
                return None;
            }
            let value = g_hash_table_lookup(save, key.as_ptr().cast());
            (!value.is_null()).then(|| CStr::from_ptr(value.cast()).to_string_lossy().into_owned())
        };
        let paths = (
            get(CAMEL_STORE_SETUP_SENT_FOLDER),
            get(CAMEL_STORE_SETUP_DRAFTS_FOLDER),
        );
        if !save.is_null() {
            g_hash_table_destroy(save);
        }
        Ok(paths)
    }
}

/// Evolution runs the initial setup of a new account when the store is
/// online, also if no connection is made yet. The setup must connect, or
/// the account keeps the local Sent and Drafts folders.
#[test]
fn initial_setup_connects_an_online_store_that_has_no_connection() {
    let server = MockServer::builder().start();
    let port = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let account = account_with_sent_and_drafts(&server, port);
    assert!(!account.jmap().is_connected());

    let paths = initial_setup(account.store);

    assert_eq!(
        paths,
        Ok((Some("Sent".to_owned()), Some("Drafts".to_owned())))
    );
    assert!(account.jmap().is_connected());
}

/// A TCP proxy to `target` that holds each connection until `open` is set.
/// Sends one message on `accepted` for each connection it accepts.
fn gated_proxy(target: u16, open: Arc<AtomicBool>, accepted: mpsc::Sender<()>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { return };
            let _ = accepted.send(());
            let open = Arc::clone(&open);
            std::thread::spawn(move || {
                while !open.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                let Ok(upstream) = TcpStream::connect(("127.0.0.1", target)) else {
                    return;
                };
                let (mut client_in, mut upstream_out) =
                    (client.try_clone().unwrap(), upstream.try_clone().unwrap());
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut client_in, &mut upstream_out);
                    let _ = upstream_out.shutdown(std::net::Shutdown::Write);
                });
                let (mut upstream_in, mut client_out) = (upstream, client);
                let _ = std::io::copy(&mut upstream_in, &mut client_out);
                let _ = client_out.shutdown(std::net::Shutdown::Write);
            });
        }
    });
    port
}

/// A store pointer that a connect thread can take.
struct SendStore(*mut CamelStore);

// SAFETY: Camel services are thread-safe, and the test joins the thread
// before it drops the store.
unsafe impl Send for SendStore {}

/// `camel_offline_store_set_online_sync` returns while the connection is
/// still being made, and then Evolution runs the initial setup. The setup
/// must wait for that connection, not fail at once.
#[test]
fn initial_setup_waits_for_the_connection_that_is_being_made() {
    let server = MockServer::builder().start();
    let target = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let open = Arc::new(AtomicBool::new(false));
    let (accepted_tx, accepted) = mpsc::channel();
    let port = gated_proxy(target, Arc::clone(&open), accepted_tx);
    let account = account_with_sent_and_drafts(&server, port);

    let store = SendStore(account.store);
    let connect = std::thread::spawn(move || {
        let store = store;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the store stays alive until this thread is joined.
        let connected =
            unsafe { camel_service_connect_sync(store.0.cast(), ptr::null_mut(), &mut error) };
        (connected, message(error))
    });
    accepted
        .recv_timeout(Duration::from_secs(10))
        .expect("the connect reached the proxy");
    // SAFETY: a live service.
    let status = unsafe { camel_service_get_connection_status(account.store.cast()) };
    assert_eq!(status, CAMEL_SERVICE_CONNECTING);

    let opener = {
        let open = Arc::clone(&open);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            open.store(true, Ordering::SeqCst);
        })
    };
    let paths = initial_setup(account.store);
    opener.join().unwrap();
    let (connected, connect_error) = connect.join().unwrap();

    assert_eq!(connected, GTRUE, "connect: {connect_error}");
    assert_eq!(
        paths,
        Ok((Some("Sent".to_owned()), Some("Drafts".to_owned())))
    );
}

/// The connection that is being made fails, as after a cancelled password
/// question. The initial setup must wait until that attempt ends and then
/// return with an error.
#[test]
fn initial_setup_returns_when_the_connection_that_is_being_made_fails() {
    let server = MockServer::builder().start();
    let dead = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);
    let open = Arc::new(AtomicBool::new(false));
    let (accepted_tx, accepted) = mpsc::channel();
    let port = gated_proxy(dead_port, Arc::clone(&open), accepted_tx);
    let account = account_with_sent_and_drafts(&server, port);

    let store = SendStore(account.store);
    let connect = std::thread::spawn(move || {
        let store = store;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the store stays alive until this thread is joined.
        unsafe { camel_service_connect_sync(store.0.cast(), ptr::null_mut(), &mut error) };
        message(error);
    });
    accepted
        .recv_timeout(Duration::from_secs(10))
        .expect("the connect reached the proxy");
    // SAFETY: a live service.
    let status = unsafe { camel_service_get_connection_status(account.store.cast()) };
    assert_eq!(status, CAMEL_SERVICE_CONNECTING);

    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let setup_store = SendStore(account.store);
    let setup = std::thread::spawn(move || {
        let store = setup_store;
        let _ = started_tx.send(());
        let _ = done_tx.send(initial_setup(store.0));
    });
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the setup thread started");

    // Keep the proxy closed while verifying that initial setup waits for the
    // in-progress connection instead of failing immediately.
    let early_result = match done_rx.recv_timeout(Duration::from_millis(300)) {
        Ok(result) => Some(result),
        Err(mpsc::RecvTimeoutError::Timeout) => None,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            open.store(true, Ordering::SeqCst);
            let _ = setup.join();
            let _ = connect.join();
            panic!("the setup thread ended without sending a result");
        }
    };

    let released = Instant::now();
    open.store(true, Ordering::SeqCst);
    let paths = match &early_result {
        Some(result) => result.clone(),
        None => done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("initial setup returned after the connection failed"),
    };
    let after_release = released.elapsed();
    setup.join().unwrap();
    connect.join().unwrap();

    assert!(
        early_result.is_none(),
        "initial setup returned before the in-progress connection ended: {early_result:?}"
    );
    assert!(paths.is_err(), "a failed connection set up {paths:?}");
    assert!(after_release < Duration::from_secs(30));
    assert!(!account.jmap().is_connected());
}

/// A disconnect can come while a pushed refresh reads the first of two
/// folders. Camel connects a disconnected store before it refreshes a folder,
/// so the pass must not go on to the second folder.
#[test]
fn a_disconnect_during_a_pushed_refresh_stays() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let own = state.account_mut(&account_id).unwrap();
        own.seed_mailbox("Archive", None);
        own.seed_mailbox("Inbox", Some(role::INBOX));
    }
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    set_host_port(service, port);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live service.
    let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
    assert_eq!(connected, GTRUE, "connect: {}", message(error));
    server.wait_for_event_source_subscriber(Duration::from_secs(5));
    let folders = [c"Inbox", c"Archive"].map(|path| {
        // SAFETY: a live store and a NUL-terminated path; then the live folder
        // that the call gave.
        unsafe {
            let folder = camel_store_get_folder_sync(
                account.store,
                path.as_ptr(),
                0,
                ptr::null_mut(),
                &mut error,
            );
            assert!(!folder.is_null(), "no folder: {}", message(error));
            let refreshed = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
            assert_eq!(refreshed, GTRUE, "refresh: {}", message(error));
            folder
        }
    });

    let hold = server.hold_next_method("Email/changes");
    account.jmap().request_folder_refresh(Work {
        refresh_messages: true,
        check_folder_list: false,
    });
    hold.wait_until_held(Duration::from_secs(10));
    // SAFETY: a live service.
    let disconnected =
        unsafe { camel_service_disconnect_sync(service, GTRUE, ptr::null_mut(), &mut error) };
    assert_eq!(disconnected, GTRUE, "disconnect: {}", message(error));
    hold.release();

    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        assert!(
            !account.jmap().is_connected(),
            "the pushed refresh connected the store again"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    for folder in folders {
        // SAFETY: the reference that the open gave.
        unsafe { g_object_unref(folder.cast()) };
    }
}

/// A disconnect takes some time, because it waits for the end of the push. In
/// that time the store still has its connection. A refresh of the second
/// folder would replace the disconnect with a new connect.
#[test]
fn a_disconnect_that_still_runs_during_a_pushed_refresh_stays() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let own = state.account_mut(&account_id).unwrap();
        own.seed_mailbox("Archive", None);
        own.seed_mailbox("Inbox", Some(role::INBOX));
    }
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    set_host_port(service, port);

    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live service.
    let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
    assert_eq!(connected, GTRUE, "connect: {}", message(error));
    server.wait_for_event_source_subscriber(Duration::from_secs(5));
    let folders = [c"Inbox", c"Archive"].map(|path| {
        // SAFETY: a live store and a NUL-terminated path; then the live folder
        // that the call gave.
        unsafe {
            let folder = camel_store_get_folder_sync(
                account.store,
                path.as_ptr(),
                0,
                ptr::null_mut(),
                &mut error,
            );
            assert!(!folder.is_null(), "no folder: {}", message(error));
            let refreshed = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
            assert_eq!(refreshed, GTRUE, "refresh: {}", message(error));
            folder
        }
    });

    let address = service as usize;
    let hold = server.hold_next_method("Email/changes");
    let pass = std::thread::spawn(move || {
        // SAFETY: the test holds the store until this thread ended.
        unsafe { refresh_open_folders(address as *mut CamelStore) };
    });
    hold.wait_until_held(Duration::from_secs(10));

    // The disconnect of Camel waits here, before it drops the connection.
    let (entered, at_check) = std::sync::mpsc::channel();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let blocker = std::thread::spawn(move || {
        // SAFETY: as above.
        let store = unsafe { JmapStore::borrow(address as *mut CamelStore) }.unwrap();
        store.drop_connection_unless(&|| {
            entered.send(()).unwrap();
            let _ = wait.recv();
            true
        });
    });
    at_check.recv().unwrap();
    let disconnect = std::thread::spawn(move || {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the test holds the service until this thread ended.
        let disconnected = unsafe {
            camel_service_disconnect_sync(
                address as *mut CamelService,
                GTRUE,
                ptr::null_mut(),
                &mut error,
            )
        };
        assert_eq!(disconnected, GTRUE, "disconnect: {}", message(error));
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: a live service.
    while unsafe { camel_service_get_connection_status(service) } == CAMEL_SERVICE_CONNECTED {
        assert!(Instant::now() < deadline, "the disconnect did not start");
        std::hint::spin_loop();
    }
    assert!(account.jmap().is_connected());
    hold.release();
    // Without the check, the pass replaces the disconnect in this time.
    std::thread::sleep(Duration::from_millis(300));
    drop(go_on);
    blocker.join().unwrap();
    disconnect
        .join()
        .expect("the pushed refresh must not replace the disconnect");
    pass.join().unwrap();
    assert!(!account.jmap().is_connected());
    for folder in folders {
        // SAFETY: the reference that the open gave.
        unsafe { g_object_unref(folder.cast()) };
    }
}

/// A cancel or a new connect ends a disconnect, and the store stays connected.
/// Until then, Camel marks the store as disconnecting. A push in that time must
/// still refresh the folders.
#[test]
fn a_push_during_a_disconnect_that_does_not_complete_refreshes_the_folders() {
    push_during_a_disconnect(false);
    push_during_a_disconnect(true);
}

fn push_during_a_disconnect(replaced: bool) {
    let context = Context::push();
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    server
        .state()
        .lock()
        .unwrap()
        .account_mut(&account_id)
        .unwrap()
        .seed_mailbox("Inbox", Some(role::INBOX));
    let port: u16 = server.origin().rsplit(':').next().unwrap().parse().unwrap();
    let account = Account::open();
    let service = account.store.cast::<CamelService>();
    set_host_port(service, port);
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live service.
    let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
    assert_eq!(connected, GTRUE, "connect: {}", message(error));
    server.wait_for_event_source_subscriber(Duration::from_secs(5));
    // SAFETY: a live store and a NUL-terminated path; then the live folder
    // that the call gave.
    let folder = unsafe {
        let folder = camel_store_get_folder_sync(
            account.store,
            c"Inbox".as_ptr(),
            0,
            ptr::null_mut(),
            &mut error,
        );
        assert!(!folder.is_null(), "no folder: {}", message(error));
        let refreshed = camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error);
        assert_eq!(refreshed, GTRUE, "refresh: {}", message(error));
        folder
    };

    // SAFETY: a live service, and a new cancellable that is released below.
    unsafe {
        let cancellable = g_cancellable_new();
        g_cancellable_cancel(cancellable);
        camel_service_disconnect(
            service,
            GTRUE,
            G_PRIORITY_DEFAULT,
            cancellable,
            None,
            ptr::null_mut(),
        );
        g_object_unref(cancellable.cast());
        assert_eq!(
            camel_service_get_connection_status(service),
            CAMEL_SERVICE_DISCONNECTING
        );
    }
    let hold = server.hold_next_method("Email/changes");
    account.jmap().request_folder_refresh(Work {
        refresh_messages: true,
        check_folder_list: false,
    });
    // The pass reads the status in this time.
    std::thread::sleep(Duration::from_millis(300));
    if replaced {
        // SAFETY: a live service.
        let connected = unsafe { camel_service_connect_sync(service, ptr::null_mut(), &mut error) };
        assert_eq!(connected, GTRUE, "connect: {}", message(error));
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: a live service.
    while unsafe { camel_service_get_connection_status(service) } != CAMEL_SERVICE_CONNECTED {
        assert!(Instant::now() < deadline, "the disconnect did not end");
        context.pump();
    }
    hold.wait_until_held(Duration::from_secs(10));
    hold.release();
    // SAFETY: the reference that the open gave.
    unsafe { g_object_unref(folder.cast()) };
}
