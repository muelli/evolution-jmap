// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The files of one occurrence of a series.

mod common;

use std::collections::BTreeMap;

use common::Fixture;
use common::blob_faults::{BlobFault, blob_client};
use jmap_cal_sync::{Base, Itip, OnConflict};
use jmap_ical::{read_inline_attachments, read_occurrence_inline_attachments};
use jmap_proto::Id;
use serde_json::{Value, json};

const DAY: &str = "2026-12-11T10:00:00";
const NEXT_DAY: &str = "2026-12-12T10:00:00";

struct Series {
    fixture: Fixture,
    id: Id,
}

/// The names and the contents of files.
type Files = Vec<(String, String)>;

fn files(files: &[(&str, &str)]) -> Files {
    let owned = |(name, content): &(&str, &str)| ((*name).to_owned(), (*content).to_owned());
    files.iter().map(owned).collect()
}

fn attach(name: &str, content: &str) -> String {
    let data = match content {
        "one" => "b25l",
        "two" => "dHdv",
        "three" => "dGhyZWU=",
        other => panic!("no Base64 text for {other}"),
    };
    format!("ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME={name}:{data}\r\n")
}

/// `text` with `lines` in its component number `at`, and with no line that starts with `without`.
fn edited(text: &str, at: usize, without: &str, lines: &str) -> String {
    let text = text.replace("\r\n ", "");
    let mut parts: Vec<String> = text.split("END:VEVENT").map(str::to_owned).collect();
    let part = parts[at].split_inclusive('\n');
    let kept = part.filter(|line| without.is_empty() || !line.contains(without));
    parts[at] = kept.collect::<String>() + lines;
    parts.join("END:VEVENT")
}

/// `text` with a changed occurrence on `day` that has `lines`.
fn with_occurrence(text: &str, day: &str, lines: &str) -> String {
    let time = day.replace(['-', ':'], "");
    let uid = text.lines().find(|line| line.starts_with("UID:")).unwrap();
    let occurrence = format!(
        "BEGIN:VEVENT\r\n{uid}\r\nRECURRENCE-ID:{time}Z\r\nDTSTART:{time}Z\r\nDURATION:PT1H\r\n\
         STATUS:CONFIRMED\r\nSUMMARY:Weekly\r\n{lines}END:VEVENT\r\nEND:VCALENDAR"
    );
    text.replace("END:VCALENDAR", &occurrence)
}

impl Series {
    /// A daily series with `extra`.
    fn with(extra: Value) -> Self {
        let fixture = Fixture::start();
        let state = fixture.server.state();
        state.lock().unwrap().calendar_event_patch_needs_parents = true;
        let id = fixture.seed(&fixture.ours, "Weekly", "2026-12-10T10:00:00");
        let rule = json!({"@type": "RecurrenceRule", "frequency": "daily", "count": 6});
        fixture.patch(&id, json!({"duration": "PT1H", "recurrenceRule": rule}));
        fixture.patch(&id, extra);
        Self { fixture, id }
    }

    fn link(&self, name: &str, content: &str) -> Value {
        let account_id = self.fixture.account_id.clone();
        let blob = self.fixture.server.with_account_mut(account_id, |account| {
            account.add_blob("text/plain", content.as_bytes().to_vec())
        });
        json!({"@type": "Link", "rel": "enclosure", "blobId": blob.as_str(), "title": name,
            "contentType": "text/plain", "size": content.len()})
    }

    fn patch(&self, patch: Value) {
        self.fixture.patch(&self.id, patch);
    }

    fn text(&self) -> String {
        let sync = self.fixture.sync();
        sync.load_component(self.id.as_str()).unwrap().icalendar
    }

    /// Saves `text` as an edit of `base`, and gives the text that EDS gets back.
    fn save(&self, base: &str, text: &str) -> String {
        let base = Base {
            icalendar: base,
            on_conflict: OnConflict::KeepLocal,
        };
        let id = Some(self.id.as_str());
        let saved = self
            .fixture
            .sync()
            .save_component_since(Some(base), text, id, Itip::Send);
        saved.unwrap().icalendar
    }

