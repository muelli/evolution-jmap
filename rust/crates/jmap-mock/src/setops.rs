// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared `/get`, `/set` and `/changes` helpers for [`Store`]-backed JMAP types.
//! Use these helpers when store-level create, update, and destroy logic is enough.

use std::collections::BTreeMap;

use jmap_proto::error::{self, MethodError, SetError};
use jmap_proto::methods::{GetRequest, GetResponse, SetRequest, SetResponse};
use jmap_proto::{Id, State};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::dispatch::{account_mut, parse_arguments, to_result};
use crate::patch::apply_patch;
use crate::state::{AccountState, ServerState, Store};

/// Collect `ids` (every object when `None`). `visible` hides or reshapes an object.
/// A hidden or missing id goes to `notFound`.
pub(crate) fn collect_get<T, U>(
    store: &Store<T>,
    ids: Option<&[Id]>,
    mut visible: impl FnMut(&T) -> Option<U>,
) -> (Vec<U>, Vec<Id>) {
    let mut list = Vec::new();
    let mut not_found = Vec::new();
    match ids {
        None => list.extend(store.iter().filter_map(|(_, object)| visible(object))),
        Some(ids) => {
            for id in ids {
                match store.get(id).and_then(&mut visible) {
                    Some(object) => list.push(object),
                    None => not_found.push(id.clone()),
                }
            }
        }
    }
    (list, not_found)
}

/// Serve `/get` from `store` through [`collect_get`].
pub(crate) fn store_get<T, U: Serialize>(
    store: &Store<T>,
    request: GetRequest,
    visible: impl FnMut(&T) -> Option<U>,
) -> Result<Value, MethodError> {
    let (list, not_found) = collect_get(store, request.ids.as_deref(), visible);
    to_result(&GetResponse::new(request.account_id, store.state(), list).with_not_found(not_found))
}

/// Serve `/get` of every object in the store that `select` picks.
pub(crate) fn plain_get<T: Clone + Serialize>(
    state: &mut ServerState,
    arguments: Value,
    select: fn(&AccountState) -> &Store<T>,
) -> Result<Value, MethodError> {
    let request: GetRequest = parse_arguments(arguments)?;
    let account = account_mut(state, &request.account_id)?;
    store_get(select(account), request, |object| Some(object.clone()))
}

/// Serve `/get` of notifications that belong to `viewer`.
pub(crate) fn recipient_get<T: Clone + Serialize>(
    store: &Store<(Id, T)>,
    request: GetRequest,
    viewer: Option<&Id>,
) -> Result<Value, MethodError> {
    store_get(store, request, |(recipient, notification)| {
        (Some(recipient) == viewer).then(|| notification.clone())
    })
}

/// Serve `/set` of server-created notifications: `viewer` can only destroy its own.
pub(crate) fn recipient_set<T>(
    store: &mut Store<(Id, T)>,
    request: SetRequest<T>,
    viewer: Option<&Id>,
    type_name: &str,
) -> Result<Value, MethodError>
where
    T: Serialize,
{
    let old_state = store.state();
    check_if_in_state(request.if_in_state.as_ref(), &old_state)?;
    let mut outcome = SetOutcome::<T>::default();
    for creation_id in request.create.unwrap_or_default().into_keys() {
        let description = format!("{type_name} objects are server-created");
        let set_error = SetError::new(error::set::FORBIDDEN).with_description(description);
        outcome.not_created.insert(creation_id, set_error);
    }
    for id in request.update.unwrap_or_default().into_keys() {
        let description = format!("{type_name} objects cannot be updated");
        let set_error = SetError::new(error::set::FORBIDDEN).with_description(description);
        outcome.not_updated.insert(id, set_error);
    }
    store.transaction(|txn| {
        for id in request.destroy.unwrap_or_default() {
            let visible = txn
                .get(&id)
                .is_some_and(|(recipient, _)| Some(recipient) == viewer);
            if visible && txn.destroy(&id) {
                outcome.destroyed.push(id);
            } else {
                outcome
                    .not_destroyed
                    .insert(id, SetError::new(error::set::NOT_FOUND));
            }
        }
    });
    to_result(&outcome.into_response(request.account_id, old_state, store.state()))
}

