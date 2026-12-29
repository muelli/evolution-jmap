// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CamelJmapStore`: the type that Camel instantiates for a JMAP mail account.
//!
//! This type holds the decisions that are expensive to change later:
//! - The parent type. Each folder vfunc is declared on one of the two
//!   candidates.
//! - The settings class, [`crate::settings`]. Without it, a JMAP account has
//!   no place to keep a server.
//! - The slots that hold the state. They are fields of the instance struct,
//!   thus part of the layout that the vfuncs read. They hold the connection,
//!   the folder listing read over it, and the two slots for JMAP Push.
//!
//! [`crate::service`] has the `CamelService` vfuncs that fill and empty the
//! connection slot. [`crate::folders`] has `get_folder_info_sync` of
//! `CamelStoreClass`, which reads the folder listing slot. `class_init` below
//! installs both.
//!
//! [`crate::subscribe`] has the three `CamelSubscribable` vfuncs, which also
//! read and write the folder listing slot. `interfaces` declares them, because
//! GObject fills an interface vtable, not the class of this crate.
//!
//! The two push slots belong to [`crate::push`]. They are filled and emptied
//! together with the connection. The docs of that module tell why there are
//! two.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::CStr;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};

use eds_sys::{
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_SUPPORTS_INITIAL_SETUP, CAMEL_STORE_VJUNK,
    CAMEL_STORE_VTRASH, CamelOfflineStore, CamelOfflineStoreClass, CamelService, CamelServiceClass,
    CamelStore, CamelStoreClass, CamelStoreGetFolderInfoFlags, camel_offline_store_get_type,
    camel_service_get_type, camel_service_get_user_cache_dir, camel_service_ref_session,
    camel_service_ref_settings, camel_store_get_flags, camel_store_set_flags,
};
use glib_sys::GType;
use gobject_sys::{GObject, GObjectClass, g_type_from_name};
use jmap_backend_core::instance::Slot;
#[cfg(feature = "testing")]
use jmap_backend_core::instance::zeroed_box;
use jmap_backend_core::marshal::{checked_borrow_ptr, dispatched_borrow};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::{lock, read, write};
use jmap_backend_core::push::{self, PushRefresh};
use jmap_backend_core::retry::retry_once_after;
use jmap_backend_core::subclass::{InterfaceDecl, ObjectSubclass, register_static};
use jmap_client::{Credentials, Error};
use jmap_mail_sync::{
    Filing, FolderInfo, FolderListChange, FolderTree, KeywordChange, Keywords, ListedBlob,
    ListingUpdate, MailCheck, MailSync, MessageSummary, MessageUpdate, OwnWrites, SharedStates,
    SyncError, folder_tree_from_json, folder_tree_to_json,
};
use jmap_proto::error::request;
use jmap_proto::mail::EmailQueryFilter;
use jmap_proto::methods::Filter;
use jmap_proto::{Id, State};

use crate::connect::StoreError;
use crate::moved_folders::RowPaths;
use crate::oauth2;
use crate::push::FolderRefresh;
use crate::service::Connected;
use crate::settings::{JunkFolders, junk_folders, settings_type};
use crate::subscribe::Subscribable;

/// The origin of the account of `sync` (see [`crate::origin`]).
fn origin_of(sync: &MailSync) -> String {
    crate::origin::of(&sync.client().session().api_url, sync.account_id().as_str())
}

/// Whether the server can hold the message of an import that failed with
/// `failure`: the request went out, and no usable answer came back.
fn leaves_import_unknown(failure: &StoreError) -> bool {
    let StoreError::Client(error) = failure else {
        return false;
    };
    match error {
        Error::Transport(_)
        | Error::Json(_)
        | Error::Protocol(_)
        | Error::ResponseTooLarge { .. } => true,
        Error::Http { status, .. } => *status >= 500,
        _ => false,
    }
}

/// Whether the server, or a proxy in front of it, refused an upload because of
/// its size. A session with the correct `maxSizeUpload` prevents this answer.
fn refuses_size(failure: &SyncError) -> bool {
    let SyncError::Client(Error::Http { status, problem }) = failure else {
        return false;
    };
    let names_limit = problem.as_ref().is_some_and(|problem| {
        problem.error_type == request::LIMIT
            && problem.extra.get("limit").and_then(|limit| limit.as_str()) == Some("maxSizeUpload")
    });
    *status == 413 || names_limit
}

/// A queued append that was too large for the server.
struct Oversized {
    size: u64,
    /// The server refused it on the present connection and gave no limit.
    refused: bool,
}

/// A folder listing and the state that it is current for.
///
/// The tree is in an [`Arc`] because it must live longer than the lock. A
/// caller that converts it into a `CamelFolderInfo` forest must not keep the
/// listing locked during the conversion. A copy per call walks each mailbox
/// for an answer that did not change.
struct Listing {
    state: State,
    tree: Arc<FolderTree>,
    /// The states of the shared accounts that belong to `tree`. A refresh
    /// whose tree is not kept must not change them.
    shared: SharedStates,
    /// Each in-place edit increments this value ([`JmapStore::set_subscribed`],
    /// [`JmapStore::create_folder`], [`JmapStore::delete_folder`],
    /// [`JmapStore::rename_folder`]). [`JmapStore::folders`] never does.
    ///
    /// `folders(REFRESH)` reads a `(state, tree)` snapshot. Then it sends
    /// `Mailbox/changes` with the `folders` slot unlocked, so one of the four
    /// edits can occur during that request. The answer is correct for the
    /// state that it asked from, but it can be stale when it arrives. It must
    /// not overwrite an edit made after the snapshot.
    ///
    /// Thus `folders` writes back only if the generation did not change. A
    /// different generation means that an edit changed the listing, and the
    /// edit stays (`jmap-mail/tests/folder_listing_race.rs` tests this).
    generation: u64,
    /// The sequence number of the refresh that wrote this listing.
    ///
    /// Monotonically allocated when a refresh begins. If two concurrent
    /// refreshes race on the network, an older refresh that delivers its
    /// answer last has a lower sequence number than the stored listing.
    /// The write-back check refuses the older answer so the newer listing
    /// stays (row A2-3 of the race audit).
    refresh_id: u64,
}

/// The instance struct. It is `#[repr(C)]` and starts with the instance
/// struct of the parent. Thus a `*mut JmapStore` is a valid `CamelStore *`
/// for each Camel function.
#[repr(C)]
pub struct JmapStore {
    parent: CamelOfflineStore,
    /// The connection, from `connect_sync` to `disconnect_sync`.
    ///
    /// This is an `RwLock`, not a `Mutex`, for the same reason as in the
    /// address book backend. Camel uses a store from many threads at the same
    /// time: a folder refresh, a message fetch and a folder-list update can
    /// all run together. One exclusive lock makes each operation wait for the
    /// slowest. Only connect and disconnect replace the value, so only they
    /// need exclusive access.
    ///
    /// Because of the `Arc`, most callers below clone the connection and
    /// release the guard before the network request. Thus the write lock of
    /// `drop_connection` does not wait for a request in progress. The comment
    /// of each method tells if it does this. `MailSync` itself does not need
    /// `Clone`: the purpose is to share one instance.
    connection: Slot<RwLock<Option<Arc<MailSync>>>>,
    /// The last folder tree that the connection sent, and its state.
    ///
    /// This is a separate slot, not a field of the connection, so that a
    /// folder refresh and a reconnect do not wait for each other. An ordering
    /// rule connects the two: `folders` releases the connection read lock
    /// before the network request, but checks that the connection is still
    /// current when writing back. A [`store_connection`](JmapStore::store_connection)
    /// or `drop_connection` clears this slot and replaces or drops the connection,
    /// so a stale tree from an old connection cannot undo its clear.
    folders: Slot<RwLock<Option<Listing>>>,
    /// The JMAP Push subscription. It lives for the same time as the
    /// connection. A server that advertises an `eventSourceUrl` can tell the
    /// store that mail arrived, so the store does not poll on the refresh
    /// interval of the account.
    ///
    /// This is a plain `Mutex`, not an `RwLock` as above: no hot path reads
    /// it. The store only installs, takes and drops it, and these are all
    /// exclusive.
    push: Slot<Mutex<Option<PushRefresh>>>,
    /// The coalescing worker that does the refresh for a push. It has its own
    /// slot, separate from the subscription.
    ///
    /// This separation prevents a deadlock in [`JmapStore::stop_push`]. To
    /// stop the subscription, it joins the pump thread. At that time, the pump
    /// can be in [`crate::push::dispatch`], which locks this slot. Two locks
    /// that are taken in sequence and never nested cannot make a cycle. One
    /// lock can.
    refresher: Slot<Mutex<Option<FolderRefresh>>>,
    /// The last [`Listing::refresh_id`] handed out. It lives on the instance,
    /// not in a static: the UI plugin links its own copy of this crate, and a
    /// second counter there would make its refreshes look older than they are.
    /// GObject zeroes the instance, which is a valid `AtomicU64`.
    refresh_sequence: AtomicU64,
    /// The [`Listing::refresh_id`] of the tree that the folder-tree cache file
    /// holds. Two listings write the file outside the `folders` lock, so the
    /// older one can write last. The file takes only a newer tree.
    persisted: Slot<Mutex<u64>>,
    /// Makes `store_connection` and `drop_connection` run one after the other.
    /// Camel can run a connect and a superseded disconnect at the same time.
    /// Each changes the connection, the listing, the refresher and the push in
    /// several steps, and the steps must not interleave.
    transition: Slot<Mutex<()>>,
    /// Each queued append that was too large for the server, by its local uid. The store keeps it, because Camel closes and opens folders.
    oversized: Slot<Mutex<HashMap<String, Oversized>>>,
    /// Each transfer between accounts that started and did not succeed yet, as
    /// the account and the id of the message, and the filing. The server can
    /// have the copy.
    unfinished_transfers: Slot<Mutex<HashSet<(Id, Id, Filing)>>>,
    /// Each message that the server can have in a mailbox although no row of that
    /// folder says so: the id of the message and of the mailbox. The value tells
    /// that the server answered.
    unlisted_arrivals: Slot<Mutex<HashMap<(Id, Id), bool>>>,
    /// Held while one junk mark is sent. The two folders of a junk move both
    /// have a row for it, and two threads can walk them at the same time.
    junk_turn: Slot<Mutex<()>>,
    /// The writes of the connections to the last account. It stays with no
    /// connection, for [`JmapStore::state_after_own_writes`].
    own_writes: Slot<Mutex<Option<AccountWrites>>>,
    /// Where the rows of the folders are (see [`crate::moved_folders`]).
    row_paths: Slot<Mutex<RowPaths>>,
}

/// The writes to one account of one server, and to the accounts shared with it.
struct AccountWrites {
    origin: String,
    account: Id,
    writes: Arc<OwnWrites>,
}

impl JmapStore {
    /// Installs `sync` as the live connection and replaces the previous one.
    ///
    /// It replaces and does not refuse, because Camel reconnects a store when
    /// it thinks that the connection is lost. The old connection (and its
    /// socket) closes when this function returns.
    ///
    /// The folder listing read over the old connection is also removed. A
    /// reconnect occurs because the account changed, and the new server can
    /// be different. The old tree has paths, message counts and JMAP ids that
    /// each later request uses.
    pub fn store_connection(&self, sync: MailSync) {
        self.store_connection_unless(sync, &|| false);
    }

