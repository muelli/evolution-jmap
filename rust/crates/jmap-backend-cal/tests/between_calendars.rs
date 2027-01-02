// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Evolution moves or copies an event from one calendar to another one of the same account.

use base64::Engine as _;
use std::ffi::CString;
use std::process::Command;
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use eds_sys::{
    E_CACHE_LOCK_WRITE, E_CACHE_UNLOCK_COMMIT, E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS,
    E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
    E_CONFLICT_RESOLUTION_KEEP_LOCAL, E_OFFLINE_STATE_SYNCED, ECache, ECalBackendSync, EDataCal,
    e_cache_get_filename, e_cache_lock, e_cache_unlock, e_cal_backend_get_cache_dir,
    e_cal_backend_set_cache_dir, e_cal_cache_get_component_extra, e_cal_component_new_from_string,
    e_cal_meta_backend_ref_cache, e_cal_meta_backend_remove_component_sync,
    e_cal_meta_backend_save_component_sync, e_timezone_cache_add_timezone,
    i_cal_component_get_timezone, i_cal_component_new_from_string,
    i_cal_timezone_get_builtin_timezone,
};
use gio_sys::GCancellable;
use glib_sys::{GError, GFALSE, g_free, g_slist_free, g_slist_prepend, gchar};
use gobject_sys::{GObject, g_object_unref};
use jmap_backend_cal::backend::JmapCalBackend;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::waiting_moves;
use jmap_client::{Client, Credentials};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use common::live::TempDir;

/// How the server treats the requests with a text in their body.
#[derive(Clone, Default)]
struct Faults {
    /// A text and the answer that these requests get in place of the one of the mock server.
    answered: Arc<Mutex<Option<(String, Value)>>>,
    /// Requests that the server obeys, but whose answer does not arrive.
    unanswered: Arc<Mutex<Option<String>>>,
    /// Whether each request after one of `unanswered` fails.
    goes_down: Arc<Mutex<bool>>,
    is_down: Arc<Mutex<bool>>,
    /// As `answered`, for the first of these requests only. The answer is a method error.
    answered_once: Arc<Mutex<Option<(String, Value)>>>,
    /// The bodies of all requests.
    bodies: Arc<Mutex<Vec<String>>>,
}

impl offline_upload::Refuse for Faults {
    fn answer(&self, body: &[u8]) -> Option<(u16, Vec<u8>)> {
        if *self.is_down.lock().unwrap() {
            return Some((500, Vec::new()));
        }
        let body = String::from_utf8_lossy(body).into_owned();
        let answered = self.answered.lock().unwrap();
        let answer = answered.as_ref().filter(|(text, _)| body.contains(text));
        let answer = answer.map(|(_, answer)| {
            let request: Value = serde_json::from_str(&body).unwrap();
            let [name, _, call] = request["methodCalls"][0].as_array().unwrap().as_slice() else {
                panic!("{body}");
            };
            let all = json!({"methodResponses": [[name, answer, call]], "sessionState": "1"});
            (200, all.to_string().into_bytes())
        });
        let mut once = self.answered_once.lock().unwrap();
        let error = once.take_if(|(text, _)| body.contains(&*text));
        let error = error.map(|(_, error)| {
            let request: Value = serde_json::from_str(&body).unwrap();
            let call = &request["methodCalls"][0][2];
            let all = json!({"methodResponses": [["error", error, call]], "sessionState": "1"});
            (200, all.to_string().into_bytes())
        });
        self.bodies.lock().unwrap().push(body);
        answer.or(error)
    }

    fn loses_the_answer(&self, body: &[u8]) -> bool {
        let unanswered = self.unanswered.lock().unwrap();
        let body = String::from_utf8_lossy(body);
        let is_lost = unanswered.as_ref().is_some_and(|text| body.contains(text));
        *self.is_down.lock().unwrap() |= is_lost && *self.goes_down.lock().unwrap();
        is_lost
    }
}

type Fixture = offline_upload::Fixture<Faults>;

const TEAM: &str = "team@example.com";
/// The mock server gives this id to its first event.
const ID: &str = "CE1";
/// The `UID` that Evolution gives to a copy.
const FRESH: &str = "0123456789abcdef0123456789abcdef01234567";

unsafe extern "C" {
    fn e_cal_backend_sync_get_object(
        backend: *mut ECalBackendSync,
        cal: *mut EDataCal,
        cancellable: *mut GCancellable,
        uid: *const gchar,
        rid: *const gchar,
        calobj: *mut *mut gchar,
        error: *mut *mut GError,
    );
}

/// Puts the files of the events beside the database, as EDS does. EDS deletes no others.
fn files_beside_the_database(calendar: &Fixture) {
    let meta_backend = calendar.backend.raw;
    // SAFETY: a live backend with a cache, which owns the name of its file.
    unsafe {
        let cache = e_cal_meta_backend_ref_cache(meta_backend);
        let database = read_string(e_cache_get_filename(cache.cast())).unwrap();
        g_object_unref(cache.cast());
        let dir = std::path::Path::new(&database).parent().unwrap();
        let dir = CString::new(dir.to_str().unwrap()).unwrap();
        e_cal_backend_set_cache_dir(meta_backend.cast(), dir.as_ptr());
    }
}

/// Two calendars of one account.
struct Calendars {
    from: Fixture,
    to: Fixture,
}

impl Calendars {
    /// The first calendar has the event `TEAM` with the properties `more`.
    fn with_event(more: Value) -> Self {
        let from = Fixture::start();
        let to = from.second_calendar();
        [&from, &to].into_iter().for_each(files_beside_the_database);
        let calendar = from.calendar_id.clone();
        let event = CalendarEvent::simple(calendar, "Team", "2026-12-28T10:00:00", "PT1H");
        let mut event = serde_json::to_value(event).unwrap();
        event["uid"] = json!(TEAM);
        event["timeZone"] = json!("Etc/UTC");
        event
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let id = from.create(&serde_json::from_value(event).unwrap());
        assert_eq!(id.as_str(), ID);
        from.upload_and_refresh();
        to.upload_and_refresh();
        assert_eq!(to.backend.cached_components().len(), 0);
        Self { from, to }
    }

    fn set_online(&self, online: bool) {
        self.from.set_online(online);
        self.to.set_online(online);
    }

    /// Goes online. The order of the two uploads is not certain.
    fn go_online(&self, target_first: bool) {
        let order = if target_first {
            [&self.to, &self.from]
        } else {
            [&self.from, &self.to]
        };
        for calendar in order {
            calendar.set_online(true);
        }
        self.from.upload_and_refresh();
        self.to.upload_and_refresh();
    }

    /// The uid, the title and the calendars of each event on the server.
    fn on_server(&self) -> Vec<(String, String, String)> {
        let events = self.events();
        let mut events: Vec<_> = events
            .iter()
            .map(|event| {
                let calendars = event["calendarIds"].as_object().unwrap();
                let calendars: Vec<_> = calendars.keys().map(String::as_str).collect();
                let text = |name: &str| event[name].as_str().unwrap().to_owned();
                (text("uid"), text("title"), calendars.join("+"))
            })
            .collect();
        events.sort();
        events
    }

    fn events(&self) -> Vec<Value> {
        let state = self.from.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.from.server.account_id()).unwrap();
        let events = account.calendar_events.iter();
        events
            .map(|(_, event)| serde_json::to_value(event).unwrap())
            .collect()
    }

    fn rows(&self) -> [usize; 2] {
        [&self.from, &self.to].map(|calendar| calendar.backend.cached_components().len())
    }
}

fn get(calendar: &Fixture, uid: &str) -> Option<String> {
    let uid = CString::new(uid).unwrap();
    let (mut text, mut error) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live backend and valid out-parameters. The text is freed one time.
    unsafe {
        e_cal_backend_sync_get_object(
            calendar.backend.raw.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            uid.as_ptr(),
            ptr::null(),
            &mut text,
            &mut error,
        );
        let found = read_string(text);
        g_free(text.cast());
        offline_upload::result(error).ok().and(found)
    }
}

/// Changes the texts that Evolution moves.
type Edit = fn(&str) -> String;

/// Does what `cal_comp_transfer_item_to_sync` of Evolution does, without the removal.
fn put(from: &Fixture, to: &Fixture, uid: &str, copy: bool, edit: Edit) -> Result<(), String> {
    let rows = from.backend.cached_components();
    let texts: Vec<_> = rows
        .iter()
        .filter(|(key, _)| key.split(' ').next() == Some(uid))
        .map(|(_, text)| match copy {
            true => text.replace(&format!("\nUID:{uid}\r"), &format!("\nUID:{FRESH}\r")),
            false => edit(text),
        })
        .collect();
    assert!(!texts.is_empty(), "{rows:?}");
    if get(to, uid).is_some() {
        return to.save(&texts[0], Some(E_CAL_OBJ_MOD_ALL)).map(drop);
    }
    to.save(&texts[0], None)?;
    for text in &texts[1..] {
        to.save(text, Some(E_CAL_OBJ_MOD_THIS))?;
    }
    Ok(())
}

fn move_event(from: &Fixture, to: &Fixture, uid: &str) -> Result<(), String> {
    put(from, to, uid, false, str::to_owned)?;
    from.remove(uid);
    Ok(())
}

fn copy_event(from: &Fixture, to: &Fixture) -> Result<(), String> {
    put(from, to, ID, true, str::to_owned)
}

fn found(events: &[(&str, &str, &str)]) -> Vec<(String, String, String)> {
    let owned =
        |(a, b, c): &(&str, &str, &str)| ((*a).to_owned(), (*b).to_owned(), (*c).to_owned());
    events.iter().map(owned).collect()
}

/// A daily series with a changed occurrence, a removed one, and one with a property that
/// iCalendar cannot have.
fn series() -> Value {
    json!({
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        "recurrenceOverrides": {
            "2026-12-29T10:00:00": {"title": "Sauna", "example.com:room": "7"},
            "2026-12-30T10:00:00": {"excluded": true},
            "2026-12-31T10:00:00": {"title": "Run"},
        },
    })
}

#[test]
fn a_moved_event_stays_on_the_server() {
    let calendars = Calendars::with_event(json!({"example.com:room": "7"}));

    move_event(&calendars.from, &calendars.to, ID).unwrap();

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
    // It is the same event, so it keeps what iCalendar cannot have.
    assert_eq!(calendars.events()[0]["example.com:room"], "7");
    assert_eq!(calendars.rows(), [0, 1]);
    calendars.go_online(true);
    assert_eq!(calendars.rows(), [0, 1]);
    assert!(get(&calendars.from, ID).is_none());
}

#[test]
fn an_event_that_moves_offline_stays_on_the_server() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        assert_eq!(calendars.rows(), [0, 1]);
        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
        assert_eq!(calendars.rows(), [0, 1]);
        assert_eq!(calendars.to.notices(), [""; 0]);
    }
}

#[test]
fn a_copied_event_is_a_new_event() {
    for online in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(online);

        copy_event(&calendars.from, &calendars.to).unwrap();
        calendars.go_online(true);

        let expected = found(&[(FRESH, "Team", "CAL2"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "online: {online}");
        assert_eq!(calendars.rows(), [1, 1]);
        assert_eq!(calendars.to.notices(), [""; 0]);
    }
}

#[test]
fn a_moved_series_keeps_its_occurrences() {
    for (online, target_first) in [(true, true), (false, true), (false, false)] {
        let calendars = Calendars::with_event(series());
        calendars.set_online(online);

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.go_online(target_first);

        let which = format!("online: {online}, target first: {target_first}");
        assert_eq!(
            calendars.on_server(),
            found(&[(TEAM, "Team", "CAL2")]),
            "{which}"
        );
        let event = calendars.events().remove(0);
        assert_eq!(event["recurrenceRule"]["count"], 6);
        let overrides = &event["recurrenceOverrides"];
        assert_eq!(
            overrides.as_object().unwrap().len(),
            3,
            "{which}: {overrides}"
        );
        assert_eq!(overrides["2026-12-29T10:00:00"]["title"], "Sauna");
        assert_eq!(overrides["2026-12-30T10:00:00"], json!({"excluded": true}));
        assert_eq!(
            overrides["2026-12-29T10:00:00"]["example.com:room"], "7",
            "{which}"
        );
        assert_eq!(calendars.rows(), [0, 3], "{which}");
    }
}

/// Evolution first gives the series alone. The original must not lose its occurrences then.
#[test]
fn a_series_whose_move_stops_keeps_its_occurrences() {
    let calendars = Calendars::with_event(series());
    let rows = calendars.from.backend.cached_components();
    let master = rows.values().find(|text| text.contains("RRULE")).unwrap();
    assert!(get(&calendars.to, ID).is_none());

    calendars.to.save(master, None).unwrap();

    let events = calendars.events();
    assert_eq!(
        events[0]["recurrenceOverrides"],
        series()["recurrenceOverrides"]
    );
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1+CAL2")]));
    // The removal from one of the two calendars leaves the event in the other one.
    calendars.to.remove(ID);
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
}

#[test]
fn a_copied_series_keeps_its_occurrences() {
    for online in [true, false] {
        let calendars = Calendars::with_event(series());
        calendars.set_online(online);

        copy_event(&calendars.from, &calendars.to).unwrap();
        calendars.go_online(true);

        let expected = found(&[(FRESH, "Team", "CAL2"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "online: {online}");
        for event in calendars.events() {
            let overrides = &event["recurrenceOverrides"];
            assert_eq!(overrides.as_object().unwrap().len(), 3, "{overrides}");
            assert_eq!(overrides["2026-12-29T10:00:00"]["title"], "Sauna");
        }
        assert_eq!(calendars.rows(), [3, 3]);
    }
}

#[test]
fn an_event_can_move_back() {
    for online in [true, false] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(json!({}));
            calendars.set_online(online);
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            let rows = calendars.to.backend.cached_components();
            let row = rows.keys().next().unwrap().trim().to_owned();

            move_event(&calendars.to, &calendars.from, &row).unwrap();
            calendars.go_online(target_first);

            assert_eq!(
                calendars.on_server(),
                found(&[(TEAM, "Team", "CAL1")]),
                "{online}"
            );
            assert_eq!(calendars.rows(), [1, 0], "online: {online}");
        }
    }
}

/// The editor changes the event and its calendar in one step.
#[test]
fn an_edit_that_also_changes_the_calendar_keeps_both() {
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    for online in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(online);

        put(&calendars.from, &calendars.to, ID, false, edit).unwrap();
        calendars.from.remove(ID);
        calendars.go_online(true);

        assert_eq!(
            calendars.on_server(),
            found(&[(TEAM, "Board", "CAL2")]),
            "{online}"
        );
    }
}

/// With a new time, the old dates of the series do not exist any more.
#[test]
fn a_moved_series_with_a_new_time_gets_no_old_occurrences() {
    let calendars = Calendars::with_event(json!({
        "recurrenceRule": series()["recurrenceRule"],
        "recurrenceOverrides": {"2026-12-29T10:00:00": {"title": "Sauna"}},
    }));
    let rows = calendars.from.backend.cached_components();
    let master = rows.values().find(|text| text.contains("RRULE")).unwrap();
    let later = master
        .replace("20261228T100000", "20261228T120000")
        .replace("20261228T110000", "20261228T130000");

    calendars.to.save(&later, None).unwrap();

    let event = calendars.events().remove(0);
    assert_eq!(event["start"], "2026-12-28T12:00:00");
    let overrides = event["recurrenceOverrides"].as_object();
    assert!(overrides.is_none_or(|map| map.is_empty()), "{event}");
}

#[test]
fn a_refused_move_changes_nothing() {
    let calendars = Calendars::with_event(json!({}));
    let answer = json!({"accountId": "A1", "newState": "9",
        "notUpdated": {"CE1": {"type": "forbidden"}}});
    *calendars.to.refusal.answered.lock().unwrap() = Some(("calendarIds/CAL2".to_owned(), answer));

    let result = move_event(&calendars.from, &calendars.to, ID);

    assert!(result.is_err(), "{result:?}");
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
    assert_eq!(calendars.rows(), [1, 0]);
}

#[test]
fn a_lost_answer_makes_no_second_event() {
    let copied = found(&[(FRESH, "Team", "CAL2"), (TEAM, "Team", "CAL1")]);
    let moved = found(&[(TEAM, "Team", "CAL2")]);
    for (is_copy, request, expected) in [
        (true, r#""create":{"#, copied),
        (false, "calendarIds/CAL2", moved),
    ] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);
        put(&calendars.from, &calendars.to, ID, is_copy, str::to_owned).unwrap();
        *calendars.to.refusal.unanswered.lock().unwrap() = Some(request.to_owned());
        calendars.to.set_online(true);
        assert_eq!(calendars.on_server().len(), if is_copy { 2 } else { 1 });
        *calendars.to.refusal.unanswered.lock().unwrap() = None;
        if !is_copy {
            calendars.from.remove(ID);
        }

        calendars.go_online(true);

        assert_eq!(calendars.on_server(), expected);
        assert_eq!(calendars.rows(), [usize::from(is_copy), 1]);
    }
}

/// The copy is on the server, but its answer got lost and the original is gone since then.
#[test]
fn a_lost_answer_after_cut_and_paste_makes_no_second_event() {
    let calendars = Calendars::with_event(json!({}));
    calendars.set_online(false);
    copy_event(&calendars.from, &calendars.to).unwrap();
    *calendars.to.refusal.unanswered.lock().unwrap() = Some(r#""create":{"#.to_owned());
    calendars.to.set_online(true);
    *calendars.to.refusal.unanswered.lock().unwrap() = None;
    calendars.from.set_online(true);
    calendars.from.remove(ID);

    calendars.go_online(true);

    assert_eq!(calendars.on_server(), found(&[(FRESH, "Team", "CAL2")]));
    assert_eq!(calendars.rows(), [0, 1]);
}

/// Another client deletes the original after this one asked for it.
#[test]
fn a_moved_event_whose_original_just_went_is_created() {
    let calendars = Calendars::with_event(json!({}));
    let server = &calendars.from.server;
    let id = jmap_proto::Id::from(ID);
    calendars
        .from
        .client
        .event_destroy(&server.account_id(), &id)
        .unwrap();
    let answer = json!({"accountId": "A1", "queryState": "1", "canCalculateChanges": false,
        "position": 0, "ids": [ID]});
    let query = format!(r#"[["CalendarEvent/query",{{"accountId":"A1","filter":{{"uid":"{TEAM}""#);
    *calendars.to.refusal.answered.lock().unwrap() = Some((query, answer));

    put(&calendars.from, &calendars.to, ID, false, str::to_owned).unwrap();

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
    assert_eq!(calendars.rows()[1], 1);
}

/// The name of the property that tells a move from a copy is only for this computer.
#[test]
fn the_server_gets_no_private_property() {
    for online in [true, false] {
        for is_copy in [true, false] {
            let calendars = Calendars::with_event(json!({}));
            calendars.set_online(online);
            put(&calendars.from, &calendars.to, ID, is_copy, str::to_owned).unwrap();
            calendars.go_online(true);
            let bodies = calendars.to.refusal.bodies.lock().unwrap().join("\n");
            assert!(bodies.contains("CalendarEvent/set"));
            assert!(!bodies.to_uppercase().contains("GIVEN"), "{bodies}");
            assert!(!bodies.to_uppercase().contains("EDITION"), "{bodies}");
            let rows = calendars.to.backend.cached_components();
            assert!(!format!("{rows:?}").contains("GIVEN"), "{rows:?}");
        }
    }
}

/// The path of the first local file that `text` names.
#[track_caller]
fn local_path(text: &str) -> String {
    let text = text.replace("\r\n ", "");
    let (_, path) = text.split_once(":file://").expect(&text);
    path.lines().next().unwrap().replace('\\', "")
}

/// The content of the local file that the only event of `calendar` names.
#[track_caller]
fn local_file(calendar: &Fixture) -> String {
    let rows = calendar.backend.cached_components();
    let path = local_path(rows.values().next().unwrap());
    std::fs::read_to_string(&path).unwrap_or_else(|error| format!("{path}: {error}"))
}

/// The version of the server goes with the event, so the calendar can write the file again.
#[test]
fn an_event_that_moved_offline_keeps_its_file_after_the_local_copy_is_gone() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let server = &calendars.from.server;
        let blob = server.with_account_mut(server.account_id(), |account| {
            account.add_blob("text/plain", b"one two".to_vec())
        });
        let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
            "title": "numbers.txt", "contentType": "text/plain", "size": 7});
        let id = jmap_proto::Id::from(ID);
        let client = &calendars.from.client;
        client
            .event_update(&server.account_id(), &id, json!({"links": {"n1": link}}))
            .unwrap();
        calendars.from.upload_and_refresh();
        calendars.set_online(false);
        put(&calendars.from, &calendars.to, ID, false, |text| {
            text.replace("SUMMARY:Team", "SUMMARY:Edited")
        })
        .unwrap();
        calendars.from.remove(ID);
        let cached = calendars.to.backend.cached_components();
        std::fs::remove_file(local_path(cached.values().next().unwrap())).unwrap();

        calendars.go_online(target_first);
        calendars.to.upload_and_refresh();

        let events = calendars.events();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["title"], "Edited", "{target_first}");
        assert_eq!(events[0]["links"]["n1"]["title"], "numbers.txt");
        assert_eq!(calendars.rows(), [0, 1]);
        assert_eq!(local_file(&calendars.to), "one two");
    }
}

#[test]
fn a_moved_event_keeps_its_file() {
    for (online, is_copy, removes) in [
        (true, true, false),
        (true, true, true),
        (true, false, true),
        (false, true, false),
        (false, true, true),
        (false, false, true),
    ] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(json!({}));
            let server = &calendars.from.server;
            let blob = server.with_account_mut(server.account_id(), |account| {
                account.add_blob("text/plain", b"one two".to_vec())
            });
            let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
                "title": "numbers.txt", "contentType": "text/plain", "size": 7});
            let patch = json!({"links": {"a1": link}});
            let id = jmap_proto::Id::from(ID);
            calendars
                .from
                .client
                .event_update(&server.account_id(), &id, patch)
                .unwrap();
            calendars.from.upload_and_refresh();
            calendars.set_online(online);

            put(&calendars.from, &calendars.to, ID, is_copy, str::to_owned).unwrap();
            if removes {
                calendars.from.remove(ID);
            }
            let case = format!("online: {online}, copy: {is_copy}, removes: {removes}");
            assert_eq!(local_file(&calendars.to), "one two", "{case}");
            calendars.go_online(target_first);

            assert_eq!(calendars.rows(), [usize::from(!removes), 1], "{case}");
            assert_eq!(
                calendars.events().len(),
                usize::from(!removes) + 1,
                "{case}"
            );
            for event in calendars.events() {
                let links = event["links"].as_object().cloned().unwrap_or_default();
                let names: Vec<_> = links.values().map(|link| &link["title"]).collect();
                assert_eq!(names, ["numbers.txt"], "{case}");
            }
            assert_eq!(local_file(&calendars.to), "one two", "{case}");
        }
    }
}

/// The event is in both calendars, so Evolution changes the event in the target.
#[test]
fn an_event_that_moves_to_its_other_calendar_keeps_its_file() {
    // The target can know the file, or have a row from before it.
    for (online, knows) in [(true, true), (true, false), (false, true)] {
        let calendars = Calendars::with_event(json!({}));
        let server = &calendars.from.server;
        let blob = server.with_account_mut(server.account_id(), |account| {
            account.add_blob("text/plain", b"one two".to_vec())
        });
        let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
            "title": "numbers.txt", "contentType": "text/plain", "size": 7});
        let both = json!({"calendarIds": {"CAL1": true, "CAL2": true}});
        let id = jmap_proto::Id::from(ID);
        let client = &calendars.from.client;
        let change = |patch| {
            client
                .event_update(&server.account_id(), &id, patch)
                .unwrap()
        };
        change(both);
        calendars.to.upload_and_refresh();
        change(json!({"links": {"a1": link}}));
        calendars.from.upload_and_refresh();
        if knows {
            calendars.to.upload_and_refresh();
        }
        calendars.set_online(online);
        let case = format!("online: {online}, knows: {knows}");
        let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");

        put(&calendars.from, &calendars.to, ID, false, edit).unwrap();
        calendars.from.remove(ID);
        assert_eq!(local_file(&calendars.to), "one two", "{case}");
        calendars.go_online(true);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Board", "CAL2")]));
        assert_eq!(calendars.rows(), [0, 1], "{case}");
        assert_eq!(local_file(&calendars.to), "one two", "{case}");
        let links = calendars.events()[0]["links"].clone();
        assert_eq!(links.as_object().unwrap().len(), 1, "{links}");
    }
}

/// A meeting with one guest. The server sends no messages for a meeting in the past.
fn meeting(organizer: &str) -> Value {
    json!({
        "start": "2126-12-28T10:00:00",
        "example.com:room": "7",
        "organizerCalendarAddress": organizer,
        "participants": {
            "me": {"@type": "Participant", "calendarAddress": "mailto:alice@example.com",
                "roles": {"attendee": true}, "participationStatus": "accepted"},
            "other": {"@type": "Participant", "calendarAddress": "mailto:bob@example.org",
                "roles": {"attendee": true}, "participationStatus": "accepted"},
        },
    })
}

impl Calendars {
    /// The server sends messages for the user `alice@example.com` from now on.
    fn schedule(&self) {
        let server = &self.from.server;
        server.with_account_mut(server.account_id(), |account| {
            account.seed_participant_identity("Alice", "mailto:alice@example.com", true);
            account.scheduling_outbox.clear();
        });
        for calendar in [&self.from, &self.to] {
            calendar.schedules.store(true, Ordering::Relaxed);
            calendar.connect(true);
        }
    }

    /// The method and the recipient of each message that the server sent.
    fn messages(&self) -> Vec<(String, String)> {
        let server = &self.from.server;
        server.with_account_mut(server.account_id(), |account| {
            let sent = account.scheduling_outbox.iter();
            sent.map(|message| (message.method.clone(), message.recipient.clone()))
                .collect()
        })
    }
}

#[test]
fn a_meeting_that_moves_offline_sends_no_cancellation() {
    // The user is the organizer, and then a guest.
    for organizer in ["mailto:alice@example.com", "mailto:carol@example.org"] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(meeting(organizer));
            calendars.schedule();
            calendars.set_online(false);

            move_event(&calendars.from, &calendars.to, ID).unwrap();
            calendars.go_online(target_first);

            let which = format!("{organizer}, target first: {target_first}");
            assert_eq!(calendars.messages(), [], "{which}");
            assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
            let event = calendars.events().remove(0);
            assert_eq!(event["id"], ID, "{which}");
            assert_eq!(event["example.com:room"], "7", "{which}");
            assert_eq!(
                event["participants"]["other"]["participationStatus"],
                "accepted"
            );
            assert_eq!(calendars.rows(), [0, 1], "{which}");
            assert_eq!(calendars.from.notices(), [""; 0]);
        }
    }
}

/// The deletion of a meeting still tells the guests, also after a move that the user undid.
#[test]
fn a_deleted_meeting_sends_its_cancellation() {
    for moves_first in [true, false] {
        let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
        calendars.schedule();
        calendars.set_online(false);
        if moves_first {
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            let rows = calendars.to.backend.cached_components();
            let row = rows.keys().next().unwrap().trim().to_owned();
            calendars.to.remove(&row);
            assert_eq!(calendars.rows(), [0, 0]);
        } else {
            calendars.from.remove(ID);
        }

        calendars.go_online(false);

        let cancel = ("CANCEL".to_owned(), "mailto:bob@example.org".to_owned());
        assert_eq!(calendars.messages(), [cancel], "moves first: {moves_first}");
        assert_eq!(calendars.on_server(), []);
    }
}

/// The old calendar moves the event, but the server refuses it. The event must stay.
#[test]
fn a_refused_move_of_the_old_calendar_deletes_nothing() {
    let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
    calendars.schedule();
    calendars.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    let answer = json!({"accountId": "A1", "newState": "9",
        "notUpdated": {"CE1": {"type": "forbidden"}}});
    for calendar in [&calendars.from, &calendars.to] {
        *calendar.refusal.answered.lock().unwrap() = Some(("CAL2".to_owned(), answer.clone()));
    }

    calendars.from.set_online(true);

    assert_eq!(calendars.messages(), []);
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
    assert_eq!(calendars.rows(), [1, 1]);
    assert_eq!(calendars.from.notices().len(), 1);
}

/// Another client changes the account between the read and the write of the move.
#[test]
fn a_move_of_the_old_calendar_reads_again_after_a_change() {
    let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
    calendars.schedule();
    calendars.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    let answer = json!({"type": "stateMismatch"});
    *calendars.from.refusal.answered_once.lock().unwrap() =
        Some((r#""calendarIds":{"CAL2""#.to_owned(), answer));

    calendars.from.set_online(true);

    let bodies = calendars.from.refusal.bodies.lock().unwrap().clone();
    let moves: Vec<_> = bodies
        .iter()
        .filter(|body| body.contains(r#""calendarIds":{"CAL2""#))
        .collect();
    assert_eq!(moves.len(), 2, "{moves:?}");
    assert!(moves.iter().all(|body| body.contains("ifInState")));
    assert!(
        calendars
            .from
            .refusal
            .answered_once
            .lock()
            .unwrap()
            .is_none()
    );
    assert_eq!(calendars.messages(), []);
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
    assert_eq!(calendars.rows()[0], 0);
}

#[test]
fn an_event_that_moves_two_times_offline_is_the_same_event() {
    for order in [[0, 1, 2], [0, 2, 1], [2, 1, 0], [1, 2, 0]] {
        let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
        let third = calendars.from.third_calendar();
        third.upload_and_refresh();
        calendars.schedule();
        third.schedules.store(true, Ordering::Relaxed);
        calendars.set_online(false);
        third.set_online(false);

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let rows = calendars.to.backend.cached_components();
        let row = rows.keys().next().unwrap().trim().to_owned();
        move_event(&calendars.to, &third, &row).unwrap();
        for index in order {
            [&calendars.from, &calendars.to, &third][index].set_online(true);
        }
        calendars.go_online(true);
        third.upload_and_refresh();

        assert_eq!(calendars.messages(), [], "{order:?}");
        assert_eq!(
            calendars.on_server(),
            found(&[(TEAM, "Team", "CAL3")]),
            "{order:?}"
        );
        assert_eq!(calendars.events()[0]["id"], ID);
        assert_eq!(calendars.rows(), [0, 0]);
        assert_eq!(third.backend.cached_components().len(), 1);
    }
}

/// Two servers can use the same id. A move on one of them must not change the other one.
#[test]
fn a_move_on_another_server_does_not_keep_a_deleted_event() {
    let [ours, other] = [(); 2].map(|()| Calendars::with_event(json!({})));
    ours.set_online(false);
    other.set_online(false);
    move_event(&other.from, &other.to, ID).unwrap();

    ours.from.remove(ID);
    ours.go_online(false);

    assert_eq!(ours.on_server(), []);
    assert_eq!(ours.from.notices(), [""; 0]);
    other.go_online(false);
    assert_eq!(other.on_server(), found(&[(TEAM, "Team", "CAL2")]));
}

/// Another client moves the event back after the upload. Its deletion is a deletion again.
#[test]
fn a_moved_event_that_comes_back_can_be_deleted() {
    let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
    calendars.schedule();
    calendars.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.go_online(true);
    let server = &calendars.from.server;
    let id = jmap_proto::Id::from(ID);
    let back = json!({"calendarIds": {"CAL1": true}});
    let client = &calendars.from.client;
    client
        .event_update(&server.account_id(), &id, back)
        .unwrap();
    calendars.from.upload_and_refresh();
    calendars.to.upload_and_refresh();
    assert_eq!(calendars.rows(), [1, 0]);

    calendars.from.remove(ID);

    let cancel = ("CANCEL".to_owned(), "mailto:bob@example.org".to_owned());
    assert_eq!(calendars.messages(), [cancel]);
    assert_eq!(calendars.on_server(), []);
}

/// The event is also in a third calendar, and it must stay there.
#[test]
fn an_event_in_a_third_calendar_stays_there() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
        let third = calendars.from.third_calendar();
        let server = &calendars.from.server;
        let id = jmap_proto::Id::from(ID);
        third
            .client
            .event_update(&server.account_id(), &id, json!({"calendarIds/CAL3": true}))
            .unwrap();
        calendars.go_online(true);
        calendars.schedule();
        calendars.set_online(false);

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2+CAL3")]));
        assert_eq!(calendars.messages(), []);
    }
}

impl Calendars {
    /// Another client moves the event to the second calendar.
    fn move_on_the_server(&self) {
        let (client, server) = (&self.from.client, &self.from.server);
        let patch = json!({"calendarIds": {"CAL2": true}});
        client
            .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
            .unwrap();
    }
}

/// The first calendar still shows the event, so Evolution changes that row and creates nothing.
#[test]
fn an_event_does_not_go_when_it_moves_back_to_a_calendar_with_an_old_row() {
    for more in [json!({}), series()] {
        let calendars = Calendars::with_event(more);
        calendars.move_on_the_server();
        calendars.to.upload_and_refresh();
        assert!(get(&calendars.from, ID).is_some());

        let moved = move_event(&calendars.to, &calendars.from, ID);

        let error = moved.unwrap_err();
        assert!(error.contains("changed on the server"), "{error}");
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
        // The save asked for a refresh, so the second try is right.
        calendars.from.wait();
        assert!(get(&calendars.from, ID).is_none());
        move_event(&calendars.to, &calendars.from, ID).unwrap();
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
    }
}

#[test]
fn an_offline_edit_reaches_an_event_that_another_client_moved() {
    let calendars = Calendars::with_event(json!({}));
    calendars.from.set_online(false);
    let rows = calendars.from.backend.cached_components();
    let text = rows.values().next().unwrap();
    let edited = text.replace("SUMMARY:Team", "SUMMARY:Board");
    calendars.from.modify_all(&edited).unwrap();
    calendars.move_on_the_server();

    calendars.go_online(false);

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Board", "CAL2")]));
    assert_eq!(calendars.rows(), [0, 1]);
    assert_eq!(calendars.from.notices(), [""; 0]);
}

#[test]
fn a_copy_that_waits_stays_when_its_original_moves_to_the_same_calendar() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(more.clone());
            calendars.set_online(false);
            copy_event(&calendars.from, &calendars.to).unwrap();
            let copies = calendars.to.backend.cached_components();
            let copy = copies.values().find(|text| !text.contains("RECURRENCE-ID"));
            let edited = copy.unwrap().replace("SUMMARY:Team", "SUMMARY:Board");
            calendars.to.modify_all(&edited).unwrap();

            move_event(&calendars.from, &calendars.to, ID).unwrap();
            assert_eq!(calendars.rows(), [0, 2 * rows]);
            calendars.go_online(target_first);

            let expected = found(&[(FRESH, "Board", "CAL2"), (TEAM, "Team", "CAL2")]);
            assert_eq!(calendars.on_server(), expected);
            assert_eq!(calendars.rows(), [0, 2 * rows]);
            for event in calendars.events() {
                let overrides = event["recurrenceOverrides"].as_object();
                assert_eq!(overrides.map_or(0, |map| map.len()), 3 * (rows / 3));
            }
        }
    }
}

/// The event left the first calendar on the server, but the answer got lost, so the deletion
/// still waits. The user then moves the event back.
#[test]
fn an_event_that_moves_back_over_its_waiting_deletion_stays() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let (client, server) = (&calendars.from.client, &calendars.from.server);
        let both = json!({"calendarIds": {"CAL1": true, "CAL2": true}});
        client
            .event_update(&server.account_id(), &jmap_proto::Id::from(ID), both)
            .unwrap();
        calendars.go_online(true);
        calendars.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let lost = &calendars.from.refusal.unanswered;
        *lost.lock().unwrap() = Some("CalendarEvent/set".to_owned());
        calendars.set_online(true);
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
        calendars.set_online(false);
        *lost.lock().unwrap() = None;

        move_event(&calendars.to, &calendars.from, ID).unwrap();
        calendars.go_online(!target_first);

        let expected = found(&[(TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [1, 0]);
    }
}

/// The first calendar still has the deletion of the original, which waits for its upload.
#[test]
fn a_copy_to_the_calendar_that_the_event_left_is_a_new_event() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(more.clone());
            calendars.set_online(false);
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            let row = row_of(&calendars.to);
            put(&calendars.to, &calendars.from, &row, true, str::to_owned).unwrap();
            let copies = calendars.from.backend.cached_components();
            let copy = copies.values().find(|text| !text.contains("RECURRENCE-ID"));
            let edited = copy.unwrap().replace("SUMMARY:Team", "SUMMARY:Board");
            calendars.from.modify_all(&edited).unwrap();

            calendars.go_online(target_first);

            let expected = found(&[(FRESH, "Board", "CAL1"), (TEAM, "Team", "CAL2")]);
            assert_eq!(calendars.on_server(), expected);
            assert_eq!(calendars.rows(), [rows, rows]);
        }
    }
}

/// The deletion of the original after the move does not become a change of the copy.
#[test]
fn a_moved_original_can_be_deleted_after_its_copy_went_back() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let row = row_of(&calendars.to);
        put(&calendars.to, &calendars.from, &row, true, str::to_owned).unwrap();
        calendars.to.remove(&row);

        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), found(&[(FRESH, "Team", "CAL1")]));
        assert_eq!(calendars.rows(), [1, 0]);
    }
}

