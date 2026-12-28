// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save knows the content of each file that it uploaded or read. It does not
//! download that file again to give the stored event to EDS. A refresh also does
//! not download a file that EDS already shows.

mod common;

use common::Fixture;
use common::blob_faults::{BlobFault, blob_client};
use jmap_cal_sync::{Base, CalSync, ComponentInfo, Itip, OnConflict};
use jmap_ical::read_inline_attachments;
use jmap_proto::{Id, State};
use serde_json::json;

fn sync(fixture: &Fixture) -> (CalSync, BlobFault) {
    let fault = BlobFault::default();
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    (sync, fault)
}

/// An `ATTACH` line with the text `hello` or `world`.
fn attach(name: &str, base64: &str) -> String {
    format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=text/plain;FILENAME={name}:{base64}")
}

const HELLO: &str = "aGVsbG8=";
const WORLD: &str = "d29ybGQ=";

/// The text of a new event with the given `ATTACH` lines.
fn new_event(files: &[String]) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:new@localhost\r\n\
         SUMMARY:Budget\r\nDTSTART:20261210T100000Z\r\n{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        files.join("\r\n")
    )
}

/// Saves `shown` after `edit` changed its lines.
fn save(
    sync: &CalSync,
    shown: &ComponentInfo,
    edit: impl Fn(String) -> Option<String>,
) -> ComponentInfo {
    let text = shown.icalendar.replace("\r\n ", "");
    let edited: Vec<String> = text
        .split("\r\n")
        .filter_map(|line| edit(line.to_owned()))
        .collect();
    let base = Base {
        icalendar: &shown.icalendar,
        on_conflict: OnConflict::Fail,
    };
    sync.save_component_since(
        Some(base),
        &edited.join("\r\n"),
        Some(&shown.uid),
        Itip::Suppress,
    )
    .unwrap()
}

/// The name and the content of each file in `info`.
fn files(info: &ComponentInfo) -> Vec<(String, String)> {
    let mut files: Vec<_> = read_inline_attachments(&info.icalendar)
        .unwrap()
        .into_iter()
        .map(|file| {
            let name = file.effective_filename();
            (name, String::from_utf8(file.data).unwrap())
        })
        .collect();
    files.sort();
    files
}

fn named(files: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(name, data): &(&str, &str)| (name.to_string(), data.to_string());
    files.iter().map(own).collect()
}

#[test]
fn a_new_event_does_not_download_the_files_that_it_uploaded() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);

    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let saved = sync.save_component(&text, None).unwrap();

    assert_eq!(
        files(&saved),
        named(&[("a.txt", "hello"), ("b.txt", "world")])
    );
    assert_eq!(fault.downloads(), 0);
    let loaded = sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
}

#[test]
fn an_edit_of_the_title_downloads_no_file() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let shown = sync.save_component(&text, None).unwrap();
    fault.reset_downloads();

    let saved = save(&sync, &shown, |line| {
        Some(line.replace("SUMMARY:Budget", "SUMMARY:Costs"))
    });

    assert!(saved.icalendar.contains("SUMMARY:Costs"));
    assert_eq!(
        files(&saved),
        named(&[("a.txt", "hello"), ("b.txt", "world")])
    );
    assert_eq!(fault.downloads(), 0);
    let loaded = sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
}

#[test]
fn a_file_that_the_user_adds_is_not_downloaded() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO)]);
    let shown = sync.save_component(&text, None).unwrap();
    fault.reset_downloads();

    let saved = save(&sync, &shown, |line| match line.as_str() {
        "END:VEVENT" => Some(format!("{}\r\n{line}", attach("b.txt", WORLD))),
        _ => Some(line),
    });

    assert_eq!(
        files(&saved),
        named(&[("a.txt", "hello"), ("b.txt", "world")])
    );
    assert_eq!(fault.downloads(), 0);
    let loaded = sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
}

#[test]
fn a_removed_file_does_not_come_back_from_the_files_that_the_save_read() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let shown = sync.save_component(&text, None).unwrap();
    fault.reset_downloads();

    let saved = save(&sync, &shown, |line| {
        (!line.contains("FILENAME=a.txt")).then_some(line)
    });

    assert_eq!(files(&saved), named(&[("b.txt", "world")]));
    assert_eq!(fault.downloads(), 0);
}

/// Another client gives a link new content. It has another blob, so its content counts.
#[test]
fn a_link_with_a_new_blob_shows_the_content_of_the_server() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO)]);
    let shown = sync.save_component(&text, None).unwrap();
    let id = Id::from(shown.uid.as_str());
    let links = fixture.event(&id).links.unwrap();
    let (key, _) = links.iter().next().unwrap();
    let blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"changed".to_vec())
        });
    fixture.patch(&id, json!({format!("links/{key}/blobId"): blob.as_str()}));

    let saved = save(&sync, &shown, |line| {
        Some(line.replace("SUMMARY:Budget", "SUMMARY:Costs"))
    });

    assert_eq!(files(&saved), named(&[("a.txt", "changed")]));
    assert_eq!(fault.downloads(), 1);
}

