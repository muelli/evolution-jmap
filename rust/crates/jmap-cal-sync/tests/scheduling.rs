// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests which side tells the guests. With server scheduling on, each create,
//! edit and delete asks the server to send the iTIP messages
//! (`sendSchedulingMessages`, draft-ietf-jmap-calendars §5.9.2). The exception
//! is a change for which Evolution sets `E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE`.
//! With it off, the server gets no request. The mock
//! records the messages in a scheduling outbox for each account.

#[path = "common/race.rs"]
mod race;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;

use jmap_cal_sync::{Base, CalSync, Itip, OnConflict, SyncError, Unscheduled};
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::json;

const OLGA: &str = "mailto:olga@example.com";
const VERA: &str = "mailto:vera@example.com";
const IDA: &str = "mailto:ida@example.com";

struct Fixture {
    server: MockServer,
    account_id: Id,
    calendar_id: Id,
}

impl Fixture {
    fn start() -> Self {
        Self::on(
            MockServer::builder()
                .itip_writer(jmap_ical::scheduling_ical)
                .start(),
        )
    }

    /// Returns an account that is Olga. A meeting that she organises comes from
    /// this account, and the server sends invitations and cancellations for her.
    fn on(server: MockServer) -> Self {
        let account_id = server.account_id();
        let calendar_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_participant_identity("Olga", OLGA, true);
            account.seed_calendar("Work", true)
        };
        Self {
            server,
            account_id,
            calendar_id,
        }
    }

    fn sync(&self, server_schedules: bool) -> CalSync {
        let client = Client::connect(self.server.origin(), Credentials::none()).unwrap();
        self.sync_with(client, server_schedules)
    }

    fn sync_with(&self, client: Client, server_schedules: bool) -> CalSync {
        CalSync::new(client, self.account_id.clone(), self.calendar_id.clone())
            .with_server_scheduling(server_schedules)
    }

    /// Returns all messages that the server sent, as sorted (method, recipient) pairs.
    fn sent(&self) -> Vec<(String, String)> {
        let state = self.server.state();
        let state = state.lock().unwrap();
        let mut sent: Vec<_> = state
            .account(&self.account_id)
            .unwrap()
            .scheduling_outbox
            .iter()
            .map(|message| (message.method.clone(), message.recipient.clone()))
            .collect();
        sent.sort();
        sent
    }

    fn stored(&self) -> usize {
        let state = self.server.state();
        let state = state.lock().unwrap();
        state
            .account(&self.account_id)
            .unwrap()
            .calendar_events
            .len()
    }
}

/// Returns a meeting that Olga organises, with the given guests.
fn meeting(guests: &[&str]) -> String {
    let mut attendees = format!("ATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:{OLGA}\r\n");
    for guest in guests {
        attendees.push_str(&format!("ATTENDEE;PARTSTAT=NEEDS-ACTION:{guest}\r\n"));
    }
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:planning@localhost\r\n\
         SUMMARY:Planning\r\n\
         DTSTART:20260922T110000Z\r\n\
         DURATION:PT1H\r\n\
         ORGANIZER;CN=Olga:{OLGA}\r\n\
         {attendees}\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

fn request(to: &str) -> (String, String) {
    ("REQUEST".to_owned(), to.to_owned())
}

fn cancel(to: &str) -> (String, String) {
    ("CANCEL".to_owned(), to.to_owned())
}

#[test]
fn with_the_switch_on_creating_a_meeting_has_the_server_invite_the_guests() {
    let fixture = Fixture::start();
    fixture
        .sync(true)
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    assert_eq!(fixture.sent(), vec![request(IDA), request(VERA)]);
}

/// The answer to the create did not arrive, so EDS sends the same new event again.
#[test]
fn a_create_that_goes_again_keeps_the_answer_of_a_guest_and_mails_nobody() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let created = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    let answer = |status: &str| {
        let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
        let id = Id::from(created.uid.as_str());
        let event = client
            .event_get(&fixture.account_id, std::slice::from_ref(&id))
            .unwrap()
            .list
            .remove(0);
        let participants = event.participants.expect("the meeting has guests");
        let (key, _) = participants
            .iter()
            .find(|(_, guest)| guest["calendarAddress"] == VERA)
            .expect("Vera is a guest");
        let patch = json!({ format!("participants/{key}/participationStatus"): status });
        client
            .event_update(&fixture.account_id, &id, patch)
            .expect("the answer is stored");
    };
    for status in ["accepted", "declined", "tentative"] {
        answer(status);
        let sent = fixture.sent();

        let again = sync
            .save_component(&meeting(&[VERA, IDA]), None)
            .expect("the second upload finds the meeting");

        assert_eq!(again.uid, created.uid);
        assert_eq!(fixture.stored(), 1);
        let partstat = format!("PARTSTAT={}", status.to_uppercase());
        let unfolded = again.icalendar.replace("\r\n ", "");
        assert!(
            unfolded
                .lines()
                .any(|line| line.contains(VERA) && line.contains(&partstat)),
            "the answer {status} is lost: {unfolded}"
        );
        assert_eq!(fixture.sent(), sent, "{status}");
    }
}

