// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save with a base copy compares the tags of a contact one at a time.

mod common;

use common::Fixture;
use jmap_book_sync::{Base, OnConflict};
use serde_json::json;

/// Saves a contact with the tag `work` after a different client patched it
/// with `remote`, and returns the tags on the server.
fn tags_after(remote: serde_json::Value, line: &str, on_conflict: OnConflict) -> Vec<String> {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Example", "vera@example.com");
    fixture.patch(&id, json!({"keywords": {"work": true}}));
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    let edited = loaded.replace("CATEGORIES:work\r\n", line);
    assert_ne!(edited, loaded);
    fixture.patch(&id, remote);

    fixture
        .sync()
        .save_contact_since(
            Some(Base {
                vcard: &loaded,
                on_conflict,
            }),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();
    let tags = fixture.card(&id).keywords.unwrap_or_default();
    tags.into_keys().collect()
}

#[test]
fn a_tag_that_a_different_client_added_stays_when_the_user_changes_the_tags() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        for (line, expected) in [
            ("CATEGORIES:work,home\r\n", vec!["a/b", "home", "work"]),
            ("CATEGORIES:home\r\n", vec!["a/b", "home"]),
            ("", vec!["a/b"]),
        ] {
            let tags = tags_after(json!({"keywords/a~1b": true}), line, on_conflict);
            assert_eq!(tags, expected, "{on_conflict:?}");
        }
    }
}

#[test]
fn a_tag_that_a_different_client_removed_stays_removed_when_the_user_adds_one() {
    for on_conflict in [OnConflict::KeepLocal, OnConflict::Fail] {
        let tags = tags_after(
            json!({"keywords": null}),
            "CATEGORIES:work,home\r\n",
            on_conflict,
        );
        assert_eq!(tags, ["home"], "{on_conflict:?}");
    }
}
