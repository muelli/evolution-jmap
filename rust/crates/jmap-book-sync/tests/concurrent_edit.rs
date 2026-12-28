// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A save with a base copy keeps the changes of a different client, and follows
//! `OnConflict` for a property that both the user and the other client changed.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;

use common::Fixture;
use common::race::{AfterEachTransport, DelayedDeliveryTransport, Gate};
use jmap_book_sync::{Base, OnConflict, SyncError};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::contacts::ContactCard;
use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::json;

/// Seeds "Vera Oldenburg" and returns its id and the vCard that a load gives.
fn loaded(fixture: &Fixture) -> (Id, String) {
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    let vcard = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    (id, vcard)
}

fn full_name(fixture: &Fixture, id: &Id) -> String {
    let card = fixture.card(id);
    card.name.unwrap().full.unwrap()
}

fn email(fixture: &Fixture, id: &Id) -> String {
    let card = fixture.card(id);
    card.emails.unwrap()["e0"].address.clone()
}

fn base(vcard: &str, on_conflict: OnConflict) -> Option<Base<'_>> {
    Some(Base { vcard, on_conflict })
}

#[test]
fn an_entry_that_a_remote_client_added_survives_a_local_edit() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(
        &id,
        json!({"phones": {"p1": {"number": "+41 44 000 00 00"}}}),
    );

    let edited = loaded.replace("vera@example.com", "vera@example.org");
    fixture
        .sync()
        .save_contact_since(
            base(&loaded, OnConflict::KeepLocal),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    let card = fixture.card(&id);
    let phones = card.phones.expect("the remote phone was removed");
    assert_eq!(phones["p1"].number, "+41 44 000 00 00");
}

#[test]
fn keep_server_keeps_the_server_value_and_still_sends_the_other_edits() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"emails/e0/address": "vera@remote.example"}));

    let edited = loaded
        .replace("vera@example.com", "vera@example.org")
        .replace("FN:Vera Oldenburg", "FN:Vera Local");
    let saved = fixture
        .sync()
        .save_contact_since(
            base(&loaded, OnConflict::KeepServer),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    assert_eq!(email(&fixture, &id), "vera@remote.example");
    assert_eq!(full_name(&fixture, &id), "Vera Local");
    assert!(
        saved.vcard.contains("vera@remote.example"),
        "{}",
        saved.vcard
    );
}

#[test]
fn fail_refuses_a_conflict_and_writes_nothing() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"emails/e0/address": "vera@remote.example"}));

    let edited = loaded
        .replace("vera@example.com", "vera@example.org")
        .replace("FN:Vera Oldenburg", "FN:Vera Local");
    let result = fixture.sync().save_contact_since(
        base(&loaded, OnConflict::Fail),
        &edited,
        Some(id.as_str()),
    );

    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");
    assert_eq!(email(&fixture, &id), "vera@remote.example");
    assert_eq!(full_name(&fixture, &id), "Vera Oldenburg");
}

#[test]
fn fail_accepts_edits_of_different_properties() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    fixture.patch(&id, json!({"name/full": "Vera Remote"}));

    let edited = loaded.replace("vera@example.com", "vera@example.org");
    fixture
        .sync()
        .save_contact_since(base(&loaded, OnConflict::Fail), &edited, Some(id.as_str()))
        .unwrap();

    assert_eq!(full_name(&fixture, &id), "Vera Remote");
    assert_eq!(email(&fixture, &id), "vera@example.org");
}

#[test]
fn a_base_that_does_not_parse_falls_back_to_the_server_copy() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);

    let edited = loaded.replace("vera@example.com", "vera@example.org");
    fixture
        .sync()
        .save_contact_since(
            base("not a vCard", OnConflict::Fail),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    assert_eq!(email(&fixture, &id), "vera@example.org");
}

