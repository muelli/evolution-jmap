// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The files in the base of an edit, after an update whose answer got lost.

mod common;

use common::Fixture;
use common::blob_faults::{BlobFault, blob_client};
use jmap_cal_sync::{Base, CalSync, Itip, OnConflict};
use jmap_ical::{InlineAttachment, read_inline_attachments};
use jmap_proto::Id;
use serde_json::{Map, Value, json};

/// The key, the title and the content of a link.
type File = (&'static str, &'static str, &'static str);

struct Event {
    fixture: Fixture,
    id: Id,
    sync: CalSync,
    fault: BlobFault,
    base: String,
}

impl Event {
    /// An event that the user sees with `files`.
    fn with(files: &[File]) -> Self {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Budget", "2026-12-10T10:00:00");
        let fault = BlobFault::default();
        let sync = fixture.sync_with(blob_client(fixture.server.origin(), &fault));
        let mut event = Self {
            fixture,
            id,
            sync,
            fault,
            base: String::new(),
        };
        event.store(files);
        event.base = event
            .sync
            .load_component(event.id.as_str())
            .unwrap()
            .icalendar;
        event
    }

    /// The server has `files` from now on.
    fn store(&self, files: &[File]) {
        let account_id = self.fixture.account_id.clone();
        let links: Map<String, Value> = files
            .iter()
            .map(|(key, title, content)| {
                let blob = self
                    .fixture
                    .server
                    .with_account_mut(account_id.clone(), |account| {
                        account.add_blob("text/plain", content.as_bytes().to_vec())
                    });
                let link = json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(),
                    "title": title, "contentType": "text/plain", "size": content.len()});
                ((*key).to_owned(), link)
            })
            .collect();
        self.fixture.patch(&self.id, json!({ "links": links }));
    }

    /// The base text with the files that `change` leaves, as EDS gives them back.
    fn edited(&self, change: impl Fn(&mut Vec<InlineAttachment>)) -> String {
        let mut files = read_inline_attachments(&self.base).unwrap();
        change(&mut files);
        let text = self.base.replace("\r\n ", "");
        let lines = text.split_inclusive('\n');
        let text: String = lines.filter(|line| !line.starts_with("ATTACH")).collect();
        let lines: String = files
            .iter()
            .map(|file| {
                let name = file.filename.as_deref().unwrap();
                let data = match file.data.as_slice() {
                    b"one" => "b25l",
                    b"two" => "dHdv",
                    other => panic!("no Base64 text for {other:?}"),
                };
                format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=\"{name}\":{data}\r\n")
            })
            .collect();
        text.replace("END:VEVENT", &format!("{lines}END:VEVENT"))
    }

    /// The files of the base after the updates `sent`.
    fn after(&self, sent: &[String]) -> Option<Vec<(String, String, String)>> {
        let text = self
            .sync
            .version_after(self.id.as_str(), &self.base, sent)?;
        let files = read_inline_attachments(&text).unwrap();
        let mut files: Vec<_> = files
            .into_iter()
            .map(|file| {
                let title = file.effective_filename();
                let content = String::from_utf8(file.data).unwrap();
                (file.key.unwrap_or_default(), title, content)
            })
            .collect();
        files.sort_unstable();
        Some(files)
    }
}

fn file(name: &str, content: &str) -> InlineAttachment {
    let mut file = InlineAttachment::new(content.as_bytes().to_vec());
    file.filename = Some(name.to_owned());
    file
}

fn files(files: &[File]) -> Option<Vec<(String, String, String)>> {
    let owned = |(key, title, content): &File| {
        (
            (*key).to_owned(),
            (*title).to_owned(),
            (*content).to_owned(),
        )
    };
    Some(files.iter().map(owned).collect())
}

#[test]
fn a_new_file_is_in_the_base_only_if_the_server_has_it() {
    let one = ("a1", "x.txt", "one");
    let cases: [(&[File], _); 6] = [
        (&[one], files(&[one])),
        (&[], None),
        // Another client stored a file of the same name or the same content.
        (&[("a1", "x.txt", "two")], None),
        (&[("a1", "y.txt", "one")], None),
        (&[("z", "y.txt", "one"), one], files(&[one])),
        // The user added one file, so only one of the two can go.
        (&[one, ("a2", "x.txt", "one")], files(&[one])),
    ];
    for (stored, expected) in cases {
        let event = Event::with(&[]);
        let sent = event.edited(|files| files.push(file("x.txt", "one")));
        event.store(stored);
        assert_eq!(event.after(&[sent]), expected, "{stored:?}");
    }
}

