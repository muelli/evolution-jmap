// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The requests of a save. EDS loads the event right after the save, and this
//! load uses the server copy that the save read.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use common::live::LiveCalBackend;
use eds_sys::{
    E_CAL_OBJ_MOD_ALL, ECalBackendSync, ICalComponent, e_cal_backend_sync_create_objects,
    e_cal_backend_sync_modify_objects, e_cal_cache_get_component_extra,
    e_cal_meta_backend_load_component_sync, e_util_free_nullable_object_slist,
    i_cal_component_as_ical_string,
};
use glib_sys::{
    GError, GFALSE, GSList, g_free, g_slist_free, g_slist_free_full, g_slist_prepend, gchar,
};
use gobject_sys::g_object_unref;
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::take_string;
use jmap_cal_sync::CalSync;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mock::{HoldPoint, MockServer};
use jmap_proto::Id;
use serde_json::json;

const WAIT: Duration = Duration::from_secs(10);
const ATTACHMENT: &str =
    "ATTACH;ENCODING=BASE64;VALUE=BINARY;FILENAME=a.txt;FMTTYPE=text/plain:SGVsbG8gd29ybGQ=\r\n";

fn lunch(more: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTAMP:20261101T080000Z\r\nDTSTART:20261228T100000Z\r\n\
         DTEND:20261228T110000Z\r\nSUMMARY:Lunch\r\n{more}END:VEVENT\r\n"
    )
}

/// Counts the downloads. The mock server counts only the methods.
struct Counting {
    inner: UreqTransport,
    downloads: Arc<AtomicUsize>,
}

impl Transport for Counting {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        if request.url.contains("/download/") {
            self.downloads.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.execute(request)
    }
}

struct Fixture {
    server: MockServer,
    backend: LiveCalBackend,
    downloads: Arc<AtomicUsize>,
}

/// Panics if the call set an error.
fn check(error: *mut GError) {
    if !error.is_null() {
        // SAFETY: a live error. The process ends the test here, so it is not freed.
        let message = unsafe { CStr::from_ptr((*error).message) };
        panic!("{}", message.to_string_lossy());
    }
}

