// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Evolution's event editor has a "Web Page" field (the `URL` line) and a "GEO
//! Location" field (the `GEO` line). An edit of either one on an existing event
//! reaches the server. All data that the lines cannot show stays.

mod common;

use common::Fixture;
use serde_json::{Value, json};

fn unfolded(icalendar: &str) -> String {
    icalendar.replace("\r\n ", "")
}

/// An event with the given `locations` and `links`, and its component.
fn seeded(fixture: &Fixture, locations: Value, links: Value) -> (jmap_proto::Id, String) {
    let id = fixture.seed(&fixture.ours, "Standup", "2026-01-15T09:00:00");
    fixture.patch(&id, json!({"locations": locations, "links": links}));
    let icalendar = fixture
        .sync()
        .load_component(id.as_str())
        .unwrap()
        .icalendar;
    (id, unfolded(&icalendar))
}

fn save(fixture: &Fixture, id: &jmap_proto::Id, icalendar: &str, edited: &str) {
    assert_ne!(
        edited, icalendar,
        "the line to edit was not found: {icalendar}"
    );
    fixture
        .sync()
        .save_component(edited, Some(id.as_str()))
        .unwrap();
}

/// Adds a line after the `SUMMARY` of the event.
fn with_line(icalendar: &str, line: &str) -> String {
    icalendar.replace(
        "SUMMARY:Standup\r\n",
        &format!("SUMMARY:Standup\r\n{line}\r\n"),
    )
}

fn room(coordinates: &str) -> Value {
    json!({
        "@type": "Location",
        "name": "Room 42",
        "coordinates": coordinates,
        "description": "Second floor",
    })
}

fn web_page(href: &str) -> Value {
    json!({
        "@type": "Link",
        "href": href,
        "rel": "describedby",
        "title": "Project page",
    })
}

fn agenda() -> Value {
    json!({
        "@type": "Link",
        "href": "https://files.example.com/standup.pdf",
        "contentType": "application/pdf",
        "title": "Agenda",
    })
}

#[test]
fn moving_the_pin_of_a_place_patches_its_coordinates() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, json!({"srv1": room("geo:52,13")}), Value::Null);

    let edited = icalendar.replace("GEO;X-JMAP-KEY=srv1:52;13\r\n", "GEO:48.1;11.5\r\n");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).locations.unwrap()["srv1"],
        room("geo:48.1,11.5"),
        "only the coordinates change"
    );
}

#[test]
fn a_pin_added_to_a_named_place_reaches_the_server() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        json!({"srv1": {"@type": "Location", "name": "Room 42"}}),
        Value::Null,
    );

    let edited = with_line(&icalendar, "GEO:48.1;11.5");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).locations,
        Some(
            [(
                "srv1".to_owned(),
                json!({"@type": "Location", "name": "Room 42", "coordinates": "geo:48.1,11.5"})
            )]
            .into()
        )
    );
}

#[test]
fn a_removed_pin_removes_only_the_coordinates() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, json!({"srv1": room("geo:52,13")}), Value::Null);

    let edited = icalendar.replace("GEO;X-JMAP-KEY=srv1:52;13\r\n", "");
    save(&fixture, &id, &icalendar, &edited);

    let mut expected = room("geo:52,13");
    expected.as_object_mut().unwrap().remove("coordinates");
    assert_eq!(fixture.event(&id).locations.unwrap()["srv1"], expected);
}

#[test]
fn a_pin_on_an_event_with_no_place_creates_one() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, Value::Null, Value::Null);

    let edited = with_line(&icalendar, "GEO:48.1;11.5");
    save(&fixture, &id, &icalendar, &edited);

    let places = fixture.event(&id).locations.expect("a place");
    assert_eq!(places.len(), 1, "{places:?}");
    assert_eq!(
        places.values().next().unwrap()["coordinates"],
        json!("geo:48.1,11.5")
    );
}

#[test]
fn removing_the_pin_of_a_place_with_no_name_removes_the_place() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        json!({"srv1": {"@type": "Location", "coordinates": "geo:52,13"}}),
        Value::Null,
    );
    fixture.patch(&id, json!({"mainLocationId": "srv1"}));

    let edited = icalendar.replace("GEO;X-JMAP-KEY=srv1:52;13\r\n", "");
    save(&fixture, &id, &icalendar, &edited);

    let stored = fixture.event(&id);
    assert_eq!(stored.locations, None);
    assert_eq!(stored.main_location_id, None, "the pointer names no place");
}