    /// Installs `sync` as [`JmapStore::store_connection`] does, unless
    /// `superseded` returns true. Then it changes nothing and returns false.
    ///
    /// The check occurs under the transition lock and the connection write
    /// lock. A disconnect that replaced this connect has ended before then, or
    /// it starts after the install and drops the connection.
    pub fn store_connection_unless(
        &self,
        mut sync: MailSync,
        superseded: &dyn Fn() -> bool,
    ) -> bool {
        let _transition = self.transition.get().map(lock);
        if let Some(connection) = self.connection() {
            let mut guard = write(connection);
            if superseded() {
                return false;
            }
            self.forget_folders();
            self.keep_own_writes(&mut sync);
            tracing::debug!("storing mail connection in store");
            *guard = Some(Arc::new(sync));
            // The new connection can go to a server that takes the message.
            if let Some(known) = self.oversized.get() {
                lock(known)
                    .values_mut()
                    .for_each(|append| append.refused = false);
            }
        }
        // Start the push subscription after the connection is installed: it
        // authenticates with this connection and refreshes over it. In the
        // other order, a pushed refresh can reach `refresh_info_sync` before
        // `store_connection` ran. Then it reports the account offline for a
        // change that did arrive.
        self.start_push();
        true
    }

    /// Gives `sync` the writes of the last connection to the same account.
    fn keep_own_writes(&self, sync: &mut MailSync) {
        let Some(slot) = self.own_writes.get() else {
            return;
        };
        let origin = origin_of(sync);
        let mut known = lock(slot);
        match known.as_ref().filter(|known| known.origin == origin) {
            Some(known) => sync.continue_own_writes(Arc::clone(&known.writes)),
            None => {
                *known = Some(AccountWrites {
                    origin,
                    account: sync.account_id().clone(),
                    writes: sync.own_writes(),
                });
            }
        }
    }

    /// The last state after `since` with only writes of this store between the
    /// two (`OwnWrites::end_of_run`). It needs no connection.
    ///
    /// `origin` is that of the folder with the state. The states of a
    /// different server mean nothing here, so the answer is then `since`.
    pub(crate) fn state_after_own_writes(
        &self,
        origin: Option<&str>,
        owner: Option<&Id>,
        since: &State,
    ) -> State {
        let known = self.own_writes.get().map(lock);
        known
            .as_ref()
            .and_then(|known| known.as_ref())
            .filter(|known| Some(known.origin.as_str()) == origin)
            .map_or_else(
                || since.clone(),
                |known| {
                    known
                        .writes
                        .end_of_run(owner.unwrap_or(&known.account), since)
                },
            )
    }

    /// Subscribes to the JMAP Push stream of the account, if the server has
    /// one. [`crate::push`] tells what a push does, and why its refresh does
    /// not run on the thread where the push arrives.
    ///
    /// This does nothing if there is no connection, if the server advertises
    /// no `eventSourceUrl`, or on a [`JmapStore::detached`] test instance. A
    /// test instance is not a GObject, so it cannot have a weak reference. In
    /// all three cases, the account refreshes only when Camel asks.
    fn start_push(&self) {
        let Some(service) = self.service() else {
            return;
        };
        let store = service.cast::<CamelStore>();

        // Install the coalescing worker first. `start_for_with` starts its
        // pump before it returns, so the first push can arrive while this
        // function runs. A push that finds no worker is lost.
        //
        let pass = |object: *mut GObject, work: crate::push::Work| {
            // SAFETY: the object is the store for which `FolderRefresh` was
            // made. `self.service()` above checked that it is a `CamelService`;
            // it is this instance, so it is also a `CamelStore`. The worker
            // holds a strong reference for the full call.
            unsafe { crate::push::run_pass(object.cast(), work) };
        };
        // SAFETY: `service` is this live instance as its C ancestor type. It
        // stays referenced for this call because `self` is borrowed from it.
        // The worker calls `pass` only with that same pointer.
        let refresher = unsafe { FolderRefresh::new(store.cast(), pass) };
        self.install_refresher(Some(refresher));

        // One subscription carries both halves of the mail push. A `Mailbox`
        // change and an `Email`/`EmailDelivery` change request different work
        // from Camel. Thus `dispatch` must know which types a `StateChange`
        // named, and `start_for_with` (not `start_for`) supplies them.
        let watched: Vec<&str> = crate::push::PUSHED_TYPES
            .iter()
            .chain(crate::push::FOLDER_LIST_TYPES)
            .copied()
            .collect();
        let action = |object, types: &[String]| {
            // SAFETY: `object` is a valid GObject, referenced as the call
            // below promises, and `dispatch` accepts exactly this type.
            unsafe { crate::push::dispatch(object, types) }
        };
        let started = self.start_push_over(|sync| {
            // SAFETY: `store` is a valid GObject, referenced as above, and
            // `action` accepts exactly this type.
            unsafe {
                push::start_for_with(
                    store.cast(),
                    sync.client(),
                    sync.account_id(),
                    &watched,
                    action,
                )
            }
        });

        if !started {
            // Without a stream, nothing asks the worker for a pass.
            self.install_refresher(None);
        }
    }

    /// Calls `start` with the live connection and stores the subscription
    /// that it returns. Tells if `start` returned a subscription.
    #[cfg(feature = "testing")]
    pub fn start_push_over_connection(
        &self,
        start: impl FnOnce(&MailSync) -> Option<PushRefresh>,
    ) -> bool {
        self.start_push_over(start)
    }

    /// Stores the subscription that `start` makes over the live connection.
    /// Without a subscription, it stops the previous one.
    fn start_push_over(&self, start: impl FnOnce(&MailSync) -> Option<PushRefresh>) -> bool {
        let Some(slot) = self.push.get() else {
            return false;
        };
        let guard = self.connection().map(read);
        let sync = guard.as_ref().and_then(|guard| guard.as_ref());
        let started = sync.and_then(|sync| start(sync));
        let is_started = started.is_some();
        let previous = {
            let mut live = lock(slot);
            if let (Some(push), Some(sync)) = (started.as_ref(), sync) {
                // A refresh can install a new token after `start` copied the header.
                // `refresh_push_headers` takes this lock, so read the header again under it.
                push.set_headers(push::authorization_headers(sync.client()));
            }
            std::mem::replace(&mut *live, started)
        };
        drop(guard);
        // Dropping the previous subscription joins its pump. Do it without the locks.
        drop(previous);
        is_started
    }

    /// Installs `push` as the live subscription, and stops and drops the
    /// previous one. A reconnect needs this, because the old subscription
    /// authenticates with the replaced connection.
    pub fn store_push(&self, push: PushRefresh) {
        self.replace_push(Some(push));
    }

    /// Stops the push subscription, waits for its pump, and tells if there
    /// was a subscription.
    ///
    /// After this returns, nothing can *request* a refresh. A pass in progress
    /// continues to the end, on the store to which it holds a strong
    /// reference. Nothing here can wait for a network request (see
    /// [`crate::push`]).
    pub fn stop_push(&self) -> bool {
        // Stop the subscription first, without the refresher lock: the pump
        // thread that this joins can be in `crate::push::dispatch`, which
        // holds that lock.
        let stopped = self.replace_push(None);
        self.install_refresher(None);
        stopped
    }

    /// Tells if a push subscription is live.
    #[cfg(feature = "testing")]
    pub fn is_pushing(&self) -> bool {
        self.push.get().is_some_and(|slot| lock(slot).is_some())
    }

    /// Replaces the `Authorization` header that the live push subscription
    /// sends on its next reconnect attempts. Without a subscription, it does
    /// nothing.
    ///
    /// `JmapStore::refresh_credentials` calls this after it installs a new
    /// OAuth 2.0 token on the connection. Thus a subscription that the server
    /// refused with the stale token uses the new one. It does not repeat the
    /// same failure until Camel reconnects.
    pub fn refresh_push_headers(&self, headers: Vec<(String, String)>) {
        if let Some(slot) = self.push.get()
            && let Some(push) = lock(slot).as_ref()
        {
            push.set_headers(headers);
        }
    }

    /// Requests a pass that does `work` from the coalescing worker.
    /// [`crate::push::dispatch`] calls this for each push that names a
    /// watched type. The comment of the `refresher` field tells why the
    /// worker has its own slot.
    pub fn request_folder_refresh(&self, work: crate::push::Work) {
        if let Some(slot) = self.refresher.get()
            && let Some(refresher) = lock(slot).as_ref()
        {
            refresher.request(work);
        }
    }

    /// Tells the coalescing worker that an append runs until the result drops.
    /// `None` without a worker: then no push starts a pass.
    pub fn append_started(&self) -> Option<crate::push::RunningAppend> {
        let slot = self.refresher.get()?;
        lock(slot).as_ref().map(FolderRefresh::append_started)
    }

    /// Puts `push` in the subscription slot and tells if it replaced a
    /// subscription. Dropping the replaced subscription stops and joins its
    /// pump.
    fn replace_push(&self, push: Option<PushRefresh>) -> bool {
        match self.push.get() {
            Some(slot) => {
                let previous = std::mem::replace(&mut *lock(slot), push);
                previous.is_some()
            }
            None => false,
        }
    }

    fn install_refresher(&self, refresher: Option<FolderRefresh>) {
        if let Some(slot) = self.refresher.get() {
            *lock(slot) = refresher;
        }
    }

    /// Drops the connection and tells if there was one.
    ///
    /// On shutdown, Camel tells each store to disconnect, also a store that
    /// never connected. Thus "no connection" is a normal result, not a
    /// failure. `disconnect_sync` uses the result to know if it did work.
    ///
    /// The folder listing is also dropped. This changes no answer: without a
    /// connection, nothing can supply a tree, and a reconnect clears it
    /// again. But a disconnected account must not keep its full mailbox tree
    /// in memory until Evolution stops.
    pub fn drop_connection(&self) -> bool {
        self.drop_connection_unless(&|| false).unwrap_or(false)
    }

    /// Drops the connection as [`JmapStore::drop_connection`] does, unless
    /// `superseded` returns true. Then it keeps the connection and returns
    /// `None`.
    ///
    /// Camel cancels a disconnect when a connect replaces it, and it does this
    /// before the connect starts. The connect can find the old connection and
    /// use it again. Thus the check occurs under the connection write lock,
    /// immediately before the take. A connect that is newer than this
    /// disconnect cannot have used or installed a connection before then.
    pub fn drop_connection_unless(&self, superseded: &dyn Fn() -> bool) -> Option<bool> {
        let _transition = self.transition.get().map(lock);
        if superseded() {
            return None;
        }
        // Stop push first, before its connection goes. Otherwise a push can
        // request a refresh from a store that has no connection to refresh
        // with.
        let unsubscribed = self.stop_push();
        tracing::debug!(unsubscribed, "stopping mail push before disconnecting");
        let Some(connection) = self.connection() else {
            return Some(false);
        };
        let mut guard = write(connection);
        if superseded() {
            drop(guard);
            tracing::debug!("a connect replaced this disconnect, keeping the mail connection");
            // The connect found this connection and did not start a push.
            if unsubscribed {
                self.start_push();
            }
            return None;
        }
        self.forget_folders();
        let dropped = guard.take().is_some();
        tracing::debug!(dropped, "dropping mail connection from store");
        Some(dropped)
    }

    /// Tells if an operation can find a connection.
    pub fn is_connected(&self) -> bool {
        self.connection()
            .is_some_and(|connection| read(connection).is_some())
    }

    /// This store as the `CamelService` that Camel gave to Evolution. It is
    /// the same instance that [`JmapStore::borrow`] returns. It is `None` on
    /// a [`JmapStore::detached`] test instance, which is not a `CamelService`.
    ///
    /// `Self` starts with `CamelOfflineStore`, which starts with `CamelStore`,
    /// which starts with `CamelService`. Thus `self` and this pointer refer to
    /// the same object, typed as its C ancestor. [`JmapStore::borrow`] makes
    /// the same cast in the opposite direction.
    ///
    /// The type check makes this safe on a detached instance too. Its first
    /// field, `GTypeInstance`, is `NULL` (all zero).
    /// `g_type_check_instance_is_a` reads that as "not this type" and does not
    /// dereference further. `jmap_backend_core::source::backend_source` uses
    /// the same guarantee for `ESource`.
    fn service(&self) -> Option<*mut CamelService> {
        let ptr = ptr::from_ref(self).cast::<CamelService>().cast_mut();
        // SAFETY: `ptr` is `self` read as its first field, `GTypeInstance`.
        // `checked_borrow_ptr` checks it against the target type before it
        // reads further, as the doc comment above tells.
        unsafe { checked_borrow_ptr(ptr, camel_service_get_type()) }
    }