/// Fail with `stateMismatch` when `ifInState` is given and is not `current`.
pub(crate) fn check_if_in_state(
    if_in_state: Option<&State>,
    current: &State,
) -> Result<(), MethodError> {
    if if_in_state.is_some_and(|expected| expected != current) {
        return Err(MethodError::new(error::method::STATE_MISMATCH));
    }
    Ok(())
}

/// Apply the PatchObject `patch` to a copy of `existing`. The outer error is `serverFail`.
pub(crate) fn patched<T>(existing: &T, patch: &Value) -> Result<Result<T, SetError>, MethodError>
where
    T: Serialize + DeserializeOwned,
{
    let Some(patch_map) = patch.as_object() else {
        return Ok(Err(SetError::new(error::set::INVALID_PATCH)));
    };
    let mut value = serde_json::to_value(existing).map_err(|e| {
        MethodError::new(error::method::SERVER_FAIL).with_description(e.to_string())
    })?;
    Ok(apply_patch(&mut value, patch_map)
        .map_err(|message| SetError::new(error::set::INVALID_PATCH).with_description(message))
        .and_then(|()| {
            serde_json::from_value::<T>(value).map_err(|e| {
                SetError::new(error::set::INVALID_PATCH).with_description(e.to_string())
            })
        }))
}

/// The result maps of a `/set`. An empty map stays off the wire.
pub(crate) struct SetOutcome<T> {
    pub(crate) created: BTreeMap<String, T>,
    pub(crate) updated: BTreeMap<Id, Option<T>>,
    pub(crate) destroyed: Vec<Id>,
    pub(crate) not_created: BTreeMap<String, SetError>,
    pub(crate) not_updated: BTreeMap<Id, SetError>,
    pub(crate) not_destroyed: BTreeMap<Id, SetError>,
}

impl<T> Default for SetOutcome<T> {
    fn default() -> Self {
        Self {
            created: BTreeMap::new(),
            updated: BTreeMap::new(),
            destroyed: Vec::new(),
            not_created: BTreeMap::new(),
            not_updated: BTreeMap::new(),
            not_destroyed: BTreeMap::new(),
        }
    }
}

impl<T> SetOutcome<T> {
    pub(crate) fn into_response(
        self,
        account_id: Id,
        old_state: State,
        new_state: State,
    ) -> SetResponse<T> {
        let mut response = SetResponse::new(account_id, new_state).with_old_state(old_state);
        response.created = (!self.created.is_empty()).then_some(self.created);
        response.updated = (!self.updated.is_empty()).then_some(self.updated);
        response.destroyed = (!self.destroyed.is_empty()).then_some(self.destroyed);
        response.not_created = (!self.not_created.is_empty()).then_some(self.not_created);
        response.not_updated = (!self.not_updated.is_empty()).then_some(self.not_updated);
        response.not_destroyed = (!self.not_destroyed.is_empty()).then_some(self.not_destroyed);
        response
    }
}

