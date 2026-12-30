// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save of an event with a time zone of its own, as in an invitation from Exchange.
//!
//! JSCalendar 2.0 permits only IANA names, and Stalwart refuses any other name.

mod common;

use common::Fixture;
use jmap_cal_sync::{Base, CalSync, Itip, OnConflict};
use jmap_proto::Id;
use jmap_proto::session::CAPABILITY_CALENDARS;
use jmap_test_support::{connect_for_write, unique_suffix};
use serde_json::json;

const NAMES: [&str; 3] = ["Customized Time Zone", "/example.com/Office", "Office"];

/// The definition of the time zone `tzid`, with the rules of Berlin.
fn definition(tzid: &str) -> String {
    format!(
        "BEGIN:VTIMEZONE\r\nTZID:{tzid}\r\n\
         BEGIN:STANDARD\r\nDTSTART:16010101T030000\r\nTZOFFSETFROM:+0200\r\n\
         TZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=10\r\nEND:STANDARD\r\n\
         BEGIN:DAYLIGHT\r\nDTSTART:16010101T020000\r\nTZOFFSETFROM:+0100\r\n\
         TZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYDAY=-1SU;BYMONTH=3\r\nEND:DAYLIGHT\r\n\
         END:VTIMEZONE\r\n"
    )
}

fn event(tzid: &str, uid: &str, more: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}BEGIN:VEVENT\r\nUID:{uid}\r\nSUMMARY:Review\r\n\
         DTSTART;TZID=\"{tzid}\":20270715T090000\r\nDURATION:PT1H\r\n{more}END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        definition(tzid)
    )
}

fn save(sync: &CalSync, base: Option<&str>, text: &str, id: Option<&str>) -> String {
    let base = base.map(|icalendar| Base {
        icalendar,
        on_conflict: OnConflict::KeepServer,
    });
    let saved = sync.save_component_since(base, text, id, Itip::Suppress);
    saved.unwrap().uid
}

#[test]
fn a_new_event_with_an_own_time_zone_gets_an_iana_name() {
    for tzid in NAMES {
        for more in ["", "RRULE:FREQ=WEEKLY\r\n"] {
            let fixture = Fixture::start();
            let id = save(&fixture.sync(), None, &event(tzid, "review", more), None);
            let stored = fixture.event(&id.into());
            assert_eq!(
                stored.time_zone.as_deref(),
                Some("Europe/Budapest"),
                "{tzid}"
            );
            assert_eq!(stored.start.as_deref(), Some("2027-07-15T09:00:00"));
            assert_eq!(stored.time_zones, None);
        }
    }
}

#[test]
fn an_event_that_moves_into_an_own_time_zone_gets_an_iana_name() {
    for tzid in NAMES {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Review", "2027-07-15T07:00:00");
        let sync = fixture.sync();
        let base = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = event(tzid, id.as_str(), "");
        save(&sync, Some(&base), &edited, Some(id.as_str()));
        let stored = fixture.event(&id);
        assert_eq!(
            stored.time_zone.as_deref(),
            Some("Europe/Budapest"),
            "{tzid}"
        );
        assert_eq!(stored.start.as_deref(), Some("2027-07-15T09:00:00"));
        assert_eq!(stored.time_zones, None);
    }
}

/// An older server can have such an event. A new title does not change its time zone.
#[test]
fn a_stored_own_time_zone_stays_after_a_different_edit() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Review", "2027-07-15T09:00:00");
    let zone = "/example.com/Office";
    let rules = json!([{"@type": "TimeZoneRule", "start": "1970-01-01T00:00:00",
        "offsetFrom": "+0100", "offsetTo": "+0100"}]);
    let zones = json!({zone: {"@type": "TimeZone", "tzId": zone, "standard": rules}});
    fixture.patch(&id, json!({"timeZone": zone, "timeZones": zones}));
    let sync = fixture.sync();
    let shown = sync.load_component(id.as_str()).unwrap().icalendar;
    assert!(shown.contains(zone), "{shown}");
    for (base, title) in [(Some(shown.as_str()), "One"), (None, "Two")] {
        let edited = shown.replace("SUMMARY:Review", &format!("SUMMARY:{title}"));
        save(&sync, base, &edited, Some(id.as_str()));
        let stored = fixture.event(&id);
        assert_eq!(stored.title.as_deref(), Some(title));
        assert_eq!(stored.time_zone.as_deref(), Some(zone));
        assert!(stored.time_zones.is_some());
    }
}

