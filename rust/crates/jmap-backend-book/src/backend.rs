// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `EBookMetaBackend` subclass implementing EDS address book vfuncs.
//!
//! Bridges instance and class structs to [`ops`], managing connection and push lifecycles.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};
use std::time::Duration;

use eds_sys::{
    E_CACHE_IS_ONLINE, E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT,
    E_CLIENT_ERROR_REPOSITORY_OFFLINE, E_CONFLICT_RESOLUTION_FAIL,
    E_CONFLICT_RESOLUTION_KEEP_LOCAL, E_CONTACT_ADDRESS, E_CONTACT_ADDRESS_HOME,
    E_CONTACT_ADDRESS_LABEL_HOME, E_CONTACT_ADDRESS_LABEL_OTHER, E_CONTACT_ADDRESS_LABEL_WORK,
    E_CONTACT_ADDRESS_OTHER, E_CONTACT_ADDRESS_WORK, E_CONTACT_ANNIVERSARY, E_CONTACT_ASSISTANT,
    E_CONTACT_BIRTH_DATE, E_CONTACT_BLOG_URL, E_CONTACT_CALENDAR_URI, E_CONTACT_CATEGORIES,
    E_CONTACT_CATEGORY_LIST, E_CONTACT_EMAIL, E_CONTACT_EMAIL_1, E_CONTACT_EMAIL_2,
    E_CONTACT_EMAIL_3, E_CONTACT_EMAIL_4, E_CONTACT_FAMILY_NAME, E_CONTACT_FILE_AS,
    E_CONTACT_FREEBUSY_URL, E_CONTACT_FULL_NAME, E_CONTACT_GIVEN_NAME, E_CONTACT_HOMEPAGE_URL,
    E_CONTACT_IM_AIM, E_CONTACT_IM_AIM_HOME_1, E_CONTACT_IM_AIM_HOME_2, E_CONTACT_IM_AIM_HOME_3,
    E_CONTACT_IM_AIM_WORK_1, E_CONTACT_IM_AIM_WORK_2, E_CONTACT_IM_AIM_WORK_3,
    E_CONTACT_IM_GADUGADU, E_CONTACT_IM_GADUGADU_HOME_1, E_CONTACT_IM_GADUGADU_HOME_2,
    E_CONTACT_IM_GADUGADU_HOME_3, E_CONTACT_IM_GADUGADU_WORK_1, E_CONTACT_IM_GADUGADU_WORK_2,
    E_CONTACT_IM_GADUGADU_WORK_3, E_CONTACT_IM_GOOGLE_TALK, E_CONTACT_IM_GOOGLE_TALK_HOME_1,
    E_CONTACT_IM_GOOGLE_TALK_HOME_2, E_CONTACT_IM_GOOGLE_TALK_HOME_3,
    E_CONTACT_IM_GOOGLE_TALK_WORK_1, E_CONTACT_IM_GOOGLE_TALK_WORK_2,
    E_CONTACT_IM_GOOGLE_TALK_WORK_3, E_CONTACT_IM_GROUPWISE, E_CONTACT_IM_GROUPWISE_HOME_1,
    E_CONTACT_IM_GROUPWISE_HOME_2, E_CONTACT_IM_GROUPWISE_HOME_3, E_CONTACT_IM_GROUPWISE_WORK_1,
    E_CONTACT_IM_GROUPWISE_WORK_2, E_CONTACT_IM_GROUPWISE_WORK_3, E_CONTACT_IM_ICQ,
    E_CONTACT_IM_ICQ_HOME_1, E_CONTACT_IM_ICQ_HOME_2, E_CONTACT_IM_ICQ_HOME_3,
    E_CONTACT_IM_ICQ_WORK_1, E_CONTACT_IM_ICQ_WORK_2, E_CONTACT_IM_ICQ_WORK_3, E_CONTACT_IM_JABBER,
    E_CONTACT_IM_JABBER_HOME_1, E_CONTACT_IM_JABBER_HOME_2, E_CONTACT_IM_JABBER_HOME_3,
    E_CONTACT_IM_JABBER_WORK_1, E_CONTACT_IM_JABBER_WORK_2, E_CONTACT_IM_JABBER_WORK_3,
    E_CONTACT_IM_MATRIX, E_CONTACT_IM_MATRIX_HOME_1, E_CONTACT_IM_MATRIX_HOME_2,
    E_CONTACT_IM_MATRIX_HOME_3, E_CONTACT_IM_MATRIX_WORK_1, E_CONTACT_IM_MATRIX_WORK_2,
    E_CONTACT_IM_MATRIX_WORK_3, E_CONTACT_IM_MSN, E_CONTACT_IM_MSN_HOME_1, E_CONTACT_IM_MSN_HOME_2,
    E_CONTACT_IM_MSN_HOME_3, E_CONTACT_IM_MSN_WORK_1, E_CONTACT_IM_MSN_WORK_2,
    E_CONTACT_IM_MSN_WORK_3, E_CONTACT_IM_SKYPE, E_CONTACT_IM_SKYPE_HOME_1,
    E_CONTACT_IM_SKYPE_HOME_2, E_CONTACT_IM_SKYPE_HOME_3, E_CONTACT_IM_SKYPE_WORK_1,
    E_CONTACT_IM_SKYPE_WORK_2, E_CONTACT_IM_SKYPE_WORK_3, E_CONTACT_IM_YAHOO,
    E_CONTACT_IM_YAHOO_HOME_1, E_CONTACT_IM_YAHOO_HOME_2, E_CONTACT_IM_YAHOO_HOME_3,
    E_CONTACT_IM_YAHOO_WORK_1, E_CONTACT_IM_YAHOO_WORK_2, E_CONTACT_IM_YAHOO_WORK_3,
    E_CONTACT_MANAGER, E_CONTACT_NAME, E_CONTACT_NICKNAME, E_CONTACT_NOTE, E_CONTACT_OFFICE,
    E_CONTACT_ORG, E_CONTACT_ORG_UNIT, E_CONTACT_PHONE_ASSISTANT, E_CONTACT_PHONE_BUSINESS,
    E_CONTACT_PHONE_BUSINESS_2, E_CONTACT_PHONE_BUSINESS_FAX, E_CONTACT_PHONE_CALLBACK,
    E_CONTACT_PHONE_CAR, E_CONTACT_PHONE_COMPANY, E_CONTACT_PHONE_HOME, E_CONTACT_PHONE_HOME_2,
    E_CONTACT_PHONE_HOME_FAX, E_CONTACT_PHONE_ISDN, E_CONTACT_PHONE_MOBILE, E_CONTACT_PHONE_OTHER,
    E_CONTACT_PHONE_OTHER_FAX, E_CONTACT_PHONE_PAGER, E_CONTACT_PHONE_PRIMARY,
    E_CONTACT_PHONE_RADIO, E_CONTACT_PHONE_TELEX, E_CONTACT_PHONE_TTYTDD, E_CONTACT_PHOTO,
    E_CONTACT_ROLE, E_CONTACT_SPOUSE, E_CONTACT_TEL, E_CONTACT_TITLE, E_CONTACT_UID,
    E_CONTACT_VIDEO_URL, E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_LOCALLY_MODIFIED,
    E_SOURCE_AUTHENTICATION_UNKNOWN, EBackend, EBookBackend, EBookBackendSync, EBookCache,
    EBookMetaBackend, EBookMetaBackendClass, ECache, EConflictResolution, EContact, EContactField,
    ENamedParameters, ESourceAuthenticationResult, GTlsCertificateFlags, e_backend_get_online,
    e_backend_get_source, e_book_backend_get_registry, e_book_backend_notify_complete,
    e_book_backend_notify_error, e_book_backend_notify_remove, e_book_backend_notify_update,
    e_book_backend_schedule_custom_operation, e_book_backend_set_writable,
    e_book_cache_get_contact, e_book_cache_get_contact_extra, e_book_cache_put_contact,
    e_book_cache_remove_contact, e_book_cache_set_contact_extra, e_book_meta_backend_dup_sync_tag,
    e_book_meta_backend_get_type, e_book_meta_backend_inline_local_photos_sync,
    e_book_meta_backend_ref_cache, e_book_meta_backend_refresh_sync,
    e_book_meta_backend_remove_contact_sync, e_book_meta_backend_schedule_refresh,
    e_book_meta_backend_set_sync_tag, e_cache_get_filename, e_cache_get_offline_state,
    e_cache_lock, e_cache_unlock, e_client_error_create, e_contact_field_name, e_contact_get_const,
    e_util_generate_uid,
};
use gio_sys::{GCancellable, g_cancellable_cancel, g_cancellable_is_cancelled, g_cancellable_new};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, GType, g_clear_error, g_error_free, g_free, g_propagate_error,
    gboolean, gchar, gpointer, guint16, guint32,
};
use gobject_sys::{GParamSpec, g_object_ref, g_object_unref, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::cancel::observe;
use jmap_backend_core::deleted_creates::{self, DeletedCreate};
use jmap_backend_core::editions::Editions;
use jmap_backend_core::error::{
    cstring_lossy, fail_bool, fail_invalid, message_cstring, set_raw_gerror, visible_text,
};
use jmap_backend_core::instance::Slot;
#[cfg(feature = "testing")]
use jmap_backend_core::instance::zeroed_box;
use jmap_backend_core::invoke::wait_for_queued;
use jmap_backend_core::marshal::{dup_string, read_string, take_string};
pub use jmap_backend_core::meta::MetaState;
use jmap_backend_core::oauth2::{access_token, source_uses_oauth2};
use jmap_backend_core::origin;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::{lock, read};
use jmap_backend_core::push::{self, PushRefresh};
use jmap_backend_core::refused_uploads::{self, ClientSave, Pending, RefusedSave};
use jmap_backend_core::retry::retry_on_authentication_failure;
use jmap_backend_core::saved_answer::{SavedAnswer, SavedMatch};
use jmap_backend_core::session_news;
use jmap_backend_core::source::{backend_source, destination_address};
use jmap_backend_core::subclass::{self, ObjectSubclass};
use jmap_backend_core::trampoline::{guard, guard_bool};
use jmap_book_sync::{
    BookSync, ContactInfo, CreateAttempt, SyncError, content_key, edit_base, is_other_contact,
    is_other_than_member, own_uid, with_edits,
};
use jmap_client::Credentials;

use crate::capabilities;
use crate::connect::{self, ACCEPTED_AUTH_RESULT, write_auth_result};
use crate::create_attempts::{self, ImportedContacts, OnlineCreates, Row};
use crate::held_updates;
use crate::marshal::{self, ListMember};
use crate::ops::{self, Outcome};

/// The JMAP address book backend type.
#[repr(C)]
pub struct JmapBookBackend {
    /// Parent GObject instance.
    parent: EBookMetaBackend,
    /// Connection and push lifecycle state.
    pub state: MetaState<BookSync>,
    /// Whether a push refresh is in the queue and has not started.
    refresh_queued: AtomicBool,
    /// Monotonic counter incremented whenever a refresh fetches server state.
    refresh_generation: AtomicU64,
    /// The cancellable of the push refreshes in the queue and in work.
    refresh_cancel: Slot<Mutex<Option<RefreshCancel>>>,
    /// The server copy of the last save, for the load that follows it.
    saved_answer: Slot<SavedAnswer>,
    /// The online creates that ended with no usable answer.
    online_creates: Slot<OnlineCreates>,
    /// The contacts that an import made, and the lists of the same file.
    imported: Slot<ImportedContacts>,
    /// Held during the create of an offline contact, so that two threads do not create it.
    creates: Slot<Mutex<()>>,
    /// The texts of the offline saves of this process.
    editions: Slot<Mutex<Editions>>,
}

/// A reference to the cancellable that stops the push refreshes.
struct RefreshCancel(Owned<GCancellable>);

// SAFETY: a `GCancellable` is made for use from all threads, and its reference count is atomic.
unsafe impl Send for RefreshCancel {}

/// Class struct for [`JmapBookBackend`].
#[repr(C)]
pub struct JmapBookBackendClass {
    pub parent_class: EBookMetaBackendClass,
}

impl Deref for JmapBookBackend {
    type Target = MetaState<BookSync>;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl JmapBookBackend {
    /// Detached instance for tests without requiring a running D-Bus registry daemon.
    #[cfg(feature = "testing")]
    pub fn detached() -> Box<Self> {
        // SAFETY: Parent fields are pointers or integers with valid all-zero states.
        // An all-zero `Slot` represents the documented empty state.
        let backend: Box<Self> = unsafe { zeroed_box() };
        backend.state.session.init(RwLock::new(None));
        backend.state.push.init(Mutex::new(None));
        backend.refresh_cancel.init(Mutex::new(None));
        backend.saved_answer.init(SavedAnswer::default());
        backend.online_creates.init(OnlineCreates::default());
        backend.imported.init(ImportedContacts::default());
        backend.creates.init(Mutex::new(()));
        backend.editions.init(Mutex::default());
        backend
    }

    /// Inspects the live connection under a read lock; for testing only.
    #[cfg(feature = "testing")]
    pub fn inspect_connection<R>(&self, f: impl FnOnce(&BookSync) -> R) -> Option<R> {
        let session = self.session()?;
        let guard = read(session);
        guard.as_ref().map(f)
    }

    /// Whether a push refresh is in the queue and has not started; for testing only.
    #[cfg(feature = "testing")]
    pub fn push_refresh_is_queued(&self) -> bool {
        self.refresh_queued.load(Ordering::Acquire)
    }

    /// Whether a slot of the instance still owns a value; for testing only.
    #[cfg(feature = "testing")]
    pub fn owns_data(&self) -> bool {
        // Name each field, so that a new slot does not compile until it is here.
        let Self {
            parent: _,
            state,
            refresh_queued: _,
            refresh_generation: _,
            refresh_cancel,
            saved_answer,
            online_creates,
            imported,
            creates,
            editions,
        } = self;
        state.session.get().is_some()
            || state.push.get().is_some()
            || refresh_cancel.get().is_some()
            || saved_answer.get().is_some()
            || online_creates.get().is_some()
            || imported.get().is_some()
            || creates.get().is_some()
            || editions.get().is_some()
    }

    /// Stops the push refreshes that run or wait in the queue.
    ///
    /// EDS cancels only the refresh that it scheduled itself.
    fn cancel_push_refresh(&self) {
        let Some(slot) = self.refresh_cancel.get() else {
            return;
        };
        let cancel = {
            let mut guard = lock(slot);
            let cancel = guard.take();
            if cancel.is_some() {
                // EDS drops a cancelled operation that did not start, so that operation cannot clear the flag.
                self.refresh_queued.store(false, Ordering::Release);
            }
            cancel
        };
        // Cancel after the guard drops: the handlers of the cancellable run in this call.
        if let Some(cancel) = cancel {
            tracing::debug!("stopping the push refresh of the address book");
            // SAFETY: a live cancellable, which `cancel` owns.
            unsafe { g_cancellable_cancel(cancel.0.as_ptr()) };
        }
    }

    /// The connection slot, or `None` on an instance whose `instance_init` has
    /// not run or whose `finalize` already has.
    fn session(&self) -> Option<&RwLock<Option<BookSync>>> {
        self.state.session.get()
    }
}

// SAFETY: Structs are #[repr(C)] and lead with EBookMetaBackend structs. EBookMetaBackend derives from GObject.
unsafe impl ObjectSubclass for JmapBookBackend {
    const NAME: &'static CStr = c"EBookBackendJmap";
    type Instance = JmapBookBackend;
    type Class = JmapBookBackendClass;

    fn parent_type() -> GType {
        // SAFETY: No arguments; EDS type system initialises itself.
        unsafe { e_book_meta_backend_get_type() }
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: `class` points to a freshly allocated class struct; slots are in the parent class struct.
        let vfuncs = unsafe { &mut (*class).parent_class };
        vfuncs.connect_sync = Some(connect_sync);
        vfuncs.disconnect_sync = Some(disconnect_sync);
        vfuncs.list_existing_sync = Some(list_existing_sync);
        vfuncs.get_changes_sync = Some(get_changes_sync);
        vfuncs.load_contact_sync = Some(load_contact_sync);
        vfuncs.save_contact_sync = Some(save_contact_sync);
        vfuncs.remove_contact_sync = Some(remove_contact_sync);
        // Wrap EBookBackendSync write vfuncs so a concurrent refresh cannot be
        // overwritten by a save that loaded an older server version before locking.
        vfuncs.parent_class.create_contacts_sync = Some(create_contacts_sync);
        vfuncs.parent_class.modify_contacts_sync = Some(modify_contacts_sync);
        vfuncs.parent_class.remove_contacts_sync = Some(remove_contacts_sync);
        // Override EBookBackendClass::impl_get_backend_property for supported-fields and required-fields.
        vfuncs.parent_class.parent_class.impl_get_backend_property = Some(get_backend_property);
        // Hold the view updates of a refresh until EDS releases the cache.
        vfuncs.parent_class.parent_class.impl_notify_update = Some(notify_update);
        // Override EBackendClass::get_destination_address using account authentication host.
        vfuncs
            .parent_class
            .parent_class
            .parent_class
            .get_destination_address = Some(get_destination_address);
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: `instance` points to a zeroed instance struct, and a zeroed Slot is empty.
        unsafe { (*instance).state.session.init(RwLock::new(None)) };
        // SAFETY: as above.
        unsafe { (*instance).state.push.init(Mutex::new(None)) };
        // SAFETY: as above.
        unsafe { (*instance).refresh_cancel.init(Mutex::new(None)) };
        // SAFETY: as above.
        unsafe {
            (*instance).saved_answer.init(SavedAnswer::default());
            (*instance).online_creates.init(OnlineCreates::default());
            (*instance).imported.init(ImportedContacts::default());
        }
        // SAFETY: as above.
        unsafe {
            (*instance).creates.init(Mutex::new(()));
            (*instance).editions.init(Mutex::default());
        }
        // SAFETY: a live instance and a handler with the signature of `notify`.
        // GObject removes the handler when it finalizes the instance.
        unsafe {
            g_signal_connect_data(
                instance.cast(),
                c"notify::online".as_ptr(),
                gcallback(
                    online_changed
                        as unsafe extern "C" fn(*mut EBackend, *mut GParamSpec, gpointer),
                ),
                ptr::null_mut(),
                None,
                0,
            );
        }
        // SAFETY: a live instance and a handler with the signature of `refresh-completed`.
        // GObject removes the handler when it finalizes the instance.
        unsafe {
            g_signal_connect_data(
                instance.cast(),
                c"refresh-completed".as_ptr(),
                gcallback(
                    refresh_completed as unsafe extern "C" fn(*mut EBookMetaBackend, gpointer),
                ),
                ptr::null_mut(),
                None,
                0,
            );
        }
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // Stop push thread first before clearing the session to avoid callbacks during finalize.
        // SAFETY: Instance is finalizing; no borrows handed out by get remain alive.
        unsafe { (*instance).state.push.clear() };
        // SAFETY: Drops the connection and closes the socket during finalization.
        unsafe { (*instance).state.session.clear() };
        // SAFETY: as above. No operation of the instance is left to cancel.
        unsafe { (*instance).refresh_cancel.clear() };
        // SAFETY: as above.
        unsafe { (*instance).saved_answer.clear() };
        // SAFETY: as above.
        unsafe {
            (*instance).online_creates.clear();
            (*instance).imported.clear();
            (*instance).creates.clear();
            (*instance).editions.clear();
        };
    }
}

/// Returns the parent `EBookMetaBackendClass` for chaining up vfuncs.
pub fn parent_class() -> Option<&'static EBookMetaBackendClass> {
    // SAFETY: Forwarded to parent_class helper.
    unsafe {
        subclass::parent_class::<EBookMetaBackendClass>(
            <JmapBookBackend as ObjectSubclass>::parent_type(),
        )
    }
}

// ---------------------------------------------------------------------------
// the vfunc slots

unsafe extern "C" fn connect_sync(
    meta_backend: *mut EBookMetaBackend,
    credentials: *const ENamedParameters,
    out_auth_result: *mut ESourceAuthenticationResult,
    // Certificate out-parameters are unused; transport errors report TLS failures directly.
    _out_certificate_pem: *mut *mut gchar,
    _out_certificate_errors: *mut GTlsCertificateFlags,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Valid instance pointer, valid or NULL parameters, and writable out-parameters.
    unsafe {
        guard_bool("connect_sync", error, || {
            let Some(backend) = instance(meta_backend) else {
                return fail_offline(error);
            };

            let source = e_backend_get_source(meta_backend.cast());
            if !source.is_null() && jmap_config::ended_share::read(source).is_some() {
                tracing::debug!("the share ended; keeping the address book offline");
                backend.stop_push();
                backend.drop_connection();
                write_auth_result(out_auth_result, E_SOURCE_AUTHENTICATION_UNKNOWN);
                jmap_backend_core::error::set_gerror(
                    error,
                    &jmap_client::Error::Unreachable(
                        "this address book is no longer shared with you".to_owned(),
                    ),
                );
                return GFALSE;
            }

            // EDS calls this whenever it suspects the connection is gone,
            // including when it is not. Re-opening a live one would drop a
            // socket other threads are mid-request on.
            if backend.is_connected() {
                tracing::debug!("reusing existing address book connection");
                write_auth_result(out_auth_result, ACCEPTED_AUTH_RESULT);
                return GTRUE;
            }

            let Some(open) =
                connect::connect(source, credentials, cancellable, out_auth_result, error)
            else {
                return GFALSE;
            };

            tracing::debug!(
                account_id = open.sync.account_id().as_str(),
                address_book_id = open.sync.address_book_id().as_str(),
                writable = open.writable,
                "address book backend connected"
            );
            // Connection must be stored before starting push to avoid race with incoming refresh.
            backend.install_connection(
                open.sync,
                |sync| start_push(meta_backend, sync),
                |sync| push::authorization_headers(sync.client()),
            );
            // Mark backend writable on EBookBackend according to its server rights.
            e_book_backend_set_writable(
                meta_backend.cast(),
                if open.writable { GTRUE } else { GFALSE },
            );
            GTRUE
        })
    }
}

unsafe extern "C" fn disconnect_sync(
    meta_backend: *mut EBookMetaBackend,
    _cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: as `connect_sync`.
    unsafe {
        guard_bool("disconnect_sync", error, || {
            // Clean up push subscription first, then drop connection.
            // Do not stop the push refresh here: a refresh that waits for the
            // credentials of a sign-in continues after this disconnect.
            if let Some(backend) = instance(meta_backend) {
                let unsubscribed = backend.stop_push();
                let dropped = backend.drop_connection();
                tracing::debug!(dropped, unsubscribed, "address book backend disconnected");
            }
            GTRUE
        })
    }
}

unsafe extern "C" fn list_existing_sync(
    meta_backend: *mut EBookMetaBackend,
    out_new_sync_tag: *mut *mut gchar,
    out_existing_objects: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: as `connect_sync`.
    unsafe {
        with_connection(
            "list_existing_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                let list = |earlier: &dyn Fn(&str) -> Option<String>| {
                    ops::list_existing(sync, earlier, out_new_sync_tag, out_existing_objects, error)
                };
                let listed = with_cached_extra(meta_backend, cancellable, None, |cached| {
                    Some(list(&|uid| latest_version(cached, uid)))
                })
                .unwrap_or_else(|| list(&|_| None));
                if listed != GFALSE {
                    if let Some(backend) = instance(meta_backend) {
                        backend.refresh_generation.fetch_add(1, Ordering::AcqRel);
                    }
                    if !out_existing_objects.is_null() {
                        keep_cached_versions(meta_backend, *out_existing_objects, cancellable);
                    }
                }
                listed
            },
        )
    }
}