/// Serve `/changes` from the store log, as RFC 8620 §5.2 defines.
///
/// Report each id in at most one list.
/// Hide objects that were created and destroyed in the same served window.
///
/// Apply `page_size` and client `maxChanges` at transition boundaries.
/// Keep the returned `newState` reusable.
///
/// `unrecognized_state_is_invalid_arguments` selects parse error mapping for
/// `sinceState`: RFC-style `cannotCalculateChanges` or Stalwart-style
/// `invalidArguments`.
pub(crate) fn store_changes<T>(
    store: &Store<T>,
    request: jmap_proto::methods::ChangesRequest,
    page_size: Option<u64>,
    unrecognized_state_is_invalid_arguments: bool,
) -> Result<jmap_proto::methods::ChangesResponse, MethodError> {
    let since: u64 = request.since_state.as_str().parse().map_err(|_| {
        if unrecognized_state_is_invalid_arguments {
            MethodError::new(error::method::INVALID_ARGUMENTS)
                .with_description("invalid JMAP State")
        } else {
            MethodError::new("cannotCalculateChanges")
                .with_description("sinceState was not issued by this server")
        }
    })?;
    let cap = [page_size, request.max_changes].into_iter().flatten().min();
    let (window_end, has_more_changes) = window(store, since, cap);

    #[derive(Default)]
    struct Disposition {
        created: bool,
        updated: bool,
        destroyed: bool,
    }
    let mut by_id: BTreeMap<Id, Disposition> = BTreeMap::new();
    for change in store
        .changes_since(since)
        .filter(|change| change.state <= window_end)
    {
        let disposition = by_id.entry(change.id.clone()).or_default();
        match change.kind {
            crate::state::ChangeKind::Created => disposition.created = true,
            crate::state::ChangeKind::Updated => disposition.updated = true,
            crate::state::ChangeKind::Destroyed => disposition.destroyed = true,
        }
    }

    let mut created = Vec::new();
    let mut updated = Vec::new();
    let mut destroyed = Vec::new();
    for (id, disposition) in by_id {
        match (disposition.created, disposition.destroyed) {
            (true, true) => {} // never visible to this client
            (true, false) => created.push(id),
            (false, true) => destroyed.push(id),
            (false, false) if disposition.updated => updated.push(id),
            (false, false) => {}
        }
    }

    Ok(jmap_proto::methods::ChangesResponse::new(
        request.account_id,
        request.since_state,
        jmap_proto::State::new(window_end.to_string()),
    )
    .with_created(created)
    .with_updated(updated)
    .with_destroyed(destroyed)
    .has_more_changes(has_more_changes))
}

/// Return the last included state and whether more changes remain.
///
/// Grow windows by whole transitions.
/// Always include the first transition, so tiny caps still advance `sinceState`.
fn window<T>(store: &Store<T>, since: u64, cap: Option<u64>) -> (u64, bool) {
    let Some(cap) = cap else {
        return (store.state_counter(), false);
    };

    // Keep one entry per transition state with its changed object count.
    let mut transitions: Vec<(u64, u64)> = Vec::new();
    for change in store.changes_since(since) {
        match transitions.last_mut() {
            Some((state, count)) if *state == change.state => *count += 1,
            _ => transitions.push((change.state, 1)),
        }
    }

    let mut end = store.state_counter();
    let mut taken: u64 = 0;
    for (index, (state, count)) in transitions.iter().enumerate() {
        if index > 0 && taken + count > cap {
            return (transitions[index - 1].0, true);
        }
        taken += count;
        end = *state;
    }
    (end, false)
}

/// Apply `/set` to `store`.
///
/// `prepare` validates each create and can stamp server-set properties with
/// the allocated id.
/// Accept update and destroy entries as-is.
///
/// Use [`simple_set_with_validation`] when update or destroy need checks.
#[allow(dead_code)]
pub(crate) fn simple_set<T>(
    store: &mut Store<T>,
    request: SetRequest<T>,
    prepare: impl FnMut(&Id, &mut T) -> Result<(), SetError>,
) -> Result<SetResponse<T>, MethodError>
where
    T: Clone + serde::Serialize + serde::de::DeserializeOwned,
{
    simple_set_with_validation(store, request, prepare, |_, _, _| Ok(()), |_, _| Ok(()))
}

