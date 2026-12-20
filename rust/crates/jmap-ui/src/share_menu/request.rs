// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The decision and the hand-over behind "Share…" on a collection.
//!
//! The context menu reads the clicked source and makes a [`ShareRequest`].
//! The account editor gives no way to name a page or an item. Thus the menu
//! puts the request in [`with_pending`] while it opens the editor, and the
//! Sharing page of that account takes it in [`take_for`]. The editor builds
//! its pages synchronously in the signal emission, so the request never
//! outlives the emission.

use std::cell::RefCell;

use jmap_mail_sync::{FolderTree, is_synthetic_folder_id};
use jmap_proto::Id;

use crate::sharing::model::{CollectionKey, CollectionKind};

/// A request to open the Sharing page of one account on one collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRequest {
    /// The uid of the collection source of the account.
    pub collection_uid: String,
    /// The collection to select in "Item to share".
    pub key: CollectionKey,
}

/// The request for a child source of a collection account, or `None` if
/// "Share…" does not apply to it.
///
/// `backend_name` is the backend of the address book or calendar extension.
/// `identity` is `[Resource] Identity`. `parent` is the uid of the collection
/// source. A collection of another account has the identity
/// `<accountId>/<collectionId>`, and the account cannot share it.
/// `may_share` is `myRights.mayShare` of the collection. If it is `false`,
/// there is no request.
pub fn share_request(
    kind: CollectionKind,
    backend_name: Option<&str>,
    identity: Option<&str>,
    parent: Option<&str>,
    may_share: bool,
) -> Option<ShareRequest> {
    if !may_share || backend_name != jmap_backend_core::BACKEND_NAME.to_str().ok() {
        return None;
    }
    let identity = identity.filter(|id| !id.is_empty() && !id.contains('/'))?;
    let parent = parent.filter(|uid| !uid.is_empty())?;
    Some(ShareRequest {
        collection_uid: parent.to_owned(),
        key: CollectionKey {
            kind,
            id: Id::new(identity),
        },
    })
}

/// The request for the mail folder at the Camel path `path` of a JMAP store,
/// or `None` if "Share…" does not apply to it.
///
/// `folders` is the folder tree that the store holds. `parent` is the uid of
/// the collection source of the mail account. A folder of a shared account
/// and the headings above the shared folders are not folders of the account.
/// A folder with `mayShare: false` gets no request. An absent `mayShare`
/// gives a request, as on the Sharing page.
pub fn mail_folder_request(
    folders: &FolderTree,
    path: &str,
    parent: Option<&str>,
) -> Option<ShareRequest> {
    let parent = parent.filter(|uid| !uid.is_empty())?;
    let folder = folders.find(path)?;
    if folder.account_id.is_some()
        || is_synthetic_folder_id(&folder.id)
        || folder.may_share == Some(false)
    {
        return None;
    }
    Some(ShareRequest {
        collection_uid: parent.to_owned(),
        key: CollectionKey {
            kind: CollectionKind::MailFolder,
            id: folder.id.clone(),
        },
    })
}

thread_local! {
    static PENDING: RefCell<Option<ShareRequest>> = const { RefCell::new(None) };
}

/// Clears the pending request when the emission ends, also on a panic.
struct ClearPending;

impl Drop for ClearPending {
    fn drop(&mut self) {
        PENDING.with(|pending| pending.borrow_mut().take());
    }
}

/// Runs `open` with `request` pending, and clears the request after it.
pub fn with_pending<R>(request: ShareRequest, open: impl FnOnce() -> R) -> R {
    PENDING.with(|pending| *pending.borrow_mut() = Some(request));
    let _clear = ClearPending;
    open()
}

