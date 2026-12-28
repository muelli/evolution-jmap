// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server round trips of the Subscriptions page.

use jmap_backend_core::i18n::translate;
use jmap_client::Client;
use jmap_proto::Id;
use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CONTACTS};
use serde_json::json;

use crate::link::{self, AccountLink};
use crate::subscriptions::model::{CollectionKind, Subscription, build_subscriptions};

/// What a load or a write returns to the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub collections: Vec<Subscription>,
    /// False when the account offers neither contacts nor calendars.
    pub offered: bool,
}

/// The own account of `kind`: the primary account of its capability.
fn own_account(client: &Client, kind: CollectionKind) -> Option<Id> {
    let capability = match kind {
        CollectionKind::AddressBook => CAPABILITY_CONTACTS,
        CollectionKind::Calendar => CAPABILITY_CALENDARS,
    };
    client
        .session()
        .resolve_primary_account(capability)
        .cloned()
}

fn read_loaded(client: &Client) -> Result<Loaded, jmap_client::Error> {
    let contacts_account = own_account(client, CollectionKind::AddressBook);
    let calendars_account = own_account(client, CollectionKind::Calendar);
    let address_books = match &contacts_account {
        Some(account_id) => client.address_books(account_id)?,
        None => Vec::new(),
    };
    let calendars = match &calendars_account {
        Some(account_id) => client.calendars(account_id)?,
        None => Vec::new(),
    };
    Ok(Loaded {
        collections: build_subscriptions(&address_books, &calendars),
        offered: contacts_account.is_some() || calendars_account.is_some(),
    })
}

/// Reads the own address books and calendars of the account.
pub fn load(link: &AccountLink) -> Result<Loaded, String> {
    link.call(read_loaded)
        .map_err(|error| link::describe(&error))
}

/// The answer of a write that reached the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    /// The list after the write.
    Reloaded(Loaded),
    /// The write is done, but the read of the list after it failed.
    ReloadFailed(String),
}

/// Sets `isSubscribed` of one own address book or calendar to `shown`, then
/// reads the list again.
pub fn set_shown(
    link: &AccountLink,
    kind: CollectionKind,
    id: &Id,
    shown: bool,
) -> Result<Written, String> {
    let mut missing_capability = false;
    link.call(|client| {
        let Some(account_id) = own_account(client, kind) else {
            missing_capability = true;
            return Ok(());
        };
        let patch = json!({ "isSubscribed": shown });
        match kind {
            CollectionKind::AddressBook => client.address_book_update(&account_id, id, patch),
            CollectionKind::Calendar => client.calendar_update(&account_id, id, patch),
        }
    })
    .map_err(|error| link::describe(&error))?;
    if missing_capability {
        return Err(match kind {
            CollectionKind::AddressBook => translate(c"This account does not offer address books."),
            CollectionKind::Calendar => translate(c"This account does not offer calendars."),
        });
    }
    Ok(match link.call(read_loaded) {
        Ok(loaded) => Written::Reloaded(loaded),
        Err(error) => Written::ReloadFailed(link::describe(&error)),
    })
}

#[cfg(test)]
mod tests {
    use jmap_client::Credentials;
    use jmap_mock::MockServer;

    use super::*;
    use crate::session_cache::AccountFeatures;

    fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    fn reloaded(written: Written) -> Loaded {
        match written {
            Written::Reloaded(loaded) => loaded,
            Written::ReloadFailed(message) => panic!("the read after the write failed: {message}"),
        }
    }

    fn shown_of(loaded: &Loaded, kind: CollectionKind, id: &Id) -> bool {
        loaded
            .collections
            .iter()
            .find(|row| row.kind == kind && row.id == *id)
            .unwrap_or_else(|| panic!("no row for {id:?} in {:?}", loaded.collections))
            .shown
    }

    #[test]
    fn load_lists_own_books_and_calendars_with_their_subscription() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (book, calendar) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            (
                account.seed_address_book("Team", false),
                account.seed_calendar("Holidays", false),
            )
        };
        let link = link_to(&server);
        link.client
            .address_book_update(&account_id, &book, json!({ "isSubscribed": false }))
            .unwrap();

        let loaded = load(&link).unwrap();

        assert!(loaded.offered);
        assert!(!shown_of(&loaded, CollectionKind::AddressBook, &book));
        assert!(shown_of(&loaded, CollectionKind::Calendar, &calendar));
    }

    #[test]
    fn set_shown_writes_is_subscribed_of_only_the_target_collection() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (book, other_book, calendar) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            (
                account.seed_address_book("Team", false),
                account.seed_address_book("Family", false),
                account.seed_calendar("Holidays", false),
            )
        };
        let link = link_to(&server);
        let subscribed_on_server = |id: &Id| {
            let books = link.client.address_books(&account_id).unwrap();
            let calendars = link.client.calendars(&account_id).unwrap();
            books
                .iter()
                .map(|b| (b.id.clone(), b.is_subscribed))
                .chain(calendars.iter().map(|c| (c.id.clone(), c.is_subscribed)))
                .find(|(found, _)| found.as_ref() == Some(id))
                .and_then(|(_, subscribed)| subscribed)
        };

        let loaded = reloaded(set_shown(&link, CollectionKind::AddressBook, &book, false).unwrap());
        assert!(!shown_of(&loaded, CollectionKind::AddressBook, &book));
        assert!(shown_of(&loaded, CollectionKind::AddressBook, &other_book));
        assert_eq!(subscribed_on_server(&book), Some(false));
        assert_eq!(subscribed_on_server(&other_book), Some(true));

        let loaded =
            reloaded(set_shown(&link, CollectionKind::Calendar, &calendar, false).unwrap());
        assert!(!shown_of(&loaded, CollectionKind::Calendar, &calendar));
        assert_eq!(subscribed_on_server(&calendar), Some(false));

        let loaded = reloaded(set_shown(&link, CollectionKind::AddressBook, &book, true).unwrap());
        assert!(shown_of(&loaded, CollectionKind::AddressBook, &book));
        assert_eq!(subscribed_on_server(&book), Some(true));
    }

    #[test]
    fn a_refused_write_gives_an_error() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let error = set_shown(
            &link,
            CollectionKind::AddressBook,
            &Id::new("no-such-book"),
            true,
        )
        .unwrap_err();

        assert!(!error.is_empty());
    }

    #[test]
    fn an_account_without_contacts_and_calendars_is_not_offered() {
        let server = MockServer::builder()
            .without_capability(CAPABILITY_CONTACTS)
            .without_capability(CAPABILITY_CALENDARS)
            .start();
        let link = link_to(&server);

        let loaded = load(&link).unwrap();
        assert!(!loaded.offered);
        assert!(loaded.collections.is_empty());

        let error = set_shown(&link, CollectionKind::Calendar, &Id::new("C"), true).unwrap_err();
        assert!(error.contains("calendars"), "{error}");
    }
}
