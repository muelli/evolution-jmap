// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A live backend whose upload of the offline changes the server can refuse.
//!
//! This is not a part of `common`, because it replaces a function of EDS in the whole test binary.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, mpsc};
use std::time::Duration;

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS, E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
    E_SOURCE_EXTENSION_AUTHENTICATION, ECalBackend, ECalBackendSync, ECalMetaBackend,
    ECalObjModType, ECalOperationFlags, EOfflineState, e_backend_get_source, e_backend_set_online,
    e_cache_get_offline_state, e_cal_backend_schedule_custom_operation,
    e_cal_backend_sync_create_objects, e_cal_backend_sync_modify_objects,
    e_cal_backend_sync_remove_objects, e_cal_component_id_free, e_cal_component_id_new,
    e_cal_meta_backend_disconnect_sync, e_cal_meta_backend_schedule_refresh,
    e_source_authentication_set_port, e_source_get_extension, e_util_free_nullable_object_slist,
};
use gio_sys::GCancellable;
use glib_sys::{
    GError, GFALSE, GSList, g_error_free, g_free, g_idle_add, g_slist_free, g_slist_free_full,
    g_slist_length, g_slist_prepend, gboolean, gchar, gpointer,
};
use gobject_sys::g_type_class_ref;
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;

use super::common::live::LiveCalBackend;

/// The error notices of one backend, stored on the backend GObject so a freed
/// address reused by a later test never carries an older test's notices.
static NOTICES: ObjectData<Arc<Mutex<Vec<String>>>> = ObjectData::new(c"test-error-notices");

/// Takes the place of the EDS function, which needs a client on D-Bus.
#[unsafe(no_mangle)]
unsafe extern "C" fn e_cal_backend_notify_error(backend: *mut ECalBackend, message: *const gchar) {
    // SAFETY: the caller gives a NUL-terminated string.
    let message = unsafe { CStr::from_ptr(message) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: `backend` is a live `ECalBackend` GObject; `NOTICES` is set once
    // in `Fixture::start` and freed only when GObject finalizes `backend`.
    if let Some(notices) = unsafe { NOTICES.get(backend.cast()) } {
        notices.lock().unwrap().push(message);
    }
}

/// The server side of a test: it can answer a request in place of the mock server.
pub trait Refuse: Clone + Default + Send + Sync + 'static {
    /// The HTTP status and the body, or `None` to let the mock server answer.
    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)>;

    /// Changes the body of an answer of the mock server.
    fn spoil(&self, _body: &mut Vec<u8>) {}

    /// Whether the connection breaks after the server got `body`.
    fn loses_the_answer(&self, _body: &[u8]) -> bool {
        false
    }
}

struct RefusingTransport<R> {
    inner: UreqTransport,
    refusal: R,
}

impl<R: Refuse> Transport for RefusingTransport<R> {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if let (HttpMethod::Post, Some(body)) = (request.method, request.body)
            && let Some((status, body)) = self.refusal.answer(body)
        {
            return Ok(HttpResponse {
                status,
                content_type: Some("application/json".to_owned()),
                body,
                final_url: request.url.to_owned(),
            });
        }
        let lost = request
            .body
            .is_some_and(|body| self.refusal.loses_the_answer(body));
        let mut response = self.inner.execute(request)?;
        self.refusal.spoil(&mut response.body);
        if lost {
            return Err(TransportError::Failed("connection reset".to_owned()));
        }
        Ok(response)
    }
}

unsafe extern "C" fn send_done(user_data: gpointer) -> gboolean {
    // SAFETY: `user_data` is the boxed sender that `upload_and_refresh` gave.
    let done = unsafe { Box::from_raw(user_data.cast::<mpsc::Sender<()>>()) };
    let _ = done.send(());
    GFALSE
}

unsafe extern "C" fn tell_the_test(
    _backend: *mut ECalBackend,
    user_data: gpointer,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) {
    // Wait for one turn of the default main loop: EDS dispatches this next
    // operation before its completion callback calls `notify_error` for the
    // failed refresh that ran ahead of it.
    // SAFETY: `user_data` moves to `send_done`, which frees it once.
    unsafe { g_idle_add(Some(send_done), user_data) };
}

