// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An event of another account can have the id of a different event of this calendar.
//!
//! For a copy or a move to this calendar, Evolution looks for the `UID` here. If it finds
//! one, it calls `modify_objects`, else `create_objects`.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_THIS_AND_FUTURE,
    E_CAL_OBJ_MOD_THIS_AND_PRIOR, E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
    E_OFFLINE_STATE_LOCALLY_CREATED, E_SOURCE_EXTENSION_AUTHENTICATION, ECalBackendSync,
    ECalObjModType, ECalOperationFlags, e_backend_get_source, e_backend_set_online,
    e_cal_backend_sync_create_objects, e_cal_backend_sync_modify_objects,
    e_cal_backend_sync_remove_objects, e_cal_component_id_free, e_cal_component_id_new,
    e_cal_meta_backend_disconnect_sync, e_cal_meta_backend_set_sync_tag,
    e_source_authentication_set_port, e_source_get_extension, e_util_free_nullable_object_slist,
};
use glib_sys::{
    GError, GSList, g_error_free, g_free, g_slist_free, g_slist_free_full, g_slist_length,
    g_slist_prepend,
};
use jmap_backend_core::marshal::read_string;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

/// The mock server gives this id to its first event.
const JMAP_ID: &str = "CE1";
const TEAM: &str = "team@example.com";
const LUNCH: &str = "lunch@example.com";

/// Loses the answer to each create while the flag is set.
#[derive(Clone, Default)]
struct LostCreates(Arc<AtomicBool>);

impl offline_upload::Refuse for LostCreates {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
    }

    fn loses_the_answer(&self, body: &[u8]) -> bool {
        self.0.load(Ordering::SeqCst) && String::from_utf8_lossy(body).contains(r#""create":{"#)
    }
}

type Fixture = offline_upload::Fixture<LostCreates>;

/// An event from a JMAP calendar: `id` is its id there.
fn event(id: &str, uid: &str, title: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:{id}\r\nX-JMAP-UID:{uid}\r\nDTSTAMP:20261201T080000Z\r\n\
         DTSTART:20261230T130000Z\r\nDTEND:20261230T140000Z\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n"
    )
}

/// A daily series, and one occurrence of it with a title of its own.
fn series(id: &str, uid: &str) -> (String, String) {
    let master = event(id, uid, "Gym").replace("SUMMARY", "RRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY");
    let moved = event(id, uid, "Sauna")
        .replace("20261230T", "20261231T")
        .replace("SUMMARY", "RECURRENCE-ID:20261231T130000Z\r\nSUMMARY");
    (master, moved)
}

