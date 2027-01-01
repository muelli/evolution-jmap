// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CalendarEvent/set` with `sendSchedulingMessages`
//! (draft-ietf-jmap-calendars-28 section 5.9.2): which iTIP method goes to
//! whom when an event is created, changed or destroyed.
//!
//! The mock has no SMTP or iMIP path, so it records what a real server would
//! hand to its transport in a per-account scheduling outbox, the same way it
//! already records accepted `EmailSubmission`s. These tests read that outbox.

use jmap_blocking::{Client, Credentials};
use jmap_mock::{MockServer, RecordedSchedulingMessage};
use jmap_proto::Id;
use jmap_proto::calendars::{CalendarEvent, CalendarEventSetRequest};
use jmap_proto::methods::{SetRequest, SetResponse};
use serde_json::{Value, json};

const ALICE: &str = "mailto:alice@example.com";
const BOB: &str = "mailto:bob@example.net";
const CAROL: &str = "mailto:carol@example.org";

/// One recorded message, flattened to what these tests care about.
type Sent = (String, String, Option<String>);

fn participant(address: &str, status: &str) -> Value {
    json!({
        "@type": "Participant",
        "sendTo": {"imip": address},
        "participationStatus": status,
        "roles": {"attendee": true},
    })
}

fn meeting(calendar_id: &Id) -> CalendarEvent {
    {
        let mut event_out = CalendarEvent::default();
        event_out.calendar_ids = Some([(calendar_id.clone(), true)].into());
        event_out.version = Some("2.0".to_owned());
        event_out.start = Some("2026-06-01T10:00:00".to_owned());
        event_out.title = Some("Design review".to_owned());
        event_out.organizer_calendar_address = Some(ALICE.to_owned());
        event_out.participants = Some(
            [
                ("alice".to_owned(), participant(ALICE, "accepted")),
                ("bob".to_owned(), participant(BOB, "needs-action")),
                ("carol".to_owned(), participant(CAROL, "needs-action")),
            ]
            .into(),
        );
        event_out
    }
}

/// An event this account did not organise: Bob invited Alice.
fn invitation(calendar_id: &Id) -> CalendarEvent {
    {
        let mut event_out = CalendarEvent::default();
        event_out.calendar_ids = Some([(calendar_id.clone(), true)].into());
        event_out.version = Some("2.0".to_owned());
        event_out.start = Some("2026-06-02T10:00:00".to_owned());
        event_out.title = Some("Bob's meeting".to_owned());
        event_out.organizer_calendar_address = Some(BOB.to_owned());
        event_out.participants = Some(
            [
                ("bob".to_owned(), participant(BOB, "accepted")),
                ("alice".to_owned(), participant(ALICE, "needs-action")),
            ]
            .into(),
        );
        event_out
    }
}

/// A weekly series Alice organises, with Bob on the whole thing.
fn series(calendar_id: &Id) -> CalendarEvent {
    let mut event = meeting(calendar_id);
    event.participants.as_mut().unwrap().remove("carol");
    event.recurrence_rule = Some(
        serde_json::from_value(json!({
            "@type": "RecurrenceRule",
            "frequency": "weekly",
        }))
        .unwrap(),
    );
    event
}

/// A top-level `update` patch that replaces one recurrence override whole.
///
/// This is the shape the draft's own Figure 6 insists on: an override's keys
/// are themselves pointer paths, so `recurrenceOverrides/<id>/participants/x`
/// would name a property of the override that does not exist. The client has
/// to send the containing object instead.
fn override_patch(recurrence_id: &str, override_: Value) -> Value {
    Value::Object(
        [(format!("recurrenceOverrides/{recurrence_id}"), override_)]
            .into_iter()
            .collect(),
    )
}

struct Fixture {
    server: MockServer,
    client: Client,
    account_id: Id,
    calendar_id: Id,
}

impl Fixture {
    fn new() -> Self {
        let server = MockServer::builder()
            .itip_writer(jmap_ical::scheduling_ical)
            .bearer_token("alice-token")
            .start();
        let account_id = server.account_id();
        let calendar_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_participant_identity("Alice", ALICE, true);
            account.seed_calendar("Work", true)
        };
        let client = Client::connect(server.origin(), Credentials::bearer("alice-token")).unwrap();
        Self {
            server,
            client,
            account_id,
            calendar_id,
        }
    }

    fn set(&self, set: SetRequest<CalendarEvent>, schedule: bool) -> SetResponse<CalendarEvent> {
        self.client
            .event_set(&CalendarEventSetRequest::new(set).send_scheduling_messages(schedule))
            .expect("the set call itself succeeds")
    }

    fn create(&self, event: &CalendarEvent, schedule: bool) -> Id {
        let response = self.set(
            SetRequest::new(self.account_id.clone()).create("new", event.clone()),
            schedule,
        );
        response
            .created
            .as_ref()
            .and_then(|created| created.get("new"))
            .and_then(|event| event.id.clone())
            .expect("the event was created")
    }

    fn update(&self, id: &Id, patch: Value, schedule: bool) {
        let response = self.set(
            SetRequest::new(self.account_id.clone()).update(id.clone(), patch),
            schedule,
        );
        assert!(
            response
                .updated
                .as_ref()
                .is_some_and(|updated| updated.contains_key(id)),
            "the update was applied: {:?}",
            response.not_updated
        );
    }

    fn destroy(&self, id: &Id, schedule: bool) {
        let response = self.set(
            SetRequest::new(self.account_id.clone()).destroy(id.clone()),
            schedule,
        );
        assert!(
            response
                .destroyed
                .as_ref()
                .is_some_and(|destroyed| destroyed.contains(id)),
            "the destroy was applied: {:?}",
            response.not_destroyed
        );
    }

    /// Everything recorded so far, as (method, recipient, recurrenceId).
    fn sent(&self) -> Vec<Sent> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account_id)
            .unwrap()
            .scheduling_outbox
            .iter()
            .map(|message| {
                (
                    message.method.clone(),
                    message.recipient.clone(),
                    message.recurrence_id.clone(),
                )
            })
            .collect()
    }

    /// Everything recorded since `mark`, sorted so an assertion does not
    /// depend on the order the participants happen to be walked in.
    fn sent_since(&self, mark: usize) -> Vec<Sent> {
        let mut messages = self.sent().split_off(mark);
        messages.sort();
        messages
    }

    /// The full records since `mark`, `ical` payload included, for tests
    /// that pin the message body rather than just who it went to.
    fn sent_full_since(&self, mark: usize) -> Vec<RecordedSchedulingMessage> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state.account(&self.account_id).unwrap().scheduling_outbox[mark..].to_vec()
    }
}

