// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end `ECalMetaBackend` tests for retrying failed attachment downloads
//! after `load_component_sync` and after a no-change `modify_objects_sync`.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex};

use eds_sys::{
    E_CACHE_IS_ONLINE, E_CAL_OBJ_MOD_ALL, E_CAL_OPERATION_FLAG_NONE, ECalBackend, ECalBackendSync,
    ECalComponent, I_CAL_VCALENDAR_COMPONENT, I_CAL_VEVENT_COMPONENT, ICalComponent,
    e_cal_backend_set_cache_dir, e_cal_cache_put_component, e_cal_component_get_as_string,
    e_cal_component_new_from_icalcomponent, e_cal_meta_backend_dup_sync_tag,
    e_util_free_nullable_object_slist, i_cal_component_as_ical_string,
    i_cal_component_get_first_component, i_cal_component_isa,
};
use glib_sys::{
    GError, GSList, GTRUE, g_error_free, g_filename_from_uri, g_free, g_slist_free,
    g_slist_prepend, gchar,
};
use gobject_sys::{g_object_ref, g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

mod common;
use common::live::{LiveCalBackend, TempDir, assert_no_gerror};

const OLGA: &str = "mailto:olga@example.com";

#[derive(Clone, Copy)]
enum Failure {
    Status(u16),
    Lost,
}

#[derive(Clone, Default)]
struct BlobFault {
    failure: Arc<Mutex<Option<Failure>>>,
    only: Arc<Mutex<Option<String>>>,
}

impl BlobFault {
    fn set(&self, status: Option<u16>) {
        *self.failure.lock().unwrap() = Some(status.map_or(Failure::Lost, Failure::Status));
    }

    fn only(&self, blob: &str) {
        *self.only.lock().unwrap() = Some(blob.to_owned());
    }

    fn clear(&self) {
        *self.failure.lock().unwrap() = None;
    }
}

struct BlobTransport {
    inner: UreqTransport,
    fault: BlobFault,
}

impl Transport for BlobTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let failure = *self.fault.failure.lock().unwrap();
        let only = self.fault.only.lock().unwrap().clone();
        let fails = request.url.contains("/download/")
            && only.is_none_or(|blob| request.url.contains(&blob));
        match failure.filter(|_| fails) {
            None => self.inner.execute(request),
            Some(Failure::Lost) => Err(TransportError::Failed("connection lost".into())),
            Some(Failure::Status(status)) => Ok(HttpResponse {
                status,
                content_type: None,
                body: Vec::new(),
                final_url: request.url.to_string(),
            }),
        }
    }
}

fn blob_client(origin: &str, fault: &BlobFault) -> Client {
    Client::builder()
        .transport(BlobTransport {
            inner: UreqTransport::default(),
            fault: fault.clone(),
        })
        .max_rate_limit_retries(0)
        .connect(origin, Credentials::none())
        .unwrap()
}

struct Harness {
    server: MockServer,
    calendar: Id,
    backend: LiveCalBackend,
    fault: BlobFault,
    _cache_dir: TempDir,
}

