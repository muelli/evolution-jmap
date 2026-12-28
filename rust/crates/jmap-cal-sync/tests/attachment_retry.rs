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

/// A sync that did not load the event yet, as after a start. A save then has to download the
/// files that EDS shows.
fn restarted(fixture: &Fixture, fault: &BlobFault) -> CalSync {
    fixture.sync_with(blob_client(fixture.server.origin(), fault))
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
    let sync = restarted(&fixture, &fault);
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

/// The sync that loaded the event knows which content the blob has.
#[test]
fn a_file_that_eds_shows_can_be_removed_while_it_does_not_download() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    fault.set(Some(503));

    let saved = save(&sync, &id, &base, "Budget", false).unwrap();

    assert!(!has_file(&saved));
    let links = fixture.event(&id).links.unwrap_or_default();
    assert!(links.is_empty(), "{links:?}");
}

#[test]
fn an_edit_of_the_title_does_not_wait_for_a_file_that_does_not_download() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(&fixture, &fault);
    fault.set(Some(503));

    save(&sync, &id, &base, "Costs", true).unwrap();

    let event = fixture.event(&id);
    assert_eq!(event.title.as_deref(), Some("Costs"));
    assert_eq!(event.links.map(|links| links.len()), Some(1));
}

/// An event with the files `one.txt` and `two.txt`. The download of `two.txt` fails.
fn event_with_a_broken_second_file(
    fixture: &Fixture,
    one: &str,
    two: &str,
) -> (Id, CalSync, ComponentInfo) {
    let (id, sync, fault) = event_with_file(fixture);
    let blob = |text: &str| {
        fixture
            .server
            .with_account_mut(fixture.account_id.clone(), |a| {
                a.add_blob("text/plain", text.as_bytes().to_vec())
            })
    };
    let (first, second) = (blob("first"), blob("second"));
    let link = |blob: &Id, title: &str| {
        json!({"@type": "Link", "blobId": blob.as_str(), "contentType": "text/plain",
            "title": title, "rel": "enclosure"})
    };
    fixture.patch(
        &id,
        json!({"links": {"a1": link(&first, one), "a2": link(&second, two)}}),
    );
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(fixture, &fault);
    fault.only(second.as_str());
    fault.set(Some(500));
    (id, sync, base)
}

/// Saves the event without the file whose line has `name`.
fn save_without(
    sync: &CalSync,
    id: &Id,
    base: &ComponentInfo,
    name: &str,
) -> Result<ComponentInfo, SyncError> {
    let edited: Vec<String> = base
        .icalendar
        .replace("\r\n ", "")
        .split("\r\n")
        .filter(|line| !(line.starts_with("ATTACH") && line.contains(name)))
        .map(str::to_owned)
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
fn a_file_can_be_removed_while_a_different_file_does_not_download() {
    let fixture = Fixture::start();
    let (id, sync, base) = event_with_a_broken_second_file(&fixture, "one.txt", "two.txt");

    save_without(&sync, &id, &base, "one.txt").unwrap();

    let links = fixture.event(&id).links.unwrap_or_default();
    assert_eq!(links.keys().collect::<Vec<_>>(), ["a2"]);
    let refused = save_without(&sync, &id, &base, "two.txt");
    assert!(refused.is_err(), "{refused:?}");
}

/// The files have the same name and content, so the server copy of one is no proof for the other.
#[test]
fn the_removal_of_one_of_two_equal_files_is_not_reported_as_done() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let links = fixture.event(&id).links.unwrap();
    fixture.patch(
        &id,
        json!({"links": {"a1": links["a1"], "a2": links["a1"]}}),
    );
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(&fixture, &fault);
    fault.set(Some(503));

    let refused = save_without(&sync, &id, &base, "X-JMAP-KEY=a1");

    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(fixture.event(&id).links.map(|links| links.len()), Some(2));
}

