// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save reads the stored event in the request of the write (RFC 8620 §3.7), so it does not wait
//! for the server one more time.

use jmap_cal_sync::CalSync;
use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};

const NEW_EVENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:20260808T101500Z-4711-1000-1-0@localhost\r\n\
SUMMARY:Planning\r\n\
DTSTART;TZID=Europe/Berlin:20260115T130000\r\n\
DURATION:PT90M\r\n\
BEGIN:VALARM\r\n\
UID:reminder-1\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:Bring the plan\r\n\
TRIGGER:-PT15M\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

struct Fixture {
    server: MockServer,
    sync: CalSync,
}

fn fixture(server: MockServerBuilder) -> Fixture {
    let server = server.start();
    let account_id = server.account_id();
    let calendar = server.with_account_mut(account_id.clone(), |account| {
        account.seed_calendar("Personal", true)
    });
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    Fixture {
        sync: CalSync::new(client, account_id, calendar),
        server,
    }
}

impl Fixture {
    /// The number of requests that `action` sends, with its result.
    fn count<T>(&self, action: impl FnOnce(&CalSync) -> T) -> (usize, T) {
        let before = self.server.api_requests();
        let result = action(&self.sync);
        (self.server.api_requests() - before, result)
    }
}

/// Stalwart sends the text of a reminder only to a get that names it.
#[test]
fn a_new_event_is_stored_and_read_with_its_reminder_text_in_one_request() {
    let fixture = fixture(
        MockServer::builder()
            .terse_calendar_event_create()
            .alert_ical_only_when_named(),
    );

    let (requests, saved) = fixture.count(|sync| sync.save_component(NEW_EVENT, None).unwrap());

    // The first request looks for an event with this `UID`.
    assert_eq!(requests, 2);
    assert!(
        saved.icalendar.contains("DESCRIPTION:Bring the plan"),
        "{}",
        saved.icalendar
    );
    let loaded = fixture.sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
    assert_eq!(saved.revision, loaded.revision);
}

#[test]
fn a_changed_event_is_stored_and_read_in_one_request() {
    let fixture = fixture(MockServer::builder());
    let no_reminder: String = {
        let (head, rest) = NEW_EVENT.split_once("BEGIN:VALARM").unwrap();
        let (_, tail) = rest.split_once("END:VALARM\r\n").unwrap();
        format!("{head}{tail}")
    };
    let saved = fixture.sync.save_component(&no_reminder, None).unwrap();
    let edited = saved.icalendar.replace("Planning", "Review");

    let (requests, changed) =
        fixture.count(|sync| sync.save_component(&edited, Some(&saved.uid)).unwrap());

    // The first request reads the event that the patch is for.
    assert_eq!(requests, 2);
    assert!(changed.icalendar.contains("SUMMARY:Review"));
    assert_eq!(
        changed.revision,
        fixture.sync.load_component(&saved.uid).unwrap().revision
    );
}

#[test]
fn a_server_that_takes_one_call_in_a_request_gets_the_reads_on_their_own() {
    let fixture = fixture(MockServer::builder().calls_in_request(1));

    let saved = fixture.sync.save_component(NEW_EVENT, None).unwrap();

    assert!(saved.icalendar.contains("SUMMARY:Planning"));
}

/// A server with no scheduling refuses `sendSchedulingMessages: false`. The second try also reads.
#[test]
fn a_server_without_scheduling_stores_and_reads_a_new_event() {
    let fixture = fixture(MockServer::builder().without_scheduling());

    let first = fixture.sync.save_component(NEW_EVENT, None).unwrap();
    assert!(first.icalendar.contains("SUMMARY:Planning"));

    let second = NEW_EVENT.replace("4711", "4712");
    let (requests, _) = fixture.count(|sync| sync.save_component(&second, None).unwrap());
    assert_eq!(requests, 2);
}
