// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for `crate::refresh`: the refresh timeout of the account logs in again
// with the credentials of the last accepted login.
//
// A real `ECollectionBackend` needs a running `evolution-source-registry`, so
// these tests use a small `EBackend` subclass. Its `authenticate_sync` records
// the user name that it gets. The `EBackend` part is real: the online state,
// `e_backend_schedule_authenticate` and its thread are those of EDS.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_AUTHENTICATION_REJECTED, EBackend, EBackendClass,
    ENamedParameters, ESource, ESourceAuthenticationResult, e_backend_get_source,
    e_backend_get_type, e_backend_set_online, e_named_parameters_free, e_named_parameters_get,
    e_named_parameters_new, e_named_parameters_set, e_source_get_uid, e_source_new_with_uid,
    e_source_refresh_force_timeout,
};
use gio_sys::g_cancellable_is_cancelled;
use gio_sys::{GCancellable, GTlsCertificateFlags};
use glib_sys::{GError, GFALSE, GTRUE, gchar, gpointer};
use gobject_sys::{
    GObject, g_object_new, g_object_unref, g_object_weak_ref, g_signal_connect_data,
    g_signal_emit_by_name, g_type_register_static_simple,
};
use jmap_backend_collection::refresh::{
    Again, authenticate_again, forget_login, login_runs, recall_login, refresh_login,
    remember_login, watch_refresh,
};

mod common;
use common::with_timeout;

/// One entry for each `authenticate_sync` call: the source uid of the backend
/// and the user name of the credentials.
///
/// The key is the uid, not the backend address. A later test can get a
/// backend at the address of a freed one, and then sees its logins.
static LOGINS: Mutex<Vec<(String, Option<String>)>> = Mutex::new(Vec::new());

/// The source uid and the user name of each login whose EDS thread ended.
static ENDED_THREADS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static ENDED_THREADS_CHANGED: Condvar = Condvar::new();

/// Records the end of the EDS thread of this login.
///
/// EDS frees the cancellable as the last step of the thread, after a write to
/// the backend with no lock. A test waits for this end before the next login
/// of the same backend can end, so the two writes do not race.
///
/// # Safety
///
/// `cancellable` must be NULL or a live `GCancellable`.
unsafe fn note_thread_end(cancellable: *mut GCancellable, uid: &str, user: &str) {
    if cancellable.is_null() {
        return;
    }
    let login = Box::new((uid.to_owned(), user.to_owned()));
    // SAFETY: the contract above; `thread_ended` takes the box back.
    unsafe {
        g_object_weak_ref(
            cancellable.cast(),
            Some(thread_ended),
            Box::into_raw(login).cast(),
        );
    }
}

unsafe extern "C" fn thread_ended(login: gpointer, _cancellable: *mut GObject) {
    // SAFETY: `note_thread_end` gives a boxed `(String, String)`.
    let login = unsafe { Box::from_raw(login.cast::<(String, String)>()) };
    ENDED_THREADS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(*login);
    ENDED_THREADS_CHANGED.notify_all();
}

/// Waits until the EDS thread of the login of `user` on `uid` ended.
fn wait_thread_end(uid: &str, user: &str) {
    let mut ended = ENDED_THREADS.lock().unwrap();
    while !ended.iter().any(|(u, name)| u == uid && name == user) {
        ended = ENDED_THREADS_CHANGED.wait(ended).unwrap();
    }
}