/// The link of `a2` can be the last copy of the kept file while `a1` does not download.
#[test]
fn a_file_with_an_equal_one_that_does_not_download_is_not_reported_as_removed() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let copy = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"the numbers".to_vec())
        });
    let kept = fixture.event(&id).links.unwrap()["a1"].clone();
    let mut second = kept.clone();
    second["blobId"] = json!(copy.as_str());
    fixture.patch(&id, json!({"links": {"a1": kept, "a2": second}}));
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(&fixture, &fault);
    fault.only(kept["blobId"].as_str().unwrap());
    fault.set(Some(503));

    let refused = save_without(&sync, &id, &base, "X-JMAP-KEY=a2");

    assert!(refused.is_err(), "{refused:?}");
    fault.clear();
    save_without(&sync, &id, &base, "X-JMAP-KEY=a2").unwrap();
    let links = fixture.event(&id).links.unwrap_or_default();
    assert_eq!(links.keys().collect::<Vec<_>>(), ["a1"]);
}

#[test]
fn a_file_that_fails_in_load_component_is_marked_for_retry_and_arrives_on_refresh() {
    for status in [None, Some(401), Some(429), Some(500), Some(503)] {
        let fixture = Fixture::start();
        let (id, sync, fault) = event_with_file(&fixture);
        let (tag, _) = sync.list_existing().unwrap();

        fault.set(status);
        let loaded = sync.load_component_status(id.as_str(), None).unwrap();
        assert!(!has_file(&loaded.info), "{status:?}");
        assert!(loaded.retry_files, "{status:?}");

        let retry_tag = jmap_cal_sync::retry_in_sync_tag(tag.as_str(), [loaded.info.uid.as_str()])
            .expect("retry_in_sync_tag updates non-empty tag");
        fault.clear();
        let changes = sync
            .get_changes(&jmap_proto::State::from(retry_tag))
            .unwrap();
        assert_eq!(changes.changed.len(), 1, "{status:?}");
        assert!(has_file(&changes.changed[0]), "{status:?}");
        assert_eq!(changes.new_state, tag);
    }
}

#[test]
fn a_file_that_fails_for_good_in_load_component_is_not_marked_for_retry() {
    for status in [403, 404, 410] {
        let fixture = Fixture::start();
        let (id, sync, fault) = event_with_file(&fixture);
        fault.set(Some(status));

        let loaded = sync.load_component_status(id.as_str(), None).unwrap();
        assert!(!has_file(&loaded.info), "{status}");
        assert!(!loaded.retry_files, "{status}");
    }
}

#[test]
fn a_save_with_no_change_during_a_failed_download_keeps_the_cached_file() {
    for status in [None, Some(429), Some(500), Some(503)] {
        let fixture = Fixture::start();
        let (id, sync, fault) = event_with_file(&fixture);
        let base = sync.load_component(id.as_str()).unwrap();
        let sync = restarted(&fixture, &fault);
        assert!(has_file(&base));

        fault.set(status);
        let saved = save(&sync, &id, &base, "Budget", true).unwrap();

        assert!(
            has_file(&saved),
            "no-change save during {status:?} must not drop the cached file"
        );
        assert_eq!(saved.icalendar, base.icalendar, "{status:?}");
    }
}

#[test]
fn an_edit_of_the_title_during_a_failed_download_keeps_the_cached_file() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(&fixture, &fault);
    fault.set(Some(503));

    let saved = save(&sync, &id, &base, "Costs", true).unwrap();

    assert!(saved.icalendar.contains("SUMMARY:Costs"));
    assert!(
        has_file(&saved),
        "title edit during failed download must keep the cached file"
    );
    let files = jmap_ical::read_inline_attachments(&saved.icalendar).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].data, b"the numbers");
}

#[test]
fn a_save_with_no_change_does_not_keep_a_file_removed_on_the_server() {
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_file(&fixture);
    let base = sync.load_component(id.as_str()).unwrap();
    let sync = restarted(&fixture, &fault);
    let other_blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"other".to_vec())
        });
    fixture.patch(
        &id,
        json!({"links": {"a2": {
            "@type": "Link",
            "blobId": other_blob.as_str(),
            "contentType": "text/plain",
            "title": "other.txt",
            "rel": "enclosure"
        }}}),
    );
    fault.set(Some(503));

    let saved = save(&sync, &id, &base, "Budget", true).unwrap();
    assert!(
        !has_file(&saved),
        "file removed on the server must not be resurrected from base"
    );
}

