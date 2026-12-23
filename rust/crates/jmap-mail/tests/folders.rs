// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The folder listing a store keeps, and what Camel's flags word asks of it.
//!
//! `jmap-mail-sync` already answers two questions: what the listing contains,
//! and whether it is still current. This file tests a third thing that
//! `get_folder_info_sync` needs, which neither half provides: a place to keep
//! the answer between calls. Camel asks a store for its folder tree
//! constantly, for every folder the user clicks and every counter update. It
//! passes `CAMEL_STORE_FOLDER_INFO_REFRESH` only on the few calls that mean
//! "look again".
//!
//! The second part of the file tests another question in the vfunc's
//! arguments. The question is not whether the tree is current, but which
//! part of it the caller wants. This is the `top` the answer is rooted at,
//! and the depth `CAMEL_STORE_FOLDER_INFO_RECURSIVE` cuts it to.
//!
//! The third part tests the vfunc itself, called the way Camel calls it:
//! through the pointer in the class, not by name. This is the only test that
//! proves the two parts above are joined to each other and to the vfunc slot.
//! A `Request` built without a real `top`, or an implementation that never
//! reaches the class, would leave the store with no folders. The rest of
//! the suite would still pass.
//!
//! The fourth part tests the other direction: `get_folder_sync`, which takes a
//! path from the listing and returns the folder it names. It needs a real,
//! GObject-backed store, because this is the first vfunc that builds
//! something Camel keeps. Camel refuses to build a folder on a store it
//! cannot type-check.

mod common;

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::time::Duration;

use common::Account;
use common::sync_against;
use eds_sys::{
    CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY, CAMEL_FOLDER_IS_JUNK, CAMEL_SERVICE_ERROR_NOT_CONNECTED,
    CAMEL_STORE_ERROR_NO_FOLDER, CAMEL_STORE_FOLDER_INFO_RECURSIVE,
    CAMEL_STORE_FOLDER_INFO_REFRESH, CAMEL_STORE_FOLDER_INFO_SUBSCRIBED,
    CAMEL_STORE_FOLDER_INFO_SUBSCRIPTION_LIST, CAMEL_STORE_FOLDER_NONE,
    CAMEL_STORE_SETUP_DRAFTS_FOLDER, CAMEL_STORE_SETUP_SENT_FOLDER, CamelFolder, CamelFolderInfo,
    CamelStore, CamelStoreClass, GHashTable, camel_folder_get_flags, camel_folder_get_full_name,
    camel_folder_info_free, camel_offline_store_get_type, camel_service_error_quark,
    camel_store_can_refresh_folder, camel_store_error_quark, camel_store_get_folder_info_sync,
    camel_store_get_folder_sync, camel_store_get_inbox_folder_sync,
    camel_store_get_junk_folder_sync, camel_store_get_trash_folder_sync,
    camel_store_initial_setup_sync,
};
use glib_sys::{GError, GFALSE, GTRUE, g_hash_table_destroy, g_hash_table_lookup, gboolean};
use gobject_sys::{g_object_unref, g_type_class_peek, g_type_class_ref, g_type_class_unref};
use jmap_client::{Client, Credentials};
use jmap_mail::connect::StoreError;
use jmap_mail::folder::JmapFolder;
use jmap_mail::folder_info::FolderInfoChain;
use jmap_mail::folders::Request;
use jmap_mail::store::{JmapStore, store_type};
use jmap_mail::subscribe;
use jmap_mail_sync::{FolderInfo, FolderListChange, FolderTree, MailSync};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::{Mailbox, role};

/// No flags at all. Camel passes this when it wants the tree it was given
/// last time.
const CACHED: eds_sys::CamelStoreGetFolderInfoFlags = 0;
const REFRESH: eds_sys::CamelStoreGetFolderInfoFlags = CAMEL_STORE_FOLDER_INFO_REFRESH;
/// Every real caller in Camel and Evolution sets this flag. The only
/// exceptions are the virtual-folder paths inside
/// `camel_store_get_folder_info_sync` itself.
const RECURSIVE: eds_sys::CamelStoreGetFolderInfoFlags = CAMEL_STORE_FOLDER_INFO_RECURSIVE;
/// What Evolution's folder tree adds for a store that is `CamelSubscribable`:
/// only the folders the user ticked.
const SUBSCRIBED: eds_sys::CamelStoreGetFolderInfoFlags = CAMEL_STORE_FOLDER_INFO_SUBSCRIBED;
/// What the subscription editor asks with: every folder there is to tick.
const SUBSCRIPTION_LIST: eds_sys::CamelStoreGetFolderInfoFlags =
    CAMEL_STORE_FOLDER_INFO_SUBSCRIPTION_LIST;

/// A server with an inbox, and a store already connected to it.
fn connected() -> (MockServer, Box<JmapStore>) {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX))
    });
    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));
    (server, store)
}

/// Mutate the account the way another client would: as a state transition.
/// A refresh has a chance of noticing a state transition.
fn edit<R>(server: &MockServer, edit: impl FnOnce(&mut jmap_mock::AccountState) -> R) -> R {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    edit(state.account_mut(&account_id).unwrap())
}

fn paths(tree: &FolderTree) -> Vec<&str> {
    tree.iter().map(|folder| folder.path.as_str()).collect()
}

/// Camel calls `get_folder_info_sync` on a store it believes is connected.
/// A store whose connection went away has no tree of its own to fall back
/// on. `NOT_CONNECTED` is the code that makes Camel connect and ask again,
/// instead of showing the account as broken.
#[test]
fn a_store_with_no_connection_has_no_folders_to_list() {
    let store = JmapStore::detached();

    let error = store
        .folders(CACHED)
        .expect_err("no connection, no folders");
    assert!(
        matches!(error, StoreError::Disconnected),
        "expected a disconnected store, got {error:?}"
    );

    let gerror = error.to_gerror();
    // SAFETY: `to_gerror` handed over an owned GError, freed below.
    unsafe {
        assert_eq!((*gerror).domain, camel_service_error_quark());
        assert_eq!((*gerror).code, CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32);
        glib_sys::g_error_free(gerror);
    }
}

/// The first call has nothing to serve from, so it lists, with or without
/// flags. A store that answered "no folders" until someone asked it to
/// refresh would open as an empty account.
#[test]
fn the_first_listing_reaches_the_server_with_no_refresh_asked_for() {
    let (_server, store) = connected();

    let tree = store.folders(CACHED).expect("listed");
    assert_eq!(paths(&tree), ["Inbox"]);
}

/// The second call does not reach the server. The server is stopped between
/// the two calls, so the tree that comes back cannot have come from it.
#[test]
fn a_second_listing_is_answered_without_the_server() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");
    drop(server);

    let tree = store.folders(CACHED).expect("served from the store");
    assert_eq!(paths(&tree), ["Inbox"]);
}

/// The cached tree is the same tree, not an equal one. Camel calls
/// `get_folder_info_sync` often enough that re-walking the account's
/// mailboxes on every call would be wasted work.
#[test]
fn the_cached_listing_is_the_one_that_was_listed() {
    let (_server, store) = connected();

    let first = store.folders(CACHED).expect("listed");
    let second = store.folders(CACHED).expect("served from the store");
    assert!(Arc::ptr_eq(&first, &second));
}

/// Without the flag, a store does not look again. This is the whole point of
/// the flag: a mailbox another client made after the listing is not in the
/// answer.
#[test]
fn a_mailbox_made_after_the_listing_is_not_noticed_until_a_refresh() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");
    edit(&server, |account| {
        account.create_mailbox("Receipts", None, None)
    });

    assert_eq!(paths(&store.folders(CACHED).expect("cached")), ["Inbox"]);
    assert_eq!(
        paths(&store.folders(REFRESH).expect("refreshed")),
        ["Inbox", "Receipts"]
    );
}

/// A refresh that finds nothing keeps the tree it has, rather than replacing
/// it with an equal one. Camel compares the `CamelFolderInfo` forests it is
/// given to decide which folders to signal as created or deleted. A tree
/// that is rebuilt on every refresh would signal churn no folder actually
/// did.
#[test]
fn a_refresh_that_finds_nothing_keeps_the_tree_it_has() {
    let (_server, store) = connected();

    let first = store.folders(CACHED).expect("listed");
    let refreshed = store.folders(REFRESH).expect("refreshed");
    assert!(Arc::ptr_eq(&first, &refreshed));
}

/// A refresh after the listing was rebuilt is asked from the new state. The
/// mailbox created here moves the account state forward twice. A store that
/// kept asking from the state of its first listing would rebuild the tree on
/// every later refresh.
#[test]
fn a_rebuilt_listing_is_what_the_next_refresh_is_measured_against() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");
    edit(&server, |account| {
        account.create_mailbox("Receipts", None, None)
    });

    let rebuilt = store.folders(REFRESH).expect("refreshed");
    let again = store.folders(REFRESH).expect("refreshed again");
    assert!(
        Arc::ptr_eq(&rebuilt, &again),
        "nothing changed between the two refreshes, so the tree should not have been rebuilt"
    );
}

/// `jmap_mail::push` checks a pushed `Mailbox` change against
/// `JmapStore::pushed_folder_list_change` before it tells Camel about the
/// folders. See that module's own docs for details. With
/// nothing listed yet, there is nothing to compare against, so this reports
/// no change instead of forcing a listing of its own.
#[test]
fn with_no_cached_listing_nothing_is_reported_as_structural() {
    let (_server, store) = connected();

    assert_eq!(store.pushed_folder_list_change(), FolderListChange::Same);
}

