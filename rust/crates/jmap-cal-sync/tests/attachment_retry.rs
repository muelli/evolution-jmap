// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A file attachment that does not download during a refresh. The event arrives
//! without it, and the next refresh asks for the event again.
//!
//! `jmap-book-sync` has the same cases for a photo in `tests/photo_retry.rs`.

mod common;

use common::Fixture;
use common::blob_faults::{BlobFault, blob_client};
use jmap_cal_sync::{Base, CalSync, ComponentInfo, Itip, OnConflict, SyncError};
use jmap_proto::Id;
use serde_json::json;

/// An event with one file, a sync whose downloads fail as the fault tells, and the fault.
fn event_with_file(fixture: &Fixture) -> (Id, CalSync, BlobFault) {
    let id = fixture.seed(&fixture.ours, "Budget", "2026-12-10T10:00:00");
    let blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"the numbers".to_vec())
        });
    fixture.patch(
        &id,
        json!({"links": {"a1": {
            "@type": "Link",
            "blobId": blob.as_str(),
            "contentType": "text/plain",
            "title": "numbers.txt",
            "rel": "enclosure"
        }}}),
    );
    let fault = BlobFault::default();
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    (id, sync, fault)
}

fn has_file(info: &ComponentInfo) -> bool {
    info.icalendar.contains("ATTACH")
}

#[test]
fn a_file_that_fails_in_the_first_sync_arrives_with_the_next_refresh() {
    for status in [None, Some(401), Some(429), Some(500), Some(503)] {
        let fixture = Fixture::start();
        let (id, sync, fault) = event_with_file(&fixture);
        fault.set(status);
        let (tag, events) = sync.list_existing().unwrap();
        assert_eq!(events.len(), 1, "the event itself arrives");
        assert!(!has_file(&events[0]));

        fault.clear();
        let changes = sync.get_changes(&tag).unwrap();

        assert_eq!(changes.changed.len(), 1, "{status:?}");
        assert_eq!(changes.changed[0].uid, id.as_str());
        assert!(has_file(&changes.changed[0]));
        let quiet = sync.get_changes(&changes.new_state).unwrap();
        assert!(quiet.changed.is_empty() && quiet.removed.is_empty());
    }
}

#[test]
fn a_file_that_fails_in_a_delta_arrives_with_a_later_refresh() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let (tag, _) = sync.list_existing().unwrap();
    fixture.patch(&id, json!({"title": "Budget 2027"}));
    fault.set(None);

    let first = sync.get_changes(&tag).unwrap();
    let second = sync.get_changes(&first.new_state).unwrap();

    assert!(first.changed[0].icalendar.contains("Budget 2027"));
    assert!(!has_file(&first.changed[0]) && !has_file(&second.changed[0]));

    fault.clear();
    let third = sync.get_changes(&second.new_state).unwrap();
    assert!(has_file(&third.changed[0]));
}

/// A file that the server does not have must not cost a request at each refresh.
#[test]
fn a_file_that_the_server_refuses_for_good_is_not_asked_again() {
    for status in [403, 404, 410] {
        let fixture = Fixture::start();
        let (_, sync, fault) = event_with_file(&fixture);
        fault.set(Some(status));

        let (tag, events) = sync.list_existing().unwrap();

        assert_eq!(events.len(), 1);
        let changes = sync.get_changes(&tag).unwrap();
        assert!(changes.changed.is_empty(), "{status}");
        assert_eq!(changes.new_state, tag);
    }
}

/// Saves the event with the given title, with or without its file.
fn save(
    sync: &CalSync,
    id: &Id,
    base: &ComponentInfo,
    title: &str,
    keep_file: bool,
) -> Result<ComponentInfo, SyncError> {
    let edited: Vec<String> = base
        .icalendar
        .replace("\r\n ", "")
        .split("\r\n")
        .filter(|line| keep_file || !line.starts_with("ATTACH"))
        .map(|line| line.replace("SUMMARY:Budget", &format!("SUMMARY:{title}")))
        .collect();
    let base = Base {
        icalendar: &base.icalendar,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_component_since(
        Some(base),
        &edited.join("\r\n"),
        Some(id.as_str()),
        Itip::Suppress,
    )
}

#[test]
fn the_removal_of_a_file_that_does_not_download_is_not_reported_as_done() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    fault.set(Some(503));

    let refused = save(&sync, &id, &base, "Budget", false);

    assert!(
        matches!(
            refused,
            Err(SyncError::Client(jmap_client::Error::Http {
                status: 503,
                ..
            }))
        ),
        "{refused:?}"
    );
    fault.clear();
    save(&sync, &id, &base, "Budget", false).unwrap();
    let links = fixture.event(&id).links.unwrap_or_default();
    assert!(links.is_empty(), "{links:?}");
}

#[test]
fn an_edit_of_the_title_does_not_wait_for_a_file_that_does_not_download() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    fault.set(Some(503));

    save(&sync, &id, &base, "Costs", true).unwrap();

    let event = fixture.event(&id);
    assert_eq!(event.title.as_deref(), Some("Costs"));
    assert_eq!(event.links.map(|links| links.len()), Some(1));
}