/// A1-1's shape (`jmap-ui/src/filters/io.rs`), narrowed to the window A2-2
/// of the race/TOCTOU audit names: `save_contact_since` reads `current` once
/// and sends the update with no `ifInState`, so a true conflict that lands
/// in the round trip between the fetch and the write goes undetected and the
/// local edit silently overwrites it, even under `OnConflict::Fail`.
#[test]
fn a_concurrent_edit_landing_between_the_fetch_and_the_write_is_not_silently_overwritten() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);

    let gate = Arc::new(Gate::default());
    let transport = DelayedDeliveryTransport::new(Arc::clone(&gate), "ContactCard/get");
    let gated = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .unwrap();
    let sync = fixture.sync_with(gated);

    let edited = loaded.replace("vera@example.com", "vera@local.example");
    let id_for_save = id.clone();
    let save = thread::spawn(move || {
        sync.save_contact_since(
            base(&loaded, OnConflict::Fail),
            &edited,
            Some(id_for_save.as_str()),
        )
    });

    // The save's own fetch has already left the server and is parked on its
    // way back. This edit is the server's honest, later answer: the race
    // this test reproduces is the fetch's stale answer landing regardless.
    gate.wait_for_start();
    fixture.patch(&id, json!({"emails/e0/address": "vera@remote.example"}));
    gate.release();

    let result = save.join().unwrap();

    assert!(matches!(result, Err(SyncError::OutOfSync(_))), "{result:?}");
    assert_eq!(
        email(&fixture, &id),
        "vera@remote.example",
        "the concurrent edit must survive a save that started before it landed"
    );
}

#[test]
fn an_entry_that_a_remote_client_removed_stays_removed_after_a_local_edit() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
    fixture.patch(
        &id,
        json!({"phones": {"p1": {"number": "+41 44 000 00 00"}}}),
    );
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    fixture.patch(&id, json!({"phones": null}));

    let edited = loaded.replace("FN:Vera Oldenburg", "FN:Vera Local");
    fixture
        .sync()
        .save_contact_since(
            base(&loaded, OnConflict::KeepLocal),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    let card = fixture.card(&id);
    assert!(
        card.phones.unwrap_or_default().is_empty(),
        "the phone came back"
    );
    assert_eq!(card.name.unwrap().full.as_deref(), Some("Vera Local"));
}

#[test]
fn a_name_that_libebook_trimmed_does_not_replace_the_name_of_a_different_client() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera\r\nOldenburg", "vera@example.com");
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    fixture.patch(&id, json!({"name/full": "Vera Neustadt"}));

    let mut card = vcard_to_card(&loaded).unwrap();
    card.name.as_mut().unwrap().full = Some("Vera\nOldenburg".to_owned());
    card.emails.as_mut().unwrap().get_mut("e0").unwrap().address = "vera@example.org".to_owned();
    fixture
        .sync()
        .save_contact_since(
            base(&loaded, OnConflict::Fail),
            &card_to_vcard(&card),
            Some(id.as_str()),
        )
        .expect("no conflict");

    assert_eq!(full_name(&fixture, &id), "Vera Neustadt");
    assert_eq!(email(&fixture, &id), "vera@example.org");
}

