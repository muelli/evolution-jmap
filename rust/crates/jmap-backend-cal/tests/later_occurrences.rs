// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user changes an occurrence and all later ones in an editor that is older than a change
//! of another client.

use eds_sys::{E_CAL_OBJ_MOD_THIS_AND_FUTURE, E_CAL_OBJ_MOD_THIS_AND_PRIOR, ECalObjModType};
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

#[derive(Clone, Default)]
struct NoFaults;

impl offline_upload::Refuse for NoFaults {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
    }
}

type Fixture = offline_upload::Fixture<NoFaults>;

const FUTURE: ECalObjModType = E_CAL_OBJ_MOD_THIS_AND_FUTURE;
/// An occurrence with no change of its own, and one that has a title of its own.
const PLAIN: &str = "20270101";
const CHANGED: &str = "20261231";

/// A link to a new file on the server.
fn file(fixture: &Fixture, name: &str) -> Value {
    let account = fixture.server.account_id();
    let blob = fixture.client.upload_blob(&account, "text/plain", name);
    json!({
        "@type": "Link", "rel": "enclosure", "blobId": blob.unwrap().blob_id, "title": name,
        "contentType": "text/plain",
    })
}

/// A calendar with a daily series of six meetings.
fn with_series() -> (Fixture, Id) {
    let fixture = Fixture::start();
    let calendar = fixture.calendar_id.clone();
    let event = CalendarEvent::simple(calendar, "Team", "2026-12-28T10:00:00", "PT1H");
    let mut event = serde_json::to_value(event).unwrap();
    let guest = |name: &str| {
        json!({
            "@type": "Participant", "calendarAddress": format!("mailto:{name}@example.com"),
            "roles": {"attendee": true}, "participationStatus": "needs-action",
        })
    };
    let more = json!({
        "uid": "team@example.com", "timeZone": "Etc/UTC", "description": "Old",
        "locations": {"l1": {"@type": "Location", "name": "Room 1"}},
        "organizerCalendarAddress": "mailto:me@example.com",
        "participants": {"ann": guest("ann"), "bob": guest("bob")},
        "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "daily", "count": 6},
        "recurrenceOverrides": {"2026-12-31T10:00:00": {"title": "Run"}},
        "links": {"one": file(&fixture, "one.txt")},
    });
    let event = event.as_object_mut().unwrap();
    event.extend(more.as_object().unwrap().clone());
    let event = serde_json::from_value(json!(event)).unwrap();
    let id = fixture.create(&event);
    fixture.upload_and_refresh();
    (fixture, id)
}

impl Fixture {
    /// What the editor of the occurrence on `day` shows, with the rules of the series.
    fn editor(&self, day: &str) -> String {
        let rows = self.backend.cached_components();
        let rows: Vec<String> = rows.values().map(|row| row.replace("\r\n ", "")).collect();
        let is_series = |row: &&String| !row.contains("RECURRENCE-ID");
        let series = rows.iter().find(is_series).unwrap();
        let own = rows
            .iter()
            .find(|row| row.contains(&format!("RECURRENCE-ID:{day}")));
        let is = |line: &str, names: &[&str]| names.iter().any(|name| line.starts_with(name));
        let lines = series.split_inclusive('\n');
        let rules: String = lines
            .clone()
            .filter(|line| is(line, &["RRULE", "EXDATE"]))
            .collect();
        let text = match own {
            Some(own) => own.clone(),
            None => {
                let kept = |line: &&str| !is(line, &["RRULE", "EXDATE", "DTSTART", "DTEND"]);
                let times = format!(
                    "RECURRENCE-ID:{day}T100000Z\r\nDTSTART:{day}T100000Z\r\n\
                     DTEND:{day}T110000Z\r\nEND:VEVENT"
                );
                let text: String = lines.filter(kept).collect();
                text.replace("END:VEVENT", &times)
            }
        };
        text.replace("END:VEVENT", &format!("{rules}END:VEVENT"))
    }

