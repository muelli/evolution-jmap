// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

//! The synchronisation steps that `jmap-book-sync` and `jmap-cal-sync` share.
//!
//! Both crates sync one collection (an address book or a calendar) of one object
//! type for an EDS meta backend. They differ in the object type, its conversion
//! and their own rules (photo size, iTIP). An [`ObjectKind`] names the object
//! type, and the functions here do the steps that are the same for both.

pub mod edit_base;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;

use jmap_client::ChangeSet;
use jmap_proto::methods::GetResponse;
#[cfg(test)]
use jmap_proto::methods::InvalidObject;
use jmap_proto::{Id, State};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// One JMAP object type that a meta backend syncs, and its patch functions.
pub trait ObjectKind {
    /// The JMAP object.
    type Object;
    /// The JMAP type name, for example `ContactCard`.
    const TYPE: &'static str;
    /// The object in log messages, for example `card`.
    const NOUN: &'static str;
    /// The object with its indefinite article, for example `a card`.
    const A_NOUN: &'static str;
    /// The property that files the object in its collection, for example `addressBookIds`.
    const MEMBERSHIP: &'static str;

    fn id(object: &Self::Object) -> Option<&Id>;
    fn membership(object: &Self::Object) -> Option<&BTreeMap<Id, bool>>;
    /// The PatchObject from `current` to `edited`.
    fn diff(current: &Self::Object, edited: &Self::Object) -> Map<String, Value>;
    /// [`ObjectKind::diff`] without the parts that [`ObjectKind::complete`] adds.
    fn diff_properties(current: &Self::Object, edited: &Self::Object) -> Map<String, Value> {
        Self::diff(current, edited)
    }
    /// Adds to `patch` what the properties in it need, for example the time zones they name.
    fn complete(_patch: &mut Map<String, Value>, _current: &Self::Object, _edited: &Self::Object) {}
    /// The part of `object` that the patch entry `path` with `value` changes.
    ///
    /// Two patch entries conflict when the unit of one starts with the unit of
    /// the other (as JSON pointer segments). The default is the top-level
    /// property. A kind can name an entry of a keyed map, so that edits of two
    /// different entries do not conflict.
    fn unit(path: &str, _value: &Value, _object: &Self::Object) -> String {
        property(path).to_owned()
    }
    /// The entries that the user changed after `base`, with the keys of `base`.
    ///
    /// Only the units of the entries count. A unit with no entry from the server
    /// copy to `edited` has no effect.
    fn edits(base: &Self::Object, edited: &Self::Object) -> Map<String, Value> {
        Self::diff_properties(base, edited)
    }

    /// [`ObjectKind::diff`] limited to the units that differ between `base` and
    /// `edited`, without the units in `kept`.
    ///
    /// `base` is the copy that the user edited. A unit that only a different
    /// client changed keeps the server's value.
    fn diff_since_except(
        base: &Self::Object,
        current: &Self::Object,
        edited: &Self::Object,
        kept: &BTreeSet<String>,
    ) -> Map<String, Value> {
        let mut patch = touched_entries::<Self>(base, current, edited);
        patch.retain(|path, value| {
            let unit = Self::unit(path, value, current);
            !kept.iter().any(|other| overlaps(other, &unit))
        });
        Self::complete(&mut patch, current, edited);
        patch
    }
    /// The units that the user and a different client both changed after
    /// `base`, to different values.
    ///
    /// This reads the entries before [`ObjectKind::complete`]. That can join them
    /// into one entry, which also covers what only a different client changed.
    fn conflicts(
        base: &Self::Object,
        current: &Self::Object,
        edited: &Self::Object,
    ) -> BTreeSet<String> {
        let remote = units::<Self>(&Self::diff_properties(current, base), current);
        touched_entries::<Self>(base, current, edited)
            .iter()
            .map(|(path, value)| Self::unit(path, value, current))
            .filter(|unit| remote.iter().any(|theirs| overlaps(theirs, unit)))
            .collect()
    }
}

/// The entries from `current` to `edited` for the units that differ between
/// `base` and `edited`.
fn touched_entries<K: ObjectKind + ?Sized>(
    base: &K::Object,
    current: &K::Object,
    edited: &K::Object,
) -> Map<String, Value> {
    let touched = units::<K>(&K::edits(base, edited), base);
    let mut patch = K::diff_properties(current, edited);
    patch.retain(|path, value| {
        let unit = K::unit(path, value, current);
        touched.iter().any(|other| overlaps(other, &unit))
    });
    patch
}

/// The units of the entries of `patch`, a patch against `object`.
fn units<K: ObjectKind + ?Sized>(patch: &Map<String, Value>, object: &K::Object) -> Vec<String> {
    patch
        .iter()
        .map(|(path, value)| K::unit(path, value, object))
        .collect()
}

/// Whether one unit holds the other: they are equal, or one is a pointer prefix of the other.
pub fn overlaps(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long.strip_prefix(short)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Replaces the entries of the set `property` in `patch` with the whole set, when
/// one of them is the entry `*`.
///
/// Stalwart reads the path segment `*` as a wildcard and refuses the patch. `held`
/// is the set of the server.
pub fn whole_set_for_star(
    patch: &mut Map<String, Value>,
    property: &str,
    held: Option<&BTreeMap<String, Value>>,
) {
    let prefix = format!("{property}/");
    if !patch.contains_key(&format!("{prefix}*")) {
        return;
    }
    let mut set: Map<String, Value> = held.cloned().unwrap_or_default().into_iter().collect();
    let paths: Vec<String> = patch
        .keys()
        .filter(|path| path.starts_with(&prefix))
        .cloned()
        .collect();
    for path in paths {
        let key = path[prefix.len()..].replace("~1", "/").replace("~0", "~");
        match patch.remove(&path) {
            Some(Value::Null) | None => {
                set.remove(&key);
            }
            Some(value) => {
                set.insert(key, value);
            }
        }
    }
    patch.insert(property.to_owned(), Value::Object(set));
}

/// The top-level property that a patch path names.
fn property(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// Removes from `patch` the text that only EDS changed.
///
/// `patch` compares the edit with the text of the server, and `from_shown` with
/// that text as EDS gives it back. For a property where `patch` holds each entry
/// of `from_shown`, the other entries are no edit. A different property stays whole.
pub fn without_unedited_text(
    mut patch: Map<String, Value>,
    from_shown: &Map<String, Value>,
) -> Map<String, Value> {
    let differs: BTreeSet<&str> = from_shown
        .iter()
        .filter(|(path, value)| patch.get(*path) != Some(value))
        .map(|(path, _)| property(path))
        .collect();
    patch.retain(|path, _| from_shown.contains_key(path) || differs.contains(property(path)));
    patch
}

/// What a save does with a property that the user and a different client both
/// changed after the base copy (`EConflictResolution`). A property that only one
/// side changed is not a conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnConflict {
    /// Send the user's value (`E_CONFLICT_RESOLUTION_KEEP_LOCAL`).
    #[default]
    KeepLocal,
    /// Keep the server's value, and send the other edits (`E_CONFLICT_RESOLUTION_KEEP_SERVER`).
    KeepServer,
    /// Write nothing and fail the save as out of sync (`E_CONFLICT_RESOLUTION_FAIL`).
    Fail,
}

/// A conflict that [`OnConflict::Fail`] refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutOfSync;

/// What changed in one collection since a given state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changes<I> {
    /// The state to pass to the next `get_changes`.
    pub new_state: State,
    /// Objects that were created or modified, already rendered.
    pub changed: Vec<I>,
    /// Identifiers that are no longer in *this* collection, because the server
    /// destroyed them or moved them to a different collection.
    pub removed: Vec<String>,
}

