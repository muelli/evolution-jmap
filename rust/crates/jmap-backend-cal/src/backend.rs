// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `ECalMetaBackend` subclass for JMAP calendars.
//! Bridges EDS calendar factory requests to [`ops`] and [`connect`] operations.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::{CStr, CString, OsStr};
use std::ops::Deref;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, RwLock};
use std::{iter, ptr};

use eds_sys::{
    E_CACHE_ERROR_NOT_FOUND, E_CACHE_EXCLUDE_DELETED, E_CACHE_INCLUDE_DELETED, E_CACHE_IS_ONLINE,
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, E_CAL_CLIENT_ERROR_INVALID_OBJECT,
    E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS,
    E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_CAL_OBJ_MOD_THIS_AND_PRIOR,
    E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, E_CLIENT_ERROR_OUT_OF_SYNC,
    E_CLIENT_ERROR_REPOSITORY_OFFLINE, E_CONFLICT_RESOLUTION_KEEP_LOCAL,
    E_OFFLINE_STATE_LOCALLY_DELETED, E_OFFLINE_STATE_LOCALLY_MODIFIED, E_OFFLINE_STATE_SYNCED,
    E_SOURCE_AUTHENTICATION_UNKNOWN, E_SOURCE_EXTENSION_AUTHENTICATION, EBackend, ECache,
    ECalBackend, ECalBackendSync, ECalCache, ECalCacheOfflineChange, ECalComponent,
    ECalComponentId, ECalMetaBackend, ECalMetaBackendClass, ECalObjModType, ECalOperationFlags,
    EConflictResolution, EDataCal, ENamedParameters, EOfflineState, ESourceAuthentication,
    ESourceAuthenticationResult, GTlsCertificateFlags, I_CAL_ANY_COMPONENT, I_CAL_ANY_PROPERTY,
    I_CAL_METHOD_CANCEL, I_CAL_METHOD_NONE, I_CAL_METHOD_PUBLISH, I_CAL_METHOD_REPLY,
    I_CAL_METHOD_REQUEST, I_CAL_RECURRENCEID_PROPERTY, I_CAL_VCALENDAR_COMPONENT,
    I_CAL_VEVENT_COMPONENT, I_CAL_X_PROPERTY, ICalComponent, e_backend_get_source,
    e_cache_contains, e_cache_error_quark, e_cache_get_filename, e_cache_lock, e_cache_unlock,
    e_cal_backend_get_registry, e_cal_backend_notify_error, e_cal_backend_set_writable,
    e_cal_backend_sync_modify_objects, e_cal_backend_user_declined, e_cal_cache_contains,
    e_cal_cache_get_component, e_cal_cache_get_component_as_string,
    e_cal_cache_get_component_extra, e_cal_cache_get_components_by_uid,
    e_cal_cache_get_components_by_uid_as_string, e_cal_cache_get_offline_changes,
    e_cal_cache_get_offline_state, e_cal_cache_offline_change_free, e_cal_cache_remove_component,
    e_cal_cache_resolve_timezone_cb, e_cal_cache_search_with_callback,
    e_cal_cache_set_component_extra, e_cal_client_error_create, e_cal_client_error_quark,
    e_cal_component_clone, e_cal_component_get_as_string, e_cal_component_get_icalcomponent,
    e_cal_component_get_id, e_cal_component_get_uid, e_cal_component_has_attachments,
    e_cal_component_id_copy, e_cal_component_id_free, e_cal_component_id_get_rid,
    e_cal_component_id_get_uid, e_cal_component_id_new, e_cal_component_is_instance,
    e_cal_component_new_from_string, e_cal_meta_backend_dup_sync_tag,
    e_cal_meta_backend_ensure_connected_sync, e_cal_meta_backend_get_type,
    e_cal_meta_backend_info_free, e_cal_meta_backend_inline_local_attachments_sync,
    e_cal_meta_backend_process_changes_sync, e_cal_meta_backend_ref_cache,
    e_cal_meta_backend_remove_component_sync, e_cal_meta_backend_schedule_refresh,
    e_cal_meta_backend_set_sync_tag, e_cal_util_component_dup_x_property,
    e_cal_util_component_set_x_property, e_cal_util_is_first_instance,
    e_cal_util_set_alarm_acknowledged, e_client_error_create, e_client_error_quark,
    e_source_authentication_dup_user, e_source_authentication_get_type,
    e_util_free_nullable_object_slist, e_util_generate_uid, i_cal_component_as_ical_string,
    i_cal_component_clone, i_cal_component_get_first_component, i_cal_component_get_first_property,
    i_cal_component_get_method, i_cal_component_get_next_component,
    i_cal_component_get_next_property, i_cal_component_get_recurrenceid,
    i_cal_component_get_summary, i_cal_component_get_uid, i_cal_component_isa,
    i_cal_component_new_from_string, i_cal_component_new_vcalendar,
    i_cal_component_remove_property, i_cal_component_set_uid, i_cal_component_take_component,
    i_cal_component_take_property, i_cal_property_clone, i_cal_property_get_x_name,
    i_cal_time_convert_to_zone, i_cal_time_is_utc, time_t,
};
use gio_sys::{
    GCancellable, g_settings_get_boolean, g_settings_new_full, g_settings_schema_has_key,
    g_settings_schema_source_get_default, g_settings_schema_source_lookup, g_settings_schema_unref,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, GType, g_clear_error, g_error_free, g_error_matches, g_free,
    g_propagate_error, g_slist_concat, g_slist_copy_deep, g_slist_free, g_slist_free_full,
    g_slist_length, g_slist_nth, g_slist_prepend, g_slist_reverse, gboolean, gchar, gconstpointer,
    gpointer, guint16,
};
use gobject_sys::{GObject, g_object_ref, g_object_unref, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::cancel::observe;
use jmap_backend_core::deleted_creates::{self, DeletedCreate};
use jmap_backend_core::editions::Editions;
use jmap_backend_core::error::{
    cstring_lossy, fail_bool, message_cstring, refusal, set_raw_gerror, visible_text,
};
use jmap_backend_core::instance::Slot;
#[cfg(feature = "testing")]
use jmap_backend_core::instance::zeroed_box;
use jmap_backend_core::marshal::{dup_string, extension_if_present, read_string, take_string};
pub use jmap_backend_core::meta::MetaState;
use jmap_backend_core::oauth2::{access_token, source_uses_oauth2};
use jmap_backend_core::origin;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::poison::{lock, read, write};
use jmap_backend_core::push::{self, PushRefresh};
use jmap_backend_core::refused_uploads::{self, ClientSave, Pending, RefusedSave};
use jmap_backend_core::retry::retry_on_authentication_failure;
use jmap_backend_core::saved_answer::{SavedAnswer, SavedMatch};
use jmap_backend_core::session_news;
use jmap_backend_core::source::{SourceConfig, backend_source, destination_address};
use jmap_backend_core::subclass::{self, ObjectSubclass};
use jmap_backend_core::trampoline::{guard, guard_bool, guard_value};
use jmap_backend_core::waiting_moves;
use jmap_cal_sync::{
    CalSync, Itip, LoadedComponent, SingleDay, SyncError, edit_base, with_links_of,
};
use jmap_client::Credentials;

use crate::connect::{self, ACCEPTED_AUTH_RESULT, write_auth_result};
use crate::files::{self, OwnCopies};
use crate::large_rules;
use crate::later_part;
use crate::marshal;
use crate::missing_files;
use crate::moved_base;
use crate::moved_rows::{NewRows, day_after_moves, day_after_upload};
use crate::occurrence;
use crate::old_zones;
use crate::open_editor;
use crate::ops::{self, LateRemoval, Outcome, PendingRemoval};
use crate::scheduling::{
    self, CAL_EMAIL_ADDRESS_PROPERTY, CAPABILITIES_PROPERTY, EmailAddressScope, Removal,
};
use crate::split::{self, Split};
use crate::view_rows::{self, TellAtEnd};

const OUT_OF_SYNC: i32 = E_CLIENT_ERROR_OUT_OF_SYNC as i32;

/// The JMAP calendar backend.
#[repr(C)]
pub struct JmapCalBackend {
    /// GObject parent instance.
    parent: ECalMetaBackend,
    /// Connection and push lifecycle state.
    pub state: MetaState<CalSync>,
    /// The colour that the server and the source agree on, for `source_changed`.
    /// The outer `None` means "not known yet": `constructed` sets it from the source.
    last_known_color: Slot<RwLock<Option<Option<String>>>>,
    /// Last resolved calendar owner email address (`cal-email-address` backend property).
    /// Populated on `connect_sync` from `ParticipantIdentity` with session/source fallback,
    /// and retained across `disconnect_sync` so offline meeting display keeps it.
    cal_email_address: Slot<RwLock<Option<String>>>,
    /// Account and server scope that `cal_email_address` was resolved for.
    /// Always locked after `cal_email_address` to preserve lock ordering.
    cal_email_scope: Slot<RwLock<Option<EmailAddressScope>>>,
    /// Monotonic counter incremented whenever a refresh fetches server state.
    refresh_generation: AtomicU64,
    /// Whether a push arrived that no `get_changes_sync` call has started after.
    push_pending: AtomicBool,
    /// The server copy of the last save, for the load that follows it.
    saved_answer: Slot<SavedAnswer>,
    /// Whether a calendar colour push failed transiently and should retry on the next refresh.
    color_retry_pending: AtomicBool,
    /// Temporary declined events whose cleanup destroy failed transiently.
    pending_decline_removals: Slot<Mutex<BTreeSet<PendingRemoval>>>,
    /// A save of a new event holds this lock.
    new_event_saves: Slot<Mutex<()>>,
    /// The server copy of each new event that this process uploaded, by its offline uid.
    uploaded: Slot<Mutex<HashMap<String, Uploaded>>>,
    /// The uid and the title of each create of this process that got no answer, by the offline uid.
    unanswered: Slot<Mutex<HashMap<String, (String, String)>>>,
    /// The server and the account of the rows in the cache, while they are certain.
    settled_origin: Slot<Mutex<Option<String>>>,
    /// The texts of the offline saves of this process.
    editions: Slot<Mutex<Editions>>,
    /// The free name of each time zone that a client gave last with other rules than EDS has.
    given_zones: Slot<Mutex<BTreeMap<String, CString>>>,
}

/// The server copy of a new event.
#[derive(Clone)]
struct Uploaded {
    id: String,
    /// Whether the server had the event before, such as an invitation. Then the upload
    /// was an edit, and the deletion of the new event must keep the event.
    is_older: bool,
}

/// Class struct holding vfunc pointers.
#[repr(C)]
pub struct JmapCalBackendClass {
    pub parent_class: ECalMetaBackendClass,
}

impl Deref for JmapCalBackend {
    type Target = MetaState<CalSync>;

    fn deref(&self) -> &Self::Target {
        &self.state
    }
}

impl JmapCalBackend {
    /// Creates a detached test instance without GObject initialization.
    #[cfg(feature = "testing")]
    pub fn detached() -> Box<Self> {
        // SAFETY: Parent fields are zeroable integers or pointers. Zeroed Slot is empty.
        let backend: Box<Self> = unsafe { zeroed_box() };
        backend.state.session.init(RwLock::new(None));
        backend.last_known_color.init(RwLock::new(None));
        backend.cal_email_address.init(RwLock::new(None));
        backend.cal_email_scope.init(RwLock::new(None));
        backend.state.push.init(Mutex::new(None));
        backend.saved_answer.init(SavedAnswer::default());
        backend.new_event_saves.init(Mutex::default());
        backend.uploaded.init(Mutex::default());
        backend.settled_origin.init(Mutex::default());
        backend.editions.init(Mutex::default());
        backend.given_zones.init(Mutex::default());
        backend
            .pending_decline_removals
            .init(Mutex::new(BTreeSet::new()));
        backend
    }

    /// Runs `f` against the active connection under a read lock (testing only).
    #[cfg(feature = "testing")]
    pub fn inspect_connection<R>(&self, f: impl FnOnce(&CalSync) -> R) -> Option<R> {
        let session = self.session()?;
        let guard = read(session);
        guard.as_ref().map(f)
    }

    /// Whether a push arrived that no `get_changes_sync` call has covered yet (testing only).
    #[cfg(feature = "testing")]
    pub fn push_pending(&self) -> bool {
        self.push_pending.load(Ordering::Acquire)
    }

    /// Sets the pending-push flag without scheduling an EDS refresh (testing only).
    #[cfg(feature = "testing")]
    pub fn set_push_pending(&self) {
        self.push_pending.store(true, Ordering::Release);
    }

    /// Accesses the session slot if initialized.
    fn session(&self) -> Option<&RwLock<Option<CalSync>>> {
        self.state.session.get()
    }

    /// Sets the answer of [`Self::is_settled_elsewhere`]. `None` for "not certain".
    fn settle(&self, origin: Option<String>) {
        if let Some(settled) = self.settled_origin.get() {
            *lock(settled) = origin;
        }
    }

    /// Whether the rows are certainly of a different account than `here`.
    ///
    /// This does not read the cache, which a refresh locks while it waits for its server.
    pub(crate) fn is_settled_elsewhere(&self, here: Option<&str>) -> bool {
        let settled = self.settled_origin.get().map(lock);
        settled.is_some_and(|settled| {
            settled
                .as_deref()
                .is_some_and(|settled| origin::is_other(here, settled))
        })
    }

    /// Accesses the last known color slot if initialized.
    pub fn last_known_color(&self) -> Option<&RwLock<Option<Option<String>>>> {
        self.last_known_color.get()
    }

    /// Accesses the resolved calendar email address slot if initialized.
    pub fn cal_email_address(&self) -> Option<&RwLock<Option<String>>> {
        self.cal_email_address.get()
    }

    /// The texts of the offline saves of this process.
    pub(crate) fn editions(&self) -> Option<&Mutex<Editions>> {
        self.editions.get()
    }

    /// Records a temporary declined event whose cleanup destroy failed
    /// transiently, so the next refresh removes it before fetching changes.
    fn note_pending_decline_removal(&self, event: PendingRemoval) {
        if let Some(slot) = self.pending_decline_removals.get() {
            lock(slot).insert(event);
        }
    }

    /// Destroys any temporary declined events whose earlier cleanup failed.
    ///
    /// Runs before fetching changes or listing so a declined meeting does not
    /// appear in the user's calendar. An event whose removal fails again waits
    /// for the next refresh, and this refresh goes on.
    fn flush_pending_decline_removals(&self, sync: &CalSync) {
        let Some(slot) = self.pending_decline_removals.get() else {
            return;
        };
        let pending = std::mem::take(&mut *lock(slot));
        if pending.is_empty() {
            return;
        }
        let here = origin::of_client(sync.client(), sync.account_id());
        for event in pending {
            if event.origin != here {
                continue;
            }
            match sync.remove_declined(&event.uid) {
                Ok(()) | Err(SyncError::NotFound(_) | SyncError::OwnMeeting) => {}
                Err(SyncError::Client(ref err)) if refusal(err).is_some() => {}
                Err(failure) => {
                    tracing::warn!(uid = event.uid, %failure, "a declined event stays for now");
                    lock(slot).insert(event);
                }
            }
        }
    }

    /// Sends a declined invitation answer through the live connection and records
    /// any failed cleanup destroy on this backend (testing only).
    #[cfg(feature = "testing")]
    pub fn answer_declined(&self, icalendar: &str, cached: bool) -> Result<(), SyncError> {
        let Some(session) = self.session() else {
            return Err(SyncError::Client(jmap_client::Error::Transport(
                "not connected".to_owned(),
            )));
        };
        let guard = read(session);
        let Some(sync) = guard.as_ref() else {
            return Err(SyncError::Client(jmap_client::Error::Transport(
                "not connected".to_owned(),
            )));
        };
        let mut pending = None;
        let result = ops::answer_outcome(sync, icalendar, cached, &mut pending);
        if let Some(event) = pending {
            self.note_pending_decline_removal(event);
        }
        result
    }
}

// SAFETY: Both structs are #[repr(C)] and start with ECalMetaBackend structs.
// ECalMetaBackend derives from GObject.
unsafe impl ObjectSubclass for JmapCalBackend {
    const NAME: &'static CStr = c"ECalBackendJmap";
    type Instance = JmapCalBackend;
    type Class = JmapCalBackendClass;

    fn parent_type() -> GType {
        // SAFETY: Initializing the GType requires no preconditions.
        unsafe { e_cal_meta_backend_get_type() }
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: `class` points to an allocated class struct containing parent fields.
        let vfuncs = unsafe { &mut (*class).parent_class };
        // Takes the colour baseline before the source can change.
        vfuncs
            .parent_class
            .parent_class
            .parent_class
            .parent_class
            .constructed = Some(constructed);
        vfuncs.connect_sync = Some(connect_sync);
        vfuncs.disconnect_sync = Some(disconnect_sync);
        vfuncs.list_existing_sync = Some(list_existing_sync);
        vfuncs.get_changes_sync = Some(get_changes_sync);
        vfuncs.load_component_sync = Some(load_component_sync);
        vfuncs.save_component_sync = Some(save_component_sync);
        vfuncs.remove_component_sync = Some(remove_component_sync);
        vfuncs.source_changed = Some(source_changed);

        // Overrides parent property lookup to append scheduling capabilities.
        vfuncs.parent_class.parent_class.impl_get_backend_property = Some(get_backend_property);

        // Overrides parent get_free_busy_sync slot.
        vfuncs.parent_class.get_free_busy_sync = Some(get_free_busy_sync);

        // Overrides parent discard_alarm_sync to forward dismissed alarms to the server.
        vfuncs.parent_class.discard_alarm_sync = Some(discard_alarm_sync);

        // Overrides parent receive_objects_sync to mark received changes.
        vfuncs.parent_class.receive_objects_sync = Some(receive_objects_sync);

        // Keeps apart the time zones that clients give with one name and different rules.
        vfuncs.parent_class.add_timezone_sync = Some(add_timezone_sync);

        // Finds the row of an occurrence that a client names by its time in UTC.
        vfuncs.parent_class.get_object_sync = Some(get_object_sync);

        // Wrap ECalBackendSync write vfuncs so a concurrent refresh cannot be
        // overwritten by a save that loaded an older server version before locking.
        vfuncs.parent_class.create_objects_sync = Some(create_objects_sync);
        vfuncs.parent_class.modify_objects_sync = Some(modify_objects_sync);
        // Marks the saves of a client, as the three other write vfuncs do.
        vfuncs.parent_class.remove_objects_sync = Some(remove_objects_sync);

        // Installs host reachability callback on EBackendClass.
        vfuncs
            .parent_class
            .parent_class
            .parent_class
            .get_destination_address = Some(get_destination_address);
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: `instance` points to an allocated instance struct with empty slots.
        unsafe {
            (*instance).state.session.init(RwLock::new(None));
            (*instance).last_known_color.init(RwLock::new(None));
            (*instance).cal_email_address.init(RwLock::new(None));
            (*instance).cal_email_scope.init(RwLock::new(None));
            (*instance).state.push.init(Mutex::new(None));
            (*instance).saved_answer.init(SavedAnswer::default());
            (*instance)
                .pending_decline_removals
                .init(Mutex::new(BTreeSet::new()));
            (*instance).new_event_saves.init(Mutex::default());
            (*instance).uploaded.init(Mutex::default());
            (*instance).unanswered.init(Mutex::default());
            (*instance).settled_origin.init(Mutex::default());
            (*instance).editions.init(Mutex::default());
            (*instance).given_zones.init(Mutex::default());
            // GObject removes the handler when it finalizes the instance.
            g_signal_connect_data(
                instance.cast(),
                c"refresh-completed".as_ptr(),
                gcallback(
                    refresh_completed
                        as unsafe extern "C" fn(*mut ECalMetaBackend, glib_sys::gpointer),
                ),
                ptr::null_mut(),
                None,
                0,
            );
            view_rows::watch(instance.cast());
        }
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // Stop push worker thread before dropping connection resources.
        // SAFETY: Instance is finalizing and no active references remain.
        unsafe { (*instance).state.push.clear() };
        // SAFETY: Instance is finalizing and no active references remain.
        unsafe {
            (*instance).state.session.clear();
            (*instance).last_known_color.clear();
            (*instance).cal_email_address.clear();
            (*instance).cal_email_scope.clear();
            (*instance).saved_answer.clear();
            (*instance).pending_decline_removals.clear();
            (*instance).new_event_saves.clear();
            (*instance).uploaded.clear();
            (*instance).unanswered.clear();
            (*instance).settled_origin.clear();
            (*instance).editions.clear();
            (*instance).given_zones.clear();
        }
    }
}

/// Returns the parent class struct for chaining up vfuncs.
pub fn parent_class() -> Option<&'static ECalMetaBackendClass> {
    // SAFETY: Resolves parent class pointer from registered GType.
    unsafe {
        subclass::parent_class::<ECalMetaBackendClass>(
            <JmapCalBackend as ObjectSubclass>::parent_type(),
        )
    }
}

// ---------------------------------------------------------------------------
// the vfunc slots

/// Chains up, then sets the colour baseline: the colour of the last fan-out, or
/// the colour of the source if none is stored.
unsafe extern "C" fn constructed(object: *mut GObject) {
    // SAFETY: GObject gives a valid instance of this type, alive for the call.
    unsafe {
        let chain = parent_class().and_then(|class| {
            class
                .parent_class
                .parent_class
                .parent_class
                .parent_class
                .constructed
        });
        if let Some(chain) = chain {
            chain(object);
        }
        guard("constructed", (), || {
            let Some(backend) = instance(object.cast()) else {
                return;
            };
            // No refresh holds the cache yet.
            backend.settle(origin_of_rows(object.cast()));
            if let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(object.cast())) {
                large_rules::remove(cache.as_ptr());
                old_zones::add_missing(cache.as_ptr());
            }
            moved_base::register(object);
            let source = e_backend_get_source(object.cast());
            if let Some(slot) = backend.last_known_color() {
                let stored = jmap_config::server_color::read(source);
                *write(slot) = Some(stored.or_else(|| marshal::selectable_color(source)));
            }
        });
    }
}

unsafe extern "C" fn connect_sync(
    meta_backend: *mut ECalMetaBackend,
    credentials: *const ENamedParameters,
    out_auth_result: *mut ESourceAuthenticationResult,
    // Certificate out-parameters are left untouched; TLS errors surface via transport failure.
    _out_certificate_pem: *mut *mut gchar,
    _out_certificate_errors: *mut GTlsCertificateFlags,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: `meta_backend` is a valid instance pointer, out-parameters are writable, and cancellable is valid or null.
    unsafe {
        guard_bool("connect_sync", error, || {
            let Some(backend) = instance(meta_backend) else {
                return fail_offline(error);
            };

            let source = e_backend_get_source(meta_backend.cast());
            if !source.is_null() && jmap_config::ended_share::read(source).is_some() {
                tracing::debug!("the share ended; keeping the calendar offline");
                backend.stop_push();
                backend.drop_connection();
                write_auth_result(out_auth_result, E_SOURCE_AUTHENTICATION_UNKNOWN);
                jmap_backend_core::error::set_gerror(
                    error,
                    &jmap_client::Error::Unreachable(
                        "this calendar is no longer shared with you".to_owned(),
                    ),
                );
                return GFALSE;
            }

            // Avoid re-opening an already active connection.
            if backend.is_connected() {
                tracing::debug!("reusing existing calendar connection");
                write_auth_result(out_auth_result, ACCEPTED_AUTH_RESULT);
                return GTRUE;
            }

            let Some(open) =
                connect::connect(source, credentials, cancellable, out_auth_result, error)
            else {
                return GFALSE;
            };

            // The server sends invitations; each change can still suppress its own message.
            let sync = open.sync.with_server_scheduling(true);
            let (identities, identities_loaded) =
                match sync.client().participant_identities(sync.account_id()) {
                    Ok(list) => (list, true),
                    Err(failure) => {
                        tracing::debug!(
                            account_id = sync.account_id().as_str(),
                            ?failure,
                            "could not load participant identities for cal-email-address"
                        );
                        (Vec::new(), false)
                    }
                };
            let source_user = if source.is_null() {
                None
            } else {
                e_source_authentication_get_type();
                extension_if_present::<ESourceAuthentication>(
                    source,
                    E_SOURCE_EXTENSION_AUTHENTICATION,
                )
                .and_then(|auth| take_string(e_source_authentication_dup_user(auth)))
            };
            let resolved_email = scheduling::preferred_email_address(
                &identities,
                Some(&sync.client().session().username),
                source_user.as_deref(),
            );
            let scope = if source.is_null() {
                None
            } else {
                SourceConfig::from_source(source)
                    .ok()
                    .map(|config| EmailAddressScope::from_config(&config))
            };
            let cache_email_path = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))
                .and_then(|cache| {
                    let filename = e_cache_get_filename(cache.as_ptr().cast());
                    if filename.is_null() {
                        return None;
                    }
                    let path = Path::new(OsStr::from_bytes(CStr::from_ptr(filename).to_bytes()));
                    scheduling::cached_email_path(path)
                });
            let effective_email = if identities_loaded {
                if let (Some(scope), Some(path)) = (scope.as_ref(), cache_email_path.as_deref())
                    && let Err(err) =
                        scheduling::write_cached_email_file(path, scope, resolved_email.as_deref())
                {
                    tracing::warn!(?err, "could not update persisted cal-email-address");
                }
                resolved_email
            } else {
                let persisted = match (scope.as_ref(), cache_email_path.as_deref()) {
                    (Some(scope), Some(path)) => scheduling::read_cached_email_file(path, scope),
                    _ => None,
                };
                if persisted.is_some() {
                    persisted
                } else {
                    if let (Some(scope), Some(path), Some(email)) = (
                        scope.as_ref(),
                        cache_email_path.as_deref(),
                        resolved_email.as_deref(),
                    ) && let Err(err) =
                        scheduling::write_cached_email_file(path, scope, Some(email))
                    {
                        tracing::warn!(?err, "could not persist fallback cal-email-address");
                    }
                    resolved_email
                }
            };
            if let Some(addr_slot) = backend.cal_email_address() {
                let mut addr = write(addr_slot);
                if let Some(scope_slot) = backend.cal_email_scope.get() {
                    *write(scope_slot) = scope;
                }
                *addr = effective_email;
            }
            tracing::debug!(
                account_id = sync.account_id().as_str(),
                calendar_id = sync.calendar_id().as_str(),
                writable = open.writable,
                "calendar backend connected"
            );
            // Push starts after connection is stored so refreshes find a live session.
            backend.install_connection(
                sync,
                |sync| start_push(meta_backend, sync),
                |sync| push::authorization_headers(sync.client()),
            );
            // The user can change the colour while there is no connection.
            // A fan-out can run now. It writes the colour first, so read that last.
            let shown = jmap_config::server_color::read(source);
            let color = marshal::selectable_color(source);
            drop_replaced_color(backend, color.as_deref(), shown.as_deref());
            reconcile_color(meta_backend, backend, color, cancellable);
            // Sets writable on the backend; EDS overwrites connected-writable from this value.
            e_cal_backend_set_writable(
                meta_backend.cast(),
                if open.writable { GTRUE } else { GFALSE },
            );
            GTRUE
        })
    }
}

