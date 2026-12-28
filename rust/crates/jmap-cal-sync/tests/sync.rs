// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests the read side of the calendar backend against a live mock server, not a
//! fixture: the list of events, one event as iCalendar, and the changes.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use jmap_cal_sync::{CalSync, SyncError};
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::json;

#[test]
fn list_existing_returns_only_the_events_in_this_calendar() {
    let fixture = Fixture::start();
    let mine = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.seed(&fixture.theirs, "Their offsite", "2026-01-15T10:00:00");

    let (state, events) = fixture.sync().list_existing().unwrap();

    assert_eq!(events.len(), 1, "the other calendar must not leak in");
    assert_eq!(events[0].uid, mine.to_string());
    assert!(events[0].icalendar.contains("SUMMARY:Standup"));
    assert!(events[0].icalendar.contains("BEGIN:VEVENT"));
    assert!(!events[0].revision.is_empty());
    assert!(!state.as_str().is_empty());
}

#[test]
fn list_existing_on_an_empty_calendar_still_yields_a_state() {
    let fixture = Fixture::start();
    fixture.seed(&fixture.theirs, "Their offsite", "2026-01-15T10:00:00");

    let (state, events) = fixture.sync().list_existing().unwrap();

    assert!(events.is_empty());
    assert!(!state.as_str().is_empty());
}

#[test]
fn list_existing_reads_the_state_before_the_query() {
    // An event created between the query and the id fetch would carry a
    // state from after itself, and never be reported by a later
    // `get_changes`. The state must come from a `CalendarEvent/get` asked
    // before the query, not from the id-driven `CalendarEvent/get` after it.
    let fixture = Fixture::start();
    fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");

    let asked = fixture.server.method_calls().len();
    fixture.sync().list_existing().unwrap();
    let calls = fixture.server.method_calls().split_off(asked);

    assert_eq!(
        calls.first().map(String::as_str),
        Some("CalendarEvent/get"),
        "the state must be read before the query: {calls:?}"
    );
}

#[test]
fn a_capped_query_still_lists_every_event() {
    let fixture = Fixture::start_with(MockServer::builder().query_page_size(2));
    let mut seeded: Vec<String> = (1..=5)
        .map(|day| {
            let start = format!("2026-01-{day:02}T09:00:00");
            fixture.seed(&fixture.ours, "Standup", &start).to_string()
        })
        .collect();
    fixture.seed(&fixture.theirs, "Their offsite", "2026-01-15T10:00:00");

    let (_, events) = fixture.sync().list_existing().unwrap();

    // EDS removes from its cache each event that the list does not have.
    let mut listed: Vec<String> = events.into_iter().map(|event| event.uid).collect();
    listed.sort();
    seeded.sort();
    assert_eq!(listed, seeded);
}

#[test]
fn a_query_that_drops_events_without_a_limit_fails_the_list() {
    let fixture = Fixture::start_with(MockServer::builder().query_page_size(2).query_hides_limit());
    for day in 1..=3 {
        fixture.seed(
            &fixture.ours,
            "Standup",
            &format!("2026-01-{day:02}T09:00:00"),
        );
    }

    let error = fixture.sync().list_existing().unwrap_err();

    assert!(
        matches!(&error, SyncError::Client(jmap_client::Error::Protocol(_))),
        "{error:?}"
    );
}

