// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The list of calendars and address books follows push: a new, renamed,
//! recoloured or deleted collection from another client shows without a
//! manual refresh.
//!
//! Each fan-out gives its client and a [`Watch`] to the follower of the
//! backend. The follower subscribes to `Calendar` and `AddressBook` changes of
//! the own account and of each shared account. A push starts a timer. When
//! the timer fires, the follower logs in again with the kept credentials,
//! as one tick of [`crate::refresh`] does. That login runs the fan-out, and the
//! fan-out writes, adds and removes the children.
//!
//! ## One fan-out for a burst
//!
//! A rename and a colour change are often two pushes. [`Follow`] waits until
//! no push arrived for [`DEBOUNCE`], but not longer than [`MAX_DELAY`] after
//! the first push of the burst. A push during a fan-out starts a new burst,
//! because the fan-out can have read the server before that change.
//!
//! ## No fan-out during a local change of a collection
//!
//! A create of a collection from Evolution changes the server and then the
//! children. A fan-out between the two steps can remove the new child before
//! the create exports it. Thus [`Follow::fire`] waits while a [`LocalChange`]
//! is alive. The push of the local change itself then gives one fan-out after
//! the change, which finds nothing to do. A fan-out that listed the server
//! before or during a local change adds and removes no child (see [`Follow::local_change_since`]).
//!
//! A delete from Evolution only disables the child and stores a due time. The
//! destroy on the server comes later (see [`crate::deferred_delete`]). A
//! fan-out after that destroy removes the same child that the destroy removes.
//!
//! ## No new login during a login
//!
//! A new login cancels the login that runs, for example one with a password
//! that the user just typed. Thus a timer that fires during a login does not
//! log in (see [`crate::refresh::refresh_login`]). It starts a new burst
//! instead, because the running login can have read the server before the push.
//!
//! ## Removed collections
//!
//! The fan-out removes a child only when the listing of its account
//! succeeded and does not contain the collection (see [`crate::removal`]). A
//! push alone never removes a child or its local data.
//!
//! ## One subscription for each login
//!
//! The first connect of a subscription runs the action one time (see
//! [`PushRefresh::start`]). A fan-out that restarts the subscription each time
//! thus causes a fan-out without end. The follower keeps its subscription when
//! the new [`Watch`] is equal to the old one, and restarts it only for other
//! accounts or other credentials. New credentials need a new subscription,
//! because the subscription on the shared socket uses the credentials of its
//! client.
//!
//! ## No subscription while offline
//!
//! EDS runs no populate for most changes from offline to online (see
//! [`crate::source_changed`]). Thus the follower stops the push when the
//! backend goes offline, keeps the client and the [`Watch`], and starts the
//! push again when the backend is online. The first connect of the new
//! subscription gives the fan-out that finds the changes of the offline time.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{EBackend, e_backend_get_online};
use glib_sys::{
    G_PRIORITY_DEFAULT, G_SOURCE_REMOVE, GFALSE, GQuark, g_quark_from_static_string,
    g_timeout_add_full, gboolean, gpointer,
};
use gobject_sys::{
    GParamSpec, GWeakRef, g_object_get_qdata, g_object_set_qdata_full, g_object_unref,
    g_signal_connect_data, g_weak_ref_clear, g_weak_ref_get, g_weak_ref_init,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::push::PushRefresh;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_client::Id;
use jmap_client::{Client, Credentials};
use jmap_collection_sync::Fanout;

use crate::refresh::{Again, refresh_login};

/// The quiet time after the last push of a burst.
pub const DEBOUNCE: Duration = Duration::from_secs(2);

/// The longest time from the first push of a burst to its fan-out.
pub const MAX_DELAY: Duration = Duration::from_secs(8);

/// What the follower of one fan-out subscribes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Watch {
    /// The own account of each enabled part, then each shared account. Each
    /// account is in the list one time.
    pub accounts: Vec<Id>,
    /// `AddressBook` when contacts are on, `Calendar` when calendars are on.
    pub types: Vec<&'static str>,
    /// A hash of the credentials. Equal credentials give an equal hash.
    login: u64,
}