#[test]
fn creating_an_event_requests_every_participant_but_this_account_itself() {
    let fixture = Fixture::new();
    fixture.create(&meeting(&fixture.calendar_id), true);

    assert_eq!(
        fixture.sent_since(0),
        vec![
            ("REQUEST".to_owned(), BOB.to_owned(), None),
            ("REQUEST".to_owned(), CAROL.to_owned(), None),
        ],
        "a REQUEST goes to each invitee, never back to this account"
    );
}

#[test]
fn nothing_is_sent_unless_the_client_asks_for_it() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), false);
    fixture.update(&id, json!({"title": "Design review (moved)"}), false);
    fixture.destroy(&id, false);

    assert!(
        fixture.sent().is_empty(),
        "sendSchedulingMessages defaults to false"
    );
}

#[test]
fn the_create_update_and_destroy_helpers_ask_only_when_told_to() {
    let fixture = Fixture::new();
    let client = &fixture.client;
    let event = meeting(&fixture.calendar_id);

    let quiet = client
        .event_create_with_scheduling(&fixture.account_id, &event, false)
        .unwrap()
        .id
        .unwrap();
    client
        .event_update_with_scheduling(&fixture.account_id, &quiet, json!({"title": "x"}), false)
        .unwrap();
    client
        .event_destroy_with_scheduling(&fixture.account_id, &quiet, false)
        .unwrap();
    assert!(fixture.sent().is_empty(), "false asks for nothing");

    let id = client
        .event_create_with_scheduling(&fixture.account_id, &event, true)
        .unwrap()
        .id
        .unwrap();
    let invited = fixture.sent_since(0);
    assert_eq!(
        invited,
        vec![
            ("REQUEST".to_owned(), BOB.to_owned(), None),
            ("REQUEST".to_owned(), CAROL.to_owned(), None),
        ]
    );
    client
        .event_update_with_scheduling(
            &fixture.account_id,
            &id,
            json!({"participants/carol": null}),
            true,
        )
        .unwrap();
    assert_eq!(
        fixture.sent_since(2),
        vec![
            ("CANCEL".to_owned(), CAROL.to_owned(), None),
            ("REQUEST".to_owned(), BOB.to_owned(), None),
        ]
    );
    client
        .event_destroy_with_scheduling(&fixture.account_id, &id, true)
        .unwrap();
    assert_eq!(
        fixture.sent_since(4),
        vec![("CANCEL".to_owned(), BOB.to_owned(), None)]
    );
}

#[test]
fn a_refusal_to_schedule_is_the_helpers_error() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.participants.as_mut().unwrap().insert(
        "dave".to_owned(),
        json!({"@type": "Participant", "calendarAddress": "urn:uuid:dave"}),
    );
    let error = fixture
        .client
        .event_create_with_scheduling(&fixture.account_id, &event, true)
        .expect_err("the server cannot reach Dave");
    assert!(
        matches!(&error, jmap_blocking::Error::Set(set) if set.error_type == "noSupportedScheduleMethods"),
        "{error:?}"
    );
}

/// Like Stalwart (`live_server.rs`'s
/// `scheduling_for_an_undeliverable_guest_is_refused_and_nothing_is_stored`),
/// the mock only delivers by iMIP, so a guest whose only address is not a
/// `mailto:` cannot be reached.
#[test]
fn a_participant_reachable_only_at_a_non_mailto_address_is_refused() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.participants.as_mut().unwrap().insert(
        "dave".to_owned(),
        json!({"@type": "Participant", "calendarAddress": "https://example.com/dave"}),
    );

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).create("new", event),
        true,
    );

    let error = response
        .not_created
        .as_ref()
        .and_then(|map| map.get("new"))
        .expect("the create was refused");
    assert_eq!(error.error_type, "noSupportedScheduleMethods");
    assert!(fixture.sent().is_empty());
}

#[test]
fn a_draft_is_never_scheduled() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.is_draft = Some(true);
    fixture.create(&event, true);

    assert!(fixture.sent().is_empty(), "a draft sends no invitations");
}

#[test]
fn removing_a_participant_cancels_to_them_and_requests_the_rest() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    fixture.update(&id, json!({"participants/carol": null}), true);

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            ("CANCEL".to_owned(), CAROL.to_owned(), None),
            ("REQUEST".to_owned(), BOB.to_owned(), None),
        ],
        "the dropped participant is cancelled, the rest re-requested"
    );
}

#[test]
fn destroying_an_event_cancels_to_every_participant() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    fixture.destroy(&id, true);

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            ("CANCEL".to_owned(), BOB.to_owned(), None),
            ("CANCEL".to_owned(), CAROL.to_owned(), None),
        ]
    );
}

#[test]
fn a_change_to_per_user_properties_alone_sends_nothing() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    fixture.update(
        &id,
        json!({"color": "blue", "freeBusyStatus": "free", "keywords": {"offsite": true}}),
        true,
    );

    assert!(
        fixture.sent_since(mark).is_empty(),
        "section 5.4's per-user properties are nobody else's business"
    );
}

#[test]
fn excluding_an_instance_cancels_just_that_occurrence() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.recurrence_rule = Some(
        serde_json::from_value(json!({
            "@type": "RecurrenceRule",
            "frequency": "weekly",
        }))
        .unwrap(),
    );
    let id = fixture.create(&event, true);
    let mark = fixture.sent().len();

    fixture.update(
        &id,
        json!({"recurrenceOverrides/2026-06-08T10:00:00": {"excluded": true}}),
        true,
    );

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            (
                "CANCEL".to_owned(),
                BOB.to_owned(),
                Some("2026-06-08T10:00:00".to_owned())
            ),
            (
                "CANCEL".to_owned(),
                CAROL.to_owned(),
                Some("2026-06-08T10:00:00".to_owned())
            ),
        ],
        "an added exclusion cancels the instance instead of re-requesting the series"
    );
}

