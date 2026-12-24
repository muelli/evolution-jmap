// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure Rust model for per-collection mail folder, address book and calendar sharing.

use std::collections::{BTreeMap, BTreeSet};

use jmap_collection_sync::resources::{shown_plain_name, tell_names_apart};
use jmap_mail_sync::folder::{FolderInfo, FolderTree};
use jmap_proto::Id;
use jmap_proto::calendars::{Calendar, CalendarRights};
use jmap_proto::contacts::{AddressBook, AddressBookRights};
use jmap_proto::mail::{Mailbox, MailboxRights};

use crate::unicode::composed;

use crate::delegation::{AddressBookDelegationLevel, CalendarDelegationLevel, MailDelegationLevel};

/// The kind of JMAP collection being shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CollectionKind {
    AddressBook,
    Calendar,
    MailFolder,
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

    /// Maps this choice to the delegation level used for `Mailbox/set`
    /// `shareWith` patches.
    pub fn mail_level(self) -> MailDelegationLevel {
        match self {
            Self::ReadOnly => MailDelegationLevel::Reviewer,
            Self::ReadWrite => MailDelegationLevel::Editor,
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

    /// Classifies an existing mailbox `shareWith` grant for display.
    pub fn from_mailbox_rights(rights: &MailboxRights) -> Self {
        match MailDelegationLevel::from_rights(rights) {
            MailDelegationLevel::Editor | MailDelegationLevel::Author => Self::ReadWrite,
            MailDelegationLevel::Reviewer => Self::ReadOnly,
            MailDelegationLevel::None => Self::Other,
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

/// One JMAP mail folder, address book or calendar and its current shares.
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

/// The folder paths of `mailboxes`, as `Parent/Child`; empty if the list does not form a tree.
/// Each part of a path is the shown name of its own folder.
fn mail_folder_paths(mailboxes: &[Mailbox]) -> BTreeMap<Id, String> {
    let mut paths = BTreeMap::new();
    let Ok(tree) = FolderTree::from_mailboxes(mailboxes) else {
        return paths;
    };
    let shown = |folder: &FolderInfo| shown_plain_name(&folder.display_name, &folder.id);
    let mut pending: Vec<(&FolderInfo, String)> = tree
        .roots()
        .iter()
        .map(|folder| (folder, shown(folder)))
        .collect();
    while let Some((folder, path)) = pending.pop() {
        for child in &folder.children {
            pending.push((child, format!("{path}/{}", shown(child))));
        }
        paths.insert(folder.id.clone(), path);
    }
    paths
}

/// Builds the sorted list of shareable address books, calendars and mail
/// folders from server responses.
pub fn build_collections(
    address_books: &[AddressBook],
    calendars: &[Calendar],
    mailboxes: &[Mailbox],
) -> Vec<SharedCollection> {
    let mut collections =
        Vec::with_capacity(address_books.len() + calendars.len() + mailboxes.len());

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
        let name = shown_plain_name(&book.name, &id);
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
        let name = shown_plain_name(&calendar.name, &id);
        collections.push(SharedCollection {
            kind: CollectionKind::Calendar,
            id,
            name,
            may_share,
            shares,
        });
    }

    let paths = mail_folder_paths(mailboxes);
    for mailbox in mailboxes {
        let Some(id) = mailbox.id.clone() else {
            continue;
        };
        let mut shares: Vec<ShareEntry> = mailbox
            .share_with
            .iter()
            .flatten()
            .map(|(principal_id, rights)| ShareEntry {
                principal_id: principal_id.clone(),
                access: ShareAccess::from_mailbox_rights(rights),
            })
            .collect();
        shares.sort_by(|a, b| a.principal_id.cmp(&b.principal_id));
        let may_share = mailbox
            .my_rights
            .as_ref()
            .and_then(|rights| rights.may_share)
            .unwrap_or(true);
        let name = match paths.get(&id) {
            Some(path) => path.clone(),
            None => shown_plain_name(&mailbox.name, &id),
        };
        collections.push(SharedCollection {
            kind: CollectionKind::MailFolder,
            id,
            name,
            may_share,
            shares,
        });
    }

    tell_names_apart(&mut collections, composed, |c| (c.kind, &c.id, &mut c.name));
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
    use jmap_proto::mail::{Mailbox, MailboxRights, role};

    use super::*;

    #[test]
    fn a_name_with_nothing_visible_shows_the_id() {
        for name in ["\u{200b}", "\u{202e}", "\u{2800}", "\u{e0061}"] {
            let mut book = AddressBook::new(name);
            book.id = Some(Id::new("AB1"));
            let mut folder = Mailbox::new(name);
            folder.id = Some(Id::new("M1"));
            let collections = build_collections(&[book], &[], &[folder]);
            assert_eq!(collections[0].name, "AB1", "{name:?}");
            assert_eq!(collections[1].name, "M1", "{name:?}");
        }
    }

    #[test]
    fn a_child_folder_with_nothing_visible_in_its_name_shows_its_own_id() {
        let parent = Mailbox::new("Work").with_id("P");
        let first = Mailbox::new("\u{200b}").with_id("M1").with_parent_id("P");
        let second = Mailbox::new("\u{202e}").with_id("M2").with_parent_id("P");
        let blank_parent = Mailbox::new("\u{2800}").with_id("Q");
        let child = Mailbox::new("Old").with_id("M3").with_parent_id("Q");
        let collections =
            build_collections(&[], &[], &[parent, first, second, blank_parent, child]);
        let name = |id: &str| {
            collections
                .iter()
                .find(|c| c.id.as_str() == id)
                .map(|c| c.name.as_str())
        };
        assert_eq!(name("M1"), Some("Work/M1"));
        assert_eq!(name("M2"), Some("Work/M2"));
        assert_eq!(name("M3"), Some("Q/Old"));
    }

    #[test]
    fn a_child_folder_with_a_leading_space_stays_distinct_from_its_sibling() {
        let parent = Mailbox::new("Work").with_id("P");
        let plain = Mailbox::new("Old").with_id("A").with_parent_id("P");
        let spaced = Mailbox::new(" Old").with_id("B").with_parent_id("P");
        let collections = build_collections(&[], &[], &[parent, plain, spaced]);
        let name = |id: &str| {
            collections
                .iter()
                .find(|c| c.id.as_str() == id)
                .map(|c| c.name.as_str())
        };
        assert_ne!(name("A"), name("B"));
        assert_eq!(name("A"), Some("Work/Old"));
        assert_eq!(name("B"), Some("Work/ Old"));
    }

    #[test]
    fn two_rows_of_one_kind_with_the_same_text_show_their_ids() {
        let parent = Mailbox::new("Work").with_id("P");
        let child = Mailbox::new("Old").with_id("M2").with_parent_id("P");
        let slash_root = Mailbox::new("Work/Old").with_id("M1");
        let pre_tagged = Mailbox::new("Work/Old (M1)").with_id("M3");
        let blank_child = Mailbox::new("\u{200b}").with_id("M4").with_parent_id("P");
        let id_named_child = Mailbox::new("M4").with_id("M5").with_parent_id("P");
        let trailing_space = Mailbox::new("Old ").with_id("M6").with_parent_id("P");
        let invisible_suffix = Mailbox::new("Old\u{200b}")
            .with_id("M7")
            .with_parent_id("P");

        let mut book = AddressBook::new("Team");
        book.id = Some(Id::new("AB1"));
        let mut cal_one = Calendar::new("Team");
        cal_one.id = Some(Id::new("C1"));
        let mut cal_two = Calendar::new("Team");
        cal_two.id = Some(Id::new("C2"));

        let collections = build_collections(
            &[book],
            &[cal_one, cal_two],
            &[
                parent,
                child,
                slash_root,
                pre_tagged,
                blank_child,
                id_named_child,
                trailing_space,
                invisible_suffix,
            ],
        );
        let name = |id: &str| {
            collections
                .iter()
                .find(|c| c.id.as_str() == id)
                .map(|c| c.name.as_str())
        };

        assert_eq!(name("AB1"), Some("Team"));
        assert_eq!(name("C1"), Some("Team (C1)"));
        assert_eq!(name("C2"), Some("Team (C2)"));
        assert_eq!(name("M1"), Some("Work/Old (M1)"));
        assert_eq!(name("M2"), Some("Work/Old (M2)"));
        assert_eq!(name("M3"), Some("Work/Old (M1) (M3)"));
        assert_eq!(name("M4"), Some("Work/M4 (M4)"));
        assert_eq!(name("M5"), Some("Work/M4 (M5)"));
        assert_eq!(name("M6"), Some("Work/Old  (M6)"));
        assert_eq!(name("M7"), Some("Work/Old\u{200b} (M7)"));

        let unique_labels: BTreeSet<(CollectionKind, &str)> = collections
            .iter()
            .map(|c| (c.kind, c.name.as_str()))
            .collect();
        assert_eq!(unique_labels.len(), collections.len());
    }

    #[test]
    fn folders_that_differ_only_by_an_invisible_character_show_their_ids() {
        for invisible in [
            "\u{200d}",
            "\u{200c}",
            "\u{34f}",
            "\u{fe0f}",
            "\u{180e}",
            "\u{1d173}",
            "\u{e0061}",
        ] {
            for name in [format!("Work{invisible}"), format!("Wo{invisible}rk")] {
                let rows = build_collections(
                    &[],
                    &[],
                    &[
                        Mailbox::new("Work").with_id("A"),
                        Mailbox::new(&name).with_id("B"),
                    ],
                );
                let shown: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
                assert_eq!(shown, ["Work (A)", &format!("{name} (B)")], "{name:?}");
            }
        }
    }

    #[test]
    fn folders_with_an_accent_in_one_or_two_characters_show_their_ids() {
        for name in ["Cafe\u{301}", "Cafe\u{200d}\u{301}"] {
            let rows = build_collections(
                &[],
                &[],
                &[
                    Mailbox::new("Caf\u{e9}").with_id("A"),
                    Mailbox::new(name).with_id("B"),
                    Mailbox::new("Cafe").with_id("C"),
                ],
            );
            let mut shown: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
            shown.sort_unstable();
            let mut expected = ["Cafe", "Caf\u{e9} (A)", &format!("{name} (B)")];
            expected.sort_unstable();
            assert_eq!(shown, expected, "{name:?}");
        }
    }

    #[test]
    fn a_joiner_in_a_unique_name_stays_and_adds_no_id() {
        for name in [
            "\u{1f469}\u{200d}\u{1f4bb} team",
            "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}\u{627}\u{647}\u{645}",
            "\u{2764}\u{fe0f}",
        ] {
            let rows = build_collections(
                &[],
                &[],
                &[
                    Mailbox::new(name).with_id("A"),
                    Mailbox::new("Work").with_id("B"),
                ],
            );
            let row = rows.iter().find(|row| row.id.as_str() == "A").unwrap();
            assert_eq!(row.name, name);
        }
    }

    #[test]
    fn a_bidi_control_in_a_name_does_not_reach_the_shown_name() {
        let mut book = AddressBook::new("Bo\u{202e}ok");
        book.id = Some(Id::new("AB1"));
        let mut calendar = Calendar::new("\u{2067}Team\u{2069}");
        calendar.id = Some(Id::new("C1"));
        let parent = Mailbox::new("Work\u{202e}").with_id("P");
        let child = Mailbox::new("Old\u{200f}\nNew")
            .with_id("M1")
            .with_parent_id("P");
        let collections = build_collections(&[book], &[calendar], &[parent, child]);
        let name = |id: &str| {
            collections
                .iter()
                .find(|c| c.id.as_str() == id)
                .map(|c| c.name.as_str())
        };
        assert_eq!(name("AB1"), Some("Book"));
        assert_eq!(name("C1"), Some("Team"));
        assert_eq!(name("P"), Some("Work"));
        assert_eq!(name("M1"), Some("Work/OldNew"));
    }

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

        let collections = build_collections(&[book_a, book_b], &[cal, blank_cal], &[]);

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
    fn mail_folders_come_after_calendars_with_their_paths_and_shares() {
        let inbox = Mailbox::new("Inbox")
            .with_id("M-inbox")
            .with_role(role::INBOX);
        let projects = Mailbox::new("Projects")
            .with_id("M-projects")
            .with_parent_id("M-inbox")
            .with_share_with(BTreeMap::from([
                (Id::new("P-carol"), MailboxRights::read_only()),
                (
                    Id::new("P-bob"),
                    GrantAccess::ReadWrite.mail_level().to_rights().unwrap(),
                ),
            ]));
        let archive = Mailbox::new("Archive")
            .with_id("M-archive")
            .with_my_rights(MailboxRights::read_only().with_may_share(false));
        let mut cal = Calendar::new("Team");
        cal.id = Some(Id::new("cal-1"));

        let collections = build_collections(&[], &[cal], &[projects, inbox, archive]);

        let names: Vec<(CollectionKind, &str)> = collections
            .iter()
            .map(|c| (c.kind, c.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                (CollectionKind::Calendar, "Team"),
                (CollectionKind::MailFolder, "Archive"),
                (CollectionKind::MailFolder, "Inbox"),
                (CollectionKind::MailFolder, "Inbox/Projects"),
            ]
        );
        assert!(!collections[1].may_share);
        assert!(collections[2].may_share);
        assert_eq!(
            collections[3].shares,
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
    }

    #[test]
    fn mail_grants_map_to_mailbox_rights_and_back() {
        let read_only = GrantAccess::ReadOnly.mail_level().to_rights().unwrap();
        let read_write = GrantAccess::ReadWrite.mail_level().to_rights().unwrap();
        assert_eq!(read_only.may_read_items, Some(true));
        assert_ne!(read_only.may_add_items, Some(true));
        assert_eq!(read_write.may_add_items, Some(true));
        assert_eq!(read_write.may_remove_items, Some(true));
        assert_eq!(
            ShareAccess::from_mailbox_rights(&read_only),
            ShareAccess::ReadOnly
        );
        assert_eq!(
            ShareAccess::from_mailbox_rights(&read_write),
            ShareAccess::ReadWrite
        );
        assert_eq!(
            ShareAccess::from_mailbox_rights(&MailboxRights::default()),
            ShareAccess::Other
        );
    }

    #[test]
    fn a_mail_folder_list_that_is_no_tree_keeps_the_plain_names() {
        let unnamed = Mailbox::new("").with_id("M-unnamed");
        let work = Mailbox::new("Work")
            .with_id("M-work")
            .with_parent_id("M-unnamed");

        let collections = build_collections(&[], &[], &[unnamed, work]);

        let names: Vec<&str> = collections.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["M-unnamed", "Work"]);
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
