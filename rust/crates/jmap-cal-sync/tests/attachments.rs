// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mock-server tests for calendar file attachments via JMAP blobs.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use jmap_cal_sync::{Base, Itip, OnConflict, SyncError};
use jmap_ical::{ResolvedAttachment, event_to_ical_with_attachments, read_inline_attachments};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarEvent;
use serde_json::json;

fn ical_with_binary_attach(uid: &str, summary: &str, attach_line: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:{uid}\r\n\
         DTSTART:20261210T100000Z\r\n\
         DTEND:20261210T110000Z\r\n\
         SUMMARY:{summary}\r\n\
         {attach_line}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

fn ical_without_attach(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//test//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:{uid}\r\n\
         DTSTART:20261210T100000Z\r\n\
         DTEND:20261210T110000Z\r\n\
         SUMMARY:{summary}\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

#[test]
fn add_attachment_on_create_uploads_blob_and_reads_it_back() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    // Base64 of b"%PDF-1.7\nhello\x00\xff"
    let pdf_bytes = b"%PDF-1.7\nhello\x00\xff".to_vec();
    let mut seed_event = CalendarEvent::default();
    seed_event.uid = Some("local-1".into());
    seed_event.title = Some("Contract review".into());
    seed_event.start = Some("2026-12-10T10:00:00".into());
    seed_event.duration = Some("PT1H".into());
    let ical = event_to_ical_with_attachments(
        &seed_event,
        &[ResolvedAttachment::new(
            "a1",
            "contract.pdf",
            pdf_bytes.clone(),
        )],
    );

    let saved = sync.save_component(&ical, None).expect("create succeeds");
    let stored = fixture.event(&Id::from(saved.uid.as_str()));
    let links = stored.links.as_ref().expect("event has links");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["@type"], "Link");
    assert!(
        link["blobId"].as_str().is_some_and(|id| !id.is_empty()),
        "link must carry blobId: {link}"
    );
    assert_eq!(link["contentType"], "application/pdf");
    assert_eq!(link["size"], pdf_bytes.len() as u64);
    assert_eq!(link["title"], "contract.pdf");
    assert_eq!(link["rel"], "enclosure");

    // Read back via load_component and list_existing.
    let loaded = sync.load_component(&saved.uid).expect("load succeeds");
    let round_tripped = read_inline_attachments(&loaded.icalendar).expect("parse attachments");
    assert_eq!(round_tripped.len(), 1);
    assert_eq!(round_tripped[0].filename.as_deref(), Some("contract.pdf"));
    assert_eq!(
        round_tripped[0].content_type.as_deref(),
        Some("application/pdf")
    );
    assert_eq!(round_tripped[0].data, pdf_bytes);

    let (_, listed) = sync.list_existing().expect("list succeeds");
    assert_eq!(listed.len(), 1);
    let listed_attachments = read_inline_attachments(&listed[0].icalendar).expect("parse listed");
    assert_eq!(listed_attachments.len(), 1);
    assert_eq!(listed_attachments[0].data, pdf_bytes);
}

#[test]
fn add_attachment_on_edit_works_when_server_requires_patch_parents() {
    let fixture = Fixture::start();
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_event_patch_needs_parents = true;
    let id = fixture.seed(&fixture.ours, "Standup", "2026-12-10T10:00:00");
    let sync = fixture.sync();
    let loaded = sync.load_component(id.as_str()).unwrap();

    // Base64 of "agenda notes\n" = "YWdlbmRhIG5vdGVzCg=="
    let edited = ical_with_binary_attach(
        id.as_str(),
        "Standup",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=agenda.txt:YWdlbmRhIG5vdGVzCg==",
    );
    let base = Base {
        icalendar: &loaded.icalendar,
        on_conflict: OnConflict::KeepLocal,
    };
    let updated = sync
        .save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
        .expect("edit adding attachment succeeds");

    let stored = fixture.event(&id);
    let links = stored.links.as_ref().expect("links added");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["contentType"], "text/plain");
    assert_eq!(link["size"], 13);
    assert_eq!(link["title"], "agenda.txt");
    assert_eq!(link["rel"], "enclosure");

    let attachments = read_inline_attachments(&updated.icalendar).unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].data, b"agenda notes\n");
}

