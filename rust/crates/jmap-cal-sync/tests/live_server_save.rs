// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests `CalSync::save_component`/`remove_component` end to end against a real
//! JMAP server. `ECalMetaBackend::save_component_sync`/`remove_component_sync`
//! call these sync-layer functions.
//!
//! `jmap-client/tests/live_server.rs` proves the `CalendarEvent/set` round
//! trips against a real Stalwart server directly through `Client`.
//! `jmap-cal-sync/tests/live_server.rs` proves `CalSync::free_busy` (a
//! read-side decision) against it. This file tests
//! `CalSync::save_component`/`remove_component`: the
//! iCalendar-to-`CalendarEvent` mapping (`jmap_ical::ical_to_event`) and the
//! create/update decision of `save_component`.
//! `jmap-book-sync/tests/live_server.rs` tests the same for
//! `BookSync::save_contact`/`remove_contact`. The mock-server counterpart is
//! `jmap-cal-sync/tests/save.rs` (on `jmap-mockd`). This file uses the same
//! recipe as `jmap-book-sync`.
//!
//! ## Running it
//!
//! The environment is the same as for `jmap-cal-sync/tests/live_server.rs`.
//! Refer to `docs/manual-test-live-server.md`. Set the
//! `JMAP_LIVE_SERVER_URL`/`_WRITE_USER`/`_WRITE_PASSWORD` variables that the
//! `jmap-client` write-path tests use, then run:
//!
//! ```console
//! $ cargo test -p evolution-jmap-cal-sync --test live_server_save -- --ignored
//! ```
//!
//! No `--features live-server` gate is necessary. As for the other live-server
//! files of this crate, `#[ignore]` alone keeps the tests out of a plain
//! `cargo test`.
//!
//! The tests skip when `JMAP_LIVE_SERVER_WRITE_USER` is unset. When that
//! variable is set, a missing `_WRITE_PASSWORD` or `JMAP_LIVE_SERVER_URL` causes a panic.

mod common;

use common::blob_faults::{BlobFault, blob_builder};
use jmap_cal_sync::{Base, CalSync, Itip, OnConflict};
use jmap_ical::{read_inline_attachments, read_occurrence_inline_attachments};
use jmap_proto::Id;
use jmap_proto::calendars::Calendar;
use jmap_proto::session::CAPABILITY_CALENDARS;
use jmap_test_support::{LiveAccount, connect_for_write, unique_suffix};
use serde_json::json;

/// Saves a new iCalendar VEVENT with `CalSync::save_component` and confirms it
/// with `list_existing`. Changes the summary, as the appointment editor of
/// Evolution does on a rename, and confirms with `load_component`. Then removes
/// the event with `remove_component` and confirms that it is gone.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn saving_then_removing_an_event_round_trips_through_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    assert_ne!(
        saved.uid, local_uid,
        "the locally invented UID must not be sent as the JMAP id"
    );
    assert!(
        saved.icalendar.contains(&summary),
        "the created event should carry the summary we sent: {}",
        saved.icalendar
    );

    let (_, existing) = sync.list_existing().expect("listing the calendar failed");
    assert!(
        existing.iter().any(|event| event.uid == saved.uid),
        "the newly created event should be listed in its calendar"
    );

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    let updated = sync
        .save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    assert_eq!(updated.uid, saved.uid, "an edit must not change the id");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the edit should be visible on reload: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
    let (_, remaining) = sync
        .list_existing()
        .expect("listing the calendar failed after removal");
    assert!(
        !remaining.iter().any(|event| event.uid == saved.uid),
        "the removed event should no longer be listed"
    );
}

/// Returns the first `RRULE` line in an iCalendar document, or `None`.
fn rrule_line(icalendar: &str) -> Option<&str> {
    icalendar.lines().find(|line| line.starts_with("RRULE:"))
}

