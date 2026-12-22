// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save goes through on a server that refuses vendor properties.
//!
//! Stalwart 1.2.1 answers `invalidProperties` to a `ContactCard/set` create or
//! update that holds a `muelli.github.io:` property (RFC 9553 §3.3). It names
//! one such property per refusal. Evolution's contact list editor writes
//! `X-EVOLUTION-LIST-SHOW-ADDRESSES` on each save, so each list save failed there.
//! The save now sends the set again without the properties that the server names.

mod common;

use std::sync::{Arc, Mutex};

use common::Fixture;
use jmap_book_sync::{Base, OnConflict};
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use jmap_vcard::{VENDOR_BARE_MEMBERS, VENDOR_LIST_SHOW_ADDRESSES};
use serde_json::{Map, Value, json};

/// Whether `path` names a vendor property (RFC 9553 §3.3: a name with a colon).
fn is_vendor(path: &str) -> bool {
    path.split('/')
        .next()
        .is_some_and(|name| name.contains(':'))
}

/// A transport that refuses each `ContactCard/set` create or update with a
/// vendor property, as Stalwart 1.2.1 does: `invalidProperties` that names the
/// first such property only. The other entries go to the mock.
struct VendorRefusingTransport {
    inner: UreqTransport,
    refused: Arc<Mutex<Vec<String>>>,
}

impl VendorRefusingTransport {
    /// Removes each entry of `entries` with a vendor property, and gives the
    /// refusal for each removed entry.
    fn refuse(&self, entries: Option<&mut Value>) -> Map<String, Value> {
        let mut refusals = Map::new();
        let Some(Value::Object(entries)) = entries else {
            return refusals;
        };
        let refused: Vec<(String, String)> = entries
            .iter()
            .filter_map(|(key, object)| {
                let object = object.as_object()?;
                let name = object.keys().find(|name| is_vendor(name))?;
                Some((key.clone(), name.clone()))
            })
            .collect();
        for (key, name) in refused {
            entries.remove(&key);
            self.refused.lock().unwrap().push(name.clone());
            refusals.insert(
                key,
                json!({
                    "type": "invalidProperties",
                    "description": "Invalid property.",
                    "properties": [name],
                }),
            );
        }
        refusals
    }
}

impl Transport for VendorRefusingTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let parsed = request
            .body
            .filter(|_| matches!(request.method, HttpMethod::Post))
            .and_then(|body| serde_json::from_slice::<Value>(body).ok());
        let Some(mut body) = parsed else {
            return self.inner.execute(request);
        };
        let mut refusals = Vec::new();
        for call in body["methodCalls"].as_array_mut().into_iter().flatten() {
            if call[0] != "ContactCard/set" {
                continue;
            }
            let tag = call[2].clone();
            let not_created = self.refuse(call[1].get_mut("create"));
            let not_updated = self.refuse(call[1].get_mut("update"));
            refusals.push((tag, not_created, not_updated));
        }
        let sent = serde_json::to_vec(&body).unwrap();
        let mut response = self.inner.execute(HttpRequest {
            body: Some(&sent),
            ..request
        })?;
        if refusals.is_empty() {
            return Ok(response);
        }
        let mut answer: Value = serde_json::from_slice(&response.body).unwrap();
        for reply in answer["methodResponses"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            let Some((_, not_created, not_updated)) =
                refusals.iter().find(|(tag, _, _)| *tag == reply[2])
            else {
                continue;
            };
            for (field, refused) in [("notCreated", not_created), ("notUpdated", not_updated)] {
                if !refused.is_empty() {
                    let args = reply[1].as_object_mut().unwrap();
                    let entry = args
                        .entry(field)
                        .or_insert_with(|| Value::Object(Map::new()));
                    if entry.is_null() {
                        *entry = Value::Object(Map::new());
                    }
                    entry.as_object_mut().unwrap().extend(refused.clone());
                }
            }
        }
        response.body = serde_json::to_vec(&answer).unwrap();
        Ok(response)
    }
}

/// A client whose `ContactCard/set` calls go through [`VendorRefusingTransport`].
/// The list gets each property name the transport refused.
fn refusing_client(fixture: &Fixture) -> (Client, Arc<Mutex<Vec<String>>>) {
    let refused = Arc::new(Mutex::new(Vec::new()));
    let transport = VendorRefusingTransport {
        inner: UreqTransport::default(),
        refused: refused.clone(),
    };
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    (client, refused)
}

const LIST_WITH_AN_OUTSIDE_READER: &str = concat!(
    "BEGIN:VCARD\r\nVERSION:3.0\r\n",
    "FN:Newsletter\r\n",
    "X-EVOLUTION-LIST:TRUE\r\n",
    "X-EVOLUTION-LIST-SHOW-ADDRESSES:TRUE\r\n",
    "EMAIL;X-EVOLUTION-DEST-NAME=\"Outside Reader\";X-EVOLUTION-DEST-EMAIL=\
     outsider@example.com:Outside Reader <outsider@example.com>\r\n",
    "END:VCARD\r\n"
);

#[test]
fn a_new_list_is_created_on_a_server_that_refuses_vendor_properties() {
    let fixture = Fixture::start();
    let (client, refused) = refusing_client(&fixture);

    let created = fixture
        .sync_with(client)
        .save_contact(LIST_WITH_AN_OUTSIDE_READER, None)
        .expect("the list is created without the vendor properties");

    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(stored.kind.as_deref(), Some("group"), "{stored:?}");
    assert_eq!(
        stored.name.as_ref().and_then(|name| name.full.as_deref()),
        Some("Newsletter")
    );
    assert!(
        !stored.extra.keys().any(|name| is_vendor(name)),
        "{stored:?}"
    );
    assert_eq!(
        *refused.lock().unwrap(),
        [VENDOR_BARE_MEMBERS, VENDOR_LIST_SHOW_ADDRESSES],
        "one refusal per vendor property, as Stalwart answers"
    );
}

