// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `/get` and `/set` for the shareable collections `AddressBook` (RFC 9610 §2)
//! and `Calendar` (draft-ietf-jmap-calendars §4).

use std::collections::BTreeMap;

use jmap_proto::Id;
use jmap_proto::calendars::{Calendar, CalendarRights};
use jmap_proto::contacts::{AddressBook, AddressBookRights};
use jmap_proto::error::{self, MethodError, SetError};
use jmap_proto::methods::{GetRequest, SetRequest, SetResponse};
use jmap_proto::principals::share_notification_object_type;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::dispatch::{account_mut, parse_arguments, to_result};
use crate::setops::{simple_set_with_validation, store_get};
use crate::state::{AccountState, ServerState, Store};

/// A collection type that an owner can share with other principals.
pub(crate) trait SharedCollection: Clone + Serialize + DeserializeOwned {
    type Rights: Clone + PartialEq + Serialize;
    /// The object name in error descriptions.
    const NOUN: &'static str;
    /// The `objectType` of the `ShareNotification` that a `shareWith` change records.
    const SHARE_TYPE: &'static str;

    fn store(account: &AccountState) -> &Store<Self>;
    fn store_mut(account: &mut AccountState) -> &mut Store<Self>;
    fn id_mut(&mut self) -> &mut Option<Id>;
    fn name(&self) -> &str;
    fn is_subscribed_mut(&mut self) -> &mut Option<bool>;
    fn share_with(&self) -> Option<&BTreeMap<Id, Self::Rights>>;
    fn my_rights(&self) -> Option<&Self::Rights>;
    fn set_my_rights(&mut self, rights: Self::Rights);
    /// Every owner right except `mayShare`.
    fn owner_rights_without_share() -> Self::Rights;
    fn may_read(rights: &Self::Rights) -> bool;
    fn may_write(rights: &Self::Rights) -> bool;
    fn may_delete(rights: &Self::Rights) -> bool;
    /// Check rights beyond the owner rule, which [`validate_share_with`] does.
    fn validate_rights(rights: &Self::Rights) -> Result<(), SetError>;

    fn rights_for(&self, principal: &Id) -> Option<Self::Rights> {
        self.share_with()?.get(principal).cloned()
    }
}

impl SharedCollection for Calendar {
    type Rights = CalendarRights;
    const NOUN: &'static str = "calendar";
    const SHARE_TYPE: &'static str = share_notification_object_type::CALENDAR;

    fn store(account: &AccountState) -> &Store<Self> {
        &account.calendars
    }
    fn store_mut(account: &mut AccountState) -> &mut Store<Self> {
        &mut account.calendars
    }
    fn id_mut(&mut self) -> &mut Option<Id> {
        &mut self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn is_subscribed_mut(&mut self) -> &mut Option<bool> {
        &mut self.is_subscribed
    }
    fn share_with(&self) -> Option<&BTreeMap<Id, CalendarRights>> {
        self.share_with.as_ref()
    }
    fn my_rights(&self) -> Option<&CalendarRights> {
        self.my_rights.as_ref()
    }
    fn set_my_rights(&mut self, rights: CalendarRights) {
        self.my_rights = Some(rights);
    }
    fn owner_rights_without_share() -> CalendarRights {
        CalendarRights::default()
            .with_may_read_free_busy(true)
            .with_may_read_items(true)
            .with_may_write_all(true)
            .with_may_write_own(true)
            .with_may_update_private(true)
            .with_may_rsvp(true)
            .with_may_delete(true)
            .with_may_share(false)
    }
    fn may_read(rights: &CalendarRights) -> bool {
        rights.may_read_items == Some(true)
    }
    fn may_write(rights: &CalendarRights) -> bool {
        rights.is_writable()
    }
    fn may_delete(rights: &CalendarRights) -> bool {
        rights.may_delete.unwrap_or(false)
    }
    fn validate_rights(_rights: &CalendarRights) -> Result<(), SetError> {
        Ok(())
    }
}

impl SharedCollection for AddressBook {
    type Rights = AddressBookRights;
    const NOUN: &'static str = "address book";
    const SHARE_TYPE: &'static str = share_notification_object_type::ADDRESS_BOOK;

