// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A live backend whose upload of the offline changes the server can refuse.
//!
//! This is not a part of `common`, because it replaces a function of EDS in the whole test binary.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use eds_sys::{
    ECalBackend, EOfflineState, e_cache_get_offline_state, e_cal_backend_schedule_custom_operation,
    e_cal_meta_backend_schedule_refresh,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, g_idle_add, gboolean, gchar, gpointer};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::object_data::ObjectData;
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

pub struct Fixture<R> {
    pub server: MockServer,
    pub client: Client,
    pub calendar_id: Id,
    pub backend: LiveCalBackend,
    pub refusal: R,
    pub notices: Arc<Mutex<Vec<String>>>,
}

impl<R: Refuse> Fixture<R> {
    pub fn start() -> Self {
        let server = MockServer::builder().start();
        let calendar_id = server.with_account_mut(server.account_id(), |account| {
            account.seed_calendar("Personal", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar_id);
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
        let (done_tx, done_rx) = mpsc::channel::<()>();
        // SAFETY: a live backend. The operation after the refresh takes the box one time.
        unsafe {
            e_cal_meta_backend_schedule_refresh(self.backend.raw);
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
            .expect("the refresh ended");
    }

    pub fn notices(&self) -> Vec<String> {
        self.notices.lock().unwrap().clone()
    }
}