/// Whose rows the cache has at the start of a refresh.
enum Rows {
    OfThisServer,
    /// They were of another server. The refresh must list everything.
    Forgotten,
    /// They are of another server, and some have an offline change. The next upload
    /// drops these changes, so this refresh must do nothing.
    Wait,
}

/// Compares the server of the rows in the cache with the server of `sync`.
///
/// The user can change the server of an account, and EDS keeps the cache. The ids
/// and the sync tag of the old server can also be valid on the new one.
///
/// # Safety
///
/// `meta_backend` must be a live backend, and this thread must hold the write lock of its cache.
unsafe fn settle_origin(meta_backend: *mut EBookMetaBackend, sync: &BookSync) -> Rows {
    guard("settle_origin", Rows::OfThisServer, || {
        let now = origin::of_client(sync.client(), sync.account_id());
        // SAFETY: the contract of this function. The cache is a reference that this function owns.
        unsafe {
            let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
                return Rows::OfThisServer;
            };
            let cache = cache.as_ptr().cast();
            let known = origin_of_rows(meta_backend);
            let other = origin::is_other(known.as_deref(), &now);
            if other && !refused_uploads::not_sent(cache).is_empty() {
                return Rows::Wait;
            }
            if other {
                tracing::info!(
                    "the account has a different server now, so the cache is listed again"
                );
                e_book_meta_backend_set_sync_tag(meta_backend, ptr::null());
                origin::expect(cache, &now);
                if let Some(imported) = instance(meta_backend).and_then(|it| it.imported.get()) {
                    imported.forget();
                }
            } else {
                origin::record(cache, &now);
            }
            if other {
                Rows::Forgotten
            } else {
                Rows::OfThisServer
            }
        }
    })
}

/// The server of the rows in the cache of `meta_backend`, for [`origin::is_other`].
///
/// # Safety
///
/// `meta_backend` must be a live backend.
unsafe fn origin_of_rows(meta_backend: *mut EBookMetaBackend) -> Option<String> {
    guard("origin_of_rows", None, || {
        // SAFETY: the contract of this function. The cache is a reference that this function owns.
        unsafe {
            let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
            origin::of_rows(cache.as_ptr().cast(), || {
                take_string(e_book_meta_backend_dup_sync_tag(meta_backend))
                    .is_some_and(|tag| !tag.is_empty())
            })
        }
    })
}

#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn get_changes_sync(
    meta_backend: *mut EBookMetaBackend,
    last_sync_tag: *const gchar,
    is_repeat: gboolean,
    out_new_sync_tag: *mut *mut gchar,
    out_repeat: *mut gboolean,
    out_created_objects: *mut *mut GSList,
    out_modified_objects: *mut *mut GSList,
    out_removed_objects: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // EDS calls this with the cache write lock held, and holds it until the refresh ends.
    held_updates::start(meta_backend as usize);
    guard("mark_pending_again", (), || {
        // SAFETY: a live backend; the call gives a new reference or NULL.
        if let Some(cache) = unsafe { Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) }
        {
            // SAFETY: a live cache.
            unsafe { refused_uploads::mark_pending_again(cache.as_ptr().cast(), |_| Vec::new()) };
        }
    });
    let mut list_instead = false;
    // SAFETY: as `connect_sync`.
    unsafe {
        let reported = with_connection(
            "get_changes_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                list_instead = false;
                match settle_origin(meta_backend, sync) {
                    Rows::OfThisServer => {}
                    Rows::Forgotten => {
                        if let Some(cache) =
                            Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))
                        {
                            deleted_creates::forget_all(cache.as_ptr().cast());
                        }
                        list_instead = true;
                        return GTRUE;
                    }
                    Rows::Wait => return GTRUE,
                }
                if let Err(failure) = remove_deleted_creates(meta_backend, sync) {
                    set_raw_gerror(error, ops::to_gerror(&failure));
                    return GFALSE;
                }
                // The changes below then include these lists.
                if let Some(imported) = instance(meta_backend).and_then(|it| it.imported.get()) {
                    complete_lists(imported, sync);
                }
                match ops::get_changes(
                    sync,
                    last_sync_tag,
                    out_new_sync_tag,
                    out_repeat,
                    out_created_objects,
                    out_modified_objects,
                    out_removed_objects,
                    error,
                ) {
                    Outcome::Reported => {
                        if let Some(backend) = instance(meta_backend) {
                            backend.refresh_generation.fetch_add(1, Ordering::AcqRel);
                        }
                        if !out_modified_objects.is_null() && !(*out_modified_objects).is_null() {
                            let list = *out_modified_objects;
                            *out_modified_objects =
                                with_cached_extra(meta_backend, cancellable, list, |cached| {
                                    let list = marshal::drop_cached(list, cached);
                                    marshal::keep_versions(list, cached);
                                    list
                                });
                        }
                        GTRUE
                    }
                    Outcome::Failed => GFALSE,
                    Outcome::ListInstead => {
                        list_instead = true;
                        GTRUE
                    }
                }
            },
        );
        let lists = [
            out_created_objects,
            out_modified_objects,
            out_removed_objects,
        ];
        if !list_instead {
            keep_rows_not_sent(meta_backend, lists);
            return reported;
        }
        // The parent lists the address book when the changes cannot be calculated.
        // It takes the connect lock of EDS. A sign-in holds that lock and waits for
        // the session lock, so chain up only after `with_connection` released it.
        let Some(chain_up) = parent_class().and_then(|class| class.get_changes_sync) else {
            return fail_offline(error);
        };
        let listed = chain_up(
            meta_backend,
            last_sync_tag,
            is_repeat,
            out_new_sync_tag,
            out_repeat,
            out_created_objects,
            out_modified_objects,
            out_removed_objects,
            cancellable,
            error,
        );
        if listed != GFALSE && !out_created_objects.is_null() {
            guard("keep_pending_edits", (), || {
                *out_created_objects =
                    keep_pending_edits(meta_backend, *out_created_objects, cancellable);
            });
        }
        keep_rows_not_sent(meta_backend, lists);
        listed
    }
}