#[test]
fn keep_attachment_on_later_save_even_after_eds_strips_parameters() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let created = sync
        .save_component(
            &ical_with_binary_attach(
                "local-keep",
                "Original title",
                "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=application/pdf;FILENAME=report.pdf:JVBERi0xLjQK",
            ),
            None,
        )
        .expect("create succeeds");

    let server_before = fixture.event(&Id::from(created.uid.as_str()));
    let blob_id_before = server_before
        .links
        .as_ref()
        .unwrap()
        .values()
        .next()
        .unwrap()["blobId"]
        .as_str()
        .unwrap()
        .to_owned();
    let blobs_before = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());

    // Simulate EDS round-trip: e_cal_meta_backend_store_inline_attachments_sync and
    // e_cal_meta_backend_inline_local_attachments_sync strip FMTTYPE, SIZE, X-JMAP-KEY
    // and keep only FILENAME and base64 content.
    let edited = ical_with_binary_attach(
        &created.uid,
        "Renamed title",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=report.pdf:JVBERi0xLjQK",
    );
    let base = Base {
        icalendar: &created.icalendar,
        on_conflict: OnConflict::KeepLocal,
    };
    sync.save_component_since(Some(base), &edited, Some(&created.uid), Itip::Send)
        .expect("later save succeeds");

    let server_after = fixture.event(&Id::from(created.uid.as_str()));
    assert_eq!(server_after.title.as_deref(), Some("Renamed title"));
    let links_after = server_after.links.as_ref().expect("attachment kept");
    assert_eq!(links_after.len(), 1);
    let link = links_after.values().next().unwrap();
    assert_eq!(link["blobId"], blob_id_before, "existing blob must be kept");
    assert_eq!(link["contentType"], "application/pdf");
    assert_eq!(link["title"], "report.pdf");
    assert_eq!(link["rel"], "enclosure");

    let blobs_after = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());
    assert_eq!(
        blobs_after, blobs_before,
        "unchanged attachment must not be re-uploaded"
    );
}

