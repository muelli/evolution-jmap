// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for persisting `cal-email-address` on disk beside `ECalCache` across
//! offline restarts, scoped to the configured account and server.

use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

use eds_sys::{
    E_CACHE_IS_OFFLINE, E_SOURCE_CREDENTIAL_PASSWORD, E_SOURCE_EXTENSION_AUTHENTICATION,
    E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_RESOURCE, E_SOURCE_EXTENSION_SECURITY,
    ECalBackendSync, ECalCache, ECalMetaBackend, I_CAL_VEVENT_COMPONENT, e_cal_cache_new,
    e_cal_cache_put_component, e_cal_component_new_from_string, e_cal_meta_backend_set_cache,
    e_named_parameters_free, e_named_parameters_new, e_named_parameters_set,
    e_source_authentication_set_host, e_source_authentication_set_method,
    e_source_authentication_set_port, e_source_authentication_set_user, e_source_get_extension,
    e_source_resource_set_identity, e_source_security_set_secure,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_free, g_slist_free, g_slist_free_full,
    g_slist_prepend, gchar,
};
use gobject_sys::{g_object_new, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_cal::marshal::take_string;
use jmap_backend_cal::scheduling::CAL_EMAIL_ADDRESS_CACHE_FILE;
use jmap_backend_core::api_token::API_TOKEN_METHOD;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_backend_core::subclass::register_static;
use jmap_mock::MockServer;

static NEXT_DIR: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A real `JmapCalBackend` wired to an on-disk `ECalCache` at a caller-chosen
/// path so a test can drop the backend and reopen the same cache offline.
struct CachedBackend {
    raw: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    source: OwnedSource,
}

impl CachedBackend {
    fn open(
        db_path: &Path,
        origin: &str,
        user: Option<&str>,
        resource_id: Option<&str>,
        method: Option<&str>,
    ) -> Self {
        let (secure, rest) = if let Some(rest) = origin.strip_prefix("https://") {
            (GTRUE, rest)
        } else if let Some(rest) = origin.strip_prefix("http://") {
            (GFALSE, rest)
        } else {
            panic!("unexpected origin scheme: {origin}");
        };
        let rest = rest.trim_end_matches('/');
        let (host, port) = if let Some((h, p)) = rest.rsplit_once(':') {
            (h.to_owned(), p.parse::<u16>().expect("origin port"))
        } else {
            (rest.to_owned(), if secure != 0 { 443 } else { 80 })
        };

        let source = OwnedSource::new("jmap-cal-offline-free-busy");
        // SAFETY: live source; extensions are owned by the source and setters copy their inputs.
        unsafe {
            let _ = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_CALENDAR.as_ptr());
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            let host_c = CString::new(host).unwrap();
            e_source_authentication_set_host(auth.cast(), host_c.as_ptr());
            e_source_authentication_set_port(auth.cast(), port);
            if let Some(user) = user {
                let user_c = CString::new(user).unwrap();
                e_source_authentication_set_user(auth.cast(), user_c.as_ptr());
            }
            if let Some(method) = method {
                let method_c = CString::new(method).unwrap();
                e_source_authentication_set_method(auth.cast(), method_c.as_ptr());
            }
            if let Some(resource_id) = resource_id {
                let resource =
                    e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_RESOURCE.as_ptr());
                let id_c = CString::new(resource_id).unwrap();
                e_source_resource_set_identity(resource.cast(), id_c.as_ptr());
            }
            let security =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), secure);
        }

        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: registered type, construct properties of `ECalBackend`, NULL terminator.
        let raw = unsafe {
            g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                c"kind".as_ptr(),
                I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
        }
        .cast::<ECalMetaBackend>();
        assert!(!raw.is_null(), "g_object_new returned NULL");

        let db_c = CString::new(db_path.to_str().expect("utf8 db path")).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: NUL-terminated path, NULL cancellable, writable error out-parameter.
        let cache = unsafe { e_cal_cache_new(db_c.as_ptr(), ptr::null_mut(), &mut error) };
        if !error.is_null() {
            // SAFETY: owned GError from `e_cal_cache_new`.
            let message = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            panic!("e_cal_cache_new failed: {message}");
        }
        assert!(!cache.is_null(), "e_cal_cache_new returned NULL");

        // SAFETY: live backend and cache; `e_cal_meta_backend_set_cache` adds its own ref.
        unsafe {
            e_cal_meta_backend_set_cache(raw, cache);
        }

        Self { raw, cache, source }
    }

    fn class(&self) -> &JmapCalBackendClass {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: the instance holds a reference to its class.
        unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() }
    }

    fn connect_with_password(&self, password: Option<&str>) {
        let connect = self
            .class()
            .parent_class
            .connect_sync
            .expect("connect_sync");
        let creds = password.map(|pw| {
            // SAFETY: allocated with EDS and freed below.
            unsafe {
                let params = e_named_parameters_new();
                let value = CString::new(pw).unwrap();
                e_named_parameters_set(
                    params,
                    E_SOURCE_CREDENTIAL_PASSWORD.as_ptr(),
                    value.as_ptr(),
                );
                params
            }
        });
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, valid or NULL credentials, writable error out-parameter.
        let ok = unsafe {
            connect(
                self.raw,
                creds.map_or(ptr::null(), |p| p.cast_const()),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut error,
            )
        };
        if let Some(params) = creds {
            // SAFETY: allocated above with `e_named_parameters_new`.
            unsafe { e_named_parameters_free(params) };
        }
        if !error.is_null() {
            // SAFETY: owned GError set by `connect_sync`.
            let message = unsafe { CStr::from_ptr((*error).message) }
                .to_string_lossy()
                .into_owned();
            unsafe { g_error_free(error) };
            panic!("connect_sync failed: {message}");
        }
        assert_eq!(ok, GTRUE, "connect_sync returned FALSE");
    }

    fn connect(&self) {
        self.connect_with_password(Some("secret"));
    }

    fn disconnect(&self) {
        let disconnect = self
            .class()
            .parent_class
            .disconnect_sync
            .expect("disconnect_sync");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, NULL cancellable, writable error out-parameter.
        let ok = unsafe { disconnect(self.raw, ptr::null_mut(), &mut error) };
        assert!(error.is_null(), "disconnect_sync set an error");
        assert_eq!(ok, GTRUE, "disconnect_sync returned FALSE");
    }

    fn property(&self, name: &CStr) -> Option<String> {
        let get_prop = self
            .class()
            .parent_class
            .parent_class
            .parent_class
            .impl_get_backend_property
            .expect("impl_get_backend_property");
        // SAFETY: live backend and NUL-terminated property name; returned GLib string is freed by `take_string`.
        unsafe { take_string(get_prop(self.raw.cast(), name.as_ptr())) }
    }

    fn put_cached_event(&self, ical: &str) {
        let ical_c = CString::new(ical).unwrap();
        // SAFETY: live cache and NUL-terminated iCalendar string; component unref'd below.
        unsafe {
            let component = e_cal_component_new_from_string(ical_c.as_ptr());
            assert!(!component.is_null(), "invalid VEVENT: {ical}");
            let mut error: *mut GError = ptr::null_mut();
            let ok = e_cal_cache_put_component(
                self.cache,
                component,
                ptr::null(),
                0,
                E_CACHE_IS_OFFLINE,
                ptr::null_mut(),
                &mut error,
            );
            g_object_unref(component.cast());
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                panic!("e_cal_cache_put_component failed: {message}");
            }
            assert_eq!(ok, GTRUE, "e_cal_cache_put_component returned FALSE");
        }
    }

    fn free_busy_for(&self, user: &str, start: i64, end: i64) -> Vec<String> {
        let get_fb = self
            .class()
            .parent_class
            .parent_class
            .get_free_busy_sync
            .expect("get_free_busy_sync");
        let user_c = CString::new(user).unwrap();
        let mut out_freebusy: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: live backend, valid GSList of NUL-terminated strings, writable out-parameters.
        unsafe {
            let users = g_slist_prepend(ptr::null_mut(), user_c.as_ptr().cast_mut().cast());
            get_fb(
                self.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                users,
                start,
                end,
                &mut out_freebusy,
                &mut error,
            );
            g_slist_free(users);
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                if !out_freebusy.is_null() {
                    g_slist_free_full(out_freebusy, Some(g_free));
                }
                panic!("get_free_busy_sync failed: {message}");
            }
            let mut results = Vec::new();
            let mut node = out_freebusy;
            while !node.is_null() {
                if let Some(text) = read_string((*node).data.cast::<gchar>()) {
                    results.push(text);
                }
                node = (*node).next;
            }
            if !out_freebusy.is_null() {
                g_slist_free_full(out_freebusy, Some(g_free));
            }
            results
        }
    }

    fn set_user(&self, user: &str) {
        let user_c = CString::new(user).unwrap();
        // SAFETY: live source; extension is owned by source and setter copies the string.
        unsafe {
            let auth = e_source_get_extension(
                self.source.as_ptr(),
                E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr(),
            );
            e_source_authentication_set_user(auth.cast(), user_c.as_ptr());
        }
    }

    fn set_host(&self, host: &str) {
        let host_c = CString::new(host).unwrap();
        // SAFETY: live source; extension is owned by source and setter copies the string.
        unsafe {
            let auth = e_source_get_extension(
                self.source.as_ptr(),
                E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr(),
            );
            e_source_authentication_set_host(auth.cast(), host_c.as_ptr());
        }
    }
}

