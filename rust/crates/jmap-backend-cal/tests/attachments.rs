// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end EDS `ECalMetaBackend` tests for calendar file attachments:
//! add, keep on a later save, remove, upload over `maxSizeUpload`, offline
//! queued save, received invitation with binary `ATTACH`, and direct vfunc
//! inline/store helper invocation.

use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE,
    E_CAL_OPERATION_FLAG_NONE, E_SOURCE_EXTENSION_AUTHENTICATION, EBackend, ECalBackend,
    ECalBackendSync, ECalComponent, ECalObjModType, ICalComponent, e_backend_get_source,
    e_backend_set_online, e_cache_get_filename, e_cal_backend_set_cache_dir,
    e_cal_component_get_as_string, e_cal_component_id_free, e_cal_component_id_new,
    e_cal_component_new_from_string, e_cal_meta_backend_disconnect_sync,
    e_cal_meta_backend_schedule_refresh, e_source_authentication_set_port, e_source_get_extension,
    e_util_free_nullable_object_slist, i_cal_component_as_ical_string,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_error_free, g_filename_from_uri, g_free, g_slist_free,
    g_slist_free_full, g_slist_prepend, gchar,
};
use gobject_sys::{g_object_unref, g_type_class_peek};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

mod common;
use common::live::{LiveCalBackend, TempDir, assert_no_gerror, init_gio_defaults};

const OLGA: &str = "mailto:olga@example.com";

struct Harness {
    server: MockServer,
    calendar: Id,
    backend: LiveCalBackend,
    cache_dir: PathBuf,
}

impl Drop for Harness {
    /// A backend that asks a stopped server makes the saves of the other tests wait.
    fn drop(&mut self) {
        self.go_offline();
    }
}

impl Harness {
    fn start(builder: jmap_mock::MockServerBuilder) -> Self {
        let server = builder.start();
        let calendar = server.with_account_mut(server.account_id(), |account| {
            account.seed_participant_identity("Olga", OLGA, true);
            account.seed_calendar("Work", true)
        });
        let backend = LiveCalBackend::new(&server, &calendar);
        // As in Evolution, the local files are beside the cache. There EDS deletes them.
        // SAFETY: `backend` has a live `ECalBackend` and its cache, which owns its file name.
        let cache_dir = unsafe {
            let cache = read_string(e_cache_get_filename(backend.cache.cast())).unwrap();
            let dir = PathBuf::from(cache).parent().unwrap().to_owned();
            let path = CString::new(dir.to_str().unwrap()).unwrap();
            e_cal_backend_set_cache_dir(backend.raw.cast::<ECalBackend>(), path.as_ptr());
            dir
        };
        Self {
            server,
            calendar,
            backend,
            cache_dir,
        }
    }