/// RFC 8621 puts `totalEmails` and `unreadEmails` on the `Mailbox` object
/// itself. A delivery bumps the account's `Mailbox` state as visibly as
/// creating a folder does, but the shape of the tree does not change.
/// Camel's folder list must not be told it is stale for that case: the open
/// folder's own refresh already carries the new counts to Camel.
#[test]
fn a_delivery_that_only_moves_counts_is_not_structural() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");

    edit(&server, |account| {
        let inbox = account
            .mailboxes
            .iter()
            .next()
            .expect("Inbox seeded")
            .0
            .clone();
        account.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Bob", "bob@example.com"),
            "Hello",
            "text",
            "2026-01-15T09:00:00Z",
        ));
        // `seed_email` alone does not bump state. Bump it by hand, the way a
        // real server's own delivery would: the mailbox's derived counts
        // changed, so the account's `Mailbox` state advances too.
        let mailbox = account
            .mailboxes
            .get(&inbox)
            .expect("just looked it up")
            .clone();
        account.mailboxes.transaction(|transaction| {
            transaction.update(&inbox, mailbox);
        });
    });

    assert_eq!(
        store.pushed_folder_list_change(),
        FolderListChange::Same,
        "a delivery's count bump alone must not be reported as a folder change"
    );
}

/// A folder actually created is the opposite case: the shape did change, so
/// this must report it.
#[test]
fn a_new_mailbox_is_structural() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");

    edit(&server, |account| {
        account.create_mailbox("Receipts", None, None)
    });

    assert!(matches!(
        store.pushed_folder_list_change(),
        FolderListChange::Delta(delta) if delta.created.len() == 1
    ));
}

/// A listing belongs to the connection it was read over. Camel reconnects a
/// store whose connection it believes has gone away. The account behind the
/// new connection may be a different account entirely, if the user edited the
/// server, the password, or both.
#[test]
fn a_new_connection_discards_the_listing_the_old_one_answered() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");
    edit(&server, |account| {
        account.create_mailbox("Receipts", None, None)
    });

    store.store_connection(sync_against(&server));
    assert_eq!(
        paths(&store.folders(CACHED).expect("listed again")),
        ["Inbox", "Receipts"],
        "the tree the new connection lists, not the one the old one had"
    );
}

/// A disconnected store does not answer from the tree it had. This is the
/// connection's doing, not the listing's: there is nothing to read the
/// account over, so there is no answer to give. Reconnecting produces a
/// fresh listing, for the same reason as above.
///
/// `drop_connection` also frees the tree, which nothing here can observe.
/// This is deliberate: a listing no reader can reach is memory, not
/// behaviour.
#[test]
fn a_disconnected_store_does_not_answer_from_the_tree_it_had() {
    let (server, store) = connected();
    store.folders(CACHED).expect("listed");

    assert!(store.drop_connection());
    assert!(matches!(
        store.folders(CACHED),
        Err(StoreError::Disconnected)
    ));

    edit(&server, |account| {
        account.create_mailbox("Receipts", None, None)
    });
    store.store_connection(sync_against(&server));
    assert_eq!(
        paths(&store.folders(CACHED).expect("listed again")),
        ["Inbox", "Receipts"]
    );
}

/// A server that cannot be reached is reported, not papered over with an
/// empty tree. A store that never listed successfully has nothing else to
/// say.
///
/// The timeout is short because the socket this test reaches for was
/// listening a moment ago, not a port nothing ever answered. The request
/// goes out on a pooled connection whose peer is gone. Waiting the client's
/// default half-minute to notice that would add half a minute to the test
/// suite. The limit also covers the connect, which takes more than half a
/// second in a ThreadSanitizer build.
#[test]
fn a_listing_that_fails_is_reported_rather_than_answered_empty() {
    let server = MockServer::builder().start();
    let client = Client::builder()
        .timeout(Duration::from_secs(3))
        .connect(server.origin(), Credentials::none())
        .expect("connected");
    let store = JmapStore::detached();
    store.store_connection(MailSync::new(client, server.account_id()));
    drop(server);

    let error = store.folders(CACHED).expect_err("the server is gone");
    assert!(
        matches!(error, StoreError::Client(_)),
        "expected a client error, got {error:?}"
    );
}

/// A store whose account has no mailboxes at all lists an empty tree and
/// keeps it. "Nothing yet" is a valid answer. Re-asking the server on every
/// call would mean the cache never engages for the accounts that are
/// cheapest to get wrong.
#[test]
fn an_account_with_no_mailboxes_caches_its_empty_tree() {
    let server = MockServer::builder().start();
    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    let first = store.folders(CACHED).expect("listed");
    assert!(first.is_empty());
    assert!(Arc::ptr_eq(&first, &store.folders(CACHED).expect("cached")));
}

/// The tree a folder id is looked up in belongs to the account itself.
/// Nothing here depends on the ids themselves, but a listing that came back
/// for a different account would still pass every assertion above. So this
/// test checks the account the listing was read for, once.
#[test]
fn the_listing_is_the_connected_accounts() {
    let (server, store) = connected();
    let tree = store.folders(CACHED).expect("listed");
    let inbox = tree.find("Inbox").expect("an inbox");

    let expected: Id = edit(&server, |account| {
        account
            .mailboxes
            .iter()
            .next()
            .map(|(id, _)| id.clone())
            .expect("the seeded mailbox")
    });
    assert_eq!(inbox.id, expected);
}

/// `get_folder_info_sync`'s first listing (no cached tree yet, so no
/// `Mailbox/changes` delta to apply) must merge shared mail accounts in the
/// same way `MailSync::folder_tree_with_shared` does on its own (ROADMAP item
/// 163's `JmapStore`/Camel wiring slice).
#[test]
fn the_first_listing_merges_shared_mail_accounts() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX))
    });
    let projects = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("shared-a"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None)
    };
    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    let tree = store.folders(CACHED).expect("listed");

    assert!(
        paths(&tree).contains(&"Inbox"),
        "the primary account's own folder stays"
    );
    let shared = tree
        .find("Shared/Bob/Projects")
        .expect("the shared account's folder merges in under its owner");
    assert_eq!(shared.id, projects);
}

/// ROADMAP item 179(a), finding F3: a real Evolution showed bob's shared
/// folders in `folder-tree.json` with the right `account_id`, but no children
/// under "Shared/bob@...". This is the vfunc call the folder tree makes when
/// the user expands that node: `top` is the owner's own path, not the whole
/// account. `the_first_listing_merges_shared_mail_accounts` above only checks
/// [`FolderTree::find`], which walks the whole tree regardless of depth
/// cutting; it would not have caught a depth or `top`-lookup bug in the
/// vfunc layer.
#[test]
fn the_vfunc_answers_a_shared_owner_with_its_folders_when_expanded() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX))
    });
    let projects = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("shared-a"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None)
    };
    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));

    let top_level = Answered::of(&store, None, CACHED);
    assert_eq!(
        top_level.paths(),
        ["Inbox", "Shared"],
        "the synthetic root appears at the top level"
    );

    let shared_root = Answered::of(&store, Some("Shared"), CACHED);
    assert_eq!(
        shared_root.paths(),
        ["Shared", "Shared/Bob"],
        "expanding \"Shared\" must show the owner"
    );

    let owner = Answered::of(&store, Some("Shared/Bob"), CACHED);
    assert_eq!(
        owner.paths(),
        ["Shared/Bob", "Shared/Bob/Projects"],
        "expanding the owner must show bob's own folders, not an empty node"
    );
    let _ = projects;
}

// ---------------------------------------------------------------------------
// which part of the tree the call asks for

/// A tree built by hand, for questions about the request rather than about
/// the server. Sibling order follows RFC 8621: `sortOrder`, then name. So
/// `Personal` comes before `Work`.
fn hand_built() -> FolderTree {
    let mailbox = |id: &str, name: &str, parent: Option<&str>| {
        let mut mailbox = Mailbox::new(name).with_id(Id::new(id));
        if let Some(parent) = parent {
            mailbox = mailbox.with_parent_id(Id::new(parent));
        }
        mailbox
    };
    FolderTree::from_mailboxes(&[
        mailbox("M1", "Work", None),
        mailbox("M2", "Personal", None),
        mailbox("M3", "Invoices", Some("M1")),
        mailbox("M4", "Paid", Some("M3")),
    ])
    .expect("a well-formed mailbox list")
}

/// The request one call makes, as something a test can compare: the paths it
/// is rooted at, and how far down it goes.
fn requested(
    tree: &FolderTree,
    top: Option<&str>,
    flags: eds_sys::CamelStoreGetFolderInfoFlags,
) -> (Vec<String>, Option<usize>) {
    let request = Request::new(tree, top, flags);
    let paths = request
        .roots
        .iter()
        .map(|folder| folder.path.clone())
        .collect();
    (paths, request.depth)
}

/// `top` is nullable, and NULL means the account. Camel's own documentation
/// calls it "the name of the folder to start from". Starting from nowhere
/// means starting from the root.
#[test]
fn a_call_with_no_top_is_rooted_at_every_top_level_folder() {
    let tree = hand_built();

    let (paths, _) = requested(&tree, None, RECURSIVE);
    assert_eq!(paths, ["Personal", "Work"]);
}

/// The empty string means the same thing, not a folder whose path is empty.
/// `camel_store_get_folder_info_sync` tests `top == NULL || *top == '\0'` for
/// its own "start at root" decision. A store that read the two cases
/// differently would disagree with the wrapper calling it.
#[test]
fn an_empty_top_is_the_account_too() {
    let tree = hand_built();

    assert_eq!(
        requested(&tree, Some(""), RECURSIVE).0,
        ["Personal", "Work"]
    );
}

/// A `top` roots the answer at that folder, which is included, not skipped.
/// It is the head of the chain the caller gets back, the way IMAPX's answer
/// is. Its siblings are not included.
#[test]
fn a_top_is_answered_with_that_folder_at_the_root() {
    let tree = hand_built();

    let (paths, _) = requested(&tree, Some("Work"), RECURSIVE);
    assert_eq!(paths, ["Work"]);
}