#[test]
fn the_revision_tracks_the_mapped_content_and_nothing_else() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let before = sync.load_component(id.as_str()).unwrap().revision;

    // The iCalendar mapping drops this property. EDS cannot see it change, so a
    // new download of each event would be unnecessary work. (`useDefaultAlerts` is
    // not an example: it controls if the reminders are shown.)
    fixture.patch(&id, json!({"mayInviteSelf": true}));
    assert_eq!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The sequence goes to the component as SEQUENCE.
    fixture.patch(&id, json!({"sequence": 3}));
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);
    let before = sync.load_component(id.as_str()).unwrap().revision;

    fixture.patch(&id, json!({"title": "Standup (short)"}));
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The place goes to the component as LOCATION, so it must change the revision.
    // If not, Evolution continues to show the old room.
    let before = sync.load_component(id.as_str()).unwrap().revision;
    fixture.patch(
        &id,
        json!({"locations": {"l1": {"@type": "Location", "name": "Room 3"}}}),
    );
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The same for the tags (CATEGORIES): a tag added on the server must show in
    // Evolution's category list.
    let before = sync.load_component(id.as_str()).unwrap().revision;
    fixture.patch(&id, json!({"keywords": {"offsite": true}}));
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The same for the priority (PRIORITY).
    let before = sync.load_component(id.as_str()).unwrap().revision;
    fixture.patch(&id, json!({"priority": 1}));
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The same for the privacy (CLASS). Here an old revision is a confidentiality
    // problem: Evolution would continue to show and offer for editing an event
    // that the server made private.
    let before = sync.load_component(id.as_str()).unwrap().revision;
    fixture.patch(&id, json!({"privacy": "private"}));
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);

    // The same for the reminders (VALARM). This is the first mapped child
    // component, so a revision from the properties only would not see it. The
    // user would then get no reminder, but other clients give one.
    let before = sync.load_component(id.as_str()).unwrap().revision;
    fixture.patch(
        &id,
        json!({"alerts": {"k1": {
            "@type": "Alert",
            "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
            "action": "display",
        }}}),
    );
    assert_ne!(sync.load_component(id.as_str()).unwrap().revision, before);
}

#[test]
fn load_component_reports_an_unknown_identifier_as_not_found() {
    let fixture = Fixture::start();
    let error = fixture.sync().load_component("no-such-event").unwrap_err();

    assert!(
        matches!(&error, jmap_cal_sync::SyncError::NotFound(uid) if uid == "no-such-event"),
        "{error:?}"
    );
}

#[test]
fn load_component_reports_a_matched_event_without_an_id_as_a_protocol_violation() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.strip_id(&id);

    let error = fixture.sync().load_component(id.as_str()).unwrap_err();

    assert!(
        matches!(&error, jmap_cal_sync::SyncError::Client(jmap_client::Error::Protocol(message)) if message.contains("without an id")),
        "{error:?}"
    );
}

#[test]
fn list_existing_leaves_out_a_matched_event_without_an_id_and_asks_for_it_again() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.strip_id(&id);

    let (tag, events) = fixture.sync().list_existing().unwrap();

    assert!(events.is_empty(), "{events:?}");
    let retry = jmap_object_sync::SyncTag::parse(&tag).retry;
    assert_eq!(retry, [id].into());
}

#[test]
fn get_changes_reports_creations_updates_and_destructions() {
    let fixture = Fixture::start();
    // Create this event before the window. An event that is created *and*
    // destroyed in one window is in neither list, so it cannot test a destruction.
    let doomed = fixture.seed(&fixture.ours, "Cancelled offsite", "2026-01-16T09:00:00");
    let edited = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    let created = fixture.seed(&fixture.ours, "Retro", "2026-01-17T15:00:00");
    fixture.patch(&edited, json!({"title": "Standup (short)"}));
    sync.remove_component(doomed.as_str()).unwrap();

    let changes = sync.get_changes(&state).unwrap();

    let mut changed: Vec<&str> = changes.changed.iter().map(|c| c.uid.as_str()).collect();
    changed.sort_unstable();
    let mut expected = vec![created.as_str(), edited.as_str()];
    expected.sort_unstable();
    assert_eq!(changed, expected);
    assert!(
        changes
            .changed
            .iter()
            .any(|c| c.icalendar.contains("SUMMARY:Standup (short)")),
        "the changed event is rendered, not just named"
    );
    assert_eq!(changes.removed, vec![doomed.to_string()]);
    assert_ne!(changes.new_state, state);

    // Nothing changed since, so the next delta is empty.
    let quiet = sync.get_changes(&changes.new_state).unwrap();
    assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
}

#[test]
fn get_changes_ignores_events_in_another_calendar() {
    let fixture = Fixture::start();
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.seed(&fixture.theirs, "Their offsite", "2026-01-15T10:00:00");

    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty(), "{:?}", changes.changed);
    assert!(changes.removed.is_empty(), "{:?}", changes.removed);
}