/// The server already has the invitation, in the time zone that the organizer or the server chose.
#[test]
fn a_received_message_keeps_an_equal_time_zone_of_the_server() {
    for tzid in NAMES {
        for more in ["", "RRULE:FREQ=WEEKLY\r\n"] {
            let fixture = Fixture::start();
            let id = fixture.seed(&fixture.ours, "Review", "2027-07-15T09:00:00");
            let mut held = json!({"uid": "review", "timeZone": "Europe/Berlin"});
            if !more.is_empty() {
                held["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
            }
            fixture.patch(&id, held);
            let text = event(tzid, "review", more).replace("SUMMARY:Review", "SUMMARY:Agenda");
            let received = Itip::Received { reply: true };
            let sync = fixture.sync();
            sync.save_component_since(None, &text, None, received)
                .unwrap();
            let stored = fixture.event(&id);
            assert_eq!(stored.title.as_deref(), Some("Agenda"));
            assert_eq!(stored.time_zone.as_deref(), Some("Europe/Berlin"), "{tzid}");
        }
    }
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn live_server_an_event_with_an_own_time_zone_can_be_saved() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client.primary_account(CAPABILITY_CALENDARS).unwrap();
    let calendars = client.calendars(&account_id).unwrap();
    let calendar_id = calendars[0].id.clone().unwrap();
    let sync = CalSync::new(client, account_id, calendar_id);
    for tzid in NAMES {
        let uid = format!("agent-own-zone-{}", unique_suffix());
        let id = save(&sync, None, &event(tzid, &uid, ""), None);
        let ids = [Id::from(id.as_str())];
        let stored = sync.client().event_get(sync.account_id(), &ids).unwrap();
        let zone = stored.list[0].time_zone.clone();
        sync.remove_component(&id).unwrap();
        assert_eq!(zone.as_deref(), Some("Europe/Budapest"), "{tzid}");
    }
}

/// The server kept its own name for an equal time zone, and the answer of the save was lost.
#[test]
fn a_save_with_an_equal_own_time_zone_is_found_after_a_lost_answer() {
    for tzid in NAMES {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Review", "2027-07-15T09:00:00");
        fixture.patch(&id, json!({"timeZone": "Europe/Berlin"}));
        let sync = fixture.sync();
        let base = sync.load_component(id.as_str()).unwrap().icalendar;
        let sent = event(tzid, id.as_str(), "").replace("SUMMARY:Review", "SUMMARY:Agenda");
        save(&sync, Some(&base), &sent, Some(id.as_str()));
        let landed = sync.version_after(id.as_str(), &base, &[sent]);
        let landed = landed.expect(tzid);
        assert!(landed.contains("SUMMARY:Agenda"), "{landed}");
        assert!(landed.contains("Europe/Berlin"), "{landed}");
    }
}

/// An occurrence can have a different time zone than its series.
#[test]
fn an_occurrence_keeps_an_equal_time_zone_of_the_server() {
    for tzid in NAMES {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Review", "2027-07-15T09:00:00");
        let moved = json!({"start": "2027-07-22T18:00:00", "timeZone": "Europe/Berlin"});
        let held = json!({
            "uid": "review",
            "timeZone": "America/New_York",
            "recurrenceRule": {"@type": "RecurrenceRule", "frequency": "weekly"},
            "recurrenceOverrides": {"2027-07-22T09:00:00": moved},
        });
        fixture.patch(&id, held);
        let sync = fixture.sync();
        let base = sync.load_component(id.as_str()).unwrap().icalendar;
        let edited = base
            .replace("TZID=Europe/Berlin", &format!("TZID=\"{tzid}\""))
            .replace("SUMMARY:Review", "SUMMARY:Agenda")
            .replacen("BEGIN:VEVENT", &(definition(tzid) + "BEGIN:VEVENT"), 1);
        assert!(
            edited.contains(&format!("DTSTART;TZID=\"{tzid}\"")),
            "{edited}"
        );
        save(&sync, Some(&base), &edited, Some(id.as_str()));
        let stored = serde_json::to_value(fixture.event(&id)).unwrap();
        assert_eq!(stored["title"], "Agenda");
        assert_eq!(
            stored["recurrenceOverrides"]["2027-07-22T09:00:00"]["timeZone"], "Europe/Berlin",
            "{tzid}"
        );
        let landed = sync.version_after(id.as_str(), &base, &[edited]);
        let landed = landed.expect(tzid);
        assert!(landed.contains("SUMMARY:Agenda"), "{landed}");
        assert!(landed.contains("DTSTART;TZID=Europe/Berlin"), "{landed}");
    }
}