unsafe extern "C" fn disconnect_sync(
    meta_backend: *mut ECalMetaBackend,
    _cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        guard_bool("disconnect_sync", error, || {
            // No-op if already disconnected.
            if let Some(backend) = instance(meta_backend) {
                // Stop push before dropping connection credentials.
                let unsubscribed = backend.stop_push();
                let dropped = backend.drop_connection();
                tracing::debug!(dropped, unsubscribed, "calendar backend disconnected");
            }
            GTRUE
        })
    }
}

unsafe extern "C" fn list_existing_sync(
    meta_backend: *mut ECalMetaBackend,
    out_new_sync_tag: *mut *mut gchar,
    out_existing_objects: *mut *mut GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        let listed = with_connection(
            "list_existing_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                if let Some(backend) = instance(meta_backend) {
                    backend.flush_pending_decline_removals(sync);
                }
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
                        files::store_in_list(meta_backend, *out_existing_objects, cancellable);
                    }
                }
                listed
            },
        );
        if listed != GFALSE
            && let Some(backend) = instance(meta_backend)
            && backend.color_retry_pending.load(Ordering::Acquire)
        {
            let source = e_backend_get_source(meta_backend.cast());
            reconcile_color(
                meta_backend,
                backend,
                marshal::selectable_color(source),
                cancellable,
            );
        }
        listed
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
unsafe fn settle_origin(meta_backend: *mut ECalMetaBackend, sync: &CalSync) -> Rows {
    guard("settle_origin", Rows::OfThisServer, || {
        let now = origin::of_client(sync.client(), sync.account_id());
        // SAFETY: the contract of this function. The cache is a reference that this function owns.
        unsafe {
            let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
                return Rows::OfThisServer;
            };
            let cache = cache.as_ptr().cast();
            let known = origin_of_rows(meta_backend);
            let other = origin::is_other(known.as_deref(), &now);
            if let Some(backend) = instance(meta_backend) {
                // The end of the listing changes the origin, and only the cache knows it then.
                backend.settle((!other).then(|| now.clone()));
            }
            if other && !refused_uploads::not_sent(cache).is_empty() {
                return Rows::Wait;
            }
            if other {
                tracing::info!(
                    "the account has a different server now, so the cache is listed again"
                );
                e_cal_meta_backend_set_sync_tag(meta_backend, ptr::null());
                origin::expect(cache, &now);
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
pub(crate) unsafe fn origin_of_rows(meta_backend: *mut ECalMetaBackend) -> Option<String> {
    guard("origin_of_rows", None, || {
        // SAFETY: the contract of this function. The cache is a reference that this function owns.
        unsafe {
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))?;
            origin::of_rows(cache.as_ptr().cast(), || {
                take_string(e_cal_meta_backend_dup_sync_tag(meta_backend))
                    .is_some_and(|tag| !tag.is_empty())
            })
        }
    })
}

#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
unsafe extern "C" fn get_changes_sync(
    meta_backend: *mut ECalMetaBackend,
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
    guard("mark_pending_again", (), || {
        // SAFETY: a live backend; the call gives a new reference or NULL.
        if let Some(cache) = unsafe { Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) }
        {
            // SAFETY: a live cache, also for the lookup of the occurrences.
            unsafe {
                refused_uploads::mark_pending_again(cache.as_ptr().cast(), |uid| {
                    occurrence_rows(cache.as_ptr(), uid)
                });
                waiting_moves::prune(cache.as_ptr().cast());
            }
        }
    });
    let mut list_instead = false;
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        let reported = with_connection(
            "get_changes_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                list_instead = false;
                // The request that follows gets the changes of each push up
                // to now. Clear the flag here, not on vfunc entry: a session
                // lost before this point must leave a pending push pending.
                if let Some(backend) = instance(meta_backend) {
                    backend.push_pending.store(false, Ordering::Release);
                    backend.flush_pending_decline_removals(sync);
                }
                match settle_origin(meta_backend, sync) {
                    Rows::OfThisServer => {}
                    Rows::Forgotten => {
                        if let Some(cache) =
                            Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))
                        {
                            deleted_creates::forget_all(cache.as_ptr().cast());
                        }
                        list_instead = true;
                        return GTRUE;
                    }
                    Rows::Wait => return GTRUE,
                }
                if let Err(failure) = remove_deleted_creates(meta_backend, sync) {
                    return fail_bool(error, &failure, ops::to_gerror);
                }
                let changes = |earlier: &dyn Fn(&str) -> Option<String>| {
                    ops::get_changes(
                        sync,
                        earlier,
                        last_sync_tag,
                        is_repeat,
                        out_new_sync_tag,
                        out_repeat,
                        out_created_objects,
                        out_modified_objects,
                        out_removed_objects,
                        error,
                    )
                };
                let outcome = with_cached_extra(meta_backend, cancellable, None, |cached| {
                    Some(changes(&|uid| latest_version(cached, uid)))
                })
                .unwrap_or_else(|| changes(&|_| None));
                match outcome {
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
                            files::store_in_list(meta_backend, *out_modified_objects, cancellable);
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
        if !list_instead {
            if reported != GFALSE
                && let Some(backend) = instance(meta_backend)
                && backend.color_retry_pending.load(Ordering::Acquire)
            {
                let source = e_backend_get_source(meta_backend.cast());
                reconcile_color(
                    meta_backend,
                    backend,
                    marshal::selectable_color(source),
                    cancellable,
                );
            }
            return reported;
        }
        // The parent lists the calendar when the changes cannot be calculated.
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
        listed
    }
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
    meta_backend: *mut ECalMetaBackend,
    created: *mut GSList,
    cancellable: *mut GCancellable,
) -> *mut GSList {
    // SAFETY: a live backend, a valid list, and the UID strings of that list.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return created;
        };
        with_cached_extra(meta_backend, cancellable, created, |cached| {
            marshal::drop_cached(created, |uid| {
                let state = e_cal_cache_get_offline_state(
                    cache.as_ptr(),
                    uid,
                    ptr::null(),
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

/// The cache rows of the changed occurrences of the series `uid`.
///
/// # Safety
///
/// `cache` must be a live `ECalCache`.
unsafe fn occurrence_rows(cache: *mut ECalCache, uid: &str) -> Vec<String> {
    let c_uid = cstring_lossy(uid);
    let mut components: *mut GSList = ptr::null_mut();
    let mut rows = Vec::new();
    // SAFETY: a live cache and a NUL-terminated string. The call gives a list of
    // live components, which this function frees.
    unsafe {
        e_cal_cache_get_components_by_uid(
            cache,
            c_uid.as_ptr(),
            &mut components,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut link = components;
        while !link.is_null() {
            rows.extend(cache_row((*link).data.cast()).filter(|row| row != uid));
            link = (*link).next;
        }
        e_util_free_nullable_object_slist(components);
    }
    rows
}

/// Keeps `sent`, the text of an upload with no answer, as the extra of the new event `uid`.
///
/// The next upload compares with it. EDS keeps the extra when the user edits the event.
///
/// # Safety
///
/// `cache` must be a live `ECalCache`.
unsafe fn note_sent_create(cache: *mut ECalCache, uid: &str, sent: &str) {
    // SAFETY: the contract of this function.
    unsafe { set_component_extra(cache, uid, sent) };
}

/// Sets the extra of the event `uid`, also for each changed occurrence.
///
/// When the user edits an occurrence, EDS gives the extra of its row to all rows.
///
/// # Safety
///
/// `cache` must be a live `ECalCache`.
unsafe fn set_component_extra(cache: *mut ECalCache, uid: &str, extra: &str) {
    // SAFETY: the contract of this function.
    let rows = unsafe { occurrence_rows(cache, uid) };
    let (uid, extra) = (cstring_lossy(uid), cstring_lossy(extra));
    let rids = rows
        .iter()
        .filter_map(|row| Some(cstring_lossy(row.split_once('\n')?.1)));
    for rid in iter::once(None).chain(rids.map(Some)) {
        // SAFETY: a live cache, and NUL-terminated strings or NULL.
        let stored = unsafe {
            e_cal_cache_set_component_extra(
                cache,
                uid.as_ptr(),
                rid.as_ref().map_or(ptr::null(), |rid| rid.as_ptr()),
                extra.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if stored == GFALSE {
            tracing::warn!("could not note the upload of an event");
        }
    }
}

/// Keeps the text of an update with no answer in the extra of the row `row`.
///
/// The server can have the update. Then the next save compares with this text. With
/// `is_create`, the row is a new event or a moved one, and it has no server version. The base is
/// then the text of a create in the extra, or what the event brought from another calendar.
/// `in_known_row` tells that the event took the row of its own waiting deletion.
///
/// # Safety
///
/// As [`save_component_sync`], and `cache` must be the live cache of `meta_backend`.
unsafe fn note_sent_update(
    meta_backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    row: &str,
    instances: *const GSList,
    is_create: bool,
    in_known_row: bool,
) {
    // SAFETY: the contract of this function. A refresh cannot write the extra under the lock.
    unsafe {
        let Some(saved) = marshal::icalendar_from_instances(instances, meta_backend.cast()) else {
            return;
        };
        let (text, _) = edit_base::unstamp(&saved.icalendar);
        // The base of a move or of an open editor is in the text, and not in the row.
        let given = edit_base::without_property(&text, ops::GIVEN_BASE).1;
        let here = origin_of_rows(meta_backend);
        let given = given
            .and_then(|given| moved_base::decoded(&given, here.as_deref()?))
            .and_then(|given| edit_base::versions_of(&given).into_iter().next())
            .filter(|base| is_create || moved_base::is_version_of(base, row));
        let given_sent = moved_base::sent_for(&text, here.as_deref().unwrap_or_default())
            .and_then(|(given, _)| edit_base::versions_of(&given).into_iter().next());
        // The same order as in the save.
        let mut base = if is_create {
            given_sent.or(given)
        } else {
            given.or(given_sent)
        };
        let is_moved = edit_base::without_property(&text, ops::GIVEN_UID)
            .1
            .is_some();
        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        let extra = component_extra(cache, row);
        let extra = extra
            .as_ref()
            .map_or("".into(), |extra| extra.to_string_lossy());
        let sent = jmap_cal_sync::in_zone_of_series(&saved.icalendar, &extra);
        let text = sent.map_or(text, |sent| edit_base::unstamp(&sent).0);
        let text = ops::without_private(&text);
        if base.is_none() && !is_moved {
            base = jmap_cal_sync::base_of_rows(&saved.icalendar, &extra);
        }
        // EDS calls the first offline edit of an occurrence a create, also in a row of the server.
        let is_edit = |base| {
            let is_known = !is_moved && ops::has_version(&extra);
            !is_create || (is_known && moved_base::is_version_of(base, row))
        };
        let noted = match &base {
            // The next save and a deletion look for the event of that create.
            Some(base) if is_create && in_known_row && !ops::has_version(&extra) => {
                edit_base::with_sent(&ops::extra_of_return(base), None, &text)
            }
            Some(base) if !ops::has_version(&extra) => {
                Some(edit_base::with_sent_since(&extra, base, &text))
            }
            Some(base) if is_edit(base) => {
                let extra = edit_base::with_base(&extra, base);
                edit_base::with_sent(&extra, Some(&edit_base::revision_of(base)), &text)
            }
            _ => {
                let stamp = edit_base::oldest_stamp(&saved.icalendar, &extra);
                // The text of a create has no stamp that the extra knows.
                let known =
                    |stamp: &String| !is_create || edit_base::only_version(&extra, stamp).is_some();
                let stamp = stamp.filter(known);
                edit_base::with_sent(&extra, stamp.as_deref(), &text)
            }
        };
        if let Some(extra) = noted {
            set_component_extra(cache, row, &extra);
        }
        e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);
    }
}

/// The key of `component` in the cache: the uid, and the recurrence id of an occurrence.
///
/// # Safety
///
/// `component` must be a live component.
pub(crate) unsafe fn cache_row(component: *mut ECalComponent) -> Option<String> {
    // SAFETY: a live component. The id is freed here.
    unsafe {
        let id = e_cal_component_get_id(component);
        if id.is_null() {
            return None;
        }
        let uid = read_string(e_cal_component_id_get_uid(id));
        let rid = read_string(e_cal_component_id_get_rid(id)).filter(|rid| !rid.is_empty());
        e_cal_component_id_free(id.cast());
        Some(match rid {
            Some(rid) => format!("{}\n{rid}", uid?),
            None => uid?,
        })
    }
}

unsafe extern "C" fn load_component_sync(
    meta_backend: *mut ECalMetaBackend,
    uid: *const gchar,
    extra: *const gchar,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    let mut retry_uid = None;
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        let loaded = with_connection(
            "load_component_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                retry_uid = None;
                let loaded = match saved_answer_state(meta_backend, uid, extra) {
                    state @ (SavedMatch::Fresh | SavedMatch::Stale) => {
                        ops::load_saved_component_with_retry(
                            sync,
                            uid,
                            extra,
                            matches!(state, SavedMatch::Stale),
                            out_component,
                            out_extra,
                            &mut retry_uid,
                            error,
                        )
                    }
                    SavedMatch::Other => ops::load_component_with_retry(
                        sync,
                        uid,
                        extra,
                        out_component,
                        out_extra,
                        &mut retry_uid,
                        error,
                    ),
                };
                if loaded == GFALSE || out_component.is_null() || (*out_component).is_null() {
                    retry_uid = None;
                    return loaded;
                }
                let component = *out_component;
                let stored = files::store(meta_backend, component, cancellable, error);
                if !stored {
                    retry_uid = None;
                    g_object_unref(component.cast());
                    *out_component = ptr::null_mut();
                    if !out_extra.is_null() && !(*out_extra).is_null() {
                        g_free((*out_extra).cast());
                        *out_extra = ptr::null_mut();
                    }
                    return GFALSE;
                }
                GTRUE
            },
        );
        // Update the sync tag after `with_connection` drops the session lock so
        // the `e_cache_lock` -> `session` lock order is preserved.
        if loaded != GFALSE
            && let Some(uid) = retry_uid
        {
            note_retry_uids(meta_backend, &[uid], false);
        }
        loaded
    }
}

/// Adds `uids` to the stored sync tag's retry set so the next refresh asks for them again.
///
/// When `cache_locked` is false, acquires `e_cache_lock(WRITE)` around the read-modify-write
/// so concurrent refreshes cannot interleave. Must not be called while holding the session lock
/// unless `cache_locked` is already true.
///
/// # Safety
///
/// `meta_backend` must be a live `ECalMetaBackend`.
unsafe fn note_retry_uids(meta_backend: *mut ECalMetaBackend, uids: &[String], cache_locked: bool) {
    if uids.is_empty() {
        return;
    }
    guard("note_retry_uids", (), || {
        // SAFETY: `meta_backend` is live by this function's contract; `cache` is owned here.
        unsafe {
            let cache = if cache_locked {
                None
            } else {
                let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))
                else {
                    return;
                };
                e_cache_lock(cache.as_ptr().cast(), E_CACHE_LOCK_WRITE);
                Some(cache)
            };
            if let Some(current) = take_string(e_cal_meta_backend_dup_sync_tag(meta_backend))
                && let Some(updated) =
                    jmap_cal_sync::retry_in_sync_tag(&current, uids.iter().map(String::as_str))
            {
                let c_tag = cstring_lossy(&updated);
                e_cal_meta_backend_set_sync_tag(meta_backend, c_tag.as_ptr());
            }
            if let Some(cache) = cache {
                e_cache_unlock(cache.as_ptr().cast(), E_CACHE_UNLOCK_COMMIT);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
unsafe extern "C" fn save_component_sync(
    meta_backend: *mut ECalMetaBackend,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    instances: *const GSList,
    extra: *const gchar,
    // Operation flags indicate whether user suppressed iTIP dispatch.
    opflags: ECalOperationFlags,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Follows safety requirements of connect_sync, with instances pointing to valid ECalComponent list.
    // `cache` is a reference that this function owns.
    unsafe {
        let left = guard("instances_left", None, || split::instances_left(instances));
        let instances = left.as_ref().map_or(instances, |left| left.as_ptr());
        guard("write_end_date", (), || {
            if let Some(series) = master_of(instances) {
                split::write_end(meta_backend, series);
            }
        });
        let row = guard("cached_row", None, || {
            let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))?;
            let row = cache_row(master_of(instances)?)?;
            let pending = refused_uploads::pending(cache.as_ptr().cast(), &row);
            Some((cache, row, pending))
        });
        // The user can make a deleted event again before the deletion reaches the server.
        let made_again = guard("made_again", None, || {
            let (cache, ..) = row.as_ref()?;
            let notes = deleted_creates::all(cache.as_ptr().cast());
            if notes.is_empty() {
                return None;
            }
            let saved = marshal::icalendar_from_instances(instances, meta_backend.cast())?;
            let (uid, _) = jmap_cal_sync::created_name(&saved.icalendar)?;
            // A copy names the uid of its original, which can be the deleted event.
            let is_copy = given_uid(&cstring_lossy(&saved.icalendar))
                .is_some_and(|given| jmap_cal_sync::is_generated_uid(&given));
            let is_same = |note: &DeletedCreate| !is_copy || note.id.is_none();
            let is_noted = notes.iter().any(|note| note.uid == uid && is_same(note));
            is_noted.then_some(uid)
        });
        // EDS takes no lock, so the user can save a new event while its upload runs.
        let saves = match &row {
            Some((_, _, Some(Pending::Created))) => lock_new_event_saves(meta_backend),
            _ => None,
        };
        let earlier: Option<CString>;
        // The server does not know an event that no upload brought to it.
        let (overwrite_existing, extra) = match &row {
            Some((cache, row, Some(Pending::Created))) => {
                // The other save can have changed the extra. Read it before the check of the row.
                earlier = component_extra(cache.as_ptr(), row);
                if !has_row(cache.as_ptr(), row) && !ClientSave::runs() {
                    tracing::debug!("the offline event has no row any more, so nothing waits");
                    return GTRUE;
                }
                (
                    GFALSE,
                    earlier.as_ref().map_or(ptr::null(), |text| text.as_ptr()),
                )
            }
            // The upload ended after EDS read the row for this save.
            Some((cache, row, None))
                if ClientSave::runs() == (overwrite_existing != GFALSE)
                    && !has_row(cache.as_ptr(), row)
                    && {
                        drop(lock_new_event_saves(meta_backend));
                        uploaded_event(meta_backend, row).is_some()
                    } =>
            {
                if !ClientSave::runs() {
                    tracing::debug!("a client sent the offline event, so nothing waits");
                    return GTRUE;
                }
                (GFALSE, extra)
            }
            _ => (overwrite_existing, extra),
        };
        // EDS keeps no extra when an event takes the row of its own waiting deletion. For a
        // series it can keep the old one, but the text then tells where the event is from.
        let comes_back = overwrite_existing != GFALSE
            && matches!(&row, Some((_, _, Some(Pending::Modified))))
            && (!read_string(extra).is_some_and(|extra| ops::has_version(&extra))
                || given_uid_of(instances).is_some());
        // An earlier try can have created the event. That text is no version of the original.
        let created_again = guard("is_extra_of_return", None, || {
            let is_waiting = matches!(&row, Some((_, _, Some(Pending::Modified))));
            let extra =
                read_string(extra).filter(|_| overwrite_existing != GFALSE && is_waiting)?;
            ops::is_extra_of_return(&extra).then(|| cstring_lossy(&extra))
        });
        let comes_back = comes_back || created_again.is_some();
        let extra = created_again.as_ref().map_or(extra, |_| ptr::null());
        // Read it before the connection, because a refresh takes the two locks in this order.
        let of_rows = origin_of_rows(meta_backend);
        // The user moved the event here, and this calendar still had the row from before.
        let moves_here = match (&row, &of_rows) {
            (Some((cache, row, Some(Pending::Modified))), Some(origin)) => {
                waiting_moves::moves_to_old_row(cache.as_ptr().cast(), origin, row)
            }
            _ => false,
        };
        // The same is true for a time zone that only the cache knows.
        let mut zones = None;
        let found = guard_bool("time_zones_of", error, || {
            zones = Some(marshal::time_zones_of(instances, meta_backend.cast()));
            GTRUE
        });
        let Some(zones) = zones.filter(|_| found != GFALSE) else {
            return GFALSE;
        };
        let mut refused = None;
        let mut sent = None;
        let mut retry_uid = None;
        let mut lost_occurrences = Vec::new();
        // The text of a create has no stamp.
        let mut is_create = overwrite_existing == GFALSE || created_again.is_some();
        let saved = with_connection(
            "save_component_sync",
            meta_backend,
            cancellable,
            error,
            |sync, error| {
                retry_uid = None;
                // The id can name a different object on the new server.
                if overwrite_existing != GFALSE
                    && origin::is_other(
                        of_rows.as_deref(),
                        &origin::of_client(sync.client(), sync.account_id()),
                    )
                {
                    let uid = row.as_ref().map_or("", |(_, row, _)| row.as_str());
                    refused = Some(RefusedSave::Deleted);
                    set_raw_gerror(error, ops::to_gerror(&SyncError::NotFound(uid.to_owned())));
                    return GFALSE;
                }
                // Inline any local `file:` attachments on a cloned list so direct
                // callers and ECalMetaBackend both hand inline binary ATTACH lines
                // to the sync layer without mutating the caller's list.
                let Ok(cloned) = with_inline_files(meta_backend, instances, cancellable, error)
                else {
                    return GFALSE;
                };
                let effective_instances = if cloned.is_null() {
                    instances
                } else {
                    cloned.cast_const()
                };

                let before = refresh_generation(meta_backend);
                let (mut overwrite, mut extra) = (overwrite_existing, extra);
                let saved = loop {
                    let saved = ops::save_component_with_retry(
                        sync,
                        overwrite,
                        conflict_resolution,
                        effective_instances,
                        extra,
                        &zones,
                        scheduling::itip(opflags),
                        moves_here,
                        out_new_uid,
                        out_new_extra,
                        &mut refused,
                        &mut sent,
                        &mut retry_uid,
                        &mut lost_occurrences,
                        error,
                    );
                    let is_gone = matches!(refused, Some(RefusedSave::Deleted));
                    if saved != GFALSE || overwrite == GFALSE || !comes_back || !is_gone {
                        break saved;
                    }
                    // The deletion reached the server before, or another client deleted the event.
                    g_clear_error(error);
                    overwrite = GFALSE;
                    is_create = true;
                    // The versions of the event that is gone are no text of a create.
                    extra = created_again
                        .as_ref()
                        .map_or(ptr::null(), |sent| sent.as_ptr());
                };
                e_util_free_nullable_object_slist(cloned);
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
        if saved == GFALSE
            && ClientSave::runs()
            && !error.is_null()
            && g_error_matches(*error, e_client_error_quark(), OUT_OF_SYNC) != GFALSE
        {
            // The user tries again, and needs the version of the server for that.
            e_cal_meta_backend_schedule_refresh(meta_backend);
        }
        // `/changes` can leave out an event that is new and gone again (RFC 8620 section 5.2).
        // For a client save, `with_reconcile` does this after EDS stored the event.
        let uploaded = (saved != GFALSE && !ClientSave::runs() && !out_new_uid.is_null())
            .then(|| read_string(*out_new_uid))
            .flatten();
        if saved != GFALSE {
            guard("note_joined", (), || {
                note_joined(meta_backend, instances, moves_here, out_new_uid);
            });
        }
        if saved != GFALSE
            && let Some(uid) = uploaded.or(retry_uid)
        {
            note_retry_uids(meta_backend, &[uid], false);
        }
        if saved != GFALSE
            && let (Some(uid), Some((cache, ..))) = (&made_again, &row)
        {
            deleted_creates::forget(cache.as_ptr().cast(), uid);
        }
        if saved == GFALSE
            && sent.is_none()
            && refused.is_none()
            && let Some((cache, row, _)) = &row
        {
            let known = overwrite_existing != GFALSE;
            guard("note_sent_update", (), || {
                note_sent_update(
                    meta_backend,
                    cache.as_ptr(),
                    row,
                    instances,
                    is_create,
                    known,
                );
            });
        }
        // A save of a row with no offline change does not wait for the cache here.
        let Some((cache, row, Some(pending))) = row else {
            return saved;
        };
        let cal_cache = cache.as_ptr();
        let cache = cal_cache.cast();
        if saved != GFALSE {
            if !ClientSave::runs() {
                guard("note_uploaded_editions", (), || {
                    note_uploaded_editions(meta_backend, &row, instances, out_new_uid);
                });
                // The upload succeeds, because the deletion of another client wins, as in a refresh.
                guard("notify_lost_occurrences", (), || {
                    for title in &lost_occurrences {
                        let message = message_cstring(&ops::changed_after_deletion(title));
                        e_cal_backend_notify_error(meta_backend.cast(), message.as_ptr());
                    }
                });
            }
            guard("forget_refused_save", (), || {
                refused_uploads::forget(cache, &row);
                if saves.is_none() || out_new_uid.is_null() {
                    return;
                }
                note_uploaded(meta_backend, cal_cache, &row, instances, cancellable);
                // `remove_uploaded_events` needs the text in the row before the id.
                let copy = read_string(*out_new_uid).map(|id| Uploaded {
                    // The extra has the text of an earlier upload.
                    is_older: sent.is_none()
                        && (!read_string(extra).is_some_and(|extra| ops::has_version(&extra))
                            || uploaded_event(meta_backend, &row)
                                .is_some_and(|copy| copy.is_older)),
                    id,
                });
                note_uploaded_event(meta_backend, &row, copy);
                if !ClientSave::runs() && !has_row(cal_cache, &row) {
                    // The user deleted the event during the upload. With no new uid, EDS
                    // does not store the server copy, and the deletion goes on.
                    g_free((*out_new_uid).cast());
                    *out_new_uid = ptr::null_mut();
                }
            });
            return saved;
        }
        // The server can have the event although its answer got lost.
        if let Some(sent) = sent {
            guard("note_sent_create", (), || {
                if comes_back {
                    note_sent_create(cal_cache, &row, &ops::extra_of_return(&sent));
                    return;
                }
                note_sent_create(cal_cache, &row, &sent);
                // The calendar did not have an earlier copy when this create went out.
                note_uploaded_event(meta_backend, &row, None);
                if let Some(slot) = instance(meta_backend).and_then(|one| one.unanswered.get())
                    && let Some(name) = jmap_cal_sync::created_name(&sent)
                {
                    lock(slot).insert(row.clone(), name);
                }
            });
        }
        if ClientSave::runs() {
            return saved;
        }
        let title = |row: String| {
            let icalendar = master_of(instances).map_or(ptr::null_mut(), |master| {
                e_cal_component_get_icalcomponent(master)
            });
            shown_title(icalendar, row)
        };
        // EDS stops the upload of the offline changes at a refusal, and then asks for no changes.
        match refused {
            Some(RefusedSave::Because(reason)) => {
                let kept = guard("keep_refused_save", false, || {
                    let Some(is_new) = refused_uploads::note(cache, &row, pending, &reason) else {
                        return false;
                    };
                    if is_new {
                        let message = message_cstring(&ops::save_refused(&title(row), &reason));
                        e_cal_backend_notify_error(meta_backend.cast(), message.as_ptr());
                    }
                    true
                });
                if kept {
                    // With no new uid, EDS leaves the rows of the cache as they are.
                    g_clear_error(error);
                    return GTRUE;
                }
            }
            // The deletion of another client wins, as in a refresh.
            Some(RefusedSave::Deleted) if pending == Pending::Modified => {
                let message = guard("drop_deleted_event", None, || {
                    let message = message_cstring(&ops::changed_after_deletion(&title(row)));
                    e_cal_backend_notify_error(meta_backend.cast(), message.as_ptr());
                    Some(message)
                });
                if let Some(message) = message {
                    // At this error, EDS removes the rows and goes on with the upload.
                    g_clear_error(error);
                    set_raw_gerror(
                        error,
                        e_cal_client_error_create(
                            E_CAL_CLIENT_ERROR_INVALID_OBJECT,
                            message.as_ptr(),
                        ),
                    );
                    return GFALSE;
                }
            }
            _ => {}
        }
        saved
    }
}

/// Waits until no other thread saves a new event of this calendar.
///
/// # Safety
///
/// `meta_backend` must be NULL or an instance of this type that outlives the guard.
unsafe fn lock_new_event_saves<'a>(
    meta_backend: *mut ECalMetaBackend,
) -> Option<MutexGuard<'a, ()>> {
    // SAFETY: the contract of this function.
    let backend = unsafe { instance(meta_backend) }?;
    backend.new_event_saves.get().map(lock)
}

/// The event that this process uploaded from the row `row`.
///
/// # Safety
///
/// `meta_backend` must be NULL or an instance of this type.
unsafe fn uploaded_event(meta_backend: *mut ECalMetaBackend, row: &str) -> Option<Uploaded> {
    // SAFETY: the contract of this function.
    let backend = unsafe { instance(meta_backend) }?;
    lock(backend.uploaded.get()?).get(row).cloned()
}

/// Sets the answer of [`uploaded_event`].
///
/// # Safety
///
/// As [`uploaded_event`].
unsafe fn note_uploaded_event(
    meta_backend: *mut ECalMetaBackend,
    row: &str,
    copy: Option<Uploaded>,
) {
    // SAFETY: the contract of this function.
    let Some(uploaded) = unsafe { instance(meta_backend) }.and_then(|one| one.uploaded.get())
    else {
        return;
    };
    let mut uploaded = lock(uploaded);
    match copy {
        Some(copy) => uploaded.insert(row.to_owned(), copy),
        None => uploaded.remove(row),
    };
}

/// Takes the name of the event that this process sent from the row `row` with no answer.
///
/// # Safety
///
/// As [`uploaded_event`].
unsafe fn take_unanswered(
    meta_backend: *mut ECalMetaBackend,
    row: &str,
) -> Option<(String, String)> {
    // SAFETY: the contract of this function.
    let backend = unsafe { instance(meta_backend) }?;
    lock(backend.unanswered.get()?).remove(row)
}

/// Removes each event from the server that the user deleted after a create with no answer.
///
/// Fails if a later try can succeed. Then the refresh must stop, because it would show the event.
///
/// # Safety
///
/// `meta_backend` must be a live backend.
unsafe fn remove_deleted_creates(
    meta_backend: *mut ECalMetaBackend,
    sync: &CalSync,
) -> Result<(), SyncError> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return Ok(());
        };
        for deleted in deleted_creates::all(cache.as_ptr().cast()) {
            let is_gone = |id: &str| {
                !has_row(cache.as_ptr(), id) && deleted.id.as_ref().is_none_or(|own| own == id)
            };
            // Another calendar knows the event by its uid, because the create had no answer.
            let names = |id: &str| [id.to_owned(), deleted.uid.clone()];
            let removal = |id: &str| removal_of(meta_backend, sync, &names(id), deleted.flags);
            let refused = match ops::remove_created(sync, &deleted.uid, removal, is_gone) {
                LateRemoval::Done => None,
                LateRemoval::Refused(reason) => Some(reason),
                LateRemoval::Failed(SyncError::Client(failure))
                    if deleted_creates::try_again(cache.as_ptr().cast(), &deleted, &failure) =>
                {
                    return Err(failure.into());
                }
                LateRemoval::Failed(failure) => Some(failure.to_string()),
            };
            if let Some(reason) = refused {
                let title = visible_text(&deleted.title).unwrap_or(deleted.uid.clone());
                let message = message_cstring(&ops::removal_refused(&title, &reason));
                e_cal_backend_notify_error(meta_backend.cast(), message.as_ptr());
            }
            deleted_creates::forget(cache.as_ptr().cast(), &deleted.uid);
        }
        Ok(())
    }
}

/// Whether the cache has the row `row`, also one that waits for its deletion.
///
/// # Safety
///
/// `cache` must be a live `ECalCache`.
unsafe fn has_row(cache: *mut ECalCache, row: &str) -> bool {
    let row = cstring_lossy(row);
    // SAFETY: a live cache and a NUL-terminated string.
    unsafe { e_cache_contains(cache.cast(), row.as_ptr(), E_CACHE_INCLUDE_DELETED) != GFALSE }
}

/// The extra of the row `row`.
///
/// # Safety
///
/// As [`has_row`].
pub(crate) unsafe fn component_extra(cache: *mut ECalCache, row: &str) -> Option<CString> {
    let row = cstring_lossy(row);
    let mut extra: *mut gchar = ptr::null_mut();
    // SAFETY: a live cache, a NUL-terminated string and a valid out pointer. The call gives
    // an owned string.
    let extra = unsafe {
        e_cal_cache_get_component_extra(
            cache,
            row.as_ptr(),
            ptr::null(),
            &mut extra,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        take_string(extra)
    };
    extra.map(|extra| cstring_lossy(&extra))
}

/// Notes in the row of a new event which text the server has now.
///
/// EDS removes the row a moment later. Until then, another save must send only what
/// differs from this text. An upload that waits has the text of the row, which is older
/// than the edit of a client.
///
/// # Safety
///
/// As [`save_component_sync`], and `cache` must be the live cache of `meta_backend`.
unsafe fn note_uploaded(
    meta_backend: *mut ECalMetaBackend,
    cache: *mut ECalCache,
    row: &str,
    instances: *const GSList,
    cancellable: *mut GCancellable,
) {
    // SAFETY: the contract of this function. This function owns the two other lists.
    unsafe {
        let mut in_row: *mut GSList = ptr::null_mut();
        if ClientSave::runs() {
            e_cal_cache_get_components_by_uid(
                cache,
                cstring_lossy(row).as_ptr(),
                &mut in_row,
                cancellable,
                ptr::null_mut(),
            );
        }
        let source = if ClientSave::runs() {
            in_row.cast_const()
        } else {
            instances
        };
        if let Ok(cloned) = with_inline_files(meta_backend, source, cancellable, ptr::null_mut()) {
            let list = if cloned.is_null() {
                source
            } else {
                cloned.cast_const()
            };
            if let Some(text) = marshal::icalendar_from_instances(list, meta_backend.cast()) {
                note_sent_create(cache, row, &edit_base::unstamp(&text.icalendar).0);
            }
            e_util_free_nullable_object_slist(cloned);
        }
        e_util_free_nullable_object_slist(in_row);
    }
}

/// Copies `instances` with each local `file:` attachment as data. Gives NULL if no
/// component has an attachment. The caller frees the list.
///
/// # Safety
///
/// As [`save_component_sync`].
unsafe fn with_inline_files(
    meta_backend: *mut ECalMetaBackend,
    instances: *const GSList,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<*mut GSList, Failed> {
    let has_files = |component: *mut ECalComponent| {
        // SAFETY: the list has NULL or live components.
        !component.is_null() && unsafe { e_cal_component_has_attachments(component) } != GFALSE
    };
    // SAFETY: the contract of this function. The copies are owned by the new list.
    unsafe {
        let components: Vec<*mut ECalComponent> =
            std::iter::successors(instances.as_ref(), |link| link.next.as_ref())
                .map(|link| link.data.cast())
                .collect();
        if !components.iter().any(|component| has_files(*component)) {
            return Ok(ptr::null_mut());
        }
        let mut copies: *mut GSList = ptr::null_mut();
        for component in components.into_iter().filter(|one| !one.is_null()) {
            let copy = e_cal_component_clone(component);
            if copy.is_null() {
                continue;
            }
            copies = g_slist_prepend(copies, copy.cast());
            let event = e_cal_component_get_icalcomponent(copy);
            if has_files(copy)
                && !event.is_null()
                && e_cal_meta_backend_inline_local_attachments_sync(
                    meta_backend,
                    event,
                    cancellable,
                    error,
                ) == GFALSE
            {
                e_util_free_nullable_object_slist(copies);
                return Err(Failed);
            }
        }
        Ok(g_slist_reverse(copies))
    }
}

/// The series in `instances`, or the first occurrence if the series is not there.
///
/// # Safety
///
/// `instances` must be NULL or a valid list of components.
unsafe fn master_of(instances: *const GSList) -> Option<*mut ECalComponent> {
    let mut first = None;
    let mut link = instances;
    // SAFETY: the contract of this function.
    unsafe {
        while !link.is_null() {
            let component = (*link).data.cast::<ECalComponent>();
            if !component.is_null() {
                if e_cal_component_is_instance(component) == GFALSE {
                    return Some(component);
                }
                first = first.or(Some(component));
            }
            link = (*link).next;
        }
    }
    first
}

/// The title of `component` for a message, or `row` if the user can see no title.
///
/// # Safety
///
/// `component` must be NULL or a live component.
pub(crate) unsafe fn shown_title(component: *mut ICalComponent, row: String) -> String {
    if component.is_null() {
        return row;
    }
    // SAFETY: a live component, which owns the string.
    let title = unsafe { read_string(i_cal_component_get_summary(component)) };
    title.and_then(|title| visible_text(&title)).unwrap_or(row)
}

#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
unsafe extern "C" fn remove_component_sync(
    meta_backend: *mut ECalMetaBackend,
    _conflict_resolution: EConflictResolution,
    uid: *const gchar,
    extra: *const gchar,
    object: *const gchar,
    opflags: ECalOperationFlags,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        let created_again = guard("is_extra_of_return", None, || {
            let extra = read_string(extra).filter(|extra| ops::is_extra_of_return(extra));
            if let Some((uid, _)) = extra.and_then(|extra| ops::sent_name(&extra)) {
                return Some(uid);
            }
            // The event came back from another calendar, and no upload followed.
            let here = origin_of_rows(meta_backend)?;
            moved_base::sent_for(&read_string(object)?, &here).map(|(_, uid)| uid)
        });
        if guard("is_kept_by_upload", false, || {
            is_kept_by_upload(meta_backend, uid)
        }) {
            tracing::debug!("a new event took the row of this deletion, so nothing waits");
            return GTRUE;
        }
        let of_rows = origin_of_rows(meta_backend);
        // A refresh locks the cache first and then uses the connection, so read it before.
        let is_waiting = guard("deletion_waits", false, || {
            let id = read_string(uid).unwrap_or_default();
            Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))
                .is_some_and(|cache| waiting_moves::deletion_waits(cache.as_ptr().cast(), &id))
        });
        if is_waiting && guard("joins_here", false, || joins_here(meta_backend, uid)) {
            tracing::debug!("a row that waits here is the same event, so the event stays");
            return GTRUE;
        }
        let mut refused = None;
        let mut taken_back = false;
        let removed = with_connection(
            "remove_component_sync",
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
                let id = read_string(uid).unwrap_or_default();
                let removal = removal_of(meta_backend, sync, std::slice::from_ref(&id), opflags);
                if is_waiting
                    && matches!(removal, Removal::ThisCalendar(Itip::Send | Itip::Suppress))
                    && is_half_of_move(meta_backend, sync, &id)
                {
                    match sync.is_only_here(&id) {
                        Ok(is_only_here) => taken_back = is_only_here,
                        Err(failure) => return fail_bool(error, &failure, ops::to_gerror),
                    }
                    if taken_back {
                        // The refresh after this upload shows the event again.
                        tracing::debug!(id, "another client took the moved event back");
                        return GTRUE;
                    }
                }
                ops::remove_component(sync, uid, removal, &mut refused, error)
            },
        );
        // The event came back before, and the server can have it with a new id.
        let removed = match created_again {
            Some(created) if removed != GFALSE => {
                let names = [read_string(uid).unwrap_or_default(), created];
                remove_created_again(
                    meta_backend,
                    &names,
                    opflags,
                    &mut refused,
                    cancellable,
                    error,
                )
            }
            _ => removed,
        };
        if removed != GFALSE {
            guard("end_move", (), || {
                let id = read_string(uid).unwrap_or_default();
                with_calendar_of_rows(meta_backend, |cache, origin, _| {
                    if !taken_back {
                        waiting_moves::forget_joined(cache, &id);
                    }
                    // A note that stays would stop a later deletion by the user.
                    waiting_moves::end_move(cache, origin, &id);
                });
            });
        }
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

/// Removes the event with the uid `names[1]` from the server, if this calendar does not show it.
/// `names[0]` is its row.
///
/// Reads the cache between two uses of the connection. A refresh locks the cache first, and a
/// new connection makes it wait for each call that holds the old one.
///
/// # Safety
///
/// As [`with_connection`].
unsafe fn remove_created_again(
    meta_backend: *mut ECalMetaBackend,
    names: &[String; 2],
    opflags: ECalOperationFlags,
    refused: &mut Option<String>,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    const CONTEXT: &str = "remove_created_again";
    let created = &names[1];
    let mut found = None;
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let ask = |sync: &CalSync, error| match sync.holding(created) {
            Ok(id) => {
                found = id;
                GTRUE
            }
            Err(failure) => fail_bool(error, &failure, ops::to_gerror),
        };
        if with_connection(CONTEXT, meta_backend, cancellable, error, ask) == GFALSE {
            return GFALSE;
        }
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend));
        let (Some(id), Some(cache)) = (found, cache) else {
            return GTRUE;
        };
        if has_row(cache.as_ptr(), &id) {
            return GTRUE;
        }
        with_connection(CONTEXT, meta_backend, cancellable, error, |sync, error| {
            let removal = |_: &str| removal_of(meta_backend, sync, names, opflags);
            let failure = match ops::remove_created(sync, created, removal, |now| now == id) {
                LateRemoval::Done => return GTRUE,
                LateRemoval::Failed(failure) => failure,
                LateRemoval::Refused(reason) => {
                    *refused = Some(reason.clone());
                    SyncError::Client(jmap_client::Error::Protocol(reason))
                }
            };
            fail_bool(error, &failure, ops::to_gerror)
        })
    }
}