#[test]
fn an_event_moved_to_another_calendar_is_reported_as_removed() {
    let fixture = Fixture::start();
    let moved = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.patch(
        &moved,
        json!({"calendarIds": {fixture.theirs.to_string(): true}}),
    );

    // The server reports an update, not a destruction. If the sync reported it as
    // changed, the calendar would show an appointment that it does not contain.
    let changes = sync.get_changes(&state).unwrap();
    assert!(changes.changed.is_empty(), "{:?}", changes.changed);
    assert_eq!(changes.removed, vec![moved.to_string()]);
}

/// A server that states non-membership with a `false` entry, and does not omit the
/// key, violates the set semantics of `calendarIds` (RFC 8620 §1.5). The
/// `messages_since` of `jmap-mail-sync` also refuses this incorrect shape. This
/// crate has no basis to read the entry as absence. Thus it must refuse it and not
/// report that the event left the calendar.
#[test]
fn get_changes_refuses_a_false_valued_calendar_entry() {
    let fixture = Fixture::start();
    let flagged = fixture.seed(
        &fixture.ours,
        "Still here, allegedly not",
        "2026-01-15T09:00:00",
    );
    let sync = fixture.sync();
    let (state, _) = sync.list_existing().unwrap();

    fixture.set_calendar_ids(&flagged, BTreeMap::from([(fixture.ours.clone(), false)]));

    let error = sync
        .get_changes(&state)
        .expect_err("a false-valued calendarIds entry must not be guessed at");
    match error {
        jmap_cal_sync::SyncError::Client(jmap_client::Error::Protocol(message)) => {
            assert!(
                message.contains("false-valued"),
                "expected a message naming the false-valued entry, got: {message}"
            );
        }
        other => panic!("expected a protocol error, got {other:?}"),
    }
}

#[test]
fn remove_component_destroys_the_event() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();

    sync.remove_component(id.as_str()).unwrap();

    assert!(sync.list_existing().unwrap().1.is_empty());
    assert!(
        fixture
            .client()
            .event_get(&fixture.account_id, std::slice::from_ref(&id))
            .unwrap()
            .list
            .is_empty(),
        "the event is still on the server"
    );
}

/// RFC 8620 5.3: a destroy of an event that another client deleted gets
/// `notFound`. The event is gone, as the user wanted. An error here stops
/// the offline upload of EDS, which skips only OBJECT_NOT_FOUND.
#[test]
fn removing_an_event_that_is_already_gone_succeeds() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    fixture
        .client()
        .event_destroy(&fixture.account_id, &id)
        .unwrap();

    sync.remove_component(id.as_str()).unwrap();
    sync.remove_component_with(id.as_str(), jmap_cal_sync::Itip::Suppress)
        .unwrap();
    sync.with_server_scheduling(true)
        .remove_component_with(id.as_str(), jmap_cal_sync::Itip::Suppress)
        .unwrap();
}

/// A delete in one calendar takes the event out of that calendar only. The
/// other calendar keeps it.
#[test]
fn removing_an_event_that_is_also_in_another_calendar_keeps_it_there() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({"calendarIds": {fixture.ours.to_string(): true, fixture.theirs.to_string(): true}}),
    );
    let sync = fixture.sync();

    sync.remove_component(id.as_str()).unwrap();

    assert_eq!(
        fixture.event(&id).calendar_ids,
        Some(BTreeMap::from([(fixture.theirs.clone(), true)])),
        "the delete in one calendar destroyed the event in the other"
    );
    assert!(sync.list_existing().unwrap().1.is_empty());
}

/// An event of another organizer that is in both calendars of `fixture`.
fn invited_in_both(fixture: &Fixture) -> Id {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "calendarIds": {fixture.ours.to_string(): true, fixture.theirs.to_string(): true},
            "organizerCalendarAddress": "mailto:vera@example.com",
        }),
    );
    id
}

#[test]
fn a_cancelled_event_goes_out_of_each_calendar() {
    let fixture = Fixture::start();
    let id = invited_in_both(&fixture);

    fixture.sync().remove_cancelled(id.as_str()).unwrap();

    let left = fixture
        .client()
        .event_get(&fixture.account_id, &[id])
        .unwrap()
        .list;
    assert!(left.is_empty(), "a calendar kept the meeting: {left:?}");
}

/// A server that answers each destroy of an event with a `SetError` of `kind`.
struct RefusesDestroy {
    inner: UreqTransport,
    kind: &'static str,
}

