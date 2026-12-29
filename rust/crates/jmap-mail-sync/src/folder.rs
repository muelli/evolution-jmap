// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The folder tree: a `Mailbox/get` result in the form that `CamelStore` uses.

use std::collections::{BTreeMap, BTreeSet};

use jmap_proto::Id;
use jmap_proto::State;
use jmap_proto::mail::{Mailbox, role};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;
use crate::path::{SEPARATOR, encode_component, join};
use crate::shared::SharedMailAccount;

/// The path of the synthetic root [`FolderTree::merge_shared`] adds.
const SHARED_ROOT_PATH: &str = "Shared";

/// Whether `id` names a synthetic folder [`FolderTree::merge_shared`] adds:
/// the "Shared" root, or an owner heading below it.
///
/// Neither is a real mailbox. The id routes to no account and no server has
/// ever heard of it (ROADMAP item 179(b), finding F2: a real Evolution sent
/// one to a real JMAP server and got back `invalidArguments: invalid JMAP
/// ID`). A caller that is about to ask the server about a mailbox id must
/// check this first and treat a match as an always-empty folder that never
/// changes.
pub fn is_synthetic_folder_id(id: &Id) -> bool {
    let id = id.as_str();
    id == "shared-root" || id.starts_with("shared-owner:")
}

/// The maximum depth of a `parentId` chain. A deeper mailbox becomes
/// top-level.
///
/// The build and the walk are iterative, but a [`FolderInfo`] owns a
/// `Vec<FolderInfo>`, so drop glue (and the derived `Clone` and `PartialEq`)
/// recurses once per level. The server selects the `parentId`s. A chain of
/// some tens of thousands of mailboxes overflows the stack and aborts the
/// process, without `unsafe` code. In Camel, that process serves all the mail
/// accounts of the user.
///
/// A deep mailbox becomes top-level, as a mailbox in a `parentId` loop does,
/// so no mailbox is lost. Real mail stores do not go near this depth.
pub const MAX_DEPTH: usize = 64;

/// The purpose of a folder for Evolution.
///
/// Only the roles that this crate uses. The other roles of the RFC 8457
/// registry (`\Important`, `\Flagged`, …) are views, not folder types of
/// Camel, so they become plain folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FolderRole {
    Inbox,
    Drafts,
    Sent,
    Trash,
    Junk,
    Archive,
}

impl FolderRole {
    /// The role that a JMAP `role` value names, if this crate uses it.
    ///
    /// The comparison ignores case, although RFC 8621 §2 requires lower
    /// case. Thus the inbox of a server that sends `Inbox` is still the inbox
    /// in Evolution.
    pub fn from_jmap(role: &str) -> Option<Self> {
        match role.to_ascii_lowercase().as_str() {
            role::INBOX => Some(Self::Inbox),
            role::DRAFTS => Some(Self::Drafts),
            role::SENT => Some(Self::Sent),
            role::TRASH => Some(Self::Trash),
            role::JUNK => Some(Self::Junk),
            role::ARCHIVE => Some(Self::Archive),
            _ => None,
        }
    }

    /// The JMAP `role` value, in the lower case that RFC 8621 §2 requires.
    ///
    /// The inverse of [`from_jmap`](Self::from_jmap). Error messages use it
    /// when the account has no mailbox with a role that Camel asks for (for
    /// example, trash or junk).
    pub fn as_jmap(self) -> &'static str {
        match self {
            Self::Inbox => role::INBOX,
            Self::Drafts => role::DRAFTS,
            Self::Sent => role::SENT,
            Self::Trash => role::TRASH,
            Self::Junk => role::JUNK,
            Self::Archive => role::ARCHIVE,
        }
    }
}

/// One folder, with its subfolders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderInfo {
    /// The JMAP mailbox id: the filter of each `Email/query`.
    pub id: Id,
    /// The Camel path and the key of the folder: the encoded names of the
    /// ancestors and of this folder, as `path.rs` describes.
    pub path: String,
    /// The mailbox name without changes, as the user sees it.
    pub display_name: String,
    pub role: Option<FolderRole>,
    /// The number of messages in the folder and the number of unread
    /// messages. Camel uses 32 bits for these.
    pub total: u32,
    pub unread: u32,
    pub subscribed: bool,
    /// `Mailbox.myRights.mayAddItems` (RFC 8621 §2): the right to file a
    /// message into this mailbox.
    ///
    /// `None` when the server said nothing about it. Treat `None` as
    /// allowed: most servers omit `myRights` for a mailbox the caller owns,
    /// and reading that silence as a refusal would mark every ordinary
    /// folder of every account read-only.
    pub may_add_items: Option<bool>,
    /// `Mailbox.myRights.mayRemoveItems` (RFC 8621 §2): the right to take a
    /// message out of this mailbox. `None` is read the same as for
    /// [`Self::may_add_items`].
    #[serde(default)]
    pub may_remove_items: Option<bool>,
    /// `Mailbox.myRights.maySetSeen` (RFC 8621 §2): the right to mark a
    /// message in this mailbox seen or unseen. `None` is read the same as
    /// for [`Self::may_add_items`].
    #[serde(default)]
    pub may_set_seen: Option<bool>,
    /// `Mailbox.myRights.maySetKeywords` (RFC 8621 §2): the right to set any
    /// other keyword on a message in this mailbox. `None` is read the same
    /// as for [`Self::may_add_items`].
    #[serde(default)]
    pub may_set_keywords: Option<bool>,
    /// `Mailbox.myRights.mayShare` (draft-ietf-jmap-mail-sharing §2): the right to change the
    /// `shareWith` of this mailbox. `None` is read the same as for
    /// [`Self::may_add_items`].
    #[serde(default)]
    pub may_share: Option<bool>,
    /// The account this folder belongs to, if not the account that the
    /// enclosing `MailSync`/`CamelJmapStore` is itself configured for.
    ///
    /// `None` for an ordinary folder of the store's own account: the
    /// common case, and every folder [`FolderTree::from_mailboxes`] builds.
    /// [`FolderTree::merge_shared`] sets `Some` on each folder of a shared
    /// account's subtree, so [`FolderTree::owning_account`] can tell a
    /// caller which account to address for that mailbox (ROADMAP item
    /// 163's next slice: routing folder, message and flag operations to
    /// the owning account, not only building the merged tree).
    ///
    /// `#[serde(default)]` lets an on-disk cache written before this field
    /// existed (`folder_tree_to_json`) still deserialise, as a tree with no
    /// shared folders, rather than being discarded as unreadable.
    #[serde(default)]
    pub account_id: Option<Id>,
    pub children: Vec<FolderInfo>,
}

/// How a new listing differs from the held one, in the terms of the folder
/// signals of Camel. [`FolderTree::change_to`] makes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderListChange {
    /// The same folders at the same paths. Counts can differ.
    Same,
    /// New folders, destroyed folders, renamed or moved folders and
    /// subscription changes. Each folder has its own signal, and the other
    /// rows stay as they are.
    Delta(FolderDelta),
    /// A folder has a new role, the sibling order changed, or a rename comes
    /// with a change that one `folder-renamed` signal cannot tell.
    /// Camel must get the full list again.
    Reshaped,
}

/// A folder that has a new name or a new parent, for one `folder-renamed`
/// signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRename {
    /// The path of the folder in the old listing.
    pub old_path: String,
    /// The folder as the new listing has it, with all its subfolders.
    /// Evolution gets the old path of each subfolder from `old_path`.
    pub folder: FolderInfo,
}

/// The folders of a [`FolderListChange::Delta`]. Each folder has no children,
/// except the folder of a [`FolderRename`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderDelta {
    /// Destroyed folders, as the old listing has them. Children come before
    /// their parents.
    pub destroyed: Vec<FolderInfo>,
    /// New folders. Parents come before their children.
    pub created: Vec<FolderInfo>,
    /// Folders with only a new subscription. Each has the new value.
    pub resubscribed: Vec<FolderInfo>,
    /// Folders with a new name or a new parent. No folder is in the subtree
    /// of another.
    pub renamed: Vec<FolderRename>,
}

impl FolderInfo {
    /// A copy of the folder without its children.
    fn leaf(&self) -> Self {
        Self {
            id: self.id.clone(),
            path: self.path.clone(),
            display_name: self.display_name.clone(),
            role: self.role,
            total: self.total,
            unread: self.unread,
            subscribed: self.subscribed,
            may_add_items: self.may_add_items,
            may_remove_items: self.may_remove_items,
            may_set_seen: self.may_set_seen,
            may_set_keywords: self.may_set_keywords,
            may_share: self.may_share,
            account_id: self.account_id.clone(),
            children: Vec::new(),
        }
    }

    /// The identity of the folder in a merged tree.
    fn key(&self) -> FolderKey<'_> {
        (self.account_id.as_ref(), &self.id)
    }
}

/// All mailboxes of an account, as a forest.
///
/// JMAP has no root mailbox, so the top-level mailboxes are siblings.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FolderTree {
    roots: Vec<FolderInfo>,
    /// The server and account whose ids the tree holds, as the caller names
    /// them. `None` in a file from a version that did not store it.
    #[serde(default)]
    origin: Option<String>,
}

/// A validated mailbox and its id.
struct Node<'a> {
    mailbox: &'a Mailbox,
    id: &'a Id,
}

impl FolderTree {
    /// Records the server and account that gave the tree.
    pub fn with_origin(self, origin: String) -> Self {
        Self {
            origin: Some(origin),
            ..self
        }
    }