    /// Writes a file to the local attachment store, as Evolution does before a save.
    /// EDS 3.64 does not read a `file:` attachment from another folder.
    fn write_local_file(&self, name: &str, contents: &[u8]) -> (PathBuf, String) {
        let path = self.cache_dir.join("local").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).expect("create the attachment store");
        std::fs::write(&path, contents).expect("write local attachment file");
        let uri = format!("file://{}", path.to_str().unwrap());
        (path, uri)
    }

    fn server_events(&self) -> Vec<CalendarEvent> {
        let client = Client::connect(self.server.origin(), Credentials::none()).unwrap();
        let ids = client
            .event_query_every_id(
                &self.server.account_id(),
                jmap_proto::calendars::CalendarEventQueryFilter::in_calendar(self.calendar.clone()),
            )
            .unwrap();
        if ids.is_empty() {
            return Vec::new();
        }
        client
            .event_get(&self.server.account_id(), &ids)
            .unwrap()
            .list
    }

    fn create_object(&self, calobj: &str) -> Result<(String, String), String> {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .parent_class
            .create_objects_sync
            .expect("create_objects_sync installed");

        let c_obj = CString::new(calobj).unwrap();
        let mut uids: *mut GSList = ptr::null_mut();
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
                E_CAL_OPERATION_FLAG_NONE,
                &mut uids,
                &mut new_comps,
                &mut error,
            );
            g_slist_free(list);
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                g_slist_free_full(uids, Some(g_free));
                e_util_free_nullable_object_slist(new_comps);
                return Err(message);
            }
            let uid = read_string((*uids).data.cast::<gchar>()).expect("created uid");
            let comp = (*new_comps).data.cast::<ECalComponent>();
            let raw_str = e_cal_component_get_as_string(comp);
            let ical = read_string(raw_str).expect("created component string");
            g_free(raw_str.cast());
            g_slist_free_full(uids, Some(g_free));
            e_util_free_nullable_object_slist(new_comps);
            Ok((uid, ical))
        }
    }

    fn modify_object(&self, calobj: &str) -> Result<String, String> {
        self.modify(calobj, E_CAL_OBJ_MOD_ALL)
    }

    fn modify(&self, calobj: &str, scope: ECalObjModType) -> Result<String, String> {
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
                scope,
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

    fn go_offline(&self) {
        // SAFETY: a live backend, whose source has an authentication extension. No server
        // listens on port 1, so EDS cannot connect again by itself.
        unsafe {
            let source = e_backend_get_source(self.backend.raw.cast::<EBackend>());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_port(auth.cast(), 1);
            e_backend_set_online(self.backend.raw.cast::<EBackend>(), GFALSE);
            let mut error: *mut GError = ptr::null_mut();
            e_cal_meta_backend_disconnect_sync(self.backend.raw, ptr::null_mut(), &mut error);
            assert_no_gerror(error, "e_cal_meta_backend_disconnect_sync");
        }
    }

    /// Goes online, and waits until the only event on the server is as `done` wants it.
    fn go_online(&self, done: impl Fn(&CalendarEvent) -> bool) {
        let port = self.server.origin().rsplit_once(':').unwrap().1.parse();
        // SAFETY: a live backend, whose source has an authentication extension.
        unsafe {
            let source = e_backend_get_source(self.backend.raw.cast::<EBackend>());
            let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_port(auth.cast(), port.unwrap());
            e_backend_set_online(self.backend.raw.cast::<EBackend>(), GTRUE);
            e_cal_meta_backend_schedule_refresh(self.backend.raw);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.server_events().first().is_some_and(&done) {
            let now = std::time::Instant::now();
            assert!(now < deadline, "{:?}", self.server_events());
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }

    fn receive_objects(&self, calobj: &str) -> Result<(), String> {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class
            .parent_class
            .parent_class
            .receive_objects_sync
            .expect("receive_objects_sync installed");

        let c_obj = CString::new(calobj).unwrap();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid EDS vfunc arguments.
        unsafe {
            vfunc(
                self.backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                c_obj.as_ptr(),
                E_CAL_OPERATION_FLAG_NONE,
                &mut error,
            );
            if !error.is_null() {
                let message = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                return Err(message);
            }
        }
        Ok(())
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

#[test]
fn add_keep_and_remove_file_attachment_through_eds() {
    let h = Harness::start(MockServer::builder());
    let payload = b"%PDF-1.7\nQuarterly budget\x00\xfe\xff".to_vec();
    let (_, file_uri) = h.write_local_file("budget.pdf", &payload);

    let vevent = format!(
        "BEGIN:VEVENT\r\n\
         UID:local-eds-1\r\n\
         DTSTART:20261210T100000Z\r\n\
         DTEND:20261210T110000Z\r\n\
         SUMMARY:Budget meeting\r\n\
         ATTACH:{file_uri}\r\n\
         ATTACH:https://example.com/agenda\r\n\
         END:VEVENT\r\n"
    );

    // 1. Add: EDS inlines the local file, backend uploads blob, reloads & stores locally.
    let (uid, cached_ical) = h.create_object(&vevent).expect("create_objects_sync");
    let server_events = h.server_events();
    assert_eq!(server_events.len(), 1);
    let links = server_events[0].links.as_ref().expect("event has links");
    assert_eq!(
        links.len(),
        2,
        "expected href link + enclosure blob link: {links:?}"
    );
    let blob_link = links
        .values()
        .find(|link| link.get("blobId").is_some())
        .expect("enclosure blob link");
    assert_eq!(blob_link["contentType"], "application/pdf");
    assert_eq!(blob_link["size"], payload.len() as u64);
    assert_eq!(blob_link["title"], "budget.pdf");
    assert_eq!(blob_link["rel"], "enclosure");
    let first_blob_id = blob_link["blobId"].as_str().unwrap().to_owned();

    // Cached component must point to a local file in cache_dir with exact payload bytes.
    let stored_uris = extract_file_uris(&cached_ical);
    assert_eq!(
        stored_uris.len(),
        1,
        "cached component must have stored file URI: {cached_ical}"
    );
    let cached_path = stored_uris[0].strip_prefix("file://").unwrap();
    assert!(
        cached_path.starts_with(h.cache_dir.as_path().to_str().unwrap()),
        "stored attachment should live in cache_dir: {cached_path}"
    );
    assert_eq!(std::fs::read(cached_path).unwrap(), payload);

    // 2. Keep on a later save: edit SUMMARY only, leave cached ATTACH untouched.
    let blobs_before = h
        .server
        .with_account(h.server.account_id(), |a| a.blobs.len());
    let edited = cached_ical.replace("SUMMARY:Budget meeting", "SUMMARY:Budget meeting (updated)");
    let updated_ical = h.modify_object(&edited).expect("modify_objects_sync keep");
    let server_after_keep = h.server_events();
    assert_eq!(
        server_after_keep[0].title.as_deref(),
        Some("Budget meeting (updated)")
    );
    let links_after_keep = server_after_keep[0].links.as_ref().expect("links kept");
    let kept_blob = links_after_keep
        .values()
        .find(|link| link.get("blobId").is_some())
        .expect("blob link preserved");
    assert_eq!(kept_blob["blobId"], first_blob_id);
    assert_eq!(kept_blob["contentType"], "application/pdf");
    assert_eq!(kept_blob["title"], "budget.pdf");
    let blobs_after = h
        .server
        .with_account(h.server.account_id(), |a| a.blobs.len());
    assert_eq!(
        blobs_after, blobs_before,
        "keep save must not re-upload unchanged blob"
    );

    // 3. Remove: drop the file ATTACH line, keep the https:// URL ATTACH line.
    let unfolded = updated_ical.replace("\r\n ", "").replace("\n ", "");
    let without_file_attach: String = unfolded
        .lines()
        .filter(|line| !(line.starts_with("ATTACH") && line.contains("file://")))
        .map(|line| format!("{line}\r\n"))
        .collect();
    let after_remove_ical = h
        .modify_object(&without_file_attach)
        .expect("modify_objects_sync remove");
    assert!(
        extract_file_uris(&after_remove_ical).is_empty(),
        "removed attachment must be gone from cache: {after_remove_ical}"
    );
    let server_after_remove = h.server_events();
    let links_after_remove = server_after_remove[0]
        .links
        .as_ref()
        .expect("href link still present");
    assert_eq!(links_after_remove.len(), 1);
    assert!(
        links_after_remove
            .values()
            .all(|link| link.get("blobId").is_none()),
        "blob link must be removed: {links_after_remove:?}"
    );
    assert!(!uid.is_empty());
}

#[test]
fn upload_over_max_size_upload_fails_with_clear_error_through_eds() {
    let h = Harness::start(MockServer::builder().size_upload(32));
    let payload = vec![b'A'; 128];
    let (_, file_uri) = h.write_local_file("too-big.bin", &payload);

    let vevent = format!(
        "BEGIN:VEVENT\r\n\
         UID:local-oversize\r\n\
         DTSTART:20261210T100000Z\r\n\
         DTEND:20261210T110000Z\r\n\
         SUMMARY:Too big\r\n\
         ATTACH:{file_uri}\r\n\
         END:VEVENT\r\n"
    );

    let err = h
        .create_object(&vevent)
        .expect_err("oversized attachment must fail create_objects_sync");
    assert!(
        err.contains("too-big.bin") && err.contains("128") && err.contains("32"),
        "error message must clearly name file, size, and limit: {err}"
    );
    assert!(
        h.server_events().is_empty(),
        "event must not be created silently without its attachment"
    );
}

#[test]
fn offline_queued_save_uploads_attachment_when_reconnected() {
    let h = Harness::start(MockServer::builder());
    let payload = b"offline meeting notes\n".to_vec();
    let (_, file_uri) = h.write_local_file("offline-notes.txt", &payload);

    // Point the source at a closed port, go offline, and disconnect so EDS
    // cannot auto-reconnect during the offline create.
    // Port 1 is outside the ephemeral range, so no mock server of a test
    // that runs at the same time can take it.
    let closed_port: u16 = 1;
    let real_port: u16 = h
        .server
        .origin()
        .rsplit_once(':')
        .unwrap()
        .1
        .parse()
        .unwrap();
    // SAFETY: `h.backend.raw` is a live `ECalMetaBackend` with an authentication extension.
    unsafe {
        let source = e_backend_get_source(h.backend.raw.cast::<EBackend>());
        let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_port(auth.cast(), closed_port);
        e_backend_set_online(h.backend.raw.cast::<EBackend>(), GFALSE);
        let mut err: *mut GError = ptr::null_mut();
        e_cal_meta_backend_disconnect_sync(h.backend.raw, ptr::null_mut(), &mut err);
        assert_no_gerror(err, "e_cal_meta_backend_disconnect_sync");
    }

    let vevent = format!(
        "BEGIN:VEVENT\r\n\
         UID:local-offline-1\r\n\
         DTSTART:20261210T120000Z\r\n\
         DTEND:20261210T130000Z\r\n\
         SUMMARY:Offline draft\r\n\
         ATTACH:{file_uri}\r\n\
         END:VEVENT\r\n"
    );
    let (_uid, _cached) = h
        .create_object(&vevent)
        .expect("offline create queues locally");
    assert!(
        h.server_events().is_empty(),
        "offline create must not contact server yet"
    );

    // Restore server reachability and go online: ECalMetaBackend's online
    // handler runs `ecmb_upload_local_changes_sync`, inlines the queued local
    // attachment file, and uploads the blob to the server.
    // SAFETY: `h.backend.raw` is a live `ECalMetaBackend` with an authentication extension.
    unsafe {
        let source = e_backend_get_source(h.backend.raw.cast::<EBackend>());
        let auth = e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
        e_source_authentication_set_port(auth.cast(), real_port);
        e_backend_set_online(h.backend.raw.cast::<EBackend>(), GTRUE);
        e_cal_meta_backend_schedule_refresh(h.backend.raw);
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let server_events = loop {
        let events = h.server_events();
        if !events.is_empty() || std::time::Instant::now() >= deadline {
            break events;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert_eq!(
        server_events.len(),
        1,
        "queued offline event must reach server"
    );
    let links = server_events[0]
        .links
        .as_ref()
        .expect("queued attachment uploaded");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["title"], "offline-notes.txt");
    assert_eq!(link["contentType"], "text/plain");
    assert_eq!(link["size"], payload.len() as u64);
    assert_eq!(link["rel"], "enclosure");

    let blob_id = Id::from(link["blobId"].as_str().unwrap());
    let client = Client::connect(h.server.origin(), Credentials::none()).unwrap();
    let downloaded = client
        .download_blob(&h.server.account_id(), &blob_id, "offline-notes.txt", 1024)
        .unwrap();
    assert_eq!(downloaded, payload);
}

#[test]
fn received_invitation_with_binary_attach_stores_blob_and_caches_local_file() {
    let h = Harness::start(MockServer::builder());
    let client = Client::connect(h.server.origin(), Credentials::none()).unwrap();
    let sync = CalSync::new(client, h.server.account_id(), h.calendar.clone())
        .with_server_scheduling(true);
    // SAFETY: `h.backend.raw` is a live `JmapCalBackend`.
    unsafe { (*h.backend.raw.cast::<JmapCalBackend>()).store_connection(sync) };

    let invite = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//Sender//EN\r\n",
        "METHOD:REQUEST\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:invite-bin-1\r\n",
        "DTSTART:20261211T090000Z\r\n",
        "DTEND:20261211T100000Z\r\n",
        "SUMMARY:Design invite\r\n",
        "ORGANIZER;CN=Vera:mailto:vera@example.com\r\n",
        "ATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\n",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=application/pdf;FILENAME=slides.pdf:JVBERi0xLjQK\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    h.receive_objects(invite)
        .expect("receive_objects_sync succeeds");

    let server_events = h.server_events();
    assert_eq!(server_events.len(), 1);
    let links = server_events[0]
        .links
        .as_ref()
        .expect("binary attach uploaded");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["title"], "slides.pdf");
    assert_eq!(link["contentType"], "application/pdf");
    assert_eq!(link["rel"], "enclosure");
    assert_eq!(link["size"], 9);

    let cached = h.backend.cached_components();
    assert_eq!(cached.len(), 1);
    let cached_ical = cached.values().next().unwrap();
    let uris = extract_file_uris(cached_ical);
    assert_eq!(
        uris.len(),
        1,
        "cached invitation must store local attachment file: {cached_ical}"
    );
    let cached_path = uris[0].strip_prefix("file://").unwrap();
    assert_eq!(std::fs::read(cached_path).unwrap(), b"%PDF-1.4\n");
}

/// The link of a file with this title and content.
fn seed_file(h: &Harness, title: &str, data: &[u8]) -> serde_json::Value {
    let blob = h.server.with_account_mut(h.server.account_id(), |a| {
        a.add_blob("application/pdf", data.to_vec())
    });
    json!({
        "@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
        "title": title, "contentType": "application/pdf", "size": data.len(),
    })
}

/// Seeds an event with these links and returns its id.
fn seed_event_with_links(h: &Harness, links: serde_json::Value) -> Id {
    let mut event =
        CalendarEvent::simple(h.calendar.clone(), "Meeting", "2026-12-10T10:00:00", "PT1H");
    event.links = serde_json::from_value(links).unwrap();
    Client::connect(h.server.origin(), Credentials::none())
        .unwrap()
        .event_create(&h.server.account_id(), &event)
        .unwrap()
        .id
        .unwrap()
}

/// Changes the links of an event as a different client.
fn patch_links(h: &Harness, id: &Id, patch: serde_json::Value) {
    Client::connect(h.server.origin(), Credentials::none())
        .unwrap()
        .event_update(&h.server.account_id(), id, patch)
        .unwrap();
}

/// The title and the content of each file of the only event, sorted.
fn server_files(h: &Harness) -> Vec<(String, String)> {
    let client = Client::connect(h.server.origin(), Credentials::none()).unwrap();
    let mut files: Vec<_> = h.server_events()[0]
        .links
        .iter()
        .flatten()
        .map(|(_, link)| {
            let blob = Id::from(link["blobId"].as_str().unwrap());
            let data = client
                .download_blob(&h.server.account_id(), &blob, "x", 1000)
                .unwrap();
            (
                link["title"].as_str().unwrap().to_owned(),
                String::from_utf8(data).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

/// The path of each local file that the component points to.
fn local_paths(ical: &str) -> Vec<String> {
    let path = |uri: &String| {
        let uri = CString::new(uri.replace('\\', "")).unwrap();
        // SAFETY: a valid C string, and the returned path is freed after the copy.
        unsafe {
            let raw = g_filename_from_uri(uri.as_ptr(), ptr::null_mut(), ptr::null_mut());
            let path = read_string(raw).expect("a file URI");
            g_free(raw.cast());
            path
        }
    };
    extract_file_uris(ical).iter().map(path).collect()
}

/// The content of each local file that the component points to, sorted.
fn local_files(ical: &str) -> Vec<String> {
    let paths = local_paths(ical);
    let files = paths
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap());
    let mut files: Vec<_> = files.collect();
    files.sort();
    files
}

fn retitled(ical: &str) -> String {
    let edited = ical.replace("SUMMARY:Meeting", "SUMMARY:Moved");
    assert_ne!(edited, ical);
    edited
}

/// The component without the attachment that points to a file with this content.
fn without_file(ical: &str, content: &str) -> String {
    let unfolded = ical.replace("\r\n ", "").replace("\n ", "");
    unfolded
        .lines()
        .filter(|line| {
            !line.starts_with("ATTACH") || local_files(&format!("{line}\n")) != [content]
        })
        .map(|line| format!("{line}\r\n"))
        .collect()
}

#[test]
fn a_title_edit_keeps_files_whose_names_eds_maps_to_one_file() {
    for titles in [
        &["one.pdf", "two.pdf"][..],
        &["scan.pdf", "scan.pdf"],
        &["scan.pdf", "scan.pdf", "scan.pdf"],
        &["scan.pdf", "scan.pdf", "scan (a1).pdf"],
        &["scan (a1).pdf", "scan.pdf", "scan.pdf"],
        &["a b.pdf", "a_b.pdf"],
        &["a\u{200b}b.pdf", "a\u{2060}b.pdf"],
        &["notes", "notes"],
        &[".profile", ".profile"],
        &["a\"^;:,.pdf", "a\"^;:,.pdf"],
        &["invoice\u{202e}fdp.exe", "invoicefdp.exe"],
    ] {
        a_title_edit_keeps_the_links(titles);
    }
}

/// Seeds an event with a different file for each title, changes its summary in
/// Evolution, and checks each local file and the links on the server.
#[track_caller]
fn a_title_edit_keeps_the_links(titles: &[&str]) {
    let h = Harness::start(MockServer::builder());
    let links: serde_json::Map<_, _> = titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            (
                format!("a{i}"),
                seed_file(&h, title, format!("file {i}").as_bytes()),
            )
        })
        .collect();
    let id = seed_event_with_links(&h, links.into());
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    // Evolution shows the `FILENAME` as it is.
    assert!(!cached.contains('\u{202e}'), "{titles:?}: {cached}");
    let contents: Vec<_> = (0..titles.len()).map(|i| format!("file {i}")).collect();
    assert_eq!(local_files(&cached), contents, "{titles:?}: {cached}");

    let before = h.server_events()[0].links.clone();
    h.modify_object(&retitled(&cached)).unwrap();
    let after = h.server_events().remove(0);
    assert_eq!(after.title.as_deref(), Some("Moved"));
    assert_eq!(after.links, before, "{titles:?}: {cached}");
}

#[test]
fn an_attachment_with_a_long_title_does_not_stop_the_calendar() {
    let h = Harness::start(MockServer::builder());
    let title = format!("{}.pdf", "\u{5831}".repeat(90));
    seed_event_with_links(&h, json!({ "a1": seed_file(&h, &title, b"report") }));
    seed_event_with_links(&h, json!({}));

    assert_eq!(h.backend.refresh_with(ptr::null_mut()), Ok(()));
    assert_eq!(h.backend.cached_components().len(), 2);
}

#[test]
fn a_title_edit_keeps_files_with_long_titles() {
    let long = "\u{5831}".repeat(90);
    let ascii = "x".repeat(255);
    a_title_edit_keeps_the_links(&[&format!("{long}.pdf")]);
    a_title_edit_keeps_the_links(&[&ascii]);
    // Only the part that EDS cannot store makes these names different.
    a_title_edit_keeps_the_links(&[&format!("{long}1.pdf"), &format!("{long}2.pdf")]);
}

#[test]
fn the_user_attaches_two_files_of_one_name_and_removes_one() {
    let h = Harness::start(MockServer::builder());
    let (_, one) = h.write_local_file("x/scan.pdf", b"first");
    let (_, two) = h.write_local_file("y/scan.pdf", b"second");
    let (_, cached) = h
        .create_object(&format!(
            "BEGIN:VEVENT\r\nUID:l1\r\nDTSTART:20261210T100000Z\r\nDTEND:20261210T110000Z\r\n\
             SUMMARY:Meeting\r\nATTACH:{one}\r\nATTACH:{two}\r\nEND:VEVENT\r\n"
        ))
        .unwrap();
    let file = |content: &str| ("scan.pdf".to_owned(), content.to_owned());

    let cached = h.modify_object(&retitled(&cached)).unwrap();
    assert_eq!(server_files(&h), [file("first"), file("second")]);

    let cached = h.modify_object(&without_file(&cached, "first")).unwrap();
    assert_eq!(server_files(&h), [file("second")]);
    assert_eq!(local_files(&cached), ["second"]);
}

#[test]
fn a_file_that_the_user_changes_in_the_cache_keeps_its_title() {
    changing_the_local_file_keeps_its_title("scan.pdf");
    changing_the_local_file_keeps_its_title(&format!("{}.pdf", "\u{5831}".repeat(90)));
}

#[track_caller]
fn changing_the_local_file_keeps_its_title(title: &str) {
    let h = Harness::start(MockServer::builder());
    let id = seed_event_with_links(
        &h,
        json!({ "a1": seed_file(&h, title, b"first"), "a2": seed_file(&h, title, b"second") }),
    );
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    let shown = std::fs::read_dir(h.cache_dir.as_path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| std::fs::read(path).is_ok_and(|data| data == b"first"))
        .unwrap();
    std::fs::write(shown, b"changed").unwrap();

    let cached = h.modify_object(&retitled(&cached)).unwrap();

    let file = |content: &str| (title.to_owned(), content.to_owned());
    assert_eq!(server_files(&h), [file("changed"), file("second")]);
    assert_eq!(local_files(&cached), ["changed", "second"]);
}

#[test]
fn a_different_client_adds_and_removes_files_of_one_name_before_a_title_edit() {
    let h = Harness::start(MockServer::builder());
    let id = seed_event_with_links(
        &h,
        json!({ "a1": seed_file(&h, "scan.pdf", b"first"), "a2": seed_file(&h, "scan.pdf", b"second") }),
    );
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    // The key of the new file sorts first, so each other file changes its position.
    let new = seed_file(&h, "scan.pdf", b"new");
    patch_links(&h, &id, json!({ "links/a0": new, "links/a1": null }));

    let cached = h.modify_object(&retitled(&cached)).unwrap();

    let file = |content: &str| ("scan.pdf".to_owned(), content.to_owned());
    assert_eq!(server_files(&h), [file("new"), file("second")]);
    assert_eq!(local_files(&cached), ["new", "second"]);
}

#[test]
fn direct_save_and_load_vfuncs_inline_and_store_attachments() {
    let h = Harness::start(MockServer::builder());
    let payload = b"direct vfunc bytes".to_vec();
    let (_, file_uri) = h.write_local_file("direct.txt", &payload);

    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: live instance keeps its class referenced.
    let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
    let save_vfunc = class
        .parent_class
        .save_component_sync
        .expect("save_component_sync installed");
    let load_vfunc = class
        .parent_class
        .load_component_sync
        .expect("load_component_sync installed");

    let vevent = format!(
        "BEGIN:VEVENT\r\n\
         UID:direct-1\r\n\
         DTSTART:20261210T100000Z\r\n\
         DTEND:20261210T110000Z\r\n\
         SUMMARY:Direct vfunc\r\n\
         ATTACH:{file_uri}\r\n\
         END:VEVENT\r\n"
    );
    let c_vevent = CString::new(vevent).unwrap();

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: valid ECalMetaBackend vfunc arguments; all allocations freed.
    let saved_uid = unsafe {
        let comp = e_cal_component_new_from_string(c_vevent.as_ptr());
        assert!(!comp.is_null());
        let instances = g_slist_prepend(ptr::null_mut(), comp.cast());
        let ok = save_vfunc(
            h.backend.raw,
            GFALSE,
            eds_sys::E_CONFLICT_RESOLUTION_FAIL,
            instances,
            ptr::null(),
            E_CAL_OPERATION_FLAG_NONE,
            &mut new_uid,
            &mut new_extra,
            ptr::null_mut(),
            &mut error,
        );
        e_util_free_nullable_object_slist(instances);
        assert_no_gerror(error, "save_component_sync");
        assert_eq!(ok, GTRUE);
        let uid = read_string(new_uid).expect("saved uid");
        g_free(new_uid.cast());
        g_free(new_extra.cast());
        uid
    };

    // Call load_component_sync directly: must call e_cal_meta_backend_store_inline_attachments_sync.
    let c_uid = CString::new(saved_uid.as_str()).unwrap();
    let mut out_comp: *mut ICalComponent = ptr::null_mut();
    let mut out_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: valid ECalMetaBackend vfunc arguments; all allocations freed.
    let loaded_ical = unsafe {
        let ok = load_vfunc(
            h.backend.raw,
            c_uid.as_ptr(),
            ptr::null(),
            &mut out_comp,
            &mut out_extra,
            ptr::null_mut(),
            &mut error,
        );
        assert_no_gerror(error, "load_component_sync");
        assert_eq!(ok, GTRUE);
        assert!(!out_comp.is_null());
        let raw_str = i_cal_component_as_ical_string(out_comp);
        let ical = read_string(raw_str).expect("loaded ical");
        g_free(raw_str.cast());
        g_object_unref(out_comp.cast());
        g_free(out_extra.cast());
        ical
    };

    let uris = extract_file_uris(&loaded_ical);
    assert_eq!(
        uris.len(),
        1,
        "direct load_component_sync must store inline attachment to local file: {loaded_ical}"
    );
    let cached_path = uris[0].strip_prefix("file://").unwrap();
    assert_eq!(std::fs::read(cached_path).unwrap(), payload);
}

fn load_stalwart_creds() -> Option<(String, String, String)> {
    let mut url = std::env::var("STALWART_URL").ok();
    let mut user = std::env::var("STALWART_USER").ok();
    let mut password = std::env::var("STALWART_PASSWORD").ok();
    if url.is_none() || user.is_none() || password.is_none() {
        let home = std::env::var("HOME").ok()?;
        let path = PathBuf::from(home).join(".config/evolution-jmap/stalwart-creds");
        let text = std::fs::read_to_string(path).ok()?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let v = v.trim().trim_matches(|c| c == '"' || c == '\'').to_owned();
                match k.trim() {
                    "STALWART_URL" if url.is_none() => url = Some(v),
                    "STALWART_USER" if user.is_none() => user = Some(v),
                    "STALWART_PASSWORD" if password.is_none() => password = Some(v),
                    _ => {}
                }
            }
        }
    }
    Some((url?, user?, password?))
}

struct LiveEdsClient {
    raw: *mut eds_sys::ECalMetaBackend,
    cache: *mut eds_sys::ECalCache,
    cache_dir: TempDir,
    _source: jmap_backend_core::source::OwnedSource,
    _db_dir: TempDir,
}

impl LiveEdsClient {
    fn new(client: Client, account_id: Id, calendar_id: Id, label: &str) -> Self {
        init_gio_defaults();
        let db_dir = TempDir::new(&format!("{label}-db"));
        let cache_dir = TempDir::new(&format!("{label}-cache"));
        let source = jmap_backend_core::source::OwnedSource::new(label);
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: valid GObject construction and EDS cache setup for live test.
        let (raw, cache) = unsafe {
            let raw = gobject_sys::g_object_new(
                gtype,
                c"source".as_ptr(),
                source.as_ptr(),
                c"kind".as_ptr(),
                eds_sys::I_CAL_VEVENT_COMPONENT,
                ptr::null::<std::ffi::c_void>(),
            )
            .cast::<eds_sys::ECalMetaBackend>();
            assert!(!raw.is_null());
            let db_path = CString::new(db_dir.path().join("cache.db").to_str().unwrap()).unwrap();
            let mut err: *mut GError = ptr::null_mut();
            let cache = eds_sys::e_cal_cache_new(db_path.as_ptr(), ptr::null_mut(), &mut err);
            assert_no_gerror(err, "e_cal_cache_new");
            let c_cache_dir = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
            e_cal_backend_set_cache_dir(raw.cast::<ECalBackend>(), c_cache_dir.as_ptr());
            eds_sys::e_cal_meta_backend_set_cache(raw, cache);
            let sync = CalSync::new(client, account_id, calendar_id);
            (*raw.cast::<JmapCalBackend>()).store_connection(sync);
            eds_sys::e_cal_backend_set_writable(raw.cast::<ECalBackend>(), GTRUE);
            eds_sys::e_cal_meta_backend_set_ever_connected(raw, GTRUE);
            eds_sys::e_cal_meta_backend_set_connected_writable(raw, GTRUE);
            // Last: this starts a refresh on another thread.
            e_backend_set_online(raw.cast::<EBackend>(), GTRUE);
            (raw, cache)
        };
        Self {
            raw,
            cache,
            cache_dir,
            _source: source,
            _db_dir: db_dir,
        }
    }

    fn create_object(&self, calobj: &str) -> Result<(String, String), String> {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class.parent_class.parent_class.create_objects_sync.unwrap();
        let c_obj = CString::new(calobj).unwrap();
        let mut uids: *mut GSList = ptr::null_mut();
        let mut new_comps: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid EDS vfunc arguments; allocations freed below.
        unsafe {
            let list = g_slist_prepend(ptr::null_mut(), c_obj.as_ptr().cast_mut().cast());
            vfunc(
                self.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                list,
                E_CAL_OPERATION_FLAG_NONE,
                &mut uids,
                &mut new_comps,
                &mut error,
            );
            g_slist_free(list);
            if !error.is_null() {
                let msg = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                g_slist_free_full(uids, Some(g_free));
                e_util_free_nullable_object_slist(new_comps);
                return Err(msg);
            }
            let uid = read_string((*uids).data.cast::<gchar>()).unwrap();
            let comp = (*new_comps).data.cast::<ECalComponent>();
            let raw_str = e_cal_component_get_as_string(comp);
            let ical = read_string(raw_str).unwrap();
            g_free(raw_str.cast());
            g_slist_free_full(uids, Some(g_free));
            e_util_free_nullable_object_slist(new_comps);
            Ok((uid, ical))
        }
    }

    fn modify_object(&self, calobj: &str) -> Result<String, String> {
        let gtype = register_static::<JmapCalBackend>();
        // SAFETY: live instance keeps its class referenced.
        let class = unsafe { &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>() };
        let vfunc = class.parent_class.parent_class.modify_objects_sync.unwrap();
        let c_obj = CString::new(calobj).unwrap();
        let mut old_comps: *mut GSList = ptr::null_mut();
        let mut new_comps: *mut GSList = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: valid EDS vfunc arguments; allocations freed below.
        unsafe {
            let list = g_slist_prepend(ptr::null_mut(), c_obj.as_ptr().cast_mut().cast());
            vfunc(
                self.raw.cast::<ECalBackendSync>(),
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
                let msg = CStr::from_ptr((*error).message)
                    .to_string_lossy()
                    .into_owned();
                g_error_free(error);
                e_util_free_nullable_object_slist(old_comps);
                e_util_free_nullable_object_slist(new_comps);
                return Err(msg);
            }
            let comp = (*new_comps).data.cast::<ECalComponent>();
            let raw_str = e_cal_component_get_as_string(comp);
            let ical = read_string(raw_str).unwrap();
            g_free(raw_str.cast());
            e_util_free_nullable_object_slist(old_comps);
            e_util_free_nullable_object_slist(new_comps);
            Ok(ical)
        }
    }

    fn load_cached(&self, uid: &str) -> String {
        let c_uid = CString::new(uid).unwrap();
        let mut ical: *mut gchar = ptr::null_mut();
        let mut err: *mut GError = ptr::null_mut();
        // SAFETY: `self.cache` is a live `ECalCache`.
        unsafe {
            let ok = eds_sys::e_cal_cache_get_component_as_string(
                self.cache,
                c_uid.as_ptr(),
                ptr::null(),
                &mut ical,
                ptr::null_mut(),
                &mut err,
            );
            assert_no_gerror(err, "e_cal_cache_get_component_as_string");
            assert_eq!(ok, GTRUE);
            let s = read_string(ical).unwrap();
            g_free(ical.cast());
            s
        }
    }

    fn refresh(&self) {
        let mut err: *mut GError = ptr::null_mut();
        // SAFETY: `self.raw` is a live `ECalMetaBackend`.
        let ok = unsafe {
            eds_sys::e_cal_meta_backend_refresh_sync(self.raw, ptr::null_mut(), &mut err)
        };
        assert_no_gerror(err, "e_cal_meta_backend_refresh_sync");
        assert_eq!(ok, GTRUE);
    }
}

impl Drop for LiveEdsClient {
    fn drop(&mut self) {
        // SAFETY: both GObject references are owned by this struct.
        unsafe {
            g_object_unref(self.raw.cast());
            g_object_unref(self.cache.cast());
        }
    }
}

#[test]
#[ignore = "requires live Stalwart server credentials in env or ~/.config/evolution-jmap/stalwart-creds"]
fn live_stalwart_attach_through_eds_and_read_from_second_client() {
    let Some((url, user, password)) = load_stalwart_creds() else {
        eprintln!("no stalwart-creds available; skipping live test");
        return;
    };
    let connect = || {
        Client::builder()
            .rebase_urls_to_origin(true)
            .connect(&url, Credentials::basic(user.clone(), password.clone()))
            .expect("connect to live Stalwart")
    };
    let admin_client = connect();
    let account_id = admin_client
        .session()
        .primary_account(jmap_proto::session::CAPABILITY_CALENDARS)
        .expect("calendars primary account")
        .clone();
    let calendar_id = admin_client
        .calendars(&account_id)
        .expect("list calendars")
        .into_iter()
        .next()
        .expect("at least one calendar")
        .id
        .expect("calendar id");

    let client1 = LiveEdsClient::new(
        connect(),
        account_id.clone(),
        calendar_id.clone(),
        "live-c1",
    );
    let client2 = LiveEdsClient::new(
        connect(),
        account_id.clone(),
        calendar_id.clone(),
        "live-c2",
    );

    let payload = b"%PDF-1.7\nLive EDS attachment test\x00\xfe\xff\n".to_vec();
    let store = client1.cache_dir.path().join("local");
    std::fs::create_dir_all(&store).unwrap();
    let local_path = store.join("stalwart-live.pdf");
    std::fs::write(&local_path, &payload).unwrap();
    let file_uri = format!("file://{}", local_path.to_str().unwrap());

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let vevent = format!(
        "BEGIN:VEVENT\r\n\
         UID:live-attach-{unique}\r\n\
         DTSTART:20261215T100000Z\r\n\
         DTEND:20261215T110000Z\r\n\
         SUMMARY:Live EDS attachment check\r\n\
         ATTACH:{file_uri}\r\n\
         END:VEVENT\r\n"
    );

    let (created_uid, cached1) = client1.create_object(&vevent).expect("client1 create");

    struct Cleanup<'a> {
        client: &'a Client,
        account_id: &'a Id,
        event_id: Id,
    }
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = self.client.event_destroy(self.account_id, &self.event_id);
        }
    }
    let _cleanup = Cleanup {
        client: &admin_client,
        account_id: &account_id,
        event_id: Id::from(created_uid.as_str()),
    };

    // 1. Check server stored link metadata.
    let stored = admin_client
        .event_get(&account_id, &[Id::from(created_uid.as_str())])
        .unwrap()
        .list
        .into_iter()
        .next()
        .expect("event on Stalwart");
    let links = stored.links.as_ref().expect("links on Stalwart");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["contentType"], "application/pdf");
    assert_eq!(link["size"], payload.len() as u64);
    assert_eq!(link["title"], "stalwart-live.pdf");
    assert_eq!(link["rel"], "enclosure");
    let server_blob_id = link["blobId"].as_str().unwrap().to_owned();

    // 2. Client 1 edits SUMMARY (keep-on-later-save against Stalwart's rewritten blobId).
    let edited1 = cached1.replace(
        "SUMMARY:Live EDS attachment check",
        "SUMMARY:Live EDS attachment check (edited)",
    );
    let updated1 = client1.modify_object(&edited1).expect("client1 keep edit");
    let stored_after_keep = admin_client
        .event_get(&account_id, &[Id::from(created_uid.as_str())])
        .unwrap()
        .list
        .into_iter()
        .next()
        .unwrap();
    assert_eq!(
        stored_after_keep.title.as_deref(),
        Some("Live EDS attachment check (edited)")
    );
    let kept_link = stored_after_keep
        .links
        .as_ref()
        .expect("link kept on Stalwart")
        .values()
        .next()
        .unwrap();
    assert_eq!(kept_link["blobId"], server_blob_id);

    // 3. Second EDS client refreshes and reads the file back from Stalwart.
    client2.refresh();
    let cached2 = client2.load_cached(&created_uid);
    let uris2 = extract_file_uris(&cached2);
    assert_eq!(
        uris2.len(),
        1,
        "second EDS client must store downloaded attachment locally: {cached2}"
    );
    let path2 = uris2[0].strip_prefix("file://").unwrap();
    assert!(
        path2.starts_with(client2.cache_dir.path().to_str().unwrap()),
        "second client attachment must live in client2 cache_dir: {path2}"
    );
    assert_eq!(
        std::fs::read(path2).unwrap(),
        payload,
        "second client attachment bytes must match original verbatim"
    );

    // 4. Client 1 removes the attachment and verifies removal on Stalwart.
    let unfolded = updated1.replace("\r\n ", "").replace("\n ", "");
    let without_attach: String = unfolded
        .lines()
        .filter(|line| !(line.starts_with("ATTACH") && line.contains("file://")))
        .map(|line| format!("{line}\r\n"))
        .collect();
    client1
        .modify_object(&without_attach)
        .expect("client1 remove attachment");
    let stored_after_remove = admin_client
        .event_get(&account_id, &[Id::from(created_uid.as_str())])
        .unwrap()
        .list
        .into_iter()
        .next()
        .unwrap();
    assert!(
        stored_after_remove
            .links
            .as_ref()
            .is_none_or(|m| m.is_empty()),
        "links must be cleared on Stalwart after removal: {:?}",
        stored_after_remove.links
    );
}