    fn links(&self, day: Option<&str>) -> BTreeMap<String, Value> {
        let event = self.fixture.event(&self.id);
        let mut links = event.links.clone().unwrap_or_default();
        let overrides = event.recurrence_overrides.unwrap_or_default();
        let own = day.and_then(|day| overrides.get(day)?.as_object().cloned());
        for (key, value) in own.unwrap_or_default() {
            if key == "links" {
                links = serde_json::from_value(value).unwrap();
            } else if let Some(key) = key.strip_prefix("links/") {
                // RFC 8984 section 1.4.9: the parent of a path must exist.
                assert!(event.links.is_some(), "links/{key} has no parent");
                match value {
                    Value::Null => drop(links.remove(key)),
                    value => drop(links.insert(key.to_owned(), value)),
                }
            }
        }
        links
    }

    /// The files that the server has for the series, or for the occurrence on `day`.
    fn stored(&self, day: Option<&str>) -> Files {
        let client = self.fixture.client();
        let account_id = &self.fixture.account_id;
        let content = |link: &Value| {
            let blob = Id::from(link["blobId"].as_str().unwrap());
            let data = client.download_blob(account_id, &blob, "x", 1000).unwrap();
            let title = link["title"].as_str().unwrap().to_owned();
            (title, String::from_utf8(data).unwrap())
        };
        let mut files: Files = self.links(day).values().map(content).collect();
        files.sort_unstable();
        files
    }
}

/// The files that `text` shows for the occurrence on `day`, with their local names.
fn shown(text: &str, day: &str) -> Files {
    let mut all = read_occurrence_inline_attachments(text, None).unwrap();
    let files = all.remove(day).unwrap_or_default().into_iter();
    let mut files: Files = files
        .map(|file| {
            (
                file.filename.unwrap(),
                String::from_utf8(file.data).unwrap(),
            )
        })
        .collect();
    files.sort_unstable();
    files
}

#[test]
fn a_file_that_the_user_adds_to_one_occurrence_reaches_the_server() {
    let series = Series::with(json!({}));
    let base = series.text();
    let minutes = attach("minutes.txt", "one");

    let after = series.save(&base, &with_occurrence(&base, DAY, &minutes));

    assert_eq!(series.stored(Some(DAY)), files(&[("minutes.txt", "one")]));
    assert_eq!(series.stored(None), files(&[]));
    assert_eq!(shown(&after, DAY), files(&[("minutes.txt", "one")]));
    assert_eq!(shown(&series.text(), DAY), files(&[("minutes.txt", "one")]));
    assert_eq!(series.save(&after, &after), after);
}

#[test]
fn a_changed_occurrence_keeps_the_files_of_the_series_with_no_copy() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"a1": series.link("agenda.txt", "two")}}));
    let base = series.text();
    let lines = attach("agenda.txt", "two") + &attach("minutes.txt", "one");

    let after = series.save(&base, &with_occurrence(&base, DAY, &lines));

    let both = files(&[("agenda.txt", "two"), ("minutes.txt", "one")]);
    assert_eq!(series.stored(Some(DAY)), both);
    assert_eq!(series.stored(None), files(&[("agenda.txt", "two")]));
    assert_eq!(shown(&after, DAY), both);
    let event = series.fixture.event(&series.id);
    let own = &event.recurrence_overrides.unwrap()[DAY];
    assert_eq!(own.as_object().unwrap().len(), 1, "{own}");
    assert!(own.get("links").is_none(), "{own}");
}

#[test]
fn a_file_that_the_user_removes_from_one_occurrence_stays_in_the_series() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"a1": series.link("agenda.txt", "two")}}));
    let base = series.text();

    let after = series.save(&base, &with_occurrence(&base, DAY, ""));

    assert_eq!(series.stored(Some(DAY)), files(&[]));
    assert_eq!(series.stored(None), files(&[("agenda.txt", "two")]));
    assert_eq!(after.matches("BEGIN:VEVENT").count(), 2, "{after}");

    let title = edited(&after, 1, "", "PRIORITY:5\r\n");
    series.save(&after, &title);
    assert_eq!(series.stored(Some(DAY)), files(&[]));
}

