// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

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
        &[ResolvedAttachment {
            key: "a1".to_owned(),
            filename: "contract.pdf".to_owned(),
            content_type: None,
            size: pdf_bytes.len() as u64,
            data: pdf_bytes.clone(),
        }],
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
        &[ResolvedAttachment {
            key: "a1".to_owned(),
            filename: "huge.bin".to_owned(),
            content_type: Some("application/octet-stream".to_owned()),
            size: big_bytes.len() as u64,
            data: big_bytes.clone(),
        }],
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
        &[ResolvedAttachment {
            key: "a1".to_owned(),
            filename: "huge.bin".to_owned(),
            content_type: None,
            size: big_bytes.len() as u64,
            data: big_bytes,
        }],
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
    let id = fixture.seed(&fixture.ours, title, "2026-12-10T10:00:00");
    let blob_id = fixture
        .server
        .with_account_mut(fixture.account_id.clone(), |a| {
            a.add_blob("text/plain", data.to_vec())
        });
    fixture.patch(
        &id,
        json!({
            "links": {
                "a1": {
                    "@type": "Link",
                    "blobId": blob_id.as_str(),
                    "contentType": "text/plain",
                    "size": data.len(),
                    "title": "notes.txt",
                    "rel": "enclosure"
                }
            }
        }),
    );
    let base = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, base)
}

/// Saves `base` with a new summary only, as an edit of the title in Evolution.
fn save_title_edit(fixture: &Fixture, id: &Id, base: &str, from: &str, to: &str) {
    let edited = base.replace(&format!("SUMMARY:{from}"), &format!("SUMMARY:{to}"));
    assert_ne!(edited, base, "the summary must change");
    fixture
        .sync()
        .save_component_since(
            Some(Base {
                icalendar: base,
                on_conflict: OnConflict::KeepLocal,
            }),
            &edited,
            Some(id.as_str()),
            Itip::Send,
        )
        .expect("title edit succeeds");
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

    let edited = ical_without_attach(id.as_str(), "Minutes");
    fixture
        .sync()
        .save_component_since(
            Some(Base {
                icalendar: &base,
                on_conflict: OnConflict::KeepLocal,
            }),
            &edited,
            Some(id.as_str()),
            Itip::Send,
        )
        .expect("remove succeeds");

    assert!(
        fixture.event(&id).links.unwrap_or_default().is_empty(),
        "the removed attachment must go"
    );
}