/// The text of the error in `error`, which this function frees.
fn result(error: *mut GError) -> Result<(), String> {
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

impl Fixture {
    /// A calendar with one event, `TEAM`, whose id is `JMAP_ID`.
    fn with_team_event() -> Self {
        let fixture = Self::start();
        let mut event = CalendarEvent::simple(
            fixture.calendar_id.clone(),
            "Team",
            "2026-12-28T10:00:00",
            "PT1H",
        );
        event.uid = Some(TEAM.to_owned());
        assert_eq!(fixture.create(&event), Id::new(JMAP_ID));
        fixture.upload_and_refresh();
        assert_eq!(fixture.titles(), [(TEAM, "Team")].map(owned));
        fixture
    }

    /// Runs `modify_objects`, or `create_objects` if `scope` is `None`.
    /// Gives the number of old and new components.
    fn save(&self, ical: &str, scope: Option<ECalObjModType>) -> Result<(u32, u32), String> {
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

    fn remove(&self, id: &str) {
        let uid = CString::new(id).unwrap();
        // SAFETY: as in `save`, with a list of one live id.
        unsafe {
            let id = e_cal_component_id_new(uid.as_ptr(), ptr::null());
            let ids = g_slist_prepend(ptr::null_mut(), id.cast());
            let mut old: *mut GSList = ptr::null_mut();
            let mut new: *mut GSList = ptr::null_mut();
            let mut error: *mut GError = ptr::null_mut();
            e_cal_backend_sync_remove_objects(
                self.backend.raw.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ids,
                E_CAL_OBJ_MOD_ALL,
                E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE,
                &mut old,
                &mut new,
                &mut error,
            );
            e_util_free_nullable_object_slist(old);
            e_util_free_nullable_object_slist(new);
            g_slist_free(ids);
            e_cal_component_id_free(id.cast());
            result(error).unwrap();
        }
    }

    fn destroy_on_the_server(&self) {
        let account_id = self.server.account_id();
        self.client
            .event_destroy(&account_id, &Id::new(JMAP_ID))
            .unwrap();
    }

    fn modify(&self, ical: &str) -> Result<(u32, u32), String> {
        self.save(ical, Some(E_CAL_OBJ_MOD_ALL))
    }

    /// The uid and the title of each event on the server.
    fn titles(&self) -> Vec<(String, String)> {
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
    fn overrides(&self, uid: &str) -> BTreeMap<String, serde_json::Value> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let mut events = account.calendar_events.iter();
        let found = events.find(|(_, event)| event.uid.as_deref() == Some(uid));
        let (_, event) = found.expect("the event is on the server");
        event.recurrence_overrides.clone().unwrap_or_default()
    }

    /// The recurrence rule of the event `uid` on the server.
    fn rule_of(&self, uid: &str) -> Option<serde_json::Value> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let mut events = account.calendar_events.iter();
        let found = events.find(|(_, event)| event.uid.as_deref() == Some(uid));
        let (_, event) = found.expect("the event is on the server");
        serde_json::to_value(event)
            .unwrap()
            .get("recurrenceRule")
            .cloned()
    }

    /// Goes online or offline, and waits until the backend knows it.
    fn set_online(&self, online: bool) {
        // EDS goes online again at once if it can reach the port of the server.
        let address = self.server.origin();
        let port = address.rsplit(':').next().unwrap();
        let port = if online { port.parse().unwrap() } else { 1 };
        // SAFETY: a live backend, which owns its source.
        unsafe {
            let source = e_backend_get_source(self.backend.raw.cast());
            let name = E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr();
            e_source_authentication_set_port(e_source_get_extension(source, name).cast(), port);
            e_backend_set_online(self.backend.raw.cast(), online.into());
            if online {
                self.connect(false);
            } else {
                let mut error = ptr::null_mut();
                e_cal_meta_backend_disconnect_sync(self.backend.raw, ptr::null_mut(), &mut error);
                result(error).unwrap();
            }
        }
        self.upload_and_refresh();
    }
}

fn owned((uid, title): (&str, &str)) -> (String, String) {
    (uid.to_owned(), title.to_owned())
}

#[test]
fn a_copied_event_does_not_replace_the_event_with_its_id() {
    let fixture = Fixture::with_team_event();
    let before = fixture.backend.cached_component_ical(JMAP_ID);

    let counts = fixture.modify(&event(JMAP_ID, LUNCH, "Lunch")).unwrap();

    // EDS reads the two lists in pairs.
    assert_eq!(counts, (1, 1));
    let expected = [(LUNCH, "Lunch"), (TEAM, "Team")].map(owned);
    assert_eq!(fixture.titles(), expected);
    assert_eq!(fixture.backend.cached_components().len(), 2);
    assert_eq!(fixture.backend.cached_component_ical(JMAP_ID), before);
}

#[test]
fn a_copied_event_updates_the_event_with_its_uid() {
    let fixture = Fixture::with_team_event();
    fixture.save(&event("a", LUNCH, "Lunch"), None).unwrap();

    fixture
        .modify(&event(JMAP_ID, LUNCH, "Late lunch"))
        .unwrap();

    let expected = [(LUNCH, "Late lunch"), (TEAM, "Team")].map(owned);
    assert_eq!(fixture.titles(), expected);
}

#[test]
fn a_create_of_an_event_that_is_here_is_refused() {
    let fixture = Fixture::with_team_event();

    fixture
        .save(&event(JMAP_ID, TEAM, "Copy"), None)
        .unwrap_err();

    assert_eq!(fixture.titles(), [(TEAM, "Team")].map(owned));
}

#[test]
fn an_edit_still_changes_its_event() {
    let fixture = Fixture::with_team_event();
    let cached = fixture.backend.cached_component_ical(JMAP_ID);
    assert!(cached.contains(&format!("X-JMAP-UID:{TEAM}")), "{cached}");
    let without_uid = cached.replace(&format!("X-JMAP-UID:{TEAM}\r\n"), "");
    assert!(!without_uid.contains("X-JMAP-UID"), "{without_uid}");

    for (text, title) in [(cached, "One"), (without_uid, "Two")] {
        let edited = text.replace("SUMMARY:Team", &format!("SUMMARY:{title}"));
        fixture.modify(&edited).unwrap();
        assert_eq!(fixture.titles(), [(TEAM, title)].map(owned));
    }
}

#[test]
fn an_edit_of_an_event_with_special_characters_in_its_uid_still_changes_it() {
    for uid in [
        "a,b;c\\d",
        "a\\nb",
        "line\nbreak",
        " space ",
        "quote\"^n:x",
        "\u{fc}\u{1f600}",
        "UPPER",
    ] {
        let fixture = Fixture::start();
        let mut event = CalendarEvent::simple(
            fixture.calendar_id.clone(),
            "Team",
            "2026-12-28T10:00:00",
            "PT1H",
        );
        event.uid = Some(uid.to_owned());
        let id = fixture.create(&event);
        fixture.upload_and_refresh();
        let cached = fixture.backend.cached_component_ical(id.as_str());

        fixture
            .modify(&cached.replace("SUMMARY:Team", "SUMMARY:New"))
            .unwrap();

        assert_eq!(fixture.titles(), [(uid, "New")].map(owned), "{cached}");
    }
}

#[test]
fn a_moved_series_keeps_its_changed_occurrence() {
    let (local_master, local_moved) = series("gym@example.com", "gym@example.com");
    let local = |text: String| text.replace("X-JMAP-UID:gym@example.com\r\n", "");
    // The second one comes from a calendar that is not a JMAP calendar.
    for (master, moved) in [
        series("CE7", "gym@example.com"),
        (local(local_master), local(local_moved)),
    ] {
        let fixture = Fixture::with_team_event();

        fixture.save(&master, None).unwrap();
        fixture.save(&moved, Some(E_CAL_OBJ_MOD_THIS)).unwrap();

        let expected = [("gym@example.com", "Gym"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected);
        let overrides = fixture.overrides("gym@example.com");
        assert_eq!(overrides.len(), 1, "{overrides:?}");
        assert!(
            overrides.values().all(|value| value["title"] == "Sauna"),
            "{overrides:?}"
        );
    }
}

#[test]
fn an_occurrence_of_an_unknown_series_changes_no_other_event() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        if !online {
            fixture.set_online(false);
        }
        let before = fixture.backend.cached_components();
        let (_, moved) = series(JMAP_ID, "gym@example.com");

        for scope in [E_CAL_OBJ_MOD_THIS, E_CAL_OBJ_MOD_ALL] {
            let reason = fixture.save(&moved, Some(scope)).unwrap_err();
            assert!(reason.contains("uses the same identifier"), "{reason}");
        }

        assert_eq!(fixture.titles(), [(TEAM, "Team")].map(owned));
        assert!(fixture.overrides(TEAM).is_empty());
        assert_eq!(fixture.backend.cached_components(), before);
    }
}