unsafe extern "C" fn record_login(
    backend: *mut EBackend,
    credentials: *const ENamedParameters,
    _out_certificate_pem: *mut *mut gchar,
    _out_certificate_errors: *mut GTlsCertificateFlags,
    cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> ESourceAuthenticationResult {
    // SAFETY: EDS gives a live `ENamedParameters` or NULL.
    let user = unsafe { user_of(credentials) };
    // SAFETY: EDS gives a live backend, which owns its source and the uid.
    let uid = unsafe { CStr::from_ptr(e_source_get_uid(e_backend_get_source(backend))) }
        .to_string_lossy()
        .into_owned();
    let blocks = uid == BLOCKED_UID && user.as_deref() == Some(BLOCKED_USER);
    let holds = uid == HELD_UID && user.as_deref() == Some(HELD_USER);
    // SAFETY: EDS gives a live cancellable for the call.
    unsafe { note_thread_end(cancellable, &uid, user.as_deref().unwrap_or_default()) };
    if uid == HELD_UID && !holds {
        // EDS orders this login after the held one only up to the vfunc end.
        wait_thread_end(HELD_UID, HELD_USER);
    }
    if uid == GATED_UID {
        // SAFETY: EDS gives a live backend and cancellable, alive for the call.
        unsafe { gated_login(backend, cancellable, user.unwrap_or_default()) };
        return E_SOURCE_AUTHENTICATION_ACCEPTED;
    }
    // As the `authenticate_sync` of the backend does. The held login has no
    // mark: it stands for a login that EDS scheduled and did not start yet.
    // SAFETY: EDS gives a live backend and cancellable, alive for the call.
    let _running = (!holds).then(|| unsafe { login_runs(backend, cancellable) });
    LOGINS.lock().unwrap().push((uid, user));
    if blocks {
        // SAFETY: EDS gives a live cancellable for the call.
        unsafe { block_login(cancellable) };
    }
    if holds {
        hold_login();
    }
    E_SOURCE_AUTHENTICATION_ACCEPTED
}

/// The account and the user whose login blocks until the test releases it.
const BLOCKED_UID: &str = "refresh-login-runs";
const BLOCKED_USER: &str = "typed-user";

/// The state of the blocked login: started, released, and then whether EDS
/// cancelled it.
#[derive(Default)]
struct Blocked {
    started: bool,
    released: bool,
    cancelled: Option<bool>,
}

static BLOCKED: Mutex<Blocked> = Mutex::new(Blocked {
    started: false,
    released: false,
    cancelled: None,
});
static BLOCKED_CHANGED: Condvar = Condvar::new();

/// Waits until the test releases the login.
///
/// # Safety
///
/// `cancellable` must be a live `GCancellable`.
unsafe fn block_login(cancellable: *mut GCancellable) {
    let mut blocked = BLOCKED.lock().unwrap();
    blocked.started = true;
    BLOCKED_CHANGED.notify_all();
    while !blocked.released {
        blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
    }
    // SAFETY: the contract above.
    blocked.cancelled = Some(unsafe { g_cancellable_is_cancelled(cancellable) } != GFALSE);
    BLOCKED_CHANGED.notify_all();
}

/// The account and the user whose login holds the EDS login lock, with no
/// mark, until the test releases it. A login that EDS schedules then waits
/// before the vfunc, as in the time between its schedule and its start.
const HELD_UID: &str = "refresh-login-scheduled";
const HELD_USER: &str = "holding-user";

/// Whether the held login started, and whether the test released it.
static HELD: Mutex<(bool, bool)> = Mutex::new((false, false));
static HELD_CHANGED: Condvar = Condvar::new();

/// Waits until the test releases the held login. Marks no running login.
fn hold_login() {
    let mut held = HELD.lock().unwrap();
    held.0 = true;
    HELD_CHANGED.notify_all();
    while !held.1 {
        held = HELD_CHANGED.wait(held).unwrap();
    }
}

/// The account whose logins wait at two gates: before the mark and before
/// the end. The test opens each gate for each user.
const GATED_UID: &str = "refresh-login-cancelled-after-mark";

/// The users of the gated account that entered the vfunc, marked their login,
/// may mark, may end, and ended (with whether EDS cancelled them).
#[derive(Default)]
struct Gates {
    entered: Vec<String>,
    marked: Vec<String>,
    may_mark: Vec<String>,
    may_end: Vec<String>,
    ended: Vec<(String, bool)>,
}

static GATES: Mutex<Gates> = Mutex::new(Gates {
    entered: Vec::new(),
    marked: Vec::new(),
    may_mark: Vec::new(),
    may_end: Vec::new(),
    ended: Vec::new(),
});
static GATES_CHANGED: Condvar = Condvar::new();

/// Waits until `done` holds for the gates, and gives them back locked.
fn gates_when(done: impl Fn(&Gates) -> bool) -> std::sync::MutexGuard<'static, Gates> {
    let mut gates = GATES.lock().unwrap();
    while !done(&gates) {
        gates = GATES_CHANGED.wait(gates).unwrap();
    }
    gates
}