/// The user and another client both change the title after an upload with no answer.
#[test]
fn a_create_that_goes_again_keeps_the_title_of_the_user() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let sent = meeting(&[VERA]);
    let created = sync
        .save_component(&sent, None)
        .expect("the meeting is created");
    sync.client()
        .event_update(
            &fixture.account_id,
            &Id::from(created.uid.as_str()),
            json!({ "title": "Room 2" }),
        )
        .unwrap();
    let mut creates = 0;

    let again = sync
        .save_new_component(
            Some(Base {
                icalendar: &sent,
                on_conflict: OnConflict::KeepLocal,
            }),
            &sent.replace("Planning", "Review"),
            Itip::Send,
            &mut || creates += 1,
        )
        .expect("the second upload finds the meeting");

    assert!(again.icalendar.contains("SUMMARY:Review"));
    assert_eq!((fixture.stored(), creates), (1, 0));
}

#[test]
fn with_the_switch_on_dropping_a_guest_has_the_server_cancel_to_them() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    let invited = fixture.sent().len();
    sync.save_component(&meeting(&[VERA]), Some(&saved.uid))
        .expect("the edit is saved");
    let sent = fixture.sent();
    assert!(
        sent.contains(&cancel(IDA)),
        "the dropped guest is told: {sent:?}"
    );
    assert!(sent.len() > invited, "the edit sent something: {sent:?}");
}

#[test]
fn with_the_switch_on_deleting_a_meeting_has_the_server_cancel_to_every_guest() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    sync.remove_component(&saved.uid)
        .expect("the meeting is deleted");
    assert_eq!(
        fixture.sent(),
        vec![cancel(IDA), cancel(VERA), request(IDA), request(VERA)]
    );
}

#[test]
fn with_the_switch_on_a_change_evolution_said_not_to_announce_mails_nobody() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component_with(&meeting(&[VERA, IDA]), None, Itip::Suppress)
        .expect("the meeting is created");
    sync.save_component_with(&meeting(&[VERA]), Some(&saved.uid), Itip::Suppress)
        .expect("the edit is saved");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// Evolution sets `E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE` on each delete by
/// the organizer, also after "Delete and Send Notice" (`comp-util.c`).
#[test]
fn deleting_a_meeting_the_user_organises_cancels_also_with_the_flag() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    sync.remove_component_with(&saved.uid, Itip::Suppress)
        .expect("the meeting is deleted");
    assert_eq!(
        fixture.sent(),
        vec![cancel(IDA), cancel(VERA), request(IDA), request(VERA)]
    );
    assert_eq!(fixture.stored(), 0);
}

/// Returns `meeting` as a daily series of three, with the occurrences in `excluded` removed.
fn daily(meeting: &str, excluded: &[&str]) -> String {
    let mut lines = String::from("RRULE:FREQ=DAILY;COUNT=3\r\n");
    for occurrence in excluded {
        lines.push_str(&format!("EXDATE:{occurrence}\r\n"));
    }
    meeting.replace("DURATION:PT1H\r\n", &format!("DURATION:PT1H\r\n{lines}"))
}