impl Harness {
    fn start() -> Self {
        let server = MockServer::builder().start();
        let calendar = server.with_account_mut(server.account_id(), |account| {
            account.seed_participant_identity("Olga", OLGA, true);
            account.seed_calendar("Work", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar);
        let cache_dir = TempDir::new("cal-attach-retry");
        let c_cache_dir = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
        // SAFETY: `backend.raw` is a live `ECalBackend`.
        unsafe {
            e_cal_backend_set_cache_dir(backend.raw.cast::<ECalBackend>(), c_cache_dir.as_ptr());
        }
        let fault = BlobFault::default();
        let harness = Self {
            server,
            calendar,
            backend,
            fault,
            _cache_dir: cache_dir,
        };
        harness.connect();
        harness
    }

    /// Gives the backend a new connection, as after a start.
    fn connect(&self) {
        let sync = CalSync::new(
            blob_client(self.server.origin(), &self.fault),
            self.server.account_id(),
            self.calendar.clone(),
        )
        .with_server_scheduling(true);
        // SAFETY: `self.backend.raw` is a live `JmapCalBackend`.
        unsafe {
            (*self.backend.raw.cast::<JmapCalBackend>()).store_connection(sync);
        }
    }

    fn seed_event_with_file(&self, title: &str, ical_uid: Option<&str>, content: &[u8]) -> Id {
        let blob = self
            .server
            .with_account_mut(self.server.account_id(), |account| {
                account.add_blob("text/plain", content.to_vec())
            });
        let mut event =
            CalendarEvent::simple(self.calendar.clone(), title, "2026-12-10T10:00:00", "PT1H");
        if let Some(uid) = ical_uid {
            event.uid = Some(uid.to_owned());
        }
        event.links = serde_json::from_value(json!({
            "a1": {
                "@type": "Link",
                "rel": "enclosure",
                "blobId": blob.as_str(),
                "title": "numbers.txt",
                "contentType": "text/plain",
                "size": content.len(),
            }
        }))
        .unwrap();
        Client::connect(self.server.origin(), Credentials::none())
            .unwrap()
            .event_create(&self.server.account_id(), &event)
            .unwrap()
            .id
            .unwrap()
    }

    fn sync_tag(&self) -> Option<String> {
        // SAFETY: `backend.raw` is a live `ECalMetaBackend`; returned string is freed below.
        unsafe {
            let raw = e_cal_meta_backend_dup_sync_tag(self.backend.raw);
            let value = read_string(raw);
            g_free(raw.cast());
            value
        }
    }

    /// Calls `load_component_sync` directly and caches the returned component,
    /// mirroring what `ECalMetaBackend` does on a standalone load.
    fn load_and_cache(&self, uid: &str) -> String {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let load_vfunc = class
            .parent_class
            .load_component_sync
            .expect("load_component_sync installed");

        let c_uid = CString::new(uid).unwrap();
        let mut out_comp: *mut ICalComponent = ptr::null_mut();
        let mut out_extra: *mut gchar = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid vfunc arguments; all allocations freed below.
        unsafe {
            let ok = load_vfunc(
                self.backend.raw,
                c_uid.as_ptr(),
                ptr::null(),
                &mut out_comp,
                &mut out_extra,
                ptr::null_mut(),
                &mut error,
            );
            assert_no_gerror(error, "load_component_sync");
            assert_eq!(ok, GTRUE, "load_component_sync returned false");
            assert!(!out_comp.is_null());

            let vevent = if i_cal_component_isa(out_comp) == I_CAL_VCALENDAR_COMPONENT {
                i_cal_component_get_first_component(out_comp, I_CAL_VEVENT_COMPONENT)
            } else {
                g_object_ref(out_comp.cast()).cast::<ICalComponent>()
            };
            assert!(!vevent.is_null());
            let raw_ical = i_cal_component_as_ical_string(vevent);
            let ical = read_string(raw_ical).expect("loaded ical string");
            g_free(raw_ical.cast());

            let ecomp = e_cal_component_new_from_icalcomponent(vevent);
            assert!(!ecomp.is_null());
            let put_ok = e_cal_cache_put_component(
                self.backend.cache,
                ecomp,
                out_extra,
                0,
                E_CACHE_IS_ONLINE,
                ptr::null_mut(),
                &mut error,
            );
            assert_no_gerror(error, "e_cal_cache_put_component");
            assert_eq!(put_ok, GTRUE);

            g_object_unref(ecomp.cast());
            g_object_unref(out_comp.cast());
            g_free(out_extra.cast());
            ical
        }
    }

    #[allow(dead_code)]
    fn modify_object(&self, calobj: &str) -> Result<String, String> {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .parent_class
            .modify_objects_sync
            .expect("modify_objects_sync installed");

        let c_obj = CString::new(calobj).unwrap();
        let mut old_comps: *mut GSList = ptr::null_mut();
        let mut new_comps: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid EDS vfunc arguments; all allocations freed below.
        unsafe {
            let list = g_slist_prepend(ptr::null_mut(), c_obj.as_ptr().cast_mut().cast());
            vfunc(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                list,
                E_CAL_OBJ_MOD_ALL,
                E_CAL_OPERATION_FLAG_NONE,
                &mut old_comps,
                &mut new_comps,
                &mut error,
            );
            g_slist_free(list);
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                e_util_free_nullable_object_slist(old_comps);
                e_util_free_nullable_object_slist(new_comps);
                return Err(message);
            }
            let comp = (*new_comps).data.cast::<ECalComponent>();
            let raw_str = e_cal_component_get_as_string(comp);
            let ical = read_string(raw_str).expect("modified component string");
            g_free(raw_str.cast());
            e_util_free_nullable_object_slist(old_comps);
            e_util_free_nullable_object_slist(new_comps);
            Ok(ical)
        }
    }
}

fn extract_file_uris(ical: &str) -> Vec<String> {
    let unfolded = ical.replace("\r\n ", "").replace("\n ", "");
    unfolded
        .lines()
        .filter(|line| line.starts_with("ATTACH"))
        .filter_map(|line| line.find("file://").map(|at| line[at..].trim().to_owned()))
        .collect()
}

fn local_files(ical: &str) -> Vec<String> {
    let mut files: Vec<_> = extract_file_uris(ical)
        .iter()
        .map(|uri| {
            let uri = CString::new(uri.replace('\\', "")).unwrap();
            // SAFETY: valid C string; returned path is freed after copy.
            let path = unsafe {
                let raw = g_filename_from_uri(uri.as_ptr(), ptr::null_mut(), ptr::null_mut());
                let path = read_string(raw).expect("a file URI");
                g_free(raw.cast());
                path
            };
            std::fs::read_to_string(path).unwrap()
        })
        .collect();
    files.sort();
    files
}

#[test]
fn a_file_that_fails_in_load_component_sync_arrives_on_the_next_refresh() {
    for status in [None, Some(401), Some(429), Some(500), Some(503)] {
        let h = Harness::start();
        let id = h.seed_event_with_file("Budget", None, b"the numbers");
        h.backend.refresh();
        let initial_tag = h.sync_tag().expect("refresh stores a sync tag");

        h.fault.set(status);
        let loaded = h.load_and_cache(id.as_str());
        assert!(
            local_files(&loaded).is_empty(),
            "failed download omits file on load ({status:?})"
        );

        let tag_after_load = h.sync_tag().expect("sync tag still present");
        assert!(
            tag_after_load.contains(id.as_str()),
            "sync tag must record {id} for retry after {status:?}, got {tag_after_load:?}"
        );

        h.fault.clear();
        h.backend.refresh();

        let cached = h.backend.cached_component_ical(id.as_str());
        assert_eq!(
            local_files(&cached),
            ["the numbers"],
            "next refresh must recover the file after {status:?}"
        );
        assert_eq!(
            h.sync_tag().as_deref(),
            Some(initial_tag.as_str()),
            "retry entry clears once the file downloads"
        );
    }
}

#[test]
fn a_file_that_fails_in_load_component_sync_by_ical_uid_records_the_jmap_id() {
    let h = Harness::start();
    let id = h.seed_event_with_file("Invite", Some("invite-ical-uid-99"), b"agenda");
    h.backend.refresh();

    h.fault.set(Some(503));
    let loaded = h.load_and_cache("invite-ical-uid-99");
    assert!(local_files(&loaded).is_empty());

    let tag = h.sync_tag().expect("sync tag present");
    assert!(
        tag.contains(id.as_str()) && !tag.contains("invite-ical-uid-99"),
        "sync tag must record the JMAP id {id}, not the iCalendar UID: {tag:?}"
    );

    h.fault.clear();
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&cached), ["agenda"]);
}