/// Whether an upload stored the event `uid` again after EDS listed its waiting deletion.
///
/// The user deleted the server copy of a new event whose create got no answer. The upload
/// of the new event then finds that copy on the server.
///
/// # Safety
///
/// `meta_backend` must be a live backend, and `uid` a valid string.
unsafe fn is_kept_by_upload(meta_backend: *mut ECalMetaBackend, uid: *const gchar) -> bool {
    // The deletion of a client starts from a row with this state.
    if ClientSave::runs() {
        return false;
    }
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)).is_some_and(|cache| {
            e_cal_cache_get_offline_state(
                cache.as_ptr(),
                uid,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
            ) == E_OFFLINE_STATE_SYNCED
        })
    }
}

/// Whether the event `uid` also waits here as a row that moved from another calendar.
///
/// That move got no answer, so a refresh showed the server copy beside the row, and the user
/// deleted the copy.
///
/// # Safety
///
/// As [`is_kept_by_upload`].
unsafe fn joins_here(meta_backend: *mut ECalMetaBackend, uid: *const gchar) -> bool {
    let mut joins = false;
    // SAFETY: the contract of this function.
    unsafe {
        let id = read_string(uid).unwrap_or_default();
        with_calendar_of_rows(meta_backend, |cache, origin, _| {
            joins = waiting_moves::joins_here(cache, origin, &id);
        });
    }
    joins
}

/// How the event with the `names` goes from the server: an offline move is no deletion.
///
/// # Safety
///
/// `meta_backend` must be a live backend.
unsafe fn removal_of(
    meta_backend: *mut ECalMetaBackend,
    sync: &CalSync,
    names: &[String],
    opflags: ECalOperationFlags,
) -> Removal {
    let removal = scheduling::removal(opflags);
    let Removal::ThisCalendar(itip @ (Itip::Send | Itip::Suppress)) = removal else {
        return removal;
    };
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    let target = unsafe {
        let here = origin::of_client(sync.client(), sync.account_id());
        Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)).and_then(|cache| {
            let mut names = names.iter();
            names.find_map(|name| waiting_moves::target_of(cache.as_ptr().cast(), &here, name))
        })
    };
    match target {
        Some(target) => Removal::Moved(target, itip),
        None => removal,
    }
}

/// Whether the deletion of the event `id`, which waits here, is one half of an offline move, and
/// the other calendar sent its half already.
///
/// # Safety
///
/// As [`removal_of`].
unsafe fn is_half_of_move(meta_backend: *mut ECalMetaBackend, sync: &CalSync, id: &str) -> bool {
    let here = origin::of_client(sync.client(), sync.account_id());
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend))
            .is_some_and(|cache| waiting_moves::is_half_of_move(cache.as_ptr().cast(), &here, id))
    }
}

/// Puts the server copy of an event back into the cache after the server
/// refused to delete it, and tells the user.
///
/// Does nothing and returns false unless the deletion waited in the cache for
/// this upload. Then `object` is the deleted event.
///
/// # Safety
///
/// All pointers must satisfy the contract of `remove_component_sync`.
unsafe fn restore_refused_removal(
    meta_backend: *mut ECalMetaBackend,
    uid: *const gchar,
    object: *const gchar,
    reason: &str,
    cancellable: *mut GCancellable,
) -> bool {
    // SAFETY: a live backend and valid or NULL strings, by the contract of this
    // function. `cache` and `component` are references that this function owns.
    unsafe {
        let Some(uid_text) = read_string(uid) else {
            return false;
        };
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return false;
        };
        let state = e_cal_cache_get_offline_state(
            cache.as_ptr(),
            uid,
            ptr::null(),
            cancellable,
            ptr::null_mut(),
        );
        if state != E_OFFLINE_STATE_LOCALLY_DELETED {
            return false;
        }
        reconcile_components(
            meta_backend,
            std::slice::from_ref(&uid_text),
            ptr::null_mut(),
            cancellable,
        );
        // The server copy replaces an earlier offline edit too.
        refused_uploads::forget(cache.as_ptr().cast(), &uid_text);
        // `object` can be a changed occurrence, so take the title of the series from the cache.
        let mut cached: *mut gchar = ptr::null_mut();
        e_cal_cache_get_component_as_string(
            cache.as_ptr(),
            uid,
            ptr::null(),
            &mut cached,
            cancellable,
            ptr::null_mut(),
        );
        let title = take_string(cached)
            .or_else(|| read_string(object))
            .and_then(|ical| Owned::from_raw(marshal::component_from_ical(&ical)));
        let title = shown_title(
            title.as_ref().map_or(ptr::null_mut(), Owned::as_ptr),
            uid_text,
        );
        let message = message_cstring(&ops::removal_refused(&title, reason));
        e_cal_backend_notify_error(meta_backend.cast(), message.as_ptr());
        true
    }
}

/// Pushes local color changes from ESource modifications.
///
/// # Safety
///
/// `meta_backend` must be null or point to a valid instance with configured ESource.
unsafe extern "C" fn source_changed(meta_backend: *mut ECalMetaBackend) {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        guard("source_changed", (), || {
            let Some(backend) = instance(meta_backend) else {
                return;
            };
            let source = e_backend_get_source(meta_backend.cast());
            // EDS drops a `source_changed` call while this one runs, so read the colour again.
            let mut current = marshal::selectable_color(source);
            for _ in 0..COLOR_ROUNDS {
                reconcile_color(meta_backend, backend, current.clone(), ptr::null_mut());
                let after = marshal::selectable_color(source);
                if after == current {
                    break;
                }
                current = after;
            }
        });
    }
}

/// The most colour pushes that one `source_changed` call makes.
const COLOR_ROUNDS: usize = 4;

/// Gives up `current`, a colour from before this connection, if another client
/// changed the server colour in the meantime. The next fan-out writes that one.
///
/// `shown` is the server colour of the last fan-out. If the server still has it,
/// the user chose `current` after it, and `current` stays.
fn drop_replaced_color(backend: &JmapCalBackend, current: Option<&str>, shown: Option<&str>) {
    let (Some(session), Some(slot)) = (backend.session(), backend.last_known_color()) else {
        return;
    };
    let guard = read(session);
    let Some(sync) = guard.as_ref() else {
        return;
    };
    let mut baseline = write(slot);
    if let Some(known) = baseline.as_ref()
        && ops::color_was_replaced(sync, current, known.as_deref(), shown)
    {
        *baseline = Some(current.map(str::to_owned));
    }
}

/// Sends `current`, the colour of the source, to the server if it differs from the baseline.
///
/// Without a connection, the baseline stays, and the next connection sends the colour.
/// On HTTP 401, refreshes OAuth 2.0 credentials once and retries immediately.
///
/// # Safety
///
/// `meta_backend` must be a live `JmapCalBackend`; `cancellable` must be NULL or valid.
unsafe fn reconcile_color(
    meta_backend: *mut ECalMetaBackend,
    backend: &JmapCalBackend,
    current: Option<String>,
    cancellable: *mut GCancellable,
) {
    let Some(session) = backend.session() else {
        return;
    };
    let Some(baseline_slot) = backend.last_known_color() else {
        return;
    };
    let guard = read(session);
    let Some(sync) = guard.as_ref() else {
        return;
    };
    let mut refreshed = false;
    loop {
        let outcome = {
            let mut baseline = write(baseline_slot);
            // Without a baseline, the current colour is not a change by the user.
            let Some(known) = baseline.as_ref() else {
                *baseline = Some(current);
                backend.color_retry_pending.store(false, Ordering::Release);
                return;
            };
            let outcome = ops::on_source_changed(sync, current.as_deref(), known.as_deref());
            match outcome {
                ops::ColorOutcome::Unchanged | ops::ColorOutcome::Refused => {
                    backend.color_retry_pending.store(false, Ordering::Release);
                    return;
                }
                ops::ColorOutcome::Pushed(color) | ops::ColorOutcome::Adopted(color) => {
                    *baseline = Some(color);
                    backend.color_retry_pending.store(false, Ordering::Release);
                    return;
                }
                ops::ColorOutcome::Failed => {
                    backend.color_retry_pending.store(true, Ordering::Release);
                    return;
                }
                ops::ColorOutcome::Unauthorized => outcome,
            }
        };
        if matches!(outcome, ops::ColorOutcome::Unauthorized)
            && !refreshed
            // SAFETY: `meta_backend` and `cancellable` satisfy this function's contract;
            // the baseline write lock was dropped above before calling into EDS.
            && unsafe { refresh_credentials(meta_backend, sync, cancellable) }
        {
            refreshed = true;
            continue;
        }
        backend.color_retry_pending.store(true, Ordering::Release);
        return;
    }
}

/// Queries free/busy intervals, falling back to parent cache computation if disconnected.
#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
unsafe extern "C" fn get_free_busy_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    users: *const GSList,
    start: time_t,
    end: time_t,
    out_freebusy: *mut *mut GSList,
    error: *mut *mut GError,
) {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        guard_value("get_free_busy_sync", error, (), || {
            let _cancel = observe(cancellable);
            // Drop read lock before chaining up to parent cache search.
            let outcome = {
                let session = instance(backend.cast()).and_then(JmapCalBackend::session);
                let guard = session.map(read);
                match guard.as_deref().and_then(Option::as_ref) {
                    Some(sync) => {
                        let mut last = ops::FreeBusyOutcome::NothingKnown;
                        retry_on_authentication_failure(
                            error,
                            |slot| {
                                last =
                                    ops::get_free_busy(sync, users, start, end, out_freebusy, slot);
                                if matches!(last, ops::FreeBusyOutcome::Failed) {
                                    GFALSE
                                } else {
                                    GTRUE
                                }
                            },
                            || refresh_credentials(backend.cast(), sync, cancellable),
                        );
                        last
                    }
                    None => ops::FreeBusyOutcome::NothingKnown,
                }
            };

            if matches!(outcome, ops::FreeBusyOutcome::NothingKnown)
                && let Some(chain_up) =
                    parent_class().and_then(|class| class.parent_class.get_free_busy_sync)
            {
                // Clear error state before chaining up to parent.
                chain_up(
                    backend,
                    cal,
                    cancellable,
                    users,
                    start,
                    end,
                    out_freebusy,
                    error,
                );
            }
        })
    }
}

/// Dismisses one reminder by setting alarm acknowledged timestamp in cached component.
///
/// Saves the modified component through meta backend, sending acknowledged state to server (RFC 8984 §4.5.2).
/// The save never asks the server to mail the guests, whatever `opflags` says.
#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
unsafe extern "C" fn discard_alarm_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    uid: *const gchar,
    rid: *const gchar,
    auid: *const gchar,
    opflags: ECalOperationFlags,
    error: *mut *mut GError,
) {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        guard_value("discard_alarm_sync", error, (), || {
            let Some((component, occurrence)) =
                cached_component(backend.cast(), uid, rid, cancellable)
            else {
                return fail_not_found(error);
            };
            if auid.is_null() || e_cal_util_set_alarm_acknowledged(component, auid, 0) == GFALSE {
                g_object_unref(component.cast());
                return fail_not_found(error);
            }

            let objects = g_slist_prepend(
                ptr::null_mut(),
                e_cal_component_get_as_string(component).cast(),
            );
            let scope = if occurrence {
                E_CAL_OBJ_MOD_THIS
            } else {
                E_CAL_OBJ_MOD_ALL
            };
            let mut old_components: *mut GSList = ptr::null_mut();
            let mut new_components: *mut GSList = ptr::null_mut();
            e_cal_backend_sync_modify_objects(
                backend,
                cal,
                cancellable,
                objects,
                scope,
                scheduling::dismissal(opflags),
                &mut old_components,
                &mut new_components,
                error,
            );
            e_util_free_nullable_object_slist(old_components);
            e_util_free_nullable_object_slist(new_components);
            g_slist_free_full(objects, Some(g_free));
            g_object_unref(component.cast());
            tracing::debug!(occurrence, "dismissed a reminder");
        })
    }
}