impl Drop for CachedBackend {
    fn drop(&mut self) {
        // SAFETY: references obtained from `g_object_new` and `e_cal_cache_new`.
        unsafe {
            g_object_unref(self.raw.cast());
            g_object_unref(self.cache.cast());
        }
    }
}

fn server_with_bare_login_and_identity(email: &str) -> MockServer {
    let server = MockServer::builder().start();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        account.seed_calendar("Personal", true);
        account.seed_participant_identity("Alice Work", &format!("mailto:{email}"), true);
    });
    server
}

// 2026-09-01T08:00:00Z .. 2026-09-01T12:00:00Z
const WINDOW_START: i64 = 1_788_249_600;
const WINDOW_END: i64 = 1_788_264_000;
const BUSY_EVENT: &str = "BEGIN:VEVENT\r\n\
UID:offline-fb-busy-1\r\n\
DTSTAMP:20260901T000000Z\r\n\
DTSTART:20260901T090000Z\r\n\
DTEND:20260901T100000Z\r\n\
SUMMARY:Busy meeting\r\n\
END:VEVENT\r\n";

#[test]
fn cal_email_address_and_local_free_busy_survive_offline_restart_for_non_email_login() {
    let dir = TempDir::new("cal-email-offline-restart");
    let db_path = dir.0.join("cache.db");
    let origin = {
        let server = server_with_bare_login_and_identity("alice.work@example.com");
        let origin = server.origin().to_owned();
        let backend = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
        backend.connect();
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
        backend.put_cached_event(BUSY_EVENT);
        backend.disconnect();
        origin
    };

    // Simulate a full restart with the server gone and no connect_sync call.
    let restarted = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
    assert_eq!(
        restarted.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com"),
        "persisted cal-email-address must survive an offline restart for a bare login"
    );

    let free_busy = restarted.free_busy_for("alice.work@example.com", WINDOW_START, WINDOW_END);
    assert_eq!(
        free_busy.len(),
        1,
        "local free/busy after offline restart must answer for the cached owner address: {free_busy:?}"
    );
    assert!(
        free_busy[0].contains("20260901T090000Z/20260901T100000Z"),
        "local free/busy must include the cached busy event: {}",
        free_busy[0]
    );
}