#[test]
fn an_edit_of_an_event_that_is_gone_makes_no_new_event() {
    let fixture = Fixture::with_team_event();

    fixture.modify(&event("CE9", LUNCH, "Lunch")).unwrap_err();

    assert_eq!(fixture.titles(), [(TEAM, "Team")].map(owned));
}

#[test]
fn an_edit_of_one_of_two_events_with_one_uid_changes_that_event() {
    let fixture = Fixture::with_team_event();
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            let calendar = fixture.calendar_id.clone();
            let mut twin = CalendarEvent::simple(calendar, "Twin", "2026-12-29T10:00:00", "PT1H");
            twin.uid = Some(TEAM.to_owned());
            account.seed_calendar_event(twin);
        });
    // The mock server notes no change for a seeded event.
    // SAFETY: a live backend; NULL removes the tag, and the next refresh lists all events.
    unsafe { e_cal_meta_backend_set_sync_tag(fixture.backend.raw, ptr::null()) };
    fixture.upload_and_refresh();
    assert_eq!(fixture.backend.cached_components().len(), 2);

    fixture.modify(&event(JMAP_ID, TEAM, "New")).unwrap();

    assert_eq!(fixture.titles(), [(TEAM, "New"), (TEAM, "Twin")].map(owned));
}

#[test]
fn events_that_are_copied_offline_all_reach_the_server() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);

    // The server gives `CE2` to the first one, which is the id of the second one elsewhere.
    fixture
        .save(&event("CE3", "a@example.com", "A"), None)
        .unwrap();
    fixture
        .save(&event("CE2", "b@example.com", "B"), None)
        .unwrap();
    fixture.modify(&event(JMAP_ID, LUNCH, "Lunch")).unwrap();
    assert_eq!(fixture.titles(), [(TEAM, "Team")].map(owned));
    let waiting = fixture.backend.cached_components();
    assert_eq!(waiting.len(), 4);
    for id in waiting
        .keys()
        .map(|key| key.trim_end())
        .filter(|id| *id != JMAP_ID)
    {
        assert_eq!(
            fixture.offline_state(&Id::new(id)),
            E_OFFLINE_STATE_LOCALLY_CREATED
        );
    }
    fixture.set_online(true);

    let mut expected = [
        ("a@example.com", "A"),
        ("b@example.com", "B"),
        (LUNCH, "Lunch"),
        (TEAM, "Team"),
    ]
    .map(owned);
    expected.sort();
    assert_eq!(fixture.titles(), expected);
    assert_eq!(fixture.backend.cached_components().len(), 4);
}