#[test]
fn the_kept_duplicate_of_a_removed_file_keeps_the_new_content_of_another_client() {
    let h = Harness::start(MockServer::builder());
    let id = seed_event_with_links(
        &h,
        json!({
            "a1": seed_file(&h, "scan.pdf", b"first"),
            "a2": seed_file(&h, "scan.pdf", b"first")
        }),
    );
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&cached), ["first", "first"]);
    let new = seed_file(&h, "scan.pdf", b"second");
    patch_links(&h, &id, json!({"links/a1": new}));

    let edited: String = cached
        .replace("\r\n ", "")
        .replace("\n ", "")
        .lines()
        .filter(|line| !line.starts_with("ATTACH") || !line.contains("(a2)"))
        .map(|line| format!("{line}\r\n"))
        .collect();
    assert_eq!(local_files(&edited), ["first"], "{cached}");
    h.modify_object(&edited).unwrap();

    let links = h.server_events().remove(0).links.unwrap_or_default();
    assert_eq!(links.get("a1"), Some(&new), "{links:?}");
    assert!(!links.contains_key("a2"), "{links:?}");
}

#[test]
fn a_changed_cache_file_with_the_content_of_a_removed_file_is_not_that_file() {
    let h = Harness::start(MockServer::builder());
    let id = seed_event_with_links(
        &h,
        json!({
            "a1": seed_file(&h, "scan.pdf", b"first"),
            "a2": seed_file(&h, "scan.pdf", b"second")
        }),
    );
    h.backend.refresh();
    let cached = h.backend.cached_component_ical(id.as_str());
    let edited = without_file(&cached, "second");
    assert_eq!(local_files(&edited), ["first"]);
    let shown = std::fs::read_dir(h.cache_dir.as_path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| std::fs::read(path).is_ok_and(|data| data == b"first"))
        .unwrap();
    std::fs::write(shown, b"second").unwrap();
    assert_eq!(local_files(&edited), ["second"]);
    patch_links(&h, &id, json!({ "links/a2": null }));

    let cached = h.modify_object(&retitled(&edited)).unwrap();

    let file = |content: &str| ("scan.pdf".to_owned(), content.to_owned());
    assert_eq!(server_files(&h), [file("second")]);
    assert_eq!(local_files(&cached), ["second"]);
}

