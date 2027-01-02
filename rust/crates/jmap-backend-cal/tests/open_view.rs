// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What an open calendar view shows after the row of an occurrence goes away or changes.
//!
//! The view runs in EDS, and the test reads its signals over a private D-Bus connection.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eds_sys::{
    E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE, ECalBackend, ECalComponent, EDataCalView,
    e_cal_backend_add_view, e_cal_backend_sexp_new, e_data_cal_view_new,
};
use gio_sys::{
    G_DBUS_CALL_FLAGS_NONE, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_ALLOW_ANONYMOUS,
    G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT, G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_SERVER,
    G_DBUS_SIGNAL_FLAGS_NONE, GDBusConnection, GDBusConnectionFlags, g_dbus_connection_call_sync,
    g_dbus_connection_new_sync, g_dbus_connection_signal_subscribe, g_dbus_generate_guid,
    g_socket_connection_factory_create_connection, g_socket_new_from_fd,
};
use glib_sys::{
    GError, GVariant, g_free, g_variant_get_child_value, g_variant_get_string,
    g_variant_n_children, g_variant_unref, gchar, gpointer,
};
use gobject_sys::g_object_unref;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use common::live::assert_no_gerror;

#[derive(Clone, Default)]
struct NoFaults;

impl offline_upload::Refuse for NoFaults {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
    }
}

type Fixture = offline_upload::Fixture<NoFaults>;

const WAIT: Duration = Duration::from_secs(15);
const VIEW_PATH: &CStr = c"/org/gnome/evolution/dataserver/CalendarView/test";
const VIEW_INTERFACE: &CStr = c"org.gnome.evolution.dataserver.CalendarView";
const DAY: &str = "2026-12-30T10:00:00";
/// The id that EDS gives to the row of `DAY`.
const DAY_ID: &str = "20261230T100000";

/// The days from 2026-12-28 to 2026-12-30, as in a calendar that shows a part of the series.
const THREE_DAYS: &CStr = c"(occur-in-time-range? (make-time \"20261228T000000Z\") (make-time \"20261231T000000Z\") \"UTC\")";
/// A day that no view of `THREE_DAYS` shows.
const LATER: &str = "2027-01-05T10:00:00";
const LATER_ID: &str = "20270105T100000";

/// The backend whose next notice of a row with no change waits. EDS itself gives two components.
static HOLD: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
/// The backend of each notice of a row with no change.
static NAMED_AGAIN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// Takes the place of the EDS function for the calls of the backend, and then calls it.
#[unsafe(no_mangle)]
unsafe extern "C" fn e_cal_backend_notify_component_modified(
    backend: *mut ECalBackend,
    old: *mut ECalComponent,
    new: *mut ECalComponent,
) {
    type Notify = unsafe extern "C" fn(*mut ECalBackend, *mut ECalComponent, *mut ECalComponent);
    let hold = || HOLD.compare_exchange(backend as usize, 0, Ordering::SeqCst, Ordering::SeqCst);
    if old == new {
        NAMED_AGAIN.lock().unwrap().push(backend as usize);
    }
    if old == new && hold().is_ok() {
        HELD.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_secs(1));
    }
    let name = c"e_cal_backend_notify_component_modified";
    // SAFETY: the next symbol of this name is the function of EDS, with the same type.
    unsafe {
        let real = libc::dlsym(libc::RTLD_NEXT, name.as_ptr());
        assert!(!real.is_null());
        std::mem::transmute::<*mut libc::c_void, Notify>(real)(backend, old, new);
    }
}

/// The titles that a client of the view shows, by uid and by the time of the occurrence.
///
/// A name with no time removes each row of the event, as in Evolution.
type Shown = BTreeMap<(String, String), String>;