/// The gate before the mark.
fn may_mark(gates: &mut Gates) -> &mut Vec<String> {
    &mut gates.may_mark
}

/// The gate before the end.
fn may_end(gates: &mut Gates) -> &mut Vec<String> {
    &mut gates.may_end
}

/// Opens `gate` of the gated account for `user`.
fn open_gate(gate: fn(&mut Gates) -> &mut Vec<String>, user: &str) {
    gate(&mut GATES.lock().unwrap()).push(user.to_owned());
    GATES_CHANGED.notify_all();
}

/// A login of the gated account: waits, marks itself as running, waits again.
///
/// # Safety
///
/// `backend` and `cancellable` must be live for the call.
unsafe fn gated_login(backend: *mut EBackend, cancellable: *mut GCancellable, user: String) {
    let mut gates = GATES.lock().unwrap();
    gates.entered.push(user.clone());
    GATES_CHANGED.notify_all();
    while !gates.may_mark.contains(&user) {
        gates = GATES_CHANGED.wait(gates).unwrap();
    }
    // SAFETY: the contract above.
    let running = unsafe { login_runs(backend, cancellable) };
    gates.marked.push(user.clone());
    GATES_CHANGED.notify_all();
    while !gates.may_end.contains(&user) {
        gates = GATES_CHANGED.wait(gates).unwrap();
    }
    // SAFETY: the contract above.
    let cancelled = unsafe { g_cancellable_is_cancelled(cancellable) } != GFALSE;
    drop(running);
    gates.ended.push((user, cancelled));
    GATES_CHANGED.notify_all();
}

/// A handler of `ESource::authenticate` that runs after the hook and before
/// the handler of EDS. It lets the first login mark itself in that time.
unsafe extern "C" fn first_login_marks(
    _source: *mut ESource,
    _credentials: *const ENamedParameters,
    _data: gpointer,
) {
    open_gate(may_mark, "first-user");
    drop(gates_when(|gates| {
        gates.marked.iter().any(|user| user == "first-user")
    }));
}

/// Orders the emissions of `ESource::authenticate` of all tests.
///
/// The EDS registry emits the signal from one thread. Emissions in two threads
/// race in GLib on the flags of the emission hook.
static EMISSIONS: Mutex<()> = Mutex::new(());

/// Emits `ESource::authenticate` with the user name `user`, as the registry
/// does when the user types a password.
///
/// # Safety
///
/// `source` must be a live `ESource`.
unsafe fn emit_authenticate(source: *mut ESource, user: &CStr) {
    let _one = EMISSIONS.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the contract above; the signal takes `ENamedParameters`, and
    // EDS copies them for its login thread.
    unsafe {
        let typed = e_named_parameters_new();
        e_named_parameters_set(typed, c"username".as_ptr(), user.as_ptr());
        g_signal_emit_by_name(source.cast(), c"authenticate".as_ptr(), typed);
        e_named_parameters_free(typed);
    }
}

/// The `username` of `credentials`.
///
/// # Safety
///
/// `credentials` must be NULL or a live `ENamedParameters`.
unsafe fn user_of(credentials: *const ENamedParameters) -> Option<String> {
    if credentials.is_null() {
        return None;
    }
    // SAFETY: the contract above. The value is `(transfer none)`.
    let value = unsafe { e_named_parameters_get(credentials, c"username".as_ptr()) };
    // SAFETY: NULL or a NUL-terminated string that `credentials` owns.
    (!value.is_null()).then(|| {
        unsafe { CStr::from_ptr(value) }
            .to_string_lossy()
            .into_owned()
    })
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib gives the class struct of the type below.
    let class = unsafe { &mut *class.cast::<EBackendClass>() };
    class.authenticate_sync = Some(record_login);
}

