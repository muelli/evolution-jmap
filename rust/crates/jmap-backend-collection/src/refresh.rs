// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The fan-out again on the refresh interval of the account, so that a share
//! granted while Evolution runs appears without a restart.
//!
//! EDS runs a populate of a collection at construction, for the three
//! enabled-toggles, for a manual refresh, and at most once per 24 hours when
//! the account goes online (see [`crate::source_changed`]). No timer runs it.
//! A new shared account is visible only in a new session document, and only a
//! fan-out reads one. Stalwart sends the sharee no push for a share. Thus,
//! without this module, a share appears only at the next login of the sharee.
//!
//! ## Why a new login, not a populate
//!
//! A populate with no accepted login asks EDS for the password of the account.
//! For a user who did not save the password, that is a prompt. A timer must
//! not show a prompt every hour. Thus this module keeps the credentials of the
//! last accepted login and gives them back to `e_backend_schedule_authenticate`.
//! A populate uses them too, while the login settings stay the same
//! ([`authenticate_again`], [`forget_login`]). The `EBookMetaBackend`
//! of EDS keeps its last credentials for its own refresh in the same way.
//! Before the first accepted login there is nothing to keep, and a tick does
//! nothing. The populate that EDS runs is then responsible for the login.
//!
//! ## No tick during a login
//!
//! `e_backend_schedule_authenticate` cancels the login that runs. A tick in a
//! login that the user started, for example with a new password, then gives
//! the old credentials again. Thus `authenticate_sync` holds a
//! [`RunningLogin`], and a tick does nothing while one is alive: the running
//! login runs the fan-out.
//!
//! A user login also has a time between its schedule and the vfunc: EDS starts
//! a thread, and the thread waits for the lock of the login before it. EDS has
//! no getter for a scheduled login. Thus an emission hook counts each
//! `ESource::authenticate` of the account, which is the signal that makes EDS
//! schedule a user login. The hook runs before the handler of EDS. A login
//! that starts records that count, and a tick does nothing while the count of
//! the signals is larger. When EDS cancels a scheduled login before the vfunc,
//! the login that cancelled it starts and records the newer count. A login
//! that EDS cancels while it runs gives its count back when it ends, because
//! the count can belong to the login that cancelled it.
//!
//! ## The interval
//!
//! The timeout comes from `e_source_refresh_add_timeout` on the account source.
//! It uses the `[Refresh]` group of the account: enabled, every 60 minutes, if
//! the account does not set other values. EDS does not call it for a disabled
//! account. A tick also does nothing while the backend is offline.
//!
//! ## Why a weak reference, and no removal of the timeout
//!
//! The registry server holds the account source, and the source holds the
//! timeout. Both can live longer than the backend. The timeout holds a
//! `GWeakRef` to the backend, so a tick after the dispose of the backend finds
//! no backend and does nothing. The timeout ends with the source.

use std::ptr;
use std::sync::Mutex;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use eds_sys::{
    E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_AUTHENTICATION_REJECTED, EBackend, ENamedParameters,
    ESource, ESourceAuthenticationResult, e_backend_get_online, e_backend_get_source,
    e_backend_schedule_authenticate, e_named_parameters_equal, e_named_parameters_free,
    e_named_parameters_new_clone, e_source_get_type, e_source_refresh_add_timeout,
};
use gio_sys::{GCancellable, g_cancellable_is_cancelled};
use glib_sys::{GFALSE, GQuark, GTRUE, g_quark_from_static_string, gboolean, gpointer};
use gobject_sys::{
    GSignalInvocationHint, GValue, GWeakRef, g_object_dup_qdata, g_object_get_qdata,
    g_object_set_qdata, g_object_set_qdata_full, g_object_unref, g_signal_add_emission_hook,
    g_signal_lookup, g_value_peek_pointer, g_weak_ref_clear, g_weak_ref_get, g_weak_ref_init,
};
use jmap_backend_core::trampoline::guard;