#[test]
fn a_new_event_that_waits_survives_a_new_event_of_another_client() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);
    fixture.save(&event("CE2", LUNCH, "Lunch"), None).unwrap();

    assert_eq!(fixture.add_event("Other"), Id::new("CE2"));
    fixture.set_online(true);

    let titles: Vec<_> = fixture
        .titles()
        .into_iter()
        .map(|(_, title)| title)
        .collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    assert!(titles.contains(&"Lunch".to_owned()) && titles.contains(&"Other".to_owned()));
    assert_eq!(fixture.backend.cached_components().len(), 3);
}

#[test]
fn an_event_that_is_moved_away_and_back_offline_stays() {
    let here = Fixture::with_team_event();
    let there = Fixture::start();
    here.set_online(false);
    there.set_online(false);

    let text = here.backend.cached_component_ical(JMAP_ID);
    there.save(&text, None).unwrap();
    here.remove(JMAP_ID);
    let moved = there.backend.cached_components();
    let (id, text) = moved.iter().next().unwrap();
    here.save(&text.replace("SUMMARY:Team", "SUMMARY:New"), None)
        .unwrap();
    there.remove(id.trim_end());
    here.set_online(true);
    there.set_online(true);

    assert_eq!(here.titles(), [(TEAM, "New")].map(owned));
    assert_eq!(here.backend.cached_components().len(), 1);
    assert_eq!(there.titles(), []);
}

/// The deletion can also reach the server although its answer got lost.
#[test]
fn an_event_that_comes_back_offline_stays_if_the_server_deleted_it() {
    for loses_an_answer in [false, true] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(false);
        fixture.remove(JMAP_ID);
        fixture.save(&event("x", TEAM, "Back"), None).unwrap();
        fixture.destroy_on_the_server();

        fixture.refusal.0.store(loses_an_answer, Ordering::SeqCst);
        fixture.set_online(true);
        if loses_an_answer {
            fixture.refusal.0.store(false, Ordering::SeqCst);
            assert_eq!(fixture.titles(), [(TEAM, "Back")].map(owned));
            fixture.set_online(true);
        }

        assert_eq!(fixture.titles(), [(TEAM, "Back")].map(owned));
        assert_eq!(fixture.backend.cached_components().len(), 1);
        // The only message is that of the lost connection.
        assert_eq!(fixture.notices().len(), usize::from(loses_an_answer));
    }
}