fn recording_backend_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: a unique type name and the exact sizes of the parent structs.
        unsafe {
            g_type_register_static_simple(
                e_backend_get_type(),
                c"JmapCollectionTestRecordingBackend".as_ptr(),
                size_of::<EBackendClass>() as u32,
                Some(class_init),
                size_of::<EBackend>() as u32,
                None,
                0,
            )
        }
    })
}

/// A new online recording backend for `source`.
fn online_backend(source: *mut ESource) -> *mut EBackend {
    // SAFETY: a registered `EBackend` subclass; "source" is its
    // construct-only property, and the list ends with NULL.
    let backend = unsafe {
        g_object_new(
            recording_backend_type(),
            c"source".as_ptr(),
            source,
            ptr::null::<gchar>(),
        )
    }
    .cast::<EBackend>();
    assert!(!backend.is_null());
    // SAFETY: a live backend. The test machine can have no network.
    unsafe { e_backend_set_online(backend, GTRUE) };
    backend
}

/// An account source and an online recording backend for it.
struct Account {
    uid: String,
    source: *mut ESource,
    backend: *mut EBackend,
}

// SAFETY: the tests use both objects from one thread at a time; GObject
// reference counts are atomic.
unsafe impl Send for Account {}

impl Account {
    fn new(name: &str) -> Self {
        let uid = CString::new(name).unwrap();
        // SAFETY: a new source with no backing file and no registry.
        let source =
            unsafe { e_source_new_with_uid(uid.as_ptr(), ptr::null_mut(), ptr::null_mut()) };
        assert!(!source.is_null());
        Account {
            uid: name.to_owned(),
            source,
            backend: online_backend(source),
        }
    }

    fn remember(&self, user: &str, result: ESourceAuthenticationResult) {
        let user = CString::new(user).unwrap();
        // SAFETY: a new parameters object, freed after the call.
        unsafe {
            let credentials = e_named_parameters_new();
            e_named_parameters_set(credentials, c"username".as_ptr(), user.as_ptr());
            remember_login(self.backend, credentials, result);
            e_named_parameters_free(credentials);
        }
    }

    fn logins(&self) -> Vec<Option<String>> {
        LOGINS
            .lock()
            .unwrap()
            .iter()
            .filter(|(uid, _)| *uid == self.uid)
            .map(|(_, user)| user.clone())
            .collect()
    }

    /// The logins of this backend, after a wait for the first one or for
    /// `quiet` with none.
    fn logins_after(&self, quiet: Duration) -> Vec<Option<String>> {
        let end = Instant::now() + quiet;
        while self.logins().is_empty() && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        self.logins()
    }

    fn tick(&self) {
        // SAFETY: a live source. The callbacks run in this call.
        unsafe { e_source_refresh_force_timeout(self.source) };
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        // SAFETY: each pointer holds one reference of this struct. NULL after
        // a test released the backend itself.
        unsafe {
            if !self.backend.is_null() {
                g_object_unref(self.backend.cast());
            }
            g_object_unref(self.source.cast());
        }
    }
}