/// The match uses the Camel path, at any depth, not the display name, and
/// not only among the top-level folders. Camel keys every folder by the
/// `full_name` this side produced, so that is the only string it can ask
/// with.
#[test]
fn a_top_deeper_in_the_tree_is_found_by_its_path() {
    let tree = hand_built();

    let (paths, _) = requested(&tree, Some("Work/Invoices"), RECURSIVE);
    assert_eq!(paths, ["Work/Invoices"]);
}

/// A `top` that names no folder asks for nothing. Camel reads this as a NULL
/// chain with no error set. IMAPX's own `get_folder_info_offline` answers an
/// empty match the same way, because an empty array handed to
/// `camel_folder_info_build` comes back NULL with no GError set. An error
/// instead would turn a folder deleted by another client into a broken
/// account.
#[test]
fn a_top_that_names_no_folder_asks_for_nothing() {
    let tree = hand_built();

    let (paths, _) = requested(&tree, Some("Nowhere"), RECURSIVE);
    assert!(paths.is_empty());
}

/// The flag Camel documents as "the returned tree will include all levels of
/// hierarchy below @top. If not, it will only include the immediate subfolders
/// of @top".
#[test]
fn recursive_asks_for_every_level_below_the_root() {
    let tree = hand_built();

    assert_eq!(requested(&tree, None, RECURSIVE).1, None);
    assert_eq!(requested(&tree, Some("Work"), RECURSIVE).1, None);
}

/// Without it, the answer goes one level below `top`. The two cases differ
/// by one level, because the folder `top` names is itself in the answer, and
/// the account's root is not. `top` = `Work` returns `Work` and its
/// children. No `top` at all returns the top-level folders, which are the
/// root's children, and nothing below them.
#[test]
fn without_recursive_only_the_level_below_top_is_asked_for() {
    let tree = hand_built();

    assert_eq!(requested(&tree, None, CACHED).1, Some(0));
    assert_eq!(requested(&tree, Some("Work"), CACHED).1, Some(1));
}

/// The refresh flag is the listing's business, not the request's. A call
/// that asks for one subtree still refreshes the whole tree, because JMAP has
/// no way to ask for part of a `Mailbox/changes`. A partial answer would
/// leave the store's state describing folders it did not fetch.
#[test]
fn the_refresh_flag_does_not_change_which_folders_are_asked_for() {
    let tree = hand_built();

    assert_eq!(
        requested(&tree, Some("Work"), RECURSIVE),
        requested(&tree, Some("Work"), RECURSIVE | REFRESH)
    );
}

// ---------------------------------------------------------------------------
// the ticks the user set, as a filter on that part

/// The same shape as [`hand_built`], with only the named mailboxes ticked.
///
/// Every mailbox states whether it is subscribed, rather than leaving the
/// property out. RFC 8621 §2 gives `isSubscribed` no default, and
/// `jmap-mail-sync` reads a missing value as a tick. Omitting it here would
/// give the opposite of what a test about unsubscribed folders wants.
fn ticked(subscribed: &[&str]) -> FolderTree {
    let mailbox = |id: &str, name: &str, parent: Option<&str>| {
        let mut mailbox = Mailbox::new(name)
            .with_id(Id::new(id))
            .is_subscribed(subscribed.contains(&name));
        if let Some(parent) = parent {
            mailbox = mailbox.with_parent_id(Id::new(parent));
        }
        mailbox
    };
    FolderTree::from_mailboxes(&[
        mailbox("M1", "Work", None),
        mailbox("M2", "Personal", None),
        mailbox("M3", "Invoices", Some("M1")),
        mailbox("M4", "Paid", Some("M3")),
    ])
    .expect("a well-formed mailbox list")
}

/// Every path one request asks for, parents before children.
///
/// [`requested`] reads only the roots, which is all that `top` and the depth
/// can change. A filter also changes what hangs below the roots, so these
/// tests need the whole answer.
fn requested_paths(
    tree: &FolderTree,
    top: Option<&str>,
    flags: eds_sys::CamelStoreGetFolderInfoFlags,
) -> Vec<String> {
    let request = Request::new(tree, top, flags);
    let mut paths = Vec::new();
    let mut pending: Vec<&FolderInfo> = request.roots.iter().rev().collect();
    while let Some(folder) = pending.pop() {
        paths.push(folder.path.clone());
        pending.extend(folder.children.iter().rev());
    }
    paths
}