const DAY: &str = "2026-12-11T10:00:00";
const RID: &str = "20261211T100000Z";

/// A daily series with the file `agenda.pdf`, and its id.
fn seed_series(h: &Harness) -> Id {
    let agenda = seed_file(h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(h, json!({ "a1": agenda }));
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    patch_links(h, &id, json!({ "recurrenceRule": rule }));
    id
}

/// Removes the occurrence on [`DAY`], as the user does in Evolution.
fn delete_occurrence(h: &Harness, id: &Id) {
    delete(h, id, Some(RID));
}

/// Removes the occurrence `rid` of the event `id`, or the whole event.
fn delete(h: &Harness, id: &Id, rid: Option<&str>) {
    let gtype = register_static::<JmapCalBackend>();
    let uid = CString::new(id.as_str()).unwrap();
    let scope = rid.map_or(E_CAL_OBJ_MOD_ALL, |_| E_CAL_OBJ_MOD_THIS);
    let rid = rid.map(|rid| CString::new(rid).unwrap());
    let rid = rid.as_ref().map_or(ptr::null(), |rid| rid.as_ptr());
    let (mut old, mut new, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: the backend is live and keeps its class. The out-parameters are writable, and
    // the lists and the id are freed one time.
    unsafe {
        let class = &*g_type_class_peek(gtype).cast::<JmapCalBackendClass>();
        let component_id = e_cal_component_id_new(uid.as_ptr(), rid);
        let ids = g_slist_prepend(ptr::null_mut(), component_id.cast());
        let sync_class = &class.parent_class.parent_class;
        sync_class.remove_objects_sync.unwrap()(
            h.backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            ids,
            scope,
            E_CAL_OPERATION_FLAG_NONE,
            &mut old,
            &mut new,
            &mut error,
        );
        e_util_free_nullable_object_slist(old);
        e_util_free_nullable_object_slist(new);
        g_slist_free(ids);
        e_cal_component_id_free(component_id.cast());
    }
    assert_no_gerror(error, "remove_objects");
}

#[track_caller]
fn assert_series_keeps_its_file(h: &Harness, id: &Id) {
    let series = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&series), ["agenda"]);
    h.modify_object(&retitled(&series)).unwrap();
    assert_eq!(h.server_events()[0].title.as_deref(), Some("Moved"));
    assert_eq!(
        server_files(h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

#[test]
fn the_series_keeps_its_file_when_another_client_resets_an_occurrence() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    let minutes = seed_file(&h, "minutes.pdf", b"minutes");
    let change = json!({ "title": "Longer", "links/b1": minutes });
    patch_links(&h, &id, json!({ "recurrenceOverrides": { DAY: change } }));
    h.backend.refresh();
    let shown = h.backend.cached_components();
    assert_eq!(
        local_files(&shown[&format!("{id} {RID}")]),
        ["agenda", "minutes"]
    );

    patch_links(&h, &id, json!({ "recurrenceOverrides": null }));
    h.backend.refresh();

    assert_eq!(h.backend.cached_components().len(), 1);
    assert_series_keeps_its_file(&h, &id);
}

#[test]
fn the_series_keeps_its_file_when_the_user_deletes_a_changed_occurrence() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    let minutes = seed_file(&h, "minutes.pdf", b"minutes");
    let change = json!({ "title": "Longer", "links/b1": minutes });
    patch_links(&h, &id, json!({ "recurrenceOverrides": { DAY: change } }));
    h.backend.refresh();

    delete_occurrence(&h, &id);

    assert_eq!(h.backend.cached_components().len(), 1);
    assert_series_keeps_its_file(&h, &id);
}

/// The text of the occurrence on [`DAY`] with a new title, as Evolution makes it from `series`.
fn retitled_occurrence(series: &str) -> String {
    let unfolded = series.replace("\r\n ", "").replace("\n ", "");
    let lines = unfolded.lines().filter(|line| {
        let of_series = ["RRULE", "DTSTART", "SUMMARY"];
        !of_series.iter().any(|name| line.starts_with(name))
    });
    let text: String = lines.map(|line| format!("{line}\r\n")).collect();
    let own = format!("SUMMARY:Longer\r\nRECURRENCE-ID:{RID}\r\nDTSTART:{RID}\r\nEND:VEVENT");
    text.replace("END:VEVENT", &own)
}

#[test]
fn an_occurrence_that_the_user_changes_and_deletes_offline_does_not_stop_the_upload() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());
    h.modify(&retitled_occurrence(&series), E_CAL_OBJ_MOD_THIS)
        .unwrap();
    assert_eq!(h.backend.cached_components().len(), 2);

    delete_occurrence(&h, &id);

    let series = h.backend.cached_component_ical(id.as_str());
    assert_eq!(local_files(&series), ["agenda"]);
    h.go_online(|event| event.recurrence_overrides.is_some());
    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY], json!({ "excluded": true }));
    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