#[test]
fn answering_someone_elses_invitation_replies_to_the_organizer() {
    let fixture = Fixture::new();
    let id = fixture.create(&invitation(&fixture.calendar_id), true);
    assert!(
        fixture.sent().is_empty(),
        "needs-action on a foreign event is not an answer worth sending"
    );

    fixture.update(
        &id,
        json!({"participants/alice/participationStatus": "accepted"}),
        true,
    );

    assert_eq!(
        fixture.sent_since(0),
        vec![("REPLY".to_owned(), BOB.to_owned(), None)],
        "this account is not the origin, so it answers the organizer"
    );
}

#[test]
fn updating_to_add_an_unreachable_participant_is_refused() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).update(
            id.clone(),
            json!({"participants/dave": {"@type": "Participant", "name": "Dave"}}),
        ),
        true,
    );

    let error = response
        .not_updated
        .as_ref()
        .and_then(|map| map.get(&id))
        .expect("the update was refused");
    assert_eq!(error.error_type, "noSupportedScheduleMethods");
    assert!(
        fixture.sent_since(mark).is_empty(),
        "a refused update sends no messages"
    );
}

#[test]
fn destroying_an_event_with_an_unreachable_participant_is_refused() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.participants.as_mut().unwrap().insert(
        "dave".to_owned(),
        json!({"@type": "Participant", "name": "Dave"}),
    );
    // Unscheduled create: the reachability check only runs when a call
    // actually asks for scheduling messages.
    let id = fixture.create(&event, false);

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).destroy(id.clone()),
        true,
    );

    let error = response
        .not_destroyed
        .as_ref()
        .and_then(|map| map.get(&id))
        .expect("the destroy was refused");
    assert_eq!(error.error_type, "noSupportedScheduleMethods");
    assert!(fixture.sent().is_empty(), "a refused destroy sends nothing");
}

#[test]
fn an_update_that_drops_the_version_is_refused() {
    let fixture = Fixture::new();
    let id = fixture.create(&meeting(&fixture.calendar_id), false);

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).update(id.clone(), json!({"version": "1.0"})),
        false,
    );

    let error = response
        .not_updated
        .as_ref()
        .and_then(|map| map.get(&id))
        .expect("the update was refused");
    assert_eq!(error.error_type, "invalidProperties");
    assert_eq!(
        error.properties.as_deref(),
        Some(["version".to_owned()].as_slice())
    );
}

#[test]
fn a_participant_with_no_calendar_address_is_refused() {
    let fixture = Fixture::new();
    let mut event = meeting(&fixture.calendar_id);
    event.participants.as_mut().unwrap().insert(
        "dave".to_owned(),
        json!({"@type": "Participant", "name": "Dave"}),
    );

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).create("new", event),
        true,
    );

    let error = response
        .not_created
        .as_ref()
        .and_then(|map| map.get("new"))
        .expect("the create was refused");
    assert_eq!(error.error_type, "noSupportedScheduleMethods");
    assert!(
        fixture.sent().is_empty(),
        "a refused create sends no invitations"
    );
}

/// The two occurrences these per-instance tests talk about.
const SECOND: &str = "2026-06-08T10:00:00";
const THIRD: &str = "2026-06-15T10:00:00";

#[test]
fn an_instance_only_participant_is_requested_for_just_that_occurrence() {
    let fixture = Fixture::new();
    let mut event = series(&fixture.calendar_id);
    event.recurrence_overrides = Some(
        [(
            SECOND.to_owned(),
            json!({"participants/carol": participant(CAROL, "needs-action")}),
        )]
        .into(),
    );
    fixture.create(&event, true);

    assert_eq!(
        fixture.sent_since(0),
        vec![
            ("REQUEST".to_owned(), BOB.to_owned(), None),
            (
                "REQUEST".to_owned(),
                CAROL.to_owned(),
                Some(SECOND.to_owned())
            ),
        ],
        "section 5.9.2.1: somebody invited to one occurrence hears about that \
         occurrence alone, not about the series"
    );
}

#[test]
fn adding_a_participant_to_one_instance_requests_only_that_occurrence() {
    let fixture = Fixture::new();
    let id = fixture.create(&series(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    fixture.update(
        &id,
        override_patch(
            SECOND,
            json!({"participants/carol": participant(CAROL, "needs-action")}),
        ),
        true,
    );

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            ("REQUEST".to_owned(), BOB.to_owned(), None),
            (
                "REQUEST".to_owned(),
                CAROL.to_owned(),
                Some(SECOND.to_owned())
            ),
        ],
        "the series changed, so Bob is re-invited to it and Carol to her one \
         occurrence"
    );
}

#[test]
fn removing_a_participant_from_one_instance_cancels_just_that_occurrence() {
    let fixture = Fixture::new();
    let mut event = series(&fixture.calendar_id);
    event
        .participants
        .as_mut()
        .unwrap()
        .insert("carol".to_owned(), participant(CAROL, "needs-action"));
    let id = fixture.create(&event, true);
    let mark = fixture.sent().len();

    fixture.update(
        &id,
        override_patch(SECOND, json!({"participants/carol": null})),
        true,
    );

    assert_eq!(
        fixture.sent_since(mark),
        vec![(
            "CANCEL".to_owned(),
            CAROL.to_owned(),
            Some(SECOND.to_owned())
        )],
        "section 5.9.2.2's first case, per instance: the message goes to the \
         dropped participant alone, and section 5.9.2.1's exception withholds \
         the REQUEST that would contradict it"
    );
}

#[test]
fn excluding_an_instance_reaches_that_instances_own_participants() {
    let fixture = Fixture::new();
    let mut event = series(&fixture.calendar_id);
    let carol_only = json!({"participants/carol": participant(CAROL, "needs-action")});
    event.recurrence_overrides = Some([(SECOND.to_owned(), carol_only.clone())].into());
    let id = fixture.create(&event, true);
    let mark = fixture.sent().len();

    let mut excluded = carol_only;
    excluded["excluded"] = json!(true);
    fixture.update(&id, override_patch(SECOND, excluded), true);

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            ("CANCEL".to_owned(), BOB.to_owned(), Some(SECOND.to_owned())),
            (
                "CANCEL".to_owned(),
                CAROL.to_owned(),
                Some(SECOND.to_owned())
            ),
        ],
        "the occurrence stops happening for whoever was in it, including the \
         participant only it named"
    );
}