/// What one tick of the refresh timeout does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// The backend is gone. The source can live longer than the backend.
    NoBackend,
    /// The backend is offline. A login would only fail.
    Offline,
    /// No accepted login is kept, so there are no credentials to give again.
    NoLogin,
    /// A login runs. Its fan-out does the work of this tick.
    LoginRuns,
    /// A new login, with the credentials of the last accepted one.
    Authenticate,
}

/// What [`refresh_login`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// A new login with the credentials of the last accepted login.
    Scheduled,
    /// No accepted login is kept. Nothing happened.
    NoLogin,
    /// A login runs. Nothing happened, so that login is not cancelled.
    LoginRuns,
}

/// The qdata key of the number of logins that run now.
fn running_key() -> GQuark {
    // SAFETY: a static NUL-terminated string. GLib interns it one time.
    unsafe { g_quark_from_static_string(c"jmap-collection-running-logins".as_ptr()) }
}

/// The logins of a backend, on its qdata. See the module documentation.
#[derive(Debug, Default)]
struct Logins {
    /// The number of logins that run now.
    running: AtomicUsize,
    /// The count of [`Scheduled`] of the account when the last login started.
    started: AtomicU64,
}

/// The number of `ESource::authenticate` signals of an account source, on its
/// qdata. The count ends with the source.
type Scheduled = AtomicU64;

/// The logins of `backend`. The counters end with the backend.
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
unsafe fn running_logins<'a>(backend: *mut EBackend) -> &'a Logins {
    // Only one thread at a time creates a counter.
    let _create = COUNTER_CREATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: the contract above. The qdata is a counter from this function,
    // freed only when the backend finalizes.
    let found = unsafe { g_object_get_qdata(backend.cast(), running_key()) };
    if !found.is_null() {
        // SAFETY: as above.
        return unsafe { &*found.cast::<Logins>() };
    }
    let counter = Box::into_raw(Box::<Logins>::default());
    // SAFETY: the contract above. GLib calls `free_box` on the counter one
    // time, when the backend finalizes.
    unsafe {
        g_object_set_qdata_full(
            backend.cast(),
            running_key(),
            counter.cast(),
            Some(free_box::<Logins>),
        );
        &*counter
    }
}

/// Serializes the creation of the counters of [`running_logins`].
static COUNTER_CREATE: Mutex<()> = Mutex::new(());

/// A login of a backend that runs now. See the module documentation.
#[derive(Debug)]
pub struct RunningLogin<'a> {
    logins: &'a Logins,
    /// The cancellable of the login, or NULL.
    cancellable: *mut GCancellable,
    /// `started` before and after this login recorded the count.
    started: (u64, u64),
}

impl Drop for RunningLogin<'_> {
    fn drop(&mut self) {
        // SAFETY: the contract of `login_runs` keeps the cancellable alive.
        let cancelled = !self.cancellable.is_null()
            && unsafe { g_cancellable_is_cancelled(self.cancellable) } != GFALSE;
        // A newer schedule cancelled this login. That login gets the count:
        // it can be a user login that started its schedule after this mark.
        if cancelled {
            let (before, after) = self.started;
            // Fails only when a newer login recorded a newer count.
            let _ = self.logins.started.compare_exchange(
                after,
                before,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        self.logins.running.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Marks a login of `backend` as running until the result is dropped. Call
/// this at the start of `authenticate_sync`.
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
/// `cancellable` must be NULL or the live cancellable of the login, alive
/// until the result is dropped.
pub unsafe fn login_runs<'a>(
    backend: *mut EBackend,
    cancellable: *mut GCancellable,
) -> RunningLogin<'a> {
    // SAFETY: the contract above. The source of a backend does not change, and
    // the backend holds a reference to it.
    let (logins, scheduled) = unsafe { (running_logins(backend), scheduled(backend)) };
    // Before the count: a tick that sees the count also sees this login.
    logins.running.fetch_add(1, Ordering::SeqCst);
    let started = match scheduled {
        Some(scheduled) => {
            let count = scheduled.load(Ordering::SeqCst);
            let before = logins.started.fetch_max(count, Ordering::SeqCst);
            (before, before.max(count))
        }
        None => {
            let started = logins.started.load(Ordering::SeqCst);
            (started, started)
        }
    };
    RunningLogin {
        logins,
        cancellable,
        started,
    }
}

/// Whether a login of `backend` runs now (see [`login_runs`]), or a user
/// login is scheduled and did not start yet.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn login_running(backend: *mut EBackend) -> bool {
    // SAFETY: the contract above.
    let (logins, scheduled) = unsafe { (running_logins(backend), scheduled(backend)) };
    // The count first: a login that started after this read is then running.
    let waits = scheduled.is_some_and(|scheduled| {
        scheduled.load(Ordering::SeqCst) > logins.started.load(Ordering::SeqCst)
    });
    waits || logins.running.load(Ordering::SeqCst) > 0
}