/// Stalwart gives an uploaded blob a new id when it stores the event.
#[test]
fn a_file_with_a_new_blob_id_in_the_stored_event_is_not_downloaded() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    fault.rename_stored_blobs();

    let text = new_event(&[attach("a.txt", HELLO)]);
    let shown = sync.save_component(&text, None).unwrap();
    assert_eq!(files(&shown), named(&[("a.txt", "hello")]));
    assert_eq!(fault.downloads(), 0);

    let saved = save(&sync, &shown, |line| match line.as_str() {
        "END:VEVENT" => Some(format!("{}\r\n{line}", attach("b.txt", WORLD))),
        _ => Some(line),
    });

    let both = [("a.txt", "hello"), ("b.txt", "world")];
    assert_eq!(files(&saved), named(&both));
    assert_eq!(fault.downloads(), 0);
    let loaded = sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
}

/// The server can store something else than the upload, for example a picture with no
/// position data. Then its size tells that the upload is not what the event has.
#[test]
fn a_file_that_the_server_changed_is_downloaded() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    fault.rename_stored_blobs();
    fault.shrink_stored_files();

    let text = new_event(&[attach("a.txt", HELLO)]);
    sync.save_component(&text, None).unwrap();

    assert_eq!(fault.downloads(), 1);
}

/// Two files can have the same name, size and media type. If the server also gives them
/// other keys, only a download tells which content belongs to which link.
#[test]
fn two_files_that_look_the_same_keep_the_content_of_the_server() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    fault.rename_stored_blobs();
    fault.swap_stored_keys();

    let text = new_event(&[attach("a.txt", HELLO), attach("a.txt", WORLD)]);
    let saved = sync.save_component(&text, None).unwrap();

    let loaded = sync.load_component(&saved.uid).unwrap();
    assert_eq!(saved.icalendar, loaded.icalendar);
}

/// Another client replaces a new file before the save reads the event. The new file has the
/// same name, size and media type.
#[test]
fn a_file_that_another_client_replaced_after_the_write_is_downloaded() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    fault.rename_stored_blobs();
    let (state, account_id) = (fixture.server.state(), fixture.account_id.clone());
    fault.after_write(move || {
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let blob = account.add_blob("text/plain", b"world".to_vec());
        let (id, event) = account.calendar_events.iter().next().unwrap();
        let (id, mut event) = (id.clone(), event.clone());
        let links = event.links.as_mut().unwrap();
        links.values_mut().next().unwrap()["blobId"] = json!(blob.as_str());
        account
            .calendar_events
            .transaction(|txn| txn.update(&id, event));
    });

    let text = new_event(&[attach("a.txt", HELLO)]);
    let saved = sync.save_component(&text, None).unwrap();

    assert_eq!(files(&saved), named(&[("a.txt", "world")]));
    assert_eq!(fault.downloads(), 1);
}

/// After a start, nothing tells which blob the content in EDS belongs to.
#[test]
fn the_first_save_after_a_start_downloads_each_file_once() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let shown = sync.save_component(&text, None).unwrap();
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    let costs = |line: String| Some(line.replace("SUMMARY:Budget", "SUMMARY:Costs"));

    let first = save(&sync, &shown, costs);
    assert_eq!(fault.downloads(), 2);
    let second = save(&sync, &first, |line| {
        Some(line.replace("SUMMARY:Costs", "SUMMARY:Budget"))
    });

    assert_eq!(fault.downloads(), 2);
    assert_eq!(files(&second), files(&shown));
}

/// The text of EDS has `world` for a blob that has `hello`, for example after a program changed
/// the cached file. The save must not show this as the content of the server.
#[test]
fn a_save_does_not_take_a_changed_text_for_the_content_of_the_blob() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO)]);
    let mut shown = sync.save_component(&text, None).unwrap();
    shown.icalendar = shown.icalendar.replace(HELLO, WORLD);
    assert_eq!(files(&shown), named(&[("a.txt", "world")]));

    save(&sync, &shown, Some);

    assert_eq!(fault.downloads(), 1);
    let loaded = sync.load_component(&shown.uid).unwrap();
    assert_eq!(files(&loaded), named(&[("a.txt", "hello")]));
}

/// The only event that changed since `since`, when EDS shows `shown`.
fn refreshed(sync: &CalSync, since: &State, shown: &ComponentInfo) -> ComponentInfo {
    let earlier = |uid: &str| (uid == shown.uid).then(|| shown.icalendar.clone());
    let changes = sync.get_changes_with_earlier(since, &earlier).unwrap();
    assert_eq!(changes.changed.len(), 1);
    changes.changed.into_iter().next().unwrap()
}