    /// The events on the server in the order of their start, without what is always different.
    fn events(&self) -> Vec<Value> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let account = state.account(&self.server.account_id()).unwrap();
        let events = account.calendar_events.iter();
        let mut events: Vec<_> = events
            .map(|(_, event)| {
                let mut event = serde_json::to_value(event).unwrap();
                let members = event.as_object_mut().unwrap();
                for name in ["id", "uid", "created", "updated", "sequence"] {
                    members.remove(name);
                }
                // A new editor shows an alarm with the title from before the edit, and saves it.
                let alerts = members.get_mut("alerts").and_then(Value::as_object_mut);
                for alert in alerts.into_iter().flat_map(|alerts| alerts.values_mut()) {
                    alert.as_object_mut().unwrap().remove("iCalendar");
                }
                // The server gives the keys.
                for name in ["participants", "locations", "alerts"] {
                    if let Some(Value::Object(entries)) = members.get(name) {
                        let mut entries: Vec<_> = entries.values().cloned().collect();
                        entries.sort_by_key(Value::to_string);
                        members.insert(name.to_owned(), json!(entries));
                    }
                }
                event
            })
            .collect();
        events.sort_by_key(|event| event["start"].to_string());
        events
    }
}

/// How the test saves the editor.
#[derive(Clone, Copy, Debug)]
struct Save {
    day: &'static str,
    online: bool,
    scope: ECalObjModType,
}

/// The events after a save of the editor, which the user opened before the change `patch` of
/// another client, or after it if it is `fresh`.
fn save(how: Save, fresh: bool, patch: &Value, edit: fn(&str) -> String) -> Vec<Value> {
    let (fixture, id) = with_series();
    let old = fixture.editor(how.day);
    let account = fixture.server.account_id();
    let mut patch = patch.clone();
    if patch.get("links/two").is_some() {
        patch["links/two"] = file(&fixture, "two.txt");
    }
    let update = fixture.client.event_update(&account, &id, patch);
    update.unwrap();
    fixture.upload_and_refresh();
    let text = if fresh { fixture.editor(how.day) } else { old };
    fixture.set_online(how.online);
    let edited = edit(&text);
    assert_ne!(edited, text);
    fixture.save(&edited, Some(how.scope)).unwrap();
    fixture.set_online(true);
    fixture.upload_and_refresh();
    assert_eq!(fixture.notices(), [""; 0]);
    fixture.events()
}

fn new_title(text: &str) -> String {
    let title = ["SUMMARY:Team\r", "SUMMARY:Run\r"];
    title.iter().fold(text.to_owned(), |text, old| {
        text.replace(old, "SUMMARY:Chess\r")
    })
}

/// Saves a new title in an old editor and in a new one, with each change of another client.
fn assert_same_as_in_a_new_editor(day: &'static str, online: bool, scope: ECalObjModType) {
    let guest = json!({
        "@type": "Participant", "calendarAddress": "mailto:eve@example.com",
        "roles": {"attendee": true}, "participationStatus": "accepted",
    });
    let alert = json!({
        "@type": "Alert", "action": "display",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
    });
    let link = json!({"@type": "VirtualLocation", "uri": "https://example.com/call"});
    let relation = json!({"@type": "Relation", "relation": {"parent": true}});
    let patches = [
        json!({"description": "New"}),
        json!({"description": null}),
        json!({"locations/l1/name": "Room 2"}),
        json!({"participants/eve": guest}),
        json!({"participants/bob": null}),
        json!({"participants/ann/participationStatus": "accepted"}),
        json!({"alerts": {"a": alert}}),
        json!({"keywords": {"Club": true}, "priority": 1}),
        json!({"recurrenceRule/count": 9}),
        json!({"recurrenceOverrides/2027-01-02T10:00:00": {"excluded": true}}),
        json!({"links/two": "a new file"}),
        json!({"links/one": null}),
        json!({"virtualLocations": {"call": link}}),
        json!({"relatedTo": {"other@example.com": relation}}),
    ];
    let how = Save { day, online, scope };
    let mut wrong = Vec::new();
    for patch in &patches {
        let [old, new] = [false, true].map(|fresh| save(how, fresh, patch, new_title));
        assert_eq!(new.len(), 2, "{patch}: {new:#?}");
        if old != new {
            wrong.push(format!("{patch}:\n{}\n{}", json!(old), json!(new)));
        }
    }
    let count = wrong.len();
    assert!(wrong.is_empty(), "{count} wrong:\n{}", wrong.join("\n"));
}

#[test]
fn the_later_occurrences_keep_a_change_of_another_client() {
    assert_same_as_in_a_new_editor(PLAIN, true, FUTURE);
}