#[test]
fn a_file_that_fails_for_good_in_load_component_sync_is_not_retried() {
    for status in [403, 404, 410] {
        let h = Harness::start();
        let id = h.seed_event_with_file("Budget", None, b"the numbers");
        h.backend.refresh();
        let initial_tag = h.sync_tag().expect("refresh stores a sync tag");

        h.fault.set(Some(status));
        let loaded = h.load_and_cache(id.as_str());
        assert!(local_files(&loaded).is_empty());

        assert_eq!(
            h.sync_tag().as_deref(),
            Some(initial_tag.as_str()),
            "permanent refusal {status} must not add a retry entry"
        );
    }
}

#[test]
fn load_component_sync_without_a_sync_tag_keeps_the_tag_empty() {
    let h = Harness::start();
    let id = h.seed_event_with_file("Budget", None, b"the numbers");
    assert!(
        h.sync_tag().is_none_or(|tag| tag.is_empty()),
        "fresh backend has no sync tag"
    );

    h.fault.set(Some(503));
    let loaded = h.load_and_cache(id.as_str());
    assert!(local_files(&loaded).is_empty());
    assert!(
        h.sync_tag().is_none_or(|tag| tag.is_empty()),
        "empty sync tag must stay empty so the first refresh lists everything"
    );

    h.fault.clear();
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&cached), ["the numbers"]);
}