#[test]
fn remove_attachment_deletes_blob_link_and_keeps_href_link() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let id = fixture.seed(&fixture.ours, "Doc sync", "2026-12-10T10:00:00");
    let blob_id = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"delete me".to_vec())
        });
    fixture.patch(
        &id,
        json!({
            "links": {
                "u1": {
                    "@type": "Link",
                    "href": "https://example.com/keep-me",
                    "contentType": "text/html"
                },
                "a1": {
                    "@type": "Link",
                    "blobId": blob_id.as_str(),
                    "contentType": "text/plain",
                    "size": 9,
                    "title": "remove.txt",
                    "rel": "enclosure"
                }
            }
        }),
    );

    let loaded = sync.load_component(id.as_str()).unwrap();
    assert!(loaded.icalendar.contains("https://example.com/keep-me"));
    assert_eq!(read_inline_attachments(&loaded.icalendar).unwrap().len(), 1);

    // User removes the file attachment, keeping the URL attachment.
    let edited = ical_with_binary_attach(
        id.as_str(),
        "Doc sync",
        "ATTACH;FMTTYPE=text/html;X-JMAP-KEY=u1:https://example.com/keep-me",
    );
    let base = Base {
        icalendar: &loaded.icalendar,
        on_conflict: OnConflict::KeepLocal,
    };
    let saved = sync
        .save_component_since(Some(base), &edited, Some(id.as_str()), Itip::Send)
        .expect("remove succeeds");

    let stored = fixture.event(&id);
    let links = stored.links.as_ref().expect("href link remains");
    assert_eq!(links.len(), 1);
    assert_eq!(links["u1"]["href"], "https://example.com/keep-me");
    assert!(links.get("a1").is_none(), "blob link must be removed");
    assert!(
        read_inline_attachments(&saved.icalendar)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn upload_over_max_size_upload_fails_with_clear_error_not_silent_drop() {
    let fixture = Fixture::start_with(MockServer::builder().size_upload(16));
    let sync = fixture.sync();

    let big_bytes = vec![b'X'; 64];
    let mut event = CalendarEvent::default();
    event.uid = Some("oversized-1".into());
    event.title = Some("Huge attachment".into());
    event.start = Some("2026-12-10T10:00:00".into());
    event.duration = Some("PT1H".into());
    let ical = event_to_ical_with_attachments(
        &event,
        &[ResolvedAttachment::new("a1", "huge.bin", big_bytes.clone())
            .with_content_type("application/octet-stream")],
    );

    let err = sync
        .save_component(&ical, None)
        .expect_err("oversized attachment must fail create");
    assert!(
        matches!(
            &err,
            SyncError::AttachmentTooLarge {
                filename,
                size: 64,
                limit: Some(16),
            } if filename == "huge.bin"
        ),
        "expected AttachmentTooLarge, got: {err:?}"
    );

    // Event must NOT have been created silently without the attachment.
    let (_, listed) = sync.list_existing().unwrap();
    assert!(
        listed.is_empty(),
        "oversized create must not file the event"
    );

    // Also fail on edit without modifying the existing event.
    let existing = fixture.seed(&fixture.ours, "Before edit", "2026-12-10T10:00:00");
    let loaded = sync.load_component(existing.as_str()).unwrap();
    let mut edit_event = CalendarEvent::default();
    edit_event.id = Some(existing.clone());
    edit_event.uid = Some(existing.to_string());
    edit_event.title = Some("Should not save".into());
    edit_event.start = Some("2026-12-10T10:00:00".into());
    edit_event.duration = Some("PT1H".into());
    let edit_ical = event_to_ical_with_attachments(
        &edit_event,
        &[ResolvedAttachment::new("a1", "huge.bin", big_bytes)],
    );
    let edit_err = sync
        .save_component_since(
            Some(Base {
                icalendar: &loaded.icalendar,
                on_conflict: OnConflict::KeepLocal,
            }),
            &edit_ical,
            Some(existing.as_str()),
            Itip::Send,
        )
        .expect_err("oversized attachment must fail edit");
    assert!(matches!(edit_err, SyncError::AttachmentTooLarge { .. }));
    assert_eq!(
        fixture.event(&existing).title.as_deref(),
        Some("Before edit")
    );
}

#[test]
fn received_invitation_with_binary_attach_uploads_blob() {
    let fixture = Fixture::start();
    fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |account| {
            account.seed_participant_identity("Olga", "mailto:olga@example.com", true);
        });
    let sync = fixture.sync().with_server_scheduling(true);

    let invite = concat!(
        "BEGIN:VCALENDAR\r\n",
        "VERSION:2.0\r\n",
        "PRODID:-//OtherClient//EN\r\n",
        "METHOD:REQUEST\r\n",
        "BEGIN:VEVENT\r\n",
        "UID:invite-attach-1\r\n",
        "DTSTART:20261210T140000Z\r\n",
        "DTEND:20261210T150000Z\r\n",
        "SUMMARY:Quarterly briefing\r\n",
        "ORGANIZER;CN=Vera:mailto:vera@example.com\r\n",
        "ATTENDEE;CN=Olga;PARTSTAT=ACCEPTED:mailto:olga@example.com\r\n",
        "ATTACH;VALUE=BINARY;ENCODING=BASE64;FMTTYPE=application/pdf;FILENAME=brief.pdf:JVBERi0xLjQK\r\n",
        "END:VEVENT\r\n",
        "END:VCALENDAR\r\n",
    );

    let saved = sync
        .save_component_with(invite, None, Itip::Received { reply: true })
        .expect("received invitation with binary attach succeeds");
    let stored = fixture.event(&Id::from(saved.uid.as_str()));
    let links = stored.links.as_ref().expect("attachment uploaded");
    assert_eq!(links.len(), 1);
    let link = links.values().next().unwrap();
    assert_eq!(link["title"], "brief.pdf");
    assert_eq!(link["contentType"], "application/pdf");
    assert_eq!(link["rel"], "enclosure");
    assert_eq!(link["size"], 9);

    let back = read_inline_attachments(&saved.icalendar).unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].data, b"%PDF-1.4\n");
}

#[test]
fn concurrent_server_attachment_is_kept_when_local_edit_touches_title() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Initial", "2026-12-10T10:00:00");
    let sync = fixture.sync();
    let base_info = sync.load_component(id.as_str()).unwrap();

    // Another client attaches a file on the server after our base was read.
    let blob_id = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"from other client".to_vec())
        });
    fixture.patch(
        &id,
        json!({
            "links": {
                "other1": {
                    "@type": "Link",
                    "blobId": blob_id.as_str(),
                    "contentType": "text/plain",
                    "size": 17,
                    "title": "remote.txt",
                    "rel": "enclosure"
                }
            }
        }),
    );

    // Local user edits only the title from base (which had no attachment).
    let edited = ical_without_attach(id.as_str(), "Locally edited");
    sync.save_component_since(
        Some(Base {
            icalendar: &base_info.icalendar,
            on_conflict: OnConflict::KeepLocal,
        }),
        &edited,
        Some(id.as_str()),
        Itip::Send,
    )
    .expect("concurrent edit succeeds");

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Locally edited"));
    let links = stored.links.as_ref().expect("remote attachment preserved");
    assert_eq!(links.len(), 1);
    assert_eq!(links["other1"]["title"], "remote.txt");
    let _ = BTreeMap::<String, ()>::new();
}