#[test]
fn the_own_file_of_an_occurrence_can_go_again() {
    let series = Series::with(json!({}));
    let own = json!({DAY: {"links": {"b1": series.link("minutes.txt", "one")}, "title": "Long"}});
    series.patch(json!({"recurrenceOverrides": own}));
    let base = series.text();
    assert_eq!(shown(&base, DAY), files(&[("minutes.txt", "one")]));

    series.save(&base, &edited(&base, 1, "ATTACH", ""));

    assert_eq!(series.stored(Some(DAY)), files(&[]));
    let event = series.fixture.event(&series.id);
    assert_eq!(
        event.recurrence_overrides.unwrap()[DAY],
        json!({"title": "Long"})
    );
}

#[test]
fn the_first_and_the_last_file_of_the_series_keep_the_files_of_an_occurrence() {
    let series = Series::with(json!({}));
    let base = series.text();
    let base = series.save(
        &base,
        &with_occurrence(&base, DAY, &attach("minutes.txt", "one")),
    );

    let with_agenda = edited(&base, 0, "", &attach("agenda.txt", "two"));
    let after = series.save(&base, &with_agenda);
    let both = files(&[("agenda.txt", "two"), ("minutes.txt", "one")]);
    assert_eq!(series.stored(Some(DAY)), both);
    assert_eq!(shown(&after, DAY), both);
    assert_eq!(
        series.stored(Some(NEXT_DAY)),
        files(&[("agenda.txt", "two")])
    );

    series.save(&after, &edited(&after, 0, "ATTACH", ""));
    assert_eq!(series.stored(None), files(&[]));
    assert!(
        series
            .stored(Some(DAY))
            .contains(&("minutes.txt".to_owned(), "one".to_owned()))
    );
}

#[test]
fn a_file_of_another_client_stays_when_the_user_adds_one_to_the_same_occurrence() {
    let series = Series::with(json!({}));
    let base = series.text();
    let own = json!({DAY: {"links": {"a1": series.link("theirs.txt", "two")}}});
    series.patch(json!({"recurrenceOverrides": own}));

    let after = series.save(
        &base,
        &with_occurrence(&base, DAY, &attach("ours.txt", "one")),
    );

    let both = files(&[("ours.txt", "one"), ("theirs.txt", "two")]);
    assert_eq!(series.stored(Some(DAY)), both);
    let title = edited(&after, 1, "", "PRIORITY:5\r\n");
    series.save(&after, &title);
    assert_eq!(series.stored(Some(DAY)), both);
}

#[test]
fn two_occurrences_with_different_files_of_one_name_get_two_local_names() {
    let series = Series::with(json!({}));
    let own = json!({
        DAY: {"links": {"a1": series.link("minutes.txt", "one")}},
        NEXT_DAY: {"links": {"a1": series.link("minutes.txt", "two")}},
    });
    series.patch(json!({"recurrenceOverrides": own}));

    let base = series.text();

    // EDS writes both to one folder, with the UID and the name as the file name.
    let (first, second) = (shown(&base, DAY), shown(&base, NEXT_DAY));
    assert_eq!((&*first[0].1, &*second[0].1), ("one", "two"));
    assert_ne!(first[0].0, second[0].0);
    series.save(&base, &edited(&base, 1, "", "PRIORITY:5\r\n"));
    assert_eq!(
        series.stored(Some(NEXT_DAY)),
        files(&[("minutes.txt", "two")])
    );
}