impl Fixture {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let calendar = server.with_account_mut(server.account_id(), |account| {
            account.seed_calendar("Personal", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar);
        backend.refresh();
        let downloads = Arc::new(AtomicUsize::new(0));
        let client = Client::builder()
            .transport(Counting {
                inner: UreqTransport::default(),
                downloads: Arc::clone(&downloads),
            })
            .connect(server.origin(), Credentials::none())
            .expect("connected");
        let sync = CalSync::new(client, server.account_id(), calendar);
        // SAFETY: a live instance of `JmapCalBackend`.
        unsafe { (*backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };
        Self {
            server,
            backend,
            downloads,
        }
    }

    /// The result of `action`, and the number of requests that it sends.
    fn requests_of<T>(&self, action: impl FnOnce() -> T) -> (T, usize) {
        let before = self.server.api_requests();
        let result = action();
        (result, self.server.api_requests() - before)
    }

    /// Saves `ical` as a client does it: a new event, or a change of a cached one.
    fn save(&self, ical: &str, is_new: bool) {
        let ical = CString::new(ical).unwrap();
        let backend = self.backend.raw.cast::<ECalBackendSync>();
        let mut first: *mut GSList = ptr::null_mut();
        let mut components: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend, a list of one live string and writable out-parameters.
        // This function frees each list that the call gives: strings for a create, else components.
        unsafe {
            let objects = g_slist_prepend(ptr::null_mut(), ical.as_ptr().cast_mut().cast());
            if is_new {
                e_cal_backend_sync_create_objects(
                    backend,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    objects,
                    0,
                    &mut first,
                    &mut components,
                    &mut error,
                );
                g_slist_free_full(first, Some(g_free));
            } else {
                e_cal_backend_sync_modify_objects(
                    backend,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    objects,
                    E_CAL_OBJ_MOD_ALL,
                    0,
                    &mut first,
                    &mut components,
                    &mut error,
                );
                e_util_free_nullable_object_slist(first);
            }
            e_util_free_nullable_object_slist(components);
            g_slist_free(objects);
        }
        check(error);
    }

    /// The uid and the text of the only event in the cache.
    fn cached(&self) -> (String, String) {
        let components = self.backend.cached_components();
        assert_eq!(components.len(), 1);
        let (key, ical) = components.into_iter().next().unwrap();
        (key.trim().to_owned(), ical)
    }

    fn change(&self, uid: &str, patch: serde_json::Value) {
        Client::connect(self.server.origin(), Credentials::none())
            .expect("connected")
            .event_update(&self.server.account_id(), &Id::new(uid), patch)
            .expect("the server changed the event");
    }

    /// Loads the event as EDS does it, with the extra of the cache, and gives its text.
    fn load(&self, uid: &str) -> String {
        let uid = CString::new(uid).unwrap();
        let mut extra: *mut gchar = ptr::null_mut();
        let mut component: *mut ICalComponent = ptr::null_mut();
        let mut new_extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live backend and cache, NUL-terminated strings and writable
        // out-parameters. This function frees what the calls give.
        unsafe {
            e_cal_cache_get_component_extra(
                self.backend.cache,
                uid.as_ptr(),
                ptr::null(),
                &mut extra,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            assert!(!extra.is_null(), "an extra");
            let ok = e_cal_meta_backend_load_component_sync(
                self.backend.raw,
                uid.as_ptr(),
                extra,
                &mut component,
                &mut new_extra,
                ptr::null_mut(),
                &mut error,
            );
            check(error);
            assert_ne!(ok, GFALSE);
            take_string(extra);
            take_string(new_extra);
            let ical = take_string(i_cal_component_as_ical_string(component));
            g_object_unref(component.cast());
            ical.expect("iCalendar text")
        }
    }
}

#[test]
fn a_new_event_is_read_back_one_time() {
    let fixture = Fixture::start();

    let ((), requests) = fixture.requests_of(|| fixture.save(&lunch(""), true));

    // The look for the `UID`, and the write with its read.
    assert_eq!(requests, 2);
    let (_, ical) = fixture.cached();
    assert!(ical.contains("SUMMARY:Lunch"), "{ical}");
    assert!(ical.contains("X-JMAP-BASE:"), "{ical}");
}

#[test]
fn a_changed_event_is_read_back_one_time() {
    let fixture = Fixture::start();
    fixture.save(&lunch(""), true);
    let (uid, ical) = fixture.cached();
    // The server has a change that the cache does not have yet.
    fixture.change(&uid, json!({ "description": "At noon" }));

    let edited = ical.replace("SUMMARY:Lunch", "SUMMARY:Dinner");
    let ((), requests) = fixture.requests_of(|| fixture.save(&edited, false));

    // The read for the patch, and the write with its read.
    assert_eq!(requests, 2);
    let (_, ical) = fixture.cached();
    assert!(ical.contains("SUMMARY:Dinner"), "{ical}");
    assert!(ical.contains("DESCRIPTION:At noon"), "{ical}");

    // The stamp and the extra of the cache fit together, so a second edit has its base.
    fixture.save(&ical.replace("SUMMARY:Dinner", "SUMMARY:Lunch"), false);
    let (_, ical) = fixture.cached();
    assert!(ical.contains("SUMMARY:Lunch"), "{ical}");
}

#[test]
fn a_new_attachment_is_not_downloaded() {
    let fixture = Fixture::start();

    fixture.save(&lunch(ATTACHMENT), true);

    assert_eq!(fixture.downloads.load(Ordering::SeqCst), 0);
    let (_, ical) = fixture.cached();
    let ical = ical.replace("\r\n ", "").replace("\n ", "");
    assert!(ical.contains("ATTACH"), "{ical}");
    assert!(
        ical.contains("file://"),
        "the attachment is not a local file: {ical}"
    );
}

/// The refresh gets the save as a change of the server.
#[test]
fn a_refresh_and_a_save_do_not_download_an_attachment_that_eds_shows() {
    let fixture = Fixture::start();
    fixture.save(&lunch(ATTACHMENT), true);
    let (uid, _) = fixture.cached();
    fixture.backend.refresh();
    assert_eq!(fixture.downloads.load(Ordering::SeqCst), 0);

    fixture.change(&uid, json!({ "title": "Dinner" }));
    fixture.backend.refresh();

    let (_, ical) = fixture.cached();
    let ical = ical.replace("\r\n ", "").replace("\n ", "");
    assert!(ical.contains("SUMMARY:Dinner"), "{ical}");
    assert!(ical.contains("file://"), "{ical}");
    assert_eq!(fixture.downloads.load(Ordering::SeqCst), 0);

    fixture.save(&ical.replace("SUMMARY:Dinner", "SUMMARY:Supper"), false);

    let (_, ical) = fixture.cached();
    let ical = ical.replace("\r\n ", "").replace("\n ", "");
    assert!(ical.contains("SUMMARY:Supper"), "{ical}");
    assert!(ical.contains("file://"), "{ical}");
    assert_eq!(fixture.downloads.load(Ordering::SeqCst), 0);
}

/// Only the load of the save itself uses the answer.
#[test]
fn a_later_load_asks_the_server() {
    let fixture = Fixture::start();
    fixture.save(&lunch(""), true);
    let (uid, _) = fixture.cached();
    fixture.change(&uid, json!({ "title": "Dinner" }));

    let (ical, requests) = fixture.requests_of(|| fixture.load(&uid));

    assert_eq!(requests, 1);
    assert!(ical.contains("SUMMARY:Dinner"), "{ical}");
}

/// A refresh stores a newer sync tag, so an older copy would stay in the cache.
#[test]
fn a_refresh_before_the_load_makes_the_answer_old() {
    let fixture = Fixture::start();
    fixture.save(&lunch(""), true);
    let (uid, ical) = fixture.cached();
    let edited = ical.replace("SUMMARY:Lunch", "SUMMARY:Dinner");
    let set = fixture
        .server
        .hold_next_method_at("CalendarEvent/set", HoldPoint::BeforeResponse);

    let ((), requests) = thread::scope(|scope| {
        let save = scope.spawn(|| fixture.save(&edited, false));
        set.wait_until_held(WAIT);
        fixture.change(&uid, json!({ "description": "At noon" }));
        fixture.backend.refresh();
        fixture.requests_of(|| {
            set.release();
            save.join().expect("the save");
        })
    });

    // The load of the save, and the load of the reconcile.
    assert_eq!(requests, 2);
    let (_, cached) = fixture.cached();
    assert!(cached.contains("DESCRIPTION:At noon"), "{cached}");
}