#[test]
fn persisted_participant_identity_wins_over_email_login_after_offline_restart() {
    let dir = TempDir::new("cal-email-identity-over-login");
    let db_path = dir.0.join("cache.db");
    let origin = {
        let server = MockServer::builder().start();
        server.with_account_mut(server.account_id(), |account| {
            account.name = "alice.login@example.com".to_owned();
            account.seed_calendar("Personal", true);
            account.seed_participant_identity("Alice Work", "mailto:alice.work@example.com", true);
        });
        let origin = server.origin().to_owned();
        let backend = CachedBackend::open(
            &db_path,
            &origin,
            Some("alice.login@example.com"),
            None,
            None,
        );
        backend.connect();
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
        backend.disconnect();
        origin
    };

    let restarted = CachedBackend::open(
        &db_path,
        &origin,
        Some("alice.login@example.com"),
        None,
        None,
    );
    assert_eq!(
        restarted.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com"),
        "persisted ParticipantIdentity must take precedence over login fallback offline"
    );
}

#[test]
fn persisted_cal_email_address_is_not_reused_for_different_server_user_or_account() {
    let dir = TempDir::new("cal-email-offline-scope");
    let db_path = dir.0.join("cache.db");
    let server = server_with_bare_login_and_identity("alice.work@example.com");
    let origin = server.origin().to_owned();
    let other_server = server_with_bare_login_and_identity("bob@other.example");
    let other_origin = other_server.origin().to_owned();
    assert_ne!(origin, other_origin);

    {
        let backend = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
        backend.connect();
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
        backend.put_cached_event(BUSY_EVENT);
        backend.disconnect();
    }

    // Sanity check: the same server, user, and primary account (even another calendar id)
    // still resolves the persisted address offline.
    let same_scope =
        CachedBackend::open(&db_path, &origin, Some("plain-login"), Some("cal-2"), None);
    assert_eq!(
        same_scope.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com"),
        "same server, user, and primary account must reuse the persisted address"
    );

    // Different server port/origin must not reuse the cached address or answer free/busy.
    let wrong_server =
        CachedBackend::open(&db_path, &other_origin, Some("plain-login"), None, None);
    assert_eq!(
        wrong_server.property(c"cal-email-address"),
        None,
        "cached email must not leak to another server"
    );
    assert!(
        wrong_server
            .free_busy_for("alice.work@example.com", WINDOW_START, WINDOW_END)
            .is_empty(),
        "local free/busy must not answer for the old server's owner address"
    );

    // Different TLS setting (scheme) on the same host and port must not reuse it.
    let https_origin = origin.replacen("http://", "https://", 1);
    let wrong_scheme =
        CachedBackend::open(&db_path, &https_origin, Some("plain-login"), None, None);
    assert_eq!(
        wrong_scheme.property(c"cal-email-address"),
        None,
        "cached email must not leak across http/https scheme change"
    );

    // Different bare login user on the same server must not reuse it.
    let wrong_user = CachedBackend::open(&db_path, &origin, Some("other-login"), None, None);
    assert_eq!(
        wrong_user.property(c"cal-email-address"),
        None,
        "cached email must not leak to another user on the same server"
    );

    // Different email-shaped login user must fall back to the new user, not the cached one.
    let other_email_user =
        CachedBackend::open(&db_path, &origin, Some("carol@example.com"), None, None);
    assert_eq!(
        other_email_user.property(c"cal-email-address").as_deref(),
        Some("carol@example.com"),
        "an email-shaped user change must override the old user's cached address"
    );

    // Different JMAP account in [Resource] Identity must not reuse the primary account's address.
    let wrong_account = CachedBackend::open(
        &db_path,
        &origin,
        Some("plain-login"),
        Some("shared-acct/cal-2"),
        None,
    );
    assert_eq!(
        wrong_account.property(c"cal-email-address"),
        None,
        "cached email must not leak to a different JMAP account"
    );
}