#[test]
fn a_new_series_keeps_the_file_of_a_changed_occurrence() {
    let mut series = Series::with(json!({}));
    let text = series
        .text()
        .replace(&format!("UID:{}", series.id.as_str()), "UID:new");
    for (agenda, all) in [
        (String::new(), files(&[("minutes.txt", "one")])),
        (
            attach("agenda.txt", "two"),
            files(&[("agenda.txt", "two"), ("minutes.txt", "one")]),
        ),
    ] {
        let new = edited(&text, 0, "X-JMAP", &agenda);
        let new = new.replace("UID:new", &format!("UID:new{}", agenda.len()));
        let new = with_occurrence(&new, DAY, &(agenda + &attach("minutes.txt", "one")));

        let sync = series.fixture.sync();
        let created = sync.save_component(&new, None).unwrap();

        series.id = Id::from(created.uid.as_str());
        assert_eq!(series.stored(Some(DAY)), all);
        assert_eq!(shown(&created.icalendar, DAY), all);
    }
}

#[test]
fn a_refresh_shows_the_new_file_of_an_occurrence() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"a1": series.link("agenda.txt", "two")}}));
    let own = json!({DAY: {"links/b1": series.link("minutes.txt", "one")}});
    series.patch(json!({"recurrenceOverrides": own}));

    let text = series.text();

    let both = files(&[("agenda.txt", "two"), ("minutes.txt", "one")]);
    assert_eq!(shown(&text, DAY), both);
    assert_eq!(read_inline_attachments(&text).unwrap().len(), 1);
}

#[test]
fn the_user_takes_back_a_file_of_an_occurrence_after_a_lost_answer() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"a1": series.link("agenda.txt", "two")}}));
    let base = series.text();
    let agenda = attach("agenda.txt", "two");
    let added = with_occurrence(
        &base,
        DAY,
        &(agenda.clone() + &attach("minutes.txt", "one")),
    );
    series.save(&base, &added);

    let after = |sent: &[String]| {
        let sync = series.fixture.sync();
        sync.version_after(series.id.as_str(), &base, sent)
    };
    let known = after(std::slice::from_ref(&added)).unwrap();
    assert_eq!(shown(&known, DAY).len(), 2);
    series.save(&known, &with_occurrence(&base, DAY, &agenda));

    assert_eq!(series.stored(Some(DAY)), files(&[("agenda.txt", "two")]));
    // This update did not arrive.
    let known = after(&[added]).unwrap_or(base.clone());
    assert_eq!(shown(&known, DAY), files(&[]));
}

#[test]
fn a_file_of_an_occurrence_that_the_user_removed_and_added_again_after_a_lost_answer_stays() {
    let series = Series::with(json!({}));
    let own = json!({DAY: {"links": {"b1": series.link("minutes.txt", "one")}, "title": "Long"}});
    series.patch(json!({"recurrenceOverrides": own}));
    let base = series.text();
    // The update also changes the title of the series.
    let removed = edited(&base, 1, "ATTACH", "").replace("SUMMARY:Weekly", "SUMMARY:Daily");
    series.save(&base, &removed);
    assert_eq!(series.stored(Some(DAY)), files(&[]));

    let sync = series.fixture.sync();
    let known = sync
        .version_after(series.id.as_str(), &base, std::slice::from_ref(&removed))
        .unwrap();
    assert_eq!(shown(&known, DAY), files(&[]));
    series.save(
        &known,
        &edited(&removed, 1, "", &attach("minutes.txt", "one")),
    );

    assert_eq!(series.stored(Some(DAY)), files(&[("minutes.txt", "one")]));
}

#[test]
fn a_message_without_the_file_of_the_series_keeps_it_in_the_occurrence() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"a1": series.link("agenda.txt", "two")}}));
    let base = series.text();
    let text = with_occurrence(&base, DAY, &attach("minutes.txt", "one"));
    let known = Base {
        icalendar: &base,
        on_conflict: OnConflict::KeepServer,
    };

    let sync = series.fixture.sync();
    let itip = Itip::Received { reply: false };
    sync.save_component_since(Some(known), &text, Some(series.id.as_str()), itip)
        .unwrap();

    let both = files(&[("agenda.txt", "two"), ("minutes.txt", "one")]);
    assert_eq!(series.stored(Some(DAY)), both);
}