#[test]
fn a_no_change_save_during_a_failed_download_keeps_the_local_file_and_retries() {
    for status in [None, Some(503)] {
        let h = Harness::start();
        let id = h.seed_event_with_file("Budget", None, b"the numbers");
        h.backend.refresh();
        let initial_tag = h.sync_tag().expect("refresh stores a sync tag");
        let cached = h.backend.cached_component_ical(id.as_str());
        assert_eq!(local_files(&cached), ["the numbers"]);

        // The new connection does not know which content the blob has.
        h.connect();
        h.fault.set(status);
        let modified = h.modify_object(&cached).expect("no-change save succeeds");
        assert_eq!(
            local_files(&modified),
            ["the numbers"],
            "returned component must keep the file during {status:?}"
        );
        assert_eq!(
            local_files(&h.backend.cached_component_ical(id.as_str())),
            ["the numbers"],
            "cached component must keep the file during {status:?}"
        );
        let tag_after_save = h.sync_tag().expect("sync tag present");
        assert!(
            tag_after_save.contains(id.as_str()),
            "sync tag must schedule retry after {status:?}: {tag_after_save:?}"
        );

        h.fault.clear();
        h.backend.refresh();
        assert_eq!(
            h.sync_tag().as_deref(),
            Some(initial_tag.as_str()),
            "retry entry clears once the refresh downloads the file"
        );
        assert_eq!(
            local_files(&h.backend.cached_component_ical(id.as_str())),
            ["the numbers"]
        );
    }
}

#[test]
fn a_no_change_save_with_a_missing_server_file_schedules_a_retry() {
    let h = Harness::start();
    let id = h.seed_event_with_file("Budget", None, b"first");
    let second_blob = h.server.with_account_mut(h.server.account_id(), |account| {
        account.add_blob("text/plain", b"second".to_vec())
    });
    Client::connect(h.server.origin(), Credentials::none())
        .unwrap()
        .event_update(
            &h.server.account_id(),
            &id,
            json!({
                "links/a2": {
                    "@type": "Link",
                    "rel": "enclosure",
                    "blobId": second_blob.as_str(),
                    "title": "second.txt",
                    "contentType": "text/plain",
                    "size": 6,
                }
            }),
        )
        .unwrap();

    // First refresh gets a permanent 404 for `a2`, so `a2` is missing with no retry in sync_tag.
    h.fault.only(second_blob.as_str());
    h.fault.set(Some(404));
    h.backend.refresh();
    let initial_tag = h.sync_tag().expect("sync tag present");
    assert!(!initial_tag.contains(id.as_str()));
    let cached = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&cached), ["first"]);

    // During a no-change save, `a2` now fails transiently with 503.
    h.fault.set(Some(503));
    let modified = h.modify_object(&cached).expect("no-change save succeeds");
    assert_eq!(local_files(&modified), ["first"]);
    let tag_after_save = h.sync_tag().expect("sync tag present");
    assert!(
        tag_after_save.contains(id.as_str()),
        "sync tag must schedule retry for missing file: {tag_after_save:?}"
    );

    // Server recovers; the next refresh fetches `a2` even though server state did not change.
    h.fault.clear();
    h.backend.refresh();
    assert_eq!(
        local_files(&h.backend.cached_component_ical(id.as_str())),
        ["first", "second"]
    );
    assert_eq!(h.sync_tag().as_deref(), Some(initial_tag.as_str()));
}
