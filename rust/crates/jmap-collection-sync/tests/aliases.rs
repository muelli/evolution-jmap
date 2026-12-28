// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use jmap_collection_sync::aliases::{Alias, Update, update as update_as_read};
use jmap_proto::mail::Identity;
use serde_json::json;

const OWN: &str = "vera@example.com";

fn identities(list: &[(&str, &str)]) -> Vec<Identity> {
    list.iter()
        .map(|(name, email)| serde_json::from_value(json!({"name": name, "email": email})).unwrap())
        .collect()
}

fn aliases(list: &[(&str, &str)]) -> Vec<Alias> {
    list.iter()
        .map(|(name, address)| Alias {
            name: (*name).to_owned(),
            address: (*address).to_owned(),
        })
        .collect()
}

/// [`update_as_read`] with a list that keeps each entry as it is.
fn update(
    own: &str,
    aliases: &[Alias],
    added: &[Alias],
    identities: &[Identity],
) -> Option<Update> {
    let as_read = |alias: &Alias| Some(alias.clone());
    update_as_read(own, aliases, added, identities, as_read, |a| a.into())
}

#[test]
fn an_identity_with_another_address_becomes_an_alias() {
    let server = identities(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    assert_eq!(
        update(OWN, &[], &[], &server),
        Some(Update {
            aliases: aliases(&[("Sales", "sales@example.com")]),
            added: aliases(&[("Sales", "sales@example.com")]),
        })
    );
}

#[test]
fn a_second_run_changes_nothing() {
    let server = identities(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    let first = update(OWN, &[], &[], &server).unwrap();
    assert_eq!(update(OWN, &first.aliases, &first.added, &server), None);
}

#[test]
fn an_alias_of_the_user_stays_and_is_not_remembered() {
    let own_alias = aliases(&[("V", "Sales@Example.com"), ("", "old@example.org")]);
    let with_sales = identities(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    assert_eq!(update(OWN, &own_alias, &[], &with_sales), None);
    // The server drops the address: the entry of the user is not ours to remove.
    assert_eq!(
        update(OWN, &own_alias, &[], &identities(&[("Vera", OWN)])),
        None
    );
}

#[test]
fn an_added_alias_goes_when_the_server_drops_it() {
    let current = aliases(&[("", "mine@example.org"), ("Sales", "sales@example.com")]);
    assert_eq!(
        update(
            OWN,
            &current,
            &aliases(&[("Sales", "sales@example.com")]),
            &identities(&[("Vera", OWN)])
        ),
        Some(Update {
            aliases: aliases(&[("", "mine@example.org")]),
            added: Vec::new(),
        })
    );
}

#[test]
fn an_added_alias_that_the_user_deleted_does_not_come_back() {
    let server = identities(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    let added = aliases(&[("Sales", "sales@example.com")]);
    assert_eq!(update(OWN, &[], &added, &server), None);
}

#[test]
fn a_name_that_the_user_gave_an_added_alias_stays() {
    let server = identities(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    let renamed = aliases(&[("Vera, Sales", "sales@example.com")]);
    assert_eq!(
        update(
            OWN,
            &renamed,
            &aliases(&[("Sales", "sales@example.com")]),
            &server
        ),
        None
    );
}

#[test]
fn an_added_alias_that_the_user_changed_stays_when_the_server_drops_it() {
    let own_name = aliases(&[("My sales", "sales@example.com")]);
    let added = aliases(&[("Sales", "sales@example.com")]);
    assert_eq!(
        update(OWN, &own_name, &added, &identities(&[("Vera", OWN)])),
        Some(Update {
            aliases: own_name,
            added: Vec::new(),
        })
    );
}

#[test]
fn an_entry_goes_into_the_list_as_evolution_reads_it() {
    let server = identities(&[("Sales", "sales@example.com"), ("Bad", "a@@example.com")]);
    let as_read = |alias: &Alias| {
        (alias.name == "Sales").then(|| Alias {
            name: "sales".to_owned(),
            address: alias.address.clone(),
        })
    };
    let entry = aliases(&[("sales", "sales@example.com")]);
    assert_eq!(
        update_as_read(OWN, &[], &[], &server, as_read, |a| a.into()),
        Some(Update {
            aliases: entry.clone(),
            added: entry,
        })
    );
}

#[test]
fn an_empty_answer_removes_nothing() {
    let current = aliases(&[("Sales", "sales@example.com")]);
    assert_eq!(
        update(
            OWN,
            &current,
            &aliases(&[("Sales", "sales@example.com")]),
            &[]
        ),
        None
    );
}

#[test]
fn only_an_address_that_can_send_becomes_an_alias() {
    let mut server = identities(&[
        ("Vera", "VERA@example.com"),
        ("Any", "*@example.com"),
        ("No address", ""),
        ("No local part", "@example.com"),
        ("No domain", "vera@"),
        ("Two", "a@example.com, b@example.com"),
        ("Line", "a@example.com\nBcc: b@example.com"),
        ("Locked", "locked@example.com"),
        ("Sales", "sales@example.com"),
        ("Sales again", "SALES@example.com"),
    ]);
    server[7].may_send = Some(false);
    assert_eq!(
        update(OWN, &[], &[], &server).unwrap().aliases,
        aliases(&[("Sales", "sales@example.com")])
    );
}