/// The [`Watch`] for `fanout` with `credentials`. `None` when contacts and
/// calendars are both off: then there is nothing to follow.
pub fn watch_of(fanout: &Fanout, credentials: &Credentials) -> Option<Watch> {
    let parts = fanout.parts;
    let mut types = Vec::new();
    let mut accounts: Vec<Id> = Vec::new();
    let mut add = |id: &Id| {
        if !accounts.contains(id) {
            accounts.push(id.clone());
        }
    };
    if parts.contacts {
        types.push("AddressBook");
        if let Some(account) = &fanout.layout.contacts {
            add(&account.id);
        }
    }
    if parts.calendars {
        types.push("Calendar");
        if let Some(account) = &fanout.layout.calendars {
            add(&account.id);
        }
    }
    if types.is_empty() {
        return None;
    }
    for shared in &fanout.shared {
        add(&shared.account.id);
    }
    Some(Watch {
        accounts,
        types,
        login: login_hash(credentials),
    })
}

/// A hash of `credentials`. The value stays in memory and is never written.
fn login_hash(credentials: &Credentials) -> u64 {
    let mut hasher = DefaultHasher::new();
    credentials.hash(&mut hasher);
    hasher.finish()
}

/// What a fired timer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fire {
    /// Log in again, so that the fan-out runs.
    Repopulate,
    /// Start the timer again with this delay.
    Wait(Duration),
    /// No push waits. Do nothing.
    Idle,
}

#[derive(Debug, Default)]
struct Burst {
    /// The first and the last push of the burst that waits.
    first: Option<Instant>,
    last: Option<Instant>,
    /// The number of local changes of a collection that run now.
    local_changes: usize,
    /// The number of local changes of a collection that started so far.
    local_changes_started: u64,
}

/// The debounce of the pushes of one backend.
#[derive(Debug, Default)]
pub struct Follow {
    burst: Mutex<Burst>,
}

impl Follow {
    fn burst(&self) -> MutexGuard<'_, Burst> {
        self.burst.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a push at `now`. Returns true for the first push of a burst:
    /// then the caller starts a timer of [`DEBOUNCE`].
    pub fn pushed(&self, now: Instant) -> bool {
        let mut burst = self.burst();
        let starts = burst.first.is_none();
        if starts {
            burst.first = Some(now);
        }
        burst.last = Some(now);
        starts
    }

    /// Decides what a timer that fires at `now` does. A
    /// [`Fire::Repopulate`] ends the burst.
    pub fn fire(&self, now: Instant) -> Fire {
        let mut burst = self.burst();
        let (Some(first), Some(last)) = (burst.first, burst.last) else {
            return Fire::Idle;
        };
        if burst.local_changes > 0 {
            return Fire::Wait(DEBOUNCE);
        }
        let quiet = now.saturating_duration_since(last);
        if quiet < DEBOUNCE && now.saturating_duration_since(first) < MAX_DELAY {
            return Fire::Wait(DEBOUNCE - quiet);
        }
        burst.first = None;
        burst.last = None;
        Fire::Repopulate
    }

    /// Marks a local change of a collection until the result is dropped.
    pub fn local_change(&self) -> LocalChange<'_> {
        let mut burst = self.burst();
        burst.local_changes += 1;
        burst.local_changes_started += 1;
        LocalChange(self)
    }

    /// A mark for [`Follow::local_change_since`]: the number of local changes
    /// that ended so far.
    ///
    /// A change that runs at the mark is not in the count. It can change the
    /// server after the listing, and end before the check.
    pub fn local_change_mark(&self) -> u64 {
        let burst = self.burst();
        burst.local_changes_started - burst.local_changes as u64
    }

    /// Whether a local change runs now, ran at `mark`, or started after `mark`.
    pub fn local_change_since(&self, mark: u64) -> bool {
        let burst = self.burst();
        burst.local_changes > 0 || burst.local_changes_started != mark
    }
}

