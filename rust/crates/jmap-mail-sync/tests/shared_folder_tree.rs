// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `MailSync::folder_tree_with_shared` against a mock server, item 163's
//! next slice after the pure merge in `tests/shared_tree.rs`.

use jmap_client::{Client, Credentials};
use jmap_mail_sync::{FolderUpdate, ListingUpdate, MailSync};
use jmap_mock::MockServer;
use jmap_proto::Id;

mod common;
use common::Fixture;

#[test]
fn no_shared_accounts_leaves_the_tree_unchanged() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let (_, tree) = fixture.sync().folder_tree_with_shared().unwrap();

    assert!(tree.find("Inbox").is_some());
    assert!(tree.find("Shared").is_none());
}

#[test]
fn a_shared_account_s_own_mailboxes_appear_under_shared() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let shared = Id::new("A2");
    let projects = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None)
    };

    let (_, tree) = fixture.sync().folder_tree_with_shared().unwrap();

    assert!(
        tree.find("Inbox").is_some(),
        "the primary account's own folder stays"
    );
    let shared_projects = tree
        .find("Shared/Bob/Projects")
        .expect("the shared account's folder merges in under its owner");
    assert_eq!(shared_projects.id, projects);
}

#[test]
fn a_rebuild_triggered_by_the_primary_account_still_carries_shared_mailboxes() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let shared = Id::new("A2");
    let projects = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None)
    };

    let sync = fixture.sync();
    let (state, _) = sync.folder_tree_with_shared().unwrap();

    // A structural change to the primary account's own mailboxes, the kind
    // `Mailbox/changes` reports and that makes `folder_tree_since` rebuild
    // the whole tree. The shared account's own mailboxes did not change, but
    // a rebuild must not drop them: only `Mailbox/changes` on the primary
    // account's state decides whether to rebuild, not whether the result
    // still needs the shared merge.
    fixture.edit(|account| account.create_mailbox("Receipts", None, None));

    let tree = match sync.folder_tree_since(&state).unwrap() {
        FolderUpdate::Rebuilt { tree, .. } => tree,
        FolderUpdate::Unchanged(state) => {
            panic!("expected a rebuilt tree, the server reported nothing new at {state}")
        }
    };

    assert!(tree.find("Receipts").is_some(), "the new mailbox is there");
    let shared_projects = tree
        .find("Shared/Bob/Projects")
        .expect("the shared account's folder survives the rebuild");
    assert_eq!(shared_projects.id, projects);
}

#[test]
fn a_revoked_shared_account_drops_out_of_the_merge_instead_of_failing_the_listing() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let shared = Id::new("A2");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }

    let sync = fixture.sync();
    let (_, tree) = sync.folder_tree_with_shared().unwrap();
    assert!(tree.find("Shared/Bob/Projects").is_some());

    // The share is revoked server-side. The client's cached session still
    // lists the account (no `refresh_session` happened), the shape a revoke
    // leaves until the session is next refreshed.
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        state.accounts.remove(&shared);
    }

    let (_, tree) = sync
        .folder_tree_with_shared()
        .expect("a revoked shared account must not fail the whole listing");

    assert!(tree.find("Inbox").is_some(), "the primary account stays");
    assert!(
        tree.find("Shared/Bob/Projects").is_none(),
        "the revoked account's folder is gone, not stale"
    );
}

#[test]
fn a_share_granted_after_the_first_listing_shows_on_the_next_check() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let sync = fixture.sync();
    let (state, _) = sync.folder_tree_with_shared().unwrap();

    // A new grant adds an account to the session, so the server moves its
    // `sessionState`. Only the next response tells the client.
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("A2"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
        state.session_state += 1;
    }

    let tree = match sync.folder_tree_since(&state).unwrap() {
        FolderUpdate::Rebuilt { tree, .. } => tree,
        FolderUpdate::Unchanged(state) => {
            panic!("the new share was missed, the listing stayed at {state}")
        }
    };
    assert!(tree.find("Shared/Bob/Projects").is_some());
}

#[test]
fn a_share_granted_after_the_first_listing_shows_in_the_next_full_listing() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let sync = fixture.sync();
    sync.folder_tree_with_shared().unwrap();

    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(Id::new("A2"), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
        state.session_state += 1;
    }

    let (_, tree) = sync.folder_tree_with_shared().unwrap();
    assert!(tree.find("Shared/Bob/Projects").is_some());
}