#[test]
fn a_label_that_eds_only_trimmed_keeps_the_edit_of_another_client() {
    let f = Fixture::start();
    let (id, _) = loaded(&f);
    f.patch(
        &id,
        json!({"addresses": {"a1": {
            "contexts": {"work": true},
            "full": "Berlin ",
            "components": [{"kind": "locality", "value": "Berlin"}]
        }}}),
    );
    let original = f.sync().load_contact(id.as_str()).unwrap().vcard;
    assert!(original.contains("Berlin "), "{original}");
    let edited = original
        .replace("Berlin ", "Berlin")
        .replace("vera@example.com", "vera@example.org");
    f.patch(&id, json!({"addresses/a1/full": "Paris"}));

    f.sync()
        .save_contact_since(
            base(&original, OnConflict::KeepLocal),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    assert_eq!(email(&f, &id), "vera@example.org");
    let address = f.card(&id).addresses.unwrap().remove("a1").unwrap();
    assert_eq!(address.full.as_deref(), Some("Paris"));
}

/// Removes each line that holds `text`, and the `X-JMAP-KEY` parameter of each
/// `EMAIL` and `TEL` line when `as_the_editor` is true. The contact editor writes
/// these lines again without the key.
fn without_line(vcard: &str, text: &str, as_the_editor: bool) -> String {
    vcard
        .split("\r\n")
        .filter(|line| !line.contains(text))
        .map(|line| match line.split_once(':') {
            Some((head, value))
                if as_the_editor && (head.contains("EMAIL") || head.contains("TEL")) =>
            {
                let head: Vec<&str> = head
                    .split(';')
                    .filter(|param| !param.starts_with("X-JMAP-KEY="))
                    .collect();
                format!("{}:{value}", head.join(";"))
            }
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn addresses(fixture: &Fixture, id: &Id) -> Vec<String> {
    let mut found: Vec<String> = fixture
        .card(id)
        .emails
        .unwrap_or_default()
        .into_values()
        .map(|email| email.address)
        .collect();
    found.sort();
    found
}

#[test]
fn an_email_that_a_remote_client_added_survives_the_removal_of_another_email() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(&id, json!({"emails/e1": {"address": "old@example.com"}}));
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        fixture.patch(&id, json!({"emails/e2": {"address": "new@example.com"}}));

        let edited = without_line(&loaded, "old@example.com", as_the_editor);
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            addresses(&fixture, &id),
            ["new@example.com", "vera@example.com"],
            "editor: {as_the_editor}"
        );
    }
}

#[test]
fn the_removal_of_an_email_does_not_take_the_address_of_an_email_that_a_remote_client_removed() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(
            &id,
            json!({"emails": {
                "e1": {"address": "vera@example.com"},
                "e2": {"address": "gone@example.com"}
            }}),
        );
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        fixture.patch(&id, json!({"emails/e2": null}));

        // The editor gives the one line left the key `e1`.
        let edited = without_line(&loaded, "vera@example.com", as_the_editor);
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            addresses(&fixture, &id),
            Vec::<String>::new(),
            "editor: {as_the_editor}"
        );
    }
}

#[test]
fn the_removal_of_a_phone_keeps_the_phones_of_a_remote_client() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(
            &id,
            json!({"phones": {
                "p1": {"number": "+41 44 111 11 11"},
                "p2": {"number": "+41 44 222 22 22"}
            }}),
        );
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        fixture.patch(
            &id,
            json!({"phones/p2": null, "phones/p3": {"number": "+41 44 333 33 33"}}),
        );

        let edited = without_line(&loaded, "111 11 11", as_the_editor);
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        let mut numbers: Vec<String> = fixture
            .card(&id)
            .phones
            .unwrap_or_default()
            .into_values()
            .map(|phone| phone.number)
            .collect();
        numbers.sort();
        assert_eq!(numbers, ["+41 44 333 33 33"], "editor: {as_the_editor}");
    }
}

#[test]
fn a_removal_holds_when_another_client_gave_the_emails_new_keys() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(
            &id,
            json!({"emails": {
                "e1": {"address": "vera@example.com"},
                "e2": {"address": "old@example.com"}
            }}),
        );
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        // Another client writes the same two addresses under new keys.
        fixture.patch(
            &id,
            json!({"emails": {
                "k1": {"address": "vera@example.com"},
                "k2": {"address": "old@example.com"}
            }}),
        );

        let edited = without_line(&loaded, "old@example.com", as_the_editor);
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            addresses(&fixture, &id),
            ["vera@example.com"],
            "editor: {as_the_editor}"
        );
    }
}