/// A local create or delete of a collection. See the module documentation.
#[derive(Debug)]
pub struct LocalChange<'a>(&'a Follow);

impl Drop for LocalChange<'_> {
    fn drop(&mut self) {
        let mut burst = self.0.burst();
        burst.local_changes = burst.local_changes.saturating_sub(1);
    }
}

/// The subscription of one fan-out. The fields drop in order: the
/// subscription stops before its client closes the shared socket.
struct Subscription {
    watch: Watch,
    /// `None` while the backend is offline.
    push: Option<PushRefresh>,
    client: Client,
}

impl Subscription {
    /// Stops the push and closes the shared socket. The client stays usable.
    fn pause(&mut self) {
        if let Some(mut push) = self.push.take() {
            push.stop();
            // After the stop: a push that runs connects again.
            push.drop_connection();
        }
    }
}

/// The follower of one backend, in its qdata.
#[derive(Default)]
struct Follower {
    follow: Follow,
    /// The lock is held while an old push stops, up to about one second.
    /// Do not take it on the main thread.
    subscription: Mutex<Option<Subscription>>,
    /// The number of calls of [`follow`] and [`unfollow`]. The last call decides.
    calls: AtomicU64,
}

impl Follower {
    fn subscription(&self) -> MutexGuard<'_, Option<Subscription>> {
        self.subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Counts a call of [`follow`] or [`unfollow`], and gives its number.
    fn next_call(&self) -> u64 {
        self.calls.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Whether no other call came after `call`.
    fn is_last_call(&self, call: u64) -> bool {
        self.calls.load(Ordering::Relaxed) == call
    }
}

// The qdata is a raw pointer, so the compiler does not check this. The push
// thread, the login thread and the main thread share the follower.
const _: () = {
    const fn shared_between_threads<T: Send + Sync>() {}
    shared_between_threads::<Follower>();
};

/// The qdata key of the [`Follower`] of a backend.
fn follower_key() -> GQuark {
    // SAFETY: a static NUL-terminated string. GLib interns it one time.
    unsafe { g_quark_from_static_string(c"jmap-collection-push-follower".as_ptr()) }
}

/// Gives `backend` a follower. Call this one time, before the first login.
/// The follower ends with the backend.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn install(backend: *mut EBackend) {
    let follower = Box::into_raw(Box::<Follower>::default());
    // SAFETY: the contract above. GLib calls `free_follower` one time, when
    // the backend finalizes or the key gets a new value.
    unsafe {
        g_object_set_qdata_full(
            backend.cast(),
            follower_key(),
            follower.cast(),
            Some(free_follower),
        );
        // GObject removes the handler when it finalizes the backend.
        g_signal_connect_data(
            backend.cast(),
            c"notify::online".as_ptr(),
            gcallback(
                on_online_changed as unsafe extern "C" fn(*mut EBackend, *mut GParamSpec, gpointer),
            ),
            std::ptr::null_mut(),
            None,
            0,
        );
    }
}

/// The follower of `backend`, or `None` before [`install`].
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
unsafe fn follower<'a>(backend: *mut EBackend) -> Option<&'a Follower> {
    // SAFETY: the contract above. The qdata is a `Follower` from `install`,
    // freed only when the backend finalizes.
    unsafe {
        g_object_get_qdata(backend.cast(), follower_key())
            .cast::<Follower>()
            .as_ref()
    }
}

/// Marks a local change of a collection of `backend` until the result is
/// dropped. `None` before [`install`].
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
pub unsafe fn local_change<'a>(backend: *mut EBackend) -> Option<LocalChange<'a>> {
    // SAFETY: the contract above.
    unsafe { follower(backend) }.map(|follower| follower.follow.local_change())
}

/// The [`Follow`] of `backend`, or `None` before [`install`].
///
/// # Safety
///
/// `backend` must be a live `EBackend`, and the result must not outlive it.
pub unsafe fn follow_of<'a>(backend: *mut EBackend) -> Option<&'a Follow> {
    // SAFETY: the contract above.
    unsafe { follower(backend) }.map(|follower| &follower.follow)
}

