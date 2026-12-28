// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `COMMENT` and vendor `X-` lines of an event live in its `iCalendar`
//! member. Stalwart sends that member only to a `CalendarEvent/get` that names
//! it. A reload that does not get the member keeps the lines that Evolution
//! already shows, while the rest of the server copy is unchanged.

mod common;

use common::Fixture;
use common::spoil::{Flaw, Spoil, spoiled_client};
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_mock::MockServer;
use jmap_proto::Id;
use serde_json::{Value, json};

const COMMENT: &str = "COMMENT:Bring your badge\r\n";
const VENDOR: &str = "X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n";

/// A new appointment with a comment and a vendor line, as Evolution saves it.
const NEW_EVENT: &str = "BEGIN:VCALENDAR\r\n\
VERSION:2.0\r\n\
BEGIN:VEVENT\r\n\
UID:local-comment-1\r\n\
DTSTART:20260115T090000Z\r\n\
DTEND:20260115T100000Z\r\n\
SUMMARY:Quarterly Review\r\n\
COMMENT:Bring your badge\r\n\
X-MICROSOFT-CDO-BUSYSTATUS:BUSY\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

fn hiding() -> Fixture {
    Fixture::start_with(MockServer::builder().event_ical_only_when_named())
}

/// The `iCalendar` member that the server stores, read past the get.
fn stored_member(fixture: &Fixture, id: &Id) -> Option<Value> {
    fixture
        .server
        .with_account(fixture.account_id.clone(), |account| {
            account
                .calendar_events
                .get(id)
                .and_then(|event| event.extra.get("iCalendar").cloned())
        })
}

/// Saves `NEW_EVENT` and returns the id and the component that the save gives back.
fn saved(fixture: &Fixture) -> (Id, String) {
    let info = fixture.sync().save_component(NEW_EVENT, None).unwrap();
    (Id::from(info.uid.as_str()), info.icalendar)
}

#[test]
fn a_new_event_keeps_its_comment_after_the_save() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    assert!(
        stored_member(&fixture, &id).is_some(),
        "the server has the member"
    );
    assert!(icalendar.contains(COMMENT), "{icalendar}");
    assert!(icalendar.contains(VENDOR), "{icalendar}");
}

#[test]
fn an_edit_keeps_the_comment_after_the_save() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    let edited = icalendar.replacen("SUMMARY:Quarterly Review", "SUMMARY:Annual Review", 1);
    let base = Base {
        icalendar: &icalendar,
        on_conflict: OnConflict::KeepServer,
    };
    let info = fixture
        .sync()
        .save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
        .unwrap();

    assert!(info.icalendar.contains("SUMMARY:Annual Review\r\n"));
    assert!(info.icalendar.contains(COMMENT), "{}", info.icalendar);
}

/// Saves `edited` as an edit of `base` and returns the component after the save.
fn edit(fixture: &Fixture, id: &Id, base: &str, edited: &str, on_conflict: OnConflict) -> String {
    let base = Base {
        icalendar: base,
        on_conflict,
    };
    fixture
        .sync()
        .save_component_since(Some(base), edited, Some(id.as_str()), Itip::Send)
        .unwrap()
        .icalendar
}

/// The `[name, value]` pairs of the stored member's entries.
fn stored_lines(fixture: &Fixture, id: &Id) -> Vec<(String, String)> {
    let member = stored_member(fixture, id).expect("the server has the member");
    member["properties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry[0].as_str().unwrap().to_owned(),
                entry[3].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn an_edit_of_the_comment_reaches_the_server() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    let edited = icalendar.replacen(COMMENT, "COMMENT:Bring your laptop\r\n", 1);
    let after = edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepServer);

    assert_eq!(
        stored_lines(&fixture, &id),
        [
            ("comment".to_owned(), "Bring your laptop".to_owned()),
            ("x-microsoft-cdo-busystatus".to_owned(), "BUSY".to_owned()),
        ]
    );
    assert!(after.contains("COMMENT:Bring your laptop\r\n"), "{after}");
    assert!(!after.contains(COMMENT), "{after}");
}

#[test]
fn a_removed_comment_goes_from_the_server() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    let edited = icalendar.replacen(COMMENT, "", 1);
    let after = edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepServer);

    assert_eq!(
        stored_lines(&fixture, &id),
        [("x-microsoft-cdo-busystatus".to_owned(), "BUSY".to_owned())]
    );
    assert!(!after.contains("COMMENT"), "{after}");
}

#[test]
fn removing_every_line_removes_the_member() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    let edited = icalendar.replacen(COMMENT, "", 1).replacen(VENDOR, "", 1);
    let after = edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepServer);

    assert_eq!(stored_member(&fixture, &id), None);
    assert!(!after.contains("COMMENT"), "{after}");
}

#[test]
fn an_edit_of_the_comment_keeps_the_entries_that_evolution_does_not_show() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);
    let mut member = stored_member(&fixture, &id).unwrap();
    let hidden = json!(["comment", {"language": "de"}, "text", "Ausweis mitbringen"]);
    member["properties"]
        .as_array_mut()
        .unwrap()
        .insert(0, hidden.clone());
    fixture.patch(&id, json!({"iCalendar": member}));

    let edited = icalendar.replacen(COMMENT, "COMMENT:Bring your laptop\r\n", 1);
    edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepServer);

    let member = stored_member(&fixture, &id).unwrap();
    let entries = member["properties"].as_array().unwrap();
    assert!(entries.contains(&hidden), "{member}");
    assert!(
        entries.contains(&json!(["comment", {}, "text", "Bring your laptop"])),
        "{member}"
    );
}