#[test]
fn cancelling_one_occurrence_still_invites_somebody_added_to_another() {
    let fixture = Fixture::new();
    let id = fixture.create(&series(&fixture.calendar_id), true);
    let mark = fixture.sent().len();

    let mut patch = override_patch(SECOND, json!({"excluded": true}));
    patch[format!("recurrenceOverrides/{THIRD}")] =
        json!({"participants/carol": participant(CAROL, "needs-action")});
    fixture.update(&id, patch, true);

    assert_eq!(
        fixture.sent_since(mark),
        vec![
            ("CANCEL".to_owned(), BOB.to_owned(), Some(SECOND.to_owned())),
            (
                "REQUEST".to_owned(),
                CAROL.to_owned(),
                Some(THIRD.to_owned())
            ),
        ],
        "section 5.9.2.1's exception withholds the series REQUEST, but it \
         cannot swallow the invitation of somebody newly named by an occurrence"
    );
}

#[test]
fn an_instance_only_participant_with_no_calendar_address_is_refused() {
    let fixture = Fixture::new();
    let mut event = series(&fixture.calendar_id);
    event.recurrence_overrides = Some(
        [(
            SECOND.to_owned(),
            json!({"participants/dave": {"@type": "Participant", "name": "Dave"}}),
        )]
        .into(),
    );

    let response = fixture.set(
        SetRequest::new(fixture.account_id.clone()).create("new", event),
        true,
    );

    let error = response
        .not_created
        .as_ref()
        .and_then(|map| map.get("new"))
        .expect("the create was refused");
    assert_eq!(error.error_type, "noSupportedScheduleMethods");
    assert!(
        fixture.sent().is_empty(),
        "a recipient with no calendar address is unreachable wherever it is named"
    );
}

#[test]
fn a_status_set_inside_an_override_replies_for_just_that_recurrence_id() {
    let fixture = Fixture::new();
    let mut event = invitation(&fixture.calendar_id);
    event.recurrence_rule = Some(
        serde_json::from_value(json!({
            "@type": "RecurrenceRule",
            "frequency": "weekly",
        }))
        .unwrap(),
    );
    let id = fixture.create(&event, true);
    assert!(
        fixture.sent().is_empty(),
        "needs-action throughout is not an answer worth sending"
    );

    fixture.update(
        &id,
        override_patch(
            SECOND,
            json!({"participants/alice/participationStatus": "declined"}),
        ),
        true,
    );

    assert_eq!(
        fixture.sent_since(0),
        vec![("REPLY".to_owned(), BOB.to_owned(), Some(SECOND.to_owned()))],
        "section 5.9.2.3: an answer given for one occurrence answers for that \
         occurrence alone"
    );
}

#[test]
fn a_status_pinned_by_an_override_does_not_answer_twice() {
    let fixture = Fixture::new();
    let mut event = invitation(&fixture.calendar_id);
    event.recurrence_rule = Some(
        serde_json::from_value(json!({
            "@type": "RecurrenceRule",
            "frequency": "weekly",
        }))
        .unwrap(),
    );
    event.recurrence_overrides = Some(
        [(
            SECOND.to_owned(),
            json!({"participants/alice/participationStatus": "accepted"}),
        )]
        .into(),
    );
    let id = fixture.create(&event, true);
    assert_eq!(
        fixture.sent_since(0),
        vec![("REPLY".to_owned(), BOB.to_owned(), Some(SECOND.to_owned()))],
        "the created event already answers for that one occurrence"
    );
    let mark = fixture.sent().len();

    fixture.update(
        &id,
        json!({"participants/alice/participationStatus": "accepted"}),
        true,
    );

    assert_eq!(
        fixture.sent_since(mark),
        vec![("REPLY".to_owned(), BOB.to_owned(), None)],
        "the series is answered once; the occurrence pinning the same status \
         did not change, so it says nothing again"
    );
}

/// The `ical` payload itself (draft-ietf-jmap-calendars-28 §5.9.2, RFC 5546
/// §3.2), not just the decision to send.
mod payload {
    use super::*;

    fn owner_participant(address: &str) -> Value {
        json!({
            "@type": "Participant",
            "sendTo": {"imip": address},
            "participationStatus": "accepted",
            "roles": {"owner": true},
        })
    }

    #[test]
    fn creating_a_simple_event_produces_a_full_request_body() {
        let fixture = Fixture::new();
        let mut event = meeting(&fixture.calendar_id);
        event.participants = Some(
            [
                ("alice".to_owned(), owner_participant(ALICE)),
                ("bob".to_owned(), participant(BOB, "needs-action")),
            ]
            .into(),
        );

        fixture.create(&event, true);

        let sent = fixture.sent_full_since(0);
        assert_eq!(sent.len(), 1, "one REQUEST, to Bob alone: {sent:?}");
        assert_eq!(sent[0].method, "REQUEST");
        assert_eq!(sent[0].recipient, BOB);
        assert_eq!(sent[0].recurrence_id, None);
        assert_eq!(
            sent[0].ical,
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//evolution-jmap//JMAP calendar backend//EN\r\n\
             METHOD:REQUEST\r\n\
             BEGIN:VEVENT\r\n\
             UID:CE1\r\n\
             X-JMAP-UID:urn:example:event:CE1\r\n\
             SUMMARY:Design review\r\n\
             DTSTART:20260601T100000\r\n\
             ORGANIZER:mailto:alice@example.com\r\n\
             ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION:mailto:bob@example.net\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        );
    }

