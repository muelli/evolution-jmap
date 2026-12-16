// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Live-server check for ROADMAP item 214: a revoked shared mailbox must
//! drop out of `folder_tree_with_shared`'s merge instead of failing the
//! whole listing.
//!
//! `shared_folder_tree.rs`'s
//! `a_revoked_shared_account_drops_out_of_the_merge_instead_of_failing_the_listing`
//! proves this against `jmap-mock`, where the revoked account's `Mailbox/get`
//! is scripted to answer `accountNotFound`. This file is the live-server
//! counterpart: a real revoke on a real server, to confirm the server
//! actually answers that way and the grantee's session still lists the
//! revoked account until its next refresh, the condition the fix relies on.
//!
//! Uses `mayReadItems`, not `mayRead`: `Mailbox.shareWith` is an
//! `AddressBookRights`-shaped grant with its own property names (RFC 8621
//! and the `jmap-mock` fixtures in `live_server_shared_mailbox.rs` agree),
//! and Stalwart 1.2.1 rejects the AddressBook/Calendar-only `mayRead` here.
//!
//! ## Running it
//!
//! See `docs/manual-test-live-server.md`. Set `JMAP_LIVE_SERVER_URL`,
//! `JMAP_LIVE_SERVER_WRITE_USER`/`_PASSWORD` (the owner) and
//! `JMAP_LIVE_SERVER_RECIPIENT_USER`/`_PASSWORD` (the grantee), then:
//!
//! ```console
//! $ cargo test -p evolution-jmap-mail-sync --test live_server_shared_folder_tree_revoke -- --ignored
//! ```

use jmap_mail_sync::MailSync;
use jmap_proto::mail::Mailbox;
use jmap_proto::principals::PrincipalQueryFilter;
use jmap_proto::session::{CAPABILITY_MAIL, CAPABILITY_PRINCIPALS};
use jmap_test_support::{connect_owner, connect_recipient_with_user, unique_suffix};
use serde_json::json;

/// Grants `mayReadItems`, confirms the mailbox merges into the recipient's
/// folder tree, revokes the grant, then confirms a fresh
/// `folder_tree_with_shared` call still succeeds and no longer lists the
/// mailbox, with no account-level error reaching the caller.
#[test]
#[ignore = "needs a real JMAP server; see docs/manual-test-live-server.md"]
fn a_revoked_shared_mailbox_drops_out_of_the_live_folder_tree_merge() {
    let Some((owner, _owner_address)) = connect_owner() else {
        eprintln!(
            "JMAP_LIVE_SERVER_WRITE_USER/_PASSWORD not set; skipping the shared folder tree revoke test"
        );
        return;
    };
    let Some((recipient, recipient_address)) = connect_recipient_with_user() else {
        eprintln!(
            "JMAP_LIVE_SERVER_RECIPIENT_USER/_PASSWORD not set; skipping the shared folder tree revoke test"
        );
        return;
    };
    if !recipient
        .session()
        .capabilities
        .contains_key(CAPABILITY_PRINCIPALS)
    {
        eprintln!(
            "server does not advertise {CAPABILITY_PRINCIPALS}; skipping the shared folder tree revoke test"
        );
        return;
    }

    let owner_account_id = owner
        .primary_account(CAPABILITY_MAIL)
        .expect("the write-test account needs the mail capability");

    let recipient_principal_id = owner
        .principal_query(
            &owner_account_id,
            PrincipalQueryFilter::email(&recipient_address),
        )
        .ok()
        .and_then(|ids| ids.into_iter().next())
        .or_else(|| {
            // Some deployments disable directory queries
            // (`Principal/query` answers `forbidden`); resolve the
            // recipient's own principal id instead (RFC 9670 Section 2),
            // the same fallback `live_server_shared_mailbox.rs` uses.
            eprintln!(
                "Principal/query did not resolve the recipient; falling back to the recipient's own currentUserPrincipalId"
            );
            let recipient_account_id = recipient.primary_account(CAPABILITY_PRINCIPALS).ok()?;
            recipient
                .current_user_principal_id(&recipient_account_id)
                .ok()
                .flatten()
        })
        .expect(
            "the owner cannot resolve the recipient's principal id by email or currentUserPrincipalId",
        );

    let suffix = unique_suffix();
    let mailbox = owner
        .mailbox_create(
            &owner_account_id,
            &Mailbox::new(format!("agent-mailsync-shared-revoke-{suffix}")),
        )
        .expect("Mailbox/set create failed against the real server");
    let mailbox_id = mailbox
        .id
        .clone()
        .expect("the server named the new mailbox");

    owner
        .mailbox_update(
            &owner_account_id,
            &mailbox_id,
            json!({"shareWith": {recipient_principal_id.as_str(): {"mayReadItems": true}}}),
        )
        .expect("Mailbox/set shareWith failed against the real server");

    let recipient_account_id = recipient
        .primary_account(CAPABILITY_MAIL)
        .expect("the recipient account needs the mail capability");

    // The session cached at `connect()` predates the grant: a share adds the
    // owner's account to the recipient's own account list (RFC 8620 SS1.6.2),
    // which only a fresh session reflects.
    recipient
        .refresh_session()
        .expect("refreshing the recipient's session failed against the real server");
    let recipient_sync = MailSync::new(recipient, recipient_account_id);

    let (_, before_revoke) = recipient_sync
        .folder_tree_with_shared()
        .expect("folder_tree_with_shared failed against the real server (before the revoke)");
    before_revoke.by_id(&mailbox_id).expect(
        "the shared mailbox should merge into the recipient's own folder tree before the revoke",
    );

    owner
        .mailbox_update(
            &owner_account_id,
            &mailbox_id,
            json!({format!("shareWith/{}", recipient_principal_id.as_str()): null}),
        )
        .expect("Mailbox/set revoke failed against the real server");

    let (_, after_revoke) = recipient_sync.folder_tree_with_shared().expect(
        "folder_tree_with_shared must still succeed after the revoke, \
             not fail the whole listing on the revoked account",
    );
    assert!(
        after_revoke.by_id(&mailbox_id).is_none(),
        "the revoked mailbox must drop out of the merge, not linger in it"
    );

    owner
        .mailbox_destroy(&owner_account_id, &mailbox_id)
        .expect("Mailbox/set destroy failed against the real server (cleanup)");
}
