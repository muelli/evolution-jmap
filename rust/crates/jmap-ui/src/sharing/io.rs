// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server round trips for per-collection mail folder, address book and calendar sharing.
//!
//! Reuses principal label resolution and principal lookup from
//! [`crate::delegation`] and [`crate::delegates::io`].

use std::collections::BTreeMap;

use jmap_backend_core::i18n::translate;
use jmap_client::Client;
use jmap_proto::Id;
use jmap_proto::session::{
    CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_MAIL, CAPABILITY_PRINCIPALS,
};

use crate::delegates::io as delegates_io;
use crate::delegation::{
    self, AddressBookDelegationLevel, CalendarDelegationLevel, MailDelegationLevel, WriteError,
};
use crate::link::{self, AccountLink};
use crate::sharing::model::{
    CollectionKind, GrantAccess, SharedCollection, build_collections, unique_principal_ids,
};

/// What a load or write round trip returns to the Sharing page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub collections: Vec<SharedCollection>,
    pub offered: bool,
    pub labels: BTreeMap<Id, String>,
}

/// Best-effort display labels for every principal referenced in `collections`.
fn resolve_labels(client: &Client, collections: &[SharedCollection]) -> BTreeMap<Id, String> {
    let ids = unique_principal_ids(collections);
    if ids.is_empty() {
        return BTreeMap::new();
    }
    let Some(account_id) = client
        .session()
        .resolve_primary_account(CAPABILITY_PRINCIPALS)
        .cloned()
    else {
        return BTreeMap::new();
    };
    delegation::resolve_principal_labels(client, &account_id, &ids)
}

/// The mail account whose mailboxes can be shared: mail sharing needs principals (RFC 9670).
fn mail_sharing_account(client: &Client) -> Option<Id> {
    let session = client.session();
    if !session.capabilities.contains_key(CAPABILITY_PRINCIPALS) {
        return None;
    }
    session.resolve_primary_account(CAPABILITY_MAIL).cloned()
}

/// Reads all address books, calendars and mailboxes of the account's primary
/// capability accounts and builds a [`Loaded`] snapshot.
fn read_loaded(client: &Client) -> Result<Loaded, jmap_client::Error> {
    let session = client.session();
    let contacts_account = session
        .resolve_primary_account(CAPABILITY_CONTACTS)
        .cloned();
    let calendars_account = session
        .resolve_primary_account(CAPABILITY_CALENDARS)
        .cloned();
    let mut mailboxes = match mail_sharing_account(client) {
        Some(account_id) => client.mailbox_get(&account_id)?.list,
        None => Vec::new(),
    };
    if client.mailbox_share_with_refused() {
        mailboxes.clear();
    }
    let offered =
        contacts_account.is_some() || calendars_account.is_some() || !mailboxes.is_empty();
    let address_books = match &contacts_account {
        Some(account_id) => client.address_books(account_id)?,
        None => Vec::new(),
    };
    let calendars = match &calendars_account {
        Some(account_id) => client.calendars(account_id)?,
        None => Vec::new(),
    };
    let collections = build_collections(&address_books, &calendars, &mailboxes);
    let labels = resolve_labels(client, &collections);
    Ok(Loaded {
        collections,
        offered,
        labels,
    })
}

/// Fetches the account's own mail folders, address books and calendars, their `shareWith`
/// entries, and best-effort principal display labels.
pub fn load(link: &AccountLink) -> Result<Loaded, String> {
    link.call(read_loaded)
        .map_err(|error| link::describe(&error))
}