    /// The junk settings of the account. A detached instance moves nothing.
    pub(crate) fn junk_folders(&self) -> JunkFolders {
        let Some(service) = self.service() else {
            return JunkFolders::default();
        };
        // SAFETY: a live `CamelService`, by the check in `Self::service`. The
        // store class makes its settings of `settings_type`.
        unsafe {
            Owned::from_raw(camel_service_ref_settings(service))
                .map(|settings| junk_folders(settings.as_ptr()))
                .unwrap_or_default()
        }
    }

    /// Gets a new OAuth 2.0 access token for the account, installs it on the
    /// live connection, and tells if a retry of the operation is useful.
    ///
    /// This is the mail equivalent of `refresh_credentials` in the calendar
    /// and address book backends. For a 401 on a pooled connection, it
    /// refreshes the token and does not open a consent window immediately.
    /// Usually, the stored refresh token is still valid.
    ///
    /// It returns `false` in these cases:
    /// - The account does not use OAuth 2.0. A 401 for a Basic password or
    ///   an API token means that the stored secret is wrong, and a new fetch
    ///   gives the same result.
    /// - There is no `CamelService`: a [`JmapStore::detached`] test instance,
    ///   or a vfunc that runs before Camel completed the construction.
    /// - There is no session, or the token fetch fails.
    fn refresh_credentials(&self, sync: &MailSync) -> bool {
        let Some(service) = self.service() else {
            return false;
        };
        // SAFETY: `service` is a live `CamelService`, by the check in
        // `Self::service`. The settings reference is released when it drops.
        let settings = unsafe { Owned::from_raw(camel_service_ref_settings(service)) };
        // SAFETY: `settings` is NULL or the `CamelSettings` referenced above.
        let uses_oauth2 = settings
            .as_ref()
            .is_some_and(|settings| unsafe { oauth2::uses_oauth2(settings.as_ptr()) });
        if !uses_oauth2 {
            return false;
        }

        // SAFETY: `service` is a valid, registered `CamelService`, by the
        // check above. The session reference is released when it drops.
        let Some(session) = (unsafe { Owned::from_raw(camel_service_ref_session(service)) }) else {
            return false;
        };
        // SAFETY: a valid session and a valid, registered service. This call
        // has no cancellable, so the fetch gets a deadline.
        match unsafe { oauth2::access_token_with_deadline(session.as_ptr(), service) } {
            Ok(token) => {
                tracing::debug!("refreshed the mail connection's OAuth 2.0 access token");
                sync.client().set_credentials(Credentials::bearer(token));
                // Read the header back from the client and do not format it
                // again here. Thus the push stream and each method call send
                // the same header.
                if let Some(header) = sync.client().authorization_header() {
                    self.refresh_push_headers(vec![("Authorization".to_owned(), header)]);
                }
                true
            }
            Err(failure) => {
                tracing::debug!(
                    ?failure,
                    "refreshing the mail connection's access token failed"
                );
                false
            }
        }
    }

    /// The pooled connection, and the account to ask: `owner`, or the own
    /// account of the store. The read lock ends before the return.
    fn connection_for(&self, owner: Option<&Id>) -> Result<(Arc<MailSync>, Id), StoreError> {
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let sync = Arc::clone(read(connection).as_ref().ok_or(StoreError::Disconnected)?);
        let account = owner.cloned().unwrap_or_else(|| sync.account_id().clone());
        Ok((sync, account))
    }

    /// Runs `attempt`, and runs it again after a 401 when new credentials
    /// are available.
    fn retried<T>(
        &self,
        sync: &MailSync,
        attempt: impl FnMut() -> Result<T, SyncError>,
    ) -> Result<T, SyncError> {
        retry_once_after(attempt, SyncError::is_unauthorized, || {
            self.refresh_credentials(sync)
        })
    }

    /// The origin of the connected account (see [`crate::origin`]), or `None`
    /// when the store has no connection. See [`crate::summary::adopt_origin`]
    /// for its use.
    pub fn origin(&self) -> Option<String> {
        let connection = self.connection()?;
        let guard = read(connection);
        guard.as_ref().map(|sync| origin_of(sync))
    }

    /// True when the connected account's session is stale (RFC 8620 §2.0): a
    /// response already carried a `sessionState` that differs from the
    /// cached session object. `false` when the store has no connection.
    pub fn session_is_stale(&self) -> bool {
        let Some(connection) = self.connection() else {
            return false;
        };
        let guard = read(connection);
        guard
            .as_ref()
            .is_some_and(|sync| sync.client().is_session_stale())
    }

    /// For tests only. It gives access to the one part of
    /// `JmapStore::refresh_credentials` that a test can reach without a
    /// `CamelService`: new credentials on the pooled connection.
    #[cfg(feature = "testing")]
    pub fn inspect_connection<R>(&self, f: impl FnOnce(&MailSync) -> R) -> Option<R> {
        let connection = self.connection()?;
        let guard = read(connection);
        guard.as_ref().map(|sync| f(sync))
    }