/// The deletion of another client wins over an edit.
#[test]
fn an_event_that_is_changed_offline_goes_if_the_server_deleted_it() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);
    let text = fixture.backend.cached_component_ical(JMAP_ID);
    fixture
        .modify(&text.replace("SUMMARY:Team", "SUMMARY:New"))
        .unwrap();
    fixture.destroy_on_the_server();

    fixture.set_online(true);

    assert_eq!(fixture.titles(), []);
    assert_eq!(fixture.notices().len(), 1);
}

#[test]
fn an_event_that_comes_back_offline_with_the_id_of_another_stays() {
    let fixture = Fixture::with_team_event();
    fixture.save(&event("a", LUNCH, "Lunch"), None).unwrap();
    fixture
        .save(&event("b", "c@example.com", "C"), None)
        .unwrap();
    fixture.set_online(false);
    fixture.remove("CE3");
    fixture.remove("CE2");

    fixture.modify(&event(JMAP_ID, LUNCH, "Lunch")).unwrap();
    fixture.set_online(true);

    let expected = [(LUNCH, "Lunch"), (TEAM, "Team")].map(owned);
    assert_eq!(fixture.titles(), expected);
    assert_eq!(fixture.backend.cached_components().len(), 2);
}

#[test]
fn an_event_that_is_copied_twice_offline_is_one_event() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);

    fixture.save(&event("CE7", LUNCH, "Lunch"), None).unwrap();
    fixture.save(&event("CE7", LUNCH, "Lunch"), None).unwrap();
    fixture.set_online(true);

    let expected = [(LUNCH, "Lunch"), (TEAM, "Team")].map(owned);
    assert_eq!(fixture.titles(), expected);
    assert_eq!(fixture.backend.cached_components().len(), 2);
}

/// A different calendar, such as one of CalDAV, names the event by its uid.
#[test]
fn a_deleted_event_that_comes_back_from_another_calendar_offline_stays() {
    for is_on_the_server in [true, false] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(false);
        fixture.remove(JMAP_ID);
        let named = format!("X-JMAP-UID:{TEAM}\r\n");
        let text = event(TEAM, TEAM, "Back").replace(&named, "");
        fixture.save(&text, None).unwrap();
        if !is_on_the_server {
            fixture.destroy_on_the_server();
        }

        fixture.set_online(true);

        assert_eq!(fixture.titles(), [(TEAM, "Back")].map(owned));
        assert_eq!(fixture.backend.cached_components().len(), 1);
    }
}

/// The event has a different id in each account, so Evolution does not find it here.
#[test]
fn an_event_that_is_here_and_is_copied_offline_stays_one_event() {
    let from_caldav = event(TEAM, TEAM, "New").replace(&format!("X-JMAP-UID:{TEAM}\r\n"), "");
    for text in [event("CE7", TEAM, "New"), from_caldav] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(false);

        fixture.save(&text, None).unwrap();
        assert_eq!(fixture.backend.cached_components().len(), 1);
        fixture.set_online(true);
        assert_eq!(fixture.titles(), [(TEAM, "New")].map(owned));

        fixture.set_online(false);
        fixture.save(&text, None).unwrap();
        fixture.remove(JMAP_ID);
        fixture.set_online(true);
        assert_eq!(fixture.titles(), []);
        assert_eq!(fixture.backend.cached_components().len(), 0);
    }
}

#[test]
fn the_last_copy_of_an_event_that_waits_for_its_upload_wins() {
    let named = format!("X-JMAP-UID:{LUNCH}\r\n");
    let from_caldav = |title| event(LUNCH, LUNCH, title).replace(&named, "");
    for (first, second) in [
        (event("CE7", LUNCH, "Old"), event("CE7", LUNCH, "New")),
        (from_caldav("Old"), event("CE7", LUNCH, "New")),
        (from_caldav("Old"), event(JMAP_ID, LUNCH, "New")),
        (event("CE7", LUNCH, "Old"), from_caldav("New")),
    ] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(false);
        fixture.save(&first, None).unwrap();
        let scope = second.contains(&format!("UID:{JMAP_ID}\r\n"));
        fixture
            .save(&second, scope.then_some(E_CAL_OBJ_MOD_ALL))
            .unwrap();
        assert_eq!(fixture.backend.cached_components().len(), 2);

        fixture.set_online(true);

        let expected = [(LUNCH, "New"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected);
        assert_eq!(fixture.backend.cached_components().len(), 2);
    }
}