    /// The server and account that gave the tree, if [`Self::with_origin`] recorded them.
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    /// Build the tree from a `Mailbox/get` list.
    ///
    /// The list comes from the server without changes. Thus most of this
    /// function handles input that a correct server does not send: a
    /// `parentId` of a mailbox that is not in the list, or a `parentId` loop.
    /// Such a mailbox becomes top-level, so no mailbox is lost and nothing
    /// hangs. A mailbox without an id or name, or a duplicate id, is an error.
    pub fn from_mailboxes(mailboxes: &[Mailbox]) -> Result<Self, SyncError> {
        let mut nodes = Vec::with_capacity(mailboxes.len());
        for mailbox in mailboxes {
            let id = mailbox.id.as_ref().ok_or_else(|| {
                SyncError::protocol("Mailbox/get returned a mailbox without an id")
            })?;
            if mailbox.name.is_empty() {
                return Err(SyncError::protocol(format!(
                    "Mailbox/get returned mailbox {id} without a name"
                )));
            }
            nodes.push(Node { mailbox, id });
        }

        // Sibling order, which is also the order of role claims and of the
        // walk. RFC 8621 §2 sorts by sortOrder, then name. The id breaks a
        // tie, so the result does not depend on the order of the reply.
        nodes.sort_by(|left, right| {
            left.sort_order()
                .cmp(&right.sort_order())
                .then_with(|| left.mailbox.name.cmp(&right.mailbox.name))
                .then_with(|| left.id.cmp(right.id))
        });

        let mut index_of: BTreeMap<&Id, usize> = BTreeMap::new();
        for (index, node) in nodes.iter().enumerate() {
            if index_of.insert(node.id, index).is_some() {
                return Err(SyncError::protocol(format!(
                    "Mailbox/get returned mailbox {} twice",
                    node.id
                )));
            }
        }

        // A parent that is not in the list is no parent: the mailbox becomes
        // top-level. A mailbox that is its own parent is a cycle of one, and
        // `walk` cuts it.
        let mut parent: Vec<Option<usize>> = nodes
            .iter()
            .map(|node| {
                node.mailbox
                    .parent_id
                    .as_ref()
                    .and_then(|parent_id| index_of.get(parent_id).copied())
            })
            .collect();

        let roles = Self::claim_roles(&nodes);

        let mut children: Vec<Vec<usize>> = nodes.iter().map(|_| Vec::new()).collect();
        let mut roots: Vec<usize> = Vec::new();
        for index in 0..nodes.len() {
            match parent[index] {
                Some(parent) => children[parent].push(index),
                None => roots.push(index),
            }
        }

        let order = Self::walk(&mut parent, &mut children, &roots);
        let paths = Self::paths(&nodes, &parent, &order);
        Ok(Self {
            origin: None,
            roots: Self::assemble(&nodes, &parent, &roles, &paths, &order),
        })
    }

    /// Merges other accounts' mail into this tree, the shape evolution-ews
    /// and stock IMAP both use for a foreign mailbox (`notes/
    /// SHARED-MAILBOXES-2026-10-30.md` section 4, Option 1): one extra,
    /// always-present "Shared" root, one child per shared account named for
    /// its owner, that account's own folders moved below it unchanged
    /// otherwise.
    ///
    /// `shared` pairs each account [`crate::shared_mail_accounts`] found
    /// with the `FolderTree` that account's own `MailSync` already builds.
    /// An empty `shared` returns `self` unchanged: no "Shared" root appears
    /// unless at least one account shares mail.
    ///
    /// A merged folder keeps the mailbox id and role its own account's
    /// listing gave it, so [`FolderTree::by_id`] still finds it by that id.
    /// [`FolderTree::find`] then searches the whole merged tree, including
    /// shared accounts, which is correct: a user clicks a path under
    /// `Shared/<owner>` the same as any other. [`FolderTree::role`] excludes
    /// a folder this function stamped with `account_id`, so it still answers
    /// only for the store's own account, not a shared one.
    ///
    /// An account whose [`SharedMailAccount::read_only`] is true gets
    /// `may_add_items`, `may_remove_items`, `may_set_seen` and
    /// `may_set_keywords` all `Some(false)` on every one of its folders, even one whose own
    /// `myRights` said otherwise: the account-level restriction cannot be
    /// looser than the share itself.
    ///
    /// Every merged folder also gets `subscribed: true`, regardless of
    /// `isSubscribed`. That flag is per grantee and starts false for a new
    /// share, and nothing in Evolution can set it; honouring it would hide
    /// every share.
    pub fn merge_shared(mut self, shared: &[(SharedMailAccount, FolderTree)]) -> Self {
        if shared.is_empty() {
            return self;
        }

        // A personal mailbox named "Shared" already took this path: give the
        // synthetic root a disambiguated one instead, the same `%23` marker
        // `paths` uses for a duplicate sibling name (no encoded name ever
        // contains `%23`, because the encoding escapes `%`).
        let shared_root_path = if self.roots.iter().any(|root| root.path == SHARED_ROOT_PATH) {
            format!("{SHARED_ROOT_PATH}%23shared-root")
        } else {
            SHARED_ROOT_PATH.to_owned()
        };

        let mut owner_paths: BTreeSet<String> = BTreeSet::new();
        let owners = shared
            .iter()
            .map(|(account, tree)| {
                let mut path = join(Some(&shared_root_path), &encode_component(&account.name));
                if owner_paths.contains(&path) {
                    path = format!("{path}%23{}", encode_component(account.id.as_str()));
                }
                owner_paths.insert(path.clone());

                let mut children = tree.roots.clone();
                for child in &mut children {
                    if account.read_only {
                        lock_read_only(child);
                    }
                    stamp_account(child, &account.id);
                    force_visible(child);
                    let component = child
                        .path
                        .rsplit(SEPARATOR)
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    let below = join(Some(&path), &component);
                    repath(child, below);
                }
                FolderInfo {
                    id: Id::new(format!("shared-owner:{}", account.id)),
                    path,
                    display_name: account.name.clone(),
                    role: None,
                    total: 0,
                    unread: 0,
                    subscribed: true,
                    may_add_items: Some(false),
                    may_remove_items: Some(false),
                    may_set_seen: Some(false),
                    may_set_keywords: Some(false),
                    may_share: Some(false),
                    // Not a real mailbox: no operation can ever address this
                    // synthetic id, so it names no account to route to.
                    account_id: None,
                    children,
                }
            })
            .collect();

        self.roots.push(FolderInfo {
            id: Id::new("shared-root"),
            path: shared_root_path,
            display_name: "Shared".to_owned(),
            role: None,
            total: 0,
            unread: 0,
            subscribed: true,
            may_add_items: Some(false),
            may_remove_items: Some(false),
            may_set_seen: Some(false),
            may_set_keywords: Some(false),
            may_share: Some(false),
            account_id: None,
            children: owners,
        });
        self
    }

    /// The top-level folders of the account, in sibling order.
    pub fn roots(&self) -> &[FolderInfo] {
        &self.roots
    }

    /// All folders, depth first, each parent before its children.
    pub fn iter(&self) -> impl Iterator<Item = &FolderInfo> {
        Iter {
            stack: self.roots.iter().rev().collect(),
        }
    }

    /// Whether `self` and `other` have the same folders at the same paths,
    /// with the same names, roles and subscriptions. This ignores `total` and
    /// `unread`.
    ///
    /// A pushed `Mailbox` state change does not tell which mailbox or property
    /// changed, and a new message changes the state as a create or a rename
    /// does. The refresh of the open folder sends counts to Camel, so a caller
    /// uses this to decide whether the folder list of Camel is out of date.
    pub fn same_shape(&self, other: &Self) -> bool {
        same_shape(&self.roots, &other.roots)
    }

    /// The change from `self` to `after`, in the terms of the folder signals.
    ///
    /// A folder is the same folder if it has the same account and mailbox id.
    /// A mailbox id is unique in one account only. A rename or a move is one
    /// [`FolderRename`] for the top folder that changed. Its subtree must
    /// keep the same folders, names and subscriptions, because Evolution
    /// gets the old path of each subfolder from the old path of that folder.
    /// A rename of a subtree with no subscribed folder, before and after, has
    /// no signal: the tree of a subscribable store has no row for it.
    /// Other changes give [`FolderListChange::Reshaped`].
    pub fn change_to(&self, after: &Self) -> FolderListChange {
        if self.same_shape(after) {
            return FolderListChange::Same;
        }
        let before: BTreeMap<FolderKey<'_>, &FolderInfo> =
            self.iter().map(|folder| (folder.key(), folder)).collect();
        let mut delta = FolderDelta::default();
        let mut hidden_rename = false;
        // Depth first, so the subtree of a rename comes right after it.
        // Iterative for the reason that `Iter` gives.
        let mut stack: Vec<&FolderInfo> = after.roots.iter().rev().collect();
        while let Some(folder) = stack.pop() {
            match before.get(&folder.key()) {
                None => delta.created.push(folder.leaf()),
                Some(old) if old.role != folder.role => return FolderListChange::Reshaped,
                Some(old) if old.path != folder.path || old.display_name != folder.display_name => {
                    if !has_row(old) && !has_row(folder) {
                        // No row changes, so no signal. The subtree stays hidden.
                        hidden_rename = true;
                        continue;
                    }
                    if !same_subtree(old, folder) {
                        return FolderListChange::Reshaped;
                    }
                    delta.renamed.push(FolderRename {
                        old_path: old.path.clone(),
                        folder: folder.clone(),
                    });
                    // The rename carries the subtree.
                    continue;
                }
                Some(old) if old.subscribed != folder.subscribed => {
                    delta.resubscribed.push(folder.leaf());
                }
                Some(_) => {}
            }
            stack.extend(folder.children.iter().rev());
        }
        // A new folder at an old path finds the old row there, because new
        // folders come before renames. A second renamed folder finds it too, and
        // Evolution then removes its row and adds none.
        let takes_an_old_path = (delta.created.iter())
            .chain(delta.renamed.iter().map(|rename| &rename.folder))
            .any(|folder| {
                delta.renamed.iter().any(|rename| {
                    rename.folder.key() != folder.key()
                        && is_at_or_under(&folder.path, &rename.old_path)
                })
            });
        if takes_an_old_path {
            return FolderListChange::Reshaped;
        }
        let kept: BTreeSet<FolderKey<'_>> = after.iter().map(FolderInfo::key).collect();
        delta.destroyed = self
            .iter()
            .filter(|folder| !kept.contains(&folder.key()))
            .map(FolderInfo::leaf)
            .collect();
        // The pre-order reversed puts each child before its parent.
        delta.destroyed.reverse();
        if delta == FolderDelta::default() {
            // Only hidden folders changed, so no row changed.
            if hidden_rename && same_rows(&self.roots, &after.roots) {
                return FolderListChange::Same;
            }
            // No folder changed, so only the sibling order did.
            return FolderListChange::Reshaped;
        }
        FolderListChange::Delta(delta)
    }