/// The files that EDS and the backend keep beside the cache, but for the database.
fn files_beside_the_cache(h: &Harness) -> Vec<String> {
    let names = std::fs::read_dir(&h.cache_dir).unwrap();
    let mut names: Vec<String> = names
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".pdf"))
        .collect();
    names.sort();
    names
}

#[test]
fn an_online_change_of_an_occurrence_leaves_no_extra_local_file() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    let series = h.backend.cached_component_ical(id.as_str());

    h.modify(&retitled_occurrence(&series), E_CAL_OBJ_MOD_THIS)
        .unwrap();

    assert_eq!(h.backend.cached_components().len(), 2);
    assert_eq!(
        files_beside_the_cache(&h),
        [format!("{id}-jmap-agenda.pdf")]
    );
    assert_series_keeps_its_file(&h, &id);
}

#[test]
fn an_occurrence_changed_offline_two_times_has_one_own_copy_and_uploads() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());
    let longer = retitled_occurrence(&series);
    h.modify(&longer, E_CAL_OBJ_MOD_THIS).unwrap();
    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    let again = row.replace("SUMMARY:Longer", "SUMMARY:Longest");
    h.modify(&again, E_CAL_OBJ_MOD_THIS).unwrap();

    let own = format!("{id}-{RID}-agenda.pdf");
    assert_eq!(
        files_beside_the_cache(&h),
        [own, format!("{id}-jmap-agenda.pdf")]
    );

    h.go_online(|event| event.recurrence_overrides.is_some());
    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY], json!({ "title": "Longest" }));
    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