/// Evolution deletes one occurrence as an edit of the series that excludes it.
/// It sets the flag also after "Delete and Send Notice" (`comp-util.c`).
#[test]
fn deleting_one_occurrence_of_a_meeting_the_user_organises_cancels_it_also_with_the_flag() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component_with(&daily(&meeting(&[VERA, IDA]), &[]), None, Itip::Suppress)
        .expect("the series is created");
    sync.save_component_with(
        &daily(&meeting(&[VERA, IDA]), &["20260923T110000Z"]),
        Some(&saved.uid),
        Itip::Suppress,
    )
    .expect("the occurrence is deleted");
    assert_eq!(fixture.sent(), vec![cancel(IDA), cancel(VERA)]);
}

/// An occurrence that the series already excludes is no new deletion, so an edit with the flag mails nobody.
#[test]
fn an_edit_with_the_flag_of_a_series_with_an_old_exclusion_mails_nobody() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let series = daily(&meeting(&[VERA, IDA]), &["20260923T110000Z"]);
    let saved = sync
        .save_component_with(&series, None, Itip::Suppress)
        .expect("the series is created");
    sync.save_component_with(
        &series.replace("SUMMARY:Planning", "SUMMARY:Planning again"),
        Some(&saved.uid),
        Itip::Suppress,
    )
    .expect("the edit is saved");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// Returns [`meeting`] as Vera's invitation to Olga, with Olga's answer `status`.
fn invitation(status: &str) -> String {
    meeting(&[]).replace(
        &format!("ORGANIZER;CN=Olga:{OLGA}\r\nATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:{OLGA}"),
        &format!("ORGANIZER:{VERA}\r\nATTENDEE;PARTSTAT={status}:{OLGA}"),
    )
}

#[test]
fn an_answer_to_one_occurrence_goes_into_the_override_of_that_occurrence_only() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync
        .save_component_with(
            &daily(&invitation("NEEDS-ACTION"), &[]),
            None,
            Itip::Received { reply: false },
        )
        .expect("the guest copy is stored");
    let occurrence = invitation("DECLINED").replace(
        "DTSTART:20260922T110000Z\r\n",
        "RECURRENCE-ID:20260923T110000Z\r\nDTSTART:20260923T110000Z\r\n",
    );
    sync.answer_occurrences(&occurrence)
        .expect("the answer is saved")
        .expect("the document holds only an occurrence");
    let stored = sync.load_component(&saved.uid).unwrap().icalendar;
    let (series_part, occurrence_part) = stored
        .split_once("RECURRENCE-ID")
        .unwrap_or_else(|| panic!("no override for the occurrence: {stored}"));
    assert!(series_part.contains("PARTSTAT=NEEDS-ACTION"), "{stored}");
    assert!(occurrence_part.contains("PARTSTAT=DECLINED"), "{stored}");
}

/// Stores the copy of a daily meeting of Vera that Olga received. Returns its
/// id and the answer of Olga to the second date: she declines it.
fn received_series(sync: &CalSync) -> (String, String) {
    let saved = sync
        .save_component_with(
            &daily(&invitation("NEEDS-ACTION"), &[]),
            None,
            Itip::Received { reply: false },
        )
        .expect("the guest copy is stored");
    let occurrence = invitation("DECLINED").replace(
        "DTSTART:20260922T110000Z\r\n",
        "RECURRENCE-ID:20260923T110000Z\r\nDTSTART:20260923T110000Z\r\n",
    );
    (saved.uid, occurrence)
}

/// Whether the stored copy `id` holds the answer of [`received_series`].
fn holds_the_answer(sync: &CalSync, id: &str) -> bool {
    let stored = sync.load_component(id).unwrap().icalendar;
    stored
        .split_once("RECURRENCE-ID")
        .is_some_and(|(_, occurrence)| occurrence.contains("PARTSTAT=DECLINED"))
}

#[test]
fn an_answer_to_one_occurrence_has_the_server_reply_to_the_organizer() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, occurrence) = received_series(&sync);

    sync.answer_occurrences(&occurrence)
        .expect("the answer is saved")
        .expect("the document holds only an occurrence");

    assert!(holds_the_answer(&sync, &id));
    assert_eq!(fixture.sent(), vec![("REPLY".to_owned(), VERA.to_owned())]);
}