/// Saves a recurring `VEVENT`, then saves an edit that changes only its
/// summary. The reloaded `RRULE` must be exactly the `RRULE` that the server
/// returned on create. `patch::diff_recurrence` sends `recurrenceRule` only
/// when the baseline differs from the edit. The baseline is the server event,
/// rendered to iCalendar and parsed again. Thus the `RRULE` spelling of
/// Stalwart is not read as a user edit, which can narrow or drop the rule. This
/// test checks that guard with a real Stalwart round trip, not with the `RRULE`
/// strings of `jmap-mockd`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_a_recurring_events_rrule_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-rrule-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-rrule-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;WKST=SU\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let rrule = rrule_line(&saved.icalendar)
        .expect("the created event should carry the RRULE we sent")
        .to_owned();

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert_eq!(
        rrule_line(&reloaded.icalendar),
        Some(rrule.as_str()),
        "an edit that never touched recurrence must not narrow or drop the server's own RRULE: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with an `RRULE`, then saves an edit that adds `COUNT` to
/// the rule. The reloaded `RRULE` must have the new rule, not the old one.
/// `patch::diff_recurrence` sends the full edited `recurrenceRule` when it
/// differs from the baseline. The rule-editing tests of `tests/save.rs` (for
/// example `the_weeks_of_the_year_a_rule_repeats_in_reach_the_server`) prove
/// this against `jmap-mockd`. This test checks the edit itself with a real
/// Stalwart round trip. The test above checks only the guard.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn changing_an_events_recurrence_rule_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-rrule-edit-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-rrule-edit-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=TU;WKST=SU\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let old_rrule = rrule_line(&saved.icalendar)
        .expect("the created event should carry the RRULE we sent")
        .to_owned();

    let edited_icalendar = saved
        .icalendar
        .replacen(&old_rrule, &format!("{old_rrule};COUNT=5"), 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert_ne!(
        rrule_line(&reloaded.icalendar),
        Some(old_rrule.as_str()),
        "the rule edit should have reached the server: {}",
        reloaded.icalendar
    );
    assert!(
        rrule_line(&reloaded.icalendar)
            .expect("the edited event should still carry an RRULE")
            .contains("COUNT=5"),
        "the reloaded RRULE should carry the new rule part: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Returns the `CATEGORIES` line of an iCalendar document, or `None`.
fn categories_line(icalendar: &str) -> Option<&str> {
    icalendar
        .lines()
        .find(|line| line.starts_with("CATEGORIES"))
}

/// Saves a `VEVENT` with two tags, and one tag has a comma (this also tests the
/// `CATEGORIES` escaping). Then saves an edit that changes only the summary.
/// The reloaded `CATEGORIES` line must not change. `patch::diff_keywords` sends
/// `keywords` only when the baseline (the server event, rendered to iCalendar
/// and parsed again) differs from the edit. `diff_recurrence`/`diff_overrides`
/// use the same guard for `RRULE`/overrides. Here, the guard prevents a
/// misreading of the `CATEGORIES` spelling of Stalwart as a tag change by the
/// user. This test checks that guard with a real Stalwart round trip, not with
/// the `CATEGORIES` strings of `jmap-mockd`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_an_events_categories_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-categories-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-categories-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         CATEGORIES:Berlin\\, offsite,travel\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let categories = categories_line(&saved.icalendar)
        .expect("the created event should carry the CATEGORIES we sent")
        .to_owned();

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert_eq!(
        categories_line(&reloaded.icalendar),
        Some(categories.as_str()),
        "an edit that never touched tags must not drop or reword the server's own CATEGORIES: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with one `CATEGORIES` tag, then saves an edit that adds a
/// second tag to the same line. The reloaded `CATEGORIES` must have the two
/// tags. `patch::diff_keywords` sends `keywords/<tag>` for the new tag only.
/// `adding_a_tag_to_a_tagged_event_keeps_the_other_tag` in
/// `tests/save.rs` proves this against `jmap-mockd`. This test checks the edit
/// itself with a real Stalwart round trip. The test above checks only the
/// guard.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn adding_a_tag_to_an_events_categories_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-addtag-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-addtag-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         CATEGORIES:offsite\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let categories = categories_line(&saved.icalendar)
        .expect("the created event should carry the CATEGORIES we sent");
    assert!(categories.contains("offsite"), "{categories}");

    let edited_icalendar = saved
        .icalendar
        .replace("CATEGORIES:offsite", "CATEGORIES:offsite,travel");
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    let reloaded_categories = categories_line(&reloaded.icalendar)
        .expect("the edited event should still carry a CATEGORIES line");
    assert!(
        reloaded_categories.contains("offsite") && reloaded_categories.contains("travel"),
        "adding a tag must reach the server alongside the one already there: {reloaded_categories}"
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Another client can store a tag with more spaces than the `CATEGORIES` line
/// shows. The removal must name the key of the server.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn removing_a_tag_with_more_spaces_reaches_the_real_server() {
    let (Some(client), Some(writer)) = (connect_for_write(), connect_for_write()) else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");
    let sync = CalSync::new(writer, account_id.clone(), calendar_id);

    let name = format!("agent-calsync-spacedtag-{}", unique_suffix());
    let saved = sync
        .save_component(
            &format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{name}@localhost\r\n\
                 SUMMARY:{name}\r\nDTSTART:20260922T130000Z\r\nDURATION:PT1H\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
            ),
            None,
        )
        .expect("CalendarEvent/set create failed against the real server");
    let id = Id::from(saved.uid.as_str());
    let tags = json!({"keywords": {" big  trip": true, "offsite": true}});
    client
        .event_update(&account_id, &id, tags)
        .expect("CalendarEvent/set update failed against the real server");

    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    let line = categories_line(&shown).expect("a line with the tags");
    assert!(line.contains("trip"), "{line}");
    sync.save_component(&shown.replace(line, "CATEGORIES:offsite"), Some(&saved.uid))
        .expect("the removal of the tag failed against the real server");
    let kept = client
        .event_get(&account_id, std::slice::from_ref(&id))
        .unwrap()
        .list
        .remove(0)
        .keywords;
    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");

    assert_eq!(kept, Some([("offsite".to_owned(), json!(true))].into()));
}

/// Returns the `LOCATION` line of an iCalendar document, or `None`.
fn location_line(icalendar: &str) -> Option<&str> {
    icalendar.lines().find(|line| line.starts_with("LOCATION"))
}

/// Saves a `VEVENT` with one `LOCATION`, then saves an edit that changes only
/// the summary. The reloaded `LOCATION` line must not change.
/// `patch::diff_locations` sends `locations/<key>/name` only when the baseline
/// (the server event, rendered to iCalendar and parsed again) names a different
/// place than the edit. `diff_recurrence`/`diff_keywords`/`diff_overrides` use
/// the same guard for their properties. Here, the guard prevents a misreading
/// of the Stalwart `LOCATION`/`X-JMAP-KEY` round trip as a rename or clear.
/// This test checks that guard with a real Stalwart round trip, not with the
/// `jmap-mockd` model (`a_place_that_did_not_change_is_not_sent_at_all` in
/// `tests/save.rs`).
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_an_events_location_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-location-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-location-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         LOCATION:Room 42\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let location = location_line(&saved.icalendar)
        .expect("the created event should carry the LOCATION we sent")
        .to_owned();

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert_eq!(
        location_line(&reloaded.icalendar),
        Some(location.as_str()),
        "an edit that never touched the place must not drop or reword the server's own LOCATION: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with one `LOCATION`. Then saves an edit that writes the
/// `LOCATION` line again with a new name and without its `X-JMAP-KEY`, as the
/// appointment editor of Evolution does. (The editor has no UI concept of a
/// key.) The reloaded event must show the new name on the server entry, not on
/// a second, duplicate entry. `patch::diff_locations` uses the key of the one
/// server entry (there is only one place to rename). It patches
/// `locations/<key>/name` under that key, never the full property.
/// `a_place_renamed_without_its_key_still_reaches_the_servers_own_entry` in
/// `tests/save.rs` proves this against `jmap-mockd`. This test checks the
/// rename itself with a real Stalwart round trip. The test above checks only
/// the guard.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn renaming_an_events_location_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!(
        "agent-calsync-location-rename-{}@localhost",
        unique_suffix()
    );
    let summary = format!("agent-calsync-location-rename-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         LOCATION:Room 42\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let location_before = location_line(&saved.icalendar)
        .expect("the created event should carry the LOCATION we sent")
        .to_owned();

    let edited_icalendar = saved
        .icalendar
        .replace(&location_before, "LOCATION:Room 43");
    assert!(
        edited_icalendar.contains("LOCATION:Room 43"),
        "{edited_icalendar}"
    );
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the renamed event failed");

    let location_lines: Vec<&str> = reloaded
        .icalendar
        .lines()
        .filter(|line| line.starts_with("LOCATION"))
        .collect();
    assert_eq!(
        location_lines.len(),
        1,
        "the rename must patch the server's own entry, not create a second one: {}",
        reloaded.icalendar
    );
    assert!(
        location_lines[0].ends_with(":Room 43"),
        "the renamed place must reach the server: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Returns the `CONFERENCE` line of an iCalendar document, or `None`.
fn conference_line(icalendar: &str) -> Option<&str> {
    icalendar
        .lines()
        .find(|line| line.starts_with("CONFERENCE"))
}

/// Saves a `VEVENT` with one `CONFERENCE` (RFC 7986 section 5.11), then saves
/// an edit that changes only the summary. The reloaded `CONFERENCE` line must
/// not change. `patch::diff_virtual_locations` sends
/// `virtualLocations/<key>/uri` only when the baseline (the server event,
/// rendered to iCalendar and parsed again) names a different online place than
/// the edit. `diff_locations` uses the same guard for `LOCATION`. Here, the
/// guard prevents a misreading of the Stalwart `CONFERENCE`/`X-JMAP-KEY` round
/// trip as a rename or clear. This test checks that guard with a real Stalwart
/// round trip, not with the `jmap-mockd` model
/// (`a_place_that_did_not_change_is_not_sent_at_all` in `tests/save.rs`).
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_an_events_conference_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-conference-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-conference-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         CONFERENCE;VALUE=URI:https://meet.example.com/planning\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let conference = conference_line(&saved.icalendar)
        .expect("the created event should carry the CONFERENCE we sent")
        .to_owned();

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert_eq!(
        conference_line(&reloaded.icalendar),
        Some(conference.as_str()),
        "an edit that never touched the place to join online must not drop or reword the server's own CONFERENCE: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with one `CONFERENCE`, then saves an edit that changes only
/// the URI in that line. The edit keeps the `X-JMAP-KEY` that the server gave
/// on create, as a client that knows the key does. The reloaded event must show
/// the new address on the server entry, not on a second, duplicate entry.
/// `patch::diff_virtual_locations` finds the entry by the server key and writes
/// only `virtualLocations/<key>/uri`. All other members stay.
/// `moving_where_an_event_is_joined_online_patches_the_link_in_place` in
/// `tests/save.rs` proves this against `jmap-mockd`. This test checks the
/// change itself with a real Stalwart round trip. The test above checks only
/// the guard.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn renaming_an_events_conference_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!(
        "agent-calsync-conference-rename-{}@localhost",
        unique_suffix()
    );
    let summary = format!("agent-calsync-conference-rename-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         CONFERENCE;VALUE=URI:https://meet.example.com/planning\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let conference_before = conference_line(&saved.icalendar)
        .expect("the created event should carry the CONFERENCE we sent")
        .to_owned();

    let conference_after = conference_before.replace(
        "https://meet.example.com/planning",
        "https://meet.example.com/planning-2",
    );
    assert_ne!(
        conference_before, conference_after,
        "the rewrite must actually change the URI: {conference_before}"
    );
    let edited_icalendar = saved
        .icalendar
        .replace(&conference_before, &conference_after);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the renamed event failed");

    let conference_lines: Vec<&str> = reloaded
        .icalendar
        .lines()
        .filter(|line| line.starts_with("CONFERENCE"))
        .collect();
    assert_eq!(
        conference_lines.len(),
        1,
        "the rename must patch the server's own entry, not create a second one: {}",
        reloaded.icalendar
    );
    assert!(
        conference_lines[0].ends_with(":https://meet.example.com/planning-2"),
        "the renamed conference must reach the server: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

fn attach_line(icalendar: &str) -> Option<&str> {
    icalendar.lines().find(|line| line.starts_with("ATTACH"))
}

/// Saves a `VEVENT` with one `ATTACH`, then saves an edit that changes only the
/// summary. The `ATTACH` is an https URI, because `jmap_ical` never reads a
/// `file:` URI. The reloaded `ATTACH` line must not change. `patch::diff_links`
/// sends `links/<key>/href` only when the baseline (the server event, rendered
/// to iCalendar and parsed again) names a different address than the edit.
/// `diff_locations` and `diff_virtual_locations` use the same guard. Here, the
/// guard prevents a misreading of the Stalwart `ATTACH`/`X-JMAP-KEY` round trip
/// as an address change. This test checks that guard with a real Stalwart round
/// trip, not with the `jmap-mockd` model (the links tests in `tests/save.rs`).
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_an_events_attach_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-attach-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-attach-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         ATTACH:https://files.example.com/planning.pdf\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let attach = attach_line(&saved.icalendar)
        .expect("the created event should carry the ATTACH we sent")
        .to_owned();

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert_eq!(
        attach_line(&reloaded.icalendar),
        Some(attach.as_str()),
        "an edit that never touched the attachment must not drop or reword the server's own ATTACH: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// The client has the content of the file from its upload, so neither a save nor a refresh
/// downloads it.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_save_does_not_download_its_own_file_again() {
    let Some(account) = LiveAccount::write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let fault = BlobFault::default();
    let client = account.connect_with(blob_builder(&fault));
    let account_id = client.primary_account(CAPABILITY_CALENDARS).unwrap();
    let calendars = client.calendars(&account_id).unwrap();
    let calendar_id = calendars[0].id.clone().unwrap();
    let sync = CalSync::new(client, account_id, calendar_id);
    let summary = format!("agent-calsync-file-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{summary}@localhost\r\n\
         SUMMARY:{summary}\r\nDTSTART;TZID=Europe/Berlin:20260922T130000\r\nDURATION:PT1H\r\n\
         ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/plain;FILENAME=a.txt:aGVsbG8=\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );

    let (tag, _) = sync.list_existing().unwrap();
    fault.reset_downloads();
    let saved = sync.save_component(&icalendar, None).unwrap();
    let after_create = fault.downloads();
    fault.reset_downloads();
    let title = format!("SUMMARY:{summary}");
    let edited = saved.icalendar.replace(&title, &format!("{title}-2"));
    let base = Base {
        icalendar: &saved.icalendar,
        on_conflict: OnConflict::Fail,
    };
    let changed = sync
        .save_component_since(Some(base), &edited, Some(&saved.uid), Itip::Suppress)
        .unwrap();
    let after_edit = fault.downloads();
    fault.reset_downloads();
    let earlier = |uid: &str| (uid == saved.uid).then(|| changed.icalendar.clone());
    let changes = sync.get_changes_with_earlier(&tag, &earlier).unwrap();
    let refreshed = changes.changed.iter().find(|info| info.uid == saved.uid);
    let after_refresh = fault.downloads();
    let loaded = sync.load_component(&saved.uid).unwrap();
    sync.remove_component(&saved.uid).unwrap();

    let files = jmap_ical::read_inline_attachments(&loaded.icalendar).unwrap();
    assert_eq!(files.len(), 1, "{}", loaded.icalendar);
    assert_eq!(files[0].data, b"hello");
    assert!(changed.icalendar.contains(&format!("{title}-2")));
    assert_eq!(changed.icalendar, loaded.icalendar);
    assert_eq!(refreshed.unwrap().icalendar, loaded.icalendar);
    assert_eq!((after_create, after_edit, after_refresh), (0, 0, 0));
}

/// Saves a `VEVENT` with one `ATTACH`, then saves an edit that changes only the
/// URI in that line. The edit keeps the `X-JMAP-KEY` that the server gave on
/// create, as a client that knows the key does. The reloaded event must show
/// the new address on the server entry, not on a second, duplicate entry.
/// `patch::diff_links` finds the entry by the server key and confirms it with
/// the href match of `the_servers_own_entry`. Then it writes only
/// `links/<key>/href`. All other members stay.
/// `moving_an_attachment_patches_the_entry_the_server_chose` in `tests/save.rs`
/// proves this against `jmap-mockd`. This test checks the href change itself
/// with a real Stalwart round trip. The test above checks only the guard.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn renaming_an_events_attachment_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-attach-rename-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-attach-rename-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         ATTACH:https://files.example.com/planning.pdf\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let attach_before = attach_line(&saved.icalendar)
        .expect("the created event should carry the ATTACH we sent")
        .to_owned();

    let attach_after = attach_before.replace(
        "https://files.example.com/planning.pdf",
        "https://files.example.com/planning-2.pdf",
    );
    assert_ne!(
        attach_before, attach_after,
        "the rewrite must actually change the URI: {attach_before}"
    );
    let edited_icalendar = saved.icalendar.replace(&attach_before, &attach_after);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the renamed event failed");

    let attach_lines: Vec<&str> = reloaded
        .icalendar
        .lines()
        .filter(|line| line.starts_with("ATTACH"))
        .collect();
    assert_eq!(
        attach_lines.len(),
        1,
        "the rehref must patch the server's own entry, not create a second one: {}",
        reloaded.icalendar
    );
    assert!(
        attach_lines[0].ends_with(":https://files.example.com/planning-2.pdf"),
        "the renamed attachment must reach the server: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a recurring `VEVENT` and deletes one occurrence (an `EXDATE`). Then
/// saves a second edit that changes only the summary. The reloaded event must
/// still have the `EXDATE`. `patch::diff_overrides` sends `recurrenceOverrides`
/// only when the baseline (the server event, rendered to iCalendar and parsed
/// again) differs from the edit. `diff_recurrence` uses the same guard for
/// `RRULE`. Here, an unrelated edit must not drop an excluded instance. This
/// test checks that guard for overrides with a real Stalwart round trip, not
/// with the `jmap-mockd` model
/// (`deleting_one_occurrence_reaches_the_server_as_an_excluded_override` in
/// `tests/save.rs`).
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_a_deleted_occurrences_exdate_in_place() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-exdate-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-exdate-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=DAILY\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");

    let excluded_icalendar = saved.icalendar.replace(
        "END:VEVENT\r\n",
        "EXDATE;TZID=Europe/Berlin:20260923T130000\r\nEND:VEVENT\r\n",
    );
    let after_delete = sync
        .save_component(&excluded_icalendar, Some(&saved.uid))
        .expect(
            "CalendarEvent/set update (deleting one occurrence) failed against the real server",
        );
    assert!(
        after_delete.icalendar.contains("EXDATE"),
        "the deleted occurrence should carry an EXDATE on reload: {}",
        after_delete.icalendar
    );

    let new_summary = format!("{summary}-renamed");
    let unrelated_edit = after_delete.icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&unrelated_edit, Some(&saved.uid))
        .expect("CalendarEvent/set update (unrelated summary edit) failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );
    assert!(
        reloaded.icalendar.contains("EXDATE"),
        "an edit that never touched recurrence overrides must not drop the server's own EXDATE: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Deletes two occurrences of a series one after the other, then restores them.
/// The first deletion writes the whole `recurrenceOverrides` map, the second one
/// writes the entry of its occurrence. The first restore removes one entry, and
/// the last restore removes the map.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn occurrences_are_deleted_and_restored_one_at_a_time_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");
    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-two-exdates-{}@localhost", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:agent-calsync-two-exdates\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=DAILY\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let exdates = |icalendar: &str| -> Vec<String> {
        let mut dates: Vec<String> = icalendar
            .replace("\r\n ", "")
            .split("\r\n")
            .filter(|line| line.starts_with("EXDATE"))
            .flat_map(|line| line.rsplit(':').next().unwrap_or("").split(','))
            .map(str::to_owned)
            .collect();
        dates.sort();
        dates
    };
    let with_exdate = |icalendar: &str, date: &str| {
        icalendar.replacen(
            "END:VEVENT\r\n",
            &format!("EXDATE;TZID=Europe/Berlin:{date}\r\nEND:VEVENT\r\n"),
            1,
        )
    };
    // A line can name more than one date: keep the others.
    let without_exdate = |icalendar: &str, date: &str| {
        icalendar
            .replace("\r\n ", "")
            .split("\r\n")
            .filter_map(|line| {
                if !line.starts_with("EXDATE") {
                    return Some(line.to_owned());
                }
                let (head, dates) = line.rsplit_once(':')?;
                let kept: Vec<&str> = dates.split(',').filter(|d| *d != date).collect();
                (!kept.is_empty()).then(|| format!("{head}:{}", kept.join(",")))
            })
            .collect::<Vec<_>>()
            .join("\r\n")
    };

    let first = sync
        .save_component(
            &with_exdate(&saved.icalendar, "20260923T130000"),
            Some(&saved.uid),
        )
        .expect("the first deletion failed against the real server");
    assert_eq!(
        exdates(&first.icalendar),
        ["20260923T130000"],
        "{}",
        first.icalendar
    );
    let second = sync
        .save_component(
            &with_exdate(&first.icalendar, "20260925T130000"),
            Some(&saved.uid),
        )
        .expect("the second deletion failed against the real server");
    assert_eq!(
        exdates(&second.icalendar),
        ["20260923T130000", "20260925T130000"],
        "{}",
        second.icalendar
    );
    let restored = sync
        .save_component(
            &without_exdate(&second.icalendar, "20260923T130000"),
            Some(&saved.uid),
        )
        .expect("the first restore failed against the real server");
    assert_eq!(
        exdates(&restored.icalendar),
        ["20260925T130000"],
        "{}",
        restored.icalendar
    );
    let none = sync
        .save_component(
            &without_exdate(&restored.icalendar, "20260925T130000"),
            Some(&saved.uid),
        )
        .expect("the last restore failed against the real server");
    assert!(exdates(&none.icalendar).is_empty(), "{}", none.icalendar);

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Returns the `UID` and `TRIGGER` lines of the one `VALARM` block in an
/// iCalendar document, or `None`.
fn valarm_uid_and_trigger(icalendar: &str) -> Option<(&str, &str)> {
    let start = icalendar.find("BEGIN:VALARM")?;
    let end = icalendar[start..].find("END:VALARM")? + start;
    let block = &icalendar[start..end];
    let uid = block.lines().find(|line| line.starts_with("UID:"))?;
    let trigger = block.lines().find(|line| line.starts_with("TRIGGER"))?;
    Some((uid, trigger))
}

/// Saves a `VEVENT` with one reminder (a `VALARM` with an explicit RFC 9074
/// `UID`). Then saves an edit that changes only the summary. The reloaded
/// `VALARM` must be byte-identical. `patch::diff_alerts` sends the full
/// `alerts` map only when the baseline (the server event, rendered to iCalendar
/// and parsed again) names a different set of reminders than the edit. The
/// locations/virtualLocations/links families use the same guard. Here, the
/// guard prevents a misreading of the Stalwart `VALARM`/`UID` round trip as a
/// reminder change. `a_reminder_that_did_not_change_is_not_sent_at_all` in
/// `tests/save.rs` proves this against `jmap-mockd`. This test checks the guard
/// with a real Stalwart round trip. The test below checks the edit.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_unrelated_edit_leaves_an_events_reminder_unchanged() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-reminder-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-reminder-{}", unique_suffix());
    let alarm_uid = format!("agent-calsync-reminder-alarm-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         BEGIN:VALARM\r\n\
         UID:{alarm_uid}\r\n\
         ACTION:DISPLAY\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let reminder = valarm_uid_and_trigger(&saved.icalendar)
        .expect("the created event should carry the VALARM we sent");
    assert_eq!(
        reminder.0,
        format!("UID:{alarm_uid}"),
        "{}",
        saved.icalendar
    );
    assert_eq!(reminder.1, "TRIGGER:-PT15M", "{}", saved.icalendar);

    let new_summary = format!("{summary}-renamed");
    let edited_icalendar = saved.icalendar.replacen(&summary, &new_summary, 1);
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "the summary edit should be visible on reload: {}",
        reloaded.icalendar
    );

    let valarm_count = reloaded.icalendar.matches("BEGIN:VALARM").count();
    assert_eq!(
        valarm_count, 1,
        "an edit that never touched the reminder must not drop or duplicate the server's own VALARM: {}",
        reloaded.icalendar
    );
    assert_eq!(
        valarm_uid_and_trigger(&reloaded.icalendar),
        Some(reminder),
        "an edit that never touched the reminder must not drop or reword the server's own VALARM: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with one reminder (a `VALARM` with an explicit RFC 9074
/// `UID`, as a client that knows the key writes it). Then saves an edit that
/// changes only the `TRIGGER` of that `VALARM`. The reloaded event must show
/// the new offset under the same `UID`, not a second, duplicate reminder.
/// `patch::diff_alerts` sends the full `alerts` map, not a per-member patch.
/// The map keys are the `UID`s of the `VALARM`s (`jmap_ical::read_alerts`).
/// Thus an edit under the server key must go to the existing entry, not to a
/// new entry. `moving_a_reminder_sends_the_whole_set_under_the_servers_own_key`
/// in `tests/save.rs` proves this against `jmap-mockd`. This test checks the
/// edit with a real Stalwart round trip.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn moving_an_events_reminder_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-reminder-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-reminder-{}", unique_suffix());
    let alarm_uid = format!("agent-calsync-reminder-alarm-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         BEGIN:VALARM\r\n\
         UID:{alarm_uid}\r\n\
         ACTION:DISPLAY\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let (uid_before, trigger_before) = valarm_uid_and_trigger(&saved.icalendar)
        .expect("the created event should carry the VALARM we sent");
    assert_eq!(
        uid_before,
        format!("UID:{alarm_uid}"),
        "{}",
        saved.icalendar
    );
    assert_eq!(trigger_before, "TRIGGER:-PT15M", "{}", saved.icalendar);

    let edited_icalendar = saved.icalendar.replace("TRIGGER:-PT15M", "TRIGGER:-PT1H");
    sync.save_component(&edited_icalendar, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");

    let valarm_count = reloaded.icalendar.matches("BEGIN:VALARM").count();
    assert_eq!(
        valarm_count, 1,
        "the edit must patch the server's own reminder, not create a second one: {}",
        reloaded.icalendar
    );
    let (uid_after, trigger_after) = valarm_uid_and_trigger(&reloaded.icalendar)
        .expect("the reloaded event should still carry a VALARM");
    assert_eq!(
        uid_after,
        format!("UID:{alarm_uid}"),
        "the edit must keep the server's own key: {}",
        reloaded.icalendar
    );
    assert_eq!(
        trigger_after, "TRIGGER:-PT1H",
        "the new offset must reach the server: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Saves a `VEVENT` with a reminder, then saves the dismissal as EDS writes it.
/// (`e_cal_util_set_alarm_acknowledged` adds an RFC 9074 §6.1 `ACKNOWLEDGED` to
/// the `VALARM`.) The server must store it as the RFC 8984 §4.5.2
/// `acknowledged` under the same key. The reloaded event must show it on the
/// one reminder, at the same instant. The `jmap-mockd` counterpart is
/// `dismissing_a_reminder_reaches_the_server_as_its_acknowledged_instant` in
/// `tests/save.rs`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn dismissing_an_events_reminder_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-dismiss-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-dismiss-{}", unique_suffix());
    let alarm_uid = format!("agent-calsync-dismiss-alarm-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY\r\n\
         BEGIN:VALARM\r\n\
         UID:{alarm_uid}\r\n\
         ACTION:DISPLAY\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    assert!(
        !saved.icalendar.contains("ACKNOWLEDGED"),
        "{}",
        saved.icalendar
    );

    let dismissed = saved.icalendar.replace(
        "TRIGGER:-PT15M\r\n",
        "TRIGGER:-PT15M\r\nACKNOWLEDGED:20260922T104600Z\r\n",
    );
    assert_ne!(dismissed, saved.icalendar, "{}", saved.icalendar);
    sync.save_component(&dismissed, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the dismissed event failed");

    assert_eq!(
        reloaded.icalendar.matches("BEGIN:VALARM").count(),
        1,
        "the dismissal must land on the server's own reminder: {}",
        reloaded.icalendar
    );
    let (uid_after, trigger_after) = valarm_uid_and_trigger(&reloaded.icalendar)
        .expect("the reloaded event should still carry its VALARM");
    assert_eq!(
        uid_after,
        format!("UID:{alarm_uid}"),
        "{}",
        reloaded.icalendar
    );
    assert_eq!(trigger_after, "TRIGGER:-PT15M", "{}", reloaded.icalendar);
    assert_eq!(
        reloaded
            .icalendar
            .matches("ACKNOWLEDGED:20260922T104600Z\r\n")
            .count(),
        1,
        "the server must keep the dismissal: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Returns the unfolded `ATTENDEE` line for `address`, or `None`.
fn attendee_line<'a>(icalendar: &'a str, address: &str) -> Option<&'a str> {
    icalendar
        .split("\r\n")
        .find(|line| line.starts_with("ATTENDEE") && line.ends_with(address))
}

/// Edits the guest list of a meeting as the meeting editor of Evolution does:
/// one changed reply, one removed guest, one added guest.
/// Each change must go to the server entry for that address.
/// After the server normalises the roles, the same guest list must give no patch.
/// (In that list, the organizer is also a guest, and the `ROLE` is spelled out.)
///
/// All addresses use a `.test` domain (RFC 2606), so no message from the server
/// can reach a real person.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn editing_a_meetings_guests_reaches_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");
    let sync = CalSync::new(client, account_id.clone(), calendar_id);

    let suffix = unique_suffix();
    let olga = format!("mailto:olga-{suffix}@agent-guests.test");
    let vera = format!("mailto:vera-{suffix}@agent-guests.test");
    let ida = format!("mailto:ida-{suffix}@agent-guests.test");
    let nils = format!("mailto:nils-{suffix}@agent-guests.test");
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:agent-guests-{suffix}@localhost\r\n\
         SUMMARY:agent-guests-{suffix}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         ORGANIZER;CN=Olga:{olga}\r\n\
         ATTENDEE;CN=Olga;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:{olga}\r\n\
         ATTENDEE;CN=Vera;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION:{vera}\r\n\
         ATTENDEE;CN=Ida;ROLE=OPT-PARTICIPANT;PARTSTAT=NEEDS-ACTION:{ida}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let shown = sync
        .load_component(&saved.uid)
        .unwrap()
        .icalendar
        .replace("\r\n ", "");
    eprintln!("as the server drew it:\n{shown}");
    let vera_line = attendee_line(&shown, &vera).expect("Vera was invited");
    let ida_line = attendee_line(&shown, &ida).expect("Ida was invited");

    let edited = shown
        .replace(
            vera_line,
            &vera_line.replace("PARTSTAT=NEEDS-ACTION", "PARTSTAT=ACCEPTED"),
        )
        .replace(&format!("{ida_line}\r\n"), "")
        .replace(
            "END:VEVENT",
            &format!("ATTENDEE;CN=Nils;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:{nils}\r\nEND:VEVENT"),
        );
    sync.save_component(&edited, Some(&saved.uid))
        .expect("CalendarEvent/set update of the guest list failed");

    let held = sync
        .client()
        .event_get(&account_id, &[saved.uid.as_str().into()])
        .unwrap()
        .list
        .remove(0);
    eprintln!(
        "as the server holds it: {}",
        serde_json::to_string_pretty(&held.participants).unwrap()
    );
    let guests = held.participants.clone().expect("the guest list survived");
    let find = |address: &str| {
        guests
            .values()
            .find(|guest| guest["calendarAddress"].as_str() == Some(address))
            .cloned()
    };
    assert_eq!(
        find(&vera).expect("Vera is still invited")["participationStatus"],
        "accepted"
    );
    assert!(find(&ida).is_none(), "Ida was removed: {guests:?}");
    let added = find(&nils).expect("Nils was added");
    assert_eq!(added["name"], "Nils");
    assert_eq!(added["expectReply"], true);
    assert!(find(&olga).is_some(), "the organizer stays: {guests:?}");
    assert_eq!(guests.len(), 3, "{guests:?}");

    // Compares the normalised server shape with the same guest list as
    // Evolution writes it: no patch.
    let reshown = sync
        .load_component(&saved.uid)
        .unwrap()
        .icalendar
        .replace("\r\n ", "");
    let as_evolution_writes_it = reshown.replace(
        "ORGANIZER;",
        &format!("ATTENDEE;CN=Olga;ROLE=REQ-PARTICIPANT;PARTSTAT=ACCEPTED:{olga}\r\nORGANIZER;"),
    );
    let patch = jmap_cal_sync::patch::diff(
        &held,
        &jmap_ical::ical_to_event(&as_evolution_writes_it).unwrap(),
    );
    assert!(
        patch.is_empty(),
        "the server's normalised guest list would be patched back: {patch:?}\n{reshown}"
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Imports a `VEVENT` whose reminder has a text of its own, then edits the
/// title and moves the reminder. The text must come back from the real server
/// after each step: it rides in the Alert's `iCalendar` member, which Stalwart
/// keeps. `an_imported_reminder_keeps_its_text_through_create_and_edit` in
/// `tests/save.rs` proves the same against `jmap-mockd`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_imported_reminder_keeps_its_text_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-alarm-text-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-alarm-text-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         BEGIN:VALARM\r\n\
         ACTION:DISPLAY\r\n\
         DESCRIPTION:Bring the cake\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let text = "\r\nDESCRIPTION:Bring the cake\r\n";
    assert!(saved.icalendar.contains(text), "{}", saved.icalendar);

    let new_summary = format!("{summary}-renamed");
    let edited = saved
        .icalendar
        .replacen(&summary, &new_summary, 1)
        .replace("TRIGGER:-PT15M", "TRIGGER:-PT1H");
    sync.save_component(&edited, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "{}",
        reloaded.icalendar
    );
    assert!(
        reloaded.icalendar.contains("\r\nTRIGGER:-PT1H\r\n"),
        "the moved reminder should reach the server: {}",
        reloaded.icalendar
    );
    assert!(
        reloaded.icalendar.contains(text),
        "the reminder text should survive the edit: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// A mail reminder and a sound reminder reach the server and come back, also
/// after an edit of the display reminder beside them. `tests/save.rs`
/// (`an_imported_mail_reminder_reaches_the_server_and_comes_back`) proves the
/// same against `jmap-mockd`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn imported_mail_and_sound_reminders_come_back_from_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-alarm-actions-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-alarm-actions-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         BEGIN:VALARM\r\n\
         ACTION:DISPLAY\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         BEGIN:VALARM\r\n\
         ACTION:EMAIL\r\n\
         DESCRIPTION:This is an event reminder\r\n\
         SUMMARY:Alarm notification\r\n\
         ATTENDEE;CN=Bob Example:mailto:bob@example.com\r\n\
         TRIGGER:-P1D\r\n\
         END:VALARM\r\n\
         BEGIN:VALARM\r\n\
         ACTION:AUDIO\r\n\
         ATTACH;FMTTYPE=audio/basic:file:///usr/share/sounds/ding.wav\r\n\
         TRIGGER:-PT5M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let lines = [
        "\r\nACTION:EMAIL\r\n",
        "\r\nDESCRIPTION:This is an event reminder\r\n",
        "\r\nSUMMARY:Alarm notification\r\n",
        "\r\nATTENDEE;CN=\"Bob Example\":mailto:bob@example.com\r\n",
        "\r\nTRIGGER:-P1D\r\n",
        "\r\nACTION:AUDIO\r\n",
        "\r\nATTACH;FMTTYPE=audio/basic:file:///usr/share/sounds/ding.wav\r\n",
        "\r\nTRIGGER:-PT5M\r\n",
    ];
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let loaded = sync
        .load_component(&saved.uid)
        .expect("loading the new event failed");
    for line in lines {
        assert!(
            loaded.icalendar.contains(line),
            "{line:?}\n{}",
            loaded.icalendar
        );
    }

    let edited = loaded.icalendar.replace("TRIGGER:-PT15M", "TRIGGER:-PT1H");
    sync.save_component(&edited, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains("\r\nTRIGGER:-PT1H\r\n"),
        "the moved reminder should reach the server: {}",
        reloaded.icalendar
    );
    for line in lines {
        assert!(
            reloaded.icalendar.contains(line),
            "{line:?} should survive the edit\n{}",
            reloaded.icalendar
        );
    }

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// The reminder text of a moved instance reaches the server and comes back,
/// also after an edit. Stalwart can state it as a patch below the series
/// reminder. `the_reminder_text_of_a_moved_instance_is_kept` in `tests/save.rs`
/// proves the same against `jmap-mockd`.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn the_reminder_text_of_a_moved_instance_is_kept_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-instance-alarm-{}@localhost", unique_suffix());
    let summary = format!("agent-calsync-instance-alarm-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=WEEKLY;COUNT=4\r\n\
         BEGIN:VALARM\r\n\
         UID:k1\r\n\
         ACTION:DISPLAY\r\n\
         DESCRIPTION:Bring the music\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         RECURRENCE-ID;TZID=Europe/Berlin:20260929T130000\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART;TZID=Europe/Berlin:20260929T140000\r\n\
         DURATION:PT1H\r\n\
         BEGIN:VALARM\r\n\
         UID:k1\r\n\
         ACTION:DISPLAY\r\n\
         DESCRIPTION:Bring a chair\r\n\
         TRIGGER:-PT15M\r\n\
         END:VALARM\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let text = "\r\nDESCRIPTION:Bring a chair\r\n";
    assert!(saved.icalendar.contains(text), "{}", saved.icalendar);
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the created event failed");
    assert!(
        reloaded.icalendar.contains(text),
        "the instance reminder text should come back: {}",
        reloaded.icalendar
    );

    let new_summary = format!("{summary}-renamed");
    let edited = reloaded.icalendar.replace(&summary, &new_summary);
    sync.save_component(&edited, Some(&saved.uid))
        .expect("CalendarEvent/set update failed against the real server");
    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the edited event failed");
    assert!(
        reloaded.icalendar.contains(&new_summary),
        "{}",
        reloaded.icalendar
    );
    assert!(
        reloaded.icalendar.contains(text),
        "the instance reminder text should survive the edit: {}",
        reloaded.icalendar
    );

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

#[test]
fn an_imported_google_meet_link_comes_back_from_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-meet-{}@google.com", unique_suffix());
    let summary = format!("agent-calsync-meet-{}", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:{summary}\r\n\
         DTSTART:20260922T110000Z\r\n\
         DURATION:PT1H\r\n\
         X-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");
    let line = "\r\nX-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\r\n";

    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the new event failed");
    assert!(reloaded.icalendar.contains(line), "{}", reloaded.icalendar);

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Stalwart (1.2.1) makes the account the organizer of a new event that has
/// guests and no organizer. An update that removes it does not stick.
/// The plugin sends no organizer (`save.rs` proves that on the mock). If this
/// test fails, Stalwart changed: update `docs/ICAL-MAPPING.md` section 3.8.
#[test]
#[ignore = "needs a live JMAP server"]
fn the_real_server_makes_the_account_organizer_of_a_meeting_imported_with_none() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");

    let sync = CalSync::new(client, account_id, calendar_id);

    let local_uid = format!("agent-calsync-no-organizer-{}@elsewhere", unique_suffix());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:{local_uid}\r\n\
         SUMMARY:agent-calsync-no-organizer\r\n\
         DTSTART:20260922T110000Z\r\n\
         DURATION:PT1H\r\n\
         ATTENDEE;CN=Bob;PARTSTAT=ACCEPTED:mailto:bob@example.org\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync
        .save_component(&icalendar, None)
        .expect("CalendarEvent/set create failed against the real server");

    let reloaded = sync
        .load_component(&saved.uid)
        .expect("loading the new event failed");
    let user = std::env::var("JMAP_LIVE_SERVER_WRITE_USER").unwrap();
    let organizer = format!("\r\nORGANIZER:mailto:{user}\r\n");
    let unfolded = reloaded.icalendar.replace("\r\n ", "");
    assert!(unfolded.contains(&organizer), "{}", reloaded.icalendar);

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// Stores the answer of a guest for one occurrence, then renames and deletes
/// that occurrence as Evolution does. The server must take both changes, and the
/// rename must keep the answer.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_occurrence_with_an_answer_is_renamed_and_deleted_on_the_real_server() {
    const OCCURRENCE: &str = "2026-09-24T13:00:00";
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client
        .calendars(&account_id)
        .unwrap()
        .into_iter()
        .next()
        .expect("the write-test account needs a default calendar")
        .id
        .expect("the server named the calendar");
    let sync = CalSync::new(client, account_id.clone(), calendar_id);
    let suffix = unique_suffix();
    let vera = format!("mailto:vera-{suffix}@agent-guests.test");
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:agent-answer-{suffix}@localhost\r\n\
         SUMMARY:agent-answer-{suffix}\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\n\
         DURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=5\r\n\
         ORGANIZER:mailto:olga-{suffix}@agent-guests.test\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:{vera}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync.save_component(&icalendar, None).expect("created");
    let id = jmap_proto::Id::from(saved.uid.as_str());
    let held = || {
        let mut found = sync
            .client()
            .event_get(&account_id, std::slice::from_ref(&id))
            .unwrap();
        found.list.remove(0)
    };
    let guests = held().participants.expect("the guest list");
    let (key, _) = guests
        .iter()
        .find(|(_, guest)| guest["calendarAddress"].as_str() == Some(vera.as_str()))
        .expect("Vera was invited");
    let answer = format!("participants/{key}/participationStatus");
    let mut patch = serde_json::Map::new();
    patch.insert(
        "recurrenceOverrides".to_owned(),
        serde_json::json!({ OCCURRENCE: { answer: "declined" } }),
    );
    sync.client()
        .event_update(&account_id, &id, patch.into())
        .expect("the answer");
    let own = || held().recurrence_overrides.expect("overrides")[OCCURRENCE].clone();
    eprintln!("the answer: {}", own());

    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    let at = shown.rfind("BEGIN:VEVENT").expect("the occurrence");
    let (series, occurrence) = shown.split_at(at);
    assert!(occurrence.contains("PARTSTAT=DECLINED"), "{shown}");
    let renamed = occurrence.replacen("SUMMARY:", "SUMMARY:Renamed ", 1);
    sync.save_component(&format!("{series}{renamed}"), Some(&saved.uid))
        .expect("renamed");
    eprintln!("after the rename: {}", own());
    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    let (series, occurrence) = shown.split_at(shown.rfind("BEGIN:VEVENT").unwrap());
    assert!(occurrence.contains("SUMMARY:Renamed "), "{shown}");
    assert!(occurrence.contains("PARTSTAT=DECLINED"), "{shown}");

    let deleted = series.replacen(
        "END:VEVENT\r\n",
        "EXDATE;TZID=Europe/Berlin:20260924T130000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        1,
    );
    sync.save_component(&deleted, Some(&saved.uid))
        .expect("deleted");
    assert_eq!(own()["excluded"], true, "{}", own());

    // The guest leaves the series, and an answer for a second occurrence goes too.
    const SECOND: &str = "2026-09-25T13:00:00";
    let mut patch = serde_json::Map::new();
    let answer = format!("participants/{key}/participationStatus");
    patch.insert(
        format!("recurrenceOverrides/{SECOND}"),
        serde_json::json!({ answer: "declined", "title": "Own" }),
    );
    sync.client()
        .event_update(&account_id, &id, patch.into())
        .expect("the second answer");
    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    let shown = shown.replace("\r\n ", "");
    let line = shown
        .lines()
        .find(|line| line.starts_with("ATTENDEE") && line.ends_with(&vera))
        .expect("the guest");
    let left = shown.replacen(&format!("{line}\r\n"), "", 1);
    sync.save_component(&left, Some(&saved.uid)).expect("left");
    let second = held().recurrence_overrides.expect("overrides")[SECOND].clone();
    eprintln!("after the guest left: {second}");
    assert_eq!(second["title"], "Own", "{second}");
    assert!(!second.to_string().contains("participants/"), "{second}");

    // The series loses its last guest, and an occurrence has a guest of its own.
    const THIRD: &str = "2026-09-26T13:00:00";
    let carol = format!("mailto:carol-{suffix}@agent-guests.test");
    let mut patch = serde_json::Map::new();
    patch.insert(
        format!("recurrenceOverrides/{THIRD}"),
        serde_json::json!({ "title": "Third", "participants/own": {
            "@type": "Participant",
            "calendarAddress": carol,
            "roles": { "attendee": true },
        }}),
    );
    sync.client()
        .event_update(&account_id, &id, patch.into())
        .expect("the guest of one occurrence");
    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    let shown = shown.replace("\r\n ", "");
    let end = shown.find("END:VEVENT").expect("the series");
    let series: String = shown[..end]
        .split_inclusive("\r\n")
        .filter(|line| !line.starts_with("ATTENDEE") && !line.starts_with("ORGANIZER"))
        .collect();
    sync.save_component(&(series + &shown[end..]), Some(&saved.uid))
        .expect("no guests");
    let third = held().recurrence_overrides.expect("overrides")[THIRD].clone();
    eprintln!(
        "after the last guest left: {:?} {third}",
        held().participants
    );
    assert!(third.to_string().contains(&carol), "{third}");

    let shown = sync.load_component(&saved.uid).unwrap().icalendar;
    assert!(shown.contains("SUMMARY:Third"), "{shown}");
    let renamed = shown.replacen("SUMMARY:Third", "SUMMARY:Renamed third", 1);
    sync.save_component(&renamed, Some(&saved.uid))
        .expect("renamed again");
    let third = held().recurrence_overrides.expect("overrides")[THIRD].clone();
    assert_eq!(third["title"], "Renamed third", "{third}");
    assert!(third.to_string().contains(&carol), "{third}");

    sync.remove_component(&saved.uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

/// The answer to a create gets lost, a guest accepts, and another client renames
/// the event. The second upload of the same event leaves both on the server, and
/// adds only the place that the user typed in the meantime.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_second_upload_of_a_new_event_sends_only_the_edit_to_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client.calendars(&account_id).unwrap()[0]
        .id
        .clone()
        .expect("the server named the calendar");
    let sync = CalSync::new(client, account_id.clone(), calendar_id);
    let suffix = unique_suffix();
    let vera = format!("mailto:vera-{suffix}@agent-guests.test");
    let sent = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
         UID:agent-calsync-{suffix}@localhost\r\nSUMMARY:Planning\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\nDURATION:PT1H\r\n\
         RRULE:FREQ=DAILY;COUNT=5\r\nATTENDEE;PARTSTAT=NEEDS-ACTION:{vera}\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let save = |earlier: Option<&str>, text: &str| {
        let mut creates = 0;
        let earlier = earlier.map(|icalendar| Base {
            icalendar,
            on_conflict: OnConflict::KeepLocal,
        });
        let saved = sync
            .save_new_component(earlier, text, Itip::Suppress, &mut || creates += 1)
            .expect("the event is saved");
        (saved.uid, creates)
    };
    let (uid, creates) = save(None, &sent);
    assert_eq!(creates, 1);
    let id = Id::from(uid.as_str());
    let held = || {
        let ids = std::slice::from_ref(&id);
        let mut found = sync.client().event_get(&account_id, ids).unwrap().list;
        serde_json::to_value(found.remove(0)).unwrap()
    };
    let guests = held()["participants"].clone();
    let (key, _) = guests
        .as_object()
        .expect("guests")
        .iter()
        .find(|(_, guest)| guest["calendarAddress"] == vera)
        .expect("the guest");
    let answer = format!("participants/{key}/participationStatus");
    let change = serde_json::json!({ answer: "accepted", "title": "Room 2" });
    sync.client()
        .event_update(&account_id, &id, change)
        .expect("the change of another client");
    let before = held();

    assert_eq!(save(Some(&sent), &sent), (uid.clone(), 0));
    assert_eq!(held(), before, "an upload with no edit changed the event");

    let edited = sent.replacen("SUMMARY", "LOCATION:Roma\r\nSUMMARY", 1);
    assert_eq!(save(Some(&sent), &edited), (uid.clone(), 0));
    let after = held();
    assert!(after.to_string().contains("Roma"), "{after}");
    for name in ["title", "participants", "recurrenceRule"] {
        assert_eq!(after[name], before[name], "{name}");
    }

    sync.remove_component(&uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_cancelled_meeting_in_two_calendars_goes_from_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let suffix = unique_suffix();
    let create = |name: &str| {
        let calendar = Calendar::new(format!("agent-cancel-{name}-{suffix}"));
        let made = client.calendar_create(&account_id, &calendar);
        made.expect("Calendar/set create").id.expect("an id")
    };
    let (ours, other) = (create("a"), create("b"));
    let sync = CalSync::new(client, account_id.clone(), ours.clone());
    let icalendar = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         BEGIN:VEVENT\r\n\
         UID:agent-cancel-{suffix}@localhost\r\n\
         SUMMARY:agent-cancel-{suffix}\r\n\
         DTSTART:20260922T130000Z\r\n\
         DURATION:PT1H\r\n\
         ORGANIZER:mailto:olga-{suffix}@agent-guests.test\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:vera-{suffix}@agent-guests.test\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    );
    let saved = sync.save_component(&icalendar, None).expect("created");
    let id = jmap_proto::Id::from(saved.uid.as_str());
    let held = || {
        let found = sync
            .client()
            .event_get(&account_id, std::slice::from_ref(&id));
        found.unwrap().list
    };
    let patch = serde_json::json!({ format!("calendarIds/{other}"): true });
    let added = sync.client().event_update(&account_id, &id, patch);
    let calendars = held()[0].calendar_ids.clone().unwrap_or_default().len();

    let removed = sync.remove_cancelled(&saved.uid);
    let left = held();
    for calendar in [&ours, &other] {
        sync.client()
            .calendar_destroy(&account_id, calendar)
            .expect("Calendar/set destroy");
    }

    added.expect("the event in a second calendar");
    assert_eq!(calendars, 2);
    removed.expect("the cancellation");
    assert!(left.is_empty(), "a calendar kept the meeting: {left:?}");
}

/// Adds a file to one occurrence of a series with no file, then a file to the series, and
/// removes the file of the occurrence again. A server can store an occurrence with its own
/// form of `links`, so this looks only at the text that EDS gets.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn the_files_of_one_occurrence_reach_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar = client.calendars(&account_id).unwrap().into_iter().next();
    let calendar_id = calendar
        .and_then(|calendar| calendar.id)
        .expect("the write-test account needs a default calendar");
    let sync = CalSync::new(client, account_id, calendar_id);

    let day = "2026-12-11T10:00:00";
    let minutes = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=minutes.txt:b25l\r\n";
    let agenda = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=agenda.txt:dHdv\r\n";
    let text = |series: &str, occurrence: &str| {
        let own = match occurrence {
            "" => String::new(),
            files => format!(
                "BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID:20261211T100000Z\r\n\
                 DTSTART:20261211T100000Z\r\nDURATION:PT1H\r\nSUMMARY:agent-files\r\n\
                 {files}END:VEVENT\r\n"
            ),
        };
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:x\r\n\
             DTSTART:20261210T100000Z\r\nDURATION:PT1H\r\nSUMMARY:agent-files\r\n\
             RRULE:FREQ=DAILY;COUNT=5\r\n{series}END:VEVENT\r\n{own}END:VCALENDAR\r\n"
        )
        .replace("UID:x", "UID:agent-files")
    };
    let new = text("", "").replace("UID:agent-files", &format!("UID:agent-{}", unique_suffix()));
    let id = sync.save_component(&new, None).unwrap().uid;
    let files = |text: &str| {
        let own = read_occurrence_inline_attachments(text, None).unwrap();
        let own = own.get(day).cloned().unwrap_or_default();
        let mut own: Vec<Vec<u8>> = own.into_iter().map(|file| file.data).collect();
        own.sort_unstable();
        own
    };
    let save = |base: &str, text: &str| {
        let base = Base {
            icalendar: base,
            on_conflict: OnConflict::KeepLocal,
        };
        sync.save_component_since(Some(base), text, Some(&id), Itip::Send)
            .unwrap();
        sync.load_component(&id).unwrap().icalendar
    };

    let base = sync.load_component(&id).unwrap().icalendar;
    let first = save(&base, &text("", minutes));
    assert_eq!(files(&first), [b"one"], "{first}");
    let second = save(&first, &text(agenda, minutes));
    assert!(files(&second).contains(&b"one".to_vec()), "{second}");
    assert_eq!(read_inline_attachments(&second).unwrap().len(), 1);
    let shown_agenda = files(&second).contains(&b"two".to_vec());
    let rest = if shown_agenda {
        agenda
    } else {
        "PRIORITY:0\r\n"
    };
    let third = save(&second, &text(agenda, rest));
    assert!(!files(&third).contains(&b"one".to_vec()), "{third}");
    assert_eq!(read_inline_attachments(&third).unwrap().len(), 1);

    sync.remove_component(&id).unwrap();
}

/// Two clients change different guests of one occurrence from the same version of the series.
/// The occurrence on the server must have both changes.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn two_clients_change_different_guests_of_one_occurrence_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar = client.calendars(&account_id).unwrap().into_iter().next();
    let calendar_id = calendar
        .and_then(|calendar| calendar.id)
        .expect("the write-test account needs a default calendar");
    let sync = CalSync::new(client, account_id, calendar_id);
    let suffix = unique_suffix();
    let guest = |name: &str, status: &str| {
        format!("ATTENDEE;PARTSTAT={status}:mailto:{name}-{suffix}@agent-guests.test\r\n")
    };
    let component = |day: &str, rest: &str| {
        format!(
            "BEGIN:VEVENT\r\nUID:agent-guests-{suffix}\r\nSUMMARY:agent-guests-{suffix}\r\n\
             DTSTART:{day}T100000Z\r\nDURATION:PT1H\r\n\
             ORGANIZER:mailto:olga-{suffix}@agent-guests.test\r\n{rest}END:VEVENT\r\n"
        )
    };
    let text = |guests: Option<String>| {
        let series = format!(
            "RRULE:FREQ=DAILY;COUNT=5\r\n{}{}",
            guest("vera", "NEEDS-ACTION"),
            guest("wim", "NEEDS-ACTION")
        );
        let own = guests.map(|guests| {
            component(
                "20261211",
                &format!("RECURRENCE-ID:20261211T100000Z\r\n{guests}"),
            )
        });
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{}{}END:VCALENDAR\r\n",
            component("20261210", &series),
            own.unwrap_or_default()
        )
    };
    let id = sync.save_component(&text(None), None).unwrap().uid;
    let shown = sync.load_component(&id).unwrap().icalendar;
    let save = |guests: String| {
        let base = Base {
            icalendar: &shown,
            on_conflict: OnConflict::KeepServer,
        };
        sync.save_component_since(Some(base), &text(Some(guests)), Some(&id), Itip::Send)
            .unwrap();
    };

    save(guest("vera", "NEEDS-ACTION") + &guest("wim", "DECLINED") + &guest("xenia", "TENTATIVE"));
    save(guest("vera", "ACCEPTED") + &guest("wim", "NEEDS-ACTION"));
    let after = sync.load_component(&id).unwrap().icalendar;
    let after = after.replace("\r\n ", "");
    sync.remove_component(&id).unwrap();
    let own = &after[after.rfind("BEGIN:VEVENT").unwrap()..];
    assert!(own.contains("RECURRENCE-ID"), "{after}");
    for (name, status) in [
        ("vera", "ACCEPTED"),
        ("wim", "DECLINED"),
        ("xenia", "TENTATIVE"),
    ] {
        let address = format!("mailto:{name}-{suffix}@agent-guests.test");
        let line = attendee_line(own, &address).expect("the guest");
        assert!(line.contains(&format!("PARTSTAT={status}")), "{own}");
    }
}

/// Two clients change only the categories and the reminders of one occurrence, and one of them
/// takes its changes back. The server must have what each save stated.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn the_categories_and_reminders_of_one_occurrence_reach_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar = client.calendars(&account_id).unwrap().into_iter().next();
    let calendar_id = calendar
        .and_then(|calendar| calendar.id)
        .expect("the write-test account needs a default calendar");
    let sync = CalSync::new(client, account_id, calendar_id);
    let suffix = unique_suffix();
    let component = |day: &str, rest: &str| {
        format!(
            "BEGIN:VEVENT\r\nUID:agent-entries-{suffix}\r\nSUMMARY:agent-entries-{suffix}\r\n\
             DTSTART:{day}T100000Z\r\nDURATION:PT1H\r\n{rest}END:VEVENT\r\n"
        )
    };
    let text = |own: Option<&str>| {
        let series = "RRULE:FREQ=DAILY;COUNT=5\r\nCATEGORIES:work\r\n";
        let named = |own| format!("RECURRENCE-ID:20261211T100000Z\r\n{own}");
        let own = own.map(|own| component("20261211", &named(own)));
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{}{}END:VCALENDAR\r\n",
            component("20261210", series),
            own.unwrap_or_default()
        )
    };
    let alarm = |minutes: u32| {
        format!(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\n\
             TRIGGER:-PT{minutes}M\r\nEND:VALARM\r\n"
        )
    };
    let id = sync.save_component(&text(None), None).unwrap().uid;
    let load = || sync.load_component(&id).unwrap().icalendar;
    let save = |shown: &str, own: Option<&str>| {
        let base = Base {
            icalendar: shown,
            on_conflict: OnConflict::KeepServer,
        };
        sync.save_component_since(Some(base), &text(own), Some(&id), Itip::Send)
            .unwrap();
    };

    let shown = load();
    let theirs = format!("CATEGORIES:work,theirs\r\n{}", alarm(20));
    let mine = format!("CATEGORIES:work,mine\r\n{}", alarm(30));
    save(&shown, Some(&theirs));
    save(&shown, Some(&mine));
    let both = load().replace("\r\n ", "");
    save(&both, None);
    let none = load().replace("\r\n ", "");
    sync.remove_component(&id).unwrap();

    let own = &both[both.rfind("BEGIN:VEVENT").unwrap()..];
    assert!(own.contains("RECURRENCE-ID"), "{both}");
    for entry in ["theirs", "mine", "-PT20M", "-PT30M"] {
        assert!(own.contains(entry), "no {entry} in {own}");
    }
    for entry in ["theirs", "mine", "-PT20M", "-PT30M"] {
        assert!(!none.contains(entry), "{entry} is still in {none}");
    }
}

/// Each role of a guest shows again after a save, also after the user changes it.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn the_role_of_a_guest_survives_a_save_on_the_real_server() {
    let Some(client) = connect_for_write() else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let account_id = client
        .primary_account(CAPABILITY_CALENDARS)
        .expect("the write-test account needs the calendars capability");
    let calendar_id = client.calendars(&account_id).unwrap()[0]
        .id
        .clone()
        .expect("the server named the calendar");
    let identities = client.participant_identities(&account_id).unwrap();
    let own = identities[0]
        .calendar_address
        .clone()
        .expect("the address of the account");
    let sync = CalSync::new(client, account_id.clone(), calendar_id);
    let suffix = unique_suffix();
    let sent = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n\
         UID:agent-calsync-{suffix}@localhost\r\nSUMMARY:Planning\r\n\
         DTSTART;TZID=Europe/Berlin:20260922T130000\r\nDURATION:PT1H\r\n\
         ORGANIZER:{own}\r\n\
         ATTENDEE;ROLE=OPT-PARTICIPANT:mailto:opt-{suffix}@agent-guests.test\r\n\
         ATTENDEE;ROLE=CHAIR:mailto:chair-{suffix}@agent-guests.test\r\n\
         ATTENDEE;ROLE=NON-PARTICIPANT:mailto:info-{suffix}@agent-guests.test\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let uid = sync.save_component(&sent, None).expect("created").uid;
    let shown = || {
        let shown = sync.load_component(&uid).unwrap().icalendar;
        shown.replace("\r\n ", "")
    };
    let line = |text: &str, guest: &str| {
        let guest = format!("{guest}-{suffix}@");
        let mut lines = text.lines().filter(|line| line.starts_with("ATTENDEE"));
        lines
            .find(|line| line.contains(&guest))
            .expect("the guest")
            .to_owned()
    };

    let first = shown();
    let id = Id::from(uid.as_str());
    let held = sync.client().event_get(&account_id, &[id]).unwrap().list;
    eprintln!("on the server: {:?}", held[0].participants);
    assert_eq!(first.matches("\nATTENDEE").count(), 3, "{first}");
    assert!(
        line(&first, "opt").contains("ROLE=OPT-PARTICIPANT"),
        "{first}"
    );
    assert!(line(&first, "chair").contains("ROLE=CHAIR"), "{first}");
    assert!(
        line(&first, "info").contains("ROLE=NON-PARTICIPANT"),
        "{first}"
    );

    let edited = first
        .replace("ROLE=CHAIR", "ROLE=REQ-PARTICIPANT")
        .replace("ROLE=OPT-PARTICIPANT", "ROLE=CHAIR");
    sync.save_component(&edited, Some(&uid)).expect("edited");
    let second = shown();
    assert!(line(&second, "opt").contains("ROLE=CHAIR"), "{second}");
    assert!(!line(&second, "chair").contains("ROLE=CHAIR"), "{second}");
    assert_eq!(second.matches("\nATTENDEE").count(), 3, "{second}");

    sync.remove_component(&uid)
        .expect("CalendarEvent/set destroy failed against the real server");
}
