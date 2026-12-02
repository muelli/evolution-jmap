// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Pure Rust model for per-collection address book and calendar sharing.

use std::collections::{BTreeMap, BTreeSet};

use jmap_proto::Id;
use jmap_proto::calendars::{Calendar, CalendarRights};
use jmap_proto::contacts::{AddressBook, AddressBookRights};

use crate::delegation::{AddressBookDelegationLevel, CalendarDelegationLevel};

/// The kind of JMAP collection being shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CollectionKind {
    AddressBook,
    Calendar,
}

/// Stable identifier for one collection across reloads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CollectionKey {
    pub kind: CollectionKind,
    pub id: Id,
}

/// The access level chosen when granting or changing a share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GrantAccess {
    ReadOnly,
    ReadWrite,
}

impl GrantAccess {
    /// Maps this choice to the single-calendar delegation level used for
    /// `Calendar/set` `shareWith` patches.
    pub fn calendar_level(self) -> CalendarDelegationLevel {
        match self {
            Self::ReadOnly => CalendarDelegationLevel::Reviewer,
            Self::ReadWrite => CalendarDelegationLevel::Editor,
        }
    }

    /// Maps this choice to the single-book delegation level used for
    /// `AddressBook/set` `shareWith` patches.
    pub fn address_book_level(self) -> AddressBookDelegationLevel {
        match self {
            Self::ReadOnly => AddressBookDelegationLevel::Reviewer,
            Self::ReadWrite => AddressBookDelegationLevel::Author,
        }
    }
}

/// The effective access level read back from a server `shareWith` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ShareAccess {
    ReadOnly,
    ReadWrite,
    FreeBusyOnly,
    Other,
}

impl ShareAccess {
    /// Classifies an existing calendar `shareWith` grant for display.
    pub fn from_calendar_rights(rights: &CalendarRights) -> Self {
        if rights.is_writable() {
            Self::ReadWrite
        } else if rights.may_read_items == Some(true) {
            Self::ReadOnly
        } else if rights.may_read_free_busy == Some(true) {
            Self::FreeBusyOnly
        } else {
            Self::Other
        }
    }

    /// Classifies an existing address book `shareWith` grant for display.
    pub fn from_address_book_rights(rights: &AddressBookRights) -> Self {
        if rights.may_write == Some(true) {
            Self::ReadWrite
        } else if rights.may_read == Some(true) {
            Self::ReadOnly
        } else {
            Self::Other
        }
    }

    /// The initial choice for the Change dialog when editing this entry.
    pub fn default_grant(self) -> GrantAccess {
        match self {
            Self::ReadWrite => GrantAccess::ReadWrite,
            Self::ReadOnly | Self::FreeBusyOnly | Self::Other => GrantAccess::ReadOnly,
        }
    }
}

/// One principal entry in a collection's `shareWith` map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareEntry {
    pub principal_id: Id,
    pub access: ShareAccess,
}

/// One JMAP address book or calendar and its current shares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedCollection {
    pub kind: CollectionKind,
    pub id: Id,
    pub name: String,
    pub may_share: bool,
    pub shares: Vec<ShareEntry>,
}

impl SharedCollection {
    /// Stable key identifying this collection across reloads.
    pub fn key(&self) -> CollectionKey {
        CollectionKey {
            kind: self.kind,
            id: self.id.clone(),
        }
    }
}

/// Normalizes a collection display name, falling back to its ID when blank.
fn collection_name(name: &str, id: &Id) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        id.as_str().to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Builds the sorted list of shareable address books and calendars from server
/// responses.
pub fn build_collections(
    address_books: &[AddressBook],
    calendars: &[Calendar],
) -> Vec<SharedCollection> {
    let mut collections = Vec::with_capacity(address_books.len() + calendars.len());

    for book in address_books {
        let Some(id) = book.id.clone() else {
            continue;
        };
        let mut shares: Vec<ShareEntry> = book
            .share_with
            .iter()
            .flatten()
            .map(|(principal_id, rights)| ShareEntry {
                principal_id: principal_id.clone(),
                access: ShareAccess::from_address_book_rights(rights),
            })
            .collect();
        shares.sort_by(|a, b| a.principal_id.cmp(&b.principal_id));
        let may_share = book
            .my_rights
            .as_ref()
            .and_then(|rights| rights.may_share)
            .unwrap_or(true);
        let name = collection_name(&book.name, &id);
        collections.push(SharedCollection {
            kind: CollectionKind::AddressBook,
            id,
            name,
            may_share,
            shares,
        });
    }

    for calendar in calendars {
        let Some(id) = calendar.id.clone() else {
            continue;
        };
        let mut shares: Vec<ShareEntry> = calendar
            .share_with
            .iter()
            .flatten()
            .map(|(principal_id, rights)| ShareEntry {
                principal_id: principal_id.clone(),
                access: ShareAccess::from_calendar_rights(rights),
            })
            .collect();
        shares.sort_by(|a, b| a.principal_id.cmp(&b.principal_id));
        let may_share = calendar
            .my_rights
            .as_ref()
            .and_then(|rights| rights.may_share)
            .unwrap_or(true);
        let name = collection_name(&calendar.name, &id);
        collections.push(SharedCollection {
            kind: CollectionKind::Calendar,
            id,
            name,
            may_share,
            shares,
        });
    }

    collections.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    collections
}