/// Seeds an event with one file attachment under link key `a1` and loads it.
fn seed_with_attachment(fixture: &Fixture, title: &str, data: &[u8]) -> (Id, String) {
    seed_with_files(fixture, title, &[("a1", data, "notes.txt")])
}

/// Seeds an event with a file attachment for each `(key, data, title)` and loads it.
fn seed_with_files(fixture: &Fixture, title: &str, files: &[(&str, &[u8], &str)]) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, title, "2026-12-10T10:00:00");
    let mut links = serde_json::Map::new();
    for (key, data, name) in files {
        let blob_id = fixture
            .server
            .with_account_mut(fixture.account_id.clone(), |a| {
                a.add_blob("text/plain", data.to_vec())
            });
        links.insert(
            (*key).to_owned(),
            json!({
                "@type": "Link",
                "blobId": blob_id.as_str(),
                "contentType": "text/plain",
                "size": data.len(),
                "title": name,
                "rel": "enclosure"
            }),
        );
    }
    fixture.patch(&id, json!({ "links": links }));
    let base = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, base)
}

/// Saves `edited` over `base` as an edit in Evolution.
fn save_edit(fixture: &Fixture, id: &Id, base: &str, edited: &str) {
    fixture
        .sync()
        .save_component_since(
            Some(Base {
                icalendar: base,
                on_conflict: OnConflict::KeepLocal,
            }),
            edited,
            Some(id.as_str()),
            Itip::Send,
        )
        .expect("edit succeeds");
}

/// An event in Evolution with `attach_lines` as its only attachments.
fn ical_with_attach_lines(id: &Id, summary: &str, attach_lines: &[&str]) -> String {
    ical_with_binary_attach(id.as_str(), summary, &attach_lines.join("\r\n"))
}

/// The link keys of a stored event.
fn link_keys(fixture: &Fixture, id: &Id) -> Vec<String> {
    fixture
        .event(id)
        .links
        .unwrap_or_default()
        .into_keys()
        .collect()
}

/// Saves `base` with a new summary only, as an edit of the title in Evolution.
fn save_title_edit(fixture: &Fixture, id: &Id, base: &str, from: &str, to: &str) {
    let edited = base.replace(&format!("SUMMARY:{from}"), &format!("SUMMARY:{to}"));
    assert_ne!(edited, base, "the summary must change");
    save_edit(fixture, id, base, &edited);
}

#[test]
fn a_file_that_another_client_replaced_is_kept_when_the_title_is_edited() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    // Another client puts new content under the same link key.
    let new_blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"draft two".to_vec())
        });
    fixture.patch(
        &id,
        json!({ "links/a1/blobId": new_blob.as_str(), "links/a1/size": 9 }),
    );

    save_title_edit(&fixture, &id, &base, "Minutes", "Minutes v2");

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Minutes v2"));
    let links = stored
        .links
        .as_ref()
        .expect("the attachment of the other client is kept");
    assert_eq!(links.len(), 1, "links: {links:?}");
    assert_eq!(links["a1"]["blobId"], new_blob.as_str());
}

#[test]
fn a_file_that_another_client_renamed_is_kept_when_the_title_is_edited() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    fixture.patch(&id, json!({ "links/a1/title": "final.txt" }));

    save_title_edit(&fixture, &id, &base, "Minutes", "Minutes v2");

    let stored = fixture.event(&id);
    let links = stored
        .links
        .as_ref()
        .expect("the renamed attachment is kept");
    assert_eq!(links.len(), 1, "links: {links:?}");
    assert_eq!(links["a1"]["title"], "final.txt");
}

#[test]
fn a_file_the_user_removed_is_removed_on_the_server() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    save_edit(
        &fixture,
        &id,
        &base,
        &ical_without_attach(id.as_str(), "Minutes"),
    );

    assert!(
        fixture.event(&id).links.unwrap_or_default().is_empty(),
        "the removed attachment must go"
    );
}

#[test]
fn a_file_that_another_client_put_under_a_new_key_is_removed_when_the_user_removes_it() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    // Another client keeps the file, but under a new link key.
    let links = fixture.event(&id).links.expect("the seeded file");
    fixture.patch(&id, json!({ "links": { "b7": links["a1"].clone() } }));

    save_edit(
        &fixture,
        &id,
        &base,
        &ical_without_attach(id.as_str(), "Minutes"),
    );

    assert!(
        link_keys(&fixture, &id).is_empty(),
        "the file that the user removed must go also under its new key"
    );
}

const DRAFT_ONE: &str = "ZHJhZnQgb25l";
const DRAFT_TWO: &str = "ZHJhZnQgdHdv";