/// Subscribes `backend` to the pushes that `watch` names, on `client`. Keeps
/// the running subscription when its watch is equal. While the backend is
/// offline, the subscription starts later (see the module documentation).
///
/// # Safety
///
/// `backend` must be a live `EBackend`. Do not call this on the thread of a
/// push action.
pub unsafe fn follow(backend: *mut EBackend, client: Client, watch: Watch) {
    // SAFETY: the contract above.
    let Some(follower) = (unsafe { follower(backend) }) else {
        return;
    };
    let call = follower.next_call();
    let mut subscription = follower.subscription();
    if !follower.is_last_call(call) {
        return;
    }
    if subscription
        .as_ref()
        .is_some_and(|old| old.watch == watch && old.push.is_some())
    {
        return;
    }
    // Stop the old subscription before the new one starts.
    *subscription = None;
    // Read this under the lock: `apply_online` reads it again after a change.
    // SAFETY: the contract above.
    let online = unsafe { e_backend_get_online(backend) } != GFALSE;
    let push = if online {
        // SAFETY: the contract above.
        unsafe { subscribe(backend, &client, &watch) }
    } else {
        None
    };
    if push.is_some() || !online {
        *subscription = Some(Subscription {
            watch,
            push,
            client,
        });
    }
}

/// Starts the push of `watch` on `client`, with [`pushed`] as its action.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
unsafe fn subscribe(backend: *mut EBackend, client: &Client, watch: &Watch) -> Option<PushRefresh> {
    // SAFETY: the contract above. The weak reference does not keep the
    // backend alive.
    let weak = unsafe { WeakBackend::new(backend.cast()) };
    let push = PushRefresh::start_for_client_accounts(
        client,
        &watch.accounts,
        &watch.types,
        move |_types: &[String]| {
            weak.with_strong(|object| {
                // SAFETY: a strong reference to the backend, held for the call.
                unsafe { pushed(object.cast()) }
            });
        },
    );
    tracing::debug!(
        accounts_count = watch.accounts.len(),
        subscribed = push.is_some(),
        "the collection follows calendar and address book pushes"
    );
    push
}

/// Ends the subscription of `backend`, for an account that has contacts and
/// calendars both off. Returns at once: the caller is the main thread, and the
/// lock and the stop can wait for the network.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
pub unsafe fn unfollow(backend: *mut EBackend) {
    // SAFETY: the contract above.
    let Some(call) = (unsafe { follower(backend) }).map(Follower::next_call) else {
        return;
    };
    // SAFETY: the contract above.
    let weak = unsafe { WeakBackend::new(backend.cast()) };
    thread::spawn(move || {
        weak.with_strong(|object| {
            // SAFETY: a strong reference to the backend, held for the call.
            let Some(follower) = (unsafe { follower(object.cast()) }) else {
                return;
            };
            let mut subscription = follower.subscription();
            if follower.is_last_call(call) {
                *subscription = None;
            }
        });
    });
}

/// The `notify::online` handler of [`install`].
unsafe extern "C" fn on_online_changed(
    backend: *mut EBackend,
    _pspec: *mut GParamSpec,
    _data: gpointer,
) {
    guard("collection push online change", (), || {
        // SAFETY: GObject emits the signal on a live backend.
        let weak = unsafe { WeakBackend::new(backend.cast()) };
        // A stop can wait for the network, and EDS emits this on the main thread.
        thread::spawn(move || {
            weak.with_strong(|object| {
                // SAFETY: a strong reference to the backend, held for the call.
                unsafe { apply_online(object.cast()) }
            });
        });
    });
}