/// EDS gives a received answer with no reply when the calendar backend sent
/// the answer itself. The server then sends nothing.
#[test]
fn a_received_answer_to_one_occurrence_with_no_reply_sends_nothing() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, occurrence) = received_series(&sync);

    sync.save_component_with(&occurrence, None, Itip::Received { reply: false })
        .expect("the answer is saved");

    assert!(holds_the_answer(&sync, &id));
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// Only a changed server state makes the answer go again. A different failure
/// reaches the user, and the answer is not sent a second time.
#[test]
fn a_failed_answer_to_one_occurrence_is_not_sent_again() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, occurrence) = received_series(&sync);
    fixture
        .server
        .fail_next_method_with_status("CalendarEvent/set", 500);

    sync.answer_occurrences(&occurrence)
        .expect_err("the server failed the write");

    assert!(!holds_the_answer(&sync, &id));
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// A change by another client between the read and the write of the answer
/// gives `stateMismatch`. The answer then goes again on the new copy.
#[test]
fn an_answer_to_one_occurrence_goes_again_after_a_change_of_another_client() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, occurrence) = received_series(&sync);
    let gate = Arc::new(race::Gate::default());
    let transport = race::DelayedDeliveryTransport::new(Arc::clone(&gate), "CalendarEvent/get");
    let gated = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let answering = fixture.sync_with(gated, true);
    let answer = thread::spawn(move || answering.answer_occurrences(&occurrence));

    gate.wait_for_start();
    let loaded = sync.load_component(&id).unwrap().icalendar;
    let moved = loaded.replace("SUMMARY:Planning", "SUMMARY:Planning (moved)");
    sync.save_component_with(&moved, Some(&id), Itip::Received { reply: false })
        .expect("the other change is saved");
    gate.release();

    answer
        .join()
        .unwrap()
        .expect("the answer goes again on the new copy")
        .expect("the document holds only an occurrence");
    assert!(holds_the_answer(&sync, &id));
    let stored = sync.load_component(&id).unwrap().icalendar;
    assert!(stored.contains("SUMMARY:Planning (moved)"), "{stored}");
}

/// Each change of another client refuses the answer once. The organizer gets one reply.
#[test]
fn an_answer_to_one_occurrence_goes_again_after_each_change_of_another_client() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, occurrence) = received_series(&sync);
    let (other, other_id) = (fixture.sync(true), id.clone());
    let reads = AtomicU32::new(0);
    let transport = race::AfterEachTransport::new("CalendarEvent/get", move || {
        if reads.fetch_add(1, Ordering::SeqCst) < 4 {
            let loaded = other.load_component(&other_id).unwrap().icalendar;
            let edited = loaded.replace("SUMMARY:Planning", "SUMMARY:Planning+");
            other
                .save_component_with(&edited, Some(&other_id), Itip::Received { reply: false })
                .expect("the other change is saved");
        }
    });
    let busy = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();

    fixture
        .sync_with(busy, true)
        .answer_occurrences(&occurrence)
        .expect("the answer is saved")
        .expect("the document holds only an occurrence");

    assert!(holds_the_answer(&sync, &id));
    let stored = sync.load_component(&id).unwrap().icalendar;
    assert!(stored.contains("SUMMARY:Planning++++"), "{stored}");
    assert_eq!(fixture.sent(), vec![("REPLY".to_owned(), VERA.to_owned())]);
}