    /// The folder tree of the account: the answer of `get_folder_info_sync`.
    ///
    /// `flags` comes from Camel without change. The important bit is
    /// `CAMEL_STORE_FOLDER_INFO_REFRESH`. Camel asks for the folder tree very
    /// frequently, and sets that bit only when it wants a new check.
    ///
    /// Without the bit, the held listing is the answer and no request occurs.
    /// With it, one `Mailbox/changes` decides if the tree must be read again.
    /// [`jmap_mail_sync::FolderUpdate`] tells why a mailbox delta cannot be
    /// applied one folder at a time.
    ///
    /// The first call has no listing, so it lists the account for all flags.
    /// Otherwise, an account opens empty and shows no mail until a refresh.
    ///
    /// The listing includes each account that shares mail with the login
    /// ([`MailSync::list_folders`]), under one `Shared/<owner>` branch for each.
    /// A rebuild after a change lists them too.
    ///
    /// This function does not read the other flags. `SUBSCRIBED` and
    /// `SUBSCRIPTION_LIST` ask for the tree filtered to the subscribed
    /// folders: a filter on the tree, not a different request. `FAST` asks for
    /// no message counts, but JMAP includes them in the mailbox.
    pub fn folders(
        &self,
        flags: CamelStoreGetFolderInfoFlags,
    ) -> Result<Arc<FolderTree>, StoreError> {
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let folders = self.folder_listing().ok_or(StoreError::Disconnected)?;

        // Clone the connection and drop the read lock before the network
        // request (the shape of `messages_since`), so disconnect_sync and
        // drop_connection do not block waiting for the request to complete
        // (security audit row S6-4).
        let sync = {
            let guard = read(connection);
            match guard.as_ref() {
                Some(sync) => Arc::clone(sync),
                None => {
                    drop(guard);
                    self.hydrate_folders_from_disk(connection, folders);
                    let tree = read(folders)
                        .as_ref()
                        .map(|listing| Arc::clone(&listing.tree));
                    return match tree {
                        Some(tree) => Ok(tree),
                        // A connect installed its connection during the disk read.
                        None if self.is_connected() => self.folders(flags),
                        None => Err(StoreError::Disconnected),
                    };
                }
            }
        };

        let held = read(folders).as_ref().map(|listing| {
            (
                listing.state.clone(),
                Arc::clone(&listing.tree),
                listing.shared.clone(),
                listing.generation,
            )
        });

        if let Some((_, tree, _, _)) = held.as_ref()
            && flags & CAMEL_STORE_FOLDER_INFO_REFRESH == 0
        {
            return Ok(Arc::clone(tree));
        }

        tracing::debug!(flags, "fetching folder tree");

        let baseline_generation;
        let my_refresh_id = self.refresh_sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let listing = match held {
            Some((state, tree, shared, generation)) => {
                baseline_generation = Some(generation);
                match self.retried(&sync, || sync.list_folders_since(&state, &shared)) {
                    // Keep the tree, do not make a new equal one. Camel
                    // compares the forests it gets to find created and deleted
                    // folders, and each caller above keeps the same `Arc`.
                    Ok(ListingUpdate::Unchanged(state)) => Listing {
                        state,
                        tree,
                        shared,
                        generation,
                        refresh_id: my_refresh_id,
                    },
                    Ok(ListingUpdate::Rebuilt(listed)) => Listing {
                        state: listed.state,
                        tree: Arc::new(listed.tree.with_origin(origin_of(&sync))),
                        shared: listed.shared,
                        generation,
                        refresh_id: my_refresh_id,
                    },
                    Err(failure) => {
                        tracing::debug!(flags, ?failure, "fetching folder tree failed");
                        return Err(failure.into());
                    }
                }
            }
            None => {
                baseline_generation = None;
                match self.retried(&sync, || sync.list_folders()) {
                    Ok(listed) => Listing {
                        state: listed.state,
                        tree: Arc::new(listed.tree.with_origin(origin_of(&sync))),
                        shared: listed.shared,
                        generation: 0,
                        refresh_id: my_refresh_id,
                    },
                    Err(failure) => {
                        tracing::debug!(flags, ?failure, "fetching folder tree failed");
                        return Err(failure.into());
                    }
                }
            }
        };

        tracing::debug!(
            flags,
            state = listing.state.as_str(),
            count = listing.tree.len(),
            "fetched folder tree"
        );

        // Before writing back, verify that the connection that read this
        // listing is still current. If disconnect_sync or store_connection
        // ran while the request was in flight, do not resurrect old data.
        let connection_guard = read(connection);
        if !connection_guard
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &sync))
        {
            return Err(StoreError::Disconnected);
        }

        let mut guard = write(folders);
        // A concurrent edit (create, delete, rename or subscribe) changed the
        // generation during this request. Its write is more current than this
        // answer, which was correct when asked but is now stale. Keep the
        // edit, and give the caller the tree that the edit wrote.
        //
        // Likewise, if a concurrent refresh started after this one and already
        // wrote its newer tree (my_refresh_id < current.refresh_id), this older
        // answer must not overwrite it (row A2-3).
        //
        // A `None` baseline (this request started with no listing at all)
        // is stale too if the slot now holds one. Two first listings can
        // race the same empty slot; whichever populates it first can then
        // be edited, and the other has no generation to notice that. Its
        // own answer must not overwrite a slot that is no longer empty.
        let stale = match (&*guard, baseline_generation) {
            (Some(current), Some(baseline)) => {
                current.generation != baseline || my_refresh_id < current.refresh_id
            }
            (Some(_), None) => true,
            (None, _) => false,
        };
        let (tree, persisted_state, persisted_id) = if stale {
            match guard.as_ref() {
                Some(current) => (
                    Arc::clone(&current.tree),
                    current.state.clone(),
                    current.refresh_id,
                ),
                None => (
                    Arc::clone(&listing.tree),
                    listing.state.clone(),
                    listing.refresh_id,
                ),
            }
        } else {
            let tree = Arc::clone(&listing.tree);
            let state = listing.state.clone();
            let id = listing.refresh_id;
            *guard = Some(listing);
            (tree, state, id)
        };
        drop(guard);
        drop(connection_guard);

        // Outside both locks, like the request above: a slow disk must not
        // make every other caller of `folders` wait for this one.
        if !stale {
            self.persist_folders_to_disk(persisted_id, &persisted_state, &tree);
        }
        Ok(tree)
    }

    /// Fills the folder-listing slot from the on-disk cache
    /// ([`Self::persist_folders_to_disk`]'s file) if the slot is still empty.
    /// [`Self::folders`] calls this only when it has no live connection:
    /// item 176(b) of the roadmap, a restart with no network. A process that
    /// does connect always lists or relists over that connection instead,
    /// because a reconnect can mean a different server; a stale disk answer
    /// must never stand in for that.
    ///
    /// Best effort, like [`crate::cache::MessageCache`]: a missing,
    /// unreadable or corrupt cache file is silently nothing to hydrate, not
    /// a disconnected error.
    fn hydrate_folders_from_disk(
        &self,
        connection: &RwLock<Option<Arc<MailSync>>>,
        folders: &RwLock<Option<Listing>>,
    ) {
        if read(folders).is_some() {
            return;
        }
        let Some((state, tree)) = self
            .folder_tree_cache_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|json| folder_tree_from_json(&json))
        else {
            return;
        };
        // A connect can install its connection during the file read. The disk
        // tree must not become the listing of that connection. Hold the read
        // lock: `store_connection` clears the listing under the write lock.
        let connection_guard = read(connection);
        if connection_guard.is_some() {
            return;
        }
        let mut guard = write(folders);
        // Lost the race against a connection that listed the account while
        // this read the file: keep the live answer, which is newer.
        if guard.is_none() {
            *guard = Some(Listing {
                state,
                tree: Arc::new(tree),
                shared: SharedStates::default(),
                generation: 0,
                refresh_id: 0,
            });
        }
    }

    /// Writes `state` and `tree` to the account's folder-tree cache file,
    /// best effort. [`Self::hydrate_folders_from_disk`] reads this back.
    ///
    /// Never reports a failure to the caller: like
    /// [`crate::cache::MessageCache`], a full disk or a read-only directory
    /// is a reason to skip the optimisation, not to turn a working account
    /// into a broken one. Writes to a sibling temporary file first and
    /// renames it over the cache file, so a process killed mid-write leaves
    /// the previous, still-valid listing in place rather than a truncated one.
    ///
    /// Creates the account's cache directory first. `CamelStore`'s own
    /// `GInitable::init` only makes `user-data-dir` or `user-cache-dir`, never
    /// both (`camel-store.c`'s `store_initable_init`, gated on the
    /// `CAMEL_STORE_USE_CACHE_DIR` flag this store never sets); it makes
    /// `user-data-dir` here. Camel's data and cache directories differ on a
    /// real account, so without this call the first write of a process
    /// landed in a directory that did not yet exist and silently did
    /// nothing, the same way [`crate::cache::MessageCache::open`] relies on
    /// `camel_data_cache_new` to make its own directory rather than assume
    /// Camel already did.
    ///
    /// Sets the directory to 0700 and the cache file to 0600, matching
    /// `camel_data_cache`'s own directories and files (security audit item
    /// 167(a), row S7-3): a bare `create_dir_all`/`write` would leave both at
    /// the process umask, typically readable by every local account.
    ///
    /// Two listings can write at the same time. Each write uses a temporary
    /// file of its own, and a tree older than `refresh_id`'s last write is
    /// not written.
    fn persist_folders_to_disk(&self, refresh_id: u64, state: &State, tree: &FolderTree) {
        let Some(path) = self.folder_tree_cache_path() else {
            return;
        };
        let Some(persisted) = self.persisted.get() else {
            return;
        };
        let json = folder_tree_to_json(state, tree);
        write_newest_tree(persisted, refresh_id, &path, &json);
    }

    /// The path of this account's folder-tree cache file: the Camel cache
    /// directory of the service, the same directory
    /// [`crate::folder::account_cache`] uses for the message cache, with a
    /// fixed file name.
    ///
    /// `None` on a [`JmapStore::detached`] test instance, which has no
    /// `CamelService` to ask, and on the (never seen in practice) case where
    /// Camel's directory is not valid UTF-8.
    fn folder_tree_cache_path(&self) -> Option<PathBuf> {
        let service = self.service()?;
        // SAFETY: `service` is a live `CamelService`, by the check in
        // `Self::service`. The string belongs to the service, and this code
        // only reads it before the call returns.
        let directory = unsafe {
            let directory = camel_service_get_user_cache_dir(service);
            if directory.is_null() {
                return None;
            }
            CStr::from_ptr(directory).to_str().ok()?.to_owned()
        };
        Some(PathBuf::from(directory).join("folder-tree.json"))
    }

    /// Tells if the folder listing lets this mailbox accept new messages
    /// ([`FolderInfo::may_add_items`]).
    ///
    /// It calls [`Self::folders`] with `flags` of 0. If a listing exists, that
    /// reads the held tree and makes no request. An append has an open folder,
    /// thus a listing usually exists. A permission check with a request adds
    /// latency to each append.
    ///
    /// If no listing exists yet, `folders` lists the account from the server.
    /// The result is `None` if that fails, if the listing does not have the
    /// mailbox, or if the mailbox has no value. Each other reader of
    /// `myRights` here also treats this as "no reason to refuse".
    ///
    /// `owner` names the mailbox's own account, the way
    /// [`Self::messages`]'s caller does, so a shared mailbox id that
    /// collides with one of this store's own does not answer with the wrong
    /// account's rights (item 192 row R4).
    pub fn may_add_items(&self, mailbox: &Id, owner: Option<&Id>) -> Option<bool> {
        let tree = self.folders(0).ok()?;
        tree.by_id_in_account(mailbox, owner)?.may_add_items
    }

    /// The display name of `mailbox`, if the held folder listing does not let
    /// the user take a message out of it ([`FolderInfo::may_remove_items`]).
    /// This makes no request: an open folder has a listing.
    fn keeps_its_messages(&self, mailbox: &Id, owner: Option<&Id>) -> Option<String> {
        let tree = self.cached_tree()?;
        let folder = tree.by_id_in_account(mailbox, owner)?;
        (folder.may_remove_items == Some(false)).then(|| folder.display_name.clone())
    }

    /// Refuses a move out of a mailbox that [keeps](Self::keeps_its_messages)
    /// its messages.
    pub(crate) fn permits_removal(
        &self,
        filing: &Filing,
        owner: Option<&Id>,
    ) -> Result<(), StoreError> {
        let kept = filing
            .out_of_mailbox()
            .and_then(|out_of| self.keeps_its_messages(out_of, owner));
        kept.map_or(Ok(()), |name| Err(StoreError::NoRemovePermission(name)))
    }

    /// Tells if the folder listing lets this mailbox mark a message seen or
    /// unseen ([`FolderInfo::may_set_seen`]), the same way as
    /// [`Self::may_add_items`].
    pub fn may_set_seen(&self, mailbox: &Id, owner: Option<&Id>) -> Option<bool> {
        let tree = self.folders(0).ok()?;
        tree.by_id_in_account(mailbox, owner)?.may_set_seen
    }

    /// Tells if the folder listing lets this mailbox set any keyword other
    /// than `$seen` ([`FolderInfo::may_set_keywords`]), the same way as
    /// [`Self::may_add_items`].
    pub fn may_set_keywords(&self, mailbox: &Id, owner: Option<&Id>) -> Option<bool> {
        let tree = self.folders(0).ok()?;
        tree.by_id_in_account(mailbox, owner)?.may_set_keywords
    }

    /// The Camel path of the folder that shows `mailbox`, from the held
    /// listing alone.
    ///
    /// It calls [`Self::folders`] with `flags` of 0, as [`Self::may_add_items`]
    /// does. A held listing answers with no request, and a restart reads the
    /// listing of the last session from disk. The caller is offline, so a
    /// listing that still needs the server gives `None`, and so does a
    /// listing without the mailbox.
    ///
    /// `owner` names the mailbox's own account, the same as
    /// [`Self::may_add_items`] (item 192 row R4): `crate::transfer`'s
    /// queued-filing rechain carries it on [`Filing::origin_owner`], set
    /// when the chain's first filing was made.
    pub fn folder_path(&self, mailbox: &Id, owner: Option<&Id>) -> Option<String> {
        let tree = self.folders(0).ok()?;
        Some(tree.by_id_in_account(mailbox, owner)?.path.clone())
    }

    /// The folder-list half of a pushed `Mailbox` change. It refreshes the
    /// held tree and tells how the folders changed. A count change is
    /// [`FolderListChange::Same`]. The module docs of [`crate::push`] tell
    /// which change gets which Camel signal.
    ///
    /// It returns `Same` if no tree is held: Camel did not ask for a folder
    /// list yet, so no list can be out of date. A failed listing also gives
    /// `Same`: the next push tries again.
    pub fn pushed_folder_list_change(&self) -> FolderListChange {
        let Some(before) = self.cached_tree() else {
            return FolderListChange::Same;
        };
        match self.folders(CAMEL_STORE_FOLDER_INFO_REFRESH) {
            Ok(after) => before.change_to(&after),
            Err(failure) => {
                tracing::debug!(
                    ?failure,
                    "checking how a pushed folder-list change changed the folders failed"
                );
                FolderListChange::Same
            }
        }
    }

    /// The turn to send a junk mark. The holder can open the other folder, so
    /// the first refresh of a folder, inside that open, takes no turn.
    pub(crate) fn junk_turn(&self) -> Option<MutexGuard<'_, ()>> {
        self.junk_turn.get().map(lock)
    }

    /// Where the rows of the folders are, for [`crate::moved_folders`].
    pub(crate) fn row_paths(&self) -> Option<&Mutex<RowPaths>> {
        self.row_paths.get()
    }

    /// The held folder tree, if the account has a listing.
    pub(crate) fn cached_tree(&self) -> Option<Arc<FolderTree>> {
        let folders = self.folder_listing()?;
        read(folders)
            .as_ref()
            .map(|listing| Arc::clone(&listing.tree))
    }

    /// All messages in one mailbox of the account. The `refresh_info_sync` of
    /// a folder fills its summary from this.
    ///
    /// This is a method of the store, not of the folder, because the store has
    /// the connection. A `CamelFolder` holds a mailbox id and a pointer to its
    /// store, and each of its requests uses the client of the store. This
    /// function keeps no cache: the listing *is* the folder state, and the
    /// summary keeps it.
    ///
    /// Unlike [`JmapStore::folders`], this clones the connection and releases
    /// the lock before the request. It does not use the `folders` field, so
    /// the ordering rule of that field does not apply. A disconnect during the
    /// request does not wait for it (see the comment of the `connection`
    /// field). The request continues on the connection that was live when it
    /// started; a disconnect does not cancel it.
    ///
    /// The next refresh sends the returned state to
    /// [`JmapStore::messages_since`]. The folder keeps the state in its
    /// summary, so it stays after a restart.
    ///
    /// A folder without a state calls this: on the first refresh of a
    /// mailbox, and to recover when the server cannot calculate a delta from
    /// a state.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Email/query`
    /// and `Email/get` are method calls under one `accountId`, so this lists
    /// under `owner`, the account that owns the mailbox, instead of this
    /// store's own (ROADMAP item 179(d)). `None` names this store's own
    /// account, which is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id.
    /// A mailbox id is unique in one account only, so two accounts can use
    /// the same id, and a lookup by id alone
    /// ([`FolderTree::owning_account`]) then finds the wrong account. The
    /// folder Camel opened knows the answer, because Camel opens a folder by
    /// path ([`crate::folder::JmapFolder::owner`]).
    pub fn messages(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
    ) -> Result<(State, Vec<MessageSummary>), StoreError> {
        self.messages_into(mailbox, owner, |summary| summary)
    }

    /// [`Self::messages`], with each summary given to `convert` as it
    /// arrives. See `MailSync::messages_into`.
    pub fn messages_into<T>(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        mut convert: impl FnMut(MessageSummary) -> T,
    ) -> Result<(State, Vec<T>), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(mailbox_id = mailbox.as_str(), "listing messages in mailbox");
        match self.retried(&sync, || {
            sync.messages_into(&account, mailbox, &mut convert)
        }) {
            Ok((state, list)) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    state = state.as_str(),
                    count = list.len(),
                    "listed messages in mailbox"
                );
                Ok((state, list))
            }
            Err(failure) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    ?failure,
                    "listing messages in mailbox failed"
                );
                Err(failure.into())
            }
        }
    }

    /// The current contents of one mailbox, relative to the state of the rows
    /// in the folder summary. Each refresh after the first uses this.
    ///
    /// It is on the store and locks the same as [`JmapStore::messages`]. It
    /// asks the same question at a lower cost: one `Email/changes`, where a
    /// listing is one query plus one `Email/get` for each page of the mailbox.
    ///
    /// The result is a [`MessageUpdate`], and the caller selects the action
    /// from its three variants. Only the folder holds the rows, so only the
    /// folder can tell a message that moved *into* the mailbox from a message
    /// that was there when its flags changed.
    ///
    /// `held` is the number of rows that the folder has. It goes to
    /// `MailSync::messages_since`, which uses it for one decision: when a
    /// delta is so large that a full listing costs less. The folder counts its
    /// summary at no cost; the layer below must ask the server.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Email/changes`
    /// and `Email/get` are method calls under one `accountId`, so this asks
    /// `owner`, the account that owns the mailbox, instead of this store's
    /// own (ROADMAP item 179(d)). The caller gives the owner, for the reason
    /// [`Self::messages`] gives.
    pub fn messages_since(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        since: &State,
        held: usize,
    ) -> Result<MessageUpdate, StoreError> {
        self.messages_since_into(mailbox, owner, since, held, None, |summary| summary)
    }

    /// The older messages that changed since `since` (see `MailSync::updated_since`).
    pub fn updated_since(
        &self,
        owner: Option<&Id>,
        since: &State,
    ) -> Result<Option<BTreeSet<Id>>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        Ok(self.retried(&sync, || sync.updated_since(&account, since))?)
    }

    /// [`Self::messages_since`], with each summary of a relist given to
    /// `convert` as it arrives. See `MailSync::messages_since_into`.
    pub fn messages_since_into<T>(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        since: &State,
        held: usize,
        check: Option<&MailCheck>,
        mut convert: impl FnMut(MessageSummary) -> T,
    ) -> Result<MessageUpdate<T>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(
            mailbox_id = mailbox.as_str(),
            since = since.as_str(),
            held,
            "fetching message changes"
        );
        match self.retried(&sync, || {
            sync.messages_since_into(&account, mailbox, since, held, check, &mut convert)
        }) {
            Ok(update) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    since = since.as_str(),
                    "fetched message changes"
                );
                Ok(update)
            }
            Err(failure) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    since = since.as_str(),
                    ?failure,
                    "fetching message changes failed"
                );
                Err(failure.into())
            }
        }
    }

    /// All `Quota` objects of the account. `get_quota_info_sync` answers the
    /// quota question of a folder from this.
    ///
    /// It is on the store and locks the same as [`JmapStore::messages`]. It
    /// applies to the account, not to one folder, for the reason that
    /// [`MailSync::quotas`] gives: a JMAP quota is not specific to a mailbox,
    /// so each folder of the account answers from the same list.
    pub fn quotas(&self) -> Result<Vec<jmap_proto::quota::Quota>, StoreError> {
        let (sync, _) = self.connection_for(None)?;
        tracing::debug!("fetching account quotas");
        match self.retried(&sync, || sync.quotas()) {
            Ok(quotas) => {
                tracing::debug!(count = quotas.len(), "fetched account quotas");
                Ok(quotas)
            }
            Err(failure) => {
                tracing::debug!(?failure, "fetching account quotas failed");
                Err(failure.into())
            }
        }
    }

    /// The RFC 5322 bytes of one message, which `get_message_sync` parses.
    ///
    /// It is on the store for the same reason as [`JmapStore::messages`], and
    /// locks the same. It takes no mailbox: a JMAP email id identifies the
    /// message in the account, not in a folder. Thus the folder of a Camel uid
    /// adds no information. A message in two mailboxes is one message here,
    /// as it is on the server.
    ///
    /// `owner` is the folder's kept owner ([`crate::folder::JmapFolder::owner`]),
    /// `None` for an ordinary folder of this store's own account. The caller
    /// passes it the same way it does for [`JmapStore::messages`] (ROADMAP
    /// item 179(d)): a message id, like a mailbox id, collides across
    /// accounts, so a shared mailbox's message must be fetched from its own
    /// account, not this store's.
    ///
    /// `listed` is the blob in the row of the message, which saves a request
    /// ([`MailSync::message_source_as`]).
    pub fn message_source(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        listed: Option<&ListedBlob>,
    ) -> Result<Vec<u8>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(uid = uid.as_str(), "fetching message source");
        match self.retried(&sync, || sync.message_source_as(&account, uid, listed)) {
            Ok(source) => {
                tracing::debug!(
                    uid = uid.as_str(),
                    size = source.len(),
                    "fetched message source"
                );
                Ok(source)
            }
            Err(failure) => {
                tracing::debug!(
                    uid = uid.as_str(),
                    ?failure,
                    "fetching message source failed"
                );
                Err(failure.into())
            }
        }
    }

    /// Writes the keyword change of one message to the server. This is the
    /// write half of a folder synchronisation.
    ///
    /// It is on the store for the same reason as the reads above, and locks
    /// the same. It takes no mailbox for the same reason as
    /// [`JmapStore::message_source`]: a JMAP email id identifies the message
    /// in the account.
    ///
    /// It takes a read lock, not a write lock, although it writes. The lock
    /// protects the *connection*, and a request only uses the connection.
    /// Many folders can synchronise at the same time, as Camel does when
    /// Evolution closes.
    ///
    /// `owner` is the folder's kept owner, as for [`JmapStore::message_source`]:
    /// a shared mailbox's message id can equal one of this account's own.
    pub fn set_keywords(
        &self,
        uid: &Id,
        change: &KeywordChange,
        owner: Option<&Id>,
    ) -> Result<(), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(uid = uid.as_str(), "setting message keywords");
        match self.retried(&sync, || sync.set_keywords_as(&account, uid, change)) {
            Ok(()) => {
                tracing::debug!(uid = uid.as_str(), "set message keywords");
                Ok(())
            }
            Err(failure) => {
                tracing::debug!(
                    uid = uid.as_str(),
                    ?failure,
                    "setting message keywords failed"
                );
                Err(failure.into())
            }
        }
    }

    /// Writes the keyword changes of many messages with one request. See
    /// [`MailSync::set_many_keywords_as`] for the result.
    ///
    /// The lock and `owner` are the same as for [`JmapStore::set_keywords`].
    pub fn set_many_keywords(
        &self,
        changes: &[(Id, KeywordChange)],
        owner: Option<&Id>,
    ) -> Result<Vec<Result<(), StoreError>>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        let outcomes = self.retried(&sync, || sync.set_many_keywords_as(&account, changes))?;
        Ok(outcomes
            .into_iter()
            .map(|outcome| outcome.map_err(StoreError::from))
            .collect())
    }

    /// The number of messages to give to one [`JmapStore::set_many_keywords`],
    /// [`JmapStore::file_messages`] or [`JmapStore::remove_messages`]. It is 1
    /// with no connection.
    pub fn changes_per_request(&self) -> usize {
        self.connection_for(None)
            .map_or(1, |(sync, _)| sync.changes_per_request())
    }

    /// Files one message into a different mailbox. This is the write of
    /// `transfer_messages_to_sync`.
    ///
    /// It is on the store and locks the same as [`JmapStore::set_keywords`].
    /// It takes no mailbox argument for the same reason: the [`Filing`] has
    /// the two mailboxes, and the message id identifies the message in the
    /// account, not in a folder.
    ///
    /// `filing`'s source mailbox can be a mailbox of a shared account merged
    /// into this account's folder tree ([`FolderTree::merge_shared`]).
    /// `Email/set` is a method call under one `accountId`, so this files the
    /// message under `owner`, the account that owns the source mailbox,
    /// instead of this store's own (ROADMAP item 179(d)). `None` names this
    /// store's own account, which is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone ([`FolderTree::owning_account`])
    /// then finds the wrong account. It is the *source* mailbox's owner, not
    /// the destination's, because the destination folder is not always open
    /// when the offline replay walk calls this. The folder Camel opened
    /// knows the answer ([`crate::folder::JmapFolder::owner`]).
    pub fn file_message(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        filing: &Filing,
    ) -> Result<(), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(uid = uid.as_str(), "filing message");
        match self.retried(&sync, || sync.file_message_as(&account, uid, filing)) {
            Ok(()) => {
                tracing::debug!(uid = uid.as_str(), "filed message");
                Ok(())
            }
            Err(failure) => {
                tracing::debug!(uid = uid.as_str(), ?failure, "filing message failed");
                Err(failure.into())
            }
        }
    }

    /// Files many messages with one request. See [`MailSync::file_messages_as`]
    /// for the result.
    ///
    /// The lock and `owner` are the same as for [`JmapStore::file_message`].
    pub fn file_messages(
        &self,
        uids: &[Id],
        owner: Option<&Id>,
        filing: &Filing,
    ) -> Result<Vec<Result<(), StoreError>>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        let outcomes = self.retried(&sync, || sync.file_messages_as(&account, uids, filing))?;
        Ok(outcomes
            .into_iter()
            .map(|outcome| outcome.map_err(StoreError::from))
            .collect())
    }

    /// Records that the server can have the message `uid` in `mailbox` although
    /// no row of that folder says so. A record that is too old does no harm: the
    /// next move then names a mailbox that the message is not in. With `landed`
    /// false, the request got no answer.
    pub(crate) fn set_unlisted(&self, uid: &Id, mailbox: &Id, landed: bool) {
        if let Some(arrivals) = self.unlisted_arrivals.get() {
            lock(arrivals).insert((uid.clone(), mailbox.clone()), landed);
        }
    }

    /// Whether the server can have the message `uid` in `mailbox` although no row
    /// of that folder says so.
    pub(crate) fn is_unlisted(&self, uid: &Id, mailbox: &Id) -> bool {
        self.unlisted_arrivals
            .get()
            .is_some_and(|arrivals| lock(arrivals).contains_key(&(uid.clone(), mailbox.clone())))
    }

    /// Whether the last filing of the message into `mailbox` got no answer, so the
    /// message can be missing there.
    pub(crate) fn can_miss(&self, uid: &Id, mailbox: &Id) -> bool {
        self.unlisted_arrivals.get().is_some_and(|arrivals| {
            lock(arrivals).get(&(uid.clone(), mailbox.clone())) == Some(&false)
        })
    }

    /// Forgets the records of [`JmapStore::set_unlisted`] for `mailbox` that `listed`
    /// accepts.
    pub(crate) fn forget_unlisted(&self, mailbox: &Id, listed: impl Fn(&Id) -> bool) {
        if let Some(arrivals) = self.unlisted_arrivals.get() {
            lock(arrivals).retain(|(uid, into), _| into != mailbox || !listed(uid));
        }
    }

    /// Files one message and changes its keywords in one request, for a junk
    /// mark. The arguments are those of [`JmapStore::file_message`].
    pub fn refile(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        filing: &Filing,
        change: &KeywordChange,
    ) -> Result<(), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        self.retried(&sync, || sync.refile_as(&account, uid, filing, change))
            .map_err(StoreError::from)
    }

    /// Files the message `uid` of the account `owner` into a mailbox of a
    /// different account, and gives the id that the message has there.
    ///
    /// `filing` names that account ([`Filing::other_account`]). The server
    /// copies the message; [`MailSync::transfer_as`] has the details. After a
    /// failure, the next call for the same filing uses
    /// [`MailSync::resume_transfer_as`], so that it makes no second copy.
    pub fn transfer_between_accounts(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        filing: &Filing,
    ) -> Result<Id, StoreError> {
        self.transfer(uid, owner, filing, false)
    }

    /// [`Self::transfer_between_accounts`] for a filing that waited on its
    /// row. An earlier process can have sent it, so this always looks for the
    /// copy of an earlier try.
    pub fn replay_transfer_between_accounts(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        filing: &Filing,
    ) -> Result<Id, StoreError> {
        self.transfer(uid, owner, filing, true)
    }

    fn transfer(
        &self,
        uid: &Id,
        owner: Option<&Id>,
        filing: &Filing,
        tried_before: bool,
    ) -> Result<Id, StoreError> {
        // The copy comes before the removal, so a refused removal is too late.
        self.permits_removal(filing, owner)?;
        let (sync, account) = self.connection_for(owner)?;
        let unfinished = self
            .unfinished_transfers
            .get()
            .ok_or(StoreError::Disconnected)?;
        let transfer = (account.clone(), uid.clone(), filing.clone());
        // The mark comes before the request. Thus the second attempt after a
        // 401 also looks for the copy of the first one.
        let arrived = self.retried(&sync, || {
            let first_try = lock(unfinished).insert(transfer.clone());
            if first_try && !tried_before {
                sync.transfer_as(&account, uid, filing)
            } else {
                sync.resume_transfer_as(&account, uid, filing)
            }
        })?;
        lock(unfinished).remove(&transfer);
        Ok(arrived)
    }

    /// The ids of the messages in `mailbox` that match `filter`, as the server
    /// calculates them. This is the request of `search_by_expression` and
    /// `search_by_uids` of a folder, after translation of the Camel search
    /// expression.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Email/query` is
    /// a method call under one `accountId`, so this asks `owner`, the
    /// account that owns the mailbox, instead of this store's own (ROADMAP
    /// item 179(d)). `None` names this store's own account, which is the
    /// usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::messages`] gives: a mailbox id is unique in
    /// one account only, and a lookup by id alone
    /// ([`FolderTree::owning_account`]) then finds the wrong account. The
    /// folder Camel opened knows the answer
    /// ([`crate::folder::JmapFolder::owner`]).
    pub fn search(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        filter: Filter<EmailQueryFilter>,
    ) -> Result<Vec<Id>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(mailbox_id = mailbox.as_str(), "searching mailbox");
        match self.retried(&sync, || sync.search_as(&account, mailbox, filter.clone())) {
            Ok(ids) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    matches = ids.len(),
                    "searched mailbox"
                );
                Ok(ids)
            }
            Err(failure) => {
                tracing::debug!(mailbox_id = mailbox.as_str(), ?failure, "search failed");
                Err(failure.into())
            }
        }
    }

    /// Moves one message from a mailbox into the trash, or only out of the
    /// mailbox if a different mailbox holds it. This is the write of a delete
    /// outside the trash, for the reasons that [`MailSync::trash_message`]
    /// gives. It locks the same as [`JmapStore::expunge_message`].
    ///
    /// `mailbox` and `trash` can both be mailboxes of a shared account
    /// merged into this account's folder tree ([`FolderTree::merge_shared`]).
    /// `Email/get` and `Email/set` are method calls under one `accountId`,
    /// so this trashes under `owner`, the account that owns `mailbox`,
    /// instead of this store's own (ROADMAP item 179(d)). `None` names this
    /// store's own account, which is the usual case. The caller is
    /// responsible for `trash` naming a mailbox of that same owner.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone
    /// ([`FolderTree::owning_account`]) then finds the wrong account.
    pub fn trash_message(
        &self,
        uid: &Id,
        mailbox: &Id,
        trash: &Id,
        owner: Option<&Id>,
    ) -> Result<(), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        self.retried(&sync, || {
            sync.trash_message_as(&account, uid, mailbox, trash)
        })
        .map_err(Into::into)
    }

    /// Removes one message from a mailbox permanently. This is the write of
    /// `expunge_sync`.
    ///
    /// It is on the store and locks the same as [`JmapStore::file_message`].
    /// It takes the mailbox and the message, because an expunge needs both.
    /// The message id identifies the message in the account. The mailbox is
    /// the folder in which the user selected Expunge. The mailbox decides if
    /// the message is destroyed or only removed from that mailbox, for the
    /// reasons that [`MailSync::expunge_message`] gives.
    ///
    /// It takes a read lock although it destroys, for the reason that
    /// [`JmapStore::set_keywords`] gives: the lock protects the connection,
    /// and Evolution empties a trash while the account continues to refresh.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Email/get` and
    /// `Email/set` are method calls under one `accountId`, so this expunges
    /// under `owner`, the account that owns `mailbox`, instead of this
    /// store's own (ROADMAP item 179(d)). `None` names this store's own
    /// account, which is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone
    /// ([`FolderTree::owning_account`]) then finds the wrong account.
    pub fn expunge_message(
        &self,
        uid: &Id,
        mailbox: &Id,
        owner: Option<&Id>,
    ) -> Result<(), StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(
            uid = uid.as_str(),
            mailbox_id = mailbox.as_str(),
            "expunging message"
        );
        match self.retried(&sync, || sync.expunge_message_as(&account, uid, mailbox)) {
            Ok(()) => {
                tracing::debug!(
                    uid = uid.as_str(),
                    mailbox_id = mailbox.as_str(),
                    "expunged message"
                );
                Ok(())
            }
            Err(failure) => {
                tracing::debug!(
                    uid = uid.as_str(),
                    mailbox_id = mailbox.as_str(),
                    ?failure,
                    "expunging message failed"
                );
                Err(failure.into())
            }
        }
    }

    /// Removes many messages from `mailbox` with one read and one write. See
    /// [`MailSync::remove_messages_as`] for `trash`, `wanted` and the result.
    ///
    /// The lock and `owner` are the same as for [`JmapStore::expunge_message`].
    pub fn remove_messages(
        &self,
        uids: &[Id],
        mailbox: &Id,
        trash: Option<&Id>,
        owner: Option<&Id>,
        wanted: impl Fn(&Id) -> bool,
    ) -> Result<Vec<Option<Result<(), StoreError>>>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        let outcomes = self.retried(&sync, || {
            sync.remove_messages_as(&account, uids, mailbox, trash, &wanted)
        })?;
        Ok(outcomes
            .into_iter()
            .map(|outcome| outcome.map(|written| written.map_err(StoreError::from)))
            .collect())
    }

    /// Puts a new message into one mailbox of the account. This is the write
    /// of `append_message_sync`.
    ///
    /// It is on the store and locks the same as [`JmapStore::file_message`].
    /// `Email/import` identifies the message by the blob that it uploads, not
    /// by an id in the account. Thus the target mailbox is the only other
    /// argument that identifies the operation.
    ///
    /// It takes a read lock although it uploads. This is the longest request
    /// of this store. An exclusive lock stops each folder refresh in the
    /// account for the duration of an attachment upload.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Email/import`
    /// is a method call under one `accountId`, so this uploads and imports
    /// under `owner`, the account that owns the mailbox, instead of this
    /// store's own (ROADMAP item 179(d), the append-path slice). `None`
    /// names this store's own account, which is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone ([`FolderTree::owning_account`])
    /// then finds the wrong account. The folder Camel opened knows the
    /// answer ([`crate::folder::JmapFolder::owner`]).
    pub fn import_message(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        source: Vec<u8>,
        keywords: &Keywords,
        received_at: Option<i64>,
    ) -> Result<Id, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        tracing::debug!(
            mailbox_id = mailbox.as_str(),
            size = source.len(),
            "importing message"
        );
        // The closure clones the bytes, because `import_message` takes them by
        // value (it uploads them as a blob) and a retry must send them again.
        // The `attempt` of `retry_once_after` must be safe to run two times.
        // Each other retried call here meets this by taking references.
        match self.retried(&sync, || {
            sync.import_message_as(&account, mailbox, source.clone(), keywords, received_at)
        }) {
            Ok(id) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    uid = id.as_str(),
                    "imported message"
                );
                Ok(id)
            }
            Err(failure) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    ?failure,
                    "importing message failed"
                );
                Err(match refuses_size(&failure) {
                    true => StoreError::MessageTooLarge,
                    false => failure.into(),
                })
            }
        }
    }

    /// The id of an earlier import of a queued append, or `None`. Call this
    /// before [`Self::import_message`] for each queued append.
    ///
    /// The server can run an import and lose the answer. The queued row then
    /// stays, and a plain import on the next walk makes a second copy.
    pub fn find_queued_import(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        source: &[u8],
        received_at: Option<i64>,
    ) -> Result<Option<Id>, StoreError> {
        let (sync, account) = self.connection_for(owner)?;
        let found = self.retried(&sync, || {
            sync.find_import_as(&account, mailbox, source, received_at)
        })?;
        if let Some(id) = &found {
            tracing::debug!(
                mailbox_id = mailbox.as_str(),
                uid = id.as_str(),
                "a queued append is on the server already"
            );
        }
        Ok(found)
    }

    /// The id of the message that [`Self::import_message`] put on the server
    /// when it failed with `failure`, or `None`.
    ///
    /// The server can run an import and lose the answer. Evolution makes a new
    /// `Message-ID` for the next save, so only this save can find the message.
    pub fn find_unanswered_import(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        source: &[u8],
        received_at: Option<i64>,
        failure: &StoreError,
    ) -> Option<Id> {
        if !leaves_import_unknown(failure) {
            return None;
        }
        let (sync, account) = self.connection_for(owner).ok()?;
        match self.retried(&sync, || {
            sync.find_import_as(&account, mailbox, source, received_at)
        }) {
            Ok(found) => found,
            Err(error) => {
                tracing::debug!(?error, "could not look for an import with no answer");
                None
            }
        }
    }

    /// The refusal of a queued append that is still too large for the server.
    /// It costs no request. `None` means that an upload is worth a try.
    pub(crate) fn still_too_large(&self, uid: &str) -> Option<StoreError> {
        let size = match lock(self.oversized.get()?).get(uid)? {
            Oversized { refused: true, .. } => return Some(StoreError::MessageTooLarge),
            Oversized { size, .. } => *size,
        };
        let connection = read(self.connection()?);
        let limit = connection.as_ref()?.client().session().max_size_upload()?;
        (size > limit).then_some(StoreError::Client(Error::TooLarge { size, limit }))
    }

    /// Remembers a queued append that was too large, as `refusal` says. Returns
    /// whether this is the first refusal since the start of the process.
    pub(crate) fn note_too_large(&self, uid: &str, size: u64, refusal: &StoreError) -> bool {
        let refused = matches!(refusal, StoreError::MessageTooLarge);
        let noted = Oversized { size, refused };
        self.oversized
            .get()
            .is_some_and(|known| lock(known).insert(uid.to_owned(), noted).is_none())
    }

    /// Sets if the user wants to see a folder. This is the write of
    /// `subscribe_folder_sync` and `unsubscribe_folder_sync` of
    /// `CamelSubscribable`.
    ///
    /// It takes a read lock like the writes above, but it keeps the lock
    /// across the request. Then it also edits the held folder listing. This
    /// edit is not for cache performance: it gives the answer to a different
    /// question.
    ///
    /// Camel declares `folder_is_subscribed` as *non-blocking*, and Evolution
    /// calls it once for each folder when it draws the tree. Thus only the
    /// listing can answer it. If the listing did not change, Evolution shows
    /// the old subscription state again.
    ///
    /// The edit uses [`Arc::make_mut`]. Thus a caller that walks a tree it got
    /// earlier continues on that same, unchanged tree. A `CamelFolderInfo`
    /// forest is copied from a borrowed tree, and the tree must not change
    /// during that copy.
    ///
    /// If no listing exists yet, nothing is added. Otherwise the tree has only
    /// the one mailbox that the write named, which is an account with one
    /// folder.
    ///
    /// The state of the listing does not change, intentionally. The write
    /// changed the account, so the next refresh finds a change and reads the
    /// tree again: one listing more than necessary. The alternative is a store
    /// that makes a state string that the server did not send, and asks
    /// `Mailbox/changes` from it.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`FolderTree::merge_shared`]). `Mailbox/set` is
    /// a method call under one `accountId`, so this subscribes under
    /// `owner`, the account that owns the mailbox, instead of this store's
    /// own (ROADMAP item 179(d)). `None` names this store's own account,
    /// which is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone ([`FolderTree::owning_account`])
    /// then finds the wrong account. The caller already holds the folder it
    /// found in the tree, which knows its own `account_id` directly.
    pub fn set_subscribed(
        &self,
        mailbox: &Id,
        owner: Option<&Id>,
        subscribed: bool,
    ) -> Result<(), StoreError> {
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let connection = read(connection);
        let sync = connection.as_ref().ok_or(StoreError::Disconnected)?;
        let account = owner.cloned().unwrap_or_else(|| sync.account_id().clone());
        tracing::debug!(
            mailbox_id = mailbox.as_str(),
            subscribed,
            "setting folder subscription"
        );
        if let Err(failure) = self.retried(sync, || {
            sync.set_subscribed_as(&account, mailbox, subscribed)
        }) {
            tracing::debug!(
                mailbox_id = mailbox.as_str(),
                subscribed,
                ?failure,
                "setting folder subscription failed"
            );
            return Err(failure.into());
        }

        // Edit only after the server accepted, and while the connection that
        // it used is still current. This is the ordering rule of the
        // `folders` field.
        if let Some(folders) = self.folder_listing()
            && let Some(listing) = write(folders).as_mut()
        {
            Arc::make_mut(&mut listing.tree).set_subscribed(mailbox, subscribed);
            listing.generation = listing.generation.wrapping_add(1);
        }
        tracing::debug!(
            mailbox_id = mailbox.as_str(),
            subscribed,
            "set folder subscription"
        );
        Ok(())
    }

    /// Creates a folder. This is the write of `create_folder_sync`.
    ///
    /// It locks the same as [`JmapStore::set_subscribed`]. It edits the held
    /// listing for a stronger reason: Camel gives the returned folder to the
    /// folder tree of Evolution and then opens it by path. The open uses the
    /// listing. Without the edit, the user sees a folder that the store
    /// refuses to open until the account refreshes.
    ///
    /// `parent` is the folder above the new one. It is a full folder, not an
    /// id, because the path of the result comes from the path of the parent.
    /// [`MailSync::create_folder`] makes that path.
    ///
    /// If no listing exists yet, nothing is added, and the state of the
    /// listing does not change. [`JmapStore::set_subscribed`] gives the
    /// reasons for both.
    ///
    /// `parent` can be a folder of a shared account merged into this
    /// store's folder tree ([`FolderTree::merge_shared`]). `Mailbox/set` is
    /// a method call under one `accountId`, so a new child of a shared
    /// folder must be created in the parent's own account, not this
    /// store's (ROADMAP item 179(d)). `parent`'s own
    /// [`FolderInfo::account_id`] already names that account; no
    /// [`FolderTree::owning_account`] lookup is needed, unlike
    /// [`Self::set_subscribed`], which only has a mailbox id to resolve.
    pub fn create_folder(
        &self,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<FolderInfo, StoreError> {
        let account = parent.and_then(|parent| parent.account_id.clone());
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let connection = read(connection);
        let sync = connection.as_ref().ok_or(StoreError::Disconnected)?;
        let account = account.unwrap_or_else(|| sync.account_id().clone());
        tracing::debug!(
            parent_id = parent.map(|p| p.id.as_str()),
            name,
            "creating mail folder"
        );
        let created = match self.retried(sync, || sync.create_folder_as(&account, parent, name)) {
            Ok(created) => created,
            Err(failure) => {
                tracing::debug!(
                    parent_id = parent.map(|p| p.id.as_str()),
                    name,
                    ?failure,
                    "creating mail folder failed"
                );
                return Err(failure.into());
            }
        };

        // Edit only after the server created the folder, and while the
        // connection that it used is still current. This is the ordering rule
        // of the `folders` field.
        if let Some(folders) = self.folder_listing()
            && let Some(listing) = write(folders).as_mut()
        {
            Arc::make_mut(&mut listing.tree).insert(created.clone());
            listing.generation = listing.generation.wrapping_add(1);
        }
        tracing::debug!(folder_id = created.id.as_str(), name, "created mail folder");
        Ok(created)
    }

    /// Deletes a folder. This is the write of `delete_folder_sync`.
    ///
    /// It is the opposite of [`JmapStore::create_folder`] in all aspects, also
    /// in the reason for the listing edit. Without the edit, Camel can open a
    /// folder that the account does not have.
    ///
    /// It takes a mailbox id, not a path. The caller got the folder from a
    /// listing, and a rename by a different client can make that path
    /// incorrect.
    ///
    /// `mailbox` can be a mailbox of a shared account merged into this
    /// store's folder tree ([`FolderTree::merge_shared`]). `Mailbox/set` is
    /// a method call under one `accountId`, so this deletes under `owner`,
    /// the account that owns the mailbox, instead of this store's own
    /// (ROADMAP item 179(d)). `None` names this store's own account, which
    /// is the usual case.
    ///
    /// The caller gives the owner; this does not look it up by mailbox id,
    /// for the reason [`Self::search`] gives: a mailbox id is unique in one
    /// account only, and a lookup by id alone ([`FolderTree::owning_account`])
    /// then finds the wrong account.
    pub fn delete_folder(&self, mailbox: &Id, owner: Option<&Id>) -> Result<(), StoreError> {
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let connection = read(connection);
        let sync = connection.as_ref().ok_or(StoreError::Disconnected)?;
        let account = owner.cloned().unwrap_or_else(|| sync.account_id().clone());
        tracing::debug!(mailbox_id = mailbox.as_str(), "deleting mail folder");
        match self.retried(sync, || sync.delete_folder_as(&account, mailbox)) {
            Ok(()) => {}
            // An earlier delete whose answer was lost, or a different client,
            // removed the folder. The user has the result that they asked for.
            Err(SyncError::NoSuchFolder(_)) => {
                tracing::debug!(mailbox_id = mailbox.as_str(), "mail folder was gone");
            }
            Err(failure) => {
                tracing::debug!(
                    mailbox_id = mailbox.as_str(),
                    ?failure,
                    "deleting mail folder failed"
                );
                return Err(failure.into());
            }
        }

        // As above: edit only after the server accepted.
        if let Some(folders) = self.folder_listing()
            && let Some(listing) = write(folders).as_mut()
        {
            Arc::make_mut(&mut listing.tree).remove(mailbox);
            listing.generation = listing.generation.wrapping_add(1);
        }
        tracing::debug!(mailbox_id = mailbox.as_str(), "deleted mail folder");
        Ok(())
    }

    /// Renames and moves a folder. This is the write of `rename_folder_sync`.
    ///
    /// It locks and orders the same as the two writes above, and edits the
    /// held listing for their reason. There is one more reason: a rename also
    /// changes the path of each folder *below* it, and Camel opens a folder by
    /// its path. Without the edit, `get_folder_sync` finds nothing for the new
    /// paths, and finds old folders for the old paths.
    ///
    /// `folder` is a full folder, not an id, because both parts are necessary.
    /// The write uses the id. The result uses the folder if the listing cannot
    /// supply one. `parent` is a full folder for the reason that
    /// [`JmapStore::create_folder`] gives: the path of the result comes from
    /// the path of the parent.
    ///
    /// The result is the folder as the listing now has it, with all its
    /// subfolders. `camel_store_folder_renamed` sends this folder, and
    /// Evolution walks its children.
    ///
    /// The listing can be empty, for example if a disconnect cleared it after
    /// the caller found the folder. Then the result is the given folder at its
    /// new path, without children: only the tree edit knows their paths. This
    /// result is incomplete, not wrong, and the account is listed again.
    ///
    /// `folder` can be a mailbox of a shared account merged into this
    /// store's folder tree ([`FolderTree::merge_shared`]); its own
    /// [`FolderInfo::account_id`] names that account, so the rename goes
    /// there instead of this store's own (ROADMAP item 179(d)), the same
    /// way [`Self::create_folder`] uses `parent`'s.
    pub fn rename_folder(
        &self,
        folder: &FolderInfo,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<FolderInfo, StoreError> {
        let connection = self.connection().ok_or(StoreError::Disconnected)?;
        let connection = read(connection);
        let sync = connection.as_ref().ok_or(StoreError::Disconnected)?;
        let account = folder
            .account_id
            .clone()
            .unwrap_or_else(|| sync.account_id().clone());
        tracing::debug!(
            mailbox_id = folder.id.as_str(),
            parent_id = parent.map(|p| p.id.as_str()),
            name,
            "renaming mail folder"
        );
        let path = match self.retried(sync, || {
            sync.rename_folder_as(&account, &folder.id, parent, name)
        }) {
            Ok(path) => path,
            Err(failure) => {
                tracing::debug!(
                    mailbox_id = folder.id.as_str(),
                    name,
                    ?failure,
                    "renaming mail folder failed"
                );
                return Err(failure.into());
            }
        };

        // Edit only after the server accepted, and while the connection that
        // it used is still current. This is the ordering rule of the
        // `folders` field.
        let renamed = self.folder_listing().and_then(|folders| {
            let mut folders = write(folders);
            let listing = folders.as_mut()?;
            let tree = Arc::make_mut(&mut listing.tree);
            tree.rename(&folder.id, &path, name);
            listing.generation = listing.generation.wrapping_add(1);
            listing.tree.find(&path).cloned()
        });

        let result = renamed.unwrap_or_else(|| FolderInfo {
            path: path.clone(),
            display_name: name.to_owned(),
            children: Vec::new(),
            ..folder.clone()
        });
        tracing::debug!(
            mailbox_id = folder.id.as_str(),
            path = result.path.as_str(),
            name,
            "renamed mail folder"
        );
        Ok(result)
    }

    /// The held folder listing, if there is one. It makes no request and
    /// needs no connection.
    ///
    /// [`JmapStore::folders`] answers the same question for a caller that can
    /// block, and lists the account if it has no listing. This function is
    /// for a caller that cannot block. Camel declares `folder_is_subscribed`
    /// of `CamelSubscribable` as non-blocking, and Evolution calls it once for
    /// each folder when it draws the tree. A request there stops the UI thread
    /// once for each row.
    ///
    /// Thus `None` is a valid answer ("no information about this account
    /// yet"), not a problem to correct.
    pub fn held_folders(&self) -> Option<Arc<FolderTree>> {
        let folders = self.folder_listing()?;
        let listing = read(folders);
        listing.as_ref().map(|listing| Arc::clone(&listing.tree))
    }

    /// Drops the folder listing. The two operations that make the listing
    /// incorrect for the account call this while they hold the connection
    /// lock.
    fn forget_folders(&self) {
        if let Some(folders) = self.folder_listing() {
            *write(folders) = None;
        }
    }

    /// An instance outside the GObject type system: zeroed parent bytes and
    /// initialised slots. This is the result of `instance_init` without the
    /// GObject.
    ///
    /// This is for tests, and it is necessary. Camel makes a store through
    /// `camel_session_add_service`, which needs a `CamelSession`. In
    /// Evolution, that is an `EMailSession` over a source registry on the
    /// session bus.
    ///
    /// Use only the slots of the result. The parent bytes are a valid bit
    /// pattern (each field is a pointer or an integer, and NULL is a valid
    /// pointer), but they are not a GObject. Passing them to a Camel function
    /// is undefined behaviour.
    #[cfg(feature = "testing")]
    pub fn detached() -> Box<Self> {
        // SAFETY: each field of the parent is a pointer or an integer, for
        // which all zero is a valid value. An all-zero `Slot` is its
        // documented empty state.
        let store: Box<Self> = unsafe { zeroed_box() };
        store.connection.init(RwLock::new(None));
        store.folders.init(RwLock::new(None));
        store.push.init(Mutex::new(None));
        store.refresher.init(Mutex::new(None));
        store.persisted.init(Mutex::new(0));
        store.transition.init(Mutex::new(()));
        store.oversized.init(Mutex::new(HashMap::new()));
        store.unfinished_transfers.init(Mutex::default());
        store.unlisted_arrivals.init(Mutex::default());
        store.junk_turn.init(Mutex::new(()));
        store.own_writes.init(Mutex::default());
        store
    }

    /// The Rust view of a `CamelStore *` from Camel.
    ///
    /// # Safety
    ///
    /// `store` must be NULL or point at an instance of this type. Camel calls
    /// the vfuncs of a class only on instances of that class, so a vfunc
    /// argument satisfies this. Check any other pointer with
    /// `G_TYPE_CHECK_INSTANCE_TYPE` first.
    pub unsafe fn borrow<'a>(store: *mut CamelStore) -> Option<&'a Self> {
        // SAFETY: the doc comment above gives the same contract.
        unsafe { dispatched_borrow(store) }
    }

    /// The connection slot. It is `None` on an instance before its
    /// `instance_init` or after its `finalize`.
    fn connection(&self) -> Option<&RwLock<Option<Arc<MailSync>>>> {
        self.connection.get()
    }

    /// The folder listing slot, with the same condition.
    fn folder_listing(&self) -> Option<&RwLock<Option<Listing>>> {
        self.folders.get()
    }
}

/// Writes `json` to `path` if `refresh_id` is newer than the id in `persisted`,
/// and then keeps `refresh_id` there.
///
/// The lock covers the write, so two writes cannot finish in the wrong order.
/// It is not the `folders` lock, so a slow disk does not stop a listing.
fn write_newest_tree(persisted: &Mutex<u64>, refresh_id: u64, path: &std::path::Path, json: &str) {
    use std::os::unix::fs::PermissionsExt;

    let mut newest = lock(persisted);
    if refresh_id <= *newest {
        return;
    }
    if let Some(directory) = path.parent() {
        let _ = std::fs::create_dir_all(directory);
        let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
    }
    let written = path
        .to_str()
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))
        .and_then(|path| crate::cache::write_through_rename(path, json.as_bytes()));
    match written {
        Ok(()) => *newest = refresh_id,
        Err(_) => tracing::debug!("writing the folder tree cache failed"),
    }
}