#[test]
fn a_comment_that_both_sides_changed_follows_the_conflict_choice() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);
    let mut member = stored_member(&fixture, &id).unwrap();
    member["properties"][0][3] = json!("Bring a pen");
    fixture.patch(&id, json!({"iCalendar": member}));

    let edited = icalendar.replacen(COMMENT, "COMMENT:Bring your laptop\r\n", 1);
    edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepServer);
    assert_eq!(stored_lines(&fixture, &id)[0].1, "Bring a pen");

    edit(&fixture, &id, &icalendar, &edited, OnConflict::KeepLocal);
    assert_eq!(stored_lines(&fixture, &id)[0].1, "Bring your laptop");
}

#[test]
fn an_edit_with_no_base_shows_no_lines_it_cannot_know() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);

    let edited = icalendar.replacen("SUMMARY:Quarterly Review", "SUMMARY:Annual Review", 1);
    let info = fixture
        .sync()
        .save_component(&edited, Some(id.as_str()))
        .unwrap();

    assert!(info.icalendar.contains("SUMMARY:Annual Review\r\n"));
    assert!(!info.icalendar.contains("COMMENT"), "{}", info.icalendar);
}

#[test]
fn a_refresh_keeps_the_comment_while_the_server_copy_is_unchanged() {
    let fixture = hiding();
    let sync = fixture.sync();
    let (since, _) = sync.list_existing().unwrap();
    let (id, earlier) = saved(&fixture);

    let changes = sync
        .get_changes_with_earlier(&since, &|uid| (uid == id.as_str()).then(|| earlier.clone()))
        .unwrap();

    assert_eq!(changes.changed.len(), 1);
    assert_eq!(changes.changed[0].icalendar, earlier);
}

#[test]
fn a_refresh_after_a_change_by_another_client_shows_the_server_copy() {
    // The lines can have changed with the rest of the event, and this get does
    // not see them. So the refresh shows only what the server sent.
    let fixture = hiding();
    let sync = fixture.sync();
    let (id, earlier) = saved(&fixture);
    let (since, _) = sync.list_existing().unwrap();
    fixture.patch(&id, json!({"title": "Annual Review"}));

    let changes = sync
        .get_changes_with_earlier(&since, &|_| Some(earlier.clone()))
        .unwrap();

    let icalendar = &changes.changed[0].icalendar;
    assert!(
        icalendar.contains("SUMMARY:Annual Review\r\n"),
        "{icalendar}"
    );
    assert!(!icalendar.contains("COMMENT"), "{icalendar}");
}

#[test]
fn a_load_keeps_the_comment_while_the_server_copy_is_unchanged() {
    let fixture = hiding();
    let (id, earlier) = saved(&fixture);

    let info = fixture
        .sync()
        .load_component_with_earlier(id.as_str(), Some(&earlier))
        .unwrap();

    assert_eq!(info.icalendar, earlier);
}

#[test]
fn a_full_listing_keeps_the_comment_while_the_server_copy_is_unchanged() {
    let fixture = hiding();
    let (id, earlier) = saved(&fixture);

    let (_, listed) = fixture
        .sync()
        .list_existing_with_earlier(&|uid| (uid == id.as_str()).then(|| earlier.clone()))
        .unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].icalendar, earlier);
}

#[test]
fn earlier_lines_never_reach_a_different_event() {
    let fixture = hiding();
    let (_, earlier) = saved(&fixture);
    let other = fixture.seed(&fixture.ours, "Standup", "2026-01-16T09:00:00");

    let info = fixture
        .sync()
        .load_component_with_earlier(other.as_str(), Some(&earlier))
        .unwrap();

    assert!(!info.icalendar.contains("COMMENT"), "{}", info.icalendar);
}

/// Without the stored member, the save would drop the entries that Evolution does not show.
#[test]
fn an_edit_of_the_comment_is_refused_when_the_server_does_not_give_the_member() {
    let fixture = hiding();
    let (id, icalendar) = saved(&fixture);
    let mut member = stored_member(&fixture, &id).unwrap();
    member["properties"]
        .as_array_mut()
        .unwrap()
        .push(json!(["comment", {"language": "de"}, "text", "Ausweis"]));
    fixture.patch(&id, json!({"iCalendar": member}));
    let edited = icalendar.replacen(COMMENT, "COMMENT:Bring your laptop\r\n", 1);
    let spoil = Spoil::default();
    let sync = fixture.sync_with(spoiled_client(fixture.server.origin(), &spoil));
    for flaw in [
        Flaw::set("id", Value::Null),
        Flaw::set("id", json!("other")),
        Flaw::set("iCalendar", json!(7)),
        Flaw::leave_out(),
    ] {
        spoil.add(id.as_str(), flaw.when_named());
        let base = Base {
            icalendar: &icalendar,
            on_conflict: OnConflict::KeepLocal,
        };

        let save = sync.save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send);

        assert!(save.is_err(), "{save:?}");
        assert_eq!(stored_member(&fixture, &id), Some(member.clone()));
    }
}