#[test]
fn an_occurrence_of_a_new_offline_series_shares_the_file_of_the_series_on_the_server() {
    let h = Harness::start(MockServer::builder());
    h.go_offline();
    // Evolution stores a new file below this name, and gives no `FILENAME`.
    let path = h.cache_dir.join("local-1-agenda.pdf");
    std::fs::write(&path, "agenda").unwrap();
    let series = format!(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTART:20261210T100000Z\r\nDURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=6\r\nSUMMARY:Meeting\r\nATTACH:file://{}\r\nEND:VEVENT\r\n",
        path.to_str().unwrap()
    );
    let (uid, series) = h.create_object(&series).unwrap();
    assert_eq!(uid, "local-1");
    h.modify(&retitled_occurrence(&series), E_CAL_OBJ_MOD_THIS)
        .unwrap();
    assert_eq!(files_beside_the_cache(&h).len(), 2);

    h.go_online(|_| true);

    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY], json!({ "title": "Longer" }));
}

#[test]
fn the_two_parts_of_a_series_that_the_user_splits_offline_share_no_local_file() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());

    // For this scope, Evolution keeps the rule in the text of the occurrence.
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nEND:VEVENT";
    let later = retitled_occurrence(&series).replace("END:VEVENT", rule);
    h.modify(&later, E_CAL_OBJ_MOD_THIS_AND_FUTURE).unwrap();

    let rows = h.backend.cached_components();
    assert_eq!(rows.len(), 2);
    let paths: Vec<_> = rows
        .values()
        .flat_map(|row| extract_file_uris(row))
        .collect();
    assert_ne!(paths[0], paths[1]);
    for row in rows.values() {
        assert_eq!(local_files(row), ["agenda"]);
    }
}

/// The text of a copy of the event `id`: Evolution gives it a new `UID` and changes nothing else.
fn copy_of(original: &str, id: &Id) -> String {
    let uid = "UID:0123456789abcdef0123456789abcdef01234567";
    let copy = original.replace(&format!("UID:{id}"), uid);
    assert_ne!(copy, original);
    copy
}