/// The store as the service that the vfuncs of [`crate::service`] connect.
///
/// The three methods forward to the inherent methods above. The vfuncs need
/// only the part that the store shares with the transport. A `folders` slot
/// that [`JmapStore::store_connection`] clears is specific to the store, so
/// the trait does not name it.
///
// SAFETY: `JmapStore` is the instance struct of the type that `store_type`
// registers. That type derives from `CamelOfflineStore`, which derives from
// `CamelStore`, which derives from `CamelService`.
unsafe impl Connected for JmapStore {
    fn hold_connection(&self, sync: MailSync, superseded: &dyn Fn() -> bool) -> bool {
        self.store_connection_unless(sync, superseded)
    }

    fn release_connection(&self, superseded: &dyn Fn() -> bool) -> bool {
        self.drop_connection_unless(superseded).is_some()
    }

    fn holds_connection(&self) -> bool {
        self.is_connected()
    }
}

/// The class struct, with the same layout rule as the instance struct. It
/// adds no fields: `class_init` writes the overrides into the inherited
/// `CamelStoreClass` and `CamelServiceClass` vtables. But the type needs its
/// own class, not `CamelOfflineStoreClass`, as the location of the overrides.
#[repr(C)]
pub struct JmapStoreClass {
    parent_class: CamelOfflineStoreClass,
}