/// With the switch off, a delete by the organizer with the flag asks the
/// server for no message. Evolution sends the cancellation then.
#[test]
fn with_the_switch_off_the_organizer_deletes_a_meeting_with_the_flag_and_the_server_sends_nothing()
{
    let fixture = Fixture::start();
    let sync = fixture.sync(false);
    let saved = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");

    sync.remove_component_with(&saved.uid, Itip::Suppress)
        .expect("the meeting is deleted");

    assert_eq!(fixture.stored(), 0);
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// The server refuses `sendSchedulingMessages`, so the edit fails if it asks the server to send.
#[test]
fn a_guest_who_deletes_one_occurrence_with_the_flag_sends_no_answer() {
    let fixture = Fixture::on(
        MockServer::builder()
            .itip_writer(jmap_ical::scheduling_ical)
            .without_scheduling()
            .start(),
    );
    let sync = fixture.sync(true);
    let invitation = |excluded: &[&str]| {
        daily(&meeting(&[]), excluded).replace(
            &format!("ORGANIZER;CN=Olga:{OLGA}\r\nATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:{OLGA}"),
            &format!("ORGANIZER:{VERA}\r\nATTENDEE;PARTSTAT=ACCEPTED:{OLGA}"),
        )
    };
    let saved = sync
        .save_component_with(&invitation(&[]), None, Itip::Received { reply: false })
        .expect("the guest copy is stored");
    sync.save_component_with(
        &invitation(&["20260923T110000Z"]),
        Some(&saved.uid),
        Itip::Suppress,
    )
    .expect("the guest deletes the occurrence");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

#[test]
fn a_guest_who_deletes_with_the_flag_sends_no_answer() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let invitation = meeting(&[]).replace(
        &format!("ORGANIZER;CN=Olga:{OLGA}\r\nATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:{OLGA}"),
        &format!("ORGANIZER:{VERA}\r\nATTENDEE;PARTSTAT=ACCEPTED:{OLGA}"),
    );
    let saved = sync
        .save_component_with(&invitation, None, Itip::Received { reply: false })
        .expect("the guest copy is stored");
    sync.remove_component_with(&saved.uid, Itip::Suppress)
        .expect("the guest copy is deleted");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
    assert_eq!(fixture.stored(), 0);
}

#[test]
fn with_the_switch_off_the_server_is_never_asked_to_mail_anyone() {
    let fixture = Fixture::start();
    let sync = fixture.sync(false);
    let saved = sync
        .save_component(&meeting(&[VERA, IDA]), None)
        .expect("the meeting is created");
    sync.save_component(&meeting(&[VERA]), Some(&saved.uid))
        .expect("the edit is saved");
    sync.remove_component(&saved.uid)
        .expect("the meeting is deleted");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

#[test]
fn the_switch_is_off_unless_turned_on() {
    let fixture = Fixture::start();
    let client = Client::connect(fixture.server.origin(), Credentials::none()).unwrap();
    let sync = CalSync::new(
        client,
        fixture.account_id.clone(),
        fixture.calendar_id.clone(),
    );
    assert!(!sync.server_schedules());
    sync.save_component(&meeting(&[VERA]), None)
        .expect("the meeting is created");
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
    assert!(fixture.sync(true).server_schedules());
}

/// §5.9.2: the server refuses a change with a guest that it cannot reach (the
/// mock, like Stalwart, delivers only to `mailto:`). The caller gets an error, not
/// a stored meeting about which nobody knows.
#[test]
fn a_guest_the_server_cannot_reach_fails_the_create_and_nothing_is_stored() {
    let fixture = Fixture::start();
    let unreachable = meeting(&["urn:uuid:5f0c9a4e-0000-4000-8000-000000000001"]);
    let failure = fixture
        .sync(true)
        .save_component(&unreachable, None)
        .expect_err("the server refuses to schedule a guest it cannot reach");
    assert!(
        matches!(
            &failure,
            SyncError::Unscheduled(Unscheduled::Unreachable { addresses })
                if addresses == &["urn:uuid:5f0c9a4e-0000-4000-8000-000000000001"]
        ),
        "the refusal names the guest no mail can reach: {failure:?}"
    );
    assert_eq!(fixture.stored(), 0);
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// The server refuses an edit that adds such a guest in the same way. The refusal
/// names only the unreachable guest, and the stored meeting does not change.
#[test]
fn adding_a_guest_the_server_cannot_reach_fails_the_edit_and_names_only_them() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let stored = sync.save_component(&meeting(&[VERA]), None).unwrap();
    let unreachable = "urn:uuid:5f0c9a4e-0000-4000-8000-000000000002";
    let failure = sync
        .save_component(&meeting(&[VERA, unreachable]), Some(&stored.uid))
        .expect_err("the server refuses to schedule a guest it cannot reach");
    assert_eq!(
        failure_addresses(&failure),
        Some(vec![unreachable.to_owned()]),
        "{failure:?}"
    );
    assert_eq!(fixture.sent(), vec![request(VERA)]);
}

/// The refusal of a delete names nobody: the sync layer does not load the event
/// before removal, so it has no guest list. The delete still fails, so the
/// meeting stays and the guests do not wait for a cancelled meeting.
#[test]
fn a_refused_delete_is_a_scheduling_refusal_too() {
    let fixture = Fixture::start();
    let unreachable = "urn:uuid:5f0c9a4e-0000-4000-8000-000000000003";
    let stored = fixture
        .sync(false)
        .save_component(&meeting(&[unreachable]), None)
        .unwrap();
    let failure = fixture
        .sync(true)
        .remove_component(&stored.uid)
        .expect_err("the server cannot send the cancellation");
    assert_eq!(failure_addresses(&failure), Some(Vec::new()), "{failure:?}");
    assert_eq!(fixture.stored(), 1, "the meeting is still there");
}

/// A server that does not implement `sendSchedulingMessages` and reports this
/// (`invalidArguments`, RFC 8620 section 3.9) causes each change to fail with
/// [`Unscheduled::NotImplemented`] while the switch is on. Only the user can
/// set the switch to off.
#[test]
fn a_server_that_does_not_schedule_fails_each_change_while_the_switch_is_on() {
    let fixture = Fixture::on(
        MockServer::builder()
            .itip_writer(jmap_ical::scheduling_ical)
            .without_scheduling()
            .start(),
    );
    let failure = fixture
        .sync(true)
        .save_component(&meeting(&[VERA]), None)
        .expect_err("the server refuses the argument");
    assert!(
        matches!(failure, SyncError::Unscheduled(Unscheduled::NotImplemented)),
        "{failure:?}"
    );
    assert_eq!(fixture.stored(), 0);

    let stored = fixture
        .sync(false)
        .save_component(&meeting(&[VERA]), None)
        .expect("with the switch off the server is never asked");
    for failure in [
        fixture
            .sync(true)
            .save_component(&meeting(&[VERA, IDA]), Some(&stored.uid))
            .expect_err("an edit is refused too"),
        fixture
            .sync(true)
            .remove_component(&stored.uid)
            .expect_err("and so is a delete"),
    ] {
        assert!(
            matches!(failure, SyncError::Unscheduled(Unscheduled::NotImplemented)),
            "{failure:?}"
        );
    }
    assert_eq!(fixture.stored(), 1);
    assert_eq!(fixture.sent(), Vec::<(String, String)>::new());
}

/// The same server with the switch off gets no request and refuses nothing. The
/// guests still sync as data, and Evolution sends mail to them.
#[test]
fn a_server_that_does_not_schedule_is_fine_with_the_switch_off() {
    let fixture = Fixture::on(
        MockServer::builder()
            .itip_writer(jmap_ical::scheduling_ical)
            .without_scheduling()
            .start(),
    );
    let sync = fixture.sync(false);
    let stored = sync.save_component(&meeting(&[VERA]), None).unwrap();
    assert!(stored.icalendar.contains(VERA), "{}", stored.icalendar);
    sync.save_component(&meeting(&[VERA, IDA]), Some(&stored.uid))
        .unwrap();
    sync.remove_component(&stored.uid).unwrap();
    assert_eq!(fixture.stored(), 0);
}

fn failure_addresses(failure: &SyncError) -> Option<Vec<String>> {
    match failure {
        SyncError::Unscheduled(Unscheduled::Unreachable { addresses }) => Some(addresses.clone()),
        _ => None,
    }
}

/// Stores a daily meeting of Vera in Berlin, and gives its id and its text with the answer
/// "declined" of Olga, as "Send RSVP" in the calendar sends them.
fn series_in_berlin(sync: &CalSync) -> (String, String) {
    let series = daily(&invitation("NEEDS-ACTION"), &[]).replace(
        "DTSTART:20260922T110000Z",
        "DTSTART;TZID=Europe/Berlin:20260922T130000",
    );
    let saved = sync
        .save_component_with(&series, None, Itip::Received { reply: false })
        .expect("the guest copy is stored");
    let answer = series
        .replace("NEEDS-ACTION", "DECLINED")
        .replace("UID:planning@localhost", &format!("UID:{}", saved.uid))
        .replace("VERSION:2.0", "VERSION:2.0\r\nMETHOD:REPLY");
    (saved.uid, answer)
}

/// The rows of the calendar can be older than the event on the server.
#[test]
fn an_answer_from_the_calendar_changes_only_the_status_of_the_user() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, answer) = series_in_berlin(&sync);
    let loaded = sync.load_component(&id).unwrap().icalendar;
    let renamed = loaded.replace("SUMMARY:Planning", "SUMMARY:Planning (new)");
    sync.save_component_with(&renamed, Some(&id), Itip::Received { reply: false })
        .expect("another client renames the meeting");

    sync.answer_known(&answer, true)
        .expect("the answer is sent");
    let stored = sync.load_component(&id).unwrap().icalendar;
    assert!(stored.contains("SUMMARY:Planning (new)"), "{stored}");
    assert!(stored.contains("PARTSTAT=DECLINED"), "{stored}");
    assert_eq!(fixture.sent(), vec![("REPLY".to_owned(), VERA.to_owned())]);

    sync.answer_known(&answer, true)
        .expect("the server has the answer");
    assert_eq!(fixture.sent().len(), 1, "the organizer got one answer");
}

