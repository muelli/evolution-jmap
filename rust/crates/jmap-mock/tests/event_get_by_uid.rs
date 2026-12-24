// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The answer of `CalendarEvent/get` to the `uid` of an event in place of its id.

use jmap_client::{Client, Credentials};
use jmap_mock::{MockServer, MockServerBuilder};
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::request::Invocation;
use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CORE};
use serde_json::{Value, json};

/// The ids in `list` and `notFound` of a get for an event uid and an unknown event id.
fn answered(builder: MockServerBuilder) -> (Vec<Value>, Value) {
    let server = builder.with_websocket().start();
    let account_id = server.account_id();
    let calendar = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_calendar("Personal", true)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let mut event = CalendarEvent::simple(calendar, "Standup", "2026-01-15T09:00:00", "PT1H");
    event.uid = Some("standup@example.org".to_owned());
    client.event_create(&account_id, &event).unwrap();

    let arguments = json!({"accountId": account_id, "ids": ["standup@example.org", "CE99"]});
    let call = Invocation::new("CalendarEvent/get", &arguments, "c0").unwrap();
    // The WebSocket gives the answer as the server sent it.
    let socket = client.connect_websocket().unwrap();
    let mut answers = socket
        .call([CAPABILITY_CORE, CAPABILITY_CALENDARS], [call])
        .unwrap();
    let mut answer = answers.remove(0).arguments;
    let list = answer["list"].as_array().unwrap().iter();
    let list = list.map(|event| event["id"].clone()).collect();
    (list, answer["notFound"].take())
}

#[test]
fn a_uid_is_not_found_by_default() {
    let not_found = json!(["standup@example.org", "CE99"]);
    assert_eq!(answered(MockServer::builder()), (vec![], not_found));
}

#[test]
fn an_id_that_no_event_can_have_is_left_out_as_stalwart_does() {
    let builder = MockServer::builder().event_get_omits_foreign_ids();
    assert_eq!(answered(builder), (vec![], json!(["CE99"])));
}

#[test]
fn a_uid_gives_the_event_under_its_own_id_as_cyrus_does() {
    let builder = MockServer::builder().event_get_finds_uids();
    assert_eq!(answered(builder), (vec![json!("CE1")], json!(["CE99"])));
}
