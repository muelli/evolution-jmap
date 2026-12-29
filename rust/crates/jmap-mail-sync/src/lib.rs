// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mail synchronisation, in the shape that Camel asks for.
//!
//! One JMAP account is one `CamelJmapStore`. This crate syncs that account:
//! the folders, their messages, and the source of each message. Each entry
//! point maps to one Camel vfunc:
//!
//! - [`MailSync::folder_tree`] maps to `get_folder_info_sync`.
//! - [`MailSync::messages`] fills the `CamelFolderSummary` of a folder.
//! - [`MailSync::message_source`] supplies the bytes that `get_message_sync`
//!   parses.
//!
//! Like `jmap-book-sync` and `jmap-cal-sync`, this crate does not use GObject
//! or the Camel headers. Thus you can test it against `jmap-mockd` on any
//! machine. Two mappings have no equivalent on the address book and calendar
//! side. The first is the path encoding: a mailbox name is a display string,
//! and a Camel path is an identifier. The second is the tree: JMAP uses parent
//! pointers, and Camel uses a linked forest.

pub(crate) mod date;
pub mod error;
pub mod folder;
pub mod identity;
pub mod keywords;
mod mail_check;
pub mod mailboxes;
pub mod message;
mod own_writes;
pub mod path;
pub(crate) mod pointer;
pub mod send;
pub mod shared;
pub mod transport;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use jmap_client::{Client, expect_destroyed, expect_updated};
use jmap_proto::error::method;
use jmap_proto::mail::{Email, EmailImport, EmailQueryFilter, EmailSubmissionQueryFilter, Mailbox};
use jmap_proto::methods::{
    Comparator, Filter, GetRequest, GetResponse, QueryRequest, QueryResponse, SetRequest,
    SetResponse,
};
use jmap_proto::request::{Invocation, Request, ResultReference};
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL};
use jmap_proto::{Id, State, UtcDate};

use mail_check::{Answer, Placed, WriteEpoch};

pub use error::SyncError;
pub use folder::{
    FolderDelta, FolderInfo, FolderListChange, FolderRename, FolderRole, FolderTree,
    folder_tree_from_json, folder_tree_to_json, is_synthetic_folder_id,
};
pub use keywords::{KeywordChange, Keywords};
pub use mail_check::MailCheck;
pub use mailboxes::{Filing, OtherAccount};
pub use message::{
    ListedBlob, MessageFlags, MessageSummary, SOURCE_PROPERTIES, SUMMARY_PROPERTIES,
    download_ceiling,
};
pub use own_writes::OwnWrites;
pub use send::{EarlierSend, Outgoing, OutgoingMailboxes, Refusals, Submitted};
pub use shared::{SharedMailAccount, shared_mail_accounts};
pub use transport::{
    MAIL_PUSH_TYPES, TransportMode, UnifiedPushItem, UnifiedPushSubscription,
    WebSocketTransportConfig,
};

/// The result of a folder-list refresh.
///
/// This type does not apply a delta folder by folder. A Camel path comes from
/// the ancestors of a mailbox. When `Mailbox/changes` reports a renamed parent,
/// it does not report the descendants whose paths also changed. One
/// `Mailbox/get` returns all mailboxes of the account, so any change causes a
/// full rebuild. The delta is useful when it reports no change, which is
/// almost always.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderUpdate {
    /// No change. Use the state for the next request. This state can be
    /// later than the state in the request.
    Unchanged(State),
    /// The current tree, and the state of that listing.
    Rebuilt { state: State, tree: FolderTree },
}

/// The `Mailbox` state of each shared account, as one listing read it.
///
/// Keep this value with the tree of that listing. A state from a different
/// listing can be later than the tree, and a change of a shared account is
/// then lost.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedStates(BTreeMap<Id, State>);

/// The folders of the account and of each shared account, from one listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderListing {
    /// The `Mailbox` state of the account.
    pub state: State,
    pub tree: FolderTree,
    /// Give these states to the next [`MailSync::list_folders_since`].
    pub shared: SharedStates,
}

/// The result of [`MailSync::list_folders_since`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListingUpdate {
    /// No change. Use the state for the next request, with the same
    /// [`SharedStates`].
    Unchanged(State),
    /// The current listing.
    Rebuilt(FolderListing),
}

/// The result of a mailbox refresh that asked the server for the changes.
///
/// Each variant is a different answer, not a different level of confidence:
///
/// - [`MessageUpdate::Unchanged`]: one round trip shows that the folder is
///   current. Almost every poll gets this answer.
/// - [`MessageUpdate::Changed`]: a delta. It does not use the
///   created/updated/destroyed categories. `Email/changes` reports on all
///   messages of the account, but a folder asks about one mailbox. JMAP files
///   a message with an ordinary update to its `mailboxIds`. Thus a delta that
///   names a message does not tell if the message moved in or out of this
///   mailbox. This function gets each named message again and reads its
///   mailbox. `present` contains the full rows that this mailbox holds for the
///   changed messages. `absent` contains the uids that are not in this mailbox
///   now: destroyed, filed in a different mailbox, or never in it.
/// - [`MessageUpdate::Relisted`]: the full mailbox. The server returns it when
///   it cannot calculate changes from the state. This function also returns it
///   when a full listing costs less than the delta (see `catch_up_limit`).
///
/// The caller compares `present` and `absent` with its rows, because only the
/// caller has these rows. On the wire, a message that moved into this mailbox
/// and a message with changed flags are the same delta. The existing row tells
/// which of the two it is.
///
/// `T` is the type of each message of a relist. It is a [`MessageSummary`],
/// unless the caller gives a conversion (see [`MailSync::messages_since_into`]).
#[derive(Debug, Clone, PartialEq)]
pub enum MessageUpdate<T = MessageSummary> {
    /// No mail in the account changed. Use the state for the next request.
    /// This state can be later than the state in the request.
    Unchanged(State),
    /// The rows this mailbox holds for the changed messages, the uids it does
    /// not hold, and the state of this answer.
    Changed {
        state: State,
        /// Rows of this mailbox, oldest first, in the same order as a listing.
        present: Vec<MessageSummary>,
        /// Uids that are not in this mailbox, in sorted order.
        absent: Vec<Id>,
    },
    /// The full mailbox listing, and the state of that listing.
    Relisted { state: State, messages: Vec<T> },
}

/// Synchronises one JMAP mail account.
pub struct MailSync {
    client: Client,
    account_id: Id,
    /// The states of the shared accounts from the last listing of
    /// [`MailSync::folder_tree_with_shared`] or [`MailSync::folder_tree_since`].
    /// Callers that list at the same time keep their own [`SharedStates`].
    shared_mailbox_states: Mutex<BTreeMap<Id, State>>,
    writes: WriteEpoch,
    own_writes: Arc<OwnWrites>,
}

/// The client for one write of mail. No answer from before the end of the
/// write serves a [`MailCheck`] after its start.
struct Writer<'a>(&'a MailSync);

impl std::ops::Deref for Writer<'_> {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.0.client
    }
}

impl Writer<'_> {
    /// [`Client::email_set`], with a record of the states in the answer.
    fn email_set(
        &self,
        request: &SetRequest<Email>,
    ) -> Result<SetResponse<Email>, jmap_client::Error> {
        let response = self.0.client.email_set(request)?;
        let updates = request.update.as_ref().map_or(0, |update| update.len());
        let destroys = request.destroy.as_ref().map_or(0, |destroy| destroy.len());
        // The client divides a larger request, and another client can write
        // between its parts.
        if updates + destroys <= self.0.changes_per_request()
            && let (Some(before), Some(after)) = (&response.old_state, &response.new_state)
        {
            let filed = (request.update.iter().flatten())
                .filter(|(_, patch)| mailboxes::adds_a_mailbox(patch))
                .map(|(uid, _)| uid.clone())
                .collect();
            self.0
                .own_writes
                .record(&request.account_id, before, after, filed);
        }
        Ok(response)
    }

    /// [`Client::email_update`], through [`Self::email_set`].
    fn email_update(
        &self,
        account: &Id,
        uid: &Id,
        patch: serde_json::Value,
    ) -> Result<(), jmap_client::Error> {
        let request = SetRequest::<Email>::new(account.clone()).update(uid.clone(), patch);
        expect_updated(&self.email_set(&request)?, uid)
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        self.0.writes.end();
    }
}

impl MailSync {
    pub fn new(client: Client, account_id: Id) -> Self {
        Self {
            client,
            account_id,
            shared_mailbox_states: Mutex::new(BTreeMap::new()),
            writes: WriteEpoch::new(),
            own_writes: Arc::default(),
        }
    }

    /// Goes on with the record of an earlier connection to the same account.
    pub fn continue_own_writes(&mut self, earlier: Arc<OwnWrites>) {
        self.own_writes = earlier;
    }

    /// The writes of this connection and of those that it continues.
    pub fn own_writes(&self) -> Arc<OwnWrites> {
        Arc::clone(&self.own_writes)
    }

    /// The client for a request that changes mail. Use it for each one.
    fn writer(&self) -> Writer<'_> {
        self.writes.start();
        Writer(self)
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn account_id(&self) -> &Id {
        &self.account_id
    }

    /// All folders of the account, and the state of the listing
    /// (`get_folder_info_sync`).
    ///
    /// One `Mailbox/get` returns the full tree. JMAP cannot get one level only,
    /// mailbox lists are small, and `CAMEL_STORE_FOLDER_INFO_RECURSIVE` asks
    /// for the full tree.
    ///
    /// The state is necessary for [`MailSync::folder_tree_since`]. Without a
    /// state, the only possible refresh is a full listing.
    pub fn folder_tree(&self) -> Result<(State, FolderTree), SyncError> {
        let response = self.client.mailbox_get(&self.account_id)?;
        Ok((response.state, FolderTree::from_mailboxes(&response.list)?))
    }

    /// [`MailSync::list_folders`] for one caller at a time. The states of the
    /// shared accounts stay in this value, for the next
    /// [`MailSync::folder_tree_since`].
    pub fn folder_tree_with_shared(&self) -> Result<(State, FolderTree), SyncError> {
        let listing = self.list_folders()?;
        self.keep_shared_states(listing.shared);
        Ok((listing.state, listing.tree))
    }

    fn keep_shared_states(&self, shared: SharedStates) {
        *self
            .shared_mailbox_states
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = shared.0;
    }

