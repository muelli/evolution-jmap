// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Live probe of `Principal/getAvailability` (draft-ietf-jmap-calendars section 2.2) against a real server.
// Verifies whether the deployment implements the method and matches expected field names.
// `Client::single_call` prints raw JSON before testing the typed wrapper.
//
// Usage:
//   cargo run -p evolution-jmap-client --example principals-availability-probe -- \
//       <origin> <user> <password>
// e.g.
//   ... -- http://stalwart-1....internal:8080 agent1@agent-avail-probe.test '...'

use jmap_client::{Client, Credentials};
use jmap_proto::calendars::CalendarEvent;
use jmap_proto::principals::PrincipalQueryFilter;
use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CORE, CAPABILITY_PRINCIPALS};
use serde_json::json;

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(origin), Some(user), Some(password)) = (args.next(), args.next(), args.next()) else {
        eprintln!("usage: principals-availability-probe <origin> <user> <password>");
        std::process::exit(2);
    };

    let client = Client::builder()
        .rebase_urls_to_origin(true)
        .connect(&origin, Credentials::basic(user.clone(), password))
        .expect("connect");
    let session = client.session();
    println!(
        "session capabilities: {}",
        session
            .capabilities
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );

    if !session.capabilities.contains_key(CAPABILITY_PRINCIPALS) {
        println!("NOT SUPPORTED: server does not advertise {CAPABILITY_PRINCIPALS}");
        return;
    }
    if !session.capabilities.contains_key(CAPABILITY_CALENDARS) {
        println!("NOTE: server does not advertise {CAPABILITY_CALENDARS} at all");
    }

    println!("apiUrl = {}", session.api_url);

    let account_id = client
        .primary_account(CAPABILITY_PRINCIPALS)
        .or_else(|_| client.primary_account(CAPABILITY_CORE))
        .expect("an account for the principals or core capability");
    println!("account_id = {account_id}");

    // Resolves the current user principal by email address.
    let ids = client
        .principal_query(&account_id, PrincipalQueryFilter::email(&user))
        .expect("Principal/query");
    println!("Principal/query({user}) -> {ids:?}");
    let principal_id = ids.into_iter().next().or_else(|| {
        session
            .accounts
            .get(&account_id)
            .and_then(|acct| acct.account_capabilities.get(CAPABILITY_PRINCIPALS))
            .and_then(|cap| cap.get("currentUserPrincipalId"))
            .and_then(|id| id.as_str())
            .map(jmap_proto::Id::from)
    });
    let Some(principal_id) = principal_id else {
        println!("NOT FOUND: no principal resolves for {user}");
        return;
    };

    // Prints the raw `Principal/get` response to verify field names.
    let get_args = client
        .single_call(
            &[CAPABILITY_CORE, CAPABILITY_PRINCIPALS],
            "Principal/get",
            &json!({ "accountId": account_id, "ids": [principal_id] }),
        )
        .expect("Principal/get");
    println!(
        "Principal/get raw response:\n{}",
        serde_json::to_string_pretty(&get_args).unwrap()
    );

    // Creates a busy event so `getAvailability` returns non-empty periods.
    let calendar_id = client
        .calendars(&account_id)
        .expect("Calendar/get")
        .into_iter()
        .next()
        .and_then(|calendar| calendar.id)
        .expect("account needs a default calendar");
    let event = CalendarEvent::simple(
        calendar_id,
        "agent-avail-probe busy slot",
        "2026-01-01T10:00:00",
        "PT1H",
    );
    let created = client
        .event_create(&account_id, &event)
        .expect("event_create");
    println!("created event id = {:?}", created.id);

    // Prints the raw `Principal/getAvailability` response.
    let availability_args = client.single_call(
        &[CAPABILITY_CORE, CAPABILITY_PRINCIPALS, CAPABILITY_CALENDARS],
        "Principal/getAvailability",
        &json!({
            "accountId": account_id,
            "id": principal_id,
            "utcStart": "2026-01-01T00:00:00Z",
            "utcEnd": "2026-01-02T00:00:00Z",
            "showDetails": true,
        }),
    );
    match availability_args {
        Ok(value) => println!(
            "Principal/getAvailability raw response:\n{}",
            serde_json::to_string_pretty(&value).unwrap()
        ),
        Err(error) => println!("Principal/getAvailability FAILED: {error}"),
    }

    // Calls the typed wrapper to verify response deserialization.
    match client.get_availability(
        &account_id,
        &principal_id,
        "2026-01-01T00:00:00Z",
        "2026-01-02T00:00:00Z",
        true,
    ) {
        Ok(periods) => println!("typed get_availability() -> {periods:?}"),
        Err(error) => println!("typed get_availability() FAILED: {error}"),
    }

    if let Some(id) = created.id {
        client
            .event_destroy(&account_id, &id)
            .expect("event_destroy (cleanup)");
        println!("cleaned up probe event {id}");
    }
}