#[test]
fn editing_source_while_disconnected_invalidates_in_memory_cal_email_address() {
    let dir = TempDir::new("cal-email-source-edit");
    let db_path = dir.0.join("cache.db");
    let server = server_with_bare_login_and_identity("alice.work@example.com");
    let origin = server.origin().to_owned();

    let backend = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
    backend.connect();
    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com")
    );
    backend.disconnect();

    backend.set_user("other-login");
    assert_eq!(
        backend.property(c"cal-email-address"),
        None,
        "changing source user while disconnected must invalidate the in-memory address"
    );

    // Restore user and change host instead.
    backend.set_user("plain-login");
    assert_eq!(
        backend.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com")
    );
    backend.set_host("127.0.0.2");
    assert_eq!(
        backend.property(c"cal-email-address"),
        None,
        "changing source host while disconnected must invalidate the in-memory address"
    );
}

#[test]
fn reconnect_with_no_identity_clears_persisted_cal_email_address() {
    let dir = TempDir::new("cal-email-clear");
    let db_path = dir.0.join("cache.db");
    let server = server_with_bare_login_and_identity("alice.work@example.com");
    let origin = server.origin().to_owned();

    {
        let backend = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
        backend.connect();
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
        backend.disconnect();
    }

    // Confirm the address actually persisted before removing the server identity.
    {
        let offline_before =
            CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
        assert_eq!(
            offline_before.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
    }

    // Remove all participant identities on the server; login has no '@'.
    server.with_account_mut(server.account_id(), |account| {
        let ids: Vec<_> = account
            .participant_identities
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        account.participant_identities.transaction(|tx| {
            for id in ids {
                tx.destroy(&id);
            }
        });
    });

    {
        let backend = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
        backend.connect();
        assert_eq!(backend.property(c"cal-email-address"), None);
        backend.disconnect();
    }

    let restarted = CachedBackend::open(&db_path, &origin, Some("plain-login"), None, None);
    assert_eq!(
        restarted.property(c"cal-email-address"),
        None,
        "reconnecting with no resolved address must clear the persisted entry"
    );
}

#[test]
fn transient_participant_identity_failure_preserves_persisted_cal_email_address() {
    let dir = TempDir::new("cal-email-transient-failure");
    let db_path = dir.0.join("cache.db");
    // A late push request of the first connection would use one of the counted requests.
    let server = MockServer::builder()
        .bearer_token("tok123")
        .without_event_source()
        .start();
    server.with_account_mut(server.account_id(), |account| {
        account.name = "plain-login".to_owned();
        account.seed_calendar("Personal", true);
        account.seed_participant_identity("Alice Work", "mailto:alice.work@example.com", true);
    });
    let origin = server.origin().to_owned();

    {
        let backend = CachedBackend::open(
            &db_path,
            &origin,
            Some("plain-login"),
            None,
            Some(API_TOKEN_METHOD.to_str().unwrap()),
        );
        backend.connect_with_password(Some("tok123"));
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com")
        );
        backend.disconnect();
    }

    // Allow /.well-known/jmap (1st) and Calendar/get (2nd), then reject ParticipantIdentity/get (3rd).
    server.expire_bearer_token_after(2);

    {
        let backend = CachedBackend::open(
            &db_path,
            &origin,
            Some("plain-login"),
            None,
            Some(API_TOKEN_METHOD.to_str().unwrap()),
        );
        backend.connect_with_password(Some("tok123"));
        assert_eq!(
            backend.property(c"cal-email-address").as_deref(),
            Some("alice.work@example.com"),
            "transient ParticipantIdentity/get error must keep the previously persisted address"
        );
        backend.disconnect();
    }

    let restarted = CachedBackend::open(
        &db_path,
        &origin,
        Some("plain-login"),
        None,
        Some(API_TOKEN_METHOD.to_str().unwrap()),
    );
    assert_eq!(
        restarted.property(c"cal-email-address").as_deref(),
        Some("alice.work@example.com")
    );
}

#[test]
fn corrupt_persisted_cal_email_address_is_ignored() {
    let dir = TempDir::new("cal-email-corrupt");
    let db_path = dir.0.join("cache.db");
    let sidecar = dir.0.join(CAL_EMAIL_ADDRESS_CACHE_FILE);
    let backend = CachedBackend::open(
        &db_path,
        "http://127.0.0.1:45678",
        Some("plain-login"),
        None,
        None,
    );

    let oversized = "x".repeat(8192);
    for bad in [
        "",
        "not-valid-data",
        "v1\n99999:truncated",
        "v2\n29:origin:http://127.0.0.1:45678\n11:plain-login\n-\n17:alice@example.com",
        "v1\n29:origin:http://127.0.0.1:45678\n11:plain-login\n-\n11:not-an-email",
        oversized.as_str(),
    ] {
        std::fs::write(&sidecar, bad).expect("write corrupt sidecar");
        assert_eq!(
            backend.property(c"cal-email-address"),
            None,
            "corrupt cache value of len {} must be ignored",
            bad.len()
        );
    }
}