    /// The folder at a Camel path, if the account has one.
    pub fn find(&self, path: &str) -> Option<&FolderInfo> {
        self.iter().find(|folder| folder.path == path)
    }

    /// The folders that the account can share, depth first.
    ///
    /// A folder of a shared account and the headings above the shared
    /// folders are not folders of the account. A folder with `mayShare:
    /// false` is not shareable. An absent `mayShare` allows sharing, as on
    /// the Sharing page.
    pub fn shareable(&self) -> impl Iterator<Item = &FolderInfo> {
        self.iter().filter(|folder| {
            folder.account_id.is_none()
                && !is_synthetic_folder_id(&folder.id)
                && folder.may_share != Some(false)
        })
    }

    /// The folder with a mailbox id, if the account has one.
    ///
    /// By id, not by path. [`set_subscribed`](Self::set_subscribed) uses the
    /// same key for the same reason: the caller names a mailbox, not a place
    /// in the tree.
    ///
    /// Mailbox ids are unique inside one account only, so after
    /// [`Self::merge_shared`] two accounts can share an id and this answers
    /// with the first match in tree order, which is not always the caller's
    /// account. [`Self::by_id_in_account`] is the scoped version; use it
    /// whenever the caller already knows which account it means.
    pub fn by_id(&self, id: &Id) -> Option<&FolderInfo> {
        self.iter().find(|folder| folder.id == *id)
    }

    /// The folder with a mailbox id, in one account.
    ///
    /// `owner` is `None` for the store's own account and `Some` for a shared
    /// account [`Self::merge_shared`] merged in, matching
    /// [`FolderInfo::account_id`]. Unlike [`Self::by_id`], an id that exists
    /// in a different account than `owner` is not a match: a caller that
    /// already knows the account a mailbox id belongs to (the folder Camel
    /// opened, which carries its own owner) uses this to avoid answering
    /// with another account's folder of the same id.
    pub fn by_id_in_account(&self, id: &Id, owner: Option<&Id>) -> Option<&FolderInfo> {
        self.iter()
            .find(|folder| folder.id == *id && folder.account_id.as_ref() == owner)
    }

    /// The account that owns the mailbox `id`, if it is not the store's own
    /// account.
    ///
    /// `None` both for an id this tree does not have and for an ordinary
    /// folder of the store's own account: a caller that routes a folder,
    /// message or flag operation (ROADMAP item 163's next slice) treats
    /// `None` as "use the account this `MailSync` already addresses", and
    /// `Some` as "address this account instead, over the same client".
    pub fn owning_account(&self, id: &Id) -> Option<&Id> {
        self.by_id(id)?.account_id.as_ref()
    }

    /// The folder with a role, if a mailbox of the account has that role.
    ///
    /// Callers use it for the inbox, trash and junk lookups of Camel, and for
    /// the Sent and Drafts folders. The lookup examines the full tree:
    /// RFC 8621 §2 does not limit `role` to the top level, and an inbox under
    /// a parent folder is usual.
    ///
    /// It reads the role that `claim_roles` assigned, not the `role` property
    /// of the mailbox. `claim_roles` gives a role to the first claimant only,
    /// so this result agrees with the folder types of the listing.
    ///
    /// Only the store's own account answers: a folder [`FolderTree::merge_
    /// shared`] stamped with `account_id` never does, even when the store's
    /// own account has no mailbox with that role. Reading a shared account's
    /// role here would file or expunge the user's own mail into a mailbox
    /// another principal owns.
    pub fn role(&self, role: FolderRole) -> Option<&FolderInfo> {
        self.iter()
            .find(|folder| folder.role == Some(role) && folder.account_id.is_none())
    }

    /// The folder with a role, in a shared account's own part of the tree.
    ///
    /// [`Self::role`] answers only for the store's own account, by design
    /// (S13-3 above). A write that must land in `account`'s own trash or
    /// junk, not the store's own, needs this instead: a caller that
    /// resolves a mailbox's owner with [`Self::owning_account`] and finds
    /// that it is shared uses this to find that same account's trash
    /// (ROADMAP item 179(d), `trash_message`), rather than the store's own
    /// trash or no trash at all.
    pub fn shared_role(&self, account: &Id, role: FolderRole) -> Option<&FolderInfo> {
        self.iter()
            .find(|folder| folder.role == Some(role) && folder.account_id.as_ref() == Some(account))
    }

    /// Sets the subscription of a mailbox. Returns `false` if the tree does not
    /// have the mailbox.
    ///
    /// The server accepted the write, so the caller knows the new value. A new
    /// listing is not necessary. The edits below exist for the same reason.
    ///
    /// The key is the mailbox id, not the path: paths are an invention of this
    /// crate, and the path changes if a parent gets a new name.
    pub fn set_subscribed(&mut self, id: &Id, subscribed: bool) -> bool {
        let mut stack: Vec<&mut FolderInfo> = self.roots.iter_mut().collect();
        while let Some(folder) = stack.pop() {
            if folder.id == *id {
                folder.subscribed = subscribed;
                return true;
            }
            stack.extend(folder.children.iter_mut());
        }
        false
    }

    /// Adds a new folder of the account. Returns `false` if the tree has no
    /// parent for it.
    ///
    /// The server confirmed the folder, so a new listing is not necessary.
    /// Without this, the store cannot open the folder that it just gave to
    /// Evolution.
    ///
    /// The position comes from the path of the folder: the path is the parent
    /// path, a separator and one encoded component (see `paths`). A component
    /// cannot contain the separator, so the last separator splits the path.
    /// There is no parent argument that can disagree with the path.
    ///
    /// If no folder has the parent path, this inserts nothing. A folder at the
    /// top level of an account that has it at a different position is worse
    /// than no folder until the next listing.
    ///
    /// A sibling with the same path (and its subtree) is removed. The tree can
    /// still hold a mailbox that another client deleted, and a create can use
    /// its name again. Of the two, keep the folder that the server confirmed.
    pub fn insert(&mut self, folder: FolderInfo) -> bool {
        let siblings = match folder.path.rsplit_once(SEPARATOR) {
            Some((parent, _)) => match self.find_mut(parent) {
                Some(parent) => &mut parent.children,
                None => return false,
            },
            None => &mut self.roots,
        };

        siblings.retain(|sibling| sibling.path != folder.path);
        siblings.push(folder);
        true
    }

    /// Moves a folder to its new path. Returns `false` if the tree cannot put
    /// the folder there.
    ///
    /// The path of a folder is its position, so this also changes the paths
    /// of all folders below it. A remove and an insert cannot do that without
    /// a new listing.
    ///
    /// A rename and a move are one operation, because Camel gives one new path
    /// and does not tell which part changed.
    ///
    /// `display_name` is an argument because this crate has no decoder for
    /// the encoded last component. The caller has the name that it sent to
    /// the server, which is the name of the next listing.
    ///
    /// The new parent comes from the new path, as in [`insert`](Self::insert),
    /// with the same refusals: if no folder has the parent path, nothing
    /// moves, and a folder at the destination path is removed. A move into
    /// the subtree of the folder is also refused. The server refuses it too,
    /// and the tree has no position for the subtree after that move.
    pub fn rename(&mut self, id: &Id, path: &str, display_name: &str) -> bool {
        let Some(from) = self.iter().find(|folder| folder.id == *id) else {
            return false;
        };
        let from = from.path.clone();

        // Do the checks before the folder leaves the tree. Otherwise a refused
        // folder is lost.
        if let Some((parent, _)) = path.rsplit_once(SEPARATOR)
            && (within(parent, &from) || self.find(parent).is_none())
        {
            return false;
        }

        let Some(mut folder) = self.take(id) else {
            return false;
        };
        folder.display_name = display_name.to_owned();
        repath(&mut folder, path.to_owned());

        // The destination parent existed before `take`, and `take` removed only
        // this folder, which is not an ancestor of the destination. Thus
        // `insert` does not refuse. If it does, the folder stays out of the
        // tree until the next listing, as `insert` does for a missing parent.
        self.insert(folder)
    }

    /// Removes a folder from the tree. Returns `false` if the tree does not
    /// have it.
    ///
    /// The key is the mailbox id, as in [`set_subscribed`](Self::set_subscribed).
    ///
    /// This also removes the subtree. RFC 8621 §2.5 makes the server refuse to
    /// destroy a mailbox with children, so after a successful destroy the
    /// server had no children of it. Children in this tree are mailboxes that
    /// another client removed, and their parent path is now invalid.
    pub fn remove(&mut self, id: &Id) -> bool {
        self.take(id).is_some()
    }

    /// Removes a folder and returns it. [`rename`](Self::rename) uses it to
    /// move a subtree.
    fn take(&mut self, id: &Id) -> Option<FolderInfo> {
        let mut stack: Vec<&mut Vec<FolderInfo>> = vec![&mut self.roots];
        while let Some(siblings) = stack.pop() {
            if let Some(index) = siblings.iter().position(|folder| folder.id == *id) {
                return Some(siblings.remove(index));
            }
            stack.extend(siblings.iter_mut().map(|folder| &mut folder.children));
        }
        None
    }