/// The `UID` of the event that the calendar shows.
fn row_of(calendar: &Fixture) -> String {
    let rows = calendar.backend.cached_components();
    let key = rows.keys().next().unwrap();
    key.split(' ').next().unwrap().to_owned()
}

/// The first calendar is offline with the old row, so the change of that row and the removal
/// from the second calendar go to the server at different times.
#[test]
fn an_event_that_moves_back_to_an_offline_calendar_with_an_old_row_stays() {
    for more in [json!({}), series()] {
        for (both_offline, target_first) in [(false, true), (true, true), (true, false)] {
            let calendars = Calendars::with_event(more.clone());
            calendars.from.set_online(false);
            calendars.move_on_the_server();
            calendars.to.upload_and_refresh();
            calendars.to.set_online(!both_offline);

            move_event(&calendars.to, &calendars.from, ID).unwrap();
            calendars.go_online(target_first);

            let context = format!("{both_offline} {target_first}");
            let expected = found(&[(TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            calendars.from.upload_and_refresh();
            assert!(get(&calendars.from, ID).is_some(), "{context}");
            assert!(get(&calendars.to, ID).is_none(), "{context}");
            assert_eq!(calendars.from.notices(), [""; 0], "{context}");
            assert_eq!(calendars.to.notices(), [""; 0], "{context}");
        }
    }
}

/// As above, for a meeting. The guests get no message, and the event keeps its id and its data.
#[test]
fn a_meeting_that_moves_back_to_an_old_row_sends_no_message() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
        calendars.schedule();
        calendars.move_on_the_server();
        calendars.to.upload_and_refresh();
        calendars.set_online(false);
        calendars
            .from
            .server
            .with_account_mut(calendars.from.server.account_id(), |account| {
                account.scheduling_outbox.clear()
            });

        move_event(&calendars.to, &calendars.from, ID).unwrap();
        calendars.go_online(target_first);

        assert_eq!(calendars.messages(), [], "{target_first}");
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
        let event = calendars.events().remove(0);
        assert_eq!(event["id"], ID);
        assert_eq!(event["example.com:room"], "7");
    }
}

/// The first calendar has the old row, but the user did not move the event back to it, or
/// deleted it there after the move.
#[test]
fn a_deletion_beside_an_old_row_is_a_deletion() {
    for moves_first in [true, false] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(json!({}));
            calendars.move_on_the_server();
            calendars.set_online(false);
            // The second calendar knows the event, and the first one does not know the move.
            calendars.to.set_online(true);
            calendars.to.upload_and_refresh();
            calendars.to.set_online(false);
            if moves_first {
                move_event(&calendars.to, &calendars.from, ID).unwrap();
                calendars.from.remove(ID);
            } else {
                calendars.to.remove(ID);
            }

            calendars.go_online(target_first);
            calendars.go_online(target_first);

            let context = format!("{moves_first} {target_first}");
            assert_eq!(calendars.on_server(), [], "{context}");
            assert_eq!(calendars.rows(), [0, 0], "{context}");
        }
    }
}

/// The user moves the event to the old row and back again.
#[test]
fn an_event_that_moves_to_an_old_row_and_back_stays() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.from.set_online(false);
        calendars.move_on_the_server();
        calendars.to.upload_and_refresh();
        calendars.to.set_online(false);
        move_event(&calendars.to, &calendars.from, ID).unwrap();

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.go_online(target_first);
        calendars.go_online(target_first);

        let expected = found(&[(TEAM, "Team", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [0, 1], "{target_first}");
    }
}

/// The user edits a meeting that waits in its new calendar. It is still a move.
#[test]
fn a_meeting_that_moves_offline_and_then_changes_sends_no_cancellation() {
    let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
    calendars.schedule();
    calendars.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    let rows = calendars.to.backend.cached_components();
    let text = rows.values().next().unwrap();
    let edited = text.replace("SUMMARY:Team", "SUMMARY:Board");
    calendars.to.modify_all(&edited).unwrap();

    calendars.go_online(false);

    let sent = calendars.messages();
    assert!(
        sent.iter().all(|(method, _)| method != "CANCEL"),
        "{sent:?}"
    );
    assert_eq!(calendars.on_server(), found(&[(TEAM, "Board", "CAL2")]));
    assert_eq!(calendars.events()[0]["id"], ID);
}

/// Another client moved the event away. The deletion of a different event, or an earlier
/// deletion of this one, does not bring it back.
#[test]
fn an_offline_edit_does_not_move_an_event_beside_other_deletions() {
    let calendars = Calendars::with_event(json!({}));
    let other = CalendarEvent::simple(
        calendars.from.calendar_id.clone(),
        "Other",
        "2026-12-28T12:00:00",
        "PT1H",
    );
    let other = calendars.from.create(&other);
    calendars.go_online(true);
    calendars.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.go_online(true);
    calendars.set_online(false);
    let rows = calendars.to.backend.cached_components();
    let text = rows.values().next().unwrap();
    let edited = text.replace("SUMMARY:Team", "SUMMARY:Board");
    calendars.to.modify_all(&edited).unwrap();
    calendars.from.remove(other.as_str());
    let (client, server) = (&calendars.from.client, &calendars.from.server);
    let back = json!({"calendarIds": {"CAL1": true}});
    client
        .event_update(&server.account_id(), &jmap_proto::Id::from(ID), back)
        .unwrap();

    calendars.go_online(true);

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Board", "CAL1")]));
}

/// Another calendar has an edit of the event that waits. It is not the row that moves back.
#[test]
fn an_event_moves_back_beside_an_edit_in_another_calendar() {
    let calendars = Calendars::with_event(json!({}));
    let third = calendars.from.third_calendar();
    files_beside_the_database(&third);
    let server = &calendars.from.server;
    let both = json!({"calendarIds": {"CAL1": true, "CAL2": true}});
    third
        .client
        .event_update(&server.account_id(), &jmap_proto::Id::from(ID), both)
        .unwrap();
    calendars.go_online(true);
    calendars.set_online(false);
    third.set_online(false);
    let rows = calendars.from.backend.cached_components();
    let text = rows.values().next().unwrap();
    let edited = text.replace("SUMMARY:Team", "SUMMARY:Board");
    calendars.from.modify_all(&edited).unwrap();

    move_event(&calendars.to, &third, ID).unwrap();
    let row = row_of(&third);
    move_event(&third, &calendars.to, &row).unwrap();

    assert_eq!(row_of(&calendars.to), ID);
    third.set_online(true);
    calendars.go_online(true);
    let expected = found(&[(TEAM, "Board", "CAL1+CAL2")]);
    assert_eq!(calendars.on_server(), expected);
}

/// The first calendar has an edit of its old row. The event moves to the third calendar only.
#[test]
fn an_event_does_not_move_to_an_old_row_with_an_edit() {
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let calendars = Calendars::with_event(json!({}));
        let third = calendars.from.third_calendar();
        files_beside_the_database(&third);
        calendars.from.set_online(false);
        calendars.move_on_the_server();
        calendars.to.upload_and_refresh();
        calendars.to.set_online(false);
        third.set_online(false);
        let rows = calendars.from.backend.cached_components();
        let text = rows.values().next().unwrap();
        let edited = text.replace("SUMMARY:Team", "SUMMARY:Board");
        calendars.from.modify_all(&edited).unwrap();

        move_event(&calendars.to, &third, ID).unwrap();
        for index in order {
            [&calendars.from, &calendars.to, &third][index].set_online(true);
        }

        let events = calendars.events();
        assert_eq!(events.len(), 1, "{order:?}");
        assert_eq!(events[0]["id"], ID);
        assert_eq!(events[0]["calendarIds"], json!({"CAL3": true}), "{order:?}");
    }
}

/// The old calendar moved the event on the server. The new one is offline, and there the user
/// deletes the event.
#[test]
fn a_moved_event_can_be_deleted_in_its_offline_calendar() {
    for old_online in [true, false] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
            calendars.schedule();
            calendars.set_online(false);
            calendars.from.set_online(old_online);
            move_event(&calendars.from, &calendars.to, ID).unwrap();

            calendars.to.remove(&row_of(&calendars.to));
            calendars.go_online(target_first);

            let context = format!("{old_online} {target_first}");
            assert_eq!(calendars.on_server(), [], "{context}");
            assert_eq!(calendars.rows(), [0, 0], "{context}");
            let cancel = ("CANCEL".to_owned(), "mailto:bob@example.org".to_owned());
            assert_eq!(calendars.messages(), [cancel], "{context}");
            assert_eq!(calendars.to.notices(), [""; 0], "{context}");
        }
    }
}