#[test]
fn an_offline_copy_keeps_its_file_when_the_user_deletes_the_original() {
    let h = Harness::start(MockServer::builder());
    let agenda = seed_file(&h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    h.go_offline();
    let original = h.backend.cached_component_ical(id.as_str());
    let (uid, _) = h.create_object(&copy_of(&original, &id)).unwrap();

    delete(&h, &id, None);

    let row = h.backend.cached_component_ical(&uid);
    assert_eq!(local_files(&row), ["agenda"]);
    h.go_online(|event| event.id.as_ref() != Some(&id));
    assert_eq!(h.server_events().len(), 1);
    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

#[test]
fn an_occurrence_that_gets_a_file_online_keeps_all_its_local_files() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    let series = h.backend.cached_component_ical(id.as_str());
    let file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=new.txt:bmV3\r\nEND:VEVENT";
    let edited = retitled_occurrence(&series).replace("END:VEVENT", file);

    h.modify(&edited, E_CAL_OBJ_MOD_THIS).unwrap();

    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    assert_eq!(local_files(&row), ["agenda", "new"]);
    assert_series_keeps_its_file(&h, &id);
}

/// A copy has a longer `UID` than its original, so the file of the original can be too long for it.
#[test]
fn an_offline_copy_keeps_a_file_with_a_long_name() {
    let h = Harness::start(MockServer::builder());
    let title = format!("{}.pdf", "é".repeat(200));
    let agenda = seed_file(&h, &title, b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    h.go_offline();
    let original = h.backend.cached_component_ical(id.as_str());
    let (uid, _) = h.create_object(&copy_of(&original, &id)).unwrap();
    delete(&h, &id, None);

    let row = h.backend.cached_component_ical(&uid);
    assert_eq!(local_files(&row), ["agenda"]);
    h.go_online(|event| event.id.as_ref() != Some(&id));
    assert_eq!(h.server_events().len(), 1);
    assert_eq!(server_files(&h)[0].1, "agenda");
}

/// The later part of the series takes the files of the occurrence at which the user splits it.
#[test]
fn a_split_at_a_changed_occurrence_offline_shares_no_local_file() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    let minutes = seed_file(&h, "minutes.pdf", b"minutes");
    let change = json!({ "title": "Longer", "links/b1": minutes });
    patch_links(&h, &id, json!({ "recurrenceOverrides": { DAY: change } }));
    h.backend.refresh();
    h.go_offline();
    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nEND:VEVENT";
    let later = row.replace("END:VEVENT", rule);
    h.modify(&later, E_CAL_OBJ_MOD_THIS_AND_FUTURE).unwrap();

    let rows = h.backend.cached_components();
    let mut paths: Vec<_> = rows
        .values()
        .flat_map(|row| extract_file_uris(row))
        .collect();
    let count = paths.len();
    paths.sort();
    paths.dedup();
    assert_eq!(paths.len(), count, "{rows:#?}");
    h.go_online(|_| h.server_events().len() == 2);
    let events = h.server_events();
    let later = events.iter().find(|event| event.id.as_ref() != Some(&id));
    let links = later.unwrap().links.clone().unwrap();
    let mut titles: Vec<_> = links
        .values()
        .map(|link| link["title"].as_str().unwrap().to_owned())
        .collect();
    titles.sort();
    assert_eq!(titles, ["agenda.pdf", "minutes.pdf"]);
}

/// For the first occurrence, EDS replaces the series with the text of the occurrence.
#[test]
fn a_change_of_all_from_the_first_occurrence_keeps_the_file_of_the_series() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let first = |text: &str| {
        let day = text
            .lines()
            .find(|line| line.starts_with("DTSTART"))
            .unwrap();
        let day = day.rsplit_once(':').unwrap().1.trim();
        (day.to_owned(), retitled_occurrence(text).replace(RID, day))
    };
    let series = h.backend.cached_component_ical(id.as_str());
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nEND:VEVENT";
    let (day, text) = first(&series);
    h.modify(
        &text.replace("END:VEVENT", rule),
        E_CAL_OBJ_MOD_THIS_AND_FUTURE,
    )
    .unwrap();
    let series = h.backend.cached_component_ical(id.as_str());
    h.modify(&first(&series).1, E_CAL_OBJ_MOD_THIS).unwrap();

    let rows = h.backend.cached_components();
    assert_eq!(rows.len(), 2, "{rows:#?}");
    let of_series = extract_file_uris(&rows[&format!("{id} ")]);
    let key = rows
        .keys()
        .find(|key| key.contains(&day))
        .unwrap_or_else(|| panic!("{day} {rows:#?}"));
    let of_first = extract_file_uris(&rows[key]);
    assert_eq!((of_series.len(), of_first.len()), (1, 1));
    assert_ne!(of_series, of_first);
}

/// The later part has a `UID` of its own, but its local files still have the name of the old one.
#[test]
fn an_occurrence_of_a_split_series_deleted_offline_does_not_take_its_file() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nEND:VEVENT";
    let later = retitled_occurrence(&series).replace("END:VEVENT", rule);
    h.modify(&later, E_CAL_OBJ_MOD_THIS_AND_FUTURE).unwrap();
    let rows = h.backend.cached_components();
    let is_later = |key: &&String| !key.starts_with(id.as_str());
    let uid = rows.keys().find(is_later).unwrap().trim().to_owned();
    let of_day = retitled_occurrence(&rows[&format!("{uid} ")])
        .replace(&format!(":{RID}"), ":20261212T100000Z");
    h.modify(&of_day, E_CAL_OBJ_MOD_THIS).unwrap();

    let rows = h.backend.cached_components();
    let of_later = extract_file_uris(&rows[&format!("{uid} ")]);
    let of_day = extract_file_uris(&rows[&format!("{uid} 20261212T100000Z")]);
    assert_eq!((of_later.len(), of_day.len()), (1, 1));
    assert_ne!(of_later, of_day);
}

/// After the split, the later part has files with the name of the old series.
#[test]
fn a_change_of_a_split_series_offline_makes_no_more_local_files() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nEND:VEVENT";
    let later = retitled_occurrence(&series).replace("END:VEVENT", rule);
    h.modify(&later, E_CAL_OBJ_MOD_THIS_AND_FUTURE).unwrap();
    let files = files_beside_the_cache(&h);
    let rows = h.backend.cached_components();
    let later = rows.iter().find(|(key, _)| !key.starts_with(id.as_str()));

    let edited = later
        .unwrap()
        .1
        .replace("SUMMARY:Longer", "SUMMARY:Longest");
    h.modify_object(&edited).unwrap();

    assert_eq!(files_beside_the_cache(&h), files);
}

#[test]
fn a_new_offline_event_names_a_file_of_the_user_at_its_place() {
    let h = Harness::start(MockServer::builder());
    h.go_offline();
    let (path, uri) = h.write_local_file("report.pdf", b"report");
    let event = format!(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTART:20261210T100000Z\r\nDURATION:PT1H\r\n\
         SUMMARY:Meeting\r\nATTACH:{uri}\r\nEND:VEVENT\r\n"
    );

    let (_, row) = h.create_object(&event).unwrap();

    let uris = extract_file_uris(&row);
    assert_eq!(uris.len(), 1);
    assert!(uris[0].ends_with(path.to_str().unwrap()), "{uris:?}");
}

/// The error messages for the user, from all backends of this program.
static NOTICES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn notices() -> MutexGuard<'static, Vec<String>> {
    NOTICES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Takes the place of the EDS function, which needs a client on D-Bus.
#[unsafe(no_mangle)]
unsafe extern "C" fn e_cal_backend_notify_error(_backend: *mut ECalBackend, message: *const gchar) {
    // SAFETY: the caller gives a valid string.
    let message = unsafe { read_string(message) }.unwrap_or_default();
    notices().push(message);
}