/// Applies `access` (`Some` to grant or change, `None` to remove) to
/// `principal_id` on one mail folder, address book or calendar, then reloads.
fn mutate_share(
    link: &AccountLink,
    kind: CollectionKind,
    collection_id: &Id,
    principal_id: &Id,
    access: Option<GrantAccess>,
) -> Result<Loaded, WriteError<Loaded>> {
    let mut missing_capability = false;
    let result = link.call(|client| {
        let account_id = match kind {
            CollectionKind::AddressBook => client
                .session()
                .resolve_primary_account(CAPABILITY_CONTACTS)
                .cloned(),
            CollectionKind::Calendar => client
                .session()
                .resolve_primary_account(CAPABILITY_CALENDARS)
                .cloned(),
            CollectionKind::MailFolder => mail_sharing_account(client),
        };
        let Some(account_id) = account_id else {
            missing_capability = true;
            return Ok(());
        };
        match kind {
            CollectionKind::AddressBook => {
                let level = access.map_or(
                    AddressBookDelegationLevel::None,
                    GrantAccess::address_book_level,
                );
                delegation::apply_address_book_delegation(
                    client,
                    &account_id,
                    collection_id,
                    principal_id,
                    level,
                )?;
            }
            CollectionKind::Calendar => {
                let level =
                    access.map_or(CalendarDelegationLevel::None, GrantAccess::calendar_level);
                delegation::apply_calendar_delegation(
                    client,
                    &account_id,
                    collection_id,
                    principal_id,
                    level,
                )?;
            }
            CollectionKind::MailFolder => {
                let level = access.map_or(MailDelegationLevel::None, GrantAccess::mail_level);
                delegation::apply_mail_delegation(
                    client,
                    &account_id,
                    collection_id,
                    principal_id,
                    level,
                )?;
            }
        }
        Ok(())
    });
    if missing_capability {
        let reason = match kind {
            CollectionKind::AddressBook => {
                translate(c"This account does not offer address book sharing.")
            }
            CollectionKind::Calendar => translate(c"This account does not offer calendar sharing."),
            CollectionKind::MailFolder => {
                translate(c"This account does not offer mail folder sharing.")
            }
        };
        return Err(reason.into());
    }
    result.map_err(|error| delegation::describe_share_error(&error, principal_id))?;
    load(link).map_err(WriteError::ReloadFailed)
}

/// Sets `principal_id`'s access on one mail folder, address book or calendar and reloads.
pub fn set_share(
    link: &AccountLink,
    kind: CollectionKind,
    collection_id: &Id,
    principal_id: &Id,
    access: GrantAccess,
) -> Result<Loaded, WriteError<Loaded>> {
    mutate_share(link, kind, collection_id, principal_id, Some(access))
}

/// Resolves `person_input` (an email address or a raw principal ID) via
/// [`crate::delegates::io::resolve_principal`], grants `access` on one
/// collection, and reloads.
pub fn add_share(
    link: &AccountLink,
    kind: CollectionKind,
    collection_id: &Id,
    person_input: &str,
    access: GrantAccess,
) -> Result<Loaded, WriteError<Loaded>> {
    let principal_id = delegates_io::resolve_principal(link, person_input.trim())?;
    set_share(link, kind, collection_id, &principal_id, access)
}

/// Removes `principal_id` from `shareWith` on one mail folder, address book or
/// calendar and reloads.
pub fn remove_share(
    link: &AccountLink,
    kind: CollectionKind,
    collection_id: &Id,
    principal_id: &Id,
) -> Result<Loaded, WriteError<Loaded>> {
    mutate_share(link, kind, collection_id, principal_id, None)
}

#[cfg(test)]
mod tests {
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::Id;
    use jmap_proto::principals::Principal;
    use jmap_proto::session::{CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_PRINCIPALS};

    use super::*;
    use crate::delegation::PrincipalSearch;
    use crate::link::AccountLink;
    use crate::session_cache::AccountFeatures;
    use crate::sharing::model::{CollectionKind, GrantAccess, ShareAccess, ShareEntry};

    fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    /// The reason of a refused write.
    fn refusal(error: &WriteError<Loaded>) -> &str {
        match error {
            WriteError::Refused { reason, .. } => reason,
            WriteError::ReloadFailed(_) => panic!("not a refusal: {error:?}"),
        }
    }