    /// The folder at a Camel path, for an edit. The read-only version is
    /// [`find`](Self::find). This one is private: a `&mut FolderInfo` lets the
    /// caller change a path or an id, which is the structure of the tree.
    fn find_mut(&mut self, path: &str) -> Option<&mut FolderInfo> {
        let mut stack: Vec<&mut FolderInfo> = self.roots.iter_mut().collect();
        while let Some(folder) = stack.pop() {
            if folder.path == path {
                return Some(folder);
            }
            stack.extend(folder.children.iter_mut());
        }
        None
    }

    /// The number of folders of the account, at all depths.
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Give each role to the first mailbox that claims it.
    ///
    /// Two inboxes are a server error, but `camel_store_get_inbox_folder_sync`
    /// needs one answer. The order is the sort order of `nodes` (sortOrder,
    /// name, id), so the result is the same each time.
    fn claim_roles(nodes: &[Node<'_>]) -> Vec<Option<FolderRole>> {
        let mut claimed: BTreeSet<FolderRole> = BTreeSet::new();
        nodes
            .iter()
            .map(|node| {
                node.mailbox
                    .role
                    .as_deref()
                    .and_then(FolderRole::from_jmap)
                    .filter(|role| claimed.insert(*role))
            })
            .collect()
    }

    /// Depth-first pre-order of the forest. This cuts cycles.
    ///
    /// After the walk from the real roots, an unvisited mailbox is in a
    /// `parentId` loop or below one. The walk cuts the parent link of the
    /// first unvisited mailbox and walks it as a root, with its subtree and the
    /// remainder of its cycle. Each pass visits at least one more mailbox, so
    /// the loop ends. After the loop, `parent` and `children` agree with the
    /// returned order.
    ///
    /// A chain deeper than [`MAX_DEPTH`] is cut in the same way. The cut
    /// mailbox becomes a root and its subtree counts depth again from 1, so no
    /// mailbox is lost and the depth has a limit.
    fn walk(
        parent: &mut [Option<usize>],
        children: &mut [Vec<usize>],
        roots: &[usize],
    ) -> Vec<usize> {
        let mut visited = vec![false; parent.len()];
        let mut order = Vec::with_capacity(parent.len());
        let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&index| (index, 1)).collect();

        let mut cut = 0;
        loop {
            while let Some((index, depth)) = stack.pop() {
                if visited[index] {
                    continue;
                }
                let depth = if depth > MAX_DEPTH {
                    // Too deep: the mailbox becomes top-level, as in a loop.
                    if let Some(deep_parent) = parent[index].take() {
                        children[deep_parent].retain(|&child| child != index);
                    }
                    1
                } else {
                    depth
                };
                visited[index] = true;
                order.push(index);
                stack.extend(
                    children[index]
                        .iter()
                        .rev()
                        .map(|&child| (child, depth + 1)),
                );
            }
            let Some(orphan) = (cut..visited.len()).find(|&index| !visited[index]) else {
                return order;
            };
            cut = orphan + 1;
            if let Some(looping_parent) = parent[orphan].take() {
                children[looping_parent].retain(|&child| child != orphan);
            }
            stack.push((orphan, 1));
        }
    }

    /// The Camel path of each mailbox, with the indices of `nodes`.
    ///
    /// In `order`, so the path of a parent is known before its children.
    /// Distinct mailboxes get distinct paths. The encoding is injective, so
    /// only an illegal duplicate sibling name causes a collision. Then the
    /// path gets `%23` and the encoded id. No encoded name contains `%23`,
    /// because the encoding escapes `%`.
    fn paths(nodes: &[Node<'_>], parent: &[Option<usize>], order: &[usize]) -> Vec<String> {
        let mut paths = vec![String::new(); nodes.len()];
        let mut used: BTreeSet<String> = BTreeSet::new();
        for &index in order {
            let parent_path = parent[index].map(|parent| paths[parent].as_str());
            let component = encode_component(&nodes[index].mailbox.name);
            let mut path = join(parent_path, &component);
            if used.contains(&path) {
                path = join(
                    parent_path,
                    &format!(
                        "{component}%23{}",
                        encode_component(nodes[index].id.as_str())
                    ),
                );
            }
            used.insert(path.clone());
            paths[index] = path;
        }
        paths
    }

    /// Make owned [`FolderInfo`]s from the walk order.
    ///
    /// In reverse order, so the children of a folder are complete before the
    /// folder: in a pre-order, they come after it. Each list of children is
    /// then reversed again to restore sibling order.
    fn assemble(
        nodes: &[Node<'_>],
        parent: &[Option<usize>],
        roles: &[Option<FolderRole>],
        paths: &[String],
        order: &[usize],
    ) -> Vec<FolderInfo> {
        let mut built: Vec<Vec<FolderInfo>> = nodes.iter().map(|_| Vec::new()).collect();
        let mut roots: Vec<FolderInfo> = Vec::new();

        for &index in order.iter().rev() {
            let mut children = std::mem::take(&mut built[index]);
            children.reverse();
            let mailbox = nodes[index].mailbox;
            let folder = FolderInfo {
                id: nodes[index].id.clone(),
                path: paths[index].clone(),
                display_name: mailbox.name.clone(),
                role: roles[index],
                total: saturate(mailbox.total_emails),
                unread: saturate(mailbox.unread_emails),
                // A server without subscriptions sends no value. If that means
                // "not subscribed", all mail of the account is hidden.
                subscribed: mailbox.is_subscribed.unwrap_or(true),
                may_add_items: mailbox
                    .my_rights
                    .as_ref()
                    .and_then(|rights| rights.may_add_items),
                may_remove_items: mailbox
                    .my_rights
                    .as_ref()
                    .and_then(|rights| rights.may_remove_items),
                may_set_seen: mailbox
                    .my_rights
                    .as_ref()
                    .and_then(|rights| rights.may_set_seen),
                may_set_keywords: mailbox
                    .my_rights
                    .as_ref()
                    .and_then(|rights| rights.may_set_keywords),
                may_share: mailbox
                    .my_rights
                    .as_ref()
                    .and_then(|rights| rights.may_share),
                // This listing came from the account's own `Mailbox/get`;
                // `merge_shared` is what sets `Some` for a shared account.
                account_id: None,
                children,
            };
            match parent[index] {
                Some(parent) => built[parent].push(folder),
                None => roots.push(folder),
            }
        }

        roots.reverse();
        roots
    }
}

/// A folder tree and the state it answers `Mailbox/changes` with, as bytes
/// for a disk cache. See `jmap-mail::store::JmapStore::folders` (item 176(b)
/// of the roadmap): a store with no connection reads this to answer "what
/// folders are there" from the last successful listing of a previous
/// process, instead of failing outright.
///
/// Serialisation never fails: every field of [`FolderTree`] and [`State`] is
/// a string, a number, a bool or a collection of those. Deserialisation can
/// fail on a file from an older or a newer version of this crate, or one a
/// disk error corrupted; [`folder_tree_from_json`] treats that the same as a
/// missing file, not an error to report.
pub fn folder_tree_to_json(state: &State, tree: &FolderTree) -> String {
    #[derive(Serialize)]
    struct Persisted<'a> {
        state: &'a State,
        tree: &'a FolderTree,
    }
    serde_json::to_string(&Persisted { state, tree })
        .expect("a FolderTree and a State always serialise")
}

/// The inverse of [`folder_tree_to_json`]. `None` for anything that is not
/// exactly what that function wrote, including an empty or truncated file.
pub fn folder_tree_from_json(json: &str) -> Option<(State, FolderTree)> {
    #[derive(Deserialize)]
    struct Persisted {
        state: State,
        tree: FolderTree,
    }
    let persisted: Persisted = serde_json::from_str(json).ok()?;
    Some((persisted.state, persisted.tree))
}

impl Node<'_> {
    fn sort_order(&self) -> u32 {
        self.mailbox.sort_order.unwrap_or(0)
    }
}

/// Whether `path` is `ancestor` or below it.
///
/// A prefix test is sufficient, because each path is the parent path with one
/// more component. The match must include the separator: "Work" is not below
/// "Wo".
fn within(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|below| below.starts_with(SEPARATOR))
}

/// Sets `path` on a folder and makes the paths of all folders below it again.
///
/// The path of a child is the parent path and the encoded name of the child.
/// Only the last component of the old path is still correct after a move.
/// [`FolderTree::insert`] reads a path the same way.
///
/// Iterative, for the reason of [`MAX_DEPTH`]: the server selects the depth.
fn repath(folder: &mut FolderInfo, path: String) {
    let mut stack: Vec<(&mut FolderInfo, String)> = vec![(folder, path)];
    while let Some((folder, path)) = stack.pop() {
        let FolderInfo {
            path: at, children, ..
        } = folder;
        *at = path;
        for child in children.iter_mut() {
            let component = child
                .path
                .rsplit(SEPARATOR)
                .next()
                .unwrap_or_default()
                .to_owned();
            let below = join(Some(at), &component);
            stack.push((child, below));
        }
    }
}

/// Sets `may_add_items`, `may_remove_items`, `may_set_seen` and
/// `may_set_keywords` to `Some(false)` on a folder and every folder below it, for
/// [`FolderTree::merge_shared`]'s read-only accounts.
fn lock_read_only(folder: &mut FolderInfo) {
    let mut stack: Vec<&mut FolderInfo> = vec![folder];
    while let Some(folder) = stack.pop() {
        folder.may_add_items = Some(false);
        folder.may_remove_items = Some(false);
        folder.may_set_seen = Some(false);
        folder.may_set_keywords = Some(false);
        stack.extend(folder.children.iter_mut());
    }
}

