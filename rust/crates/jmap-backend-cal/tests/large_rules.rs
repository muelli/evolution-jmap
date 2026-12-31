// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An event whose rule has so many occurrences that EDS stops when it stores the event.

mod common;
#[path = "common/offline_upload.rs"]
mod offline_upload;

use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use offline_upload::Refuse;
use serde_json::{Value, json};

/// A server that takes each change.
#[derive(Clone, Default)]
struct NoFault;

impl Refuse for NoFault {
    fn answer(&self, _body: &[u8]) -> Option<(u16, Vec<u8>)> {
        None
    }
}

type Fixture = offline_upload::Fixture<NoFault>;

fn on_server(fixture: &Fixture, id: &Id) -> Value {
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.server.account_id()).unwrap();
    let mut events = account.calendar_events.iter();
    let event = events.find(|(one, _)| *one == id);
    serde_json::to_value(event.unwrap().1).unwrap()
}

/// The user sees the first occurrence, and a change of its title keeps the rule on the server.
#[test]
fn an_event_with_too_many_occurrences_shows_one_time() {
    let count = 250_000;
    let rule = json!({"@type": "RecurrenceRule", "frequency": "hourly", "count": count});
    for is_online in [true, false] {
        let fixture = Fixture::start();
        let start = "2026-12-28T10:00:00";
        let event = CalendarEvent::simple(fixture.calendar_id.clone(), "Often", start, "PT1H");
        let mut event = serde_json::to_value(event).unwrap();
        event["timeZone"] = json!("Europe/Berlin");
        event["recurrenceRule"] = rule.clone();
        let id = fixture.create(&serde_json::from_value(event).unwrap());
        fixture.upload_and_refresh();

        let rows = fixture.backend.cached_components();
        let row = rows
            .into_values()
            .next()
            .expect("the event is in the calendar");
        assert!(!row.contains("RRULE"), "{row}");

        fixture.set_online(is_online);
        fixture
            .modify_all(&row.replace("SUMMARY:Often", "SUMMARY:Renamed"))
            .unwrap();
        fixture.set_online(true);
        fixture.upload_and_refresh();
        let event = on_server(&fixture, &id);
        assert_eq!(event["title"], "Renamed");
        assert_eq!(event["recurrenceRule"]["count"], json!(count), "{event}");
    }
}