    /// [`MailSync::folder_tree`], merged with the folders of each account that
    /// shares mail with this login ([`FolderTree::merge_shared`]).
    ///
    /// One `Mailbox/get` for each shared account goes through the client of
    /// this account. The states of the shared accounts go to the caller.
    /// Keep them with the tree: two listings can run at the same time, and
    /// the caller keeps only one tree.
    pub fn list_folders(&self) -> Result<FolderListing, SyncError> {
        let (state, tree) = self.folder_tree()?;
        // A new grant shows first as the `sessionState` of the call just made.
        if self.client.is_session_stale() {
            self.client.refresh_session()?;
        }
        let mut pairs = Vec::new();
        let mut states = BTreeMap::new();
        for account in shared_mail_accounts(&self.client.session()) {
            match self.client.mailbox_get(&account.id) {
                Ok(response) => {
                    let shared_tree = FolderTree::from_mailboxes(&response.list)?;
                    states.insert(account.id.clone(), response.state.clone());
                    pairs.push((account, shared_tree));
                }
                // The grantor revoked the share. The cached session still
                // lists the account until the next refresh; drop it from
                // the merge instead of failing the whole listing.
                Err(error) if error.is_account_not_found() => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(FolderListing {
            state,
            tree: tree.merge_shared(&pairs),
            shared: SharedStates(states),
        })
    }

    /// Whether a shared mail account was added, dropped, or changed its own
    /// mailboxes since the listing that read `known`.
    ///
    /// A `Mailbox/changes` per already-known shared account costs far less
    /// than the full `Mailbox/get` a rebuild does, so
    /// [`MailSync::folder_tree_since`] can skip the rebuild entirely when
    /// neither the primary account nor any shared account moved.
    fn shared_accounts_changed(&self, known: &SharedStates) -> Result<bool, SyncError> {
        // A new grant shows first as the `sessionState` of the call just made.
        if self.client.is_session_stale() {
            self.client.refresh_session()?;
        }
        let shared = shared_mail_accounts(&self.client.session());
        let since: Vec<(Id, State)> = {
            let known = &known.0;
            if shared.len() != known.len()
                || shared
                    .iter()
                    .any(|account| !known.contains_key(&account.id))
            {
                return Ok(true);
            }
            shared
                .iter()
                .map(|account| {
                    let state = known
                        .get(&account.id)
                        .cloned()
                        .expect("checked above: every shared account id is known");
                    (account.id.clone(), state)
                })
                .collect()
        };
        for (account_id, since_state) in since {
            match self
                .client
                .all_changes(&account_id, "Mailbox", &since_state)
            {
                Ok(changes) if changes.is_empty() => continue,
                Ok(_) => return Ok(true),
                Err(error) if error.is_account_not_found() => return Ok(true),
                Err(error) if error.needs_full_resync() => return Ok(true),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(false)
    }

    /// The folder tree again, but only if the mailboxes of the account changed
    /// after `since` (the refresh part of `get_folder_info_sync`).
    ///
    /// Usually this is one `Mailbox/changes` that reports no change. Any change
    /// causes a full listing, for the reason that [`FolderUpdate`] gives.
    ///
    /// If the server cannot calculate changes from the state, this function
    /// returns the listing and not an error. The state can be too old or from a
    /// different server. EDS backends report this condition, because EDS can
    /// compare a collection with its cache. Camel cannot do this, so an error
    /// would block the folder tree permanently. Stalwart reports an
    /// unrecognized state as `invalidArguments`, not as the RFC
    /// `cannotCalculateChanges`. This function also returns the listing for
    /// that error.
    ///
    /// `Mailbox/changes` above only ever asks about the primary account, so
    /// it cannot see a change to a shared account's own mailboxes (ROADMAP
    /// item 163). This function also checks for that: a shared account
    /// added, dropped, or changed on its own, each far cheaper to ask about
    /// than a fresh [`MailSync::folder_tree_with_shared`] call.
    ///
    /// Refreshes the session first if a prior call already marked it stale
    /// (RFC 8620 §2.0, ROADMAP item 166 row C1-26).
    pub fn folder_tree_since(&self, since: &State) -> Result<FolderUpdate, SyncError> {
        let known = SharedStates(
            self.shared_mailbox_states
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        );
        Ok(match self.list_folders_since(since, &known)? {
            ListingUpdate::Unchanged(state) => FolderUpdate::Unchanged(state),
            ListingUpdate::Rebuilt(listing) => {
                self.keep_shared_states(listing.shared);
                FolderUpdate::Rebuilt {
                    state: listing.state,
                    tree: listing.tree,
                }
            }
        })
    }

    /// [`MailSync::folder_tree_since`], for the listing that read `since` and
    /// `shared`. Refer to [`MailSync::list_folders`].
    ///
    /// A rebuild has its own state and not the state of the delta, because the
    /// account can change again between the two calls. A rebuild always lists
    /// the shared accounts too.
    pub fn list_folders_since(
        &self,
        since: &State,
        shared: &SharedStates,
    ) -> Result<ListingUpdate, SyncError> {
        if self.client.is_session_stale() {
            self.client.refresh_session()?;
        }
        match self.client.all_changes(&self.account_id, "Mailbox", since) {
            Ok(changes) if changes.is_empty() => {
                if self.shared_accounts_changed(shared)? {
                    self.list_folders().map(ListingUpdate::Rebuilt)
                } else {
                    Ok(ListingUpdate::Unchanged(changes.new_state))
                }
            }
            Ok(_) => self.list_folders().map(ListingUpdate::Rebuilt),
            Err(error) if error.needs_full_resync() => {
                self.list_folders().map(ListingUpdate::Rebuilt)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// All messages in one mailbox, oldest first, and the state for the next
    /// refresh. This fills the summary of a folder.
    ///
    /// This function uses two steps, not one `Email/query` with an `Email/get`
    /// back-reference. A back-reference sends all matching ids to one `/get`,
    /// and a mailbox can hold more ids than one `/get` can name. Separate steps
    /// let the fetch occur in chunks.
    ///
    /// The order is oldest first, because Camel builds a summary and numbers
    /// messages in that order. The sort key is `receivedAt`, not the `Date`
    /// header. The `Date` header comes from the clock of the sender, and an
    /// incorrect clock puts the message in the incorrect position permanently.
    ///
    /// ## Why the state is read first
    ///
    /// This costs one more method call: an `Email/get` with no ids. The other
    /// `/get` calls also return a state, but that state is from after the
    /// query. A message that arrives between the query and the fetch is then
    /// not in the listing. No later delta reports it, because it changed before
    /// that state. The folder does not show it until the next full listing.
    ///
    /// When the state is read first, the next delta can report changes again
    /// that this listing already has. That is safe: the result is only a
    /// repeated lookup and an identical row write.
    pub fn messages(&self, mailbox: &Id) -> Result<(State, Vec<MessageSummary>), SyncError> {
        self.messages_as(&self.account_id, mailbox)
    }

    /// [`Self::messages`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Email/query` and `Email/get` are method calls under one `accountId`,
    /// and `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`crate::FolderTree::merge_shared`]). The
    /// caller resolves `account` from the held folder tree
    /// ([`crate::FolderTree::owning_account`]) and passes it here instead of
    /// assuming `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::file_message_as`] already does.
    pub fn messages_as(
        &self,
        account: &Id,
        mailbox: &Id,
    ) -> Result<(State, Vec<MessageSummary>), SyncError> {
        self.messages_into(account, mailbox, |summary| summary)
    }

    /// [`Self::messages_as`], with each summary given to `convert` as its
    /// `Email/get` chunk arrives.
    ///
    /// The result holds what `convert` returns, in the order of the query. A
    /// caller that makes its long-lived rows in `convert` frees each summary
    /// at once. Thus no summary of the full mailbox lives beside the rows.
    pub fn messages_into<T>(
        &self,
        account: &Id,
        mailbox: &Id,
        mut convert: impl FnMut(MessageSummary) -> T,
    ) -> Result<(State, Vec<T>), SyncError> {
        let filter = Filter::condition(EmailQueryFilter::in_mailbox(mailbox.clone()));
        let FirstPage {
            state,
            query,
            emails,
        } = self.first_page(account, &filter)?;
        let ids = self.paged_query(account, filter, query)?;

        // `/get` can answer in any order (RFC 8620 §5.1). Each row goes into
        // the slot of the first position of its id in the query. A message that
        // two pages return gets one slot, and an id that `/get` does not
        // return leaves its slot empty: the message was deleted between the
        // two calls, which is not a failure.
        let mut position: HashMap<&Id, usize> = HashMap::with_capacity(ids.len());
        for (index, id) in ids.iter().enumerate() {
            position.entry(id).or_insert(index);
        }
        let mut slots: Vec<Option<T>> = Vec::new();
        slots.resize_with(ids.len(), || None);
        let mut fill = |email| {
            let summary = MessageSummary::from_email(email)?;
            if let Some(&index) = position.get(&summary.uid) {
                slots[index] = Some(convert(summary));
            }
            Ok(())
        };
        // Each chunk becomes summaries before the next chunk arrives. Thus
        // only one chunk of `Email` objects is in memory at a time.
        let arrived: HashSet<Id> = emails.iter().filter_map(|email| email.id.clone()).collect();
        emails.into_iter().try_for_each(&mut fill)?;
        for chunk in ids.chunks(self.objects_in_get()) {
            let missing: Vec<Id> = chunk
                .iter()
                .filter(|id| !arrived.contains(id))
                .cloned()
                .collect();
            self.fetch_each(account, &missing, SUMMARY_PROPERTIES, &mut fill)?;
        }
        Ok((state, slots.into_iter().flatten().collect()))
    }

    /// The messages of `account` that are older than `since` and changed after
    /// it, or `None` if the server cannot tell. A new message is not in the set.
    pub fn updated_since(
        &self,
        account: &Id,
        since: &State,
    ) -> Result<Option<BTreeSet<Id>>, SyncError> {
        match self.client.all_changes(account, "Email", since) {
            Ok(changes) => Ok(Some(changes.updated.into_iter().collect())),
            Err(error) if error.needs_full_resync() => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The current contents of one mailbox, compared with the contents at
    /// `since`. This is the refresh part of the folder summary fill.
    ///
    /// Usually this is one `Email/changes` that reports no change. If the
    /// account changed, the cost is one `Email/get` for each chunk of named
    /// messages. For a mailbox that got one new message, this is much less than
    /// a listing, which gets all rows again.
    ///
    /// [`MessageUpdate`] explains why the result is present/absent and not
    /// created/updated/destroyed. `Email/changes` is about the full account,
    /// so this function reads the mailbox membership again. It accepts
    /// `destroyed` as given: a destroyed message is not in any mailbox.
    ///
    /// If the server cannot calculate changes from the state, this function
    /// returns the full mailbox and not an error.
    /// [`MailSync::folder_tree_since`] does the same, for the same reason:
    /// Camel cannot report the error, so the folder would not recover. The
    /// state can be too old, from a different server, or unrecognized.
    /// Stalwart reports an unrecognized state as `invalidArguments`, not as the
    /// RFC `cannotCalculateChanges`.
    ///
    /// `held` is the number of rows that the caller has for this mailbox. It
    /// only decides when a full listing costs less than the delta (see
    /// `catch_up_limit`). The caller supplies it because the server would need
    /// one more round trip. It is only a cost estimate: an incorrect value
    /// gives the same rows at a higher cost.
    pub fn messages_since(
        &self,
        mailbox: &Id,
        since: &State,
        held: usize,
    ) -> Result<MessageUpdate, SyncError> {
        self.messages_since_as(&self.account_id, mailbox, since, held)
    }

    /// [`Self::messages_since`], against `account` instead of this sync's
    /// own account.
    ///
    /// `Email/changes` and `Email/get` are method calls under one
    /// `accountId`, and `mailbox` can be a mailbox of a shared account
    /// merged into this account's folder tree
    /// ([`crate::FolderTree::merge_shared`]). The caller resolves `account`
    /// from the held folder tree ([`crate::FolderTree::owning_account`]) and
    /// passes it here instead of assuming `self.account_id` (ROADMAP item
    /// 179(d)), the same way [`Self::file_message_as`] already does.
    pub fn messages_since_as(
        &self,
        account: &Id,
        mailbox: &Id,
        since: &State,
        held: usize,
    ) -> Result<MessageUpdate, SyncError> {
        self.messages_since_into(account, mailbox, since, held, None, |summary| summary)
    }

    /// [`Self::messages_since_as`], with each summary of a relist given to
    /// `convert` as its `Email/get` chunk arrives, as
    /// [`Self::messages_into`] does. A delta does not use `convert`.
    ///
    /// The folders of one mail check give the same `check`, and then one
    /// request serves all of them. `None` always asks the server.
    pub fn messages_since_into<T>(
        &self,
        account: &Id,
        mailbox: &Id,
        since: &State,
        held: usize,
        check: Option<&MailCheck>,
        convert: impl FnMut(MessageSummary) -> T,
    ) -> Result<MessageUpdate<T>, SyncError> {
        let answer = match self.answer(account, mailbox, since, check) {
            Ok(answer) => answer,
            Err(error) if error.needs_full_resync() => {
                return self.relist_into(account, mailbox, convert);
            }
            Err(error) => return Err(error.into()),
        };
        let changes = &answer.changes;
        if changes.is_empty() {
            return Ok(MessageUpdate::Unchanged(changes.new_state.clone()));
        }

        // Created and updated go into one list. Neither category tells if the
        // message is in this mailbox (see `MessageUpdate`).
        let touched: Vec<Id> = changes
            .created
            .iter()
            .chain(changes.updated.iter())
            .cloned()
            .collect();

        // The fetch below must look up each id to find its mailbox. A delta
        // from an old state names all messages the account changed since then.
        // A listing of this mailbox can cost less (see `catch_up_limit`).
        //
        // `destroyed` does not count, because this function does not fetch
        // those ids.
        if touched.len() > catch_up_limit(held, self.objects_in_get()) {
            return self.relist_into(account, mailbox, convert);
        }

        let mut absent = changes.destroyed.clone();
        let mut present = Vec::new();
        let mut file = |message: &Placed| {
            // RFC 8621 §4.1.1 sets each `mailboxIds` value to `true`. A `false`
            // entry for this mailbox is a protocol violation. Refuse it, as
            // `message_mailboxes` does; do not read it as absence.
            match message.mailboxes.get(mailbox) {
                Some(false) => {
                    return Err(SyncError::protocol(format!(
                        "Email/get returned {} with a false-valued mailboxIds entry for {mailbox}",
                        message.summary.uid
                    )));
                }
                Some(true) => present.push(message.summary.clone()),
                None => {
                    absent.insert(message.summary.uid.clone());
                }
            }
            Ok(())
        };
        if let Some(messages) = answer.messages.get() {
            messages.iter().try_for_each(&mut file)?;
        } else {
            // One `Email/get` is a good limit for the memory of a kept answer.
            let keeps = check.is_some() && touched.len() <= self.objects_in_get();
            let mut kept = Vec::new();
            self.fetch_each(account, &touched, &filing_properties(), |mut email| {
                let message = Placed {
                    mailboxes: email.mailbox_ids.take().unwrap_or_default(),
                    summary: MessageSummary::from_email(email)?,
                };
                file(&message)?;
                if keeps {
                    kept.push(message);
                }
                Ok(())
            })?;
            if keeps {
                // A folder that got the messages at the same time can be first.
                let _ = answer.messages.set(kept);
            }
        }

        // If the `/get` does not return an id from the delta, the message was
        // destroyed between the two calls. A listing drops the id. Here, report
        // it as absent, because the folder can have a row for it.
        let answered: BTreeSet<&Id> = present.iter().map(|message| &message.uid).collect();
        let unanswered: Vec<Id> = touched
            .into_iter()
            .filter(|id| !answered.contains(id) && !absent.contains(id))
            .collect();
        absent.extend(unanswered);

        // Use the listing order, because these rows go into the same summary:
        // oldest first by server time, then by uid for equal or missing times.
        // Thus each refresh gives the same order.
        present.sort_by(|one, other| {
            one.received_at
                .cmp(&other.received_at)
                .then_with(|| one.uid.cmp(&other.uid))
        });

        Ok(MessageUpdate::Changed {
            state: changes.new_state.clone(),
            present,
            absent: absent.into_iter().collect(),
        })
    }

    /// What changed in the mail of `account` since `since`, from `check` if it
    /// has an answer for `mailbox`, or from the server.
    fn answer(
        &self,
        account: &Id,
        mailbox: &Id,
        since: &State,
        check: Option<&MailCheck>,
    ) -> Result<Arc<Answer>, jmap_client::Error> {
        let epoch = self.writes.current();
        if let Some(answer) =
            check.and_then(|check| check.answer_for(mailbox, account, since, epoch))
        {
            return Ok(answer);
        }
        let asked = Instant::now();
        let answer = Arc::new(Answer {
            changes: self.client.all_changes(account, "Email", since)?,
            messages: OnceLock::new(),
        });
        if let Some(check) = check {
            check.keep(mailbox, account, since, epoch, asked, &answer);
        }
        Ok(answer)
    }

    /// The full mailbox listing, with its own state and not the state of the
    /// delta. [`MailSync::list_folders_since`] does the same for the folder tree.
    fn relist_into<T>(
        &self,
        account: &Id,
        mailbox: &Id,
        convert: impl FnMut(MessageSummary) -> T,
    ) -> Result<MessageUpdate<T>, SyncError> {
        let (state, messages) = self.messages_into(account, mailbox, convert)?;
        Ok(MessageUpdate::Relisted { state, messages })
    }

    /// Gives `each` the `Email` objects for `ids`, in the server order, under
    /// `account`. This function uses as many `Email/get` calls as the account
    /// limit makes necessary, and drops each chunk before it gets the next.
    ///
    /// An empty list causes no calls. A delta with only destroyed messages
    /// gives an empty list.
    fn fetch_each(
        &self,
        account: &Id,
        ids: &[Id],
        properties: &[&str],
        mut each: impl FnMut(Email) -> Result<(), SyncError>,
    ) -> Result<(), SyncError> {
        for chunk in ids.chunks(self.objects_in_get()) {
            for email in self.client.email_get(account, chunk, Some(properties))? {
                each(email)?;
            }
        }
        Ok(())
    }

    /// The RFC 5322 bytes of one message. `get_message_sync` parses them into
    /// a `CamelMimeMessage`.
    ///
    /// ## Failures
    ///
    /// A uid that the account does not hold gives [`SyncError::NoSuchMessage`],
    /// not a client error. A summary row that is older than its message is
    /// normal. A message without a `blobId` is a protocol violation. There is
    /// no fallback: a message built again from its body parts has different
    /// bytes, and its signature fails.
    pub fn message_source(&self, uid: &Id) -> Result<Vec<u8>, SyncError> {
        self.message_source_as(&self.account_id, uid, None)
    }

    /// [`Self::message_source`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Email/get` and the blob download are calls under one `accountId`, and
    /// `uid` can name a message of a shared account merged into this
    /// account's folder tree ([`crate::FolderTree::merge_shared`]). The
    /// caller resolves `account` from the folder the message was opened from
    /// ([`crate::FolderTree::owning_account`], or the folder's own kept
    /// owner) and passes it here instead of assuming `self.account_id`, the
    /// same way [`Self::messages_as`] already does: a message id, like a
    /// mailbox id, is unique only within its own account (RFC 8621 section
    /// 2).
    ///
    /// `listed` is the blob of the last listing. With it, the download is the
    /// only request. A server can give a message a new blob id, so when it does
    /// not serve the listed blob, this function asks for the present blob id.
    pub fn message_source_as(
        &self,
        account: &Id,
        uid: &Id,
        listed: Option<&ListedBlob>,
    ) -> Result<Vec<u8>, SyncError> {
        tracing::trace!(uid = uid.as_ref(), "get_message_sync entry");
        if let Some(blob) = listed {
            match self.download_message(account, uid, blob) {
                Err(error) if refuses_blob(&error) => {
                    tracing::debug!(uid = uid.as_ref(), %error, "asking for the present blob id");
                }
                outcome => return outcome,
            }
        }
        let email = self
            .client
            .email_get(account, std::slice::from_ref(uid), Some(SOURCE_PROPERTIES))?
            .into_iter()
            // An answer for a different message does not contain the bytes of
            // this message. Treat it as a missing message.
            .find(|email| email.id.as_ref() == Some(uid))
            .ok_or_else(|| SyncError::NoSuchMessage(uid.clone()))?;

        let id = email.blob_id.ok_or_else(|| {
            SyncError::protocol(format!("Email/get returned {uid} without a blobId"))
        })?;
        let size = email.size;
        self.download_message(account, uid, &ListedBlob { id, size })
    }

    /// Downloads the bytes of the message `uid`.
    fn download_message(
        &self,
        account: &Id,
        uid: &Id,
        blob: &ListedBlob,
    ) -> Result<Vec<u8>, SyncError> {
        // The size in the row sets the download limit, not a constant. See
        // [`download_ceiling`] for the margin, and `jmap_client::limits` for
        // why a limit is necessary.
        let ceiling = download_ceiling(blob.size);

        // `{name}` in the download template is a filename hint for a browser.
        // Nothing reads it. The uid is safe in a URL: RFC 8620 §1.2 limits an
        // id to URL-safe characters.
        let download = || {
            self.client
                .download_blob(account, &blob.id, uid.as_str(), ceiling)
        };
        let is_short = |source: &[u8]| blob.size.is_some_and(|size| (source.len() as u64) < size);
        let mut source = download()?;
        // A response with no `Content-Length` can end early without an error.
        // For a move to another store, Camel then deletes the original.
        if is_short(&source) {
            let again = download()?;
            // The same bytes two times: the `size` of the server is wrong.
            if is_short(&again) && again != source {
                return Err(SyncError::Client(jmap_client::Error::Transport(format!(
                    "the download of message {uid} ended after {} of {} bytes",
                    again.len(),
                    blob.size.unwrap_or_default()
                ))));
            }
            source = again;
        }
        tracing::trace!(
            uid = uid.as_ref(),
            size = source.len(),
            "get_message_sync result"
        );
        Ok(source)
    }

    /// Writes the keyword change of one message to the server. This is the
    /// write part of folder synchronisation.
    ///
    /// When Camel marks a row as read, important, or labelled, this function
    /// sends one `Email/set` update. The update contains only the changed
    /// keywords, for the reasons that [`crate::keywords`] gives. An empty
    /// change sends no request. Camel also marks rows for writes that are not
    /// keyword changes, and a request for each of them would cost one round
    /// trip per row.
    ///
    /// A uid that the account does not hold gives [`SyncError::NoSuchMessage`],
    /// as in [`MailSync::message_source`]. A different client can destroy the
    /// message, and then the flag change is not necessary. All other refusals
    /// stay [`SyncError::Client`]. The user must know about an unaccepted
    /// keyword or a read-only mailbox.
    ///
    /// This function does not use `ifInState`. The folder holds the state of its
    /// listing, so a conditional write fails for any change to any other
    /// message in the account. The patch changes only the named keywords, so
    /// concurrent changes to different keywords do not conflict.
    pub fn set_keywords(&self, uid: &Id, change: &KeywordChange) -> Result<(), SyncError> {
        self.set_keywords_as(&self.account_id, uid, change)
    }

    /// [`Self::set_keywords`], against `account` instead of this sync's own
    /// account: a message id is unique in one account only.
    pub fn set_keywords_as(
        &self,
        account: &Id,
        uid: &Id,
        change: &KeywordChange,
    ) -> Result<(), SyncError> {
        if change.is_empty() {
            return Ok(());
        }
        let account_id = account.to_string();
        let message_uid = uid.to_string();
        tracing::debug!(account_id, uid = message_uid, "setting message keywords");
        self.update_email_as(account, uid, change.patch()).map_err(|error| {
            tracing::warn!(account_id, uid = message_uid, %error, "message keyword change failed");
            error
        })
    }

    /// Writes the keyword changes of many messages with one `Email/set`.
    ///
    /// The result has one entry for each change, in the same order, with the
    /// meaning of [`MailSync::set_keywords`]. An error of the function is about
    /// the full request: assume that no change landed. To send a change again
    /// is safe, because a patch only sets or removes the named keywords.
    ///
    /// Give at most [`MailSync::changes_per_request`] changes.
    pub fn set_many_keywords_as(
        &self,
        account: &Id,
        changes: &[(Id, KeywordChange)],
    ) -> Result<Vec<Result<(), SyncError>>, SyncError> {
        let mut request = SetRequest::<Email>::new(account.clone());
        for (uid, change) in changes.iter().filter(|(_, change)| !change.is_empty()) {
            request = request.update(uid.clone(), change.patch());
        }
        if request.update.is_none() {
            return Ok(changes.iter().map(|_| Ok(())).collect());
        }
        let account_id = account.to_string();
        let count = changes.len();
        tracing::debug!(account_id, count, "setting the keywords of messages");
        let response = self.writer().email_set(&request).inspect_err(|error| {
            tracing::warn!(account_id, count, %error, "message keyword changes failed");
        })?;
        let outcome = |(uid, change): &(Id, KeywordChange)| {
            if change.is_empty() {
                return Ok(());
            }
            expect_updated(&response, uid).map_err(|error| {
                let uid_text = uid.as_str();
                tracing::warn!(account_id, uid = uid_text, %error, "message keyword change failed");
                missing_message(uid, error)
            })
        };
        Ok(changes.iter().map(outcome).collect())
    }

    /// The number of messages to give to one [`MailSync::set_many_keywords_as`],
    /// [`MailSync::file_messages_as`] or [`MailSync::remove_messages_as`].
    pub fn changes_per_request(&self) -> usize {
        changes_in_set(self.client.session().max_objects_in_set()).min(self.objects_in_get())
    }

    /// Files one message into a different mailbox
    /// (`transfer_messages_to_sync`).
    ///
    /// A copy and a move are both one `Email/set` update of `mailboxIds`, for
    /// the reasons that [`crate::mailboxes`] gives. A [`Filing`] that does not
    /// move the message sends no request.
    ///
    /// This function files one message. [`MailSync::file_messages_as`] files
    /// many with one request.
    ///
    /// A uid that the account does not hold gives [`SyncError::NoSuchMessage`],
    /// as in all other writes here. A missing destination mailbox is different:
    /// the message is not affected, and the user must know that the folder is
    /// gone. That refusal stays [`SyncError::Client`].
    ///
    /// This function does not use `ifInState`, for the reason that
    /// [`MailSync::set_keywords`] gives. The patch changes only the named
    /// members, so it does not conflict with changes to other members.
    pub fn file_message(&self, uid: &Id, filing: &Filing) -> Result<(), SyncError> {
        self.file_message_as(&self.account_id, uid, filing)
    }

    /// [`Self::file_message`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Email/set` is a JMAP method call under one `accountId`, and both
    /// mailboxes a [`Filing`] names belong to the message's own account
    /// (RFC 8620 §5.3). A mailbox [`FolderTree::owning_account`] names as a
    /// shared account's (ROADMAP item 179(d)) needs its filing write to
    /// carry that account, not the account this `MailSync` addresses by
    /// default: the caller resolves `account` from the held folder tree and
    /// passes it here instead of assuming `self.account_id`.
    pub fn file_message_as(
        &self,
        account: &Id,
        uid: &Id,
        filing: &Filing,
    ) -> Result<(), SyncError> {
        if filing.is_empty() {
            return Ok(());
        }
        // `Email/set` cannot file into a different account, and its patch
        // would name a mailbox of the wrong account.
        if filing.other_account().is_some() {
            return self.transfer_as(account, uid, filing).map(drop);
        }
        let account_id = account.to_string();
        let message_uid = uid.to_string();
        tracing::debug!(account_id, uid = message_uid, "filing message");
        self.update_email_as(account, uid, filing.patch())
            .map_err(|error| {
                tracing::warn!(account_id, uid = message_uid, %error, "message filing failed");
                error
            })
    }

    /// Files many messages of `account` with one `Email/set`.
    ///
    /// The result has one entry for each of `uids`, in the same order, with
    /// the meaning of [`MailSync::file_message`]. An error of the function is
    /// about the full request: assume that no message moved. To send a filing
    /// again is safe, because its patch gives the same mailboxes.
    ///
    /// Give at most [`MailSync::changes_per_request`] messages, and a filing
    /// that is not empty and stays in `account`.
    pub fn file_messages_as(
        &self,
        account: &Id,
        uids: &[Id],
        filing: &Filing,
    ) -> Result<Vec<Result<(), SyncError>>, SyncError> {
        let patch = filing.patch();
        let updates = uids.iter().map(|uid| (uid.clone(), patch.clone()));
        let request = SetRequest::<Email>::new(account.clone()).with_update(updates.collect());
        let account_id = account.to_string();
        let count = uids.len();
        for uid in uids {
            tracing::debug!(account_id, uid = uid.as_str(), "filing message");
        }
        let response = self.writer().email_set(&request).inspect_err(|error| {
            tracing::warn!(account_id, count, %error, "filing of messages failed");
        })?;
        let outcome = |uid: &Id| {
            expect_updated(&response, uid).map_err(|error| {
                let uid_text = uid.as_str();
                tracing::warn!(account_id, uid = uid_text, %error, "message filing failed");
                missing_message(uid, error)
            })
        };
        Ok(uids.iter().map(outcome).collect())
    }

    /// Files one message and changes its keywords in one `Email/set` update.
    ///
    /// A server that trains its spam filter does so for each update, so a
    /// junk mark and the move to the Junk folder must be one update.
    pub fn refile_as(
        &self,
        account: &Id,
        uid: &Id,
        filing: &Filing,
        change: &KeywordChange,
    ) -> Result<(), SyncError> {
        let mut patch = change.exclusive_patch();
        if let (serde_json::Value::Object(patch), serde_json::Value::Object(filing)) =
            (&mut patch, filing.patch())
        {
            patch.extend(filing);
        }
        let account_id = account.to_string();
        let message_uid = uid.to_string();
        tracing::debug!(account_id, uid = message_uid, "refiling message");
        self.update_email_as(account, uid, patch).map_err(|error| {
            tracing::warn!(account_id, uid = message_uid, %error, "message refiling failed");
            error
        })
    }

    /// Files a message of `account` into a mailbox of a different account,
    /// and gives the id that the message has there.
    ///
    /// An id is for one account only (RFC 8621 §4.1), so the destination
    /// gets a new message, with the keywords and the `receivedAt` of the
    /// original. A move then removes the original from
    /// [`Filing::out_of_mailbox`]. The paths, in order:
    ///
    /// 1. `Email/copy` (RFC 8621 §4.7), one call on the server.
    /// 2. `Blob/copy` (RFC 8620 §6.3) and `Email/import` (RFC 8621 §4.8),
    ///    also on the server.
    /// 3. A download and an upload of the message, then `Email/import`.
    ///
    /// A server that refuses one path gets the next one. A failure of the
    /// connection or of the sign-in ends the transfer.
    ///
    /// The steps are not one transaction. A failure after the copy leaves
    /// the message in the two accounts. After a failure, call
    /// [`Self::resume_transfer_as`], which makes no second copy.
    ///
    /// Call this only for a filing with [`Filing::other_account`].
    pub fn transfer_as(&self, account: &Id, uid: &Id, filing: &Filing) -> Result<Id, SyncError> {
        let into_account = self.account_into(filing)?;
        let from_account = account.to_string();
        let to_account = into_account.to_string();
        let message_uid = uid.to_string();
        tracing::debug!(
            from_account,
            to_account,
            uid = message_uid,
            "transferring message between accounts"
        );
        let not_found = |error: jmap_client::Error| match &error {
            jmap_client::Error::Set(set_error)
                if set_error.error_type == jmap_proto::error::set::NOT_FOUND =>
            {
                SyncError::NoSuchMessage(uid.clone())
            }
            _ => SyncError::Client(error),
        };

        match self.copy_email_as(account, &into_account, uid, filing) {
            Ok(Some(arrived)) => {
                tracing::debug!(
                    from_account,
                    to_account,
                    uid = message_uid,
                    path = "EmailCopy",
                    "transferred message between accounts"
                );
                return Ok(arrived);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(from_account, to_account, uid = message_uid, %error, "message transfer failed");
                return Err(error);
            }
        }

        let transfer = jmap_client::CrossAccountEmailTransfer {
            from_account_id: account.clone(),
            to_account_id: into_account,
            email_id: uid.clone(),
            from_mailbox_id: filing.out_of_mailbox().cloned(),
            to_mailbox_id: filing.into_mailbox().clone(),
            keywords: None,
            received_at: None,
            delete_original: filing.out_of_mailbox().is_some(),
        };
        match self.writer().transfer_email_between_accounts(&transfer) {
            Ok(outcome) => {
                tracing::debug!(
                    from_account,
                    to_account,
                    uid = message_uid,
                    path = ?outcome.path,
                    "transferred message between accounts"
                );
                Ok(outcome.imported_email_id)
            }
            Err(error) => {
                tracing::warn!(from_account, to_account, uid = message_uid, %error, "message transfer failed");
                Err(not_found(error))
            }
        }
    }

    /// The account that `filing` goes into, when it is a different one.
    fn account_into(&self, filing: &Filing) -> Result<Id, SyncError> {
        match filing.other_account() {
            Some(OtherAccount::Shared(id)) => Ok(id.clone()),
            Some(OtherAccount::Own) => Ok(self.account_id.clone()),
            None => Err(SyncError::protocol(
                "a transfer between accounts needs a filing into a different account",
            )),
        }
    }

    /// [`Self::transfer_as`] after an earlier try that failed.
    ///
    /// The server can copy the message and lose the answer, or refuse the
    /// sign-in after the copy. This first looks for that copy in the
    /// destination mailbox. If it is there, it gets the keywords that only the
    /// original has, and a move then removes the original. Otherwise the
    /// transfer starts again.
    pub fn resume_transfer_as(
        &self,
        account: &Id,
        uid: &Id,
        filing: &Filing,
    ) -> Result<Id, SyncError> {
        let into_account = self.account_into(filing)?;
        let (original, state) = self.email_with_state_as(
            account,
            uid,
            &[
                "id",
                "blobId",
                "size",
                "receivedAt",
                "mailboxIds",
                "keywords",
            ],
        )?;
        let Some((arrived, has)) =
            self.earlier_transfer(account, &original, &into_account, filing.into_mailbox())?
        else {
            return self.transfer_as(account, uid, filing);
        };
        tracing::debug!(
            uid = uid.as_str(),
            arrived = arrived.as_str(),
            "an earlier try made the copy already"
        );
        match self.set_keywords_as(&into_account, &arrived, &later_keywords(&original, &has)) {
            Ok(()) => {}
            // The original can be the only one now.
            Err(SyncError::NoSuchMessage(_)) => return self.transfer_as(account, uid, filing),
            Err(SyncError::Client(jmap_client::Error::Set(refusal))) => {
                tracing::debug!(?refusal, "the copy does not take the later keywords");
            }
            Err(error) => return Err(error),
        }
        if let Some(out_of) = filing.out_of_mailbox() {
            if original.mailbox_ids.is_none() {
                return Err(SyncError::protocol(format!(
                    "Email/get returned {uid} without mailboxIds"
                )));
            }
            let filed = filed_mailboxes(uid, &original)?;
            self.remove_original_as(account, uid, out_of, filed, state)?;
        }
        Ok(arrived)
    }

    /// The copy of `original` that an earlier transfer made in `mailbox` of
    /// `into_account`, with its keywords, or `None`.
    ///
    /// A match has the same `receivedAt` second and the same bytes. The size
    /// and the `Message-ID` are not sufficient: two versions of a draft can
    /// share both, and a move then destroys the only copy of a text.
    fn earlier_transfer(
        &self,
        account: &Id,
        original: &Email,
        into_account: &Id,
        mailbox: &Id,
    ) -> Result<Option<(Id, Keywords)>, SyncError> {
        let received = original
            .received_at
            .as_ref()
            .and_then(|date| date::epoch_seconds(date.as_str()));
        let (Some(blob), Some(size), Some(received)) = (&original.blob_id, original.size, received)
        else {
            return Ok(None);
        };
        let (Some(after), Some(before)) = (date::utc_date(received), date::utc_date(received + 1))
        else {
            return Ok(None);
        };
        let condition = EmailQueryFilter::in_mailbox(mailbox.clone())
            .min_size(size)
            .max_size(size.saturating_add(1))
            .after(UtcDate::new(after))
            .before(UtcDate::new(before));
        let candidates = match self.client.email_query_then_get(
            into_account,
            Filter::condition(condition),
            None,
            Some(&["id", "blobId", "size", "keywords"]),
        ) {
            Ok(candidates) => candidates,
            // Each later search gets the same refusal, and the message would
            // never move. Other failures are for a later try.
            Err(jmap_client::Error::Method(refusal))
                if matches!(
                    refusal.error_type.as_str(),
                    method::UNSUPPORTED_FILTER
                        | method::INVALID_ARGUMENTS
                        | method::FORBIDDEN
                        | method::UNKNOWN_METHOD
                        | method::ACCOUNT_NOT_SUPPORTED_BY_METHOD
                ) =>
            {
                tracing::debug!(?refusal, "cannot search for the copy of an earlier try");
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let mut wanted = None;
        for candidate in candidates {
            // The next expunge of an IMAP client removes such a message.
            let keywords = candidate.keywords.unwrap_or_default();
            if keywords.contains_key(DELETED) {
                continue;
            }
            let (Some(id), Some(copy), true) = (
                candidate.id,
                candidate.blob_id,
                candidate.size == Some(size),
            ) else {
                continue;
            };
            if wanted.is_none() {
                wanted = self.blob_if_readable(account, blob, size)?;
            }
            let Some(wanted) = &wanted else {
                return Ok(None);
            };
            if self.blob_if_readable(into_account, &copy, size)?.as_ref() == Some(wanted) {
                return Ok(Some((id, keywords.into_keys().collect())));
            }
        }
        Ok(None)
    }

    /// The bytes of a message, or `None` when the server does not give them.
    /// Each other failure is an error, because a later try can read them.
    fn blob_if_readable(
        &self,
        account: &Id,
        blob: &Id,
        size: u64,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        match self.client.download_blob(account, blob, "message", size) {
            Ok(bytes) if bytes.len() as u64 == size => Ok(Some(bytes)),
            // A part of a message proves nothing about the rest.
            Ok(bytes) => {
                let received = bytes.len();
                tracing::debug!(
                    blob = blob.as_str(),
                    received,
                    size,
                    "a download has the wrong size"
                );
                Ok(None)
            }
            Err(
                error @ (jmap_client::Error::Http {
                    status: 403 | 404 | 410,
                    ..
                }
                | jmap_client::Error::ResponseTooLarge { .. }),
            ) => {
                tracing::debug!(blob = blob.as_str(), %error, "cannot compare a message");
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The `Email/copy` path of [`Self::transfer_as`]. `Ok(None)` tells that
    /// the server refused the copy and changed nothing, so that the caller
    /// uses the next path.
    ///
    /// The copy names the keywords and the `receivedAt` of the original.
    /// RFC 8620 §5.4 gives a copy the values of the original for each
    /// property that the call does not name, but Stalwart 1.2 gives such a
    /// copy no keywords.
    ///
    /// A move removes the original in a second call, not with
    /// `onSuccessDestroyOriginal`: a message that is also in a different
    /// mailbox only leaves [`Filing::out_of_mailbox`].
    fn copy_email_as(
        &self,
        account: &Id,
        into_account: &Id,
        uid: &Id,
        filing: &Filing,
    ) -> Result<Option<Id>, SyncError> {
        const COPY: &str = "copy";
        // A refusal of the method or of the one copy. Other failures (the
        // connection, the sign-in, a stop by the user) are not an answer
        // about this path.
        let refused = |error: &jmap_client::Error| {
            matches!(
                error,
                jmap_client::Error::Method(_) | jmap_client::Error::Set(_)
            )
        };

        let (original, state) = self.email_with_state_as(
            account,
            uid,
            &["id", "keywords", "receivedAt", "mailboxIds"],
        )?;
        // A move destroys an original that is in no other mailbox. Without
        // `mailboxIds`, that choice cannot be made, so nothing is changed.
        if filing.out_of_mailbox().is_some() && original.mailbox_ids.is_none() {
            return Err(SyncError::protocol(format!(
                "Email/get returned {uid} without mailboxIds"
            )));
        }
        let filed = filing
            .out_of_mailbox()
            .map(|_| filed_mailboxes(uid, &original))
            .transpose()?;

        let mut copy = Email::new()
            .with_id(uid.clone())
            .in_mailbox(filing.into_mailbox().clone());
        copy.keywords = Some(original.keywords.clone().unwrap_or_default());
        copy.received_at = original.received_at.clone();
        let request = jmap_proto::methods::CopyRequest::new(account.clone(), into_account.clone())
            .copy_object(COPY, copy);
        let response = match self.writer().email_copy(&request) {
            Ok(response) => response,
            Err(error) if refused(&error) => {
                tracing::debug!(uid = uid.as_str(), %error, "Email/copy refused, using the next path");
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let created = response
            .created
            .and_then(|mut created| created.remove(COPY))
            .and_then(|email| email.id);
        let arrived = match created {
            Some(arrived) => arrived,
            None => {
                let refusal = response
                    .not_created
                    .and_then(|mut refusals| refusals.remove(COPY));
                match self.file_existing_copy(into_account, filing, refusal.as_ref())? {
                    Some(existing) => existing,
                    None => {
                        tracing::debug!(
                            uid = uid.as_str(),
                            ?refusal,
                            "Email/copy did not copy the message, using the next path"
                        );
                        return Ok(None);
                    }
                }
            }
        };

        if let (Some(out_of), Some(filed)) = (filing.out_of_mailbox(), filed) {
            self.remove_original_as(account, uid, out_of, filed, state)?;
        }
        Ok(Some(arrived))
    }

    /// Takes the original of a move out of `out_of`. `filed` and `state` are
    /// the mailboxes of the original and the `Email` state of one read.
    ///
    /// An original in no other mailbox is destroyed with `ifInState` of the
    /// read (RFC 8620 5.3). Thus a mailbox that another client adds after the
    /// read keeps the message. On `stateMismatch` this reads again, at most
    /// [`DESTROY_TRIES`] reads in total; after the last one, it gives the
    /// error and destroys nothing.
    ///
    /// An original in a second mailbox only leaves `out_of`. When the server
    /// refuses that update, this reads again, and gives the refusal if the
    /// mailboxes are the same.
    fn remove_original_as(
        &self,
        account: &Id,
        uid: &Id,
        out_of: &Id,
        mut filed: BTreeSet<Id>,
        mut state: State,
    ) -> Result<(), SyncError> {
        let mut reads = 1;
        loop {
            // Another client took the original out of the mailbox first.
            if !filed.contains(out_of) {
                return Ok(());
            }
            let patched = filed.iter().any(|id| id != out_of);
            let removed = if patched {
                self.writer()
                    .email_update(account, uid, mailboxes::out_of(out_of))
            } else {
                let request = SetRequest::<Email>::new(account.clone())
                    .destroy(uid.clone())
                    .if_in_state(state.clone());
                self.writer()
                    .email_set(&request)
                    .and_then(|response| expect_destroyed(&response, uid))
            };
            match removed {
                Ok(()) => return Ok(()),
                // Another client removed the original first: the move is done.
                Err(jmap_client::Error::Set(error))
                    if error.error_type == jmap_proto::error::set::NOT_FOUND =>
                {
                    return Ok(());
                }
                // A message changed after the read. The original can be in a
                // second mailbox now, so read again.
                Err(error) if error.is_state_mismatch() && reads < DESTROY_TRIES => {
                    reads += 1;
                    (filed, state) = match self.message_mailboxes_with_state_as(account, uid) {
                        Ok(read) => read,
                        Err(SyncError::NoSuchMessage(_)) => return Ok(()),
                        Err(error) => return Err(error),
                    };
                }
                // The server refuses an update that leaves the original in no
                // mailbox (RFC 8621 4.6). Another client can have taken it out
                // of the other mailbox, so read again.
                Err(jmap_client::Error::Set(refusal)) if patched && reads < DESTROY_TRIES => {
                    reads += 1;
                    let (now, read_state) = match self.message_mailboxes_with_state_as(account, uid)
                    {
                        Ok(read) => read,
                        Err(SyncError::NoSuchMessage(_)) => return Ok(()),
                        Err(error) => return Err(error),
                    };
                    // The same mailboxes: the refusal has a different cause.
                    if now == filed {
                        return Err(jmap_client::Error::Set(refusal).into());
                    }
                    (filed, state) = (now, read_state);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// The answer to an `alreadyExists` refusal of `Email/copy`: the account
    /// has the message already (RFC 8621 §4.7), so this files that message
    /// into the destination mailbox and gives its id.
    ///
    /// `None` for each other refusal, and when the server refuses to file the
    /// message that it names. Stalwart 1.2 names a message that it has
    /// destroyed. A failure that is no refusal of the message is an error: the
    /// next path would make a second copy.
    fn file_existing_copy(
        &self,
        into_account: &Id,
        filing: &Filing,
        refusal: Option<&jmap_proto::error::SetError>,
    ) -> Result<Option<Id>, SyncError> {
        let existing = refusal
            .filter(|refusal| refusal.error_type == jmap_proto::error::set::ALREADY_EXISTS)
            .and_then(|refusal| refusal.extra.get("existingId")?.as_str());
        let Some(existing) = existing.map(Id::new) else {
            return Ok(None);
        };
        let patch = Filing::copied_into(filing.into_mailbox().clone()).patch();
        match self.writer().email_update(into_account, &existing, patch) {
            Ok(()) => Ok(Some(existing)),
            Err(error @ jmap_client::Error::Set(_)) => {
                tracing::debug!(existing = existing.as_str(), %error, "the server does not file the message that Email/copy names");
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Removes one message from a mailbox permanently (`expunge_sync`).
    ///
    /// This is the only write here that reads before it writes. The cause is a
    /// difference between the two models. Camel asks a folder to remove its
    /// deleted messages. In IMAP, a message is in one mailbox, so this removes
    /// the message. RFC 8621 §4.1.1 makes `mailboxIds` a set, so one message can
    /// be in more than one mailbox. The two possible writes have different
    /// results:
    ///
    /// - **destroy** removes the message from the account. This is correct when
    ///   this mailbox is the last mailbox of the message. Otherwise, it causes
    ///   data loss: to empty the trash would also remove the copy of the user.
    /// - **`mailboxIds/<this>: null`** removes the message from this mailbox
    ///   only. This is correct when the message has a different mailbox. If
    ///   not, a server refuses it, because a message must be in a mailbox.
    ///
    /// Camel cannot tell the two cases apart. A summary row knows only the
    /// mailbox of its listing. Thus this function first reads `mailboxIds` (one
    /// `Email/get` of one property) and then selects the write. This costs one
    /// more round trip per message. Without it, the provider either loses mail
    /// or cannot empty a trash.
    ///
    /// If the message is not in `mailbox`, this function does nothing. A uid
    /// comes from the last listing, and a different client can move the message
    /// while the folder is open. A destroy based on an old row would delete
    /// mail. To remove an absent member is safe (RFC 8620 §5.3), but the
    /// request would have no effect.
    ///
    /// A uid that the account does not hold gives [`SyncError::NoSuchMessage`],
    /// as in all other writes here.
    ///
    /// The destroy carries `ifInState` with the `Email` state of the read (RFC
    /// 8620 §5.3). If a different client files this message into a second
    /// mailbox after the read, the server refuses the destroy with
    /// `stateMismatch` and changes nothing. The expunge then reads again and
    /// selects the write again. A change to any other message also causes a
    /// mismatch, so a busy account can need more than one read. After three
    /// reads the expunge gives the mismatch as its error, and the message
    /// stays.
    pub fn expunge_message(&self, uid: &Id, mailbox: &Id) -> Result<(), SyncError> {
        self.expunge_message_as(&self.account_id, uid, mailbox)
    }

    /// [`Self::expunge_message`], against `account` instead of this sync's
    /// own account.
    ///
    /// `Email/get` and `Email/set` are method calls under one `accountId`,
    /// and `mailbox` can be a mailbox of a shared account merged into this
    /// account's folder tree ([`crate::FolderTree::merge_shared`]). The
    /// caller resolves `account` from the held folder tree
    /// ([`crate::FolderTree::owning_account`]) and passes it here instead of
    /// assuming `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::file_message_as`] already does.
    pub fn expunge_message_as(
        &self,
        account: &Id,
        uid: &Id,
        mailbox: &Id,
    ) -> Result<(), SyncError> {
        self.remove_message_as(account, uid, mailbox, None)
    }

    /// Removes one message from a mailbox and keeps it in `trash` if no other
    /// mailbox holds it (a delete outside the trash).
    ///
    /// IMAPX with a real trash folder does the same: a deleted message moves to
    /// the trash, and only an expunge of the trash destroys it. The read is the
    /// same as in [`MailSync::expunge_message`]. The write is a patch and not a
    /// destroy, so a mailbox that a different client adds after the read stays.
    /// A message that is not in `mailbox` is left as it is.
    pub fn trash_message(&self, uid: &Id, mailbox: &Id, trash: &Id) -> Result<(), SyncError> {
        self.trash_message_as(&self.account_id, uid, mailbox, trash)
    }

    /// [`Self::trash_message`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Email/get` and `Email/set` are method calls under one `accountId`,
    /// and `mailbox` and `trash` can both be mailboxes of a shared account
    /// merged into this account's folder tree
    /// ([`crate::FolderTree::merge_shared`]). The caller resolves `account`
    /// from the held folder tree ([`crate::FolderTree::owning_account`]) and
    /// passes it here instead of assuming `self.account_id` (ROADMAP item
    /// 179(d)), the same way [`Self::expunge_message_as`] already does.
    pub fn trash_message_as(
        &self,
        account: &Id,
        uid: &Id,
        mailbox: &Id,
        trash: &Id,
    ) -> Result<(), SyncError> {
        self.remove_message_as(account, uid, mailbox, Some(trash))
    }

    /// [`MailSync::remove_messages_as`] for one message.
    fn remove_message_as(
        &self,
        account: &Id,
        uid: &Id,
        mailbox: &Id,
        trash: Option<&Id>,
    ) -> Result<(), SyncError> {
        self.remove_messages_as(account, std::slice::from_ref(uid), mailbox, trash, |_| {
            Wanted::Yes
        })?
        .pop()
        .flatten()
        .unwrap_or(Ok(()))
    }

    /// Removes many messages from `mailbox` with one `Email/get` and one
    /// `Email/set`.
    ///
    /// Each message gets the write of [`MailSync::trash_message`], or with no
    /// `trash` that of [`MailSync::expunge_message`]. A request with a destroy
    /// carries `ifInState`. After a mismatch, this function reads all messages
    /// again, at most three times in total.
    ///
    /// `wanted` is called for each message between the read and the write.
    ///
    /// The result has one entry for each of `uids`, in the same order: `None`
    /// for a message that [`Wanted`] leaves as it is. An error of the function is
    /// about the full request. To send the removal again is safe, because it
    /// starts with a new read.
    ///
    /// Give at most [`MailSync::changes_per_request`] messages. More need a
    /// second read, and a change between the two reads costs a new try.
    pub fn remove_messages_as(
        &self,
        account: &Id,
        uids: &[Id],
        mailbox: &Id,
        trash: Option<&Id>,
        wanted: impl Fn(&Id) -> Wanted,
    ) -> Result<Vec<Option<Result<(), SyncError>>>, SyncError> {
        let account_id = account.to_string();
        let mailbox_id = mailbox.to_string();
        let count = uids.len();
        let failed = |error: SyncError| {
            tracing::warn!(account_id, mailbox_id, count, %error, "removal of messages failed");
            error
        };
        let mut tries = 0;
        loop {
            tries += 1;
            let read = self
                .client
                .get_chunked(
                    &[CAPABILITY_CORE, CAPABILITY_MAIL],
                    "Email/get",
                    account,
                    uids,
                    Some(&[mailboxes::MAILBOX_IDS]),
                    |email: &Email| email.id.as_ref(),
                )
                .map_err(|error| failed(error.into()))?;
            let emails: HashMap<_, _> = read
                .list
                .iter()
                .filter_map(|email| Some((email.id.as_ref()?, email)))
                .collect();

            let mut request = SetRequest::<Email>::new(account.clone());
            let mut plan = Vec::with_capacity(count);
            for uid in uids {
                let wish = wanted(uid);
                if wish == Wanted::No {
                    plan.push(Removal::Unwanted);
                    continue;
                }
                let filed_in = match emails.get(uid) {
                    Some(email) => filed_mailboxes(uid, email),
                    None => Err(SyncError::NoSuchMessage(uid.clone())),
                };
                plan.push(match filed_in {
                    Err(error) => Removal::Known(Err(error)),
                    Ok(filed_in) if !filed_in.contains(mailbox) => Removal::Known(Ok(())),
                    Ok(filed_in) => {
                        let uid_text = uid.as_str();
                        tracing::debug!(account_id, uid = uid_text, mailbox_id, "removing message");
                        match trash {
                            None if filed_in.len() == 1 && wish == Wanted::IfElsewhere => {
                                Removal::Unwanted
                            }
                            None if filed_in.len() == 1 => {
                                request = request.destroy(uid.clone());
                                Removal::Destroy
                            }
                            Some(trash) if filed_in.len() == 1 => {
                                let patch = Filing::moved(mailbox.clone(), trash.clone()).patch();
                                request = request.update(uid.clone(), patch);
                                Removal::Update
                            }
                            _ => {
                                request = request.update(uid.clone(), mailboxes::out_of(mailbox));
                                Removal::Update
                            }
                        }
                    }
                });
            }
            if request.destroy.is_some() {
                request = request.if_in_state(read.state.clone());
            }
            let written = request.destroy.is_some() || request.update.is_some();
            let response = match written {
                true => self.writer().email_set(&request),
                false => Ok(SetResponse::new(account.clone(), read.state)),
            };
            let response = match response {
                Err(error) if error.is_state_mismatch() && tries < DESTROY_TRIES => {
                    tracing::debug!(
                        account_id,
                        mailbox_id,
                        "an email changed after the read, reading the messages again"
                    );
                    continue;
                }
                response => response.map_err(|error| failed(error.into()))?,
            };
            let outcome = |(uid, removal): (&Id, Removal)| {
                let written = match removal {
                    Removal::Unwanted => return None,
                    Removal::Known(outcome) => outcome,
                    Removal::Update => {
                        expect_updated(&response, uid).map_err(|error| missing_message(uid, error))
                    }
                    Removal::Destroy => expect_destroyed(&response, uid)
                        .map_err(|error| missing_message(uid, error)),
                };
                Some(written.inspect_err(|error| {
                    let uid_text = uid.as_str();
                    tracing::warn!(account_id, uid = uid_text, mailbox_id, %error, "message removal failed");
                }))
            };
            return Ok(std::iter::zip(uids, plan).map(outcome).collect());
        }
    }

    /// The mailboxes that hold one message, under `account`, and the `Email`
    /// state of the read.
    ///
    /// The request names one property. The default property set of `Email/get`
    /// is large and includes body parts (RFC 8621 §4.2).
    ///
    /// An id that is not in the answer gives [`SyncError::NoSuchMessage`]. RFC
    /// 8620 §5.1 puts a missing id in `notFound` and not in the list.
    ///
    /// RFC 8621 §4.1.1 sets each `mailboxIds` value to `true`. A `false` value
    /// is a protocol violation, and no write is safe to select from it. Thus
    /// this function refuses it, as `sender_for` refuses an identity without
    /// an id. It does not count the value as membership or as absence.
    fn message_mailboxes_with_state_as(
        &self,
        account: &Id,
        uid: &Id,
    ) -> Result<(BTreeSet<Id>, State), SyncError> {
        let (email, state) = self.email_with_state_as(account, uid, &[mailboxes::MAILBOX_IDS])?;
        Ok((filed_mailboxes(uid, &email)?, state))
    }

    /// Reads the message `uid` with `properties`, and the `Email` state of
    /// the read. One id is one request, so the state is that of this read.
    fn email_with_state_as(
        &self,
        account: &Id,
        uid: &Id,
        properties: &[&str],
    ) -> Result<(Email, State), SyncError> {
        let response = self.client.get_chunked(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/get",
            account,
            std::slice::from_ref(uid),
            Some(properties),
            |email: &Email| email.id.as_ref(),
        )?;
        let email = response
            .list
            .into_iter()
            .find(|email| email.id.as_ref() == Some(uid))
            .ok_or_else(|| SyncError::NoSuchMessage(uid.clone()))?;
        Ok((email, response.state))
    }

    /// Puts a message that the caller holds into a mailbox
    /// (`append_message_sync`).
    ///
    /// This is the only write here that adds a message, and the only one that
    /// sends a message as bytes. Examples are a draft, a filtered message, or a
    /// message from a different account. The bytes go to the server unchanged.
    ///
    /// ## Two round trips, because the protocol has two
    ///
    /// First a blob upload (RFC 8620 §6.1), then an `Email/import` (RFC 8621
    /// §4.8) that names the blob. A method call cannot contain the bytes of a
    /// message. An `Email/set` create from `from`, `subject` and body values is
    /// a different operation: the server builds a new message from parts. That
    /// is correct for a new draft, but not for an existing message. The new
    /// bytes are different, so signatures over the original bytes fail.
    ///
    /// The upload has the type `message/rfc822`. RFC 8620 §6.1 lets the server
    /// return a different type. This function does not read it, because the
    /// import names the blob by id only.
    ///
    /// ## The date, and dates that cannot be sent
    ///
    /// `received_at` is the Camel `date_received`, in seconds since the epoch.
    /// The server default (RFC 8621 §4.8) is the date of the most recent
    /// `Received` header, or the import time. For a message copied from a
    /// different account, that gives the copy time. The message then sorts
    /// into the incorrect position.
    ///
    /// If a `UTCDate` cannot express the time, this function sends no date (see
    /// `date::utc_date`). The caller asked for the message, so a bad date must
    /// not stop the append.
    ///
    /// ## Return value
    ///
    /// The id from the server, which is the Camel uid. `append_message_sync`
    /// must return it, and the caller has no other name for the message. RFC
    /// 8620 §5.3 lets a server return only the properties that it set. Thus the
    /// other row data is not available. The next mailbox refresh builds the
    /// row.
    ///
    /// A refusal stays [`SyncError::Client`], also for a missing mailbox. This
    /// is not [`SyncError::NoSuchFolder`], as the folder writes give. Those
    /// writes name the mailbox as the changed record, and get `notFound`. An
    /// import names the mailbox in `mailboxIds`. The server then refuses the
    /// message with `invalidProperties`, the same error as for a bad blob. Only
    /// the description text tells which property failed, and this crate does
    /// not parse it.
    pub fn import_message(
        &self,
        mailbox: &Id,
        source: Vec<u8>,
        keywords: &Keywords,
        received_at: Option<i64>,
    ) -> Result<Id, SyncError> {
        self.import_message_as(&self.account_id, mailbox, source, keywords, received_at)
    }

    /// [`Self::import_message`], against `account` instead of this sync's
    /// own account.
    ///
    /// `Email/import` is a JMAP method call under one `accountId`, and the
    /// blob it names must belong to that same account (RFC 8620 §6.1). A
    /// mailbox [`FolderTree::owning_account`] names as a shared account's
    /// (ROADMAP item 179(d), the append-path slice) needs its write to carry
    /// that account, not the account this `MailSync` addresses by default:
    /// the caller resolves `account` from the held folder tree and passes it
    /// here instead of assuming `self.account_id`.
    pub fn import_message_as(
        &self,
        account: &Id,
        mailbox: &Id,
        source: Vec<u8>,
        keywords: &Keywords,
        received_at: Option<i64>,
    ) -> Result<Id, SyncError> {
        let account_id = account.to_string();
        let mailbox_id = mailbox.to_string();
        tracing::debug!(account_id, mailbox_id, "importing message");
        let size = source.len();
        tracing::trace!(mailbox_id, size, "append_message_sync entry");
        let upload = self
            .client
            .upload_blob(account, MESSAGE_MEDIA_TYPE, source)
            .map_err(|error| {
                tracing::warn!(account_id, mailbox_id, %error, "message import failed");
                error
            })?;

        let mut import = EmailImport::new(upload.blob_id, mailbox.clone());
        for keyword in keywords.iter() {
            import = import.keyword(keyword);
        }
        if let Some(received_at) = received_at.and_then(date::utc_date) {
            import = import.received_at(UtcDate::new(received_at));
        }

        let imported = self
            .writer()
            .email_import(account, &import)
            .map_err(|error| {
                tracing::warn!(account_id, mailbox_id, %error, "message import failed");
                error
            })?;
        imported
            .id
            .ok_or_else(|| SyncError::protocol("Email/import created a message without an id"))
    }

    /// The id of an email in `mailbox` that an earlier `Email/import` of
    /// `source` made, or `None`.
    ///
    /// The server can run an import and lose the answer, for example when the
    /// connection drops. Call this after such an import, and before the import
    /// of a queued append runs again, so the message does not land two times.
    ///
    /// A match has the exact bytes of `source`, because the caller then drops
    /// its own copy. It also has the same `receivedAt` second if the import set
    /// one (RFC 8621 Section 4.4.1). With no `Message-ID` and no date, the
    /// answer is `None`.
    pub fn find_import_as(
        &self,
        account: &Id,
        mailbox: &Id,
        source: &[u8],
        received_at: Option<i64>,
    ) -> Result<Option<Id>, SyncError> {
        let copies = self.imports_of(account, mailbox, source, received_at)?;
        if copies.is_empty() {
            return Ok(None);
        }
        let found = self
            .client
            .email_get(account, &copies, Some(&["id", "blobId"]))?;
        for email in found {
            if let (Some(id), Some(blob)) = (email.id, email.blob_id)
                && self.blob_is(account, &blob, &id, source)?
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// The emails with the size, the `Message-ID` and the date of `source`.
    ///
    /// The query does not use the `header` filter, because Stalwart 1.2.1
    /// does not match `Message-ID` with it.
    fn imports_of(
        &self,
        account: &Id,
        mailbox: &Id,
        source: &[u8],
        received_at: Option<i64>,
    ) -> Result<Vec<Id>, SyncError> {
        if message_id_of(source).is_none() && received_at.is_none() {
            return Ok(Vec::new());
        }
        let Some(mut condition) =
            Self::same_size(EmailQueryFilter::in_mailbox(mailbox.clone()), source)
        else {
            return Ok(Vec::new());
        };
        if let Some(seconds) = received_at {
            let (Some(after), Some(before)) =
                (date::utc_date(seconds), date::utc_date(seconds + 1))
            else {
                return Ok(Vec::new());
            };
            condition = condition
                .after(UtcDate::new(after))
                .before(UtcDate::new(before));
        }
        self.copies_of(account, Filter::condition(condition), source)
    }

    /// What an earlier send of `outgoing` left in the account, or `None`.
    ///
    /// The connection can drop during a send. Evolution then keeps the message
    /// in the Outbox and sends it again. Call this before the import of a send,
    /// so the message does not go out two times and leaves no second draft.
    ///
    /// A match has the same `Message-ID`, headers and body. With no `Message-ID`,
    /// the answer is `None`. A sent match can be in any mailbox: the user can
    /// move or delete it before the next try. A draft must be in the staging
    /// mailbox.
    pub fn find_earlier_send(&self, outgoing: &Outgoing) -> Result<Option<EarlierSend>, SyncError> {
        let source = &outgoing.source;
        if message_id_of(source).is_none() {
            return Ok(None);
        }
        let Some(filter) = Self::same_size(EmailQueryFilter::default(), source) else {
            return Ok(None);
        };
        // Many emails can have this size. The one of an earlier try is new.
        let newest = self.client.email_query(
            &self.account_id,
            filter,
            Some(vec![Comparator::descending("receivedAt")]),
            Some(EARLIER_SEND_CANDIDATES),
            0,
        )?;
        if newest.ids.is_empty() {
            return Ok(None);
        }
        let found = self
            .client
            .email_get(&self.account_id, &newest.ids, Some(COPY_PROPERTIES))?;
        let copies = copies_among(found, source);
        if copies.is_empty() {
            return Ok(None);
        }
        if let Some((uid, refused)) = self.submitted_copy(outgoing, &copies)? {
            return Ok(Some(EarlierSend::Submitted(uid, refused)));
        }
        Ok(self
            .staged_copy(outgoing, &copies)?
            .map(EarlierSend::Staged))
    }

    /// The first of `copies` that is the message `outgoing` ([`is_same_message`])
    /// and has a submission that is not canceled (RFC 8621 Section 7.3) and that
    /// the server did not refuse for each recipient. Gives the refused recipients too.
    ///
    /// The size and the `Message-ID` are not sufficient here: Evolution keeps
    /// the `Message-ID` in a redirect, and a second redirect would not go out.
    /// An error of the download is an error of the send, so no message is lost.
    fn submitted_copy(
        &self,
        outgoing: &Outgoing,
        copies: &[Id],
    ) -> Result<Option<(Id, Refusals)>, SyncError> {
        let source = &outgoing.source;
        let envelope = outgoing.envelope.as_ref();
        let submissions = self.client.email_submission_query(
            &self.account_id,
            EmailSubmissionQueryFilter::new().with_email_ids(copies.iter().cloned()),
        )?;
        if submissions.is_empty() {
            return Ok(None);
        }
        let submissions = self
            .client
            .email_submission_get(&self.account_id, submissions)?;
        let mut submitted: BTreeMap<Id, Refusals> = submissions
            .into_iter()
            .filter(|submission| submission.undo_status.as_deref() != Some("canceled"))
            .map(|submission| {
                let refused = Refusals::of(&submission, envelope);
                (submission.email_id, refused)
            })
            .filter(|(email, refused)| copies.contains(email) && !refused.is_everyone())
            .collect();
        if submitted.is_empty() {
            return Ok(None);
        }
        let uids = Vec::from_iter(submitted.keys().cloned());
        let found = self
            .client
            .email_get(&self.account_id, &uids, Some(&["id", "blobId"]))?;
        for email in found {
            let (Some(id), Some(blob)) = (email.id, email.blob_id) else {
                continue;
            };
            let limit = source.len() as u64;
            let bytes = self
                .client
                .download_blob(&self.account_id, &blob, id.as_str(), limit)?;
            if is_same_message(&bytes, source) {
                let refused = submitted.remove(&id).unwrap_or_default();
                return Ok(Some((id, refused)));
            }
        }
        Ok(None)
    }

    /// The first of `copies` that is a draft in the staging mailbox with the
    /// exact bytes of `outgoing`.
    ///
    /// The size and the `Message-ID` are not sufficient here: a saved draft
    /// with an older text can have both, and the old text would go out.
    fn staged_copy(&self, outgoing: &Outgoing, copies: &[Id]) -> Result<Option<Id>, SyncError> {
        let found = self.client.email_get(
            &self.account_id,
            copies,
            Some(&["id", "blobId", "mailboxIds", "keywords"]),
        )?;
        for email in found {
            let staged = email
                .mailbox_ids
                .as_ref()
                .is_some_and(|ids| ids.get(&outgoing.staging) == Some(&true))
                && email
                    .keywords
                    .as_ref()
                    .is_some_and(|keywords| keywords.get("$draft") == Some(&true));
            let (true, Some(id), Some(blob)) = (staged, email.id, email.blob_id) else {
                continue;
            };
            if self.blob_is(&self.account_id, &blob, &id, &outgoing.source)? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Whether the blob of the email `id` has the bytes of `source`. A blob that
    /// the server does not give counts as different. A busy server is an error.
    fn blob_is(&self, account: &Id, blob: &Id, id: &Id, source: &[u8]) -> Result<bool, SyncError> {
        let limit = source.len() as u64;
        match self.client.download_blob(account, blob, id.as_str(), limit) {
            Ok(bytes) => Ok(bytes == source),
            Err(
                error @ (jmap_client::Error::Http { .. }
                | jmap_client::Error::ResponseTooLarge { .. }),
            ) if !error.is_unauthorized()
                && !matches!(
                    error,
                    jmap_client::Error::Http {
                        status: 502..=504,
                        ..
                    }
                ) =>
            {
                tracing::debug!(uid = id.as_str(), %error, "an earlier copy did not read");
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// `condition`, only for the emails with the size of `source`.
    fn same_size(condition: EmailQueryFilter, source: &[u8]) -> Option<EmailQueryFilter> {
        let size = u64::try_from(source.len()).ok()?;
        Some(condition.min_size(size).max_size(size + 1))
    }

    /// The [`copies_among`] the emails that `filter` finds, in the order of the
    /// server.
    fn copies_of(
        &self,
        account: &Id,
        filter: Filter<EmailQueryFilter>,
        source: &[u8],
    ) -> Result<Vec<Id>, SyncError> {
        let found =
            self.client
                .email_query_then_get(account, filter, None, Some(COPY_PROPERTIES))?;
        Ok(copies_among(found, source))
    }

    /// Sends one message (the `send_to_sync` of a `CamelTransport`).
    ///
    /// One upload and two requests, in this order, for the reasons that
    /// [`Outgoing`] gives. The import puts the message into the staging mailbox
    /// as a draft. The submission then names the imported id. Its patch files
    /// the message in the sent-mail mailbox when the server accepts it.
    ///
    /// The two requests are separate. RFC 8620 §5.3 lets an
    /// `EmailSubmission/set` name the creation id of the import, but the upload
    /// must occur first in all cases. One combined request saves one round trip
    /// of three. But then an import refusal and a submission refusal look the
    /// same. The user must know which one occurred: the account did not accept
    /// the message, or the message is in Drafts and was not sent.
    ///
    /// The return value is the id of the message in the account. The staging
    /// or destination mailbox lists it with this uid. The submission id is not
    /// returned, because this provider cannot undo a send.
    ///
    /// A refusal is [`SyncError::Client`], from the call that refused it.
    /// Examples: an unknown identity, a `From` that does not agree with the
    /// identity, a message larger than the upload limit. See [`Outgoing`] for
    /// what a refused submission leaves.
    ///
    /// This function calls [`MailSync::stage_outgoing_message`] and then
    /// [`MailSync::submit_staged_message`]. To retry after a credential
    /// failure, call those two separately, so that only the failed request
    /// occurs again. See `stage_outgoing_message` for the reason.
    pub fn send_message(&self, outgoing: Outgoing) -> Result<Id, SyncError> {
        let uid = self.stage_outgoing_message(&outgoing)?;
        self.submit_staged_message(&uid, &outgoing)?;
        Ok(uid)
    }

    /// The first request of [`MailSync::send_message`]: imports the bytes of
    /// `outgoing` into its staging mailbox as a draft.
    ///
    /// This is a separate call so that a caller can retry only the failed
    /// request after a credential refresh. The transport in `jmap-mail` does
    /// this. Assume that [`MailSync::submit_staged_message`] fails with a 401
    /// and the caller runs all of `send_message` again. The second run then
    /// imports the message again: the first import stays, and nothing tells
    /// this crate that the account has the message.
    pub fn stage_outgoing_message(&self, outgoing: &Outgoing) -> Result<Id, SyncError> {
        let keywords = Outgoing::staged_keywords();
        // No `receivedAt`: the message arrives now, and all clients of the
        // account read the time from the server clock. `import_message` traces
        // this part of the send.
        self.import_message(&outgoing.staging, outgoing.source.clone(), &keywords, None)
    }

    /// The second request of [`MailSync::send_message`]: gives `uid` to the
    /// submission function of the server. [`MailSync::stage_outgoing_message`]
    /// must import `uid` first.
    ///
    /// If the server sends the message but does not file it, see
    /// [`send::file_sent`]. If it refuses each recipient, the message is a draft
    /// again and the error is [`SyncError::NobodyReached`].
    pub fn submit_staged_message(
        &self,
        uid: &Id,
        outgoing: &Outgoing,
    ) -> Result<Submitted, SyncError> {
        let account_id = self.account_id().to_string();
        let identity_id = outgoing.identity.to_string();
        let message_uid = uid.to_string();
        tracing::debug!(account_id, identity_id, message_uid, "submitting message");

        let patch = outgoing.accepted_patch();
        let submitted = self
            .writer()
            .submit_email_and_update(
                &self.account_id,
                uid,
                &outgoing.identity,
                outgoing.envelope.clone(),
                patch.clone(),
            )
            .map_err(|error| {
                tracing::warn!(account_id, identity_id, uid = message_uid, %error, "message submission failed");
                error
            })?;
        let refused = Refusals::ask(
            &self.client,
            &self.account_id,
            &submitted.submission,
            outgoing.envelope.as_ref(),
        );
        if refused.is_everyone() {
            tracing::warn!(
                account_id,
                uid = message_uid,
                "no recipient gets the message"
            );
            // Without the update, the message is still a draft.
            if submitted.update_error.is_none() {
                let last = outgoing.destination.as_ref();
                let staging = &outgoing.staging;
                send::take_back(&self.writer(), &self.account_id, uid, staging, last);
            }
            return Err(SyncError::NobodyReached(refused));
        }
        let (Some(refusal), Some(patch)) = (submitted.update_error, patch) else {
            return Ok(Submitted {
                filed: true,
                refused,
            });
        };
        let filed = send::file_sent(&self.writer(), &self.account_id, uid, patch, refusal);
        Ok(Submitted {
            // With no destination, the message is already in its last mailbox.
            filed: filed || outgoing.destination.is_none(),
            refused,
        })
    }

    /// Files `uid`, which an earlier send submitted ([`EarlierSend::Submitted`]).
    ///
    /// The server can stop between the submission and the move, and then the
    /// sent message is still a draft. The result is [`Submitted::filed`].
    pub fn file_submitted_message(&self, uid: &Id, outgoing: &Outgoing) -> Result<bool, SyncError> {
        let found = self.client.email_get(
            &self.account_id,
            std::slice::from_ref(uid),
            Some(&["id", "mailboxIds", "keywords"]),
        )?;
        // With no copy, there is nothing to file.
        let Some(email) = found.into_iter().next() else {
            return Ok(false);
        };
        let is_draft = email
            .keywords
            .is_some_and(|keywords| keywords.get(jmap_proto::mail::keyword::DRAFT) == Some(&true));
        let is_in = |mailbox: &Id| {
            let ids = email.mailbox_ids.as_ref();
            ids.is_some_and(|ids| ids.get(mailbox) == Some(&true))
        };
        let last = outgoing.destination.as_ref().unwrap_or(&outgoing.staging);
        let is_filed = is_in(last);
        if !is_filed && !is_in(&outgoing.staging) {
            // The user moved or deleted the message. Leave it there.
            return Ok(false);
        }
        let patch = outgoing.accepted_patch();
        let (true, Some(patch)) = (is_draft || !is_filed, patch) else {
            return Ok(is_filed);
        };
        let reason = "an earlier send lost its answer";
        let filed = send::file_sent(&self.writer(), &self.account_id, uid, patch, reason);
        Ok(filed || is_filed)
    }

    /// Removes `uid` from the account after the server refused its submission.
    ///
    /// The caller keeps the message. Without this, each new try of a message in
    /// the Outbox leaves one more draft.
    pub fn discard_staged_message(&self, uid: &Id) -> Result<(), SyncError> {
        Ok(self.client.email_destroy(&self.account_id, uid)?)
    }

    /// The identity and the envelope sender for a message sent from `address`.
    /// A `CamelTransport` needs them to fill in [`Outgoing`].
    ///
    /// `address` is an addr-spec, as in `Envelope::mail_from` and in the Camel
    /// `from` argument: no display name and no angle brackets.
    /// [`identity::sender_for`] selects the identity.
    ///
    /// **Use the envelope sender, not the `From` header.** The two can be
    /// different. The envelope sender is the account that the user selected in
    /// the composer. A `From` header can be a list address or a second author.
    /// RFC 8621 §7 lets the server compare the header with the identity. This
    /// side cannot do that check. A disagreement gives the server refusal and
    /// its reason.
    ///
    /// This function sends one `Identity/get` for each call, with no cache.
    /// The user can change identities from a different client, and a send is
    /// not frequent. A cache can then submit through a removed identity, or
    /// not find a new identity.
    pub fn sender_for(
        &self,
        address: &str,
        choice: Option<&identity::Choice>,
    ) -> Result<identity::Sender, SyncError> {
        let identities = self.client.identities(&self.account_id)?;
        identity::sender_for(&identities, address, choice)
    }

    /// The two mailboxes for an outgoing message. A `CamelTransport` needs them
    /// to fill in [`Outgoing::staging`] and [`Outgoing::destination`].
    ///
    /// [`OutgoingMailboxes::of`] selects the mailboxes and handles a missing
    /// mailbox. This function adds the round trip: one `Mailbox/get` for each
    /// send, with no cache.
    ///
    /// The reason is the same as for [`MailSync::sender_for`]. A cached
    /// folder tree can stage a message in a mailbox that a different client
    /// deleted, or not find a new Sent folder. A send is not frequent, and it
    /// already includes an upload.
    ///
    /// This function does not use the [`FolderTree`] of the store, although
    /// that saves one request. The transport is a separate `CamelService` with
    /// no pointer to the store (see `crate::transport` in `jmap-mail`). A link
    /// here would add a relation that Camel does not have.
    ///
    /// If the account has no mailbox for an outgoing message, this function
    /// gives [`SyncError::NoOutgoingFolder`]. The caller gets this error before
    /// it uploads anything.
    pub fn outgoing_mailboxes(&self) -> Result<OutgoingMailboxes, SyncError> {
        let (_, tree) = self.folder_tree()?;
        OutgoingMailboxes::of(&tree).ok_or(SyncError::NoOutgoingFolder)
    }

    /// All `Quota` objects of the account (RFC 9425 §3). `get_quota_info_sync`
    /// in `jmap-mail` reads them to give the quota of a folder.
    ///
    /// One `Quota/get` with `ids: null`, which is how RFC 9425 asks for all
    /// quotas. The store does not know the quota ids before this call. JMAP
    /// quotas apply to the account, not to a mailbox. The caller selects the
    /// quotas that apply to the folder.
    pub fn quotas(&self) -> Result<Vec<jmap_proto::quota::Quota>, SyncError> {
        Ok(self.client.quotas(&self.account_id)?)
    }

    /// Sets whether the user wants to see a folder. Both vfuncs of
    /// `CamelSubscribable` use this write.
    ///
    /// One method for both vfuncs, because on the wire this is one
    /// `Mailbox/set` update. RFC 8621 §2 gives a mailbox the `isSubscribed`
    /// property. `subscribe_folder_sync` and `unsubscribe_folder_sync` only set
    /// different values.
    ///
    /// The value goes to the server, not to a local list in Evolution. That is
    /// the purpose of the property: a subscription applies to the account, so
    /// a folder hidden on one device is hidden on all devices.
    ///
    /// This function always writes, with no "no change" check as in
    /// [`MailSync::set_keywords`]. A keyword change already contains the
    /// difference. Here, only a folder listing can tell the current value, and
    /// a listing is a cache. A change from a different client makes it
    /// incorrect, and the check would then drop the write of the user. One
    /// more round trip is the safer cost.
    ///
    /// A mailbox that the account does not hold gives
    /// [`SyncError::NoSuchFolder`]. This is equivalent to
    /// [`MailSync::set_keywords`] for a missing message. A different client can
    /// delete the folder, and the subscription is then not necessary. All
    /// other refusals stay [`SyncError::Client`].
    pub fn set_subscribed(&self, mailbox: &Id, subscribed: bool) -> Result<(), SyncError> {
        self.set_subscribed_as(&self.account_id, mailbox, subscribed)
    }

    /// [`Self::set_subscribed`], against `account` instead of this sync's
    /// own account.
    ///
    /// `Mailbox/set` is a method call under one `accountId`, and `mailbox`
    /// can be a mailbox of a shared account merged into this account's
    /// folder tree ([`crate::FolderTree::merge_shared`]). The caller resolves
    /// `account` from the held folder tree
    /// ([`crate::FolderTree::owning_account`]) and passes it here instead of
    /// assuming `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::file_message_as`] already does.
    pub fn set_subscribed_as(
        &self,
        account: &Id,
        mailbox: &Id,
        subscribed: bool,
    ) -> Result<(), SyncError> {
        let account_id = account.to_string();
        let mailbox_id = mailbox.to_string();
        tracing::debug!(
            account_id,
            mailbox_id,
            subscribed,
            "setting mail folder subscription"
        );
        self.client
            .mailbox_update(
                account,
                mailbox,
                serde_json::json!({ "isSubscribed": subscribed }),
            )
            .map_err(|error| {
                let error = folder_error(mailbox, error);
                tracing::warn!(account_id, mailbox_id, subscribed, %error, "mail folder subscription change failed");
                error
            })
    }

    /// Makes a folder (`create_folder_sync`).
    ///
    /// The return value is the full folder, not only its id. Camel needs it:
    /// `camel_store_create_folder_sync` gives the `CamelFolderInfo` directly to
    /// the folder tree of Evolution. With only the id, the caller must list the
    /// account again to get the Camel path. This crate makes the path from the
    /// parent path and the encoded name.
    ///
    /// `parent` is the folder above the new folder. It is a [`FolderInfo`],
    /// not an [`Id`]: the request needs the id, and the answer needs the path.
    /// Only the tree of the caller has both.
    ///
    /// **The name comes from the server if it is not blank, and from the
    /// request if it is blank.** RFC 8620 §5.3 lets a server return only the
    /// properties that it set for a created record. Thus an unchanged `name`
    /// can be absent from the response. [`Mailbox::name`] is not an `Option`,
    /// so an absent name is blank. A blank name must not give an empty path.
    /// A non-blank name shows a server normalisation (for example, trimmed
    /// whitespace or Unicode normalisation). `created_resource` in
    /// `jmap-collection-sync` does the same for address books and calendars.
    /// If this function ignores the server name, the cached path stays
    /// incorrect until the next full listing. `created_folder_name` makes the
    /// selection. The RFC always guarantees the id.
    ///
    /// The counts are zero and there are no children. A new mailbox has no
    /// mail and no child mailboxes yet. The role is `None`, because the request
    /// sets no role. A role read from the response would bypass the role
    /// selection of [`FolderTree`], which prevents two inboxes in one account.
    ///
    /// The create asks for `isSubscribed: true`. RFC 8621 §2 lets the server
    /// pick the default for an unstated value. Stalwart 1.0.1 picked
    /// unsubscribed, and states it rather than omitting the property, so a
    /// client that does not ask stays silently unsubscribed. The user asked
    /// for this folder, so the user wants to see it; a hidden new folder
    /// would be wrong until the next listing. `jmap-collection-sync`'s
    /// `create_collection` requests the same property for the same reason.
    ///
    /// A refusal (for example, a duplicate sibling name or a missing parent)
    /// stays [`SyncError::Client`]. The server reason is a message for the
    /// user, and this crate cannot add to it.
    pub fn create_folder(
        &self,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<FolderInfo, SyncError> {
        self.create_folder_as(&self.account_id.clone(), parent, name)
    }

    /// [`Self::create_folder`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Mailbox/set` is a method call under one `accountId`, and `parent` can
    /// be a folder of a shared account merged into this account's folder
    /// tree ([`crate::FolderTree::merge_shared`]). The caller resolves
    /// `account` from the parent's own [`FolderInfo::account_id`] instead of
    /// assuming `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::set_subscribed_as`] already does.
    pub fn create_folder_as(
        &self,
        account: &Id,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<FolderInfo, SyncError> {
        let mut requested = Mailbox::new(name).is_subscribed(true);
        if let Some(parent) = parent {
            requested = requested.with_parent_id(parent.id.clone());
        }
        let account_id = account.to_string();
        tracing::debug!(account_id, name, "creating mail folder");
        let created = match self.client.mailbox_create(account, &requested) {
            Ok(created) => created,
            Err(error) => {
                tracing::warn!(account_id, name, %error, "mail folder create failed");
                return Err(error.into());
            }
        };
        let id = created
            .id
            .ok_or_else(|| SyncError::protocol("Mailbox/set created a mailbox without an id"))?;
        let name = created_folder_name(&created.name, name);

        Ok(FolderInfo {
            id,
            path: path::join(
                parent.map(|parent| parent.path.as_str()),
                &path::encode_component(name),
            ),
            display_name: name.to_owned(),
            role: None,
            total: 0,
            unread: 0,
            subscribed: created.is_subscribed.unwrap_or(true),
            // The server was not asked for `myRights` on a create, and the
            // caller who just created the mailbox is its owner.
            may_add_items: None,
            may_remove_items: None,
            may_set_seen: None,
            may_set_keywords: None,
            may_share: None,
            // `None` when `account` is this `MailSync`'s own account, the
            // common case; `Some` keeps the shared owner so a later lookup
            // by this mailbox's id (`FolderTree::owning_account`) finds it.
            account_id: (account != self.account_id()).then(|| account.clone()),
            children: Vec::new(),
        })
    }

    /// Removes a folder (`delete_folder_sync`).
    ///
    /// This function uses the mailbox id, not the path, as all other writes
    /// here do. The caller got the folder from a listing, and a rename from a
    /// different client can already make that path incorrect.
    ///
    /// This function does not send `onDestroyRemoveEmails`. In RFC 8621 §2.5,
    /// this argument also removes all messages in the folder. Camel did not ask
    /// for that, and it would delete the mail of the user. Instead, the server
    /// refuses with `mailboxHasChild` or `mailboxHasEmail`. These refusals stay
    /// unchanged as [`SyncError::Client`], for the caller to show to the user.
    ///
    /// These refusals have no variant of their own, but a missing folder has.
    /// A variant is necessary only when Camel has an error code for it. Camel
    /// has no code for these two. A conversion would lose the server
    /// description.
    ///
    /// A mailbox that the account does not hold gives
    /// [`SyncError::NoSuchFolder`], as in [`MailSync::set_subscribed`]. If a
    /// different client removed the folder first, the result is what the user
    /// asked for. It is not a failure.
    pub fn delete_folder(&self, mailbox: &Id) -> Result<(), SyncError> {
        self.delete_folder_as(&self.account_id.clone(), mailbox)
    }

    /// [`Self::delete_folder`], against `account` instead of this sync's own
    /// account. The caller resolves `account` from the held folder tree
    /// ([`crate::FolderTree::owning_account`]) instead of assuming
    /// `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::set_subscribed_as`] already does.
    pub fn delete_folder_as(&self, account: &Id, mailbox: &Id) -> Result<(), SyncError> {
        let account_id = account.to_string();
        let mailbox_id = mailbox.to_string();
        tracing::debug!(account_id, mailbox_id, "deleting mail folder");
        if let Err(error) = self.writer().mailbox_destroy(account, mailbox) {
            tracing::warn!(account_id, mailbox_id, %error, "mail folder delete failed");
            return Err(folder_error(mailbox, error));
        }
        Ok(())
    }

    /// Renames a folder, and moves it (`rename_folder_sync`).
    ///
    /// One method for both, because Camel uses one vfunc for both. A Camel path
    /// contains the folder name and its position. Thus "Work/Notes" to
    /// "Archive/Notes" and "Work/Notes" to "Work/Minutes" are the same call. On
    /// the wire, they are the `name` and `parentId` properties of one
    /// `Mailbox/set` update.
    ///
    /// **This function always sends both properties**, also `parentId: null`
    /// for a move to the top level. To send only changed values, this function
    /// needs the earlier values. Only the listing of the caller has them, and
    /// that is a cache. A move from a different client can make it incorrect,
    /// and the write would then be lost. The user asked for a position, and
    /// that position includes both properties. Without `parentId`, the returned
    /// path could be incorrect.
    ///
    /// The return value is the new Camel path of the folder, for the reason
    /// that [`MailSync::create_folder`] returns a full folder. The caller uses
    /// that path as the folder key, and only this crate can make it from a
    /// mailbox name. A rename does not change the counts, role, subscription,
    /// or children of the folder.
    ///
    /// `name` is a mailbox name, not a path component, as in
    /// [`MailSync::create_folder`]. A `/` in it is part of the name, and this
    /// function encodes it as `%2F`.
    ///
    /// This function does not use `ifInState`, for the reason that
    /// [`MailSync::set_keywords`] gives.
    ///
    /// A mailbox that the account does not hold gives
    /// [`SyncError::NoSuchFolder`], as in all other writes that name a
    /// mailbox. All other refusals stay [`SyncError::Client`]. Examples are a
    /// duplicate sibling name, a missing parent, or a move into the subtree of
    /// the folder. Each is a message for the user, and Camel has no code for
    /// them.
    pub fn rename_folder(
        &self,
        folder: &Id,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<String, SyncError> {
        self.rename_folder_as(&self.account_id.clone(), folder, parent, name)
    }

    /// [`Self::rename_folder`], against `account` instead of this sync's own
    /// account. The caller resolves `account` from the renamed folder's own
    /// [`FolderInfo::account_id`] (held by the listing above this crate)
    /// instead of assuming `self.account_id` (ROADMAP item 179(d)), the same
    /// way [`Self::set_subscribed_as`] already does.
    pub fn rename_folder_as(
        &self,
        account: &Id,
        folder: &Id,
        parent: Option<&FolderInfo>,
        name: &str,
    ) -> Result<String, SyncError> {
        let account_id = account.to_string();
        let mailbox_id = folder.to_string();
        tracing::debug!(account_id, mailbox_id, name, "renaming mail folder");
        self.client
            .mailbox_update(
                account,
                folder,
                serde_json::json!({
                    "name": name,
                    "parentId": parent.map(|parent| parent.id.as_str()),
                }),
            )
            .map_err(|error| {
                let error = folder_error(folder, error);
                tracing::warn!(account_id, mailbox_id, name, %error, "mail folder rename failed");
                error
            })?;

        Ok(path::join(
            parent.map(|parent| parent.path.as_str()),
            &path::encode_component(name),
        ))
    }

    /// One `Email/set` update against `account`. A `notFound` refusal gives
    /// [`SyncError::NoSuchMessage`], because the message is gone.
    fn update_email_as(
        &self,
        account: &Id,
        uid: &Id,
        patch: serde_json::Value,
    ) -> Result<(), SyncError> {
        self.writer()
            .email_update(account, uid, patch)
            .map_err(|error| missing_message(uid, error))
    }

    /// The start of the listing for `filter`: the state, the ids and the first messages.
    ///
    /// This is one request. A second query with a limit gives the ids for its
    /// `Email/get`, because one `Email/get` cannot take the ids of a large
    /// mailbox. The first query alone decides what the listing has.
    ///
    /// A server that takes fewer calls in one request, or that limits the rate of
    /// these calls, gives only the state here.
    fn first_page(
        &self,
        account: &Id,
        filter: &Filter<EmailQueryFilter>,
    ) -> Result<FirstPage, SyncError> {
        if !self.client.takes_calls_in_one_request(4) {
            return self.state_alone(account);
        }

        let mut state = GetRequest::ids(account.clone(), std::iter::empty::<Id>());
        state.properties = Some(vec!["id".to_owned()]);
        let every_id = first_query(account, filter);
        let mut first_ids = first_query(account, filter);
        first_ids.limit = Some(self.objects_in_get() as u64);
        first_ids.calculate_total = false;
        let calls: [String; 4] = std::array::from_fn(|_| self.client.next_call_id());
        let mut emails = GetRequest::all(account.clone()).ids_ref(ResultReference::new(
            calls[2].clone(),
            "Email/query",
            "/ids",
        ));
        emails.properties = Some(SUMMARY_PROPERTIES.iter().map(|&p| p.to_owned()).collect());

        let request = Request::new([CAPABILITY_CORE, CAPABILITY_MAIL])
            .call("Email/get", &state, &calls[0])
            .and_then(|request| request.call("Email/query", &every_id, &calls[1]))
            .and_then(|request| request.call("Email/query", &first_ids, &calls[2]))
            .and_then(|request| request.call("Email/get", &emails, &calls[3]))
            .map_err(jmap_client::Error::from)?;
        let mut answers = self
            .client
            .api_call(&request)?
            .method_responses
            .into_iter()
            .map(|answer| (answer.call_id.clone(), answer))
            .collect();

        let state = answer_to::<GetResponse<Email>>(&mut answers, &calls[0], "Email/get");
        let query = answer_to(&mut answers, &calls[1], "Email/query");
        let (state, query) = match (state, query) {
            (Err(error), _) | (_, Err(error)) if is_rate_limit(&error) => {
                return self.state_alone(account);
            }
            (state, query) => (state?, query?),
        };
        let emails = answer_to(&mut answers, &calls[3], "Email/get")
            .map(|response: GetResponse<Email>| response.list)
            .unwrap_or_else(|error| {
                // The caller gets each message that is not here with its own request.
                tracing::debug!(%error, "no first page together with the query");
                Vec::new()
            });
        Ok(FirstPage {
            state: state.state,
            query: Some(query),
            emails,
        })
    }

    /// A [`FirstPage`] with only the state. The client waits and tries a single
    /// call again when the server limits the rate.
    fn state_alone(&self, account: &Id) -> Result<FirstPage, SyncError> {
        Ok(FirstPage {
            state: self.client.email_state(account)?,
            query: None,
            emails: Vec::new(),
        })
    }

    /// The message ids of a mailbox that agree with `filter`, for a search on
    /// the server (`folder.rs` in `jmap-mail` translates a Camel search
    /// expression). `Email/query` has no mailbox limit of its own. Thus this
    /// function adds the mailbox condition with an AND, as
    /// `message_ids` does.
    pub fn search(
        &self,
        mailbox: &Id,
        filter: Filter<EmailQueryFilter>,
    ) -> Result<Vec<Id>, SyncError> {
        self.search_as(&self.account_id, mailbox, filter)
    }

    /// [`Self::search`], against `account` instead of this sync's own
    /// account.
    ///
    /// `Email/query` is a method call under one `accountId`, and `mailbox`
    /// can be a mailbox of a shared account merged into this account's
    /// folder tree ([`crate::FolderTree::merge_shared`]). The caller resolves
    /// `account` from the held folder tree
    /// ([`crate::FolderTree::owning_account`]) and passes it here instead of
    /// assuming `self.account_id` (ROADMAP item 179(d)), the same way
    /// [`Self::messages_as`] already does.
    pub fn search_as(
        &self,
        account: &Id,
        mailbox: &Id,
        filter: Filter<EmailQueryFilter>,
    ) -> Result<Vec<Id>, SyncError> {
        self.paged_query(
            account,
            Filter::and([
                Filter::condition(EmailQueryFilter::in_mailbox(mailbox.clone())),
                filter,
            ]),
            None,
        )
    }

    /// Gets the ids of all pages of `Email/query` for `filter` under `account`,
    /// oldest first. EDS removes each cached message that a partial list does
    /// not have, so a partial list is an error.
    ///
    /// `first` is the answer for the first page, if the caller has it.
    fn paged_query(
        &self,
        account: &Id,
        filter: Filter<EmailQueryFilter>,
        first: Option<QueryResponse>,
    ) -> Result<Vec<Id>, SyncError> {
        Ok(self.client.query_every_id_after(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/query",
            account,
            filter,
            Some(oldest_first()),
            first,
        )?)
    }

    /// The maximum number of ids in one `Email/get` for this account.
    ///
    /// This is the `maxObjectsInGet` of the server, if it has one. A request
    /// for more ids fails fully with `requestTooLarge`. RFC 8620 §2 requires
    /// the limit. If the server does not supply it, this function uses a small
    /// fallback value.
    ///
    /// The value also has a maximum. A server can advertise a limit larger than
    /// a mailbox. One `/get` for fifty thousand messages makes Evolution wait
    /// with the folder half open. Chunks keep each response small, at the
    /// cost of more round trips.
    fn objects_in_get(&self) -> usize {
        let advertised = self
            .client
            .session()
            .max_objects_in_get()
            .and_then(|limit| usize::try_from(limit).ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(FALLBACK_OBJECTS_IN_GET);
        advertised.min(MAX_OBJECTS_PER_GET)
    }
}

/// What [`MailSync::first_page`] gives.
struct FirstPage {
    /// The state from before the query.
    state: State,
    /// The first page of all ids, if the server was asked for it.
    query: Option<QueryResponse>,
    /// The first messages. Some or all can be missing.
    emails: Vec<Email>,
}

/// The query for the messages of `filter` from the start, oldest first.
fn first_query(
    account: &Id,
    filter: &Filter<EmailQueryFilter>,
) -> QueryRequest<Filter<EmailQueryFilter>> {
    let mut request = QueryRequest::new(account.clone()).filter(filter.clone());
    request.sort = Some(oldest_first());
    request.calculate_total = true;
    request
}

/// The order of the messages in a listing.
fn oldest_first() -> Vec<Comparator> {
    vec![Comparator::ascending("receivedAt")]
}

/// Whether the server refused a call because of too many calls (RFC 8620 §3.6.1).
fn is_rate_limit(error: &jmap_client::Error) -> bool {
    matches!(error, jmap_client::Error::Method(error) if error.error_type == "limit")
}

/// Takes the answer to `call_id` out of `answers` and parses it.
fn answer_to<T: serde::de::DeserializeOwned>(
    answers: &mut HashMap<String, Invocation>,
    call_id: &str,
    method: &str,
) -> Result<T, jmap_client::Error> {
    let answer = answers
        .remove(call_id)
        .ok_or_else(|| jmap_client::Error::Protocol(format!("no answer to {method}")))?;
    let arguments = Client::unwrap_invocation(answer, method)?;
    Ok(serde_json::from_value(arguments)?)
}

/// The properties that a delta requests: the summary row properties, plus
/// `mailboxIds`.
///
/// `mailboxIds` is not in [`SUMMARY_PROPERTIES`]. A listing already knows the
/// mailbox, because its `Email/query` names one mailbox. [`MessageSummary`]
/// and `CamelFolderSummary` rows have no field for it. Only a delta needs it,
/// to put each message in `present` or `absent`.
fn filing_properties() -> Vec<&'static str> {
    let mut properties = SUMMARY_PROPERTIES.to_vec();
    properties.push("mailboxIds");
    properties
}

/// The name for a new folder: `server_name` if it is not blank (a server
/// normalisation), otherwise `requested_name` (RFC 8620 §5.3: no change).
///
/// `created_resource` in `jmap-collection-sync` makes the same blank or
/// non-blank selection for address books and calendars. A Fastmail server
/// sent no `name` in a create response, and did not echo the requested name.
fn created_folder_name<'a>(server_name: &'a str, requested_name: &'a str) -> &'a str {
    if server_name.trim().is_empty() {
        requested_name
    } else {
        server_name
    }
}

/// Converts a mailbox write error. A `notFound` refusal gives
/// [`SyncError::NoSuchFolder`], because the mailbox is gone.
///
/// The three writes that name a mailbox (subscribe, delete, rename) use this
/// function. Thus they cannot give different errors for the same `notFound`.
fn folder_error(mailbox: &Id, error: jmap_client::Error) -> SyncError {
    match &error {
        jmap_client::Error::Set(set_error)
            if set_error.error_type == jmap_proto::error::set::NOT_FOUND =>
        {
            SyncError::NoSuchFolder(mailbox.clone())
        }
        _ => SyncError::Client(error),
    }
}

/// The maximum number of messages in a delta before a full listing of the
/// mailbox costs less.
///
/// Both options cost `Email/get` round trips, and these take almost all of the
/// refresh time. The delta fetches each message that it names. `held` does not
/// limit that number, because `Email/changes` reports on the full account.
/// The listing fetches the mailbox. The row count of the caller is the only
/// free estimate of the mailbox size. Thus a delta that names more messages
/// than the mailbox has rows costs more than a listing.
///
/// The minimum is one `Email/get`. A listing always needs more than one round
/// trip: the state, a query, and one `/get` for each page. Thus a delta that
/// fits in one `/get` always costs less. Without this minimum, an empty mailbox
/// would list again after each change anywhere in the account.
fn catch_up_limit(held: usize, objects_in_get: usize) -> usize {
    held.max(objects_in_get)
}

/// The media type of an uploaded message. RFC 2046 §5.2.1 defines it for an
/// encapsulated RFC 5322 message.
const MESSAGE_MEDIA_TYPE: &str = "message/rfc822";

/// The value to use when the server does not publish `maxObjectsInGet`. It is
/// small, so all servers accept it. The cost is more round trips for a server
/// that does not obey the RFC.
const FALLBACK_OBJECTS_IN_GET: usize = 50;

/// How many of the newest emails with the size of an outgoing message
/// [`MailSync::find_earlier_send`] reads.
const EARLIER_SEND_CANDIDATES: u64 = 100;

/// The properties that [`copies_among`] compares.
const COPY_PROPERTIES: &[&str] = &["id", "size", "messageId"];

/// The ids of the emails in `found` that have the exact size and the
/// `Message-ID` of `source`, in the same order.
///
/// Stalwart 1.2.1 does not match `Message-ID` with the `header` filter, so
/// this function compares `messageId` from `Email/get`.
fn copies_among(found: Vec<Email>, source: &[u8]) -> Vec<Id> {
    let size = source.len() as u64;
    let message_id = message_id_of(source);
    found
        .into_iter()
        .filter(|email| {
            email.size == Some(size)
                && message_id.as_ref().is_none_or(|wanted| {
                    email
                        .message_id
                        .as_ref()
                        .is_some_and(|ids| ids.iter().any(|id| id == wanted))
                })
        })
        .filter_map(|email| email.id)
        .collect()
}

/// The `Message-ID` of an RFC 5322 message, without angle brackets.
///
/// The function reads the header block only, and joins folded lines.
fn message_id_of(source: &[u8]) -> Option<String> {
    let mut value: Option<Vec<u8>> = None;
    for line in source.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            break;
        }
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if let Some(value) = value.as_mut() {
                value.extend_from_slice(line);
            }
            continue;
        }
        if value.is_some() {
            break;
        }
        if let Some(rest) = line
            .get(..11)
            .filter(|name| name.eq_ignore_ascii_case(b"message-id:"))
            .map(|_| &line[11..])
        {
            value = Some(rest.to_vec());
        }
    }
    let value = String::from_utf8(value?).ok()?;
    let id = value.trim().trim_start_matches('<');
    let id = id.split('>').next().unwrap_or(id).trim();
    (!id.is_empty()).then(|| id.to_owned())
}

/// Whether two RFC 5322 messages have the same headers and the same body.
///
/// The order and the folding of the headers do not count. Camel changes both
/// when a message goes from the composer to the Outbox after a failed send.
fn is_same_message(one: &[u8], other: &[u8]) -> bool {
    let (one_headers, one_body) = headers_and_body(one);
    let (other_headers, other_body) = headers_and_body(other);
    one_body == other_body && one_headers == other_headers
}

/// The headers of a message, sorted and without white space, and its body.
fn headers_and_body(source: &[u8]) -> (Vec<Vec<u8>>, &[u8]) {
    let mut headers: Vec<Vec<u8>> = Vec::new();
    let mut rest = source;
    while let Some(end) = rest.iter().position(|&byte| byte == b'\n') {
        let (line, after) = rest.split_at(end + 1);
        rest = after;
        if matches!(line, b"\n" | b"\r\n") {
            break;
        }
        let text = line.iter().copied().filter(|b| !b.is_ascii_whitespace());
        match headers.last_mut() {
            Some(header) if line.starts_with(b" ") || line.starts_with(b"\t") => {
                header.extend(text);
            }
            _ => headers.push(text.collect()),
        }
    }
    headers.sort_unstable();
    (headers, rest)
}

/// Whether the server does not serve this blob, but can serve another one of the
/// same message: an HTTP 4xx answer, or more bytes than the listing promised.
///
/// 401 and a rate limit are about the client, so another blob id does not help.
fn refuses_blob(error: &SyncError) -> bool {
    let SyncError::Client(error) = error else {
        return false;
    };
    match error {
        jmap_client::Error::ResponseTooLarge { .. } => true,
        jmap_client::Error::Http { status, .. } => {
            (400..500).contains(status) && !error.is_unauthorized() && !error.is_rate_limited()
        }
        _ => false,
    }
}

/// `error` about the message `uid`: a `notFound` is [`SyncError::NoSuchMessage`].
fn missing_message(uid: &Id, error: jmap_client::Error) -> SyncError {
    match &error {
        jmap_client::Error::Set(refusal)
            if refusal.error_type == jmap_proto::error::set::NOT_FOUND =>
        {
            SyncError::NoSuchMessage(uid.clone())
        }
        _ => SyncError::Client(error),
    }
}

/// The answer of the caller of [`MailSync::remove_messages_as`] about one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// The message stays as it is.
    No,
    /// The message leaves the mailbox, but only if this does not destroy it.
    IfElsewhere,
    /// The message leaves the mailbox.
    Yes,
}

/// What [`MailSync::remove_messages_as`] does with one message.
enum Removal {
    /// The caller does not want this removal.
    Unwanted,
    /// The read gave the result, and there is nothing to write.
    Known(Result<(), SyncError>),
    /// The request has a patch for the message.
    Update,
    /// The request destroys the message.
    Destroy,
}

/// The number of changes for one `Email/set` when the server publishes
/// `advertised` as its `maxObjectsInSet`.
fn changes_in_set(advertised: Option<u64>) -> usize {
    advertised
        .and_then(|limit| usize::try_from(limit).ok())
        .filter(|limit| *limit > 0)
        .map_or(FALLBACK_OBJECTS_IN_SET, |limit| {
            limit.min(MAX_CHANGES_PER_SET)
        })
}

/// The value to use when the server does not publish `maxObjectsInSet`.
const FALLBACK_OBJECTS_IN_SET: usize = 50;

/// The maximum number of changes in one `Email/set` from this client. A stop
/// by the user takes effect between two requests, so a request stays short.
const MAX_CHANGES_PER_SET: usize = 100;

/// The maximum number of ids in one `Email/get` from this client, for all
/// server limits.
const MAX_OBJECTS_PER_GET: usize = 500;

/// The reads of a move or an expunge for the message: at most this many
/// `Email/get` calls before a destroy that keeps failing on `stateMismatch`
/// gives its error. The `Email` state changes with each new message in the
/// account, so a busy account can miss more than once.
const DESTROY_TRIES: u32 = 3;

/// The IMAP `\Deleted` flag. The next expunge of an IMAP client removes such
/// a message.
const DELETED: &str = "$deleted";

/// The change that gives a copy with the keywords `has` those that only
/// `original` has. The copy keeps its own ones, which a user can have set
/// after the copy.
fn later_keywords(original: &Email, has: &Keywords) -> KeywordChange {
    let named = original.keywords.iter().flatten();
    let named = named.filter(|(name, _)| !name.eq_ignore_ascii_case(DELETED));
    let named = named.map(|(name, _)| name.clone()).collect();
    let added = KeywordChange::between(&Keywords::default(), &named);
    KeywordChange::between(has, &has.patched(&added))
}

/// The mailboxes of `email` (`uid`). A false-valued `mailboxIds` entry is a
/// protocol violation (RFC 8621 4.1.1), and no write is safe to select from it.
fn filed_mailboxes(uid: &Id, email: &Email) -> Result<BTreeSet<Id>, SyncError> {
    email
        .mailbox_ids
        .iter()
        .flatten()
        .map(|(id, filed)| {
            if *filed {
                Ok(id.clone())
            } else {
                Err(SyncError::protocol(format!(
                    "Email/get returned {uid} with a false-valued mailboxIds entry for {id}"
                )))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Filing, KeywordChange, Keywords, ListingUpdate, MailSync, SharedStates, changes_in_set,
        created_folder_name, is_same_message, message_id_of,
    };
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::{Id, State};
    use std::collections::BTreeMap;

    /// An answer from before a write must not serve a folder of a mail check.
    #[test]
    fn each_write_of_mail_ends_the_use_of_older_answers() {
        let server = MockServer::builder().start();
        let account = server.account_id();
        let (inbox, archive) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let own = state.account_mut(&account).unwrap();
            (
                own.seed_mailbox("Inbox", None),
                own.seed_mailbox("Archive", None),
            )
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account.clone());
        let known = Keywords::default();
        let source = b"Subject: one\r\n\r\nbody".to_vec();
        let mut epoch = sync.writes.current();
        let mut wrote = |what: &str| {
            assert_ne!(sync.writes.current(), epoch, "{what}");
            epoch = sync.writes.current();
            assert_eq!(sync.writes.current(), epoch, "{what} still runs");
        };

        let uid = sync
            .import_message_as(&account, &inbox, source, &known, None)
            .unwrap();
        wrote("import");
        let seen = Keywords::from_iter(["$seen".to_owned()]);
        let read = KeywordChange::between(&known, &seen);
        sync.set_keywords_as(&account, &uid, &read).unwrap();
        wrote("keywords");
        let unseen = [(uid.clone(), KeywordChange::between(&seen, &known))];
        sync.set_many_keywords_as(&account, &unseen).unwrap();
        wrote("keywords of many");
        let filing = Filing::moved(inbox.clone(), archive.clone());
        sync.file_message_as(&account, &uid, &filing).unwrap();
        wrote("move");
        let back = Filing::moved(archive.clone(), inbox.clone());
        sync.file_messages_as(&account, std::slice::from_ref(&uid), &back)
            .unwrap();
        wrote("move of many");
        sync.expunge_message_as(&account, &uid, &inbox).unwrap();
        wrote("expunge");
        sync.delete_folder_as(&account, &archive).unwrap();
        wrote("folder delete");
    }

    /// Only an answer about the blob makes the client ask for another blob id.
    #[test]
    fn a_blob_is_refused_by_a_client_error_that_is_not_about_the_login() {
        use super::{SyncError, refuses_blob};
        let http = |status| {
            SyncError::Client(jmap_client::Error::Http {
                status,
                problem: None,
            })
        };
        for status in [400, 403, 404, 410] {
            assert!(refuses_blob(&http(status)), "{status}");
        }
        for status in [302, 401, 429, 500, 503] {
            assert!(!refuses_blob(&http(status)), "{status}");
        }
        assert!(!refuses_blob(&SyncError::Client(
            jmap_client::Error::Cancelled
        )));
    }

    #[test]
    fn one_request_holds_no_more_changes_than_the_server_allows() {
        assert_eq!(changes_in_set(Some(7)), 7);
        assert_eq!(changes_in_set(Some(100)), 100);
        assert_eq!(changes_in_set(Some(5000)), 100);
        assert_eq!(changes_in_set(Some(0)), 50);
        assert_eq!(changes_in_set(None), 50);
    }

    /// `SharedStates` has no public constructor: a caller only ever gets one
    /// back from a listing. These tests build one directly, the only way to
    /// give `shared_accounts_changed` a state for an account it never
    /// listed itself, so they live here and not in the integration tests of
    /// `tests/shared_folder_tree.rs`.
    #[test]
    fn a_shared_account_in_an_unrecognized_state_causes_a_rebuild() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let shared = Id::new("A2");
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None);
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            sharer.seed_mailbox("Projects", None);
        }
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);
        let (primary_state, _) = sync.folder_tree().unwrap();
        let known = SharedStates(BTreeMap::from([(shared, State::new("nonsense"))]));

        match sync.list_folders_since(&primary_state, &known).unwrap() {
            ListingUpdate::Rebuilt(_) => {}
            ListingUpdate::Unchanged(state) => panic!(
                "a shared account's state the server does not recognize must \
                 cause a rebuild, not report nothing new at {state}"
            ),
        }
    }

    /// The counterpart of `a_revoked_shared_account_drops_out_of_the_merge…`
    /// (`tests/shared_folder_tree.rs`) for the incremental refresh path: the
    /// cached session still lists a shared account after its grantor
    /// revokes the share server-side, so `Mailbox/changes` for it answers
    /// `accountNotFound`. That must still trigger a rebuild, not an error:
    /// the rebuild itself then drops the account, the same as a fresh
    /// listing would.
    #[test]
    fn an_account_not_found_response_for_a_shared_account_causes_a_rebuild_not_a_failure() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let shared = Id::new("A2");
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None);
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            sharer.seed_mailbox("Projects", None);
        }
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);
        // Caches the session, which still lists the shared account below.
        let (primary_state, _) = sync.folder_tree().unwrap();
        let known = SharedStates(BTreeMap::from([(shared.clone(), State::new("0"))]));

        {
            let state = server.state();
            state.lock().unwrap().accounts.remove(&shared);
        }

        match sync.list_folders_since(&primary_state, &known).unwrap() {
            ListingUpdate::Rebuilt(listing) => {
                assert!(listing.shared.0.is_empty(), "the revoked account is gone");
            }
            ListingUpdate::Unchanged(state) => panic!(
                "a revoked shared account must cause a rebuild, not report nothing new at {state}"
            ),
        }
    }

    /// A shared account that the session now lists in place of a different
    /// one still known from before (same count, different id) must still
    /// cause a rebuild. [`MailSync::shared_accounts_changed`] only reaches
    /// its per-account loop once this case is ruled out, so a wrong check
    /// here (`&&` instead of `||`) looks up the new account's id in the old
    /// map and panics instead.
    #[test]
    fn a_different_shared_account_than_the_known_one_causes_a_rebuild() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let shared = Id::new("A2");
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None);
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            sharer.seed_mailbox("Projects", None);
        }
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);
        let (primary_state, _) = sync.folder_tree().unwrap();
        // A different shared account id than the one the session answers
        // with now, so the counts match but the id does not.
        let known = SharedStates(BTreeMap::from([(Id::new("A9"), State::new("0"))]));

        match sync.list_folders_since(&primary_state, &known).unwrap() {
            ListingUpdate::Rebuilt(_) => {}
            ListingUpdate::Unchanged(state) => panic!(
                "a different shared account than the known one must cause a \
                 rebuild, not report nothing new at {state}"
            ),
        }
    }

    /// A shared account's `Mailbox/changes` can fail with an error that is
    /// neither `accountNotFound` nor a full-resync signal. One example is a
    /// permission change that keeps the account listed but refuses the
    /// method. [`MailSync::shared_accounts_changed`] must pass that error to
    /// the caller. It must not treat it as a silent rebuild signal.
    #[test]
    fn an_unrecognized_error_for_a_shared_account_propagates_as_an_error() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let shared = Id::new("A2");
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None);
            let sharer = state.add_account(shared.clone(), "Bob");
            sharer.is_personal = false;
            sharer.seed_mailbox("Projects", None);
        }
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);
        let listing = sync.list_folders().unwrap();
        {
            let state = server.state();
            state.lock().unwrap().refuse_mailbox_changes_for =
                Some((shared, "forbidden".to_owned()));
        }

        match sync.list_folders_since(&listing.state, &listing.shared) {
            Err(_) => {}
            Ok(ListingUpdate::Unchanged(state)) => panic!(
                "a shared account's unrecognized error must not report nothing \
                 new at {state}"
            ),
            Ok(ListingUpdate::Rebuilt(_)) => {
                panic!("a shared account's unrecognized error must not trigger a silent rebuild")
            }
        }
    }

    /// `find_import_as` finds the message an earlier `Email/import` of the
    /// same source made. A different size, or a different `Message-ID`, is not a
    /// match. With no `Message-ID` and no `receivedAt`, it finds nothing.
    #[test]
    fn find_import_as_matches_only_the_same_size_and_message_id() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let mailbox = {
            let state = server.state();
            state
                .lock()
                .unwrap()
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);

        let source = b"Message-ID: <a@example.test>\r\n\r\nHi\r\n".to_vec();
        let imported = sync
            .import_message(&mailbox, source.clone(), &Keywords::default(), None)
            .unwrap();

        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox, &source, None)
                .unwrap(),
            Some(imported),
            "a message of the same size and Message-ID is the earlier import"
        );

        let longer = b"Message-ID: <a@example.test>\r\n\r\nHi!\r\n".to_vec();
        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox, &longer, None)
                .unwrap(),
            None,
            "a different size is not a match even with the same Message-ID"
        );

        let other_id = b"Message-ID: <b@example.test>\r\n\r\nHi\r\n".to_vec();
        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox, &other_id, None)
                .unwrap(),
            None,
            "a different Message-ID is not a match even with the same size"
        );

        let no_message_id = b"Subject: none\r\n\r\nHi\r\n".to_vec();
        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox, &no_message_id, None)
                .unwrap(),
            None,
            "no Message-ID and no receivedAt never finds a match"
        );
    }

    /// `find_import_as` only matches within `mailbox`: a copy of the same
    /// size and `Message-ID` in a different mailbox is not an earlier import
    /// of this one.
    #[test]
    fn find_import_as_is_scoped_to_the_given_mailbox() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let (mailbox_a, mailbox_b) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            (
                account.seed_mailbox("Inbox", None),
                account.seed_mailbox("Archive", None),
            )
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);

        let source = b"Message-ID: <a@example.test>\r\n\r\nHi\r\n".to_vec();
        let imported = sync
            .import_message(&mailbox_a, source.clone(), &Keywords::default(), None)
            .unwrap();

        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox_b, &source, None)
                .unwrap(),
            None,
            "a copy in a different mailbox is not an earlier import of this one"
        );
        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox_a, &source, None)
                .unwrap(),
            Some(imported),
            "the copy in the right mailbox is still the earlier import"
        );
    }

    /// `find_import_as`'s `receivedAt` match is the one second the import
    /// set, not a half-open range missing that second.
    #[test]
    fn find_import_as_matches_received_at_within_its_own_second() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let mailbox = {
            let state = server.state();
            state
                .lock()
                .unwrap()
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", None)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);

        let source = b"Subject: none\r\n\r\nHi\r\n".to_vec();
        let seconds = 1_768_000_000;
        let imported = sync
            .import_message(
                &mailbox,
                source.clone(),
                &Keywords::default(),
                Some(seconds),
            )
            .unwrap();

        assert_eq!(
            sync.find_import_as(&sync.account_id, &mailbox, &source, Some(seconds))
                .unwrap(),
            Some(imported),
            "a message received at exactly the given second is the earlier import"
        );
    }

    /// Two messages with no `Message-ID` can have the same size and the same
    /// second. The caller drops its bytes after a match, so they must be equal.
    #[test]
    fn find_import_as_does_not_match_a_different_text() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let mailbox = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_mailbox("Inbox", None)
        };
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let sync = MailSync::new(client, account_id);

        let first = b"Subject: disk 1\r\n\r\nHi\r\n".to_vec();
        let second = b"Subject: disk 2\r\n\r\nHi\r\n".to_vec();
        let received = Some(1_768_000_000);
        let keywords = Keywords::default();
        let import = |source: &Vec<u8>| {
            sync.import_message(&mailbox, source.clone(), &keywords, received)
                .unwrap()
        };
        let find = |source: &Vec<u8>| {
            sync.find_import_as(&sync.account_id, &mailbox, source, received)
                .unwrap()
        };
        import(&first);
        assert_eq!(find(&second), None, "the server has only the first text");
        let id = import(&second);
        assert_eq!(find(&second), Some(id), "the first text does not hide it");
    }

    /// Gives HTTP `status` for each blob download.
    struct NoDownloads {
        inner: jmap_client::transport::UreqTransport,
        status: u16,
    }

    impl jmap_client::transport::Transport for NoDownloads {
        fn execute(
            &self,
            request: jmap_client::transport::HttpRequest<'_>,
        ) -> Result<jmap_client::transport::HttpResponse, jmap_client::transport::TransportError>
        {
            let is_download = request.url.contains("/download/");
            let mut response = self.inner.execute(request)?;
            if is_download {
                response.status = self.status;
            }
            Ok(response)
        }
    }

    /// A busy server says nothing about the bytes. The message must wait, because a
    /// second import makes a second copy.
    #[test]
    fn find_import_as_waits_for_a_busy_server() {
        for (status, waits) in [(503, true), (429, true), (404, false)] {
            let server = MockServer::builder().start();
            let account_id = server.account_id();
            let mailbox = {
                let state = server.state();
                let mut state = state.lock().unwrap();
                let account = state.account_mut(&account_id).unwrap();
                account.seed_mailbox("Inbox", None)
            };
            let inner = jmap_client::transport::UreqTransport::default();
            let client = Client::builder()
                .transport(NoDownloads { inner, status })
                .connect(server.origin(), Credentials::none())
                .unwrap();
            let sync = MailSync::new(client, account_id);
            let source = b"Subject: disk 1\r\n\r\nHi\r\n".to_vec();
            let received = Some(1_768_000_000);
            sync.import_message(&mailbox, source.clone(), &Keywords::default(), received)
                .unwrap();

            let found = sync.find_import_as(&sync.account_id, &mailbox, &source, received);

            assert_eq!(found.is_err(), waits, "{status}: {found:?}");
        }
    }

    #[test]
    fn the_same_message_can_have_another_header_order_and_folding() {
        let message = b"To: a,\r\n b\r\nX: 1\r\n\r\nbody 1\r\n";
        for same in [
            &b"X: 1\r\nTo: a, b\r\n\r\nbody 1\r\n"[..],
            b"To:\r\n\ta, b\r\nX: 1\r\n\r\nbody 1\r\n",
        ] {
            assert!(is_same_message(message, same));
        }
        for different in [
            &b"To: a,\r\n c\r\nX: 1\r\n\r\nbody 1\r\n"[..],
            b"To: a,\r\n b\r\nX: 1\r\n\r\nbody 2\r\n",
            b"To: a,\r\n b\r\nX: 1\r\n\r\nbody  1\r\n",
            b"To: a,\r\n b\r\n\r\nX: 1\r\nbody 1\r\n",
            b"To: a,\r\n b\r\nX: 1\r\nX: 1\r\n\r\nbody 1\r\n",
        ] {
            assert!(!is_same_message(message, different));
        }
    }

    #[test]
    fn the_message_id_comes_from_the_header_block_only() {
        let source =
            b"Subject: Hi\r\nmessage-id:\r\n  <a.b@example.test>\r\n\r\nMessage-ID: <body@x>\r\n";
        assert_eq!(message_id_of(source).as_deref(), Some("a.b@example.test"));
        assert_eq!(message_id_of(b"Subject: Hi\n\nMessage-ID: <x@y>\n"), None);
        assert_eq!(message_id_of(b"Message-ID: <>\r\n\r\n"), None);
        assert_eq!(message_id_of(b"Message-IDs: <x@y>\r\n\r\n"), None);
    }

    /// The mock server always returns the requested name unchanged. Thus a live
    /// test cannot show the blank or normalised cases, so this test calls the
    /// function directly.
    #[test]
    fn a_blank_server_name_falls_back_to_the_requested_one() {
        assert_eq!(created_folder_name("", "Projects"), "Projects");
        assert_eq!(created_folder_name("   ", "Projects"), "Projects");
    }

    #[test]
    fn a_non_blank_server_name_overrides_the_requested_one() {
        assert_eq!(created_folder_name("Projets", "Projects"), "Projets");
    }
}