    #[test]
    fn destroying_an_event_produces_a_cancel_body() {
        let fixture = Fixture::new();
        let mut event = meeting(&fixture.calendar_id);
        event.participants = Some(
            [
                ("alice".to_owned(), owner_participant(ALICE)),
                ("bob".to_owned(), participant(BOB, "accepted")),
            ]
            .into(),
        );
        let id = fixture.create(&event, false);

        fixture.destroy(&id, true);

        let sent = fixture.sent_full_since(0);
        assert_eq!(sent.len(), 1, "one CANCEL, to Bob alone: {sent:?}");
        assert_eq!(sent[0].method, "CANCEL");
        assert_eq!(sent[0].recipient, BOB);
        assert_eq!(sent[0].recurrence_id, None);
        assert_eq!(
            sent[0].ical,
            "BEGIN:VCALENDAR\r\n\
             VERSION:2.0\r\n\
             PRODID:-//evolution-jmap//JMAP calendar backend//EN\r\n\
             METHOD:CANCEL\r\n\
             BEGIN:VEVENT\r\n\
             UID:CE1\r\n\
             X-JMAP-UID:urn:example:event:CE1\r\n\
             SUMMARY:Design review\r\n\
             DTSTART:20260601T100000\r\n\
             ORGANIZER:mailto:alice@example.com\r\n\
             ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:bob@example.net\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        );
    }

    #[test]
    fn an_instance_only_participant_s_request_body_is_scoped_to_that_occurrence() {
        let fixture = Fixture::new();
        let mut event = series(&fixture.calendar_id);
        event.recurrence_overrides = Some(
            [(
                SECOND.to_owned(),
                json!({"participants/carol": participant(CAROL, "needs-action")}),
            )]
            .into(),
        );

        fixture.create(&event, true);

        let sent = fixture.sent_full_since(0);
        let to_carol = sent
            .iter()
            .find(|message| message.recipient == CAROL)
            .expect("Carol was sent something");
        assert_eq!(to_carol.recurrence_id.as_deref(), Some(SECOND));
        // RFC 5545 §3.1 folds a physical line over 75 octets, which an
        // address this long may cross; undo that before checking substrings.
        let ical = to_carol.ical.replace("\r\n ", "");
        assert!(
            ical.contains("RECURRENCE-ID"),
            "a per-instance message names which occurrence it is about: {ical}"
        );
        assert!(
            ical.contains("mailto:carol@example.org"),
            "and carries Carol's own invitation: {ical}"
        );
        assert!(
            ical.contains("mailto:bob@example.net"),
            "the occurrence's participant set is the series' plus Carol, not \
             Carol alone: {ical}"
        );
    }

    #[test]
    fn a_series_request_shows_a_dropped_occurrence_as_excluded_to_who_lost_it() {
        // section 5.9.2.1: a series participant a recurrence override drops
        // from one occurrence must still see that occurrence, in a message
        // about the series, as excluded, not as a gap the payload says
        // nothing about.
        let fixture = Fixture::new();
        let id = fixture.create(&series(&fixture.calendar_id), false);

        let mut patch = override_patch(SECOND, json!({"participants/bob": null}));
        patch
            .as_object_mut()
            .unwrap()
            .insert("title".to_owned(), json!("Design review (moved)"));
        fixture.update(&id, patch, true);

        let sent = fixture.sent_full_since(0);
        let series_request = sent
            .iter()
            .find(|message| message.recipient == BOB && message.recurrence_id.is_none())
            .expect("Bob is still on the series, so he is re-requested for it");
        assert_eq!(series_request.method, "REQUEST");
        let ical = series_request.ical.replace("\r\n ", "");
        assert!(
            ical.contains("EXDATE:20260608T100000"),
            "the occurrence Bob was dropped from reads as excluded to him: {ical}"
        );
        assert!(
            !ical.contains("RECURRENCE-ID"),
            "an excluded instance is not also drawn as a modified one: {ical}"
        );
    }

    #[test]
    fn hide_attendees_trims_the_guest_list_a_recipient_is_shown() {
        let fixture = Fixture::new();
        let mut event = meeting(&fixture.calendar_id);
        event.hide_attendees = Some(true);
        event.participants = Some(
            [
                ("alice".to_owned(), owner_participant(ALICE)),
                ("bob".to_owned(), participant(BOB, "needs-action")),
                ("carol".to_owned(), participant(CAROL, "needs-action")),
            ]
            .into(),
        );

        fixture.create(&event, true);

        let sent = fixture.sent_full_since(0);
        let to_bob = sent
            .iter()
            .find(|message| message.recipient == BOB)
            .expect("Bob was sent something");
        assert!(
            to_bob.ical.contains("mailto:alice@example.com"),
            "Bob still sees the organizer, an owner: {}",
            to_bob.ical
        );
        assert!(
            to_bob.ical.contains("mailto:bob@example.net"),
            "and himself: {}",
            to_bob.ical
        );
        assert!(
            !to_bob.ical.contains("mailto:carol@example.org"),
            "but not Carol, since attendees are hidden from him: {}",
            to_bob.ical
        );
    }

    #[test]
    fn without_hide_attendees_a_recipient_sees_the_whole_guest_list() {
        let fixture = Fixture::new();
        let mut event = meeting(&fixture.calendar_id);
        event.participants = Some(
            [
                ("alice".to_owned(), owner_participant(ALICE)),
                ("bob".to_owned(), participant(BOB, "needs-action")),
                ("carol".to_owned(), participant(CAROL, "needs-action")),
            ]
            .into(),
        );

        fixture.create(&event, true);

        let sent = fixture.sent_full_since(0);
        let to_bob = sent
            .iter()
            .find(|message| message.recipient == BOB)
            .expect("Bob was sent something");
        // RFC 5545 §3.1 folds a physical line over 75 octets, which Carol's
        // address crosses; undo that before the substring check.
        let ical = to_bob.ical.replace("\r\n ", "");
        assert!(
            ical.contains("mailto:carol@example.org"),
            "hideAttendees is not set, so Bob sees the full guest list: {ical}"
        );
    }
}

/// A server that does not schedule and is strict about arguments, as RFC 8620
/// section 3.9 asks: `sendSchedulingMessages` is an argument it never heard of,
/// so the whole call is `invalidArguments` and nothing is stored. Without the
/// argument the same create goes through and nobody is told.
#[test]
fn a_server_without_scheduling_refuses_the_argument_it_does_not_know() {
    let server = MockServer::builder()
        .itip_writer(jmap_ical::scheduling_ical)
        .without_scheduling()
        .start();
    let account_id = server.account_id();
    let calendar_id = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        account.seed_participant_identity("Alice", ALICE, true);
        account.seed_calendar("Work", true)
    };
    let client = Client::connect(server.origin(), Credentials::none()).unwrap();
    let event = meeting(&calendar_id);