/// Takes the pending request if it is for the account with the collection
/// source `collection_uid`. A request for another account stays pending.
pub fn take_for(collection_uid: &str) -> Option<CollectionKey> {
    PENDING.with(|pending| {
        let mut pending = pending.borrow_mut();
        if pending.as_ref()?.collection_uid != collection_uid {
            return None;
        }
        pending.take().map(|request| request.key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: &str) -> ShareRequest {
        ShareRequest {
            collection_uid: "collection-1".to_owned(),
            key: CollectionKey {
                kind: CollectionKind::AddressBook,
                id: Id::new(id),
            },
        }
    }

    #[test]
    fn an_own_jmap_address_book_gives_a_request_for_its_collection() {
        assert_eq!(
            share_request(
                CollectionKind::AddressBook,
                Some("jmap"),
                Some("AB1"),
                Some("collection-1"),
                true,
            ),
            Some(request("AB1"))
        );
    }

    #[test]
    fn a_collection_the_user_may_not_share_gives_no_request() {
        for kind in [CollectionKind::AddressBook, CollectionKind::Calendar] {
            assert_eq!(
                share_request(kind, Some("jmap"), Some("AB1"), Some("collection-1"), false),
                None,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn other_sources_give_no_request() {
        let kind = CollectionKind::AddressBook;
        let cases = [
            (
                "another backend",
                Some("carddav"),
                Some("AB1"),
                Some("collection-1"),
            ),
            ("no backend", None, Some("AB1"), Some("collection-1")),
            (
                "a shared book",
                Some("jmap"),
                Some("A2/AB1"),
                Some("collection-1"),
            ),
            (
                "a malformed identity",
                Some("jmap"),
                Some("A/B/C"),
                Some("collection-1"),
            ),
            ("no identity", Some("jmap"), None, Some("collection-1")),
            (
                "an empty identity",
                Some("jmap"),
                Some(""),
                Some("collection-1"),
            ),
            ("no collection", Some("jmap"), Some("AB1"), None),
            ("an empty parent", Some("jmap"), Some("AB1"), Some("")),
        ];
        for (case, backend, identity, parent) in cases {
            assert_eq!(
                share_request(kind, backend, identity, parent, true),
                None,
                "{case}"
            );
        }
    }

    fn folders() -> FolderTree {
        use jmap_mail_sync::SharedMailAccount;
        use jmap_proto::mail::{Mailbox, MailboxRights};

        let own = FolderTree::from_mailboxes(&[
            Mailbox::new("Inbox").with_id("M-inbox"),
            Mailbox::new("Projects")
                .with_id("M-projects")
                .with_parent_id("M-inbox"),
            Mailbox::new("Kept")
                .with_id("M-kept")
                .with_my_rights(MailboxRights::new().with_may_share(false)),
        ])
        .expect("own tree");
        let shared = FolderTree::from_mailboxes(&[Mailbox::new("Team").with_id("M-team")])
            .expect("shared tree");
        own.merge_shared(&[(
            SharedMailAccount {
                id: Id::new("A-bob"),
                name: "Bob".to_owned(),
                read_only: false,
            },
            shared,
        )])
    }

    #[test]
    fn an_own_mail_folder_gives_a_request_for_its_mailbox() {
        let folders = folders();
        for (path, id) in [("Inbox", "M-inbox"), ("Inbox/Projects", "M-projects")] {
            assert_eq!(
                mail_folder_request(&folders, path, Some("collection-1")),
                Some(ShareRequest {
                    collection_uid: "collection-1".to_owned(),
                    key: CollectionKey {
                        kind: CollectionKind::MailFolder,
                        id: Id::new(id),
                    },
                }),
                "{path}"
            );
        }
    }

    #[test]
    fn other_mail_folders_give_no_request() {
        let folders = folders();
        let paths: Vec<String> = folders.iter().map(|folder| folder.path.clone()).collect();
        assert!(paths.contains(&"Shared/Bob/Team".to_owned()), "{paths:?}");
        for (case, path, parent) in [
            ("a shared folder", "Shared/Bob/Team", Some("collection-1")),
            ("the owner heading", "Shared/Bob", Some("collection-1")),
            ("the shared root", "Shared", Some("collection-1")),
            ("a folder without mayShare", "Kept", Some("collection-1")),
            ("an unknown path", "Archive", Some("collection-1")),
            ("no collection", "Inbox", None),
            ("an empty parent", "Inbox", Some("")),
        ] {
            assert_eq!(mail_folder_request(&folders, path, parent), None, "{case}");
        }
    }

    #[test]
    fn the_page_of_the_account_takes_the_request_during_the_emission_only() {
        let taken = with_pending(request("AB1"), || {
            assert_eq!(take_for("collection-2"), None, "another account took it");
            let first = take_for("collection-1");
            assert_eq!(take_for("collection-1"), None, "taken twice");
            first
        });
        assert_eq!(taken, Some(request("AB1").key));

        with_pending(request("AB1"), || ());
        assert_eq!(
            take_for("collection-1"),
            None,
            "the request outlived the emission"
        );
    }
}