/// The baseline the rest of this section is measured against. The ticks are
/// a property of the folders either way. Without the flag, they change
/// nothing about which folders the call asks for.
#[test]
fn the_ticks_change_nothing_when_the_flag_is_not_set() {
    let tree = ticked(&["Personal"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE),
        ["Personal", "Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// With the flag set, the folders the user unticked are gone. Evolution's
/// folder tree passes this flag for a store that is `CamelSubscribable`.
/// This is the whole reason the tick in the subscription editor changes
/// what the user sees.
#[test]
fn the_subscribed_flag_leaves_out_the_folders_the_user_unticked() {
    let tree = ticked(&["Personal", "Work"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE | SUBSCRIBED),
        ["Personal", "Work"]
    );
}

/// An unticked folder with a ticked folder below it stays. Dropping it
/// would drop the ticked folder with it, because `CamelFolderInfo` hangs a
/// child off its parent. There is no answer in which `Work/Invoices` is
/// present and `Work` is not.
#[test]
fn an_unticked_folder_stays_when_something_below_it_is_ticked() {
    let tree = ticked(&["Invoices"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE | SUBSCRIBED),
        ["Work", "Work/Invoices"]
    );
}

/// Every level of it, not just the one immediately above.
#[test]
fn every_level_above_a_ticked_folder_is_kept() {
    let tree = ticked(&["Paid"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE | SUBSCRIBED),
        ["Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// A folder kept only for what is below it is still described as unticked.
/// It is in the answer because of its children. Saying otherwise would put
/// a tick in the subscription editor that the user never set.
#[test]
fn a_folder_kept_only_for_its_children_is_not_called_subscribed() {
    let tree = ticked(&["Invoices"]);

    let request = Request::new(&tree, None, RECURSIVE | SUBSCRIBED);

    let work = request.roots.first().expect("Work is in the answer");
    assert_eq!(work.path, "Work");
    assert!(!work.subscribed, "a folder the user never ticked");
}

/// The other direction of the same question, and the one place where the
/// filter and the depth cut visibly differ. `from_forest` deliberately
/// leaves `CAMEL_FOLDER_CHILDREN` on a folder whose children the depth left
/// out: they exist, and the expander is how the caller asks for them.
/// Children the ticks left out are not part of this view at all, so the
/// folder has none.
#[test]
fn a_folder_whose_children_are_all_unticked_has_none_in_the_answer() {
    let tree = ticked(&["Work"]);

    let request = Request::new(&tree, None, RECURSIVE | SUBSCRIBED);

    let work = request.roots.first().expect("Work is in the answer");
    assert_eq!(work.path, "Work");
    assert!(work.children.is_empty(), "an unticked child came along");
}

/// An account the user unticked entirely asks for nothing. Camel reads this
/// as a NULL chain with no error, the same as a `top` that names no folder.
#[test]
fn an_account_with_nothing_ticked_asks_for_nothing() {
    let tree = ticked(&[]);

    assert!(requested_paths(&tree, None, RECURSIVE | SUBSCRIBED).is_empty());
}

/// The filter applies within the subtree `top` names, not instead of it. A
/// `top` whose subtree holds nothing ticked asks for nothing, even though
/// the account has ticked folders elsewhere.
#[test]
fn a_top_with_nothing_ticked_below_it_asks_for_nothing() {
    let tree = ticked(&["Personal"]);

    assert!(requested_paths(&tree, Some("Work"), RECURSIVE | SUBSCRIBED).is_empty());
}

/// A `top` with something ticked below it is filtered like any other root,
/// ancestors included.
#[test]
fn a_top_is_filtered_like_any_other_root() {
    let tree = ticked(&["Work", "Paid"]);

    assert_eq!(
        requested_paths(&tree, Some("Work"), RECURSIVE | SUBSCRIBED),
        ["Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// The depth is still the depth. `Work` is in the answer only because of
/// the ticked folder below it, and the caller asked for one level. The
/// depth the request carries is the depth an ordinary parent would get.
/// Cutting to that depth stays `from_forest`'s job, not the filter's.
#[test]
fn the_filter_does_not_change_the_depth_the_call_asks_for() {
    let tree = ticked(&["Invoices"]);

    assert_eq!(
        requested(&tree, None, SUBSCRIBED),
        (vec!["Work".to_owned()], Some(0))
    );
}

/// `SUBSCRIPTION_LIST` is the subscription editor's own question: "which
/// folders are there to tick". The answer is all of them. For JMAP that is
/// the listing this store already has: `Mailbox/get` returns every mailbox
/// of the account with its `isSubscribed`. There is no second, wider request
/// to make, the way an IMAP store makes `LIST` beside `LSUB`.
#[test]
fn the_subscription_list_flag_asks_for_every_folder() {
    let tree = ticked(&["Personal"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE | SUBSCRIPTION_LIST),
        ["Personal", "Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// `SUBSCRIPTION_LIST` outranks `SUBSCRIBED` if a caller sets both. A
/// subscription editor that shows only the folders already ticked is one
/// where the user cannot tick anything new.
#[test]
fn the_subscription_list_flag_outranks_the_subscribed_one() {
    let tree = ticked(&["Personal"]);

    assert_eq!(
        requested_paths(&tree, None, RECURSIVE | SUBSCRIPTION_LIST | SUBSCRIBED),
        requested_paths(&tree, None, RECURSIVE | SUBSCRIPTION_LIST)
    );
}

/// The vfunc slot itself. `CamelStore` leaves `get_folder_info_sync` NULL,
/// and `camel_store_get_folder_info_sync` refuses to call a store that has
/// not filled it in. An override that never reached the class would show up
/// as an account with no folders and a runtime warning, not a compile
/// error.
#[test]
fn the_store_class_overrides_the_folder_listing_vfunc() {
    // SAFETY: `store_type` registers the store type. Referencing its class
    // runs the class_init that installs the vfunc, and the reference is
    // released below. Peeking the parent's class is safe because
    // referencing the child's class has already initialised it.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        assert!(
            (*class).get_folder_info_sync.is_some(),
            "the store cannot list its folders"
        );

        let parent = g_type_class_peek(camel_offline_store_get_type()).cast::<CamelStoreClass>();
        assert!(!parent.is_null(), "the parent class is not initialised");
        assert!(
            (*parent).get_folder_info_sync.is_none(),
            "CamelOfflineStore grew an implementation of its own; the override \
             above is no longer the only thing filling the slot"
        );

        g_type_class_unref(class.cast());
    }
}

// ---------------------------------------------------------------------------
// the vfunc, called the way Camel calls it

/// One `get_folder_info_sync` call and both of its answers, owned the way
/// Camel owns them: the chain freed with `camel_folder_info_free`, the error
/// with `g_error_free`.
struct Answered {
    chain: *mut CamelFolderInfo,
    error: *mut GError,
}

impl Answered {
    /// Calls the vfunc through the pointer in the class, the only way Camel
    /// ever reaches it. Calling it by name would test a function that might
    /// not be installed anywhere.
    fn of(
        store: &JmapStore,
        top: Option<&str>,
        flags: eds_sys::CamelStoreGetFolderInfoFlags,
    ) -> Self {
        let top = top.map(|top| CString::new(top).expect("a top with no NUL"));
        let mut error: *mut GError = ptr::null_mut();

        // SAFETY: referencing the class runs the class_init that installs
        // the vfunc. The store is an instance of ours, which the vfunc's
        // contract requires. `top` is NULL or a NUL-terminated string alive
        // for the call. `error` is writable and currently NULL. The class
        // reference is released after the call, and the store outlives it.
        unsafe {
            let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
            let vfunc = (*class)
                .get_folder_info_sync
                .expect("the store cannot list its folders");
            let chain = vfunc(
                (store as *const JmapStore).cast_mut().cast::<CamelStore>(),
                top.as_ref().map_or(ptr::null(), |top| top.as_ptr()),
                flags,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            Self { chain, error }
        }
    }

    /// The paths of the answer, parents before children, as Camel walks it.
    fn paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        // SAFETY: the chain is the forest the vfunc just handed over, and every
        // `full_name` in it was allocated from a Rust string.
        unsafe { collect(self.chain, &mut paths) };
        paths
    }
}

/// Depth-first over a sibling chain and its children, appending `full_name`s.
///
/// # Safety
///
/// `head` is NULL or the head of a `CamelFolderInfo` sibling chain whose
/// `full_name`s are non-NULL and NUL-terminated.
unsafe fn collect(head: *mut CamelFolderInfo, paths: &mut Vec<String>) {
    let mut info = head;
    while !info.is_null() {
        unsafe {
            paths.push(
                std::ffi::CStr::from_ptr((*info).full_name)
                    .to_string_lossy()
                    .into_owned(),
            );
            collect((*info).child, paths);
            info = (*info).next;
        }
    }
}

impl Drop for Answered {
    fn drop(&mut self) {
        // SAFETY: the vfunc handed over ownership of both, and Camel's contract
        // is that the caller frees them with exactly these two functions.
        unsafe {
            if !self.chain.is_null() {
                camel_folder_info_free(self.chain);
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// A store with something worth rooting an answer at: `Work`, a child, and
/// a grandchild. It also has a sibling that must stay out of a `top`ped
/// answer.
fn nested() -> (MockServer, Box<JmapStore>) {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        let work = account.seed_mailbox("Work", None);
        let invoices = account.seed_child_mailbox("Invoices", None, &work);
        account.seed_child_mailbox("Paid", None, &invoices);
    });
    let store = JmapStore::detached();
    store.store_connection(sync_against(&server));
    (server, store)
}

/// The whole point of the vfunc, end to end: a connected store, a NULL
/// `top`, and the account's folders coming back as a C forest. Everything
/// below this has its own test. This test proves they are wired to each
/// other and to the class.
#[test]
fn the_vfunc_answers_a_connected_store_with_its_folders() {
    let (_server, store) = nested();

    let answered = Answered::of(&store, None, RECURSIVE);

    assert!(
        answered.error.is_null(),
        "a successful listing set an error"
    );
    assert_eq!(
        answered.paths(),
        ["Inbox", "Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// A NULL `top` and an empty one are the same question. The vfunc must
/// read a C NULL that way, not as a folder whose path is the empty string.
#[test]
fn the_vfunc_reads_an_empty_top_as_the_whole_account() {
    let (_server, store) = nested();

    assert_eq!(
        Answered::of(&store, Some(""), RECURSIVE).paths(),
        Answered::of(&store, None, RECURSIVE).paths()
    );
}

/// The `top` reaching the answer, not just the [`Request`]. The folder
/// named is the head of the chain, its sibling `Inbox` is absent, and the
/// chain's head has no `next`. A root chain that still linked the siblings
/// would hand Camel the whole account under the name of a subtree.
#[test]
fn the_vfunc_roots_the_answer_at_the_top_it_was_given() {
    let (_server, store) = nested();

    let answered = Answered::of(&store, Some("Work"), RECURSIVE);

    assert_eq!(
        answered.paths(),
        ["Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
    // SAFETY: the chain is the forest the vfunc handed over, and it is not
    // empty: the assertion above walked it.
    unsafe { assert!((*answered.chain).next.is_null(), "a sibling came along") };
}

/// The depth also reaches the answer. Without `RECURSIVE`, the answer is
/// `top` and its immediate children: the level below a folder that is
/// itself in the answer. So `Paid`, a level further down, is left out.
#[test]
fn the_vfunc_cuts_the_answer_when_recursive_is_not_asked_for() {
    let (_server, store) = nested();

    let answered = Answered::of(&store, Some("Work"), CACHED);

    assert_eq!(answered.paths(), ["Work", "Work/Invoices"]);
}

/// The subscription flag reaching the answer, against a real account rather
/// than a hand-built tree. The ticks come off through the same `Mailbox/set`
/// write the subscription editor uses. The folder that keeps `Work` in the
/// answer is the ticked folder below it.
#[test]
fn the_vfunc_leaves_out_the_folders_the_user_unticked() {
    let (_server, store) = nested();
    subscribe::set_subscribed(&store, "Work", false).expect("unticked");
    subscribe::set_subscribed(&store, "Work/Invoices/Paid", false).expect("unticked");

    let answered = Answered::of(&store, None, RECURSIVE | SUBSCRIBED);

    assert!(
        answered.error.is_null(),
        "a successful listing set an error"
    );
    assert_eq!(answered.paths(), ["Inbox", "Work", "Work/Invoices"]);
}

/// The editor's own question must reach the vfunc as the whole account.
/// Otherwise the user has no way to tick a folder back on.
#[test]
fn the_vfunc_answers_the_subscription_list_with_every_folder() {
    let (_server, store) = nested();
    subscribe::set_subscribed(&store, "Work/Invoices", false).expect("unticked");

    let answered = Answered::of(&store, None, RECURSIVE | SUBSCRIPTION_LIST);

    assert_eq!(
        answered.paths(),
        ["Inbox", "Work", "Work/Invoices", "Work/Invoices/Paid"]
    );
}

/// The case that must not be an error. IMAPX's own `get_folder_info_offline`
/// answers an empty match the same way: an empty array handed to
/// `camel_folder_info_build` comes back NULL with no GError set. A folder
/// another client deleted between one call and the next is asked for once
/// more before Camel notices. Reporting that as a failure would turn
/// someone else's tidying into a broken account.
#[test]
fn a_top_naming_no_folder_is_an_empty_answer_and_not_a_failure() {
    let (_server, store) = nested();

    let answered = Answered::of(&store, Some("Nowhere"), RECURSIVE);

    assert!(answered.chain.is_null(), "a folder that does not exist");
    assert!(answered.error.is_null(), "an empty answer set an error");
}

/// The other NULL, which is a failure, and must be told apart from the one
/// above by the error alone. `NOT_CONNECTED` is the code that makes Camel
/// connect and ask again, instead of showing the account as broken.
#[test]
fn the_vfunc_answers_a_disconnected_store_with_null_and_an_error() {
    let store = JmapStore::detached();

    let answered = Answered::of(&store, None, RECURSIVE);

    assert!(answered.chain.is_null(), "a disconnected store listed");
    assert!(!answered.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*answered.error).domain, camel_service_error_quark());
        assert_eq!(
            (*answered.error).code,
            CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
        );
    }
}

/// A NULL instance pointer is not something Camel does. It is what the
/// guard's failure path looks like from here. The vfunc must answer it with
/// the same NULL-and-an-error, not by dereferencing it.
#[test]
fn a_null_store_is_reported_rather_than_dereferenced() {
    let mut error: *mut GError = ptr::null_mut();

    // SAFETY: referencing the class installs the vfunc. NULL is exactly
    // the instance pointer under test, and `error` is writable and NULL.
    let chain = unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfunc = (*class).get_folder_info_sync.expect("the vfunc");
        let chain = vfunc(
            ptr::null_mut(),
            ptr::null(),
            RECURSIVE,
            ptr::null_mut(),
            &mut error,
        );
        g_type_class_unref(class.cast());
        chain
    };

    assert!(chain.is_null());
    assert!(!error.is_null(), "no reason given");
    // SAFETY: owned by us, set above.
    unsafe { glib_sys::g_error_free(error) };
}

// ---------------------------------------------------------------------------
// opening one of them

/// A real store: connected, with a nested mailbox to open, and the id of
/// the mailbox the tests below ask for.
///
/// Real, rather than [`JmapStore::detached`] which every test above uses,
/// because this vfunc is the first one that builds something. Camel refuses
/// to construct a folder whose parent is not a `CamelStore`, and a detached
/// store is not a GObject at all.
fn opened() -> (MockServer, Account, Id) {
    let server = MockServer::builder().start();
    let invoices = edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        let work = account.seed_mailbox("Work", None);
        account.seed_child_mailbox("Invoices", None, &work)
    });
    let account = Account::open();
    account.connect(sync_against(&server));
    (server, account, invoices)
}

/// One `get_folder_sync` call and both of its answers, owned the way Camel owns
/// them: the folder unreffed, the error freed.
struct Opened {
    folder: *mut CamelFolder,
    error: *mut GError,
}

impl Opened {
    /// Calls the vfunc through the pointer in the class, as Camel does.
    fn of(store: *mut CamelStore, path: &str) -> Self {
        let path = CString::new(path).expect("a path with no NUL");
        let mut error: *mut GError = ptr::null_mut();

        // SAFETY: referencing the class runs the class_init that installs
        // the vfunc. `store` is an instance of ours, or NULL, which the
        // tests below hand over deliberately. `path` is NUL-terminated and
        // alive for the call, and `error` is writable and currently NULL.
        unsafe {
            let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
            let vfunc = (*class)
                .get_folder_sync
                .expect("the store cannot open a folder");
            let folder = vfunc(
                store,
                path.as_ptr(),
                CAMEL_STORE_FOLDER_NONE,
                ptr::null_mut(),
                &mut error,
            );
            g_type_class_unref(class.cast());
            Self { folder, error }
        }
    }

    /// The path Camel keys the folder it got back by.
    fn path(&self) -> String {
        assert!(!self.folder.is_null(), "no folder to name");
        // SAFETY: a live folder of ours, whose name it owns and outlives.
        unsafe {
            std::ffi::CStr::from_ptr(camel_folder_get_full_name(self.folder))
                .to_string_lossy()
                .into_owned()
        }
    }

    /// The mailbox every request about that folder will filter on.
    fn mailbox(&self) -> Id {
        assert!(!self.folder.is_null(), "no folder to ask");
        // SAFETY: as above; the borrow ends inside this function.
        unsafe { JmapFolder::borrow(self.folder) }
            .expect("a folder of ours")
            .mailbox()
            .expect("a folder with no mailbox behind it")
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: the vfunc handed over one reference to the folder and
        // ownership of the error.
        unsafe {
            if !self.folder.is_null() {
                g_object_unref(self.folder.cast());
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// The whole point of the vfunc: a path Camel took from a folder listing
/// goes back in. The folder that comes out carries the JMAP mailbox id that
/// the path cannot be turned back into.
#[test]
fn the_vfunc_opens_the_folder_a_path_names() {
    let (_server, account, invoices) = opened();

    let opened = Opened::of(account.store, "Work/Invoices");

    assert!(opened.error.is_null(), "opening a folder set an error");
    assert_eq!(opened.path(), "Work/Invoices");
    assert_eq!(opened.mailbox(), invoices);
}

/// A path no mailbox answers to. Unlike `get_folder_info_sync`, where an
/// empty answer is legitimate, there is no such thing as half a folder.
/// NULL is the only thing to return, and the error says why.
#[test]
fn a_path_naming_no_mailbox_is_a_failure_with_a_reason() {
    let (_server, account, _) = opened();

    let opened = Opened::of(account.store, "Work/Nowhere");

    assert!(opened.folder.is_null(), "a folder that does not exist");
    assert!(!opened.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*opened.error).domain, camel_store_error_quark());
        assert_eq!((*opened.error).code, CAMEL_STORE_ERROR_NO_FOLDER as i32);
    }
}

/// A folder that appeared after the listing the store is holding.
/// Evolution reopens the folder the user last selected at startup, from a
/// URI in its settings, before anything asks the store to refresh. So a
/// path not in the held tree is a reason to look again, not to report a
/// folder that plainly exists as missing.
#[test]
fn a_mailbox_created_since_the_listing_is_found_by_looking_again() {
    let (server, account, _) = opened();
    Opened::of(account.store, "Inbox");

    edit(&server, |state| state.create_mailbox("Archive", None, None));

    let opened = Opened::of(account.store, "Archive");
    assert!(opened.error.is_null(), "opening a folder set an error");
    assert_eq!(opened.path(), "Archive");
}

/// The other NULL, told apart from the one above by the error alone.
/// `NOT_CONNECTED` does not show the account as broken. Online, the store
/// connects first (`tests/reconnect.rs`).
#[test]
fn a_disconnected_store_has_no_folder_to_open() {
    let account = Account::open();
    // Offline, so the store does not try to connect.
    account.set_online(false);

    let opened = Opened::of(account.store, "Inbox");

    assert!(opened.folder.is_null(), "a disconnected store opened one");
    assert!(!opened.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*opened.error).domain, camel_service_error_quark());
        assert_eq!(
            (*opened.error).code,
            CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
        );
    }
}

/// The same guard as the listing vfunc's, for the same reason.
#[test]
fn a_null_store_has_no_folder_to_open_either() {
    let opened = Opened::of(ptr::null_mut(), "Inbox");

    assert!(opened.folder.is_null());
    assert!(!opened.error.is_null(), "no reason given");
}

/// Camel keeps the folder, and this provider must not keep a second one.
/// `CamelStore` owns a `CamelObjectBag` of open folders, reachable as
/// `camel_store_get_folders_bag` and keyed with the class's own
/// `hash_folder_name`. `camel_store_get_folder_sync` reserves a slot in it
/// before it calls the vfunc at all. So the vfunc's contract is to build a
/// folder every time it is reached. Reaching it twice for one path is
/// Camel's business, not ours. This test calls the wrapper, because the
/// caching is the wrapper's job, and calling the vfunc directly would test
/// nothing.
#[test]
fn camel_hands_back_the_folder_it_already_opened() {
    let (_server, account, _) = opened();

    // SAFETY: a live store of ours, a NUL-terminated path, and an error
    // out-parameter that is NULL. The wrapper tolerates a NULL GError **.
    let (first, second) = unsafe {
        let first = camel_store_get_folder_sync(
            account.store,
            c"Work".as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let second = camel_store_get_folder_sync(
            account.store,
            c"Work".as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        (first, second)
    };

    assert!(!first.is_null(), "the wrapper opened no folder");
    assert_eq!(first, second, "a second folder over the same mailbox");

    // SAFETY: one reference each, both handed over by the wrapper.
    unsafe {
        g_object_unref(first.cast());
        g_object_unref(second.cast());
    }
}

// ---------------------------------------------------------------------------
// and the three folders Camel asks for by purpose rather than by name

/// A store whose inbox is not where a name-matching provider would look
/// for it. It is nested under another mailbox, called something else
/// entirely. A decoy mailbox named `inbox` sits at the top level.
///
/// The decoy is what `CamelStoreClass`'s inherited implementation opens. It
/// asks `get_folder_sync` for the folder called `inbox` in exactly that
/// case. An account laid out like this tells the override apart from the
/// default it replaces. Camel's own IMAPX does the same thing one spelling
/// up, matching a folder's name against `"INBOX"`. Both are IMAP
/// conventions, not facts about mail stores. RFC 8621 §2 gives a mailbox a
/// `role`, and says nothing about its name or where in the hierarchy it
/// sits.
fn with_inbox() -> (MockServer, Account, Id) {
    let server = MockServer::builder().start();
    let inbox = edit(&server, |account| {
        let accounts = account.seed_mailbox("Accounts", None);
        account.seed_mailbox("inbox", None);
        account.seed_child_mailbox("Posteingang", Some(role::INBOX), &accounts)
    });
    let account = Account::open();
    account.connect(sync_against(&server));
    (server, account, inbox)
}

/// One "open the folder for this purpose" call and both of its answers, owned
/// the way Camel owns them.
///
/// The three wrappers have one signature, so one type covers all of them.
/// Which of the three was asked is decided by the constructor.
struct Purpose {
    folder: *mut CamelFolder,
    error: *mut GError,
}

impl Purpose {
    /// Through the public wrapper, which is how Evolution asks. The wrapper
    /// returns NULL without even reaching the store if the class left the
    /// vfunc unset, so calling it also pins the override in place.
    fn asked(
        store: *mut CamelStore,
        wrapper: unsafe extern "C" fn(
            *mut CamelStore,
            *mut gio_sys::GCancellable,
            *mut *mut GError,
        ) -> *mut CamelFolder,
    ) -> Self {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `store` is a live store of ours, or NULL, which every one
        // of these wrappers type-checks. `error` is writable and currently
        // NULL.
        let folder = unsafe { wrapper(store, ptr::null_mut(), &mut error) };
        Self { folder, error }
    }

    fn inbox(store: *mut CamelStore) -> Self {
        Self::asked(store, camel_store_get_inbox_folder_sync)
    }

    fn trash(store: *mut CamelStore) -> Self {
        Self::asked(store, camel_store_get_trash_folder_sync)
    }

    fn junk(store: *mut CamelStore) -> Self {
        Self::asked(store, camel_store_get_junk_folder_sync)
    }

    fn path(&self) -> String {
        assert!(!self.folder.is_null(), "no folder to name");
        // SAFETY: a live folder of ours, whose name it owns and outlives.
        unsafe {
            std::ffi::CStr::from_ptr(camel_folder_get_full_name(self.folder))
                .to_string_lossy()
                .into_owned()
        }
    }

    fn mailbox(&self) -> Id {
        assert!(!self.folder.is_null(), "no folder to ask");
        // SAFETY: as above; the borrow ends inside this function.
        unsafe { JmapFolder::borrow(self.folder) }
            .expect("a folder of ours")
            .mailbox()
            .expect("a folder with no mailbox behind it")
    }

    /// What Camel believes about the folder it handed back.
    fn flags(&self) -> eds_sys::CamelFolderFlags {
        assert!(!self.folder.is_null(), "no folder to ask");
        // SAFETY: a live folder of ours.
        unsafe { camel_folder_get_flags(self.folder) }
    }
}

impl Drop for Purpose {
    fn drop(&mut self) {
        // SAFETY: the call handed over one reference to the folder and
        // ownership of the error.
        unsafe {
            if !self.folder.is_null() {
                g_object_unref(self.folder.cast());
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// The account's inbox is the mailbox whose role says so, not the one whose
/// name does, and not a top-level one. Left to the inherited implementation,
/// this account opens the decoy instead: a folder the user's incoming
/// filters would then run over.
#[test]
fn the_inbox_is_the_mailbox_holding_the_inbox_role() {
    let (_server, account, inbox) = with_inbox();

    let opened = Purpose::inbox(account.store);

    assert!(opened.error.is_null(), "opening the inbox set an error");
    assert_eq!(opened.path(), "Accounts/Posteingang");
    assert_eq!(opened.mailbox(), inbox);
}

/// Evolution opens the inbox both ways: by purpose at startup, and by path
/// when the user clicks it in the folder tree. Two `CamelFolder`s over one
/// mailbox would mean two summaries and two sets of flags. Going through
/// `camel_store_get_folder_sync`, rather than building a folder here, puts
/// the answer through the store's folder bag. That is where the first of
/// the two calls left it.
#[test]
fn the_inbox_is_the_folder_camel_already_has_open_for_that_path() {
    let (_server, account, _) = with_inbox();

    let by_purpose = Purpose::inbox(account.store);
    // SAFETY: a live store of ours, a NUL-terminated path, and a NULL
    // GError **, which the wrapper tolerates.
    let by_path = unsafe {
        camel_store_get_folder_sync(
            account.store,
            c"Accounts/Posteingang".as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };

    assert!(!by_path.is_null(), "the path opened no folder");
    assert_eq!(
        by_purpose.folder, by_path,
        "a second folder over the same mailbox"
    );

    // SAFETY: one reference, handed over by the wrapper.
    unsafe { g_object_unref(by_path.cast()) };
}

/// An account whose server assigns no roles. RFC 8621 §2 makes `role`
/// nullable, so this is a legal account, not a broken one. Camel still asked
/// for the inbox, though, and there is no such thing as half a folder.
/// Picking the mailbox called "Inbox" would be the provider guessing where
/// the user's mail arrives. Guessing wrong means new mail filtered into a
/// folder nobody reads.
#[test]
fn an_account_with_no_inbox_role_has_no_inbox_to_open() {
    let server = MockServer::builder().start();
    edit(&server, |account| account.seed_mailbox("Inbox", None));
    let account = Account::open();
    account.connect(sync_against(&server));

    let opened = Purpose::inbox(account.store);

    assert!(opened.folder.is_null(), "a folder for a role nobody claims");
    assert!(!opened.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*opened.error).domain, camel_store_error_quark());
        assert_eq!((*opened.error).code, CAMEL_STORE_ERROR_NO_FOLDER as i32);
    }
}

/// The same second look `get_folder_sync` takes, for the same reason. Camel
/// asks a store for its inbox early, because this is where the incoming
/// filters run. An account whose inbox arrived after the listing this store
/// is holding would otherwise report having none, until something else
/// refreshed it.
#[test]
fn an_inbox_that_appeared_since_the_listing_is_found_by_looking_again() {
    let server = MockServer::builder().start();
    edit(&server, |account| account.seed_mailbox("Work", None));
    let account = Account::open();
    account.connect(sync_against(&server));
    assert!(
        Purpose::inbox(account.store).folder.is_null(),
        "an inbox before there was one"
    );

    edit(&server, |state| {
        state.create_mailbox("Inbox", Some(role::INBOX), None)
    });

    let opened = Purpose::inbox(account.store);
    assert!(opened.error.is_null(), "opening the inbox set an error");
    assert_eq!(opened.path(), "Inbox");
}

/// The other NULL, told apart from the one above by the error alone.
#[test]
fn a_disconnected_store_has_no_inbox_to_open() {
    let account = Account::open();
    // Offline, so the store does not try to connect.
    account.set_online(false);

    let opened = Purpose::inbox(account.store);

    assert!(opened.folder.is_null(), "a disconnected store opened one");
    assert!(!opened.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*opened.error).domain, camel_service_error_quark());
        assert_eq!(
            (*opened.error).code,
            CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
        );
    }
}

/// The same guard as the other two vfuncs', reached the same way. The
/// wrapper asserts `CAMEL_IS_STORE`, so a NULL instance can only arrive
/// through the class pointer.
#[test]
fn a_null_store_has_no_inbox_either() {
    let mut error: *mut GError = ptr::null_mut();

    // SAFETY: referencing the class installs the vfunc. NULL is exactly
    // the instance pointer under test, and `error` is writable and NULL.
    let folder = unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfunc = (*class).get_inbox_folder_sync.expect("the vfunc");
        let folder = vfunc(ptr::null_mut(), ptr::null_mut(), &mut error);
        g_type_class_unref(class.cast());
        folder
    };

    assert!(folder.is_null());
    assert!(!error.is_null(), "no reason given");
    // SAFETY: owned by us, set above.
    unsafe { glib_sys::g_error_free(error) };
}

// ---------------------------------------------------------------------------
// and the other two: where deleted mail and spam are delivered

/// An account whose trash and junk are named and placed the way a real
/// server is free to. They sit nested, in the user's own language, under
/// another mailbox. Decoys called `Trash` and `Junk` sit at the top level,
/// claiming no role at all.
///
/// The decoys are what a provider that matched on names would open, and what
/// makes this account tell the two apart. RFC 8621 §2 gives a mailbox a
/// `role`. Its name is only a label for the user.
fn with_trash_and_junk() -> (MockServer, Account, Id, Id) {
    let server = MockServer::builder().start();
    let (trash, junk) = edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Trash", None);
        account.seed_mailbox("Junk", None);
        let system = account.seed_mailbox("System", None);
        (
            account.seed_child_mailbox("Papierkorb", Some(role::TRASH), &system),
            account.seed_child_mailbox("Werbung", Some(role::JUNK), &system),
        )
    });
    let account = Account::open();
    account.connect(sync_against(&server));
    (server, account, trash, junk)
}

/// "The folder in @store into which trash is delivered". For a JMAP
/// account that is the mailbox holding the `trash` role, and nothing else.
/// Camel's own answer, the one this override replaces, is a virtual folder
/// over the `DELETED` flag. That flag is local to this client: no JMAP
/// keyword carries it. A message another client moved to trash is not in
/// it. A message this client deleted is in no folder any other client can
/// see.
#[test]
fn the_trash_is_the_mailbox_holding_the_trash_role() {
    let (_server, account, trash, _) = with_trash_and_junk();

    let opened = Purpose::trash(account.store);

    assert!(opened.error.is_null(), "opening the trash set an error");
    assert_eq!(opened.path(), "System/Papierkorb");
    assert_eq!(opened.mailbox(), trash);
    // Nothing about the folder says "trash" yet. Camel's wrapper does not
    // mark what a store hands it, so `CAMEL_FOLDER_IS_TRASH` stays off until
    // something sets it. `crate::folder`'s `flags` is where that decision
    // will be made. It is not part of this increment; see the note there.
    assert_eq!(opened.flags(), CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY);
}

/// The same applies to junk. `$junk` is a JMAP keyword, so Camel's virtual
/// folder over the `JUNK` flag would not be empty here. It would be a
/// second, differently populated spam folder next to the account's own.
/// The server files spam into the mailbox. Marking a message read on a
/// phone does not move it out of a search.
#[test]
fn the_junk_is_the_mailbox_holding_the_junk_role() {
    let (_server, account, _, junk) = with_trash_and_junk();

    let opened = Purpose::junk(account.store);

    assert!(opened.error.is_null(), "opening the junk set an error");
    assert_eq!(opened.path(), "System/Werbung");
    assert_eq!(opened.mailbox(), junk);
    // Without this flag, the message list of Evolution hides each message
    // that has `$junk`, also in this folder.
    assert_eq!(
        opened.flags(),
        CAMEL_FOLDER_HAS_SUMMARY_CAPABILITY | CAMEL_FOLDER_IS_JUNK
    );
}

/// The same folder Camel already has open for that path, for the same
/// reason as the inbox. Evolution reaches the trash both ways: by purpose
/// when the user empties it, by path when they click it. Two `CamelFolder`s
/// over one mailbox would mean two summaries and two sets of flags.
#[test]
fn the_trash_is_the_folder_camel_already_has_open_for_that_path() {
    let (_server, account, _, _) = with_trash_and_junk();

    let by_purpose = Purpose::trash(account.store);
    // SAFETY: a live store of ours, a NUL-terminated path, and a NULL
    // GError **, which the wrapper tolerates.
    let by_path = unsafe {
        camel_store_get_folder_sync(
            account.store,
            c"System/Papierkorb".as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    };

    assert!(!by_path.is_null(), "the path opened no folder");
    assert_eq!(
        by_purpose.folder, by_path,
        "a second folder over the same mailbox"
    );

    // SAFETY: one reference, handed over by the wrapper.
    unsafe { g_object_unref(by_path.cast()) };
}

/// An account whose server assigns neither role. This is legal, like the
/// role-less inbox, and answered the same way. Camel documents NULL as
/// meaning both "no such folder exists" and "it went wrong", but the error
/// is set regardless. The account plainly has mailboxes called `Trash` and
/// `Junk`, and a silent NULL would leave nothing saying why neither of them
/// is the trash.
#[test]
fn an_account_with_no_trash_or_junk_role_has_neither_to_open() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Trash", None);
        account.seed_mailbox("Junk", None)
    });
    let account = Account::open();
    account.connect(sync_against(&server));

    for opened in [Purpose::trash(account.store), Purpose::junk(account.store)] {
        assert!(opened.folder.is_null(), "a folder for a role nobody claims");
        assert!(!opened.error.is_null(), "no reason given");
        // SAFETY: the error is the one the vfunc set, checked non-NULL above.
        unsafe {
            assert_eq!((*opened.error).domain, camel_store_error_quark());
            assert_eq!((*opened.error).code, CAMEL_STORE_ERROR_NO_FOLDER as i32);
        }
    }
}

/// The second look the other two openers take, for the same reason. A
/// mailbox the user made in webmail after this store listed the account is
/// one the server would file deleted mail into. Reporting no trash until
/// something else refreshed would send the next delete nowhere.
#[test]
fn a_trash_that_appeared_since_the_listing_is_found_by_looking_again() {
    let server = MockServer::builder().start();
    edit(&server, |account| account.seed_mailbox("Inbox", None));
    let account = Account::open();
    account.connect(sync_against(&server));
    assert!(
        Purpose::trash(account.store).folder.is_null(),
        "a trash before there was one"
    );

    edit(&server, |state| {
        state.create_mailbox("Bin", Some(role::TRASH), None)
    });

    let opened = Purpose::trash(account.store);
    assert!(opened.error.is_null(), "opening the trash set an error");
    assert_eq!(opened.path(), "Bin");
}

/// The other NULL, told apart from the one above by the error alone.
#[test]
fn a_disconnected_store_has_no_trash_or_junk_to_open() {
    let account = Account::open();
    // Offline, so the store does not try to connect.
    account.set_online(false);

    for opened in [Purpose::trash(account.store), Purpose::junk(account.store)] {
        assert!(opened.folder.is_null(), "a disconnected store opened one");
        assert!(!opened.error.is_null(), "no reason given");
        // SAFETY: the error is the one the vfunc set, checked non-NULL above.
        unsafe {
            assert_eq!((*opened.error).domain, camel_service_error_quark());
            assert_eq!(
                (*opened.error).code,
                CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
            );
        }
    }
}

/// The same guard as every other vfunc here, reached through the class
/// because the wrappers assert `CAMEL_IS_STORE`.
#[test]
fn a_null_store_has_no_trash_or_junk_either() {
    // SAFETY: referencing the class installs the vfuncs. NULL is exactly
    // the instance pointer under test, and each `error` is writable and NULL.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfuncs = [
            (*class).get_trash_folder_sync.expect("the trash vfunc"),
            (*class).get_junk_folder_sync.expect("the junk vfunc"),
        ];
        for vfunc in vfuncs {
            let mut error: *mut GError = ptr::null_mut();
            let folder = vfunc(ptr::null_mut(), ptr::null_mut(), &mut error);
            assert!(folder.is_null());
            assert!(!error.is_null(), "no reason given");
            glib_sys::g_error_free(error);
        }
        g_type_class_unref(class.cast());
    }
}

/// The other half of the same decision, and the visible one. Camel's
/// listing wrapper adds `.#evolution/Trash` and `.#evolution/Junk` to
/// whatever a store answers with, for as long as the store's flags claim it
/// wants them. A JMAP account that kept them would show the user two trash
/// folders. One is the server's, where their phone puts deleted mail. The
/// other is a search over a flag only this client ever sets. The account
/// would also show two junk folders, disagreeing about what spam is.
///
/// This test calls the wrapper, not the vfunc, because the virtual folders
/// are the wrapper's doing: the vfunc never sees them.
#[test]
fn the_listing_offers_no_virtual_trash_or_junk_beside_the_accounts_own() {
    let (_server, account, _, _) = with_trash_and_junk();

    let mut paths = Vec::new();
    // SAFETY: a live store of ours, a NULL `top` (the whole account), and an
    // error out-parameter the wrapper tolerates being NULL. The forest is
    // walked and then freed with the function Camel's contract names.
    unsafe {
        let head = camel_store_get_folder_info_sync(
            account.store,
            ptr::null(),
            RECURSIVE,
            ptr::null_mut(),
            ptr::null_mut(),
        );
        collect(head, &mut paths);
        camel_folder_info_free(head);
    }

    assert_eq!(
        paths,
        [
            "Inbox",
            "Junk",
            "System",
            "System/Papierkorb",
            "System/Werbung",
            "Trash"
        ],
        "the listing gained a folder the account does not have"
    );
}

// ---------------------------------------------------------------------------
// initial_setup_sync: what the account wizard learns about Sent and Drafts

/// An account whose Sent and Drafts are named and placed the way a real
/// server is free to. They are nested, in the user's own language, with
/// decoys carrying no role at the top level.
fn with_sent_and_drafts() -> (MockServer, Account, Id, Id) {
    let server = MockServer::builder().start();
    let (sent, drafts) = edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Sent", None);
        account.seed_mailbox("Drafts", None);
        let system = account.seed_mailbox("System", None);
        (
            account.seed_child_mailbox("Gesendet", Some(role::SENT), &system),
            account.seed_child_mailbox("Entwuerfe", Some(role::DRAFTS), &system),
        )
    });
    let account = Account::open();
    account.connect(sync_against(&server));
    (server, account, sent, drafts)
}

/// One `initial_setup_sync` call and its answer, owned the way Camel owns it.
struct Setup {
    save: *mut GHashTable,
    error: *mut GError,
    ok: gboolean,
}

impl Setup {
    /// Through the public wrapper, which is how Evolution's account wizard
    /// asks. The wrapper creates the hash table the vfunc inserts into.
    fn run(store: *mut CamelStore) -> Self {
        let mut save: *mut GHashTable = ptr::null_mut();
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: `store` is a live store of ours or NULL, and both
        // out-parameters are writable and currently NULL.
        let ok = unsafe {
            camel_store_initial_setup_sync(store, &mut save, ptr::null_mut(), &mut error)
        };
        Self { save, error, ok }
    }

    fn get(&self, key: &CStr) -> Option<String> {
        if self.save.is_null() {
            return None;
        }
        // SAFETY: `save` is a live table for the length of this call, and a
        // non-NULL answer is a NUL-terminated string it owns.
        unsafe {
            let value = g_hash_table_lookup(self.save, key.as_ptr().cast());
            (!value.is_null()).then(|| CStr::from_ptr(value.cast()).to_string_lossy().into_owned())
        }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        // SAFETY: `save`, if not NULL, is the table the wrapper transferred
        // ownership of; `error`, if not NULL, is ours to free.
        unsafe {
            if !self.save.is_null() {
                g_hash_table_destroy(self.save);
            }
            if !self.error.is_null() {
                glib_sys::g_error_free(self.error);
            }
        }
    }
}

/// The account wizard learns both roles' Camel paths. They are keyed the
/// way `e_mail_store_save_initial_setup_sync` reads them: a `sent-folder` key
/// and a `drafts-folder` key, each carrying the path, not the display name.
#[test]
fn initial_setup_reports_sent_and_drafts_by_role() {
    let (_server, account, _, _) = with_sent_and_drafts();

    let setup = Setup::run(account.store);

    assert_eq!(setup.ok, GTRUE, "initial setup failed");
    assert!(setup.error.is_null(), "initial setup set an error");
    assert_eq!(
        setup.get(CAMEL_STORE_SETUP_SENT_FOLDER),
        Some("System/Gesendet".to_owned())
    );
    assert_eq!(
        setup.get(CAMEL_STORE_SETUP_DRAFTS_FOLDER),
        Some("System/Entwuerfe".to_owned())
    );
}

/// The Junk folder of the settings gets the path of the mailbox with the
/// `junk` role, so the Defaults page of Evolution shows the folder in use.
#[test]
fn initial_setup_fills_the_junk_folder_setting() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        let system = account.seed_mailbox("System", None);
        account.seed_child_mailbox("Unerwuenscht", Some(role::JUNK), &system)
    });
    let account = Account::open();
    account.connect(sync_against(&server));

    let setup = Setup::run(account.store);

    assert_eq!(setup.ok, GTRUE, "initial setup failed");
    assert_eq!(
        setup.get(c"Backend:Jmap Backend:real-junk-path:s"),
        Some("System/Unerwuenscht".to_owned())
    );
    // "Lookup Folders" of the Defaults page unticks the box before the lookup.
    assert_eq!(
        setup.get(c"Backend:Jmap Backend:use-real-junk-path:b"),
        Some("true".to_owned())
    );
}

/// An account whose server assigns neither role. This is legal, like the
/// role-less inbox elsewhere in this file, and answered the way the vfunc's
/// own contract states: succeed, with nothing to save.
#[test]
fn initial_setup_reports_nothing_for_roles_nobody_claims() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX))
    });
    let account = Account::open();
    account.connect(sync_against(&server));

    let setup = Setup::run(account.store);

    assert_eq!(setup.ok, GTRUE, "initial setup failed");
    assert!(setup.error.is_null(), "initial setup set an error");
    assert!(
        setup.save.is_null(),
        "something saved for roles nobody claims"
    );
}