impl Transport for RefusesDestroy {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body = request.body.map(String::from_utf8_lossy);
        let call = body.and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok());
        let refused = call
            .as_ref()
            .map(|call| &call["methodCalls"][0])
            .filter(|call| call[0] == "CalendarEvent/set" && call[1]["destroy"].is_array());
        let Some(refused) = refused else {
            return self.inner.execute(request);
        };
        let id = refused[1]["destroy"][0].as_str().unwrap();
        let answer = json!({
            "sessionState": "1",
            "methodResponses": [["CalendarEvent/set", {
                "accountId": refused[1]["accountId"],
                "newState": "1",
                "notDestroyed": {id: {"type": self.kind}},
            }, refused[2]]],
        });
        let mut response = self.inner.execute(HttpRequest {
            body: Some(br#"{"using":["urn:ietf:params:jmap:core"],"methodCalls":[]}"#),
            ..request
        })?;
        response.body = serde_json::to_vec(&answer).unwrap();
        Ok(response)
    }
}

/// Removes a cancelled event that is in both calendars. The server refuses the
/// destroy with `kind`. Returns the result and the calendars that are left.
fn cancel_with_refused_destroy(
    kind: &'static str,
) -> (Fixture, Result<(), SyncError>, BTreeMap<Id, bool>) {
    let fixture = Fixture::start();
    let id = invited_in_both(&fixture);
    let transport = RefusesDestroy {
        inner: UreqTransport::default(),
        kind,
    };
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = CalSync::new(client, fixture.account_id.clone(), fixture.ours.clone());
    let result = sync.remove_cancelled(id.as_str());
    let left = fixture.event(&id).calendar_ids.unwrap();
    (fixture, result, left)
}

/// The user may not change the other calendar, for example a shared one.
#[test]
fn a_cancelled_event_that_must_stay_in_another_calendar_goes_out_of_this_one() {
    let (fixture, result, left) = cancel_with_refused_destroy("forbidden");

    result.unwrap();
    assert_eq!(left, BTreeMap::from([(fixture.theirs.clone(), true)]));
}

#[test]
fn a_cancelled_event_stays_when_the_server_refuses_for_another_reason() {
    let (_, result, left) = cancel_with_refused_destroy("rateLimit");

    assert!(matches!(result, Err(SyncError::Client(_))), "{result:?}");
    assert_eq!(left.len(), 2);
}

/// Another client moved the event to a different calendar before the delete
/// arrived. The delete must not destroy it there.
#[test]
fn removing_an_event_that_another_client_moved_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    fixture.patch(
        &id,
        json!({"calendarIds": {fixture.theirs.to_string(): true}}),
    );

    let asked = fixture.server.method_calls().len();
    sync.remove_component(id.as_str()).unwrap();
    let calls = fixture.server.method_calls().split_off(asked);

    assert_eq!(
        fixture.event(&id).calendar_ids,
        Some(BTreeMap::from([(fixture.theirs.clone(), true)])),
        "the delete destroyed an event of another calendar"
    );
    assert!(
        !calls.iter().any(|call| call == "CalendarEvent/set"),
        "the event is not in this calendar, so nothing is written: {calls:?}"
    );
}

/// Another client takes the event out of the other calendar after the read
/// and before the patch. The server refuses an event with no calendar, so the
/// delete reads again and destroys the event.
#[test]
fn removing_an_event_that_another_client_takes_out_of_the_other_calendar_destroys_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({"calendarIds": {fixture.ours.to_string(): true, fixture.theirs.to_string(): true}}),
    );
    let sync = fixture.sync();

    let hold = fixture.server.hold_next_method("CalendarEvent/set");
    let removed = std::thread::scope(|scope| {
        let remove = scope.spawn(|| sync.remove_component(id.as_str()));
        hold.wait_until_held(std::time::Duration::from_secs(10));
        fixture.patch(
            &id,
            json!({ format!("calendarIds/{}", fixture.theirs): null }),
        );
        hold.release();
        remove.join().unwrap()
    });

    removed.expect("the delete must succeed");
    assert!(
        fixture
            .client()
            .event_get(&fixture.account_id, std::slice::from_ref(&id))
            .unwrap()
            .list
            .is_empty(),
        "the event is still on the server"
    );
}