// SAFETY: both structs are #[repr(C)] and start with the CamelOfflineStore
// instance and class structs. tests/layout.rs of eds-sys checks those layouts
// against `g_type_query`. CamelOfflineStore derives from CamelStore, which
// derives from CamelService, which derives from GObject.
unsafe impl ObjectSubclass for JmapStore {
    /// `CamelJmapStore`, not `JmapStore`: all stores of Camel have the name
    /// `Camel<Protocol>Store`. A user sees the type name in a GObject warning
    /// about an incorrect store type.
    const NAME: &'static CStr = c"CamelJmapStore";
    type Instance = JmapStore;
    type Class = JmapStoreClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { camel_offline_store_get_type() }
    }

    fn interfaces() -> Vec<InterfaceDecl> {
        // `CamelSubscribable` has three vfuncs and no properties, and Camel
        // gives no default for them. This is different from
        // `CamelNetworkSettings` of the settings class. If the type claims
        // this interface and does not fill its vtable, each subscription
        // method calls through NULL. [`crate::subscribe`] fills it.
        vec![InterfaceDecl::filled_by::<Subscribable>()]
    }

    fn class_init_types() -> Vec<GType> {
        // Register the settings type before this type, not in the class
        // initialiser. `class_init` runs under the GLib class-initialisation
        // lock, and it cannot take the registration lock without an inverted
        // lock order.
        vec![settings_type()]
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // This sets the class that `camel_service_ref_settings` instantiates
        // when the service has no settings object. It is also the class that
        // the account editor of Evolution and
        // `e_source_camel_configure_service` configure. The inherited value is
        // `CamelOfflineSettings`, which has no server. Thus this line connects
        // a JMAP account to a host.
        //
        let service = class.cast::<CamelServiceClass>();
        // SAFETY: the class starts with CamelOfflineStoreClass, which derives
        // from CamelStoreClass, which derives from CamelServiceClass. This is
        // the contract above.
        unsafe { (*service).settings_type = settings_type() };

        // Name, connect, authenticate and disconnect. They are in
        // `crate::service`, not here: Camel splits one connect operation
        // across three slots for its re-prompt loop, and one file shows it
        // as one operation.
        // SAFETY: as above.
        unsafe { crate::service::install_vfuncs::<Self>(service) };

        // The folder listing. `CamelStore` leaves `get_folder_info_sync`
        // NULL, and `camel_store_get_folder_info_sync` does not call a store
        // that did not fill it. Without this line, the account has no folders
        // and shows a runtime warning.
        //
        // SAFETY: the class starts with CamelOfflineStoreClass, which starts
        // with CamelStoreClass. This is the contract above.
        unsafe { crate::folders::install_vfuncs(class.cast::<CamelStoreClass>()) };

        // The three vfuncs that create, delete and rename folders. They have
        // their own module, not `crate::folders`: that module answers
        // questions about the folders, and these vfuncs change them.
        //
        // SAFETY: as above.
        unsafe { crate::manage::install_vfuncs(class.cast::<CamelStoreClass>()) };

        // The folders for an offline sync: all folders when the user asks to
        // keep all of them on the disk.
        //
        // SAFETY: the class starts with CamelOfflineStoreClass. This is the
        // contract above.
        unsafe { crate::offline_sync::install_vfuncs(class.cast::<CamelOfflineStoreClass>()) };

        // The shareable folders, for the share menu of the configuration
        // module. That module reads the property, not the Rust fields.
        //
        // SAFETY: the class derives from GObjectClass. This is the contract above.
        unsafe { crate::shareable::install_property(class.cast::<GObjectClass>()) };
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: `instance` points at a zeroed instance struct of this type,
        // and a zeroed `Slot` is empty.
        unsafe {
            (*instance).connection.init(RwLock::new(None));
            (*instance).folders.init(RwLock::new(None));
            (*instance).push.init(Mutex::new(None));
            (*instance).refresher.init(Mutex::new(None));
            (*instance).persisted.init(Mutex::new(0));
            (*instance).transition.init(Mutex::new(()));
            (*instance).oversized.init(Mutex::new(HashMap::new()));
            (*instance).unfinished_transfers.init(Mutex::default());
            (*instance).unlisted_arrivals.init(Mutex::default());
            (*instance).junk_turn.init(Mutex::new(()));
            (*instance).own_writes.init(Mutex::default());
            (*instance).row_paths.init(Mutex::default());
        };

        // On a JMAP account, trash and junk are mailboxes of the account, not
        // searches on local flags. `CamelStore` starts each store with
        // `CAMEL_STORE_VTRASH | CAMEL_STORE_VJUNK`. With these bits,
        // `camel_store_get_folder_info_sync` adds `.#evolution/Trash` and
        // `.#evolution/Junk` to each listing.
        //
        // A provider that keeps these bits and overrides the two getters (see
        // [`crate::folders`]) shows two trash and two junk folders. One pair is
        // real, and one pair is a view of flags that no other client shares.
        // Clear them here, not per account: RFC 8621 gives a mailbox a role,
        // so this is a fact of the protocol, not a setting.
        //
        // Set `CAMEL_STORE_SUPPORTS_INITIAL_SETUP` for the opposite reason. It
        // advertises the vfunc that [`crate::folders`] installs. Without it,
        // the account wizard of Evolution never calls `initial_setup_sync`.
        //
        // All other bits stay as Camel set them. This includes
        // `CAN_EDIT_FOLDERS`, which [`crate::manage`] supports.
        //
        // SAFETY: the `instance_init` of the parent already ran (GObject
        // initialises from base to derived). Thus this is a `CamelStore` with
        // private data, which is all that the two calls use.
        unsafe {
            let store = instance.cast::<CamelStore>();
            let flags = (camel_store_get_flags(store) & !(CAMEL_STORE_VTRASH | CAMEL_STORE_VJUNK))
                | CAMEL_STORE_SUPPORTS_INITIAL_SETUP;
            camel_store_set_flags(store, flags);
        };
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // Clear push first, before the connection and all other fields. The
        // push slot holds a thread that can call this instance, and the clear
        // stops and joins that thread. Camel does not always call
        // `disconnect_sync` before it drops a store: a service that never
        // connected is finalized without it. Thus this code, not
        // `disconnect_sync`, makes sure that the pump stops.
        //
        // SAFETY: the instance is in finalization, so nothing can still reach
        // it, and no borrow from `get` is alive.
        unsafe {
            (*instance).push.clear();
            (*instance).refresher.clear();
        };
        // SAFETY: as above. Without this, the connection (and its socket)
        // lives longer than the account, and the folder listing leaks too.
        unsafe {
            (*instance).connection.clear();
            (*instance).folders.clear();
            (*instance).persisted.clear();
            (*instance).transition.clear();
            (*instance).oversized.clear();
            (*instance).unfinished_transfers.clear();
            (*instance).unlisted_arrivals.clear();
            (*instance).junk_turn.clear();
            (*instance).own_writes.clear();
            (*instance).row_paths.clear();
        };
    }
}