/// Seeds an event with `blob_count` enclosure blobs (`a00`, `a01`, ...) and
/// `href_count` plain web links (`h00`, ...).
fn event_with_many_links(
    fixture: &Fixture,
    blob_count: usize,
    href_count: usize,
) -> (Id, CalSync, BlobFault) {
    let id = fixture.seed(&fixture.ours, "Budget", "2026-12-10T10:00:00");
    let mut links = serde_json::Map::new();
    for i in 0..href_count {
        links.insert(
            format!("h{i:02}"),
            json!({
                "@type": "Link",
                "href": format!("https://example.com/doc-{i}"),
                "title": format!("Doc {i}"),
            }),
        );
    }
    for i in 0..blob_count {
        let blob = fixture
            .server
            .with_account_mut(fixture.account_id.clone(), |a| {
                a.add_blob("text/plain", format!("file {i}").into_bytes())
            });
        links.insert(
            format!("a{i:02}"),
            json!({
                "@type": "Link",
                "blobId": blob.as_str(),
                "contentType": "text/plain",
                "title": format!("file-{i:02}.txt"),
                "rel": "enclosure",
            }),
        );
    }
    fixture.patch(&id, json!({"links": links}));
    let fault = BlobFault::default();
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    (id, sync, fault)
}

#[test]
fn an_event_downloads_at_most_the_attachment_limit_and_does_not_retry_the_rest() {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_many_links(&fixture, limit + 8, 3);

    let (tag, events) = sync.list_existing().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        fault.downloads(),
        limit,
        "download count must be capped at {limit} per event"
    );

    let inline = jmap_ical::read_inline_attachments(&events[0].icalendar).unwrap();
    assert_eq!(inline.len(), limit);
    assert_eq!(inline[0].key.as_deref(), Some("a00"));
    assert_eq!(
        inline[limit - 1].key.as_deref(),
        Some(format!("a{:02}", limit - 1)).as_deref()
    );
    // Plain href links do not count against the download limit and stay visible.
    for i in 0..3 {
        assert!(
            events[0]
                .icalendar
                .contains(&format!("https://example.com/doc-{i}")),
            "plain href link {i} must stay visible"
        );
    }

    // Skipped files above the limit must not enter SyncTag.retry.
    fault.reset_downloads();
    let changes = sync.get_changes(&tag).unwrap();
    assert!(changes.changed.is_empty());
    assert_eq!(changes.new_state, tag);
    assert_eq!(fault.downloads(), 0);

    // Editing the title leaves all blob links and href links intact on the server.
    let saved = save(&sync, &id, &events[0], "Costs", true).unwrap();
    assert!(saved.icalendar.contains("SUMMARY:Costs"));
    let server_links = fixture.event(&id).links.unwrap();
    assert_eq!(server_links.len(), limit + 8 + 3);
}

#[test]
fn failing_downloads_still_count_against_the_per_event_attachment_limit() {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_many_links(&fixture, limit + 8, 0);
    fault.set(Some(500));

    let loaded = sync.load_component_status(id.as_str(), None).unwrap();
    assert_eq!(
        fault.downloads(),
        limit,
        "failed download attempts must also stop at the {limit}-file cap"
    );
    assert!(loaded.retry_files);
}

/// The limit counts in key order, so a new link with an early key pushes a shown file over it.
/// `edit` changes the lines of the last file that the user sees, and `title` is its new
/// title from another client.
fn save_after_an_early_link(
    title: Option<&str>,
    edit: impl Fn(&str) -> Option<String>,
) -> (Fixture, Id, String, ComponentInfo) {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let fixture = Fixture::start();
    let (id, sync, _fault) = event_with_many_links(&fixture, limit, 0);
    let shown = sync.load_component(id.as_str()).unwrap();
    let last = format!("a{:02}", limit - 1);
    let blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"early".to_vec())
        });
    fixture.patch(
        &id,
        json!({"links/a": {
            "@type": "Link",
            "blobId": blob.as_str(),
            "contentType": "text/plain",
            "title": "early.txt",
            "rel": "enclosure"
        }}),
    );
    if let Some(title) = title {
        fixture.patch(&id, json!({format!("links/{last}/title"): title}));
    }
    let marker = format!("X-JMAP-KEY={last}");
    let edited: Vec<String> = shown
        .icalendar
        .replace("\r\n ", "")
        .split("\r\n")
        .filter_map(|line| match line.contains(&marker) {
            true => edit(line),
            false => Some(line.to_owned()),
        })
        .collect();
    let base = Base {
        icalendar: &shown.icalendar,
        on_conflict: OnConflict::KeepLocal,
    };
    let saved = sync
        .save_component_since(
            Some(base),
            &edited.join("\r\n"),
            Some(id.as_str()),
            Itip::Suppress,
        )
        .unwrap();
    (fixture, id, last, saved)
}