#[test]
fn a_rename_keeps_an_altitude_the_geo_line_cannot_show() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        json!({"srv1": room("geo:52,13,100")}),
        Value::Null,
    );

    let edited = icalendar.replace(":Room 42\r\n", ":Room 43\r\n");
    save(&fixture, &id, &icalendar, &edited);

    let mut expected = room("geo:52,13,100");
    expected["name"] = json!("Room 43");
    assert_eq!(fixture.event(&id).locations.unwrap()["srv1"], expected);
}

#[test]
fn a_web_page_edited_without_its_key_patches_the_servers_entry() {
    // Evolution's editor writes a new `URL` line and can drop the key on it.
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        Value::Null,
        json!({"l1": web_page("https://example.com/old")}),
    );

    let edited = icalendar.replace(
        "URL;X-JMAP-KEY=l1:https://example.com/old\r\n",
        "URL:https://example.com/new\r\n",
    );
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).links,
        Some([("l1".to_owned(), web_page("https://example.com/new"))].into()),
        "the title stays and no second entry appears"
    );
}

#[test]
fn a_web_page_added_to_an_event_reaches_the_server() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, Value::Null, Value::Null);

    let edited = with_line(&icalendar, "URL:https://example.com/page");
    save(&fixture, &id, &icalendar, &edited);

    let links = fixture.event(&id).links.expect("a link");
    assert_eq!(links.len(), 1, "{links:?}");
    let link = links.values().next().unwrap();
    assert_eq!(link["href"], json!("https://example.com/page"));
    assert_eq!(link["rel"], json!("describedby"));
}

#[test]
fn a_web_page_added_next_to_an_attachment_keeps_the_attachment() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, Value::Null, json!({"l1": agenda()}));

    let edited = with_line(&icalendar, "URL:https://example.com/page");
    save(&fixture, &id, &icalendar, &edited);

    let links = fixture.event(&id).links.expect("links");
    assert_eq!(links.len(), 2, "{links:?}");
    assert_eq!(links["l1"], agenda());
    let (_, page) = links.iter().find(|(key, _)| *key != "l1").unwrap();
    assert_eq!(page["href"], json!("https://example.com/page"));
    assert_eq!(page["rel"], json!("describedby"));
}

#[test]
fn a_removed_web_page_removes_only_its_entry() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        Value::Null,
        json!({"l1": web_page("https://example.com/old"), "l2": agenda()}),
    );

    let edited = icalendar.replace("URL;X-JMAP-KEY=l1:https://example.com/old\r\n", "");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).links,
        Some([("l2".to_owned(), agenda())].into())
    );
}

#[test]
fn removing_the_only_web_page_removes_the_links() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        Value::Null,
        json!({"l1": web_page("https://example.com/old")}),
    );

    let edited = icalendar.replace("URL;X-JMAP-KEY=l1:https://example.com/old\r\n", "");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(fixture.event(&id).links, None);
}

#[test]
fn a_second_web_page_shown_as_an_attachment_stays_on_an_unrelated_edit() {
    // RFC 5545 allows one `URL`, so the second `describedby` link goes out as an
    // `ATTACH` and reads back without its `rel`.
    let fixture = Fixture::start();
    let links = json!({
        "l1": web_page("https://example.com/one"),
        "l2": web_page("https://example.com/two"),
    });
    let (id, icalendar) = seeded(&fixture, Value::Null, links.clone());

    let edited = icalendar.replace("SUMMARY:Standup\r\n", "SUMMARY:Standup moved\r\n");
    save(&fixture, &id, &icalendar, &edited);

    let stored = fixture.event(&id);
    assert_eq!(stored.title.as_deref(), Some("Standup moved"));
    assert_eq!(
        serde_json::to_value(stored.links).unwrap(),
        links,
        "no link changes"
    );
}

/// A file that Evolution attaches inline: "agenda notes\n".
const FILE: &str = "ATTACH;VALUE=BINARY;ENCODING=BASE64;FILENAME=agenda.txt:YWdlbmRhIG5vdGVzCg==";

fn patch_needs_parents(fixture: &Fixture) {
    fixture
        .server
        .state()
        .lock()
        .unwrap()
        .calendar_event_patch_needs_parents = true;
}