#[test]
fn the_copy_that_the_user_keeps_of_two_equal_files_keeps_its_link() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_files(
        &fixture,
        "Minutes",
        &[
            ("a1", b"draft one", "notes.txt"),
            ("a2", b"draft one", "notes.txt"),
        ],
    );

    let kept =
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt;X-JMAP-KEY=a2:{DRAFT_ONE}");
    save_edit(
        &fixture,
        &id,
        &base,
        &ical_with_attach_lines(&id, "Minutes", &[&kept]),
    );

    assert_eq!(link_keys(&fixture, &id), ["a2"]);
}

#[test]
fn the_user_removes_the_first_of_two_files_of_one_name_after_eds_drops_the_keys() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_files(
        &fixture,
        "Minutes",
        &[
            ("a1", b"draft one", "notes.txt"),
            ("a2", b"draft two", "notes.txt"),
        ],
    );

    let kept = format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt:{DRAFT_TWO}");
    save_edit(
        &fixture,
        &id,
        &base,
        &ical_with_attach_lines(&id, "Minutes", &[&kept]),
    );

    assert_eq!(link_keys(&fixture, &id), ["a2"]);
}

#[test]
fn a_file_that_another_client_removed_is_not_uploaded_again() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");
    let blobs_before = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());

    fixture.patch(&id, json!({ "links/a1": null }));

    save_title_edit(&fixture, &id, &base, "Minutes", "Minutes v2");

    assert!(link_keys(&fixture, &id).is_empty());
    let blobs_after = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());
    assert_eq!(blobs_after, blobs_before, "no new upload");
}

#[test]
fn a_second_copy_of_an_attached_file_is_uploaded() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    let first =
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt;X-JMAP-KEY=a1:{DRAFT_ONE}");
    let second = format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt:{DRAFT_ONE}");
    save_edit(
        &fixture,
        &id,
        &base,
        &ical_with_attach_lines(&id, "Minutes", &[&first, &second]),
    );

    assert_eq!(link_keys(&fixture, &id), ["a1", "a2"]);
}

#[test]
fn a_new_file_keeps_its_own_link_key() {
    let fixture = Fixture::start();
    let line =
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt;X-JMAP-KEY=k9:{DRAFT_ONE}");
    let saved = fixture
        .sync()
        .save_component(&ical_with_binary_attach("local-k9", "Minutes", &line), None)
        .expect("create succeeds");

    assert_eq!(link_keys(&fixture, &Id::from(saved.uid.as_str())), ["k9"]);
}

#[test]
fn a_new_file_takes_the_next_free_link_key() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Minutes", "2026-12-10T10:00:00");
    fixture.patch(
        &id,
        json!({ "links": { "a1": { "@type": "Link", "href": "https://example.com/agenda" } } }),
    );
    let base = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;

    let href = "ATTACH;X-JMAP-KEY=a1:https://example.com/agenda";
    let file = format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt:{DRAFT_ONE}");
    save_edit(
        &fixture,
        &id,
        &base,
        &ical_with_attach_lines(&id, "Minutes", &[href, &file]),
    );

    let stored = fixture.event(&id);
    let links = stored.links.expect("links");
    assert_eq!(links.keys().collect::<Vec<_>>(), ["a1", "a2"]);
    assert_eq!(links["a2"]["title"], "notes.txt");
}

/// Loads an event with one file of `size` bytes from a server with `builder`.
fn loaded_file_size(builder: jmap_mock::MockServerBuilder, size: usize) -> Option<usize> {
    let fixture = Fixture::start_with(builder);
    let (id, _) = seed_with_files(
        &fixture,
        "Big file",
        &[("a1", &vec![b'x'; size], "big.txt")],
    );
    let loaded = fixture.sync().load_component(id.as_str()).unwrap();
    let files = read_inline_attachments(&loaded.icalendar).unwrap();
    files.first().map(|file| file.data.len())
}

const TWO_MIB: usize = 2 * 1024 * 1024;

#[test]
fn a_file_larger_than_a_small_upload_limit_still_loads() {
    let size = 4096;
    assert_eq!(
        loaded_file_size(MockServer::builder().size_upload(16), size),
        Some(size)
    );
}

#[test]
fn a_two_mib_file_loads_from_a_server_with_no_upload_limit() {
    assert_eq!(
        loaded_file_size(MockServer::builder().no_size_upload(), TWO_MIB),
        Some(TWO_MIB)
    );
}

#[test]
fn a_two_mib_file_loads_from_a_server_with_a_very_large_upload_limit() {
    assert_eq!(
        loaded_file_size(MockServer::builder().size_upload(1 << 30), TWO_MIB),
        Some(TWO_MIB)
    );
}