#[test]
fn a_removed_file_that_is_now_over_the_limit_goes_on_the_server() {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let (fixture, id, last, _) = save_after_an_early_link(None, |_| None);

    let links = fixture.event(&id).links.unwrap();
    assert!(!links.contains_key(&last), "the user removed {last}");
    assert_eq!(links.len(), limit, "no other file goes");
}

#[test]
fn a_removed_file_over_the_limit_goes_also_with_a_new_title() {
    let (fixture, id, last, _) = save_after_an_early_link(Some("renamed.txt"), |_| None);

    let links = fixture.event(&id).links.unwrap();
    assert!(!links.contains_key(&last), "the user removed {last}");
}

#[test]
fn a_replaced_file_that_is_now_over_the_limit_does_not_stay_twice() {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let (fixture, id, _, _) = save_after_an_early_link(None, |line| {
        let (head, _) = line.rsplit_once(':').unwrap();
        Some(format!("{head}:bmV3"))
    });

    let links = fixture.event(&id).links.unwrap();
    assert_eq!(links.len(), limit + 1, "{:?}", links.keys());
}

/// The text of the event with `count` files and no link keys, as its organizer sends it.
fn invitation_with_files(fixture: &Fixture, id: &Id, count: usize) -> String {
    let files: Vec<_> = (0..count)
        .map(|i| {
            let name = format!("file-{i:02}.txt");
            let data = format!("file {i}").into_bytes();
            jmap_ical::ResolvedAttachment::new(format!("a{i:02}"), name, data)
        })
        .collect();
    jmap_ical::event_to_ical_with_attachments(&fixture.event(id), &files)
        .replace("\r\n ", "")
        .lines()
        .map(|line| match line.split_once(";X-JMAP-KEY=") {
            Some((head, rest)) => {
                let end = rest.find([';', ':']).unwrap();
                format!("{head}{}\r\n", &rest[end..])
            }
            None => format!("{line}\r\n"),
        })
        .collect()
}

#[test]
fn a_received_update_does_not_add_the_files_over_the_limit_again() {
    let count = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT + 8;
    let fixture = Fixture::start();
    let (id, sync, _fault) = event_with_many_links(&fixture, count, 0);
    let update = invitation_with_files(&fixture, &id, count);
    assert!(update.contains("ATTACH") && !update.contains("X-JMAP-KEY"));

    for _ in 0..2 {
        sync.save_component_since(
            None,
            &update,
            Some(id.as_str()),
            Itip::Received { reply: false },
        )
        .unwrap();
    }

    let links = fixture.event(&id).links.unwrap();
    assert_eq!(links.len(), count, "{:?}", links.keys());
}

/// A server with many files of one name does not make a save download all of them.
#[test]
fn a_file_name_matches_only_one_link_over_the_limit() {
    let limit = jmap_cal_sync::attachments::MAX_ATTACHMENTS_PER_EVENT;
    let count = limit + 20;
    let fixture = Fixture::start();
    let (id, sync, fault) = event_with_many_links(&fixture, count, 0);
    let mut patch = serde_json::Map::new();
    for i in 0..count {
        patch.insert(format!("links/a{i:02}/title"), json!("file-00.txt"));
    }
    fixture.patch(&id, patch.into());
    let edited = invitation_with_files(&fixture, &id, 1);
    fault.reset_downloads();

    sync.save_component_since(None, &edited, Some(id.as_str()), Itip::Suppress)
        .unwrap();

    assert_eq!(fault.downloads(), limit);
}