/// Registers the store type, or returns it if it is already registered.
///
/// The registration is static, unlike the EDS backend types: a Camel provider
/// is not a `GTypeModule`. Camel loads the module with dlopen and never
/// closes it. The provider struct keeps a pointer to these `GType`s
/// permanently. Thus no unload can unregister a dynamic type. A type that
/// *can* unload here is one that Camel can still try to instantiate.
pub fn store_type() -> GType {
    register_static::<JmapStore>()
}

/// The store type if this process registered it, or `None`. This does not
/// register the type.
///
/// Another module of the same build can use this to recognise a JMAP store.
/// A registration there would give the type the class functions of that
/// module, and the provider would then use them.
pub fn registered_store_type() -> Option<GType> {
    // SAFETY: the name is a NUL-terminated string.
    let gtype = unsafe { g_type_from_name(<JmapStore as ObjectSubclass>::NAME.as_ptr()) };
    (gtype != 0).then_some(gtype)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::write_newest_tree;

    /// Two listings write the cache file outside the `folders` lock. The
    /// older listing can reach the write last, and must not replace the
    /// newer tree.
    #[test]
    fn an_older_listing_does_not_replace_a_newer_tree_on_disk() {
        let directory = std::env::temp_dir().join(format!(
            "jmap-mail-store-unit-{}-older-listing",
            std::process::id()
        ));
        let path = directory.join("folder-tree.json");
        let persisted = Mutex::new(0);

        write_newest_tree(&persisted, 2, &path, "{\"newer\":true}");
        write_newest_tree(&persisted, 1, &path, "{\"older\":true}");

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\"newer\":true}",
            "the older listing replaced the newer tree"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