/// As above, but the event moves back. The deletion in the second calendar is no deletion.
#[test]
fn an_event_that_moves_back_from_an_offline_calendar_stays() {
    for more in [json!({}), series()] {
        for (back_online, target_first) in [(true, true), (false, true), (false, false)] {
            let calendars = Calendars::with_event(more.clone());
            calendars.to.set_online(false);
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
            calendars.from.set_online(back_online);

            let row = row_of(&calendars.to);
            move_event(&calendars.to, &calendars.from, &row).unwrap();
            calendars.go_online(target_first);

            let context = format!("{back_online} {target_first}");
            let expected = found(&[(TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            assert_eq!(calendars.events()[0]["id"], ID, "{context}");
            assert_eq!(calendars.rows()[1], 0, "{context}");
        }
    }
}

/// The deletion of a copy that waits does not delete the original, also in the same calendar.
#[test]
fn the_deletion_of_a_waiting_copy_keeps_the_original() {
    for original_moves in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.to.set_online(false);
        copy_event(&calendars.from, &calendars.to).unwrap();
        if original_moves {
            calendars.move_on_the_server();
        }

        calendars.to.remove(&row_of(&calendars.to));
        calendars.go_online(true);

        let calendar = if original_moves { "CAL2" } else { "CAL1" };
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", calendar)]));
    }
}

/// The event came from another account. A different event with the same uid stays.
#[test]
fn the_deletion_of_an_event_from_another_account_keeps_a_different_one() {
    let calendars = Calendars::with_event(json!({}));
    let other = Calendars::with_event(json!({}));
    calendars.to.set_online(false);
    let rows = other.from.backend.cached_components();
    let text = rows.values().next().unwrap().replace("UID:CE1", "UID:CE7");
    calendars.to.save(&text, None).unwrap();
    calendars.move_on_the_server();

    calendars.to.remove(&row_of(&calendars.to));
    calendars.go_online(true);

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
}

/// A copy of the event waits in the same calendar. Its upload does not stop the deletion.
#[test]
fn a_moved_event_can_be_deleted_beside_its_waiting_copy() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.to.set_online(false);
        copy_event(&calendars.from, &calendars.to).unwrap();
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let rows = calendars.to.backend.cached_components();
        let moved = rows.values().find(|text| text.contains("GIVEN-UID:CE1"));
        let row = moved.unwrap().split("\nUID:").nth(1).unwrap();

        calendars.to.remove(row.split('\r').next().unwrap());
        calendars.go_online(target_first);

        let expected = found(&[(FRESH, "Team", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [0, 1], "{target_first}");
    }
}

/// The user cuts an event, pastes it, deletes it, and pastes it again.
#[test]
fn a_moved_event_that_is_pasted_again_after_its_deletion_stays() {
    for old_online in [true, false] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(series());
            calendars.set_online(false);
            calendars.from.set_online(old_online);
            let rows = calendars.from.backend.cached_components();
            let clipboard: Vec<_> = rows.values().cloned().collect();
            move_event(&calendars.from, &calendars.to, ID).unwrap();

            calendars.to.remove(&row_of(&calendars.to));
            calendars.to.save(&clipboard[0], None).unwrap();
            for text in &clipboard[1..] {
                let mode = Some(E_CAL_OBJ_MOD_THIS);
                calendars.to.save(text, mode).unwrap();
            }
            calendars.go_online(target_first);

            let context = format!("{old_online} {target_first}");
            let expected = found(&[(TEAM, "Team", "CAL2")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            let overrides = &calendars.events()[0]["recurrenceOverrides"];
            assert_eq!(overrides.as_object().unwrap().len(), 3, "{context}");
            assert_eq!(calendars.rows()[0], 0, "{context}");
        }
    }
}
impl Calendars {
    /// Another client changes the event. The first calendar does not get the change.
    fn change_unseen(&self, to_online: bool, patch: Value) {
        self.from.set_online(false);
        self.to.set_online(to_online);
        self.change_on_the_server(patch);
    }

    fn change_on_the_server(&self, patch: Value) {
        let (client, server) = (&self.from.client, &self.from.server);
        client
            .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
            .unwrap();
    }
}

/// Whether the second calendar is online, and whether it uploads first.
const WAYS: [(bool, bool); 3] = [(true, true), (false, true), (false, false)];

#[test]
fn a_move_keeps_the_change_of_another_client() {
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(json!({"description": "Old"}));
        calendars.change_unseen(online, json!({"title": "Newer", "description": "New"}));

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.go_online(target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let expected = found(&[(TEAM, "Newer", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{context}");
        assert_eq!(calendars.events()[0]["description"], "New", "{context}");
        assert_eq!(calendars.rows(), [0, 1], "{context}");
        assert_eq!(calendars.to.notices(), [""; 0], "{context}");
    }
}

/// The user changes the title, and the other client changes the description.
#[test]
fn a_move_with_an_edit_keeps_the_change_of_another_client() {
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    for (online, target_first) in WAYS {
        for edit_first in [false, true] {
            let calendars = Calendars::with_event(json!({"description": "Old"}));
            calendars.change_unseen(online, json!({"description": "New"}));
            if edit_first {
                let text = calendars.from.backend.cached_components();
                let edited = edit(text.values().next().unwrap());
                calendars.from.modify_all(&edited).unwrap();
            }

            put(&calendars.from, &calendars.to, ID, false, edit).unwrap();
            calendars.from.remove(ID);
            calendars.go_online(target_first);

            let context = format!("{online} {target_first} {edit_first}");
            let expected = found(&[(TEAM, "Board", "CAL2")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            assert_eq!(calendars.events()[0]["description"], "New", "{context}");
        }
    }
}

#[test]
fn a_moved_series_keeps_the_occurrences_of_another_client() {
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(series());
        let patch = json!({
            "title": "Newer",
            "recurrenceRule/count": 8,
            "recurrenceOverrides/2026-12-31T10:00:00/title": "Swim",
            "recurrenceOverrides/2027-01-01T10:00:00": {"title": "Rest"},
        });
        calendars.change_unseen(online, patch);

        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.go_online(target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let expected = found(&[(TEAM, "Newer", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{context}");
        let event = calendars.events().remove(0);
        assert_eq!(event["recurrenceRule"]["count"], 8, "{context}");
        let overrides = event["recurrenceOverrides"].clone();
        let expected = json!({
            "2026-12-29T10:00:00": {"title": "Sauna", "example.com:room": "7"},
            "2026-12-30T10:00:00": {"excluded": true},
            "2026-12-31T10:00:00": {"title": "Swim"},
            "2027-01-01T10:00:00": {"title": "Rest"},
        });
        assert_eq!(overrides, expected, "{context}");
    }
}

/// The user changed an occurrence offline, and then moves the series.
#[test]
fn a_moved_series_keeps_an_offline_change_of_an_occurrence() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(series());
        calendars.change_unseen(true, json!({"title": "Newer"}));
        let rows = calendars.from.backend.cached_components();
        let run = rows.values().find(|text| text.contains("SUMMARY:Run"));
        let edited = run.unwrap().replace("SUMMARY:Run", "SUMMARY:Walk");
        calendars
            .from
            .save(&edited, Some(E_CAL_OBJ_MOD_THIS))
            .unwrap();

        put(&calendars.from, &calendars.to, ID, false, str::to_owned).unwrap();
        calendars.from.remove(ID);
        calendars.go_online(target_first);

        let expected = found(&[(TEAM, "Newer", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        let overrides = calendars.events()[0]["recurrenceOverrides"].clone();
        assert_eq!(overrides["2026-12-31T10:00:00"]["title"], "Walk");
        assert_eq!(overrides["2026-12-29T10:00:00"]["title"], "Sauna");
    }
}

#[test]
fn two_offline_moves_keep_the_change_of_another_client() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let third = calendars.from.third_calendar();
        files_beside_the_database(&third);
        calendars.change_unseen(false, json!({"title": "Newer"}));
        third.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let row = row_of(&calendars.to);

        move_event(&calendars.to, &third, &row).unwrap();
        if target_first {
            third.set_online(true);
        }
        calendars.go_online(true);
        third.set_online(true);
        third.upload_and_refresh();

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Newer", "CAL3")]));
    }
}

/// The old row of the first calendar has an older version of the event than the one that moves.
#[test]
fn an_event_that_moves_to_an_older_row_keeps_the_change_of_another_client() {
    for more in [json!({}), series()] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(more.clone());
            calendars.from.set_online(false);
            calendars.move_on_the_server();
            calendars.change_on_the_server(json!({"title": "Newer"}));
            calendars.to.upload_and_refresh();
            calendars.to.set_online(false);
            calendars.change_on_the_server(json!({"title": "Newest"}));

            move_event(&calendars.to, &calendars.from, ID).unwrap();
            calendars.go_online(target_first);

            let expected = found(&[(TEAM, "Newest", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{target_first}");
            assert_eq!(calendars.from.notices(), [""; 0], "{target_first}");
        }
    }
}

/// The user and another client both change the title. As for each edit, EDS lets the user win
/// online, and the server when it uploads an offline change.
#[test]
fn a_move_with_a_conflict_keeps_the_event() {
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(json!({}));
        calendars.change_unseen(online, json!({"title": "Newer"}));

        put(&calendars.from, &calendars.to, ID, false, edit).unwrap();
        calendars.from.remove(ID);
        calendars.go_online(target_first);

        let title = if online { "Board" } else { "Newer" };
        let expected = found(&[(TEAM, title, "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{online} {target_first}");
        assert_eq!(calendars.to.notices(), [""; 0], "{online} {target_first}");
    }
}

/// Both accounts have the meeting, with a different title and id. The user moves it.
#[test]
fn an_event_of_another_account_brings_no_base() {
    for online in [true, false] {
        let from = Fixture::start();
        let to = Fixture::start();
        [&from, &to].into_iter().for_each(files_beside_the_database);
        let add = |calendar: &Fixture, uid: &str, title: &str| {
            let id = calendar.calendar_id.clone();
            let mut event = CalendarEvent::simple(id, title, "2026-12-28T10:00:00", "PT1H");
            event.uid = Some(uid.to_owned());
            calendar.create(&event)
        };
        assert_eq!(add(&from, TEAM, "My title").as_str(), ID);
        // The id of the moved event is the id of a different event here.
        assert_eq!(add(&to, "lunch@example.com", "Lunch").as_str(), ID);
        add(&to, TEAM, "Team");
        for calendar in [&from, &to] {
            calendar.upload_and_refresh();
            calendar.set_online(online);
        }

        let moved = put(&from, &to, ID, false, str::to_owned);
        to.set_online(true);
        to.upload_and_refresh();

        let titles = to.titles();
        let kept = titles.iter().any(|(_, title)| title == "My title");
        let told = !to.notices().is_empty();
        assert!(
            moved.is_err() || kept || told,
            "online: {online}, {moved:?}, {titles:?}"
        );
    }
}

/// The occurrences come after the series, as edits. They are new in the other account.
#[test]
fn a_series_brings_its_occurrences_to_another_account() {
    for waits in [false, true] {
        for online in [true, false] {
            let calendars = Calendars::with_event(series());
            let other = Fixture::start();
            files_beside_the_database(&other);
            other.upload_and_refresh();
            other.set_online(online);
            let (from, row) = if waits {
                calendars.set_online(false);
                move_event(&calendars.from, &calendars.to, ID).unwrap();
                (&calendars.to, row_of(&calendars.to))
            } else {
                (&calendars.from, ID.to_owned())
            };

            put(from, &other, &row, false, str::to_owned).unwrap();
            other.set_online(true);
            other.upload_and_refresh();

            let context = format!("waits: {waits}, online: {online}");
            let titles = other.titles();
            assert_eq!(titles.len(), 1, "{context}: {titles:?}");
            let overrides = other.overrides(&titles[0].0);
            let titles = overrides
                .values()
                .filter_map(|value| value["title"].as_str());
            let titles: Vec<_> = titles.collect();
            assert_eq!(titles, ["Sauna", "Run"], "{context}: {overrides:?}");
        }
    }
}

/// Another client deleted the series, so the move makes a new one.
#[test]
fn a_moved_series_that_is_gone_keeps_its_occurrences() {
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(series());
        calendars.from.set_online(false);
        calendars.to.set_online(online);
        let (client, server) = (&calendars.from.client, &calendars.from.server);
        let id = jmap_proto::Id::from(ID);
        client.event_destroy(&server.account_id(), &id).unwrap();

        put(&calendars.from, &calendars.to, ID, false, str::to_owned).unwrap();
        calendars.from.remove(ID);
        calendars.go_online(target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let events = calendars.events();
        assert_eq!(events.len(), 1, "{context}: {events:?}");
        let overrides = &events[0]["recurrenceOverrides"];
        let title = |date: &str| overrides[date]["title"].as_str();
        assert_eq!(
            title("2026-12-29T10:00:00"),
            Some("Sauna"),
            "{context}: {overrides}"
        );
        assert_eq!(
            title("2026-12-31T10:00:00"),
            Some("Run"),
            "{context}: {overrides}"
        );
    }
}

impl Calendars {
    /// The user moves the event while the first calendar is offline, and the second calendar
    /// uploads its part. Then another client takes the event out of the second calendar.
    fn move_and_take_back(&self, both_offline: bool) {
        self.from.set_online(false);
        self.to.set_online(!both_offline);
        move_event(&self.from, &self.to, ID).unwrap();
        self.to.set_online(true);
        let both = found(&[(TEAM, "Team", "CAL1+CAL2")]);
        assert_eq!(self.on_server(), both);
        let (client, server) = (&self.from.client, &self.from.server);
        let patch = json!({"calendarIds": {"CAL1": true}});
        client
            .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
            .unwrap();
    }
}

/// The deletion in the first calendar still waits, but it is one half of a move only.
#[test]
fn an_event_that_another_client_takes_back_stays() {
    for more in [json!({}), series()] {
        for (both_offline, refresh) in [(true, true), (true, false), (false, true)] {
            let calendars = Calendars::with_event(more.clone());
            calendars.move_and_take_back(both_offline);
            if refresh {
                calendars.to.upload_and_refresh();
                assert_eq!(calendars.rows()[1], 0);
            }

            calendars.go_online(false);

            let context = format!("{both_offline} {refresh}");
            let expected = found(&[(TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            assert!(get(&calendars.from, ID).is_some(), "{context}");
            assert!(get(&calendars.to, ID).is_none(), "{context}");
            assert_eq!(calendars.from.notices(), [""; 0], "{context}");
            // The move is over, so the user can delete the event.
            calendars.from.remove(ID);
            assert_eq!(calendars.on_server(), [], "{context}");
        }
    }
}

/// The user deletes the event in its new calendar, so it does not stay in the old one.
#[test]
fn an_event_that_the_user_deletes_after_its_move_goes() {
    for (offline, target_first) in [(false, true), (true, true), (true, false)] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        calendars.to.set_online(true);
        calendars.to.upload_and_refresh();
        calendars.to.set_online(!offline);

        let row = row_of(&calendars.to);
        calendars.to.remove(&row);
        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), [], "{offline} {target_first}");
        assert_eq!(calendars.rows(), [0, 0], "{offline} {target_first}");
    }
}

/// The second calendar did not refresh yet, so the user can still delete the event there.
#[test]
fn an_event_that_the_user_deletes_after_it_was_taken_back_goes() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.move_and_take_back(true);
        calendars.to.set_online(false);
        calendars.to.remove(ID);

        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), [], "{target_first}");
        assert_eq!(calendars.rows(), [0, 0], "{target_first}");
    }
}

/// As above, but the event moved to a row that its new calendar still had from before.
#[test]
fn an_event_that_another_client_takes_back_from_an_old_row_stays() {
    let calendars = Calendars::with_event(json!({}));
    calendars.from.set_online(false);
    calendars.move_on_the_server();
    calendars.to.upload_and_refresh();
    calendars.to.set_online(false);
    move_event(&calendars.to, &calendars.from, ID).unwrap();
    calendars.from.set_online(true);
    let both = found(&[(TEAM, "Team", "CAL1+CAL2")]);
    assert_eq!(calendars.on_server(), both);
    calendars.move_on_the_server();

    calendars.go_online(false);

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
    assert!(get(&calendars.from, ID).is_none());
    assert!(get(&calendars.to, ID).is_some());
}

/// The note of an earlier move does not change a later deletion.
#[test]
fn an_event_that_moved_and_came_back_can_be_deleted_offline() {
    let calendars = Calendars::with_event(json!({}));
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.go_online(true);
    let (client, server) = (&calendars.from.client, &calendars.from.server);
    let patch = json!({"calendarIds": {"CAL1": true}});
    client
        .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
        .unwrap();
    calendars.go_online(true);
    assert_eq!(calendars.rows(), [1, 0]);

    calendars.from.set_online(false);
    calendars.from.remove(ID);
    calendars.go_online(false);

    assert_eq!(calendars.on_server(), []);
}

/// As above, but the second calendar did not refresh yet, so its note is still there.
#[test]
fn an_event_that_moved_and_came_back_can_be_deleted_online() {
    let calendars = Calendars::with_event(json!({}));
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.to.set_online(false);
    let (client, server) = (&calendars.from.client, &calendars.from.server);
    let patch = json!({"calendarIds": {"CAL1": true}});
    client
        .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
        .unwrap();
    calendars.from.upload_and_refresh();

    calendars.from.remove(ID);

    assert_eq!(calendars.on_server(), []);
}

/// Another client moves the event back to the first calendar.
fn back_in_the_first(calendars: &Calendars) {
    let (client, server) = (&calendars.from.client, &calendars.from.server);
    let patch = json!({"calendarIds": {"CAL1": true}});
    client
        .event_update(&server.account_id(), &jmap_proto::Id::from(ID), patch)
        .unwrap();
}

/// The move is over. The second calendar is closed, so its note is still there.
#[test]
fn an_event_that_moved_and_came_back_can_be_deleted_offline_beside_a_closed_calendar() {
    let calendars = Calendars::with_event(json!({}));
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.to.set_online(false);
    back_in_the_first(&calendars);
    calendars.from.upload_and_refresh();
    assert!(get(&calendars.from, ID).is_some());

    calendars.from.set_online(false);
    calendars.from.remove(ID);
    calendars.from.set_online(true);
    calendars.from.upload_and_refresh();

    assert_eq!(calendars.on_server(), []);
}

/// As above, after a deletion that waited and then did nothing.
#[test]
fn an_event_that_was_taken_back_can_be_deleted_offline_beside_a_closed_calendar() {
    let calendars = Calendars::with_event(json!({}));
    calendars.move_and_take_back(true);
    calendars.to.set_online(false);
    calendars.from.set_online(true);
    calendars.from.upload_and_refresh();
    assert!(get(&calendars.from, ID).is_some());

    calendars.from.set_online(false);
    calendars.from.remove(ID);
    calendars.from.set_online(true);
    calendars.from.upload_and_refresh();

    assert_eq!(calendars.on_server(), []);
}

/// Two calendars wait to delete the event. The end of one deletion keeps the note for the other.
#[test]
fn an_event_that_moves_from_two_calendars_and_is_taken_back_stays() {
    let calendars = Calendars::with_event(json!({}));
    let third = calendars.from.third_calendar();
    files_beside_the_database(&third);
    let server = &calendars.from.server;
    let id = jmap_proto::Id::from(ID);
    third
        .client
        .event_update(&server.account_id(), &id, json!({"calendarIds/CAL3": true}))
        .unwrap();
    third.upload_and_refresh();
    calendars.from.set_online(false);
    third.set_online(false);
    move_event(&calendars.from, &calendars.to, ID).unwrap();
    move_event(&third, &calendars.to, ID).unwrap();

    third.set_online(true);
    third.upload_and_refresh();
    let both = found(&[(TEAM, "Team", "CAL1+CAL2")]);
    assert_eq!(calendars.on_server(), both);
    back_in_the_first(&calendars);
    calendars.from.set_online(true);
    calendars.from.upload_and_refresh();

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
}

/// Does what Paste of Evolution does with the texts of an event: it only gives a new `UID`.
fn paste(texts: &[String], to: &Fixture) {
    for (index, text) in texts.iter().enumerate() {
        let text = text.replace(&format!("\nUID:{ID}\r"), &format!("\nUID:{FRESH}\r"));
        let scope = (index > 0).then_some(E_CAL_OBJ_MOD_THIS);
        to.save(&text, scope).unwrap();
    }
}

fn texts_of(calendar: &Fixture) -> Vec<String> {
    let rows = calendar.backend.cached_components();
    rows.into_values().collect()
}

/// Pastes the event in the first calendar, whose deletion of the original waits.
fn paste_back_and_edit(calendars: &Calendars) {
    paste(&texts_of(&calendars.to), &calendars.from);
    let copies = calendars.from.backend.cached_components();
    let copy = copies.values().find(|text| !text.contains("RECURRENCE-ID"));
    let edited = copy.unwrap().replace("SUMMARY:Team", "SUMMARY:Board");
    calendars.from.modify_all(&edited).unwrap();
}

/// The second calendar is online, so it sent its half of the move already.
#[test]
fn a_copy_back_after_half_of_the_move_is_a_new_event() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        let calendars = Calendars::with_event(more);
        calendars.from.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();

        paste_back_and_edit(&calendars);
        calendars.go_online(false);

        let expected = found(&[(FRESH, "Board", "CAL1"), (TEAM, "Team", "CAL2")]);
        assert_eq!(calendars.on_server(), expected);
        assert_eq!(calendars.rows(), [rows, rows]);
    }
}

/// The user deletes the event in one of its two calendars, and copies it back from the other one.
#[test]
fn a_copy_from_the_other_calendar_of_a_deleted_event_is_a_new_event() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        for (online, target_first) in WAYS {
            let calendars = Calendars::with_event(more.clone());
            calendars.change_on_the_server(json!({"calendarIds": {"CAL1": true, "CAL2": true}}));
            calendars.go_online(true);
            assert_eq!(calendars.rows(), [rows, rows]);
            calendars.from.set_online(false);
            calendars.to.set_online(online);
            calendars.from.remove(ID);

            paste_back_and_edit(&calendars);
            calendars.go_online(target_first);

            let context = format!("online: {online}, target first: {target_first}");
            let expected = found(&[(FRESH, "Board", "CAL1"), (TEAM, "Team", "CAL2")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            assert_eq!(calendars.rows(), [rows, rows], "{context}");
        }
    }
}

/// The user cuts the event from both of its calendars and pastes it. It is still the same event.
#[test]
fn a_pasted_event_that_both_calendars_deleted_stays_the_same_event() {
    for target_first in [true, false] {
        // Another account shows a different event with the same id.
        let _other = Calendars::with_event(json!({}));
        let calendars = Calendars::with_event(json!({"example.com:room": "7"}));
        calendars.change_on_the_server(json!({"calendarIds": {"CAL1": true, "CAL2": true}}));
        calendars.go_online(true);
        calendars.set_online(false);
        let clipboard = texts_of(&calendars.to);
        calendars.from.remove(ID);
        calendars.to.remove(ID);

        paste(&clipboard, &calendars.from);
        calendars.go_online(target_first);

        let expected = found(&[(TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.events()[0]["example.com:room"], "7");
        assert_eq!(calendars.rows(), [1, 0], "{target_first}");
    }
}

/// The user deletes the event in one of its two calendars, and then imports its file there. The
/// file has the uid of the event, so it is the same event.
#[test]
fn an_import_of_a_deleted_event_brings_the_same_event_back() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.change_on_the_server(json!({"calendarIds": {"CAL1": true, "CAL2": true}}));
        calendars.go_online(true);
        calendars.from.set_online(false);
        let file = texts_of(&calendars.to)[0].replace("\nUID:CE1\r", "\nUID:team@example.com\r");
        calendars.from.remove(ID);

        calendars.from.save(&file, None).unwrap();
        calendars.go_online(target_first);

        let expected = found(&[(TEAM, "Team", "CAL1+CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [1, 1], "{target_first}");
    }
}

/// A second `UID` that Evolution gives to a copy.
const SECOND: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// Copies the row `uid` of `from` as Paste of Evolution does, and gives the copy the `UID` `new`.
fn copy_row(from: &Fixture, to: &Fixture, uid: &str, new: &str) {
    let rows = from.backend.cached_components();
    let texts = rows.iter().filter(|(key, _)| key.starts_with(uid));
    for (index, (_, text)) in texts.enumerate() {
        let text = text.replace(&format!("\nUID:{uid}\r"), &format!("\nUID:{new}\r"));
        let scope = (index > 0).then_some(E_CAL_OBJ_MOD_THIS);
        to.save(&text, scope).unwrap();
    }
}

/// Asserts that each event has its three changed occurrences, if `rows` shows a series.
fn assert_occurrences(calendars: &Calendars, rows: usize) {
    for event in calendars.events() {
        let overrides = event["recurrenceOverrides"].as_object();
        assert_eq!(overrides.map_or(0, |map| map.len()), 3 * (rows / 3));
    }
}

/// The copy of a copy must not take the uid of the copy that waits in the other calendar.
#[test]
fn a_copy_of_a_waiting_copy_is_a_new_event() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(more.clone());
            calendars.set_online(false);
            copy_row(&calendars.from, &calendars.from, ID, FRESH);

            copy_row(&calendars.from, &calendars.to, FRESH, SECOND);
            calendars.go_online(target_first);

            let expected = found(&[
                (FRESH, "Team", "CAL1"),
                (SECOND, "Team", "CAL2"),
                (TEAM, "Team", "CAL1"),
            ]);
            assert_eq!(calendars.on_server(), expected, "{target_first}");
            assert_eq!(calendars.rows(), [2 * rows, rows]);
            assert_eq!(calendars.to.notices(), [""; 0]);
            assert_eq!(calendars.from.notices(), [""; 0]);
            assert_occurrences(&calendars, rows);
        }
    }
}

/// The event moved here from another calendar and waits. Its second copy must not move it.
#[test]
fn a_second_copy_of_a_waiting_move_does_not_move_the_event() {
    for (more, rows) in [(json!({}), 1), (series(), 3)] {
        for order in [[0, 1, 2], [0, 2, 1], [2, 1, 0], [1, 2, 0]] {
            let calendars = Calendars::with_event(more.clone());
            let third = calendars.from.third_calendar();
            files_beside_the_database(&third);
            third.upload_and_refresh();
            calendars.set_online(false);
            third.set_online(false);
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            let row = row_of(&calendars.to);

            copy_row(&calendars.to, &third, &row, FRESH);
            copy_row(&calendars.to, &third, &row, SECOND);
            for index in order {
                [&calendars.from, &calendars.to, &third][index].set_online(true);
            }
            calendars.go_online(true);
            third.upload_and_refresh();

            let expected = found(&[
                (FRESH, "Team", "CAL3"),
                (SECOND, "Team", "CAL3"),
                (TEAM, "Team", "CAL2"),
            ]);
            assert_eq!(calendars.on_server(), expected, "{order:?}");
            assert_eq!(calendars.rows(), [0, rows], "{order:?}");
            assert_occurrences(&calendars, rows);
        }
    }
}

/// The user moves an event, copies it back, and then moves it back too.
#[test]
fn an_event_that_moves_back_beside_its_copy_is_the_same_event() {
    for (more, rows) in [(json!({"example.com:room": "7"}), 1), (series(), 3)] {
        for target_first in [true, false] {
            let calendars = Calendars::with_event(more.clone());
            calendars.set_online(false);
            move_event(&calendars.from, &calendars.to, ID).unwrap();
            let row = row_of(&calendars.to);
            copy_row(&calendars.to, &calendars.from, &row, FRESH);

            move_event(&calendars.to, &calendars.from, &row).unwrap();
            assert_eq!(calendars.rows(), [2 * rows, 0]);
            calendars.go_online(target_first);

            let expected = found(&[(FRESH, "Team", "CAL1"), (TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{target_first}");
            assert_eq!(calendars.rows(), [2 * rows, 0]);
            assert_eq!(calendars.from.notices(), [""; 0]);
            assert_occurrences(&calendars, rows);
            let events = calendars.events();
            let event = events.iter().find(|event| event["id"] == ID).unwrap();
            assert_eq!(event["uid"], TEAM);
            assert_eq!(event.get("example.com:room"), more.get("example.com:room"));
        }
    }
}

/// The same for an event from a file, which waits with the uid of the file.
#[test]
fn a_copy_of_a_waiting_import_is_a_new_event() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let file = texts_of(&calendars.from)[0]
            .replace(
                "\nX-JMAP-UID:team@example.com\r",
                "\nX-JMAP-UID:file@example.com\r",
            )
            .replace("\nUID:CE1\r", "\nUID:file@example.com\r")
            .replace("SUMMARY:Team", "SUMMARY:File");
        calendars.set_online(false);
        calendars.from.save(&file, None).unwrap();

        copy_row(&calendars.from, &calendars.to, "file@example.com", FRESH);
        calendars.go_online(target_first);

        let expected = found(&[
            (FRESH, "File", "CAL2"),
            ("file@example.com", "File", "CAL1"),
            (TEAM, "Team", "CAL1"),
        ]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [2, 1]);
        assert_eq!(calendars.from.notices(), [""; 0]);
    }
}

/// The move of a waiting copy must not change the original in the calendar.
#[test]
fn a_waiting_copy_that_moves_to_its_original_stays_a_second_event() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);
        copy_row(&calendars.from, &calendars.to, ID, FRESH);
        let edited = texts_of(&calendars.to)[0].replace("SUMMARY:Team", "SUMMARY:Board");
        calendars.to.modify_all(&edited).unwrap();

        move_event(&calendars.to, &calendars.from, &row_of(&calendars.to)).unwrap();
        calendars.go_online(target_first);

        let mut titles: Vec<_> = calendars
            .from
            .titles()
            .into_iter()
            .map(|row| row.1)
            .collect();
        titles.sort();
        assert_eq!(titles, ["Board", "Team"]);
        assert_eq!(calendars.on_server().len(), 2);
        assert_eq!(calendars.rows(), [2, 0]);
    }
}

impl Calendars {
    /// The first calendar is offline and has a new event and also its copy `CE2` from the
    /// server, because the answer to the create got lost.
    fn with_event_and_server_copy() -> Self {
        let calendars = Self::with_event(json!({}));
        calendars.set_online(false);
        let (from, faults) = (&calendars.from, &calendars.from.refusal);
        let rows = from.backend.cached_components();
        let old = rows.values().next().unwrap();
        let new = old.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
        from.save(&new, None).unwrap();
        *faults.unanswered.lock().unwrap() = Some(r#""create":{"#.to_owned());
        *faults.goes_down.lock().unwrap() = true;
        from.set_online(true);
        *faults.unanswered.lock().unwrap() = None;
        *faults.is_down.lock().unwrap() = false;
        from.backend.refresh();
        calendars.set_online(false);
        assert_eq!(from.backend.cached_components().len(), 3);
        calendars
    }
}

#[test]
fn a_new_event_stays_when_the_user_deletes_its_server_copy() {
    for edits_first in [true, false] {
        let calendars = Calendars::with_event_and_server_copy();
        let edit = || {
            let rows = calendars.from.backend.cached_components();
            let row = rows
                .iter()
                .find(|(key, _)| key.starts_with(FRESH))
                .unwrap()
                .1;
            let edited = row.replace("SUMMARY:Team", "SUMMARY:Board");
            calendars.from.modify_all(&edited).unwrap();
        };
        if edits_first {
            edit();
        }
        calendars.from.remove("CE2");
        if !edits_first {
            edit();
        }

        calendars.go_online(true);

        let expected = found(&[(FRESH, "Board", "CAL1"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{edits_first}");
        assert_eq!(calendars.rows(), [2, 0]);
    }
}

#[test]
fn a_new_event_stays_when_its_server_copy_moves_away_and_back() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event_and_server_copy();
        move_event(&calendars.from, &calendars.to, "CE2").unwrap();
        move_event(&calendars.to, &calendars.from, &row_of(&calendars.to)).unwrap();

        calendars.go_online(target_first);

        let expected = found(&[(FRESH, "Team", "CAL1"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [2, 0]);
    }
}

/// Loses the answers of a calendar.
trait LoseAnswers {
    /// Uploads a new event. The server creates it, but no answer arrives from then on.
    fn lose_the_create(&self);
}

impl LoseAnswers for Fixture {
    fn lose_the_create(&self) {
        let faults = &self.refusal;
        *faults.unanswered.lock().unwrap() = Some(r#""create":{"#.to_owned());
        *faults.goes_down.lock().unwrap() = true;
        self.set_online(true);
        *faults.unanswered.lock().unwrap() = None;
        self.set_online(false);
        *faults.is_down.lock().unwrap() = false;
    }
}

impl Calendars {
    /// The first calendar has a new event with the text `text`. See [`Self::add_unanswered_event`].
    fn with_unanswered_event(text: Edit) -> Self {
        let calendars = Self::with_event(json!({"description": "Old"}));
        calendars.add_unanswered_event(text);
        calendars
    }

    /// Goes offline and adds a new event to the first calendar. The server has it as `CE2`,
    /// but its answer got lost, so no row shows that.
    fn add_unanswered_event(&self, text: Edit) {
        self.set_online(false);
        let rows = self.from.backend.cached_components();
        let old = rows.values().next().unwrap();
        // The text of a new event has nothing from the server.
        let lines = old.split_inclusive('\n');
        let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
        let new = text(&own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}")));
        self.from.save(&new, None).unwrap();
        self.from.lose_the_create();
        assert_eq!(self.from.backend.cached_components().len(), 2);
        assert_eq!(self.on_server().len(), 2);
    }

    /// Another client writes a description to the new event.
    fn describe_fresh(&self) {
        let (client, server) = (&self.from.client, &self.from.server);
        let id = jmap_proto::Id::from("CE2");
        let patch = json!({"description": "New"});
        client
            .event_update(&server.account_id(), &id, patch)
            .unwrap();
    }

    fn forget_messages(&self) {
        let server = &self.from.server;
        server.with_account_mut(server.account_id(), |account| {
            account.scheduling_outbox.clear();
        });
    }

    /// The event with the uid `FRESH` on the server.
    fn fresh(&self) -> Value {
        let mut events = self.events();
        events.retain(|event| event["uid"] == FRESH);
        assert_eq!(events.len(), 1);
        events.remove(0)
    }
}

#[test]
fn a_new_event_with_no_answer_moves_as_the_same_event() {
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_unanswered_event(str::to_owned);
        let notices = calendars.from.notices().len();
        calendars.describe_fresh();
        calendars.to.set_online(online);

        put(&calendars.from, &calendars.to, FRESH, false, edit).unwrap();
        calendars.from.remove(FRESH);
        calendars.go_online(target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let expected = found(&[(FRESH, "Board", "CAL2"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{context}");
        assert_eq!(calendars.fresh()["id"], "CE2", "{context}");
        assert_eq!(calendars.fresh()["description"], "New", "{context}");
        assert_eq!(calendars.rows(), [1, 1], "{context}");
        assert_eq!(calendars.to.notices(), [""; 0], "{context}");
        assert_eq!(calendars.from.notices().len(), notices, "{context}");
    }
}

/// The deletion in the calendar between the two must not stop the move.
#[test]
fn a_new_event_with_no_answer_moves_two_times_or_back() {
    for goes_back in [false, true] {
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            let calendars = Calendars::with_unanswered_event(str::to_owned);
            let third = calendars.from.third_calendar();
            files_beside_the_database(&third);
            third.set_online(false);
            calendars.describe_fresh();

            move_event(&calendars.from, &calendars.to, FRESH).unwrap();
            let last = if goes_back { &calendars.from } else { &third };
            move_event(&calendars.to, last, FRESH).unwrap();
            let all = [&calendars.from, &calendars.to, &third];
            for calendar in order.map(|index| all[index]) {
                calendar.set_online(true);
            }
            for calendar in all {
                calendar.upload_and_refresh();
            }

            let context = format!("back: {goes_back}, order: {order:?}");
            let place = if goes_back { "CAL1" } else { "CAL3" };
            let expected = found(&[(FRESH, "Team", place), (TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            assert_eq!(calendars.fresh()["description"], "New", "{context}");
            assert_eq!(calendars.rows(), [1 + usize::from(goes_back), 0]);
        }
    }
}

#[test]
fn a_new_event_with_no_answer_can_be_deleted_after_its_move() {
    for target_first in [true, false] {
        let calendars = Calendars::with_unanswered_event(str::to_owned);
        move_event(&calendars.from, &calendars.to, FRESH).unwrap();

        calendars.to.remove(FRESH);
        calendars.go_online(target_first);

        let expected = found(&[(TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.rows(), [1, 0]);
    }
}

#[test]
fn a_copy_of_a_new_event_with_no_answer_is_a_second_event() {
    let other = "76543210fedcba9876543210fedcba9876543210";
    for has_moved in [false, true] {
        for target_first in [true, false] {
            let calendars = Calendars::with_unanswered_event(str::to_owned);
            let mut from = &calendars.from;
            if has_moved {
                move_event(from, &calendars.to, FRESH).unwrap();
                from = &calendars.to;
            }

            copy_row(from, &calendars.to, FRESH, other);
            calendars.go_online(target_first);

            let place = if has_moved { "CAL2" } else { "CAL1" };
            let expected = [
                (FRESH, "Team", place),
                (other, "Team", "CAL2"),
                (TEAM, "Team", "CAL1"),
            ];
            let context = format!("moved: {has_moved}, target first: {target_first}");
            assert_eq!(calendars.on_server(), found(&expected), "{context}");
        }
    }
}

#[test]
fn a_copy_with_no_answer_moves_as_the_same_event() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let third = calendars.from.third_calendar();
        files_beside_the_database(&third);
        calendars.set_online(false);
        third.set_online(false);
        copy_event(&calendars.from, &calendars.to).unwrap();
        calendars.to.lose_the_create();
        calendars.describe_fresh();

        move_event(&calendars.to, &third, &row_of(&calendars.to)).unwrap();
        if target_first {
            third.set_online(true);
        }
        calendars.go_online(target_first);
        third.set_online(true);

        let expected = found(&[(FRESH, "Team", "CAL3"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.fresh()["description"], "New", "{target_first}");
    }
}

#[test]
fn a_new_meeting_with_no_answer_moves_with_no_message() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(meeting("mailto:alice@example.com"));
        calendars.schedule();
        calendars.add_unanswered_event(str::to_owned);
        calendars.forget_messages();

        move_event(&calendars.from, &calendars.to, FRESH).unwrap();
        calendars.go_online(target_first);

        assert_eq!(calendars.messages(), [], "{target_first}");
        assert_eq!(calendars.fresh()["calendarIds"], json!({"CAL2": true}));
    }
}

/// The second calendar sends the event again, because another client deleted it. Then only
/// that text tells what the user changed since.
#[test]
fn a_moved_event_with_no_second_answer_keeps_the_last_title() {
    let calendars = Calendars::with_unanswered_event(str::to_owned);
    let (client, server) = (&calendars.from.client, &calendars.from.server);
    let id = jmap_proto::Id::from("CE2");
    client.event_destroy(&server.account_id(), &id).unwrap();
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    put(&calendars.from, &calendars.to, FRESH, false, edit).unwrap();
    calendars.from.remove(FRESH);
    calendars.to.lose_the_create();
    assert_eq!(calendars.fresh()["title"], "Board");

    let rows = calendars.to.backend.cached_components();
    let row = rows.values().next().unwrap();
    let back = row.replace("SUMMARY:Board", "SUMMARY:Team");
    calendars.to.modify_all(&back).unwrap();
    calendars.go_online(true);

    let expected = found(&[(FRESH, "Team", "CAL2"), (TEAM, "Team", "CAL1")]);
    assert_eq!(calendars.on_server(), expected);
}

#[test]
fn a_copy_with_no_answer_moves_beside_its_original() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        calendars.set_online(false);
        copy_event(&calendars.from, &calendars.to).unwrap();
        calendars.to.lose_the_create();
        calendars.describe_fresh();

        move_event(&calendars.to, &calendars.from, &row_of(&calendars.to)).unwrap();
        calendars.go_online(!target_first);

        let expected = found(&[(FRESH, "Team", "CAL1"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{target_first}");
        assert_eq!(calendars.fresh()["description"], "New", "{target_first}");
        assert_eq!(calendars.rows(), [2, 0]);
    }
}

/// The server deleted the original, but its answer got lost. The copy then takes the row of
/// the waiting deletion.
#[test]
fn a_copy_that_takes_the_place_of_its_deleted_original_stays() {
    let mut wrong = Vec::new();
    for is_series in [false, true] {
        for first in [true, false] {
            for landed in [true, false] {
                let more = if is_series { series() } else { json!({}) };
                let calendars = Calendars::with_event(more);
                calendars.set_online(false);
                copy_event(&calendars.from, &calendars.to).unwrap();
                calendars.from.remove(ID);
                if landed {
                    let faults = &calendars.from.refusal;
                    *faults.unanswered.lock().unwrap() = Some(r#""destroy":["#.to_owned());
                    *faults.goes_down.lock().unwrap() = true;
                    calendars.from.set_online(true);
                    *faults.unanswered.lock().unwrap() = None;
                    calendars.from.set_online(false);
                    *faults.is_down.lock().unwrap() = false;
                    assert_eq!(calendars.on_server(), []);
                }

                move_event(&calendars.to, &calendars.from, &row_of(&calendars.to)).unwrap();
                calendars.go_online(first);

                let context = format!("series: {is_series}, {first}, landed: {landed}");
                let server = calendars.on_server();
                if server.len() != 1 || server[0].2 != "CAL1" {
                    wrong.push(format!(
                        "{context}: {server:?}, {:?}",
                        calendars.from.notices()
                    ));
                    continue;
                }
                let changed = calendars.events()[0]["recurrenceOverrides"].clone();
                let count = changed.as_object().map_or(0, |all| all.len());
                let shown = if is_series { 3 } else { 1 };
                if calendars.rows() != [shown, 0] || (is_series && count != 3) {
                    let rows = calendars.rows();
                    wrong.push(format!("{context}: {rows:?}, {changed}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The copy is a second event on the server, so it does not bring the original back.
#[test]
fn a_copy_with_no_answer_does_not_bring_its_deleted_original_back() {
    for is_series in [false, true] {
        for first in [true, false] {
            let more = if is_series { series() } else { json!({}) };
            let calendars = Calendars::with_event(more);
            calendars.set_online(false);
            copy_event(&calendars.from, &calendars.to).unwrap();
            calendars.from.remove(ID);
            calendars.to.lose_the_create();

            move_event(&calendars.to, &calendars.from, &row_of(&calendars.to)).unwrap();
            calendars.go_online(first);

            let context = format!("series: {is_series}, target first: {first}");
            let expected = found(&[(FRESH, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            let rows = if is_series { 3 } else { 1 };
            assert_eq!(calendars.rows(), [rows, 0], "{context}");
        }
    }
}

/// The event is a new series or a copy of one. Evolution gives the occurrences after the series.
#[test]
fn a_series_with_no_answer_moves_with_its_occurrences() {
    let edit: Edit = |text| text.replace("SUMMARY:Sauna", "SUMMARY:Bath");
    for is_copy in [false, true] {
        for (online, target_first) in WAYS {
            let calendars = Calendars::with_event(series());
            let third = calendars.from.third_calendar();
            files_beside_the_database(&third);
            calendars.set_online(false);
            third.set_online(false);
            if is_copy {
                copy_event(&calendars.from, &calendars.to).unwrap();
            } else {
                add_new_series(&calendars);
            }
            calendars.to.lose_the_create();
            let (client, server) = (&calendars.from.client, &calendars.from.server);
            let patch = json!({
                "description": "New",
                "recurrenceOverrides/2026-12-31T10:00:00/title": "Swim",
                "recurrenceOverrides/2027-01-01T10:00:00": {"title": "Rest"},
            });
            let id = jmap_proto::Id::from("CE2");
            client
                .event_update(&server.account_id(), &id, patch)
                .unwrap();

            third.set_online(online);
            let row = row_of(&calendars.to);
            put(&calendars.to, &third, &row, false, edit).unwrap();
            calendars.to.remove(&row);
            third.set_online(target_first);
            calendars.go_online(target_first);
            third.set_online(true);

            let context = format!("copy: {is_copy}, online: {online}, first: {target_first}");
            let expected = found(&[(FRESH, "Team", "CAL3"), (TEAM, "Team", "CAL1")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            let event = calendars.fresh();
            assert_eq!(event["description"], "New", "{context}");
            let overrides = &event["recurrenceOverrides"];
            let title = |day: &str| overrides[format!("{day}T10:00:00")]["title"].clone();
            let days = ["2026-12-29", "2026-12-31", "2027-01-01"];
            assert_eq!(days.map(title), ["Bath", "Swim", "Rest"], "{context}");
            assert_eq!(
                overrides["2026-12-30T10:00:00"],
                json!({"excluded": true}),
                "{context}"
            );
        }
    }
}

/// Adds the series of the first calendar to the second one, as a new event of the user.
fn add_new_series(calendars: &Calendars) {
    let rows = calendars.from.backend.cached_components();
    for (index, text) in rows.values().enumerate() {
        let lines = text.split_inclusive('\n');
        let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
        let new = own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
        let scope = (index > 0).then_some(E_CAL_OBJ_MOD_THIS);
        calendars.to.save(&new, scope).unwrap();
    }
}

/// The copy names its original, but an occurrence of the copy must not change it.
#[test]
fn a_copied_series_with_no_answer_moves_beside_its_original() {
    let edit: Edit = |text| text.replace("SUMMARY:Sauna", "SUMMARY:Bath");
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(series());
        calendars.set_online(false);
        copy_event(&calendars.from, &calendars.to).unwrap();
        calendars.to.lose_the_create();

        calendars.from.set_online(online);
        let row = row_of(&calendars.to);
        put(&calendars.to, &calendars.from, &row, false, edit).unwrap();
        calendars.to.remove(&row);
        calendars.go_online(!target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let expected = found(&[(FRESH, "Team", "CAL1"), (TEAM, "Team", "CAL1")]);
        assert_eq!(calendars.on_server(), expected, "{context}");
        for event in calendars.events() {
            let title = if event["uid"] == TEAM {
                "Sauna"
            } else {
                "Bath"
            };
            let overrides = &event["recurrenceOverrides"];
            assert_eq!(
                overrides["2026-12-29T10:00:00"]["title"], title,
                "{context}"
            );
        }
        assert_eq!(calendars.rows(), [6, 0], "{context}");
    }
}

/// The calendar between the two waits for its upload, so only the text knows the create.
#[test]
fn a_copied_series_with_no_answer_moves_two_times() {
    let edit: Edit = |text| text.replace("SUMMARY:Sauna", "SUMMARY:Bath");
    let calendars = Calendars::with_event(series());
    let third = calendars.from.third_calendar();
    files_beside_the_database(&third);
    calendars.set_online(false);
    third.set_online(false);
    copy_event(&calendars.from, &calendars.to).unwrap();
    calendars.to.lose_the_create();
    move_event(&calendars.to, &third, &row_of(&calendars.to)).unwrap();

    calendars.from.set_online(true);
    let row = row_of(&third);
    put(&third, &calendars.from, &row, false, edit).unwrap();
    third.remove(&row);
    calendars.go_online(true);
    third.set_online(true);

    let expected = found(&[(FRESH, "Team", "CAL1"), (TEAM, "Team", "CAL1")]);
    assert_eq!(calendars.on_server(), expected);
    for event in calendars.events() {
        let title = if event["uid"] == TEAM {
            "Sauna"
        } else {
            "Bath"
        };
        let overrides = &event["recurrenceOverrides"];
        assert_eq!(overrides["2026-12-29T10:00:00"]["title"], title);
    }
}

/// A refresh locks the cache and then reads the notes of the moves. A deletion of the user at
/// that time must not wait for the refresh while the refresh waits for the deletion.
#[test]
fn a_deletion_during_a_refresh_does_not_stop_the_calendar() {
    let calendars = Calendars::with_event(json!({}));
    let (locked, is_locked) = mpsc::channel();
    let (ended, ends) = mpsc::channel();
    // SAFETY: a live backend. The threads own the reference, and both end before this test.
    let cache = unsafe { e_cal_meta_backend_ref_cache(calendars.from.backend.raw) } as usize;

    let refresh_ended = ended.clone();
    thread::spawn(move || {
        // SAFETY: a live cache, which this thread unlocks again.
        unsafe {
            e_cache_lock(cache as *mut ECache, E_CACHE_LOCK_WRITE);
            locked.send(()).unwrap();
            thread::sleep(Duration::from_millis(300));
            waiting_moves::prune(cache as *mut ECache);
            e_cache_unlock(cache as *mut ECache, E_CACHE_UNLOCK_COMMIT);
        }
        refresh_ended.send(()).unwrap();
    });
    is_locked.recv().unwrap();
    thread::spawn(move || {
        // SAFETY: a live cache.
        unsafe {
            let ids = [ID.to_owned()];
            waiting_moves::note_deletions(cache as *mut ECache, "origin", "CAL1", ids);
        }
        ended.send(()).unwrap();
    });

    for _ in 0..2 {
        let end = ends.recv_timeout(Duration::from_secs(20));
        end.expect("the two threads wait for each other");
    }
    // SAFETY: the reference from above.
    unsafe { g_object_unref(cache as *mut GObject) };
}

/// What the user or another client does after the create with no answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Later {
    Nothing,
    /// The next try does not reach the server.
    Down,
    /// The server does not have the new event, as if the create did not arrive.
    Gone,
    /// The user edits the event offline.
    Edit,
    /// Another client writes a description to the new event.
    Describe,
    /// The user deletes the event offline.
    Delete,
    /// The user moves the event to the other calendar offline.
    Move,
    /// As `Describe`, then `Move`.
    DescribeAndMove,
}

/// The original of a copied or moved event is gone on the server, so the save creates the event
/// with the uid of the original, and gets no answer. The next try must find that event.
/// With `comes_back`, the event moves on to the calendar of the original first.
fn replace_the_original_with_no_answer(comes_back: bool) {
    let mut wrong = Vec::new();
    for is_series in [false, true] {
        for is_copy in [false, true] {
            for later in [
                Later::Nothing,
                Later::Down,
                Later::Gone,
                Later::Edit,
                Later::Describe,
                Later::Delete,
                Later::Move,
                Later::DescribeAndMove,
            ] {
                let moves = matches!(later, Later::Move | Later::DescribeAndMove);
                let describes = matches!(later, Later::Describe | Later::DescribeAndMove);
                let more = if is_series { series() } else { json!({}) };
                let calendars = Calendars::with_event(more);
                let (from, to) = (&calendars.from, &calendars.to);
                calendars.set_online(false);
                if is_copy {
                    copy_event(from, to).unwrap();
                    from.remove(ID);
                } else {
                    move_event(from, to, ID).unwrap();
                }
                let (client, id) = (&from.client, jmap_proto::Id::from(ID));
                let account = from.server.account_id();
                client.event_destroy(&account, &id).unwrap();
                let place = if comes_back { from } else { to };
                if comes_back {
                    move_event(to, from, &row_of(to)).unwrap();
                }
                place.lose_the_create();
                let made = calendars.on_server();
                let events = client.event_query(&account, Default::default());
                let new_id = events.unwrap().ids[0].clone();

                let row = row_of(place);
                if describes {
                    let patch = json!({"description": "New"});
                    client.event_update(&account, &new_id, patch).unwrap();
                }
                match later {
                    Later::Nothing | Later::Describe => {}
                    Later::Down => {
                        *place.refusal.is_down.lock().unwrap() = true;
                        place.set_online(true);
                        place.set_online(false);
                        *place.refusal.is_down.lock().unwrap() = false;
                    }
                    Later::Edit => {
                        let rows = place.backend.cached_components();
                        let text = rows
                            .iter()
                            .find(|(key, _)| key.trim_end() == row)
                            .unwrap()
                            .1;
                        let text = text.replace("SUMMARY:Team", "SUMMARY:Later");
                        place.save(&text, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
                    }
                    Later::Gone => client.event_destroy(&account, &new_id).unwrap(),
                    Later::Delete => place.remove(&row),
                    _ if comes_back => move_event(from, to, &row).unwrap(),
                    _ => move_event(to, from, &row).unwrap(),
                }
                for _ in 0..2 {
                    calendars.go_online(true);
                }

                let server = calendars.on_server();
                let shown = match (later, is_series) {
                    (Later::Delete, _) => 0,
                    (_, true) => 3,
                    (_, false) => 1,
                };
                let ends_in_first = comes_back != moves;
                let rows = if ends_in_first {
                    [shown, 0]
                } else {
                    [0, shown]
                };
                let title = if later == Later::Edit {
                    "Later"
                } else {
                    "Team"
                };
                let count = usize::from(later != Later::Delete);
                // A new id tells that the guests got a cancellation.
                let events = client.event_query(&account, Default::default());
                let ids = events.unwrap().ids;
                let is_same = matches!(later, Later::Gone | Later::Delete) || ids == [new_id];
                let is_right = is_same
                    && server.len() == count
                    && server.iter().all(|event| event.1 == title)
                    && server
                        .iter()
                        .all(|event| (event.2 == "CAL1") == ends_in_first)
                    && (!describes || calendars.events()[0]["description"] == "New")
                    && calendars.rows() == rows;
                if !is_right {
                    wrong.push(format!(
                        "series: {is_series}, copy: {is_copy}, back: {comes_back}, {later:?}: \
                             {made:?}, then {server:?}, {:?}, {:?}",
                        calendars.rows(),
                        place.notices()
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_copy_with_the_uid_of_its_original_and_no_answer_is_one_event() {
    replace_the_original_with_no_answer(false);
}

#[test]
fn an_event_that_comes_back_with_no_answer_is_one_event() {
    replace_the_original_with_no_answer(true);
}

impl Fixture {
    /// The calendar goes online for a moment. The server obeys the update, but its answer does
    /// not arrive. If `is_request`, the update does not arrive.
    fn lose_an_update(&self, is_request: bool) {
        let faults = &self.refusal;
        *faults.unanswered.lock().unwrap() = Some(r#""update":{"#.to_owned());
        *faults.goes_down.lock().unwrap() = true;
        *faults.is_down.lock().unwrap() = is_request;
        self.set_online(true);
        *faults.unanswered.lock().unwrap() = None;
        self.set_online(false);
        *faults.is_down.lock().unwrap() = false;
    }
}

impl Calendars {
    /// See [`Fixture::lose_an_update`], for the first calendar.
    fn lose_the_update(&self, is_request: bool) {
        self.from.lose_an_update(is_request);
    }

    /// Replaces the line `name` in the row of the first calendar that contains `row`.
    fn edit_line(&self, row: &str, name: &str, value: &str) {
        let rows = self.from.backend.cached_components();
        let text = rows.values().find(|text| text.contains(row)).unwrap();
        let text = text.replace("\r\n ", "");
        let old = text.lines().find(|line| line.starts_with(name)).unwrap();
        let scope = match text.contains("RECURRENCE-ID") {
            true => E_CAL_OBJ_MOD_THIS,
            false => E_CAL_OBJ_MOD_ALL,
        };
        let new = text.replace(old, &format!("{name}:{value}"));
        self.from.save(&new, Some(scope)).unwrap();
    }
}

impl Calendars {
    /// The user moves the event away and back offline, and it is gone on the server. The first
    /// calendar makes it again with the uid of the original, and gets no answer.
    fn with_event_that_came_back(more: Value) -> Self {
        let calendars = Self::with_event(more);
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.set_online(false);
        move_event(from, to, ID).unwrap();
        let account = from.server.account_id();
        from.client.event_destroy(&account, &ID.into()).unwrap();
        move_event(to, from, &row_of(to)).unwrap();
        from.lose_the_create();
        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL1")]));
        calendars
    }
}

/// The first edit then looks like a change of another client.
#[test]
fn a_second_offline_edit_after_a_lost_answer_reaches_the_server() {
    // The other steps are titles.
    const ANSWER: &str = "the answer is lost";
    const REQUEST: &str = "the request is lost";
    const REMOTE: &str = "another client";
    let cases: [(&[&str], &str); 11] = [
        (&["1", ANSWER, "2"], "2"),
        (&["1", ANSWER, "Team"], "Team"),
        (&["1", ANSWER, "1"], "1"),
        (&["1", ANSWER, "2", ANSWER, "Team"], "Team"),
        (&["1", ANSWER, "2", REQUEST, "3"], "3"),
        (&["1", ANSWER, "2", REQUEST, "Team"], "Team"),
        (&["1", REQUEST, "2"], "2"),
        // The server keeps the change of another client.
        (&["1", ANSWER, REMOTE, "2"], "Remote"),
        (&["1", ANSWER, REMOTE, "Team"], "Remote"),
        (&["1", REQUEST, REMOTE, "2"], "Remote"),
        (&["1", REQUEST, REMOTE, "Team"], "Remote"),
    ];
    for (steps, title) in cases {
        let calendars = Calendars::with_event(json!({"description": "Old"}));
        calendars.set_online(false);
        for step in steps {
            match *step {
                ANSWER => calendars.lose_the_update(false),
                REQUEST => calendars.lose_the_update(true),
                REMOTE => calendars.change_on_the_server(json!({"title": "Remote"})),
                title => calendars.edit_line("VEVENT", "SUMMARY", title),
            }
        }
        calendars.change_on_the_server(json!({"description": "New"}));

        calendars.go_online(true);

        let event = &calendars.events()[0];
        assert_eq!(event["title"], title, "{steps:?}");
        assert_eq!(event["description"], "New", "{steps:?}");
        assert_eq!(calendars.rows(), [1, 0], "{steps:?}");
    }
}

/// The server can have the property under a key that the text does not have.
#[test]
fn a_second_offline_edit_of_a_place_after_a_lost_answer_reaches_the_server() {
    for place in ["Garden", "Hall"] {
        let calendars = Calendars::with_event(json!({"locations": {"l": {"name": "Hall"}}}));
        calendars.set_online(false);
        calendars.edit_line("VEVENT", "LOCATION", "Roof");
        calendars.lose_the_update(false);
        calendars.edit_line("VEVENT", "LOCATION", place);

        calendars.go_online(true);

        let locations = &calendars.events()[0]["locations"];
        assert_eq!(*locations, json!({"l": {"name": place}}));
    }
}

#[test]
fn a_file_after_a_lost_answer_has_one_copy_and_can_go() {
    for (is_new_file, removes) in [(false, false), (true, false), (false, true)] {
        let calendars = Calendars::with_event(json!({}));
        let save = |change: &dyn Fn(&str) -> String| {
            let rows = calendars.from.backend.cached_components();
            let text = rows.values().next().unwrap().replace("\r\n ", "");
            let scope = Some(E_CAL_OBJ_MOD_ALL);
            calendars.from.save(&change(&text), scope).unwrap();
        };
        let add_file = |text: &str| {
            let file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;X-FILENAME=n.txt:b25l\r\nEND:VEVENT";
            text.replace("END:VEVENT", file)
        };
        let remove_file = |text: &str| -> String {
            let lines = text.split_inclusive('\n');
            lines.filter(|line| !line.starts_with("ATTACH")).collect()
        };
        if !is_new_file {
            save(&add_file);
        }
        calendars.set_online(false);
        calendars.edit_line("VEVENT", "SUMMARY", "1");
        if is_new_file {
            save(&add_file);
        }
        calendars.lose_the_update(false);
        calendars.edit_line("VEVENT", "SUMMARY", "2");
        if removes {
            save(&remove_file);
        }

        calendars.go_online(true);

        let event = &calendars.events()[0];
        assert_eq!(event["title"], "2");
        let links = event["links"].as_object().map_or(0, |links| links.len());
        assert_eq!(links, usize::from(!removes), "{is_new_file} {removes}");
    }
}

/// EDS gives the extra of the changed occurrence to the series.
#[test]
fn a_second_offline_edit_of_an_occurrence_after_a_lost_answer_reaches_the_server() {
    for title in ["Bath", "Sauna"] {
        let calendars = Calendars::with_event(series());
        calendars.set_online(false);
        calendars.edit_line("SUMMARY:Sauna", "SUMMARY", "Shower");
        calendars.lose_the_update(false);
        let swim = json!({"recurrenceOverrides/2026-12-31T10:00:00/title": "Swim"});
        calendars.change_on_the_server(swim);
        calendars.edit_line("SUMMARY:Shower", "SUMMARY", title);

        calendars.go_online(true);

        let expected = json!({
            "2026-12-29T10:00:00": {"title": title, "example.com:room": "7"},
            "2026-12-30T10:00:00": {"excluded": true},
            "2026-12-31T10:00:00": {"title": "Swim"},
        });
        assert_eq!(calendars.events()[0]["recurrenceOverrides"], expected);
    }
}

/// The editor shows the error, stays open and still has the old version as its base.
#[test]
fn an_online_edit_after_a_lost_answer_can_bring_the_old_text_back() {
    for refreshes in [false, true] {
        let calendars = Calendars::with_event(json!({}));
        let rows = calendars.from.backend.cached_components();
        let open = rows.values().next().unwrap();
        let faults = &calendars.from.refusal;
        *faults.unanswered.lock().unwrap() = Some(r#""update":{"#.to_owned());
        let edited = open.replace("SUMMARY:Team", "SUMMARY:Board");
        let failure = calendars.from.save(&edited, Some(E_CAL_OBJ_MOD_ALL));
        failure.expect_err("the answer is lost");
        *faults.unanswered.lock().unwrap() = None;
        if refreshes {
            calendars.from.upload_and_refresh();
        }

        let saved = calendars.from.save(open, Some(E_CAL_OBJ_MOD_ALL));

        saved.expect("the server takes the text");
        assert_eq!(calendars.events()[0]["title"], "Team", "{refreshes}");
    }
}

/// A refresh locks the cache of its calendar while it waits for the server. A save in a calendar
/// of another account does not wait for that server.
#[test]
fn a_save_does_not_wait_for_the_refresh_of_another_account() {
    let calendars = Calendars::with_event(json!({}));
    let slow = Calendars::with_event(json!({}));
    let event = calendars.from.backend.cached_component_ical(ID);
    let new = "BEGIN:VEVENT\r\nUID:new@example.com\r\nDTSTAMP:20261201T000000Z\r\n\
        DTSTART:20261228T120000Z\r\nDURATION:PT1H\r\nSUMMARY:New\r\nEND:VEVENT\r\n";
    let copy = event.replace(&format!("UID:{ID}\r"), &format!("UID:{FRESH}\r"));
    // SAFETY: a live backend. The thread owns the reference until it ends.
    let cache = unsafe { e_cal_meta_backend_ref_cache(slow.from.backend.raw) } as usize;
    let (locked, is_locked) = mpsc::channel();
    let (saved, is_saved) = mpsc::channel();
    let refresh = thread::spawn(move || {
        let cache = cache as *mut ECache;
        // SAFETY: a live cache, which this thread unlocks again.
        unsafe {
            e_cache_lock(cache, E_CACHE_LOCK_WRITE);
            locked.send(()).unwrap();
            let saves = [(); 3].map(|()| is_saved.recv_timeout(Duration::from_secs(10)));
            e_cache_unlock(cache, E_CACHE_UNLOCK_COMMIT);
            g_object_unref(cache.cast());
            saves
        }
    });
    is_locked.recv().unwrap();

    let texts: [(String, _); 3] = [
        (new.to_owned(), None),
        (copy, None),
        (event.replace("Team", "Club"), Some(E_CAL_OBJ_MOD_ALL)),
    ];
    for (text, scope) in texts {
        calendars.from.save(&text, scope).unwrap();
        // After a wait that was too long, nobody listens.
        let _ = saved.send(());
    }

    assert_eq!(refresh.join().unwrap(), [Ok(()); 3]);
}

/// The user changes the server of a calendar. Its events are then of the new account.
#[test]
fn a_move_from_a_calendar_that_changed_its_server_keeps_the_change_of_another_client() {
    let mut calendars = Calendars::with_event(json!({"description": "Old"}));
    let mut changed = Fixture::start();
    changed.add_event("Old server");
    changed.upload_and_refresh();
    changed.change_server(&calendars.from.server, &calendars.from.calendar_id);
    changed.server = Arc::clone(&calendars.from.server);
    changed.client = Client::connect(changed.server.origin(), Credentials::none()).unwrap();
    changed.upload_and_refresh();
    // The first backend of this calendar goes, so only the new one has the version.
    calendars.from = changed;
    calendars.change_unseen(true, json!({"title": "Newer", "description": "New"}));

    move_event(&calendars.from, &calendars.to, ID).unwrap();
    calendars.go_online(true);

    assert_eq!(calendars.on_server(), found(&[(TEAM, "Newer", "CAL2")]));
    assert_eq!(calendars.events()[0]["description"], "New");
}

/// Threads that use the first calendar at the same time.
struct Threads {
    calendars: Arc<Calendars>,
    ended: mpsc::Sender<()>,
    ends: mpsc::Receiver<()>,
    count: usize,
}

impl Threads {
    fn new(calendars: &Arc<Calendars>) -> Self {
        let (ended, ends) = mpsc::channel();
        Self {
            calendars: Arc::clone(calendars),
            ended,
            ends,
            count: 0,
        }
    }

    /// Starts `act`, and gives it time to reach its first wait.
    fn start(&mut self, act: impl FnOnce(&Fixture) + Send + 'static) {
        let (calendars, ended) = (Arc::clone(&self.calendars), self.ended.clone());
        thread::spawn(move || {
            act(&calendars.from);
            ended.send(()).unwrap();
        });
        self.count += 1;
        thread::sleep(Duration::from_millis(300));
    }

    fn join(self) {
        for _ in 0..self.count {
            let end = self.ends.recv_timeout(Duration::from_secs(20));
            end.expect("the threads wait for each other");
        }
    }
}

/// Uploads the deletion of the row `row`, as EDS does.
fn upload_the_deletion(calendar: &Fixture, row: &str) {
    let row = CString::new(row).unwrap();
    let none = ptr::null_mut();
    let (mut extra, mut error) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live backend with its cache, and valid strings. The extra is freed one time.
    unsafe {
        let cache = calendar.backend.cache;
        let (uid, no_rid) = (row.as_ptr(), ptr::null());
        e_cal_cache_get_component_extra(cache, uid, no_rid, &mut extra, none, &mut error);
        e_cal_meta_backend_remove_component_sync(
            calendar.backend.raw,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            uid,
            extra,
            ptr::null(),
            E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
            none,
            &mut error,
        );
        g_free(extra.cast());
        offline_upload::result(error).unwrap();
    }
}

/// Locks the cache, and uses the connection after some time, as a refresh does.
fn lock_as_a_refresh(calendar: &Fixture) {
    let cache = calendar.backend.cache.cast();
    // SAFETY: a live backend and its cache, which this thread unlocks again.
    unsafe {
        e_cache_lock(cache, E_CACHE_LOCK_WRITE);
        thread::sleep(Duration::from_millis(1500));
        (*calendar.backend.raw.cast::<JmapCalBackend>()).inspect_connection(|_| ());
        e_cache_unlock(cache, E_CACHE_UNLOCK_COMMIT);
    }
}

/// A deletion looks for the event of a create with no answer, and then reads the cache. If a
/// refresh has locked the cache, and a new connection waits for the old one, none may stop.
#[test]
fn a_deletion_during_a_new_connection_does_not_stop_the_calendar() {
    let calendars = Arc::new(Calendars::with_event(json!({})));
    let (from, to) = (&calendars.from, &calendars.to);
    calendars.set_online(false);
    move_event(from, to, ID).unwrap();
    let (account, id) = (from.server.account_id(), jmap_proto::Id::from(ID));
    from.client.event_destroy(&account, &id).unwrap();
    move_event(to, from, &row_of(to)).unwrap();
    from.lose_the_create();
    from.connect(false);
    assert_eq!(calendars.on_server().len(), 1);

    let look = from.server.hold_next_method("CalendarEvent/query");
    let mut threads = Threads::new(&calendars);
    threads.start(|calendar| upload_the_deletion(calendar, &row_of(calendar)));
    look.wait_until_held(Duration::from_secs(20));
    threads.start(lock_as_a_refresh);
    threads.start(|calendar| calendar.connect(false));
    look.release();

    threads.join();
    assert_eq!(calendars.on_server().len(), 0);
}

/// A deletion waits for a new connection, and a refresh starts at that time. A second new
/// connection then waits for the deletion, and none may stop.
#[test]
fn a_deletion_after_a_new_connection_does_not_stop_the_calendar() {
    let calendars = Arc::new(Calendars::with_event(json!({})));
    calendars.from.set_online(false);
    calendars.from.remove(ID);
    calendars.from.connect(false);
    let (release, released) = mpsc::channel::<()>();
    let mut threads = Threads::new(&calendars);
    threads.start(move |calendar| {
        let backend = calendar.backend.raw.cast::<JmapCalBackend>();
        // SAFETY: a live backend.
        unsafe { (*backend).inspect_connection(|_| released.recv().unwrap()) };
    });
    threads.start(|calendar| calendar.connect(false));
    threads.start(|calendar| upload_the_deletion(calendar, ID));
    threads.start(lock_as_a_refresh);
    release.send(()).unwrap();
    threads.start(|calendar| calendar.connect(false));

    threads.join();
    assert_eq!(calendars.on_server().len(), 0);
}

const OWN_ZONE: &str = "/Example Corp/Reindeer Standard Time";

/// Gives the time zone `name` with the offset +02:00 to the cache of `calendar`.
fn add_zone(calendar: &Fixture, name: &str) {
    let object = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTIMEZONE\r\nTZID:{name}\r\n\
         BEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0200\r\n\
         TZOFFSETTO:+0200\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nEND:VCALENDAR\r\n"
    );
    let (object, name) = (CString::new(object).unwrap(), CString::new(name).unwrap());
    // SAFETY: valid strings and a live cache, which takes its own reference to the zone.
    unsafe {
        let object = i_cal_component_new_from_string(object.as_ptr());
        let zone = i_cal_component_get_timezone(object, name.as_ptr());
        assert!(!zone.is_null());
        e_timezone_cache_add_timezone(calendar.backend.cache.cast(), zone);
        g_object_unref(zone.cast());
        g_object_unref(object.cast());
    }
}

/// Saves the new event `event` on the server, as EDS does.
fn save_to_the_server(calendar: &Fixture, event: &str) {
    let event = CString::new(event).unwrap();
    let (mut uid, mut extra, mut error) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live backend and a list of one live component. Each output is freed one time.
    unsafe {
        let component = e_cal_component_new_from_string(event.as_ptr());
        let list = g_slist_prepend(ptr::null_mut(), component.cast());
        e_cal_meta_backend_save_component_sync(
            calendar.backend.raw,
            GFALSE,
            E_CONFLICT_RESOLUTION_KEEP_LOCAL,
            list,
            ptr::null(),
            E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
            &mut uid,
            &mut extra,
            ptr::null_mut(),
            &mut error,
        );
        g_free(uid.cast());
        g_free(extra.cast());
        g_slist_free(list);
        g_object_unref(component.cast());
    }
    offline_upload::result(error).unwrap();
}

/// A save of an event with a time zone that only the cache knows waits for a slow file. A refresh
/// then locks the cache, and a new connection waits for the save. None may stop.
#[test]
fn a_save_with_an_own_time_zone_does_not_stop_the_calendar() {
    let calendars = Arc::new(Calendars::with_event(json!({})));
    add_zone(&calendars.from, OWN_ZONE);
    let files = TempDir::new("own-zone");
    let file = files.path().join("list.txt");
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success());
    let event = format!(
        "BEGIN:VEVENT\r\nUID:own-zone\r\nSUMMARY:Sleigh\r\nATTACH:file://{}\r\n\
         DTSTART;TZID={OWN_ZONE}:20270105T090000\r\nDURATION:PT1H\r\nEND:VEVENT\r\n",
        file.display()
    );

    let mut threads = Threads::new(&calendars);
    threads.start(move |calendar| save_to_the_server(calendar, &event));
    threads.start(lock_as_a_refresh);
    threads.start(|calendar| calendar.connect(false));
    std::fs::write(&file, "bells").unwrap();

    threads.join();
    let events = calendars.events();
    let sleigh = events.iter().find(|event| event["title"] == "Sleigh");
    let sleigh = sleigh.expect("the event is on the server");
    // The definition is known: UTC+2 the whole year.
    assert_eq!(sleigh["timeZone"], "Europe/Kaliningrad");
}

/// An invitation can define a zone with an old name in its own way.
#[test]
fn the_definition_in_the_calendar_comes_before_an_old_zone_name() {
    let calendars = Calendars::with_event(json!({}));
    add_zone(&calendars.from, "EST");
    let event = "BEGIN:VEVENT\r\nUID:own-zone\r\nSUMMARY:Sleigh\r\n\
                 DTSTART;TZID=EST:20270105T090000\r\nDURATION:PT1H\r\nEND:VEVENT\r\n";
    save_to_the_server(&calendars.from, event);
    let events = calendars.events();
    let sleigh = events.iter().find(|event| event["title"] == "Sleigh");
    // EDS stores no definition for a name that the system has, as on Fedora.
    // SAFETY: a valid name. libical owns the zone.
    let is_known = unsafe { !i_cal_timezone_get_builtin_timezone(c"EST".as_ptr()).is_null() };
    let zone = if is_known {
        "EST"
    } else {
        "Europe/Kaliningrad"
    };
    assert_eq!(sleigh.unwrap()["timeZone"], zone);
}

/// When another client changes the description of an event beside an open editor.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Remote {
    Never,
    BeforeTheUpload,
    AfterTheUpload,
}

const REMOTES: [Remote; 3] = [
    Remote::Never,
    Remote::BeforeTheUpload,
    Remote::AfterTheUpload,
];

/// Goes online while the editor with the text `open` stays open in the calendar `shown`. Then
/// the user sets the title in that editor, first back to `Team` or to a new one.
///
/// Gives the title and the description of the event with the uid `uid` on the server.
fn set_title_after_upload(
    calendars: &Calendars,
    shown: &Fixture,
    uid: &str,
    open: &str,
    remote: Remote,
    title: &str,
) -> (String, String) {
    let event = || {
        let mut events = calendars.events();
        events.retain(|event| event["uid"] == uid);
        assert_eq!(events.len(), 1, "{events:?}");
        events.remove(0)
    };
    let describe = || {
        let (client, server) = (&calendars.from.client, &calendars.from.server);
        let id = event()["id"].as_str().unwrap().to_owned();
        let patch = json!({"description": "New"});
        client
            .event_update(&server.account_id(), &id.as_str().into(), patch)
            .unwrap();
    };
    if remote == Remote::BeforeTheUpload {
        describe();
    }
    calendars.go_online(true);
    if remote == Remote::AfterTheUpload {
        describe();
    }
    shown.upload_and_refresh();
    let old = "SUMMARY:Board";
    assert!(open.contains(old), "{open}");
    shown
        .modify_all(&open.replace(old, &format!("SUMMARY:{title}")))
        .unwrap();
    calendars.go_online(true);
    let event = event();
    let text = |name: &str| event[name].as_str().unwrap_or_default().to_owned();
    (text("title"), text("description"))
}

const BOARD: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");

/// The text that an editor shows for the event with the title `Board`.
fn board_in(calendar: &Fixture) -> String {
    let mut texts = texts_of(calendar);
    texts.retain(|text| text.contains("SUMMARY:Board"));
    assert_eq!(texts.len(), 1, "{texts:?}");
    texts.remove(0)
}

fn assert_saved(saved: (String, String), title: &str, remote: Remote) {
    let description = match remote {
        Remote::Never => "Old",
        _ => "New",
    };
    let expected = (title.to_owned(), description.to_owned());
    assert_eq!(saved, expected, "{remote:?}");
}

#[test]
fn an_editor_open_during_the_upload_of_a_move_can_set_a_field_back() {
    for remote in REMOTES {
        for title in ["Team", "Chess"] {
            let calendars = Calendars::with_event(json!({"description": "Old"}));
            calendars.set_online(false);
            put(&calendars.from, &calendars.to, ID, false, BOARD).unwrap();
            calendars.from.remove(ID);
            let open = board_in(&calendars.to);
            let to = &calendars.to;
            let saved = set_title_after_upload(&calendars, to, TEAM, &open, remote, title);
            assert_saved(saved, title, remote);
            assert_eq!(calendars.rows(), [0, 1]);
        }
    }
}

#[test]
fn an_editor_open_during_the_second_upload_of_a_new_event_can_set_a_field_back() {
    for remote in REMOTES {
        for title in ["Team", "Chess"] {
            let calendars = Calendars::with_unanswered_event(str::to_owned);
            put(&calendars.from, &calendars.to, FRESH, false, BOARD).unwrap();
            calendars.from.remove(FRESH);
            let open = board_in(&calendars.to);
            let to = &calendars.to;
            let saved = set_title_after_upload(&calendars, to, FRESH, &open, remote, title);
            assert_saved(saved, title, remote);
            assert_eq!(calendars.rows(), [1, 1]);
        }
    }
}

#[test]
fn an_editor_open_during_the_upload_of_a_new_event_keeps_the_change_of_another_client() {
    for remote in [Remote::Never, Remote::AfterTheUpload] {
        for title in ["Team", "Chess"] {
            let calendars = Calendars::with_event(json!({"description": "Old"}));
            calendars.set_online(false);
            let text = texts_of(&calendars.from).remove(0);
            let lines = text.split_inclusive('\n');
            let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
            let own = own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
            calendars.from.save(&BOARD(&own), None).unwrap();
            let open = board_in(&calendars.from);
            let from = &calendars.from;
            let saved = set_title_after_upload(&calendars, from, FRESH, &open, remote, title);
            assert_saved(saved, title, remote);
            assert_eq!(calendars.rows(), [2, 0]);
        }
    }
}

#[test]
fn an_editor_open_during_the_upload_of_an_edit_can_set_a_field_back() {
    for remote in REMOTES {
        for title in ["Team", "Chess"] {
            let calendars = Calendars::with_event(json!({"description": "Old"}));
            calendars.set_online(false);
            let text = texts_of(&calendars.from).remove(0);
            calendars.from.modify_all(&BOARD(&text)).unwrap();
            let open = board_in(&calendars.from);
            let from = &calendars.from;
            let saved = set_title_after_upload(&calendars, from, TEAM, &open, remote, title);
            assert_saved(saved, title, remote);
        }
    }
}

/// The user is offline again at the second save, and then also at a third one.
#[test]
fn an_editor_open_during_the_upload_can_set_a_field_back_offline() {
    for steps in [&["Team"][..], &["Chess", "Team"], &["Team", "Board"]] {
        let calendars = Calendars::with_event(json!({"description": "Old"}));
        calendars.set_online(false);
        let text = texts_of(&calendars.from).remove(0);
        calendars.from.modify_all(&BOARD(&text)).unwrap();
        let mut open = board_in(&calendars.from);
        calendars.go_online(true);
        calendars.change_on_the_server(json!({"description": "New"}));
        calendars.from.upload_and_refresh();
        calendars.set_online(false);

        let mut shown = "Board";
        for title in steps {
            let new = format!("SUMMARY:{title}");
            let edited = open.replace(&format!("SUMMARY:{shown}"), &new);
            calendars.from.modify_all(&edited).unwrap();
            // Evolution reads the event again after each save.
            open = texts_of(&calendars.from).remove(0);
            shown = title;
        }
        calendars.go_online(true);

        let event = &calendars.events()[0];
        assert_eq!(event["title"], *shown, "{steps:?}");
        assert_eq!(event["description"], "New", "{steps:?}");
    }
}

/// Two editors show the event. Only the second one knows of the new place.
#[test]
fn an_older_open_editor_sends_only_its_own_edit() {
    let calendars = Calendars::with_event(json!({}));
    calendars.set_online(false);
    let text = texts_of(&calendars.from).remove(0);
    calendars.from.modify_all(&BOARD(&text)).unwrap();
    let first = board_in(&calendars.from);
    let second = first.replace("SUMMARY:Board", "SUMMARY:Board\r\nLOCATION:Room 7");
    calendars.from.modify_all(&second).unwrap();
    calendars.go_online(true);

    let back = first.replace("SUMMARY:Board", "SUMMARY:Team");
    calendars.from.modify_all(&back).unwrap();

    let event = &calendars.events()[0];
    assert_eq!(event["title"], "Team");
    let locations = event["locations"].as_object().unwrap();
    assert_eq!(locations.len(), 1, "{event}");
}

#[test]
fn an_editor_of_a_series_open_during_the_upload_can_set_a_field_back() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    const RUN: &str = "2026-12-31T10:00:00";
    let all = Some(E_CAL_OBJ_MOD_ALL);
    let this = Some(E_CAL_OBJ_MOD_THIS);
    for (old, scope) in [("Team", all), ("Sauna", this)] {
        for remote in [false, true] {
            let calendars = Calendars::with_event(series());
            calendars.set_online(false);
            let old = format!("SUMMARY:{old}");
            let mut texts = texts_of(&calendars.from);
            texts.retain(|text| text.contains(&old));
            let edited = texts[0].replace(&old, "SUMMARY:Board");
            calendars.from.save(&edited, scope).unwrap();
            let open = board_in(&calendars.from);
            calendars.go_online(true);
            if remote {
                let title = format!("recurrenceOverrides/{RUN}/title");
                let patch = json!({title: "Walk", "description": "New"});
                calendars.change_on_the_server(patch);
                calendars.from.upload_and_refresh();
            }
            let back = open.replace("SUMMARY:Board", &old);
            calendars.from.save(&back, scope).unwrap();

            let event = &calendars.events()[0];
            let context = format!("{old}, remote: {remote}");
            assert_eq!(event["title"], "Team", "{context}");
            let overrides = &event["recurrenceOverrides"];
            assert_eq!(overrides[SAUNA]["title"], "Sauna", "{context}");
            assert_eq!(overrides[SAUNA]["example.com:room"], "7", "{context}");
            assert_eq!(overrides["2026-12-30T10:00:00"]["excluded"], true);
            let run = if remote { "Walk" } else { "Run" };
            assert_eq!(overrides[RUN]["title"], run, "{context}");
            if remote {
                assert_eq!(event["description"], "New", "{context}");
            }
        }
    }
}

/// The text of the first event or occurrence of `calendar` with the title `old`, with the title `new`.
fn retitled(calendar: &Fixture, old: &str, new: &str) -> String {
    let old = format!("SUMMARY:{old}\r");
    let texts = texts_of(calendar);
    let text = texts.iter().find(|text| text.contains(&old)).unwrap();
    text.replace(&old, &format!("SUMMARY:{new}\r"))
}

/// Another occurrence waits for its upload when the user saves the editor.
#[test]
fn an_open_editor_of_a_series_keeps_a_waiting_occurrence() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    calendars.set_online(false);
    let edited = retitled(from, "Team", "Board");
    from.modify_all(&edited).unwrap();
    let open = board_in(from);
    calendars.go_online(true);
    calendars.set_online(false);
    let walk = retitled(from, "Run", "Walk");
    from.save(&walk, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

    from.modify_all(&open.replace("SUMMARY:Board", "SUMMARY:Team"))
        .unwrap();
    calendars.go_online(true);

    let event = &calendars.events()[0];
    assert_eq!(event["title"], "Team");
    let overrides = &event["recurrenceOverrides"];
    assert_eq!(overrides["2026-12-31T10:00:00"]["title"], "Walk");
    assert_eq!(overrides["2026-12-29T10:00:00"]["title"], "Sauna");
}

#[test]
fn an_open_editor_of_an_occurrence_keeps_the_change_of_another_client() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let this = Some(E_CAL_OBJ_MOD_THIS);
    calendars.set_online(false);
    from.save(&retitled(from, "Sauna", "Board"), this).unwrap();
    let open = board_in(from);
    calendars.go_online(true);
    let place = "recurrenceOverrides/2026-12-29T10:00:00/description";
    calendars.change_on_the_server(json!({place: "New"}));
    from.upload_and_refresh();

    let edited = open.replace("SUMMARY:Board", "SUMMARY:Chess");
    from.save(&edited, this).unwrap();

    let event = &calendars.events()[0];
    let sauna = &event["recurrenceOverrides"]["2026-12-29T10:00:00"];
    assert_eq!(sauna["title"], "Chess");
    assert_eq!(sauna["description"], "New");
}

/// An occurrence with no edit has the edition of its series.
#[test]
fn an_open_editor_of_an_unchanged_occurrence_changes_only_that_one() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    calendars.set_online(false);
    from.modify_all(&retitled(from, "Team", "Board")).unwrap();
    let open = board_in(from);
    calendars.go_online(true);
    calendars.change_on_the_server(json!({"title": "Newer"}));
    from.upload_and_refresh();

    let at = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess";
    let mut lines: Vec<_> = open.split_inclusive('\n').collect();
    lines.retain(|line| !line.starts_with("RRULE") && !line.starts_with("EXDATE"));
    let edited = lines.concat().replace("SUMMARY:Board", at);
    let edited = edited.replace("20261228T1", "20270101T1");
    from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

    let event = &calendars.events()[0];
    assert_eq!(event["title"], "Newer");
    let overrides = event["recurrenceOverrides"].as_object().unwrap();
    assert_eq!(overrides["2027-01-01T10:00:00"]["title"], "Chess");
    assert_eq!(overrides.len(), 4, "{overrides:?}");
}

#[test]
fn an_editor_open_during_the_upload_keeps_the_file() {
    for is_new in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let from = &calendars.from;
        let mut file = "";
        if is_new {
            file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/plain;\r\n \
                    X-FILENAME=numbers.txt:b25lIHR3bw==\r\n";
        } else {
            let server = &from.server;
            let blob = server.with_account_mut(server.account_id(), |account| {
                account.add_blob("text/plain", b"one two".to_vec())
            });
            let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
                "title": "numbers.txt", "contentType": "text/plain", "size": 7});
            calendars.change_on_the_server(json!({"links": {"a1": link}}));
            from.upload_and_refresh();
        }
        calendars.set_online(false);
        let edited = retitled(from, "Team", "Board");
        let edited = edited.replace("END:VEVENT", &format!("{file}END:VEVENT"));
        from.modify_all(&edited).unwrap();
        let open = board_in(from);
        assert!(open.contains("ATTACH"), "{open}");
        calendars.go_online(true);
        let before = calendars.events()[0]["links"].clone();
        assert_eq!(before.as_object().unwrap().len(), 1);

        from.modify_all(&open.replace("SUMMARY:Board", "SUMMARY:Team"))
            .unwrap();

        let event = &calendars.events()[0];
        assert_eq!(event["title"], "Team");
        assert_eq!(event["links"], before, "is_new: {is_new}");
    }
}

#[test]
fn an_editor_open_during_the_upload_of_a_copy_can_set_a_field_back() {
    for (same, remote) in [false, true]
        .into_iter()
        .flat_map(|same| [Remote::Never, Remote::AfterTheUpload].map(|remote| (same, remote)))
    {
        for title in ["Team", "Chess"] {
            let calendars = Calendars::with_event(json!({"description": "Old"}));
            calendars.set_online(false);
            let from = &calendars.from;
            let to = if same { from } else { &calendars.to };
            paste(&texts_of(from), to);
            let mut copies = texts_of(to);
            copies.retain(|text| !text.contains(&format!("\nUID:{ID}\r")));
            assert_eq!(copies.len(), 1, "{copies:?}");
            to.modify_all(&BOARD(&copies[0])).unwrap();
            let open = board_in(to);
            let saved = set_title_after_upload(&calendars, to, FRESH, &open, remote, title);
            assert_saved(saved, title, remote);
            assert_eq!(calendars.rows(), if same { [2, 0] } else { [1, 1] });
            let events = calendars.events();
            let original = events.iter().find(|event| event["uid"] == TEAM).unwrap();
            assert_eq!(original["title"], "Team");
        }
    }
}

/// The name and the content of each local file in the text of an event.
fn files_in(text: &str) -> Vec<(String, String)> {
    let text = text.replace("\r\n ", "");
    let files = text.lines().filter_map(|line| line.split_once(":file://"));
    let files = files.map(|(name, path)| {
        let path = path.replace('\\', "");
        let content = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("no {path}"));
        (name.replace("ATTACH;FILENAME=", ""), content)
    });
    files.collect()
}

/// What the user does with the files in the editor that is open.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Files {
    Keep,
    Add,
    Remove,
    /// Another client removes the file after the upload.
    Gone,
}

/// EDS gives the event a new row and deletes the local files of the old one.
#[test]
fn an_editor_open_during_the_upload_can_name_deleted_local_files() {
    // The content of each file is its name.
    let file = |name: &str| {
        let data = base64::engine::general_purpose::STANDARD.encode(name);
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME={name}:{data}\r\nEND:VEVENT")
    };
    let kinds = ["copy", "move", "new"];
    let steps = [Files::Keep, Files::Add, Files::Remove, Files::Gone];
    for (kind, files) in kinds
        .into_iter()
        .flat_map(|kind| steps.map(|one| (kind, one)))
    {
        for online in [true, false] {
            let case = format!("{kind} {files:?} online: {online}");
            let calendars = Calendars::with_event(json!({}));
            let (from, to) = (&calendars.from, &calendars.to);
            let with_file = |text: &str| {
                let text = BOARD(text).replace("END:VEVENT", &file("four.txt"));
                text.replace("END:VEVENT", &file("one.txt"))
            };
            let uid = if kind == "move" { TEAM } else { FRESH };
            if kind == "new" {
                calendars.set_online(false);
                let text = texts_of(from).remove(0);
                let lines = text.split_inclusive('\n');
                let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
                let own = own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
                to.save(&with_file(&own), None).unwrap();
            } else {
                from.modify_all(&with_file(&texts_of(from)[0])).unwrap();
                calendars.set_online(false);
                put(from, to, ID, kind == "copy", str::to_owned).unwrap();
                if kind == "move" {
                    from.remove(ID);
                }
            }
            let open = board_in(to);
            calendars.go_online(true);
            let event = || {
                let mut events = calendars.events();
                events.retain(|event| event["uid"] == uid);
                assert_eq!(events.len(), 1, "{case}: {events:?}");
                events.remove(0)
            };
            if files == Files::Gone {
                let id = event()["id"].as_str().unwrap().into();
                let account = from.server.account_id();
                let patch = json!({"links": null});
                from.client.event_update(&account, &id, patch).unwrap();
                to.upload_and_refresh();
            }
            calendars.set_online(online);

            let open = open
                .replace("\r\n ", "")
                .replace("SUMMARY:Board", "SUMMARY:Chess");
            let edited = match files {
                Files::Keep | Files::Gone => open,
                Files::Add => open.replace("END:VEVENT", &file("two.txt")),
                Files::Remove => {
                    let lines = open.split_inclusive('\n');
                    lines.filter(|line| !line.contains("one.txt")).collect()
                }
            };
            to.modify_all(&edited).expect(&case);

            let names: &[&str] = match files {
                Files::Keep => &["four.txt", "one.txt"],
                Files::Add => &["four.txt", "one.txt", "two.txt"],
                Files::Remove => &["four.txt"],
                Files::Gone => &[],
            };
            // Also with no network, the user can open each file. A new event has the data of its
            // file in the text, so its row can show a file that is gone until the upload.
            let row = texts_of(to).remove(0).replace("\r\n ", "");
            let shown = files_in(&row);
            if (kind, files) != ("new", Files::Gone) {
                assert_eq!(shown.len(), names.len(), "{case}: {row}");
            }
            for (name, content) in shown {
                assert_eq!(name, content, "{case}");
            }
            calendars.go_online(true);
            let event = event();
            assert_eq!(event["title"], "Chess", "{case}: {:?}", to.notices());
            let links = event["links"].as_object().cloned().unwrap_or_default();
            let mut titles: Vec<_> = links.values().map(|link| &link["title"]).collect();
            titles.sort_by_key(|title| title.to_string());
            assert_eq!(titles, names, "{case}");
        }
    }
}

/// `text` with one more new file, `name`.
fn with_file(text: &str, name: &str, content: &str) -> String {
    let data = base64::engine::general_purpose::STANDARD.encode(content);
    let file = format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=\"{name}\":{data}\r\n");
    text.replace("END:VEVENT", &format!("{file}END:VEVENT"))
}

/// The content of each file in the row with the title `title`, in order.
fn contents_in(calendar: &Fixture, title: &str) -> Vec<String> {
    let files = files_in(&retitled(calendar, title, title));
    let mut contents: Vec<_> = files.into_iter().map(|(_, content)| content).collect();
    contents.sort();
    contents
}

/// EDS makes the local path from the `UID` and the name only.
#[test]
fn a_new_file_keeps_an_older_file_with_the_same_name() {
    let all = Some(E_CAL_OBJ_MOD_ALL);
    let cases: [(&[&str], &[&str]); 4] = [
        (&[], &["first", "second"]),
        (&["first"], &["second"]),
        (&["first", "second"], &["third"]),
        (&["first"], &["first"]),
    ];
    // The third name has a slash, and no path can have it.
    for (name, (old, new)) in ["one.txt", "a:b.txt", "../../one.txt"]
        .into_iter()
        .flat_map(|name| cases.map(|case| (name, case)))
    {
        for online in [true, false] {
            let case = format!("{name} {old:?} {new:?}, online: {online}");
            let calendars = Calendars::with_event(json!({}));
            let from = &calendars.from;
            for content in old {
                let text = with_file(&retitled(from, "Team", "Team"), name, content);
                from.save(&text, all).unwrap();
            }
            calendars.set_online(online);
            let mut text = retitled(from, "Team", "Team");
            for content in new {
                text = with_file(&text, name, content);
            }
            from.save(&text, all).unwrap();
            let expected = [old, new].concat();
            assert_eq!(contents_in(from, "Team"), expected, "{case}");

            calendars.go_online(true);
            assert_eq!(contents_in(from, "Team"), expected, "{case}");
            let event = &calendars.events()[0];
            let links = event["links"].as_object().unwrap();
            assert_eq!(links.len(), expected.len(), "{case}: {event}");
            for link in links.values() {
                assert_eq!(link["title"], *name.rsplit('/').next().unwrap(), "{case}");
            }
        }
    }
}

/// The series and its occurrences have one `UID`.
#[test]
fn a_new_file_of_an_occurrence_keeps_the_file_of_the_series() {
    let orders = [["Team", "Sauna"], ["Sauna", "Team"], ["Sauna", "Run"]];
    for (titles, online) in orders
        .into_iter()
        .flat_map(|titles| [true, false].map(|online| (titles, online)))
    {
        for contents in [["first", "second"], ["same", "same"]] {
            let case = format!("{titles:?} {contents:?}, online: {online}");
            let calendars = Calendars::with_event(series());
            let from = &calendars.from;
            for (title, content) in titles.into_iter().zip(contents) {
                let scope = match title {
                    "Team" => E_CAL_OBJ_MOD_ALL,
                    _ => E_CAL_OBJ_MOD_THIS,
                };
                let text = with_file(&retitled(from, title, title), "one.txt", content);
                from.save(&text, Some(scope)).unwrap();
                calendars.set_online(online);
            }
            for _ in 0..2 {
                for (title, content) in titles.into_iter().zip(contents) {
                    let shown = contents_in(from, title);
                    if title == "Team" {
                        assert_eq!(shown, [content], "{case}");
                    } else if contents[0] != contents[1] {
                        // With equal files, the occurrence has no file of its own on the server.
                        assert!(shown.iter().any(|own| own == content), "{case}: {shown:?}");
                    }
                }
                calendars.go_online(true);
            }
        }
    }
}

/// EDS deletes the files that the row of the occurrence names.
#[test]
fn the_series_keeps_its_file_when_an_occurrence_with_an_equal_one_goes() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let text = with_file(&retitled(from, "Team", "Team"), "one.txt", "same");
    from.save(&text, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
    calendars.set_online(false);
    let text = with_file(&retitled(from, "Sauna", "Sauna"), "one.txt", "same");
    from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    from.remove_one(ID, Some("20261229T100000Z"));

    assert_eq!(contents_in(from, "Team"), ["same"]);
    from.modify_all(&retitled(from, "Team", "Board")).unwrap();
    calendars.go_online(true);

    let event = &calendars.events()[0];
    assert_eq!(event["title"], "Board");
    assert_eq!(event["links"].as_object().unwrap().len(), 1, "{event}");
    assert_eq!(contents_in(from, "Board"), ["same"]);
}

/// `text` without the file that has `content`.
fn without_file(text: &str, content: &str) -> String {
    let text = text.replace("\r\n ", "");
    let data = base64::engine::general_purpose::STANDARD.encode(content);
    let has_content = |line: &str| {
        line.starts_with("ATTACH")
            && (line.trim_end().ends_with(&format!(":{data}"))
                || files_in(line).iter().any(|(_, own)| own == content))
    };
    assert_eq!(
        text.lines().filter(|line| has_content(line)).count(),
        1,
        "{text}"
    );
    let lines = text.split_inclusive('\n');
    lines.filter(|line| !has_content(line)).collect()
}

/// Two files have one title, so the local name of each file is not its title.
#[test]
fn an_editor_open_during_the_upload_can_remove_one_of_two_files_with_one_name() {
    let with_files = |text: &str| {
        let text = with_file(text, "one.txt", "first");
        with_file(&text, "one.txt", "second")
    };
    let kinds = ["edit", "new file", "copy", "move", "occurrence"];
    for (kind, removed) in kinds
        .into_iter()
        .flat_map(|kind| ["first", "second"].map(|removed| (kind, removed)))
    {
        for online in [true, false] {
            let case = format!("{kind}, {removed}, online: {online}");
            let of_one = kind == "occurrence";
            let scope = Some(if of_one {
                E_CAL_OBJ_MOD_THIS
            } else {
                E_CAL_OBJ_MOD_ALL
            });
            let more = if of_one { series() } else { json!({}) };
            let calendars = Calendars::with_event(more);
            let from = &calendars.from;
            let to = match kind {
                "copy" | "move" => &calendars.to,
                _ => from,
            };
            let old = if of_one { "Sauna" } else { "Team" };
            if kind != "new file" {
                let text = with_files(&retitled(from, old, old));
                from.save(&text, scope).unwrap();
            }
            calendars.set_online(false);
            match kind {
                "copy" => copy_event(from, to).unwrap(),
                "move" => move_event(from, to, ID).unwrap(),
                _ => {}
            }
            let mut text = retitled(to, old, "Board");
            if kind == "new file" {
                text = with_files(&text);
            }
            to.save(&text, scope).unwrap();
            // The upload deletes the local files of a moved event.
            let edited = without_file(&board_in(to), removed);
            let edited = edited.replace("SUMMARY:Board", "SUMMARY:Chess");
            calendars.go_online(true);
            calendars.set_online(online);

            to.save(&edited, scope).expect(&case);
            calendars.go_online(true);

            let kept = match removed {
                "first" => "second",
                _ => "first",
            };
            let events = calendars.events();
            let uid = if kind == "copy" { FRESH } else { TEAM };
            let event = events.iter().find(|event| event["uid"] == uid).unwrap();
            assert!(event.to_string().contains("Chess"), "{case}: {event}");
            assert_eq!(contents_in(to, "Chess"), [kept], "{case}: {event}");
        }
    }
}

/// The new row of an occurrence has files of its own, too.
#[test]
fn an_editor_of_an_occurrence_open_during_the_upload_can_name_deleted_local_files() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let this = Some(E_CAL_OBJ_MOD_THIS);
    let file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=one.txt:b25lIHR3bw==\r\nEND:VEVENT";
    for online in [true, false] {
        let calendars = Calendars::with_event(series());
        let (from, to) = (&calendars.from, &calendars.to);
        let edited = retitled(from, "Sauna", "Board").replace("END:VEVENT", file);
        from.save(&edited, this).unwrap();
        let of_series = retitled(from, "Team", "Team").replace("END:VEVENT", file);
        let of_series = of_series.replace("one.txt", "nine.txt");
        from.modify_all(&of_series).unwrap();
        calendars.set_online(false);
        move_event(from, to, ID).unwrap();
        let open = board_in(to).replace("\r\n ", "");
        assert!(open.contains(":file://"), "{open}");
        calendars.go_online(true);
        calendars.set_online(online);

        // This text names a file that never was in the event.
        let mut lines: Vec<_> = open.split_inclusive('\n').collect();
        lines.retain(|line| line.starts_with("ATTACH"));
        let other = lines.concat().replace("one.txt", "two.txt");
        let wrong = open.replace("END:VEVENT", &format!("{other}END:VEVENT"));
        if online {
            assert!(to.save(&wrong, this).is_err());
        }
        let edited = open.replace("SUMMARY:Board", "SUMMARY:Chess");
        to.save(&edited, this).unwrap();
        let chess = retitled(to, "Chess", "Chess");
        let own = ("one.txt".to_owned(), "one two".to_owned());
        assert!(files_in(&chess).contains(&own), "online: {online}, {chess}");
        calendars.go_online(true);

        let event = &calendars.events()[0];
        let sauna = &event["recurrenceOverrides"][SAUNA];
        assert_eq!(sauna["title"], "Chess", "online: {online}");
        assert!(sauna.to_string().contains("one.txt"), "{sauna}");
        assert_eq!(event["links"].as_object().unwrap().len(), 1);
    }
}

/// An occurrence with no row of its own shows the files of its series.
fn edit_an_unchanged_occurrence_after_the_upload(kind: &str) {
    let file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=one.txt:b25lIHR3bw==\r\nEND:VEVENT";
    let mut wrong = Vec::new();
    for case in 0..16 {
        let (with_file, online, remote) = (case & 1 != 0, case & 2 != 0, case & 4 != 0);
        let series_too = case & 8 != 0;
        if online && series_too {
            continue;
        }
        let case = format!("{kind} {case} file: {with_file} online: {online} remote: {remote}");
        let calendars = Calendars::with_event(series());
        let (from, to) = (&calendars.from, &calendars.to);
        let edit = |text: &str| match with_file {
            true => BOARD(text).replace("END:VEVENT", file),
            false => BOARD(text),
        };
        let uid = if kind == "move" { TEAM } else { FRESH };
        if kind == "new" {
            calendars.set_online(false);
            let text = retitled(from, "Team", "Team");
            let lines = text.split_inclusive('\n');
            let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
            let own = own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
            to.save(&edit(&own), None).unwrap();
        } else {
            from.modify_all(&edit(&retitled(from, "Team", "Team")))
                .unwrap();
            calendars.set_online(false);
            put(from, to, ID, kind == "copy", str::to_owned).unwrap();
            if kind == "move" {
                from.remove(ID);
            }
        }
        let open = board_in(to).replace("\r\n ", "");
        calendars.go_online(true);
        let event = || {
            let mut events = calendars.events();
            events.retain(|event| event["uid"] == uid);
            assert_eq!(events.len(), 1, "{case}: {events:?}");
            events.remove(0)
        };
        let before = event();
        if remote {
            let id = before["id"].as_str().unwrap().into();
            let patch = json!({"title": "Newer", "description": "New"});
            let account = from.server.account_id();
            from.client.event_update(&account, &id, patch).unwrap();
            to.upload_and_refresh();
        }
        calendars.set_online(online);

        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let edited = occurrence_of_series(&open, own);
        // With a change of the series, the upload is an update and not a create.
        if series_too {
            let texts = texts_of(to);
            let series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
            let end = "LOCATION:Hall\r\nEND:VEVENT";
            to.modify_all(&series.replace("END:VEVENT", end)).unwrap();
        }
        let saved = to.save(&edited, Some(E_CAL_OBJ_MOD_THIS));
        let shown = texts_of(to);
        let shown = shown.iter().find(|text| text.contains("SUMMARY:Chess"));
        let shown = shown.map(|text| text.replace("\r\n ", ""));
        calendars.go_online(true);

        let after = event();
        let mut expected = before["recurrenceOverrides"].clone();
        expected["2027-01-01T10:00:00"] = json!({"title": "Chess"});
        let title = if remote { "Newer" } else { "Board" };
        let good = after["title"] == title
            && after["recurrenceOverrides"] == expected
            && after["links"] == before["links"]
            && shown.is_some_and(|text| online || text.contains("one.txt") == with_file);
        if !good || saved.is_err() {
            let after = &after["recurrenceOverrides"];
            wrong.push(format!("{case}: {saved:?} {after} {:?}", to.notices()));
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// The editor was open during the upload, and the user changes an occurrence and all later ones.
fn change_the_later_occurrences_after_the_upload(kind: &str) {
    let file = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=one.txt:b25lIHR3bw==\r\nEND:VEVENT";
    let mut wrong = Vec::new();
    for case in 0..8 {
        let (remote, online, from_first) = (case & 1 != 0, case & 2 != 0, case & 4 != 0);
        let with_file = remote != from_first;
        let case = format!(
            "{kind} file: {with_file} online: {online} remote: {remote} first: {from_first}"
        );
        let calendars = Calendars::with_event(series());
        let (from, to) = (&calendars.from, &calendars.to);
        let edit = |text: &str| match with_file {
            true => BOARD(text).replace("END:VEVENT", file),
            false => BOARD(text),
        };
        let uid = if kind == "move" { TEAM } else { FRESH };
        if kind == "new" {
            calendars.set_online(false);
            let text = retitled(from, "Team", "Team");
            let lines = text.split_inclusive('\n');
            let own: String = lines.filter(|line| !line.starts_with("X-JMAP-")).collect();
            let own = own.replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
            to.save(&edit(&own), None).unwrap();
        } else {
            from.modify_all(&edit(&retitled(from, "Team", "Team")))
                .unwrap();
            calendars.set_online(false);
            put(from, to, ID, kind == "copy", str::to_owned).unwrap();
            if kind == "move" {
                from.remove(ID);
            }
        }
        let open = board_in(to).replace("\r\n ", "");
        calendars.go_online(true);
        let of_uid = |uid: &str| {
            let mut events = calendars.events();
            events.retain(|event| event["uid"] == uid);
            assert_eq!(events.len(), 1, "{case}: {events:?}");
            events.remove(0)
        };
        let before = of_uid(uid);
        if remote {
            let id = before["id"].as_str().unwrap().into();
            let account = from.server.account_id();
            let patch = json!({"description": "New"});
            from.client.event_update(&account, &id, patch).unwrap();
            to.upload_and_refresh();
        }
        calendars.set_online(online);

        let day = if from_first { "20261228" } else { "20270101" };
        let rule = open.split_inclusive("\r\n");
        let rule = rule.filter(|line| line.starts_with("RRULE") || line.starts_with("EXDATE"));
        let own = format!(
            "{}RECURRENCE-ID:{day}T100000Z\r\nSUMMARY:Chess\r\n\
             DTSTART:{day}T100000Z\r\nDTEND:{day}T110000Z",
            rule.collect::<String>()
        );
        let edited = occurrence_of_series(&open, &own);
        let saved = to.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE));
        calendars.go_online(true);

        let mut after = calendars.events();
        after.retain(|event| event["calendarIds"]["CAL2"] == true);
        after.sort_by_key(|event| event["start"].to_string());
        let count = |event: &Value| event["recurrenceRule"]["count"].as_i64();
        let mut series = before.clone();
        series["description"] = json!(remote.then_some("New"));
        let good = if from_first {
            series["title"] = json!("Chess");
            after.len() == 1 && count(&after[0]) == Some(6)
        } else {
            after.len() == 2
                && (count(&after[0]), count(&after[1])) == (Some(4), Some(2))
                && after[1]["title"] == "Chess"
                && after[1]["description"] == series["description"]
                && after[1]["start"] == "2027-01-01T10:00:00"
                && after[1]["links"].is_object() == with_file
        };
        let names = ["uid", "title", "description", "links"];
        let same = |name: &str| after[0][name] == series[name];
        // A move can add the new description to the changed occurrences too.
        let titles = |event: &Value| {
            let overrides = event["recurrenceOverrides"].as_object().unwrap();
            let titles = overrides
                .iter()
                .map(|(id, one)| (id.clone(), one["title"].clone()));
            titles.collect::<Vec<_>>()
        };
        let good = good && names.into_iter().all(same) && titles(&after[0]) == titles(&series);
        if saved.is_err() || !good {
            wrong.push(format!("{case}: {saved:?} {after:?}"));
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

#[test]
fn the_later_occurrences_can_change_in_an_open_editor_of_a_copy() {
    change_the_later_occurrences_after_the_upload("copy");
}

/// The editor shows an occurrence that had a change of its own before the copy.
#[test]
fn a_changed_occurrence_and_the_later_ones_can_change_in_an_open_editor_of_a_copy() {
    for (from_first, online) in [(false, true), (false, false), (true, true), (true, false)] {
        let calendars = Calendars::with_event(series());
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.set_online(false);
        copy_event(from, to).unwrap();
        if from_first {
            let own = "RECURRENCE-ID:20261228T100000Z\r\nSUMMARY:Walk\r\n\
                       DTSTART:20261228T100000Z\r\nDTEND:20261228T110000Z";
            let first = occurrence_of_series(&retitled(to, "Team", "Team"), own);
            to.save(&first, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        }
        let open = retitled(to, if from_first { "Walk" } else { "Run" }, "Chess");
        let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nSUMMARY:Chess";
        let edited = open.replace("SUMMARY:Chess", rule);
        calendars.go_online(true);
        calendars.set_online(online);
        let saved = to.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE));
        calendars.go_online(true);

        let context = format!("first: {from_first}, online: {online}, {saved:?}");
        let mut after = calendars.events();
        after.retain(|event| event["calendarIds"]["CAL2"] == true);
        after.sort_by_key(|event| event["start"].to_string());
        let shown = after.iter().map(|event| {
            let count = event["recurrenceRule"]["count"].as_i64();
            (event["title"].as_str().unwrap(), count.unwrap())
        });
        let split = [("Team", 3), ("Chess", 3)];
        let expected = if from_first {
            &[("Chess", 6)][..]
        } else {
            &split
        };
        assert_eq!(shown.collect::<Vec<_>>(), expected, "{context}");
    }
}

#[test]
fn the_later_occurrences_can_change_in_an_open_editor_of_a_move() {
    change_the_later_occurrences_after_the_upload("move");
}

#[test]
fn the_later_occurrences_can_change_in_an_open_editor_of_a_new_event() {
    change_the_later_occurrences_after_the_upload("new");
}

#[test]
fn an_editor_of_an_unchanged_occurrence_can_be_open_during_the_upload_of_a_copy() {
    edit_an_unchanged_occurrence_after_the_upload("copy");
}

#[test]
fn an_editor_of_an_unchanged_occurrence_can_be_open_during_the_upload_of_a_move() {
    edit_an_unchanged_occurrence_after_the_upload("move");
}

#[test]
fn an_editor_of_an_unchanged_occurrence_can_be_open_during_the_upload_of_a_new_event() {
    edit_an_unchanged_occurrence_after_the_upload("new");
}

/// The base of the edit has the start and the length that the client gave the occurrence.
#[test]
fn an_editor_of_an_unchanged_occurrence_shows_the_times_of_its_series() {
    let mut wrong = Vec::new();
    let summer = "2027-03-29T10:00:00";
    for (zone, whole_day, id, at, times) in [
        (
            json!("Etc/UTC"),
            false,
            summer,
            "20270329T100000Z",
            ("DTSTART:20270329T100000Z", "DTEND:20270329T110000Z"),
        ),
        // The clocks change on the day before.
        (
            json!("Europe/Vienna"),
            false,
            summer,
            "20270329T080000Z",
            (
                "DTSTART;TZID=Europe/Vienna:20270329T100000",
                "DTEND;TZID=Europe/Vienna:20270329T110000",
            ),
        ),
        (
            json!(null),
            false,
            summer,
            "20270329T100000",
            ("DTSTART:20270329T100000", "DTEND:20270329T110000"),
        ),
        (
            json!(null),
            true,
            "2027-03-29T00:00:00",
            "20270329",
            ("DTSTART;VALUE=DATE:20270329", "DTEND;VALUE=DATE:20270330"),
        ),
    ] {
        for longer in [false, true] {
            let mut more = json!({
                "timeZone": zone, "start": "2027-03-26T10:00:00",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
            });
            if whole_day {
                more["start"] = json!("2027-03-26T00:00:00");
                more["duration"] = json!("P1D");
                more["showWithoutTime"] = json!(true);
            }
            let calendars = Calendars::with_event(more);
            let (from, to) = (&calendars.from, &calendars.to);
            calendars.set_online(false);
            put(from, to, ID, false, BOARD).unwrap();
            from.remove(ID);
            let open = board_in(to).replace("\r\n ", "");
            calendars.go_online(true);
            calendars.change_on_the_server(json!({"description": "New"}));
            to.upload_and_refresh();

            let end = match (longer, whole_day) {
                (true, true) => times.1.replace("0330", "0331"),
                (true, false) => times.1.replace("T11", "T12"),
                _ => times.1.to_owned(),
            };
            let value = if whole_day { ";VALUE=DATE" } else { "" };
            let own = format!(
                "RECURRENCE-ID{value}:{at}\r\n{}\r\n{end}\r\nSUMMARY:Chess",
                times.0
            );
            let edited = occurrence_of_series(&open, &own);
            to.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

            let mut expected = json!({"title": "Chess"});
            if longer {
                expected["duration"] = json!(if whole_day { "P2D" } else { "PT2H" });
            }
            let overrides = &calendars.events()[0]["recurrenceOverrides"];
            if *overrides != json!({id: expected}) {
                wrong.push(format!("{zone} {whole_day} {longer}: {overrides}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The text of an occurrence of `series` that has the rules of the series no more.
fn occurrence_of_series(series: &str, own: &str) -> String {
    let series = series.replace("\r\n ", "");
    let rules = ["RRULE", "EXDATE", "DTSTART", "DTEND", "DURATION", "SUMMARY"];
    let lines = series.split_inclusive('\n');
    let lines = lines.filter(|line| !rules.iter().any(|name| line.starts_with(name)));
    let text: String = lines.collect();
    text.replace("END:VEVENT", &format!("{own}\r\nEND:VEVENT"))
}

/// Saves an occurrence from an editor that was open when another client changed the event.
///
/// Gives the event on the server after it. With `lose`, the save gets no answer and the
/// user changes the title again.
fn save_an_older_occurrence(changed: bool, online: bool, lose: bool, patch: Value) -> Value {
    let mut more = series();
    more["description"] = json!("Old");
    let calendars = Calendars::with_event(more);
    let from = &calendars.from;
    let open = if changed {
        retitled(from, "Sauna", "Chess")
    } else {
        let texts = texts_of(from);
        let series = texts.iter().find(|text| text.contains("SUMMARY:Team"));
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        occurrence_of_series(series.unwrap(), own)
    };
    calendars.change_on_the_server(patch);
    from.upload_and_refresh();

    calendars.set_online(online);
    let this = Some(E_CAL_OBJ_MOD_THIS);
    from.save(&open, this).unwrap();
    if lose {
        calendars.lose_the_update(false);
        from.save(&retitled(from, "Chess", "Golf"), this).unwrap();
    }
    calendars.go_online(true);
    calendars.events().remove(0)
}

/// A refresh gives the series a newer version than the occurrence in the editor.
#[test]
fn an_occurrence_that_is_older_than_its_series_changes_no_other_field() {
    let mut wrong = Vec::new();
    for (changed, key) in [
        (false, "2027-01-01T10:00:00"),
        (true, "2026-12-29T10:00:00"),
    ] {
        let own = format!("recurrenceOverrides/{key}");
        let of_occurrence = match changed {
            true => json!({format!("{own}/priority"): 1}),
            false => json!({own: {"priority": 1}}),
        };
        for patch in [json!({"description": "New"}), of_occurrence] {
            for (online, lose) in [(true, false), (false, false), (false, true)] {
                let of_series = patch.get("description").is_some();
                let event = save_an_older_occurrence(changed, online, lose, patch.clone());
                let mut expected = json!({"title": if lose { "Golf" } else { "Chess" }});
                if changed {
                    expected["example.com:room"] = json!("7");
                }
                if !of_series {
                    expected["priority"] = json!(1);
                }
                let after = &event["recurrenceOverrides"][key];
                let description = if of_series { "New" } else { "Old" };
                if *after != expected || event["description"] != description {
                    wrong.push(format!("{changed} {online} {lose} {patch}: {after}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong: {wrong:#?}", wrong.len());
}

/// The other client changes the event again before the upload, and no refresh shows that.
#[test]
fn an_older_occurrence_takes_no_later_change_of_another_client_back() {
    let run = "recurrenceOverrides/2026-12-31T10:00:00";
    let title = format!("{run}/title");
    for (first, second) in [
        (
            json!({"description": "New"}),
            json!({"description": "Newest"}),
        ),
        (json!({"duration": "PT2H"}), json!({"duration": "PT3H"})),
        (json!({&title: "Jog"}), json!({&title: "Sprint"})),
        (json!({&title: "Jog"}), json!({run: {"excluded": true}})),
    ] {
        let mut more = series();
        more["description"] = json!("Old");
        let calendars = Calendars::with_event(more);
        let from = &calendars.from;
        let texts = texts_of(from);
        let series = texts.iter().find(|text| text.contains("SUMMARY:Team"));
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let open = occurrence_of_series(series.unwrap(), own);
        calendars.change_on_the_server(first);
        from.upload_and_refresh();
        calendars.set_online(false);
        from.save(&open, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.change_on_the_server(second.clone());
        let mut expected = calendars.events().remove(0);
        calendars.go_online(true);

        let after = calendars.events().remove(0);
        expected["recurrenceOverrides"]["2027-01-01T10:00:00"] = json!({"title": "Chess"});
        for name in ["description", "duration", "recurrenceOverrides"] {
            assert_eq!(after[name], expected[name], "{second}");
        }
    }
}

/// The user edits a second occurrence, which has the new version, before the upload.
#[test]
fn an_older_occurrence_does_not_change_the_version_of_another_edit() {
    let run = "recurrenceOverrides/2026-12-31T10:00:00";
    // The other client changes the series, or takes back its change of the occurrence.
    for (patch, title) in [
        (json!({"description": "New"}), "Run"),
        (json!({"duration": "PT2H"}), "Run"),
        (json!({run: null}), "Team"),
    ] {
        for old_first in [true, false] {
            let mut more = series();
            more["description"] = json!("Old");
            let calendars = Calendars::with_event(more);
            let from = &calendars.from;
            let old = retitled(from, "Sauna", "Chess");
            calendars.change_on_the_server(patch.clone());
            from.upload_and_refresh();
            let mut expected = calendars.events().remove(0);
            calendars.set_online(false);
            let new = if title == "Run" {
                retitled(from, "Run", "Golf")
            } else {
                let texts = texts_of(from);
                let series = texts.iter().find(|text| text.contains("SUMMARY:Team"));
                let own = "RECURRENCE-ID:20261231T100000Z\r\nSUMMARY:Golf\r\n\
                           DTSTART:20261231T100000Z\r\nDTEND:20261231T110000Z";
                occurrence_of_series(series.unwrap(), own)
            };
            let edits = if old_first { [old, new] } else { [new, old] };
            for text in edits {
                from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            }
            calendars.go_online(true);

            let after = calendars.events().remove(0);
            let overrides = &mut expected["recurrenceOverrides"];
            overrides["2026-12-29T10:00:00"]["title"] = json!("Chess");
            overrides["2026-12-31T10:00:00"] = json!({"title": "Golf"});
            for name in ["description", "duration", "recurrenceOverrides"] {
                assert_eq!(
                    after[name], expected[name],
                    "{patch}, old first: {old_first}"
                );
            }
        }
    }
}

/// Another client changes the time zone of the series while the editor is open.
#[test]
fn an_older_occurrence_stays_the_same_one_in_a_new_time_zone() {
    let (chess, run) = ("2026-12-29T10:00:00", "2026-12-31T10:00:00");
    let zone = json!("Europe/Berlin");
    for online in [true, false] {
        for new_start in [None, Some("120000Z")] {
            for second_edit in [false, true] {
                let calendars = Calendars::with_event(series());
                let from = &calendars.from;
                let mut open = retitled(from, "Sauna", "Chess");
                if let Some(start) = new_start {
                    open = open.replace(
                        "DTSTART:20261229T100000Z",
                        &format!("DTSTART:20261229T{start}"),
                    );
                    assert!(open.contains(start), "{open}");
                }
                calendars.change_on_the_server(json!({"timeZone": zone}));
                from.upload_and_refresh();
                let mut expected = calendars.events().remove(0);
                calendars.set_online(online);
                from.save(&open, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
                if second_edit {
                    let text = retitled(from, "Run", "Golf");
                    from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
                }
                calendars.go_online(true);

                let overrides = &mut expected["recurrenceOverrides"];
                overrides[chess]["title"] = json!("Chess");
                if new_start.is_some() {
                    overrides[chess]["start"] = json!("2026-12-29T12:00:00");
                    overrides[chess]["timeZone"] = json!("Etc/UTC");
                }
                if second_edit {
                    overrides[run]["title"] = json!("Golf");
                }
                let after = calendars.events().remove(0);
                let case = format!("{online}, {new_start:?}, {second_edit}");
                assert_eq!(after["timeZone"], zone, "{case}");
                assert_eq!(after["recurrenceOverrides"], *overrides, "{case}");
                let rows = texts_of(from);
                let has = |title: &str| rows.iter().filter(|row| row.contains(title)).count();
                assert_eq!(
                    (has("SUMMARY:Chess"), has("SUMMARY:Sauna")),
                    (1, 0),
                    "{case}"
                );
            }
        }
    }
}

/// The user saves an editor from before a new time zone of the series, and edits that
/// occurrence again before the upload.
#[test]
fn an_older_occurrence_has_one_row_in_a_new_time_zone() {
    let zones = ["Etc/UTC", "Europe/Berlin", "America/New_York"];
    for (was, now) in [(0, 1), (1, 0), (1, 2)] {
        for (old, day) in [("Sauna", "20261229"), ("Team", "20270101")] {
            for new_start in [None, Some("T120000")] {
                let mut event = series();
                event["timeZone"] = json!(zones[was]);
                let calendars = Calendars::with_event(event);
                let from = &calendars.from;
                let mut open = retitled(from, old, "Chess").replace("\r\n ", "");
                if old == "Team" {
                    let start = open.lines().find(|line| line.starts_with("DTSTART"));
                    let start = start.unwrap().replace("20261228", day);
                    let id = start.replace("DTSTART", "RECURRENCE-ID");
                    let own = format!("{id}\r\nSUMMARY:Chess\r\n{start}\r\nDURATION:PT1H");
                    open = occurrence_of_series(&open, &own);
                }
                if let Some(new) = new_start {
                    let lines = open.split_inclusive('\n').map(|line| {
                        if line.starts_with("DTSTART") {
                            line.replace("T100000", new)
                        } else {
                            line.to_owned()
                        }
                    });
                    open = lines.collect();
                    assert!(open.contains(new), "{open}");
                }
                calendars.change_on_the_server(json!({"timeZone": zones[now]}));
                from.upload_and_refresh();
                let mut expected = calendars.events().remove(0);
                calendars.set_online(false);
                let this = Some(E_CAL_OBJ_MOD_THIS);
                from.save(&open, this).unwrap();

                let case = format!("{} to {}, {old}, {new_start:?}", zones[was], zones[now]);
                let id = format!("{day}T100000");
                let rows = texts_of(from);
                let is_of_day = |row: &&String| {
                    let mut lines = row.lines();
                    lines.any(|line| line.starts_with("RECURRENCE-ID") && line.contains(&id))
                };
                let rows: Vec<_> = rows.iter().filter(is_of_day).collect();
                assert_eq!(rows.len(), 1, "{case}: {rows:?}");
                let again = rows[0].replace("SUMMARY:Chess", "SUMMARY:Golf");
                from.save(&again, this).unwrap();
                calendars.go_online(true);

                let id = format!("{}-{}-{}T10:00:00", &day[..4], &day[4..6], &day[6..]);
                let own = &mut expected["recurrenceOverrides"][&id];
                own["title"] = json!("Golf");
                if new_start.is_some() {
                    own["start"] = json!(id.replace("T10", "T12"));
                    own["timeZone"] = json!(zones[was]);
                }
                let after = calendars.events().remove(0);
                assert_eq!(after["timeZone"], zones[now], "{case}");
                let overrides = &expected["recurrenceOverrides"];
                assert_eq!(after["recurrenceOverrides"], *overrides, "{case}");
            }
        }
    }
}

/// The time zone of the series changes again after an old editor was saved, and the user saves
/// the row of that occurrence from before the second change.
#[test]
fn an_older_occurrence_stays_the_same_one_in_a_second_new_time_zone() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let this = Some(E_CAL_OBJ_MOD_THIS);
    let zones = ["Etc/UTC", "Europe/Berlin", "America/New_York"];
    for (was, then, now) in [(0, 1, 2), (1, 0, 2), (1, 2, 0), (0, 1, 0), (1, 2, 1)] {
        for new_start in [None, Some("T120000")] {
            for online in [false, true] {
                let case = format!(
                    "{}, {}, {}, {new_start:?}, online: {online}",
                    zones[was], zones[then], zones[now]
                );
                let mut event = series();
                event["timeZone"] = json!(zones[was]);
                let calendars = Calendars::with_event(event);
                let from = &calendars.from;
                let open = retitled(from, "Sauna", "Chess").replace("\r\n ", "");
                let lines = open.split_inclusive('\n').map(|line| match new_start {
                    Some(new) if line.starts_with("DTSTART") => line.replace("T100000", new),
                    _ => line.to_owned(),
                });
                let open: String = lines.collect();
                calendars.change_on_the_server(json!({"timeZone": zones[then]}));
                from.upload_and_refresh();
                calendars.set_online(false);
                from.save(&open, this).unwrap();
                let row = retitled(from, "Chess", "Golf");

                calendars.go_online(true);
                calendars.change_on_the_server(json!({"timeZone": zones[now]}));
                from.upload_and_refresh();
                let mut expected = calendars.events().remove(0);
                assert_eq!(expected["recurrenceOverrides"][SAUNA]["title"], "Chess");
                calendars.set_online(online);
                from.save(&row, this).unwrap();
                calendars.go_online(true);

                expected["recurrenceOverrides"][SAUNA]["title"] = json!("Golf");
                let after = calendars.events().remove(0);
                for name in ["timeZone", "recurrenceOverrides"] {
                    assert_eq!(after[name], expected[name], "{case}");
                }
            }
        }
    }
}

/// The editor stays open after an offline save, and that save uploads into a new time zone.
#[test]
fn an_open_occurrence_takes_a_second_save_after_an_upload_in_a_new_time_zone() {
    let sauna = "2026-12-29T10:00:00";
    for start in ["T100000Z", "T120000Z"] {
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        calendars.set_online(false);
        let first = retitled(from, "Sauna", "Chess");
        let first = first.replace(
            "DTSTART:20261229T100000Z",
            &format!("DTSTART:20261229{start}"),
        );
        assert!(first.contains(start), "{first}");
        let this = Some(E_CAL_OBJ_MOD_THIS);
        from.save(&first, this).unwrap();
        let open = retitled(from, "Chess", "Golf");
        calendars.change_on_the_server(json!({"timeZone": "Europe/Berlin"}));
        calendars.go_online(true);
        let mut expected = calendars.events().remove(0);
        assert_eq!(expected["recurrenceOverrides"][sauna]["title"], "Chess");
        calendars.set_online(false);
        from.save(&open, this).unwrap();

        let rows = texts_of(from);
        let of_day = |row: &&String| row.contains("RECURRENCE-ID") && row.contains("20261229T");
        assert_eq!(rows.iter().filter(of_day).count(), 1, "{start}: {rows:?}");
        calendars.go_online(true);
        expected["recurrenceOverrides"][sauna]["title"] = json!("Golf");
        let after = calendars.events().remove(0);
        for name in ["timeZone", "recurrenceOverrides"] {
            assert_eq!(after[name], expected[name], "{start}");
        }
    }
}

/// The next edit compares with the text of the update, which has the new time zone too.
#[test]
fn an_older_occurrence_in_a_new_time_zone_takes_an_edit_after_a_lost_answer() {
    for back in [false, true] {
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        let open = retitled(from, "Sauna", "Chess");
        calendars.change_on_the_server(json!({"timeZone": "Europe/Berlin"}));
        from.upload_and_refresh();
        let mut expected = calendars.events().remove(0);
        let this = Some(E_CAL_OBJ_MOD_THIS);
        calendars.set_online(false);
        from.save(&open, this).unwrap();
        calendars.lose_the_update(false);
        let title = if back { "Sauna" } else { "Golf" };
        from.save(&retitled(from, "Chess", title), this).unwrap();
        calendars.go_online(true);

        let after = calendars.events().remove(0);
        let overrides = &mut expected["recurrenceOverrides"];
        overrides["2026-12-29T10:00:00"]["title"] = json!(title);
        assert_eq!(after["recurrenceOverrides"], *overrides, "{back}");
    }
}

/// The editor can write the name of a zone as libical does.
#[test]
fn an_older_occurrence_with_a_long_zone_name_goes_to_the_new_time_zone() {
    let new_zone = json!("America/New_York");
    let all = ["DTSTART", "DTEND", "RECURRENCE-ID"];
    for online in [true, false] {
        for names in [&all[..2], &all] {
            for is_moved in [false, true] {
                let mut event = series();
                event["timeZone"] = json!("Europe/Berlin");
                let calendars = Calendars::with_event(event);
                let from = &calendars.from;
                let mut open = retitled(from, "Sauna", "Chess");
                let end = if is_moved { "10" } else { "11" };
                let end = format!("DTEND;TZID=Europe/Berlin:20261229T{end}0000");
                open = open.replace("DURATION:PT1H", &end);
                if is_moved {
                    let start = "DTSTART;TZID=Europe/Berlin:20261229T";
                    assert!(open.contains(start), "{open}");
                    open = open.replace(&format!("{start}10"), &format!("{start}09"));
                }
                for name in names {
                    let long = format!("{name};TZID=/freeassociation.sourceforge.net/Europe/");
                    open = open.replace(&format!("{name};TZID=Europe/"), &long);
                    assert!(open.contains(&long), "{open}");
                }
                calendars.change_on_the_server(json!({"timeZone": new_zone}));
                from.upload_and_refresh();
                let mut expected = calendars.events().remove(0);
                calendars.set_online(online);
                from.save(&open, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
                calendars.go_online(true);

                let overrides = &mut expected["recurrenceOverrides"];
                let own = &mut overrides["2026-12-29T10:00:00"];
                own["title"] = json!("Chess");
                if is_moved {
                    own["start"] = json!("2026-12-29T09:00:00");
                    own["timeZone"] = json!("Europe/Berlin");
                }
                let after = calendars.events().remove(0);
                let case = format!("{online}, {names:?}, {is_moved}");
                assert_eq!(after["timeZone"], new_zone, "{case}");
                assert_eq!(after["recurrenceOverrides"], *overrides, "{case}");
            }
        }
    }
}

/// The occurrence of the day before can still run at the start of this one.
#[test]
fn an_unchanged_occurrence_in_an_open_editor_can_move_to_the_day_before() {
    for (length, end) in [("PT1H", "20261228T110000Z"), ("PT30H", "20261229T160000Z")] {
        let mut more = series();
        more["duration"] = json!(length);
        more["recurrenceOverrides"] = json!(null);
        let calendars = Calendars::with_event(more);
        let from = &calendars.from;
        calendars.set_online(false);
        from.modify_all(&retitled(from, "Team", "Board")).unwrap();
        let open = board_in(from);
        calendars.go_online(true);

        let own = format!(
            "RECURRENCE-ID:20261229T100000Z\r\nSUMMARY:Board\r\n\
             DTSTART:20261228T100000Z\r\nDTEND:{end}"
        );
        let edited = occurrence_of_series(&open, &own);
        from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

        let overrides = &calendars.events()[0]["recurrenceOverrides"];
        let expected = json!({"2026-12-29T10:00:00": {"start": "2026-12-28T10:00:00"}});
        assert_eq!(*overrides, expected, "{length}");
    }
}

/// The first edit of the occurrence gets no answer, and the user changes the field again.
#[test]
fn a_new_occurrence_with_no_answer_can_change_again() {
    for title in ["Golf", "Board"] {
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        calendars.set_online(false);
        from.modify_all(&retitled(from, "Team", "Board")).unwrap();
        let open = board_in(from);
        calendars.go_online(true);
        calendars.set_online(false);
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let edited = occurrence_of_series(&open, own);
        let this = Some(E_CAL_OBJ_MOD_THIS);
        from.save(&edited, this).unwrap();
        calendars.lose_the_update(false);
        let key = "2027-01-01T10:00:00";
        let occurrence = || calendars.events()[0]["recurrenceOverrides"][key].clone();
        assert_eq!(occurrence()["title"], "Chess");

        from.save(&retitled(from, "Chess", title), this).unwrap();
        calendars.change_on_the_server(json!({"description": "New"}));
        calendars.go_online(true);

        let expected = if title == "Board" {
            json!(null)
        } else {
            json!(title)
        };
        assert_eq!(occurrence()["title"], expected, "{title}: {}", occurrence());
        assert_eq!(calendars.events()[0]["title"], "Board");
        assert_eq!(occurrence()["description"], json!(null));
        assert!(
            occurrence().get("description").is_none(),
            "{}",
            occurrence()
        );
    }
}

/// EDS asks to keep the value of the server if both sides changed a field.
///
/// The occurrence had no change before. EDS calls its first offline edit a create.
#[test]
fn a_first_edit_of_an_occurrence_keeps_the_value_of_the_server() {
    const KEY: &str = "2027-01-01T10:00:00";
    const ANSWER: &str = "participants/ann/participationStatus";
    let guest = json!({
        "@type": "Participant", "calendarAddress": "mailto:ann@example.com",
        "roles": {"attendee": true}, "participationStatus": "needs-action",
    });
    for saves in 1..=2 {
        let mut event = series();
        event["participants"] = json!({"ann": guest});
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let of_series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\nLOCATION:Pub\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let edited = occurrence_of_series(of_series, own);
        let edited = edited.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=TENTATIVE");
        let this = Some(E_CAL_OBJ_MOD_THIS);
        calendars.set_online(false);
        from.save(&edited, this).unwrap();
        if saves == 2 {
            from.save(&retitled(from, "Chess", "Golf"), this).unwrap();
        }
        let theirs = json!({"title": "Tennis", ANSWER: "accepted", "priority": 7});
        calendars.change_on_the_server(json!({format!("recurrenceOverrides/{KEY}"): theirs}));
        calendars.go_online(true);

        let own = calendars.events()[0]["recurrenceOverrides"][KEY].take();
        assert_eq!(own["title"], "Tennis", "{saves}: {own}");
        assert_eq!(own[ANSWER], "accepted", "{saves}: {own}");
        assert_eq!(own["priority"], 7, "{saves}: {own}");
        // Only the user changed the place.
        assert!(own.to_string().contains("Pub"), "{saves}: {own}");
    }
}

/// Another client changes the answer of the same guest, but only for the series.
#[test]
fn a_first_answer_for_an_occurrence_stays_beside_one_for_the_series() {
    const KEY: &str = "2027-01-01T10:00:00";
    const ANSWER: &str = "participants/ann/participationStatus";
    let mut event = series();
    event["participants"] = json!({"ann": {
        "@type": "Participant", "calendarAddress": "mailto:ann@example.com",
        "roles": {"attendee": true}, "participationStatus": "needs-action",
    }});
    let calendars = Calendars::with_event(event);
    let from = &calendars.from;
    let texts = texts_of(from);
    let of_series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
    let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Team\r\n\
               DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
    let edited = occurrence_of_series(of_series, own);
    let edited = edited.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=TENTATIVE");
    calendars.set_online(false);
    from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    calendars.change_on_the_server(json!({ANSWER: "accepted"}));
    calendars.go_online(true);

    let event = calendars.events().remove(0);
    let own = &event["recurrenceOverrides"][KEY];
    assert_eq!(own[ANSWER], "tentative", "{own}");
    assert_eq!(
        event["participants"]["ann"]["participationStatus"],
        "accepted"
    );
}

/// Both sides add a guest, and only the server knows the answer. The value of the
/// new line in the editor is no answer.
#[test]
fn a_guest_whom_both_sides_add_keeps_the_answer_of_the_server() {
    const KEY: &str = "2027-01-01T10:00:00";
    let guest = |name: &str, answer: &str| {
        json!({"@type": "Participant", "calendarAddress": format!("mailto:{name}@example.com"),
            "roles": {"attendee": true}, "participationStatus": answer})
    };
    let mut titled = series();
    titled["recurrenceOverrides"] = json!({KEY: {"title": "Quiz"}});
    // The occurrence has no change on the server, or a different one.
    for mut event in [series(), titled] {
        event["participants"] = json!({"ann": guest("ann", "needs-action")});
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let of_series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Team\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let shown = match texts.iter().find(|text| text.contains("SUMMARY:Quiz")) {
            Some(text) => text.clone(),
            None => occurrence_of_series(of_series, own),
        };
        let eve = "ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:eve@example.com\r\nEND:VEVENT";
        let edited = shown.replace("END:VEVENT", eve);
        calendars.set_online(false);
        from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.change_on_the_server(json!({"participants/eve": guest("eve", "accepted")}));
        calendars.go_online(true);

        let event = calendars.events().remove(0);
        let own = event["recurrenceOverrides"][KEY].to_string();
        assert!(!own.contains("needs-action"), "{own}");
        assert_eq!(
            event["participants"]["eve"]["participationStatus"],
            "accepted"
        );
    }
}

/// The editor of an occurrence is open while another client changes the guests of the series.
#[test]
fn an_old_editor_of_an_occurrence_keeps_the_new_guests_of_the_series() {
    const KEY: &str = "2027-01-01T10:00:00";
    let guest = |name: &str| {
        json!({"@type": "Participant", "calendarAddress": format!("mailto:{name}@example.com"),
            "roles": {"attendee": true}, "participationStatus": "needs-action"})
    };
    for online in [true, false] {
        let mut event = series();
        event["participants"] =
            json!({"ann": guest("ann"), "bob": guest("bob"), "cat": guest("cat")});
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let of_series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
        let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Team\r\n\
                   DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
        let open = occurrence_of_series(of_series, own);
        let lines = open.split_inclusive('\n').map(|line| match line {
            line if line.contains("ann@") => line.replace("NEEDS-ACTION", "TENTATIVE"),
            line => line.to_owned(),
        });
        let edited: String = lines.collect();
        assert_ne!(edited, open);
        calendars.change_on_the_server(json!({
            "participants/bob": null,
            "participants/dan": guest("dan"),
            "participants/cat/participationStatus": "accepted",
        }));
        from.upload_and_refresh();
        calendars.set_online(online);
        from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.go_online(true);

        let event = calendars.events().remove(0);
        assert_eq!(
            event["recurrenceOverrides"][KEY],
            json!({"participants/ann/participationStatus": "tentative"}),
            "online: {online}"
        );
    }
}

/// The editor of a series is open while another client deletes an occurrence that had its own title.
#[test]
fn a_save_of_the_series_in_an_old_editor_keeps_an_occurrence_deleted() {
    const KEY: &str = "2027-01-01T10:00:00";
    let other = "2027-01-02T10:00:00";
    for (online, more) in [
        (true, json!({})),
        (true, json!({"title": "Run"})),
        (false, json!({})),
    ] {
        let mut event = series();
        event["recurrenceOverrides"] = json!({KEY: {"title": "Quiz"}});
        if more != json!({}) {
            event["recurrenceOverrides"][other] = more;
        }
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let open = texts.iter().find(|text| text.contains("RRULE")).unwrap();
        let edited = open.replace("SUMMARY:Team", "SUMMARY:Mine");
        assert_ne!(&edited, open);
        let deleted = json!({"excluded": true});
        calendars.change_on_the_server(json!({format!("recurrenceOverrides/{KEY}"): deleted}));
        from.upload_and_refresh();
        calendars.set_online(online);
        from.save(&edited, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
        calendars.go_online(true);

        let event = calendars.events().remove(0);
        assert_eq!(event["title"], "Mine");
        let own = &event["recurrenceOverrides"][KEY];
        assert_eq!(own, &deleted, "online: {online}");
    }
}

/// In an old editor, the user makes a single event of a series whose first occurrence another client
/// deleted. A deletion at the start of a single event would hide the event.
#[test]
fn a_series_that_becomes_a_single_event_in_an_old_editor_stays_visible() {
    const FIRST: &str = "2026-12-28T10:00:00";
    for online in [true, false] {
        for (has_rule, own) in [
            (true, json!({})),
            (true, json!({FIRST: {"title": "Quiz"}})),
            (false, json!({"2027-01-05T10:00:00": {}})),
        ] {
            let mut event = series();
            event["recurrenceOverrides"] = own.clone();
            if !has_rule {
                event["recurrenceRule"] = Value::Null;
            }
            let calendars = Calendars::with_event(event);
            let from = &calendars.from;
            let texts = texts_of(from);
            let is_rule = |line: &str| line.starts_with("RRULE") || line.starts_with("RDATE");
            let open = texts.iter().find(|text| text.lines().any(is_rule));
            let lines = open.unwrap().split_inclusive('\n');
            let edited: String = lines.filter(|line| !is_rule(line)).collect();
            calendars.change_on_the_server(json!({
                "recurrenceOverrides": {FIRST: {"excluded": true}},
            }));
            from.upload_and_refresh();
            calendars.set_online(online);
            from.save(&edited, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
            calendars.go_online(true);

            let event = calendars.events().remove(0);
            let which = format!("online: {online}, {own}");
            assert_eq!(event["recurrenceRule"], Value::Null, "{which}");
            assert_eq!(event["recurrenceOverrides"], Value::Null, "{which}");
            let rows = texts_of(from);
            assert!(!rows.concat().contains("EXDATE"), "{which}: {rows:?}");
        }
    }
}

/// The create of an event got no answer, and both sides change its title since then.
#[test]
fn a_new_event_keeps_the_value_of_the_user() {
    let calendars = Calendars::with_event(json!({}));
    let to = &calendars.to;
    calendars.set_online(false);
    put(&calendars.from, to, ID, true, str::to_owned).unwrap();
    *to.refusal.unanswered.lock().unwrap() = Some(r#""create":{"#.to_owned());
    to.set_online(true);
    *to.refusal.unanswered.lock().unwrap() = None;
    to.set_online(false);
    let events = calendars.events();
    let copy = events.iter().find(|event| event["id"] != ID).unwrap();
    let id = jmap_proto::Id::from(copy["id"].as_str().unwrap());
    let theirs = json!({"title": "Tennis", "priority": 7});
    let account = to.server.account_id();
    to.client.event_update(&account, &id, theirs).unwrap();

    to.modify_all(&retitled(to, "Team", "Chess")).unwrap();
    calendars.go_online(true);

    let events = calendars.events();
    assert_eq!(events.len(), 2);
    let copy = events.iter().find(|event| event["id"] != ID).unwrap();
    assert_eq!(copy["title"], "Chess");
    assert_eq!(copy["priority"], 7);
}

/// The save from the open editor gets no answer, and the user changes the field again.
#[test]
fn a_field_set_back_with_no_answer_can_change_again() {
    for title in ["Chess", "Board"] {
        let calendars = Calendars::with_event(json!({"description": "Old"}));
        let from = &calendars.from;
        calendars.set_online(false);
        from.modify_all(&retitled(from, "Team", "Board")).unwrap();
        let open = board_in(from);
        calendars.go_online(true);
        calendars.set_online(false);
        from.modify_all(&open.replace("SUMMARY:Board", "SUMMARY:Team"))
            .unwrap();
        calendars.lose_the_update(false);
        assert_eq!(calendars.events()[0]["title"], "Team");

        from.modify_all(&retitled(from, "Team", title)).unwrap();
        calendars.change_on_the_server(json!({"description": "New"}));
        calendars.go_online(true);

        let event = &calendars.events()[0];
        assert_eq!(event["title"], title);
        assert_eq!(event["description"], "New");
    }
}

/// The base of a move to an older row is also only in the text.
#[test]
fn a_move_to_an_older_row_with_no_answer_can_change_again() {
    let calendars = Calendars::with_event(json!({}));
    let (from, to) = (&calendars.from, &calendars.to);
    // The first calendar keeps its row, because it is offline.
    calendars.set_online(false);
    put(from, to, ID, false, str::to_owned).unwrap();
    from.set_online(false);
    to.set_online(true);
    calendars.change_on_the_server(json!({"calendarIds": {"CAL2": true}, "description": "New"}));
    to.upload_and_refresh();
    to.set_online(false);
    put(to, from, ID, false, BOARD).unwrap();
    calendars.lose_the_update(false);
    assert_eq!(calendars.events()[0]["title"], "Board");

    from.modify_all(&retitled(from, "Board", "Chess")).unwrap();
    calendars.go_online(true);

    let event = &calendars.events()[0];
    assert_eq!(event["title"], "Chess");
    assert_eq!(event["description"], "New");
}

/// The create of an event and then an update got no answer, and the row still waits.
#[test]
fn an_offline_edit_after_two_lost_answers_reaches_the_server() {
    // `Remote` is a change of another client. The other steps are titles.
    const ANSWER: &str = "the answer is lost";
    const REQUEST: &str = "the request is lost";
    let cases: [(&[&str], &str); 7] = [
        (&["1", ANSWER, "Team"], "Team"),
        (&["1", ANSWER, "2"], "2"),
        (&["1", ANSWER, "2", ANSWER, "Team"], "Team"),
        (&["1", ANSWER, "2", REQUEST, "Team"], "Team"),
        (&["1", REQUEST, "Team"], "Team"),
        // The user did not change the title since the create.
        (&["1", REQUEST, "Remote", "Team"], "Remote"),
        (&["Remote"], "Remote"),
    ];
    for (comes_back, moves) in [(false, false), (false, true), (true, false), (true, true)] {
        for (steps, title) in cases {
            let calendars = if comes_back {
                Calendars::with_event_that_came_back(json!({}))
            } else {
                Calendars::with_unanswered_event(str::to_owned)
            };
            let row = if comes_back { ID } else { FRESH };
            let events = calendars.events();
            let id = events.iter().find(|event| event["id"] != ID).unwrap()["id"].clone();
            let id = jmap_proto::Id::from(id.as_str().unwrap());
            let patch = |patch: Value| {
                let from = &calendars.from;
                let account = from.server.account_id();
                from.client.event_update(&account, &id, patch).unwrap();
            };
            for step in steps {
                match *step {
                    ANSWER => calendars.lose_the_update(false),
                    REQUEST => calendars.lose_the_update(true),
                    "Remote" => patch(json!({"title": "Remote"})),
                    title => calendars.edit_line(&format!("\nUID:{row}\r"), "SUMMARY", title),
                }
            }
            patch(json!({"description": "New"}));
            if moves {
                move_event(&calendars.from, &calendars.to, row).unwrap();
            }

            calendars.go_online(true);

            let events = calendars.events();
            let which = format!("comes back: {comes_back}, moves: {moves}, {steps:?}: {events:?}");
            assert_eq!(events.len(), if comes_back { 1 } else { 2 }, "{which}");
            let event = events.iter().find(|event| event["id"] == id.as_str());
            let event = event.expect(&which);
            assert_eq!(event["title"], title, "{which}");
            assert_eq!(event["description"], "New", "{which}");
            let moved = usize::from(moves);
            let rows = [events.len() - moved, moved];
            assert_eq!(calendars.rows(), rows, "{which}");
        }
    }
}

/// Some clients keep no property that they do not know.
#[test]
fn an_edit_with_no_private_property_changes_an_event_that_came_back() {
    for more in [json!({}), series()] {
        let calendars = Calendars::with_event_that_came_back(more);
        let rows = calendars.from.backend.cached_components();
        let row = |text: &&String| !text.contains("RECURRENCE-ID");
        let text = rows.values().find(row).unwrap().replace("\r\n ", "");
        let lines = text.split_inclusive('\n');
        let text: String = lines.filter(|line| !line.starts_with("X-JMAP")).collect();
        let text = text.replace("SUMMARY:Team", "SUMMARY:Later");
        calendars.from.save(&text, Some(E_CAL_OBJ_MOD_ALL)).unwrap();

        calendars.go_online(true);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Later", "CAL1")]));
        assert_eq!(calendars.rows(), [rows.len(), 0]);
    }
}

/// An update got no answer, and the event also moves offline before or after it.
fn edit_a_moved_event_after_a_lost_answer(kind: &str) {
    // `Remote` is a change of another client. The other steps are titles.
    const ANSWER: &str = "the answer is lost";
    const REQUEST: &str = "the request is lost";
    const MOVE: &str = "to the next calendar";
    const BACK: &str = "to the calendar before";
    let cases: [(&[&str], &str); 26] = [
        (&[MOVE, "1", ANSWER, "Team"], "Team"),
        (&[MOVE, "1", ANSWER, "2"], "2"),
        (&["1", MOVE, ANSWER, "Team"], "Team"),
        (&["1", MOVE, ANSWER, "2"], "2"),
        (&[MOVE, "1", ANSWER, "2", ANSWER, "Team"], "Team"),
        (&[MOVE, "1", REQUEST, "Team"], "Team"),
        (&["1", ANSWER, "Team", MOVE], "Team"),
        (&["1", ANSWER, "2", MOVE], "2"),
        (&["1", ANSWER, MOVE, "Team"], "Team"),
        (&["1", ANSWER, MOVE, "2", ANSWER, "Team"], "Team"),
        (&["1", ANSWER, MOVE, "2", ANSWER, "1"], "1"),
        (&["1", MOVE, ANSWER, MOVE, "Team"], "Team"),
        (&["1", ANSWER, MOVE, MOVE, "Team"], "Team"),
        (&["1", ANSWER, "2", MOVE, ANSWER, MOVE, "Team"], "Team"),
        (&[MOVE, "1", ANSWER, BACK, "Team"], "Team"),
        (&[MOVE, "1", ANSWER, "Team", BACK], "Team"),
        (&["1", ANSWER, MOVE, BACK, "Team"], "Team"),
        (&["1", ANSWER, MOVE, "2", ANSWER, BACK, "Team"], "Team"),
        (&["1", MOVE, BACK, ANSWER, "Team"], "Team"),
        (&[MOVE, BACK, "1", ANSWER, "2"], "2"),
        (&[MOVE, BACK, "1", ANSWER, "2", MOVE], "2"),
        (&["1", MOVE, BACK, MOVE], "1"),
        (&["1", ANSWER, MOVE, BACK, MOVE, "Team"], "Team"),
        // The server keeps the change of another client.
        (&["1", MOVE, ANSWER, "Remote", "Team"], "Remote"),
        (&["1", ANSWER, "Remote", "Team", MOVE], "Remote"),
        (&["1", REQUEST, "Remote", MOVE], "Remote"),
    ];
    let mut wrong = Vec::new();
    {
        for (steps, title) in cases {
            // The edit of an event that the server does not know wins over another client.
            let title = match kind {
                "known" => title,
                _ if steps.ends_with(&["Remote", MOVE]) => "1",
                _ => title,
            };
            let calendars = match kind {
                "known" => Calendars::with_event(json!({"description": "Old"})),
                "new" => Calendars::with_unanswered_event(str::to_owned),
                _ => Calendars::with_event_that_came_back(json!({"description": "Old"})),
            };
            calendars.set_online(false);
            let third = calendars.from.third_calendar();
            files_beside_the_database(&third);
            third.upload_and_refresh();
            third.set_online(false);
            let places = [&calendars.from, &calendars.to, &third];
            let events = calendars.events();
            let id = events
                .iter()
                .find(|event| kind != "new" || event["id"] != ID);
            let id = jmap_proto::Id::from(id.unwrap()["id"].as_str().unwrap());
            let patch = |patch: Value| {
                let from = &calendars.from;
                let account = from.server.account_id();
                from.client.event_update(&account, &id, patch).unwrap();
            };
            let mut place = 0;
            let mut row = if kind == "new" { FRESH } else { ID }.to_owned();
            for step in steps {
                // An upload with nothing to send gives the row the id of the event.
                let keys = places[place].backend.cached_components();
                if !keys.keys().any(|key| key.starts_with(&row)) {
                    row = id.to_string();
                }
                match *step {
                    ANSWER => places[place].lose_an_update(false),
                    REQUEST => places[place].lose_an_update(true),
                    MOVE => {
                        move_event(places[place], places[place + 1], &row).unwrap();
                        place += 1;
                        row = row_of(places[place]);
                    }
                    BACK => {
                        move_event(places[place], places[place - 1], &row).unwrap();
                        place -= 1;
                        let rows = places[place].backend.cached_components();
                        let key = rows
                            .keys()
                            .find(|key| kind != "new" || !key.starts_with(ID));
                        row = key.unwrap().split(' ').next().unwrap().to_owned();
                    }
                    "Remote" => patch(json!({"title": "Remote"})),
                    title => retitle(places[place], &row, title),
                }
            }
            patch(json!({"description": "New"}));

            for place in places {
                place.set_online(true);
            }
            for place in places.iter().chain(&places) {
                place.upload_and_refresh();
            }

            let events = calendars.events();
            let event = events.iter().find(|event| event["id"] == id.as_str());
            let calendar = format!("CAL{}", place + 1);
            let is_right = event.is_some_and(|event| {
                event["title"] == title
                    && event["description"] == "New"
                    && event["calendarIds"] == json!({ calendar: true })
            }) && events.len() == if kind == "new" { 2 } else { 1 };
            if !is_right {
                wrong.push(format!("{kind} {steps:?}: {events:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
}

#[test]
fn an_edit_of_a_moved_event_after_a_lost_answer_reaches_the_server() {
    edit_a_moved_event_after_a_lost_answer("known");
}

#[test]
fn an_edit_of_a_moved_new_event_after_two_lost_answers_reaches_the_server() {
    edit_a_moved_event_after_a_lost_answer("new");
}

#[test]
fn an_edit_of_a_moved_event_that_came_back_after_two_lost_answers_reaches_the_server() {
    edit_a_moved_event_after_a_lost_answer("comes back");
}

/// Changes the title of the event `row`.
fn retitle(calendar: &Fixture, row: &str, title: &str) {
    let rows = calendar.backend.cached_components();
    let line = format!("\nUID:{row}\r");
    let text = rows.values().find(|text| text.contains(&line)).unwrap();
    let text = text.replace("\r\n ", "");
    let old = text.lines().find(|line| line.starts_with("SUMMARY"));
    let new = text.replace(old.unwrap(), &format!("SUMMARY:{title}"));
    calendar.save(&new, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
}

impl Calendars {
    /// A meeting moves offline. The answer of the second calendar gets lost, so a refresh shows
    /// its server copy `CE1` beside the row that waits. Gives the name of that row.
    fn with_moved_meeting_and_server_copy() -> (Self, String) {
        let calendars = Self::with_event(meeting("mailto:alice@example.com"));
        calendars.schedule();
        calendars.set_online(false);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        let row = row_of(&calendars.to);
        let (to, faults) = (&calendars.to, &calendars.to.refusal);
        *faults.unanswered.lock().unwrap() = Some("CalendarEvent/set".to_owned());
        *faults.goes_down.lock().unwrap() = true;
        to.set_online(true);
        *faults.unanswered.lock().unwrap() = None;
        *faults.goes_down.lock().unwrap() = false;
        *faults.is_down.lock().unwrap() = false;
        to.backend.refresh();
        calendars.set_online(false);
        assert_eq!(to.backend.cached_components().len(), 2);
        (calendars, row)
    }
}

/// EDS uploads the most recent row first, so the deletion of the server copy goes before the move.
#[test]
fn a_moved_meeting_stays_when_the_user_deletes_its_server_copy() {
    for target_first in [true, false] {
        let (calendars, row) = Calendars::with_moved_meeting_and_server_copy();
        calendars.to.remove(ID);

        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
        assert_eq!(calendars.events()[0]["id"], ID, "{row}");
        assert_eq!(calendars.messages(), [], "{row}");
        assert_eq!(calendars.rows(), [0, 1]);
    }
}

#[test]
fn a_moved_meeting_goes_when_the_user_deletes_it_and_its_server_copy() {
    for order in 0..4 {
        let (calendars, row) = Calendars::with_moved_meeting_and_server_copy();
        let names = [row.as_str(), ID];
        calendars.to.remove(names[order / 2]);
        calendars.to.remove(names[1 - order / 2]);

        calendars.go_online(order % 2 == 0);

        assert_eq!(calendars.on_server(), [], "{order}");
        assert_eq!(calendars.rows(), [0, 0]);
    }
}

#[test]
fn a_deleted_event_goes_when_a_different_event_moves_to_its_calendar() {
    for target_first in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        copy_row(&calendars.from, &calendars.to, ID, FRESH);
        calendars.go_online(true);
        calendars.set_online(false);
        let old = row_of(&calendars.to);
        move_event(&calendars.from, &calendars.to, ID).unwrap();
        // The edit makes the deletion go before the move.
        retitle(&calendars.to, &old, "Board");
        calendars.to.remove(&old);

        calendars.go_online(target_first);

        assert_eq!(calendars.on_server(), found(&[(TEAM, "Team", "CAL2")]));
        assert_eq!(calendars.rows(), [0, 1]);
    }
}

/// A file is not in the differences of the text, so the upload has no other sign.
#[test]
fn a_file_that_the_user_changes_back_after_a_lost_answer_is_as_the_user_sees_it() {
    const ANSWER: &str = "the answer is lost";
    const REQUEST: &str = "the request is lost";
    const REMOTE: &str = "another client adds a file";
    const TITLE: &str = "a new title";
    // The other steps are the content of the file, "" for no file.
    let cases: [(&[&str], &str); 17] = [
        (&["", "one", ANSWER, ""], ""),
        (&["one", "", ANSWER, "one"], "one"),
        (&["one", "three", ANSWER, "one"], "one"),
        (&["", "one", ANSWER, "three"], "three"),
        (&["one", "", ANSWER, "three"], "three"),
        (&["one", "three", ANSWER, ""], ""),
        (&["", "one", ANSWER, "three", ANSWER, ""], ""),
        (&["", "one", REQUEST, ""], ""),
        (&["one", "", REQUEST, "one"], "one"),
        (&["one", "three", REQUEST, "one"], "one"),
        (&["", "one", ANSWER, REMOTE, ""], ""),
        (&["one", "", ANSWER, REMOTE, "one"], "one"),
        (&["one", "", REQUEST, REMOTE, "one"], "one"),
        // Only the first update arrived, and the second one has its title too.
        (&["", TITLE, ANSWER, "one", REQUEST], "one"),
        (&["one", TITLE, ANSWER, "", REQUEST, "one"], "one"),
        (&["one", TITLE, ANSWER, "", REQUEST], ""),
        (&["", "one", ANSWER, TITLE, REQUEST, ""], ""),
    ];
    let mut wrong = Vec::new();
    for (steps, last) in cases {
        let calendars = Calendars::with_event(json!({}));
        let from = &calendars.from;
        let server = &from.server;
        let set_file = |content: &str| {
            let text = from.backend.cached_components().into_values().next();
            let text = text.unwrap().replace("\r\n ", "");
            let lines = text.split_inclusive('\n');
            let mut text: String = lines.filter(|l| !l.starts_with("ATTACH")).collect();
            if !content.is_empty() {
                let data = base64::engine::general_purpose::STANDARD.encode(content);
                let file = format!(
                    "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=n.txt:{data}\r\nEND:VEVENT"
                );
                text = text.replace("END:VEVENT", &file);
            }
            from.save(&text, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
        };
        set_file(steps[0]);
        calendars.set_online(false);
        for step in &steps[1..] {
            match *step {
                ANSWER => calendars.lose_the_update(false),
                REQUEST => calendars.lose_the_update(true),
                REMOTE => {
                    let blob = server.with_account_mut(server.account_id(), |account| {
                        account.add_blob("text/plain", b"theirs".to_vec())
                    });
                    let link = json!({"@type": "Link", "rel": "enclosure", "title": "other.txt",
                        "blobId": blob.as_str(), "contentType": "text/plain", "size": 6});
                    let mut links = calendars.events()[0]["links"].clone();
                    if links.is_null() {
                        links = json!({});
                    }
                    links["theirs"] = link;
                    calendars.change_on_the_server(json!({"links": links}));
                }
                TITLE => calendars.edit_line("VEVENT", "SUMMARY", "Board"),
                content => set_file(content),
            }
        }

        calendars.go_online(true);

        let links = calendars.events()[0]["links"].as_object().cloned();
        let links = links.unwrap_or_default();
        let mut found: Vec<_> = links
            .values()
            .map(|link| {
                (
                    link["title"].as_str().unwrap(),
                    link["size"].as_u64().unwrap(),
                )
            })
            .collect();
        found.sort_unstable();
        let mut expected = Vec::new();
        if !last.is_empty() {
            expected.push(("n.txt", last.len() as u64));
        }
        if steps.contains(&REMOTE) {
            expected.push(("other.txt", 6));
        }
        if found != expected {
            wrong.push(format!("{steps:?}: {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// EDS drops the title and the key of a file, and its name in EDS can be a different one.
#[test]
fn a_file_with_the_name_of_another_file_can_go_after_a_lost_answer() {
    for lost in [true, false] {
        let calendars = Calendars::with_event(json!({}));
        let from = &calendars.from;
        let server = &from.server;
        let link = |content: &[u8]| {
            let blob = server.with_account_mut(server.account_id(), |account| {
                account.add_blob("text/plain", content.to_vec())
            });
            json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
                "title": "n.txt", "contentType": "text/plain", "size": content.len()})
        };
        let links = json!({"a1": link(b"one"), "a2": link(b"three")});
        calendars.change_on_the_server(json!({"links": links}));
        from.upload_and_refresh();
        calendars.set_online(false);
        calendars.edit_line("VEVENT", "SUMMARY", "Board");
        if lost {
            calendars.lose_the_update(false);
        }
        let text = from.backend.cached_components().into_values().next();
        let text = text.unwrap().replace("\r\n ", "");
        let is_one = |line: &str| line.starts_with("ATTACH;FILENAME=n (a1).txt");
        assert_eq!(
            text.lines().filter(|line| is_one(line)).count(),
            1,
            "{text}"
        );
        let lines = text.split_inclusive('\n');
        let text: String = lines.filter(|line| !is_one(line)).collect();
        from.save(&text, Some(E_CAL_OBJ_MOD_ALL)).unwrap();

        calendars.go_online(true);

        let links = calendars.events()[0]["links"].as_object().cloned();
        let keys: Vec<_> = links.unwrap().into_iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["a2"], "lost: {lost}");
    }
}

/// The folder of the local files of `calendar`.
fn local_folder(calendar: &Fixture) -> std::path::PathBuf {
    // SAFETY: the backend of the fixture is live.
    let folder = unsafe { read_string(e_cal_backend_get_cache_dir(calendar.backend.raw.cast())) };
    folder.unwrap().into()
}

/// `text` with the new file `one.txt`, as the editor of Evolution saves it.
///
/// As `ece_save_component_attachments_sync`: it copies the file to the path from the `UID` and
/// the name, over a file that is there.
fn with_file_of_the_editor(calendar: &Fixture, text: &str, content: &str) -> String {
    let path = local_folder(calendar).join(format!("{ID}-one.txt"));
    std::fs::write(&path, content).unwrap();
    let file = format!("ATTACH;FILENAME=one.txt:file://{}\r\n", path.display());
    text.replace("END:VEVENT", &format!("{file}END:VEVENT"))
}

/// Whether the file that the editor wrote is still there.
fn has_file_of_the_editor(calendar: &Fixture) -> bool {
    local_folder(calendar)
        .join(format!("{ID}-one.txt"))
        .exists()
}

#[test]
fn a_file_of_the_editor_keeps_an_older_file_with_the_same_name() {
    let pairs = [
        ["Team", "Team"],
        ["Team", "Sauna"],
        ["Sauna", "Team"],
        ["Sauna", "Run"],
    ];
    // Whether the first and the second save are online.
    let networks = [[true, true], [true, false], [false, false]];
    for (titles, online) in pairs
        .into_iter()
        .flat_map(|titles| networks.map(|online| (titles, online)))
    {
        let case = format!("{titles:?}, online: {online:?}");
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        for ((title, content), online) in titles.into_iter().zip(["first", "second"]).zip(online) {
            calendars.set_online(online);
            let scope = match title {
                "Team" => E_CAL_OBJ_MOD_ALL,
                _ => E_CAL_OBJ_MOD_THIS,
            };
            let text = retitled(from, title, title);
            let text = with_file_of_the_editor(from, &text, content);
            from.save(&text, Some(scope)).unwrap();
        }
        let check = |is_offline: bool| {
            let shown = titles.map(|title| contents_in(from, title));
            let both = vec!["first".to_owned(), "second".to_owned()];
            let (first, second) = (vec![both[0].clone()], vec![both[1].clone()]);
            // An occurrence also shows the file of its series, after the server has both.
            let expected = match titles {
                ["Team", "Team"] => [both.clone(), both],
                ["Team", "Sauna"] if !is_offline => [first, both],
                ["Sauna", "Team"] if !is_offline || online[0] && online[1] => [both, second],
                _ => [first, second],
            };
            assert_eq!(shown, expected, "{case}");
            assert!(!has_file_of_the_editor(from), "{case}");
        };
        check(!online[1]);
        calendars.go_online(true);
        check(false);
    }
}

/// The editor stays open after the failure, and its text names the file.
#[test]
fn a_file_of_the_editor_stays_after_a_failed_save() {
    let calendars = Calendars::with_event(json!({}));
    let from = &calendars.from;
    let text = with_file_of_the_editor(from, &retitled(from, "Team", "Board"), "first");
    // A missing file in the folder of the calendar. Newer EDS does not read a file from elsewhere.
    let missing = local_folder(from).join("no/two.txt");
    let wrong = format!(
        "ATTACH;FILENAME=two.txt:file://{}\r\nEND:VEVENT",
        missing.display()
    );
    let wrong = text.replace("END:VEVENT", &wrong);
    from.modify_all(&wrong).unwrap_err();
    assert!(has_file_of_the_editor(from));

    from.modify_all(&text).unwrap();
    assert_eq!(contents_in(from, "Board"), ["first"]);
    assert!(!has_file_of_the_editor(from));
}

/// Offline, EDS keeps the row of a deleted occurrence and gives it to the next save.
#[test]
fn a_changed_occurrence_that_the_user_deletes_stays_deleted() {
    const SAUNA: &str = "20261229T100000Z";
    const RUN: &str = "20261231T100000Z";
    let check = |case: &str, steps: &dyn Fn(&Fixture), title: &str, deleted: &[&str]| {
        for online in [true, false] {
            let case = format!("{case}, online {online}");
            let calendars = Calendars::with_event(series());
            let from = &calendars.from;
            calendars.set_online(online);
            steps(from);
            let check_rows = || {
                let rows = from.backend.cached_components();
                assert!(rows.contains_key(&format!("{ID} ")), "{case}");
                for rid in deleted {
                    assert!(!rows.contains_key(&format!("{ID} {rid}")), "{case}: {rid}");
                }
                assert_eq!(rows.len(), 3 - deleted.len(), "{case}");
            };
            check_rows();
            calendars.go_online(true);
            check_rows();

            let event = &calendars.events()[0];
            assert_eq!(event["title"], title, "{case}");
            for (rid, key) in [(SAUNA, "2026-12-29"), (RUN, "2026-12-31")] {
                let occurrence = &event["recurrenceOverrides"][format!("{key}T10:00:00")];
                let is_there = occurrence["title"].is_string();
                assert_eq!(is_there, !deleted.contains(&rid), "{case}: {event}");
            }
            assert_eq!(from.notices(), [""; 0], "{case}");
        }
    };
    let remove = |from: &Fixture, rid: &str| from.remove_one(ID, Some(rid));
    let change_title = |from: &Fixture| {
        from.modify_all(&retitled(from, "Team", "Board")).unwrap();
    };
    check("one", &|from| remove(from, SAUNA), "Team", &[SAUNA]);
    let change_first = |from: &Fixture| {
        let text = retitled(from, "Sauna", "Bath");
        from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        remove(from, SAUNA);
    };
    check("changed before", &change_first, "Team", &[SAUNA]);
    let then_series = |from: &Fixture| {
        remove(from, SAUNA);
        change_title(from);
    };
    check("then the series", &then_series, "Board", &[SAUNA]);
    let both = |from: &Fixture| {
        remove(from, SAUNA);
        remove(from, RUN);
    };
    check("both", &both, "Team", &[SAUNA, RUN]);
    let future = |from: &Fixture| from.remove_scope(ID, Some(RUN), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    check("future", &future, "Team", &[RUN]);
    // This one has a property that iCalendar cannot have.
    let all = |from: &Fixture| from.remove_scope(ID, Some(SAUNA), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    check("future, shown in part", &all, "Team", &[SAUNA, RUN]);
}

/// The deletion of the event waits for the upload, so its rows stay.
#[test]
fn a_deleted_series_with_a_deleted_occurrence_goes() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    calendars.set_online(false);
    from.remove_one(ID, Some("20261229T100000Z"));
    from.remove_one(ID, None);
    calendars.go_online(true);

    assert_eq!(calendars.events(), [json!(null); 0]);
    assert_eq!(calendars.rows(), [0, 0]);
    assert_eq!(from.notices(), [""; 0]);
}

/// The row keeps four versions, and the one of the open editor is the oldest of them.
#[test]
fn an_older_occurrence_keeps_its_version_after_a_lost_answer() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let open = retitled(from, "Sauna", "Chess");
    for number in 1..=3 {
        calendars.change_on_the_server(json!({"description": format!("New {number}")}));
        from.upload_and_refresh();
    }
    let this = Some(E_CAL_OBJ_MOD_THIS);
    calendars.set_online(false);
    from.save(&open, this).unwrap();
    calendars.lose_the_update(false);
    from.save(&retitled(from, "Chess", "Golf"), this).unwrap();
    calendars.go_online(true);

    let event = calendars.events().remove(0);
    let expected = json!({"title": "Golf", "example.com:room": "7"});
    assert_eq!(event["description"], "New 3");
    assert_eq!(
        event["recurrenceOverrides"]["2026-12-29T10:00:00"],
        expected
    );
}

/// The calendar has two versions of the event. EDS calls this first edit a create.
#[test]
fn a_first_edit_of_an_occurrence_keeps_a_later_change_of_another_client() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let open = retitled(from, "Sauna", "Bath");
    calendars.change_on_the_server(json!({"description": "New"}));
    from.upload_and_refresh();
    calendars.set_online(false);
    let texts = texts_of(from);
    let series = texts.iter().find(|text| text.contains("SUMMARY:Team"));
    let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Chess\r\n\
               DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
    let edited = occurrence_of_series(series.unwrap(), own);
    from.save(&edited, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    let run = "recurrenceOverrides/2026-12-31T10:00:00/title";
    calendars.change_on_the_server(json!({"description": "Newest", run: "Jog"}));
    let mut expected = calendars.events().remove(0);
    calendars.go_online(true);

    expected["recurrenceOverrides"]["2027-01-01T10:00:00"] = json!({"title": "Chess"});
    let after = calendars.events().remove(0);
    for name in ["description", "recurrenceOverrides"] {
        assert_eq!(after[name], expected[name]);
    }

    // The row still has the version of an editor that was open all the time.
    from.save(&open, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    expected["recurrenceOverrides"]["2026-12-29T10:00:00"]["title"] = json!("Bath");
    let after = calendars.events().remove(0);
    assert_eq!(
        after["recurrenceOverrides"],
        expected["recurrenceOverrides"]
    );
}

/// Another client deletes an occurrence that the user changed offline.
#[test]
fn a_change_of_a_deleted_occurrence_gives_a_notice() {
    let gone = "The event “Chess” was deleted on the server, so your change to it was not saved";
    let excluded = json!({"excluded": true});
    let of_sauna = "recurrenceOverrides/2026-12-29T10:00:00";
    let of_run = "recurrenceOverrides/2026-12-31T10:00:00";
    for (deleted, old_editor, notices) in [
        (of_sauna, false, vec![gone]),
        (of_sauna, true, vec![gone]),
        // The user did not change the occurrence of this deletion.
        (of_run, false, vec![]),
    ] {
        let context = format!("{deleted}, old editor: {old_editor}");
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        let open = retitled(from, "Sauna", "Chess");
        calendars.change_on_the_server(json!({deleted: excluded}));
        if old_editor {
            from.upload_and_refresh();
        }
        calendars.set_online(false);
        from.save(&open, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        // An edit of the series sends each occurrence again.
        let series = retitled(from, "Team", "Team 2");
        from.save(&series, Some(E_CAL_OBJ_MOD_ALL)).unwrap();
        calendars.go_online(true);

        let event = calendars.events().remove(0);
        let id = deleted.split_once('/').unwrap().1;
        assert_eq!(event["title"], "Team 2", "{context}");
        assert_eq!(event["recurrenceOverrides"][id], excluded, "{context}");
        assert_eq!(from.notices(), notices, "{context}");
        // The next refresh and save must not give it again.
        from.upload_and_refresh();
        assert_eq!(from.notices(), notices, "{context}");
    }
}

/// Another client changes the series while the editor of an occurrence is open.
#[test]
fn a_field_that_an_occurrence_had_from_its_series_is_no_conflict() {
    let sauna = "2026-12-29T10:00:00";
    let free = "2027-01-01T10:00:00";
    let priority = json!({"priority": 5});
    for online in [false, true] {
        for (id, patch, mut expected) in [
            (sauna, json!({"description": "New"}), json!({})),
            (
                sauna,
                json!({"description": "New", format!("recurrenceOverrides/{sauna}/priority"): 5}),
                priority.clone(),
            ),
            (
                free,
                json!({"description": "New", format!("recurrenceOverrides/{free}"): priority}),
                priority.clone(),
            ),
        ] {
            let context = format!("{patch}, online: {online}");
            let mut event = series();
            event["description"] = json!("Old");
            let calendars = Calendars::with_event(event);
            let from = &calendars.from;
            let shown = match id == sauna {
                true => retitled(from, "Sauna", "Sauna"),
                false => {
                    let own = "RECURRENCE-ID:20270101T100000Z\r\nSUMMARY:Team\r\n\
                               DTSTART:20270101T100000Z\r\nDTEND:20270101T110000Z";
                    let texts = texts_of(from);
                    let series = texts.iter().find(|text| text.contains("SUMMARY:Team"));
                    occurrence_of_series(series.unwrap(), own)
                }
            };
            let mine = shown.replace("DESCRIPTION:Old", "DESCRIPTION:Mine");
            assert_ne!(shown, mine);
            calendars.change_on_the_server(patch);
            from.upload_and_refresh();
            calendars.set_online(online);
            from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            calendars.go_online(true);

            if id == sauna {
                expected["title"] = json!("Sauna");
                expected["example.com:room"] = json!("7");
            }
            expected["description"] = json!("Mine");
            let event = calendars.events().remove(0);
            assert_eq!(event["description"], "New", "{context}");
            assert_eq!(event["recurrenceOverrides"][id], expected, "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

/// The deletion or the change of the other client wins, as the upload asks for.
#[test]
fn a_field_of_an_occurrence_that_another_client_changed_is_a_conflict() {
    let sauna = "recurrenceOverrides/2026-12-29T10:00:00";
    for (had, patch, expected) in [
        // The occurrence had this title itself, and the other client removed it.
        (
            json!({"title": "Sauna", "priority": 5}),
            json!({"title": "Crew", format!("{sauna}/title"): null}),
            json!({"priority": 5}),
        ),
        // The occurrence had the title of the series, and the other client gave it one.
        (
            json!({"priority": 5}),
            json!({"title": "Crew", format!("{sauna}/title"): "Theirs"}),
            json!({"priority": 5, "title": "Theirs"}),
        ),
    ] {
        let mut event = series();
        event["recurrenceOverrides"]["2026-12-29T10:00:00"] = had;
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let shown = texts.iter().find(|text| text.contains("PRIORITY:5"));
        let mine = shown.unwrap().replace("SUMMARY:", "SUMMARY:My ");
        calendars.change_on_the_server(patch);
        from.upload_and_refresh();
        calendars.set_online(false);
        from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.go_online(true);

        let event = calendars.events().remove(0);
        assert_eq!(
            event["recurrenceOverrides"]["2026-12-29T10:00:00"],
            expected
        );
    }
}

/// A deleted or an additional occurrence comes first in the overrides of the old version.
#[test]
fn an_earlier_occurrence_does_not_hide_the_fields_of_an_old_one() {
    let sauna = "recurrenceOverrides/2026-12-29T10:00:00";
    for (id, value) in [
        ("2026-12-28T10:00:00", json!({"excluded": true})),
        ("2026-12-27T15:00:00", json!({})),
    ] {
        for (removed, expected) in [
            (format!("{sauna}/title"), json!({"priority": 5})),
            (
                sauna.to_owned(),
                json!({"title": "My Sauna", "priority": 5}),
            ),
        ] {
            let mut event = series();
            event["recurrenceOverrides"] = json!({
                id: value,
                "2026-12-29T10:00:00": {"title": "Sauna", "priority": 5},
            });
            let calendars = Calendars::with_event(event);
            let from = &calendars.from;
            let texts = texts_of(from);
            let shown = texts.iter().find(|text| text.contains("PRIORITY:5"));
            let mine = shown.unwrap().replace("SUMMARY:", "SUMMARY:My ");
            calendars.change_on_the_server(json!({"title": "Crew", removed.as_str(): null}));
            from.upload_and_refresh();
            calendars.set_online(false);
            from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            calendars.go_online(true);

            let own = &calendars.events()[0]["recurrenceOverrides"]["2026-12-29T10:00:00"];
            assert_eq!(*own, expected, "{id}, {removed}");
        }
    }
}

/// The answer of a guest for one occurrence, and a new answer of that guest for the series.
#[test]
fn an_answer_for_one_occurrence_stays_beside_a_new_answer_for_the_series() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let answer = "participants/ann/participationStatus";
    let of_sauna = format!("recurrenceOverrides/{SAUNA}/participants~1ann~1participationStatus");
    for refreshed in [false, true] {
        for (own, patch, expected) in [
            // The occurrence had the answer for the series.
            (
                json!({}),
                json!({answer: "accepted"}),
                json!({answer: "tentative"}),
            ),
            (
                json!({"title": "Sauna"}),
                json!({answer: "accepted"}),
                json!({answer: "tentative"}),
            ),
            // Both sides give the occurrence an answer, and the upload asks for "keep server".
            (
                json!({"title": "Sauna"}),
                json!({&of_sauna: "accepted"}),
                json!({answer: "accepted"}),
            ),
            // The other client takes the answer for the occurrence back, or removes the guest.
            (
                json!({"title": "Sauna", answer: "declined"}),
                json!({&of_sauna: null}),
                json!({}),
            ),
            (
                json!({"title": "Sauna"}),
                json!({"participants/ann": null}),
                json!({}),
            ),
        ] {
            let context = format!("{own}, {patch}, refreshed: {refreshed}");
            let mut event = series();
            event["participants"] = json!({"ann": {
                "@type": "Participant",
                "calendarAddress": "mailto:ann@example.com",
                "roles": {"attendee": true},
                "participationStatus": "needs-action",
            }});
            event["recurrenceOverrides"] = json!({SAUNA: own});
            let calendars = Calendars::with_event(event);
            let from = &calendars.from;
            let texts = texts_of(from);
            let of_series = texts.iter().find(|text| text.contains("RRULE")).unwrap();
            let shown = texts.iter().find(|text| text.contains("SUMMARY:Sauna"));
            let shown = shown.cloned().unwrap_or_else(|| {
                let own = "RECURRENCE-ID:20261229T100000Z\r\nSUMMARY:Team\r\n\
                           DTSTART:20261229T100000Z\r\nDTEND:20261229T110000Z";
                occurrence_of_series(of_series, own)
            });
            let shown = shown.replace("\r\n ", "");
            let mine = ["NEEDS-ACTION", "DECLINED"]
                .iter()
                .fold(shown.clone(), |text, was| {
                    text.replace(&format!("PARTSTAT={was}"), "PARTSTAT=TENTATIVE")
                });
            assert_ne!(shown, mine, "{context}");
            if refreshed {
                calendars.change_on_the_server(patch.clone());
                from.upload_and_refresh();
            }
            calendars.set_online(false);
            from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            if !refreshed {
                calendars.change_on_the_server(patch);
            }
            calendars.go_online(true);

            let own = &mut calendars.events()[0]["recurrenceOverrides"][SAUNA];
            own.as_object_mut().unwrap().remove("title");
            assert_eq!(*own, expected, "{context}");
        }
    }
}

/// An occurrence with an answer of its own for one guest, in an editor from before a refresh.
#[test]
fn an_answer_for_one_occurrence_stays_if_a_different_guest_has_an_own_answer() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let answer = |guest: &str| format!("participants/{guest}/participationStatus");
    let of_sauna = |guest: &str| {
        let answer = answer(guest).replace('/', "~1");
        format!("recurrenceOverrides/{SAUNA}/{answer}")
    };
    for (path, expected) in [
        (answer("bob"), "tentative"),
        // Another client gave the occurrence itself an answer, and the upload asks for
        // "keep server".
        (of_sauna("bob"), "accepted"),
    ] {
        let mut event = series();
        let guests = ["ann", "bob"].map(|name| {
            let guest = json!({
                "@type": "Participant",
                "calendarAddress": format!("mailto:{name}@example.com"),
                "roles": {"attendee": true},
                "participationStatus": "needs-action",
            });
            (name.to_owned(), guest)
        });
        event["participants"] = Value::Object(guests.into_iter().collect());
        event["recurrenceOverrides"] =
            json!({SAUNA: {"title": "Sauna", answer("ann"): "declined"}});
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let texts = texts_of(from);
        let shown = texts.iter().find(|text| text.contains("SUMMARY:Sauna"));
        let mine = shown.unwrap().replace("\r\n ", "");
        let mine = mine.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=TENTATIVE");
        calendars.change_on_the_server(json!({path.as_str(): "accepted"}));
        from.upload_and_refresh();
        calendars.set_online(false);
        from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.go_online(true);

        let event = &calendars.events()[0];
        let own = &event["recurrenceOverrides"][SAUNA];
        let status = |guest: &str| match &own[answer(guest)] {
            Value::Null => &event["participants"][guest]["participationStatus"],
            own => own,
        };
        assert_eq!(status("ann"), "declined", "{path}");
        assert_eq!(status("bob"), expected, "{path}");
    }
}

/// Another client removes a guest from the series, but not the answer of that guest for one
/// occurrence.
#[test]
fn an_answer_for_one_occurrence_stays_if_a_different_guest_leaves_the_series() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let answer = |guest: &str| format!("participants/{guest}/participationStatus");
    for refreshed in [false, true] {
        let mut event = series();
        let guests = ["ann", "bob"].map(|name| {
            let guest = json!({
                "@type": "Participant",
                "calendarAddress": format!("mailto:{name}@example.com"),
                "roles": {"attendee": true},
                "participationStatus": "needs-action",
            });
            (name.to_owned(), guest)
        });
        event["participants"] = Value::Object(guests.into_iter().collect());
        event["recurrenceOverrides"] = json!({SAUNA: {
            "title": "Sauna", answer("ann"): "accepted", answer("bob"): "declined",
        }});
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let sauna = || {
            let mut texts = texts_of(from).into_iter();
            let text = texts.find(|text| text.contains("SUMMARY:Sauna"));
            text.unwrap().replace("\r\n ", "")
        };
        let mut shown = sauna();
        if refreshed {
            calendars.change_on_the_server(json!({"participants/ann": null}));
            from.upload_and_refresh();
            shown = sauna();
            assert!(!shown.contains("ann@example.com"), "{shown}");
        }
        assert!(shown.contains("PARTSTAT=DECLINED"), "{shown}");
        let mine = shown.replace("PARTSTAT=DECLINED", "PARTSTAT=TENTATIVE");
        calendars.set_online(false);
        from.save(&mine, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        if !refreshed {
            calendars.change_on_the_server(json!({"participants/ann": null}));
        }
        calendars.go_online(true);

        let event = &calendars.events()[0];
        assert_eq!(event["participants"]["ann"], Value::Null);
        assert_eq!(
            event["recurrenceOverrides"][SAUNA],
            json!({"title": "Sauna", answer("bob"): "tentative"}),
            "refreshed: {refreshed}"
        );
    }
}

/// Another client leaves a path in the override of one occurrence that names no place, alarm,
/// file or guest of the series.
#[test]
fn an_edit_of_one_occurrence_is_saved_beside_a_path_with_no_parent() {
    const SAUNA: &str = "2026-12-29T10:00:00";
    let place = json!({"@type": "Location", "name": "Pub"});
    let wrong = [
        ("locations/9/name", json!("Pub")),
        ("alerts/9/action", json!("display")),
        ("links/9/title", json!("x.txt")),
        ("example.com:map/9/x", json!("1")),
        ("title/x", json!("1")),
        // The series has no place, so this one becomes the first of the occurrence.
        ("locations/9", place.clone()),
    ];
    for (path, value) in wrong {
        for online in [true, false] {
            let calendars = Calendars::with_event(series());
            let from = &calendars.from;
            let server = &from.server;
            let blob = server.with_account_mut(server.account_id(), |account| {
                account.add_blob("text/plain", b"three".to_vec())
            });
            let file = json!({
                "@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
                "title": "series.txt", "contentType": "text/plain", "size": 5,
            });
            calendars.change_on_the_server(json!({
                "links": {"f": file},
                "recurrenceOverrides": {SAUNA: {"title": "Sauna", path: value.clone()}},
            }));
            from.upload_and_refresh();
            let mut texts = texts_of(from).into_iter();
            let shown = texts.find(|text| text.contains("SUMMARY:Sauna")).unwrap();
            let new = "DESCRIPTION:Towel\r\n\
                       ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=new.txt:b25l\r\nEND:VEVENT";
            calendars.set_online(online);
            from.save(
                &shown.replacen("END:VEVENT", new, 1),
                Some(E_CAL_OBJ_MOD_THIS),
            )
            .unwrap();
            calendars.go_online(true);

            let event = &calendars.events()[0];
            let mut own = event["recurrenceOverrides"][SAUNA].clone();
            let fields = own.as_object_mut().unwrap();
            let links: Vec<String> = fields
                .keys()
                .filter(|name| name.starts_with("links"))
                .cloned()
                .collect();
            assert_eq!(links.len(), 1, "{path}, online: {online}: {fields:?}");
            assert_eq!(fields.remove(&links[0]).unwrap()["title"], "new.txt");
            let mut expected = json!({"title": "Sauna", "description": "Towel"});
            if path == "locations/9" {
                expected["locations"] = json!({"9": place});
            }
            assert_eq!(own, expected, "{path}, online: {online}");
            assert_eq!(event["links"], json!({"f": file}));
        }
    }
}

/// The text of an editor that changes the occurrence with `title` and all later ones.
fn from_occurrence(calendar: &Fixture, title: &str) -> String {
    let rule = "RRULE:FREQ=DAILY;COUNT=6\r\nSUMMARY:Chess";
    retitled(calendar, title, "Chess").replace("SUMMARY:Chess", rule)
}

/// The start, the title and the titles of the changed occurrences of each series.
fn shown_series(calendars: &Calendars) -> Vec<(String, String, Vec<String>)> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let events = calendars.events().into_iter().map(|event| {
        let overrides = event["recurrenceOverrides"].as_object();
        let titles = overrides
            .into_iter()
            .flatten()
            .map(|(_, one)| &one["title"]);
        let titles = titles.filter(|title| !title.is_null()).map(text).collect();
        (text(&event["start"]), text(&event["title"]), titles)
    });
    let mut events: Vec<_> = events.collect();
    events.sort();
    events
}

/// The old series ends before the split, so its later changed occurrences must go too.
#[test]
fn a_split_series_shows_each_day_one_time() {
    let one = |start: &str, title: &str, titles: &[&str]| {
        let titles = titles.iter().map(|title| (*title).to_owned()).collect();
        (format!("{start}T10:00:00"), title.to_owned(), titles)
    };
    let split = [
        (
            "Sauna",
            [
                one("2026-12-28", "Team", &[]),
                one("2026-12-29", "Chess", &[]),
            ],
        ),
        (
            "Run",
            [
                one("2026-12-28", "Team", &["Sauna"]),
                one("2026-12-31", "Chess", &[]),
            ],
        ),
    ];
    for (title, expected) in split {
        // The last case is a series that the server does not have yet.
        for (online, is_new) in [(true, false), (false, false), (false, true)] {
            let calendars = Calendars::with_event(series());
            let from = &calendars.from;
            let context = format!("{title}, online: {online}, new: {is_new}");
            calendars.set_online(online);
            let calendar = if is_new {
                move_event(from, &calendars.to, ID).unwrap();
                &calendars.to
            } else {
                from
            };

            let edited = from_occurrence(calendar, title);
            calendar
                .save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            let rows = texts_of(calendar);
            calendars.go_online(true);

            assert_eq!(shown_series(&calendars), expected, "{context}");
            let changed = expected[0].2.len();
            assert_eq!(rows.len(), 2 + changed, "{context}: {rows:#?}");
            assert_eq!(texts_of(calendar).len(), 2 + changed, "{context}");
            assert_eq!(calendar.notices(), [""; 0], "{context}");
        }
    }
}

/// EDS does not split a series for a text with no rule, so nothing goes.
#[test]
fn a_series_that_stays_whole_keeps_its_changed_occurrences() {
    for online in [true, false] {
        let calendars = Calendars::with_event(series());
        let from = &calendars.from;
        let before = shown_series(&calendars);
        calendars.set_online(online);

        let edited = retitled(from, "Sauna", "Chess");
        from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
            .unwrap();
        calendars.go_online(true);

        assert_eq!(shown_series(&calendars), before, "online: {online}");
        assert_eq!(texts_of(from).len(), 3, "online: {online}");
    }
}

/// The server refuses the shorter series, so the calendar still shows its occurrences.
#[test]
fn a_refused_split_keeps_the_changed_occurrences() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let answer = json!({"accountId": "A1", "newState": "9",
        "notUpdated": {"CE1": {"type": "forbidden"}}});
    let update = r#""update":{"CE1""#.to_owned();
    *from.refusal.answered.lock().unwrap() = Some((update, answer));

    let edited = from_occurrence(from, "Sauna");
    let saved = from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE));

    assert!(saved.is_err());
    let titles = |title: &str| {
        let line = format!("SUMMARY:{title}\r");
        texts_of(from)
            .iter()
            .filter(|text| text.contains(&line))
            .count()
    };
    assert_eq!((titles("Sauna"), titles("Run")), (1, 1));
}

/// Another client makes the old series longer, and a later save keeps its new occurrence.
#[test]
fn a_series_can_get_later_occurrences_after_a_split() {
    let calendars = Calendars::with_event(series());
    let from = &calendars.from;
    let edited = from_occurrence(from, "Sauna");
    from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
        .unwrap();
    let patch = json!({
        "recurrenceRule/count": 6,
        "recurrenceOverrides": {"2026-12-31T10:00:00": {"title": "Swim"}},
    });
    let account = from.server.account_id();
    from.client
        .event_update(&account, &ID.into(), patch)
        .unwrap();
    from.upload_and_refresh();

    from.modify_all(&retitled(from, "Team", "Board")).unwrap();

    let series = &shown_series(&calendars)[0];
    assert_eq!(
        (series.1.as_str(), &series.2[..]),
        ("Board", &["Swim".to_owned()][..])
    );
}

/// Another client changes a later occurrence, and this calendar does not know it yet.
#[test]
fn a_split_or_shorter_series_loses_an_unseen_later_occurrence() {
    let later = "recurrenceOverrides/2027-01-01T10:00:00";
    let until = json!({"@type": "RecurrenceRule", "frequency": "daily",
        "until": "2027-01-02T10:00:00"});
    for (is_split, rule) in [
        (true, None),
        (true, Some(&until)),
        (false, None),
        (false, Some(&until)),
    ] {
        let mut event = series();
        if let Some(rule) = rule {
            event["recurrenceRule"] = rule.clone();
        }
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        calendars.change_on_the_server(json!({later: {"title": "Swim"}}));

        let mut expected = vec![(
            "2026-12-28T10:00:00".to_owned(),
            "Team".to_owned(),
            vec!["Sauna".to_owned()],
        )];
        if is_split {
            let edited = from_occurrence(from, "Run");
            from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            expected.push(("2026-12-31T10:00:00".to_owned(), "Chess".to_owned(), vec![]));
        } else {
            from.remove_scope(ID, Some("20261231T100000Z"), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        }
        calendars.go_online(true);

        assert_eq!(
            shown_series(&calendars),
            expected,
            "split: {is_split}, {rule:?}"
        );
        assert_eq!(texts_of(from).len(), 1 + expected.len());
        assert_eq!(from.notices(), [""; 0]);
    }
}

/// Another client adds a day that the rule does not give, and this calendar does not know it yet.
#[test]
fn a_split_or_shorter_series_keeps_an_unseen_additional_occurrence() {
    let until = json!({"@type": "RecurrenceRule", "frequency": "daily",
        "until": "2027-01-02T10:00:00"});
    let ids = ["2027-01-01T15:00:00", "2027-01-20T10:00:00"];
    for (id, is_split, has_count) in [
        (ids[0], true, true),
        (ids[0], false, false),
        (ids[1], true, false),
        (ids[1], false, true),
    ] {
        let mut event = series();
        if !has_count {
            event["recurrenceRule"] = until.clone();
        }
        let calendars = Calendars::with_event(event);
        let from = &calendars.from;
        let added = format!("recurrenceOverrides/{id}");
        calendars.change_on_the_server(json!({added: {"title": "Swim"}}));

        if is_split {
            let edited = from_occurrence(from, "Run");
            from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
        } else {
            from.remove_scope(ID, Some("20261231T100000Z"), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        }
        calendars.go_online(true);

        let context = format!("{id}, split: {is_split}, count: {has_count}");
        let shown = shown_series(&calendars);
        assert_eq!(shown[0].2, ["Sauna", "Swim"], "{context}");
        assert_eq!(shown.len(), 1 + usize::from(is_split), "{context}");
        assert_eq!(from.notices(), [""; 0], "{context}");
    }
}

/// The text of an editor that gives the occurrence at `id` in UTC, as Evolution does.
///
/// `start` is its local start in the time zone of the series.
fn from_time(calendar: &Fixture, id: &str, start: &str) -> String {
    let texts = texts_of(calendar);
    let series = texts.iter().find(|text| text.contains("\nRRULE")).unwrap();
    let series = series.replace("\r\n ", "");
    let line = |name: &str| {
        let mut lines = series.split_inclusive("\r\n");
        lines.find(|line| line.starts_with(name)).unwrap()
    };
    let zone = line("DTSTART").rsplit_once(':').unwrap().0;
    let zone = zone.trim_start_matches("DTSTART");
    let rule = line("RRULE");
    let own = format!(
        "{rule}RECURRENCE-ID:{id}\r\nSUMMARY:Chess\r\nDTSTART{zone}:{start}\r\nDURATION:PT1H"
    );
    occurrence_of_series(&series, &own)
}

/// No rule gives this date, so the new series does not have it.
#[test]
fn a_split_series_keeps_an_additional_occurrence() {
    for zone in ["Etc/UTC", "Europe/Berlin"] {
        for online in [true, false] {
            let mut more = series();
            more["timeZone"] = json!(zone);
            more["recurrenceOverrides"]["2027-01-20T10:00:00"] = json!({"title": "Extra"});
            let calendars = Calendars::with_event(more);
            let from = &calendars.from;
            calendars.set_online(online);

            let edited = from_occurrence(from, "Sauna");
            from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            let rows = texts_of(from).len();
            calendars.go_online(true);

            let context = format!("{zone}, online: {online}");
            let titles: Vec<_> = shown_series(&calendars)
                .into_iter()
                .map(|one| one.2)
                .collect();
            assert_eq!(titles, [vec!["Extra".to_owned()], vec![]], "{context}");
            assert_eq!((rows, texts_of(from).len()), (3, 3), "{context}");
        }
    }
}

/// EDS starts the new series at the time that the editor gives, which is in UTC.
#[test]
fn the_new_part_of_a_split_series_keeps_its_time_zone() {
    let ends = [json!({"count": 6}), json!({"until": "2027-01-02T10:00:00"})];
    let zones = [
        ("Europe/Berlin", "20261230T090000Z"),
        ("America/New_York", "20261230T150000Z"),
        ("Asia/Tokyo", "20261230T010000Z"),
    ];
    for (zone, id) in zones {
        for (end, online) in [(&ends[0], true), (&ends[0], false), (&ends[1], false)] {
            let mut rule = json!({"@type": "RecurrenceRule", "frequency": "daily"});
            let members = rule.as_object_mut().unwrap();
            members.extend(end.as_object().unwrap().clone());
            let calendars = Calendars::with_event(json!({
                "timeZone": zone, "recurrenceRule": rule,
                "recurrenceOverrides": {"2027-01-01T10:00:00": {"title": "Run"}},
            }));
            let from = &calendars.from;
            calendars.set_online(online);

            from.save(
                &from_time(from, id, "20261230T100000"),
                Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE),
            )
            .unwrap();
            calendars.go_online(true);

            let context = format!("{zone}, {end}, online: {online}");
            let mut events = calendars.events();
            events.sort_by_key(|event| event["start"].to_string());
            let [old, new] = &events[..] else {
                panic!("{context}: {events:#?}")
            };
            assert_eq!(new["start"], "2026-12-30T10:00:00", "{context}");
            assert_eq!(new["timeZone"], zone, "{context}");
            assert_eq!(old["recurrenceOverrides"], Value::Null, "{context}");
            let new_rule = &new["recurrenceRule"];
            if end["count"].is_null() {
                assert_eq!(new_rule["until"], end["until"], "{context}");
                let until = old["recurrenceRule"]["until"].as_str().unwrap();
                assert!(
                    ("2026-12-29T10".."2026-12-30T10").contains(&until),
                    "{until}"
                );
            } else {
                let counts = (&old["recurrenceRule"]["count"], &new_rule["count"]);
                assert_eq!(counts, (&json!(2), &json!(4)), "{context}");
            }
        }
    }
}

/// EDS must not find an occurrence at the time that the editor gives. It would then lose the
/// time zone and the new start.
#[test]
fn a_split_series_keeps_the_start_in_the_editor() {
    let own = "2026-12-30T10:00:00";
    for (zone, id, start) in [
        // libical cannot convert a time to this zone.
        ("Etc/GMT-5", "20261230T050000Z", own),
        ("Etc/GMT+5", "20261230T150000Z", own),
        // The new start in UTC has the same digits as the old one in Berlin.
        (
            "Europe/Berlin",
            ";TZID=Europe/Berlin:20261230T100000",
            "2026-12-30T11:00:00",
        ),
        // EDS does not know this old name if the system has it only in an additional package.
        ("Asia/Calcutta", ";TZID=Asia/Calcutta:20261230T100000", own),
        ("America/New_York", "20261230T150000Z", own),
        // The series does not have this time, as after a change of another client.
        ("America/New_York", "20261230T130000Z", own),
        // The new rule also gives an occurrence at the old time.
        ("Etc/UTC", "20261230T100000Z", "2026-12-29T10:00:00"),
    ] {
        for online in [true, false] {
            let calendars = Calendars::with_event(json!({
                "timeZone": zone,
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
                "recurrenceOverrides": {own: {"title": "Sauna"}},
            }));
            let from = &calendars.from;
            calendars.set_online(online);

            let mark = if zone == "Etc/UTC" { "Z" } else { "" };
            let start_text = start.replace(['-', ':'], "") + mark;
            let edited = from_time(from, id, &start_text);
            let edited = edited.replace("RECURRENCE-ID:;", "RECURRENCE-ID;");
            from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
                .unwrap();
            calendars.go_online(true);

            let context = format!("{zone}, online: {online}");
            let events = calendars.events();
            let find = |title| events.iter().find(|event| event["title"] == title).unwrap();
            let (old, new) = (find("Team"), find("Chess"));
            assert_eq!(
                (&new["start"], &new["timeZone"]),
                (&json!(start), &json!(zone)),
                "{context}"
            );
            assert_eq!(old["recurrenceOverrides"], Value::Null, "{context}");
            let counts = [old, new].map(|event| event["recurrenceRule"]["count"].as_u64());
            assert_eq!(counts, [Some(2), Some(4)], "{context}");
        }
    }
}

/// EDS alone reads this third occurrence as the first one, and changes the whole series.
#[test]
fn a_later_occurrence_of_an_hourly_series_is_not_the_first_one() {
    let calendars = Calendars::with_event(json!({
        "timeZone": "Europe/Berlin",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "hourly", "count": 8},
    }));
    let from = &calendars.from;

    from.save(
        &from_time(from, "20261228T110000Z", "20261228T120000"),
        Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE),
    )
    .unwrap();

    let mut events = calendars.events();
    events.sort_by_key(|event| event["start"].to_string());
    let shown = events.iter().map(|event| {
        let count = event["recurrenceRule"]["count"].as_u64().unwrap();
        (event["start"].as_str().unwrap(), count)
    });
    let shown: Vec<_> = shown.collect();
    assert_eq!(
        shown,
        [("2026-12-28T10:00:00", 2), ("2026-12-28T12:00:00", 6)]
    );
}

/// Ubuntu has the file of this zone name only in an additional package.
#[test]
fn a_new_end_is_saved_for_an_old_zone_name() {
    let until = |event: &Value| event["recurrenceRule"]["until"].clone();
    for id in ["20261230T043000Z", ";TZID=Asia/Calcutta:20261230T100000"] {
        let calendars = Calendars::with_event(json!({
            "timeZone": "Asia/Calcutta",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
        }));
        let from = &calendars.from;

        let edited = texts_of(from).remove(0);
        let edited = edited.replace("FREQ=DAILY", "FREQ=DAILY;UNTIL=20270110T043000Z");
        from.modify_all(&edited).unwrap();
        let events = calendars.events();
        assert_eq!(until(&events[0]), "2027-01-10T10:00:00");

        let edited = from_time(from, id, "20261230T100000");
        let edited = edited.replace("RECURRENCE-ID:;", "RECURRENCE-ID;");
        from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
            .unwrap();
        let events = calendars.events();
        let find = |title| events.iter().find(|event| event["title"] == title).unwrap();
        // The old series gets the time zone of EDS, so EDS must know this zone.
        assert_eq!(until(find("Team")), "2026-12-30T09:59:58", "{id}");
        assert_eq!(until(find("Chess")), "2027-01-10T10:00:00", "{id}");
        assert_eq!(find("Chess")["timeZone"], "Asia/Calcutta", "{id}");
    }
}

#[test]
fn a_whole_day_series_ends_on_the_day_before_the_split() {
    let calendars = Calendars::with_event(json!({
        "start": "2026-12-28T00:00:00",
        "duration": "P1D",
        "timeZone": null,
        "showWithoutTime": true,
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily"},
    }));
    let from = &calendars.from;

    let edited = from_time(from, ";VALUE=DATE:20261230", "20261230");
    let edited = edited.replace("RECURRENCE-ID:;", "RECURRENCE-ID;");
    let edited = edited.replace("PT1H", "P1D");
    from.save(&edited, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
        .unwrap();

    let events = calendars.events();
    let find = |title| events.iter().find(|event| event["title"] == title).unwrap();
    let until = &find("Team")["recurrenceRule"]["until"];
    assert_eq!(until, "2026-12-29T00:00:00");
    let new = find("Chess");
    assert_eq!(new["start"], "2026-12-30T00:00:00");
    assert_eq!(new["showWithoutTime"], true);
}

/// In this rule, a different occurrence has the local time of the edited one as its UTC time.
#[test]
fn an_hourly_series_has_the_right_times_after_a_split() {
    let calendars = Calendars::with_event(json!({
        "timeZone": "Europe/Berlin",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "hourly", "count": 8},
        "recurrenceOverrides": {
            "2026-12-28T12:00:00": {"title": "Sauna"},
            "2026-12-28T15:00:00": {"title": "Run"},
        },
    }));
    let from = &calendars.from;

    from.save(
        &from_time(from, "20261228T120000Z", "20261228T130000"),
        Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE),
    )
    .unwrap();

    let events = calendars.events();
    let new = events.iter().find(|event| event["title"] == "Chess");
    let new = new.unwrap();
    let start = (new["start"].as_str().unwrap(), new["timeZone"].as_str());
    assert_eq!(start, ("2026-12-28T13:00:00", Some("Europe/Berlin")));
    let old = events.iter().find(|event| event["title"] == "Team");
    let kept = json!({"2026-12-28T12:00:00": {"title": "Sauna"}});
    assert_eq!(old.unwrap()["recurrenceOverrides"], kept);
}

/// EDS reads the time of the deleted occurrence in a wrong zone.
#[test]
fn a_deletion_of_later_occurrences_ends_the_series_in_its_time_zone() {
    let ends = [
        json!({}),
        json!({"count": 6}),
        json!({"until": "2027-01-02T10:00:00"}),
    ];
    let zones = [
        ("Europe/Berlin", "T090000Z"),
        ("America/New_York", "T150000Z"),
        ("Asia/Tokyo", "T010000Z"),
    ];
    let title = json!({"title": "Run"});
    for (zone, time) in zones {
        // The second one is a changed occurrence.
        for (day, end) in [
            (30, &ends[0]),
            (31, &ends[1]),
            (30, &ends[2]),
            (31, &ends[2]),
        ] {
            for (online, time) in [(true, time), (false, time), (false, "T100000")] {
                let mut rule = json!({"@type": "RecurrenceRule", "frequency": "daily"});
                let members = rule.as_object_mut().unwrap();
                members.extend(end.as_object().unwrap().clone());
                let calendars = Calendars::with_event(json!({
                    "timeZone": zone, "recurrenceRule": rule,
                    "recurrenceOverrides": {
                        "2026-12-29T10:00:00": title, "2026-12-31T10:00:00": title,
                        "2027-01-01T10:00:00": title,
                    },
                }));
                let from = &calendars.from;
                calendars.set_online(online);

                let id = format!("202612{day}{time}");
                from.remove_scope(ID, Some(&id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
                let context = format!("{zone}, {id}, {end}, online: {online}");
                assert_eq!(texts_of(from).len(), 2, "{context}");
                if online {
                    let state = from.offline_state(&jmap_proto::Id::from(ID));
                    assert_eq!(state, E_OFFLINE_STATE_SYNCED, "{context}");
                }
                if online && end["count"].is_null() {
                    let rule = &calendars.events()[0]["recurrenceRule"];
                    assert!(
                        rule["until"].as_str().unwrap().ends_with("T09:59:59"),
                        "{context}"
                    );
                }
                calendars.go_online(true);

                let event = &calendars.events()[0];
                let left = event["recurrenceOverrides"].as_object().unwrap();
                assert_eq!(
                    left.keys().collect::<Vec<_>>(),
                    ["2026-12-29T10:00:00"],
                    "{context}"
                );
                let rule = &event["recurrenceRule"];
                if end["count"].is_null() {
                    let last = format!("2026-12-{day}T09:59:59");
                    assert_eq!(rule["until"], json!(last), "{context}");
                } else {
                    assert_eq!(rule["count"], 3, "{context}");
                }
                assert_eq!(texts_of(from).len(), 2, "{context}");
                assert_eq!(from.notices(), [""; 0], "{context}");
            }
        }
    }
}

/// EDS compares the local time of a changed occurrence with UTC.
#[test]
fn a_deletion_of_later_occurrences_keeps_a_change_a_few_hours_earlier() {
    for (zone, id) in [
        ("Europe/Berlin", "20261228T110000Z"),
        ("Europe/Berlin", "20261228T120000"),
        ("Pacific/Kiritimati", "20261227T220000Z"),
        ("America/New_York", "20261228T170000Z"),
    ] {
        for (count, online) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut rule = json!({"@type": "RecurrenceRule", "frequency": "hourly"});
            if count {
                rule["count"] = json!(6);
            } else {
                // EDS from 3.57.3 on lists 100 years of a rule with no end for each deletion.
                rule["until"] = json!("2027-01-28T10:00:00");
            }
            let calendars = Calendars::with_event(json!({
                "timeZone": zone, "recurrenceRule": rule,
                "recurrenceOverrides": {
                    "2026-12-28T11:00:00": {"title": "Sauna"},
                    "2026-12-28T12:00:00": {"title": "Run"},
                },
            }));
            let from = &calendars.from;
            calendars.set_online(online);

            from.remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            let context = format!("{zone}, {id}, count: {count}, online: {online}");
            let titles = |texts: Vec<String>| {
                let is = |title: &str| texts.iter().any(|text| text.contains(title));
                (texts.len(), is("SUMMARY:Sauna"))
            };
            assert_eq!(titles(texts_of(from)), (2, true), "{context}");
            calendars.go_online(true);

            let event = &calendars.events()[0];
            let left = json!({"2026-12-28T11:00:00": {"title": "Sauna"}});
            assert_eq!(event["recurrenceOverrides"], left, "{context}");
            let rule = &event["recurrenceRule"];
            if count {
                assert_eq!(rule["count"], 2, "{context}");
            } else {
                assert_eq!(rule["until"], "2026-12-28T11:59:59", "{context}");
            }
            assert_eq!(titles(texts_of(from)), (2, true), "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

/// EDS does not keep the row of a new offline change that it drops.
#[test]
fn a_deletion_of_later_occurrences_keeps_an_offline_change_a_few_hours_earlier() {
    let calendars = Calendars::with_event(json!({
        "timeZone": "Europe/Berlin",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "hourly", "count": 6},
    }));
    let from = &calendars.from;
    calendars.set_online(false);
    // An imported event also has this form.
    let id = ";TZID=Europe/Berlin:20261228T110000";
    let text = from_time(from, id, "20261228T110000").replace("RECURRENCE-ID:;", "RECURRENCE-ID;");
    from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
    assert_eq!(texts_of(from).len(), 2);

    from.remove_scope(ID, Some("20261228T110000Z"), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    assert_eq!(texts_of(from).len(), 2);
    calendars.go_online(true);

    let event = &calendars.events()[0];
    let left = json!({"2026-12-28T11:00:00": {"title": "Chess"}});
    assert_eq!(event["recurrenceOverrides"], left);
    assert_eq!(event["recurrenceRule"]["count"], 2);
    assert_eq!(texts_of(from).len(), 2);
}

/// With the row that EDS drops, it deletes its local file, which no server has yet.
#[test]
fn a_deletion_of_later_occurrences_keeps_the_new_offline_files_of_earlier_ones() {
    let calendars = Calendars::with_event(json!({
        "timeZone": "Europe/Berlin",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "hourly", "count": 6},
    }));
    let from = &calendars.from;
    calendars.set_online(false);
    for hour in [11, 12, 13] {
        let time = format!("20261228T{hour}0000");
        let id = format!(";TZID=Europe/Berlin:{time}");
        let text = from_time(from, &id, &time).replace("RECURRENCE-ID:;", "RECURRENCE-ID;");
        let text = text.replace("Chess", &format!("Chess {hour}"));
        let text = with_file_of_the_editor(from, &text, &format!("at {hour}"));
        from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        assert_eq!(
            contents_in(from, &format!("Chess {hour}")),
            [format!("at {hour}")]
        );
    }

    // EDS drops the row at 12:00 only, and the row at 11:00 keeps its file.
    let check = || {
        assert_eq!(contents_in(from, "Chess 11"), ["at 11"]);
        assert_eq!(contents_in(from, "Chess 12"), ["at 12"]);
    };
    from.remove_scope(ID, Some("20261228T120000Z"), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
    assert_eq!(texts_of(from).len(), 3);
    check();
    // The file of the deleted occurrence goes.
    let files = || {
        let names = std::fs::read_dir(local_folder(from)).unwrap();
        let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name.contains("one.txt")).count()
    };
    assert_eq!(files(), 2);
    calendars.go_online(true);

    check();
    assert_eq!(files(), 2);
    assert_eq!(from.notices(), [""; 0]);
}

#[test]
fn a_deletion_of_later_occurrences_keeps_an_earlier_deletion_of_another_client() {
    for (zone, id) in [
        ("Europe/Berlin", "20261230T090000Z"),
        ("America/New_York", "20261230T150000Z"),
    ] {
        let calendars = Calendars::with_event(json!({
            "timeZone": zone,
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
            "recurrenceOverrides": {
                "2026-12-29T10:00:00": {"title": "Sauna"}, "2026-12-31T10:00:00": {"title": "Run"},
            },
        }));
        let gone = json!({"excluded": true});
        let path = "recurrenceOverrides/2026-12-29T10:00:00";
        calendars.change_on_the_server(json!({ path: gone }));

        let from = &calendars.from;
        from.remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
        assert_eq!(texts_of(from).len(), 1, "{zone}");
        calendars.go_online(true);

        let left = json!({"2026-12-29T10:00:00": gone});
        assert_eq!(calendars.events()[0]["recurrenceOverrides"], left, "{zone}");
        assert_eq!(texts_of(from).len(), 1, "{zone}");
    }
}

/// EDS shows `Etc/GMT-5` as UTC, but libical reads the start of the series in the correct zone.
#[test]
fn a_deletion_of_later_occurrences_ends_the_series_in_a_zone_that_eds_does_not_know() {
    let ends = [
        json!({}),
        json!({"count": 8}),
        json!({"until": "2026-12-28T17:00:00"}),
    ];
    for frequency in ["hourly", "daily"] {
        for (end, online) in ends.iter().flat_map(|end| [(end, true), (end, false)]) {
            for mark in ["Z", ""] {
                let step = |n: u32| match frequency {
                    "hourly" => format!("2026-12-28T{}:00:00", 10 + n),
                    _ => format!("2026-12-{}T10:00:00", 28 + n),
                };
                let mut rule = json!({"@type": "RecurrenceRule", "frequency": frequency});
                let members = rule.as_object_mut().unwrap();
                members.extend(end.as_object().unwrap().clone());
                if frequency == "daily" && !end["until"].is_null() {
                    rule["until"] = json!("2027-01-05T10:00:00");
                }
                let calendars = Calendars::with_event(json!({
                    "timeZone": "Etc/GMT-5", "recurrenceRule": rule,
                    "recurrenceOverrides": {
                        step(1): {"title": "Sauna"}, step(2): {"title": "Run"},
                    },
                }));
                let from = &calendars.from;
                calendars.set_online(online);

                let id = step(2).replace(['-', ':'], "") + mark;
                from.remove_scope(ID, Some(&id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
                calendars.go_online(true);

                let context = format!("{frequency}, {end}, {id}, online: {online}");
                let event = &calendars.events()[0];
                let left = json!({step(1): {"title": "Sauna"}});
                assert_eq!(event["recurrenceOverrides"], left, "{context}");
                let rule = &event["recurrenceRule"];
                if end["count"].is_null() {
                    let until = rule["until"].as_str().unwrap();
                    assert!(
                        (step(1)..step(2)).contains(&until.to_owned()),
                        "{context}: {until}"
                    );
                } else {
                    assert_eq!(rule["count"], 2, "{context}");
                }
                assert_eq!(texts_of(from).len(), 2, "{context}");
            }
        }
    }
}

/// The rows of the deleted series wait for the upload.
#[test]
fn a_deletion_from_the_first_occurrence_on_deletes_the_series() {
    let until = json!({"@type": "RecurrenceRule", "frequency": "daily",
        "until": "2027-01-02T10:00:00"});
    for (zone, id, first_is_gone) in [
        ("Etc/UTC", "20261228T100000Z", false),
        ("Asia/Tokyo", "20261228T010000Z", false),
        // The user deleted the first occurrence before.
        ("America/New_York", "20261229T150000Z", true),
    ] {
        for (online, has_count) in [(true, true), (false, true), (true, false), (false, false)] {
            let mut more = series();
            more["timeZone"] = json!(zone);
            if !has_count {
                more["recurrenceRule"] = until.clone();
            }
            if first_is_gone {
                more["recurrenceOverrides"]["2026-12-28T10:00:00"] = json!({"excluded": true});
            }
            let calendars = Calendars::with_event(more);
            let from = &calendars.from;
            calendars.set_online(online);

            from.remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            calendars.go_online(true);

            let context = format!("{zone}, online: {online}, count: {has_count}");
            assert_eq!(calendars.events(), [json!(null); 0], "{context}");
            assert_eq!(calendars.rows(), [0, 0], "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

/// The start of a series is an occurrence also if its rule ends before it.
#[test]
fn a_deletion_from_the_first_occurrence_on_keeps_an_earlier_additional_one() {
    let extra = "2026-12-20T10:00:00";
    let count = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    let until = json!({"@type": "RecurrenceRule", "frequency": "daily",
        "until": "2027-01-02T10:00:00"});
    for (zone, id) in [
        ("Etc/UTC", "20261228T100000Z"),
        ("America/New_York", "20261228T150000Z"),
        // EDS shows this zone as UTC.
        ("Etc/GMT-5", "20261228T100000Z"),
    ] {
        for (rule, title, online) in [
            (&count, json!({}), true),
            (&until, json!({}), true),
            (&count, json!({"title": "Extra"}), true),
            (&until, json!({"title": "Extra"}), true),
            (&count, json!({}), false),
            (&until, json!({}), false),
        ] {
            let mut more = series();
            more["timeZone"] = json!(zone);
            more["recurrenceRule"] = rule.clone();
            more["recurrenceOverrides"][extra] = title.clone();
            let calendars = Calendars::with_event(more);
            let from = &calendars.from;
            calendars.set_online(online);

            from.remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            // Without its zone, the calendar would still show the start until the upload.
            let date = match zone {
                "Etc/UTC" => "EXDATE:20261228T100000Z".to_owned(),
                _ => format!("EXDATE;TZID={zone}:20261228T100000"),
            };
            let has_date = |text: &String| text.replace("\r\n ", "").contains(&date);
            assert!(
                texts_of(from).iter().any(has_date),
                "{zone}, online: {online}"
            );
            calendars.go_online(true);

            let context = format!("{zone}, {rule}, {title}, online: {online}");
            let event = &calendars.events()[0];
            let left = json!({extra: title, "2026-12-28T10:00:00": {"excluded": true}});
            assert_eq!(event["recurrenceOverrides"], left, "{context}");
            let until = &event["recurrenceRule"]["until"];
            assert_eq!(until, "2026-12-28T09:59:59", "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

#[test]
fn a_deletion_from_the_first_day_on_keeps_an_earlier_additional_day() {
    let calendars = Calendars::with_event(json!({
        "timeZone": null, "showWithoutTime": true, "start": "2026-12-28T00:00:00",
        "duration": "P1D",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        "recurrenceOverrides": {"2026-12-20T00:00:00": {}},
    }));

    let scope = E_CAL_OBJ_MOD_THIS_AND_FUTURE;
    calendars.from.remove_scope(ID, Some("20261228"), scope);

    let event = &calendars.events()[0];
    let left = json!({"2026-12-20T00:00:00": {}, "2026-12-28T00:00:00": {"excluded": true}});
    assert_eq!(event["recurrenceOverrides"], left);
    assert_eq!(event["recurrenceRule"]["until"], "2026-12-27T00:00:00");
}

/// The user deletes the start, and then all later occurrences.
#[test]
fn a_deletion_after_that_of_the_start_keeps_an_earlier_additional_occurrence() {
    let (extra, start) = ("2026-12-20T10:00:00", "2026-12-28T10:00:00");
    let day = |time: &str| format!("{}T00:00:00", &time[..10]);
    for (zone, id) in [
        (Some("Etc/UTC"), "20261229T100000Z"),
        (Some("America/New_York"), "20261229T150000Z"),
        (None, "20261229"),
    ] {
        let whole_day = zone.is_none();
        let (extra, start) = match whole_day {
            true => (day(extra), day(start)),
            false => (extra.to_owned(), start.to_owned()),
        };
        for online in [true, false] {
            let calendars = Calendars::with_event(json!({
                "timeZone": zone, "start": start, "showWithoutTime": whole_day,
                "duration": if whole_day { "P1D" } else { "PT1H" },
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
                "recurrenceOverrides": {&extra: {}, &start: {"excluded": true}},
            }));
            calendars.set_online(online);

            let scope = E_CAL_OBJ_MOD_THIS_AND_FUTURE;
            calendars.from.remove_scope(ID, Some(id), scope);
            calendars.go_online(true);

            let context = format!("{zone:?}, online: {online}");
            let events = calendars.events();
            assert_eq!(events.len(), 1, "{context}");
            let left = json!({&extra: {}, &start: {"excluded": true}});
            assert_eq!(events[0]["recurrenceOverrides"], left, "{context}");
            assert_eq!(events[0]["recurrenceRule"]["count"], 1, "{context}");
        }
    }
}

/// The server refuses the shorter series, so the calendar still shows its occurrences.
#[test]
fn a_refused_deletion_of_later_occurrences_changes_no_row() {
    for (zone, id) in [
        ("Etc/UTC", "20261229T100000Z"),
        ("Europe/Berlin", "20261229T090000Z"),
        ("America/New_York", "20261229T150000Z"),
    ] {
        let mut more = series();
        more["timeZone"] = json!(zone);
        let calendars = Calendars::with_event(more);
        let from = &calendars.from;
        let before = texts_of(from);
        let answer = json!({"accountId": "A1", "newState": "9",
            "notUpdated": {"CE1": {"type": "forbidden"}}});
        let update = r#""update":{"CE1""#.to_owned();
        *from.refusal.answered.lock().unwrap() = Some((update, answer));

        let deleted = from.try_remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS_AND_FUTURE);

        assert!(deleted.is_err(), "{zone}");
        assert_eq!(texts_of(from), before, "{zone}");
    }
}

/// EDS shows `Etc/GMT-5` as UTC, so the client gives the local time as a time in UTC.
#[test]
fn the_deletion_of_one_occurrence_reaches_the_server_in_a_zone_that_eds_does_not_know() {
    let (changed, extra) = ("2026-12-30T10:00:00", "2026-12-29T07:00:00");
    let changed_extra = "2026-12-31T07:00:00";
    let overrides = json!({
        changed: {"title": "Sauna"}, extra: {}, changed_extra: {"title": "Extra"},
    });
    // A client names an occurrence with a change of its own by the time in its row.
    for (day, id) in [
        ("2026-12-28T10:00:00", "20261228T100000Z"),
        ("2026-12-29T10:00:00", "20261229T100000Z"),
        (extra, "20261229T070000Z"),
        ("2026-12-29T10:00:00", "20261229T100000"),
        (changed, "20261230T100000"),
        (changed_extra, "20261231T070000"),
        // The correct time in UTC, which no EDS client gives.
        ("2026-12-29T10:00:00", "20261229T050000Z"),
    ] {
        for online in [true, false] {
            let calendars = Calendars::with_event(json!({
                "timeZone": "Etc/GMT-5",
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
                "recurrenceOverrides": overrides,
            }));
            let from = &calendars.from;
            calendars.set_online(online);

            from.remove_one(ID, Some(id));

            let context = format!("{id}, online: {online}");
            let mut left = overrides.clone();
            left[day] = json!({"excluded": true});
            // Without its zone, the calendar would still show the occurrence until the upload.
            let texts = texts_of(from).concat().replace("\r\n ", "");
            let digits = day.replace(['-', ':'], "");
            let date = format!("EXDATE;TZID=Etc/GMT-5:{digits}\r\n");
            let is_shown = !texts.contains(&date) || texts.matches("EXDATE").count() != 1;
            assert_eq!(is_shown, id.contains("T05") && !online, "{context}");
            calendars.go_online(true);

            assert_eq!(
                calendars.events()[0]["recurrenceOverrides"],
                left,
                "{context}"
            );
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

#[test]
fn a_change_of_one_occurrence_keeps_its_day_in_a_zone_that_eds_does_not_know() {
    for online in [true, false] {
        let calendars = Calendars::with_event(json!({
            "timeZone": "Etc/GMT-5",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        }));
        let from = &calendars.from;
        calendars.set_online(online);

        let text = from_time(from, "20261229T100000Z", "20261229T110000");
        from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let id = "RECURRENCE-ID;TZID=Etc/GMT-5:20261229T100000";
        assert!(texts_of(from).concat().contains(id), "online: {online}");
        // The second change must find the row of the first one.
        let row = texts_of(from)
            .into_iter()
            .find(|text| text.contains("Chess"));
        let text = row.unwrap().replace("Chess", "Sauna");
        from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        calendars.go_online(true);

        let left =
            json!({"2026-12-29T10:00:00": {"title": "Sauna", "start": "2026-12-29T11:00:00"}});
        assert_eq!(
            calendars.events()[0]["recurrenceOverrides"],
            left,
            "online: {online}"
        );
        assert_eq!(texts_of(from).len(), 2, "online: {online}");
        assert_eq!(from.notices(), [""; 0], "online: {online}");
    }
}

/// The occurrence `id` as a client gets it.
fn get_occurrence(calendar: &Fixture, id: &str) -> Option<String> {
    let (uid, id) = (CString::new(ID).unwrap(), CString::new(id).unwrap());
    let (mut text, mut error) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: a live backend and valid out-parameters. The text is freed one time.
    unsafe {
        let none = ptr::null_mut();
        let (backend, id) = (calendar.backend.raw.cast(), id.as_ptr());
        let (cal, uid) = (ptr::null_mut(), uid.as_ptr());
        e_cal_backend_sync_get_object(backend, cal, none, uid, id, &mut text, &mut error);
        let found = read_string(text);
        g_free(text.cast());
        offline_upload::result(error).ok().and(found)
    }
}

/// After "Save", Evolution reads the occurrence by the time in UTC that its editor has.
/// If that fails, the editor shows the series, and the next save undoes the first one.
#[test]
fn an_open_editor_shows_the_occurrence_that_it_saved() {
    for (zone, id) in [
        ("Asia/Tokyo", "20261230T010000Z"),
        ("America/New_York", "20261230T150000Z"),
        ("Etc/GMT-5", "20261230T100000Z"),
        ("Etc/UTC", "20261230T100000Z"),
    ] {
        for (online, upload) in [(true, false), (false, true), (false, false)] {
            let calendars = Calendars::with_event(json!({
                "timeZone": zone,
                "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
            }));
            let from = &calendars.from;
            let context = format!("{zone}, online: {online}, upload: {upload}");
            calendars.set_online(online);
            let this = Some(E_CAL_OBJ_MOD_THIS);
            from.save(&from_time(from, id, "20261230T110000"), this)
                .unwrap();
            if upload {
                calendars.go_online(true);
                calendars.set_online(false);
            }

            let shown = get_occurrence(from, id).expect(&context);
            assert!(shown.contains("SUMMARY:Chess"), "{context}: {shown}");
            let edited = shown.replace("SUMMARY:Chess", "SUMMARY:Sauna");
            from.save(&edited, this).unwrap();
            calendars.go_online(true);

            let own = &calendars.events()[0]["recurrenceOverrides"];
            let own = own.as_object().unwrap();
            assert_eq!(own.len(), 1, "{context}: {own:?}");
            let own = &own["2026-12-30T10:00:00"];
            assert_eq!(own["title"], "Sauna", "{context}");
            assert_eq!(own["start"], "2026-12-30T11:00:00", "{context}");
            // The series still gives this day.
            assert_eq!(get_occurrence(from, "20261231T010000Z"), None, "{context}");
        }
    }
}

/// The text that Evolution saves for `text`, which its editor showed in `Etc/GMT`.
fn as_evolution_writes(text: &str) -> String {
    let text = text.replace("\r\n ", "");
    let lines = text.split_inclusive('\n').map(|line| {
        if line.starts_with("DTSTART") {
            let name = ";TZID=/freeassociation.sourceforge.net/Etc/GMT:";
            line.replace(";TZID=Etc/GMT-5:", name)
        } else {
            line.to_owned()
        }
    });
    lines.collect()
}

/// EDS shows `Etc/GMT-5` as `Etc/GMT`, and the editor of Evolution saves that name.
#[test]
fn a_new_title_does_not_move_an_event_in_a_zone_that_eds_does_not_know() {
    let (changed, deleted) = ("2026-12-29T10:00:00", "2026-12-30T10:00:00");
    let series = json!({
        "timeZone": "Etc/GMT-5",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        "recurrenceOverrides": {changed: {"title": "Sauna"}, deleted: {"excluded": true}},
    });
    let single = json!({"timeZone": "Etc/GMT-5"});
    for (more, old, scope) in [
        (&single, "Team", E_CAL_OBJ_MOD_ALL),
        (&series, "Team", E_CAL_OBJ_MOD_ALL),
        (&series, "Sauna", E_CAL_OBJ_MOD_THIS),
        (&series, "Sauna", E_CAL_OBJ_MOD_THIS_AND_FUTURE),
    ] {
        for online in [true, false] {
            let context = format!("{old}, scope {scope}, online: {online}");
            let calendars = Calendars::with_event(more.clone());
            let from = &calendars.from;
            calendars.set_online(online);

            let is_split = scope == E_CAL_OBJ_MOD_THIS_AND_FUTURE;
            let text = if is_split {
                from_time(from, "20261229T100000Z", "20261229T100000")
            } else {
                retitled(from, old, "Chess")
            };
            let text = as_evolution_writes(&text);
            assert!(text.contains("sourceforge.net/Etc/GMT:"), "{context}");
            from.save(&text, Some(scope)).unwrap();
            let rows = texts_of(from).concat().replace("\r\n ", "");
            assert!(!rows.contains("Etc/GMT:"), "{context}: {rows}");
            calendars.go_online(true);

            let events = calendars.events();
            assert_eq!(events.len(), if is_split { 2 } else { 1 }, "{context}");
            for event in &events {
                assert_eq!(event["timeZone"], "Etc/GMT-5", "{context}");
                let start = event["start"].as_str().unwrap();
                assert!(start.ends_with("T10:00:00"), "{context}: {start}");
            }
            let titles = events.iter().map(|event| {
                let own = &event["recurrenceOverrides"][changed]["title"];
                [&event["title"], own].contains(&&json!("Chess"))
            });
            assert_eq!(titles.filter(|is_new| *is_new).count(), 1, "{context}");
            if !is_split {
                let mut expected = more["recurrenceOverrides"].clone();
                if scope == E_CAL_OBJ_MOD_THIS {
                    expected[changed]["title"] = json!("Chess");
                }
                assert_eq!(events[0]["recurrenceOverrides"], expected, "{context}");
            }
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

/// The version that the editor showed counts, and not the one that the calendar has now.
#[test]
fn an_old_editor_keeps_the_new_time_zone_of_an_event_that_it_showed_in_utc() {
    for zone in ["Europe/Berlin", "Etc/GMT-3"] {
        for online in [true, false] {
            let context = format!("{zone}, online: {online}");
            let calendars = Calendars::with_event(json!({"timeZone": "Etc/GMT-5"}));
            let from = &calendars.from;
            let open = as_evolution_writes(&retitled(from, "Team", "Chess"));
            calendars.change_on_the_server(json!({"timeZone": zone}));
            from.upload_and_refresh();
            calendars.set_online(online);

            from.modify_all(&open).unwrap();
            calendars.go_online(true);

            let event = &calendars.events()[0];
            let found = [&event["title"], &event["timeZone"], &event["start"]];
            assert_eq!(found, ["Chess", zone, "2026-12-28T10:00:00"], "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

#[test]
fn a_new_offline_event_keeps_a_zone_that_eds_does_not_know() {
    let calendars = Calendars::with_event(json!({"timeZone": "Etc/GMT-5"}));
    let from = &calendars.from;
    calendars.set_online(false);
    let copy = texts_of(from)[0].replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
    from.save(&copy.replace("Team", "Copy"), None).unwrap();

    let edited = as_evolution_writes(&retitled(from, "Copy", "Chess"));
    from.modify_all(&edited).unwrap();
    calendars.go_online(true);

    let events = calendars.events();
    let titles = events.iter().filter(|event| event["title"] == "Chess");
    let zones: Vec<_> = titles.map(|event| &event["timeZone"]).collect();
    assert_eq!(zones, ["Etc/GMT-5"]);
}

/// Offline, the user changes a series and selects a different calendar in the same editor.
/// Evolution then gives the text that the editor showed two times.
#[test]
fn a_series_that_changes_its_calendar_in_the_editor_keeps_its_occurrences() {
    let edit: Edit = |text| text.replace("SUMMARY:Team", "SUMMARY:Board");
    for (online, target_first) in WAYS {
        let calendars = Calendars::with_event(series());
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.set_online(online);
        let rows = from.backend.cached_components();
        let master = rows.values().find(|text| text.contains("RRULE")).unwrap();
        let text = edit(master);
        to.save(&text, None).unwrap();
        from.remove(ID);

        to.modify_all(&text).unwrap();
        calendars.go_online(target_first);

        let context = format!("online: {online}, target first: {target_first}");
        let expected = found(&[(TEAM, "Board", "CAL2")]);
        assert_eq!(calendars.on_server(), expected, "{context}");
        let overrides = &calendars.events()[0]["recurrenceOverrides"];
        assert_eq!(overrides, &series()["recurrenceOverrides"], "{context}");
        assert_eq!(to.notices(), [""; 0], "{context}");
        assert_eq!(calendars.rows(), [0, 3], "{context}");
    }
}

/// The user changes the title and selects a different calendar in the same editor.
#[test]
fn an_event_that_changes_its_calendar_in_the_editor_keeps_a_zone_that_eds_does_not_know() {
    let (changed, deleted) = ("2026-12-29T10:00:00", "2026-12-30T10:00:00");
    let series = json!({
        "timeZone": "Etc/GMT-5",
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        "recurrenceOverrides": {changed: {"title": "Sauna"}, deleted: {"excluded": true}},
    });
    let single = json!({"timeZone": "Etc/GMT-5"});
    for (more, old) in [(&single, "Team"), (&series, "Team"), (&series, "Sauna")] {
        for online in [true, false] {
            let context = format!("{old}, {more}, online: {online}");
            let calendars = Calendars::with_event(more.clone());
            let (from, to) = (&calendars.from, &calendars.to);
            calendars.set_online(online);
            let text = as_evolution_writes(&retitled(from, old, "Chess"));

            // For an occurrence, Evolution first moves the rows of the series.
            if old == "Sauna" {
                move_event(from, to, ID).unwrap();
                to.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            } else {
                to.save(&text, None).unwrap();
                from.remove(ID);
                if more == &series {
                    to.modify_all(&text).unwrap();
                }
            }
            let rows = texts_of(to).concat().replace("\r\n ", "");
            assert!(!rows.contains("Etc/GMT:"), "{context}: {rows}");
            calendars.go_online(true);

            let events = calendars.events();
            assert_eq!(events.len(), 1, "{context}");
            let event = &events[0];
            let found = [&event["timeZone"], &event["start"]];
            assert_eq!(found, ["Etc/GMT-5", "2026-12-28T10:00:00"], "{context}");
            let mut expected = more["recurrenceOverrides"].clone();
            if old == "Sauna" {
                expected[changed]["title"] = json!("Chess");
            } else {
                assert_eq!(event["title"], "Chess", "{context}");
            }
            assert_eq!(event["recurrenceOverrides"], expected, "{context}");
            assert_eq!(calendars.rows()[0], 0, "{context}");
            assert_eq!(to.notices(), [""; 0], "{context}");
        }
    }
}

/// The event waits in the second calendar when its editor selects the first one again.
#[test]
fn a_waiting_event_that_changes_its_calendar_in_the_editor_keeps_its_zone() {
    for is_new in [false, true] {
        let calendars = Calendars::with_event(json!({"timeZone": "Etc/GMT-5"}));
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.set_online(false);
        if is_new {
            let text = texts_of(from)[0].replace(&format!("UID:{ID}"), &format!("UID:{FRESH}"));
            to.save(&text.replace("Team", "Copy"), None).unwrap();
        } else {
            move_event(from, to, ID).unwrap();
        }
        let row = row_of(to);
        let old = if is_new { "Copy" } else { "Team" };
        let text = as_evolution_writes(&retitled(to, old, "Chess"));
        if get(from, &row).is_some() {
            from.modify_all(&text).unwrap();
        } else {
            from.save(&text, None).unwrap();
        }
        to.remove(&row);
        calendars.go_online(true);

        let events = calendars.events();
        assert_eq!(events.len(), if is_new { 2 } else { 1 }, "{is_new}");
        for event in &events {
            assert_eq!(event["timeZone"], "Etc/GMT-5", "{is_new}: {event}");
            assert_eq!(event["start"], "2026-12-28T10:00:00", "{is_new}");
        }
        assert!(events.iter().any(|event| event["title"] == "Chess"));
        assert_eq!(calendars.rows()[1], 0, "{is_new}");
    }
}

/// An imported event can have the id of a different event of the account.
#[test]
fn an_imported_event_does_not_get_the_zone_of_a_different_event() {
    for online in [true, false] {
        let calendars = Calendars::with_event(json!({"timeZone": "Etc/GMT-5"}));
        calendars.set_online(online);
        let text = format!(
            "BEGIN:VEVENT\r\nUID:{ID}\r\nDTSTART;TZID=Etc/GMT:20270102T080000\r\n\
             DTEND;TZID=Etc/GMT:20270102T090000\r\nSUMMARY:Import\r\nEND:VEVENT\r\n"
        );
        calendars.to.save(&text, None).unwrap();
        calendars.go_online(true);

        let events = calendars.events();
        let import = events.iter().find(|event| event["title"] == "Import");
        assert_eq!(import.unwrap()["timeZone"], "Etc/GMT", "{online}");
    }
}

/// `text` of one occurrence with the id `id`, as the editor of a day that had no row gives it.
fn with_id(text: &str, id: &str) -> String {
    let text = text.replace("\r\n ", "");
    let lines = text.split_inclusive('\n').map(|line| {
        if line.starts_with("RECURRENCE-ID") {
            format!("RECURRENCE-ID:{id}\r\n")
        } else {
            line.to_owned()
        }
    });
    lines.collect()
}

const DAY: &str = "2026-12-30T10:00:00";
/// Time zones, and [`DAY`] in UTC, as EDS sees it.
const DAY_IN_ZONES: [(&str, &str); 4] = [
    ("Europe/Berlin", "20261230T090000Z"),
    ("America/New_York", "20261230T150000Z"),
    ("Etc/GMT-5", "20261230T100000Z"),
    ("Etc/UTC", "20261230T100000Z"),
];

fn daily_in(zone: &str) -> Value {
    let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
    json!({"timeZone": zone, "recurrenceRule": rule})
}

/// The editor has the id of the day in UTC, and the row has it in the zone of the series.
#[test]
fn an_offline_change_of_a_day_that_has_a_row_reaches_the_server() {
    for (zone, id) in DAY_IN_ZONES {
        for is_old in [true, false] {
            let context = format!("{zone}, old editor: {is_old}");
            let calendars = Calendars::with_event(daily_in(zone));
            let from = &calendars.from;
            let start = if zone == "Etc/UTC" {
                id
            } else {
                "20261230T100000"
            };
            let editor = from_time(from, id, start);
            let own = format!("recurrenceOverrides/{DAY}");
            calendars.change_on_the_server(json!({own: {"description": "New"}}));
            from.upload_and_refresh();
            let editor = if is_old {
                editor
            } else {
                let texts = texts_of(from);
                let row = texts.iter().find(|text| text.contains("\nRECURRENCE-ID"));
                with_id(&row.unwrap().replace("SUMMARY:Team", "SUMMARY:Chess"), id)
            };

            calendars.set_online(false);
            from.save(&editor, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            assert_eq!(texts_of(from).len(), 2, "{context}");
            calendars.go_online(true);

            let overrides = &calendars.events()[0]["recurrenceOverrides"];
            let expected = json!({DAY: {"description": "New", "title": "Chess"}});
            assert_eq!(overrides, &expected, "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

#[test]
fn a_client_deletes_a_changed_day_by_its_time_in_utc() {
    for (zone, id) in DAY_IN_ZONES {
        for online in [true, false] {
            let context = format!("{zone}, online: {online}");
            let mut series = daily_in(zone);
            series["recurrenceOverrides"] = json!({DAY: {"title": "Own"}});
            let calendars = Calendars::with_event(series);
            let from = &calendars.from;
            calendars.set_online(online);

            from.try_remove_scope(ID, Some(id), E_CAL_OBJ_MOD_THIS)
                .unwrap();
            assert_eq!(texts_of(from).len(), 1, "{context}");
            calendars.go_online(true);

            let overrides = &calendars.events()[0]["recurrenceOverrides"];
            assert_eq!(overrides, &json!({DAY: {"excluded": true}}), "{context}");
        }
    }
}

/// EDS knows the zone of the series, but not the one of the occurrence.
#[test]
fn a_new_title_does_not_move_an_occurrence_in_a_zone_that_eds_does_not_know() {
    for (zone, id) in [
        ("Europe/Berlin", "20261230T090000Z"),
        ("Etc/GMT+5", "20261230T150000Z"),
    ] {
        for online in [true, false] {
            let context = format!("{zone}, online: {online}");
            let mut series = daily_in(zone);
            let own = json!({"title": "Own", "timeZone": "Etc/GMT-5"});
            series["recurrenceOverrides"] = json!({DAY: own});
            let calendars = Calendars::with_event(series);
            let from = &calendars.from;
            calendars.set_online(online);

            let text = as_evolution_writes(&with_id(&retitled(from, "Own", "Chess"), id));
            assert!(text.contains("sourceforge.net/Etc/GMT:"), "{context}");
            from.save(&text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            calendars.go_online(true);

            let own = &calendars.events()[0]["recurrenceOverrides"][DAY];
            let expected = json!({"title": "Chess", "timeZone": "Etc/GMT-5"});
            assert_eq!(own, &expected, "{context}");
        }
    }
}

/// The editor of an event makes it a series, saves it, and stays open. Then the user selects
/// a different calendar in it.
#[test]
fn an_event_that_becomes_a_series_can_change_its_calendar_in_the_same_editor() {
    let daily = "RRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT";
    for is_changed in [false, true] {
        for (online, target_first) in WAYS {
            let context =
                format!("changed: {is_changed}, online: {online}, target first: {target_first}");
            let calendars = Calendars::with_event(json!({}));
            let (from, to) = (&calendars.from, &calendars.to);
            let text = texts_of(from)[0].replace("END:VEVENT", daily);
            from.modify_all(&text).unwrap();
            calendars.set_online(online);
            let text = retitled(from, "Team", "Board");

            to.save(&text, None).unwrap();
            from.remove(ID);
            if is_changed && online {
                calendars.change_on_the_server(json!({"description": "New"}));
                from.backend.refresh();
                to.backend.refresh();
            }
            to.modify_all(&text)
                .unwrap_or_else(|error| panic!("{context}: {error:?}"));
            calendars.go_online(target_first);

            let expected = found(&[(TEAM, "Board", "CAL2")]);
            assert_eq!(calendars.on_server(), expected, "{context}");
            let event = &calendars.events()[0];
            assert!(event["recurrenceRule"].is_object(), "{context}");
            if is_changed && online {
                assert_eq!(event["description"], "New", "{context}");
            }
            assert_eq!(calendars.rows(), [0, 1], "{context}");
            assert_eq!(to.notices(), [""; 0], "{context}");
        }
    }
}

/// Evolution names a day in UTC, by the time zone that the series had when the editor opened.
fn check_an_older_day_in_a_new_time_zone(new_zone: &str, frequency: &str) {
    let own = format!("recurrenceOverrides/{DAY}");
    for (zone, id) in DAY_IN_ZONES {
        for (online, has_row) in [(true, true), (true, false), (false, true), (false, false)] {
            let context = format!("{zone}, {new_zone}, online: {online}, row: {has_row}");
            let mut series = daily_in(zone);
            series["recurrenceRule"]["frequency"] = json!(frequency);
            series["recurrenceRule"]["count"] = json!(72);
            let calendars = Calendars::with_event(series);
            let from = &calendars.from;
            if has_row {
                calendars.change_on_the_server(json!({own.clone(): {"title": "Own"}}));
                from.upload_and_refresh();
            }
            let editor = if has_row {
                with_id(&retitled(from, "Own", "Chess"), id)
            } else {
                let utc = if zone == "Etc/UTC" { "Z" } else { "" };
                from_time(from, id, &format!("20261230T100000{utc}"))
            };
            calendars.change_on_the_server(json!({"timeZone": new_zone}));
            from.upload_and_refresh();

            calendars.set_online(online);
            from.save(&editor, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            assert_eq!(texts_of(from).len(), 2, "{context}");
            // The user opens the row again.
            let again = retitled(from, "Chess", "Golf");
            from.save(&again, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            calendars.go_online(true);

            let after = calendars.events().remove(0);
            assert_eq!(after["timeZone"], new_zone, "{context}");
            let expected = json!({DAY: {"title": "Golf"}});
            assert_eq!(after["recurrenceOverrides"], expected, "{context}");
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

#[test]
fn an_older_day_that_a_client_names_in_utc_stays_the_same_one_in_a_new_time_zone() {
    check_an_older_day_in_a_new_time_zone("Asia/Kolkata", "daily");
}

/// The time in UTC is then the local time of a different occurrence.
#[test]
fn an_older_hour_that_a_client_names_in_utc_stays_the_same_one_in_a_new_time_zone() {
    check_an_older_day_in_a_new_time_zone("Etc/UTC", "hourly");
}

/// The day is the first one of the new series, and it gets the new time zone.
#[test]
fn an_older_day_and_all_later_ones_stay_the_same_ones_in_a_new_time_zone() {
    for (zone, id) in DAY_IN_ZONES {
        for new_zone in ["Asia/Kolkata", "America/Los_Angeles", "Etc/UTC"] {
            let online = new_zone != "America/Los_Angeles";
            let context = format!("{zone}, {new_zone}");
            let calendars = Calendars::with_event(daily_in(zone));
            let from = &calendars.from;
            let utc = if zone == "Etc/UTC" { "Z" } else { "" };
            let editor = from_time(from, id, &format!("20261230T100000{utc}"));
            let patch = json!({"timeZone": new_zone, "description": "New"});
            calendars.change_on_the_server(patch);
            from.upload_and_refresh();

            calendars.set_online(online);
            let later = Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE);
            from.save(&editor, later).unwrap();
            calendars.go_online(true);

            let events = calendars.events();
            assert_eq!(events.len(), 2, "{context}");
            let parts = [("Team", "2026-12-28T10:00:00", 2), ("Chess", DAY, 4)];
            for (event, (title, start, count)) in events.iter().zip(parts) {
                assert_eq!(event["title"], title, "{context}");
                assert_eq!(event["start"], start, "{context}");
                assert_eq!(event["timeZone"], new_zone, "{context}");
                assert_eq!(event["description"], "New", "{context}");
                assert_eq!(event["recurrenceRule"]["count"], count, "{context}");
            }
        }
    }
}

/// Offline, the event takes the row of its own waiting deletion, and EDS keeps no version there.
#[test]
fn an_event_that_moves_back_offline_keeps_the_change_of_another_client() {
    let day = "recurrenceOverrides/2026-12-31T10:00:00";
    for (more, change) in [
        (json!({}), json!({"description": "New"})),
        (series(), json!({"description": "New"})),
        (series(), json!({day: {"title": "Swim"}})),
        (series(), json!({day: {"excluded": true}})),
    ] {
        for (in_editor, target_first) in [(true, true), (true, false), (false, true)] {
            let context = format!("{change}, editor: {in_editor}, target first: {target_first}");
            let calendars = Calendars::with_event(more.clone());
            let (from, to) = (&calendars.from, &calendars.to);
            calendars.set_online(false);
            let edited = retitled(from, "Team", "Board");
            let days = texts_of(from);
            let days = days.iter().filter(|text| text.contains("\nRECURRENCE"));

            if in_editor {
                to.save(&edited, None).unwrap();
                for text in days {
                    to.save(text, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
                }
                from.remove(ID);
            } else {
                move_event(from, to, ID).unwrap();
            }
            calendars.change_on_the_server(change.clone());
            let rows = to.backend.cached_components();
            let row = rows.keys().next().unwrap().split(' ').next().unwrap();
            if in_editor {
                from.save(&edited, None).unwrap();
                to.remove(row);
            } else {
                move_event(to, from, row).unwrap();
            }
            from.modify_all(&edited).unwrap();
            calendars.go_online(target_first);

            let mut expected = series();
            for (name, value) in change.as_object().unwrap() {
                if let Some(day) = name.strip_prefix("recurrenceOverrides/") {
                    expected["recurrenceOverrides"][day] = value.clone();
                }
            }
            let expected = &expected["recurrenceOverrides"];
            let event = &calendars.events()[0];
            let on_server = found(&[(TEAM, "Board", "CAL1")]);
            assert_eq!(calendars.on_server(), on_server, "{context}");
            assert_eq!(event["description"], change["description"], "{context}");
            if more["recurrenceRule"].is_object() {
                assert_eq!(&event["recurrenceOverrides"], expected, "{context}");
            }
            assert_eq!(from.notices(), [""; 0], "{context}");
        }
    }
}

/// The upload of the event that came back overwrites it, and the editor is still open.
#[test]
fn an_event_that_moved_back_can_change_again_in_the_same_editor() {
    for more in [json!({}), series()] {
        let calendars = Calendars::with_event(more.clone());
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.set_online(false);
        let edited = retitled(from, "Team", "Board");
        move_event(from, to, ID).unwrap();
        let rows = to.backend.cached_components();
        let row = rows.keys().next().unwrap().split(' ').next().unwrap();
        move_event(to, from, row).unwrap();
        calendars.change_on_the_server(json!({"description": "New"}));
        calendars.go_online(false);

        from.modify_all(&edited).unwrap();

        let event = &calendars.events()[0];
        let on_server = found(&[(TEAM, "Board", "CAL1")]);
        assert_eq!(calendars.on_server(), on_server, "{more}");
        assert_eq!(event["description"], "New", "{more}");
        assert_eq!(event["recurrenceOverrides"], more["recurrenceOverrides"]);
        assert_eq!(from.notices(), [""; 0], "{more}");
    }
}

/// The rule does not give this occurrence, and a client can name it by its time in UTC.
#[test]
fn an_older_additional_occurrence_stays_the_same_one_in_a_new_time_zone() {
    let additional = "2026-12-30T15:00:00";
    for (zone, id) in [
        ("Europe/Berlin", "20261230T140000Z"),
        ("America/New_York", "20261230T200000Z"),
    ] {
        for (new_zone, online) in [("Asia/Kolkata", true), ("Etc/UTC", false)] {
            let context = format!("{zone}, {new_zone}");
            let mut series = daily_in(zone);
            series["recurrenceOverrides"] = json!({additional: {"title": "Own"}});
            let calendars = Calendars::with_event(series);
            let from = &calendars.from;
            let editor = with_id(&retitled(from, "Own", "Chess"), id);
            calendars.change_on_the_server(json!({"timeZone": new_zone}));
            from.upload_and_refresh();

            calendars.set_online(online);
            from.save(&editor, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
            assert_eq!(texts_of(from).len(), 2, "{context}");
            calendars.go_online(true);

            let event = &calendars.events()[0];
            let expected = json!({additional: {"title": "Chess"}});
            assert_eq!(event["recurrenceOverrides"], expected, "{context}");
            assert_eq!(event["timeZone"], new_zone, "{context}");
        }
    }
}

/// Another client changes a series while its editor is open. Then the user selects a different
/// calendar in that editor.
#[test]
fn a_series_that_moves_in_an_old_editor_gives_no_new_value_to_its_occurrences() {
    let new = json!({"description": "New", "priority": 5, "duration": "PT2H"});
    for (online, target_first) in WAYS {
        let context = format!("online: {online}, target first: {target_first}");
        let mut event = series();
        event["description"] = json!("Old");
        let calendars = Calendars::with_event(event);
        let (from, to) = (&calendars.from, &calendars.to);
        calendars.change_unseen(online, new.clone());
        let rows = texts_of(from);
        let row = rows.iter().find(|text| text.contains("RRULE")).unwrap();
        let text = row.replace("SUMMARY:Team", "SUMMARY:Board");

        to.save(&text, None).unwrap();
        from.remove(ID);
        // Evolution saves the text of the editor again after the move.
        to.modify_all(&text).unwrap();
        calendars.go_online(target_first);

        let event = &calendars.events()[0];
        assert_eq!(event["title"], "Board", "{context}");
        for (field, value) in new.as_object().unwrap() {
            assert_eq!(&event[field], value, "{context}");
        }
        let overrides = &event["recurrenceOverrides"];
        assert_eq!(overrides, &series()["recurrenceOverrides"], "{context}");
        assert_eq!(calendars.rows()[0], 0, "{context}");
    }
}