/// The qdata key of the [`Scheduled`] count of an account source.
fn scheduled_key() -> GQuark {
    // SAFETY: a static NUL-terminated string. GLib interns it one time.
    unsafe { g_quark_from_static_string(c"jmap-collection-scheduled-logins".as_ptr()) }
}

/// The [`Scheduled`] count of the source of `backend`, or `None` before
/// [`count_user_logins`].
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
unsafe fn scheduled<'a>(backend: *mut EBackend) -> Option<&'a Scheduled> {
    // SAFETY: the contract above. The backend holds its source. The qdata is a
    // count from `count_user_logins`, freed only when the source finalizes.
    unsafe {
        let source = e_backend_get_source(backend);
        if source.is_null() {
            return None;
        }
        g_object_get_qdata(source.cast(), scheduled_key())
            .cast::<Scheduled>()
            .as_ref()
    }
}

/// Counts the `ESource::authenticate` signals of `source`, the account source
/// of `backend`. A signal before this call does not stop a tick.
///
/// # Safety
///
/// `source` must be a live `ESource`, the source of the live `backend`.
unsafe fn count_user_logins(source: *mut ESource, backend: *mut EBackend) {
    static HOOK: Once = Once::new();
    // SAFETY: the contract above. The signal and its type are registered; the
    // hook stays for the life of the process and needs no data. GLib calls
    // `free_box` on the count one time, when the source finalizes.
    let (scheduled, logins) = unsafe {
        HOOK.call_once(|| {
            let signal = g_signal_lookup(c"authenticate".as_ptr(), e_source_get_type());
            if signal != 0 {
                g_signal_add_emission_hook(signal, 0, Some(on_authenticate), ptr::null_mut(), None);
            }
        });
        let create = COUNTER_CREATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g_object_get_qdata(source.cast(), scheduled_key()).is_null() {
            g_object_set_qdata_full(
                source.cast(),
                scheduled_key(),
                Box::into_raw(Box::<Scheduled>::default()).cast(),
                Some(free_box::<Scheduled>),
            );
        }
        let scheduled = &*g_object_get_qdata(source.cast(), scheduled_key()).cast::<Scheduled>();
        // `running_logins` takes the same lock.
        drop(create);
        (scheduled, running_logins(backend))
    };
    // The signals before this backend are not logins of it.
    logins
        .started
        .fetch_max(scheduled.load(Ordering::SeqCst), Ordering::SeqCst);
}

/// The emission hook of `ESource::authenticate`. It runs in the thread of the
/// signal, before the handler of EDS that schedules the login.
unsafe extern "C" fn on_authenticate(
    _hint: *mut GSignalInvocationHint,
    n_values: u32,
    values: *const GValue,
    _data: gpointer,
) -> gboolean {
    guard("authenticate hook", GTRUE, || {
        if n_values == 0 || values.is_null() {
            return GTRUE;
        }
        // SAFETY: GLib gives the instance first. The instance is alive for the
        // emission. Only an account source of this module has the qdata.
        unsafe {
            let source = g_value_peek_pointer(values);
            let scheduled = g_object_get_qdata(source.cast(), scheduled_key()).cast::<Scheduled>();
            if let Some(scheduled) = scheduled.as_ref() {
                scheduled.fetch_add(1, Ordering::SeqCst);
            }
        }
        GTRUE
    })
}