#[test]
fn the_later_occurrences_keep_a_change_of_another_client_offline() {
    assert_same_as_in_a_new_editor(PLAIN, false, FUTURE);
}

#[test]
fn a_changed_occurrence_and_the_later_ones_keep_a_change_of_another_client() {
    assert_same_as_in_a_new_editor(CHANGED, true, FUTURE);
}

#[test]
fn a_changed_occurrence_and_the_later_ones_keep_a_change_of_another_client_offline() {
    assert_same_as_in_a_new_editor(CHANGED, false, FUTURE);
}

#[test]
fn the_earlier_occurrences_keep_a_change_of_another_client() {
    assert_same_as_in_a_new_editor(PLAIN, true, E_CAL_OBJ_MOD_THIS_AND_PRIOR);
}

/// The value of the user stays if both sides changed it, and the rest is from the other client.
#[test]
fn the_later_occurrences_keep_the_value_of_the_user() {
    let how = Save {
        day: PLAIN,
        online: true,
        scope: FUTURE,
    };
    let patch = json!({"title": "Other", "description": "New"});
    let [first, later] = &save(how, false, &patch, new_title)[..] else {
        panic!("not two events");
    };
    let texts = |event: &Value| [&event["title"], &event["description"]].map(Value::clone);
    assert_eq!(texts(first), ["Other", "New"]);
    assert_eq!(texts(later), ["Chess", "New"]);
}

/// Another client deletes the edited occurrence, or the series does not have it any more. The new
/// series has the other changes of that client, at the time that the editor shows. If that client
/// moves the series, the new one moves too.
#[test]
fn the_later_occurrences_keep_a_change_of_another_client_without_the_edited_one() {
    let weekly = json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 8});
    let deleted = json!({"excluded": true});
    let key = |day: &str| format!("recurrenceOverrides/{day}T10:00:00");
    let [own, first, next] = ["2026-12-31", "2027-01-01", "2027-01-02"].map(key);
    let next_deleted = json!({"2027-01-02T10:00:00": deleted});
    for (day, patch, count, overrides) in [
        (PLAIN, json!({&first: deleted}), 2, &Value::Null),
        (CHANGED, json!({&own: deleted}), 3, &Value::Null),
        (
            PLAIN,
            json!({&first: deleted, &next: deleted}),
            2,
            &next_deleted,
        ),
        (PLAIN, json!({"recurrenceRule": weekly}), 2, &Value::Null),
        (PLAIN, json!({"recurrenceRule/count": 2}), 2, &Value::Null),
        (
            PLAIN,
            json!({"start": "2026-12-28T14:00:00"}),
            2,
            &Value::Null,
        ),
    ] {
        for online in [true, false] {
            let how = Save {
                day,
                online,
                scope: FUTURE,
            };
            let mut patch = patch.clone();
            patch["description"] = json!("New");
            patch["locations/l1/name"] = json!("Room 2");
            let which = format!("{how:?} {patch}");
            let [first, later] = &save(how, false, &patch, new_title)[..] else {
                panic!("not two events: {which}");
            };
            assert_eq!(first["title"], "Team", "{which}");
            assert_eq!(later["title"], "Chess", "{which}");
            assert_eq!(later["description"], "New", "{which}");
            assert_eq!(later["locations"][0]["name"], "Room 2", "{which}");
            let start = later["start"].as_str().unwrap().replace('-', "");
            let hour = if patch.get("start").is_some() { 14 } else { 10 };
            assert_eq!(start, format!("{day}T{hour}:00:00"), "{which}");
            let rule = &later["recurrenceRule"];
            let expected = (&json!("daily"), &json!(count));
            assert_eq!((&rule["frequency"], &rule["count"]), expected, "{which}");
            assert_eq!(&later["recurrenceOverrides"], overrides, "{which}");
        }
    }
}