#[test]
fn nothing_changing_anywhere_skips_the_full_rebuild() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let shared = Id::new("A2");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }

    let sync = fixture.sync();
    let (state, _) = sync.folder_tree_with_shared().unwrap();

    // Neither the primary account nor the shared account changed. A poll
    // must not pay for a full `Mailbox/get` of either to learn that; a
    // `Mailbox/changes` on each is enough.
    let asked = fixture.server.method_calls().len();
    match sync.folder_tree_since(&state).unwrap() {
        FolderUpdate::Unchanged(_) => {}
        FolderUpdate::Rebuilt { state, .. } => {
            panic!("nothing changed, expected Unchanged, got a rebuild at {state}")
        }
    }

    let calls = fixture.server.method_calls().split_off(asked);
    assert!(
        !calls.iter().any(|call| call == "Mailbox/get"),
        "a full Mailbox/get ran even though nothing changed: {calls:?}"
    );
}

#[test]
fn a_change_to_only_a_shared_account_s_own_mailboxes_still_causes_a_rebuild() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));

    let shared = Id::new("A2");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }

    let sync = fixture.sync();
    let (state, _) = sync.folder_tree_with_shared().unwrap();

    // Only the shared account's own mailboxes change here. `Mailbox/changes`
    // on the primary account's state alone cannot see this: the primary
    // account's own mailboxes never moved. `folder_tree_since` must still
    // notice, by asking for a fresh `folder_tree_with_shared` whenever the
    // account has any shared mail accounts, not only when the primary
    // account's own state moved (ROADMAP item 163).
    let archive = {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&shared)
            .unwrap()
            .create_mailbox("Archive", None, None)
    };

    let tree = match sync.folder_tree_since(&state).unwrap() {
        FolderUpdate::Rebuilt { tree, .. } => tree,
        FolderUpdate::Unchanged(state) => panic!(
            "expected a rebuilt tree: the shared account's own mailbox \
             changed, reported as unchanged at {state}"
        ),
    };

    let shared_archive = tree
        .find("Shared/Bob/Archive")
        .expect("the shared account's new mailbox appears after its own change");
    assert_eq!(shared_archive.id, archive);
}

#[test]
fn the_states_of_the_kept_listing_find_a_change_that_a_later_listing_read() {
    let fixture = Fixture::start();
    fixture.seed_mailbox("Inbox", Some("inbox"));
    let shared = Id::new("A2");
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.seed_mailbox("Projects", None);
    }
    let sync = fixture.sync();
    let kept = sync.list_folders().unwrap();

    fixture.server.with_account_mut(shared, |account| {
        account.create_mailbox("Later", None, None);
    });
    // A caller with two listings at the same time drops one of them.
    let dropped = sync.list_folders().unwrap();

    match sync.list_folders_since(&kept.state, &kept.shared).unwrap() {
        ListingUpdate::Rebuilt(listing) => {
            assert!(listing.tree.find("Shared/Bob/Later").is_some());
        }
        ListingUpdate::Unchanged(state) => {
            panic!("the kept listing does not have the change, but nothing was listed at {state}")
        }
    }
    assert!(matches!(
        sync.list_folders_since(&dropped.state, &dropped.shared)
            .unwrap(),
        ListingUpdate::Unchanged(_)
    ));
}

/// The session lists a shared account whenever its own JMAP capability says
/// so, before any mailbox there grants rights to the caller (as
/// `mailbox_shared_with_a_principal_is_visible_only_to_them` shows for a
/// direct `Mailbox/get`). A listing must still surface this as a real
/// failure: unlike a revoked share (`accountNotFound`), nothing here says
/// the account is gone, so folding it into "drop and keep going" would hide
/// a mailbox the user still expects to see.
#[test]
fn a_shared_account_s_forbidden_error_fails_the_whole_listing() {
    let alice = Id::new("P-alice");
    let bob = Id::new("P-bob");
    let server = MockServer::builder()
        .bearer_token_as("alice-token", alice.clone())
        .start();
    let account_id = server.account_id();

    let shared = Id::new("A2");
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        state
            .account_mut(&account_id)
            .unwrap()
            .current_user_principal_id = Some(alice.clone());
        state
            .account_mut(&account_id)
            .unwrap()
            .seed_mailbox("Inbox", Some("inbox"));

        let sharer = state.add_account(shared.clone(), "Bob");
        sharer.is_personal = false;
        sharer.current_user_principal_id = Some(bob);
        // No `shareWith` grant for `alice` on any of Bob's mailboxes.
        sharer.seed_mailbox("Projects", None);
    }

    let client = Client::connect(server.origin(), Credentials::bearer("alice-token")).unwrap();
    let sync = MailSync::new(client, account_id);

    let error = sync
        .list_folders()
        .expect_err("a shared account's own error must not be swallowed as a revoked share");
    match error {
        jmap_mail_sync::SyncError::Client(error) => assert!(
            !error.is_account_not_found(),
            "expected forbidden, got: {error}"
        ),
        other => panic!("expected a client error, got: {other}"),
    }
}