/// Pauses or starts the push, by the online state that the backend has now.
/// Thus the order of two calls does not matter.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
unsafe fn apply_online(backend: *mut EBackend) {
    // SAFETY: the contract above.
    let Some(follower) = (unsafe { follower(backend) }) else {
        return;
    };
    let mut guard = follower.subscription();
    let Some(subscription) = guard.as_mut() else {
        return;
    };
    // SAFETY: the contract above.
    if unsafe { e_backend_get_online(backend) } == GFALSE {
        subscription.pause();
    } else if subscription.push.is_none() {
        // SAFETY: the contract above.
        subscription.push =
            unsafe { subscribe(backend, &subscription.client, &subscription.watch) };
    }
}

/// The push action: the first push of a burst starts a timer.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
unsafe fn pushed(backend: *mut EBackend) {
    // SAFETY: the contract above.
    let Some(follower) = (unsafe { follower(backend) }) else {
        return;
    };
    if follower.follow.pushed(Instant::now()) {
        // SAFETY: the contract above.
        unsafe { start_timer(backend, DEBOUNCE) };
    }
}

/// The push action without a subscription, for the tests.
///
/// # Safety
///
/// `backend` must be a live `EBackend` after [`install`].
#[cfg(feature = "testing")]
pub unsafe fn push_for_test(backend: *mut EBackend) {
    // SAFETY: the contract above.
    unsafe { pushed(backend) };
}

/// Starts a timer on the default main context, the context of the populate.
///
/// # Safety
///
/// `backend` must be a live `EBackend`.
unsafe fn start_timer(backend: *mut EBackend, delay: Duration) {
    let weak = Box::into_raw(Box::new(GWeakRef {
        priv_: gobject_sys::GWeakRef_priv {
            p: std::ptr::null_mut(),
        },
    }));
    let millis = u32::try_from(delay.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: the contract above. `weak` is a new, zeroed `GWeakRef`, as
    // `g_weak_ref_init` requires. GLib calls `free_weak` on it one time, after
    // the last call of `on_timer`. `g_timeout_add_full` is safe on any thread.
    unsafe {
        g_weak_ref_init(weak, backend.cast());
        g_timeout_add_full(
            G_PRIORITY_DEFAULT,
            millis,
            Some(on_timer),
            weak.cast(),
            Some(free_weak),
        );
    }
}

/// A fired timer. See [`Follow::fire`].
unsafe extern "C" fn on_timer(data: gpointer) -> gboolean {
    guard("collection push timer", (), || {
        // SAFETY: `data` is the `GWeakRef` of `start_timer`, alive until
        // `free_weak`. The strong reference is released below.
        unsafe {
            let backend = g_weak_ref_get(data.cast()).cast::<EBackend>();
            if backend.is_null() {
                return;
            }
            if let Some(follower) = follower(backend) {
                match follower.follow.fire(Instant::now()) {
                    Fire::Wait(delay) => start_timer(backend, delay),
                    Fire::Repopulate if e_backend_get_online(backend) != GFALSE => {
                        let again = refresh_login(backend);
                        if again == Again::LoginRuns && follower.follow.pushed(Instant::now()) {
                            start_timer(backend, DEBOUNCE);
                        }
                        tracing::debug!(?again, "a collection push gives a new login");
                    }
                    Fire::Repopulate | Fire::Idle => {}
                }
            }
            g_object_unref(backend.cast());
        }
    });
    G_SOURCE_REMOVE
}

/// The `GDestroyNotify` of the timer of [`start_timer`].
unsafe extern "C" fn free_weak(data: gpointer) {
    let weak = data.cast::<GWeakRef>();
    // SAFETY: the `GWeakRef` that `start_timer` boxed. GLib calls this one
    // time, so the box is released one time.
    unsafe {
        g_weak_ref_clear(weak);
        drop(Box::from_raw(weak));
    }
}

/// The `GDestroyNotify` of the qdata of [`install`].
unsafe extern "C" fn free_follower(data: gpointer) {
    // SAFETY: the `Follower` that `install` boxed. GLib calls this one time.
    // The drop stops the subscription. On the thread of the push action, the
    // stop does not join that thread (see `PushRefresh::stop`).
    drop(unsafe { Box::from_raw(data.cast::<Follower>()) });
}