/// Removes the rows with an offline change that no upload sent yet from `lists`.
///
/// A push refresh uploads nothing. Without this, the server copy replaces the
/// change of the user, and the user gets no message.
///
/// # Safety
///
/// `meta_backend` must be a live backend. Each of `lists` must be NULL or point
/// to an out-parameter of `get_changes_sync`: NULL or a valid list of infos.
unsafe fn keep_rows_not_sent(meta_backend: *mut EBookMetaBackend, lists: [*mut *mut GSList; 3]) {
    guard("keep_rows_not_sent", (), || {
        // SAFETY: the contract of this function.
        unsafe {
            let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
                return;
            };
            let not_sent = refused_uploads::not_sent(cache.as_ptr().cast());
            if not_sent.is_empty() {
                return;
            }
            for list in lists {
                if let Some(list) = list.as_mut() {
                    *list = marshal::drop_uids(*list, &not_sent);
                }
            }
        }
    });
}

/// Removes the server copies from `created` that would replace a waiting offline edit.
///
/// The parent reports each row with an offline change as new on the server. A
/// copy that the user edited offline stays, unless the server has a newer version.
///
/// # Safety
///
/// `created` must be NULL or a list of the parent `get_changes_sync`; the other
/// pointers obey the contract of that vfunc.
unsafe fn keep_pending_edits(
    meta_backend: *mut EBookMetaBackend,
    created: *mut GSList,
    cancellable: *mut GCancellable,
) -> *mut GSList {
    // SAFETY: a live backend, a valid list, and the UID strings of that list.
    unsafe {
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return created;
        };
        with_cached_extra(meta_backend, cancellable, created, |cached| {
            marshal::drop_cached(created, |uid| {
                let state = e_cache_get_offline_state(
                    cache.as_ptr().cast(),
                    uid,
                    cancellable,
                    ptr::null_mut(),
                );
                (state == E_OFFLINE_STATE_LOCALLY_MODIFIED)
                    .then(|| cached(uid))
                    .flatten()
            })
        })
    }
}

unsafe extern "C" fn load_contact_sync(
    meta_backend: *mut EBookMetaBackend,
    uid: *const gchar,
    extra: *const gchar,
    out_contact: *mut *mut EContact,
    out_extra: *mut *mut gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: as `connect_sync`.
    unsafe {
        with_connection(
            "load_contact_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| match saved_answer_state(meta_backend, uid, extra) {
                SavedMatch::Fresh => {
                    ops::load_saved_contact(sync, uid, extra, false, out_contact, out_extra, error)
                }
                SavedMatch::Stale => {
                    ops::load_saved_contact(sync, uid, extra, true, out_contact, out_extra, error)
                }
                SavedMatch::Other => {
                    ops::load_contact(sync, uid, extra, out_contact, out_extra, error)
                }
            },
        )
    }
}

#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn save_contact_sync(
    meta_backend: *mut EBookMetaBackend,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    contact: *mut EContact,
    extra: *const gchar,
    _opflags: guint32,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: as `connect_sync`. `cache` is a reference that this function owns.
    unsafe {
        let mut named_members = NamedMembers::default();
        let is_new = overwrite_existing == GFALSE;
        let named = guard_bool("name_members_by_server_id", error, || {
            match name_members_by_server_id(meta_backend, contact, is_new, cancellable, error) {
                Ok(named) => named_members = named,
                Err(()) => return GFALSE,
            }
            GTRUE
        });
        if named == GFALSE {
            return GFALSE;
        }
        let row = guard("cached_row", None, || {
            let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
            let uid = marshal::contact_uid(contact)?;
            let pending = refused_uploads::pending(cache.as_ptr().cast(), &uid);
            let creates = match pending {
                Some(Pending::Created) => lock_creates(meta_backend),
                _ => None,
            };
            Some((cache, uid, pending, creates))
        });
        let (row, _creates) = match row {
            Some((cache, uid, pending, creates)) => (Some((cache, uid, pending)), creates),
            None => (None, None),
        };
        let uploaded = guard("uploaded_contact", Uploaded::No, || match &row {
            Some((cache, uid, pending)) => {
                uploaded_contact(cache.as_ptr(), uid, *pending, overwrite_existing != GFALSE)
            }
            None => Uploaded::No,
        });
        // Read these before the save. A refresh can hold the cache lock after it.
        let (has_earlier_id, waits) = guard("read_import", (false, Vec::new()), || match &row {
            Some((cache, uid, pending))
                if overwrite_existing == GFALSE || *pending == Some(Pending::Created) =>
            {
                (
                    create_attempts::server_id(cache.as_ptr().cast(), uid).is_some(),
                    named_members.with_old_uids(members_to_wait_for(
                        cache.as_ptr(),
                        contact,
                        &named_members.known,
                    )),
                )
            }
            _ => (false, Vec::new()),
        });
        let is_uploaded = matches!(uploaded, Uploaded::As { .. });
        let base: Option<CString>;
        // The server does not know a contact that no upload brought to it.
        let (overwrite_existing, extra) = match uploaded {
            Uploaded::Dropped => {
                tracing::debug!("the offline contact has no row any more, so nothing waits");
                return GTRUE;
            }
            Uploaded::As { id, content } => {
                marshal::set_contact_uid(contact, &id);
                base = content.map(|content| cstring_lossy(&content));
                (
                    GTRUE,
                    base.as_ref().map_or(ptr::null(), |base| base.as_ptr()),
                )
            }
            Uploaded::No => match &row {
                Some((_, _, Some(Pending::Created))) => (GFALSE, extra),
                _ => (overwrite_existing, extra),
            },
        };
        let mut online_create = None;
        let attempt = match &row {
            Some((cache, uid, Some(Pending::Created))) if !is_uploaded => {
                guard("start_create_attempt", None, || {
                    let vcard = marshal::vcard_from_contact(contact);
                    Some(create_attempts::start(
                        cache.as_ptr(),
                        uid,
                        vcard.as_deref(),
                    ))
                })
            }
            Some((cache, _, None)) if overwrite_existing == GFALSE && !is_uploaded => {
                guard("start_online_create", None, || {
                    let vcard = marshal::vcard_from_contact(contact)?;
                    let content = content_key(&vcard)?;
                    let creates = instance(meta_backend)?.online_creates.get()?;
                    let mut attempt = creates.start(&content);
                    // The user deleted this contact before. The server can still have its card.
                    if let Some(own) = own_uid(&vcard)
                        && let Some(deleted) = deleted_creates::take(cache.as_ptr().cast(), &own)
                    {
                        attempt.again |= !deleted.sent.is_empty();
                        attempt.shown =
                            create_attempts::shown_beside(cache.as_ptr(), &deleted.sent);
                        attempt.sent = deleted.sent;
                    }
                    if attempt.again {
                        attempt.deleted = refused_uploads::deletions(cache.as_ptr().cast());
                        attempt.edited = refused_uploads::edits(cache.as_ptr().cast());
                    }
                    online_create = Some((creates, content));
                    Some(attempt)
                })
            }
            _ => None,
        }
        .unwrap_or_else(CreateAttempt::first);
        // Read it before the connection, because a refresh takes the two locks in this order.
        let of_rows = origin_of_rows(meta_backend);
        let mut refused = None;
        // A refused sign-in makes no card, so the second run of this does not look for one.
        let saved = with_connection(
            "save_contact_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                // The id can name a different object on the new server.
                if overwrite_existing != GFALSE
                    && origin::is_other(
                        of_rows.as_deref(),
                        &origin::of_client(sync.client(), sync.account_id()),
                    )
                {
                    let uid = row.as_ref().map_or("", |(_, uid, _)| uid.as_str());
                    refused = Some(RefusedSave::Deleted);
                    set_raw_gerror(error, ops::to_gerror(&SyncError::NotFound(uid.to_owned())));
                    return GFALSE;
                }
                let before = refresh_generation(meta_backend);
                let saved = ops::save_contact_as(
                    sync,
                    overwrite_existing,
                    conflict_resolution,
                    contact,
                    extra,
                    out_new_uid,
                    out_new_extra,
                    &attempt,
                    &named_members.known,
                    &mut refused,
                    error,
                );
                if saved != GFALSE {
                    note_saved_answer(meta_backend, out_new_uid, out_new_extra, before);
                    if !out_new_uid.is_null()
                        && let Some(uid) = read_string(*out_new_uid)
                    {
                        let row = row.as_ref().map(|(_, row, _)| row.as_str());
                        ClientSave::saved(uid, row);
                    }
                }
                saved
            },
        );
        if let Some((creates, content)) = &online_create
            && (saved != GFALSE || refused.is_some())
        {
            creates.finish(content);
        }
        // For a client save, `run_write_with_reconcile` does this after EDS stored the contact.
        if saved != GFALSE
            && !ClientSave::runs()
            && let Some(id) = out_new_uid.as_ref().and_then(|id| read_string(*id))
        {
            note_retry_uids(meta_backend, &[id]);
        }
        if overwrite_existing == GFALSE
            && saved != GFALSE
            && let Some((cache, uid, None)) = &row
        {
            guard("note_imported_contact", (), || {
                if let Some(id) = out_new_uid.as_ref().and_then(|id| read_string(*id)) {
                    if has_earlier_id {
                        create_attempts::note_server_id(cache.as_ptr().cast(), uid, &id);
                    }
                    note_imported(meta_backend, uid, id, waits.clone(), out_new_extra);
                }
            });
        }
        if saved == GFALSE
            && overwrite_existing != GFALSE
            && !is_uploaded
            && refused.is_none()
            && let Some((cache, uid, _)) = &row
        {
            guard("note_sent_update", (), || {
                note_sent_update(cache.as_ptr(), uid, contact);
            });
        }
        // A save of a row with no offline change does not wait for the cache here.
        let Some((cache, uid, Some(pending))) = row else {
            return saved;
        };
        let book_cache = cache.as_ptr();
        let cache = book_cache.cast();
        if saved != GFALSE {
            guard("note_uploaded_edition", (), || {
                note_uploaded_edition(meta_backend, &uid, contact);
            });
            guard("forget_refused_save", (), || {
                refused_uploads::forget(cache, &uid);
                if pending == Pending::Created {
                    let id = out_new_uid.as_ref().and_then(|id| read_string(*id));
                    create_attempts::finish(book_cache, &uid, id.as_deref());
                    if id.is_some()
                        && !ClientSave::runs()
                        && create_attempts::row(book_cache, &uid) == Row::Gone
                    {
                        // The user deleted the contact during the upload. With no new uid,
                        // EDS does not store the server copy, and the deletion goes on.
                        g_free((*out_new_uid).cast());
                        *out_new_uid = ptr::null_mut();
                    } else if let Some(id) = id {
                        note_imported(meta_backend, &uid, id, waits.clone(), out_new_extra);
                    }
                }
            });
            return saved;
        }
        if ClientSave::runs() {
            return saved;
        }
        // EDS stops the upload of the offline changes at a refusal, or drops the edit.
        match refused {
            Some(RefusedSave::Because(reason)) => {
                let kept = guard("keep_refused_save", false, || {
                    let Some(is_new) = refused_uploads::note(cache, &uid, pending, &reason) else {
                        return false;
                    };
                    if is_new {
                        let message = ops::save_refused(&display_name(contact, uid), &reason);
                        let message = message_cstring(&message);
                        e_book_backend_notify_error(meta_backend.cast(), message.as_ptr());
                    }
                    true
                });
                if kept {
                    // With no new uid, EDS leaves the row of the cache as it is.
                    g_clear_error(error);
                    return GTRUE;
                }
            }
            // The deletion of another client wins, as in a refresh.
            Some(RefusedSave::Deleted) if pending == Pending::Modified || is_uploaded => {
                let message = guard("drop_deleted_contact", None, || {
                    let message = ops::changed_after_deletion(&display_name(contact, uid));
                    let cstring = message_cstring(&message);
                    e_book_backend_notify_error(meta_backend.cast(), cstring.as_ptr());
                    Some(message)
                });
                if let Some(message) = message {
                    // At this error, EDS removes the row and goes on with the upload.
                    g_clear_error(error);
                    return fail_invalid(error, &message);
                }
            }
            _ => {}
        }
        saved
    }
}

/// Keeps the vCard of an update with no answer in the extra of the row `uid`.
///
/// The server can have the update. Then the next save compares with this vCard.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`, and `contact` a live `EContact`.
unsafe fn note_sent_update(cache: *mut EBookCache, uid: &str, contact: *mut EContact) {
    // SAFETY: the contract of this function. A refresh cannot write the extra under the lock.
    unsafe {
        let Some(stamped) = marshal::vcard_from_contact(contact) else {
            return;
        };
        let (vcard, stamp) = edit_base::unstamp(&stamped);
        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        if let Row::Waits {
            uploaded: Some(extra),
        } = create_attempts::row(cache, uid)
            && let Some(extra) = edit_base::with_sent(&extra, stamp.as_deref(), &vcard)
        {
            set_contact_extra(cache, uid, &extra);
        }
        e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);
    }
}