#[test]
fn a_removed_file_is_in_the_base_only_if_the_server_has_it() {
    let (one, two) = (("a1", "x.txt", "one"), ("a2", "x.txt", "two"));
    let cases: [(&[File], _); 4] = [
        (&[one, two], None),
        (&[one], files(&[one])),
        // Another client gave the key of the file to a new file.
        (&[one, ("a2", "z.txt", "two")], files(&[one])),
        // The other file has the same name and size.
        (&[("a2", "x.txt", "one")], files(&[one])),
    ];
    for (stored, expected) in cases {
        let event = Event::with(&[one, two]);
        let sent = event.edited(|files| files.retain(|file| file.data == b"one"));
        event.store(stored);
        assert_eq!(event.after(&[sent]), expected, "{stored:?}");
    }
}

/// The other file keeps its blob, so its content needs no download.
#[test]
fn a_removed_file_goes_beside_a_known_file_of_the_same_name_and_size() {
    let (one, two) = (("a1", "x.txt", "one"), ("a2", "x.txt", "two"));
    let event = Event::with(&[one, two]);
    let sent = event.edited(|files| files.retain(|file| file.data == b"one"));
    event.fixture.patch(&event.id, json!({"links/a2": null}));
    event.fault.reset_downloads();
    assert_eq!(event.after(&[sent]), files(&[one]));
    assert_eq!(event.fault.downloads(), 0);
}

/// The base keeps the key that the server still has, and names each new link one time.
#[test]
fn two_equal_files_count_two_times() {
    let (first, second) = (("a1", "x.txt", "one"), ("a2", "x.txt", "one"));
    let event = Event::with(&[first]);
    let sent = event.edited(|files| files.push(files[0].clone()));
    event.store(&[first, second]);
    assert_eq!(event.after(&[sent]), files(&[first, second]));

    for left in [first, second] {
        let event = Event::with(&[first, second]);
        let sent = event.edited(|files| drop(files.pop()));
        event.store(&[left]);
        assert_eq!(event.after(&[sent]), files(&[left]));
    }
}

/// The server has the other one of two equal files, or none. EDS shows "x (a1).txt".
#[test]
fn a_kept_file_does_not_get_its_name_in_eds_as_its_title() {
    let (first, second) = (("a1", "x.txt", "one"), ("a2", "x.txt", "one"));
    let other = ("a1", "z.txt", "two");
    for stored in [&[second][..], &[other], &[other, second]] {
        let event = Event::with(&[first, second]);
        let sent = event.edited(|files| drop(files.pop()));
        event.store(stored);
        let text =
            event
                .sync
                .version_after(event.id.as_str(), &event.base, std::slice::from_ref(&sent));
        let base = Base {
            icalendar: text.as_deref().unwrap_or(&event.base),
            on_conflict: OnConflict::KeepServer,
        };

        let id = Some(event.id.as_str());
        let saved = event
            .sync
            .save_component_since(Some(base), &sent, id, Itip::Send);

        saved.unwrap();
        let links = event.fixture.event(&event.id).links.unwrap_or_default();
        let titles: Vec<_> = links.values().map(|link| link["title"].clone()).collect();
        let expected: Vec<_> = stored.iter().map(|(_, title, _)| *title).collect();
        assert_eq!(titles, expected);
    }
}

/// EDS shows "x (a1).txt" for the first file, and the server stores the title.
#[test]
fn a_file_with_new_content_keeps_its_title() {
    let (one, other) = (("a1", "x.txt", "one"), ("a2", "x.txt", "other"));
    let new = ("a1", "x.txt", "two");
    let event = Event::with(&[one, other]);
    let sent = event.edited(|files| {
        files.retain(|file| file.data == b"one");
        files[0].data = b"two".to_vec();
    });
    event.store(&[new]);
    assert_eq!(event.after(&[sent]), files(&[new]));
}

/// The texts do not tell which update arrived.
#[test]
fn each_file_of_two_updates_counts_on_its_own() {
    let (one, two) = (("a1", "x.txt", "one"), ("a2", "y.txt", "two"));
    for (stored, expected) in [
        (&[][..], None),
        (&[one], files(&[one])),
        (&[one, two], files(&[one, two])),
    ] {
        let event = Event::with(&[]);
        let first = event.edited(|files| files.push(file("x.txt", "one")));
        let second = event.edited(|files| {
            files.push(file("x.txt", "one"));
            files.push(file("y.txt", "two"));
        });
        event.store(stored);
        assert_eq!(event.after(&[second, first]), expected, "{stored:?}");
    }
}

/// The save reads the file again and reports the error.
#[test]
fn a_file_that_does_not_download_does_not_change_the_base() {
    let one = ("a1", "x.txt", "one");
    let event = Event::with(&[]);
    let sent = event.edited(|files| files.push(file("x.txt", "one")));
    event.store(&[one]);
    event.fault.set(Some(503));
    assert_eq!(event.after(std::slice::from_ref(&sent)), None);
    event.fault.clear();
    assert_eq!(event.after(&[sent]), files(&[one]));
}