#[test]
fn an_address_edit_replaces_when_another_client_gave_the_emails_new_keys() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(
            &id,
            json!({"emails": {
                "e1": {"address": "vera@example.com"},
                "e2": {"address": "old@example.com"}
            }}),
        );
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        fixture.patch(
            &id,
            json!({"emails": {
                "k1": {"address": "vera@example.com"},
                "k2": {"address": "old@example.com"}
            }}),
        );

        let edited = loaded.replace("old@example.com", "fresh@example.com");
        let edited = if as_the_editor {
            without_line(&edited, "\u{0}", true)
        } else {
            edited
        };
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            addresses(&fixture, &id),
            ["fresh@example.com", "vera@example.com"],
            "editor: {as_the_editor}"
        );
    }
}

fn numbers(fixture: &Fixture, id: &Id) -> Vec<String> {
    let mut found: Vec<String> = fixture
        .card(id)
        .phones
        .unwrap_or_default()
        .into_values()
        .map(|phone| phone.number)
        .collect();
    found.sort();
    found
}

fn phones_with_new_keys(fixture: &Fixture, id: &Id) -> String {
    fixture.patch(
        id,
        json!({"phones": {
            "p1": {"number": "+41 44 111 11 11"},
            "p2": {"number": "+41 44 222 22 22"}
        }}),
    );
    let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    // Another client writes the same two numbers under new keys.
    fixture.patch(
        id,
        json!({"phones": {
            "k1": {"number": "+41 44 111 11 11"},
            "k2": {"number": "+41 44 222 22 22"}
        }}),
    );
    loaded
}

#[test]
fn a_phone_removal_holds_when_another_client_gave_the_phones_new_keys() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let loaded = phones_with_new_keys(&fixture, &id);

        let edited = without_line(&loaded, "222 22 22", as_the_editor);
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            numbers(&fixture, &id),
            ["+41 44 111 11 11"],
            "editor: {as_the_editor}"
        );
    }
}

#[test]
fn a_phone_edit_replaces_when_another_client_gave_the_phones_new_keys() {
    for as_the_editor in [false, true] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        let loaded = phones_with_new_keys(&fixture, &id);

        let edited = loaded.replace("222 22 22", "999 99 99");
        let edited = if as_the_editor {
            without_line(&edited, "\u{0}", true)
        } else {
            edited
        };
        fixture
            .sync()
            .save_contact_since(
                base(&loaded, OnConflict::KeepLocal),
                &edited,
                Some(id.as_str()),
            )
            .unwrap();

        assert_eq!(
            numbers(&fixture, &id),
            ["+41 44 111 11 11", "+41 44 999 99 99"],
            "editor: {as_the_editor}"
        );
    }
}

#[test]
fn the_removal_of_each_email_keeps_an_email_that_a_remote_client_added() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        for as_the_editor in [false, true] {
            let fixture = Fixture::start();
            let (id, loaded) = loaded(&fixture);
            fixture.patch(&id, json!({"emails/e2": {"address": "new@example.com"}}));

            let edited = without_line(&loaded, "vera@example.com", as_the_editor);
            fixture
                .sync()
                .save_contact_since(base(&loaded, on_conflict), &edited, Some(id.as_str()))
                .unwrap();

            assert_eq!(
                addresses(&fixture, &id),
                ["new@example.com"],
                "{on_conflict:?}, editor: {as_the_editor}"
            );
        }
    }
}

#[test]
fn the_removal_of_each_phone_keeps_a_phone_that_a_remote_client_added() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        for as_the_editor in [false, true] {
            let fixture = Fixture::start();
            let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
            fixture.patch(
                &id,
                json!({"phones": {"p1": {"number": "+41 44 111 11 11"}}}),
            );
            let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
            fixture.patch(&id, json!({"phones/p2": {"number": "+41 44 222 22 22"}}));

            let edited = without_line(&loaded, "111 11 11", as_the_editor);
            fixture
                .sync()
                .save_contact_since(base(&loaded, on_conflict), &edited, Some(id.as_str()))
                .unwrap();

            assert_eq!(
                numbers(&fixture, &id),
                ["+41 44 222 22 22"],
                "{on_conflict:?}, editor: {as_the_editor}"
            );
        }
    }
}