/// The id of `object`, or a protocol error when the server sent none.
pub fn id_of<K: ObjectKind>(object: &K::Object) -> Result<&Id, jmap_client::Error> {
    K::id(object).ok_or_else(|| {
        jmap_client::Error::Protocol(format!(
            "{}/get returned {} without an id",
            K::TYPE,
            K::A_NOUN
        ))
    })
}

/// The object of a `/get` for only `id`, or `None` when the server does not have it.
///
/// An answer that neither gives the object `id` nor names it as not found is a
/// protocol error, not a missing object. Thus a save never overwrites the
/// object on the server and never creates a copy.
pub fn only_object<K: ObjectKind>(
    id: &Id,
    response: GetResponse<K::Object>,
) -> Result<Option<K::Object>, jmap_client::Error> {
    let found = response
        .list
        .into_iter()
        .find(|object| K::id(object) == Some(id));
    if found.is_some() {
        return Ok(found);
    }
    match response.invalid.first() {
        Some(bad) => Err(jmap_client::Error::Protocol(format!(
            "{}/get for {id} returned {} that is not usable: {}",
            K::TYPE,
            K::A_NOUN,
            bad.reason
        ))),
        None if response.not_found.contains(id) => Ok(None),
        None => Err(jmap_client::Error::Protocol(format!(
            "{}/get did not answer for {id}",
            K::TYPE
        ))),
    }
}

/// The object of a `/get` that a delete of `id` sends first, to see which collections hold it.
///
/// `None` also when the answer does not name `id`: Stalwart and Cyrus do this for an id that is
/// not theirs. An object that does not parse is an error, because another collection can hold it.
pub fn object_to_remove<K: ObjectKind>(
    id: &Id,
    response: GetResponse<K::Object>,
) -> Result<Option<K::Object>, jmap_client::Error> {
    let answered = response.list.iter().any(|object| K::id(object) == Some(id));
    if !answered && response.invalid.is_empty() {
        return Ok(None);
    }
    only_object::<K>(id, response)
}

/// The ids of `requested` that `response` neither gives as a usable object nor names as not found.
///
/// Each object that does not parse is one of them, also one without a usable
/// `id`: its id is the one that the answer does not account for.
pub fn unparsed<K: ObjectKind>(
    requested: &[Id],
    response: &GetResponse<K::Object>,
) -> BTreeSet<Id> {
    let answered: BTreeSet<&Id> = response
        .list
        .iter()
        .filter_map(K::id)
        .chain(&response.not_found)
        .collect();
    requested
        .iter()
        .filter(|id| !answered.contains(id))
        .cloned()
        .collect()
}

/// Whether `object` is filed in the collection `own`, or `None` when `object` does not tell.
///
/// The membership property is a set (RFC 8620 §1.5), so a present member is
/// always `true`. A `false` entry violates this. This refuses that entry, as
/// `jmap-mail-sync`'s `messages_since` refuses the same `mailboxIds` violation.
/// No reading of it is safe.
///
/// An object is always in at least one collection (RFC 9610 §3). Thus an
/// object with no membership at all is a bad answer, not a move out of `own`.
pub fn holds<K: ObjectKind>(
    object: &K::Object,
    own: &Id,
) -> Result<Option<bool>, jmap_client::Error> {
    let members = K::membership(object);
    match members.and_then(|members| members.get(own).copied()) {
        Some(false) => Err(jmap_client::Error::Protocol(format!(
            "{}/get returned {} with a false-valued {} entry for {}",
            K::TYPE,
            K::id(object)
                .map(Id::to_string)
                .unwrap_or_else(|| "<no id>".to_string()),
            K::MEMBERSHIP,
            own
        ))),
        Some(true) => Ok(Some(true)),
        None => {
            let elsewhere = members.is_some_and(|members| members.values().any(|&member| member));
            Ok(elsewhere.then_some(false))
        }
    }
}

/// The sync tag that EDS stores: the JMAP state, and the objects to ask for again.
///
/// An object that does not parse is left out of a refresh, but the state moves
/// on. Thus no later delta names it while it stays unchanged on the server. The
/// tag keeps its id, so that each refresh asks for it again until it parses or
/// is gone. The same applies to an object with a file that did not download.
/// The tag holds the ids, so that EDS stores them with the state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTag {
    /// The JMAP state of the collection.
    pub state: State,
    /// The objects to ask for at the next refresh: they did not parse, or a file is missing.
    pub retry: BTreeSet<Id>,
}

/// The start of a tag with ids to ask for again.
///
/// A server state that starts like this gets the mark and an empty id list, so it reads back unchanged.
const RETRY_MARK: &str = "jmap-retry=";

impl SyncTag {
    /// A tag with no objects to ask for again.
    pub fn new(state: State) -> Self {
        Self {
            state,
            retry: BTreeSet::new(),
        }
    }