    let error = client
        .event_create_with_scheduling(&account_id, &event, true)
        .expect_err("a server that does not schedule refuses the argument");
    assert!(
        matches!(&error, jmap_blocking::Error::Method(method) if method.error_type == "invalidArguments"),
        "{error:?}"
    );
    assert!(
        server
            .state()
            .lock()
            .unwrap()
            .account(&account_id)
            .unwrap()
            .calendar_events
            .is_empty(),
        "a refused call stores nothing"
    );

    client
        .event_create_with_scheduling(&account_id, &event, false)
        .expect("without the argument the create is an ordinary one");
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    assert_eq!(account.calendar_events.len(), 1);
    assert!(account.scheduling_outbox.is_empty(), "nobody is told");
}

mod wire_send_scheduling_messages {
    use super::*;
    use std::sync::{Arc, Mutex};

    use jmap_blocking::transport::{
        HttpMethod, HttpRequest, HttpResponse, Transport, TransportError,
    };
    use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CORE};
    use tracing::span::{Attributes, Id as SpanId, Record};
    use tracing::{Event, Level, Metadata, Subscriber};

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        /// Models Cyrus 3.13.8: treats omitted `sendSchedulingMessages` as scheduling.
        OmittedSchedules,
        /// Models a server without scheduling (RFC 8620 §3.9): refuses any `sendSchedulingMessages`.
        RefuseArgument,
        /// Returns `invalidArguments` when `title == "bad-arg"` regardless of `sendSchedulingMessages`.
        RejectBadTitle,
        /// Models Cyrus 3.13.8: refuses `isOwner` and `role` in a participant.
        RefuseRoleMembers,
    }

    #[derive(Clone)]
    struct RecordingTransport {
        mode: Mode,
        max_objects_in_set: u64,
        /// Recorded `sendSchedulingMessages` value for every `CalendarEvent/set` call.
        wire_flags: Arc<Mutex<Vec<Option<Value>>>>,
        /// Count of calls where the server would have sent scheduling messages.
        scheduled_calls: Arc<Mutex<usize>>,
        /// The `create` and `update` of every `CalendarEvent/set` call.
        changes: Arc<Mutex<Vec<Value>>>,
    }

    impl RecordingTransport {
        fn new(mode: Mode) -> Self {
            Self {
                mode,
                max_objects_in_set: 500,
                wire_flags: Arc::new(Mutex::new(Vec::new())),
                scheduled_calls: Arc::new(Mutex::new(0)),
                changes: Arc::default(),
            }
        }

        fn session_json(&self) -> Vec<u8> {
            serde_json::to_vec(&json!({
                "capabilities": {
                    CAPABILITY_CORE: {
                        "maxSizeUpload": 50_000_000,
                        "maxConcurrentUpload": 4,
                        "maxSizeRequest": 10_000_000,
                        "maxConcurrentRequests": 4,
                        "maxCallsInRequest": 16,
                        "maxObjectsInGet": 500,
                        "maxObjectsInSet": self.max_objects_in_set,
                        "collationAlgorithms": []
                    },
                    CAPABILITY_CALENDARS: {}
                },
                "accounts": {
                    "acc-1": {
                        "name": "bob@b.test",
                        "isPersonal": true,
                        "isReadOnly": false,
                        "accountCapabilities": {
                            CAPABILITY_CORE: {},
                            CAPABILITY_CALENDARS: {}
                        }
                    }
                },
                "primaryAccounts": {CAPABILITY_CALENDARS: "acc-1"},
                "username": "bob@b.test",
                "apiUrl": "https://jmap.example.test/jmap/",
                "downloadUrl": "https://jmap.example.test/download/{accountId}/{blobId}/{name}",
                "uploadUrl": "https://jmap.example.test/upload/{accountId}/",
                "eventSourceUrl": "https://jmap.example.test/eventsource/",
                "state": "1"
            }))
            .unwrap()
        }
    }

    impl Transport for RecordingTransport {
        fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            let body = if request.method == HttpMethod::Get {
                self.session_json()
            } else {
                let parsed: Value = serde_json::from_slice(request.body.unwrap_or(b"{}")).unwrap();
                let call = &parsed["methodCalls"][0];
                assert_eq!(call[0], "CalendarEvent/set", "unexpected call {call}");
                let args = &call[1];
                let flag = args.get("sendSchedulingMessages").cloned();
                self.wire_flags.lock().unwrap().push(flag.clone());

                let has_bad_title =
                    args.get("create")
                        .and_then(Value::as_object)
                        .is_some_and(|map| {
                            map.values().any(|ev| {
                                ev.get("title").and_then(Value::as_str) == Some("bad-arg")
                            })
                        });

                let changes = json!({"create": args["create"], "update": args["update"]});
                let has_role_members = ["isOwner\"", "role\""]
                    .iter()
                    .any(|member| changes.to_string().contains(member));
                self.changes.lock().unwrap().push(changes);

                let answer = if self.mode == Mode::RefuseRoleMembers && has_role_members {
                    let refusals = |name: &str| -> serde_json::Map<String, Value> {
                        let refusal = json!({
                            "type": "invalidProperties",
                            "properties": ["participants/o/isOwner", "participants/b/role"],
                        });
                        let ids = args.get(name).and_then(Value::as_object);
                        ids.into_iter()
                            .flat_map(|map| map.keys())
                            .map(|id| (id.clone(), refusal.clone()))
                            .collect()
                    };
                    json!(["CalendarEvent/set", {
                        "accountId": "acc-1",
                        "oldState": "1",
                        "newState": "1",
                        "notCreated": refusals("create"),
                        "notUpdated": refusals("update"),
                    }, call[2]])
                } else if self.mode == Mode::RefuseArgument && flag.is_some() {
                    json!(["error", {
                        "type": "invalidArguments",
                        "description": "unknown argument: sendSchedulingMessages"
                    }, call[2]])
                } else if self.mode == Mode::RejectBadTitle && has_bad_title {
                    json!(["error", {
                        "type": "invalidArguments",
                        "description": "invalid test argument"
                    }, call[2]])
                } else {
                    if self.mode == Mode::OmittedSchedules
                        && flag.as_ref().and_then(Value::as_bool) != Some(false)
                    {
                        *self.scheduled_calls.lock().unwrap() += 1;
                    }
                    let created: serde_json::Map<String, Value> = args
                        .get("create")
                        .and_then(Value::as_object)
                        .map(|map| {
                            map.keys()
                                .map(|k| (k.clone(), json!({"id": format!("ev-{k}")})))
                                .collect()
                        })
                        .unwrap_or_default();
                    let updated: serde_json::Map<String, Value> = args
                        .get("update")
                        .and_then(Value::as_object)
                        .map(|map| map.keys().map(|k| (k.clone(), Value::Null)).collect())
                        .unwrap_or_default();
                    let destroyed: Vec<Value> = args
                        .get("destroy")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    json!(["CalendarEvent/set", {
                        "accountId": "acc-1",
                        "oldState": "1",
                        "newState": "2",
                        "created": if created.is_empty() { Value::Null } else { Value::Object(created) },
                        "updated": if updated.is_empty() { Value::Null } else { Value::Object(updated) },
                        "destroyed": if destroyed.is_empty() { Value::Null } else { Value::Array(destroyed) },
                    }, call[2]])
                };
                serde_json::to_vec(&json!({"sessionState": "1", "methodResponses": [answer]}))
                    .unwrap()
            };
            Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                body,
                final_url: request.url.to_owned(),
            })
        }
    }

    struct LevelRecorder(Arc<Mutex<Vec<Level>>>);

    impl Subscriber for LevelRecorder {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _span: &Attributes<'_>) -> SpanId {
            SpanId::from_u64(1)
        }
        fn record(&self, _span: &SpanId, _values: &Record<'_>) {}
        fn record_follows_from(&self, _span: &SpanId, _follows: &SpanId) {}
        fn event(&self, event: &Event<'_>) {
            self.0.lock().unwrap().push(*event.metadata().level());
        }
        fn enter(&self, _span: &SpanId) {}
        fn exit(&self, _span: &SpanId) {}
    }

    fn connect(transport: &RecordingTransport) -> Client {
        Client::builder()
            .transport(transport.clone())
            .connect("https://jmap.example.test", Credentials::none())
            .expect("stub session must connect")
    }

    /// Creates a meeting with an optional guest, then makes the guest required.
    fn changes_of_a_meeting(mode: Mode) -> Vec<Value> {
        let transport = RecordingTransport::new(mode);
        let client = connect(&transport);
        let account = Id::from("acc-1");
        let mut event = invitation(&Id::from("cal-1"));
        event.participants = serde_json::from_value(json!({
            "o": {"roles": {"owner": true}},
            "b": {"roles": {"attendee": true, "optional": true}},
        }))
        .unwrap();
        let id = client
            .event_create_with_scheduling(&account, &event, true)
            .unwrap()
            .id
            .unwrap();
        let patch = json!({"participants/b/roles": {"attendee": true}});
        client.event_update(&account, &id, patch).unwrap();
        let changes = transport.changes.lock().unwrap();
        changes
            .iter()
            .map(|change| match &change["create"]["new"]["participants"] {
                Value::Null => change["update"][id.as_str()].clone(),
                participants => participants.clone(),
            })
            .collect()
    }

    #[test]
    fn a_role_goes_out_in_the_old_and_the_new_form() {
        assert_eq!(
            changes_of_a_meeting(Mode::OmittedSchedules),
            [
                json!({
                    "o": {"roles": {"owner": true}, "isOwner": true},
                    "b": {"roles": {"attendee": true, "optional": true}, "role": "optional"},
                }),
                json!({
                    "participants/b/roles": {"attendee": true},
                    "participants/b/isOwner": null,
                    "participants/b/role": null,
                }),
            ]
        );
    }

    #[test]
    fn a_server_that_refuses_the_new_form_gets_the_old_one() {
        let changes = changes_of_a_meeting(Mode::RefuseRoleMembers);
        assert_eq!(
            changes.len(),
            3,
            "only the first call is sent again: {changes:?}"
        );
        assert_eq!(
            changes[1..],
            [
                json!({
                    "o": {"roles": {"owner": true}},
                    "b": {"roles": {"attendee": true, "optional": true}},
                }),
                json!({"participants/b/roles": {"attendee": true}}),
            ]
        );
    }

    #[test]
    fn quiet_create_update_and_destroy_send_explicit_send_scheduling_messages_false() {
        let transport = RecordingTransport::new(Mode::OmittedSchedules);
        let client = connect(&transport);
        let account = Id::from("acc-1");
        let calendar = Id::from("cal-1");
        let event = invitation(&calendar);

        let id = client.event_create(&account, &event).unwrap().id.unwrap();
        client
            .event_create_with_scheduling(&account, &event, false)
            .unwrap();
        client
            .event_update(&account, &id, json!({"title": "quiet"}))
            .unwrap();
        client
            .event_update_with_scheduling(&account, &id, json!({"title": "quiet-2"}), false)
            .unwrap();
        client.event_destroy(&account, &id).unwrap();
        client
            .event_destroy_with_scheduling(&account, &id, false)
            .unwrap();

        let flags = transport.wire_flags.lock().unwrap().clone();
        assert_eq!(
            flags,
            vec![Some(json!(false)); 6],
            "every quiet CalendarEvent/set helper must send explicit sendSchedulingMessages: false"
        );
        assert_eq!(
            *transport.scheduled_calls.lock().unwrap(),
            0,
            "a server that schedules on omitted sendSchedulingMessages must not schedule on explicit false"
        );

        client
            .event_create_with_scheduling(&account, &event, true)
            .unwrap();
        client
            .event_update_with_scheduling(&account, &id, json!({"title": "loud"}), true)
            .unwrap();
        client
            .event_destroy_with_scheduling(&account, &id, true)
            .unwrap();

        let flags = transport.wire_flags.lock().unwrap().clone();
        assert_eq!(
            &flags[6..],
            &[Some(json!(true)), Some(json!(true)), Some(json!(true))],
            "scheduling calls must send sendSchedulingMessages: true"
        );
        assert_eq!(*transport.scheduled_calls.lock().unwrap(), 3);
    }

    #[test]
    fn a_server_without_scheduling_caches_the_refusal_for_quiet_calls_without_warning() {
        let transport = RecordingTransport::new(Mode::RefuseArgument);
        let client = connect(&transport);
        let account = Id::from("acc-1");
        let calendar = Id::from("cal-1");
        let event = meeting(&calendar);
        let levels = Arc::new(Mutex::new(Vec::new()));

        let id = tracing::subscriber::with_default(LevelRecorder(levels.clone()), || {
            client
                .event_create_with_scheduling(&account, &event, false)
                .expect("quiet create must fall back when server refuses sendSchedulingMessages")
                .id
                .unwrap()
        });
        assert!(
            !levels
                .lock()
                .unwrap()
                .iter()
                .any(|level| *level == Level::WARN || *level == Level::ERROR),
            "expected refusal of sendSchedulingMessages: false must not log WARN or ERROR: {:?}",
            levels.lock().unwrap()
        );

        let after_first = transport.wire_flags.lock().unwrap().clone();
        assert_eq!(
            after_first,
            vec![Some(json!(false)), None],
            "first quiet call sends false and falls back to omitting it once"
        );

        client
            .event_update_with_scheduling(&account, &id, json!({"title": "edited"}), false)
            .expect("second quiet call omits sendSchedulingMessages");
        client
            .event_destroy_with_scheduling(&account, &id, false)
            .expect("third quiet call omits sendSchedulingMessages");

        let after_quiet = transport.wire_flags.lock().unwrap().clone();
        assert_eq!(
            &after_quiet[2..],
            &[None, None],
            "subsequent quiet calls must omit sendSchedulingMessages on the first attempt"
        );

        let error = client
            .event_create_with_scheduling(&account, &event, true)
            .expect_err("send_scheduling_messages = true must never fall back");
        assert!(
            matches!(&error, jmap_blocking::Error::Method(m) if m.error_type == "invalidArguments"),
            "{error:?}"
        );
        assert_eq!(
            transport.wire_flags.lock().unwrap().last(),
            Some(&Some(json!(true))),
            "true must still be sent even after a prior quiet refusal was cached"
        );
    }

    #[test]
    fn an_unrelated_invalid_arguments_does_not_disable_explicit_false() {
        let transport = RecordingTransport::new(Mode::RejectBadTitle);
        let client = connect(&transport);
        let account = Id::from("acc-1");
        let calendar = Id::from("cal-1");

        let mut bad = meeting(&calendar);
        bad.title = Some("bad-arg".to_owned());
        let error = client
            .event_create_with_scheduling(&account, &bad, false)
            .expect_err("unrelated invalidArguments must still fail");
        assert!(
            matches!(&error, jmap_blocking::Error::Method(m) if m.error_type == "invalidArguments"),
            "{error:?}"
        );

        client
            .event_destroy_with_scheduling(&account, &Id::from("ev-1"), false)
            .expect("subsequent quiet destroy must succeed");

        let flags = transport.wire_flags.lock().unwrap().clone();
        assert_eq!(
            flags,
            vec![Some(json!(false)), None, Some(json!(false))],
            "unrelated invalidArguments must not cache sendSchedulingMessages as refused"
        );
    }

    #[test]
    fn event_set_preserves_caller_send_scheduling_messages_option_verbatim() {
        let transport = RecordingTransport::new(Mode::RefuseArgument);
        let client = connect(&transport);
        let account = Id::from("acc-1");
        let set = SetRequest::<CalendarEvent>::new(account.clone()).destroy(Id::from("ev-1"));

        client
            .event_set(&CalendarEventSetRequest::new(set.clone()))
            .expect("event_set with None omits sendSchedulingMessages");
        let error = client
            .event_set(&CalendarEventSetRequest::new(set).send_scheduling_messages(false))
            .expect_err("event_set with explicit Some(false) does not silently hide refusal");
        assert!(
            matches!(&error, jmap_blocking::Error::Method(m) if m.error_type == "invalidArguments"),
            "{error:?}"
        );
        assert_eq!(
            transport.wire_flags.lock().unwrap().clone(),
            vec![None, Some(json!(false))]
        );
    }

    #[test]
    fn event_set_with_scheduling_chunks_explicit_false_and_caches_fallback() {
        let mut cyrus = RecordingTransport::new(Mode::OmittedSchedules);
        cyrus.max_objects_in_set = 2;
        let client = connect(&cyrus);
        let account = Id::from("acc-1");
        let calendar = Id::from("cal-1");
        let set = SetRequest::<CalendarEvent>::new(account.clone())
            .create("c1", invitation(&calendar))
            .create("c2", invitation(&calendar))
            .create("c3", invitation(&calendar));

        let response = client
            .event_set_with_scheduling(&set, false)
            .expect("chunked quiet set must succeed");
        assert_eq!(response.created.as_ref().map(|m| m.len()), Some(3));
        assert_eq!(
            cyrus.wire_flags.lock().unwrap().clone(),
            vec![Some(json!(false)), Some(json!(false))],
            "every chunk must send sendSchedulingMessages: false"
        );
        assert_eq!(*cyrus.scheduled_calls.lock().unwrap(), 0);

        let mut no_sched = RecordingTransport::new(Mode::RefuseArgument);
        no_sched.max_objects_in_set = 2;
        let client = connect(&no_sched);
        let response = client
            .event_set_with_scheduling(&set, false)
            .expect("chunked quiet set must fall back on server without scheduling");
        assert_eq!(response.created.as_ref().map(|m| m.len()), Some(3));
        assert_eq!(
            no_sched.wire_flags.lock().unwrap().clone(),
            vec![Some(json!(false)), None, None],
            "chunk 1 retries without the argument and chunk 2 omits it on the first try"
        );
    }
}