#[test]
fn a_web_page_and_a_file_added_in_one_save_both_reach_the_server() {
    // Both write the whole `links` property when the server holds none.
    let fixture = Fixture::start();
    patch_needs_parents(&fixture);
    let (id, icalendar) = seeded(&fixture, Value::Null, Value::Null);

    let edited = with_line(&with_line(&icalendar, "URL:https://example.com/page"), FILE);
    save(&fixture, &id, &icalendar, &edited);

    let links = fixture.event(&id).links.expect("links");
    let mut rels: Vec<_> = links.values().map(|link| link["rel"].clone()).collect();
    rels.sort_by_key(Value::to_string);
    assert_eq!(
        rels,
        [json!("describedby"), json!("enclosure")],
        "{links:?}"
    );
}

#[test]
fn a_web_page_replaced_by_a_file_in_one_save_leaves_only_the_file() {
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        Value::Null,
        json!({"l1": web_page("https://example.com/old")}),
    );

    let edited = with_line(
        &icalendar.replace("URL;X-JMAP-KEY=l1:https://example.com/old\r\n", ""),
        FILE,
    );
    save(&fixture, &id, &icalendar, &edited);

    let links = fixture.event(&id).links.expect("links");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links.values().next().unwrap()["rel"], json!("enclosure"));
}

#[test]
fn a_web_page_and_a_file_that_want_the_same_key_both_reach_the_server() {
    // The new `URL` line keeps a key that the file side would also choose.
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(&fixture, Value::Null, json!({"l1": agenda()}));

    let edited = with_line(
        &with_line(&icalendar, "URL;X-JMAP-KEY=a1:https://example.com/page"),
        FILE,
    );
    save(&fixture, &id, &icalendar, &edited);

    let links = fixture.event(&id).links.expect("links");
    assert_eq!(links.len(), 3, "{links:?}");
    assert_eq!(links["l1"], agenda());
}

#[test]
fn a_pin_that_evolution_writes_again_in_its_own_format_is_not_a_move() {
    // libical prints a `GEO` with six decimals.
    let fixture = Fixture::start();
    let pin = "geo:52.1234567,13,100";
    let (id, icalendar) = seeded(&fixture, json!({"srv1": room(pin)}), Value::Null);

    let edited = icalendar
        .replace(
            "GEO;X-JMAP-KEY=srv1:52.1234567;13\r\n",
            "GEO:52.123457;13.000000\r\n",
        )
        .replace(":Room 42\r\n", ":Room 43\r\n");
    save(&fixture, &id, &icalendar, &edited);

    let mut expected = room(pin);
    expected["name"] = json!("Room 43");
    assert_eq!(fixture.event(&id).locations.unwrap()["srv1"], expected);
}

#[test]
fn a_web_page_edit_patches_the_web_page_and_not_a_link_before_it() {
    // The server entry is the link with the shown address, not the first link.
    let fixture = Fixture::start();
    let (id, icalendar) = seeded(
        &fixture,
        Value::Null,
        json!({"a": agenda(), "l1": web_page("https://example.com/old")}),
    );

    let edited = icalendar.replace(
        "URL;X-JMAP-KEY=l1:https://example.com/old\r\n",
        "URL;X-JMAP-KEY=l1:https://example.com/new\r\n",
    );
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).links,
        Some(
            [
                ("a".to_owned(), agenda()),
                ("l1".to_owned(), web_page("https://example.com/new")),
            ]
            .into()
        )
    );
}

#[test]
fn a_new_web_page_under_the_key_of_a_hidden_link_gets_a_free_key() {
    // A `file:` link is not shown, and the reader names the new `URL` line `k1`.
    let fixture = Fixture::start();
    let hidden = json!({"@type": "Link", "href": "file:///tmp/agenda.pdf"});
    let (id, icalendar) = seeded(&fixture, Value::Null, json!({"k1": hidden.clone()}));
    assert!(!icalendar.contains("file:"), "{icalendar}");

    let edited = with_line(&icalendar, "URL:https://example.com/page");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).links,
        Some(
            [
                ("k1".to_owned(), hidden),
                (
                    "url1".to_owned(),
                    json!({"@type": "Link", "href": "https://example.com/page", "rel": "describedby"})
                ),
            ]
            .into()
        )
    );
}

#[test]
fn a_web_page_edit_over_a_file_with_the_same_address_changes_nothing() {
    let fixture = Fixture::start();
    let stored = json!({
        "@type": "Link",
        "href": "https://example.com/old",
        "rel": "describedby",
        "blobId": "B1",
    });
    let (id, icalendar) = seeded(&fixture, Value::Null, json!({"l1": stored.clone()}));

    let edited = icalendar.replace("https://example.com/old", "https://example.com/new");
    save(&fixture, &id, &icalendar, &edited);

    assert_eq!(
        fixture.event(&id).links,
        Some([("l1".to_owned(), stored)].into())
    );
}