/// Sets the extra of the row `uid`. Returns whether the cache has it.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
unsafe fn set_contact_extra(cache: *mut EBookCache, uid: &str, extra: &str) -> bool {
    // SAFETY: a live cache and NUL-terminated strings.
    let stored = unsafe {
        e_book_cache_set_contact_extra(
            cache,
            cstring_lossy(uid).as_ptr(),
            cstring_lossy(extra).as_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };
    if stored == GFALSE {
        tracing::warn!("could not store the versions of a contact");
    }
    stored != GFALSE
}

/// What an earlier save did with a contact that the user added offline.
enum Uploaded {
    /// No save brought the contact to the server, or the contact is not an offline one.
    No,
    /// The server has the contact as `id`. `content` is what the row had then.
    As { id: String, content: Option<String> },
    /// The row is gone, so its upload has nothing to send.
    Dropped,
}

/// Finds out if a different thread uploaded the contact `uid` before this save.
///
/// EDS takes no lock, so the user can save a contact while its upload runs.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
unsafe fn uploaded_contact(
    cache: *mut EBookCache,
    uid: &str,
    pending: Option<Pending>,
    is_edit: bool,
) -> Uploaded {
    // SAFETY: the contract of this function.
    let (row, id) = unsafe {
        (
            create_attempts::row(cache, uid),
            create_attempts::server_id(cache.cast(), uid),
        )
    };
    match (row, id) {
        // A client that adds a contact has no row yet.
        (Row::Gone, _) if !is_edit && !ClientSave::runs() => Uploaded::Dropped,
        (Row::Gone, Some(id)) if is_edit => Uploaded::As { id, content: None },
        (
            Row::Waits {
                uploaded: content @ Some(_),
            },
            Some(id),
        ) if pending == Some(Pending::Created) => Uploaded::As { id, content },
        _ => Uploaded::No,
    }
}

/// Waits until no other thread creates an offline contact of this address book.
///
/// # Safety
///
/// `meta_backend` must be NULL or an instance of this type that outlives the guard.
unsafe fn lock_creates<'a>(meta_backend: *mut EBookMetaBackend) -> Option<MutexGuard<'a, ()>> {
    // SAFETY: the contract of this function.
    let backend = unsafe { instance(meta_backend) }?;
    backend.creates.get().map(lock)
}

/// What [`name_members_by_server_id`] did with the members of a list.
#[derive(Default)]
struct NamedMembers {
    /// The server ids that it put in.
    known: BTreeSet<String>,
    /// The old uid of each member that got a uid of its own, by the new uid.
    kept_apart: BTreeMap<String, String>,
}

impl NamedMembers {
    /// `members` with the uid that each contact has in its file.
    fn with_old_uids(&self, mut members: Vec<ListMember>) -> Vec<ListMember> {
        for member in &mut members {
            if let Some(old) = self.kept_apart.get(&member.uid) {
                member.uid.clone_from(old);
                member.is_unique = false;
            }
        }
        members
    }
}

/// Gives each member of the list `contact` the server id, if it names an earlier uid.
///
/// EDS uploads the offline changes in no useful order. Thus this creates a member
/// that the server does not have yet. The upload of that member then finds the card.
/// A member that the server refuses keeps its uid.
///
/// If the list `is_new`, a member from a file can have such a server id as the id of a
/// different contact in another account. That member gets a uid that names no contact.
///
/// An `Err` has its reason in `error`.
///
/// # Safety
///
/// As [`save_contact_sync`], and nothing else may use `contact`.
unsafe fn name_members_by_server_id(
    meta_backend: *mut EBookMetaBackend,
    contact: *mut EContact,
    is_new: bool,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<NamedMembers, ()> {
    // SAFETY: the contract of this function. `cache` is a reference that this function owns.
    unsafe {
        let uids = marshal::member_uids(contact);
        if uids.is_empty() {
            return Ok(NamedMembers::default());
        }
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return Ok(NamedMembers::default());
        };
        let members = marshal::list_members(contact);
        let mut new_uids = BTreeMap::new();
        for uid in uids {
            let pending = refused_uploads::pending(cache.as_ptr().cast(), &uid);
            let id = if pending == Some(Pending::Created) {
                let Ok(created) =
                    create_member(meta_backend, cache.as_ptr(), &uid, cancellable, error)
                else {
                    return Err(());
                };
                created
            } else if !create_attempts::is_shown(cache.as_ptr(), &uid) {
                let imported = instance(meta_backend).and_then(|it| it.imported.get());
                let is_right = |id: &String| {
                    // A file from another account can have used a short uid for a different contact.
                    !marshal::can_be_server_id(&uid)
                        || !members.iter().any(|one| {
                            one.uid == uid && names_other_person(cache.as_ptr(), id, one)
                        })
                };
                let ids = [
                    create_attempts::server_id(cache.as_ptr().cast(), &uid),
                    imported
                        .and_then(|imported| imported.server_id(&uid))
                        .filter(is_right),
                ];
                // A contact that the address book does not show was deleted.
                let id = ids
                    .into_iter()
                    .flatten()
                    .find(|id| create_attempts::is_shown(cache.as_ptr(), id));
                if id.is_none()
                    && let Some(imported) = imported
                {
                    imported.forget_contact(&uid);
                }
                id
            } else {
                // The uid is the server id of a contact in the cache.
                None
            };
            if let Some(id) = id {
                new_uids.insert(uid, id);
            }
        }
        let mut named = NamedMembers::default();
        let stays = |id: &&String| is_new && !new_uids.contains_key(*id);
        for (old, id) in new_uids.iter().filter(|(_, id)| stays(id)) {
            // The row of a contact whose upload just ended has the old uid.
            let has_row = create_attempts::row(cache.as_ptr(), id) != Row::Gone;
            let row = if has_row { id } else { old };
            let is_apart =
                |one: &ListMember| one.uid == *id && names_other_person(cache.as_ptr(), row, one);
            if members.iter().any(is_apart) {
                // The same text for each try, so that the next try finds the first one.
                let apart = format!("different-contact-{id}");
                named.kept_apart.insert(apart, id.clone());
            }
        }
        named.known.extend(new_uids.values().cloned());
        let apart = named.kept_apart.iter();
        new_uids.extend(apart.map(|(apart, id)| (id.clone(), apart.clone())));
        marshal::replace_member_uids(contact, &new_uids);
        Ok(named)
    }
}

/// Whether the contact `id` in the cache is a different person than the list member `member`.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
unsafe fn names_other_person(cache: *mut EBookCache, id: &str, member: &ListMember) -> bool {
    // SAFETY: the contract of this function.
    let known = unsafe { create_attempts::content(cache, id) };
    known.is_some_and(|known| is_other_than_member(&known, &member.named()))
}

/// The uid of each member in `members` that names a different person in the cache.
///
/// # Safety
///
/// As [`names_other_person`].
unsafe fn members_with_other_uid(
    cache: *mut EBookCache,
    members: &[ListMember],
) -> BTreeSet<String> {
    // SAFETY: the contract of this function.
    let is_other = |member: &&ListMember| unsafe {
        !member.is_unique && names_other_person(cache, &member.uid, member)
    };
    let others = members.iter().filter(is_other);
    others.map(|member| member.uid.clone()).collect()
}

/// The members of the new list `contact` that the server does not have.
///
/// `known_members` has server ids whose contacts can still be missing in the cache.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`, and `contact` NULL or a valid `EContact`.
unsafe fn members_to_wait_for(
    cache: *mut EBookCache,
    contact: *mut EContact,
    known_members: &BTreeSet<String>,
) -> Vec<ListMember> {
    // SAFETY: the contract of this function.
    unsafe {
        let mut members = marshal::list_members(contact);
        let others = members_with_other_uid(cache, &members);
        // The uid of a contact in the cache is its server id, so the list has that contact.
        members.retain(|member| {
            !known_members.contains(&member.uid)
                && (others.contains(&member.uid) || !create_attempts::is_shown(cache, &member.uid))
        });
        members
    }
}

/// Notes that the server gave the new contact `uid` the id `id`.
///
/// If the contact is a list, it waits for the contacts `waits`, and `extra` has its
/// text from the server. If it is the last one that a list waited for, this queues a
/// refresh, which completes the list.
///
/// # Safety
///
/// `meta_backend` must be NULL or a live instance of this type, and `extra` NULL or a
/// pointer to NULL or a string.
unsafe fn note_imported(
    meta_backend: *mut EBookMetaBackend,
    uid: &str,
    id: String,
    mut waits: Vec<ListMember>,
    extra: *mut *mut gchar,
) {
    // SAFETY: the contract of this function.
    unsafe {
        let Some(imported) = instance(meta_backend).and_then(|backend| backend.imported.get())
        else {
            return;
        };
        if !waits.is_empty()
            && let Some(vcard) = extra.as_ref().and_then(|extra| read_string(*extra))
        {
            marshal::note_kept_addresses(&vcard, &mut waits);
        }
        let is_complete = imported.wait(id.clone(), waits);
        if imported.note(uid.to_owned(), id) || is_complete {
            schedule_refresh(meta_backend.cast());
        }
    }
}

/// Completes the lists on the server whose contacts came later in the import.
fn complete_lists(imported: &ImportedContacts, sync: &BookSync) {
    for (list, members) in imported.take_found() {
        if let Err(error) = ops::name_members(sync, &list, &members) {
            tracing::warn!(list, %error, "could not add imported contacts to their contact list");
            if ops::can_succeed_later(&error) {
                imported.give_back(list, members);
            }
        }
    }
}

/// Creates the offline contact `uid` on the server, and gives its server id.
///
/// Gives `None` if the server refuses the contact. The upload of the contact then
/// tells the user. An `Err` has its reason in `error`.
///
/// # Safety
///
/// As [`save_contact_sync`], and `cache` must be the live cache of `meta_backend`.
unsafe fn create_member(
    meta_backend: *mut EBookMetaBackend,
    cache: *mut EBookCache,
    uid: &str,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Option<String>, ()> {
    // SAFETY: the contract of this function. This function owns `contact` and `new_uid`.
    unsafe {
        let _creates = lock_creates(meta_backend);
        // A row with no uploaded content waits, also if an earlier contact had its uid.
        if refused_uploads::pending(cache.cast(), uid) != Some(Pending::Created)
            || create_attempts::row(cache, uid) != (Row::Waits { uploaded: None })
        {
            return Ok(create_attempts::server_id(cache.cast(), uid));
        }
        let mut contact = ptr::null_mut();
        e_book_cache_get_contact(
            cache,
            cstring_lossy(uid).as_ptr(),
            GFALSE,
            &mut contact,
            cancellable,
            ptr::null_mut(),
        );
        let Some(contact) = Owned::from_raw(contact) else {
            // EDS removed the row after the checks above, because its upload ended.
            return Ok(create_attempts::server_id(cache.cast(), uid));
        };
        // EDS does the same before each save.
        let inlined = e_book_meta_backend_inline_local_photos_sync(
            meta_backend,
            contact.as_ptr(),
            cancellable,
            ptr::null_mut(),
        );
        if inlined == GFALSE || !marshal::member_uids(contact.as_ptr()).is_empty() {
            return Ok(None);
        }
        let sent = marshal::vcard_from_contact(contact.as_ptr());
        let mut attempt = create_attempts::start(cache, uid, sent.as_deref());
        let mut refused = None;
        let mut new_uid = ptr::null_mut();
        let saved = with_connection(
            "create_member",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                let saved = ops::save_contact_as(
                    sync,
                    GFALSE,
                    E_CONFLICT_RESOLUTION_FAIL,
                    contact.as_ptr(),
                    ptr::null(),
                    &mut new_uid,
                    ptr::null_mut(),
                    &attempt,
                    &BTreeSet::new(),
                    &mut refused,
                    error,
                );
                attempt.again = true;
                saved
            },
        );
        if saved != GFALSE {
            let id = take_string(new_uid);
            // The upload of the contact then edits this card and makes no second one.
            if id.is_some() {
                create_attempts::finish_with(cache, uid, id.as_deref(), sent.as_deref());
            }
            return Ok(id);
        }
        if refused.is_none() {
            return Err(());
        }
        g_clear_error(error);
        Ok(None)
    }
}

/// The name of `contact` for a message, or `uid` if the user can see no name.
///
/// # Safety
///
/// `contact` must be a live contact.
unsafe fn display_name(contact: *mut EContact, uid: String) -> String {
    // SAFETY: a live contact, which owns the string.
    let name = unsafe { read_string(e_contact_get_const(contact, E_CONTACT_FULL_NAME).cast()) };
    name.and_then(|name| visible_text(&name)).unwrap_or(uid)
}

#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn remove_contact_sync(
    meta_backend: *mut EBookMetaBackend,
    _conflict_resolution: EConflictResolution,
    uid: *const gchar,
    _extra: *const gchar,
    object: *const gchar,
    _opflags: guint32,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: as `connect_sync`.
    unsafe {
        let of_rows = origin_of_rows(meta_backend);
        let mut refused = None;
        let removed = with_connection(
            "remove_contact_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                // The id can name a different object on the new server.
                if origin::is_other(
                    of_rows.as_deref(),
                    &origin::of_client(sync.client(), sync.account_id()),
                ) {
                    let uid = read_string(uid).unwrap_or_default();
                    set_raw_gerror(error, ops::to_gerror(&SyncError::NotFound(uid)));
                    return GFALSE;
                }
                ops::remove_contact(sync, uid, &mut refused, error)
            },
        );
        // EDS stops the upload of the offline changes at a refusal, and then asks for no changes.
        if let Some(reason) = refused
            && removed == GFALSE
            && guard("restore_refused_removal", false, || {
                restore_refused_removal(meta_backend, uid, object, &reason, cancellable)
            })
        {
            g_clear_error(error);
            return GTRUE;
        }
        removed
    }
}

/// Puts the server copy of a contact back into the cache after the server
/// refused to delete it, and tells the user.
///
/// Does nothing and returns false unless the deletion waited in the cache for
/// this upload. Then `object` is the deleted contact.
///
/// # Safety
///
/// All pointers must satisfy the contract of `remove_contact_sync`.
unsafe fn restore_refused_removal(
    meta_backend: *mut EBookMetaBackend,
    uid: *const gchar,
    object: *const gchar,
    reason: &str,
    cancellable: *mut GCancellable,
) -> bool {
    // SAFETY: a live backend and valid or NULL strings, by the contract of this
    // function. `cache` and `contact` are references that this function owns.
    unsafe {
        let Some(uid_text) = read_string(uid) else {
            return false;
        };
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return false;
        };
        let state =
            e_cache_get_offline_state(cache.as_ptr().cast(), uid, cancellable, ptr::null_mut());
        if state != E_OFFLINE_STATE_LOCALLY_DELETED {
            return false;
        }
        reconcile_contacts(
            meta_backend,
            std::slice::from_ref(&uid_text),
            ptr::null_mut(),
            cancellable,
        );
        // The server copy replaces an earlier offline edit too.
        refused_uploads::forget(cache.as_ptr().cast(), &uid_text);
        let contact = read_string(object)
            .and_then(|vcard| Owned::from_raw(marshal::contact_from_vcard(&vcard)));
        let name = match contact {
            Some(contact) => display_name(contact.as_ptr(), uid_text),
            None => uid_text,
        };
        let message = message_cstring(&ops::removal_refused(&name, reason));
        e_book_backend_notify_error(meta_backend.cast(), message.as_ptr());
        true
    }
}

/// Wraps `EBookMetaBackend::create_contacts_sync` to reconcile if a refresh
/// ran concurrently with the create's unlocked save and load round trips.
///
/// EDS refuses a contact whose `UID` is in the cache, and the importer of Evolution
/// ignores that error. Thus such a contact gets a new `UID` (see [`with_free_uid`]).
unsafe extern "C" fn create_contacts_sync(
    backend: *mut EBookBackendSync,
    vcards: *const *const gchar,
    opflags: guint32,
    out_contacts: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Valid `EBookBackendSync` instance, NULL-terminated `vcards` array,
    // and valid or NULL out-parameters per `EBookBackendSyncClass` contract.
    unsafe {
        run_write_with_reconcile(
            "create_contacts_sync",
            backend,
            vcards,
            out_contacts,
            cancellable,
            error,
            |parent, vcards| {
                let renamed = marshal::with_changes(vcards, |vcard| {
                    with_free_uid(backend.cast(), vcard, cancellable)
                });
                let vcards = renamed.as_ref().map_or(vcards, marshal::VcardArray::as_ptr);
                parent
                    .create_contacts_sync
                    .map(|f| f(backend, vcards, opflags, out_contacts, cancellable, error))
            },
        )
    }
}