/// The user does not change the title that only the edited occurrence has. The server does not have
/// the occurrence any more.
#[test]
fn the_later_occurrences_keep_the_own_title_of_a_deleted_one() {
    let how = Save {
        day: CHANGED,
        online: true,
        scope: FUTURE,
    };
    let patch = json!({
        "recurrenceOverrides/2026-12-31T10:00:00": {"excluded": true},
        "locations/l1/name": "Room 2",
    });
    let new_text = |text: &str| text.replace("DESCRIPTION:Old\r", "DESCRIPTION:Mine\r");
    let events = save(how, false, &patch, new_text);
    let later = &events[1];
    let shown = [
        &later["title"],
        &later["description"],
        &later["locations"][0]["name"],
    ];
    assert_eq!(shown, ["Run", "Mine", "Room 2"]);
}

/// Evolution gives the time of an occurrence in UTC, and the row of a changed one has the local
/// time of the series.
#[test]
fn the_later_occurrences_keep_a_change_of_the_edited_one_in_a_time_zone() {
    for online in [true, false] {
        let (fixture, id) = with_series();
        let account = fixture.server.account_id();
        let update = |patch| {
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
        };
        update(json!({"timeZone": "Europe/Berlin"}));
        let open = fixture.editor(PLAIN);
        let open = open.replace(":20270101T100000Z", ":20270101T090000Z");
        update(json!({"recurrenceOverrides/2027-01-01T10:00:00": {"title": "Own"}}));

        fixture.set_online(online);
        let edited = open.replace("DESCRIPTION:Old\r", "DESCRIPTION:Mine\r");
        fixture.save(&edited, Some(FUTURE)).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();

        let events = fixture.events();
        let shown = events
            .iter()
            .map(|event| [&event["title"], &event["description"]].map(|text| text.as_str()));
        let expected = [["Team", "Old"], ["Own", "Mine"]].map(|event| event.map(Some));
        assert_eq!(shown.collect::<Vec<_>>(), expected, "online: {online}");
    }
}

/// An offline change after the editor opened is no change of another client, but it also stays.
#[test]
fn the_later_occurrences_keep_an_offline_change_of_the_user() {
    for reopened in [false, true] {
        let (fixture, _) = with_series();
        let mut open = fixture.editor(PLAIN);
        fixture.set_online(false);
        let rows = fixture.backend.cached_components();
        let series = rows.values().find(|row| row.contains("RRULE")).unwrap();
        let title = series.replace("SUMMARY:Team\r", "SUMMARY:Board\r");
        fixture.modify_all(&title).unwrap();
        if reopened {
            // The user takes the title back for the later occurrences.
            open = fixture
                .editor(PLAIN)
                .replace("SUMMARY:Board\r", "SUMMARY:Team\r");
        }
        let edited = open.replace("DESCRIPTION:Old\r", "DESCRIPTION:Mine\r");
        fixture.save(&edited, Some(FUTURE)).unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let events = fixture.events();
        let shown = events
            .iter()
            .map(|event| [&event["title"], &event["description"]].map(|text| text.as_str()));
        let title = if reopened { "Team" } else { "Board" };
        let expected = [["Board", "Old"], [title, "Mine"]].map(|event| event.map(Some));
        assert_eq!(shown.collect::<Vec<_>>(), expected, "reopened: {reopened}");
    }
}

/// The editor was open during the upload of an offline change of the title.
#[test]
fn the_user_can_take_back_a_title_after_its_upload() {
    for count in [6, 9] {
        let (fixture, id) = with_series();
        fixture.set_online(false);
        let rows = fixture.backend.cached_components();
        let series = rows.values().find(|row| row.contains("RRULE")).unwrap();
        let title = series.replace("SUMMARY:Team\r", "SUMMARY:Board\r");
        fixture.modify_all(&title).unwrap();
        let open = fixture.editor(PLAIN);
        fixture.set_online(true);
        fixture.upload_and_refresh();
        if count != 6 {
            let account = fixture.server.account_id();
            let patch = json!({"recurrenceRule/count": count});
            fixture.client.event_update(&account, &id, patch).unwrap();
            fixture.upload_and_refresh();
        }
        let edited = open.replace("SUMMARY:Board\r", "SUMMARY:Team\r");
        fixture.save(&edited, Some(FUTURE)).unwrap();
        let events = fixture.events();
        let shown = events.iter().map(|event| {
            let count = event["recurrenceRule"]["count"].as_i64();
            (event["title"].as_str().unwrap(), count.unwrap())
        });
        let expected = [("Board", 4), ("Team", count - 4)];
        assert_eq!(shown.collect::<Vec<_>>(), expected);
    }
}