#[test]
fn the_removal_of_each_email_still_removes_them_all() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);

    let edited = without_line(&loaded, "vera@example.com", true);
    fixture
        .sync()
        .save_contact_since(
            base(&loaded, OnConflict::KeepLocal),
            &edited,
            Some(id.as_str()),
        )
        .unwrap();

    assert_eq!(fixture.card(&id).emails, None);
}

#[test]
fn a_first_phone_keeps_the_first_phone_that_a_remote_client_added() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let (id, loaded) = loaded(&fixture);
        fixture.patch(
            &id,
            json!({"phones": {"p1": {"number": "+41 44 111 11 11"}}}),
        );

        let edited = loaded.replace("END:VCARD", "TEL:+41 44 222 22 22\r\nEND:VCARD");
        fixture
            .sync()
            .save_contact_since(base(&loaded, on_conflict), &edited, Some(id.as_str()))
            .unwrap();

        assert_eq!(
            numbers(&fixture, &id),
            ["+41 44 111 11 11", "+41 44 222 22 22"],
            "{on_conflict:?}"
        );
    }
}

#[test]
fn the_removal_of_each_email_is_no_conflict_with_the_removal_of_another_email() {
    for on_conflict in [
        OnConflict::KeepLocal,
        OnConflict::KeepServer,
        OnConflict::Fail,
    ] {
        let fixture = Fixture::start();
        let id = fixture.seed(&fixture.ours, "Vera Oldenburg", "vera@example.com");
        fixture.patch(
            &id,
            json!({"emails/e1": {"address": "old@example.com"}, "emails/e2": {"address": "gone@example.com"}}),
        );
        let loaded = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
        fixture.patch(&id, json!({"emails/e2": null}));

        let edited = without_line(&loaded, "@example.com", true);
        fixture
            .sync()
            .save_contact_since(base(&loaded, on_conflict), &edited, Some(id.as_str()))
            .unwrap();

        assert_eq!(fixture.card(&id).emails, None, "{on_conflict:?}");
    }
}

/// The state covers all cards of the account (RFC 8620 section 5.3). So each
/// card that another client adds, for example in an import, refuses a write once.
#[test]
fn a_save_and_a_removal_succeed_while_another_client_adds_other_contacts() {
    let fixture = Fixture::start();
    let (id, loaded) = loaded(&fixture);
    let busy_sync = || {
        let other = fixture.client();
        let card = ContactCard::simple(fixture.ours.clone(), "Alex Bauer", "alex@example.com");
        let account_id = fixture.account_id.clone();
        let reads = AtomicU32::new(0);
        let transport = AfterEachTransport::new("ContactCard/get", move || {
            if reads.fetch_add(1, Ordering::SeqCst) < 4 {
                other.contact_create(&account_id, &card).unwrap();
            }
        });
        let client = Client::builder()
            .transport(transport)
            .connect(fixture.server.origin(), Credentials::none())
            .unwrap();
        fixture.sync_with(client)
    };

    let edited = loaded.replace("vera@example.com", "vera@example.org");
    let saved =
        busy_sync().save_contact_since(base(&loaded, OnConflict::Fail), &edited, Some(id.as_str()));
    assert!(saved.is_ok(), "{saved:?}");
    assert_eq!(email(&fixture, &id), "vera@example.org");

    let removed = busy_sync().remove_contact(id.as_str());
    assert!(removed.is_ok(), "{removed:?}");
    let ids = std::slice::from_ref(&id);
    let left = fixture.client().contact_get(&fixture.account_id, ids);
    assert!(
        left.unwrap().list.is_empty(),
        "the card is still on the server"
    );
}