    fn store(account: &AccountState) -> &Store<Self> {
        &account.address_books
    }
    fn store_mut(account: &mut AccountState) -> &mut Store<Self> {
        &mut account.address_books
    }
    fn id_mut(&mut self) -> &mut Option<Id> {
        &mut self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn is_subscribed_mut(&mut self) -> &mut Option<bool> {
        &mut self.is_subscribed
    }
    fn share_with(&self) -> Option<&BTreeMap<Id, AddressBookRights>> {
        self.share_with.as_ref()
    }
    fn my_rights(&self) -> Option<&AddressBookRights> {
        self.my_rights.as_ref()
    }
    fn set_my_rights(&mut self, rights: AddressBookRights) {
        self.my_rights = Some(rights);
    }
    fn owner_rights_without_share() -> AddressBookRights {
        AddressBookRights::default()
            .with_may_read(true)
            .with_may_write(true)
            .with_may_delete(true)
            .with_may_share(false)
    }
    fn may_read(rights: &AddressBookRights) -> bool {
        rights.may_read != Some(false)
    }
    fn may_write(rights: &AddressBookRights) -> bool {
        rights.is_writable()
    }
    fn may_delete(rights: &AddressBookRights) -> bool {
        rights.may_delete.unwrap_or(false)
    }
    /// RFC 9610 §2 defines no other permission.
    fn validate_rights(rights: &AddressBookRights) -> Result<(), SetError> {
        match rights.extra.keys().next() {
            Some(invalid_name) => Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description(format!("Invalid permission \"{invalid_name}\"."))
                .with_properties(["shareWith"])),
            None => Ok(()),
        }
    }
}

/// Reject the account owner in `shareWith` (RFC 9670 §4) and rights that `T` does not define.
fn validate_share_with<T: SharedCollection>(
    share_with: Option<&BTreeMap<Id, T::Rights>>,
    owner_principal_id: Option<&Id>,
) -> Result<(), SetError> {
    for (principal_id, rights) in share_with.into_iter().flatten() {
        if Some(principal_id) == owner_principal_id {
            return Err(SetError::new(error::set::INVALID_PROPERTIES)
                .with_description("The account owner principal MUST NOT be in shareWith")
                .with_properties(["shareWith"]));
        }
        T::validate_rights(rights)?;
    }
    Ok(())
}

/// `None` means owner view. A foreign caller sees only what is shared with it, or `forbidden`.
pub(crate) fn collection_get<T: SharedCollection>(
    state: &mut ServerState,
    arguments: Value,
    caller: Option<&Id>,
) -> Result<Value, MethodError> {
    let request: GetRequest = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;
    let store = T::store(account);
    let foreign =
        caller.filter(|caller| account.current_user_principal_id.as_ref() != Some(caller));
    let Some(caller) = foreign else {
        return store_get(store, request, |collection| Some(collection.clone()));
    };
    if !store
        .iter()
        .any(|(_, collection)| collection.rights_for(caller).is_some())
    {
        return Err(MethodError::new(error::method::FORBIDDEN)
            .with_description(format!("no {} in this account is shared with you", T::NOUN)));
    }
    store_get(store, request, |collection| {
        let rights = collection.rights_for(caller).filter(T::may_read)?;
        let mut visible = collection.clone();
        visible.set_my_rights(rights);
        Some(visible)
    })
}

/// `/set` of a collection. A create needs a non-empty `name` and no `id`.
/// `validate_destroy` and `after` add the type's own destroy rules.
pub(crate) fn collection_set<T: SharedCollection>(
    state: &mut ServerState,
    mut request: SetRequest<T>,
    caller: Option<&Id>,
    mut validate_destroy: impl FnMut(&Id, &T) -> Result<(), SetError>,
    after: impl FnOnce(&mut AccountState, &SetResponse<T>),
) -> Result<Value, MethodError> {
    let default_unsubscribed = state.new_collections_default_unsubscribed;
    let terse_collection_create = state.terse_collection_create;
    let id_omitting_collection_create = state.id_omitting_collection_create;
    let reject_collection_create = state.reject_collection_create;
    let not_shareable = state.created_collections_not_shareable;
    let account_id = request.account_id.clone();
    let account = account_mut(state, &account_id)?;
    let foreign =
        caller.filter(|caller| account.current_user_principal_id.as_ref() != Some(caller));

    let no_access = || {
        SetError::new(error::set::FORBIDDEN)
            .with_description(format!("you do not have write access to this {}", T::NOUN))
    };
    let mut forbidden_created: BTreeMap<String, SetError> = BTreeMap::new();
    let mut forbidden_updated: BTreeMap<Id, SetError> = BTreeMap::new();
    let mut forbidden_destroyed: BTreeMap<Id, SetError> = BTreeMap::new();
    if let Some(caller) = foreign {
        let store = T::store(account);
        let allows = |id: &Id, may: fn(&T::Rights) -> bool| {
            store
                .get(id)
                .is_none_or(|collection| collection.rights_for(caller).is_some_and(|r| may(&r)))
        };
        for creation_id in request.create.take().unwrap_or_default().into_keys() {
            forbidden_created.insert(creation_id, no_access());
        }
        if let Some(update) = request.update.take() {
            let (allowed, refused): (BTreeMap<_, _>, BTreeMap<_, _>) = update
                .into_iter()
                .partition(|(id, _)| allows(id, T::may_write));
            forbidden_updated.extend(refused.into_keys().map(|id| (id, no_access())));
            request.update = (!allowed.is_empty()).then_some(allowed);
        }
        if let Some(destroy) = request.destroy.take() {
            let (allowed, refused): (Vec<_>, Vec<_>) = destroy
                .into_iter()
                .partition(|id| allows(id, T::may_delete));
            forbidden_destroyed.extend(refused.into_iter().map(|id| (id, no_access())));
            request.destroy = (!allowed.is_empty()).then_some(allowed);
        }
    }

    // Keep pre-update `shareWith` values for `ShareNotification` comparisons.
    let store = T::store(account);
    let old_share_with: BTreeMap<Id, Option<BTreeMap<Id, T::Rights>>> = request
        .update
        .iter()
        .flatten()
        .filter_map(|(id, _)| {
            let collection = store.get(id)?;
            Some((id.clone(), collection.share_with().cloned()))
        })
        .collect();

    let owner = account.current_user_principal_id.clone();
    let mut response = simple_set_with_validation(
        T::store_mut(account),
        request,
        |id, collection| {
            if collection.id_mut().is_some() {
                return Err(
                    SetError::new(error::set::INVALID_PROPERTIES).with_description(
                        "id is set by the server and must not be given in a create",
                    ),
                );
            }
            if collection.name().is_empty() {
                return Err(SetError::new(error::set::INVALID_PROPERTIES)
                    .with_description("name must not be empty"));
            }
            validate_share_with::<T>(collection.share_with(), owner.as_ref())?;
            if reject_collection_create {
                return Err(
                    SetError::new(error::set::FORBIDDEN).with_description(format!(
                        "this mock is configured to refuse {} creates",
                        T::NOUN
                    )),
                );
            }
            *collection.id_mut() = Some(id.clone());
            if not_shareable {
                collection.set_my_rights(T::owner_rights_without_share());
            }
            let is_subscribed = collection.is_subscribed_mut();
            if default_unsubscribed && *is_subscribed != Some(true) {
                *is_subscribed = Some(false);
            }
            Ok(())
        },
        |_id, _before, patched| validate_share_with::<T>(patched.share_with(), owner.as_ref()),
        |id, collection| {
            // `shareWith` has the rights of a foreign caller.
            let rights = collection.my_rights().filter(|_| foreign.is_none());
            if rights.is_some_and(|rights| !T::may_delete(rights)) {
                return Err(no_access());
            }
            validate_destroy(id, collection)
        },
    )?;
    merge(&mut response.not_created, forbidden_created);
    merge(&mut response.not_updated, forbidden_updated);
    merge(&mut response.not_destroyed, forbidden_destroyed);
    after(account, &response);

    let mut share_changed = false;
    for id in response.updated.iter().flat_map(BTreeMap::keys) {
        let new_share_with = T::store(account)
            .get(id)
            .and_then(|collection| collection.share_with().cloned());
        share_changed |= old_share_with.get(id).and_then(Option::as_ref) != new_share_with.as_ref();
        crate::principals::record_share_changes(
            account,
            T::SHARE_TYPE,
            id,
            &account_id,
            old_share_with.get(id).and_then(Option::as_ref),
            new_share_with.as_ref(),
        );
    }

    if share_changed && account.listed_only_when_shared {
        state.session_state += 1;
    }

    let mut result = to_result(&response)?;
    // RFC 8620 §5.3 terse mode strips only client-supplied `name`.
    // The id-omitting mode copies a server that leaves out the required `id`.
    let strip = [
        (terse_collection_create, "name"),
        (id_omitting_collection_create, "id"),
    ];
    for (enabled, key) in strip {
        let created = result.get_mut("created").and_then(Value::as_object_mut);
        if let (true, Some(created)) = (enabled, created) {
            for object in created.values_mut().filter_map(Value::as_object_mut) {
                object.remove(key);
            }
        }
    }
    Ok(result)
}

fn merge<K: Ord, V>(target: &mut Option<BTreeMap<K, V>>, extra: BTreeMap<K, V>) {
    if !extra.is_empty() {
        target.get_or_insert_default().extend(extra);
    }
}

/// How a caller accesses items (`ContactCard`, `CalendarEvent`) in an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ItemAccess {
    /// Account owner, or an anonymous caller on an account that is always listed.
    Owner,
    /// A specific non-owner principal (bearer identity, or the personal account's
    /// principal when an anonymous caller reaches a `listed_only_when_shared` account).
    Foreign(Id),
    /// An anonymous caller on a `listed_only_when_shared` account when no personal
    /// account names a `current_user_principal_id`.
    AnyGrantee,
}