/// Returns every distinct principal ID referenced in any collection's
/// `shareWith` map, sorted deterministically.
pub fn unique_principal_ids(collections: &[SharedCollection]) -> Vec<Id> {
    let ids: BTreeSet<Id> = collections
        .iter()
        .flat_map(|collection| collection.shares.iter())
        .map(|entry| entry.principal_id.clone())
        .collect();
    ids.into_iter().collect()
}

/// Returns the resolved label for `principal_id`, or its raw ID when no label
/// is available.
pub fn display_principal<'a>(principal_id: &'a Id, labels: &'a BTreeMap<Id, String>) -> &'a str {
    labels
        .get(principal_id)
        .map(String::as_str)
        .unwrap_or_else(|| principal_id.as_str())
}

/// Picks the collection index to select after a load or write, preserving
/// `preferred` when it still exists.
pub fn selected_index_for(
    collections: &[SharedCollection],
    preferred: Option<&CollectionKey>,
) -> Option<usize> {
    if collections.is_empty() {
        return None;
    }
    if let Some(key) = preferred
        && let Some(index) = collections.iter().position(|c| c.key() == *key)
    {
        return Some(index);
    }
    Some(0)
}

/// Whether the user can add a share on `collection`.
pub fn can_add_share(collection: Option<&SharedCollection>, has_link: bool, offline: bool) -> bool {
    has_link && !offline && collection.is_some_and(|c| c.may_share)
}

/// Whether the user can change or remove `selected_row` on `collection`.
pub fn can_edit_row(
    collection: Option<&SharedCollection>,
    selected_row: Option<usize>,
    has_link: bool,
    offline: bool,
) -> bool {
    can_add_share(collection, has_link, offline)
        && selected_row.is_some_and(|row| collection.is_some_and(|c| row < c.shares.len()))
}