#[test]
fn an_upload_that_the_server_refuses_over_its_limit_is_too_large() {
    let fixture = Fixture::start_with(MockServer::builder().size_upload(1000));
    let sync = fixture.sync();
    sync.list_existing().expect("the session is fetched");
    // The server enforces a lower limit than its session gave.
    fixture.server.state().lock().unwrap().size_upload = Some(16);

    let line =
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt:{DRAFT_ONE}{DRAFT_TWO}");
    let err = sync
        .save_component(
            &ical_with_binary_attach("local-limit", "Minutes", &line),
            None,
        )
        .expect_err("the server refuses the upload");

    assert!(
        matches!(
            &err,
            SyncError::AttachmentTooLarge { filename, size: 18, limit: Some(1000) }
                if filename == "notes.txt"
        ),
        "got: {err:?}"
    );
}

#[test]
fn a_file_with_no_valid_media_type_gets_one_from_its_name_or_its_bytes() {
    use jmap_cal_sync::attachments::content_type_for;
    use jmap_ical::InlineAttachment;

    let by_name = [
        ("a.pdf", "application/pdf"),
        ("a.PNG", "image/png"),
        ("a.jpg", "image/jpeg"),
        ("a.jpeg", "image/jpeg"),
        ("a.gif", "image/gif"),
        ("a.webp", "image/webp"),
        ("a.svg", "image/svg+xml"),
        ("a.txt", "text/plain"),
        ("a.md", "text/plain"),
        ("a.htm", "text/html"),
        ("a.csv", "text/csv"),
        ("a.ics", "text/calendar"),
        ("a.vcf", "text/vcard"),
        ("a.json", "application/json"),
        ("a.xml", "application/xml"),
        ("a.zip", "application/zip"),
        ("a.gz", "application/gzip"),
        ("a.tar", "application/x-tar"),
        ("a.doc", "application/msword"),
        (
            "a.docx",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        ("a.xls", "application/vnd.ms-excel"),
        (
            "a.xlsx",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        ("a.ppt", "application/vnd.ms-powerpoint"),
        (
            "a.pptx",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        ("a.odt", "application/vnd.oasis.opendocument.text"),
        ("a.ods", "application/vnd.oasis.opendocument.spreadsheet"),
        ("a.odp", "application/vnd.oasis.opendocument.presentation"),
    ];
    let file = |name: &str, content_type: Option<&str>, data: &[u8]| {
        let mut attachment = InlineAttachment::new(data.to_vec());
        attachment.filename = Some(name.to_owned());
        attachment.content_type = content_type.map(str::to_owned);
        attachment
    };
    for (name, expected) in by_name {
        assert_eq!(content_type_for(&file(name, None, b"")), expected, "{name}");
    }
    assert_eq!(
        content_type_for(&file("a.pdf", Some("text/plain"), b"")),
        "text/plain"
    );
    let by_bytes: [(&[u8], &str); 6] = [
        (b"%PDF-1.7", "application/pdf"),
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff\xe0", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"PK\x03\x04", "application/zip"),
    ];
    for (data, expected) in by_bytes {
        assert_eq!(content_type_for(&file("blob", None, data)), expected);
    }
    assert_eq!(
        content_type_for(&file("blob", None, b"plain")),
        "application/octet-stream"
    );
}

#[test]
fn a_file_that_another_client_removed_stays_removed_beside_a_file_of_its_name() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_files(
        &fixture,
        "Minutes",
        &[
            ("a1", b"draft one", "notes.txt"),
            ("a2", b"draft two", "notes.txt"),
        ],
    );
    let blobs_before = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());

    fixture.patch(&id, json!({ "links/a1": null }));

    save_title_edit(&fixture, &id, &base, "Minutes", "Minutes v2");

    assert_eq!(link_keys(&fixture, &id), ["a2"]);
    let blobs_after = fixture
        .server
        .with_account(fixture.account_id.clone(), |a| a.blobs.len());
    assert_eq!(blobs_after, blobs_before, "no new upload");
}

#[test]
fn a_second_copy_of_a_file_that_another_client_added_is_kept_when_the_title_is_edited() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    // Another client attaches the same file again under its own link key.
    let copy = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"draft one".to_vec())
        });
    fixture.patch(
        &id,
        json!({ "links/b1": {
            "@type": "Link",
            "blobId": copy.as_str(),
            "contentType": "text/plain",
            "size": 9,
            "title": "notes.txt",
            "rel": "enclosure"
        } }),
    );

    save_title_edit(&fixture, &id, &base, "Minutes", "Minutes v2");

    assert_eq!(link_keys(&fixture, &id), ["a1", "b1"]);
}