/// Chains up to the meta backend with the opflags marked as received.
///
/// Evolution calls this for an accepted invitation and for an import. The data
/// comes from another person, so the sync layer applies [`Itip::Received`].
/// When `calobj`'s top-level `METHOD` is absent or `PUBLISH` (the shape of a
/// plain import or backup restore, not a real invitation), the mark also
/// tells the sync layer never to reply: see [`scheduling::received`].
/// For a declined invitation, the server sends the answer first, and the
/// meta backend then gets `E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE`.
/// The call fails while the backend cannot connect. If the backend goes offline
/// after this check, the meta backend queues the change with the marked opflags.
unsafe extern "C" fn receive_objects_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    calobj: *const gchar,
    opflags: ECalOperationFlags,
    error: *mut *mut GError,
) {
    // SAFETY: Follows safety requirements of connect_sync.
    unsafe {
        guard_value("receive_objects_sync", error, (), || {
            let _tell = TellAtEnd::new(backend.cast());
            let Some(parent) =
                parent_class().and_then(|class| class.parent_class.receive_objects_sync)
            else {
                return;
            };
            with_reconcile(backend.cast(), ptr::null_mut(), cancellable, || {
                let mut failure = ptr::null_mut();
                if e_cal_meta_backend_ensure_connected_sync(
                    backend.cast(),
                    cancellable,
                    &mut failure,
                ) == GFALSE
                {
                    // EDS sets no error for a refused login, a server error or a TLS failure.
                    // It tells the reason to the user in the background.
                    if failure.is_null() {
                        failure = e_client_error_create(
                            E_CLIENT_ERROR_REPOSITORY_OFFLINE,
                            c"the JMAP calendar cannot connect to the server".as_ptr(),
                        );
                    }
                    g_propagate_error(error, failure);
                    return;
                }
                let named = marshal::with_free_zone_names(calobj, backend.cast());
                let calobj = named.as_ref().map_or(calobj, |text| text.as_ptr());
                let complete = match as_complete_event(backend.cast(), calobj, cancellable, error) {
                    Ok(SingleDay::Unchanged) => None,
                    Ok(SingleDay::Complete(text)) => Some(cstring_lossy(&text)),
                    Ok(SingleDay::NothingToCancel) | Err(Failed) => return,
                };
                let calobj = complete.as_ref().map_or(calobj, |text| text.as_ptr());
                let Ok(kept) = without_moved_dates(backend.cast(), calobj, cancellable, error)
                else {
                    return;
                };
                let calobj = kept.as_ref().map_or(calobj, |text| text.as_ptr());
                let Ok(answered) =
                    with_answer_on_changed_days(backend.cast(), calobj, cancellable, error)
                else {
                    return;
                };
                let calobj = answered.as_ref().map_or(calobj, |text| text.as_ptr());
                let Ok(Renamed { now, later }) =
                    with_own_uids(backend.cast(), calobj, cancellable, error)
                else {
                    return;
                };
                let calobj = now.as_ref().map_or(calobj, |text| text.as_ptr());
                guard("restore_files", (), || {
                    missing_files::restore_rows_of(backend.cast(), calobj);
                });
                let text = read_string(calobj).unwrap_or_default();
                let mut opflags = scheduling::received(opflags, &text);
                if scheduling::itip(opflags) == (Itip::Received { reply: true })
                    && let Some(uid) = declined_invitation(backend.cast(), calobj)
                {
                    let Ok(found) = cached_texts(backend.cast(), &uid, cancellable, error) else {
                        return;
                    };
                    let cached = !found.is_empty();
                    let mut pending_removal = None;
                    let answered = with_connection(
                        "receive_objects_sync",
                        backend.cast(),
                        cancellable,
                        error,
                        |sync, error| {
                            pending_removal = None;
                            match ops::answer_outcome(sync, &text, cached, &mut pending_removal) {
                                Ok(()) => GTRUE,
                                Err(failure) => fail_bool(error, &failure, ops::to_gerror),
                            }
                        },
                    );
                    if let Some(event) = pending_removal
                        && let Some(this) = instance(backend.cast())
                    {
                        this.note_pending_decline_removal(event);
                    }
                    if answered == GFALSE {
                        return;
                    }
                    opflags |= E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE;
                }
                let Some(later) = later else {
                    parent(backend, cal, cancellable, calobj, opflags, error);
                    return;
                };
                let mut failure = ptr::null_mut();
                parent(backend, cal, cancellable, calobj, opflags, &mut failure);
                if !failure.is_null() {
                    g_propagate_error(error, failure);
                    return;
                }
                // Now the cache holds each new series under its JMAP id.
                let Ok(Renamed { now, .. }) =
                    with_own_uids(backend.cast(), later.as_ptr(), cancellable, error)
                else {
                    return;
                };
                let later = now.as_ref().map_or(later.as_ptr(), |text| text.as_ptr());
                parent(backend, cal, cancellable, later, opflags, error);
            });
        })
    }
}

/// Makes `calobj` name the complete event, if the server holds only the day that it is about.
///
/// The server holds one day alone if the organizer invites the user to that day only.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn as_complete_event(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<SingleDay, Failed> {
    // SAFETY: all pointers are valid by contract.
    unsafe {
        let text = read_string(calobj).unwrap_or_default();
        let Some(uid) = jmap_cal_sync::uid_of_days(&text) else {
            return Ok(SingleDay::Unchanged);
        };
        let shown = shown_for(backend, &uid, cancellable, error)?;
        let mut meaning = SingleDay::Unchanged;
        let done = with_connection(
            "receive_objects_sync",
            backend,
            cancellable,
            error,
            |sync, error| match sync.as_complete_event(&text, &uid, &shown) {
                Ok(found) => {
                    meaning = found;
                    GTRUE
                }
                Err(failure) => fail_bool(error, &failure, ops::to_gerror),
            },
        );
        if done == GFALSE {
            return Err(Failed);
        }
        Ok(meaning)
    }
}

/// The rows of the event that a message names `uid`, by its id or by its uid on the server.
///
/// # Safety
///
/// As for [`cached_texts`].
unsafe fn shown_for(
    backend: *mut ECalMetaBackend,
    uid: &str,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Vec<String>, Failed> {
    // SAFETY: all pointers are valid by contract.
    unsafe {
        let mut shown = cached_texts(backend, uid, cancellable, error)?;
        if shown.is_empty() {
            let keys = BTreeSet::from([uid.to_owned()]);
            let named = named_in_cache(backend, &keys, cancellable, error)?;
            let ids = named.get(uid).filter(|ids| ids.len() == 1);
            if let Some(id) = ids.and_then(|ids| ids.first()) {
                shown = cached_texts(backend, id, cancellable, error)?;
            }
        }
        let texts = shown.iter().map(|text| text.to_string_lossy().into_owned());
        Ok(texts.collect())
    }
}

/// Gives the changed days of a series in `calobj` the user's answer to the series.
///
/// Evolution writes the answer only into the series. `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn with_answer_on_changed_days(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Option<CString>, Failed> {
    // SAFETY: all pointers are valid by contract; each parsed component is freed once.
    unsafe {
        let text = read_string(calobj).unwrap_or_default();
        if !jmap_cal_sync::has_changed_days(&text) {
            return Ok(None);
        }
        let top = i_cal_component_new_from_string(calobj);
        if top.is_null() {
            return Ok(None);
        }
        let uid = read_string(i_cal_component_get_uid(top)).unwrap_or_default();
        g_object_unref(top.cast());
        let shown = shown_for(backend, &uid, cancellable, error)?;
        let mut answered = None;
        let done = with_connection(
            "receive_objects_sync",
            backend,
            cancellable,
            error,
            |sync, error| match sync.answer_changed_days(&text, &shown) {
                Ok(text) => {
                    answered = text;
                    GTRUE
                }
                Err(failure) => fail_bool(error, &failure, ops::to_gerror),
            },
        );
        if done == GFALSE {
            return Err(Failed);
        }
        Ok(answered.map(|text| cstring_lossy(&text)))
    }
}

/// Returns the `UID` of an event in `calobj` that the user declined.
///
/// The user answers a mail (REQUEST) or uses "Send RSVP" in the calendar (REPLY).
///
/// For it, `ecmb_receive_object_sync` (EDS `e-cal-meta-backend.c`) deletes
/// the cached event or creates nothing, so no save sends the answer.
/// For an occurrence (`RECURRENCE-ID`), [`ops::answer`] changes only that occurrence.
///
/// # Safety
///
/// `backend` must point to a valid `ECalBackend`; `calobj` must be null or a valid string.
unsafe fn declined_invitation(backend: *mut ECalBackend, calobj: *const gchar) -> Option<String> {
    // SAFETY: `backend` is valid by contract; each libical object is freed once.
    unsafe {
        let registry = e_cal_backend_get_registry(backend);
        if calobj.is_null() || registry.is_null() {
            return None;
        }
        let top = i_cal_component_new_from_string(calobj);
        if top.is_null() {
            return None;
        }
        let mut uid = None;
        if i_cal_component_isa(top) == I_CAL_VCALENDAR_COMPONENT
            && matches!(
                i_cal_component_get_method(top),
                I_CAL_METHOD_REQUEST | I_CAL_METHOD_REPLY
            )
        {
            let event = i_cal_component_get_first_component(top, I_CAL_VEVENT_COMPONENT);
            if !event.is_null() {
                if e_cal_backend_user_declined(registry, event) != GFALSE {
                    uid = read_string(i_cal_component_get_uid(event));
                }
                g_object_unref(event.cast());
            }
        }
        g_object_unref(top.cast());
        uid
    }
}

/// Leaves out the moved dates of each series that `calobj` cancels or declines.
///
/// `ecmb_receive_object_sync` deletes a cancelled series with its moved dates, and does not create
/// a declined series. A moved date after it then fails with "Object not found" or "no series".
/// Gives `None` when the message keeps all its events.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn without_moved_dates(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Option<CString>, Failed> {
    // SAFETY: all pointers are valid by contract; each libical and GSettings object is freed once.
    unsafe {
        if calobj.is_null() {
            return Ok(None);
        }
        let top = i_cal_component_new_from_string(calobj);
        if top.is_null() {
            return Ok(None);
        }
        if i_cal_component_isa(top) != I_CAL_VCALENDAR_COMPONENT {
            g_object_unref(top.cast());
            return Ok(None);
        }
        // The parent uses `PUBLISH` for a message without `METHOD`.
        let top_method = match i_cal_component_get_method(top) {
            I_CAL_METHOD_NONE => I_CAL_METHOD_PUBLISH,
            method => method,
        };
        let registry = e_cal_backend_get_registry(backend.cast());
        let mut events = Vec::new();
        let mut event = i_cal_component_get_first_component(top, I_CAL_VEVENT_COMPONENT);
        while !event.is_null() {
            let uid = read_string(i_cal_component_get_uid(event));
            let property = i_cal_component_get_first_property(event, I_CAL_RECURRENCEID_PROPERTY);
            let master = property.is_null();
            if !master {
                g_object_unref(property.cast());
            }
            let method = match i_cal_component_get_method(event) {
                I_CAL_METHOD_NONE => top_method,
                method => method,
            };
            let declined = master
                && matches!(
                    method,
                    I_CAL_METHOD_PUBLISH | I_CAL_METHOD_REQUEST | I_CAL_METHOD_REPLY
                )
                && !registry.is_null()
                && e_cal_backend_user_declined(registry, event) != GFALSE;
            let cancelled = master && method == I_CAL_METHOD_CANCEL;
            events.push((uid, master, cancelled, declined));
            g_object_unref(event.cast());
            event = i_cal_component_get_next_component(top, I_CAL_VEVENT_COMPONENT);
        }
        let mut removed = BTreeSet::new();
        let mut failed = false;
        for (uid, _, cancelled, declined) in &events {
            let Some(uid) = uid else { continue };
            // A declined series stays in the cache when the user wants to keep it.
            let gone = *cancelled
                || (*declined
                    && (delete_on_decline() || {
                        let held =
                            cached_texts(backend, uid, cancellable, error).and_then(|found| {
                                if !found.is_empty() {
                                    return Ok(true);
                                }
                                let keys = BTreeSet::from([uid.clone()]);
                                named_in_cache(backend, &keys, cancellable, error)
                                    .map(|named| !named.is_empty())
                            });
                        failed |= held.is_err();
                        !held.unwrap_or(true)
                    }));
            if gone {
                removed.insert(uid.clone());
            }
        }
        let keep = events
            .iter()
            .map(|(uid, master, _, _)| {
                *master || uid.as_ref().is_none_or(|uid| !removed.contains(uid))
            })
            .collect::<Vec<_>>();
        let text = (!failed && keep.contains(&false))
            .then(|| calendar_text(top, |index| keep[index]))
            .flatten();
        g_object_unref(top.cast());
        if failed {
            return Err(Failed);
        }
        Ok(text)
    }
}

/// The EDS setting that deletes a declined meeting from the calendar. Its default is on.
fn delete_on_decline() -> bool {
    const SCHEMA: &CStr = c"org.gnome.evolution-data-server.calendar";
    const KEY: &CStr = c"delete-meeting-on-decline";
    // SAFETY: GLib keeps the source; this function owns the schema and the settings, and frees
    // each once. `g_settings_new` aborts on a missing schema, so a lookup comes first.
    unsafe {
        let source = g_settings_schema_source_get_default();
        if source.is_null() {
            return true;
        }
        let schema = g_settings_schema_source_lookup(source, SCHEMA.as_ptr(), GTRUE);
        if schema.is_null() {
            return true;
        }
        let mut delete = true;
        if g_settings_schema_has_key(schema, KEY.as_ptr()) != GFALSE {
            let settings = g_settings_new_full(schema, ptr::null_mut(), ptr::null());
            delete = g_settings_get_boolean(settings, KEY.as_ptr()) != GFALSE;
            g_object_unref(settings.cast());
        }
        g_settings_schema_unref(schema);
        delete
    }
}

/// An error is set in the `GError **` of the caller.
pub(crate) struct Failed;

/// A received message with its own `UID`s; see [`with_own_uids`].
struct Renamed {
    /// The message to give to the parent first. `None` means "no change".
    now: Option<CString>,
    /// The moved occurrences of a new series, without new `UID`s. They go to the parent after
    /// the series, and need [`with_own_uids`] again.
    later: Option<CString>,
}

/// What [`with_own_uids`] found out about one event of a message.
struct Plan {
    /// The `UID` of the event in the message.
    uid: String,
    /// The `X-JMAP-UID` of an import, which names the event in place of `uid`.
    named: Option<String>,
    /// The cache holds the event under the `UID` that it has.
    kept: bool,
    /// The cache holds this or a different event under that `UID`.
    taken: bool,
    /// The event has no `RECURRENCE-ID`.
    master: bool,
}

impl Plan {
    /// The uid that the server gives the event.
    fn key(&self) -> &str {
        self.named.as_deref().unwrap_or(&self.uid)
    }

    /// Whether a program made the `UID` for a copy of the event that `named` names.
    ///
    /// Evolution does this for Paste, "Edit as New" and "Make this Occurrence Movable". It
    /// keeps `X-JMAP-UID`, which it does not know.
    fn has_new_uid(&self) -> bool {
        self.named.as_ref().is_some_and(|named| *named != self.uid)
            && jmap_cal_sync::is_generated_uid(&self.uid)
    }
}

/// Gives the events in `calobj` the `UID` under which the cache holds them, or a `UID` that names
/// no other event.
///
/// The cache uses the JMAP id as `UID`, and a message uses the uid of the event. When both
/// have the same text, `ecmb_receive_object_sync` changes or deletes the wrong event. It looks
/// for each event after it saved the one before, so a new id can also match.
/// The uid of the event stays in `X-JMAP-UID`, which the save reads first.
///
/// The cache gives the JMAP id of a new series only after the parent saved it. So the moved
/// occurrences of a new series go to [`Renamed::later`].
///
/// # Safety
///
/// `backend` must point to a valid `ECalMetaBackend`; `calobj` must be null or a valid string;
/// `error` must be null or a valid `GError **`.
unsafe fn with_own_uids(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Renamed, Failed> {
    let mut renamed = Renamed {
        now: None,
        later: None,
    };
    // SAFETY: all pointers are valid by contract; each libical object is freed once.
    unsafe {
        if calobj.is_null() {
            return Ok(renamed);
        }
        let top = i_cal_component_new_from_string(calobj);
        if top.is_null() {
            return Ok(renamed);
        }
        let calendar = i_cal_component_isa(top) == I_CAL_VCALENDAR_COMPONENT;
        let mut events = Vec::new();
        if calendar {
            let mut event = i_cal_component_get_first_component(top, I_CAL_VEVENT_COMPONENT);
            while !event.is_null() {
                events.push(event);
                event = i_cal_component_get_next_component(top, I_CAL_VEVENT_COMPONENT);
            }
        } else {
            events.push(g_object_ref(top.cast()).cast());
        }
        // The text as the parent will read it, so without a broken end.
        let text = take_string(i_cal_component_as_ical_string(top)).unwrap_or_default();
        let import = jmap_cal_sync::is_import(&text);
        let given = events
            .iter()
            .map(|&event| plan_uid(backend, event, import, cancellable, error))
            .collect::<Result<Vec<_>, _>>()
            .and_then(|plans| {
                let keys = plans
                    .iter()
                    .filter(|plan| !plan.kept)
                    .map(|plan| plan.key().to_owned())
                    .collect::<BTreeSet<_>>();
                let held = if keys.is_empty() {
                    BTreeMap::new()
                } else {
                    named_in_cache(backend, &keys, cancellable, error)?
                };
                // A key that two events in the cache have names neither of them.
                let held = |plan: &Plan| {
                    held.get(plan.key())
                        .filter(|ids| ids.len() == 1)
                        .and_then(|ids| ids.first())
                };
                let new_series = plans
                    .iter()
                    .filter(|plan| plan.master && !plan.kept && held(plan).is_none())
                    .map(Plan::key)
                    .collect::<BTreeSet<_>>();
                let later = plans
                    .iter()
                    .map(|plan| {
                        calendar
                            && !plan.master
                            && !plan.kept
                            && held(plan).is_none()
                            && new_series.contains(plan.key())
                    })
                    .collect::<Vec<_>>();
                // A series and its moved occurrences keep one `UID`.
                let mut fresh = BTreeMap::new();
                for ((&event, plan), &later) in events.iter().zip(&plans).zip(&later) {
                    if plan.kept || later {
                        continue;
                    }
                    if plan.named.is_none() {
                        set_jmap_uid(event, &plan.uid);
                    }
                    let own = match held(plan) {
                        Some(id) => cstring_lossy(id),
                        None => fresh
                            .entry((plan.uid.clone(), plan.named.clone()))
                            .or_insert_with(|| {
                                cstring_lossy(
                                    &take_string(e_util_generate_uid()).unwrap_or_default(),
                                )
                            })
                            .clone(),
                    };
                    i_cal_component_set_uid(event, own.as_ptr());
                }
                Ok(later)
            });
        for event in events {
            g_object_unref(event.cast());
        }
        if let Ok(later) = &given {
            if later.contains(&true) {
                renamed.now = calendar_text(top, |index| !later[index]);
                renamed.later = calendar_text(top, |index| later[index]);
            } else {
                renamed.now = take_string(i_cal_component_as_ical_string(top))
                    .map(|text| cstring_lossy(&text));
            }
        }
        g_object_unref(top.cast());
        given.map(|_| renamed)
    }
}

/// The event that a client creates or changes with a text.
enum Target {
    /// The event with the `UID` in the text. EDS then checks if it is in the cache.
    Named,
    /// An event under a different `UID`, which this text has.
    Other(CString),
    /// No event of this calendar. This text is a new event.
    New(CString),
}

/// Finds the event that the text `calobj` of a client changes.
///
/// Evolution looks only for the `UID` when it copies or moves an event to this calendar. In
/// an event of another JMAP account, that is its id there, and a different event can have the
/// same id here.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn target_of(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Target, Failed> {
    // SAFETY: all pointers are valid by contract; `Owned` frees the event.
    unsafe {
        let Some(event) = parsed_event(calobj) else {
            return Ok(Target::Named);
        };
        let plan = plan_uid(backend, event.as_ptr(), true, cancellable, error)?;
        if plan.kept
            && let Some(text) = text_that_returns(backend, &event, &plan.uid)
        {
            return Ok(Target::Other(text));
        }
        // An edit of a client that keeps no `X-` property is still an edit.
        if plan.kept || (plan.taken && plan.named.is_none()) {
            return Ok(Target::Named);
        }
        // After an online move of a new series, its occurrences come with the old `UID`. The
        // `X-JMAP-UID` of a copy names the original.
        if !calobj.is_null()
            && let Some(uid) = moved_base::created_uid(backend, CStr::from_ptr(calobj))
            && let Some(id) = shown_row(backend, &uid, |_| true, cancellable, error)?
        {
            set_jmap_uid(event.as_ptr(), &uid);
            return Ok(Target::Other(with_uid(&event, &id)));
        }
        // An occurrence of a pasted series comes after the series, with the same new `UID`.
        if plan.has_new_uid()
            && let Some(id) = shown_row(backend, &plan.uid, |_| true, cancellable, error)?
        {
            set_jmap_uid(event.as_ptr(), &plan.uid);
            return Ok(Target::Other(with_uid(&event, &id)));
        }
        // After an offline move or copy of a series, its occurrences come with the same `UID`.
        let given = waiting_event(backend, &plan.uid).unwrap_or(plan.uid.clone());
        let is_series = |row: Option<&str>| row == Some(&given);
        let waiting = shown_row(backend, plan.key(), is_series, cancellable, error)?;
        if let Some(id) = match waiting {
            None => shown_row(backend, plan.key(), |_| true, cancellable, error)?,
            waiting => waiting,
        } {
            return Ok(Target::Other(with_uid(&event, &id)));
        }
        if !plan.taken {
            return Ok(Target::Named);
        }
        // For a series, Evolution gives only one occurrence, so there is no series to save.
        if !plan.master {
            tracing::debug!("a different event has the UID of this series");
            set_raw_gerror(error, ops::unknown_series_gerror());
            return Err(Failed);
        }
        let row = deleted_row(backend, plan.key(), cancellable, error)?;
        let uid = row.unwrap_or_else(generated_uid);
        Ok(Target::New(with_uid(&event, &uid)))
    }
}

/// The text of `event` with [`X_JMAP_GIVEN_UID`], if the row `uid` waits for its deletion.
///
/// The user moves the event back. The deletion can be on the server without an answer, so the
/// upload must add the event to this calendar again. EDS shows such a row to Evolution.
///
/// # Safety
///
/// `backend` must point to a valid `ECalMetaBackend`.
unsafe fn text_that_returns(
    backend: *mut ECalMetaBackend,
    event: &Owned<ICalComponent>,
    uid: &str,
) -> Option<CString> {
    let row = cstring_lossy(uid);
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let state = e_cal_cache_get_offline_state(
            cache.as_ptr(),
            row.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        if state != E_OFFLINE_STATE_LOCALLY_DELETED {
            return None;
        }
        set_x_property(event.as_ptr(), X_JMAP_GIVEN_UID, uid);
    }
    Some(with_uid(event, uid))
}

/// The text `calobj` without `X-JMAP-UID`, if EDS splits the series at this occurrence.
///
/// EDS creates one part of the series from this text with a new `UID`. With `X-JMAP-UID`,
/// the save finds the old series and replaces it. That new event has no base, so the text also
/// gets what another client changed after the editor opened. If the user moved the occurrence to
/// another time of the day, the later days follow. `None` means "no change".
/// `opened` is the text before [`text_in_new_zone`] changed it.
///
/// # Safety
///
/// As for [`with_own_uids`]. `opened` must be a valid string.
unsafe fn text_for_split(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    opened: *const gchar,
    scope: ECalObjModType,
) -> Option<CString> {
    if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE && scope != E_CAL_OBJ_MOD_THIS_AND_PRIOR {
        return None;
    }
    // SAFETY: all pointers are valid by contract; `Owned` frees each object. The callback
    // gets the cache that it needs, which lives until the call returns.
    unsafe {
        let event = parsed_event(calobj)?;
        let property =
            i_cal_component_get_first_property(event.as_ptr(), I_CAL_RECURRENCEID_PROPERTY);
        Owned::from_raw(property)?;
        // From the first occurrence on, EDS changes the series and does not split it.
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        if scope == E_CAL_OBJ_MOD_THIS_AND_FUTURE && is_first_occurrence(cache.as_ptr(), &event)? {
            return None;
        }
        let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        // The start of the edit can have a different zone, in which a deleted day is another day.
        write_days_as_in_row(backend, &row, event.as_ptr());
        let shown = open_editor::shown_rows(backend, event.as_ptr());
        let opened = parsed_event(opened);
        let (opened, shown) = (opened.as_ref(), shown.as_ref());
        let event = match joined_part(backend, &cache, &event, None, opened, shown) {
            Some(joined) => parsed_event(joined.as_ptr())?,
            None => {
                remove_x_properties(event.as_ptr(), X_JMAP_UID);
                event
            }
        };
        let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
        if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE {
            return Some(cstring_lossy(&text));
        }
        let rows = cached_texts(backend, &row, ptr::null_mut(), ptr::null_mut());
        let rows = rows.unwrap_or_default();
        let rows = rows.iter().filter_map(|row| row.to_str().ok());
        let base = rows_text(backend, &row).and_then(|rows| base_of(backend, &row, &rows));
        let at_new_time = jmap_cal_sync::part_at_new_time(&text, rows, base.as_deref());
        Some(cstring_lossy(&at_new_time.unwrap_or(text)))
    }
}

/// The edit `shown` of an occurrence and all later ones, as an editor from after the move writes it.
///
/// `moved` has the id that the occurrence has now, and `rows` the rows that the editor showed, if
/// they were an offline edit. `None` means "no change".
///
/// # Safety
///
/// `backend` must be a live instance.
unsafe fn later_part_of_today(
    backend: *mut ECalMetaBackend,
    shown: &Owned<ICalComponent>,
    moved: &CStr,
    rows: Option<&later_part::Rows>,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let text = marshal::ical_from_component(shown.as_ptr())?;
        let text = jmap_cal_sync::with_id_of(&text, &moved.to_string_lossy())?;
        let event = parsed_event(cstring_lossy(&text).as_ptr())?;
        let text = joined_part(backend, &cache, &event, None, Some(shown), rows)?;

        // The text has all changes of today, so it starts from the row of today.
        let time = occurrence::time_of(cache.as_ptr(), event.as_ptr())?;
        let uid = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        let today = missing_files::Rows::of(cache.as_ptr(), &cstring_lossy(&uid));
        let is_day = |row: &*mut ICalComponent| {
            files::occurrence_of(*row).is_some() && occurrence::is_at(cache.as_ptr(), *row, &time)
        };
        let series = || {
            let mut rows = today.events();
            rows.find(|row| files::occurrence_of(*row).is_none())
        };
        let row = today.events().find(is_day).or_else(series)?;
        let row = marshal::ical_from_component(row)?;
        let text = ops::with_private_of(&text.to_string_lossy(), &row);
        CString::new(text).ok()
    }
}

