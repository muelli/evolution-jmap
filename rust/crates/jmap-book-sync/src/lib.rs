// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

//! Address book synchronisation, in the shape that `EBookMetaBackend` requires.
//!
//! One EDS address book source is one JMAP address book. This crate lists the
//! cards, renders a card as a vCard, reads the changes since a state string,
//! and turns an Evolution edit into a `ContactCard/set`.
//! Each entry point matches one vfunc: [`BookSync::list_existing`] matches
//! `list_existing_sync`, [`BookSync::save_contact`] matches `save_contact_sync`,
//! and so on.
//!
//! The crate has no GObject or Evolution header dependency, so tests can run
//! it against `jmap-mockd` on any machine. The subclass keeps only lifecycle
//! and marshalling.

pub mod error;
pub mod patch;
mod person;

pub use person::{is_other_contact, is_other_than_member};

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use jmap_client::{ChangeSet, Client, expect_created, expect_destroyed, expect_updated};
use jmap_object_sync::{ObjectKind, SyncTag, revision_of};
use jmap_proto::contacts::{ContactCard, ContactCardQueryFilter, Media, Name, name_component_kind};
use jmap_proto::methods::SetRequest;
use jmap_proto::session::{CAPABILITY_CONTACTS, CAPABILITY_CORE};
use jmap_proto::{Id, State};
use jmap_vcard::contact::{old_vendor_name, with_current_vendor_names};
use jmap_vcard::{
    VENDOR_BARE_MEMBERS, VENDOR_MEMBER_DETAILS, card_to_vcard, states_group_kind, states_member,
    vcard_to_card,
};
use serde_json::{Map, Value};

pub use error::SyncError;
pub use jmap_object_sync::{OnConflict, edit_base, retry_in_sync_tag};

/// One contact for the meta backend: an identifier, a change token and the vCard.
///
/// This is the payload of an `EBookMetaBackendInfo`. `uid` is the JMAP id, not
/// the JSContact `uid`. `jmap_vcard::card_to_vcard` gives the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContactInfo {
    pub uid: String,
    pub revision: String,
    pub vcard: String,
}

/// The copy of a card that a local edit started from.
///
/// EDS keeps the `extra` string of a cached card through an offline edit.
/// Store [`ContactInfo::vcard`] there, and give it back here on the save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base<'a> {
    /// The vCard of the card as the user saw it before the edit.
    pub vcard: &'a str,
    /// What to do with a property that the server and the user both changed.
    pub on_conflict: OnConflict,
}

/// What changed in the address book since a given state.
pub type Changes = jmap_object_sync::Changes<ContactInfo>;

/// `ContactCard` for the shared synchronisation steps.
enum Cards {}

impl ObjectKind for Cards {
    type Object = ContactCard;
    const TYPE: &'static str = "ContactCard";
    const NOUN: &'static str = "card";
    const A_NOUN: &'static str = "a card";
    const MEMBERSHIP: &'static str = "addressBookIds";

    fn id(card: &ContactCard) -> Option<&Id> {
        card.id.as_ref()
    }

    fn membership(card: &ContactCard) -> Option<&BTreeMap<Id, bool>> {
        card.address_book_ids.as_ref()
    }

    fn diff(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
        patch::diff(current, edited)
    }

    fn diff_properties(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
        patch::diff_by_entry(current, edited)
    }

    fn complete(patch: &mut Map<String, Value>, current: &ContactCard, edited: &ContactCard) {
        patch::complete_entries(patch, current, edited);
    }

    fn unit(path: &str, _value: &Value, _card: &ContactCard) -> String {
        patch::conflict_unit(path)
    }
}

/// Synchronises one JMAP address book.
pub struct BookSync {
    client: Client,
    account_id: Id,
    address_book_id: Id,
}