/// Run [`simple_set`] with update and destroy validation before mutation.
pub(crate) fn simple_set_with_validation<T>(
    store: &mut Store<T>,
    request: SetRequest<T>,
    mut prepare: impl FnMut(&Id, &mut T) -> Result<(), SetError>,
    mut validate_update: impl FnMut(&Id, &T, &T) -> Result<(), SetError>,
    mut validate_destroy: impl FnMut(&Id, &T) -> Result<(), SetError>,
) -> Result<SetResponse<T>, MethodError>
where
    T: Clone + serde::Serialize + serde::de::DeserializeOwned,
{
    let old_state = store.state();
    check_if_in_state(request.if_in_state.as_ref(), &old_state)?;
    let mut outcome = SetOutcome::default();
    let mut to_create: Vec<(Id, T)> = Vec::new();
    for (creation_id, mut object) in request.create.unwrap_or_default() {
        let id = store.alloc_id();
        match prepare(&id, &mut object) {
            Ok(()) => {
                outcome.created.insert(creation_id, object.clone());
                to_create.push((id, object));
            }
            Err(set_error) => {
                outcome.not_created.insert(creation_id, set_error);
            }
        }
    }

    let mut to_update: Vec<(Id, T)> = Vec::new();
    for (id, patch) in request.update.unwrap_or_default() {
        let Some(existing) = store.get(&id) else {
            outcome
                .not_updated
                .insert(id, SetError::new(error::set::NOT_FOUND));
            continue;
        };
        let outcome_of_patch = patched(existing, &patch)?.and_then(|patched| {
            validate_update(&id, existing, &patched)?;
            Ok(patched)
        });
        match outcome_of_patch {
            Ok(patched) => to_update.push((id, patched)),
            Err(set_error) => {
                outcome.not_updated.insert(id, set_error);
            }
        }
    }

    store.transaction(|transaction| {
        for (id, object) in to_create {
            transaction.create(id, object);
        }
        for (id, object) in to_update {
            transaction.update(&id, object);
            outcome.updated.insert(id, None);
        }
        for id in request.destroy.unwrap_or_default() {
            match transaction.get(&id) {
                None => {
                    outcome
                        .not_destroyed
                        .insert(id, SetError::new(error::set::NOT_FOUND));
                }
                Some(existing) => match validate_destroy(&id, existing) {
                    Ok(()) => {
                        transaction.destroy(&id);
                        outcome.destroyed.push(id);
                    }
                    Err(set_error) => {
                        outcome.not_destroyed.insert(id, set_error);
                    }
                },
            }
        }
    });

    Ok(outcome.into_response(request.account_id, old_state, store.state()))
}

#[cfg(test)]
mod tests {
    use super::simple_set_with_validation;
    use crate::state::Store;
    use jmap_proto::error;
    use jmap_proto::methods::SetRequest;
    use serde_json::Value;

    #[test]
    fn simple_set_with_validation_rejects_stale_if_in_state() {
        let mut store: Store<Value> = Store::new("obj-");

        let response = simple_set_with_validation(
            &mut store,
            SetRequest::new("account").if_in_state("stale-state"),
            |_, _| Ok(()),
            |_, _, _| Ok(()),
            |_, _| Ok(()),
        );

        let error = response.expect_err("stale ifInState should fail");
        assert_eq!(error.error_type, error::method::STATE_MISMATCH);
    }

    #[test]
    fn simple_set_with_validation_accepts_matching_if_in_state() {
        let mut store: Store<Value> = Store::new("obj-");
        let current_state = store.state();

        let response = simple_set_with_validation(
            &mut store,
            SetRequest::new("account").if_in_state(current_state.clone()),
            |_, _| Ok(()),
            |_, _, _| Ok(()),
            |_, _| Ok(()),
        )
        .expect("matching ifInState should succeed");

        assert_eq!(response.old_state, Some(current_state.clone()));
        assert_eq!(response.new_state, Some(current_state));
    }

    #[test]
    fn simple_set_with_validation_omits_empty_updated_and_destroyed() {
        let mut store: Store<Value> = Store::new("obj-");

        let response = simple_set_with_validation(
            &mut store,
            SetRequest::new("account"),
            |_, _| Ok(()),
            |_, _, _| Ok(()),
            |_, _| Ok(()),
        )
        .expect("no-op set should succeed");

        assert_eq!(response.updated, None);
        assert_eq!(response.destroyed, None);
        assert_eq!(response.not_created, None);
        assert_eq!(response.not_updated, None);
        assert_eq!(response.not_destroyed, None);
    }
}