/// [`later_part::joined`] with the rows of `cache`, the cache of `backend`.
///
/// # Safety
///
/// `backend` must be a live instance.
unsafe fn joined_part(
    backend: *mut ECalMetaBackend,
    cache: &Owned<ECalCache>,
    event: &Owned<ICalComponent>,
    before: Option<&Owned<ICalComponent>>,
    opened: Option<&Owned<ICalComponent>>,
    shown: Option<&later_part::Rows>,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` has live objects.
    unsafe {
        let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        let rows = cached_texts(backend, &row, ptr::null_mut(), ptr::null_mut()).ok()?;
        let extra = component_extra(cache.as_ptr(), &row).unwrap_or_default();
        later_part::joined(
            cache.as_ptr(),
            event,
            before,
            opened,
            &later_part::Rows::of(&rows),
            shown,
            &extra,
        )
    }
}

/// Whether the occurrence `event` is the first one of its series in `cache`.
///
/// `None` means that `event` is no occurrence, or that `cache` does not have its series.
///
/// # Safety
///
/// `cache` and `event` must be live.
unsafe fn is_first_occurrence(cache: *mut ECalCache, event: &Owned<ICalComponent>) -> Option<bool> {
    // SAFETY: the contract of this function. `Owned` frees each object, and the callback gets
    // the cache that it needs.
    unsafe {
        let mut master = ptr::null_mut();
        e_cal_cache_get_component(
            cache,
            i_cal_component_get_uid(event.as_ptr()),
            ptr::null(),
            &mut master,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let master = Owned::from_raw(master)?;
        files::occurrence_of(event.as_ptr())?;
        let rid = Owned::from_raw(i_cal_component_get_recurrenceid(event.as_ptr()))?;
        let is_first = e_cal_util_is_first_instance(
            master.as_ptr(),
            rid.as_ptr(),
            Some(e_cal_cache_resolve_timezone_cb),
            cache.cast(),
        );
        if is_first == GFALSE {
            return Some(false);
        }
        // For a zone east of UTC, EDS also accepts a later time.
        let time = occurrence::time_of(cache, event.as_ptr())?;
        let series = e_cal_component_get_icalcomponent(master.as_ptr());
        Some(occurrence::is_first(cache, series, &time))
    }
}

/// The occurrence `calobj` in the time zone that its series has now, if `calobj` is older.
///
/// EDS finds the row of an occurrence by its time. A time in the old zone makes a second row.
/// `row` is the uid of the series in the cache. `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn text_in_new_zone(
    backend: *mut ECalMetaBackend,
    row: &str,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees each object.
    unsafe {
        let is_occurrence = |text: *const gchar| {
            parsed_event(text).map(|event| files::occurrence_of(event.as_ptr()).is_some())
        };
        is_occurrence(calobj).filter(|is_occurrence| *is_occurrence)?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let extra = component_extra(cache.as_ptr(), row)?;
        let rows = cached_texts(backend, row, ptr::null_mut(), ptr::null_mut()).ok()?;
        let series = rows
            .iter()
            .find(|text| is_occurrence(text.as_ptr()) == Some(false))?;
        let named = text_with_shown_time(backend, &cache, row, &rows, calobj);
        let calobj = named.as_ref().map_or(calobj, |text| text.as_ptr());
        let text = jmap_cal_sync::occurrence_in_zone_of_series(
            &CStr::from_ptr(calobj).to_string_lossy(),
            &series.to_string_lossy(),
            &extra.to_string_lossy(),
        )?;
        tracing::debug!(row, "an editor was open during a change of the time zone");
        CString::new(text).ok()
    }
}

/// The occurrence `calobj` with its id in the time zone that the series had in the editor.
///
/// A client can name an occurrence by its time in UTC. That time names a different occurrence
/// after a change of the time zone. `rows` has the texts of the event `row` in the cache.
/// `None` means "no change".
///
/// # Safety
///
/// As for [`text_in_new_zone`], and `cache` must be the cache of `backend`.
unsafe fn text_with_shown_time(
    backend: *mut ECalMetaBackend,
    cache: &Owned<ECalCache>,
    row: &str,
    rows: &[CString],
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees each object.
    unsafe {
        let event = parsed_event(calobj)?;
        let time = occurrence::time_of(cache.as_ptr(), event.as_ptr())?;
        if i_cal_time_is_utc(time.as_ptr()) == GFALSE {
            return None;
        }
        let revision_of = |text: &CStr| {
            let stamp = edit_base::unstamp(&text.to_string_lossy()).1?;
            stamp.split('.').next().map(str::to_owned)
        };
        let stamp = revision_of(CStr::from_ptr(calobj))?;
        // An earlier save wrote the new time zone into its row, but kept the stamp.
        let id = files::occurrence_of(event.as_ptr());
        let is_same_row = |text: &CString| {
            let id_of = |event: Owned<_>| files::occurrence_of(event.as_ptr());
            revision_of(text).as_ref() == Some(&stamp)
                && parsed_event(text.as_ptr()).and_then(id_of) == id
        };
        if rows.iter().any(is_same_row) {
            return None;
        }
        let version = shown_version(backend, row, Some(&stamp))?;
        let version = Owned::from_raw(marshal::component_from_ical(&version))?;
        let events = files::events_of(version.as_ptr());
        let mut events = events.iter().map(Owned::as_ptr);
        let series = events
            .clone()
            .find(|event| files::occurrence_of(*event).is_none())?;
        let zone = occurrence::zone_of_start(cache.as_ptr(), series)?;
        // The row of an earlier save can also be from before one more change of the time zone.
        // No rule gives an additional occurrence with changes of its own.
        if !occurrence::has_occurrence(cache.as_ptr(), series, &time)
            && !events.any(|event| occurrence::is_at(cache.as_ptr(), event, &time))
        {
            return None;
        }
        let local = Owned::from_raw(i_cal_time_convert_to_zone(time.as_ptr(), zone.as_ptr()))?;
        occurrence::write_local_time(series, event.as_ptr(), &local);
        take_string(i_cal_component_as_ical_string(event.as_ptr())).map(|text| cstring_lossy(&text))
    }
}

/// The series `calobj` with its deleted days in the time zone that its row has now.
///
/// EDS writes a deleted day in UTC. After a change of the start, that time does not tell the day
/// that the user deleted. `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn text_with_local_deletions(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees each object.
    unsafe {
        let event = parsed_event(calobj)?;
        let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        let text_of =
            |event: &Owned<_>| take_string(i_cal_component_as_ical_string(event.as_ptr()));
        let before = text_of(&event)?;
        write_days_as_in_row(backend, &row, event.as_ptr());
        let after = text_of(&event).filter(|after| *after != before)?;
        CString::new(after).ok()
    }
}

/// The series `calobj` as an edit of the server version in the cache, if the series moved since
/// the editor opened.
///
/// For later offline changes, see [`open_editor::with_offline_changes`]. `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn series_after_moves(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees the event.
    unsafe {
        let edited = CStr::from_ptr(calobj).to_string_lossy();
        let row = read_string(i_cal_component_get_uid(parsed_event(calobj)?.as_ptr()))?;
        let rows = rows_text(backend, &row)?;
        // The name of an edition can follow the revision.
        let stamp = edit_base::unstamp(&rows).1?;
        let stamp = stamp.split('.').next()?;
        let was = base_of(backend, &row, &edited)?;
        let now = shown_version(backend, &row, Some(stamp))?;
        let text = jmap_cal_sync::series_in_later_version(&edited, [&was, &now], stamp)?;
        tracing::debug!(row, "the editor of a series was open during its move");
        CString::new(text).ok()
    }
}

/// The series `calobj` with the last day that it has in the cache, if the user did not change it.
///
/// `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn text_with_shown_end(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees the event.
    unsafe {
        let edited = CStr::from_ptr(calobj).to_string_lossy();
        if !edited.contains("RRULE") {
            return None;
        }
        let row = read_string(i_cal_component_get_uid(parsed_event(calobj)?.as_ptr()))?;
        let rows = rows_text(backend, &row)?;
        let stamp = edit_base::unstamp(&edited).1;
        // The row can be newer than the editor, because of another client.
        let is_older = stamp.is_some() && stamp != edit_base::unstamp(&rows).1;
        let shown = is_older.then(|| shown_version(backend, &row, stamp.as_deref()));
        let shown = shown.flatten();
        let base = base_of(backend, &row, &rows).filter(|_| shown.is_none());
        let shown = shown.as_deref().unwrap_or(&rows);
        let text = jmap_cal_sync::with_shown_end(&edited, shown, base.as_deref())?;
        Some(cstring_lossy(&text))
    }
}

/// Writes the deleted days of `event` in the time zone of the series `row` in the cache.
///
/// # Safety
///
/// `backend` must be a live instance, and `event` live.
unsafe fn write_days_as_in_row(
    backend: *mut ECalMetaBackend,
    row: &str,
    event: *mut ICalComponent,
) {
    // SAFETY: the contract of this function. `Owned` frees each object.
    unsafe {
        let rows = cached_texts(backend, row, ptr::null_mut(), ptr::null_mut());
        let rows = rows.unwrap_or_default();
        let mut rows = rows.iter().filter_map(|text| parsed_event(text.as_ptr()));
        let series = rows.find(|row| files::occurrence_of(row.as_ptr()).is_none());
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend));
        if let (Some(series), Some(cache)) = (series, cache) {
            occurrence::write_local_deletions(cache.as_ptr(), series.as_ptr(), event);
        }
    }
}

/// The text `calobj` of a client in the time zone that its editor showed as `Etc/GMT`.
///
/// `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn text_in_zone_with_number(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees each object.
    unsafe {
        let event = parsed_event(calobj)?;
        let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
        let id = files::occurrence_of(event.as_ptr());
        let id = id.and_then(|id| {
            row_of(
                backend,
                cstring_lossy(&row).as_ptr(),
                cstring_lossy(&id).as_ptr(),
            )
        });
        let id = id.as_ref().map(|id| id.to_string_lossy());
        let text = CStr::from_ptr(calobj).to_string_lossy();
        let stamp = edit_base::unstamp(&text).1;
        let base = shown_version(backend, &row, stamp.as_deref());
        // An event that the server does not know has only its rows.
        let base = base.or_else(|| rows_text(backend, &row))?;
        let text = jmap_cal_sync::in_zone_with_number(&text, &base, id.as_deref())?;
        tracing::debug!(row, "EDS did not know the time zone of the event");
        CString::new(text).ok()
    }
}

/// The text `calobj` of a client with the [`X_JMAP_GIVEN_UID`] of its row, if it has none.
///
/// The user can select a different calendar in the editor. Evolution then gives the text that the
/// editor showed again, after the event moved. Without the property, the upload does not find the
/// event of the row, and the changed occurrences go. `None` means "no change".
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn text_of_moved_row(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
) -> Option<CString> {
    // SAFETY: all pointers are valid by contract, and `Owned` frees the event.
    unsafe {
        let row = read_string(i_cal_component_get_uid(parsed_event(calobj)?.as_ptr()))?;
        let text = CStr::from_ptr(calobj);
        if given_uid(text).is_some() {
            return None;
        }
        let rows = rows_text(backend, &row)?;
        let given = edit_base::without_property(&rows, ops::GIVEN_UID).1?;
        // The save knows an event that came back to its old row.
        if jmap_cal_sync::unescaped_text(&given) == row {
            return None;
        }
        let text = text.to_string_lossy();
        let text = edit_base::with_property(&text, "VEVENT", ops::GIVEN_UID, &given);
        CString::new(text).ok()
    }
}

/// As [`text_in_zone_with_number`], for the text `calobj` that EDS adds to `backend` as `text`.
///
/// The user can select a different calendar in the editor. The version that the editor showed
/// is then in the calendar that the event leaves.
///
/// # Safety
///
/// As for [`with_own_uids`]. `text` must be a valid string or NULL.
unsafe fn new_text_in_zone_with_number(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    text: *const gchar,
) -> Option<CString> {
    if calobj.is_null() || text.is_null() {
        return None;
    }
    // SAFETY: the contract of this function, and both strings are not NULL.
    unsafe {
        let base = moved_base::shown_text(backend, CStr::from_ptr(calobj))?;
        let text = CStr::from_ptr(text).to_string_lossy();
        CString::new(jmap_cal_sync::in_zone_with_number(&text, &base, None)?).ok()
    }
}

/// The server version with the stamp `stamp` that `calendar` keeps for the row `row`.
///
/// # Safety
///
/// `calendar` must point to a valid `ECalMetaBackend`.
pub(crate) unsafe fn shown_version(
    calendar: *mut ECalMetaBackend,
    row: &str,
    stamp: Option<&str>,
) -> Option<String> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    let extra = unsafe {
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(calendar))?;
        component_extra(cache.as_ptr(), row)?
    };
    let version = edit_base::base_for(Some(&extra.to_string_lossy()), stamp);
    version.ok().flatten()
}

/// The server version that the texts `rows` of the event `row` in `calendar` come from.
///
/// # Safety
///
/// `calendar` must point to a valid `ECalMetaBackend`.
pub(crate) unsafe fn base_of(
    calendar: *mut ECalMetaBackend,
    row: &str,
    rows: &str,
) -> Option<String> {
    let stamp = edit_base::unstamp(rows).1;
    // SAFETY: the contract of this function.
    unsafe { shown_version(calendar, row, stamp.as_deref()) }
}

/// The texts of the event `row` and of its occurrences in the cache of `calendar`.
///
/// # Safety
///
/// `calendar` must point to a valid `ECalMetaBackend`.
pub(crate) unsafe fn rows_text(calendar: *mut ECalMetaBackend, row: &str) -> Option<String> {
    // SAFETY: the contract of this function. NULL means "no cancellable" and "no error".
    let rows = unsafe { cached_texts(calendar, row, ptr::null_mut(), ptr::null_mut()) }.ok()?;
    let rows = rows.iter().map(|row| row.to_string_lossy());
    Some(rows.collect()).filter(|rows: &String| !rows.is_empty())
}

/// The text of the edit `event` with the time of its occurrence in the zone of the series.
///
/// If the row of the occurrence has its time in UTC, the text gets that time, because EDS finds a
/// row by the text of its time. `None` means "no change". `row` is the uid of the series in the
/// cache.
///
/// # Safety
///
/// `backend` must be a live instance.
unsafe fn text_with_correct_time(
    backend: *mut ECalMetaBackend,
    row: &str,
    event: &Owned<ICalComponent>,
) -> Option<CString> {
    // SAFETY: the contract of this function. `rows` keeps its events alive.
    unsafe {
        files::occurrence_of(event.as_ptr())?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let time = occurrence::time_of(cache.as_ptr(), event.as_ptr())?;
        let rows = missing_files::Rows::of(cache.as_ptr(), &cstring_lossy(row));
        let mut events = rows.events();
        let series = events.find(|row| files::occurrence_of(*row).is_none());
        // Without a zone, a later search in UTC compares the digits and finds a different row.
        let has_new_zone =
            series.is_some_and(|series| occurrence::add_zone(cache.as_ptr(), series, &time));
        let is_utc = i_cal_time_is_utc(time.as_ptr()) != GFALSE;
        if !is_utc && let Some(own) = occurrence::row_in_utc(cache.as_ptr(), &rows, &time) {
            let own = Owned::from_raw(i_cal_component_get_recurrenceid(own))?;
            occurrence::write_time(event.as_ptr(), &own, None);
        } else {
            let series = series?;
            let local = is_utc.then(|| {
                occurrence::time_of_row(cache.as_ptr(), &rows, &time)
                    .or_else(|| occurrence::correct_time(cache.as_ptr(), series, &time))
            });
            let local = local.flatten().or_else(|| has_new_zone.then_some(time))?;
            occurrence::write_local_time(series, event.as_ptr(), &local);
        }
        take_string(i_cal_component_as_ical_string(event.as_ptr())).map(|text| cstring_lossy(&text))
    }
}

/// The id of the row for the occurrence `rid` of `uid`, if the row has a different id.
///
/// # Safety
///
/// `backend` must be a live instance. `uid` and `rid` must be valid strings or NULL.
unsafe fn row_of(
    backend: *mut ECalMetaBackend,
    uid: *const gchar,
    rid: *const gchar,
) -> Option<CString> {
    // SAFETY: the contract of this function.
    unsafe {
        let uid = cstring_lossy(&read_string(uid)?);
        let id = cstring_lossy(&read_string(rid)?);
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        occurrence::row_at(cache.as_ptr(), &uid, &id)
    }
}

/// Finds the event for the new text `calobj` of a client.
///
/// EDS replaces a row that waits for its upload when the server gives its `UID` to another
/// event as the id. Thus an event with an id of another account gets a new `UID`.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn target_of_new(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Target, Failed> {
    // SAFETY: as in `target_of`.
    unsafe {
        let Some(event) = parsed_event(calobj) else {
            return Ok(Target::Named);
        };
        let plan = plan_uid(backend, event.as_ptr(), true, cancellable, error)?;
        if plan.kept {
            return Ok(match text_that_returns(backend, &event, &plan.uid) {
                Some(text) => Target::New(text),
                None => Target::Named,
            });
        }
        // The row of an event that moves two times before its upload also has a new `UID`.
        let waiting = waiting_event(backend, &plan.uid);
        let is_move = waiting
            .as_ref()
            .is_some_and(|id| !jmap_cal_sync::is_generated_uid(id));
        if plan.has_new_uid() && !is_move {
            let keys = BTreeSet::from([plan.key().to_owned()]);
            // An original without an id waits for its upload, and must get its own uid there.
            let is_new = !named_in_cache(backend, &keys, cancellable, error)?.is_empty()
                || shown_row(backend, plan.key(), |_| true, cancellable, error)?.is_some()
                || moved_base::is_shown_elsewhere(backend, plan.key());
            if is_new {
                tracing::debug!("a pasted event is a new event");
                // The original can have the property from its own move or copy.
                remove_x_properties(event.as_ptr(), X_JMAP_GIVEN_UID);
                set_jmap_uid(event.as_ptr(), &plan.uid);
                return Ok(Target::New(with_uid(&event, &plan.uid)));
            }
        }
        match &plan.named {
            Some(named) if *named != plan.uid => {
                let given = waiting.unwrap_or(plan.uid.clone());
                set_x_property(event.as_ptr(), X_JMAP_GIVEN_UID, &given);
            }
            Some(_) => {}
            None => set_jmap_uid(event.as_ptr(), &plan.uid),
        }
        // Online, the save finds the event on the server by its uid.
        let is_offline = instance(backend).is_some_and(|backend| !backend.state.is_connected());
        // A copy that waits for its upload gets a uid of its own, so it is a different event.
        let is_no_copy = |given: Option<&str>| !given.is_some_and(jmap_cal_sync::is_generated_uid);
        if is_offline
            && plan.master
            && let Some(id) = shown_row(backend, plan.key(), is_no_copy, cancellable, error)?
        {
            return Ok(Target::Other(with_uid(&event, &id)));
        }
        let is_id = plan.named.as_ref().is_some_and(|named| *named != plan.uid);
        // A copy that the server can have is a different event than its deleted original.
        let created = moved_base::created_uid(backend, CStr::from_ptr(calobj));
        let is_other = created.is_some_and(|uid| uid != plan.key());
        // A copy is a new event if its original waits in another calendar, or is there.
        let row = deleted_row(backend, plan.key(), cancellable, error)?.filter(|id| {
            let rows = waiting_rows(backend, id);
            let is_copy = !rows.is_empty()
                || (plan.has_new_uid() && moved_base::is_shown_elsewhere(backend, id));
            !is_other && (!is_copy || rows.contains(&plan.uid))
        });
        let uid = match row {
            Some(row) => row,
            None if is_id => generated_uid(),
            None => return Ok(Target::Named),
        };
        Ok(Target::New(with_uid(&event, &uid)))
    }
}

/// The JMAP id of the event that waits as the row `row` in another calendar of the account.
///
/// The user moves such an event two times before its upload.
///
/// # Safety
///
/// `backend` must point to a valid `ECalMetaBackend`.
unsafe fn waiting_event(backend: *mut ECalMetaBackend, row: &str) -> Option<String> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let origin = origin_of_rows(backend)?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        waiting_moves::object_of(cache.as_ptr().cast(), &origin, row)
    }
}

/// The rows in other calendars of the account in which the event with the JMAP id `id` waits.
///
/// # Safety
///
/// As [`waiting_event`].
unsafe fn waiting_rows(backend: *mut ECalMetaBackend, id: &str) -> Vec<String> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend));
        match (origin_of_rows(backend), cache) {
            (Some(origin), Some(cache)) => {
                waiting_moves::rows_of(cache.as_ptr().cast(), &origin, id)
            }
            _ => Vec::new(),
        }
    }
}

/// The [`X_JMAP_GIVEN_UID`] in the text of an event.
fn given_uid(text: &CStr) -> Option<String> {
    let (_, given) = edit_base::without_property(&text.to_string_lossy(), ops::GIVEN_UID);
    given.map(|given| jmap_cal_sync::unescaped_text(&given))
}

/// The [`X_JMAP_GIVEN_UID`] of the series or the event in `instances`.
///
/// # Safety
///
/// `instances` must be NULL or a valid list of components.
unsafe fn given_uid_of(instances: *const GSList) -> Option<String> {
    // SAFETY: the contract of this function. The component owns its event.
    unsafe {
        let master = master_of(instances)?;
        x_property(e_cal_component_get_icalcomponent(master), X_JMAP_GIVEN_UID)
    }
}

/// Notes the new row `row` for the calendar that the event `text` comes from, if it moved
/// here offline.
///
/// The other calendar knows a new event only by its uid.
///
/// # Safety
///
/// As [`waiting_event`].
unsafe fn note_waiting_move(backend: *mut ECalMetaBackend, text: &CStr, row: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        with_calendar_of_rows(backend, |cache, origin, calendar| {
            // The other calendar deletes the event with the uid of its create, if it had no answer.
            let sent = moved_base::sent_for(&text.to_string_lossy(), origin);
            let id = sent.map(|(_, uid)| uid).or_else(|| given_uid(text));
            if let Some(id) = id {
                waiting_moves::note(cache, origin, calendar, row, &id);
            }
        });
    }
}

/// Notes that the offline change of the row `row` waits. The user can have moved the event
/// here from another calendar, and Evolution changes a row that this calendar still shows.
///
/// # Safety
///
/// As [`waiting_event`].
unsafe fn note_waiting_change(backend: *mut ECalMetaBackend, row: &str) {
    // SAFETY: the contract of this function.
    unsafe {
        with_calendar_of_rows(backend, |cache, origin, calendar| {
            waiting_moves::note_change(cache, origin, calendar, row);
        });
    }
}

/// Notes the saved event `saved` if it moved here from another calendar on the server.
///
/// `instances` is the event that the save sent. `moves_here` tells that it took the row that
/// this calendar still had.
///
/// # Safety
///
/// As [`waiting_event`]. `instances` must be NULL or a valid list of components, and `saved`
/// NULL or a pointer to a string or NULL.
unsafe fn note_joined(
    backend: *mut ECalMetaBackend,
    instances: *const GSList,
    moves_here: bool,
    saved: *mut *mut gchar,
) {
    // SAFETY: the contract of this function. The component owns its event.
    unsafe {
        let Some(id) = saved.as_ref().and_then(|saved| read_string(*saved)) else {
            return;
        };
        let given = given_uid_of(instances);
        if moves_here || given.as_ref() == Some(&id) {
            with_calendar_of_rows(backend, |cache, origin, calendar| {
                waiting_moves::note_joined(cache, origin, calendar, &id);
            });
        }
    }
}

/// Notes which of the events `ids` wait for their deletion from this calendar.
///
/// # Safety
///
/// As [`waiting_event`]. `ids` must be NULL or a valid list of `ECalComponentId`s.
unsafe fn note_waiting_deletions(backend: *mut ECalMetaBackend, ids: *const GSList) {
    // SAFETY: the contract of this function.
    unsafe {
        let links = std::iter::successors(ids.as_ref(), |link| link.next.as_ref());
        let ids = links.map(|link| link.data.cast::<ECalComponentId>());
        let uids = ids
            .filter(|id| !id.is_null())
            .filter_map(|id| read_string(e_cal_component_id_get_uid(id)));
        with_calendar_of_rows(backend, |cache, origin, calendar| {
            waiting_moves::note_deletions(cache, origin, calendar, uids);
        });
    }
}

/// Drops the rows of the deleted occurrences of the events `ids` that wait for an upload.
///
/// The saved series has an `EXDATE` for each of them. EDS keeps the row of an offline deletion,
/// and gives it to each later save as a live occurrence, which undoes the deletion.
///
/// # Safety
///
/// As [`note_waiting_deletions`].
unsafe fn drop_deleted_occurrences(backend: *mut ECalMetaBackend, ids: *const GSList) {
    let none = ptr::null_mut();
    // SAFETY: the contract of this function. The list and each id are freed once.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        let is_deleted = |uid, rid| {
            let state =
                e_cal_cache_get_offline_state(cache.as_ptr(), uid, rid, none, ptr::null_mut());
            state == E_OFFLINE_STATE_LOCALLY_DELETED
        };
        for id in objects_in(ids).map(|id| id.cast_mut().cast::<ECalComponentId>()) {
            if id.is_null() {
                continue;
            }
            let uid = e_cal_component_id_get_uid(id);
            // Without a series, or with a deleted one, the upload needs the rows.
            if e_cal_cache_contains(cache.as_ptr(), uid, ptr::null(), E_CACHE_EXCLUDE_DELETED)
                == GFALSE
            {
                continue;
            }
            let Some(uid) = read_string(uid).map(|uid| cstring_lossy(&uid)) else {
                continue;
            };
            for row in missing_files::Rows::of(cache.as_ptr(), &uid).components() {
                let row = e_cal_component_get_id(row);
                let rid = e_cal_component_id_get_rid(row);
                if is_deleted(uid.as_ptr(), rid) {
                    let (uid, online) = (uid.as_ptr(), E_CACHE_IS_ONLINE);
                    let mut failure = ptr::null_mut();
                    e_cal_cache_remove_component(
                        cache.as_ptr(),
                        uid,
                        rid,
                        0,
                        online,
                        none,
                        &mut failure,
                    );
                    if !failure.is_null() {
                        tracing::warn!("could not drop the row of a deleted occurrence");
                        g_error_free(failure);
                    }
                }
                e_cal_component_id_free(row.cast());
            }
        }
    }
}

/// Calls `act` with the cache, the server and the calendar id of the rows, if they are known.
///
/// # Safety
///
/// As [`waiting_event`].
unsafe fn with_calendar_of_rows(
    backend: *mut ECalMetaBackend,
    act: impl FnOnce(*mut ECache, &str, &str),
) {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let source = SourceConfig::from_source(e_backend_get_source(backend.cast())).ok();
        let calendar = source.as_ref().and_then(SourceConfig::collection_id);
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend));
        if let (Some(cache), Some(origin), Some(calendar)) =
            (cache, origin_of_rows(backend), calendar)
        {
            act(cache.as_ptr().cast(), &origin, calendar);
        }
    }
}

/// The `UID` of the only row that the calendar shows for the event with the uid `key`.
///
/// `fits` gets the [`X_JMAP_GIVEN_UID`] of each row, and tells which rows count.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn shown_row(
    backend: *mut ECalMetaBackend,
    key: &str,
    fits: impl Fn(Option<&str>) -> bool,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Option<String>, Failed> {
    // SAFETY: all pointers are valid by contract; `Owned` frees each event.
    unsafe {
        let keys = BTreeSet::from([key.to_owned()]);
        let mut rows = named_in_cache(backend, &keys, cancellable, error)?
            .remove(key)
            .unwrap_or_default();
        // A new event that waits for its upload can have the uid as its `UID` only.
        let is_new = cached_texts(backend, key, cancellable, error)?
            .iter()
            .filter_map(|text| parsed_event(text.as_ptr()))
            .any(|event| jmap_uid(event.as_ptr()).is_none());
        if is_new {
            rows.insert(key.to_owned());
        }
        let mut fitting = BTreeSet::new();
        for row in rows {
            let texts = cached_texts(backend, &row, cancellable, error)?;
            let given = texts.iter().find_map(|text| given_uid(text));
            if fits(given.as_deref()) {
                fitting.insert(row);
            }
        }
        let mut rows = fitting;
        Ok(rows.pop_first().filter(|_| rows.is_empty()))
    }
}