/// `set_online` changes the port. EDS must not sign in again for that, because its own
/// connection does not use the transport of the test.
unsafe extern "C" fn needs_no_reconnect(_backend: *mut ECalMetaBackend) -> gboolean {
    GFALSE
}

/// Puts [`needs_no_reconnect`] into the class. Call it before the first backend: the threads
/// of a backend read the class with no lock.
fn never_reconnect() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: the reference keeps the class loaded, and no backend exists yet.
        unsafe {
            let class = g_type_class_ref(register_static::<JmapCalBackend>());
            let class = class.cast::<JmapCalBackendClass>();
            (*class).parent_class.requires_reconnect = Some(needs_no_reconnect);
        }
    });
}

pub struct Fixture<R> {
    pub server: Arc<MockServer>,
    pub client: Client,
    pub calendar_id: Id,
    pub backend: LiveCalBackend,
    pub refusal: R,
    pub notices: Arc<Mutex<Vec<String>>>,
    /// Whether each new connection lets the server send the messages of a meeting.
    pub schedules: AtomicBool,
}

impl<R: Refuse> Fixture<R> {
    pub fn start() -> Self {
        Self::of_calendar(
            Arc::new(
                MockServer::builder()
                    .itip_writer(jmap_ical::scheduling_ical)
                    .start(),
            ),
            "Personal",
        )
    }

    /// The backend of a second calendar of the same account.
    pub fn second_calendar(&self) -> Self {
        Self::of_calendar(Arc::clone(&self.server), "Work")
    }

    /// The backend of a third calendar of the same account.
    pub fn third_calendar(&self) -> Self {
        Self::of_calendar(Arc::clone(&self.server), "Club")
    }