    /// Reads a tag that [`SyncTag::to_state`] wrote. Other text is a plain state.
    pub fn parse(tag: &State) -> Self {
        let retry = tag
            .as_str()
            .strip_prefix(RETRY_MARK)
            .and_then(|rest| rest.split_once(';'))
            .and_then(|(ids, state)| {
                if ids.is_empty() {
                    return Some((BTreeSet::new(), state));
                }
                let ids: Option<BTreeSet<Id>> = ids
                    .split(',')
                    .map(|id| is_id(id).then(|| Id::from(id)))
                    .collect();
                Some((ids?, state))
            });
        match retry {
            Some((retry, state)) => Self {
                state: State::from(state),
                retry,
            },
            None => Self::new(tag.clone()),
        }
    }

    /// The text for EDS. With no object to ask for again, this is the plain state,
    /// unless the state starts with the mark of a tag.
    ///
    /// An id that does not have the form of a JMAP id is left out, because the
    /// tag cannot hold it. A server that sends such an id violates RFC 8620.
    pub fn to_state(&self) -> State {
        let ids: Vec<&str> = self
            .retry
            .iter()
            .map(Id::as_str)
            .filter(|id| is_id(id))
            .collect();
        if ids.is_empty() && !self.state.as_str().starts_with(RETRY_MARK) {
            return self.state.clone();
        }
        State::from(format!(
            "{RETRY_MARK}{};{}",
            ids.join(","),
            self.state.as_str()
        ))
    }
}

/// Whether `text` has the form of an id (RFC 8620 section 1.2).
pub fn is_id(text: &str) -> bool {
    (1..=255).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Adds `uids` to the ids that the next refresh after `sync_tag` asks for.
///
/// Returns `None` when the tag does not change. This is also the case for an empty tag,
/// because the next refresh then lists everything.
pub fn retry_in_sync_tag<'a>(
    sync_tag: &str,
    uids: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    if sync_tag.is_empty() {
        return None;
    }
    let mut tag = SyncTag::parse(&State::from(sync_tag));
    tag.retry.extend(uids.into_iter().map(Id::from));
    let updated = tag.to_state();
    (updated.as_str() != sync_tag).then(|| updated.to_string())
}

/// Whether a failed download of a file can succeed at a later refresh.
///
/// A file that the server refuses, or that is too large, stays missing. A new
/// request for it at each refresh would have no use.
pub fn can_download_later(error: &jmap_client::Error) -> bool {
    match error {
        jmap_client::Error::Http { status, .. } => {
            matches!(status, 401 | 408 | 429) || !(400..500).contains(status)
        }
        jmap_client::Error::ResponseTooLarge { .. }
        | jmap_client::Error::CrossOriginRedirect { .. } => false,
        _ => true,
    }
}

/// Moves the id next to each changed object into the `retry` of the tag.
///
/// The render function gives the id of an object with a file that did not
/// download. The object itself is in the refresh, without that file.
pub fn retry_missing_files<I>(changes: Changes<(I, Option<Id>)>) -> Changes<I> {
    let mut tag = SyncTag::parse(&changes.new_state);
    let changed = changes
        .changed
        .into_iter()
        .map(|(info, missing)| {
            tag.retry.extend(missing);
            info
        })
        .collect();
    Changes {
        new_state: tag.to_state(),
        changed,
        removed: changes.removed,
    }
}

/// Turn a raw `/changes` delta into the two lists that the meta backend uses.
///
/// `/changes` is account-wide, so an object can be outside the collection `own`.
/// The created/updated distinction decides such an object without the local cache.
/// An **updated** object that is not in `own` can have moved out, so it is
/// reported as removed. Otherwise, Evolution continues to show it.
/// A **created** object that is not in `own` was never in it, so it is ignored.
///
/// `retry` names the objects that were bad at an earlier refresh. They are
/// loaded again, as updated objects. An object that does not parse, or that
/// does not tell its collections, is in neither list, so that Evolution keeps
/// its cached copy. Its id goes to the `retry` of the returned tag,
/// [`Changes::new_state`] (see [`SyncTag`]).
///
/// [`jmap_client::Client::all_changes`] normalises the delta across pages,
/// so no object is both a candidate and a removal. `get` loads the candidates.
pub fn classify<K, I, E>(
    delta: ChangeSet,
    retry: &BTreeSet<Id>,
    own: &Id,
    get: impl FnOnce(&[Id]) -> Result<GetResponse<K::Object>, jmap_client::Error>,
    render: impl Fn(&K::Object) -> Result<I, E>,
) -> Result<Changes<I>, E>
where
    K: ObjectKind,
    E: From<jmap_client::Error>,
{
    let mut removed: Vec<String> = delta.destroyed.iter().map(Id::to_string).collect();
    let retry: BTreeSet<&Id> = retry
        .iter()
        .filter(|id| !delta.destroyed.contains(*id))
        .collect();
    let candidates: Vec<Id> = delta
        .created
        .union(&delta.updated)
        .chain(retry.iter().copied())
        .collect::<BTreeSet<&Id>>()
        .into_iter()
        .cloned()
        .collect();
    let cached_maybe = |id: &Id| delta.updated.contains(id) || retry.contains(id);
    let mut changed = Vec::new();
    let mut next_retry = BTreeSet::new();

    if !candidates.is_empty() {
        let response = get(&candidates)?;
        for object in &response.list {
            let id = id_of::<K>(object)?;
            match holds::<K>(object, own)? {
                Some(true) => changed.push(render(object)?),
                Some(false) if cached_maybe(id) => removed.push(id.to_string()),
                Some(false) => {}
                None => {
                    tracing::warn!(id = id.as_str(), "a {} has no {}", K::NOUN, K::MEMBERSHIP);
                    next_retry.insert(id.clone());
                }
            }
        }
        // Destroyed between /changes and /get: report only an object that existed before.
        removed.extend(
            response
                .not_found
                .iter()
                .filter(|id| cached_maybe(id))
                .map(Id::to_string),
        );
        next_retry.extend(unparsed::<K>(&candidates, &response));
    }

    Ok(Changes {
        new_state: SyncTag {
            state: delta.new_state,
            retry: next_retry,
        }
        .to_state(),
        changed,
        removed,
    })
}