/// Marks `folder` and every folder below it as belonging to `id`, for
/// [`FolderTree::owning_account`].
fn stamp_account(folder: &mut FolderInfo, id: &Id) {
    let mut stack: Vec<&mut FolderInfo> = vec![folder];
    while let Some(folder) = stack.pop() {
        folder.account_id = Some(id.clone());
        stack.extend(folder.children.iter_mut());
    }
}

/// Sets `subscribed` to `true` on a folder and every folder below it, for
/// [`FolderTree::merge_shared`].
///
/// `isSubscribed` on a shared mailbox is the grantee's own flag. It starts
/// false for a new share, and nothing in Evolution can set it. Camel's
/// `Request` hides an unsubscribed folder's children when Evolution asks
/// with `CAMEL_STORE_FOLDER_INFO_SUBSCRIBED`, so without this fix a shared
/// folder would show in the tree with no children on every new share.
fn force_visible(folder: &mut FolderInfo) {
    let mut stack: Vec<&mut FolderInfo> = vec![folder];
    while let Some(folder) = stack.pop() {
        folder.subscribed = true;
        stack.extend(folder.children.iter_mut());
    }
}

/// A JMAP count in the 32 bits of Camel. Saturating: a count that wraps to a
/// small number makes a full folder look almost empty.
fn saturate(count: Option<u64>) -> u32 {
    u32::try_from(count.unwrap_or(0)).unwrap_or(u32::MAX)
}

/// [`FolderTree::same_shape`] for two lists of siblings, recursively. The
/// sibling order of [`FolderTree::from_mailboxes`] does not use counts, so two
/// listings of the same mailboxes have the same order.
/// The identity of a folder in a merged tree: the owner account and the mailbox id.
type FolderKey<'a> = (Option<&'a Id>, &'a Id);

/// Whether a renamed folder can be one `folder-renamed` signal: the folder is
/// subscribed, and its subfolders are the same folders in the same order, with
/// the same names, roles and subscriptions, all subscribed.
fn same_subtree(old: &FolderInfo, new: &FolderInfo) -> bool {
    if !old.subscribed || !new.subscribed {
        return false;
    }
    let mut pending = vec![(&old.children, &new.children)];
    while let Some((old_children, new_children)) = pending.pop() {
        if old_children.len() != new_children.len() {
            return false;
        }
        for (old, new) in old_children.iter().zip(new_children) {
            if old.key() != new.key()
                || old.display_name != new.display_name
                || old.role != new.role
                || !old.subscribed
                || !new.subscribed
            {
                return false;
            }
            pending.push((&old.children, &new.children));
        }
    }
    true
}

/// Whether the folder tree of a subscribable store has a row for `folder`.
/// The tree shows each subscribed folder and each ancestor of one.
fn has_row(folder: &FolderInfo) -> bool {
    Iter {
        stack: vec![folder],
    }
    .any(|folder| folder.subscribed)
}

/// [`same_shape`] for the folders that have a row, see [`has_row`].
fn same_rows(left: &[FolderInfo], right: &[FolderInfo]) -> bool {
    let left: Vec<&FolderInfo> = left.iter().filter(|folder| has_row(folder)).collect();
    let right: Vec<&FolderInfo> = right.iter().filter(|folder| has_row(folder)).collect();
    left.len() == right.len()
        && left.iter().zip(&right).all(|(left, right)| {
            left.id == right.id
                && left.path == right.path
                && left.display_name == right.display_name
                && left.role == right.role
                && left.subscribed == right.subscribed
                && same_rows(&left.children, &right.children)
        })
}

/// Whether `path` is `base` or a path below it.
fn is_at_or_under(path: &str, base: &str) -> bool {
    path.strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(SEPARATOR))
}
fn same_shape(left: &[FolderInfo], right: &[FolderInfo]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(left, right)| {
            left.id == right.id
                && left.path == right.path
                && left.display_name == right.display_name
                && left.role == right.role
                && left.subscribed == right.subscribed
                && same_shape(&left.children, &right.children)
        })
}

struct Iter<'a> {
    stack: Vec<&'a FolderInfo>,
}

impl<'a> Iterator for Iter<'a> {
    type Item = &'a FolderInfo;

    fn next(&mut self) -> Option<Self::Item> {
        let folder = self.stack.pop()?;
        self.stack.extend(folder.children.iter().rev());
        Some(folder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox(id: &str, name: &str, parent: Option<&str>, total: u64, unread: u64) -> Mailbox {
        let mut mailbox = Mailbox::new(name)
            .with_id(Id::from(id))
            .with_total_emails(total)
            .with_unread_emails(unread)
            .is_subscribed(true);
        if let Some(parent) = parent {
            mailbox = mailbox.with_parent_id(Id::from(parent));
        }
        mailbox
    }

    /// A delivery changes the counts of mailboxes, and that is not a shape
    /// change. Refer to [`FolderTree::same_shape`].
    #[test]
    fn same_shape_ignores_total_and_unread() {
        let before = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();
        let after = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 4, 2)]).unwrap();