/// `vcard`, a contact from a file, with a new `UID` if its `UID` can name a different
/// contact in the cache. `None` if nothing changes.
///
/// A list then names each contact of the file by the new `UID` of that contact.
/// The new `UID` also lets EDS add a contact whose row is old, because another client
/// moved or deleted the contact on the server.
///
/// A copy from another address book has the stamp of its original there. The stamp names
/// no version of the new contact, so this removes it.
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type, and `cancellable` valid or NULL.
unsafe fn with_free_uid(
    meta_backend: *mut EBookMetaBackend,
    vcard: &str,
    cancellable: *mut GCancellable,
) -> Option<String> {
    // SAFETY: the contract of this function. This function owns `cache` and `contact`.
    unsafe {
        let backend = instance(meta_backend)?;
        let imported = backend.imported.get()?;
        let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
        let (vcard, stamp) = edit_base::unstamp(vcard);
        let contact = Owned::from_raw(marshal::contact_from_vcard(&vcard))?;
        // The new uid of a contact that waits for its upload, if it is the person of the member.
        let new_uid = |member: &ListMember| {
            let new = imported.new_uid(&member.uid)?;
            let waits = create_attempts::content(cache.as_ptr(), &new)?;
            (!is_other_than_member(&waits, &member.named())).then_some(new)
        };
        let members = members_to_wait_for(cache.as_ptr(), contact.as_ptr(), &BTreeSet::new());
        let new_uids: BTreeMap<String, String> = members
            .into_iter()
            .filter_map(|member| Some((member.uid.clone(), new_uid(&member)?)))
            .collect();
        marshal::replace_member_uids(contact.as_ptr(), &new_uids);
        let mut changed = stamp.is_some() || !new_uids.is_empty();
        // With an offline change or no answer from the server, the contact counts as one that is here.
        let is_gone = |id: &str| {
            let (mut gone, mut error) = (false, ptr::null_mut());
            if refused_uploads::pending(cache.as_ptr().cast(), id).is_none() {
                let ask = |sync: &BookSync, error| match sync.has_card(id) {
                    Ok(is_here) => {
                        gone = !is_here;
                        GTRUE
                    }
                    Err(failure) => fail_bool(error, &failure, ops::to_gerror),
                };
                with_connection("is_gone", meta_backend, cancellable, &mut error, ask);
                g_clear_error(&mut error);
            }
            gone
        };
        let uid = marshal::contact_uid(contact.as_ptr()).filter(|uid| {
            match create_attempts::content(cache.as_ptr(), uid) {
                Some(known) => is_other_contact(&known, &vcard) || is_gone(uid),
                // The contact can wait for its upload. If the server gives this id to a
                // different contact in the meantime, EDS replaces the row that waits.
                None => !backend.is_connected() && marshal::can_be_server_id(uid),
            }
        });
        if let Some(uid) = uid {
            let new = take_string(e_util_generate_uid())?;
            tracing::debug!(
                uid,
                new,
                "a new contact gets a UID that no other contact has"
            );
            marshal::set_contact_uid(contact.as_ptr(), &new);
            imported.rename(uid, new);
            changed = true;
        }
        if !changed {
            return None;
        }
        marshal::vcard_from_contact(contact.as_ptr())
    }
}

/// Wraps `EBookMetaBackend::modify_contacts_sync` to reconcile if a refresh
/// ran concurrently with the save's unlocked save and load round trips.
///
/// EDS refuses an edit of a contact that is not in the cache, thus see [`with_server_id`].
/// For an editor that was open during an upload, see [`vcard_after_upload`].
unsafe extern "C" fn modify_contacts_sync(
    backend: *mut EBookBackendSync,
    vcards: *const *const gchar,
    opflags: guint32,
    out_contacts: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Valid `EBookBackendSync` instance, NULL-terminated `vcards` array,
    // and valid or NULL out-parameters per `EBookBackendSyncClass` contract.
    unsafe {
        run_write_with_reconcile(
            "modify_contacts_sync",
            backend,
            vcards,
            out_contacts,
            cancellable,
            error,
            |parent, vcards| {
                let modify = parent.modify_contacts_sync?;
                let named = || {
                    marshal::with_changes(vcards, |vcard| {
                        with_server_id(backend.cast(), vcard)
                            .or_else(|| vcard_after_upload(backend.cast(), vcard))
                    })
                };
                let save = |named: &Option<marshal::VcardArray>| {
                    let vcards = named.as_ref().map_or(vcards, marshal::VcardArray::as_ptr);
                    if let Some(uid) = base_that_is_gone(backend.cast(), vcards) {
                        tracing::debug!(uid, "the cache does not keep the version of the edit");
                        let failure = SyncError::OutOfSync(uid);
                        set_raw_gerror(error, ops::to_gerror(&failure));
                        return GFALSE;
                    }
                    let mut editions = Vec::new();
                    let with_editions = marshal::with_changes(vcards, |vcard| {
                        let edition = take_string(e_util_generate_uid())?;
                        let named = edit_base::with_edition(vcard, "VCARD", &edition)?;
                        let contact = Owned::from_raw(marshal::contact_from_vcard(vcard))?;
                        editions.push((marshal::contact_uid(contact.as_ptr())?, edition));
                        Some(named)
                    });
                    let vcards = with_editions
                        .as_ref()
                        .map_or(vcards, marshal::VcardArray::as_ptr);
                    let ok = modify(backend, vcards, opflags, out_contacts, cancellable, error);
                    if ok != GFALSE {
                        guard("keep_edition", (), || {
                            for (uid, edition) in editions {
                                keep_edition(backend.cast(), &uid, edition, cancellable);
                            }
                        });
                    }
                    ok
                };
                let first = named();
                let ok = save(&first);
                if ok != GFALSE {
                    return Some(ok);
                }
                // An upload can replace the row before EDS looks for it.
                let second = named();
                if second == first {
                    return Some(ok);
                }
                g_clear_error(error);
                Some(save(&second))
            },
        )
    }
}

/// The id of a contact in `vcards`, if the cache does not keep the version that its editor showed.
///
/// The server save refuses such an edit. Offline, EDS would first put it in place of the row, and
/// the refused upload would then drop the earlier offline changes of the contact too.
///
/// # Safety
///
/// `meta_backend` must be a live instance, and `vcards` NULL or a NULL-terminated array of valid
/// strings.
unsafe fn base_that_is_gone(
    meta_backend: *mut EBookMetaBackend,
    vcards: *const *const gchar,
) -> Option<String> {
    let mut gone = None;
    // SAFETY: the contract of this function. `Owned` frees `cache` and `contact`.
    unsafe {
        let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
        let is_gone = |vcard: &str| {
            let stamp = edit_base::unstamp(vcard).1?;
            let contact = Owned::from_raw(marshal::contact_from_vcard(vcard))?;
            let uid = marshal::contact_uid(contact.as_ptr())?;
            let Row::Waits { uploaded } = create_attempts::row(cache.as_ptr(), &uid) else {
                return None;
            };
            let base = edit_base::base_for(uploaded.as_deref(), Some(&stamp));
            base.is_err().then_some(uid)
        };
        marshal::with_changes(vcards, |vcard| {
            gone = gone.take().or_else(|| is_gone(vcard));
            None
        });
    }
    gone
}

/// Keeps the vCard with the name `edition` that EDS stored in the row `uid`.
///
/// Online, EDS stores the vCard of the server, which has no edition.
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type, and `cancellable` valid or NULL.
unsafe fn keep_edition(
    meta_backend: *mut EBookMetaBackend,
    uid: &str,
    edition: String,
    cancellable: *mut GCancellable,
) {
    // SAFETY: the contract of this function. `Owned` frees `cache` and `contact`.
    unsafe {
        let Some(editions) = instance(meta_backend).and_then(|one| one.editions.get()) else {
            return;
        };
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return;
        };
        let mut contact = ptr::null_mut();
        e_book_cache_get_contact(
            cache.as_ptr(),
            cstring_lossy(uid).as_ptr(),
            GFALSE,
            &mut contact,
            cancellable,
            ptr::null_mut(),
        );
        let Some(contact) = Owned::from_raw(contact) else {
            return;
        };
        let name = |contact| edition_of(contact).map(|(_, name)| name);
        if name(contact.as_ptr()).as_deref() != Some(&edition) {
            return;
        }
        // EDS does the same before each save, and the file can go in the meantime.
        e_book_meta_backend_inline_local_photos_sync(
            meta_backend,
            contact.as_ptr(),
            cancellable,
            ptr::null_mut(),
        );
        let Some(vcard) = marshal::vcard_from_contact(contact.as_ptr()) else {
            return;
        };
        let (vcard, stamp) = edit_base::unstamp(&vcard);
        let extra = match create_attempts::row(cache.as_ptr(), uid) {
            Row::Waits { uploaded } => uploaded,
            Row::Gone => return,
        };
        let base = edit_base::base_for(extra.as_deref(), stamp.as_deref());
        let base = base.ok().flatten();
        let text = base.and_then(|base| with_edits(&base, &vcard));
        lock(editions).add(edition, uid.to_owned(), text.unwrap_or(vcard));
    }
}

/// The vCard of `contact` with no stamp, and the name of its edition.
///
/// # Safety
///
/// `contact` must be a live `EContact`.
unsafe fn edition_of(contact: *mut EContact) -> Option<(String, String)> {
    // SAFETY: the contract of this function.
    let (vcard, stamp) = edit_base::unstamp(&unsafe { marshal::vcard_from_contact(contact) }?);
    let edition = edit_base::edition_in(&stamp?)?.to_owned();
    Some((vcard, edition))
}

/// Notes that the server has the edition in `contact`, which an upload of the row `uid` sent.
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type, and `contact` a live `EContact`.
unsafe fn note_uploaded_edition(
    meta_backend: *mut EBookMetaBackend,
    uid: &str,
    contact: *mut EContact,
) {
    // SAFETY: the contract of this function.
    unsafe {
        let editions = instance(meta_backend).and_then(|one| one.editions.get());
        if let (Some(editions), Some((_, edition))) = (editions, edition_of(contact)) {
            lock(editions).uploaded(uid, &BTreeSet::from([edition]), uid);
        }
    }
}