/// The `UID` of the row of the event with the uid `key`, if the user deleted this event and
/// the deletion waits for its upload.
///
/// A new event with this uid must take the row, and EDS then changes the event. Else the
/// upload finds the new event on the server by its uid, and then destroys it for the deletion.
///
/// # Safety
///
/// As for [`with_own_uids`].
unsafe fn deleted_row(
    backend: *mut ECalMetaBackend,
    key: &str,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Option<String>, Failed> {
    // SAFETY: all pointers are valid by contract; the list and its changes are freed once.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return Ok(None);
        };
        let mut failure: *mut GError = ptr::null_mut();
        let changes = e_cal_cache_get_offline_changes(cache.as_ptr(), cancellable, &mut failure);
        if !failure.is_null() {
            g_propagate_error(error, failure);
            return Err(Failed);
        }
        let deleted = std::iter::successors(changes.as_ref(), |link| link.next.as_ref())
            .filter_map(|link| link.data.cast::<ECalCacheOfflineChange>().as_ref())
            .filter(|change| change.state == E_OFFLINE_STATE_LOCALLY_DELETED)
            .find(|change| {
                parsed_event(change.object)
                    .is_some_and(|event| jmap_uid(event.as_ptr()).as_deref() == Some(key))
            })
            .and_then(|change| read_string(change.uid));
        g_slist_free_full(changes, Some(e_cal_cache_offline_change_free));
        Ok(deleted)
    }
}

/// The `VEVENT` in `calobj`, or `None` for a different text.
///
/// # Safety
///
/// `calobj` must be null or a valid string.
pub(crate) unsafe fn parsed_event(calobj: *const gchar) -> Option<Owned<ICalComponent>> {
    // SAFETY: `calobj` is valid by contract; `Owned` takes the new object.
    unsafe {
        if calobj.is_null() {
            return None;
        }
        let event = Owned::from_raw(i_cal_component_new_from_string(calobj))?;
        (i_cal_component_isa(event.as_ptr()) == I_CAL_VEVENT_COMPONENT).then_some(event)
    }
}

/// Sets the `UID` of `event`, and gives its text.
fn with_uid(event: &Owned<ICalComponent>, uid: &str) -> CString {
    let uid = cstring_lossy(uid);
    // SAFETY: a live event and a valid string; `take_string` frees the text.
    let text = unsafe {
        i_cal_component_set_uid(event.as_ptr(), uid.as_ptr());
        take_string(i_cal_component_as_ical_string(event.as_ptr()))
    };
    cstring_lossy(&text.unwrap_or_default())
}

pub(crate) fn generated_uid() -> String {
    // SAFETY: no preconditions; `take_string` frees the text.
    unsafe { take_string(e_util_generate_uid()) }.unwrap_or_default()
}