        assert!(before.same_shape(&after));
    }

    /// A new mailbox is a shape change.
    #[test]
    fn same_shape_notices_a_new_mailbox() {
        let before = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();
        let after = FolderTree::from_mailboxes(&[
            mailbox("1", "Inbox", None, 3, 1),
            mailbox("2", "Receipts", None, 0, 0),
        ])
        .unwrap();

        assert!(!before.same_shape(&after));
    }

    /// A destroyed mailbox is a shape change too.
    #[test]
    fn same_shape_notices_a_destroyed_mailbox() {
        let before = FolderTree::from_mailboxes(&[
            mailbox("1", "Inbox", None, 3, 1),
            mailbox("2", "Receipts", None, 0, 0),
        ])
        .unwrap();
        let after = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();

        assert!(!before.same_shape(&after));
    }

    /// A mailbox named with a `\r` or `\n` still gets a path `find` can look
    /// up by. `jmap-mail`'s `c_string` rewrites either character to U+FFFD
    /// when the path crosses into Camel. Before `encode_component` escaped
    /// them here too, the path
    /// `find` held never matched the one Camel echoed back.
    #[test]
    fn a_mailbox_named_with_a_control_character_has_a_path_find_can_use() {
        let tree = FolderTree::from_mailboxes(&[mailbox("1", "Inbox\r\nX", None, 0, 0)]).unwrap();

        let folder = tree
            .find("Inbox%0D%0AX")
            .expect("the escaped path is found");
        assert_eq!(folder.display_name, "Inbox\r\nX");
    }

    /// A rename changes `display_name` and `path`. Each is a shape change.
    #[test]
    fn same_shape_notices_a_rename() {
        let before = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();
        let after = FolderTree::from_mailboxes(&[mailbox("1", "Archive", None, 3, 1)]).unwrap();

        assert!(!before.same_shape(&after));
    }

    /// A move to a new parent changes `path` without touching `display_name`.
    #[test]
    fn same_shape_notices_a_move() {
        let before = FolderTree::from_mailboxes(&[
            mailbox("1", "Work", None, 0, 0),
            mailbox("2", "Personal", None, 0, 0),
            mailbox("3", "Receipts", Some("1"), 3, 1),
        ])
        .unwrap();
        let after = FolderTree::from_mailboxes(&[
            mailbox("1", "Work", None, 0, 0),
            mailbox("2", "Personal", None, 0, 0),
            mailbox("3", "Receipts", Some("2"), 3, 1),
        ])
        .unwrap();

        assert!(!before.same_shape(&after));
    }

    /// A subscription change is a shape change: Camel filters the tree on
    /// `CAMEL_STORE_FOLDER_INFO_SUBSCRIBED`.
    #[test]
    fn same_shape_notices_a_subscription_change() {
        let mut unsubscribed = mailbox("1", "Inbox", None, 3, 1);
        unsubscribed.is_subscribed = Some(false);
        let before = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();
        let after = FolderTree::from_mailboxes(&[unsubscribed]).unwrap();

        assert!(!before.same_shape(&after));
    }

    fn ids(folders: &[FolderInfo]) -> Vec<&str> {
        folders.iter().map(|folder| folder.id.as_str()).collect()
    }

    fn delta(before: &[Mailbox], after: &[Mailbox]) -> FolderDelta {
        let before = FolderTree::from_mailboxes(before).unwrap();
        let after = FolderTree::from_mailboxes(after).unwrap();
        match before.change_to(&after) {
            FolderListChange::Delta(delta) => delta,
            other => panic!("expected a delta, got {other:?}"),
        }
    }

    /// New counts only are no change for the folder list.
    #[test]
    fn change_to_ignores_total_and_unread() {
        let before = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 3, 1)]).unwrap();
        let after = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 4, 2)]).unwrap();

        assert_eq!(before.change_to(&after), FolderListChange::Same);
    }

    /// A new parent with a new child: the parent comes first, and neither
    /// carries children.
    #[test]
    fn change_to_names_new_folders_parents_first() {
        let delta = delta(
            &[mailbox("1", "Inbox", None, 0, 0)],
            &[
                mailbox("1", "Inbox", None, 0, 0),
                mailbox("2", "Work", None, 0, 0),
                mailbox("3", "Receipts", Some("2"), 0, 0),
            ],
        );

        assert_eq!(ids(&delta.created), ["2", "3"]);
        assert!(
            delta
                .created
                .iter()
                .all(|folder| folder.children.is_empty())
        );
        assert!(delta.destroyed.is_empty() && delta.resubscribed.is_empty());
    }

    /// A destroyed parent with its child: the child comes first.
    #[test]
    fn change_to_names_destroyed_folders_children_first() {
        let delta = delta(
            &[
                mailbox("1", "Inbox", None, 0, 0),
                mailbox("2", "Work", None, 0, 0),
                mailbox("3", "Receipts", Some("2"), 0, 0),
            ],
            &[mailbox("1", "Inbox", None, 0, 0)],
        );

        assert_eq!(ids(&delta.destroyed), ["3", "2"]);
        assert_eq!(delta.destroyed[0].path, "Work/Receipts");
        assert!(delta.created.is_empty() && delta.resubscribed.is_empty());
    }

    /// A subscription change names the folder with its new value.
    #[test]
    fn change_to_names_a_subscription_change() {
        let mut unsubscribed = mailbox("2", "Work", None, 0, 0);
        unsubscribed.is_subscribed = Some(false);
        let delta = delta(
            &[
                mailbox("1", "Inbox", None, 0, 0),
                mailbox("2", "Work", None, 0, 0),
            ],
            &[mailbox("1", "Inbox", None, 0, 0), unsubscribed],
        );

        assert_eq!(ids(&delta.resubscribed), ["2"]);
        assert!(!delta.resubscribed[0].subscribed);
    }

    fn renamed(delta: &FolderDelta) -> Vec<(&str, Vec<&str>)> {
        delta
            .renamed
            .iter()
            .map(|rename| {
                let paths = std::iter::once(&rename.folder)
                    .chain(rename.folder.children.iter())
                    .map(|folder| folder.path.as_str())
                    .collect();
                (rename.old_path.as_str(), paths)
            })
            .collect()
    }

    fn work_tree() -> [Mailbox; 3] {
        [
            mailbox("1", "Work", None, 0, 0),
            mailbox("2", "Personal", None, 0, 0),
            mailbox("3", "Receipts", Some("1"), 0, 0),
        ]
    }

    /// A rename is one folder with its old path and its subfolders at their
    /// new paths. Evolution changes only these rows, so the open folder
    /// stays selected.
    #[test]
    fn change_to_names_a_renamed_folder_with_its_subfolders() {
        let before = work_tree();
        let mut after = before.clone();
        after[0].name = "Plans".to_owned();

        let delta = delta(&before, &after);

        assert_eq!(renamed(&delta), [("Work", vec!["Plans", "Plans/Receipts"])]);
        assert!(delta.created.is_empty() && delta.destroyed.is_empty());
        assert!(delta.resubscribed.is_empty());
    }

    /// A move is a rename to a path under a new parent.
    #[test]
    fn change_to_names_a_moved_folder() {
        let before = work_tree();
        let mut after = before.clone();
        after[2].parent_id = Some(Id::from("2"));

        let delta = delta(&before, &after);

        assert_eq!(
            renamed(&delta),
            [("Work/Receipts", vec!["Personal/Receipts"])]
        );
    }

    /// A move beside an unrelated new folder gives both.
    #[test]
    fn change_to_names_a_move_beside_a_new_folder() {
        let before = work_tree();
        let mut after = before.to_vec();
        after[2].parent_id = Some(Id::from("2"));
        after.push(mailbox("4", "Drafts", None, 0, 0));

        let delta = delta(&before, &after);

        assert_eq!(ids(&delta.created), ["4"]);
        assert_eq!(
            renamed(&delta),
            [("Work/Receipts", vec!["Personal/Receipts"])]
        );
    }

    /// A move into a new folder: the new folder is created first, so the
    /// rename finds its parent row.
    #[test]
    fn change_to_names_a_move_into_a_new_folder() {
        let before = work_tree();
        let mut after = before.to_vec();
        after[2].parent_id = Some(Id::from("4"));
        after.push(mailbox("4", "Taxes", None, 0, 0));

        let delta = delta(&before, &after);

        assert_eq!(ids(&delta.created), ["4"]);
        assert_eq!(renamed(&delta), [("Work/Receipts", vec!["Taxes/Receipts"])]);
    }

    /// A new role, or only a new sibling order, still reshapes the list.
    #[test]
    fn change_to_reshapes_for_a_role() {
        let before = work_tree();
        let mut role_given = before.clone();
        role_given[1].role = Some(role::ARCHIVE.to_owned());

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&role_given).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Reshaped);
    }

    /// A rename whose subtree also changed cannot be one signal: Evolution
    /// gets the old path of each subfolder from the old path of the renamed
    /// folder. Each case reshapes the list.
    #[test]
    fn change_to_reshapes_when_a_renamed_subtree_also_changes() {
        let before = work_tree();
        let tree = FolderTree::from_mailboxes(&before).unwrap();

        let mut child_renamed_too = before.to_vec();
        child_renamed_too[0].name = "Plans".to_owned();
        child_renamed_too[2].name = "Bills".to_owned();

        let mut new_child = before.to_vec();
        new_child[0].name = "Plans".to_owned();
        new_child.push(mailbox("4", "Taxes", Some("1"), 0, 0));

        let mut child_gone = before.to_vec();
        child_gone[0].name = "Plans".to_owned();
        child_gone.pop();

        let mut moved_in = before.to_vec();
        moved_in[0].name = "Plans".to_owned();
        moved_in.push(mailbox("4", "Taxes", None, 0, 0));
        let mut moved_in_after = moved_in.clone();
        moved_in_after[3].parent_id = Some(Id::from("1"));
        let moved_in_tree = FolderTree::from_mailboxes(&{
            let mut base = before.to_vec();
            base.push(mailbox("4", "Taxes", None, 0, 0));
            base
        })
        .unwrap();

        let mut child_unsubscribed = before.to_vec();
        child_unsubscribed[0].name = "Plans".to_owned();
        child_unsubscribed[2].is_subscribed = Some(false);

        let mut child_role_changed = before.to_vec();
        child_role_changed[0].name = "Plans".to_owned();
        child_role_changed[2].role = Some("archive".to_owned());

        for after in [
            child_renamed_too,
            new_child,
            child_gone,
            child_unsubscribed,
            child_role_changed,
        ] {
            let after = FolderTree::from_mailboxes(&after).unwrap();
            assert_eq!(
                tree.change_to(&after),
                FolderListChange::Reshaped,
                "{after:?}"
            );
        }
        let after = FolderTree::from_mailboxes(&moved_in_after).unwrap();
        assert_eq!(moved_in_tree.change_to(&after), FolderListChange::Reshaped);
    }

    /// A subtree with no subscribed folder has no row in the folder tree.
    /// A rename of it changes no row, so it gets no signal. A stale list
    /// would build the full tree again and lose the open folder.
    #[test]
    fn change_to_gives_no_change_for_a_rename_of_an_unsubscribed_folder() {
        let mut before = work_tree();
        before[2].is_subscribed = Some(false);
        let mut after = before.clone();
        after[2].name = "Bills".to_owned();

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&after).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Same);
    }

    /// A rename of an unsubscribed folder that moves it in the sibling order
    /// changes no row either.
    #[test]
    fn change_to_gives_no_change_when_an_unsubscribed_folder_changes_its_place() {
        let mut before = work_tree();
        before[1].is_subscribed = Some(false);
        let mut after = before.clone();
        after[1].name = "Archive".to_owned();

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&after).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Same);
    }

    /// The other changes of the same push still get their signals.
    #[test]
    fn change_to_keeps_the_new_folder_next_to_a_rename_of_an_unsubscribed_folder() {
        let mut before = work_tree().to_vec();
        before[1].is_subscribed = Some(false);
        let mut after = before.clone();
        after[1].name = "Archive".to_owned();
        after.push(mailbox("4", "Travel", None, 0, 0));

        let delta = delta(&before, &after);

        assert_eq!(ids(&delta.created), ["4"]);
        assert!(delta.renamed.is_empty() && delta.destroyed.is_empty());
    }

    /// An unsubscribed folder with a subscribed subfolder is a row: the
    /// tree keeps it for the subfolder. A rename of it still reshapes the
    /// list, because Evolution would add the unsubscribed subfolders too.
    #[test]
    fn change_to_reshapes_for_a_rename_of_an_unsubscribed_folder_with_a_subscribed_subfolder() {
        let mut before = work_tree();
        before[0].is_subscribed = Some(false);
        let mut after = before.clone();
        after[0].name = "Plans".to_owned();

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&after).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Reshaped);
    }

    /// A new folder at the old path of a renamed folder reshapes the list.
    /// The new row comes before the rename, so it finds the old row there.
    #[test]
    fn change_to_reshapes_when_a_new_folder_takes_the_old_path() {
        let before = work_tree();
        let mut after = before.to_vec();
        after[1].name = "Home".to_owned();
        after.push(mailbox("4", "Personal", None, 0, 0));

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&after).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Reshaped);
    }

    /// Two folders that exchange their names, or one that takes the name that
    /// another one left, reshape the list. The order of the signals is not safe.
    #[test]
    fn change_to_reshapes_when_a_renamed_folder_takes_an_old_path() {
        let before = work_tree();
        for (first, second) in [("Personal", "Work"), ("Personal", "Home"), ("Home", "Work")] {
            let mut after = before.to_vec();
            after[0].name = first.to_owned();
            after[1].name = second.to_owned();

            let tree = FolderTree::from_mailboxes(&before).unwrap();
            let after = FolderTree::from_mailboxes(&after).unwrap();
            let change = tree.change_to(&after);
            assert_eq!(change, FolderListChange::Reshaped, "{first} {second}");
        }
    }

    /// A shared mailbox can have the id of an own mailbox. A new own folder
    /// is then still only one new folder, not a reshape.
    #[test]
    fn change_to_keeps_a_delta_when_a_shared_mailbox_has_an_own_id() {
        let with_shared = |own: &[Mailbox]| {
            let shared = FolderTree::from_mailboxes(&[mailbox("1", "Team", None, 0, 0)]).unwrap();
            FolderTree::from_mailboxes(own).unwrap().merge_shared(&[(
                SharedMailAccount {
                    id: Id::new("bob"),
                    name: "bob@example.com".to_owned(),
                    read_only: false,
                },
                shared,
            )])
        };
        let before = with_shared(&[mailbox("1", "Inbox", None, 0, 0)]);
        let after = with_shared(&[
            mailbox("1", "Inbox", None, 0, 0),
            mailbox("2", "Snoozed", None, 0, 0),
        ]);

        let FolderListChange::Delta(delta) = before.change_to(&after) else {
            panic!("a new own folder beside a shared one reshaped the list");
        };
        assert_eq!(ids(&delta.created), ["2"]);
        assert!(delta.destroyed.is_empty() && delta.resubscribed.is_empty());
    }

    /// A role change reshapes the list by itself. It must return before the
    /// walk can fold in an unrelated new folder as a mere delta.
    #[test]
    fn change_to_reshapes_for_a_role_even_with_a_new_folder_too() {
        let before = work_tree();
        let mut after = before.to_vec();
        after[1].role = Some(role::ARCHIVE.to_owned());
        after.push(mailbox("4", "Drafts", None, 0, 0));

        let tree = FolderTree::from_mailboxes(&before).unwrap();
        let after = FolderTree::from_mailboxes(&after).unwrap();
        assert_eq!(tree.change_to(&after), FolderListChange::Reshaped);
    }

    /// A rename that also unsubscribes a folder reshapes the list by
    /// itself, even when another folder has an unrelated, legitimate
    /// resubscribe the walk could otherwise fold into a plain delta.
    #[test]
    fn change_to_reshapes_for_a_rename_that_unsubscribes_with_an_unrelated_resubscribe() {
        let x = mailbox("1", "X", None, 0, 0);
        let mut y = mailbox("2", "Y", None, 0, 0);
        y.is_subscribed = Some(false);

        let before = FolderTree::from_mailboxes(&[x.clone(), y.clone()]).unwrap();

        let mut x2 = x;
        x2.name = "Renamed".to_owned();
        x2.is_subscribed = Some(false);
        let mut y2 = y;
        y2.is_subscribed = Some(true);

        let after = FolderTree::from_mailboxes(&[x2, y2]).unwrap();
        assert_eq!(before.change_to(&after), FolderListChange::Reshaped);
    }

    /// Two unsubscribed siblings swap places. Neither has a row, but the
    /// sibling order still reshapes the list.
    #[test]
    fn change_to_reshapes_a_reorder_of_two_hidden_folders() {
        let mut a = mailbox("1", "A", None, 0, 0);
        a.is_subscribed = Some(false);
        let a = a.with_sort_order(1);
        let mut b = mailbox("2", "B", None, 0, 0);
        b.is_subscribed = Some(false);
        let b = b.with_sort_order(2);

        let before = FolderTree::from_mailboxes(&[a.clone(), b.clone()]).unwrap();

        let mut a2 = a;
        a2.sort_order = Some(2);
        let mut b2 = b;
        b2.sort_order = Some(1);

        let after = FolderTree::from_mailboxes(&[a2, b2]).unwrap();
        assert_eq!(before.change_to(&after), FolderListChange::Reshaped);
    }

    /// A folder for a direct `same_rows` test: every field a caller asks
    /// for, with no server round trip.
    fn folder_info(
        id: &str,
        path: &str,
        name: &str,
        role: Option<FolderRole>,
        subscribed: bool,
        children: Vec<FolderInfo>,
    ) -> FolderInfo {
        FolderInfo {
            id: Id::from(id),
            path: path.to_owned(),
            display_name: name.to_owned(),
            role,
            total: 0,
            unread: 0,
            subscribed,
            may_add_items: None,
            may_remove_items: None,
            may_set_seen: None,
            may_set_keywords: None,
            may_share: None,
            account_id: None,
            children,
        }
    }

    /// `same_rows` compares every field. Each equality is load-bearing on
    /// its own, not just the chain's overall truth value.
    #[test]
    fn same_rows_notices_a_different_path() {
        let left = vec![folder_info("1", "A", "A", None, true, vec![])];
        let right = vec![folder_info("1", "B", "A", None, true, vec![])];

        assert!(!same_rows(&left, &right));
    }

    #[test]
    fn same_rows_notices_a_different_display_name() {
        let left = vec![folder_info("1", "A", "A", None, true, vec![])];
        let right = vec![folder_info("1", "A", "B", None, true, vec![])];

        assert!(!same_rows(&left, &right));
    }

    #[test]
    fn same_rows_notices_a_different_role() {
        let left = vec![folder_info("1", "A", "A", None, true, vec![])];
        let right = vec![folder_info(
            "1",
            "A",
            "A",
            Some(FolderRole::Archive),
            true,
            vec![],
        )];

        assert!(!same_rows(&left, &right));
    }

    /// The child stays subscribed on both sides, so the top folder has a
    /// row and stays in the compared list no matter its own subscription.
    #[test]
    fn same_rows_notices_a_different_subscription_under_a_subscribed_child() {
        let child = folder_info("2", "A/Sub", "Sub", None, true, vec![]);
        let left = vec![folder_info("1", "A", "A", None, true, vec![child.clone()])];
        let right = vec![folder_info("1", "A", "A", None, false, vec![child])];

        assert!(!same_rows(&left, &right));
    }

    #[test]
    fn same_rows_notices_a_different_child() {
        let left_child = folder_info("2", "A/Sub", "Sub", None, true, vec![]);
        let right_child = folder_info("2", "A/Sub", "Sub", Some(FolderRole::Archive), true, vec![]);
        let left = vec![folder_info("1", "A", "A", None, true, vec![left_child])];
        let right = vec![folder_info("1", "A", "A", None, true, vec![right_child])];

        assert!(!same_rows(&left, &right));
    }

    #[test]
    fn same_rows_notices_an_added_folder() {
        let left = vec![folder_info("1", "A", "A", None, true, vec![])];
        let right = vec![
            folder_info("1", "A", "A", None, true, vec![]),
            folder_info("2", "B", "B", None, true, vec![]),
        ];

        assert!(!same_rows(&left, &right));
    }

    /// An on-disk listing from before this field existed still deserialises,
    /// as a tree with no shared folders, instead of being discarded as
    /// unreadable (the `#[serde(default)]` on `FolderInfo::account_id`).
    #[test]
    fn folder_tree_from_json_reads_a_listing_with_no_account_id_field() {
        let json = serde_json::json!({
            "state": State::new("s1"),
            "tree": {
                "roots": [{
                    "id": "1",
                    "path": "Inbox",
                    "display_name": "Inbox",
                    "role": null,
                    "total": 3,
                    "unread": 1,
                    "subscribed": true,
                    "may_add_items": null,
                    "children": [],
                }],
            },
        })
        .to_string();

        let (_, tree) = folder_tree_from_json(&json).expect("an old-format listing still reads");
        assert_eq!(tree.by_id(&Id::new("1")).unwrap().account_id, None);
    }

    /// `folder_tree_to_json`/`folder_tree_from_json` round-trip an
    /// `account_id`, the same as every other field.
    #[test]
    fn folder_tree_json_round_trip_keeps_account_id() {
        let shared = FolderTree::from_mailboxes(&[mailbox("S1", "Inbox", None, 0, 0)]).unwrap();
        let tree = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 0, 0)])
            .unwrap()
            .merge_shared(&[(
                SharedMailAccount {
                    id: Id::new("bob"),
                    name: "bob@example.com".to_owned(),
                    read_only: false,
                },
                shared,
            )]);

        let json = folder_tree_to_json(&State::new("s1"), &tree);
        let (_, read_back) = folder_tree_from_json(&json).expect("a written listing reads back");

        assert_eq!(
            read_back.owning_account(&Id::new("S1")),
            Some(&Id::new("bob"))
        );
        assert_eq!(read_back.owning_account(&Id::new("1")), None);
    }

    /// An empty shared `Account.name` must still give a non-empty owner
    /// path, not the bare "Shared" root with a trailing slash. Before the
    /// fix, `encode_component("")`
    /// returned `""`, so the owner path joined it onto `SHARED_ROOT_PATH` as
    /// `"Shared/"`.
    #[test]
    fn an_empty_shared_account_name_gets_a_non_empty_owner_path() {
        let shared = FolderTree::from_mailboxes(&[mailbox("s1", "Inbox", None, 0, 0)]).unwrap();

        let tree = FolderTree::from_mailboxes(&[]).unwrap().merge_shared(&[(
            SharedMailAccount {
                id: Id::new("acc"),
                name: String::new(),
                read_only: false,
            },
            shared,
        )]);

        let owner = tree
            .iter()
            .find(|folder| folder.id == Id::new("shared-owner:acc"))
            .unwrap();
        assert!(!owner.path.ends_with(SEPARATOR));
        assert_ne!(owner.path, SHARED_ROOT_PATH);
    }

    /// A personal mailbox named "Shared" must not collide with the synthetic
    /// "Shared" root `merge_shared` adds, and two shared accounts with the
    /// same display name must not collide with each other either.
    #[test]
    fn merge_shared_dedupes_against_a_personal_shared_folder_and_duplicate_owner_names() {
        let team_a = FolderTree::from_mailboxes(&[mailbox("sa1", "Inbox", None, 0, 0)]).unwrap();
        let team_b = FolderTree::from_mailboxes(&[mailbox("sb1", "Inbox", None, 0, 0)]).unwrap();

        let tree = FolderTree::from_mailboxes(&[mailbox("1", "Shared", None, 0, 0)])
            .unwrap()
            .merge_shared(&[
                (
                    SharedMailAccount {
                        id: Id::new("acc-a"),
                        name: "Team".to_owned(),
                        read_only: false,
                    },
                    team_a,
                ),
                (
                    SharedMailAccount {
                        id: Id::new("acc-b"),
                        name: "Team".to_owned(),
                        read_only: false,
                    },
                    team_b,
                ),
            ]);

        let mut paths = Vec::new();
        for folder in tree.iter() {
            assert!(
                !paths.contains(&folder.path),
                "duplicate path: {}",
                folder.path
            );
            paths.push(folder.path.clone());
        }
        assert_eq!(tree.by_id(&Id::new("sa1")).unwrap().path, {
            let owner_a = tree
                .iter()
                .find(|folder| folder.id == Id::new("shared-owner:acc-a"))
                .unwrap();
            format!("{}/Inbox", owner_a.path)
        });
    }

    /// The rights of one mailbox cannot be more than those of its account.
    #[test]
    fn merge_shared_takes_each_write_right_from_a_read_only_account() {
        let inbox = Mailbox::new("Inbox")
            .with_id("M1")
            .with_my_rights(jmap_proto::mail::MailboxRights::all());
        let tree = FolderTree::from_mailboxes(&[]).unwrap().merge_shared(&[(
            SharedMailAccount {
                id: Id::new("bob"),
                name: "Bob".to_owned(),
                read_only: true,
            },
            FolderTree::from_mailboxes(&[inbox]).unwrap(),
        )]);

        let bob = Id::new("bob");
        let folder = tree.by_id_in_account(&Id::new("M1"), Some(&bob)).unwrap();

        for right in [
            folder.may_add_items,
            folder.may_remove_items,
            folder.may_set_seen,
            folder.may_set_keywords,
        ] {
            assert_eq!(right, Some(false));
        }
    }

    /// Confirmed live against Stalwart: a grantee's own `Mailbox/get` for a
    /// shared account returns `isSubscribed: false` by default, and nothing
    /// in Evolution can set it. Camel hides an unsubscribed folder's
    /// children from the tree whenever Evolution asks with
    /// `CAMEL_STORE_FOLDER_INFO_SUBSCRIBED`, so a merged folder must show
    /// regardless of that flag.
    #[test]
    fn merge_shared_shows_a_folder_the_grantee_never_subscribed_to() {
        let shared = FolderTree::from_mailboxes(&[
            Mailbox::new("Team Shared")
                .with_id(Id::from("t"))
                .is_subscribed(false),
            Mailbox::new("Q4")
                .with_id(Id::from("q"))
                .with_parent_id(Id::from("t"))
                .is_subscribed(false),
        ])
        .unwrap();

        let tree = FolderTree::from_mailboxes(&[]).unwrap().merge_shared(&[(
            SharedMailAccount {
                id: Id::new("bob"),
                name: "bob@example.com".to_owned(),
                read_only: false,
            },
            shared,
        )]);

        assert!(tree.by_id(&Id::new("t")).unwrap().subscribed);
        assert!(tree.by_id(&Id::new("q")).unwrap().subscribed);
    }

    /// `role` must never answer with a shared account's folder, even when
    /// the store's own account has no mailbox with that role: a caller that
    /// reads it for the account's own Trash or Junk would file or expunge
    /// the user's own mail into a mailbox
    /// another principal owns.
    #[test]
    fn role_never_answers_from_a_shared_account() {
        let own = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 0, 0)]).unwrap();
        let shared = FolderTree::from_mailboxes(&[with_role(
            mailbox("s1", "Papierkorb", None, 0, 0),
            role::TRASH,
        )])
        .unwrap();

        let tree = own.merge_shared(&[(
            SharedMailAccount {
                id: Id::new("bob"),
                name: "bob@example.com".to_owned(),
                read_only: false,
            },
            shared,
        )]);

        assert!(tree.role(FolderRole::Trash).is_none());
    }

    /// `shared_role` is `role`'s counterpart for a shared account: it finds
    /// that account's own trash, not the store's, and answers `None` for a
    /// different account or for the store's own account.
    #[test]
    fn shared_role_finds_only_the_named_accounts_folder() {
        let own = FolderTree::from_mailboxes(&[with_role(
            mailbox("1", "Trash", None, 0, 0),
            role::TRASH,
        )])
        .unwrap();
        let shared = FolderTree::from_mailboxes(&[with_role(
            mailbox("s1", "Papierkorb", None, 0, 0),
            role::TRASH,
        )])
        .unwrap();
        let bob = Id::new("bob");

        let tree = own.merge_shared(&[(
            SharedMailAccount {
                id: bob.clone(),
                name: "bob@example.com".to_owned(),
                read_only: false,
            },
            shared,
        )]);

        assert_eq!(
            tree.shared_role(&bob, FolderRole::Trash).unwrap().id,
            Id::new("s1"),
            "bob's own trash, not the store's"
        );
        assert!(
            tree.shared_role(&Id::new("nobody"), FolderRole::Trash)
                .is_none()
        );
        assert!(
            tree.shared_role(&bob, FolderRole::Junk).is_none(),
            "bob has no mailbox with that role"
        );
    }

    fn with_role(mut mailbox: Mailbox, role: &str) -> Mailbox {
        mailbox.role = Some(role.to_owned());
        mailbox
    }

    /// The synthetic ids [`FolderTree::merge_shared`] adds, and only those.
    #[test]
    fn is_synthetic_folder_id_matches_the_shared_root_and_owner_headings() {
        assert!(is_synthetic_folder_id(&Id::from("shared-root")));
        assert!(is_synthetic_folder_id(&Id::from("shared-owner:bob")));
    }

    /// An ordinary mailbox id, even one that starts with "shared", is real.
    #[test]
    fn is_synthetic_folder_id_rejects_an_ordinary_mailbox_id() {
        assert!(!is_synthetic_folder_id(&Id::from("1")));
        assert!(!is_synthetic_folder_id(&Id::from("shared-ownerbob")));
    }

    /// [`FolderTree::by_id_in_account`] matches only the named owner, unlike
    /// [`FolderTree::by_id`].
    #[test]
    fn by_id_in_account_finds_only_the_matching_owners_folder() {
        let own = FolderTree::from_mailboxes(&[mailbox("1", "Inbox", None, 0, 0)]).unwrap();
        let shared = FolderTree::from_mailboxes(&[mailbox("s1", "Inbox", None, 0, 0)]).unwrap();
        let bob = Id::new("bob");
        let tree = own.merge_shared(&[(
            SharedMailAccount {
                id: bob.clone(),
                name: "bob@example.com".to_owned(),
                read_only: false,
            },
            shared,
        )]);

        assert_eq!(
            tree.by_id_in_account(&Id::new("s1"), Some(&bob))
                .map(|folder| folder.id.clone()),
            Some(Id::new("s1"))
        );
        assert_eq!(tree.by_id_in_account(&Id::new("s1"), None), None);
        assert_eq!(tree.by_id_in_account(&Id::new("1"), Some(&bob)), None);
    }

    /// A chain deeper than [`MAX_DEPTH`] is cut: the mailbox at the cut
    /// becomes a new root, and its own subtree still hangs below it.
    #[test]
    fn a_chain_deeper_than_max_depth_becomes_top_level_at_the_cut() {
        let mailboxes: Vec<Mailbox> = (0..=MAX_DEPTH + 1)
            .map(|level| {
                let parent = (level > 0).then(|| (level - 1).to_string());
                mailbox(
                    &level.to_string(),
                    &format!("L{level}"),
                    parent.as_deref(),
                    0,
                    0,
                )
            })
            .collect();
        let tree = FolderTree::from_mailboxes(&mailboxes).unwrap();

        let cut = tree.by_id(&Id::from(MAX_DEPTH.to_string())).unwrap();
        assert_eq!(
            cut.path,
            format!("L{MAX_DEPTH}"),
            "the cut mailbox is a root"
        );

        let child = tree.by_id(&Id::from((MAX_DEPTH + 1).to_string())).unwrap();
        assert_eq!(
            child.path,
            format!("L{MAX_DEPTH}/L{}", MAX_DEPTH + 1),
            "the cut mailbox's own child still hangs below it"
        );
    }

    /// A mailbox that is its own parent is a cycle of one; `walk` cuts it
    /// into a root instead of looping or losing it.
    #[test]
    fn a_self_parenting_mailbox_becomes_a_root() {
        let mut looping = mailbox("1", "Loop", None, 0, 0);
        looping.parent_id = Some(Id::from("1"));

        let tree = FolderTree::from_mailboxes(&[looping]).unwrap();

        assert_eq!(tree.by_id(&Id::from("1")).unwrap().path, "Loop");
    }

    /// Only the own folders of the account may be shared. A folder with
    /// `mayShare: false` may not. An absent `mayShare` allows it.
    #[test]
    fn shareable_gives_the_own_folders_that_allow_sharing() {
        use jmap_proto::mail::MailboxRights;

        let own = FolderTree::from_mailboxes(&[
            mailbox("M-inbox", "Inbox", None, 0, 0),
            mailbox("M-projects", "Projects", Some("M-inbox"), 0, 0),
            mailbox("M-kept", "Kept", None, 0, 0)
                .with_my_rights(MailboxRights::new().with_may_share(false)),
        ])
        .unwrap();
        let shared = FolderTree::from_mailboxes(&[mailbox("M-team", "Team", None, 0, 0)]).unwrap();
        let tree = own.merge_shared(&[(
            SharedMailAccount {
                id: Id::from("A-bob"),
                name: "Bob".to_owned(),
                read_only: false,
            },
            shared,
        )]);
        assert!(tree.find("Shared/Bob/Team").is_some(), "no shared folder");

        let shareable: Vec<(&str, &str)> = tree
            .shareable()
            .map(|folder| (folder.path.as_str(), folder.id.as_str()))
            .collect();
        assert_eq!(
            shareable,
            [("Inbox", "M-inbox"), ("Inbox/Projects", "M-projects")]
        );
    }
}