/// `vcard`, an edit from an editor that was open during the upload of an offline change.
///
/// The stamp names the server version before that change. A field that the user sets back to
/// that version then looks like no edit. Thus the vCard that the editor showed goes into the
/// extra of the row, and the stamp of the result names it. `None` means "no change".
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type.
unsafe fn vcard_after_upload(meta_backend: *mut EBookMetaBackend, vcard: &str) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` frees `cache` and `contact`. A refresh
    // cannot write the extra under the lock.
    unsafe {
        let contact = Owned::from_raw(marshal::contact_from_vcard(vcard))?;
        let (plain, edition) = edition_of(contact.as_ptr())?;
        let (saved, id) = lock(instance(meta_backend)?.editions.get()?).on_server(&edition)?;
        // A file can have the stamp of a different contact.
        if marshal::contact_uid(contact.as_ptr())? != id {
            return None;
        }
        let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
        e_cache_lock(cache.as_ptr().cast(), E_CACHE_LOCK_WRITE);
        let mut stored = false;
        if let Row::Waits {
            uploaded: Some(extra),
        } = create_attempts::row(cache.as_ptr(), &id)
        {
            let extra = edit_base::with_base(&extra, &saved.text);
            stored = set_contact_extra(cache.as_ptr(), &id, &extra);
        }
        e_cache_unlock(cache.as_ptr().cast(), E_CACHE_UNLOCK_COMMIT);
        tracing::debug!(
            id,
            stored,
            "an editor was open during the upload of its contact"
        );
        stored.then(|| edit_base::stamp(&plain, "VCARD", &edit_base::revision_of(&saved.text)))
    }
}

/// `vcard`, an edit of a contact that the user added offline, with the server id as `UID`.
/// `None` if the row of the contact is still there, or if no upload replaced it.
///
/// The contact editor can stay open during the upload, and then still has the old `UID`.
/// The base of the edit is the oldest server version that the cache keeps, because the
/// upload made that version from the contact that the editor shows.
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type.
unsafe fn with_server_id(meta_backend: *mut EBookMetaBackend, vcard: &str) -> Option<String> {
    // A contact with a stamp has its server id already. A file can have used the same `UID`.
    let (vcard, None) = edit_base::unstamp(vcard) else {
        return None;
    };
    // SAFETY: the contract of this function. This function owns `cache` and `contact`.
    unsafe {
        let cache = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))?;
        let contact = Owned::from_raw(marshal::contact_from_vcard(&vcard))?;
        let uid = marshal::contact_uid(contact.as_ptr())?;
        if create_attempts::row(cache.as_ptr(), &uid) != Row::Gone {
            return None;
        }
        let id = create_attempts::server_id(cache.as_ptr().cast(), &uid)?;
        let mut shown = ptr::null_mut();
        e_book_cache_get_contact(
            cache.as_ptr(),
            cstring_lossy(&id).as_ptr(),
            GFALSE,
            &mut shown,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        // A row that waits for its deletion gives no contact.
        let shown = Owned::from_raw(shown)?;
        tracing::debug!(uid, id, "the edited contact has a server id now");
        let dir = cache_dir(cache.as_ptr());
        marshal::replace_lost_photos(contact.as_ptr(), shown.as_ptr(), dir.as_deref());
        marshal::set_contact_uid(contact.as_ptr(), &id);
        let edited = marshal::vcard_from_contact(contact.as_ptr())?;
        let versions = match create_attempts::row(cache.as_ptr(), &id) {
            Row::Waits { uploaded } => uploaded.map(|extra| edit_base::versions_of(&extra)),
            Row::Gone => None,
        };
        let base = match versions.unwrap_or_default().as_slice() {
            // The version of the upload can be gone. With this stamp, the save is out of sync.
            versions if versions.len() >= edit_base::KEPT => Some("gone".to_owned()),
            versions => versions.last().map(|first| edit_base::revision_of(first)),
        };
        Some(match base {
            Some(base) => edit_base::stamp(&edited, "VCARD", &base),
            None => edited,
        })
    }
}

/// Wraps `EBookMetaBackend::remove_contacts_sync`. For a new contact, EDS removes only
/// the row, so this function removes the card that an upload made in the meantime.
unsafe extern "C" fn remove_contacts_sync(
    backend: *mut EBookBackendSync,
    uids: *const *const gchar,
    opflags: guint32,
    out_removed_uids: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: a live backend, a NULL-terminated array and valid out-parameters, by the
    // contract of `EBookBackendSyncClass`.
    unsafe {
        guard_bool("remove_contacts_sync", error, || {
            let Some(parent) =
                parent_class().and_then(|class| class.parent_class.remove_contacts_sync)
            else {
                return fail_offline(error);
            };
            let mut new_contacts = new_contacts_in(backend.cast(), uids);
            let ok = parent(backend, uids, opflags, out_removed_uids, cancellable, error);
            let removed: Vec<String> = out_removed_uids.as_ref().map_or_else(Vec::new, |list| {
                std::iter::successors(list.as_ref(), |link| link.next.as_ref())
                    .filter_map(|link| read_string(link.data.cast()))
                    .collect()
            });
            new_contacts.retain(|contact| removed.contains(&contact.uid));
            let failure =
                remove_uploaded_contacts(backend.cast(), &new_contacts, opflags, cancellable);
            if failure.is_null() {
                return ok;
            }
            if ok == GFALSE {
                // The error of EDS stays.
                g_error_free(failure);
            } else {
                g_propagate_error(error, failure);
            }
            GFALSE
        })
    }
}

/// An offline contact before its deletion.
struct NewContact {
    uid: String,
    /// The server id of an earlier contact with the same uid.
    earlier_id: Option<String>,
    /// The name for a message to the user.
    name: String,
}

/// The contacts in the NULL-terminated array `uids` that the cache has as "locally
/// created". An upload of them can run at this moment.
///
/// # Safety
///
/// `meta_backend` must be a live instance, and `uids` a valid array or NULL.
unsafe fn new_contacts_in(
    meta_backend: *mut EBookMetaBackend,
    uids: *const *const gchar,
) -> Vec<NewContact> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return Vec::new();
        };
        let mut contacts = Vec::new();
        for index in 0..string_count(uids) {
            let Some(uid) = read_string(*uids.add(index)) else {
                continue;
            };
            if refused_uploads::pending(cache.as_ptr().cast(), &uid) != Some(Pending::Created) {
                continue;
            }
            // A row with no uploaded content had no save, so the id is an earlier one.
            let has_no_save =
                create_attempts::row(cache.as_ptr(), &uid) == (Row::Waits { uploaded: None });
            let earlier_id =
                create_attempts::server_id(cache.as_ptr().cast(), &uid).filter(|_| has_no_save);
            let mut contact = ptr::null_mut();
            e_book_cache_get_contact(
                cache.as_ptr(),
                cstring_lossy(&uid).as_ptr(),
                GFALSE,
                &mut contact,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let name = Owned::from_raw(contact).map_or_else(
                || uid.clone(),
                |contact| display_name(contact.as_ptr(), uid.clone()),
            );
            contacts.push(NewContact {
                uid,
                earlier_id,
                name,
            });
        }
        contacts
    }
}

/// Removes the card of each contact in `contacts` that a save sent before or while the
/// user deleted the row. Gives the first error, which the caller owns, or NULL.
///
/// # Safety
///
/// As [`remove_contacts_sync`], after the deletion of the rows.
unsafe fn remove_uploaded_contacts(
    meta_backend: *mut EBookMetaBackend,
    contacts: &[NewContact],
    opflags: guint32,
    cancellable: *mut GCancellable,
) -> *mut GError {
    let mut first: *mut GError = ptr::null_mut();
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return first;
        };
        for contact in contacts {
            drop(lock_creates(meta_backend));
            let Some(id) = create_attempts::server_id(cache.as_ptr().cast(), &contact.uid)
                .filter(|id| contact.earlier_id.as_ref() != Some(id))
            else {
                note_deleted_create(meta_backend, cache.as_ptr().cast(), contact, opflags);
                continue;
            };
            tracing::debug!(
                uid = id.as_str(),
                "the user deleted this contact during its upload"
            );
            let mut failure: *mut GError = ptr::null_mut();
            let removed = e_book_meta_backend_remove_contact_sync(
                meta_backend,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                cstring_lossy(&id).as_ptr(),
                ptr::null(),
                ptr::null(),
                opflags,
                cancellable,
                &mut failure,
            );
            if removed == GFALSE {
                if first.is_null() {
                    first = failure;
                } else {
                    g_clear_error(&mut failure);
                }
            } else if create_attempts::row(cache.as_ptr(), &id) != Row::Gone {
                // The upload stored the server copy before the user deleted the row.
                reconcile_contacts(meta_backend, &[id], ptr::null_mut(), cancellable);
            }
        }
    }
    first
}

/// Notes the deletion of `contact` if a create of it went out and got no usable answer.
///
/// The server can have the card, but only the next refresh can find it.
///
/// # Safety
///
/// `meta_backend` must be a live backend with the cache `cache`.
unsafe fn note_deleted_create(
    meta_backend: *mut EBookMetaBackend,
    cache: *mut ECache,
    contact: &NewContact,
    flags: guint32,
) {
    // SAFETY: the contract of this function.
    unsafe {
        let Some(uid) = create_attempts::unanswered(cache, &contact.uid) else {
            return;
        };
        let mut sent = create_attempts::sent(cache, &contact.uid);
        let own = sent.last().and_then(|vcard| own_uid(vcard));
        if own.is_none() {
            // No other card has the uid of the try, so the content does not matter.
            sent.clear();
        }
        let uid = own.unwrap_or(uid);
        let deleted = DeletedCreate {
            uid,
            title: contact.name.clone(),
            flags,
            tries: 0,
            id: None,
            sent,
        };
        if !deleted_creates::note(cache, deleted) {
            tracing::warn!("could not note the deletion of a new contact");
            return;
        }
        // A later contact with this row uid must not use the card that goes away.
        create_attempts::forget(cache, &contact.uid);
        e_book_meta_backend_schedule_refresh(meta_backend);
    }
}

/// Removes each card from the server that the user deleted after a create with no answer.
///
/// Fails if a later try can succeed. Then the refresh must stop, because it would show the card.
///
/// # Safety
///
/// `meta_backend` must be a live backend.
unsafe fn remove_deleted_creates(
    meta_backend: *mut EBookMetaBackend,
    sync: &BookSync,
) -> Result<(), SyncError> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
            return Ok(());
        };
        for deleted in deleted_creates::all(cache.as_ptr().cast()) {
            // A card with a row is one that the user saw beside the new contact, and kept.
            let is_shown = |id: &str| create_attempts::row(cache.as_ptr(), id) != Row::Gone;
            let refused = match ops::remove_created(sync, &deleted, is_shown) {
                Ok(refused) => refused,
                Err(SyncError::Client(failure))
                    if deleted_creates::try_again(cache.as_ptr().cast(), &deleted, &failure) =>
                {
                    return Err(failure.into());
                }
                Err(failure) => Some(failure.to_string()),
            };
            if let Some(reason) = refused {
                let message = message_cstring(&ops::removal_refused(&deleted.title, &reason));
                e_book_backend_notify_error(meta_backend.cast(), message.as_ptr());
            }
            deleted_creates::forget(cache.as_ptr().cast(), &deleted.uid);
        }
        Ok(())
    }
}

/// Counts the strings in a NULL-terminated array.
///
/// # Safety
///
/// `strings` must be NULL or a NULL-terminated array of valid pointers.
unsafe fn string_count(strings: *const *const gchar) -> usize {
    if strings.is_null() {
        return 0;
    }
    let mut count = 0;
    let mut cursor = strings;
    // SAFETY: the caller guarantees a NULL-terminated array.
    unsafe {
        while !(*cursor).is_null() {
            count += 1;
            cursor = cursor.add(1);
        }
    }
    count
}

/// The folder of the cache file, which also has the photo files.
///
/// # Safety
///
/// `cache` must be a live `EBookCache`.
unsafe fn cache_dir(cache: *mut EBookCache) -> Option<PathBuf> {
    // SAFETY: a live cache owns the string.
    let file = unsafe { read_string(e_cache_get_filename(cache.cast())) }?;
    Path::new(&file).parent().map(Path::to_path_buf)
}

/// Runs a parent create/modify vfunc and reconciles saved contacts when a
/// refresh committed newer server state while the write was unlocked.
///
/// # Safety
///
/// All pointers must satisfy the `EBookBackendSyncClass` write vfunc contracts.
unsafe fn run_write_with_reconcile(
    context: &str,
    backend: *mut EBookBackendSync,
    vcards: *const *const gchar,
    out_contacts: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
    chain_up: impl FnOnce(&eds_sys::EBookBackendSyncClass, *const *const gchar) -> Option<gboolean>,
) -> gboolean {
    // SAFETY: `backend` is a live `JmapBookBackend` instance; parent class is registered.
    unsafe {
        tracing::trace!(context, count = string_count(vcards), "vfunc entered");
        guard_bool(context, error, || {
            let meta_backend = backend.cast::<EBookMetaBackend>();
            let before = refresh_generation(meta_backend);
            let Some(parent) = parent_class() else {
                return fail_offline(error);
            };
            // The parent refuses a whole contact when it cannot read a local photo file.
            let cache_dir = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend))
                .and_then(|cache| cache_dir(cache.as_ptr()));
            let readable = marshal::with_readable_local_photos(vcards, cache_dir.as_deref());
            let vcards = readable
                .as_ref()
                .map_or(vcards, marshal::VcardArray::as_ptr);
            let client_save = ClientSave::start();
            let ok = chain_up(&parent.parent_class, vcards);
            let saved = client_save.finish();
            let Some(ok) = ok else {
                return fail_offline(error);
            };
            // A batch that fails can hold saved contacts. Its `out_contacts` is empty.
            if refresh_generation(meta_backend) != before {
                reconcile_contacts(meta_backend, &saved.uids, out_contacts, cancellable);
                if !saved.removed_rows.is_empty() {
                    // The refresh can have stored a different contact in a row that EDS then removed.
                    note_retry_uids(meta_backend, &saved.removed_rows);
                    e_book_meta_backend_schedule_refresh(meta_backend);
                }
            }
            note_retry_uids(meta_backend, &saved.uids);
            ok
        })
    }
}

/// Makes the next refresh ask for `uids`, the contacts that a save sent.
///
/// `/changes` can leave out a contact that is new and gone again (RFC 8620 section 5.2).
/// Do not call this with the session lock held, because a refresh takes the cache lock first.
///
/// # Safety
///
/// `meta_backend` must be a live instance.
unsafe fn note_retry_uids(meta_backend: *mut EBookMetaBackend, uids: &[String]) {
    if uids.is_empty() {
        return;
    }
    guard("note_retry_uids", (), || {
        // SAFETY: the contract of this function. This function owns `cache`, and always
        // unlocks it.
        unsafe {
            let Some(cache) = Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) else {
                return;
            };
            // No refresh can store a tag between the read and the write.
            e_cache_lock(cache.as_ptr().cast(), E_CACHE_LOCK_WRITE);
            if let Some(tag) = take_string(e_book_meta_backend_dup_sync_tag(meta_backend))
                && let Some(tag) =
                    jmap_book_sync::retry_in_sync_tag(&tag, uids.iter().map(String::as_str))
            {
                let tag = cstring_lossy(&tag);
                e_book_meta_backend_set_sync_tag(meta_backend, tag.as_ptr());
            }
            e_cache_unlock(cache.as_ptr().cast(), E_CACHE_UNLOCK_COMMIT);
        }
    });
}

/// Puts the server copy of each contact in `uids` into the cache, the views and `out_contacts`.
///
/// Lock order is `e_cache_lock(WRITE)` then `session` read lock, matching
/// `get_changes_sync` and `list_existing_sync`. View notifications run after
/// `e_cache_unlock` to avoid inverting the book view and cache locks.
///
/// # Safety
///
/// `meta_backend` must be a live instance. `out_contacts` and `cancellable` must be
/// valid or NULL.
unsafe fn reconcile_contacts(
    meta_backend: *mut EBookMetaBackend,
    uids: &[String],
    out_contacts: *mut *mut GSList,
    cancellable: *mut GCancellable,
) {
    if uids.is_empty() {
        return;
    }
    // SAFETY: All EDS/GLib calls operate on valid pointers checked non-NULL before use.
    unsafe {
        let cache = e_book_meta_backend_ref_cache(meta_backend);
        if cache.is_null() {
            return;
        }

        let mut updated: Vec<(String, *mut EContact)> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        // The refresh already stored a newer sync tag, so its changes do not name a failed contact again.
        let mut failed = false;

        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        for uid in uids {
            match load_contact_for_reconcile(meta_backend, uid, cancellable) {
                Ok(Some(info)) => {
                    let Ok(c_uid) = CString::new(uid.as_str()) else {
                        continue;
                    };
                    let mut raw_extra: *mut gchar = ptr::null_mut();
                    let current_extra = if e_book_cache_get_contact_extra(
                        cache,
                        c_uid.as_ptr(),
                        &mut raw_extra,
                        cancellable,
                        ptr::null_mut(),
                    ) != GFALSE
                    {
                        let text = read_string(raw_extra);
                        g_free(raw_extra.cast());
                        text
                    } else {
                        g_free(raw_extra.cast());
                        None
                    };
                    let merged_extra = edit_base::extra(&info.vcard, current_extra.as_deref());
                    let contact = marshal::contact_from_vcard(&marshal::stamped(&info));
                    if contact.is_null() {
                        failed = true;
                        continue;
                    }
                    let c_extra = cstring_lossy(&merged_extra);
                    if e_book_cache_put_contact(
                        cache,
                        contact,
                        c_extra.as_ptr(),
                        0,
                        E_CACHE_IS_ONLINE,
                        cancellable,
                        ptr::null_mut(),
                    ) != GFALSE
                    {
                        updated.push((uid.clone(), contact));
                    } else {
                        tracing::warn!(
                            uid = uid.as_str(),
                            "could not write the reconciled contact"
                        );
                        failed = true;
                        marshal::contact_unref(contact);
                    }
                }
                Ok(None) => {
                    let Ok(c_uid) = CString::new(uid.as_str()) else {
                        continue;
                    };
                    if e_book_cache_remove_contact(
                        cache,
                        c_uid.as_ptr(),
                        0,
                        E_CACHE_IS_ONLINE,
                        cancellable,
                        ptr::null_mut(),
                    ) != GFALSE
                    {
                        removed.push(uid.clone());
                    } else {
                        tracing::warn!(
                            uid = uid.as_str(),
                            "could not remove the reconciled contact"
                        );
                        failed = true;
                    }
                }
                Err(message) => {
                    tracing::warn!(
                        uid = uid.as_str(),
                        error = message.as_str(),
                        "could not reconcile contact after concurrent refresh"
                    );
                    failed = true;
                }
            }
        }
        if failed {
            // No sync tag makes the next refresh list the whole address book.
            // Clear it under the lock, so that a refresh in work cannot store a tag after it.
            e_book_meta_backend_set_sync_tag(meta_backend, ptr::null());
        }
        e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);

        for (uid, contact) in updated {
            e_book_backend_notify_update(meta_backend.cast(), contact);
            if !out_contacts.is_null() {
                let mut link = *out_contacts;
                while !link.is_null() {
                    let existing = (*link).data.cast::<EContact>();
                    if !existing.is_null()
                        && read_string(e_contact_get_const(existing, E_CONTACT_UID).cast::<gchar>())
                            .as_deref()
                            == Some(uid.as_str())
                    {
                        g_object_ref(contact.cast());
                        (*link).data = contact.cast();
                        marshal::contact_unref(existing);
                    }
                    link = (*link).next;
                }
            }
            marshal::contact_unref(contact);
        }
        for uid in removed {
            let c_uid = cstring_lossy(&uid);
            e_book_backend_notify_remove(meta_backend.cast(), c_uid.as_ptr());
        }

        g_object_unref(cache.cast());
    }
}

/// Fetches the current server copy of `uid` for post-race reconciliation.
/// Returns `Ok(None)` when the server reports the contact was deleted.
///
/// # Safety
///
/// `meta_backend` must be a live instance and `cancellable` valid or NULL.
unsafe fn load_contact_for_reconcile(
    meta_backend: *mut EBookMetaBackend,
    uid: &str,
    cancellable: *mut GCancellable,
) -> Result<Option<ContactInfo>, String> {
    // SAFETY: `cancellable` and `meta_backend` follow the caller contract.
    unsafe {
        let _cancel = observe(cancellable);
        let Some(session) = instance(meta_backend).and_then(JmapBookBackend::session) else {
            return Err("not connected".to_owned());
        };
        let guard = read(session);
        let Some(sync) = guard.as_ref() else {
            return Err("not connected".to_owned());
        };
        match sync.load_contact(uid) {
            Ok(info) => Ok(Some(info)),
            Err(SyncError::NotFound(_)) => Ok(None),
            Err(SyncError::Client(err)) if err.is_unauthorized() => {
                if refresh_credentials(meta_backend, sync, cancellable) {
                    match sync.load_contact(uid) {
                        Ok(info) => Ok(Some(info)),
                        Err(SyncError::NotFound(_)) => Ok(None),
                        Err(other) => Err(other.to_string()),
                    }
                } else {
                    Err(err.to_string())
                }
            }
            Err(other) => Err(other.to_string()),
        }
    }
}

// ---------------------------------------------------------------------------
// the shared shape

/// Runs `f` under cancellable scope [`observe`] and retries on 401 authentication
/// failure after refreshing OAuth 2.0 credentials via [`retry_on_authentication_failure`].
///
/// # Safety
///
/// `meta_backend` must be NULL or an instance of this type. `cancellable` must be NULL or
/// a valid `GCancellable`, and `error` NULL or a valid, NULL `GError **`, as for a vfunc.
///
/// [`observe`]: jmap_backend_core::cancel::observe
unsafe fn with_connection(
    context: &str,
    meta_backend: *mut EBookMetaBackend,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
    mut f: impl FnMut(&BookSync, *mut *mut GError) -> gboolean,
) -> gboolean {
    // SAFETY: the pointers obey the contract of this function, which is the contract of
    // `instance`, `observe`, `guard_bool` and the retry. Each call only borrows them.
    unsafe {
        guard_bool(context, error, || {
            let _cancel = observe(cancellable);
            let Some(session) = instance(meta_backend).and_then(JmapBookBackend::session) else {
                return fail_offline(error);
            };
            // Lock held across attempts; token refresh modifies client credentials in place.
            let guard = read(session);
            let Some(sync) = guard.as_ref() else {
                return fail_offline(error);
            };
            let done = retry_on_authentication_failure(
                error,
                |slot| f(sync, slot),
                || refresh_credentials(meta_backend, sync, cancellable),
            );
            // A new session state can mean a new shared account.
            session_news::notice(meta_backend.cast(), sync.client(), || {
                e_book_backend_get_registry(meta_backend.cast())
            });
            done
        })
    }
}

/// JMAP types monitored for address book changes.
const PUSHED_TYPES: &[&str] = &["ContactCard", "AddressBook"];

/// Subscribes to JMAP EventSource push notifications if supported by server.
///
/// # Safety
///
/// `meta_backend` must be a valid, live GObject instance.
unsafe fn start_push(meta_backend: *mut EBookMetaBackend, sync: &BookSync) -> Option<PushRefresh> {
    // SAFETY: Valid GObject-derived instance referenced by EDS.
    // The trampoline receives this pointer and casts it to the origin type.
    unsafe {
        push::start_for(
            meta_backend.cast(),
            sync.client(),
            sync.account_id(),
            PUSHED_TYPES,
            schedule_refresh,
        )
    }
}

/// The longest time that a push refresh waits for the main loop.
const MAIN_LOOP_WAIT: Duration = Duration::from_secs(5);

/// Queues a push refresh as a custom operation, one at a time.
///
/// EDS's own scheduled refresh can deadlock the factory. The queue is serial,
/// so that refresh starts when the previous operation returns, possibly before
/// the main loop runs the finish callback of that operation. The finish
/// callback holds the lock of a book view and the view watcher then waits for
/// the cache lock. The refresh holds the cache lock and waits for the lock of
/// the view.
///
/// # Safety
///
/// `object` must be a live `EBookMetaBackend` instance.
unsafe extern "C" fn schedule_refresh(object: *mut gobject_sys::GObject) {
    let meta_backend = object.cast::<EBookMetaBackend>();
    // SAFETY: forwarded to the caller by this function's own contract.
    let Some(backend) = (unsafe { instance(meta_backend) }) else {
        return;
    };
    // The flag changes with the lock held, so a stop sees the flag and the cancellable agree.
    let mut cancel = backend.refresh_cancel.get().map(lock);
    if backend.refresh_queued.swap(true, Ordering::AcqRel) {
        return;
    }
    let cancellable = match cancel.as_deref_mut() {
        Some(slot) => {
            if slot.is_none() {
                // SAFETY: the call gives one new reference, which the slot owns.
                *slot = unsafe { Owned::from_raw(g_cancellable_new()) }.map(RefreshCancel);
            }
            slot.as_ref()
                .map_or(ptr::null_mut(), |cancel| cancel.0.as_ptr())
        }
        None => ptr::null_mut(),
    };
    // SAFETY: the backend is live, and the slot keeps the cancellable alive for
    // the call. The operation takes its own reference to each.
    unsafe {
        e_book_backend_schedule_custom_operation(
            meta_backend.cast(),
            cancellable,
            Some(refresh_after_main_loop),
            ptr::null_mut(),
            None,
        );
    }
}

/// Stops the push refresh when the backend goes offline.
///
/// EDS queues the disconnect of "go offline" behind the refresh. Without the
/// stop, each later operation waits until the request of the refresh times out.
///
/// # Safety
///
/// `backend` must be a live instance of this type.
unsafe extern "C" fn online_changed(
    backend: *mut EBackend,
    _pspec: *mut GParamSpec,
    _user_data: gpointer,
) {
    guard("online_changed", (), || {
        // SAFETY: GObject emits the signal on a live instance of this type.
        let Some(instance) = (unsafe { instance(backend.cast()) }) else {
            return;
        };
        // SAFETY: as above.
        if unsafe { e_backend_get_online(backend) } == GFALSE {
            instance.cancel_push_refresh();
        }
    });
}

/// Refreshes in the operation thread when the main loop has run the callbacks
/// of the earlier operations. Logs a failure and does not report it.
///
/// # Safety
///
/// `book_backend` must be a live instance of this type, and `cancellable` valid
/// or NULL.
unsafe extern "C" fn refresh_after_main_loop(
    book_backend: *mut EBookBackend,
    _user_data: gpointer,
    cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    guard("refresh_after_main_loop", (), || {
        let meta_backend = book_backend.cast::<EBookMetaBackend>();
        // SAFETY: the contract of this function.
        if let Some(backend) = unsafe { instance(meta_backend) } {
            backend.refresh_queued.store(false, Ordering::Release);
        }
        // SAFETY: NULL is the global default context, which the factory iterates.
        if !unsafe { wait_for_queued(ptr::null_mut(), MAIN_LOOP_WAIT) } {
            tracing::warn!("the main loop is busy; refreshing the address book without the wait");
        }
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the backend is live, and `error` is a local out-parameter.
        unsafe {
            if e_book_meta_backend_refresh_sync(meta_backend, cancellable, &mut error) == GFALSE {
                let message = error
                    .as_ref()
                    .and_then(|error| read_string(error.message))
                    .unwrap_or_default();
                if g_cancellable_is_cancelled(cancellable) == GFALSE {
                    tracing::warn!(
                        error = message.as_str(),
                        "the push refresh of the address book failed"
                    );
                } else {
                    tracing::debug!(
                        error = message.as_str(),
                        "the push refresh of the address book was stopped"
                    );
                }
            }
            g_clear_error(&mut error);
        }
    });
}

/// Holds a view update of a refresh, or sends it to the views now.
///
/// # Safety
///
/// `backend` must be a live instance of this type, and `contact` a live contact.
unsafe extern "C" fn notify_update(backend: *mut EBookBackend, contact: *const EContact) {
    guard("notify_update", (), || {
        // SAFETY: a live contact, by the contract of this function.
        let uid =
            unsafe { read_string(e_contact_get_const(contact.cast_mut(), E_CONTACT_UID).cast()) };
        if uid.is_some_and(|uid| held_updates::hold(backend as usize, &uid)) {
            return;
        }
        // SAFETY: the contract of this function.
        unsafe { send_update(backend, contact) };
    });
}

/// Sends `contact` to the views of `backend` with the update of the parent class.
///
/// # Safety
///
/// `backend` must be a live instance of this type, and `contact` a live contact.
unsafe fn send_update(backend: *mut EBookBackend, contact: *const EContact) {
    if let Some(parent) =
        parent_class().and_then(|class| class.parent_class.parent_class.impl_notify_update)
    {
        // SAFETY: the contract of this function.
        unsafe { parent(backend, contact) };
    }
}

/// Sends the view updates that the refresh held, now that EDS released the cache.
///
/// Each update sends the contact that the cache has now. A contact that the
/// refresh removed after its update has no update.
///
/// # Safety
///
/// `meta_backend` must be a live instance of this type.
unsafe extern "C" fn refresh_completed(meta_backend: *mut EBookMetaBackend, _user_data: gpointer) {
    guard("refresh_completed", (), || {
        let uids = held_updates::take(meta_backend as usize);
        if uids.is_empty() {
            return;
        }
        let backend = meta_backend.cast::<EBookBackend>();
        // SAFETY: a live backend; the call gives a new reference or NULL.
        let Some(cache) = (unsafe { Owned::from_raw(e_book_meta_backend_ref_cache(meta_backend)) })
        else {
            return;
        };
        for uid in uids {
            let uid = cstring_lossy(&uid);
            let mut contact: *mut EContact = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            // SAFETY: a live cache and out-parameters; a found contact is a new reference.
            unsafe {
                e_book_cache_get_contact(
                    cache.as_ptr(),
                    uid.as_ptr(),
                    GFALSE,
                    &mut contact,
                    ptr::null_mut(),
                    &mut error,
                );
                g_clear_error(&mut error);
                if !contact.is_null() {
                    send_update(backend, contact);
                    g_object_unref(contact.cast());
                }
            }
        }
        // Send the queued changes now, so that the main loop does not send them in the next refresh.
        // SAFETY: a live backend.
        unsafe { e_book_backend_notify_complete(backend) };
    });
}

/// Runs the action of a push on `meta_backend`.
///
/// # Safety
///
/// `meta_backend` must point to a live instance of this backend.
#[cfg(feature = "testing")]
pub unsafe fn push_arrived(meta_backend: *mut EBookMetaBackend) {
    // SAFETY: the contract of this function.
    unsafe { schedule_refresh(meta_backend.cast()) };
}

/// Refreshes OAuth 2.0 access token and updates client credentials and push headers.
///
/// # Safety
///
/// `meta_backend` and `cancellable` must be valid per EDS contracts.
unsafe fn refresh_credentials(
    meta_backend: *mut EBookMetaBackend,
    sync: &BookSync,
    cancellable: *mut GCancellable,
) -> bool {
    // SAFETY: Valid EBackend instance or detached test instance. Source is borrowed.
    let source = unsafe { backend_source(meta_backend.cast()) };
    // SAFETY: NULL or a valid `ESource`, which is what `source_uses_oauth2`
    // and `access_token` each ask for. A non-OAuth2 account's 401 means the
    // stored password is wrong, which a re-fetch would only reproduce.
    if source.is_null() || !unsafe { source_uses_oauth2(source) } {
        return false;
    }

    // SAFETY: a valid `ESource`, checked non-NULL above, and a cancellable
    // satisfying the contract by this function's own.
    match unsafe { access_token(source, cancellable) } {
        Ok(token) => {
            tracing::debug!("refreshed the address book connection's OAuth 2.0 access token");
            sync.client().set_credentials(Credentials::bearer(token));
            if let Some(header) = sync.client().authorization_header()
                // SAFETY: forwarded from this function's own contract.
                && let Some(backend) = unsafe { instance(meta_backend) }
            {
                backend.refresh_push_headers(vec![("Authorization".to_owned(), header)]);
            }
            true
        }
        Err(failure) => {
            // Debug trace only; EDS handles persistent authentication failure.
            tracing::debug!(
                ?failure,
                "could not refresh the address book connection's OAuth 2.0 access token"
            );
            false
        }
    }
}

/// The number of refreshes of this backend up to now.
///
/// # Safety
///
/// As [`instance`].
unsafe fn refresh_generation(meta_backend: *mut EBookMetaBackend) -> u64 {
    // SAFETY: by this function's contract.
    unsafe { instance(meta_backend) }
        .map_or(0, |this| this.refresh_generation.load(Ordering::Acquire))
}

/// Keeps the answer of a save for the load that EDS does right after it.
///
/// # Safety
///
/// As [`instance`]. `uid` and `extra` must be NULL or point at NULL or a valid string.
unsafe fn note_saved_answer(
    meta_backend: *mut EBookMetaBackend,
    uid: *const *mut gchar,
    extra: *const *mut gchar,
    generation: u64,
) {
    if uid.is_null() || extra.is_null() {
        return;
    }
    // SAFETY: by this function's contract.
    let (this, uid, extra) = unsafe {
        (
            instance(meta_backend),
            read_string(*uid),
            read_string(*extra),
        )
    };
    if let (Some(answer), Some(uid), Some(extra)) =
        (this.and_then(|this| this.saved_answer.get()), uid, extra)
    {
        answer.note(uid, extra, generation);
    }
}

/// How `extra` matches the answer of the last save.
///
/// # Safety
///
/// As [`instance`]. `uid` and `extra` must be NULL or valid strings.
unsafe fn saved_answer_state(
    meta_backend: *mut EBookMetaBackend,
    uid: *const gchar,
    extra: *const gchar,
) -> SavedMatch {
    // SAFETY: by this function's contract.
    let (this, uid, extra, generation) = unsafe {
        (
            instance(meta_backend),
            read_string(uid),
            read_string(extra),
            refresh_generation(meta_backend),
        )
    };
    match (this.and_then(|this| this.saved_answer.get()), uid, extra) {
        (Some(answer), Some(uid), Some(extra)) => answer.take(&uid, &extra, generation),
        _ => SavedMatch::Other,
    }
}

/// Returns the Rust view of an instance pointer from EDS.
///
/// # Safety
///
/// `meta_backend` must be NULL or point at an instance of this type. EDS only
/// dispatches a class's vfuncs on instances of that class, so the cast is the
/// same one every `G_DEFINE_TYPE` backend makes.
unsafe fn instance<'a>(meta_backend: *mut EBookMetaBackend) -> Option<&'a JmapBookBackend> {
    // SAFETY: NULL or an instance of this type, by this function's contract.
    unsafe { meta_backend.cast::<JmapBookBackend>().as_ref() }
}

/// Adds the server versions in the cached extras to the infos of `list`.
///
/// # Safety
///
/// `backend` must point to a valid instance, `list` must be null or a list that
/// `marshal::info_list` made, and `cancellable` must be valid or null.
unsafe fn keep_cached_versions(
    backend: *mut EBookMetaBackend,
    list: *mut GSList,
    cancellable: *mut GCancellable,
) {
    if list.is_null() {
        return;
    }
    // SAFETY: Follows the safety requirements of this function.
    unsafe {
        with_cached_extra(backend, cancellable, (), |cached| {
            marshal::keep_versions(list, cached);
        });
    }
}

/// The newest server version that the cached extra of `uid` keeps.
fn latest_version(cached: &dyn Fn(*const gchar) -> Option<String>, uid: &str) -> Option<String> {
    let uid = CString::new(uid).ok()?;
    let extra = cached(uid.as_ptr())?;
    edit_base::versions_of(&extra).into_iter().next()
}

/// Calls `f` with a lookup of the cached extra by UID, or returns `fallback`
/// if the backend has no cache.
///
/// # Safety
///
/// `backend` must point to a valid instance and `cancellable` must be valid or null.
unsafe fn with_cached_extra<R>(
    backend: *mut EBookMetaBackend,
    cancellable: *mut GCancellable,
    fallback: R,
    f: impl FnOnce(&dyn Fn(*const gchar) -> Option<String>) -> R,
) -> R {
    // SAFETY: `backend` is a valid instance. Returned cache is a new reference or null.
    let cache = unsafe { e_book_meta_backend_ref_cache(backend) };
    if cache.is_null() {
        return fallback;
    }
    let cached = |uid: *const gchar| {
        let mut extra: *mut gchar = ptr::null_mut();
        // SAFETY: the cache reference and `uid` are valid; the call gives an owned string.
        unsafe {
            if e_book_cache_get_contact_extra(cache, uid, &mut extra, cancellable, ptr::null_mut())
                == GFALSE
            {
                g_free(extra.cast());
                return None;
            }
            let text = read_string(extra);
            g_free(extra.cast());
            text
        }
    };
    let result = f(&cached);
    // SAFETY: Drops the referenced cache object.
    unsafe { g_object_unref(cache.cast()) };
    result
}

/// Sets `E_CLIENT_ERROR_REPOSITORY_OFFLINE` when backend is disconnected.
///
/// # Safety
///
/// As [`set_raw_gerror`].
unsafe fn fail_offline(error: *mut *mut GError) -> gboolean {
    let message = cstring_lossy("the JMAP address book is not connected");
    // SAFETY: the code is one of the enum's own values and the message is
    // copied by the call; `error` satisfies the contract by this function's.
    unsafe {
        set_raw_gerror(
            error,
            e_client_error_create(E_CLIENT_ERROR_REPOSITORY_OFFLINE, message.as_ptr()),
        );
    }
    GFALSE
}

/// Resolves destination host and port for `EBackendClass::get_destination_address`.
unsafe extern "C" fn get_destination_address(
    backend: *mut EBackend,
    host: *mut *mut gchar,
    port: *mut guint16,
) -> gboolean {
    guard("get_destination_address", GFALSE, || {
        // `(transfer none)`, and NULL only for a backend EDS did not
        // construct from a source.
        // SAFETY: EDS provides a valid backend instance alive for the call.
        let source = unsafe { e_backend_get_source(backend) };
        if source.is_null() {
            return GFALSE;
        }

        // SAFETY: a valid account source, only read from, alive for the call.
        let Some((address_host, address_port)) = (unsafe { destination_address(source) }) else {
            return GFALSE;
        };

        tracing::debug!(
            host = address_host.as_str(),
            port = address_port,
            "resolved destination address for address book backend"
        );

        // SAFETY: `host` and `port` are out-parameters; caller takes ownership of host string.
        unsafe {
            *host = dup_string(&address_host);
            *port = address_port;
        }
        GTRUE
    })
}

/// The property name for required contact fields in EDS.
pub const REQUIRED_FIELDS_PROPERTY: &CStr = c"required-fields";
/// The property name for supported contact fields in EDS.
pub const SUPPORTED_FIELDS_PROPERTY: &CStr = c"supported-fields";

/// Fields mapped between JSContact and EDS (RFC 9553, RFC 9610, docs/VCARD-MAPPING.md).
pub const SUPPORTED_FIELD_IDS: &[EContactField] = &[
    E_CONTACT_UID,
    E_CONTACT_FILE_AS,
    E_CONTACT_FULL_NAME,
    E_CONTACT_GIVEN_NAME,
    E_CONTACT_FAMILY_NAME,
    E_CONTACT_NICKNAME,
    E_CONTACT_EMAIL_1,
    E_CONTACT_EMAIL_2,
    E_CONTACT_EMAIL_3,
    E_CONTACT_EMAIL_4,
    E_CONTACT_ADDRESS_LABEL_HOME,
    E_CONTACT_ADDRESS_LABEL_WORK,
    E_CONTACT_ADDRESS_LABEL_OTHER,
    E_CONTACT_PHONE_ASSISTANT,
    E_CONTACT_PHONE_BUSINESS,
    E_CONTACT_PHONE_BUSINESS_2,
    E_CONTACT_PHONE_BUSINESS_FAX,
    E_CONTACT_PHONE_CALLBACK,
    E_CONTACT_PHONE_CAR,
    E_CONTACT_PHONE_COMPANY,
    E_CONTACT_PHONE_HOME,
    E_CONTACT_PHONE_HOME_2,
    E_CONTACT_PHONE_HOME_FAX,
    E_CONTACT_PHONE_ISDN,
    E_CONTACT_PHONE_MOBILE,
    E_CONTACT_PHONE_OTHER,
    E_CONTACT_PHONE_OTHER_FAX,
    E_CONTACT_PHONE_PAGER,
    E_CONTACT_PHONE_PRIMARY,
    E_CONTACT_PHONE_RADIO,
    E_CONTACT_PHONE_TELEX,
    E_CONTACT_PHONE_TTYTDD,
    E_CONTACT_ORG,
    E_CONTACT_ORG_UNIT,
    E_CONTACT_OFFICE,
    E_CONTACT_TITLE,
    E_CONTACT_ROLE,
    E_CONTACT_MANAGER,
    E_CONTACT_ASSISTANT,
    E_CONTACT_HOMEPAGE_URL,
    E_CONTACT_BLOG_URL,
    E_CONTACT_CATEGORIES,
    E_CONTACT_CALENDAR_URI,
    E_CONTACT_FREEBUSY_URL,
    E_CONTACT_VIDEO_URL,
    E_CONTACT_SPOUSE,
    E_CONTACT_NOTE,
    E_CONTACT_IM_AIM_HOME_1,
    E_CONTACT_IM_AIM_HOME_2,
    E_CONTACT_IM_AIM_HOME_3,
    E_CONTACT_IM_AIM_WORK_1,
    E_CONTACT_IM_AIM_WORK_2,
    E_CONTACT_IM_AIM_WORK_3,
    E_CONTACT_IM_GROUPWISE_HOME_1,
    E_CONTACT_IM_GROUPWISE_HOME_2,
    E_CONTACT_IM_GROUPWISE_HOME_3,
    E_CONTACT_IM_GROUPWISE_WORK_1,
    E_CONTACT_IM_GROUPWISE_WORK_2,
    E_CONTACT_IM_GROUPWISE_WORK_3,
    E_CONTACT_IM_JABBER_HOME_1,
    E_CONTACT_IM_JABBER_HOME_2,
    E_CONTACT_IM_JABBER_HOME_3,
    E_CONTACT_IM_JABBER_WORK_1,
    E_CONTACT_IM_JABBER_WORK_2,
    E_CONTACT_IM_JABBER_WORK_3,
    E_CONTACT_IM_YAHOO_HOME_1,
    E_CONTACT_IM_YAHOO_HOME_2,
    E_CONTACT_IM_YAHOO_HOME_3,
    E_CONTACT_IM_YAHOO_WORK_1,
    E_CONTACT_IM_YAHOO_WORK_2,
    E_CONTACT_IM_YAHOO_WORK_3,
    E_CONTACT_IM_MSN_HOME_1,
    E_CONTACT_IM_MSN_HOME_2,
    E_CONTACT_IM_MSN_HOME_3,
    E_CONTACT_IM_MSN_WORK_1,
    E_CONTACT_IM_MSN_WORK_2,
    E_CONTACT_IM_MSN_WORK_3,
    E_CONTACT_IM_ICQ_HOME_1,
    E_CONTACT_IM_ICQ_HOME_2,
    E_CONTACT_IM_ICQ_HOME_3,
    E_CONTACT_IM_ICQ_WORK_1,
    E_CONTACT_IM_ICQ_WORK_2,
    E_CONTACT_IM_ICQ_WORK_3,
    E_CONTACT_ADDRESS,
    E_CONTACT_ADDRESS_HOME,
    E_CONTACT_ADDRESS_WORK,
    E_CONTACT_ADDRESS_OTHER,
    E_CONTACT_CATEGORY_LIST,
    E_CONTACT_PHOTO,
    E_CONTACT_NAME,
    E_CONTACT_EMAIL,
    E_CONTACT_IM_AIM,
    E_CONTACT_IM_GROUPWISE,
    E_CONTACT_IM_JABBER,
    E_CONTACT_IM_YAHOO,
    E_CONTACT_IM_MSN,
    E_CONTACT_IM_ICQ,
    E_CONTACT_BIRTH_DATE,
    E_CONTACT_ANNIVERSARY,
    E_CONTACT_IM_GADUGADU_HOME_1,
    E_CONTACT_IM_GADUGADU_HOME_2,
    E_CONTACT_IM_GADUGADU_HOME_3,
    E_CONTACT_IM_GADUGADU_WORK_1,
    E_CONTACT_IM_GADUGADU_WORK_2,
    E_CONTACT_IM_GADUGADU_WORK_3,
    E_CONTACT_IM_GADUGADU,
    E_CONTACT_TEL,
    E_CONTACT_IM_SKYPE_HOME_1,
    E_CONTACT_IM_SKYPE_HOME_2,
    E_CONTACT_IM_SKYPE_HOME_3,
    E_CONTACT_IM_SKYPE_WORK_1,
    E_CONTACT_IM_SKYPE_WORK_2,
    E_CONTACT_IM_SKYPE_WORK_3,
    E_CONTACT_IM_SKYPE,
    E_CONTACT_IM_GOOGLE_TALK_HOME_1,
    E_CONTACT_IM_GOOGLE_TALK_HOME_2,
    E_CONTACT_IM_GOOGLE_TALK_HOME_3,
    E_CONTACT_IM_GOOGLE_TALK_WORK_1,
    E_CONTACT_IM_GOOGLE_TALK_WORK_2,
    E_CONTACT_IM_GOOGLE_TALK_WORK_3,
    E_CONTACT_IM_GOOGLE_TALK,
    E_CONTACT_IM_MATRIX_HOME_1,
    E_CONTACT_IM_MATRIX_HOME_2,
    E_CONTACT_IM_MATRIX_HOME_3,
    E_CONTACT_IM_MATRIX_WORK_1,
    E_CONTACT_IM_MATRIX_WORK_2,
    E_CONTACT_IM_MATRIX_WORK_3,
    E_CONTACT_IM_MATRIX,
];

/// Comma-separated list of field names supported by this backend.
pub fn supported_fields() -> &'static str {
    static SUPPORTED: OnceLock<String> = OnceLock::new();
    SUPPORTED.get_or_init(|| {
        let mut names = Vec::with_capacity(SUPPORTED_FIELD_IDS.len());
        for &field in SUPPORTED_FIELD_IDS {
            // SAFETY: field is a valid EContactField constant; e_contact_field_name returns a static C string.
            unsafe {
                let name_ptr = e_contact_field_name(field);
                if !name_ptr.is_null() {
                    let cstr = CStr::from_ptr(name_ptr);
                    if let Ok(name) = cstr.to_str() {
                        names.push(name);
                    }
                }
            }
        }
        names.join(",")
    })
}

/// Comma-separated list of required field names. JSContact requires no specific contact field.
pub fn required_fields() -> &'static str {
    ""
}

/// Answers backend property values: supported-fields, required-fields, and
/// capabilities (with `contact-lists` and the version added; see [`capabilities`]).
unsafe extern "C" fn get_backend_property(
    backend: *mut EBookBackend,
    prop_name: *const gchar,
) -> *mut gchar {
    // SAFETY: EDS contract: valid backend instance and NUL-terminated property name.
    unsafe {
        guard("get_backend_property", ptr::null_mut(), || {
            if !prop_name.is_null() {
                let name = CStr::from_ptr(prop_name);
                if name == REQUIRED_FIELDS_PROPERTY {
                    return dup_string(required_fields());
                }
                if name == SUPPORTED_FIELDS_PROPERTY {
                    return dup_string(supported_fields());
                }
            }

            let inherited = match parent_class()
                .and_then(|class| class.parent_class.parent_class.impl_get_backend_property)
            {
                Some(chain_up) => chain_up(backend, prop_name),
                None => ptr::null_mut(),
            };
            if prop_name.is_null()
                || CStr::from_ptr(prop_name) != capabilities::CAPABILITIES_PROPERTY
            {
                return inherited;
            }
            let caps = capabilities::capabilities(read_string(inherited).as_deref());
            g_free(inherited.cast());
            dup_string(&caps)
        })
    }
}