#[test]
fn a_tick_after_an_accepted_login_logs_in_again_with_its_credentials() {
    with_timeout(|| {
        let account = Account::new("refresh-accepted");
        account.remember("refresh-accepted-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live.
        unsafe { watch_refresh(account.source, account.backend) };
        account.tick();
        assert_eq!(
            account.logins_after(Duration::from_secs(5)),
            vec![Some("refresh-accepted-user".to_owned())]
        );
    });
}

#[test]
fn a_tick_before_any_accepted_login_logs_in_nothing() {
    with_timeout(|| {
        let account = Account::new("refresh-rejected");
        account.remember("refresh-rejected-user", E_SOURCE_AUTHENTICATION_REJECTED);
        // SAFETY: both objects are live.
        unsafe { watch_refresh(account.source, account.backend) };
        account.tick();
        assert_eq!(
            account.logins_after(Duration::from_millis(500)),
            Vec::<Option<String>>::new()
        );
    });
}

#[test]
fn a_tick_while_offline_logs_in_nothing() {
    with_timeout(|| {
        let account = Account::new("refresh-offline");
        account.remember("refresh-offline-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live.
        unsafe {
            watch_refresh(account.source, account.backend);
            e_backend_set_online(account.backend, GFALSE);
        }
        account.tick();
        assert_eq!(
            account.logins_after(Duration::from_millis(500)),
            Vec::<Option<String>>::new()
        );
    });
}

#[test]
fn a_tick_after_the_backend_is_gone_does_nothing() {
    with_timeout(|| {
        let mut account = Account::new("refresh-gone");
        account.remember("refresh-gone-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live. Then the test releases its only
        // reference of the backend, and the source stays.
        unsafe {
            watch_refresh(account.source, account.backend);
            g_object_unref(account.backend.cast());
        }
        account.backend = ptr::null_mut();
        account.tick();
        thread::sleep(Duration::from_millis(300));
        assert!(
            LOGINS
                .lock()
                .unwrap()
                .iter()
                .all(|(uid, _)| *uid != account.uid)
        );
    });
}

#[test]
fn the_last_accepted_login_replaces_the_one_before_and_a_rejected_one_does_not() {
    with_timeout(|| {
        let account = Account::new("refresh-replace");
        // SAFETY: a live backend; each recalled copy is freed here.
        let recalled = || unsafe {
            let copy = recall_login(account.backend);
            let user = user_of(copy);
            if !copy.is_null() {
                e_named_parameters_free(copy);
            }
            user
        };
        assert_eq!(recalled(), None);
        account.remember("first", E_SOURCE_AUTHENTICATION_ACCEPTED);
        account.remember("second", E_SOURCE_AUTHENTICATION_ACCEPTED);
        account.remember("wrong", E_SOURCE_AUTHENTICATION_REJECTED);
        assert_eq!(recalled(), Some("second".to_owned()));
    });
}

#[test]
fn a_login_again_uses_the_credentials_of_the_last_accepted_login() {
    with_timeout(|| {
        let account = Account::new("again-accepted");
        account.remember("again-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: a live backend.
        assert!(unsafe { authenticate_again(account.backend) });
        assert_eq!(
            account.logins_after(Duration::from_secs(5)),
            vec![Some("again-user".to_owned())]
        );
    });
}

#[test]
fn a_login_again_with_no_accepted_login_asks_nothing() {
    with_timeout(|| {
        let account = Account::new("again-none");
        // SAFETY: a live backend.
        assert!(!unsafe { authenticate_again(account.backend) });
        assert_eq!(
            account.logins_after(Duration::from_millis(500)),
            Vec::<Option<String>>::new()
        );
    });
}

#[test]
fn a_forgotten_login_is_not_used_again() {
    with_timeout(|| {
        let account = Account::new("again-forgotten");
        account.remember("forgotten-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: a live backend.
        unsafe { forget_login(account.backend) };
        // SAFETY: as above.
        assert!(unsafe { recall_login(account.backend) }.is_null());
        // SAFETY: as above.
        assert!(!unsafe { authenticate_again(account.backend) });
    });
}

#[test]
fn a_rejected_replay_of_the_remembered_login_is_not_used_again() {
    with_timeout(|| {
        let account = Account::new("refresh-stale");
        account.remember("stale-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // The server refuses the same credentials later, for example after a password change.
        account.remember("stale-user", E_SOURCE_AUTHENTICATION_REJECTED);
        // SAFETY: a live backend.
        assert!(unsafe { recall_login(account.backend) }.is_null());
        // SAFETY: both objects are live.
        unsafe { watch_refresh(account.source, account.backend) };
        account.tick();
        assert_eq!(
            account.logins_after(Duration::from_millis(500)),
            Vec::<Option<String>>::new(),
            "each tick would send the refused password again and prompt"
        );
    });
}

#[test]
fn a_tick_during_a_login_does_not_cancel_it_and_a_tick_after_it_logs_in() {
    with_timeout(|| {
        let account = Account::new(BLOCKED_UID);
        account.remember("kept-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live. The new credentials are freed after
        // the call: EDS copies them for its thread.
        unsafe {
            watch_refresh(account.source, account.backend);
            let typed = e_named_parameters_new();
            e_named_parameters_set(typed, c"username".as_ptr(), c"typed-user".as_ptr());
            eds_sys::e_backend_schedule_authenticate(account.backend, typed);
            e_named_parameters_free(typed);
        }
        let mut blocked = BLOCKED.lock().unwrap();
        while !blocked.started {
            blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
        }
        drop(blocked);

        account.tick();
        // SAFETY: a live backend.
        assert_eq!(unsafe { refresh_login(account.backend) }, Again::LoginRuns);
        thread::sleep(Duration::from_millis(300));

        let mut blocked = BLOCKED.lock().unwrap();
        blocked.released = true;
        BLOCKED_CHANGED.notify_all();
        while blocked.cancelled.is_none() {
            blocked = BLOCKED_CHANGED.wait(blocked).unwrap();
        }
        assert_eq!(
            blocked.cancelled,
            Some(false),
            "a tick cancelled the login that the user started"
        );
        drop(blocked);
        assert_eq!(account.logins(), vec![Some("typed-user".to_owned())]);

        // The mark ends with the login. Then a tick logs in again.
        let end = Instant::now() + Duration::from_secs(5);
        // SAFETY: a live backend.
        while unsafe { refresh_login(account.backend) } == Again::LoginRuns {
            assert!(Instant::now() < end, "the mark outlived the login");
            thread::sleep(Duration::from_millis(20));
        }
        let end = Instant::now() + Duration::from_secs(5);
        while account.logins().len() < 2 && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            account.logins(),
            vec![Some("typed-user".to_owned()), Some("kept-user".to_owned())]
        );
    });
}

#[test]
fn a_tick_after_a_user_login_is_scheduled_and_before_it_starts_does_not_cancel_it() {
    with_timeout(|| {
        let account = Account::new(HELD_UID);
        account.remember("kept-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live. The credentials are freed after each
        // call: EDS copies them for its thread.
        unsafe {
            watch_refresh(account.source, account.backend);
            let holding = e_named_parameters_new();
            e_named_parameters_set(holding, c"username".as_ptr(), c"holding-user".as_ptr());
            eds_sys::e_backend_schedule_authenticate(account.backend, holding);
            e_named_parameters_free(holding);
        }
        let mut held = HELD.lock().unwrap();
        while !held.0 {
            held = HELD_CHANGED.wait(held).unwrap();
        }
        drop(held);

        // The user types a password. EDS schedules the login from this signal,
        // and the login waits for the lock of the held one.
        // SAFETY: a live source.
        unsafe { emit_authenticate(account.source, c"typed-user") };
        // SAFETY: a live backend.
        assert_eq!(
            unsafe { refresh_login(account.backend) },
            Again::LoginRuns,
            "a tick cancelled a user login that EDS scheduled"
        );

        let mut held = HELD.lock().unwrap();
        held.1 = true;
        HELD_CHANGED.notify_all();
        drop(held);
        let end = Instant::now() + Duration::from_secs(5);
        while account.logins().len() < 2 && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            account.logins(),
            vec![
                Some("holding-user".to_owned()),
                Some("typed-user".to_owned())
            ]
        );

        // The user login started and ended. Then a tick logs in again.
        wait_thread_end(HELD_UID, "typed-user");
        let end = Instant::now() + Duration::from_secs(5);
        // SAFETY: a live backend.
        while unsafe { refresh_login(account.backend) } == Again::LoginRuns {
            assert!(
                Instant::now() < end,
                "the scheduled login stopped each tick"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let end = Instant::now() + Duration::from_secs(5);
        while account.logins().len() < 3 && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(account.logins()[2], Some("kept-user".to_owned()));
    });
}

#[test]
fn a_user_login_for_a_backend_that_is_gone_does_not_stop_the_ticks_of_the_next_one() {
    with_timeout(|| {
        let mut account = Account::new("refresh-login-next-backend");
        // SAFETY: both objects are live. The first backend is released here,
        // so `Drop` must not release it again.
        unsafe {
            watch_refresh(account.source, account.backend);
            g_object_unref(account.backend.cast());
            account.backend = ptr::null_mut();
            // No backend logs in for this signal.
            emit_authenticate(account.source, c"typed-user");
        }
        account.backend = online_backend(account.source);
        account.remember("kept-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live.
        unsafe { watch_refresh(account.source, account.backend) };
        // SAFETY: a live backend.
        assert_eq!(unsafe { refresh_login(account.backend) }, Again::Scheduled);
        assert_eq!(
            account.logins_after(Duration::from_secs(5)),
            vec![Some("kept-user".to_owned())]
        );
    });
}

#[test]
fn a_refresh_login_with_no_accepted_login_asks_nothing() {
    with_timeout(|| {
        let account = Account::new("refresh-login-none");
        // SAFETY: a live backend.
        assert_eq!(unsafe { refresh_login(account.backend) }, Again::NoLogin);
        account.remember("refresh-login-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: as above.
        assert_eq!(unsafe { refresh_login(account.backend) }, Again::Scheduled);
        assert_eq!(
            account.logins_after(Duration::from_secs(5)),
            vec![Some("refresh-login-user".to_owned())]
        );
    });
}

#[test]
fn a_login_that_marks_itself_after_the_signal_and_is_then_cancelled_does_not_free_the_ticks() {
    with_timeout(|| {
        let uid = CString::new(GATED_UID).unwrap();
        // SAFETY: a new source with no backing file and no registry. The test
        // handler connects before the backend, so it runs before the EDS one.
        let source = unsafe {
            let source = e_source_new_with_uid(uid.as_ptr(), ptr::null_mut(), ptr::null_mut());
            let handler: unsafe extern "C" fn(*mut ESource, *const ENamedParameters, gpointer) =
                first_login_marks;
            g_signal_connect_data(
                source.cast(),
                c"authenticate".as_ptr(),
                // SAFETY: GLib calls the handler with the arguments of the
                // signal, which are those of `first_login_marks`.
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut ESource, *const ENamedParameters, gpointer),
                    unsafe extern "C" fn(),
                >(handler)),
                ptr::null_mut(),
                None,
                0,
            );
            source
        };
        let account = Account {
            uid: GATED_UID.to_owned(),
            source,
            backend: online_backend(source),
        };
        account.remember("kept-user", E_SOURCE_AUTHENTICATION_ACCEPTED);
        // SAFETY: both objects are live. The credentials are freed after the
        // call: EDS copies them for its thread.
        unsafe {
            watch_refresh(account.source, account.backend);
            let first = e_named_parameters_new();
            e_named_parameters_set(first, c"username".as_ptr(), c"first-user".as_ptr());
            eds_sys::e_backend_schedule_authenticate(account.backend, first);
            e_named_parameters_free(first);
        }
        drop(gates_when(|gates| {
            gates.entered.iter().any(|user| user == "first-user")
        }));

        // The first login marks itself after the hook counts this signal. Then
        // EDS cancels it and schedules the user login.
        // SAFETY: a live source.
        unsafe { emit_authenticate(account.source, c"typed-user") };
        open_gate(may_end, "first-user");
        wait_thread_end(GATED_UID, "first-user");
        let gates = gates_when(|gates| gates.entered.iter().any(|user| user == "typed-user"));
        assert_eq!(gates.ended, vec![("first-user".to_owned(), true)]);
        drop(gates);

        // The user login entered the vfunc and did not mark itself yet.
        // SAFETY: a live backend.
        assert_eq!(
            unsafe { refresh_login(account.backend) },
            Again::LoginRuns,
            "a tick cancels the user login after a cancelled login took its count"
        );

        for gate in [may_mark, may_end] {
            open_gate(gate, "typed-user");
            open_gate(gate, "kept-user");
        }
        let gates = gates_when(|gates| gates.ended.len() == 2);
        assert_eq!(gates.ended[1], ("typed-user".to_owned(), false));
        drop(gates);

        // The user login started and ended. Then a tick logs in again.
        wait_thread_end(GATED_UID, "typed-user");
        let end = Instant::now() + Duration::from_secs(5);
        // SAFETY: a live backend.
        while unsafe { refresh_login(account.backend) } == Again::LoginRuns {
            assert!(
                Instant::now() < end,
                "the cancelled login stopped each tick"
            );
            thread::sleep(Duration::from_millis(20));
        }
        drop(gates_when(|gates| gates.ended.len() == 3));
    });
}