/// Whether the Add dialog's person field contains a non-blank value.
pub fn is_valid_person_input(text: &str) -> bool {
    !text.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use jmap_proto::Id;
    use jmap_proto::calendars::{Calendar, CalendarRights};
    use jmap_proto::contacts::{AddressBook, AddressBookRights};

    use super::*;

    #[test]
    fn grant_access_maps_to_expected_rights_levels() {
        assert_eq!(
            GrantAccess::ReadOnly.calendar_level(),
            CalendarDelegationLevel::Reviewer
        );
        assert_eq!(
            GrantAccess::ReadWrite.calendar_level(),
            CalendarDelegationLevel::Editor
        );
        assert_eq!(
            GrantAccess::ReadOnly.address_book_level(),
            AddressBookDelegationLevel::Reviewer
        );
        assert_eq!(
            GrantAccess::ReadWrite.address_book_level(),
            AddressBookDelegationLevel::Author
        );
    }

    #[test]
    fn share_access_classifies_calendar_and_book_rights() {
        assert_eq!(
            ShareAccess::from_calendar_rights(&CalendarRights::read_only()),
            ShareAccess::ReadOnly
        );
        assert_eq!(
            ShareAccess::from_calendar_rights(
                &CalendarRights::read_only().with_may_write_own(true)
            ),
            ShareAccess::ReadWrite
        );
        assert_eq!(
            ShareAccess::from_calendar_rights(
                &CalendarRights::read_only().with_may_write_all(true)
            ),
            ShareAccess::ReadWrite
        );
        assert_eq!(
            ShareAccess::from_calendar_rights(
                &CalendarRights::default().with_may_read_free_busy(true)
            ),
            ShareAccess::FreeBusyOnly
        );
        assert_eq!(
            ShareAccess::from_calendar_rights(&CalendarRights::default()),
            ShareAccess::Other
        );

        assert_eq!(
            ShareAccess::from_address_book_rights(&AddressBookRights::read_only()),
            ShareAccess::ReadOnly
        );
        assert_eq!(
            ShareAccess::from_address_book_rights(
                &AddressBookRights::read_only().with_may_write(true)
            ),
            ShareAccess::ReadWrite
        );
        assert_eq!(
            ShareAccess::from_address_book_rights(&AddressBookRights::default()),
            ShareAccess::Other
        );

        assert_eq!(ShareAccess::ReadOnly.default_grant(), GrantAccess::ReadOnly);
        assert_eq!(
            ShareAccess::ReadWrite.default_grant(),
            GrantAccess::ReadWrite
        );
        assert_eq!(
            ShareAccess::FreeBusyOnly.default_grant(),
            GrantAccess::ReadOnly
        );
        assert_eq!(ShareAccess::Other.default_grant(), GrantAccess::ReadOnly);
    }

    #[test]
    fn build_collections_sorts_books_then_calendars_and_reads_shares() {
        let mut book_a = AddressBook::new("Work");
        book_a.id = Some(Id::new("ab-2"));
        book_a.my_rights = Some(AddressBookRights::all());
        book_a.share_with = Some(BTreeMap::from([
            (Id::new("P-carol"), AddressBookRights::read_only()),
            (
                Id::new("P-bob"),
                AddressBookRights::read_only().with_may_write(true),
            ),
        ]));

        let mut book_b = AddressBook::new("Personal");
        book_b.id = Some(Id::new("ab-1"));
        book_b.my_rights = Some(AddressBookRights::read_only().with_may_share(false));

        let mut cal = Calendar::new("Team");
        cal.id = Some(Id::new("cal-1"));
        cal.share_with = Some(BTreeMap::from([(
            Id::new("P-bob"),
            CalendarRights::read_only(),
        )]));

        let mut blank_cal = Calendar::new("   ");
        blank_cal.id = Some(Id::new("cal-blank"));

        let collections = build_collections(&[book_a, book_b], &[cal, blank_cal]);

        assert_eq!(collections.len(), 4);
        assert_eq!(collections[0].kind, CollectionKind::AddressBook);
        assert_eq!(collections[0].name, "Personal");
        assert!(!collections[0].may_share);

        assert_eq!(collections[1].kind, CollectionKind::AddressBook);
        assert_eq!(collections[1].name, "Work");
        assert!(collections[1].may_share);
        assert_eq!(
            collections[1].shares,
            vec![
                ShareEntry {
                    principal_id: Id::new("P-bob"),
                    access: ShareAccess::ReadWrite,
                },
                ShareEntry {
                    principal_id: Id::new("P-carol"),
                    access: ShareAccess::ReadOnly,
                },
            ]
        );

        assert_eq!(collections[2].kind, CollectionKind::Calendar);
        assert_eq!(collections[2].name, "cal-blank");
        assert!(collections[2].may_share);

        assert_eq!(collections[3].kind, CollectionKind::Calendar);
        assert_eq!(collections[3].name, "Team");
        assert!(collections[3].may_share);
        assert_eq!(
            collections[3].shares,
            vec![ShareEntry {
                principal_id: Id::new("P-bob"),
                access: ShareAccess::ReadOnly,
            }]
        );

        assert_eq!(
            unique_principal_ids(&collections),
            vec![Id::new("P-bob"), Id::new("P-carol")]
        );
    }

    #[test]
    fn selection_display_and_sensitivity_predicates_behave_consistently() {
        let collections = vec![
            SharedCollection {
                kind: CollectionKind::AddressBook,
                id: Id::new("ab-1"),
                name: "Personal".to_string(),
                may_share: true,
                shares: vec![ShareEntry {
                    principal_id: Id::new("P-bob"),
                    access: ShareAccess::ReadOnly,
                }],
            },
            SharedCollection {
                kind: CollectionKind::Calendar,
                id: Id::new("cal-1"),
                name: "ReadOnly".to_string(),
                may_share: false,
                shares: vec![],
            },
        ];

        assert_eq!(
            selected_index_for(&collections, Some(&collections[1].key())),
            Some(1)
        );
        assert_eq!(
            selected_index_for(
                &collections,
                Some(&CollectionKey {
                    kind: CollectionKind::Calendar,
                    id: Id::new("gone"),
                })
            ),
            Some(0)
        );
        assert_eq!(selected_index_for(&[], None), None);

        let labels = BTreeMap::from([(Id::new("P-bob"), "Bob <bob@example.com>".to_string())]);
        assert_eq!(
            display_principal(&Id::new("P-bob"), &labels),
            "Bob <bob@example.com>"
        );
        assert_eq!(display_principal(&Id::new("P-raw"), &labels), "P-raw");

        assert!(can_add_share(Some(&collections[0]), true, false));
        assert!(!can_add_share(Some(&collections[0]), true, true));
        assert!(!can_add_share(Some(&collections[1]), true, false));
        assert!(can_edit_row(Some(&collections[0]), Some(0), true, false));
        assert!(!can_edit_row(Some(&collections[0]), Some(1), true, false));
        assert!(!can_edit_row(Some(&collections[0]), None, true, false));
        assert!(is_valid_person_input("bob@example.com"));
        assert!(!is_valid_person_input("   "));
    }
}