    #[test]
    fn load_lists_collections_and_resolves_principal_labels() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (book_id, cal_id, bob_id) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let book_id = account.seed_address_book("Personal", false);
            let cal_id = account.seed_calendar("Work", false);
            let bob_id =
                account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
            (book_id, cal_id, bob_id)
        };

        let loaded = set_share(
            &link_to(&server),
            CollectionKind::AddressBook,
            &book_id,
            &bob_id,
            GrantAccess::ReadOnly,
        )
        .unwrap();

        assert!(loaded.offered);
        assert_eq!(
            loaded
                .collections
                .iter()
                .filter(|c| c.kind != CollectionKind::MailFolder)
                .count(),
            2
        );
        let book = loaded
            .collections
            .iter()
            .find(|c| c.kind == CollectionKind::AddressBook && c.id == book_id)
            .unwrap();
        let cal = loaded
            .collections
            .iter()
            .find(|c| c.kind == CollectionKind::Calendar && c.id == cal_id)
            .unwrap();
        assert_eq!(
            book.shares,
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadOnly,
            }]
        );
        assert!(
            cal.shares.is_empty(),
            "sharing one address book must not share any calendar"
        );
        assert_eq!(
            loaded.labels.get(&bob_id).map(String::as_str),
            Some("Bob Jones <bob@example.com>")
        );
    }

    /// The share is on the server, so a failed read after it is no refusal.
    #[test]
    fn a_failed_read_after_a_share_is_not_a_refusal() {
        let server = MockServer::builder().start();
        let (calendar, bob) = server.with_account_mut(server.account_id(), |a| {
            let calendar = a.seed_calendar("Work", false);
            (calendar, a.seed_principal(Principal::new("Bob")))
        });
        let refuse = |call: &mut serde_json::Value| {
            if call[0] == "AddressBook/get" {
                call[0] = "Refused/get".into();
            }
        };

        let outcome = set_share(
            &delegates_io::tests::rewritten_link_to(&server, refuse, |_| ()),
            CollectionKind::Calendar,
            &calendar,
            &bob,
            GrantAccess::ReadOnly,
        );

        assert!(
            matches!(outcome, Err(WriteError::ReloadFailed(_))),
            "{outcome:?}"
        );
        let after = load(&link_to(&server)).unwrap();
        let shared = after.collections.iter().find(|c| c.id == calendar);
        assert_eq!(shared.unwrap().shares[0].principal_id, bob);
    }

    #[test]
    fn add_change_and_remove_affect_only_the_target_collection() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (book_a, book_b, cal_a, cal_b, bob_id) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let book_a = account.seed_address_book("Alpha", false);
            let book_b = account.seed_address_book("Beta", false);
            let cal_a = account.seed_calendar("Meetings", false);
            let cal_b = account.seed_calendar("Holidays", false);
            let bob_id =
                account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
            (book_a, book_b, cal_a, cal_b, bob_id)
        };

        let link = link_to(&server);

        // Add read-only share to Alpha by email address (with surrounding whitespace).
        let loaded = add_share(
            &link,
            CollectionKind::AddressBook,
            &book_a,
            "  bob@example.com  ",
            GrantAccess::ReadOnly,
        )
        .unwrap();
        assert_eq!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == book_a)
                .unwrap()
                .shares,
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadOnly,
            }]
        );
        assert!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == book_b)
                .unwrap()
                .shares
                .is_empty(),
            "other address books must remain untouched"
        );

        // Change Alpha to read-write.
        let loaded = set_share(
            &link,
            CollectionKind::AddressBook,
            &book_a,
            &bob_id,
            GrantAccess::ReadWrite,
        )
        .unwrap();
        assert_eq!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == book_a)
                .unwrap()
                .shares,
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadWrite,
            }]
        );

        // Add read-write share to Meetings calendar by raw principal ID.
        let loaded = add_share(
            &link,
            CollectionKind::Calendar,
            &cal_a,
            bob_id.as_str(),
            GrantAccess::ReadWrite,
        )
        .unwrap();
        assert_eq!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == cal_a)
                .unwrap()
                .shares,
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadWrite,
            }]
        );
        assert!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == cal_b)
                .unwrap()
                .shares
                .is_empty(),
            "other calendars must remain untouched"
        );

        // Change Meetings calendar to read-only.
        let loaded = set_share(
            &link,
            CollectionKind::Calendar,
            &cal_a,
            &bob_id,
            GrantAccess::ReadOnly,
        )
        .unwrap();
        assert_eq!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == cal_a)
                .unwrap()
                .shares,
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadOnly,
            }]
        );

        // Remove share from Alpha; Meetings keeps its share.
        let loaded = remove_share(&link, CollectionKind::AddressBook, &book_a, &bob_id).unwrap();
        assert!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == book_a)
                .unwrap()
                .shares
                .is_empty()
        );
        assert_eq!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == cal_a)
                .unwrap()
                .shares
                .len(),
            1
        );

        // Remove share from Meetings.
        let loaded = remove_share(&link, CollectionKind::Calendar, &cal_a, &bob_id).unwrap();
        assert!(
            loaded
                .collections
                .iter()
                .find(|c| c.id == cal_a)
                .unwrap()
                .shares
                .is_empty()
        );
    }

    #[test]
    fn mail_folder_shares_change_only_the_target_folder() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (projects, private, bob_id) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            let projects = account.seed_mailbox("Projects", None);
            let private = account.seed_mailbox("Private", None);
            let bob_id =
                account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
            (projects, private, bob_id)
        };
        let link = link_to(&server);
        let shares_of = |loaded: &Loaded, id: &Id| {
            loaded
                .collections
                .iter()
                .find(|c| c.kind == CollectionKind::MailFolder && c.id == *id)
                .unwrap()
                .shares
                .clone()
        };

        let loaded = add_share(
            &link,
            CollectionKind::MailFolder,
            &projects,
            "bob@example.com",
            GrantAccess::ReadOnly,
        )
        .unwrap();
        assert!(loaded.offered);
        assert_eq!(
            shares_of(&loaded, &projects),
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadOnly,
            }]
        );
        assert!(shares_of(&loaded, &private).is_empty());
        assert_eq!(
            loaded.labels.get(&bob_id).map(String::as_str),
            Some("Bob Jones <bob@example.com>")
        );

        let loaded = set_share(
            &link,
            CollectionKind::MailFolder,
            &projects,
            &bob_id,
            GrantAccess::ReadWrite,
        )
        .unwrap();
        assert_eq!(
            shares_of(&loaded, &projects),
            vec![ShareEntry {
                principal_id: bob_id.clone(),
                access: ShareAccess::ReadWrite,
            }]
        );

        let loaded = remove_share(&link, CollectionKind::MailFolder, &projects, &bob_id).unwrap();
        assert!(shares_of(&loaded, &projects).is_empty());
        assert!(shares_of(&loaded, &private).is_empty());
    }

    #[test]
    fn mail_folders_are_not_offered_without_principals() {
        let server = MockServer::builder()
            .without_capability(CAPABILITY_PRINCIPALS)
            .start();

        let loaded = load(&link_to(&server)).unwrap();

        assert!(
            loaded
                .collections
                .iter()
                .all(|c| c.kind != CollectionKind::MailFolder),
            "{:?}",
            loaded.collections
        );
        let err = set_share(
            &link_to(&server),
            CollectionKind::MailFolder,
            &Id::new("M-1"),
            &Id::new("P-bob"),
            GrantAccess::ReadOnly,
        )
        .unwrap_err();
        assert!(refusal(&err).contains("mail folder sharing"), "{err:?}");
    }

    #[test]
    fn load_reports_not_offered_without_contacts_calendars_or_principals() {
        let server = MockServer::builder()
            .without_capability(CAPABILITY_CONTACTS)
            .without_capability(CAPABILITY_CALENDARS)
            .without_capability(CAPABILITY_PRINCIPALS)
            .start();

        let loaded = load(&link_to(&server)).unwrap();

        assert!(!loaded.offered);
        assert!(loaded.collections.is_empty());
    }

    #[test]
    fn load_works_with_only_contacts_or_only_calendars() {
        let contacts_only = MockServer::builder()
            .without_capability(CAPABILITY_CALENDARS)
            .without_capability(CAPABILITY_PRINCIPALS)
            .start();
        {
            let state = contacts_only.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&contacts_only.account_id())
                .unwrap()
                .seed_address_book("Personal", false);
        }
        let loaded = load(&link_to(&contacts_only)).unwrap();
        assert!(loaded.offered);
        assert_eq!(loaded.collections.len(), 1);
        assert_eq!(loaded.collections[0].kind, CollectionKind::AddressBook);

        let err = set_share(
            &link_to(&contacts_only),
            CollectionKind::Calendar,
            &Id::new("cal-1"),
            &Id::new("P-bob"),
            GrantAccess::ReadOnly,
        )
        .unwrap_err();
        assert!(refusal(&err).contains("calendar sharing"), "{err:?}");

        let calendars_only = MockServer::builder()
            .without_capability(CAPABILITY_CONTACTS)
            .without_capability(CAPABILITY_PRINCIPALS)
            .start();
        {
            let state = calendars_only.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&calendars_only.account_id())
                .unwrap()
                .seed_calendar("Work", false);
        }
        let loaded = load(&link_to(&calendars_only)).unwrap();
        assert!(loaded.offered);
        assert_eq!(loaded.collections.len(), 1);
        assert_eq!(loaded.collections[0].kind, CollectionKind::Calendar);
    }

    #[test]
    fn directory_off_fallback_accepts_raw_id_and_refuses_email_lookup() {
        let server = MockServer::builder().disable_principal_query().start();
        let account_id = server.account_id();
        let cal_id = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_calendar("Personal", false)
        };
        let link = link_to(&server);

        assert_eq!(
            crate::delegates::io::search(&link, "bob").unwrap(),
            PrincipalSearch::QueryRefused
        );

        let err = add_share(
            &link,
            CollectionKind::Calendar,
            &cal_id,
            "bob@example.com",
            GrantAccess::ReadOnly,
        )
        .unwrap_err();
        assert!(refusal(&err).contains("Find"), "unexpected error: {err:?}");

        let loaded = add_share(
            &link,
            CollectionKind::Calendar,
            &cal_id,
            "P-manual-bob",
            GrantAccess::ReadOnly,
        )
        .unwrap();
        assert_eq!(
            loaded.collections[0].shares,
            vec![ShareEntry {
                principal_id: Id::new("P-manual-bob"),
                access: ShareAccess::ReadOnly,
            }]
        );
        assert!(!loaded.labels.contains_key(&Id::new("P-manual-bob")));
    }
}