#[test]
fn the_user_removes_a_file_that_another_client_attached_a_second_time() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");
    let copy = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"draft one".to_vec())
        });
    fixture.patch(
        &id,
        json!({ "links/b1": {
            "@type": "Link",
            "blobId": copy.as_str(),
            "contentType": "text/plain",
            "size": 9,
            "title": "notes.txt",
            "rel": "enclosure"
        } }),
    );

    save_edit(
        &fixture,
        &id,
        &base,
        &ical_without_attach(id.as_str(), "Minutes"),
    );

    // The user removed the one copy they saw; the copy of the other client stays.
    assert_eq!(link_keys(&fixture, &id), ["b1"]);
}

#[test]
fn an_edit_with_no_base_keeps_a_file_that_its_copy_does_not_hold() {
    let fixture = Fixture::start();
    let (id, _) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    // A copy with no base and no file: the download of the file failed when
    // Evolution loaded the event, so the user never saw it.
    fixture
        .sync()
        .save_component_with(
            &ical_without_attach(id.as_str(), "Minutes v2"),
            Some(id.as_str()),
            Itip::Send,
        )
        .expect("edit succeeds");

    assert_eq!(fixture.event(&id).title.as_deref(), Some("Minutes v2"));
    assert_eq!(link_keys(&fixture, &id), ["a1"]);
}

#[test]
fn a_received_update_without_a_file_removes_it() {
    let fixture = Fixture::start();
    let (id, _) = seed_with_attachment(&fixture, "Minutes", b"draft one");

    // The organizer removed the file and sent the update.
    fixture
        .sync()
        .save_component_with(
            &ical_without_attach(id.as_str(), "Minutes"),
            Some(id.as_str()),
            Itip::Received { reply: false },
        )
        .expect("update succeeds");

    assert!(link_keys(&fixture, &id).is_empty());
}

/// Seeds "Minutes" with "draft one" under `a1`, lets a different client put
/// "draft two" under the same key, and saves the user's removal of the file
/// with a new title.
fn remove_a_file_that_another_client_replaced(
    on_conflict: OnConflict,
) -> (Fixture, Id, Result<jmap_cal_sync::ComponentInfo, SyncError>) {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");
    let new_blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"draft two".to_vec())
        });
    fixture.patch(
        &id,
        json!({ "links/a1/blobId": new_blob.as_str(), "links/a1/size": 9 }),
    );
    let result = fixture.sync().save_component_since(
        Some(Base {
            icalendar: &base,
            on_conflict,
        }),
        &ical_without_attach(id.as_str(), "Minutes v2"),
        Some(id.as_str()),
        Itip::Send,
    );
    (fixture, id, result)
}

#[test]
fn fail_refuses_the_removal_of_a_file_that_another_client_replaced() {
    let (fixture, id, result) = remove_a_file_that_another_client_replaced(OnConflict::Fail);

    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");
    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Minutes"));
    assert_eq!(link_keys(&fixture, &id), ["a1"]);
}

#[test]
fn keep_server_keeps_a_file_that_another_client_replaced_and_sends_the_title() {
    let (fixture, id, result) = remove_a_file_that_another_client_replaced(OnConflict::KeepServer);

    result.expect("the save succeeds");
    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Minutes v2"));
    assert_eq!(link_keys(&fixture, &id), ["a1"]);
}

#[test]
fn keep_local_removes_a_file_that_another_client_replaced() {
    let (fixture, id, result) = remove_a_file_that_another_client_replaced(OnConflict::KeepLocal);

    result.expect("the save succeeds");
    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Minutes v2"));
    assert!(link_keys(&fixture, &id).is_empty(), "{:?}", stored.links);
}

#[test]
fn fail_accepts_the_removal_of_a_file_next_to_a_file_that_another_client_added() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");
    let new_blob = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", b"agenda".to_vec())
        });
    fixture.patch(
        &id,
        json!({ "links/a2": {
            "@type": "Link", "blobId": new_blob.as_str(), "contentType": "text/plain",
            "size": 6, "title": "agenda.txt", "rel": "enclosure"
        }}),
    );

    fixture
        .sync()
        .save_component_since(
            Some(Base {
                icalendar: &base,
                on_conflict: OnConflict::Fail,
            }),
            &ical_without_attach(id.as_str(), "Minutes"),
            Some(id.as_str()),
            Itip::Send,
        )
        .expect("no conflict");

    assert_eq!(link_keys(&fixture, &id), ["a2"]);
}