/// The end of a private D-Bus connection over a socket pair.
fn dbus_end(stream: UnixStream, flags: GDBusConnectionFlags, guid: Option<CString>) -> usize {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the socket takes the descriptor; the connection takes the socket.
    let connection = unsafe {
        let socket = g_socket_new_from_fd(stream.into_raw_fd(), &mut error);
        assert_no_gerror(error, "g_socket_new_from_fd");
        let io = g_socket_connection_factory_create_connection(socket);
        g_object_unref(socket.cast());
        let connection = g_dbus_connection_new_sync(
            io.cast(),
            guid.as_ref().map_or(ptr::null(), |guid| guid.as_ptr()),
            flags,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        g_object_unref(io.cast());
        connection
    };
    assert_no_gerror(error, "g_dbus_connection_new_sync");
    connection as usize
}

/// The two ends of a private D-Bus connection: the factory end, then the client end.
fn dbus_pair() -> (*mut GDBusConnection, *mut GDBusConnection) {
    let (factory_end, client_end) = UnixStream::pair().expect("socket pair");
    // SAFETY: the call gives a new string.
    let guid = unsafe {
        let raw = g_dbus_generate_guid();
        let guid = CStr::from_ptr(raw).to_owned();
        g_free(raw.cast());
        guid
    };
    let flags = G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_SERVER
        | G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_ALLOW_ANONYMOUS;
    let factory = thread::spawn(move || dbus_end(factory_end, flags, Some(guid)));
    let flags = G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT;
    let client = dbus_end(client_end, flags, None);
    let factory = factory.join().expect("the factory end connected");
    (factory as _, client as _)
}

/// The value of the first property `name` in the event of `ical`, without its parameters.
fn value_of(ical: &str, name: &str) -> String {
    let event = ical
        .split_once("BEGIN:VEVENT")
        .map_or(ical, |(_, event)| event);
    let mut lines = event.lines();
    let line = lines.find(|line| {
        line.strip_prefix(name)
            .is_some_and(|l| l.starts_with([':', ';']))
    });
    let value = line.and_then(|line| line.rsplit_once(':'));
    value.map_or(String::new(), |(_, value)| value.trim().to_owned())
}

/// Changes `Shown` by one signal of the view.
unsafe extern "C" fn on_signal(
    _connection: *mut GDBusConnection,
    _sender: *const gchar,
    _path: *const gchar,
    _interface: *const gchar,
    signal: *const gchar,
    arguments: *mut GVariant,
    shown: gpointer,
) {
    // SAFETY: `shown` is the leaked `Arc` of `open_view`. Each signal has one list of strings.
    unsafe {
        let mut shown = (*shown.cast::<Mutex<Shown>>()).lock().unwrap();
        let name = CStr::from_ptr(signal).to_str().unwrap();
        if !name.starts_with("Objects") {
            return;
        }
        let list = g_variant_get_child_value(arguments, 0);
        for index in 0..g_variant_n_children(list) {
            let item = g_variant_get_child_value(list, index);
            let text = CStr::from_ptr(g_variant_get_string(item, ptr::null_mut()));
            let text = text.to_string_lossy().into_owned();
            g_variant_unref(item);
            if name != "ObjectsRemoved" {
                let key = (value_of(&text, "UID"), value_of(&text, "RECURRENCE-ID"));
                shown.insert(key, value_of(&text, "SUMMARY"));
            } else if let Some((uid, time)) = text.split_once('\n') {
                shown.remove(&(uid.to_owned(), time.to_owned()));
            } else {
                shown.retain(|(uid, _), _| *uid != text);
            }
        }
        g_variant_unref(list);
    }
}

/// Opens a view of the events that match `query`, and gives what its client shows.
fn open_view(fixture: &Fixture, query: &CStr) -> Arc<Mutex<Shown>> {
    let (factory, client) = dbus_pair();
    let backend = fixture.backend.raw.cast::<ECalBackend>();
    let shown = Arc::new(Mutex::new(Shown::new()));
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live backend and connection, and the view takes its own references.
    // The subscription keeps one reference to `shown` until the process ends.
    unsafe {
        g_dbus_connection_signal_subscribe(
            client,
            ptr::null(),
            VIEW_INTERFACE.as_ptr(),
            ptr::null(),
            VIEW_PATH.as_ptr(),
            ptr::null(),
            G_DBUS_SIGNAL_FLAGS_NONE,
            Some(on_signal),
            Arc::into_raw(Arc::clone(&shown)).cast_mut().cast(),
            None,
        );
        let sexp = e_cal_backend_sexp_new(query.as_ptr());
        let view: *mut EDataCalView =
            e_data_cal_view_new(backend, sexp, factory, VIEW_PATH.as_ptr(), &mut error);
        g_object_unref(sexp.cast());
        assert_no_gerror(error, "e_data_cal_view_new");
        e_cal_backend_add_view(backend, view);
        let reply = g_dbus_connection_call_sync(
            client,
            ptr::null(),
            VIEW_PATH.as_ptr(),
            VIEW_INTERFACE.as_ptr(),
            c"Start".as_ptr(),
            ptr::null_mut(),
            ptr::null(),
            G_DBUS_CALL_FLAGS_NONE,
            10_000,
            ptr::null_mut(),
            &mut error,
        );
        assert_no_gerror(error, "Start");
        g_variant_unref(reply);
    }
    shown
}

/// The titles as `(time of the occurrence, title)`, when they are `expected` and stay so.
#[track_caller]
fn assert_shows(shown: &Mutex<Shown>, expected: &[(&str, &str)]) {
    let titles = || -> Vec<(String, String)> {
        let shown = shown.lock().unwrap();
        shown
            .iter()
            .map(|((_, time), title)| (time.clone(), title.clone()))
            .collect()
    };
    let expected: Vec<_> = expected
        .iter()
        .map(|(t, s)| ((*t).to_owned(), (*s).to_owned()))
        .collect();
    let start = Instant::now();
    let mut good_since = None;
    // The view sends its changes with a delay, so a wrong state can follow a good one.
    while good_since.is_none_or(|since: Instant| since.elapsed() < Duration::from_secs(3)) {
        if titles() != expected {
            good_since = None;
            assert!(
                start.elapsed() < WAIT,
                "the view shows {:?}, not {expected:?}",
                titles()
            );
        } else if good_since.is_none() {
            good_since = Some(Instant::now());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// A calendar with a daily series whose day `DAY` has a title of its own, and an open view.
fn series_in_a_view() -> (Fixture, Id, Arc<Mutex<Shown>>) {
    series_in(c"#t")
}

/// As [`series_in_a_view`], with a view of the events that match `query`.
fn series_in(query: &CStr) -> (Fixture, Id, Arc<Mutex<Shown>>) {
    let fixture = Fixture::start();
    let event = CalendarEvent::simple(
        fixture.calendar_id.clone(),
        "Daily",
        "2026-12-28T10:00:00",
        "PT1H",
    );
    let mut event = serde_json::to_value(event).unwrap();
    event["timeZone"] = json!("Europe/Berlin");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 5});
    event["recurrenceOverrides"] = json!({DAY: {"title": "Own"}});
    let id = fixture.create(&serde_json::from_value(event).unwrap());
    fixture.upload_and_refresh();
    let shown = open_view(&fixture, query);
    assert_shows(&shown, &[("", "Daily"), (DAY_ID, "Own")]);
    (fixture, id, shown)
}

fn change_on_the_server(fixture: &Fixture, id: &Id, patch: Value) {
    let account = fixture.server.account_id();
    fixture.client.event_update(&account, id, patch).unwrap();
    fixture.upload_and_refresh();
}

#[test]
fn a_series_stays_in_the_view_when_another_client_resets_an_occurrence() {
    let (fixture, id, shown) = series_in_a_view();
    change_on_the_server(&fixture, &id, json!({"recurrenceOverrides": null}));
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn a_series_stays_in_the_view_when_the_user_deletes_a_changed_occurrence() {
    let (fixture, id, shown) = series_in_a_view();
    fixture.remove_one(id.as_str(), Some(DAY_ID));
    fixture.upload_and_refresh();
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn both_parts_of_a_series_are_in_the_view_after_a_change_of_all_future_occurrences() {
    let (fixture, _, shown) = series_in_a_view();
    let rows = fixture.backend.cached_components();
    let series = rows.values().find(|row| row.contains("RRULE")).unwrap();
    let lines = series.lines().map(|line| match line.split_once(':') {
        Some((name, _)) if name.starts_with("DTSTART") => {
            format!("{name}:20261229T100000\r\nRECURRENCE-ID:20261229T090000Z")
        }
        Some(("SUMMARY", _)) => "SUMMARY:Later".to_owned(),
        _ => line.to_owned(),
    });
    let edited = lines.collect::<Vec<_>>().join("\r\n");
    fixture
        .save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
        .unwrap();
    let start = Instant::now();
    let titles = || shown.lock().unwrap().values().cloned().collect::<Vec<_>>();
    while start.elapsed() < WAIT && !titles().contains(&"Later".to_owned()) {
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_secs(3));
    let mut titles = titles();
    titles.sort();
    assert_eq!(titles, ["Daily", "Later"]);
}

#[test]
fn a_deleted_series_leaves_the_view() {
    let (fixture, id, shown) = series_in_a_view();
    fixture.remove(id.as_str());
    fixture.upload_and_refresh();
    assert_shows(&shown, &[]);
}

#[test]
fn an_offline_deletion_of_a_changed_occurrence_keeps_the_series_in_the_view() {
    let (fixture, id, shown) = series_in_a_view();
    fixture.set_online(false);
    fixture.remove_one(id.as_str(), Some(DAY_ID));
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn a_series_that_the_user_deletes_offline_leaves_the_view() {
    let (fixture, id, shown) = series_in_a_view();
    fixture.set_online(false);
    fixture.remove(id.as_str());
    assert_shows(&shown, &[]);
}

/// Moves the changed occurrence to `LATER`, as an editor does.
fn move_out(fixture: &Fixture) {
    let rows = fixture.backend.cached_components();
    let own = rows.values().find(|row| row.contains("SUMMARY:Own"));
    let lines = own.unwrap().lines().map(|line| match line.split_once(':') {
        Some((name, _)) if name.starts_with("DTSTART") => format!("{name}:{LATER_ID}"),
        Some((name, _)) if name.starts_with("DTEND") => format!("{name}:20270105T110000"),
        _ => line.to_owned(),
    });
    let edited = lines.collect::<Vec<_>>().join("\r\n");
    fixture.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
}

#[track_caller]
fn assert_moved_out(fixture: &Fixture) {
    let rows = fixture.backend.cached_components();
    assert!(rows.values().any(|row| row.contains(LATER_ID)), "{rows:?}");
}

#[test]
fn a_series_stays_in_the_view_when_a_changed_occurrence_moves_out_of_it() {
    let (fixture, _, shown) = series_in(THREE_DAYS);
    move_out(&fixture);
    assert_moved_out(&fixture);
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn a_series_stays_in_the_view_when_a_changed_occurrence_moves_out_of_it_offline() {
    let (fixture, _, shown) = series_in(THREE_DAYS);
    fixture.set_online(false);
    move_out(&fixture);
    assert_moved_out(&fixture);
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn a_series_stays_in_the_view_when_another_client_moves_a_changed_occurrence_out_of_it() {
    let (fixture, id, shown) = series_in(THREE_DAYS);
    let own = json!({"title": "Own", "start": LATER});
    change_on_the_server(&fixture, &id, json!({"recurrenceOverrides": {DAY: own}}));
    assert_moved_out(&fixture);
    assert_shows(&shown, &[("", "Daily")]);
}

#[test]
fn a_series_that_goes_while_the_views_learn_about_its_rows_does_not_come_back() {
    let (fixture, id, shown) = series_in_a_view();
    fixture.set_online(false);
    HOLD.store(fixture.backend.raw as usize, Ordering::SeqCst);
    thread::scope(|scope| {
        scope.spawn(|| fixture.remove_one(id.as_str(), Some(DAY_ID)));
        let start = Instant::now();
        while !HELD.load(Ordering::SeqCst) {
            assert!(start.elapsed() < WAIT, "the backend named no row");
            thread::sleep(Duration::from_millis(5));
        }
        fixture.remove(id.as_str());
    });
    assert_shows(&shown, &[]);
}

/// The notices of a row with no change, for the backend of `fixture`.
fn named_again(fixture: &Fixture) -> usize {
    let backend = fixture.backend.raw as usize;
    let named = NAMED_AGAIN.lock().unwrap();
    named.iter().filter(|&&other| other == backend).count()
}

/// Evolution builds each occurrence again for each notice, and does not free all of the memory.
#[test]
fn a_change_of_a_series_tells_the_view_once() {
    let (fixture, id, shown) = series_in_a_view();
    change_on_the_server(&fixture, &id, json!({"title": "Renamed"}));
    assert_shows(&shown, &[("", "Renamed"), (DAY_ID, "Own")]);
    assert_eq!(named_again(&fixture), 0);
}

#[test]
fn a_change_of_an_occurrence_that_stays_in_the_view_tells_the_view_once() {
    let (fixture, id, shown) = series_in(THREE_DAYS);
    let own = json!({"title": "Changed"});
    change_on_the_server(&fixture, &id, json!({"recurrenceOverrides": {DAY: own}}));
    assert_shows(&shown, &[("", "Daily"), (DAY_ID, "Changed")]);
    assert_eq!(named_again(&fixture), 0);
}