#[test]
fn a_list_edit_is_saved_on_a_server_that_refuses_vendor_properties() {
    let fixture = Fixture::start();
    let created = fixture
        .sync()
        .save_contact(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Friends\r\nX-EVOLUTION-LIST:TRUE\r\nEND:VCARD\r\n",
            None,
        )
        .unwrap();
    let (client, refused) = refusing_client(&fixture);

    fixture
        .sync_with(client)
        .save_contact(LIST_WITH_AN_OUTSIDE_READER, Some(created.uid.as_str()))
        .expect("the edit is saved without the vendor properties");

    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert_eq!(
        stored.name.as_ref().and_then(|name| name.full.as_deref()),
        Some("Newsletter"),
        "the rename reaches the server: {stored:?}"
    );
    assert!(
        !stored.extra.keys().any(|name| is_vendor(name)),
        "{stored:?}"
    );
    assert!(
        refused
            .lock()
            .unwrap()
            .contains(&VENDOR_BARE_MEMBERS.to_owned()),
        "{refused:?}"
    );
}

#[test]
fn an_edit_of_only_vendor_properties_ends_without_an_error() {
    let fixture = Fixture::start();
    let created = fixture
        .sync()
        .save_contact(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Newsletter\r\nX-EVOLUTION-LIST:TRUE\r\nEND:VCARD\r\n",
            None,
        )
        .unwrap();
    let (client, refused) = refusing_client(&fixture);

    let saved = fixture
        .sync_with(client)
        .save_contact(LIST_WITH_AN_OUTSIDE_READER, Some(created.uid.as_str()))
        .expect("a save that the server cannot hold ends with the server's copy");

    assert_eq!(
        saved.vcard,
        fixture.sync().load_contact(&created.uid).unwrap().vcard
    );
    assert!(!refused.lock().unwrap().is_empty());
}

#[test]
fn a_server_that_keeps_vendor_properties_gets_them() {
    let fixture = Fixture::start();

    let created = fixture
        .sync()
        .save_contact(LIST_WITH_AN_OUTSIDE_READER, None)
        .unwrap();

    let stored = fixture.card(&Id::from(created.uid.as_str()));
    assert!(stored.extra.contains_key(VENDOR_BARE_MEMBERS), "{stored:?}");
}

const OLD_BARE_MEMBERS: &str = "evolution-jmap.org:bareMembers";

/// Puts a list with one outside reader under the old vendor name on the server.
fn list_with_the_old_name(fixture: &Fixture) -> (String, String) {
    let created = fixture
        .sync()
        .save_contact(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Friends\r\nX-EVOLUTION-LIST:TRUE\r\nEND:VCARD\r\n",
            None,
        )
        .unwrap();
    let id = Id::from(created.uid.as_str());
    let old = json!([{"name": "Old Reader", "email": "old@example.com"}]);
    fixture.patch(&id, json!({OLD_BARE_MEMBERS: old}));
    let shown = fixture.sync().load_contact(&created.uid).unwrap().vcard;
    // Unfold the lines, so that a test can replace the address.
    let shown = shown.replace("\r\n ", "");
    assert_eq!(shown.matches("old@example.com").count(), 2, "{shown}");
    (created.uid, shown)
}

#[test]
fn a_changed_value_moves_from_the_old_name_to_the_new_one() {
    for with_base in [false, true] {
        let fixture = Fixture::start();
        let (uid, shown) = list_with_the_old_name(&fixture);
        let edited = shown.replace("old@example.com", "new@example.com");
        let base = with_base.then_some(Base {
            vcard: &shown,
            on_conflict: OnConflict::Fail,
        });

        fixture
            .sync()
            .save_contact_since(base, &edited, Some(&uid))
            .unwrap();

        let stored = fixture.card(&Id::from(uid.as_str()));
        assert!(!stored.extra.contains_key(OLD_BARE_MEMBERS), "{stored:?}");
        let members = stored.extra[VENDOR_BARE_MEMBERS].to_string();
        assert!(members.contains("new@example.com"), "{members}");
        assert!(!members.contains("old@example.com"), "{members}");
    }
}

#[test]
fn an_unrelated_edit_does_not_touch_the_old_name() {
    let fixture = Fixture::start();
    let (uid, shown) = list_with_the_old_name(&fixture);
    let (client, refused) = refusing_client(&fixture);

    fixture
        .sync_with(client)
        .save_contact(&shown.replace("Friends", "Good Friends"), Some(&uid))
        .unwrap();

    let stored = fixture.card(&Id::from(uid.as_str()));
    assert!(stored.extra.contains_key(OLD_BARE_MEMBERS), "{stored:?}");
    assert!(refused.lock().unwrap().is_empty(), "{refused:?}");
}

/// A server that refuses only the new name must not lose the old value.
#[test]
fn a_refused_new_name_keeps_the_old_value() {
    let fixture = Fixture::start();
    let (uid, shown) = list_with_the_old_name(&fixture);
    let (client, refused) = refusing_client(&fixture);

    fixture
        .sync_with(client)
        .save_contact(
            &shown.replace("old@example.com", "new@example.com"),
            Some(&uid),
        )
        .unwrap();

    let stored = fixture.card(&Id::from(uid.as_str()));
    assert!(stored.extra.contains_key(OLD_BARE_MEMBERS), "{stored:?}");
    assert!(!refused.lock().unwrap().is_empty());
}