impl BookSync {
    pub fn new(client: Client, account_id: Id, address_book_id: Id) -> Self {
        Self {
            client,
            account_id,
            address_book_id,
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn account_id(&self) -> &Id {
        &self.account_id
    }

    pub fn address_book_id(&self) -> &Id {
        &self.address_book_id
    }

    /// Every card in this address book, with the state of that listing
    /// (`list_existing_sync`).
    ///
    /// The state is from before the query. A later state could hide a card that is
    /// created after the query, because no `get_changes` would report it. An
    /// earlier state only repeats a harmless lookup on the next delta.
    pub fn list_existing(&self) -> Result<(State, Vec<ContactInfo>), SyncError> {
        self.list_existing_with_earlier(&|_| None)
    }

    /// [`BookSync::list_existing`], with `earlier`, the vCard that EDS shows now for an id.
    ///
    /// A card that does not parse is not in the list, unless `earlier` has a
    /// vCard for it: then the list has that vCard, so EDS keeps it. The
    /// returned tag names the card, so that the next delta asks for it again.
    /// It also names each card with a photo that did not download.
    pub fn list_existing_with_earlier(
        &self,
        earlier: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(State, Vec<ContactInfo>), SyncError> {
        let listing = self.client.contact_list(
            &self.account_id,
            ContactCardQueryFilter::in_address_book(self.address_book_id.clone()),
        )?;
        let (state, ids, response) = (listing.state, listing.ids, listing.objects);
        let mut retry = jmap_object_sync::unparsed::<Cards>(&ids, &response);
        let mut contacts = kept_copies(&retry, earlier);
        for card in &response.list {
            let (info, missing) =
                ContactInfo::render_for_refresh(&self.client, &self.account_id, card)?;
            contacts.push(info);
            retry.extend(missing);
        }
        Ok((SyncTag { state, retry }.to_state(), contacts))
    }

    /// One card by identifier (`load_contact_sync`).
    ///
    /// This does not check membership of this address book. EDS asks by the
    /// identifier it has, and [`BookSync::get_changes`] reports a moved card as removed.
    pub fn load_contact(&self, uid: &str) -> Result<ContactInfo, SyncError> {
        tracing::trace!(uid, "load_contact_sync");
        let card = self.fetch(uid)?;
        ContactInfo::render(&self.client, &self.account_id, &card)
    }

    /// Store a vCard (`save_contact_sync`).
    ///
    /// With no `existing_uid`, this is a create. The vCard's `UID` is not a
    /// server id, so this drops it as the id and the server assigns the id.
    /// The `UID` becomes the `uid` unless EDS made it locally (see `is_eds_local_uid`).
    /// Otherwise this is an edit: a PatchObject that names only the properties
    /// the vCard mapping covers (see [`patch`]).
    /// A server that refuses a vendor property gets the set again without it.
    pub fn save_contact(
        &self,
        vcard: &str,
        existing_uid: Option<&str>,
    ) -> Result<ContactInfo, SyncError> {
        self.save_contact_since(None, vcard, existing_uid)
    }

    /// [`BookSync::save_contact`] for an edit of `base`, the vCard that the user edited.
    ///
    /// The edit patches only the properties that differ from `base`. Each other
    /// property keeps the value on the server, also when a different client changed it.
    /// A property that both changed follows [`Base::on_conflict`].
    pub fn save_contact_since(
        &self,
        base: Option<Base<'_>>,
        vcard: &str,
        existing_uid: Option<&str>,
    ) -> Result<ContactInfo, SyncError> {
        let attempt = CreateAttempt::first();
        self.save_contact_naming(base, vcard, existing_uid, &attempt, &BTreeSet::new())
    }

    /// [`BookSync::save_contact_since`] or [`BookSync::create_contact`] for a contact list.
    ///
    /// `known_members` has the ids of members that are known to be the right contacts. Such
    /// a contact stays in the list, also when its name and its address changed.
    pub fn save_contact_naming(
        &self,
        base: Option<Base<'_>>,
        vcard: &str,
        existing_uid: Option<&str>,
        attempt: &CreateAttempt,
        known_members: &BTreeSet<String>,
    ) -> Result<ContactInfo, SyncError> {
        let Some(uid) = existing_uid else {
            return self.create(vcard, attempt, known_members);
        };
        tracing::trace!(existing_uid, vcard, "vCard text from EDS");
        let card = vcard_to_card(vcard)?;
        tracing::trace!(card = ?card, "vCard text parsed as a ContactCard");
        self.write_update(uid, base, &card, known_members, WRITE_TRIES)
    }

    /// The version of the card `uid` that the server had after an update with no answer.
    ///
    /// `sent` has the vCards of such updates of `base`, the most recent first. The user edited
    /// the contact after them, so this version is the base of the next save. `None` means that
    /// the server shows none of them.
    pub fn version_after(&self, uid: &str, base: &str, sent: &[String]) -> Option<String> {
        if sent.is_empty() {
            return None;
        }
        // The save reads the card again, and reports an error.
        let (current, _) = self.fetch_with_state(uid).ok()?;
        let (current, _) = resolve_inline_photos(&self.client, &self.account_id, &current).ok()?;
        let parse = |vcard: &str| {
            let mut card = vcard_to_card(vcard).ok()?;
            take_member_card_uids(&mut card);
            Some(card)
        };
        let mut base = parse(base)?;
        let mut sent: Vec<_> = sent.iter().filter_map(|vcard| parse(vcard)).collect();
        // A vCard names each member by its id, and the server by its `uid`.
        let keys = sent.iter().chain([&base]).flat_map(member_keys).collect();
        let uids = MemberUids::look_up(&self.client, &self.account_id, &keys).ok()?;
        uids.rekey(&mut base);
        patch::rekey_to_base(&current, &mut base);
        sent.iter_mut().find_map(|sent| {
            uids.rekey(sent);
            // The server can have an added entry under a different key.
            patch::rekey_to_base(&current, sent);
            let card = jmap_object_sync::after_update::<Cards>(&base, &current, sent)?;
            let info = ContactInfo::render(&self.client, &self.account_id, &card).ok()?;
            Some(info.vcard)
        })
    }

    /// Creates a card from `vcard`, one time also when the answer of the server gets lost.
    ///
    /// If `attempt` is not the first one, the server can have the card already.
    /// Then this updates that card and creates no second one.
    pub fn create_contact(
        &self,
        vcard: &str,
        attempt: &CreateAttempt,
    ) -> Result<ContactInfo, SyncError> {
        self.create(vcard, attempt, &BTreeSet::new())
    }

    fn create(
        &self,
        vcard: &str,
        attempt: &CreateAttempt,
        known_members: &BTreeSet<String>,
    ) -> Result<ContactInfo, SyncError> {
        tracing::trace!(vcard, "vCard text from EDS");
        let mut card = vcard_to_card(vcard)?;
        tracing::trace!(card = ?card, "vCard text parsed as a ContactCard");
        let uid = match card.uid.take() {
            Some(uid) if !is_eds_local_uid(&uid) => uid,
            _ => attempt.uid.clone(),
        };
        let earlier = match attempt.again {
            true => self.cards_with_uid(&uid)?,
            false => Vec::new(),
        };
        for id in earlier {
            if attempt.deleted.contains(&id) || attempt.edited.contains(&id) {
                continue;
            }
            // An imported contact can have the `uid` of an older card. Do not change such a card.
            // The earlier try sent all of this contact. A write could undo a later change.
            if uid == attempt.uid && attempt.same {
                return self.load_contact(&id);
            }
            if uid == attempt.uid
                && let [older @ .., last] = attempt.sent.as_slice()
            {
                // The server has one of these, and a user can have changed the card since then.
                // So this writes only the properties that differ from one of them.
                let write = |sent: &String| {
                    let base = Base {
                        vcard: sent,
                        on_conflict: OnConflict::KeepLocal,
                    };
                    self.write_update(&id, Some(base), &card, known_members, WRITE_TRIES)
                };
                for sent in older {
                    write(sent)?;
                }
                return write(last);
            }
            if uid == attempt.uid
                || self
                    .patch_for(&id, None, &card, known_members)?
                    .0
                    .is_empty()
                || (!attempt.shown.contains(&id)
                    && self.is_one_of(&id, &attempt.sent, known_members)?)
            {
                return self.write_update(&id, None, &card, known_members, WRITE_TRIES);
            }
        }
        card.uid = Some(uid);
        let members = member_keys(&card);
        let card_uids = take_member_card_uids(&mut card);
        let mut uids = MemberUids::look_up(&self.client, &self.account_id, &members)?;
        let details = member_details(&card);
        let new = &members - known_members;
        uids.settle_new(&self.client, &self.account_id, &new, &details, &card_uids)?;
        refuse_any_of(&uids.unparsed, &members)?;
        uids.rekey(&mut card);
        let mut unresolved = uids.unresolved(&members);
        // The contact of such a member can still come from the same file.
        unresolved.retain(|key| {
            !card_uids.contains_key(key)
                || details.get(key).is_some_and(|d| d.get("email").is_some())
        });
        keep_as_bare_members(None, &mut card, &details, &unresolved, true)?;
        card.id = None;
        card.address_book_ids = Some(BTreeMap::from([(self.address_book_id.clone(), true)]));
        let account_id = self.account_id().to_string();
        let address_book_id = self.address_book_id().to_string();
        tracing::debug!(account_id, address_book_id, "creating contact card");
        let (stored, read) = loop {
            let request = SetRequest::new(self.account_id.clone()).create("new", card.clone());
            let outcome = self
                .client
                .contact_set_and_get(&request)
                .and_then(|(response, read)| Ok((expect_created(&response, "new")?, read)));
            match outcome {
                Ok(done) => break done,
                Err(error) if drop_refused_vendor_extras(&mut card, &error) => {
                    tracing::info!(
                        account_id,
                        address_book_id,
                        %error,
                        "creating contact card again without the refused vendor property"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        account_id,
                        address_book_id,
                        %error,
                        "contact card create failed"
                    );
                    return Err(refused(&card, error));
                }
            }
        };
        // RFC 8620 §5.3 requires only the properties the server set, so
        // `stored` can hold only `id` (see `tests/terse_create.rs`).
        // The read gives EDS the card as the server stored it. If that read
        // fails, the card is already on the server, so return the sent card
        // with its server id rather than reporting a failure.
        let id = stored
            .id
            .as_ref()
            .ok_or_else(|| SyncError::protocol("ContactCard/set created a card without an id"))?
            .to_string();
        match self.rendered(&id, read) {
            Ok(info) => Ok(info),
            Err(error) => {
                tracing::warn!(
                    account_id,
                    address_book_id,
                    id,
                    %error,
                    "reading back created contact card failed; rendering sent card"
                );
                Ok(render_created_card(card, stored, &uids))
            }
        }
    }

    /// Renders `read`, the card that the request of a save read. Without one, loads the card.
    fn rendered(&self, uid: &str, read: Option<ContactCard>) -> Result<ContactInfo, SyncError> {
        match read {
            Some(card) => ContactInfo::render(&self.client, &self.account_id, &card),
            None => self.load_contact(uid),
        }
    }

    /// Whether the card with the server id `id` is in this address book.
    pub fn has_card(&self, id: &str) -> Result<bool, SyncError> {
        let card = self.fetch_books(&Id::from(id))?;
        let books = card.and_then(|(card, _)| card.address_book_ids);
        Ok(books.is_some_and(|books| books.get(&self.address_book_id) == Some(&true)))
    }

    /// The id of the card in this address book with the JSContact `uid`.
    pub fn holding(&self, uid: &str) -> Result<Option<String>, SyncError> {
        let cards = self.cards_among(uid, self.ids_with_uid(uid)?)?;
        Ok(cards.into_iter().next())
    }

    /// The id of the card in this address book that has the JSContact `uid` and the
    /// content of one of the vCards `sent`, and that `is_shown` does not take.
    pub fn holding_one_of(
        &self,
        uid: &str,
        sent: &[String],
        is_shown: impl Fn(&str) -> bool,
    ) -> Result<Option<String>, SyncError> {
        for id in self.cards_among(uid, self.ids_with_uid(uid)?)? {
            if !is_shown(&id) && self.is_one_of(&id, sent, &BTreeSet::new())? {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }

    /// Whether the card `id` has the content of one of the vCards `sent`.
    ///
    /// A server can refuse a vendor property, so one that the card does not have does not count.
    fn is_one_of(
        &self,
        id: &str,
        sent: &[String],
        known_members: &BTreeSet<String>,
    ) -> Result<bool, SyncError> {
        for vcard in sent {
            let mut card = vcard_to_card(vcard)?;
            card.uid = None;
            let (patch, _, current) = self.patch_for(id, None, &card, known_members)?;
            let is_refused = |path: &String| {
                let name = path.split('/').next().unwrap_or(path);
                name.contains(':') && !current.extra.contains_key(name)
            };
            if patch.keys().all(is_refused) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The ids of the cards in this address book with the JSContact `uid`. Gives none
    /// if the server cannot search by `uid`.
    fn cards_with_uid(&self, uid: &str) -> Result<Vec<String>, SyncError> {
        match self.ids_with_uid(uid) {
            Err(error) if is_lasting_refusal(&error) => Ok(Vec::new()),
            ids => self.cards_among(uid, ids?),
        }
    }

    fn ids_with_uid(&self, uid: &str) -> Result<Vec<Id>, jmap_client::Error> {
        let filter = ContactCardQueryFilter::default().uid(uid);
        self.client.contact_query_every_id(&self.account_id, filter)
    }

    /// The cards of `ids` that are in this address book and have the JSContact `uid`.
    fn cards_among(&self, uid: &str, ids: Vec<Id>) -> Result<Vec<String>, SyncError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let response = self.client.contact_get(&self.account_id, &ids)?;
        // With no card for an id, a create could make a second card.
        if let Some(id) = jmap_object_sync::unparsed::<Cards>(&ids, &response).first() {
            return Err(SyncError::protocol(format!(
                "ContactCard/get gave no usable card for {id}"
            )));
        }
        let found = response.list.into_iter().filter(|card| {
            let books = card.address_book_ids.as_ref();
            // A server can ignore the filter.
            card.uid.as_deref() == Some(uid)
                && books.is_some_and(|books| books.get(&self.address_book_id) == Some(&true))
        });
        Ok(found
            .filter_map(|card| card.id)
            .map(|id| id.to_string())
            .collect())
    }

    /// The patch for an edit of `uid`, against the given `base`/`on_conflict`
    /// and the current server copy, plus the state that copy came from
    /// (`ContactCard/set`'s guard, RFC 8620 Section 5.3).
    fn patch_for(
        &self,
        uid: &str,
        base: Option<Base<'_>>,
        card: &ContactCard,
        known_members: &BTreeSet<String>,
    ) -> Result<(Map<String, Value>, State, ContactCard), SyncError> {
        let (current, state) = self.fetch_with_state(uid)?;
        // Diff against the resolved form (its `blobId` photos inlined into a
        // `uri`, as EDS was shown them), not the raw server copy: the edited
        // card's photo never carries a `blobId` (a vCard has no such
        // property), so diffing against the raw copy would read every
        // untouched `blobId` photo as edited.
        let (resolved, missing) = resolve_inline_photos(&self.client, &self.account_id, &current)?;
        let mut card = card.clone();
        let mut base_card = base.map(|base| {
            vcard_to_card(base.vcard).map(|mut shown| {
                take_member_card_uids(&mut shown);
                shown
            })
        });
        // A photo that does not download now is not in `resolved`. The removal of
        // that photo would then have no effect, so the save must fail.
        if let (Some(error), Some(Ok(shown))) = (missing, &base_card)
            && photos(shown)
                .any(|photo| !photos(&card).any(|kept| jmap_vcard::same_photo(photo, kept)))
        {
            return Err(error.into());
        }
        let parsed_base = base_card.as_mut().and_then(|parsed| parsed.as_mut().ok());
        merge_members(
            &self.client,
            &self.account_id,
            &current,
            parsed_base,
            &mut card,
            known_members,
        )?;
        if let Some(Ok(base_card)) = &mut base_card {
            // Give the base the server keys first, so that an edit uses the keys of another client.
            patch::rekey_to_base(&resolved, base_card);
            patch::rekey_to_base(base_card, &mut card);
            patch::rekey_added(base_card, &resolved, &mut card);
        }
        let mut patch = match (base, base_card) {
            (Some(base), Some(base_card)) => jmap_object_sync::patch_since::<Cards>(
                base_card,
                base.on_conflict,
                &resolved,
                &card,
                &BTreeSet::new(),
                uid,
            )
            .map_err(|_| SyncError::OutOfSync(uid.to_owned()))?,
            _ => patch::diff(&resolved, &card),
        };
        patch::remove_old_vendor_names(&mut patch, &current);
        Ok((patch, state, current))
    }

    /// Computes and sends the update for `uid`, guarded by `ifInState`.
    ///
    /// A card both the user and another client changed inside the same round
    /// trip is a real conflict that the state read at [`Self::fetch`] alone
    /// cannot see (A2-2 of the race/TOCTOU audit): the patch and the
    /// conflict check it runs are only as fresh as that one read. `ifInState`
    /// turns a change that landed in that window into a `stateMismatch`
    /// instead of a silent overwrite. On a mismatch this refetches and
    /// recomputes the patch, up to `tries` times in all: a conflict that was
    /// invisible at the first read is real against the fresh copy, and
    /// `on_conflict` decides it as it would have from the start.
    fn write_update(
        &self,
        uid: &str,
        base: Option<Base<'_>>,
        card: &ContactCard,
        known_members: &BTreeSet<String>,
        tries: u32,
    ) -> Result<ContactInfo, SyncError> {
        let (mut patch, state, current) = self.patch_for(uid, base, card, known_members)?;
        if patch.is_empty() {
            return ContactInfo::render(&self.client, &self.account_id, &current);
        }
        upload_inline_photos(&self.client, &self.account_id, &mut patch);
        let account_id = self.account_id().to_string();
        let address_book_id = self.address_book_id().to_string();
        tracing::debug!(account_id, address_book_id, uid, "updating contact card");
        let outcome = loop {
            let request = SetRequest::<ContactCard>::new(self.account_id.clone())
                .update(Id::from(uid), Value::Object(patch.clone()))
                .if_in_state(state.clone());
            let outcome = self
                .client
                .contact_set_and_get(&request)
                .and_then(|(response, read)| {
                    expect_updated(&response, &Id::from(uid)).map(|()| read)
                });
            match outcome {
                Err(error) if drop_refused_vendor_properties(&mut patch, &error) => {
                    tracing::info!(
                        account_id,
                        address_book_id,
                        uid,
                        %error,
                        "updating contact card again without the refused vendor property"
                    );
                    if patch.is_empty() {
                        break Ok(None);
                    }
                }
                outcome => break outcome,
            }
        };
        match outcome {
            Ok(read) => self.rendered(uid, read),
            Err(error) if tries > 1 && error.is_state_mismatch() => {
                self.write_update(uid, base, card, known_members, tries - 1)
            }
            Err(error) => {
                tracing::warn!(
                    account_id,
                    address_book_id,
                    uid,
                    %error,
                    "contact card update failed"
                );
                Err(refused(card, error))
            }
        }
    }

    /// Removes a card from this address book (`remove_contact_sync`).
    ///
    /// A card that is also in a different address book (RFC 9610 section 2), or
    /// that another client moved there, stays in that book. The destroy carries
    /// `ifInState` of the read (RFC 8620 section 5.3), so a book that another
    /// client adds after the read is not lost: the removal reads again.
    pub fn remove_contact(&self, uid: &str) -> Result<(), SyncError> {
        let account_id = self.account_id().to_string();
        let address_book_id = self.address_book_id().to_string();
        tracing::debug!(account_id, address_book_id, uid, "removing contact card");
        let id = Id::from(uid);
        let mut tries = 0;
        loop {
            tries += 1;
            // A failed read stops the removal: a different book can also hold the card.
            let (books, state) = match self.fetch_books(&id)? {
                Some((card, state)) => (card.address_book_ids.unwrap_or_default(), Some(state)),
                None => (BTreeMap::new(), None),
            };
            let in_book = |book: &Id| books.get(book) == Some(&true);
            if books
                .keys()
                .any(|book| *book != self.address_book_id && in_book(book))
            {
                let book = jmap_proto::text::escape_pointer_segment(self.address_book_id.as_str());
                let patch = serde_json::json!({ format!("addressBookIds/{book}"): null });
                return self
                    .client
                    .contact_update(&self.account_id, &id, patch)
                    .map_err(|error| {
                        tracing::warn!(
                            account_id,
                            address_book_id,
                            uid,
                            %error,
                            "taking the contact card out of the address book failed"
                        );
                        error.into()
                    });
            }
            let mut request =
                SetRequest::<ContactCard>::new(self.account_id.clone()).destroy(id.clone());
            if let Some(state) = state {
                request = request.if_in_state(state);
            }
            match self
                .client
                .contact_set(&request)
                .and_then(|response| expect_destroyed(&response, &id))
            {
                Ok(()) => return Ok(()),
                // RFC 8620 §5.3: the card is gone already, as the user wanted.
                Err(jmap_client::Error::Set(refusal))
                    if refusal.error_type == jmap_proto::error::set::NOT_FOUND =>
                {
                    tracing::debug!(
                        account_id,
                        address_book_id,
                        uid,
                        "contact card was gone already"
                    );
                    return Ok(());
                }
                Err(error) if error.is_state_mismatch() && tries < WRITE_TRIES => {
                    tracing::debug!(
                        account_id,
                        address_book_id,
                        uid,
                        "a card changed after the read, reading the contact card again"
                    );
                }
                Err(error) => {
                    tracing::warn!(
                        account_id,
                        address_book_id,
                        uid,
                        %error,
                        "contact card destroy failed"
                    );
                    return Err(error.into());
                }
            }
        }
    }

    /// What changed since `since` (`get_changes_sync`).
    ///
    /// If the state is too old for the server, this fails with a
    /// [`SyncError::is_cannot_calculate_changes`] error. The caller then lists the full book.
    ///
    /// Refreshes the session first if a prior call already marked it stale
    /// (RFC 8620 §2.0, ROADMAP item 166 row C1-26).
    pub fn get_changes(&self, since: &State) -> Result<Changes, SyncError> {
        if self.client.is_session_stale() {
            self.client.refresh_session()?;
        }
        let tag = SyncTag::parse(since);
        self.classify(
            self.client
                .all_changes(&self.account_id, "ContactCard", &tag.state)?,
            &tag,
        )
    }

    /// Turn a raw `/changes` delta into the two lists that the meta backend uses
    /// (see [`jmap_object_sync::classify`]).
    fn classify(&self, delta: ChangeSet, tag: &SyncTag) -> Result<Changes, SyncError> {
        jmap_object_sync::classify::<Cards, _, _>(
            delta,
            &tag.retry,
            &self.address_book_id,
            |ids| self.client.contact_get(&self.account_id, ids),
            |card| ContactInfo::render_for_refresh(&self.client, &self.account_id, card),
        )
        .map(jmap_object_sync::retry_missing_files)
    }

    /// The card with only its address books, and the `state` of the answer. `None` when the
    /// server does not have it. A card with a different property that does not parse is usable.
    fn fetch_books(&self, id: &Id) -> Result<Option<(ContactCard, State)>, SyncError> {
        let response = self.client.get_chunked_each(
            &[CAPABILITY_CORE, CAPABILITY_CONTACTS],
            "ContactCard/get",
            &self.account_id,
            std::slice::from_ref(id),
            Some(&["id", "addressBookIds"]),
            |card: &ContactCard| card.id.as_ref(),
        )?;
        let state = response.state.clone();
        let card = jmap_object_sync::object_to_remove::<Cards>(id, response)?;
        Ok(card.map(|card| (card, state)))
    }

    fn fetch(&self, uid: &str) -> Result<ContactCard, SyncError> {
        self.fetch_with_state(uid).map(|(card, _state)| card)
    }

    /// As [`Self::fetch`], with the `state` the `ContactCard/get` answered.
    fn fetch_with_state(&self, uid: &str) -> Result<(ContactCard, State), SyncError> {
        let id = Id::from(uid);
        let response = self
            .client
            .contact_get(&self.account_id, std::slice::from_ref(&id))?;
        let state = response.state.clone();
        let card = jmap_object_sync::only_object::<Cards>(&id, response)?
            .ok_or_else(|| SyncError::NotFound(uid.to_owned()))?;
        Ok((card, state))
    }
}

/// Renders a newly created card from what was sent and what `ContactCard/set`
/// echoed, without any further server requests.
///
/// Used when `ContactCard/set` already created the card and returned its `id`,
/// so the save does not report a failure when only the follow-up read fails.
fn render_created_card(
    mut sent: ContactCard,
    stored: ContactCard,
    uids: &MemberUids,
) -> ContactInfo {
    let id = stored
        .id
        .clone()
        .expect("caller verified ContactCard/set returned an id");
    sent.id = Some(id.clone());
    if stored.uid.is_some() {
        sent.uid = stored.uid;
    }
    if stored.prod_id.is_some() {
        sent.prod_id = stored.prod_id;
    }
    if stored.created.is_some() {
        sent.created = stored.created;
    }
    if stored.updated.is_some() {
        sent.updated = stored.updated;
    }
    if stored.version.is_some() {
        sent.version = stored.version;
    }
    let mut card = with_current_vendor_names(&sent).into_owned();
    if states_group_kind(card.kind.as_deref()) {
        let uid_to_id: BTreeMap<String, String> = uids
            .by_key
            .iter()
            .map(|(server_id, uid)| (uid.clone(), server_id.clone()))
            .collect();
        if let Some(members) = card.members.take() {
            let resolved: BTreeMap<String, bool> = members
                .into_iter()
                .filter_map(|(uid, active)| Some((uid_to_id.get(&uid)?.clone(), active)))
                .collect();
            card.members = (!resolved.is_empty()).then_some(resolved);
        }
        rekey_member_details(&mut card, &uid_to_id);
        show_member_card_uids(&mut card, &uid_to_id);
    }
    let card = default_file_as(&card);
    // EDS keeps C strings, so a NUL becomes U+FFFD there. The revision must hash that same text.
    let vcard = card_to_vcard(&card).replace('\0', "\u{fffd}");
    ContactInfo {
        revision: revision_of(&vcard),
        uid: id.to_string(),
        vcard,
    }
}

/// The vCards that `earlier` has for the cards in `unparsed`, as EDS shows them now.
fn kept_copies(
    unparsed: &BTreeSet<Id>,
    earlier: &dyn Fn(&str) -> Option<String>,
) -> Vec<ContactInfo> {
    unparsed
        .iter()
        .filter_map(|id| {
            let vcard = earlier(id.as_str())?;
            Some(ContactInfo {
                uid: id.to_string(),
                revision: revision_of(&vcard),
                vcard,
            })
        })
        .collect()
}

/// One try to create a card. Each later try for the same contact uses the same `uid`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateAttempt {
    /// The JSContact `uid` for a contact that has none.
    pub uid: String,
    /// Whether an earlier try can have created the card.
    pub again: bool,
    /// Whether that earlier try sent the same contact.
    pub same: bool,
    /// The vCards of the earlier tries. They show what is new in this try. For a contact with
    /// a `uid` of its own, they also tell its card from an older one with that `uid`.
    pub sent: Vec<String>,
    /// The server ids that the user sees. None of them is the card of an earlier try.
    pub shown: BTreeSet<String>,
    /// The server ids that the user deleted. Such a card goes away soon, so this contact
    /// needs one of its own.
    pub deleted: BTreeSet<String>,
    /// The server ids that the user changed, with a change that waits. If this contact
    /// takes such a card, EDS replaces the row and the change is lost.
    pub edited: BTreeSet<String>,
}

impl CreateAttempt {
    /// The first try, with a new `uid`.
    pub fn first() -> Self {
        Self {
            uid: new_uid(),
            again: false,
            same: false,
            sent: Vec::new(),
            shown: BTreeSet::new(),
            deleted: BTreeSet::new(),
            edited: BTreeSet::new(),
        }
    }
}

/// The JSContact `uid` that `vcard` brings with it, for example from a file.
pub fn own_uid(vcard: &str) -> Option<String> {
    let uid = vcard_to_card(vcard).ok()?.uid?;
    (!is_eds_local_uid(&uid)).then_some(uid)
}

/// Equal for two vCards that differ only in their `UID` and `REV`. `None` for a
/// vCard that does not parse.
pub fn content_key(vcard: &str) -> Option<String> {
    let mut card = vcard_to_card(vcard).ok()?;
    take_member_card_uids(&mut card);
    (card.id, card.uid, card.updated) = (None, None, None);
    let content = serde_json::to_string(&card).ok()?;
    Some(revision_of(&content))
}

/// A `UID` that EDS gives a new contact: `e_util_generate_uid()` (40 hex digits)
/// from `EBookMetaBackend`, or `pas-id-` and one from the file backend.
pub fn is_eds_local_uid(uid: &str) -> bool {
    uid.starts_with("pas-id-") || (uid.len() == 40 && uid.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A fresh JSContact `uid` (RFC 9553 section 2.1.8): a random UUID (RFC 4122),
/// as text.
///
/// RFC 9553 says the server sets this value when a create omits it. A server
/// is not required to, and at least one real server never does (see
/// [`MemberUids`]'s need for it): without a `uid`, a card can never be
/// named as a group member, since `ContactCard/set` keys `members` by `uid`.
/// Setting it here makes every create self-sufficient instead of depending on
/// server behaviour this project cannot control.
fn new_uid() -> String {
    let mut octets = [0u8; 16];
    getrandom::fill(&mut octets).expect("the operating system's random source is unavailable");
    octets[6] = (octets[6] & 0x0f) | 0x40;
    octets[8] = (octets[8] & 0x3f) | 0x80;
    let hex = |range: &[u8]| range.iter().map(|b| format!("{b:02x}")).collect::<String>();
    format!(
        "{}-{}-{}-{}-{}",
        hex(&octets[0..4]),
        hex(&octets[4..6]),
        hex(&octets[6..8]),
        hex(&octets[8..10]),
        hex(&octets[10..16]),
    )
}

impl ContactInfo {
    /// Render a card, deriving its revision from the result.
    ///
    /// `client` and `account_id` resolve a photo that names a `blob_id` (RFC
    /// 9610 section 2) into an inline `data:` URI; see [`resolve_inline_photos`].
    /// They also give a group card's members the id EDS recognises; see
    /// [`resolve_member_ids`]. A card with no file-as of its own gets one
    /// derived from its name; see [`default_file_as`].
    fn render(client: &Client, account_id: &Id, card: &ContactCard) -> Result<Self, SyncError> {
        Self::render_for_refresh(client, account_id, card).map(|(info, _)| info)
    }

    /// [`ContactInfo::render`]. The second value is the id of the card if a
    /// photo did not download and can do so later.
    fn render_for_refresh(
        client: &Client,
        account_id: &Id,
        card: &ContactCard,
    ) -> Result<(Self, Option<Id>), SyncError> {
        let id = jmap_object_sync::id_of::<Cards>(card)?.clone();
        let uid = id.to_string();
        let (card, later) = resolve_inline_photos(client, account_id, card)?;
        let card = resolve_member_ids(client, account_id, &card)?;
        let card = default_file_as(&card);
        // EDS keeps C strings, so a NUL becomes U+FFFD there. The revision must hash that same text.
        let vcard = card_to_vcard(&card).replace('\0', "\u{fffd}");
        tracing::trace!(uid = uid.as_str(), vcard = %vcard, "vCard text for EDS");
        let info = Self {
            revision: revision_of(&vcard),
            uid,
            vcard,
        };
        Ok((info, later.map(|_| id)))
    }
}

/// The server version `base` with the edits that lead to `edited`, a vCard of the cache.
///
/// EDS adds a structured name and a file-as to a vCard, and both can be older than the full
/// name. As the base of the next save, they would look like a change of another client.
pub fn with_edits(base: &str, edited: &str) -> Option<String> {
    let mut base = vcard_to_card(base).ok()?;
    let mut edited = vcard_to_card(edited).ok()?;
    let stated = stated_file_as(&base).map(|(_, stated)| stated);
    if stated.is_some()
        && stated == derived_file_as(&base)
        && let Some(name) = &mut base.name
    {
        name.extra.remove("fileAs");
    }
    patch::rekey_to_base(&base, &mut edited);
    let card = jmap_object_sync::with_edits::<Cards>(&base, &edited)?;
    Some(card_to_vcard(&default_file_as(&card)).replace('\0', "\u{fffd}"))
}

/// Give a card with no file-as of its own one derived from its name.
///
/// `card_to_vcard` already does this for a group's own name (comment at its
/// call site), but leaves an ordinary card's `X-EVOLUTION-FILE-AS` unset
/// unless the server states one explicitly. Evolution's contact editor then
/// loads that card with its File under field blank, and
/// `e-contact-editor.c`'s `sensitize_ok` refuses to enable Save after an
/// edit to any field but the name or company while that field stays blank:
/// a contact synced from a JMAP server that never set a file-as can have
/// none of its other fields edited and saved. Defaulting it here, before
/// render, gives such a card the same starting point one created inside
/// Evolution would have had. A group card is left alone: `card_to_vcard`
/// already covers it, and its own kind of file-as (naming the list) differs
/// from a person's.
///
/// The derived value must never equal `full` verbatim: the Contact Editor's
/// Full Name field starts out showing that same string, and a GUI scenario
/// that finds a field by its current content (`text_field` in
/// `ci/gui-scenario/contact_photo.py`) cannot tell the two entries apart
/// when they read the same. `derive_file_as` avoids this by always joining
/// two parts with ", ", the same shape `e-contact-editor.c` itself offers
/// as its own top default once a name has more than one part.
fn default_file_as(card: &ContactCard) -> ContactCard {
    if stated_file_as(card).is_some() || states_group_kind(card.kind.as_deref()) {
        return card.clone();
    }
    let Some(derived) = card.name.as_ref().and_then(derive_file_as) else {
        return card.clone();
    };
    let mut card = card.clone();
    if let Some(name) = card.name.as_mut() {
        name.extra
            .insert("fileAs".to_owned(), Value::String(derived));
    }
    card
}

/// The patch path and value of the file-as that the server card states, in
/// the order that `card_to_vcard` reads them.
pub(crate) fn stated_file_as(card: &ContactCard) -> Option<(&'static str, String)> {
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let name = card.name.as_ref().map(|name| &name.extra);
    [
        ("name/fileAs", name.and_then(|extra| extra.get("fileAs"))),
        ("name/file_as", name.and_then(|extra| extra.get("file_as"))),
        ("fileAs", card.extra.get("fileAs")),
        ("file_as", card.extra.get("file_as")),
    ]
    .into_iter()
    .find_map(|(path, value)| text(value).map(|text| (path, text)))
}

/// The file-as that Evolution shows for `card` when the card states none:
/// the one that [`default_file_as`] or `card_to_vcard` derives.
pub(crate) fn derived_file_as(card: &ContactCard) -> Option<String> {
    let name = card.name.as_ref()?;
    if states_group_kind(card.kind.as_deref()) {
        return name
            .full
            .as_deref()
            .map(str::trim)
            .filter(|full| !full.is_empty())
            .map(str::to_owned);
    }
    derive_file_as(name)
}

/// "Surname, Given" from `name`'s structured components, or the same split
/// of its `full` string on the first run of whitespace when it states no
/// components. `None` when neither gives two non-empty parts to join: a
/// single-word name is left with no derived file-as rather than one that
/// would equal `full` verbatim (see [`default_file_as`]).
fn derive_file_as(name: &Name) -> Option<String> {
    let component = |kind: &str| {
        name.components
            .iter()
            .flatten()
            .find(|component| component.kind == kind)
            .map(|component| component.value.trim())
            .filter(|value| !value.is_empty())
    };
    if let (Some(surname), Some(given)) = (
        component(name_component_kind::SURNAME),
        component(name_component_kind::GIVEN),
    ) {
        return Some(format!("{surname}, {given}"));
    }
    let full = name.full.as_deref()?.trim();
    let (first, rest) = full.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    (!first.is_empty() && !rest.is_empty()).then(|| format!("{rest}, {first}"))
}

/// The largest photo this crate downloads for display, in decoded octets.
///
/// Real Stalwart refuses a whole card over 512 KiB (see the comment on
/// [`is_refused_for_size`]'s own test), so a photo past this size could never
/// round-trip as inline base64 in a card anyway.
const MAX_INLINE_PHOTO_BYTES: u64 = 512 * 1024;

/// The tries of a save or a removal. The state covers all cards of the account, so
/// each card that another client writes between the read and the write uses one try.
const WRITE_TRIES: u32 = 5;

/// Give EDS an inline photo for each `photo` media entry that names a `blob_id`
/// (RFC 9610 section 2), downloading its bytes through `client`.
///
/// A photo over [`MAX_INLINE_PHOTO_BYTES`], with no stated `image/*` media
/// type, or whose download fails, keeps its `blob_id` and gets no `uri`:
/// [`card_to_vcard`] already renders such an entry as a hidden entry with no
/// `PHOTO` line, the same fallback it gives a kind or URI scheme it does not
/// understand.
///
/// A cancelled download is an error: EDS stores the result of a listing that
/// succeeds, and a later sync does not ask again for a card that did not change.
///
/// The second value is the first failure that can pass, so that a later
/// download can succeed.
fn resolve_inline_photos(
    client: &Client,
    account_id: &Id,
    card: &ContactCard,
) -> Result<(ContactCard, Option<jmap_client::Error>), SyncError> {
    let mut card = card.clone();
    let mut later = None;
    for (_, entry) in card.media.iter_mut().flatten() {
        if entry.kind.as_deref() != Some("photo") || entry.uri.is_some() {
            continue;
        }
        let Some(blob_id) = entry.blob_id.clone() else {
            continue;
        };
        let Some(media_type) = entry.media_type.clone() else {
            continue;
        };
        // RFC 2045 section 5.1: type names are case-insensitive.
        if !media_type
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
        {
            continue;
        }
        match client.download_blob(account_id, &blob_id, "photo", MAX_INLINE_PHOTO_BYTES) {
            Ok(bytes) => {
                entry.uri = Some(format!("data:{media_type};base64,{}", BASE64.encode(bytes)));
            }
            Err(jmap_client::Error::Cancelled) => return Err(jmap_client::Error::Cancelled.into()),
            Err(error) => {
                if jmap_object_sync::can_download_later(&error) {
                    later.get_or_insert(error);
                }
            }
        }
    }
    Ok((card, later))
}

/// Each photo of a card that a vCard gave.
fn photos(card: &ContactCard) -> impl Iterator<Item = &Media> {
    card.media
        .iter()
        .flat_map(BTreeMap::values)
        .filter(|entry| entry.kind.as_deref() == Some("photo"))
}

/// Give a group card's `members` the id EDS recognises for each member.
///
/// `ContactCard/set` keys `members` by a member's JSContact `uid` (RFC 9553
/// section 2.1.8), but a vCard `UID` line, and so `X-EVOLUTION-DEST-CONTACT-UID`
/// (see [`MemberUids`]), names the JMAP id instead: [`card_to_vcard`]
/// writes the id there, not the `uid`. This looks each member's id up by its
/// `uid` so the rendered vCard can point EDS at the right cached contact.
///
/// A member whose `uid` the server holds no card for (it was renamed away, it
/// was deleted, or it was never a card) is dropped: there is no id to give EDS
/// for it. A later save keeps it on the server (see [`keep_unshown_members`]).
///
/// A failed lookup is an error, so that the listing does not hide a member.
/// EDS stores a listing that succeeds and does not ask again for a card that
/// did not change. Only a lasting refusal (see [`is_lasting_refusal`]) drops
/// the member, so that the other cards still arrive.
fn resolve_member_ids(
    client: &Client,
    account_id: &Id,
    card: &ContactCard,
) -> Result<ContactCard, SyncError> {
    let mut card = with_current_vendor_names(card).into_owned();
    if !states_group_kind(card.kind.as_deref()) {
        return Ok(card);
    }
    let Some(members) = card.members.take() else {
        return Ok(card);
    };
    let mut resolved = BTreeMap::new();
    let mut uid_to_id = BTreeMap::new();
    for (uid, active) in members {
        let ids = cards_with_uid(client, account_id, &uid)?;
        if let Some(id) = ids.into_iter().next() {
            uid_to_id.insert(uid, id.to_string());
            resolved.insert(id.to_string(), active);
        }
    }
    card.members = (!resolved.is_empty()).then_some(resolved);
    rekey_member_details(&mut card, &uid_to_id);
    show_member_card_uids(&mut card, &uid_to_id);
    Ok(card)
}

/// Gives each member in `uid_to_id` the `uid` of its card in its details.
///
/// The vCard then has it for an import into another account, where the server id can name
/// a different person. The server never gets it (see [`take_member_card_uids`]).
fn show_member_card_uids(card: &mut ContactCard, uid_to_id: &BTreeMap<String, String>) {
    let mut details = member_details(card);
    for (uid, id) in uid_to_id {
        let entry = details
            .entry(id.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(entry) = entry.as_object_mut() {
            entry.insert(CARD_UID.to_owned(), Value::String(uid.clone()));
        }
    }
    if !details.is_empty() {
        let details = Value::Object(details);
        card.extra.insert(VENDOR_MEMBER_DETAILS.to_owned(), details);
    }
}

/// Removes the `uid` of each member card from the details of `card`, a card from a vCard.
///
/// Gives them, keyed as the members are.
fn take_member_card_uids(card: &mut ContactCard) -> BTreeMap<String, String> {
    let mut details = member_details(card);
    let mut card_uids = BTreeMap::new();
    details.retain(|key, detail| {
        let Some(detail) = detail.as_object_mut() else {
            return true;
        };
        if let Some(Value::String(uid)) = detail.remove(CARD_UID) {
            card_uids.insert(key.clone(), uid);
        }
        !detail.is_empty()
    });
    if card_uids.is_empty() {
        return card_uids;
    }
    if details.is_empty() {
        card.extra.remove(VENDOR_MEMBER_DETAILS);
    } else {
        let details = Value::Object(details);
        card.extra.insert(VENDOR_MEMBER_DETAILS.to_owned(), details);
    }
    card_uids
}

/// The ids of the cards with the `uid` `uid`. A lasting refusal of the query gives none.
fn cards_with_uid(client: &Client, account_id: &Id, uid: &str) -> Result<Vec<Id>, SyncError> {
    let filter = jmap_proto::contacts::ContactCardQueryFilter::default().uid(uid.to_owned());
    match client.contact_query_every_id(account_id, filter) {
        Ok(ids) => Ok(ids),
        Err(error) if is_lasting_refusal(&error) => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// True for a method error that the server gives again for the same query
/// (RFC 8620 section 3.6.2, RFC 8620 section 5.5 for `unsupportedFilter`).
fn is_lasting_refusal(error: &jmap_client::Error) -> bool {
    use jmap_proto::error::method::{
        FORBIDDEN, INVALID_ARGUMENTS, UNKNOWN_METHOD, UNSUPPORTED_FILTER,
    };
    matches!(
        error,
        jmap_client::Error::Method(error)
            if [UNSUPPORTED_FILTER, INVALID_ARGUMENTS, UNKNOWN_METHOD, FORBIDDEN]
                .contains(&error.error_type.as_str())
    )
}

/// The field of a member detail with the `uid` of the member card. Only a vCard has it.
const CARD_UID: &str = "uid";

/// Rewrites `VENDOR_MEMBER_DETAILS`'s keys with `map` (old key to new key), the
/// same key change [`resolve_member_ids`]/[`MemberUids::rekey`] give
/// `members`. A member detail with no entry in `map` is dropped: it names a
/// member that just left `members` for the same reason (see each caller).
fn rekey_member_details(card: &mut ContactCard, map: &BTreeMap<String, String>) {
    let Some(details) = card
        .extra
        .get(VENDOR_MEMBER_DETAILS)
        .and_then(Value::as_object)
    else {
        return;
    };
    let rekeyed: Map<String, Value> = details
        .iter()
        .filter_map(|(key, value)| map.get(key).map(|new_key| (new_key.clone(), value.clone())))
        .collect();
    if rekeyed.is_empty() {
        card.extra.remove(VENDOR_MEMBER_DETAILS);
    } else {
        card.extra
            .insert(VENDOR_MEMBER_DETAILS.to_owned(), Value::Object(rekeyed));
    }
}

/// The members that the vCard of a group card names. Another card has none.
fn member_keys(card: &ContactCard) -> BTreeSet<String> {
    if !states_group_kind(card.kind.as_deref()) {
        return BTreeSet::new();
    }
    card.members
        .iter()
        .flatten()
        .map(|(key, _)| key.clone())
        .collect()
}

/// The server's JSContact `uid` for each member that a vCard names, the other
/// direction of [`resolve_member_ids`].
///
/// A card from [`vcard_to_card`] has its `members` keyed by the JMAP id that
/// `X-EVOLUTION-DEST-CONTACT-UID` names. RFC 9553 keys `members` by the `uid`
/// of each member card.
#[derive(Default)]
struct MemberUids {
    by_key: BTreeMap<String, String>,
    /// The members whose card the server has, but did not give in a usable form.
    unparsed: BTreeSet<Id>,
    /// The members whose card came without a `uid`.
    without_uid: BTreeSet<Id>,
    /// The card of each member that a JMAP id names.
    cards: BTreeMap<String, ContactCard>,
}

impl MemberUids {
    /// Looks up the card of each member in `keys`.
    ///
    /// A key that cannot be a JMAP id (RFC 8620 section 1.2) is a `uid` already,
    /// for example the `urn:uuid:` URI of an imported vCard 4.0 `MEMBER` line.
    /// A member that the server no longer has is in no field.
    fn look_up(
        client: &Client,
        account_id: &Id,
        keys: &BTreeSet<String>,
    ) -> Result<Self, SyncError> {
        let (ids, uids): (Vec<&String>, Vec<&String>) =
            keys.iter().partition(|key| is_jmap_id(key));
        let mut found = Self {
            by_key: uids
                .into_iter()
                .map(|uid| (uid.clone(), uid.clone()))
                .collect(),
            ..Self::default()
        };
        if ids.is_empty() {
            return Ok(found);
        }
        let ids: Vec<Id> = ids.into_iter().map(|id| Id::from(id.as_str())).collect();
        let response = client.contact_get(account_id, &ids)?;
        found.unparsed = jmap_object_sync::unparsed::<Cards>(&ids, &response);
        for card in response.list {
            let Some(id) = card.id.clone() else {
                continue;
            };
            match card.uid.clone().filter(|uid| !uid.is_empty()) {
                Some(uid) => {
                    found.by_key.insert(id.to_string(), uid);
                    found.cards.insert(id.to_string(), card);
                }
                None => {
                    found.without_uid.insert(id);
                }
            }
        }
        Ok(found)
    }

    /// Finds the right card for each new member in `added`, whose id can be the id of a
    /// different person here.
    ///
    /// `card_uids` has the `uid` of the member card, if the vCard names it. A member with
    /// no card here names nobody. The save then keeps its name and its address, as in
    /// `details`.
    fn settle_new(
        &mut self,
        client: &Client,
        account_id: &Id,
        added: &BTreeSet<String>,
        details: &Map<String, Value>,
        card_uids: &BTreeMap<String, String>,
    ) -> Result<(), SyncError> {
        for key in added {
            if let Some(uid) = card_uids.get(key) {
                if self.by_key.get(key) == Some(uid) {
                    continue;
                }
                if cards_with_uid(client, account_id, uid)?.is_empty() {
                    self.by_key.remove(key);
                } else {
                    self.by_key.insert(key.clone(), uid.clone());
                }
                continue;
            }
            if let (Some(card), Some(detail)) = (self.cards.get(key), details.get(key))
                && person::is_other_person(card, detail)
            {
                tracing::info!(key, "a new contact list member names a different person");
                self.by_key.remove(key);
            }
        }
        Ok(())
    }

    /// The keys in `keys` that name no card on the server.
    fn deleted(&self, keys: &BTreeSet<String>) -> BTreeSet<String> {
        let unknown = |key: &&String| {
            let id = Id::from(key.as_str());
            !self.by_key.contains_key(*key)
                && !self.unparsed.contains(&id)
                && !self.without_uid.contains(&id)
        };
        keys.iter().filter(unknown).cloned().collect()
    }

    /// The keys in `keys` that name no card with a `uid`: the server has no such
    /// card, or a usable card with no `uid`.
    fn unresolved(&self, keys: &BTreeSet<String>) -> BTreeSet<String> {
        let resolved = |key: &&String| {
            self.by_key.contains_key(*key) || self.unparsed.contains(&Id::from(key.as_str()))
        };
        keys.iter().filter(|key| !resolved(key)).cloned().collect()
    }

    /// The `uid`s of the members in `keys` that have one.
    fn of(&self, keys: &BTreeSet<String>) -> BTreeSet<&String> {
        keys.iter().filter_map(|key| self.by_key.get(key)).collect()
    }

    /// Keys the members of `card` by `uid`. A member with no known `uid` is dropped.
    fn rekey(&self, card: &mut ContactCard) {
        if !states_group_kind(card.kind.as_deref()) {
            return;
        }
        let members = card.members.take().into_iter().flatten();
        let members: BTreeMap<String, bool> = members
            .filter_map(|(key, active)| Some((self.by_key.get(&key)?.clone(), active)))
            .collect();
        card.members = (!members.is_empty()).then_some(members);
        rekey_member_details(card, &self.by_key);
    }
}

/// Refuses the save if `keys` names a member in `unknown`, so that no wrong list is written.
fn refuse_any_of(unknown: &BTreeSet<Id>, keys: &BTreeSet<String>) -> Result<(), SyncError> {
    match unknown.iter().find(|id| keys.contains(id.as_str())) {
        Some(id) => Err(SyncError::protocol(format!(
            "ContactCard/get gave no usable card for {id}, a member of the contact list"
        ))),
        None => Ok(()),
    }
}

/// Gives `card`, the edited copy of `current`, the `members` to store.
///
/// With `base`, only the members that differ between `base` and `card` change.
/// Each other member stays, also one whose card does not parse now. `base` gets
/// the members of `current` that its vCard could not show, so that they are not
/// a change of another client.
///
/// If the server does not give the `uid` of a member that the user removed, the
/// save is refused: nothing tells which entry of `members` to remove. The same
/// applies to a `uid` that a kept member has too. An added card with that `uid`
/// is the same contact in another address book, so the member stays.
/// A removed member whose card is deleted stays if no single member of `current`
/// has its name and address (see [`uids_of_deleted`]).
///
/// An added member that names no card with a `uid` becomes a bare member with
/// its name and address (see [`keep_as_bare_members`]). The same applies to an added
/// member that is a different person than its card (see [`person::is_other_person`]),
/// unless it is in `known_members`.
fn merge_members(
    client: &Client,
    account_id: &Id,
    current: &ContactCard,
    base: Option<&mut ContactCard>,
    card: &mut ContactCard,
    known_members: &BTreeSet<String>,
) -> Result<(), SyncError> {
    let card_uids = take_member_card_uids(card);
    let after = member_keys(card);
    let before = base.as_deref().map(member_keys);
    let keys: BTreeSet<String> = before.iter().flatten().chain(&after).cloned().collect();
    let mut uids = MemberUids::look_up(client, account_id, &keys)?;
    let details = member_details(card);
    let stored = member_keys(current);
    let is_new = |key: &&String| match &before {
        Some(before) => !before.contains(*key),
        None => uids
            .by_key
            .get(*key)
            .is_some_and(|uid| !stored.contains(uid)),
    };
    let new: BTreeSet<String> = after.iter().filter(is_new).cloned().collect();
    let new = &new - known_members;
    uids.settle_new(client, account_id, &new, &details, &card_uids)?;
    uids.rekey(card);
    let is_group = states_group_kind(card.kind.as_deref());
    let (Some(base), Some(before)) = (base, before) else {
        if is_group {
            let shown = member_keys(card);
            let kept = keep_unshown_members(client, account_id, current, card, &uids)?;
            keep_unshown_details(current, card, &shown);
            let added = uids.unparsed.difference(&kept).cloned().collect();
            refuse_any_of(&added, &after)?;
            let mut unresolved = uids.unresolved(&after);
            unresolved.retain(|key| !kept.contains(&Id::from(key.as_str())));
            // The vCard can name an old member, so a missing address is no refusal.
            keep_as_bare_members(Some(current), card, &details, &unresolved, false)?;
        }
        return Ok(());
    };
    let mut linked = BTreeMap::new();
    if is_group {
        let mut kept = details.clone();
        kept.retain(|key, _| before.contains(key));
        linked = linked_members(current, base, card, &kept, &uids.of(&before));
        rebase_bare_members(current, base, card);
        let removed: BTreeSet<String> = before.difference(&after).cloned().collect();
        let deleted = uids.deleted(&removed);
        let known: BTreeSet<&String> = uids.by_key.values().collect();
        let found = uids_of_deleted(client, account_id, current, base, &deleted, &known)?;
        uids.by_key.extend(found);
    }
    uids.rekey(base);
    if !is_group {
        return Ok(());
    }
    let shown_in_base = member_keys(base);
    linked.retain(|uid, _| !shown_in_base.contains(uid));
    // Nothing to merge. This saves a query for each hidden member.
    if before == after && !linked.values().any(|removed| *removed) {
        let shown = member_keys(card);
        base.members.clone_from(&current.members);
        card.members.clone_from(&current.members);
        keep_unshown_details(current, base, &shown_in_base);
        keep_unshown_details(current, card, &shown);
        return Ok(());
    }
    let removed = before.difference(&after).cloned().collect();
    let added = after.difference(&before).cloned().collect();
    refuse_any_of(&uids.unparsed, &removed)?;
    refuse_any_of(&uids.without_uid, &removed)?;
    refuse_any_of(&uids.unparsed, &added)?;
    let kept = keep_unshown_members(client, account_id, current, base, &uids)?;
    // A link is no change of another client.
    if !linked.is_empty() {
        let links = linked.keys().map(|uid| (uid.clone(), true));
        base.members.get_or_insert_default().extend(links);
    }
    keep_unshown_details(current, base, &shown_in_base);
    let mut unresolved = uids.unresolved(&added);
    unresolved.retain(|key| !kept.contains(&Id::from(key.as_str())));
    let removed = uids.of(&removed);
    let kept = before.intersection(&after).cloned().collect();
    if let Some(uid) = removed.intersection(&uids.of(&kept)).next() {
        return Err(SyncError::protocol(format!(
            "ContactCard/get gave the uid {uid} for a removed and for a kept member"
        )));
    }
    let mut members = current.members.clone().unwrap_or_default();
    members.retain(|uid, _| !removed.contains(uid) && linked.get(uid) != Some(&true));
    for uid in uids.of(&added) {
        members.insert(uid.clone(), true);
    }
    let shown = member_keys(card);
    card.members = (!members.is_empty()).then_some(members);
    keep_unshown_details(current, card, &shown);
    keep_as_bare_members(Some(current), card, &details, &unresolved, true)
}

/// The member details of `card`, keyed as its `members` are.
fn member_details(card: &ContactCard) -> Map<String, Value> {
    card.extra
        .get(VENDOR_MEMBER_DETAILS)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// A member of a contact list that names a contact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedMember {
    pub uid: String,
    pub name: Option<String>,
    /// Empty for a member with no address.
    pub address: String,
    /// The JSContact `uid` of the contact, if the vCard names it.
    pub card_uid: Option<String>,
}

/// The members of the contact list `vcard` that name a contact and have an address or
/// the JSContact `uid` of the contact.
///
/// Evolution writes the name and the address in the value: `Name <address>`.
pub fn named_members(vcard: &str) -> Vec<NamedMember> {
    let Ok(card) = vcard_to_card(vcard) else {
        return Vec::new();
    };
    let member = |(uid, detail): (String, Value)| {
        let text = |key: &str| detail.get(key).and_then(Value::as_str).map(str::to_owned);
        let (address, card_uid) = (text("email"), text(CARD_UID));
        (address.is_some() || card_uid.is_some()).then(|| NamedMember {
            name: text("name"),
            address: address.unwrap_or_default(),
            card_uid,
            uid,
        })
    };
    let details = member_details(&card).into_iter();
    details.filter_map(member).collect()
}

/// Adds each member in `keys` to the bare members of `card`, with its name and
/// address from `details`. `members` cannot hold such a member: no card with a
/// `uid` names it (RFC 9553 section 2.1.8).
///
/// A bare member needs an address. A member with no address refuses the save
/// if `refuse` is set, and else is not added. A member whose details a member
/// of `current` in `card` has is not added again.
/// The same applies to an address that a bare member of `card` has.
fn keep_as_bare_members(
    current: Option<&ContactCard>,
    card: &mut ContactCard,
    details: &Map<String, Value>,
    keys: &BTreeSet<String>,
    refuse: bool,
) -> Result<(), SyncError> {
    if keys.is_empty() {
        return Ok(());
    }
    let stored = current.map(member_details).unwrap_or_default();
    let members = card.members.iter().flatten();
    let taken: Vec<&Value> = members.filter_map(|(uid, _)| stored.get(uid)).collect();
    let mut bare = card
        .extra
        .get(VENDOR_BARE_MEMBERS)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let count = bare.len();
    for key in keys {
        let detail = details.get(key);
        let Some(email) = detail.and_then(|d| d.get("email")).and_then(Value::as_str) else {
            if !refuse {
                continue;
            }
            return Err(SyncError::protocol(format!(
                "the contact list member {key} names no card on the server and has no address"
            )));
        };
        let has_email = |item: &Value| item.get("email").and_then(Value::as_str) == Some(email);
        if detail.is_some_and(|d| taken.contains(&d)) || bare.iter().any(has_email) {
            continue;
        }
        let mut entry = Map::new();
        if let Some(name) = detail.and_then(|d| d.get("name")) {
            entry.insert("name".to_owned(), name.clone());
        }
        entry.insert("email".to_owned(), Value::String(email.to_owned()));
        bare.push(Value::Object(entry));
    }
    if bare.len() > count {
        card.extra
            .insert(VENDOR_BARE_MEMBERS.to_owned(), Value::Array(bare));
    }
    Ok(())
}

/// Each member of `current` that `base` shows as a bare member: its `uid`, and
/// whether the user removed it from `card`.
///
/// A link of a bare member to its card, for example after an import, makes it such
/// a member. A `uid` in `seen` is no such member: `base` shows it. An address that
/// two other members of `current` have gives no entry. The same applies to an
/// address in `kept`, the details of the members of `base` that the user kept.
fn linked_members(
    current: &ContactCard,
    base: &ContactCard,
    card: &ContactCard,
    kept: &Map<String, Value>,
    seen: &BTreeSet<&String>,
) -> BTreeMap<String, bool> {
    let email = |item: &Value| item.get("email").and_then(Value::as_str).map(str::to_owned);
    let bare = |card: &ContactCard| -> BTreeSet<String> {
        let items = card.extra.get(VENDOR_BARE_MEMBERS);
        let items = items.and_then(Value::as_array).into_iter().flatten();
        items.filter_map(email).collect()
    };
    let has = |detail: &Value, address: &String| email(detail).as_ref() == Some(address);
    let current = with_current_vendor_names(current);
    let stored = member_details(&current);
    let (theirs, ours) = (bare(&current), bare(card));
    let mut linked = BTreeMap::new();
    for address in bare(base).difference(&theirs) {
        if kept.values().any(|detail| has(detail, address)) {
            continue;
        }
        let members = current.members.iter().flatten().map(|(uid, _)| uid);
        let matches: Vec<&String> = members
            .filter(|uid| !seen.contains(uid))
            .filter(|uid| stored.get(*uid).is_some_and(|detail| has(detail, address)))
            .collect();
        if let [uid] = matches[..] {
            linked.insert(uid.clone(), !ours.contains(address));
        }
    }
    linked
}

/// Gives `base` and `card` the changes of another client to the bare members.
///
/// The save writes the bare members whole, because a bare member has no key.
/// A bare member of `current` with an address that `base` does not have is
/// added. A bare member of `base` with an address that `current` does not have
/// is removed, and one that only `current` changed gets the value of `current`.
/// A bare member that the user changed keeps the change of the user.
fn rebase_bare_members(current: &ContactCard, base: &mut ContactCard, card: &mut ContactCard) {
    let list = |card: &ContactCard| {
        card.extra
            .get(VENDOR_BARE_MEMBERS)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let email = |item: &Value| item.get("email").and_then(Value::as_str).map(str::to_owned);
    let has = |items: &[Value], wanted: &Option<String>| {
        wanted.is_some() && items.iter().any(|item| email(item) == *wanted)
    };
    let theirs = list(&with_current_vendor_names(current));
    let (mut old, mut ours) = (list(base), list(card));
    let gone: Vec<Value> = old
        .iter()
        .filter(|item| email(item).is_some() && !has(&theirs, &email(item)))
        .cloned()
        .collect();
    old.retain(|item| !gone.contains(item));
    ours.retain(|item| !gone.contains(item));
    for item in &theirs {
        let address = email(item);
        let Some(was) = old
            .iter_mut()
            .find(|was| address.is_some() && email(was) == address)
        else {
            continue;
        };
        if let Some(shown) = ours.iter_mut().find(|shown| **shown == *was) {
            shown.clone_from(item);
            was.clone_from(item);
        }
    }
    for item in theirs {
        let address = email(&item);
        if address.is_none() || has(&old, &address) || has(&ours, &address) {
            continue;
        }
        old.push(item.clone());
        ours.push(item);
    }
    for (card, items) in [(base, old), (card, ours)] {
        if items.is_empty() {
            card.extra.remove(VENDOR_BARE_MEMBERS);
        } else {
            card.extra
                .insert(VENDOR_BARE_MEMBERS.to_owned(), Value::Array(items));
        }
    }
}

/// Gives each member of `card` that is not in `shown` its member details from
/// `current`. The vCard cannot show such a member, so it has no details of its own.
fn keep_unshown_details(current: &ContactCard, card: &mut ContactCard, shown: &BTreeSet<String>) {
    let Some(stored) = current
        .extra
        .get(VENDOR_MEMBER_DETAILS)
        .and_then(Value::as_object)
    else {
        return;
    };
    let unshown = card.members.iter().flatten().map(|(uid, _)| uid);
    let kept: Map<String, Value> = unshown
        .filter(|uid| !shown.contains(*uid))
        .filter_map(|uid| Some((uid.clone(), stored.get(uid)?.clone())))
        .collect();
    if kept.is_empty() {
        return;
    }
    let details = card
        .extra
        .entry(VENDOR_MEMBER_DETAILS.to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(details) = details.as_object_mut() {
        for (uid, detail) in kept {
            details.entry(uid).or_insert(detail);
        }
    }
}

/// The `uid` of each member in `deleted` (keys of `base` whose card the server
/// no longer has), found by its member details in `current`.
///
/// Only a member of `current` that names no card on the server and has the same
/// details as the key in `base` matches. A `uid` in `known` has a card. A key with
/// no match, or with two, has no entry.
fn uids_of_deleted(
    client: &Client,
    account_id: &Id,
    current: &ContactCard,
    base: &ContactCard,
    deleted: &BTreeSet<String>,
    known: &BTreeSet<&String>,
) -> Result<BTreeMap<String, String>, SyncError> {
    let (shown, stored) = (member_details(base), member_details(current));
    let mut found = BTreeMap::new();
    for key in deleted {
        let Some(detail) = shown.get(key) else {
            continue;
        };
        let mut matches = Vec::new();
        for (uid, &active) in current.members.iter().flatten() {
            if !states_member(uid, active) || known.contains(uid) || stored.get(uid) != Some(detail)
            {
                continue;
            }
            let filter = jmap_proto::contacts::ContactCardQueryFilter::default().uid(uid.clone());
            match client.contact_query_every_id(account_id, filter) {
                Ok(ids) if ids.is_empty() => matches.push(uid),
                Ok(_) => {}
                Err(jmap_client::Error::Cancelled) => {
                    return Err(jmap_client::Error::Cancelled.into());
                }
                // A member that the query does not find can be the removed one.
                Err(_) => matches.push(uid),
            }
        }
        if let [uid] = matches[..] {
            found.insert(key.clone(), uid.clone());
        }
    }
    Ok(found)
}

/// Add to `card` each member of `current` that names no card on the server,
/// or only a card that is not usable. `uids` is the lookup for `card`.
///
/// [`resolve_member_ids`] drops such a member, so the vCard that EDS saves
/// cannot hold it. A lookup with a lasting refusal (see [`is_lasting_refusal`])
/// also keeps the member. Each other failed lookup is an error, because the
/// vCard could show the member and the user can have removed it.
///
/// Returns the ids without a known `uid` in `uids` that belong to a kept member.
fn keep_unshown_members(
    client: &Client,
    account_id: &Id,
    current: &ContactCard,
    card: &mut ContactCard,
    uids: &MemberUids,
) -> Result<BTreeSet<Id>, SyncError> {
    let mut unknown = BTreeSet::new();
    for (uid, &active) in current.members.iter().flatten() {
        if !states_member(uid, active) || card.members.as_ref().is_some_and(|m| m.contains_key(uid))
        {
            continue;
        }
        let ids = cards_with_uid(client, account_id, uid)?;
        // The next answer can be good, but the first one decided what `card` holds.
        let known_bad = ids
            .iter()
            .filter(|id| uids.unparsed.contains(id) || uids.without_uid.contains(id));
        let known_bad: BTreeSet<Id> = known_bad.cloned().collect();
        let shown = !ids.is_empty()
            && known_bad.is_empty()
            && match client.contact_get(account_id, &ids) {
                Ok(found) => found
                    .list
                    .iter()
                    .any(|card| card.uid.as_deref().is_some_and(|uid| !uid.is_empty())),
                Err(error) if is_lasting_refusal(&error) => false,
                Err(error) => return Err(error.into()),
            };
        if !shown {
            unknown.extend(known_bad);
            card.members
                .get_or_insert_with(BTreeMap::new)
                .insert(uid.clone(), true);
        }
    }
    Ok(unknown)
}

/// Whether `key` has the syntax of a JMAP id (RFC 8620 section 1.2).
fn is_jmap_id(key: &str) -> bool {
    (1..=255).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Removes from `object` each vendor property (RFC 9553 §3.3) that `error` refuses.
///
/// Stalwart 1.2.1 refuses each `muelli.github.io:` property with
/// `invalidProperties`, and names one property per refusal. Then the save sends
/// the set again without it. The result is `false`, and `object` stays the same,
/// for any other refusal, or for a refusal of a property that `object` does not hold.
fn drop_refused_vendor_properties(
    object: &mut Map<String, Value>,
    error: &jmap_client::Error,
) -> bool {
    use jmap_proto::error::set;
    let jmap_client::Error::Set(error) = error else {
        return false;
    };
    let named = match error.properties.as_deref() {
        Some(named) if error.error_type == set::INVALID_PROPERTIES && !named.is_empty() => named,
        _ => return false,
    };
    let property = |path: &str| path.split('/').next().unwrap_or_default().to_owned();
    if !named.iter().all(|path| property(path).contains(':')) {
        return false;
    }
    let mut refused: Vec<String> = named.iter().map(|path| property(path)).collect();
    // The removal of the old name goes with the new one. Alone, it loses the value.
    let old: Vec<String> = refused
        .iter()
        .filter_map(|name| old_vendor_name(name))
        .collect();
    refused.extend(old);
    let before = object.len();
    object.retain(|path, _| !refused.contains(&property(path)));
    object.len() < before
}

/// [`drop_refused_vendor_properties`] for the properties of a card to create.
fn drop_refused_vendor_extras(card: &mut ContactCard, error: &jmap_client::Error) -> bool {
    let mut extra: Map<String, Value> = std::mem::take(&mut card.extra).into_iter().collect();
    let dropped = drop_refused_vendor_properties(&mut extra, error);
    card.extra = extra.into_iter().collect();
    dropped
}

/// What to report for a save of `card` that the server refused with `error`.
///
/// A size refusal becomes [`SyncError::PhotoTooLarge`] when the inline photos
/// are at least half of the card. Then the user must change the photo.
/// RFC 9610 advertises no card size limit, so the client cannot check it before
/// sending. All other refusals keep the server's error.
fn refused(card: &ContactCard, error: jmap_client::Error) -> SyncError {
    let photos: Vec<&str> = card
        .media
        .iter()
        .flat_map(|media| media.values())
        .filter(|media| media.kind.as_deref() == Some("photo"))
        .filter_map(|media| media.uri.as_deref())
        .filter(|uri| is_data_uri(uri))
        .collect();
    let inline_octets: usize = photos.iter().map(|uri| uri.len()).sum();
    let card_octets = serde_json::to_vec(card).map_or(0, |json| json.len());
    if inline_octets == 0 || inline_octets * 2 < card_octets || !is_refused_for_size(&error) {
        return error.into();
    }
    let photo_octets = photos.iter().map(|uri| decoded_octets(uri)).sum();
    SyncError::PhotoTooLarge { photo_octets }
}

/// Whether `error` refuses a request or an object for its size.
fn is_refused_for_size(error: &jmap_client::Error) -> bool {
    use jmap_proto::error::set;
    match error {
        // RFC 8620 section 5.3: the object exceeds a server limit.
        jmap_client::Error::Set(error) if error.error_type == set::TOO_LARGE => true,
        // Real Stalwart (0.16) refuses a card over its limit (512 KiB) as
        // `invalidProperties` with no `properties`. Only the description gives
        // the reason: "Contact size 844872 exceeds the maximum allowed size
        // of 524288 bytes."
        jmap_client::Error::Set(error) if error.error_type == set::INVALID_PROPERTIES => {
            error.properties.as_deref().is_none_or(<[String]>::is_empty)
                && error
                    .description
                    .as_deref()
                    .is_some_and(|text| text.contains("exceeds the maximum allowed size"))
        }
        // RFC 8620 section 2: over `maxSizeRequest`. The client refuses this
        // before sending. The server refusal below is the same limit.
        jmap_client::Error::RequestTooLarge { .. } => true,
        jmap_client::Error::Http {
            status: 400,
            problem: Some(problem),
        } => {
            problem.error_type == "urn:ietf:params:jmap:error:limit"
                && problem.extra.get("limit").and_then(Value::as_str) == Some("maxSizeRequest")
        }
        _ => false,
    }
}

/// The `data:` URI marker for base64 content (RFC 2397). It has no case.
const BASE64_MARKER: &str = ";base64";

/// Whether `uri` is a `data:` URI (RFC 2397). A URI scheme has no case (RFC 3986 section 3.1).
fn is_data_uri(uri: &str) -> bool {
    uri.get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
}

/// The size of the content in a `data:` URI (RFC 2397), decoded from base64
/// when the URI declares base64. Other encodings give an approximate size.
/// Every inline `PHOTO` uses base64.
fn decoded_octets(uri: &str) -> u64 {
    let Some((header, payload)) = uri.split_once(',') else {
        return 0;
    };
    let declares_base64 = header.len() >= BASE64_MARKER.len()
        && header.as_bytes()[header.len() - BASE64_MARKER.len()..]
            .eq_ignore_ascii_case(BASE64_MARKER.as_bytes());
    if !declares_base64 {
        return payload.len() as u64;
    }
    let payload = payload.trim_end_matches('=');
    (payload.len() as u64 * 3) / 4
}

/// Decode a `data:` URI (RFC 2397) that declares base64 into its media type
/// and raw bytes. `uri` must already satisfy [`is_data_uri`]. Returns `None`
/// for a URI with no base64 marker, no media type, or bytes that do not
/// decode: [`upload_inline_photos`] then leaves the photo as the inline `uri`
/// the diff already computed.
fn decode_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.get(5..)?;
    let (header, payload) = rest.split_once(',')?;
    if header.len() < BASE64_MARKER.len()
        || !header.as_bytes()[header.len() - BASE64_MARKER.len()..]
            .eq_ignore_ascii_case(BASE64_MARKER.as_bytes())
    {
        return None;
    }
    let media_type = &header[..header.len() - BASE64_MARKER.len()];
    if media_type.is_empty() {
        return None;
    }
    let bytes = BASE64.decode(payload).ok()?;
    Some((media_type.to_owned(), bytes))
}

/// Upload a photo the diff stated inline (`media/<key>/uri` as a `data:`
/// URI) and send it to the server as `blobId` instead (RFC 9610 section 2: a
/// client MAY send `blobId` instead of `uri`). A changed photo then goes
/// through `Blob/upload`. A new photo entry stays inline in the request body.
/// A failed upload, or an answer with a different size, leaves the `uri` entry
/// as it is: the save still reaches the server, but without the `blobId`.
fn upload_inline_photos(client: &Client, account_id: &Id, patch: &mut Map<String, Value>) {
    let keys: Vec<String> = patch
        .keys()
        .filter(|key| key.starts_with("media/") && key.ends_with("/uri"))
        .cloned()
        .collect();
    for key in keys {
        let Some(Value::String(uri)) = patch.get(&key) else {
            continue;
        };
        if !is_data_uri(uri) {
            continue;
        }
        let Some((media_type, bytes)) = decode_data_uri(uri) else {
            continue;
        };
        let size = bytes.len() as u64;
        let Ok(uploaded) = client.upload_blob(account_id, &media_type, bytes) else {
            continue;
        };
        // RFC 8620 section 6.1: another size means that the server has other bytes.
        if uploaded.size != size {
            continue;
        }
        let blob_id_key = format!("{}blobId", &key[..key.len() - "uri".len()]);
        patch.insert(key, Value::Null);
        patch.insert(blob_id_key, Value::String(uploaded.blob_id.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jmap_proto::contacts::NameComponent;
    use jmap_proto::error::{RequestError, SetError, set};
    use serde_json::json;

    fn refusal_of(properties: &[&str]) -> jmap_client::Error {
        let mut error = SetError::new(set::INVALID_PROPERTIES);
        error.properties = Some(properties.iter().map(|p| (*p).to_owned()).collect());
        jmap_client::Error::Set(error)
    }

    fn object(keys: &[&str]) -> Map<String, Value> {
        keys.iter()
            .map(|key| ((*key).to_owned(), Value::Bool(true)))
            .collect()
    }

    #[test]
    fn a_refused_vendor_property_is_dropped_with_its_paths() {
        let mut patch = object(&["ex.org:a", "ex.org:a/k1", "ex.org:b", "name/full"]);
        assert!(drop_refused_vendor_properties(
            &mut patch,
            &refusal_of(&["ex.org:a"])
        ));
        assert_eq!(patch, object(&["ex.org:b", "name/full"]));
        assert!(drop_refused_vendor_properties(
            &mut patch,
            &refusal_of(&["ex.org:b/k2"])
        ));
        assert_eq!(patch, object(&["name/full"]));
    }

    #[test]
    fn a_refused_new_name_also_drops_the_removal_of_the_old_name() {
        let mut patch = object(&[
            "muelli.github.io:bareMembers",
            "evolution-jmap.org:bareMembers",
            "name/full",
        ]);
        assert!(drop_refused_vendor_properties(
            &mut patch,
            &refusal_of(&["muelli.github.io:bareMembers"])
        ));
        assert_eq!(patch, object(&["name/full"]));
    }

    #[test]
    fn a_refusal_that_names_a_standard_property_drops_nothing() {
        let mut patch = object(&["ex.org:a", "name/full"]);
        for named in [&["name/full"][..], &["ex.org:a", "name"][..], &[][..]] {
            assert!(!drop_refused_vendor_properties(
                &mut patch,
                &refusal_of(named)
            ));
        }
        let mut no_list = SetError::new(set::INVALID_PROPERTIES);
        no_list.properties = None;
        assert!(!drop_refused_vendor_properties(
            &mut patch,
            &jmap_client::Error::Set(no_list)
        ));
        assert_eq!(patch, object(&["ex.org:a", "name/full"]));
    }

    #[test]
    fn a_refused_vendor_property_that_the_set_does_not_hold_ends_the_retries() {
        let mut patch = object(&["ex.org:a"]);
        assert!(!drop_refused_vendor_properties(
            &mut patch,
            &refusal_of(&["ex.org:b"])
        ));
        assert_eq!(patch, object(&["ex.org:a"]));
    }

    #[test]
    fn a_vendor_property_in_another_refusal_type_drops_nothing() {
        let mut patch = object(&["ex.org:a"]);
        let mut error = SetError::new(set::FORBIDDEN);
        error.properties = Some(vec!["ex.org:a".to_owned()]);
        assert!(!drop_refused_vendor_properties(
            &mut patch,
            &jmap_client::Error::Set(error)
        ));
        assert_eq!(patch, object(&["ex.org:a"]));
    }

    #[test]
    fn real_stalwarts_contact_size_refusal_is_one_for_size() {
        let error =
            jmap_client::Error::Set(SetError::new(set::INVALID_PROPERTIES).with_description(
                "Contact size 844872 exceeds the maximum allowed size of 524288 bytes.",
            ));
        assert!(is_refused_for_size(&error));
    }

    #[test]
    fn invalid_properties_naming_a_property_is_not_one_for_size() {
        let mut refusal = SetError::new(set::INVALID_PROPERTIES).with_description(
            "Contact size 844872 exceeds the maximum allowed size of 524288 bytes.",
        );
        refusal.properties = Some(vec!["name".into()]);
        assert!(!is_refused_for_size(&jmap_client::Error::Set(refusal)));
        let other = SetError::new(set::INVALID_PROPERTIES).with_description("bad name");
        assert!(!is_refused_for_size(&jmap_client::Error::Set(other)));
    }

    #[test]
    fn only_the_max_size_request_limit_problem_is_one_for_size() {
        let problem = |limit: &str| jmap_client::Error::Http {
            status: 400,
            problem: Some({
                let mut problem = RequestError::new("urn:ietf:params:jmap:error:limit");
                problem.extra.insert("limit".into(), json!(limit));
                problem
            }),
        };
        assert!(is_refused_for_size(&problem("maxSizeRequest")));
        assert!(!is_refused_for_size(&problem("maxCallsInRequest")));
        assert!(!is_refused_for_size(&jmap_client::Error::Http {
            status: 400,
            problem: None,
        }));
    }

    #[test]
    fn a_data_uri_measures_its_decoded_content() {
        assert_eq!(
            decoded_octets("data:image/jpeg;base64,aGVsbG8tcGhvdG8="),
            11
        );
        assert_eq!(decoded_octets("data:image/jpeg;base64,aGVsbG8="), 5);
        assert_eq!(decoded_octets("data:,hello"), 5);
        assert_eq!(decoded_octets("data:nothing"), 0);
    }

    #[test]
    fn a_too_large_photo_with_an_upper_case_scheme_is_blamed() {
        let photo = "aGVsbG8t".repeat(1000);
        let vcard = format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Vera\r\nPHOTO:data:image/jpeg;base64,{photo}\r\nEND:VCARD\r\n"
        );
        let mut card = vcard_to_card(&vcard).unwrap();
        for media in card.media.iter_mut().flat_map(BTreeMap::values_mut) {
            media.uri = media.uri.as_ref().map(|u| {
                u.replacen("data:", "DATA:", 1)
                    .replacen(";base64", ";BASE64", 1)
            });
        }
        let error = jmap_client::Error::Set(SetError::new(set::TOO_LARGE));
        assert!(matches!(
            refused(&card, error),
            SyncError::PhotoTooLarge {
                photo_octets: 6_000
            }
        ));
    }

    #[test]
    fn a_data_uri_in_upper_case_measures_its_decoded_content() {
        assert_eq!(decoded_octets("DATA:image/jpeg;BASE64,aGVsbG8="), 5);
        assert_eq!(decoded_octets("Data:image/jpeg;Base64,aGVsbG8="), 5);
    }

    #[test]
    fn a_data_uri_is_recognised_and_others_are_not() {
        assert!(is_data_uri("data:image/png;base64,aGVsbG8="));
        assert!(is_data_uri("DATA:,hello"));
        assert!(!is_data_uri("http://example.test/vera.jpg"));
        assert!(!is_data_uri("urn:uuid:1"));
    }

    #[test]
    fn a_base64_data_uri_decodes_to_its_media_type_and_bytes() {
        assert_eq!(
            decode_data_uri("data:image/png;base64,aGVsbG8="),
            Some(("image/png".to_owned(), b"hello".to_vec()))
        );
        assert_eq!(
            decode_data_uri("DATA:image/jpeg;BASE64,aGVsbG8="),
            Some(("image/jpeg".to_owned(), b"hello".to_vec())),
            "the base64 marker has no case"
        );
    }

    #[test]
    fn a_data_uri_with_no_base64_marker_does_not_decode() {
        assert_eq!(decode_data_uri("data:,hello"), None);
    }

    #[test]
    fn a_data_uri_with_no_media_type_does_not_decode() {
        assert_eq!(decode_data_uri("data:;base64,aGVsbG8="), None);
    }

    #[test]
    fn a_data_uri_with_invalid_base64_does_not_decode() {
        assert_eq!(decode_data_uri("data:image/png;base64,not-base64!"), None);
    }

    #[test]
    fn a_forbidden_error_with_a_size_sounding_description_is_not_one_for_size() {
        // Only `tooLarge` and a size-shaped `invalidProperties` are about size.
        // A `forbidden` refusal that happens to mention a size in its text is not.
        let error = jmap_client::Error::Set(SetError::new(set::FORBIDDEN).with_description(
            "Contact size 844872 exceeds the maximum allowed size of 524288 bytes.",
        ));
        assert!(!is_refused_for_size(&error));
    }

    #[test]
    fn exactly_half_the_card_in_photos_is_blamed_on_the_photo() {
        // `refused` blames the photo once inline photos are "at least half" the
        // card (see its doc comment); the boundary must round in that direction.
        const PREFIX: &str = "data:image/png;base64,";
        let mut media = BTreeMap::new();
        media.insert("m".to_owned(), Media::new(PREFIX).with_kind("photo"));
        let mut card = ContactCard::simple("b", "Vera", "vera@example.test");
        card.media = Some(media.clone());
        let card_octets_at_zero_payload = serde_json::to_vec(&card).unwrap().len();
        // Solve for a payload length N so that `uri.len() * 2 == card_octets`
        // exactly, given how N feeds back into the card's own serialized size.
        let payload_len = card_octets_at_zero_payload - 2 * PREFIX.len();
        let uri = format!("{PREFIX}{}", "A".repeat(payload_len));
        media.insert("m".to_owned(), Media::new(uri.clone()).with_kind("photo"));
        card.media = Some(media);
        let card_octets = serde_json::to_vec(&card).unwrap().len();
        assert_eq!(
            uri.len() * 2,
            card_octets,
            "test setup must hit the boundary exactly"
        );

        let error = jmap_client::Error::Set(SetError::new(set::TOO_LARGE));
        assert!(matches!(
            refused(&card, error),
            SyncError::PhotoTooLarge { .. }
        ));
    }

    #[test]
    fn an_all_hex_uid_the_wrong_length_is_not_an_eds_local_uid() {
        assert!(is_eds_local_uid("pas-id-0001"));
        assert!(is_eds_local_uid(&"a".repeat(40)));
        assert!(!is_eds_local_uid("deadbeef"), "8 hex digits, not 40");
        assert!(!is_eds_local_uid(
            "urn:uuid:12345678-1234-1234-1234-123456789012"
        ));
    }

    #[test]
    fn new_uid_is_a_v4_uuid_every_time() {
        // The version nibble and the variant nibble are fixed by masking the
        // random bytes first, then forcing the bits RFC 4122 states; every
        // other nibble stays whatever the random source gave it.
        for _ in 0..200 {
            let uid = new_uid();
            let b = uid.as_bytes();
            assert_eq!(uid.len(), 36, "{uid}");
            assert_eq!(b[8], b'-', "{uid}");
            assert_eq!(b[13], b'-', "{uid}");
            assert_eq!(b[14], b'4', "version nibble: {uid}");
            assert_eq!(b[18], b'-', "{uid}");
            assert!(
                matches!(b[19], b'8' | b'9' | b'a' | b'b'),
                "variant nibble: {uid}"
            );
            assert_eq!(b[23], b'-', "{uid}");
        }
    }

    #[test]
    fn a_card_that_already_states_a_file_as_keeps_it() {
        let mut name = Name::default();
        name.components = Some(vec![
            NameComponent::new(name_component_kind::SURNAME, "Doe"),
            NameComponent::new(name_component_kind::GIVEN, "Jane"),
        ]);
        name.extra.insert(
            "fileAs".to_owned(),
            Value::String("Custom Order".to_owned()),
        );
        let mut card = ContactCard::simple("b", "Jane Doe", "jane@example.test");
        card.name = Some(name);

        let result = default_file_as(&card);

        assert_eq!(
            result.name.unwrap().extra.get("fileAs"),
            Some(&Value::String("Custom Order".to_owned())),
            "a file-as the card already states must not be overwritten"
        );
    }

    #[test]
    fn a_group_card_with_no_file_as_gets_none_derived() {
        // Components that would give `derive_file_as` a result (surname and
        // given), so a bypassed group check would be caught here.
        let mut name = Name::default();
        name.components = Some(vec![
            NameComponent::new(name_component_kind::SURNAME, "Doe"),
            NameComponent::new(name_component_kind::GIVEN, "Everyone"),
        ]);
        let mut card = ContactCard::simple("b", "Everyone", "list@example.test");
        card.kind = Some("group".to_owned());
        card.name = Some(name);

        let result = default_file_as(&card);

        assert!(
            !result.name.unwrap().extra.contains_key("fileAs"),
            "card_to_vcard derives a group's own file-as; default_file_as must leave it alone"
        );
    }

    #[test]
    fn derive_file_as_reads_the_surname_and_given_components_by_kind() {
        let mut name = Name::default();
        name.components = Some(vec![
            NameComponent::new(name_component_kind::PREFIX, "Dr."),
            NameComponent::new(name_component_kind::SURNAME, "Doe"),
            NameComponent::new(name_component_kind::GIVEN, "Jane"),
        ]);

        assert_eq!(derive_file_as(&name).as_deref(), Some("Doe, Jane"));
    }

    #[test]
    fn derive_file_as_falls_back_to_splitting_full_on_whitespace() {
        let name = Name::new("Jane Doe");
        assert_eq!(derive_file_as(&name).as_deref(), Some("Doe, Jane"));
    }

    #[test]
    fn derive_file_as_gives_none_when_full_is_a_single_word() {
        // `full` is trimmed before the split, so trailing whitespace never
        // reaches `split_once`: a single word has no whitespace left to split on.
        let name = Name::new("John   ");
        assert_eq!(derive_file_as(&name), None);
    }

    #[test]
    fn upload_inline_photos_leaves_a_key_that_is_not_a_media_uri_alone() {
        let server = jmap_mock::MockServer::builder().start();
        let client =
            jmap_client::Client::connect(server.origin(), jmap_client::Credentials::none())
                .unwrap();
        let account_id = server.account_id();

        let data_uri = "data:image/png;base64,aGVsbG8=";
        let mut patch = Map::new();
        patch.insert(
            "media/m1/uri".to_owned(),
            Value::String(data_uri.to_owned()),
        );
        // Starts with "media/" but does not end with "/uri": not an inline
        // photo entry, even though its value also looks like a data URI.
        patch.insert(
            "media/m2/mediaType".to_owned(),
            Value::String(data_uri.to_owned()),
        );

        upload_inline_photos(&client, &account_id, &mut patch);

        assert_eq!(
            patch.get("media/m2/mediaType"),
            Some(&Value::String(data_uri.to_owned())),
            "a key not ending in /uri must stay untouched: {patch:?}"
        );
        assert_eq!(
            patch.get("media/m1/uri"),
            Some(&Value::Null),
            "the real inline photo is cleared and replaced with a blobId: {patch:?}"
        );
        assert!(patch.contains_key("media/m1/blobId"));
    }
}