/// The patch of an edit from `base`, with the conflicts resolved as `on_conflict` asks.
///
/// `base` is the parsed base copy. A base that does not parse gives the plain
/// [`ObjectKind::diff`], so a bad base does not block every save of the object.
///
/// `joined` has the units where `edited` has the changes of both sides already. They are
/// no conflict.
pub fn patch_since<K: ObjectKind>(
    base: Result<K::Object, impl Display>,
    on_conflict: OnConflict,
    current: &K::Object,
    edited: &K::Object,
    joined: &BTreeSet<String>,
    uid: &str,
) -> Result<Map<String, Value>, OutOfSync> {
    let base = match base {
        Ok(base) => base,
        Err(error) => {
            tracing::warn!(uid, %error, "the base copy of the {} does not parse", K::NOUN);
            return Ok(K::diff(current, edited));
        }
    };
    let mut conflicts = K::conflicts(&base, current, edited);
    conflicts.retain(|unit| !joined.contains(unit));
    if conflicts.is_empty() {
        return Ok(K::diff_since_except(
            &base,
            current,
            edited,
            &BTreeSet::new(),
        ));
    }
    tracing::info!(uid, ?conflicts, ?on_conflict, "{} edit conflict", K::NOUN);
    match on_conflict {
        OnConflict::KeepLocal => Ok(K::diff_since_except(
            &base,
            current,
            edited,
            &BTreeSet::new(),
        )),
        OnConflict::KeepServer => Ok(K::diff_since_except(&base, current, edited, &conflicts)),
        OnConflict::Fail => Err(OutOfSync),
    }
}

/// The object that the server had after the update from `base` to `sent`, whose answer got lost.
///
/// `base` is the version before the update, and `current` the one now. The result is `current`
/// without what other clients changed. `None` means that the server does not show the update.
pub fn after_update<K: ObjectKind<Object: Serialize + DeserializeOwned>>(
    base: &K::Object,
    current: &K::Object,
    sent: &K::Object,
) -> Option<K::Object> {
    let missing = K::diff_properties(current, sent);
    let changed = K::diff_properties(current, base);
    let is_in =
        |path: &str, patch: &Map<String, Value>| patch.keys().any(|other| overlaps(other, path));
    // An entry that is not in `changed` proves nothing: `base` can have it under a different key.
    let landed: Map<String, Value> = K::diff_properties(base, sent)
        .into_iter()
        .filter(|(path, _)| !is_in(path, &missing) && is_in(path, &changed))
        .collect();
    if landed.is_empty() {
        return None;
    }
    let mut object = serde_json::to_value(current).ok()?;
    for (path, value) in changed {
        if !is_in(&path, &landed) {
            apply_at(&mut object, &path, value);
        }
    }
    serde_json::from_value(object).ok()
}

/// `base` with the edits that lead to `edited`, and without other differences of its text.
pub fn with_edits<K: ObjectKind<Object: Serialize + DeserializeOwned>>(
    base: &K::Object,
    edited: &K::Object,
) -> Option<K::Object> {
    let mut object = serde_json::to_value(base).ok()?;
    for (path, value) in K::edits(base, edited) {
        apply_at(&mut object, &path, value);
    }
    serde_json::from_value(object).ok()
}

/// `current` with the edits from `base` to `edited`. An edit wins over a change in `current`.
pub fn with_edits_since<K: ObjectKind<Object: Serialize + DeserializeOwned>>(
    base: &K::Object,
    current: &K::Object,
    edited: &K::Object,
) -> Option<K::Object> {
    let mut object = serde_json::to_value(current).ok()?;
    for (path, value) in K::diff_since_except(base, current, edited, &BTreeSet::new()) {
        apply_at(&mut object, &path, value);
    }
    serde_json::from_value(object).ok()
}

/// Sets the member of `target` at the PatchObject path `path` to `value`. Null removes it.
fn apply_at(target: &mut Value, path: &str, value: Value) {
    let Value::Object(members) = target else {
        return;
    };
    let (name, rest) = path
        .split_once('/')
        .map_or((path, None), |(name, rest)| (name, Some(rest)));
    let name = name.replace("~1", "/").replace("~0", "~");
    match rest {
        Some(rest) => {
            let member = members
                .entry(name)
                .or_insert_with(|| Value::Object(Map::new()));
            apply_at(member, rest, value);
        }
        None if value.is_null() => {
            members.remove(&name);
        }
        None => {
            members.insert(name, value);
        }
    }
}