impl ItemAccess {
    /// Resolves item-level access for `caller` on `account_id`.
    ///
    /// Returns `accountNotFound` when `account_id` is a `listed_only_when_shared`
    /// account that currently shares no collection and the caller is not its owner,
    /// matching the session document (which omits that account) and real servers.
    pub(crate) fn for_account(
        state: &ServerState,
        account_id: &Id,
        caller: Option<&Id>,
    ) -> Result<Self, MethodError> {
        let account = state
            .account(account_id)
            .ok_or_else(|| MethodError::new(error::method::ACCOUNT_NOT_FOUND))?;
        let access = match caller {
            Some(principal) if account.current_user_principal_id.as_ref() == Some(principal) => {
                Self::Owner
            }
            Some(principal) => Self::Foreign(principal.clone()),
            None if !account.listed_only_when_shared => Self::Owner,
            None => state
                .accounts
                .values()
                .find_map(|other| {
                    other
                        .is_personal
                        .then_some(other.current_user_principal_id.as_ref())
                        .flatten()
                })
                .filter(|principal| account.current_user_principal_id.as_ref() != Some(*principal))
                .cloned()
                .map_or(Self::AnyGrantee, Self::Foreign),
        };
        if access != Self::Owner
            && account.listed_only_when_shared
            && !account.shares_a_collection()
        {
            return Err(MethodError::new(error::method::ACCOUNT_NOT_FOUND));
        }
        Ok(access)
    }

    pub(crate) fn is_owner(&self) -> bool {
        matches!(self, Self::Owner)
    }

    /// Whether `collection` grants a right matching `predicate` to this caller.
    pub(crate) fn collection_allows<T: SharedCollection>(
        &self,
        collection: &T,
        predicate: impl Fn(&T::Rights) -> bool,
    ) -> bool {
        match self {
            Self::Owner => true,
            Self::Foreign(principal) => collection
                .rights_for(principal)
                .is_some_and(|r| predicate(&r)),
            Self::AnyGrantee => collection
                .share_with()
                .is_some_and(|grants| grants.values().any(predicate)),
        }
    }
}