    fn of_calendar(server: Arc<MockServer>, name: &str) -> Self {
        let calendar_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_calendar(name, name == "Personal")
        });
        never_reconnect();
        let backend = LiveCalBackend::new(&server, &calendar_id);
        backend.name_calendar(&calendar_id);
        let notices = Arc::new(Mutex::new(Vec::new()));
        // SAFETY: `backend.raw` is a live GObject; `NOTICES` is set once before
        // any refusal is configured and dropped when GObject finalizes `backend.raw`.
        unsafe { NOTICES.set(backend.raw.cast(), Arc::clone(&notices)) };
        let fixture = Self {
            client: Client::connect(server.origin(), Credentials::none()).expect("client connect"),
            server,
            calendar_id,
            backend,
            refusal: R::default(),
            notices,
            schedules: AtomicBool::new(false),
        };
        fixture.connect(false);
        // Drain the initial refresh started by `e_backend_set_online` in
        // `LiveCalBackend::new` so it cannot coalesce with the test's first refresh.
        fixture.upload_and_refresh();
        fixture
    }

    /// Connects the backend. With `schedules`, the server sends the messages of a meeting.
    pub fn connect(&self, schedules: bool) {
        let client = Client::builder()
            .transport(RefusingTransport {
                inner: UreqTransport::default(),
                refusal: self.refusal.clone(),
            })
            .connect(self.server.origin(), Credentials::none())
            .expect("client connect");
        let sync = CalSync::new(client, self.server.account_id(), self.calendar_id.clone())
            .with_server_scheduling(schedules);
        // SAFETY: a live instance of `JmapCalBackend`.
        unsafe { (*self.backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
    }

    pub fn add_event(&self, title: &str) -> Id {
        self.create(&CalendarEvent::simple(
            self.calendar_id.clone(),
            title,
            "2026-12-28T10:00:00",
            "PT1H",
        ))
    }

    pub fn create(&self, event: &CalendarEvent) -> Id {
        self.client
            .event_create(&self.server.account_id(), event)
            .expect("the server made the event")
            .id
            .expect("the server gave an id")
    }

    /// Changes the account to `server`, as the user does it in the account editor.
    pub fn change_server(&self, server: &MockServer, calendar_id: &Id) {
        let client = Client::connect(server.origin(), Credentials::none()).expect("client connect");
        let sync = CalSync::new(client, server.account_id(), calendar_id.clone());
        // SAFETY: a live instance of `JmapCalBackend`.
        unsafe { (*self.backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
    }

    pub fn is_on_the_server(&self, id: &Id) -> bool {
        let answer = self
            .client
            .event_get(&self.server.account_id(), std::slice::from_ref(id))
            .expect("the server answers");
        !answer.list.is_empty()
    }

    /// The components in the cache without `DTSTAMP`, the time when the backend made the text.
    pub fn cached_without_stamps(&self) -> BTreeMap<String, String> {
        let mut components = self.backend.cached_components();
        for ical in components.values_mut() {
            *ical = ical
                .lines()
                .filter(|line| !line.starts_with("DTSTAMP:"))
                .collect::<Vec<_>>()
                .join("\n");
        }
        components
    }

    pub fn offline_state(&self, id: &Id) -> EOfflineState {
        let uid = CString::new(id.as_str()).unwrap();
        // SAFETY: a live cache and a NUL-terminated string.
        unsafe {
            e_cache_get_offline_state(
                self.backend.cache.cast(),
                uid.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        }
    }

    /// Runs the refresh of EDS that first uploads the offline changes, to its end.
    pub fn upload_and_refresh(&self) {
        // SAFETY: a live backend.
        unsafe { e_cal_meta_backend_schedule_refresh(self.backend.raw) };
        self.wait();
    }

    /// Waits for the end of the operations that EDS has in its queue.
    pub fn wait(&self) {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: a live backend. The operation at the end of the queue takes the box one time.
        unsafe {
            e_cal_backend_schedule_custom_operation(
                self.backend.raw.cast(),
                ptr::null_mut(),
                Some(tell_the_test),
                Box::into_raw(Box::new(done_tx)).cast(),
                None,
            );
        }
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("the operations ended");
    }

    pub fn notices(&self) -> Vec<String> {
        self.notices.lock().unwrap().clone()
    }

    /// Runs `modify_objects`, or `create_objects` if `scope` is `None`.
    /// Gives the number of old and new components.
    pub fn save(&self, ical: &str, scope: Option<ECalObjModType>) -> Result<(u32, u32), String> {
        const FLAGS: ECalOperationFlags = E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE;
        let ical = CString::new(ical).unwrap();
        let backend = self.backend.raw.cast::<ECalBackendSync>();
        let none = ptr::null_mut();
        // SAFETY: a live backend, a list of one live string and writable out-parameters.
        // Each object that the call gives is freed one time.
        unsafe {
            let objects = g_slist_prepend(ptr::null_mut(), ical.as_ptr().cast_mut().cast());
            let mut uids: *mut GSList = ptr::null_mut();
            let mut old: *mut GSList = ptr::null_mut();
            let mut new: *mut GSList = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            match scope {
                Some(scope) => e_cal_backend_sync_modify_objects(
                    backend,
                    none,
                    ptr::null_mut(),
                    objects,
                    scope,
                    FLAGS,
                    &mut old,
                    &mut new,
                    &mut error,
                ),
                None => e_cal_backend_sync_create_objects(
                    backend,
                    none,
                    ptr::null_mut(),
                    objects,
                    FLAGS,
                    &mut uids,
                    &mut new,
                    &mut error,
                ),
            }
            let counts = (g_slist_length(old), g_slist_length(new));
            if scope.is_none() {
                assert_eq!(g_slist_length(uids), counts.1, "one uid for each new event");
            }
            g_slist_free_full(uids, Some(g_free));
            e_util_free_nullable_object_slist(old);
            e_util_free_nullable_object_slist(new);
            g_slist_free(objects);
            result(error).map(|()| counts)
        }
    }

    pub fn remove(&self, id: &str) {
        self.remove_one(id, None);
    }

    /// Deletes the occurrence `rid`, or the whole event with `None`.
    pub fn remove_one(&self, id: &str, rid: Option<&str>) {
        let scope = match rid {
            Some(_) => E_CAL_OBJ_MOD_THIS,
            None => E_CAL_OBJ_MOD_ALL,
        };
        self.remove_scope(id, rid, scope);
    }

    /// Deletes the occurrences in `scope`, which starts at `rid`.
    pub fn remove_scope(&self, id: &str, rid: Option<&str>, scope: ECalObjModType) {
        self.try_remove_scope(id, rid, scope).unwrap();
    }

    pub fn try_remove_scope(
        &self,
        id: &str,
        rid: Option<&str>,
        scope: ECalObjModType,
    ) -> Result<(), String> {
        let uid = CString::new(id).unwrap();
        let rid = rid.map(|rid| CString::new(rid).unwrap());
        // SAFETY: as in `save`, with a list of one live id.
        unsafe {
            let rid = rid.as_ref().map_or(ptr::null(), |rid| rid.as_ptr());
            let id = e_cal_component_id_new(uid.as_ptr(), rid);
            let ids = g_slist_prepend(ptr::null_mut(), id.cast());
            let mut old: *mut GSList = ptr::null_mut();
            let mut new: *mut GSList = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            e_cal_backend_sync_remove_objects(
                self.backend.raw.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ids,
                scope,
                E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
                &mut old,
                &mut new,
                &mut error,
            );
            e_util_free_nullable_object_slist(old);
            e_util_free_nullable_object_slist(new);
            g_slist_free(ids);
            e_cal_component_id_free(id.cast());
            result(error)
        }
    }

    pub fn modify_all(&self, ical: &str) -> Result<(u32, u32), String> {
        self.save(ical, Some(E_CAL_OBJ_MOD_ALL))
    }

    /// The uid and the title of each event on the server.
    pub fn titles(&self) -> Vec<(String, String)> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let mut titles: Vec<_> = account
            .calendar_events
            .iter()
            .map(|(_, event)| {
                let text = |value: &Option<String>| value.clone().unwrap_or_default();
                (text(&event.uid), text(&event.title))
            })
            .collect();
        titles.sort();
        titles
    }

    /// The overrides of the event `uid` on the server.
    pub fn overrides(&self, uid: &str) -> BTreeMap<String, serde_json::Value> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let mut events = account.calendar_events.iter();
        let found = events.find(|(_, event)| event.uid.as_deref() == Some(uid));
        let (_, event) = found.expect("the event is on the server");
        event.recurrence_overrides.clone().unwrap_or_default()
    }

    /// Goes online or offline, and waits until the backend knows it.
    pub fn set_online(&self, online: bool) {
        // EDS goes online again at once if it can reach the port of the server.
        let address = self.server.origin();
        let port = address.rsplit(':').next().unwrap();
        let port = if online { port.parse().unwrap() } else { 1 };
        // The refresh that EDS starts by itself reads the port with no lock.
        self.wait();
        // SAFETY: a live backend, which owns its source.
        unsafe {
            let source = e_backend_get_source(self.backend.raw.cast());
            let name = E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr();
            e_source_authentication_set_port(e_source_get_extension(source, name).cast(), port);
            if online {
                // EDS uploads at once, and it signs in itself if there is no connection.
                self.connect(self.schedules.load(Ordering::Relaxed));
            }
            e_backend_set_online(self.backend.raw.cast(), online.into());
            if !online {
                let mut error = ptr::null_mut();
                e_cal_meta_backend_disconnect_sync(self.backend.raw, ptr::null_mut(), &mut error);
                result(error).unwrap();
            }
        }
        self.upload_and_refresh();
    }
}

/// The text of the error in `error`, which this function frees.
pub fn result(error: *mut GError) -> Result<(), String> {
    if error.is_null() {
        return Ok(());
    }
    // SAFETY: the caller gives an owned `GError`.
    unsafe {
        let message = read_string((*error).message).unwrap_or_default();
        g_error_free(error);
        Err(message)
    }
}