/// Deletes each local file that `row` names.
fn delete_local_files(row: &str) {
    let paths = local_paths(row);
    assert!(!paths.is_empty(), "{row}");
    for path in paths {
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn an_offline_change_of_an_event_uploads_and_keeps_the_file_after_its_local_copy_is_gone() {
    let h = Harness::start(MockServer::builder());
    let odd = "a^b;c,d:e \"q\" 'x' \\ é%20/..pdf";
    let long = format!("{}.pdf", "é".repeat(200));
    let names = ["agenda.pdf", "Agenda.pdf", odd, &long, ""];
    let files = names.iter().enumerate().map(|(at, name)| {
        let file = seed_file(&h, name, format!("content {at}").as_bytes());
        (format!("a{at}"), file)
    });
    let links = files.collect::<serde_json::Map<_, _>>();
    let id = seed_event_with_links(&h, links.into());
    let before = server_files(&h);
    h.backend.refresh();
    h.go_offline();
    let row = h.backend.cached_component_ical(id.as_str());
    h.modify_object(&retitled(&row)).unwrap();
    delete_local_files(&row);

    h.go_online(|event| event.title.as_deref() == Some("Moved"));

    assert_eq!(server_files(&h), before);
}

#[test]
fn a_changed_occurrence_gets_its_own_file_back_and_not_the_one_of_the_series() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    // Both files have the same name.
    let own = seed_file(&h, "agenda.pdf", b"own agenda");
    let change = json!({ "title": "Longer", "links/a1": own });
    patch_links(&h, &id, json!({ "recurrenceOverrides": { DAY: change } }));
    h.backend.refresh();
    h.go_offline();
    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    assert_eq!(local_files(&row), ["own agenda"]);
    let edited = row.replace("SUMMARY:Longer", "SUMMARY:Longest");
    h.modify(&edited, E_CAL_OBJ_MOD_THIS).unwrap();
    delete_local_files(&row);

    let title = |event: &CalendarEvent| {
        let own = event.recurrence_overrides.as_ref()?.get(DAY)?.clone();
        Some(own["title"].as_str()?.to_owned())
    };
    h.go_online(|event| title(event).as_deref() == Some("Longest"));

    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
    h.backend.refresh();
    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    assert_eq!(local_files(&row), ["own agenda"]);
}

#[test]
fn an_online_change_of_an_event_keeps_the_file_after_its_local_copy_is_gone() {
    let h = Harness::start(MockServer::builder());
    let agenda = seed_file(&h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    let row = h.backend.cached_component_ical(id.as_str());
    delete_local_files(&row);

    let saved = h.modify_object(&retitled(&row)).unwrap();

    assert_eq!(local_files(&saved), ["agenda"]);
    assert_eq!(h.server_events()[0].title.as_deref(), Some("Moved"));
    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

/// Nobody has the content of the file, so the event goes to the server without it.
#[test]
fn a_new_event_whose_file_is_gone_does_not_stop_the_upload_of_the_calendar() {
    let h = Harness::start(MockServer::builder());
    let id = seed_event_with_links(&h, json!({}));
    h.backend.refresh();
    h.go_offline();
    let (gone, uri) = h.write_local_file("gone.txt", b"gone");
    let (_, kept) = h.write_local_file("kept.txt", b"kept");
    let event = format!(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTART:20261211T100000Z\r\nDURATION:PT1H\r\n\
         SUMMARY:With a lost file\r\nATTACH:{uri}\r\nATTACH:{kept}\r\nEND:VEVENT\r\n"
    );
    h.create_object(&event).unwrap();
    std::fs::remove_file(gone).unwrap();
    let row = h.backend.cached_component_ical(id.as_str());
    h.modify_object(&retitled(&row)).unwrap();

    h.go_online(|_| {
        let events = h.server_events();
        let has = |title| events.iter().any(|one| one.title.as_deref() == Some(title));
        has("With a lost file") && has("Moved")
    });

    let events = h.server_events();
    assert_eq!(events.len(), 2, "{events:?}");
    let links = events.iter().flat_map(|event| event.links.iter().flatten());
    let titles: Vec<_> = links.map(|(_, link)| link["title"].clone()).collect();
    assert_eq!(titles, ["kept.txt"]);
    // EDS tells the user first that it cannot open the file.
    let notices = notices().clone();
    let told = notices.iter().filter(|one| one.contains("“gone.txt”"));
    let told: Vec<_> = told.collect();
    assert_eq!(told.len(), 1, "{notices:?}");
    assert!(told[0].contains("“With a lost file”"), "{told:?}");
}

#[test]
fn a_lost_new_file_does_not_stop_the_other_changes_of_the_user_and_of_another_client() {
    let h = Harness::start(MockServer::builder());
    let agenda = seed_file(&h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    h.go_offline();
    let (gone, uri) = h.write_local_file("new.txt", b"new");
    let row = h.backend.cached_component_ical(id.as_str());
    let edited = retitled(&row).replace("END:VEVENT", &format!("ATTACH:{uri}\r\nEND:VEVENT"));
    h.modify_object(&edited).unwrap();
    std::fs::remove_file(gone).unwrap();
    patch_links(
        &h,
        &id,
        json!({ "description": "Theirs", "duration": "PT2H" }),
    );

    h.go_online(|event| event.title.as_deref() == Some("Moved"));

    let event = h.server_events().remove(0);
    assert_eq!(event.description.as_deref(), Some("Theirs"));
    assert_eq!(event.duration.as_deref(), Some("PT2H"));
    assert_eq!(
        server_files(&h),
        [("agenda.pdf".to_owned(), "agenda".to_owned())]
    );
}

/// The text of an event can come from another person.
#[test]
fn a_missing_file_outside_of_the_calendar_folders_is_not_written() {
    let h = Harness::start(MockServer::builder());
    let agenda = seed_file(&h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    let row = h.backend.cached_component_ical(id.as_str());
    let (path, uri) = h.write_local_file("agenda.pdf", b"other");
    std::fs::remove_file(&path).unwrap();
    let unfolded = row.replace("\r\n ", "");
    let old = extract_file_uris(&row).remove(0);

    let saved = h.modify_object(&retitled(&unfolded).replace(&old, &uri));

    assert!(saved.is_err(), "{saved:?}");
    assert!(!path.exists());
    assert_eq!(h.server_events()[0].title.as_deref(), Some("Meeting"));
}

#[test]
fn a_changed_occurrence_gets_the_file_of_its_series_back() {
    let h = Harness::start(MockServer::builder());
    let id = seed_series(&h);
    h.backend.refresh();
    h.go_offline();
    let series = h.backend.cached_component_ical(id.as_str());
    h.modify(&retitled_occurrence(&series), E_CAL_OBJ_MOD_THIS)
        .unwrap();
    delete_local_files(&h.backend.cached_components()[&format!("{id} {RID}")]);

    h.go_online(|event| event.recurrence_overrides.is_some());

    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY], json!({ "title": "Longer" }));
}

/// The file can be on a disk that the user connects again.
#[test]
fn a_file_that_comes_back_before_the_upload_goes_to_the_server() {
    let h = Harness::start(MockServer::builder());
    h.go_offline();
    let (path, uri) = h.write_local_file("disk.txt", b"disk");
    let event = format!(
        "BEGIN:VEVENT\r\nUID:local-1\r\nDTSTART:20261211T100000Z\r\nDURATION:PT1H\r\n\
         SUMMARY:Meeting\r\nATTACH:{uri}\r\nEND:VEVENT\r\n"
    );
    h.create_object(&event).unwrap();
    std::fs::remove_file(&path).unwrap();
    // SAFETY: a live backend.
    unsafe { e_cal_meta_backend_schedule_refresh(h.backend.raw) };
    std::thread::sleep(std::time::Duration::from_millis(500));
    std::fs::write(&path, "disk").unwrap();

    h.go_online(|_| true);

    assert_eq!(
        server_files(&h),
        [("disk.txt".to_owned(), "disk".to_owned())]
    );
}

/// The folder above the folders of the calendars has files of other programs.
#[test]
fn a_missing_file_with_dots_in_its_path_is_not_written() {
    let h = Harness::start(MockServer::builder());
    let agenda = seed_file(&h, "agenda.pdf", b"agenda");
    let id = seed_event_with_links(&h, json!({ "a1": agenda }));
    h.backend.refresh();
    let row = h
        .backend
        .cached_component_ical(id.as_str())
        .replace("\r\n ", "");
    let old = extract_file_uris(&row).remove(0);
    let calendars = h.cache_dir.parent().unwrap();
    let name = format!("probe-{}.pdf", std::process::id());
    let uri = format!("file://{}/../{name}", calendars.display());

    let _ = h.modify_object(&retitled(&row).replace(&old, &uri));

    let written = calendars.parent().unwrap().join(&name);
    let is_there = written.exists();
    let _ = std::fs::remove_file(&written);
    assert!(!is_there, "{}", written.display());
}

/// The files of the whole series are gone, and EDS reads all of them for each save.
fn series_with_lost_files(h: &Harness) -> Id {
    let id = seed_series(h);
    let own = seed_file(h, "own.pdf", b"own");
    let change = json!({ "title": "Longer", "links/b1": own });
    patch_links(h, &id, json!({ "recurrenceOverrides": { DAY: change } }));
    h.backend.refresh();
    let rows = h.backend.cached_components();
    let paths: std::collections::BTreeSet<_> =
        rows.values().flat_map(|row| local_paths(row)).collect();
    assert_eq!(paths.len(), 3, "{paths:?}");
    for path in paths {
        std::fs::remove_file(path).unwrap();
    }
    id
}

#[test]
fn an_online_change_of_an_occurrence_works_after_the_files_of_the_series_are_gone() {
    let h = Harness::start(MockServer::builder());
    let id = series_with_lost_files(&h);
    let row = h.backend.cached_components()[&format!("{id} {RID}")].clone();
    let edited = row.replace("SUMMARY:Longer", "SUMMARY:Longest");

    h.modify(&edited, E_CAL_OBJ_MOD_THIS).unwrap();

    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY]["title"], "Longest");
    assert_eq!(server_files(&h).len(), 1);
}

#[test]
fn an_online_change_of_the_series_works_after_the_files_of_an_occurrence_are_gone() {
    let h = Harness::start(MockServer::builder());
    let id = series_with_lost_files(&h);
    let series = h.backend.cached_component_ical(id.as_str());

    h.modify_object(&retitled(&series)).unwrap();

    let event = h.server_events().remove(0);
    assert_eq!(event.title.as_deref(), Some("Moved"));
    let overrides = event.recurrence_overrides.unwrap();
    assert_eq!(overrides[DAY]["title"], "Longer");
}

#[test]
fn an_online_deletion_of_an_occurrence_works_after_the_files_are_gone() {
    let h = Harness::start(MockServer::builder());
    let id = series_with_lost_files(&h);

    delete_occurrence(&h, &id);

    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides[DAY], json!({ "excluded": true }));
    assert_eq!(server_files(&h).len(), 1);
}

/// An invitation gives a new version of the event, and EDS reads the files of the old one too.
#[test]
fn a_received_change_of_an_occurrence_works_after_the_files_are_gone() {
    let h = Harness::start(MockServer::builder());
    let id = series_with_lost_files(&h);
    let uid = h.server_events()[0].uid.clone().unwrap();
    let change = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:9\r\n\
         RECURRENCE-ID:20261212T100000Z\r\nDTSTART:20261212T120000Z\r\nDURATION:PT1H\r\n\
         SUMMARY:Later\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );

    h.receive_objects(&change).unwrap();

    let overrides = h.server_events()[0].recurrence_overrides.clone().unwrap();
    assert_eq!(overrides["2026-12-12T10:00:00"]["title"], "Later", "{id}");
    assert_eq!(overrides[DAY]["title"], "Longer");
    assert_eq!(server_files(&h).len(), 1);
}
