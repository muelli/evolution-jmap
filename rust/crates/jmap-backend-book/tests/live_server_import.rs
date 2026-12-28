// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The import of a file with a contact list and its contacts, against a real server.
//!
//! A server can refuse the vendor property that keeps the address of a list member
//! with no contact. The list then gets its contacts only when they are there.
//!
//! Use the same environment as `live_server_shared.rs`.

mod common;

use std::env;
use std::time::{SystemTime, UNIX_EPOCH};

use common::live::LiveBookBackend;
use jmap_backend_book::backend::JmapBookBackend;
use jmap_book_sync::BookSync;
use jmap_client::{Client, Credentials};
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::contacts::AddressBook;
use jmap_proto::session::CAPABILITY_CONTACTS;

fn connect() -> Option<Client> {
    let user = env::var("JMAP_LIVE_SERVER_WRITE_USER").ok()?;
    let password = env::var("JMAP_LIVE_SERVER_WRITE_PASSWORD").expect("the password of the user");
    let origin = env::var("JMAP_LIVE_SERVER_URL").expect("the URL of the server");
    let rebase = env::var("JMAP_LIVE_SERVER_REBASE_URLS").is_ok_and(|value| value != "0");
    let client = Client::builder()
        .rebase_urls_to_origin(rebase)
        .connect(&origin, Credentials::basic(user, password));
    Some(client.expect("the session of the user"))
}

#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn an_imported_list_keeps_its_contacts_on_the_real_server() {
    let (Some(client), Some(owner)) = (connect(), connect()) else {
        eprintln!("JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the write-path test");
        return;
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let account_id = client.primary_account(CAPABILITY_CONTACTS).unwrap();
    let book = AddressBook::new(format!("agent-import-{}", now.as_nanos()));
    let book = owner.address_book_create(&account_id, &book).unwrap();
    let book_id = book.id.expect("the server named the address book");
    // The mock gives the backend its source only. Each request goes to the real server.
    let mock = MockServer::builder().start();
    let backend = LiveBookBackend::new(&mock, &book_id);
    let sync = BookSync::new(client, account_id.clone(), book_id.clone());
    // SAFETY: a live instance of `JmapBookBackend`.
    unsafe { (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync) };
    let head = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:pas-id";
    let member = "EMAIL;X-EVOLUTION-DEST-CONTACT-UID=pas-id";
    let file = [
        format!(
            "{head}-list\r\nFN:Friends\r\nX-EVOLUTION-LIST:TRUE\r\n\
             {member}-1;X-EVOLUTION-DEST-EMAIL-NUM=0:Person One <one@example.com>\r\n\
             {member}-2;X-EVOLUTION-DEST-EMAIL=two@example.com:two@example.com\r\nEND:VCARD\r\n"
        ),
        format!("{head}-1\r\nFN:Person One\r\nEMAIL:one@example.com\r\nEND:VCARD\r\n"),
        format!("{head}-2\r\nFN:Person Two\r\nEMAIL:two@example.com\r\nEND:VCARD\r\n"),
    ];

    let imported: Vec<_> = file
        .iter()
        .map(|entry| backend.create_contact(entry))
        .collect();
    backend.refresh();
    // A list from another account. Person One has the id of its member here.
    let foreign = backend.create_contact(&format!(
        "{head}-other\r\nFN:Colleagues\r\nX-EVOLUTION-LIST:TRUE\r\n\
         EMAIL;X-EVOLUTION-DEST-CONTACT-UID={}:Dora Dean <dora@example.com>\r\nEND:VCARD\r\n",
        imported[1].as_ref().map_or("", |entry| entry.0.as_str())
    ));
    // A contact from another account with the id of Person One.
    let dora = backend.create_contact(&format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{}\r\nFN:Dora Dean\r\n\
         EMAIL:dora@example.com\r\nEND:VCARD\r\n",
        imported[1].as_ref().map_or("", |entry| entry.0.as_str())
    ));
    backend.refresh();

    let contacts = backend.cached_contacts();
    drop(backend);
    for id in contacts.keys() {
        let _ = owner.contact_destroy(&account_id, &Id::from(id.as_str()));
    }
    owner
        .address_book_destroy(&account_id, &book_id)
        .expect("the server removed the address book");
    let ids: Vec<String> = imported.into_iter().map(|entry| entry.unwrap().0).collect();
    let list = &contacts[&ids[0]];
    for id in &ids[1..] {
        let link = format!("X-EVOLUTION-DEST-CONTACT-UID={id}");
        assert_eq!(list.matches(&link).count(), 1, "{list}");
    }
    let dora = dora.unwrap().0;
    assert!(contacts[&dora].contains("Dora Dean"));
    let foreign = &contacts[&foreign.unwrap().0];
    let link = format!("X-EVOLUTION-DEST-CONTACT-UID={dora}");
    assert_eq!(foreign.matches("DEST-CONTACT-UID").count(), 1, "{foreign}");
    assert!(foreign.contains(&link), "{foreign}");
}