/// Reads the `UID` of `event`, and whether the cache holds `event` under it.
///
/// `X-JMAP-UID` names the event in an `import`, which can be our own export. In a message from
/// another person only the `UID` does.
///
/// # Safety
///
/// As for [`with_own_uids`]; `event` must point to a valid `ICalComponent`.
unsafe fn plan_uid(
    backend: *mut ECalMetaBackend,
    event: *mut ICalComponent,
    import: bool,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Plan, Failed> {
    // SAFETY: all pointers are valid by contract; each parsed component is freed once.
    unsafe {
        // The parent gives a new `UID` to an event without one.
        let uid = read_string(i_cal_component_get_uid(event))
            .or_else(|| take_string(e_util_generate_uid()))
            .unwrap_or_default();
        let named = jmap_uid(event);
        let held = cached_texts(backend, &uid, cancellable, error)?;
        let kept = held.iter().any(|text| {
            let held = i_cal_component_new_from_string(text.as_ptr());
            if held.is_null() {
                return false;
            }
            let same = read_string(i_cal_component_get_uid(held)).as_deref() == Some(&uid)
                && jmap_uid(held).as_ref().unwrap_or(&uid) == named.as_ref().unwrap_or(&uid);
            g_object_unref(held.cast());
            same
        });
        // The parent uses the `METHOD` of the event before that of the message.
        let method = i_cal_component_get_method(event);
        let import = import && matches!(method, I_CAL_METHOD_NONE | I_CAL_METHOD_PUBLISH);
        let property = i_cal_component_get_first_property(event, I_CAL_RECURRENCEID_PROPERTY);
        let master = property.is_null();
        if !master {
            g_object_unref(property.cast());
        }
        Ok(Plan {
            uid,
            named: named.filter(|_| import),
            kept,
            taken: !held.is_empty(),
            master,
        })
    }
}

/// The text of a copy of `top` with the events whose index `keep` accepts.
///
/// # Safety
///
/// `top` must point to a valid `VCALENDAR` component.
unsafe fn calendar_text(top: *mut ICalComponent, keep: impl Fn(usize) -> bool) -> Option<CString> {
    // SAFETY: `top` is valid by contract; each clone moves into `copy`, which is freed once.
    unsafe {
        let copy = i_cal_component_new_vcalendar();
        if copy.is_null() {
            return None;
        }
        let mut property = i_cal_component_get_first_property(top, I_CAL_ANY_PROPERTY);
        while !property.is_null() {
            i_cal_component_take_property(copy, i_cal_property_clone(property));
            g_object_unref(property.cast());
            property = i_cal_component_get_next_property(top, I_CAL_ANY_PROPERTY);
        }
        let mut index = 0;
        let mut inner = i_cal_component_get_first_component(top, I_CAL_ANY_COMPONENT);
        while !inner.is_null() {
            let event = i_cal_component_isa(inner) == I_CAL_VEVENT_COMPONENT;
            if !event || keep(index) {
                i_cal_component_take_component(copy, i_cal_component_clone(inner));
            }
            index += usize::from(event);
            g_object_unref(inner.cast());
            inner = i_cal_component_get_next_component(top, I_CAL_ANY_COMPONENT);
        }
        let text = take_string(i_cal_component_as_ical_string(copy));
        g_object_unref(copy.cast());
        text.map(|text| cstring_lossy(&text))
    }
}

/// The ids under which the cache holds the events whose `X-JMAP-UID` is one of `keys`.
///
/// # Safety
///
/// As for [`cached_texts`].
unsafe fn named_in_cache(
    meta_backend: *mut ECalMetaBackend,
    keys: &BTreeSet<String>,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<BTreeMap<String, BTreeSet<String>>, Failed> {
    let mut scan = Scan {
        keys,
        found: Vec::new(),
    };
    let mut named = BTreeMap::<String, BTreeSet<String>>::new();
    // SAFETY: `meta_backend` is valid by contract; `scan` outlives the search, and each
    // parsed component is freed once.
    unsafe {
        let cache = e_cal_meta_backend_ref_cache(meta_backend);
        if cache.is_null() {
            return Ok(named);
        }
        let ok = e_cal_cache_search_with_callback(
            cache,
            ptr::null(),
            Some(collect_named),
            (&raw mut scan).cast(),
            cancellable,
            error,
        );
        g_object_unref(cache.cast());
        if ok == GFALSE {
            return Err(Failed);
        }
        for (id, text) in scan.found {
            let held = i_cal_component_new_from_string(text.as_ptr());
            if held.is_null() {
                continue;
            }
            if let Some(uid) = jmap_uid(held).filter(|uid| keys.contains(uid)) {
                named.entry(uid).or_default().insert(id);
            }
            g_object_unref(held.cast());
        }
    }
    Ok(named)
}

/// The state of [`collect_named`].
struct Scan<'a> {
    keys: &'a BTreeSet<String>,
    /// The id and the text of each event that can have one of `keys` in `X-JMAP-UID`.
    found: Vec<(String, CString)>,
}

/// An `ECalCacheSearchFunc` that keeps each event whose text can name one of the keys.
///
/// # Safety
///
/// `uid` and `object` must be null or valid strings; `user_data` must point to a [`Scan`].
unsafe extern "C" fn collect_named(
    _cache: *mut ECalCache,
    uid: *const gchar,
    _rid: *const gchar,
    _revision: *const gchar,
    object: *const gchar,
    _extra: *const gchar,
    _custom_flags: u32,
    _offline_state: EOfflineState,
    user_data: gpointer,
) -> gboolean {
    guard("collect_named", GFALSE, || {
        // SAFETY: the pointers are valid by contract, and the search holds no other `Scan`.
        unsafe {
            let scan = &mut *user_data.cast::<Scan>();
            if let (Some(uid), false) = (read_string(uid), object.is_null()) {
                let object = CStr::from_ptr(object);
                let text = object.to_string_lossy();
                if jmap_cal_sync::x_jmap_uid_values(&text)
                    .into_iter()
                    .any(|value| scan.keys.contains(&value))
                {
                    scan.found.push((uid, object.to_owned()));
                }
            }
            GTRUE
        }
    })
}

/// The property that has the uid of an event when `UID` has its JMAP id.
const X_JMAP_UID: &CStr = c"X-JMAP-UID";

/// The `UID` that Evolution gave to an event that it moves or copies here.
///
/// It tells a move from a copy when the event goes to the server, also after a restart. The
/// server never gets it.
const X_JMAP_GIVEN_UID: &CStr = c"X-JMAP-GIVEN-UID";

/// The [`ops::EDITION`] of a text.
pub(crate) const X_JMAP_EDITION: &CStr = c"X-JMAP-EDITION";

/// The uid of the event itself, when `UID` has its JMAP id.
///
/// libical gives an `X-` value with its TEXT escapes, and `UID` without them.
///
/// # Safety
///
/// `event` must point to a valid `ICalComponent`.
unsafe fn jmap_uid(event: *mut ICalComponent) -> Option<String> {
    // SAFETY: the contract of this function.
    unsafe { x_property(event, X_JMAP_UID) }
}

/// The value of the property `name` of `event`, without its TEXT escapes.
///
/// # Safety
///
/// `event` must point to a valid `ICalComponent`.
unsafe fn x_property(event: *mut ICalComponent, name: &CStr) -> Option<String> {
    // SAFETY: `event` is valid by contract; `take_string` frees the copy.
    let value = unsafe { take_string(e_cal_util_component_dup_x_property(event, name.as_ptr())) };
    value.map(|value| jmap_cal_sync::unescaped_text(&value))
}

/// Makes `uid` the only `X-JMAP-UID` of `event`.
///
/// # Safety
///
/// `event` must point to a valid `ICalComponent`.
unsafe fn set_jmap_uid(event: *mut ICalComponent, uid: &str) {
    // SAFETY: the contract of this function.
    unsafe { set_x_property(event, X_JMAP_UID, uid) }
}

/// Makes `value` the only value of the property `name` of `event`.
///
/// # Safety
///
/// `event` must point to a valid `ICalComponent`.
pub(crate) unsafe fn set_x_property(event: *mut ICalComponent, name: &CStr, value: &str) {
    let value = cstring_lossy(value);
    // SAFETY: `event` is valid by contract, and the strings are NUL-terminated.
    unsafe {
        remove_x_properties(event, name);
        e_cal_util_component_set_x_property(event, name.as_ptr(), value.as_ptr());
    }
}

/// Removes each property `name` of `event`. The save reads the name in any case.
///
/// # Safety
///
/// `event` must point to a valid `ICalComponent`.
pub(crate) unsafe fn remove_x_properties(event: *mut ICalComponent, name: &CStr) {
    // SAFETY: `event` is valid by contract; each property is freed once, after the walk.
    unsafe {
        let mut found = Vec::new();
        let mut property = i_cal_component_get_first_property(event, I_CAL_X_PROPERTY);
        while !property.is_null() {
            found.push(property);
            property = i_cal_component_get_next_property(event, I_CAL_X_PROPERTY);
        }
        for property in found {
            let found = read_string(i_cal_property_get_x_name(property)).unwrap_or_default();
            if found.as_bytes().eq_ignore_ascii_case(name.to_bytes()) {
                i_cal_component_remove_property(event, property);
            }
            g_object_unref(property.cast());
        }
    }
}

/// The events and occurrences that the cache finds for `uid`, as `ecmb_receive_object_sync` asks.
///
/// # Safety
///
/// `meta_backend` must point to a valid `ECalMetaBackend`; `error` must be null or a valid `GError **`.
pub(crate) unsafe fn cached_texts(
    meta_backend: *mut ECalMetaBackend,
    uid: &str,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> Result<Vec<CString>, Failed> {
    let Ok(uid) = CString::new(uid) else {
        return Ok(Vec::new());
    };
    // SAFETY: `meta_backend` is valid by contract; the cache ref and the list are freed here.
    unsafe {
        let cache = e_cal_meta_backend_ref_cache(meta_backend);
        if cache.is_null() {
            return Ok(Vec::new());
        }
        let mut found: *mut GSList = ptr::null_mut();
        let mut failure: *mut GError = ptr::null_mut();
        e_cal_cache_get_components_by_uid_as_string(
            cache,
            uid.as_ptr(),
            &mut found,
            cancellable,
            &mut failure,
        );
        g_object_unref(cache.cast());
        let mut texts = Vec::new();
        let mut link = found;
        while !link.is_null() {
            texts.push(CStr::from_ptr((*link).data.cast()).to_owned());
            link = (*link).next;
        }
        g_slist_free_full(found, Some(g_free));
        if !failure.is_null() {
            if g_error_matches(
                failure,
                e_cache_error_quark(),
                E_CACHE_ERROR_NOT_FOUND as i32,
            ) == GFALSE
            {
                g_propagate_error(error, failure);
                return Err(Failed);
            }
            g_error_free(failure);
        }
        Ok(texts)
    }
}

/// The texts in the list `calobjs` of a client.
///
/// # Safety
///
/// `calobjs` must be a list of valid strings that outlives the iterator.
pub(crate) unsafe fn objects_in(calobjs: *const GSList) -> impl Iterator<Item = *const gchar> {
    let mut link = calobjs;
    std::iter::from_fn(move || {
        // SAFETY: the list is valid by contract.
        let node = unsafe { link.as_ref() }?;
        link = node.next;
        Some(node.data.cast_const().cast())
    })
}

/// A new list of `texts`. The caller frees the list, but not the texts.
fn list_of(texts: impl IntoIterator<Item = *const gchar>) -> *mut GSList {
    let list = texts.into_iter().fold(ptr::null_mut(), |list, text| {
        // SAFETY: `list` is a valid list, and it only holds the pointer.
        unsafe { g_slist_prepend(list, text.cast_mut().cast()) }
    });
    // SAFETY: as above.
    unsafe { g_slist_reverse(list) }
}

/// Gives a time zone a free name if EDS has its name with other rules.
///
/// EDS keeps the first definition of a name. Evolution gives the time zones of an event before
/// it copies the event to this calendar, and the event then uses the old name.
unsafe extern "C" fn add_timezone_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    tzobject: *const gchar,
    error: *mut *mut GError,
) {
    // SAFETY: a live backend and the arguments of the EDS vfunc.
    unsafe {
        guard_value("add_timezone_sync", error, (), || {
            let Some(parent) =
                parent_class().and_then(|class| class.parent_class.add_timezone_sync)
            else {
                return;
            };
            let given = guard("given_zone", None, || {
                marshal::given_zone(tzobject, backend.cast())
            });
            let mut text = None;
            if let Some(given) = given
                && let Some(names) = (*backend.cast::<JmapCalBackend>()).given_zones.get()
            {
                let mut names = lock(names);
                if let Some((new_name, renamed)) = given.renamed {
                    names.insert(given.name, new_name);
                    text = Some(renamed);
                } else {
                    names.remove(&given.name);
                }
            }
            let tzobject = text.as_ref().map_or(tzobject, |text| text.as_ptr());
            parent(backend, cal, cancellable, tzobject, error);
        })
    }
}

/// `calobj` with the free names of the time zones that a client gave for it.
///
/// A row that uses the old name keeps it. `None` means "no change".
///
/// # Safety
///
/// `backend` must be a live instance, and `calobj` a valid string or NULL.
unsafe fn text_with_given_zones(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    cancellable: *mut GCancellable,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` keeps the event alive.
    unsafe {
        let names = (*backend.cast::<JmapCalBackend>()).given_zones.get()?;
        let mut names = lock(names).clone();
        if names.is_empty() {
            return None;
        }
        let event = parsed_event(calobj)?;
        let used = marshal::referenced_tzids(&[event.as_ptr()]);
        names.retain(|name, _| used.contains(name));
        if names.is_empty() {
            return None;
        }
        if let Some(uid) = read_string(i_cal_component_get_uid(event.as_ptr())) {
            let rows = cached_texts(backend, &uid, cancellable, ptr::null_mut());
            for row in rows.unwrap_or_default() {
                let row = parsed_event(row.as_ptr())?;
                for name in marshal::referenced_tzids(&[row.as_ptr()]) {
                    names.remove(&name);
                }
            }
        }
        if names.is_empty() {
            return None;
        }
        marshal::use_zone_names(event.as_ptr(), &names);
        take_string(i_cal_component_as_ical_string(event.as_ptr())).map(|text| cstring_lossy(&text))
    }
}

/// Wraps `ECalMetaBackend::create_objects_sync` to reconcile if a refresh ran
/// concurrently with the create's unlocked save and load round trips.
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn create_objects_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    calobjs: *const GSList,
    opflags: ECalOperationFlags,
    uids: *mut *mut GSList,
    new_components: *mut *mut GSList,
    error: *mut *mut GError,
) {
    // SAFETY: Valid `ECalBackendSync` instance and parameters per EDS vfunc contract.
    unsafe {
        tracing::trace!(
            context = "create_objects_sync",
            count = g_slist_length(calobjs.cast_mut()),
            "vfunc entered"
        );
        guard_value("create_objects_sync", error, (), || {
            let _tell = TellAtEnd::new(backend.cast());
            with_reconcile(backend.cast(), new_components, cancellable, || {
                let mut old = ptr::null_mut();
                for calobj in objects_in(calobjs) {
                    let in_given = guard("text_with_given_zones", None, || {
                        text_with_given_zones(backend.cast(), calobj, cancellable)
                    });
                    let calobj = in_given.as_ref().map_or(calobj, |text| text.as_ptr());
                    let Ok(target) = target_of_new(backend.cast(), calobj, cancellable, error)
                    else {
                        break;
                    };
                    let (text, scope) = match &target {
                        Target::Named => (calobj, None),
                        Target::Other(text) => (text.as_ptr(), Some(E_CAL_OBJ_MOD_ALL)),
                        Target::New(text) => (text.as_ptr(), None),
                    };
                    let in_zone = guard("new_text_in_zone_with_number", None, || {
                        new_text_in_zone_with_number(backend.cast(), calobj, text)
                    });
                    let text = in_zone.as_ref().map_or(text, |text| text.as_ptr());
                    let based = text_with_base(backend.cast(), calobj, text);
                    let text = based.as_ref().map_or(text, |text| text.as_ptr());
                    let lists = SavedLists {
                        uids,
                        old: &raw mut old,
                        new: new_components,
                    };
                    if !save_object(
                        backend,
                        cal,
                        cancellable,
                        text,
                        scope,
                        opflags,
                        lists,
                        error,
                    ) {
                        break;
                    }
                    let row = objects_in(*uids).last().and_then(|uid| read_string(uid));
                    if let Some(row) = row.filter(|_| !text.is_null()) {
                        guard("note_waiting_move", (), || {
                            let text = CStr::from_ptr(text);
                            if matches!(target, Target::New(_)) || moved_base::has_sent(text) {
                                note_waiting_move(backend.cast(), text, &row);
                            }
                        });
                    }
                }
                e_util_free_nullable_object_slist(old);
            });
        })
    }
}

/// `text` with the base from the calendar that the event moves from, if it needs one.
///
/// `calobj` is the text that Evolution gave. `None` means "no change".
///
/// # Safety
///
/// `backend` must be a live instance. `calobj` and `text` must be valid strings or NULL.
unsafe fn text_with_base(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    text: *const gchar,
) -> Option<CString> {
    guard("text_with_base", None, || {
        if calobj.is_null() || text.is_null() {
            return None;
        }
        // SAFETY: the contract of this function.
        unsafe { moved_base::with_base(backend, CStr::from_ptr(calobj), CStr::from_ptr(text)) }
    })
}

/// The id of the event in `text`, if the cache does not keep the version that its editor showed.
///
/// The server save refuses such an edit. Offline, EDS would first put it in place of the row, and
/// the refused upload would then drop the earlier offline changes in this row too.
///
/// # Safety
///
/// `backend` must be a live instance, `text` a valid string or NULL, and `cancellable` valid or
/// NULL.
unsafe fn base_that_is_gone(
    backend: *mut ECalMetaBackend,
    text: *const gchar,
    cancellable: *mut GCancellable,
) -> Option<String> {
    // SAFETY: the contract of this function. `Owned` keeps the event alive.
    unsafe {
        let edited = read_string(text)?;
        // An event that moves here has its base in the text.
        let is_moved = |name| edit_base::without_property(&edited, name).1.is_some();
        if [ops::GIVEN_BASE, ops::GIVEN_SENT, ops::GIVEN_UID]
            .into_iter()
            .any(is_moved)
        {
            return None;
        }
        let stamp = edit_base::unstamp(&edited).1?;
        let event = parsed_event(text)?;
        let uid = i_cal_component_get_uid(event.as_ptr());
        let row = read_string(uid)?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        // A copy that no server has can have the stamp of its original.
        if refused_uploads::pending(cache.as_ptr().cast(), &row) == Some(Pending::Created) {
            return None;
        }
        let extra = with_cached_extra(backend, cancellable, None, |cached| cached(uid))?;
        let base = edit_base::base_for(Some(&extra), Some(&stamp));
        base.is_err().then_some(row)
    }
}

/// The text `calobj` of a client as an edit of the event on the server, if its editor was
/// open during the upload.
///
/// The text gets the id of the event, and the text that the editor showed as its base. `None`
/// means "no change": the text still waits, or its place in the series is not certain.
///
/// # Safety
///
/// `backend` must be a live instance, and `calobj` a valid string or NULL.
unsafe fn text_after_upload(
    backend: *mut ECalMetaBackend,
    calobj: *const gchar,
    scope: ECalObjModType,
    cancellable: *mut GCancellable,
) -> Option<CString> {
    // SAFETY: the contract of this function. `Owned` frees each object, and the lists are
    // freed here. The list `shown` holds the components that `others` and `before` own.
    unsafe {
        let mut event = parsed_event(calobj)?;
        let name = x_property(event.as_ptr(), X_JMAP_EDITION)?;
        let (saved, id) = lock(instance(backend)?.editions.get()?).on_server(&name)?;
        let cache = Owned::from_raw(e_cal_meta_backend_ref_cache(backend))?;
        let is_shown = e_cal_cache_contains(
            cache.as_ptr(),
            cstring_lossy(&id).as_ptr(),
            ptr::null(),
            E_CACHE_EXCLUDE_DELETED,
        );
        if is_shown == GFALSE {
            return None;
        }
        // The text of a copied event has the uid of its original, and the new row its own.
        let rows = cached_texts(backend, &id, cancellable, ptr::null_mut()).unwrap_or_default();
        let uid = rows
            .iter()
            .find_map(|row| jmap_uid(parsed_event(row.as_ptr())?.as_ptr()))
            .or_else(|| jmap_uid(event.as_ptr()))
            .or_else(|| read_string(i_cal_component_get_uid(event.as_ptr())))?;
        let text = cstring_lossy(&ops::without_private(&saved.text));
        let mut before = parsed_event(text.as_ptr())?;
        // An occurrence that the user did not change before has no text of its own.
        let of_series =
            scope == E_CAL_OBJ_MOD_THIS && files::occurrence_of(before.as_ptr()).is_none();
        let new =
            of_series.then(|| occurrence::shown(cache.as_ptr(), &before, &event, cancellable));
        let is_new = match new.flatten() {
            Some(shown) => {
                before = shown;
                let name = cstring_lossy(jmap_cal_sync::SHOWN_OCCURRENCE);
                set_x_property(before.as_ptr(), &name, "1");
                true
            }
            None => false,
        };
        if scope == E_CAL_OBJ_MOD_THIS {
            for event in [&mut event, &mut before] {
                if let Some(moved) = day_after_upload(backend, &id, &saved, event) {
                    *event = moved;
                    continue;
                }
                let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
                let text = text_in_new_zone(backend, &id, cstring_lossy(&text).as_ptr());
                if let Some(in_zone) = text.and_then(|text| parsed_event(text.as_ptr())) {
                    *event = in_zone;
                }
            }
        }
        let is_later = scope == E_CAL_OBJ_MOD_THIS_AND_FUTURE;
        let moved = is_later.then(|| day_after_upload(backend, &id, &saved, &event));
        let moved = moved.flatten().map(|moved| {
            // The editions have the uid that the row had.
            let shown = open_editor::shown_rows(backend, event.as_ptr());
            (moved, shown)
        });
        for event in [&event, &before] {
            i_cal_component_set_uid(event.as_ptr(), cstring_lossy(&id).as_ptr());
            set_jmap_uid(event.as_ptr(), &uid);
        }
        files::replace_deleted(&event, &before, &rows);
        if let Some((moved, shown)) = moved {
            let moved = marshal::ical_from_component(moved.as_ptr())?;
            let moved = cstring_lossy(&moved);
            let text = later_part_of_today(backend, &event, &moved, shown.as_ref());
            if text.is_some() {
                return text;
            }
        }
        let is_split =
            scope == E_CAL_OBJ_MOD_THIS_AND_FUTURE || scope == E_CAL_OBJ_MOD_THIS_AND_PRIOR;
        // EDS makes a new event from this text, so it needs no base. With no stamp, nothing
        // compares it with an older version.
        let for_split = || {
            if let Some(joined) = joined_part(backend, &cache, &event, Some(&before), None, None) {
                return Some(joined);
            }
            let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
            let text = ops::without_private(&cstring_lossy(&text).to_string_lossy());
            Some(cstring_lossy(&edit_base::unstamp(&text).0))
        };
        // With "all", EDS changes the series and not the occurrence in the text. It does the
        // same for "this and future" from the first occurrence on.
        let occurrence = match scope {
            E_CAL_OBJ_MOD_ALL => None,
            E_CAL_OBJ_MOD_THIS => {
                let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
                let text = cstring_lossy(&text);
                let edited = Owned::from_raw(e_cal_component_new_from_string(text.as_ptr()))?;
                occurrence_of(edited.as_ptr())
            }
            E_CAL_OBJ_MOD_THIS_AND_FUTURE
                if is_first_occurrence(cache.as_ptr(), &event) == Some(true) =>
            {
                None
            }
            _ => return for_split(),
        };
        let text = take_string(i_cal_component_as_ical_string(before.as_ptr()))?;
        let text = cstring_lossy(&text);
        let before = Owned::from_raw(e_cal_component_new_from_string(text.as_ptr()))?;
        if occurrence_of(before.as_ptr()) != occurrence {
            return is_split.then(for_split).flatten();
        }
        // A row can hold a new edit of another occurrence, so these come from the server version.
        let extra = component_extra(cache.as_ptr(), &id)?;
        let versions = edit_base::versions_of(&extra.to_string_lossy());
        let server = Owned::from_raw(marshal::component_from_ical(versions.first()?))?;
        let mut others = marshal::events_of(server.as_ptr());
        let all = others.len();
        others.retain(|event| occurrence_of(event.as_ptr()) != occurrence);
        if others.len() == all && !is_new {
            return None;
        }
        let shown = others.iter().chain([&before]);
        let shown = shown.fold(ptr::null_mut(), |list, event| {
            g_slist_prepend(list, event.as_ptr().cast())
        });
        let base = with_inline_files(backend, shown, cancellable, ptr::null_mut()).map(|cloned| {
            let list = if cloned.is_null() { shown } else { cloned };
            let base = marshal::icalendar_from_instances(list, backend.cast());
            e_util_free_nullable_object_slist(cloned);
            base
        });
        g_slist_free(shown);
        let base = base.ok().flatten();
        let base = edit_base::unstamp(&base?.icalendar).0;
        let base = with_links_of(&base, versions.first()?);
        let base = moved_base::encoded(&origin_of_rows(backend)?, &base);
        let text = take_string(i_cal_component_as_ical_string(event.as_ptr()))?;
        let text = ops::without_private(&cstring_lossy(&text).to_string_lossy());
        tracing::debug!(id, "an editor was open during the upload of its event");
        CString::new(edit_base::with_property(
            &text,
            "VEVENT",
            ops::GIVEN_BASE,
            &base,
        ))
        .ok()
    }
}

/// The `RECURRENCE-ID` of `component`.
///
/// # Safety
///
/// `component` must point to a valid `ECalComponent`.
unsafe fn occurrence_of(component: *mut ECalComponent) -> Option<String> {
    // SAFETY: the contract of this function. The id is freed here.
    unsafe {
        let id = e_cal_component_get_id(component);
        if id.is_null() {
            return None;
        }
        let rid = read_string(e_cal_component_id_get_rid(id));
        e_cal_component_id_free(id.cast());
        rid.filter(|rid| !rid.is_empty())
    }
}

/// Keeps the text of the edition `name` that EDS stored in the row `row`.
///
/// Online, EDS stores the text of the server, which has no edition.
///
/// # Safety
///
/// `backend` must be a live instance, and `cancellable` valid or NULL.
unsafe fn keep_edition(
    backend: *mut ECalMetaBackend,
    row: &str,
    name: &str,
    cancellable: *mut GCancellable,
) {
    // SAFETY: the contract of this function.
    unsafe {
        let Some(instance) = instance(backend).filter(|one| !one.state.is_connected()) else {
            return;
        };
        let rows = cached_texts(backend, row, cancellable, ptr::null_mut()).unwrap_or_default();
        let has_name = |text: &str| {
            let (_, edition) = edit_base::without_property(text, ops::EDITION);
            edition.as_deref() == Some(name)
        };
        let mut rows = rows.iter().map(|text| text.to_string_lossy());
        if let (Some(text), Some(editions)) =
            (rows.find(|text| has_name(text)), instance.editions.get())
        {
            lock(editions).add(name.to_owned(), row.to_owned(), text.into_owned());
        }
    }
}

/// Notes the editions in `instances`, which an upload of the row `row` sent.
///
/// # Safety
///
/// As [`save_component_sync`].
unsafe fn note_uploaded_editions(
    backend: *mut ECalMetaBackend,
    row: &str,
    instances: *const GSList,
    saved: *mut *mut gchar,
) {
    // SAFETY: the contract of this function. Each component owns its event.
    unsafe {
        let mut names = BTreeSet::new();
        let mut link = instances;
        while let Some(node) = link.as_ref() {
            let component = node.data.cast::<ECalComponent>();
            if !component.is_null() {
                let event = e_cal_component_get_icalcomponent(component);
                names.extend(x_property(event, X_JMAP_EDITION));
            }
            link = node.next;
        }
        let id = saved.as_ref().and_then(|saved| read_string(*saved));
        let editions = instance(backend).and_then(|one| one.editions.get());
        if let (Some(id), Some(editions)) = (id, editions) {
            lock(editions).uploaded(row, &names, &id);
        }
    }
}

/// The lists that [`save_object`] extends.
struct SavedLists {
    uids: *mut *mut GSList,
    old: *mut *mut GSList,
    new: *mut *mut GSList,
}

/// Lets EDS change the event `text`, or create it if `scope` is `None`.
///
/// On success, `lists.old` and `lists.new` get one entry each. EDS reads them in pairs, and
/// takes NULL for "no old event". Returns false after a failure, with the reason in `error`.
///
/// # Safety
///
/// As the vfuncs `create_objects_sync` and `modify_objects_sync`. `lists` has valid lists.
#[allow(clippy::too_many_arguments)] // The arguments of the EDS vfuncs.
unsafe fn save_object(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    text: *const gchar,
    scope: Option<ECalObjModType>,
    opflags: ECalOperationFlags,
    lists: SavedLists,
    error: *mut *mut GError,
) -> bool {
    // SAFETY: the contract of this function. The lists take each new object one time.
    unsafe {
        let Some(class) = parent_class().map(|class| &class.parent_class) else {
            return false;
        };
        let (Some(create), Some(modify)) = (class.create_objects_sync, class.modify_objects_sync)
        else {
            return false;
        };
        guard("restore_files", (), || {
            missing_files::restore(backend.cast(), text);
        });
        let own = guard("own_copies", None, || {
            OwnCopies::of(backend.cast(), text, scope)
        });
        let text = own.as_ref().map_or(text, |own| own.text.as_ptr());
        let edition = generated_uid();
        let named = (!text.is_null()).then(|| {
            let text = CStr::from_ptr(text).to_string_lossy();
            let (text, _) = edit_base::without_property(&text, ops::EDITION);
            cstring_lossy(&edit_base::with_property(
                &text,
                "VEVENT",
                ops::EDITION,
                &edition,
            ))
        });
        let one = list_of([named.as_ref().map_or(text, |text| text.as_ptr())]);
        let mut uids: *mut GSList = ptr::null_mut();
        let mut old: *mut GSList = ptr::null_mut();
        let mut new: *mut GSList = ptr::null_mut();
        let mut failure: *mut GError = ptr::null_mut();
        if let Some(scope) = scope {
            modify(
                backend,
                cal,
                cancellable,
                one,
                scope,
                opflags,
                &mut old,
                &mut new,
                &mut failure,
            );
            let saved = new.as_ref().map(|link| link.data.cast::<ECalComponent>());
            if let Some(saved) = saved.filter(|saved| !saved.is_null()) {
                let uid = read_string(e_cal_component_get_uid(saved)).unwrap_or_default();
                uids = g_slist_prepend(uids, dup_string(&uid).cast());
            }
        } else {
            create(
                backend,
                cal,
                cancellable,
                one,
                opflags,
                &mut uids,
                &mut new,
                &mut failure,
            );
            if !new.is_null() {
                old = g_slist_prepend(old, ptr::null_mut());
            }
        }
        g_slist_free(one);
        let row = objects_in(uids).last().and_then(|uid| read_string(uid));
        if let Some(own) = own {
            guard("drop_unused", (), || {
                let saved = objects_in(new).map(|one| one.cast_mut().cast::<ECalComponent>());
                let uid = |one| read_string(e_cal_component_get_uid(one));
                let uids: Vec<_> = saved.filter(|one| !one.is_null()).filter_map(uid).collect();
                own.drop_unused(backend.cast(), &uids)
            });
        }
        if let Some(row) = row {
            guard("keep_edition", (), || {
                keep_edition(backend.cast(), &row, &edition, cancellable);
            });
        }
        *lists.uids = g_slist_concat(*lists.uids, uids);
        *lists.old = g_slist_concat(*lists.old, old);
        *lists.new = g_slist_concat(*lists.new, new);
        if failure.is_null() {
            return true;
        }
        g_propagate_error(error, failure);
        false
    }
}

/// Wraps `ECalMetaBackend::get_object_sync`, which finds an occurrence only by the id of its row.
///
/// After a save, Evolution names the occurrence by its time in UTC, but the row has the local
/// time. If the call fails, the open editor shows the series in place of the occurrence.
unsafe extern "C" fn get_object_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    uid: *const gchar,
    rid: *const gchar,
    calobj: *mut *mut gchar,
    error: *mut *mut GError,
) {
    // SAFETY: Valid `ECalBackendSync` instance and parameters per EDS vfunc contract.
    unsafe {
        guard_value("get_object_sync", error, (), || {
            let Some(parent) = parent_class().and_then(|class| class.parent_class.get_object_sync)
            else {
                return;
            };
            let row = guard("row_of", None, || row_of(backend.cast(), uid, rid));
            let rid = row.as_ref().map_or(rid, |row| row.as_ptr());
            parent(backend, cal, cancellable, uid, rid, calobj, error);
        });
    }
}

/// Wraps `ECalMetaBackend::modify_objects_sync` to reconcile if a refresh ran
/// concurrently with the save's unlocked save and load round trips.
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn modify_objects_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    calobjs: *const GSList,
    mod_type: ECalObjModType,
    opflags: ECalOperationFlags,
    old_components: *mut *mut GSList,
    new_components: *mut *mut GSList,
    error: *mut *mut GError,
) {
    // SAFETY: Valid `ECalBackendSync` instance and parameters per EDS vfunc contract.
    unsafe {
        tracing::trace!(
            context = "modify_objects_sync",
            count = g_slist_length(calobjs.cast_mut()),
            "vfunc entered"
        );
        guard_value("modify_objects_sync", error, (), || {
            let _tell = TellAtEnd::new(backend.cast());
            with_reconcile(backend.cast(), new_components, cancellable, || {
                let mut uids = ptr::null_mut();
                for calobj in objects_in(calobjs) {
                    let in_given = guard("text_with_given_zones", None, || {
                        text_with_given_zones(backend.cast(), calobj, cancellable)
                    });
                    let calobj = in_given.as_ref().map_or(calobj, |text| text.as_ptr());
                    let given = calobj;
                    let edit = guard("text_after_upload", None, || {
                        text_after_upload(backend.cast(), calobj, mod_type, cancellable)
                    });
                    let calobj = edit.as_ref().map_or(calobj, |text| text.as_ptr());
                    let Ok(mut target) = target_of(backend.cast(), calobj, cancellable, error)
                    else {
                        break;
                    };
                    let mut change = |target: &Target, error: *mut *mut GError| {
                        let (text, scope) = match target {
                            Target::Named => (calobj, Some(mod_type)),
                            Target::Other(text) => (text.as_ptr(), Some(mod_type)),
                            Target::New(text) => (text.as_ptr(), None),
                        };
                        if scope.is_none() {
                            tracing::debug!("the change of a client is a new event");
                        }
                        let in_zone = guard("text_in_zone_with_number", None, || {
                            scope.and_then(|_| text_in_zone_with_number(backend.cast(), text))
                        });
                        let text = in_zone.as_ref().map_or(text, |text| text.as_ptr());
                        let of_row = guard("text_of_moved_row", None, || {
                            let scope = scope.filter(|scope| *scope == E_CAL_OBJ_MOD_ALL);
                            scope.and_then(|_| text_of_moved_row(backend.cast(), text))
                        });
                        let text = of_row.as_ref().map_or(text, |text| text.as_ptr());
                        let of_version = guard("series_after_moves", None, || {
                            let scope = scope.filter(|scope| *scope == E_CAL_OBJ_MOD_ALL);
                            scope.and_then(|_| series_after_moves(backend.cast(), text))
                        });
                        let given = of_version.as_ref().map_or(given, |text| text.as_ptr());
                        let text = of_version.as_ref().map_or(text, |text| text.as_ptr());
                        let moved = guard("day_after_moves", None, || {
                            let scope = scope?;
                            if scope == E_CAL_OBJ_MOD_THIS {
                                return day_after_moves(backend.cast(), text, false);
                            }
                            if scope != E_CAL_OBJ_MOD_THIS_AND_FUTURE {
                                return None;
                            }
                            let moved = day_after_moves(backend.cast(), text, true)?;
                            let shown = parsed_event(text)?;
                            let rows = open_editor::shown_rows(backend.cast(), shown.as_ptr());
                            later_part_of_today(backend.cast(), &shown, &moved, rows.as_ref())
                        });
                        let text = moved.as_ref().map_or(text, |text| text.as_ptr());
                        let with_end = guard("text_with_shown_end", None, || {
                            scope.filter(|scope| *scope != E_CAL_OBJ_MOD_THIS)?;
                            text_with_shown_end(backend.cast(), text)
                        });
                        let text = with_end.as_ref().map_or(text, |text| text.as_ptr());
                        let of_day = guard("text_in_new_zone", None, || {
                            let is_split = scope == Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
                            let event = parsed_event(text).filter(|_| is_split)?;
                            let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
                            text_in_new_zone(backend.cast(), &row, text)
                        });
                        let opened = text;
                        let text = of_day.as_ref().map_or(text, |text| text.as_ptr());
                        let for_split = scope
                            .and_then(|scope| text_for_split(backend.cast(), text, opened, scope));
                        let text = for_split.as_ref().map_or(text, |text| text.as_ptr());
                        let split = for_split
                            .as_ref()
                            .and_then(|text| Split::start(backend.cast(), text.as_ptr(), mod_type));
                        let for_eds = split.as_ref().and_then(Split::text);
                        let text = for_eds.map_or(text, CStr::as_ptr);
                        let in_zone = guard("text_in_new_zone", None, || {
                            let event = parsed_event(text)?;
                            let row = read_string(i_cal_component_get_uid(event.as_ptr()))?;
                            // A day that moved with its series has its new id already.
                            let is_old = moved.is_none();
                            let in_new_zone = || text_in_new_zone(backend.cast(), &row, text);
                            is_old
                                .then(in_new_zone)
                                .flatten()
                                .or_else(|| text_with_correct_time(backend.cast(), &row, &event))
                                .filter(|_| scope == Some(E_CAL_OBJ_MOD_THIS))
                        });
                        let text = in_zone.as_ref().map_or(text, |text| text.as_ptr());
                        let is_series = guard("is_series", None, || match scope? {
                            E_CAL_OBJ_MOD_THIS => Some(false),
                            E_CAL_OBJ_MOD_ALL => Some(true),
                            E_CAL_OBJ_MOD_THIS_AND_FUTURE => {
                                let cache = e_cal_meta_backend_ref_cache(backend.cast());
                                let cache = Owned::from_raw(cache)?;
                                is_first_occurrence(cache.as_ptr(), &parsed_event(text)?)?
                                    .then_some(true)
                            }
                            _ => None,
                        });
                        // If EDS splits the series, `text_for_split` has these changes.
                        let joined = guard("with_offline_changes", None, || {
                            open_editor::with_offline_changes(
                                backend.cast(),
                                given,
                                text,
                                is_series?,
                                cancellable,
                            )
                        });
                        let text = joined.as_ref().map_or(text, |text| text.as_ptr());
                        let with_days = guard("text_with_local_deletions", None, || {
                            is_series.filter(|is_series| *is_series)?;
                            text_with_local_deletions(backend.cast(), text)
                        });
                        let text = with_days.as_ref().map_or(text, |text| text.as_ptr());
                        let new_rows = guard("NewRows::of", None, || {
                            is_series.filter(|is_series| *is_series)?;
                            NewRows::of(backend.cast(), text)
                        });
                        let is_moved = new_rows.as_ref().is_none_or(|new_rows| {
                            guard_value("store", error, false, || {
                                new_rows.store(backend.cast(), error)
                            })
                        });
                        let at_new_time = new_rows.as_ref().and_then(NewRows::text);
                        let text = at_new_time.map_or(text, CStr::as_ptr);
                        let based = text_with_base(backend.cast(), calobj, text);
                        let text = based.as_ref().map_or(text, |text| text.as_ptr());
                        let before = guard("rows_before", None, || {
                            let events = missing_files::uids_in(text);
                            open_editor::Before::of(backend.cast(), events, cancellable)
                        });
                        let lists = SavedLists {
                            uids: &raw mut uids,
                            old: old_components,
                            new: new_components,
                        };
                        let gone = guard("base_that_is_gone", None, || {
                            is_series.filter(|is_series| *is_series)?;
                            base_that_is_gone(backend.cast(), text, cancellable)
                        });
                        let saved = if let Some(uid) = gone {
                            tracing::debug!(uid, "the cache does not keep the version of the edit");
                            set_raw_gerror(error, ops::to_gerror(&SyncError::OutOfSync(uid)));
                            false
                        } else if !is_moved {
                            false
                        } else {
                            save_object(
                                backend,
                                cal,
                                cancellable,
                                text,
                                scope,
                                opflags,
                                lists,
                                error,
                            )
                        };
                        if let Some(new_rows) = new_rows.filter(|_| is_moved && !saved) {
                            guard("put_back", (), || new_rows.put_back(backend.cast()));
                        }
                        if let Some(split) = split.filter(|_| saved) {
                            guard("finish", (), || {
                                split.finish(backend.cast(), *new_components)
                            });
                        }
                        guard("keep_shown_texts", (), || {
                            if let Some(before) = before {
                                before.keep(backend.cast(), *new_components, cancellable);
                            }
                        });
                        saved
                    };
                    let mut failure = ptr::null_mut();
                    let mut saved = change(&target, &mut failure);
                    // An upload can replace the row after `target_of` saw it. EDS stores the new
                    // row before it removes the old one.
                    if !saved
                        && matches!(target, Target::Named)
                        && is_not_found(failure)
                        && let Ok(other @ Target::Other(_)) =
                            target_of(backend.cast(), calobj, cancellable, ptr::null_mut())
                    {
                        g_clear_error(&mut failure);
                        target = other;
                        saved = change(&target, &mut failure);
                    }
                    if !saved {
                        g_propagate_error(error, failure);
                        break;
                    }
                    let row = objects_in(uids).last().and_then(|uid| read_string(uid));
                    if let Some(row) = row {
                        guard("note_waiting_move", (), || match &target {
                            Target::Named => note_waiting_change(backend.cast(), &row),
                            Target::Other(text) => note_waiting_move(backend.cast(), text, &row),
                            Target::New(_) => {}
                        });
                    }
                }
                g_slist_free_full(uids, Some(g_free));
            });
        })
    }
}

/// Wraps `ECalMetaBackend::remove_objects_sync`, which saves the series when the
/// user deletes one occurrence. A refusal goes to the client, and a refresh that ran
/// at the same time causes a reconcile. For a new event, EDS removes only the row, so
/// this function removes the copy that an upload sent in the meantime. If the upload
/// replaced the row already, this function deletes the new row.
#[allow(clippy::too_many_arguments)] // Matches the EDS vfunc signature.
unsafe extern "C" fn remove_objects_sync(
    backend: *mut ECalBackendSync,
    cal: *mut EDataCal,
    cancellable: *mut GCancellable,
    ids: *const GSList,
    mod_type: ECalObjModType,
    opflags: ECalOperationFlags,
    old_components: *mut *mut GSList,
    new_components: *mut *mut GSList,
    error: *mut *mut GError,
) {
    // SAFETY: Valid `ECalBackendSync` instance and parameters per EDS vfunc contract.
    unsafe {
        guard_value("remove_objects_sync", error, (), || {
            let _tell = TellAtEnd::new(backend.cast());
            let Some(parent) =
                parent_class().and_then(|class| class.parent_class.remove_objects_sync)
            else {
                return;
            };
            let events = objects_in(ids).map(|id| id.cast_mut().cast::<ECalComponentId>());
            let events = events.filter(|id| !id.is_null());
            let events = events.filter_map(|id| read_string(e_cal_component_id_get_uid(id)));
            let changed: BTreeSet<String> = events.collect();
            let mut new_events = new_events_in(backend.cast(), ids);
            let rows = g_slist_copy_deep(ids.cast_mut(), Some(copy_component_id), ptr::null_mut());
            guard("restore_files", (), || {
                let ids = objects_in(rows).map(|id| id.cast_mut().cast::<ECalComponentId>());
                // Only the deletion of an occurrence saves the event.
                let of_occurrence =
                    ids.filter(|id| !id.is_null() && !e_cal_component_id_get_rid(*id).is_null());
                let uids =
                    of_occurrence.filter_map(|id| read_string(e_cal_component_id_get_uid(id)));
                missing_files::restore_rows(backend.cast(), &uids.collect());
            });
            let leaves_none = guard("deletes_all", false, || {
                split::deletes_all(backend.cast(), ids, mod_type)
            });
            let mod_type = if leaves_none {
                E_CAL_OBJ_MOD_ALL
            } else {
                mod_type
            };
            let deletion = guard("start_deletion", None, || {
                Split::start_deletion(backend.cast(), ids, mod_type)
            });
            let rename = |link: *mut GSList, id: &CStr| {
                let old = (*link).data.cast::<ECalComponentId>();
                (*link).data =
                    e_cal_component_id_new(e_cal_component_id_get_uid(old), id.as_ptr()).cast();
                e_cal_component_id_free(old.cast());
            };
            // EDS from 3.57.3 on would delete the event, also if an earlier occurrence stays.
            if let Some(id) = deletion.as_ref().and_then(Split::text) {
                rename(rows, id);
            }
            // EDS finds a row by the text of its time. A different text would delete no row.
            let mut link = rows;
            while mod_type == E_CAL_OBJ_MOD_THIS && !link.is_null() {
                let old = (*link).data.cast::<ECalComponentId>();
                let id = guard("row_of", None, || {
                    let old = ptr::NonNull::new(old)?.as_ptr();
                    let uid = e_cal_component_id_get_uid(old);
                    row_of(backend.cast(), uid, e_cal_component_id_get_rid(old))
                });
                if let Some(id) = id {
                    rename(link, &id);
                }
                link = (*link).next;
            }
            let before = guard("rows_before", None, || {
                open_editor::Before::of(backend.cast(), changed, cancellable)
            });
            let mut replaced = Vec::new();
            let mut is_done = false;
            let saved = with_reconcile(backend.cast(), new_components, cancellable, || {
                let mut link = rows;
                let mut place = 0;
                loop {
                    let (mut old, mut new) = (ptr::null_mut(), ptr::null_mut());
                    let mut failure = ptr::null_mut();
                    parent(
                        backend,
                        cal,
                        cancellable,
                        link,
                        mod_type,
                        opflags,
                        &mut old,
                        &mut new,
                        &mut failure,
                    );
                    // Each deletion adds one entry, and EDS stops at the first failure.
                    let deleted = g_slist_length(new);
                    *old_components = g_slist_concat(*old_components, old);
                    *new_components = g_slist_concat(*new_components, new);
                    if failure.is_null() {
                        is_done = true;
                        return;
                    }
                    place += deleted as usize;
                    link = g_slist_nth(link, deleted);
                    if link.is_null()
                        || replaced.contains(&place)
                        || !name_uploaded_row(backend.cast(), link)
                    {
                        g_propagate_error(error, failure);
                        return;
                    }
                    g_clear_error(&mut failure);
                    replaced.push(place);
                }
            });
            // After a refusal, the calendar still has the occurrences.
            if let Some(deletion) = deletion.filter(|_| is_done) {
                guard("finish_deletion", (), || {
                    deletion.finish_deletion(backend.cast(), *new_components);
                });
            }
            // The deletion of a new row reached the server, or waits for the upload.
            new_events.retain(|event| !replaced.contains(&event.index));
            guard("note_waiting_deletions", (), || {
                note_waiting_deletions(backend.cast(), rows);
            });
            guard("drop_deleted_occurrences", (), || {
                drop_deleted_occurrences(backend.cast(), rows);
            });
            guard("keep_shown_texts", (), || {
                if let Some(before) = before {
                    before.keep(backend.cast(), *new_components, cancellable);
                }
            });
            g_slist_free_full(rows, Some(e_cal_component_id_free));
            remove_uploaded_events(
                backend.cast(),
                &new_events,
                new_components
                    .as_ref()
                    .map_or(ptr::null(), |list| list.cast_const()),
                &saved,
                opflags,
                cancellable,
                error,
            );
        })
    }
}

/// Copies an `ECalComponentId` or NULL.
unsafe extern "C" fn copy_component_id(id: gconstpointer, _data: gpointer) -> gpointer {
    if id.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: the list has only valid ids.
    unsafe { e_cal_component_id_copy(id.cast()).cast() }
}

/// Puts the id of the server into `link`, the name of a new event, if an upload replaced
/// the row of the event. Gives `false` for "no change".
///
/// EDS stores the new row before it removes the old one.
///
/// # Safety
///
/// `meta_backend` must be a live instance, and `link` must own a valid `ECalComponentId` or NULL.
unsafe fn name_uploaded_row(meta_backend: *mut ECalMetaBackend, link: *mut GSList) -> bool {
    // SAFETY: the contract of this function. `link` takes the new id in place of the old one.
    unsafe {
        let old = (*link).data.cast::<ECalComponentId>();
        if old.is_null() {
            return false;
        }
        let row = read_string(e_cal_component_id_get_uid(old)).unwrap_or_default();
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return false;
        };
        if has_row(cache.as_ptr(), &row) {
            return false;
        }
        // As in `remove_uploaded_events`, an event that the server had before stays.
        let Some(copy) = uploaded_event(meta_backend, &row).filter(|copy| !copy.is_older) else {
            return false;
        };
        let id = cstring_lossy(&copy.id);
        if e_cal_cache_contains(
            cache.as_ptr(),
            id.as_ptr(),
            ptr::null(),
            E_CACHE_EXCLUDE_DELETED,
        ) == GFALSE
        {
            return false;
        }
        tracing::debug!(
            row,
            id = copy.id,
            "an upload replaced the row of this deletion"
        );
        (*link).data = e_cal_component_id_new(id.as_ptr(), e_cal_component_id_get_rid(old)).cast();
        e_cal_component_id_free(old.cast());
        true
    }
}

/// Runs `save`, a call of a client that saves events. Then loads each saved event
/// again if a refresh ran at the same time.
///
/// A save reads the event back with no cache lock. A refresh can store a newer copy
/// and its sync tag before EDS stores the copy of the save. No later refresh corrects
/// that older copy.
///
/// The next refresh asks for each saved event, because `/changes` can leave out an
/// event that is new and gone again (RFC 8620 section 5.2).
///
/// This also applies when `save` gives an error, because the events before it are saved.
///
/// # Safety
///
/// `meta_backend` must be a live instance. `new_components` and `cancellable` must be
/// valid or NULL.
unsafe fn with_reconcile(
    meta_backend: *mut ECalMetaBackend,
    new_components: *mut *mut GSList,
    cancellable: *mut GCancellable,
    save: impl FnOnce(),
) -> Vec<String> {
    // SAFETY: by this function's contract.
    unsafe {
        let before = refresh_generation(meta_backend);
        let client_save = ClientSave::start();
        save();
        let saved = client_save.finish();
        if refresh_generation(meta_backend) != before {
            // The refresh can have stored a different event in a row that EDS then removed.
            // Stalwart gives no answer for a `UID` that is no id, so a refresh cannot ask for it.
            let other_events = saved
                .removed_rows
                .iter()
                .filter(|row| can_be_here(meta_backend, row, cancellable));
            let uids: Vec<String> = saved.uids.iter().chain(other_events).cloned().collect();
            reconcile_components(meta_backend, &uids, new_components, cancellable);
        }
        note_retry_uids(meta_backend, &saved.uids, false);
        saved.uids
    }
}

/// An offline event before its deletion.
struct NewEvent {
    /// The place in the list of the deletion.
    index: usize,
    row: String,
    /// The id of an earlier [`uploaded_event`] with the same uid.
    earlier_id: Option<String>,
    /// The uid and the title in the text that a save sent, if there is one.
    sent: Option<(String, String)>,
    /// See [`moved_name`].
    moved: Option<MovedName>,
}

/// The JMAP id, if it is known, and then the uid and the title.
type MovedName = (Option<String>, (String, String));

/// The events in `ids`, a list of `ECalComponentId`, that no save brought to the server
/// before EDS removes their rows. A save can run at this moment.
///
/// # Safety
///
/// `meta_backend` must be a live instance, and `ids` a valid list or NULL.
unsafe fn new_events_in(meta_backend: *mut ECalMetaBackend, ids: *const GSList) -> Vec<NewEvent> {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return Vec::new();
        };
        let mut events: Vec<NewEvent> = Vec::new();
        let links = std::iter::successors(ids.as_ref(), |link| link.next.as_ref());
        for (index, link) in links.enumerate() {
            let id = link.data.cast::<ECalComponentId>();
            if id.is_null() {
                continue;
            }
            let Some(row) = read_string(e_cal_component_id_get_uid(id)) else {
                continue;
            };
            if refused_uploads::pending(cache.as_ptr().cast(), &row) != Some(Pending::Created) {
                continue;
            }
            // A row with no text had no save, so the id is from an earlier event with this uid.
            // A save writes the text before the id, so read them in the other order.
            let earlier_id = uploaded_event(meta_backend, &row).map(|copy| copy.id);
            let extra = component_extra(cache.as_ptr(), &row)
                .map(|extra| extra.to_string_lossy().into_owned());
            let has_update = extra.as_ref().is_some_and(|extra| !ops::has_version(extra));
            let extra = extra.filter(|extra| ops::has_version(extra));
            let here = origin_of_rows(meta_backend).filter(|_| has_update);
            let moved = moved_name(cache.as_ptr(), &row, here.as_deref());
            events.push(NewEvent {
                index,
                row,
                earlier_id: earlier_id.filter(|_| extra.is_none()),
                sent: extra.and_then(|extra| ops::sent_name(&extra)),
                moved,
            });
        }
        events
    }
}

/// The name of the event in the row `row`, if it moved here from another calendar.
///
/// `None` for a copy, which has a generated uid. A new event whose create had no answer also has
/// one. `here` is the server and the account if the row had an update with no answer. Then the
/// server can have such an event in this calendar.
///
/// # Safety
///
/// `cache` must be a live `ECalCache`.
unsafe fn moved_name(cache: *mut ECalCache, row: &str, here: Option<&str>) -> Option<MovedName> {
    let uid = cstring_lossy(row);
    let mut text: *mut gchar = ptr::null_mut();
    // SAFETY: a live cache, a NUL-terminated string and a valid out pointer. The call gives
    // an owned string, and `Owned` frees the parsed event.
    unsafe {
        e_cal_cache_get_component_as_string(
            cache,
            uid.as_ptr(),
            ptr::null(),
            &mut text,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let text = cstring_lossy(&take_string(text)?);
        let event = parsed_event(text.as_ptr())?;
        let title = shown_title(event.as_ptr(), row.to_owned());
        if let Some((_, uid)) = moved_base::sent_for(&text.to_string_lossy(), here.unwrap_or("")) {
            return Some((None, (uid, title)));
        }
        let id = given_uid(&text).filter(|id| !jmap_cal_sync::is_generated_uid(id))?;
        Some((Some(id), (jmap_uid(event.as_ptr())?, title)))
    }
}

/// Removes the server copy of each event in `events` whose row the user deleted while
/// or after a save sent it.
///
/// `new_components` is the answer of EDS. It has NULL for each event that is deleted,
/// and a component for a series that lost an occurrence. It ends before the first
/// failure. `saved` has the server ids of the series that the deletion saved.
///
/// # Safety
///
/// As [`remove_objects_sync`], after the deletion of the rows.
unsafe fn remove_uploaded_events(
    meta_backend: *mut ECalMetaBackend,
    events: &[NewEvent],
    new_components: *const GSList,
    saved: &[String],
    opflags: ECalOperationFlags,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) {
    // SAFETY: the contract of this function. This function owns the reference `cache`.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(meta_backend)) else {
            return;
        };
        for event in events {
            let is_deleted =
                std::iter::successors(new_components.as_ref(), |link| link.next.as_ref())
                    .nth(event.index)
                    .is_some_and(|link| link.data.is_null());
            if !is_deleted || has_row(cache.as_ptr(), &event.row) {
                continue;
            }
            drop(lock_new_event_saves(meta_backend));
            let unanswered = take_unanswered(meta_backend, &event.row);
            let uploaded = uploaded_event(meta_backend, &event.row);
            // The server can have the event, but only the next refresh can find it. The other
            // calendar can have moved it here.
            let sent = unanswered.or_else(|| event.sent.clone());
            let name = sent
                .map(|name| (None, name))
                .or_else(|| event.moved.clone());
            if uploaded.is_none()
                && let Some((id, (uid, title))) = name
            {
                let deleted = DeletedCreate {
                    uid,
                    title,
                    flags: opflags,
                    tries: 0,
                    id,
                    sent: Vec::new(),
                };
                if deleted_creates::note(cache.as_ptr().cast(), deleted) {
                    e_cal_meta_backend_schedule_refresh(meta_backend);
                } else {
                    tracing::warn!("could not note the deletion of a new event");
                }
                continue;
            }
            let Some(id) = uploaded
                .filter(|copy| !copy.is_older)
                .map(|copy| copy.id)
                .filter(|id| event.earlier_id.as_ref() != Some(id) && !saved.contains(id))
            else {
                continue;
            };
            tracing::debug!(
                uid = id.as_str(),
                "the user deleted this event during its upload"
            );
            let uid = cstring_lossy(&id);
            // The caller can have an error already, from an event after this one.
            let mut failure: *mut GError = ptr::null_mut();
            let _client_save = ClientSave::start();
            let removed = e_cal_meta_backend_remove_component_sync(
                meta_backend,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                uid.as_ptr(),
                ptr::null(),
                ptr::null(),
                opflags,
                cancellable,
                &mut failure,
            );
            if removed != GFALSE {
                note_uploaded_event(meta_backend, &event.row, None);
                // The upload stored the server copy if the user deleted the row after it.
                if has_row(cache.as_ptr(), &id) {
                    reconcile_components(meta_backend, &[id], ptr::null_mut(), cancellable);
                }
            } else if error.is_null() || !(*error).is_null() {
                g_clear_error(&mut failure);
            } else {
                *error = failure;
            }
        }
    }
}

/// Puts the server copy of each event in `uids` into the cache, the views and `new_components`.
///
/// Lock order is `e_cache_lock(WRITE)` then `session` read lock, matching
/// `get_changes_sync` and `list_existing_sync`.
///
/// # Safety
///
/// `meta_backend` must be a live instance. `new_components` and `cancellable` must be
/// valid or NULL.
unsafe fn reconcile_components(
    meta_backend: *mut ECalMetaBackend,
    uids: &[String],
    new_components: *mut *mut GSList,
    cancellable: *mut GCancellable,
) {
    if uids.is_empty() {
        return;
    }
    // SAFETY: All EDS/GLib calls operate on valid pointers checked non-NULL before use.
    unsafe {
        let cache = e_cal_meta_backend_ref_cache(meta_backend);
        if cache.is_null() {
            return;
        }

        let mut modified_infos = Vec::new();
        let mut removed_uids = Vec::new();
        let mut retry_uids = Vec::new();
        // The refresh already stored a newer sync tag, so its changes do not name a failed event again.
        let mut failed = false;

        e_cache_lock(cache.cast(), E_CACHE_LOCK_WRITE);
        for uid in uids {
            match load_component_for_reconcile(meta_backend, uid, cancellable) {
                Ok(Some(loaded)) => {
                    if loaded.retry_files {
                        retry_uids.push(loaded.info.uid.clone());
                    }
                    modified_infos.push(loaded.info);
                }
                Ok(None) => removed_uids.push(uid.clone()),
                Err(message) => {
                    tracing::warn!(
                        uid = uid.as_str(),
                        error = message.as_str(),
                        "could not reconcile calendar component after concurrent refresh"
                    );
                    failed = true;
                }
            }
        }

        if !modified_infos.is_empty() || !removed_uids.is_empty() {
            let modified_list = if modified_infos.is_empty() {
                ptr::null_mut()
            } else {
                let list = marshal::info_list(&modified_infos);
                keep_cached_versions(meta_backend, list, cancellable);
                files::store_in_list(meta_backend, list, cancellable);
                list
            };
            let removed_list = if removed_uids.is_empty() {
                ptr::null_mut()
            } else {
                marshal::removed_info_list(&removed_uids)
            };
            let mut reconcile_error: *mut GError = ptr::null_mut();
            if e_cal_meta_backend_process_changes_sync(
                meta_backend,
                ptr::null(),
                modified_list,
                removed_list,
                cancellable,
                &mut reconcile_error,
            ) == GFALSE
            {
                let message = reconcile_error
                    .as_ref()
                    .and_then(|err| read_string(err.message))
                    .unwrap_or_default();
                tracing::warn!(
                    error = message.as_str(),
                    "reconciling calendar changes after concurrent refresh failed"
                );
                failed = true;
            }
            g_clear_error(&mut reconcile_error);
            g_slist_free_full(modified_list, Some(e_cal_meta_backend_info_free));
            g_slist_free_full(removed_list, Some(e_cal_meta_backend_info_free));
        }
        if failed {
            // No sync tag makes the next refresh list the whole calendar.
            // Clear it under the lock, so that a refresh in work cannot store a tag after it.
            e_cal_meta_backend_set_sync_tag(meta_backend, ptr::null());
        } else {
            note_retry_uids(meta_backend, &retry_uids, true);
        }
        e_cache_unlock(cache.cast(), E_CACHE_UNLOCK_COMMIT);

        if !new_components.is_null() && !modified_infos.is_empty() {
            let mut link = *new_components;
            while !link.is_null() {
                let existing = (*link).data.cast::<ECalComponent>();
                if !existing.is_null()
                    && let Some(uid) = read_string(e_cal_component_get_uid(existing))
                    && modified_infos.iter().any(|info| info.uid == uid)
                {
                    let c_uid = cstring_lossy(&uid);
                    let mut fresh: *mut ECalComponent = ptr::null_mut();
                    if e_cal_cache_get_component(
                        cache,
                        c_uid.as_ptr(),
                        ptr::null(),
                        &mut fresh,
                        cancellable,
                        ptr::null_mut(),
                    ) != GFALSE
                        && !fresh.is_null()
                    {
                        (*link).data = fresh.cast();
                        g_object_unref(existing.cast());
                    }
                }
                link = (*link).next;
            }
        }

        g_object_unref(cache.cast());
    }
}

/// Whether the calendar on the server has the event `id`. An error counts as yes.
///
/// # Safety
///
/// `meta_backend` must be a live instance and `cancellable` valid or NULL.
unsafe fn can_be_here(
    meta_backend: *mut ECalMetaBackend,
    id: &str,
    cancellable: *mut GCancellable,
) -> bool {
    let (mut is_here, mut error) = (true, ptr::null_mut());
    // SAFETY: the contract of this function. This function owns `error`.
    unsafe {
        let ask = |sync: &CalSync, error| match sync.has_event(id) {
            Ok(answer) => {
                is_here = answer;
                GTRUE
            }
            Err(failure) => fail_bool(error, &failure, ops::to_gerror),
        };
        with_connection("can_be_here", meta_backend, cancellable, &mut error, ask);
        g_clear_error(&mut error);
    }
    is_here
}

/// Fetches the current server copy of `uid` for post-race reconciliation.
/// Returns `Ok(None)` when the server reports the component was deleted.
///
/// # Safety
///
/// `meta_backend` must be a live instance and `cancellable` valid or NULL.
unsafe fn load_component_for_reconcile(
    meta_backend: *mut ECalMetaBackend,
    uid: &str,
    cancellable: *mut GCancellable,
) -> Result<Option<LoadedComponent>, String> {
    // SAFETY: `cancellable` and `meta_backend` follow the caller contract.
    unsafe {
        let _cancel = observe(cancellable);
        let Some(session) = instance(meta_backend).and_then(JmapCalBackend::session) else {
            return Err("not connected".to_owned());
        };
        let guard = read(session);
        let Some(sync) = guard.as_ref() else {
            return Err("not connected".to_owned());
        };
        match sync.load_component_status(uid, None) {
            Ok(loaded) => Ok(Some(loaded)),
            Err(SyncError::NotFound(_)) => Ok(None),
            Err(SyncError::Client(err)) if err.is_unauthorized() => {
                if refresh_credentials(meta_backend, sync, cancellable) {
                    match sync.load_component_status(uid, None) {
                        Ok(loaded) => Ok(Some(loaded)),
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

/// Returns the cached component at `rid`, or the master instance if unexploded.
///
/// # Safety
///
/// `backend` must point to a valid instance; strings and cancellable must be valid or null.
unsafe fn cached_component(
    backend: *mut ECalMetaBackend,
    uid: *const gchar,
    rid: *const gchar,
    cancellable: *mut GCancellable,
) -> Option<(*mut ECalComponent, bool)> {
    if uid.is_null() {
        return None;
    }
    // SAFETY: `backend` is a valid instance. Returned cache is a new reference or null.
    let cache = unsafe { e_cal_meta_backend_ref_cache(backend) };
    if cache.is_null() {
        return None;
    }
    // SAFETY: `rid` is null or a valid NUL-terminated string.
    let occurrence = !rid.is_null() && unsafe { *rid } != 0;
    let mut component: *mut ECalComponent = ptr::null_mut();
    let lookup = |rid: *const gchar, out: &mut *mut ECalComponent| {
        // SAFETY: Lookups query the valid cache reference with valid strings.
        unsafe {
            e_cal_cache_get_component(cache, uid, rid, out, cancellable, ptr::null_mut()) != GFALSE
        }
    };
    let found = if lookup(rid, &mut component) {
        Some((component, occurrence))
    } else if occurrence && lookup(ptr::null(), &mut component) {
        Some((component, false))
    } else {
        None
    };
    // SAFETY: Drops the referenced cache object.
    unsafe { g_object_unref(cache.cast()) };
    found
}

/// Adds the server versions in the cached extras to the infos of `list`.
///
/// # Safety
///
/// `backend` must point to a valid instance, `list` must be null or a list that
/// `marshal::info_list` made, and `cancellable` must be valid or null.
unsafe fn keep_cached_versions(
    backend: *mut ECalMetaBackend,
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
    backend: *mut ECalMetaBackend,
    cancellable: *mut GCancellable,
    fallback: R,
    f: impl FnOnce(&dyn Fn(*const gchar) -> Option<String>) -> R,
) -> R {
    // SAFETY: `backend` is a valid instance. Returned cache is a new reference or null.
    let cache = unsafe { e_cal_meta_backend_ref_cache(backend) };
    if cache.is_null() {
        return fallback;
    }
    let cached = |uid: *const gchar| {
        let mut extra: *mut gchar = ptr::null_mut();
        // SAFETY: the cache reference and `uid` are valid; the call gives an owned string.
        unsafe {
            if e_cal_cache_get_component_extra(
                cache,
                uid,
                ptr::null(),
                &mut extra,
                cancellable,
                ptr::null_mut(),
            ) == GFALSE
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

/// Whether `failure` is `E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND`.
///
/// # Safety
///
/// `failure` must be a valid error or NULL.
unsafe fn is_not_found(failure: *const GError) -> bool {
    let code = E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND as i32;
    // SAFETY: the contract of this function.
    unsafe { g_error_matches(failure, e_cal_client_error_quark(), code) != GFALSE }
}

/// Sets `E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND` on `error`.
///
/// # Safety
///
/// Follows safety requirements of [`set_raw_gerror`].
unsafe fn fail_not_found(error: *mut *mut GError) {
    // SAFETY: Error code is valid and null message requests default translated text.
    unsafe {
        set_raw_gerror(
            error,
            e_cal_client_error_create(E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, ptr::null()),
        );
    }
}

/// Returns backend properties: capabilities (scheduling, mapping limits and the version) and
/// `cal-email-address` (resolved from `ParticipantIdentity` with source fallback).
unsafe extern "C" fn get_backend_property(
    backend: *mut ECalBackend,
    prop_name: *const gchar,
) -> *mut gchar {
    // SAFETY: `backend` is a valid instance and `prop_name` is null or NUL-terminated.
    unsafe {
        guard("get_backend_property", ptr::null_mut(), || {
            if !prop_name.is_null() && CStr::from_ptr(prop_name) == CAL_EMAIL_ADDRESS_PROPERTY {
                let source = e_backend_get_source(backend.cast());
                let current_scope = if source.is_null() {
                    None
                } else {
                    SourceConfig::from_source(source)
                        .ok()
                        .map(|config| EmailAddressScope::from_config(&config))
                };
                if let Some(inst) = instance(backend.cast()) {
                    if let Some(addr_slot) = inst.cal_email_address()
                        && let Some(scope_slot) = inst.cal_email_scope.get()
                    {
                        let addr = read(addr_slot);
                        let stored_scope = read(scope_slot);
                        if current_scope.is_some()
                            && *stored_scope == current_scope
                            && let Some(address) = addr.as_deref()
                        {
                            return dup_string(address);
                        }
                    }
                    if let Some(ref scope) = current_scope
                        && let Some(cache) =
                            Owned::from_raw(e_cal_meta_backend_ref_cache(backend.cast()))
                        && let Some(path) = {
                            let filename = e_cache_get_filename(cache.as_ptr().cast());
                            if filename.is_null() {
                                None
                            } else {
                                scheduling::cached_email_path(Path::new(OsStr::from_bytes(
                                    CStr::from_ptr(filename).to_bytes(),
                                )))
                            }
                        }
                        && let Some(address) = scheduling::read_cached_email_file(&path, scope)
                    {
                        return dup_string(&address);
                    }
                }
                if !source.is_null() {
                    e_source_authentication_get_type();
                    if let Some(auth) = extension_if_present::<ESourceAuthentication>(
                        source,
                        E_SOURCE_EXTENSION_AUTHENTICATION,
                    ) && let Some(user) = take_string(e_source_authentication_dup_user(auth))
                        && let Some(email) = scheduling::normalize_calendar_email(&user)
                    {
                        return dup_string(&email);
                    }
                }
            }

            let inherited = match parent_class()
                .and_then(|class| class.parent_class.parent_class.impl_get_backend_property)
            {
                Some(chain_up) => chain_up(backend, prop_name),
                None => ptr::null_mut(),
            };
            if prop_name.is_null() || CStr::from_ptr(prop_name) != CAPABILITIES_PROPERTY {
                return inherited;
            }

            let caps = scheduling::capabilities(read_string(inherited).as_deref());
            g_free(inherited.cast());
            dup_string(&caps)
        })
    }
}

// ---------------------------------------------------------------------------
// the shared shape

/// Runs `f` against live connection under panic guard, cancellation, and OAuth retry.
///
/// # Safety
///
/// `meta_backend` must be NULL or an instance of this type. `cancellable` must be NULL or
/// a valid `GCancellable`, and `error` NULL or a valid, NULL `GError **`, as for a vfunc.
unsafe fn with_connection(
    context: &str,
    meta_backend: *mut ECalMetaBackend,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
    mut f: impl FnMut(&CalSync, *mut *mut GError) -> gboolean,
) -> gboolean {
    // SAFETY: the pointers obey the contract of this function, which is the contract of
    // `instance`, `observe`, `guard_bool` and the retry. Each call only borrows them.
    unsafe {
        guard_bool(context, error, || {
            let _cancel = observe(cancellable);
            let Some(session) = instance(meta_backend).and_then(JmapCalBackend::session) else {
                return fail_offline(error);
            };
            // Hold read lock across retries; token refresh updates credentials in place.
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
                e_cal_backend_get_registry(meta_backend.cast())
            });
            done
        })
    }
}

/// JMAP data types subscribed for push notifications.
const PUSHED_TYPES: &[&str] = &["CalendarEvent", "Calendar"];

/// Subscribes to JMAP push notifications if supported by server.
///
/// # Safety
///
/// `meta_backend` must point to a valid GObject-derived instance.
unsafe fn start_push(meta_backend: *mut ECalMetaBackend, sync: &CalSync) -> Option<PushRefresh> {
    // SAFETY: `meta_backend` points to a live GObject instance during vfunc execution.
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

/// Schedules a refresh in response to push notification.
///
/// EDS drops the schedule call while a refresh runs or waits to run. The flag
/// lets [`refresh_completed`] schedule it again.
///
/// # Safety
///
/// `object` must point to a live instance of this backend.
unsafe extern "C" fn schedule_refresh(object: *mut gobject_sys::GObject) {
    // SAFETY: `object` points to a live instance per function contract.
    if let Some(backend) = unsafe { instance(object.cast()) } {
        backend.push_pending.store(true, Ordering::Release);
    }
    // SAFETY: `object` points to a live ECalMetaBackend per function contract.
    unsafe { e_cal_meta_backend_schedule_refresh(object.cast()) };
}

/// Schedules one more refresh when a push arrived after the refresh asked
/// for the changes.
///
/// EDS emits `refresh-completed` after it clears its record of the refresh, so
/// it accepts the schedule call here. The flag is cleared first: a refresh that
/// ends before it asks for changes (offline) gets one more try, not a loop.
///
/// # Safety
///
/// `meta_backend` must point to a live instance of this backend.
unsafe extern "C" fn refresh_completed(
    meta_backend: *mut ECalMetaBackend,
    _user_data: glib_sys::gpointer,
) {
    guard("refresh_completed", (), || {
        // SAFETY: the instance is live. EDS emits the signal in the thread of the refresh.
        let _tell = unsafe { TellAtEnd::new(meta_backend) };
        // SAFETY: GObject emits the signal on a live instance.
        let Some(backend) = (unsafe { instance(meta_backend) }) else {
            return;
        };
        // SAFETY: the instance is live, and EDS holds no lock at this signal.
        if unsafe { missing_files::repair_waiting(meta_backend) } {
            tracing::debug!("an offline change can upload now; refreshing the calendar again");
            // SAFETY: the instance is live for the time of the emission.
            unsafe { e_cal_meta_backend_schedule_refresh(meta_backend) };
        }
        if backend.push_pending.swap(false, Ordering::AcqRel) {
            tracing::debug!("a push arrived during the refresh; refreshing the calendar again");
            // SAFETY: the instance is live for the time of the emission.
            unsafe { e_cal_meta_backend_schedule_refresh(meta_backend) };
        }
    });
}

/// Runs the action of a push on `meta_backend`.
///
/// # Safety
///
/// `meta_backend` must point to a live instance of this backend.
#[cfg(feature = "testing")]
pub unsafe fn push_arrived(meta_backend: *mut ECalMetaBackend) {
    // SAFETY: the contract of this function.
    unsafe { schedule_refresh(meta_backend.cast()) };
}

/// Refreshes OAuth 2.0 access token and updates active connection credentials.
///
/// # Safety
///
/// `meta_backend` must point to a valid instance and `cancellable` be valid or null.
unsafe fn refresh_credentials(
    meta_backend: *mut ECalMetaBackend,
    sync: &CalSync,
    cancellable: *mut GCancellable,
) -> bool {
    // SAFETY: `meta_backend` is a valid EBackend instance.
    let source = unsafe { backend_source(meta_backend.cast()) };
    // SAFETY: `source` is null or a valid ESource pointer.
    if source.is_null() || !unsafe { source_uses_oauth2(source) } {
        return false;
    }

    // SAFETY: `source` is checked non-null and cancellable matches caller contract.
    match unsafe { access_token(source, cancellable) } {
        Ok(token) => {
            tracing::debug!("refreshed the calendar connection's OAuth 2.0 access token");
            sync.client().set_credentials(Credentials::bearer(token));
            if let Some(header) = sync.client().authorization_header()
                // SAFETY: Forwards preconditions from caller.
                && let Some(backend) = unsafe { instance(meta_backend) }
            {
                backend.refresh_push_headers(vec![("Authorization".to_owned(), header)]);
            }
            true
        }
        Err(failure) => {
            // Logged at debug; caller will surface authentication error to EDS.
            tracing::debug!(
                ?failure,
                "could not refresh the calendar connection's OAuth 2.0 access token"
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
unsafe fn refresh_generation(meta_backend: *mut ECalMetaBackend) -> u64 {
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
    meta_backend: *mut ECalMetaBackend,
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
    meta_backend: *mut ECalMetaBackend,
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

/// Converts EDS backend pointer to a Rust reference.
///
/// # Safety
///
/// `meta_backend` must be null or point to a valid instance of this type.
pub(crate) unsafe fn instance<'a>(
    meta_backend: *mut ECalMetaBackend,
) -> Option<&'a JmapCalBackend> {
    // SAFETY: NULL or an instance of this type, by this function's contract.
    unsafe { meta_backend.cast::<JmapCalBackend>().as_ref() }
}

/// Sets `E_CLIENT_ERROR_REPOSITORY_OFFLINE` on `error`.
///
/// # Safety
///
/// Follows safety requirements of [`set_raw_gerror`].
unsafe fn fail_offline(error: *mut *mut GError) -> gboolean {
    let message = cstring_lossy("the JMAP calendar is not connected");
    // SAFETY: Error code is valid and message string is copied.
    unsafe {
        set_raw_gerror(
            error,
            e_client_error_create(E_CLIENT_ERROR_REPOSITORY_OFFLINE, message.as_ptr()),
        );
    }
    GFALSE
}

/// Returns the destination host and port for reachability monitoring.
unsafe extern "C" fn get_destination_address(
    backend: *mut EBackend,
    host: *mut *mut gchar,
    port: *mut guint16,
) -> gboolean {
    guard("get_destination_address", GFALSE, || {
        // SAFETY: EDS passes a valid backend pointer for the duration of the call.
        let source = unsafe { e_backend_get_source(backend) };
        if source.is_null() {
            return GFALSE;
        }

        // SAFETY: `source` is a valid account source pointer.
        let Some((address_host, address_port)) = (unsafe { destination_address(source) }) else {
            return GFALSE;
        };

        tracing::debug!(
            host = address_host.as_str(),
            port = address_port,
            "resolved destination address for calendar backend"
        );

        // SAFETY: `host` and `port` are valid out-parameters written on success path.
        unsafe {
            *host = dup_string(&address_host);
            *port = address_port;
        }
        GTRUE
    })
}