/// Logs in again with the credentials of the last accepted login of
/// `backend`, but not while a login runs. For a timer: a timer must not cancel
/// a login that the user started.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn refresh_login(backend: *mut EBackend) -> Again {
    // SAFETY: the contract above.
    if unsafe { login_running(backend) } {
        return Again::LoginRuns;
    }
    // SAFETY: the contract above.
    if unsafe { authenticate_again(backend) } {
        Again::Scheduled
    } else {
        Again::NoLogin
    }
}

/// The qdata key of the credentials of the last accepted login.
fn last_login_key() -> GQuark {
    // SAFETY: a static NUL-terminated string. GLib interns it one time.
    unsafe { g_quark_from_static_string(c"jmap-collection-last-login".as_ptr()) }
}

/// Serializes the changes of the remembered login, so that a forget after a
/// comparison cannot remove a newer login.
static LOGIN_CHANGE: Mutex<()> = Mutex::new(());

/// Keeps a copy of `credentials` on `backend` when EDS accepted the login.
/// Forgets the kept copy when the server rejected those same credentials.
///
/// Each tick would send refused credentials again, and EDS then shows a
/// password prompt every time. Other refused credentials, for example a
/// mistyped password, keep the remembered login.
///
/// The qdata frees the copy that it replaces, and the last copy when the
/// backend finalizes. The copy holds a password for a password account. The
/// backend gets that password from EDS for each login anyway.
///
/// # Safety
///
/// `backend` must be a live `EBackend`. `credentials` must be NULL or a live
/// `ENamedParameters`.
pub unsafe fn remember_login(
    backend: *mut EBackend,
    credentials: *const ENamedParameters,
    result: ESourceAuthenticationResult,
) {
    if result != E_SOURCE_AUTHENTICATION_ACCEPTED && result != E_SOURCE_AUTHENTICATION_REJECTED {
        return;
    }
    let _change = LOGIN_CHANGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // SAFETY: the contract above. The clone and the comparison accept NULL as
    // an empty set, which is the login of an OAuth 2.0 or anonymous account.
    // GLib calls `free_parameters` on the stored copy exactly one time. The
    // recalled copy is freed here.
    unsafe {
        if result == E_SOURCE_AUTHENTICATION_ACCEPTED {
            let copy = e_named_parameters_new_clone(credentials);
            g_object_set_qdata_full(
                backend.cast(),
                last_login_key(),
                copy.cast(),
                Some(free_parameters),
            );
            return;
        }
        let remembered = recall_login(backend);
        if remembered.is_null() {
            return;
        }
        let same = e_named_parameters_equal(remembered, credentials) != GFALSE;
        e_named_parameters_free(remembered);
        if same {
            tracing::debug!(
                "the server refused the remembered login; the refresh timer forgets it"
            );
            forget_login(backend);
        }
    }
}

/// A copy of the credentials of the last accepted login of `backend`, or
/// NULL. Free the copy with `e_named_parameters_free`.
///
/// The copy is made under the qdata lock of GLib. Thus a login that replaces
/// the credentials on the authentication thread cannot free them during the
/// copy.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn recall_login(backend: *mut EBackend) -> *mut ENamedParameters {
    // SAFETY: the contract above. `clone_parameters` gets only the values that
    // `remember_login` stored.
    unsafe {
        g_object_dup_qdata(
            backend.cast(),
            last_login_key(),
            Some(clone_parameters),
            std::ptr::null_mut(),
        )
    }
    .cast()
}

/// Logs in again with the credentials of the last accepted login of
/// `backend`. Returns false, and does nothing, when there is no such login.
///
/// This cancels a login that runs. A populate needs that, because its settings
/// can be newer than those of the running login. A timer uses
/// [`refresh_login`].
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn authenticate_again(backend: *mut EBackend) -> bool {
    // SAFETY: the contract above. EDS copies the credentials for its thread,
    // so this function frees its copy after the call.
    unsafe {
        let credentials = recall_login(backend);
        if credentials.is_null() {
            return false;
        }
        e_backend_schedule_authenticate(backend, credentials);
        e_named_parameters_free(credentials);
    }
    true
}