#[test]
fn the_refresh_after_a_save_does_not_download_the_files_again() {
    for renamed in [false, true] {
        let fixture = Fixture::start();
        let (sync, fault) = sync(&fixture);
        if renamed {
            fault.rename_stored_blobs();
        }
        let (before, _) = sync.list_existing().unwrap();
        let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
        let created = sync.save_component(&text, None).unwrap();

        let after_create = refreshed(&sync, &before, &created);

        assert_eq!(after_create, created);
        assert_eq!(fault.downloads(), 0, "renamed: {renamed}");

        let edited = save(&sync, &created, |line| {
            Some(line.replace("SUMMARY:Budget", "SUMMARY:Costs"))
        });
        fault.reset_downloads();
        let after_edit = refreshed(&sync, &before, &edited);

        assert_eq!(after_edit, edited);
        assert_eq!(fault.downloads(), 0, "renamed: {renamed}");
    }
}

#[test]
fn a_new_title_from_another_client_does_not_download_the_files_again() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO)]);
    let uid = sync.save_component(&text, None).unwrap().uid;
    // The first listing after a start reads each file.
    let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
    let (tag, listed) = sync.list_existing().unwrap();
    assert_eq!(fault.downloads(), 1);
    fixture.patch(&Id::from(uid.as_str()), json!({"title": "Costs"}));

    let shown = refreshed(&sync, &tag, &listed[0]);

    assert!(shown.icalendar.contains("SUMMARY:Costs"));
    assert_eq!(files(&shown), named(&[("a.txt", "hello")]));
    assert_eq!(fault.downloads(), 1, "only the download of the listing");
}

/// The file has the same key, name, size and media type as before, but another blob.
#[test]
fn a_refresh_downloads_a_file_that_another_client_replaced() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let shown = sync.save_component(&text, None).unwrap();
    let (tag, _) = sync
        .list_existing_with_earlier(&|_| Some(shown.icalendar.clone()))
        .unwrap();
    assert_eq!(fault.downloads(), 0);
    let id = Id::from(shown.uid.as_str());
    let links = fixture.event(&id).links.unwrap();
    let (key, _) = links.iter().find(|(_, l)| l["title"] == "a.txt").unwrap();
    let blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"other".to_vec())
        });
    fixture.patch(&id, json!({format!("links/{key}/blobId"): blob.as_str()}));

    let now = refreshed(&sync, &tag, &shown);

    assert_eq!(
        files(&now),
        named(&[("a.txt", "other"), ("b.txt", "world")])
    );
    assert_eq!(fault.downloads(), 1);
}

/// The text that EDS shows can miss a file, for example after a failed download.
#[test]
fn a_refresh_downloads_a_file_that_eds_does_not_show() {
    let fixture = Fixture::start();
    let (sync, fault) = sync(&fixture);
    let (before, _) = sync.list_existing().unwrap();
    let text = new_event(&[attach("a.txt", HELLO), attach("b.txt", WORLD)]);
    let mut shown = sync.save_component(&text, None).unwrap();
    let unfolded = shown.icalendar.replace("\r\n ", "");
    let kept = unfolded.split("\r\n").filter(|l| !l.contains("a.txt"));
    shown.icalendar = kept.collect::<Vec<_>>().join("\r\n");
    assert_eq!(files(&shown), named(&[("b.txt", "world")]));

    let now = refreshed(&sync, &before, &shown);

    assert_eq!(
        files(&now),
        named(&[("a.txt", "hello"), ("b.txt", "world")])
    );
    assert_eq!(fault.downloads(), 1);
}

/// A save keeps the old copy of a file that does not download. That copy is not the new blob.
#[test]
fn a_replaced_file_that_a_save_could_not_download_is_downloaded_by_the_refresh() {
    for title in ["Costs", "Budget"] {
        let fixture = Fixture::start();
        let (sync, fault) = sync(&fixture);
        let text = new_event(&[attach("a.txt", HELLO)]);
        let shown = sync.save_component(&text, None).unwrap();
        let (tag, _) = sync.list_existing().unwrap();
        let id = Id::from(shown.uid.as_str());
        let links = fixture.event(&id).links.unwrap();
        let key = links.keys().next().unwrap();
        let blob = fixture
            .server
            .with_account_mut(fixture.account_id.clone(), |a| {
                a.add_blob("text/plain", b"other".to_vec())
            });
        fixture.patch(&id, json!({format!("links/{key}/blobId"): blob.as_str()}));
        fault.set(Some(503));
        let saved = save(&sync, &shown, |line| {
            Some(line.replace("SUMMARY:Budget", &format!("SUMMARY:{title}")))
        });
        assert_eq!(files(&saved), named(&[("a.txt", "hello")]));
        fault.clear();

        let now = refreshed(&sync, &tag, &saved);

        assert_eq!(files(&now), named(&[("a.txt", "other")]), "{title}");
    }
}