/// Each change of another client refuses the answer once. The organizer gets one reply.
#[test]
fn an_answer_from_the_calendar_goes_again_after_a_change_of_another_client() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let (id, answer) = series_in_berlin(&sync);
    let other = fixture.sync(true);
    let changes = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&changes);
    let transport = race::AfterEachTransport::new("CalendarEvent/get", move || {
        let change = seen.fetch_add(1, Ordering::SeqCst);
        if change < 2 {
            let loaded = other.load_component(&id).unwrap().icalendar;
            let renamed = loaded.replace("SUMMARY:", &format!("SUMMARY:{change}"));
            other
                .save_component_with(&renamed, Some(&id), Itip::Received { reply: false })
                .expect("the other change is saved");
        }
    });
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    fixture
        .sync_with(client, true)
        .answer_known(&answer, true)
        .expect("the answer goes again");
    assert!(changes.load(Ordering::SeqCst) >= 3);
    assert_eq!(fixture.sent(), vec![("REPLY".to_owned(), VERA.to_owned())]);
}

#[test]
fn an_answer_from_the_calendar_does_not_go_to_an_own_meeting() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    let saved = sync.save_component(&meeting(&[VERA]), None).unwrap();
    let sent = fixture.sent();
    let answer = meeting(&[VERA])
        .replace("ACCEPTED", "DECLINED")
        .replace("UID:planning@localhost", &format!("UID:{}", saved.uid));
    let refused = sync.answer_known(&answer, true);
    assert!(matches!(refused, Err(SyncError::OwnMeeting)), "{refused:?}");
    assert_eq!(fixture.sent(), sent);
}

/// Evolution names an unchanged day of a series in UTC.
#[test]
fn an_answer_to_a_day_in_utc_goes_to_that_day_of_the_series() {
    let fixture = Fixture::start();
    let sync = fixture.sync(true);
    series_in_berlin(&sync);
    let day = invitation("DECLINED").replace(
        "DTSTART:20260922T110000Z\r\n",
        "RECURRENCE-ID:20260923T110000Z\r\nDTSTART;TZID=Europe/Berlin:20260923T130000\r\n",
    );
    sync.answer_occurrences(&day).expect("the answer is saved");
    let state = fixture.server.state();
    let state = state.lock().unwrap();
    let account = state.account(&fixture.account_id).unwrap();
    let mut events = account.calendar_events.iter();
    let (_, event) = events.next().unwrap();
    let days = event.recurrence_overrides.as_ref().unwrap();
    let days: Vec<_> = days.keys().map(String::as_str).collect();
    assert_eq!(days, ["2026-09-23T13:00:00"]);
}