/// The change token for a rendered object.
///
/// The JSContact and JSCalendar `updated` timestamps are optional (RFC 9553,
/// RFC 8984). Without one, every object looks unchanged forever. A digest of the
/// rendered text is always available. It changes only when content that EDS can
/// see changes. Thus, an edit to a property that the mapping drops does not
/// cause a cache reload.
///
/// The EDS cache persists revisions across restarts. `DefaultHasher` output can
/// change between Rust releases, so this uses FNV-1a.
pub fn revision_of(rendered: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in rendered.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_star_in_a_set_sends_the_whole_set() {
        let held = BTreeMap::from(["a/b", "old", "~1"].map(|key| (key.to_owned(), true.into())));
        let entries = |value: Value| value.as_object().unwrap().clone();
        let mut patch = entries(json!({
            "keywords/*": true, "keywords/old": null, "keywords/~01": null, "keywords/c~1d": true,
            "title": "x"
        }));
        whole_set_for_star(&mut patch, "keywords", Some(&held));
        let whole = json!({"keywords": {"*": true, "a/b": true, "c/d": true}, "title": "x"});
        assert_eq!(patch, entries(whole));

        let mut patch = entries(json!({"keywords/old": null}));
        whole_set_for_star(&mut patch, "keywords", Some(&held));
        assert_eq!(patch, entries(json!({"keywords/old": null})));
    }

    /// The EDS cache keeps revisions across restarts, so the published FNV-1a
    /// 64-bit test vectors pin the digest. A drift makes every cached object look changed.
    #[test]
    fn revision_of_is_fnv1a_64() {
        assert_eq!(revision_of(""), "cbf29ce484222325");
        assert_eq!(revision_of("a"), "af63dc4c8601ec8c");
        assert_eq!(revision_of("foobar"), "85944171f73967e8");
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    struct TestObject {
        id: Option<Id>,
        membership: Option<BTreeMap<Id, bool>>,
        value: u32,
    }

    struct TestKind;

    impl ObjectKind for TestKind {
        type Object = TestObject;
        const TYPE: &'static str = "TestObject";
        const NOUN: &'static str = "thing";
        const A_NOUN: &'static str = "a thing";
        const MEMBERSHIP: &'static str = "thingIds";

        fn id(object: &TestObject) -> Option<&Id> {
            object.id.as_ref()
        }

        fn membership(object: &TestObject) -> Option<&BTreeMap<Id, bool>> {
            object.membership.as_ref()
        }

        fn diff(_current: &TestObject, _edited: &TestObject) -> Map<String, Value> {
            Map::from_iter([("diff".to_owned(), Value::Bool(true))])
        }

        fn diff_since_except(
            _base: &TestObject,
            _current: &TestObject,
            _edited: &TestObject,
            kept: &BTreeSet<String>,
        ) -> Map<String, Value> {
            Map::from_iter([("since".to_owned(), Value::from(kept.len()))])
        }

        fn conflicts(
            base: &TestObject,
            current: &TestObject,
            edited: &TestObject,
        ) -> BTreeSet<String> {
            if base.value != current.value && base.value != edited.value {
                BTreeSet::from(["value".to_owned()])
            } else {
                BTreeSet::new()
            }
        }
    }

    #[test]
    fn a_unit_holds_the_units_below_it_by_segment() {
        assert!(overlaps("participants", "participants"));
        assert!(overlaps("participants", "participants/ann/roles"));
        assert!(overlaps("participants/ann/roles", "participants"));
        assert!(!overlaps("participants/ann", "participants/annie"));
        assert!(!overlaps("participants/annie", "participants/ann"));
        assert!(!overlaps("title", "titles"));
        assert!(!overlaps("participants/ann/name", "participants/ann/roles"));
    }

    #[test]
    fn text_that_only_eds_changed_leaves_the_patch() {
        let patch = |value: Value| value.as_object().cloned().unwrap();
        assert_eq!(
            without_unedited_text(
                patch(json!({"title": "a", "notes/n1/note": "b", "notes/n2/note": "c"})),
                &patch(json!({"notes/n2/note": "c"})),
            ),
            patch(json!({"notes/n2/note": "c"}))
        );
        // The two patches describe the edit of `emails` in different ways.
        let emails = patch(json!({"emails/e1/address": "a", "emails/e2": null}));
        assert_eq!(
            without_unedited_text(emails.clone(), &patch(json!({"emails/e1": null}))),
            emails
        );
    }

    #[test]
    fn the_default_unit_is_the_top_level_property() {
        let object = TestObject::default();
        assert_eq!(
            TestKind::unit("links/k1/href", &Value::Null, &object),
            "links"
        );
        assert_eq!(TestKind::unit("title", &Value::Null, &object), "title");
    }

    #[test]
    fn id_of_fails_without_an_id() {
        let object = TestObject::default();
        assert!(id_of::<TestKind>(&object).is_err());
    }

    #[test]
    fn id_of_returns_the_id() {
        let object = TestObject {
            id: Some(Id::new("1")),
            ..Default::default()
        };
        assert_eq!(id_of::<TestKind>(&object).unwrap(), &Id::new("1"));
    }

    #[test]
    fn holds_is_true_only_for_a_true_entry() {
        let own = Id::new("own");
        let in_own = TestObject {
            membership: Some(BTreeMap::from([(own.clone(), true)])),
            ..Default::default()
        };
        let elsewhere = TestObject {
            membership: Some(BTreeMap::from([(Id::new("other"), true)])),
            ..Default::default()
        };
        assert_eq!(holds::<TestKind>(&in_own, &own).unwrap(), Some(true));
        assert_eq!(holds::<TestKind>(&elsewhere, &own).unwrap(), Some(false));
    }

    #[test]
    fn holds_refuses_a_false_entry() {
        let own = Id::new("own");
        let object = TestObject {
            membership: Some(BTreeMap::from([(own.clone(), false)])),
            ..Default::default()
        };
        assert!(holds::<TestKind>(&object, &own).is_err());
    }

    #[test]
    fn classify_loads_and_renders_a_created_candidate() {
        let own = Id::new("own");
        let created = Id::new("created");
        let mut delta = ChangeSet::new(State::new("2"));
        delta.created.insert(created.clone());
        let object = TestObject {
            id: Some(created),
            membership: Some(BTreeMap::from([(own.clone(), true)])),
            ..Default::default()
        };
        let response = GetResponse::new(own.clone(), "2", [object]);
        let changes = classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::new(),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert_eq!(changes.changed, ["rendered"]);
        assert!(changes.removed.is_empty());
    }

    /// A delta with one created and one updated id, and a `/get` that finds neither.
    fn classify_with_nothing_found() -> Changes<String> {
        let own = Id::new("own");
        let mut delta = ChangeSet::new(State::new("2"));
        delta.created.insert(Id::new("created"));
        delta.updated.insert(Id::new("updated"));
        let mut response = GetResponse::<TestObject>::new(own.clone(), "2", []);
        response.not_found = vec![Id::new("created"), Id::new("updated")];
        classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::new(),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap()
    }

    /// The server destroyed an object between `/changes` and `/get`. Evolution
    /// shows the old copy until the object is removed.
    #[test]
    fn classify_removes_an_updated_object_that_get_does_not_find() {
        let changes = classify_with_nothing_found();
        assert!(changes.changed.is_empty());
        assert!(
            changes.removed.contains(&"updated".to_owned()),
            "the destroyed object stays in Evolution: {:?}",
            changes.removed
        );
    }

    /// A created object that is gone again was never in the cache, so there is nothing to remove.
    #[test]
    fn classify_does_not_remove_a_created_object_that_get_does_not_find() {
        let changes = classify_with_nothing_found();
        assert_eq!(changes.removed, ["updated"]);
    }

    #[test]
    fn a_tag_without_ids_is_the_plain_state() {
        let tag = SyncTag::new(State::new("s1"));
        assert_eq!(tag.to_state(), State::new("s1"));
        assert_eq!(SyncTag::parse(&State::new("s1")), tag);
    }

    #[test]
    fn a_tag_with_ids_reads_back() {
        let tag = SyncTag {
            state: State::new("s;1,x"),
            retry: BTreeSet::from([Id::new("b"), Id::new("a-1_")]),
        };
        assert_eq!(tag.to_state(), State::new("jmap-retry=a-1_,b;s;1,x"));
        assert_eq!(SyncTag::parse(&tag.to_state()), tag);
    }

    #[test]
    fn a_tag_leaves_out_an_id_that_it_cannot_hold() {
        let tag = SyncTag {
            state: State::new("s"),
            retry: BTreeSet::from([Id::new("a;b"), Id::new("c,d"), Id::new("ok")]),
        };
        assert_eq!(tag.to_state(), State::new("jmap-retry=ok;s"));
        let only_bad = SyncTag {
            state: State::new("s"),
            retry: BTreeSet::from([Id::new("a b")]),
        };
        assert_eq!(only_bad.to_state(), State::new("s"));
    }

    /// A server state that starts like a tag reads back as that state (RFC 8620 section 5.1).
    #[test]
    fn a_server_state_that_looks_like_a_tag_reads_back() {
        for text in [
            "jmap-retry=C1;42",
            "jmap-retry=;s",
            "jmap-retry=",
            "jmap-retry=a b;s",
        ] {
            let tag = SyncTag::new(State::new(text));
            assert_eq!(SyncTag::parse(&tag.to_state()), tag, "{text}");
            let with_ids = SyncTag {
                state: State::new(text),
                retry: BTreeSet::from([Id::new("a"), Id::new("a b")]),
            };
            let back = SyncTag::parse(&with_ids.to_state());
            assert_eq!(back.state, with_ids.state, "{text}");
            assert_eq!(back.retry, BTreeSet::from([Id::new("a")]), "{text}");
            let only_bad = SyncTag {
                state: State::new(text),
                retry: BTreeSet::from([Id::new("a b")]),
            };
            assert_eq!(SyncTag::parse(&only_bad.to_state()), tag, "{text}");
        }
    }

    #[test]
    fn more_ids_go_into_a_tag_that_is_not_empty() {
        let retry = |tag, ids: &[&'static str]| retry_in_sync_tag(tag, ids.iter().copied());
        assert_eq!(retry("", &["CE1"]), None);
        assert_eq!(
            retry("s1", &["CE2", "CE1"]).as_deref(),
            Some("jmap-retry=CE1,CE2;s1")
        );
        assert_eq!(retry("jmap-retry=CE1;s1", &["CE1"]), None);
        assert_eq!(
            retry("jmap-retry=CE1;s1", &["CE2"]).as_deref(),
            Some("jmap-retry=CE1,CE2;s1")
        );
        assert_eq!(retry("s1", &["bad id"]), None);
        assert_eq!(
            retry("jmap-retry=;jmap-retry=a;b", &["CE1"]).as_deref(),
            Some("jmap-retry=CE1;jmap-retry=a;b")
        );
    }

    #[test]
    fn a_tag_with_a_wrong_id_list_is_a_plain_state() {
        for text in ["jmap-retry=a b;s", "jmap-retry=a", "jmap-retry=a,,b;s"] {
            assert_eq!(SyncTag::parse(&State::new(text)).state, State::new(text));
        }
    }

    /// An object that does not parse is in neither list, and the tag keeps it.
    #[test]
    fn classify_keeps_a_bad_object_for_the_next_refresh() {
        let own = Id::new("own");
        let mut delta = ChangeSet::new(State::new("2"));
        delta.updated.insert(Id::new("bad"));
        let mut response = GetResponse::<TestObject>::new(own.clone(), "2", []);
        response.invalid = vec![InvalidObject::new(Some(Id::new("bad")), "property")];
        let changes = classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::new(),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert!(changes.changed.is_empty() && changes.removed.is_empty());
        let tag = SyncTag::parse(&changes.new_state);
        assert_eq!(tag.state, State::new("2"));
        assert_eq!(tag.retry, BTreeSet::from([Id::new("bad")]));
    }

    /// A bad object without a usable id still goes to the tag, by the id that it was asked by.
    #[test]
    fn classify_keeps_a_bad_object_without_an_id_by_the_asked_id() {
        let own = Id::new("own");
        let mut delta = ChangeSet::new(State::new("2"));
        delta.updated.insert(Id::new("bad"));
        let mut response = GetResponse::<TestObject>::new(own.clone(), "2", []);
        response.invalid = vec![InvalidObject::new(None, "property")];
        let changes = classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::new(),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert!(changes.changed.is_empty() && changes.removed.is_empty());
        let tag = SyncTag::parse(&changes.new_state);
        assert_eq!(tag.retry, BTreeSet::from([Id::new("bad")]));
    }

    /// An empty delta still loads the objects to ask for again, and only them.
    #[test]
    fn classify_asks_again_for_each_retry_id() {
        let own = Id::new("own");
        let delta = ChangeSet::new(State::new("3"));
        let object = TestObject {
            id: Some(Id::new("bad")),
            membership: Some(BTreeMap::from([(own.clone(), true)])),
            ..Default::default()
        };
        let response = GetResponse::new(own.clone(), "3", [object]);
        let changes = classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::from([Id::new("bad")]),
            &own,
            move |ids| {
                assert_eq!(ids, [Id::new("bad")]);
                Ok(response)
            },
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert_eq!(changes.changed, ["rendered"]);
        assert_eq!(changes.new_state, State::new("3"));
    }

    /// A retry id that the server no longer has, or that is in another collection, can be cached.
    #[test]
    fn classify_removes_a_retry_id_that_is_gone() {
        let own = Id::new("own");
        let mut response = GetResponse::<TestObject>::new(own.clone(), "3", []);
        response.not_found = vec![Id::new("gone")];
        let changes = classify::<TestKind, _, jmap_client::Error>(
            ChangeSet::new(State::new("3")),
            &BTreeSet::from([Id::new("gone")]),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert_eq!(changes.removed, ["gone"]);
        assert_eq!(changes.new_state, State::new("3"));
    }

    #[test]
    fn only_object_accepts_no_answer_about_another_id() {
        let asked = Id::new("asked");
        let answer = |id: &str| {
            let object = TestObject {
                id: Some(Id::new(id)),
                ..Default::default()
            };
            GetResponse::new(Id::new("account"), "1", [object])
        };
        assert!(only_object::<TestKind>(&asked, answer("other")).is_err());
        let gone = answer("other").with_not_found([asked.clone()]);
        assert!(only_object::<TestKind>(&asked, gone).unwrap().is_none());
        assert!(
            only_object::<TestKind>(&asked, answer("asked"))
                .unwrap()
                .is_some()
        );
    }

    /// An object with no usable membership tells nothing about its collection.
    #[test]
    fn classify_keeps_an_object_with_unknown_membership_for_the_next_refresh() {
        let own = Id::new("own");
        for membership in [None, Some(BTreeMap::new())] {
            let mut delta = ChangeSet::new(State::new("2"));
            delta.created.insert(Id::new("created"));
            delta.updated.insert(Id::new("updated"));
            let objects = ["created", "retried", "updated"].map(|id| TestObject {
                id: Some(Id::new(id)),
                membership: membership.clone(),
                ..Default::default()
            });
            let response = GetResponse::new(own.clone(), "2", objects);
            let changes = classify::<TestKind, _, jmap_client::Error>(
                delta,
                &BTreeSet::from([Id::new("retried")]),
                &own,
                move |_ids| Ok(response),
                |_object| Ok("rendered".to_owned()),
            )
            .unwrap();
            assert!(changes.changed.is_empty(), "{:?}", changes.changed);
            assert!(changes.removed.is_empty(), "{:?}", changes.removed);
            assert_eq!(
                SyncTag::parse(&changes.new_state).retry,
                BTreeSet::from(["created", "retried", "updated"].map(Id::new))
            );
        }
    }

    #[test]
    fn classify_removes_an_object_that_is_in_another_collection() {
        let own = Id::new("own");
        let mut delta = ChangeSet::new(State::new("2"));
        delta.created.insert(Id::new("created"));
        delta.updated.insert(Id::new("updated"));
        let objects = ["created", "retried", "updated"].map(|id| TestObject {
            id: Some(Id::new(id)),
            membership: Some(BTreeMap::from([(Id::new("other"), true)])),
            ..Default::default()
        });
        let response = GetResponse::new(own.clone(), "2", objects);
        let changes = classify::<TestKind, _, jmap_client::Error>(
            delta,
            &BTreeSet::from([Id::new("retried")]),
            &own,
            move |_ids| Ok(response),
            |_object| Ok("rendered".to_owned()),
        )
        .unwrap();
        assert_eq!(changes.removed, ["retried", "updated"]);
        assert_eq!(changes.new_state, State::new("2"));
    }

    #[test]
    fn patch_since_falls_back_to_diff_when_the_base_does_not_parse() {
        let current = TestObject {
            value: 1,
            ..Default::default()
        };
        let edited = TestObject {
            value: 2,
            ..Default::default()
        };
        let patch = patch_since::<TestKind>(
            Err::<TestObject, _>("bad base"),
            OnConflict::KeepLocal,
            &current,
            &edited,
            &BTreeSet::new(),
            "uid",
        )
        .unwrap();
        assert_eq!(patch.get("diff"), Some(&Value::Bool(true)));
    }

    #[test]
    fn patch_since_without_conflicts_ignores_on_conflict() {
        let base = TestObject {
            value: 1,
            ..Default::default()
        };
        let current = base.clone();
        let edited = TestObject {
            value: 2,
            ..Default::default()
        };
        let patch = patch_since::<TestKind>(
            Ok::<_, &str>(base),
            OnConflict::Fail,
            &current,
            &edited,
            &BTreeSet::new(),
            "uid",
        )
        .unwrap();
        assert_eq!(patch.get("since"), Some(&Value::from(0)));
    }

    #[test]
    fn patch_since_resolves_conflicts_per_on_conflict() {
        let base = TestObject {
            value: 1,
            ..Default::default()
        };
        let current = TestObject {
            value: 2,
            ..Default::default()
        };
        let edited = TestObject {
            value: 3,
            ..Default::default()
        };

        let keep_local = patch_since::<TestKind>(
            Ok::<_, &str>(base.clone()),
            OnConflict::KeepLocal,
            &current,
            &edited,
            &BTreeSet::new(),
            "uid",
        )
        .unwrap();
        assert_eq!(keep_local.get("since"), Some(&Value::from(0)));

        let keep_server = patch_since::<TestKind>(
            Ok::<_, &str>(base.clone()),
            OnConflict::KeepServer,
            &current,
            &edited,
            &BTreeSet::new(),
            "uid",
        )
        .unwrap();
        assert_eq!(keep_server.get("since"), Some(&Value::from(1)));

        assert_eq!(
            patch_since::<TestKind>(
                Ok::<_, &str>(base),
                OnConflict::Fail,
                &current,
                &edited,
                &BTreeSet::new(),
                "uid"
            ),
            Err(OutOfSync)
        );
    }

    /// Objects as JSON maps. A nested map patches by member path, as `name/given`.
    /// A patch with a `when` path also gets `zone`, as an event gets its time zones.
    struct Props;

    type Object = BTreeMap<String, Value>;

    fn object(value: Value) -> Object {
        serde_json::from_value(value).unwrap()
    }

    impl ObjectKind for Props {
        type Object = Object;
        const TYPE: &'static str = "Props";
        const NOUN: &'static str = "props";
        const A_NOUN: &'static str = "props";
        const MEMBERSHIP: &'static str = "propsIds";

        fn id(_object: &Object) -> Option<&Id> {
            None
        }

        fn membership(_object: &Object) -> Option<&BTreeMap<Id, bool>> {
            None
        }

        fn diff(current: &Object, edited: &Object) -> Map<String, Value> {
            let mut patch = Self::diff_properties(current, edited);
            Self::complete(&mut patch, current, edited);
            patch
        }

        fn diff_properties(current: &Object, edited: &Object) -> Map<String, Value> {
            let mut patch = Map::new();
            let keys: BTreeSet<&String> = current.keys().chain(edited.keys()).collect();
            for key in keys {
                match (current.get(key), edited.get(key)) {
                    (Some(Value::Object(was)), Some(Value::Object(now))) => {
                        for (member, value) in now {
                            if was.get(member) != Some(value) {
                                patch.insert(format!("{key}/{member}"), value.clone());
                            }
                        }
                    }
                    (was, now) if was != now => {
                        patch.insert(key.clone(), now.cloned().unwrap_or(Value::Null));
                    }
                    _ => {}
                }
            }
            patch
        }

        fn complete(patch: &mut Map<String, Value>, _current: &Object, _edited: &Object) {
            if patch.keys().any(|path| path.starts_with("when")) {
                patch.insert("zone".to_owned(), Value::Bool(true));
            }
        }
    }

    #[test]
    fn after_update_undoes_only_what_other_clients_changed() {
        let base = object(json!({"title": "a", "place": "b", "tags": {"x": 1, "z": 1}}));
        let sent = object(json!({"title": "A", "place": "B", "tags": {"x": 1, "z": 2}}));
        let after = |current: Value| after_update::<Props>(&base, &object(current), &sent);

        assert_eq!(
            after(serde_json::to_value(&sent).unwrap()),
            Some(sent.clone())
        );
        // `more` is not in the texts, so it stays only if the differences do not name it.
        let current = json!({"title": "A", "place": "other", "tags": {"x": 5, "z": 2}, "more": 1});
        let expected = json!({"title": "A", "place": "b", "tags": {"x": 1, "z": 2}});
        assert_eq!(after(current), Some(object(expected)));
    }

    #[test]
    fn apply_at_reads_an_escaped_path_and_makes_a_missing_member() {
        let mut value = json!({"a~/b": {"c": 1, "d": 2}, "text": "e"});
        apply_at(&mut value, "a~0~1b/c", json!(3));
        apply_at(&mut value, "a~0~1b/d", Value::Null);
        apply_at(&mut value, "new/f", json!(4));
        apply_at(&mut value, "text/g", json!(5));
        assert_eq!(
            value,
            json!({"a~/b": {"c": 3}, "text": "e", "new": {"f": 4}})
        );
    }

    #[test]
    fn the_edits_since_the_base_win_over_the_current_object() {
        let base = object(json!({"title": "a", "place": "b", "tags": {"x": 1, "z": 1}}));
        let current = object(json!({"title": "c", "place": "c", "tags": {"x": 1, "z": 1}}));
        let edited = object(json!({"title": "A", "place": "b", "tags": {"x": 1, "z": 2}}));
        assert_eq!(
            with_edits_since::<Props>(&base, &current, &edited),
            Some(object(
                json!({"title": "A", "place": "c", "tags": {"x": 1, "z": 2}})
            ))
        );
    }

    #[test]
    fn after_update_needs_a_landed_entry() {
        let base = object(json!({"title": "a", "tags": {"x": 1}}));
        let after = |current: Value, sent: Value| {
            after_update::<Props>(&base, &object(current), &object(sent))
        };
        let sent = json!({"title": "A", "tags": {"x": 1}});
        // The update did not arrive, with and without a change of another client.
        assert_eq!(
            after(json!({"title": "a", "tags": {"x": 1}}), sent.clone()),
            None
        );
        assert_eq!(after(json!({"title": "b", "tags": {"x": 1}}), sent), None);
        // `Props` does not name a removed member, so `current` and `base` have no difference.
        let two = json!({"title": "a", "tags": {"x": 1, "y": 2}});
        assert_eq!(after(two.clone(), two), None);
        // An update with no difference proves nothing.
        let same = serde_json::to_value(&base).unwrap();
        assert_eq!(after(json!({"title": "b"}), same), None);
    }

    /// A kind with no `complete` step needs no separate property diff.
    #[test]
    fn the_property_diff_is_the_diff_by_default() {
        let object = TestObject::default();
        assert_eq!(
            TestKind::diff_properties(&object, &object),
            TestKind::diff(&object, &object)
        );
        assert!(!TestKind::diff_properties(&object, &object).is_empty());
    }

    #[test]
    fn an_edit_patches_only_what_the_user_changed_since_the_base() {
        let base = object(json!({"a": 1, "b": 1}));
        let current = object(json!({"a": 1, "b": 2}));
        let edited = object(json!({"a": 5, "b": 1}));
        let patch = Props::diff_since_except(&base, &current, &edited, &BTreeSet::new());
        assert_eq!(Value::Object(patch), json!({"a": 5}));
        assert!(Props::conflicts(&base, &current, &edited).is_empty());
    }

    #[test]
    fn a_kept_property_keeps_the_value_of_the_server() {
        let base = object(json!({"a": 1, "n": {"x": 1}}));
        let current = base.clone();
        let edited = object(json!({"a": 2, "n": {"x": 2}}));
        let kept = BTreeSet::from(["n".to_owned()]);
        let patch = Props::diff_since_except(&base, &current, &edited, &kept);
        assert_eq!(Value::Object(patch), json!({"a": 2}));
    }

    #[test]
    fn a_member_edit_patches_every_changed_member_of_that_property() {
        let base = object(json!({"n": {"x": 1, "y": 1}}));
        let current = object(json!({"n": {"x": 1, "y": 2}}));
        let edited = object(json!({"n": {"x": 3, "y": 1}}));
        let patch = Props::diff_since_except(&base, &current, &edited, &BTreeSet::new());
        assert_eq!(Value::Object(patch), json!({"n/x": 3, "n/y": 1}));
        assert_eq!(
            Props::conflicts(&base, &current, &edited),
            BTreeSet::from(["n".to_owned()])
        );
    }

    #[test]
    fn only_a_property_both_sides_changed_to_different_values_conflicts() {
        let base = object(json!({"a": 1}));
        let edited = object(json!({"a": 3}));
        assert_eq!(
            Props::conflicts(&base, &object(json!({"a": 2})), &edited),
            BTreeSet::from(["a".to_owned()])
        );
        assert!(Props::conflicts(&base, &edited, &edited).is_empty());
    }

    #[test]
    fn complete_adds_to_the_patch_only_for_what_stays_in_it() {
        let base = object(json!({"when": 1, "a": 1}));
        let edited = object(json!({"when": 2, "a": 2}));
        let patch = Props::diff_since_except(&base, &base, &edited, &BTreeSet::new());
        assert_eq!(
            Value::Object(patch),
            json!({"when": 2, "a": 2, "zone": true})
        );
        let kept = BTreeSet::from(["when".to_owned()]);
        let patch = Props::diff_since_except(&base, &base, &edited, &kept);
        assert_eq!(Value::Object(patch), json!({"a": 2}));
    }
}