#[test]
fn a_new_file_of_the_series_does_not_take_the_key_of_a_file_of_an_occurrence() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"z": series.link("agenda.txt", "two")}}));
    let own = json!({DAY: {"links/a1": series.link("minutes.txt", "one")}});
    series.patch(json!({"recurrenceOverrides": own}));
    let base = series.text();

    series.save(&base, &edited(&base, 0, "", &attach("plan.txt", "three")));

    let all = [
        ("agenda.txt", "two"),
        ("minutes.txt", "one"),
        ("plan.txt", "three"),
    ];
    assert_eq!(series.stored(Some(DAY)), files(&all));
}

#[test]
fn an_occurrence_with_only_its_own_files_does_not_get_those_of_the_series() {
    let series = Series::with(json!({}));
    series.patch(json!({"links": {"z": series.link("agenda.txt", "two")}}));
    let own = json!({DAY: {"links": {"b1": series.link("minutes.txt", "one")}}});
    series.patch(json!({"recurrenceOverrides": own}));
    let base = series.text();

    series.save(&base, &edited(&base, 1, "", &attach("plan.txt", "three")));

    let own = files(&[("minutes.txt", "one"), ("plan.txt", "three")]);
    assert_eq!(series.stored(Some(DAY)), own);
    let event = series.fixture.event(&series.id);
    let own = &event.recurrence_overrides.unwrap()[DAY];
    assert!(own.get("links").is_some(), "{own}");
}

#[test]
fn a_save_of_a_title_downloads_no_file_of_an_occurrence() {
    let series = Series::with(json!({}));
    let own = json!({DAY: {"links": {"b1": series.link("minutes.txt", "one")}}});
    series.patch(json!({"recurrenceOverrides": own}));
    let fault = BlobFault::default();
    let client = blob_client(series.fixture.server.origin(), &fault);
    let sync = series.fixture.sync_with(client);
    let base = sync.load_component(series.id.as_str()).unwrap().icalendar;
    assert_eq!(fault.downloads(), 1);

    let known = Base {
        icalendar: &base,
        on_conflict: OnConflict::KeepServer,
    };
    let text = base.replacen("SUMMARY:Weekly", "SUMMARY:Daily", 1);
    let saved = sync.save_component_since(Some(known), &text, Some(series.id.as_str()), Itip::Send);

    assert_eq!(shown(&saved.unwrap().icalendar, DAY).len(), 1);
    assert_eq!(fault.downloads(), 1);
}

#[test]
fn a_lost_change_of_the_title_keeps_the_files_of_an_occurrence_in_the_base() {
    let series = Series::with(json!({}));
    let own = json!({DAY: {"links": {"b1": series.link("minutes.txt", "one")}}});
    series.patch(json!({"recurrenceOverrides": own}));
    let base = series.text();
    let sent = base.replace("SUMMARY:Weekly", "SUMMARY:Daily");
    series.save(&base, &sent);

    let sync = series.fixture.sync();
    let known = sync.version_after(series.id.as_str(), &base, std::slice::from_ref(&sent));
    let known = known.unwrap();

    assert_eq!(shown(&known, DAY), files(&[("minutes.txt", "one")]));
    series.save(&known, &edited(&sent, 1, "ATTACH", ""));
    assert_eq!(series.stored(Some(DAY)), files(&[]));
}

#[test]
fn a_file_that_comes_to_the_series_and_an_occurrence_at_one_time_belongs_to_the_series() {
    let series = Series::with(json!({}));
    let base = series.text();
    let agenda = attach("agenda.txt", "two");
    let text = edited(&base, 0, "", &agenda);
    let text = with_occurrence(&text, DAY, &(agenda + &attach("minutes.txt", "one")));

    series.save(&base, &text);

    let both = files(&[("agenda.txt", "two"), ("minutes.txt", "one")]);
    assert_eq!(series.stored(Some(DAY)), both);
    let event = series.fixture.event(&series.id);
    let own = &event.recurrence_overrides.unwrap()[DAY];
    assert_eq!(own.as_object().unwrap().len(), 1, "{own}");
}