/// No row is surely the one that the user means.
#[test]
fn an_unclear_create_offline_changes_no_event_that_is_here() {
    let fixture = Fixture::with_team_event();
    let (master, moved) = series("a", "gym@example.com");
    fixture.save(&master, None).unwrap();
    fixture
        .server
        .with_account_mut(fixture.server.account_id(), |account| {
            for title in ["One", "Two"] {
                let calendar = fixture.calendar_id.clone();
                let mut twin =
                    CalendarEvent::simple(calendar, title, "2026-12-29T10:00:00", "PT1H");
                twin.uid = Some(LUNCH.to_owned());
                account.seed_calendar_event(twin);
            }
        });
    // SAFETY: as in the test of the two events with one uid.
    unsafe { e_cal_meta_backend_set_sync_tag(fixture.backend.raw, ptr::null()) };
    fixture.upload_and_refresh();
    fixture.set_online(false);
    let before = fixture.cached_without_stamps();
    assert_eq!(before.len(), 4);

    let id_of_another = event(JMAP_ID, JMAP_ID, "Other").replace("X-JMAP-UID:CE1\r\n", "");
    fixture.save(&id_of_another, None).unwrap_err();
    fixture.save(&event("CE9", LUNCH, "Third"), None).unwrap();
    fixture.save(&moved, None).unwrap();

    let after = fixture.cached_without_stamps();
    for (id, text) in before {
        assert_eq!(after.get(&id), Some(&text));
    }
}

/// A `UID` as `e_util_generate_uid` makes it. Evolution gives one to each pasted event.
const FRESH: &str = "0123456789abcdef0123456789abcdef01234567";
const GYM: &str = "gym@example.com";

/// Evolution keeps `X-JMAP-UID` in Paste, Ctrl-drag and "Edit as New".
#[test]
fn a_pasted_event_is_a_new_event() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(online);

        fixture.save(&event(FRESH, TEAM, "Pasted"), None).unwrap();
        assert_eq!(fixture.backend.cached_components().len(), 2);
        fixture.set_online(true);

        let expected = [(FRESH, "Pasted"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected, "online: {online}");
        assert_eq!(fixture.backend.cached_components().len(), 2);

        // After Cut, Evolution removes the old event when the new one is there.
        fixture.set_online(online);
        fixture.remove(JMAP_ID);
        fixture.set_online(true);
        assert_eq!(fixture.titles(), [(FRESH, "Pasted")].map(owned));
    }
}

#[test]
fn an_event_that_is_pasted_offline_and_cut_stays() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);
    fixture.save(&event(FRESH, TEAM, "Pasted"), None).unwrap();
    fixture.remove(JMAP_ID);

    fixture.set_online(true);

    assert_eq!(fixture.titles(), [(FRESH, "Pasted")].map(owned));
    assert_eq!(fixture.backend.cached_components().len(), 1);
}

/// The original waits for its upload, and has no `X-JMAP-UID`.
#[test]
fn an_event_that_is_new_offline_can_be_pasted() {
    let fixture = Fixture::with_team_event();
    fixture.set_online(false);
    let new = event(LUNCH, LUNCH, "Lunch").replace(&format!("X-JMAP-UID:{LUNCH}\r\n"), "");
    fixture.save(&new, None).unwrap();

    fixture.save(&event(FRESH, LUNCH, "Pasted"), None).unwrap();
    fixture.set_online(true);

    let expected = [(FRESH, "Pasted"), (LUNCH, "Lunch"), (TEAM, "Team")].map(owned);
    assert_eq!(fixture.titles(), expected);
}