/// The other failure, told apart from the one above by the error. A store
/// that never connected has no tree to read a role from at all.
#[test]
fn a_disconnected_store_has_nothing_to_set_up() {
    let account = Account::open();

    let setup = Setup::run(account.store);

    assert_eq!(setup.ok, GFALSE, "a disconnected store set anything up");
    assert!(!setup.error.is_null(), "no reason given");
    // SAFETY: the error is the one the vfunc set, checked non-NULL above.
    unsafe {
        assert_eq!((*setup.error).domain, camel_service_error_quark());
        assert_eq!(
            (*setup.error).code,
            CAMEL_SERVICE_ERROR_NOT_CONNECTED as i32
        );
    }
}

/// The same guard as every other vfunc here, reached through the class
/// because the wrapper asserts `CAMEL_IS_STORE`.
#[test]
fn a_null_store_has_nothing_to_set_up_either() {
    // SAFETY: referencing the class installs the vfunc. NULL is exactly
    // the instance pointer under test, and `error` is writable and NULL.
    // The vfunc is called directly, bypassing the wrapper that would
    // otherwise refuse a NULL store before ever reaching it.
    unsafe {
        let class = g_type_class_ref(store_type()).cast::<CamelStoreClass>();
        let vfunc = (*class).initial_setup_sync.expect("the vfunc");
        let mut error: *mut GError = ptr::null_mut();
        let ok = vfunc(
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(ok, GFALSE);
        assert!(!error.is_null(), "no reason given");
        glib_sys::g_error_free(error);
        g_type_class_unref(class.cast());
    }
}

// ---------------------------------------------------------------------------
// which folders Send / Receive checks for new mail

/// A listing with all four cases in it: the inbox, a folder the user
/// ticked, and one they unticked. A fourth folder is kept in the answer only
/// because something below it is ticked.
///
/// Every mailbox states whether it is subscribed, rather than leaving the
/// property out, for the reason [`ticked`] gives.
fn checkable() -> FolderTree {
    let mailbox = |id: &str, name: &str, parent: Option<&str>, role: Option<&str>, ticked| {
        let mut mailbox = Mailbox::new(name)
            .with_id(Id::new(id))
            .is_subscribed(ticked);
        if let Some(parent) = parent {
            mailbox = mailbox.with_parent_id(Id::new(parent));
        }
        if let Some(role) = role {
            mailbox = mailbox.with_role(role);
        }
        mailbox
    };
    FolderTree::from_mailboxes(&[
        mailbox("M1", "Inbox", None, Some(role::INBOX), true),
        mailbox("M2", "Lists", None, None, true),
        mailbox("M3", "Old", None, None, false),
        mailbox("M4", "Work", None, None, false),
        mailbox("M5", "Invoices", Some("M4"), None, true),
    ])
    .expect("a well-formed mailbox list")
}

/// The folders of a listing that Evolution would check for new mail, by path.
///
/// This is `get_folders` out of Evolution's `mail-send-recv.c`. It walks the
/// forest `get_folder_info_sync` answered with and asks
/// `camel_store_can_refresh_folder` about each info in it. This test calls
/// the wrapper, not the class pointer, because that is the call Evolution
/// makes. It is also the wrapper that refuses a store whose slot is empty.
fn checked(tree: &FolderTree, store: *mut CamelStore) -> Vec<String> {
    let chain = FolderInfoChain::from_tree(tree);
    let mut checked = Vec::new();
    // SAFETY: the chain is the forest just built and still owned here, so
    // every info in it is live and its `full_name` is NUL-terminated.
    // `store` is a real `CamelStore` of ours, which the wrapper type-checks.
    // The error out-parameter is NULL, which the wrapper tolerates.
    unsafe {
        walk(chain.as_ptr(), &mut |info| {
            if camel_store_can_refresh_folder(store, info, ptr::null_mut()) != GFALSE {
                checked.push(
                    std::ffi::CStr::from_ptr((*info).full_name)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        })
    };
    checked
}

/// Depth-first over a sibling chain and its children, parents first. This
/// is the order Evolution's `get_folders` walks one in.
///
/// # Safety
///
/// `head` is NULL or the head of a live `CamelFolderInfo` sibling chain.
unsafe fn walk(head: *mut CamelFolderInfo, visit: &mut impl FnMut(*mut CamelFolderInfo)) {
    let mut info = head;
    while !info.is_null() {
        visit(info);
        unsafe {
            walk((*info).child, visit);
            info = (*info).next;
        }
    }
}

/// What the vfunc is for: Evolution asks it once per folder to build the
/// list Send / Receive refreshes. A folder that answers no is one whose new
/// mail the user never hears about until they click it.
///
/// The rule is the inbox plus the folders the user ticked. Two of the four
/// cases are the interesting ones. `Old` is unticked and stays out, which is
/// the whole point of a tick. `Work` is unticked too, and is only in the
/// listing because `Work/Invoices` under it is ticked (see `ticked` in
/// `crate::folders`). So `Work` is a folder the user does not see and must
/// not be checked, while the ticked folder below it must be checked.
#[test]
fn send_receive_checks_the_inbox_and_the_folders_the_user_ticked() {
    let account = Account::open();

    assert_eq!(
        checked(&checkable(), account.store),
        ["Inbox", "Lists", "Work/Invoices"]
    );
}

/// The one folder that is checked whether or not it is ticked. Mail
/// arrives in the inbox by definition. An account whose inbox is never
/// checked never reports new mail at all. This is the rule `CamelStore`'s
/// own default implements; the override widens it, rather than replacing
/// it.
#[test]
fn the_inbox_is_checked_even_when_the_user_unticked_it() {
    let account = Account::open();
    let tree = FolderTree::from_mailboxes(&[Mailbox::new("Inbox")
        .with_id(Id::new("M1"))
        .with_role(role::INBOX)
        .is_subscribed(false)])
    .expect("a well-formed mailbox list");

    assert_eq!(checked(&tree, account.store), ["Inbox"]);
}

/// Why the override has to exist at all. Left to `CamelStore`'s inherited
/// answer, a ticked folder that is not the inbox is not checked for new
/// mail.
///
/// This test calls the parent class directly. A Camel that widened its own
/// default fails here with a clear message, instead of leaving this
/// provider carrying an override nobody needs any more.
#[test]
fn the_inherited_answer_checks_nothing_but_the_inbox() {
    let account = Account::open();
    let chain = FolderInfoChain::from_tree(&checkable());
    let mut checked = Vec::new();

    // SAFETY: the store type is registered and its class initialised, so
    // the parent's class is live. Every info in the chain is owned here.
    // The error out-parameter is NULL, which the default tolerates.
    unsafe {
        let class = g_type_class_ref(store_type());
        let parent = g_type_class_peek(camel_offline_store_get_type()).cast::<CamelStoreClass>();
        assert!(!parent.is_null(), "the parent class is not initialised");
        let inherited = (*parent)
            .can_refresh_folder
            .expect("CamelStore stopped answering the refresh question");
        walk(chain.as_ptr(), &mut |info| {
            if inherited(account.store, info, ptr::null_mut()) != GFALSE {
                checked.push(
                    std::ffi::CStr::from_ptr((*info).full_name)
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        });
        g_type_class_unref(class);
    }

    assert_eq!(
        checked,
        ["Inbox"],
        "CamelStore's default has changed; the override may no longer be needed"
    );
}

/// Opening a folder that has server-side messages answers a non-empty summary
/// on the very first open, without requiring a second open or manual refresh.
///
/// Operator-observed 2026-08-27 on a freshly added account: the first view of
/// the Inbox listed "no messages" until cycling away and back.
#[test]
fn opening_a_folder_with_messages_answers_non_empty_summary_on_first_open() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_email(EmailSeed::new(
            inbox.clone(),
            ("Alice", "alice@example.com"),
            "Welcome",
            "Welcome to JMAP!",
            "2026-01-01T09:00:00Z",
        ));
        account.seed_email(EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "Hello",
            "Hello world!",
            "2026-01-02T10:00:00Z",
        ));
    }

    let account = Account::open();
    account.connect(sync_against(&server));

    let path = CString::new("Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a NUL-terminated path, and an error out-parameter.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(!folder.is_null(), "opening folder returned NULL");
    assert!(error.is_null(), "opening folder set error");

    // On the FIRST open (no second open, no manual refresh), summary must contain the 2 messages.
    unsafe {
        assert_eq!(
            eds_sys::camel_folder_get_message_count(folder),
            2,
            "opening a folder with server-side messages must answer a non-empty summary on the first open"
        );
        let array = eds_sys::compat::folder_dup_uids(folder);
        assert!(!array.is_null());
        assert_eq!((*array).len, 2);
        eds_sys::compat::folder_free_uids(folder, array);
        g_object_unref(folder.cast());
    }
}

/// Item 176(b) of the roadmap: a restart with no network. Camel asks a store
/// for its folder tree long before it decides an account is offline, so a
/// store that answers `Disconnected` here shows the user an empty account,
/// even though a previous, connected process already knew its folders.
///
/// `Account::open_at` opens a second, never-connected store at the first
/// one's directory, the same `user-cache-dir` and service uid a real restart
/// reuses. This needs a real `CamelService` (`account.cache_dir()` is how
/// the store finds its cache file), unlike most of this file's tests, which
/// use `JmapStore::detached()`.
#[test]
fn a_restarted_store_with_no_connection_serves_the_last_listed_folder_tree() {
    let server = MockServer::builder().start();
    edit(&server, |account| {
        account.seed_mailbox("Inbox", Some(role::INBOX));
        account.seed_mailbox("Archive", Some(role::ARCHIVE));
    });

    let first = Account::open().keep_directory();
    first.connect(sync_against(&server));
    let listed = first
        .jmap()
        .folders(RECURSIVE)
        .expect("a connected store lists its folders");
    let listed_paths = paths(&listed);
    let directory = first.directory();
    drop(first);

    // A fresh store at the same directory, never connected: what a new
    // process sees on an offline restart.
    let restarted = Account::open_at(directory);
    let restarted_tree = restarted
        .jmap()
        .folders(CACHED)
        .expect("a restarted store with a cached listing must not report itself disconnected");

    assert_eq!(
        paths(&restarted_tree),
        listed_paths,
        "the restarted store's cached folder tree must match what the last connected process listed"
    );
}