/// Drops the credentials of the last accepted login of `backend`. Call this
/// when the login settings of the account changed.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn forget_login(backend: *mut EBackend) {
    // SAFETY: the contract above. GLib frees the old copy with the destroy
    // function of `remember_login`.
    unsafe { g_object_set_qdata(backend.cast(), last_login_key(), std::ptr::null_mut()) };
}

/// Adds the refresh timeout (see [`Tick`]) to the account `source`, for
/// `backend`. Returns the id of the timeout.
///
/// # Safety
///
/// `source` must be a live `ESource` and `backend` a live `EBackend`.
pub unsafe fn watch_refresh(source: *mut ESource, backend: *mut EBackend) -> u32 {
    let weak = Box::into_raw(Box::new(GWeakRef {
        priv_: gobject_sys::GWeakRef_priv {
            p: std::ptr::null_mut(),
        },
    }));
    // SAFETY: the contract above. A login runs only after the populate that
    // calls this function, so the count is in place before the first tick.
    unsafe { count_user_logins(source, backend) };
    // SAFETY: the contract above. `weak` is a new, zeroed `GWeakRef`, as
    // `g_weak_ref_init` requires. EDS calls `free_weak` on it exactly one time,
    // when the timeout is removed or the source finalizes. A NULL context
    // attaches the timeout to the default main context, where the registry
    // server runs its populate.
    unsafe {
        g_weak_ref_init(weak, backend.cast());
        e_source_refresh_add_timeout(
            source,
            std::ptr::null_mut(),
            Some(on_refresh),
            weak.cast(),
            Some(free_weak),
        )
    }
}

/// One tick of the refresh timeout. See [`Tick`] and the module documentation.
unsafe extern "C" fn on_refresh(_source: *mut ESource, data: gpointer) {
    guard("refresh tick", (), || {
        // SAFETY: `data` is the `GWeakRef` of `watch_refresh`, alive until
        // `free_weak`. A strong reference from it is released below.
        let tick = unsafe {
            let backend = g_weak_ref_get(data.cast()).cast::<EBackend>();
            let tick = if backend.is_null() {
                Tick::NoBackend
            } else if e_backend_get_online(backend) == GFALSE {
                Tick::Offline
            } else {
                match refresh_login(backend) {
                    Again::Scheduled => Tick::Authenticate,
                    Again::NoLogin => Tick::NoLogin,
                    Again::LoginRuns => Tick::LoginRuns,
                }
            };
            if !backend.is_null() {
                g_object_unref(backend.cast());
            }
            tick
        };
        tracing::debug!(?tick, "collection refresh tick");
    });
}

/// The `GDuplicateFunc` of [`recall_login`].
unsafe extern "C" fn clone_parameters(data: gpointer, _user_data: gpointer) -> gpointer {
    // The clone of NULL is an empty set, which is not "no login".
    if data.is_null() {
        return data;
    }
    // SAFETY: GLib gives the `ENamedParameters` that `remember_login` stored.
    unsafe { e_named_parameters_new_clone(data.cast()) }.cast()
}

/// The `GDestroyNotify` of the qdata of [`remember_login`].
unsafe extern "C" fn free_parameters(data: gpointer) {
    // SAFETY: the `ENamedParameters` that `remember_login` stored.
    unsafe { e_named_parameters_free(data.cast()) }
}

/// The `GDestroyNotify` of the qdata of [`running_logins`] and
/// [`count_user_logins`].
unsafe extern "C" fn free_box<T>(data: gpointer) {
    // SAFETY: a `Box<T>` that one of the two functions stored. GLib calls this
    // one time.
    drop(unsafe { Box::from_raw(data.cast::<T>()) });
}

/// The `GDestroyNotify` of the timeout of [`watch_refresh`].
unsafe extern "C" fn free_weak(data: gpointer) {
    let weak = data.cast::<GWeakRef>();
    // SAFETY: the `GWeakRef` that `watch_refresh` boxed. EDS calls this one
    // time, so the box is released one time.
    unsafe {
        g_weak_ref_clear(weak);
        drop(Box::from_raw(weak));
    }
}