/// The server refuses the patch for another reason, and the
/// second read fails. The event stays in the other calendar.
#[test]
fn a_failed_read_after_another_refusal_keeps_the_event_in_the_other_calendar() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(
        &id,
        json!({
            "calendarIds": {fixture.ours.to_string(): true, fixture.theirs.to_string(): true},
            "participants": {"p0": {
                "@type": "Participant",
                "name": "Guest",
                "calendarAddress": "mailto:guest@example.com",
                "roles": {"attendee": true},
            }},
        }),
    );
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_max_participants_per_event = Some(0);
    let sync = fixture.sync();

    let hold = fixture.server.hold_next_method("CalendarEvent/set");
    let removed = std::thread::scope(|scope| {
        let remove = scope.spawn(|| sync.remove_component(id.as_str()));
        hold.wait_until_held(std::time::Duration::from_secs(10));
        fixture
            .server
            .fail_next_method_with_status("CalendarEvent/get", 500);
        hold.release();
        remove.join().unwrap()
    });

    assert!(removed.is_err(), "the delete must report the refusal");
    // The old code leaves the simulated failure unused: read twice.
    let get = || {
        fixture
            .client()
            .event_get(&fixture.account_id, std::slice::from_ref(&id))
    };
    let left = get().or_else(|_| get()).unwrap().list;
    assert!(
        !left.is_empty(),
        "the event was destroyed, but the other calendar still held it"
    );
}

/// A `false` entry names no calendar that holds the event (RFC 8620 1.5 has
/// only `true` values). The delete destroys the event.
#[test]
fn removing_an_event_whose_other_calendar_entry_is_false_destroys_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.set_calendar_ids(
        &id,
        BTreeMap::from([
            (fixture.ours.clone(), true),
            (fixture.theirs.clone(), false),
        ]),
    );
    let sync = fixture.sync();

    sync.remove_component(id.as_str()).unwrap();

    assert!(
        fixture
            .client()
            .event_get(&fixture.account_id, std::slice::from_ref(&id))
            .unwrap()
            .list
            .is_empty(),
        "the event is still on the server"
    );
}

/// Another client adds the event to a second calendar after the delete read
/// it. The delete must not destroy it there.
#[test]
fn removing_an_event_that_another_client_adds_to_a_calendar_during_the_delete_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let hold = fixture
        .server
        .hold_next_method_at("CalendarEvent/get", jmap_mock::HoldPoint::BeforeResponse);

    std::thread::scope(|scope| {
        let removed = scope.spawn(|| sync.remove_component(id.as_str()));
        hold.wait_until_held(std::time::Duration::from_secs(10));
        fixture.patch(
            &id,
            json!({ format!("calendarIds/{}", fixture.theirs): true }),
        );
        hold.release();
        removed.join().unwrap().expect("the delete must succeed");
    });

    assert_eq!(
        fixture.event(&id).calendar_ids,
        Some(BTreeMap::from([(fixture.theirs.clone(), true)])),
        "the delete in one calendar destroyed the event in the other"
    );
}

/// Each read of the delete sees a state that another client then changes.
/// After the fifth read the delete gives an error and destroys nothing.
#[test]
fn removing_an_event_that_changes_after_each_read_gives_an_error_and_keeps_it() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    let sync = fixture.sync();
    let holds = [1, 2, 3, 4, 5].map(|_| {
        fixture
            .server
            .hold_next_method_at("CalendarEvent/get", jmap_mock::HoldPoint::BeforeResponse)
    });

    let removed = std::thread::scope(|scope| {
        let removed = scope.spawn(|| sync.remove_component(id.as_str()));
        for (count, hold) in holds.into_iter().enumerate() {
            hold.wait_until_held(std::time::Duration::from_secs(10));
            fixture.patch(&id, json!({ "title": format!("Standup {count}") }));
            hold.release();
        }
        removed.join().unwrap()
    });

    let error = removed.expect_err("a delete that sees a change after each read must fail");
    assert!(
        matches!(&error, SyncError::Client(client) if client.is_state_mismatch()),
        "{error:?}"
    );
    assert_eq!(
        fixture.event(&id).calendar_ids,
        Some(BTreeMap::from([(fixture.ours.clone(), true)])),
        "a delete that failed destroyed the event"
    );
}