/// In a calendar that does not have the event, the copy keeps the uid of the event.
#[test]
fn a_copy_to_another_account_keeps_the_uid() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        fixture.set_online(online);
        fixture.save(&event(FRESH, LUNCH, "Lunch"), None).unwrap();
        fixture.set_online(true);

        // An editor from before the upload still has the old `UID`.
        fixture.modify(&event(FRESH, LUNCH, "Late lunch")).unwrap();

        let expected = [(LUNCH, "Late lunch"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected, "online: {online}");
    }
}

/// Evolution creates the series, then changes each occurrence that differs.
#[test]
fn a_pasted_series_keeps_its_changed_occurrences() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        let (master, _) = series("a", GYM);
        fixture.save(&master, None).unwrap();
        fixture.set_online(online);

        let (master, moved) = series(FRESH, GYM);
        fixture.save(&master, None).unwrap();
        fixture.save(&moved, Some(E_CAL_OBJ_MOD_THIS)).unwrap();
        let rows = fixture.backend.cached_components();
        let of_old = rows.iter().filter(|(_, text)| text.contains(GYM));
        assert_eq!(of_old.count(), 1, "only the old series has its uid");
        fixture.set_online(true);

        let expected = [(FRESH, "Gym"), (GYM, "Gym"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected, "online: {online}");
        assert_eq!(fixture.overrides(GYM).len(), 0);
        assert_eq!(fixture.overrides(FRESH).len(), 1);
    }
}

/// Evolution first removes the occurrence, then creates it with no rule.
#[test]
fn an_occurrence_that_is_made_movable_does_not_replace_its_series() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        let (master, _) = series("a", GYM);
        fixture.save(&master, None).unwrap();
        fixture.set_online(online);

        fixture.save(&event(FRESH, GYM, "Single"), None).unwrap();
        fixture.set_online(true);

        let expected = [(FRESH, "Single"), (GYM, "Gym"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected, "online: {online}");
        assert!(fixture.rule_of(GYM).is_some());
        assert!(fixture.rule_of(FRESH).is_none());
    }
}

/// EDS creates one part of the series as a new event.
#[test]
fn a_change_of_some_occurrences_keeps_the_others() {
    for scope in [E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_CAL_OBJ_MOD_THIS_AND_PRIOR] {
        for online in [true, false] {
            let fixture = Fixture::with_team_event();
            let (master, _) = series("a", GYM);
            fixture.save(&master, None).unwrap();
            fixture.set_online(online);
            let part = occurrence_with_rule("31");

            fixture.save(&part, Some(scope)).unwrap();
            fixture.set_online(true);

            let titles = fixture.titles();
            let names: Vec<_> = titles.iter().map(|(_, title)| title.as_str()).collect();
            assert_eq!(titles.len(), 3, "online: {online}, {titles:?}");
            assert!(names.contains(&"Gym") && names.contains(&"Later"));
            assert!(titles.contains(&owned((GYM, "Gym"))), "{titles:?}");
            assert_eq!(fixture.backend.cached_components().len(), 3);
        }
    }
}

/// From the first occurrence on, that is the whole series.
#[test]
fn a_change_of_all_occurrences_from_the_first_changes_the_series() {
    for online in [true, false] {
        let fixture = Fixture::with_team_event();
        let (master, _) = series("a", GYM);
        fixture.save(&master, None).unwrap();
        fixture.set_online(online);
        let all = occurrence_with_rule("30");

        fixture
            .save(&all, Some(E_CAL_OBJ_MOD_THIS_AND_FUTURE))
            .unwrap();
        let row = fixture.backend.cached_component_ical("CE2");
        assert!(row.contains(&format!("X-JMAP-UID:{GYM}")), "{row}");
        fixture.set_online(true);

        let expected = [(GYM, "Later"), (TEAM, "Team")].map(owned);
        assert_eq!(fixture.titles(), expected, "online: {online}");
    }
}

/// The occurrence of the series `GYM` on a day of December, as Evolution gives it.
fn occurrence_with_rule(day: &str) -> String {
    let rule = format!("RRULE:FREQ=DAILY;COUNT=5\r\nRECURRENCE-ID:202612{day}T130000Z\r\nSUMMARY");
    event("CE2", GYM, "Later")
        .replace("20261230T", &format!("202612{day}T"))
        .replace("SUMMARY", &rule)
}