#[test]
fn an_event_that_eds_cached_with_one_file_for_two_names_keeps_both_files() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Minutes", "2026-12-10T10:00:00");
    let mut links = serde_json::Map::new();
    for (key, data) in [("a1", b"draft one"), ("a2", b"draft two")] {
        let blob = fixture
            .server
            .with_account_mut(fixture.account_id.clone(), |a| {
                a.add_blob("text/plain", data.to_vec())
            });
        links.insert(
            key.to_owned(),
            json!({ "@type": "Link", "blobId": blob.as_str(), "contentType": "text/plain",
                    "title": "notes.txt", "rel": "enclosure" }),
        );
    }
    fixture.patch(&id, json!({ "links": links }));
    let before = fixture.event(&id).links;

    // An older version gave both files one name, and EDS kept the last content for both.
    let line = |key: &str, data: &str| {
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=notes.txt{key}:{data}")
    };
    let base = ical_with_attach_lines(
        &id,
        "Minutes",
        &[
            &line(";X-JMAP-KEY=a1", DRAFT_ONE),
            &line(";X-JMAP-KEY=a2", DRAFT_TWO),
        ],
    );
    let cached = line("", DRAFT_TWO);
    save_edit(
        &fixture,
        &id,
        &base,
        &ical_with_attach_lines(&id, "Minutes v2", &[&cached, &cached]),
    );

    let after = fixture.event(&id);
    assert_eq!(after.title.as_deref(), Some("Minutes v2"));
    assert_eq!(after.links, before);
}

#[test]
fn a_file_replaced_by_a_copy_of_a_file_with_another_unsafe_name_keeps_the_new_content() {
    let fixture = Fixture::start();
    let (id, _) = seed_with_files(
        &fixture,
        "Minutes",
        &[("a1", b"draft one", "★.txt"), ("a2", b"draft two", "☀.txt")],
    );
    // EDS writes these two names to two cache files, so the edit is real.
    let line = |name: &str, key: &str, data: &str| {
        format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME={name}.txt{key}:{data}")
    };
    let base = ical_with_attach_lines(
        &id,
        "Minutes",
        &[
            &line("★", ";X-JMAP-KEY=a1", DRAFT_ONE),
            &line("☀", ";X-JMAP-KEY=a2", DRAFT_TWO),
        ],
    );
    let edited = ical_with_attach_lines(
        &id,
        "Minutes",
        &[&line("★", "", DRAFT_TWO), &line("☀", "", DRAFT_TWO)],
    );

    save_edit(&fixture, &id, &base, &edited);

    let stored = fixture.sync().load_component(id.as_str()).unwrap();
    let files = read_inline_attachments(&stored.icalendar).unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files.iter().all(|file| file.data == b"draft two"),
        "{files:?}"
    );
}

#[test]
fn the_user_removes_a_file_and_the_copy_that_another_client_added_first_stays() {
    let fixture = Fixture::start();
    let (id, base) = seed_with_attachment(&fixture, "Minutes", b"draft one");
    let mut copy = fixture.event(&id).links.unwrap()["a1"].clone();
    copy["cid"] = json!("new@example.org");
    fixture.patch(&id, json!({ "links/a0": copy }));

    save_edit(
        &fixture,
        &id,
        &base,
        &ical_without_attach(id.as_str(), "Minutes"),
    );

    assert_eq!(link_keys(&fixture, &id), ["a0"]);
    assert_eq!(
        fixture.event(&id).links.unwrap()["a0"]["cid"],
        "new@example.org"
    );
}

#[test]
fn fail_refuses_the_removal_of_a_file_that_another_client_copied_and_renamed() {
    let f = Fixture::start();
    let (id, base) = seed_with_attachment(&f, "Minutes", b"draft one");
    let mut copy = f.event(&id).links.unwrap()["a1"].clone();
    copy["cid"] = json!("other@example.org");
    f.patch(
        &id,
        json!({"links/a0": copy, "links/a1/title": "revised.txt"}),
    );
    let result = f.sync().save_component_since(
        Some(Base {
            icalendar: &base,
            on_conflict: OnConflict::Fail,
        }),
        &ical_without_attach(id.as_str(), "Minutes"),
        Some(id.as_str()),
        Itip::Send,
    );
    assert!(
        matches!(result, Err(SyncError::OutOfSync(_))),
        "{result:?} {:?}",
        link_keys(&f, &id)
    );
    assert_eq!(link_keys(&f, &id), ["a0", "a1"]);
}
