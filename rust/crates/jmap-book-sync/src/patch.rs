// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Converts an edited vCard into a `ContactCard/set` PatchObject.
//!
//! The save patches the card and does not replace it, because a vCard is a
//! lossy view of a JSContact card. The mapping keeps UID, FN, N, NICKNAME,
//! EMAIL, TEL, ADR, LABEL, ORG, TITLE, ROLE, NOTE, URL, CALURI, FBURL,
//! CALADRURI, PHOTO, KEY, CATEGORIES, the instant-messaging `X-` lines, the spouse line and the
//! two date lines. It drops all other properties (for example preferred
//! languages and speak-to-as). A whole-card replace would delete them.
//!
//! The mapped properties are also lossy:
//!
//! - `emails`/`phones` are keyed maps. The key crosses in `X-JMAP-KEY`, so an
//!   entry is patched by its key (`emails/work/address`). Without the key, an
//!   edit becomes a remove and an add, and the entry loses its unmapped
//!   properties and its server-side identity.
//! - `contexts` and `features` are boolean maps, and vCard 3.0 can spell only
//!   some members. A `school` context has no `TYPE`, so the save merges it
//!   back. On an `ADR` and a `TEL`, the line also omits one of the two
//!   contexts vCard can spell, so the merged members depend on the entry (see
//!   `slotted_context`).
//! - `pref` is a rank from 1 to 100, but vCard 3.0 has only a flag. A
//!   preferred entry keeps its rank. The flag can add or remove a preference,
//!   but it cannot change the rank.
//! - The file-as (`X-EVOLUTION-FILE-AS`) is a `fileAs` member of `name` or of
//!   the card. A card with none shows one derived from the name. The save
//!   sends a changed value where the server keeps it, and never sends a
//!   derived value that the user did not change (see `diff_file_as`).
//! - `name.components` is a list with no keys, so it goes back whole and is
//!   merged like an address's components (`merge_named`). A component that `N`
//!   did not state stays. A component with an unchanged value keeps its
//!   unmapped members, mainly its `phonetic` spelling. The server's order
//!   stays, so that opening and closing a contact writes nothing. Before the
//!   merge, components that shared one `N` field are split again (for
//!   example, a double-barrelled given name).
//! - `organizations` entries hold a `sortAs` and `contexts` that `ORG` cannot
//!   carry, so the save patches each member (`organizations/work/name`).
//!   `units` is a list, so it goes back whole. A unit keeps its members when
//!   its name is unchanged, matched by name and not by position.
//! - `addresses` entries cross on two lines: the `ADR` and the `LABEL` with
//!   the written-out address. The save reads them back as one entry and
//!   patches `addresses/<key>/full` with the components.
//! - `nicknames` entries have a `contexts` and a `pref` that `NICKNAME` cannot
//!   carry, so the save patches only the name. The key survives Evolution: EDS
//!   rewrites the line value in place and keeps the parameters.
//! - `links` entries are patched by their URI and their `contexts`, which the
//!   line states in its `TYPE`. The key survives Evolution in the same way.
//! - `calendars` and `schedulingAddresses` entries are patched by their URI
//!   only, and the key survives Evolution. The line name states the `kind`, but the user cannot edit it:
//!   a move to the other field arrives as a deletion and an addition.
//! - `media` entries have no surviving key. The save compares what the `PHOTO`
//!   line states, not the members. The user can edit only the first picture
//!   (see `diff_media`).
//! - `cryptoKeys` entries have no surviving key either. The contact editor
//!   writes each certificate line again on every save. The save pairs the
//!   entries by what the `KEY` line states (see `diff_crypto_keys`).
//! - `anniversaries` entries have no surviving key: EDS rebuilds a birthday
//!   line from a structured field and drops `X-JMAP-KEY`. The save finds the
//!   entry by the date kind and patches the date member by member. This keeps
//!   a `calendarScale` or an untouched point in time.
//! - `onlineServices` entries are patched by their handle, the only part an
//!   `X-JABBER` line states. The `TYPE` on the line is the EDS slot, not the
//!   entry's `contexts`. The handle is the entry's `user`, or the handle in
//!   its `uri`. A rename goes back on the same member. If that is not
//!   possible, the save drops the old `uri`: this is the only place where a
//!   save removes a member the vCard did not show (see `diff_online_services`).
//! - `relatedTo` is keyed by the related entity, so the line shows the key to
//!   the user. An edit withdraws a relation from one entity and adds it to
//!   another. Both changes patch the relation set, so an unstated relation
//!   survives (see `diff_related_to`).
//! - `keywords` is a set, and the tag is the key of its entry. The save patches
//!   `keywords/<tag>`. A tag that `CATEGORIES` could not carry was not shown, so
//!   the save does not touch it (see `diff_keywords`).
//! - `members` (a group card only) is keyed by the member's uid. The vCard
//!   shows only a member already in the address book (see `states_member`),
//!   so the save patches `members/<uid>` by that key and leaves a member the
//!   vCard cannot show untouched (see `diff_members`).
//! - The vCard states only some entries of each keyed map. These have no line:
//!   a title of a `kind` other than `title` and `role`, an address with no
//!   `ADR` field and no written-out form, an organisation with no name and no
//!   unit, an email with no address, a phone with no number, an empty note, a
//!   date with no single day, a link of a kind vCard 3.0 cannot state, a
//!   calendar of neither line kind, and a handle at a service EDS has no field
//!   for. The save must not delete these entries for their absence. It must
//!   also not overwrite them with an addition whose key the reader made by
//!   counting only the visible entries. `diff_entries` and the `states_*`
//!   predicates prevent this. The predicates are next to the emitter, so they
//!   match what the emitter omits.
//!
//! RFC 8620 §5.3 requires every path segment before the last to exist on the
//! object already. Thus the save writes a property whole when the server does
//! not have it.

use std::collections::{BTreeMap, BTreeSet};

use jmap_object_sync::{whole_set_for_star, without_unedited_text};
use jmap_proto::contacts::{
    Address, AddressComponent, Anniversary, Calendar, ContactCard, ContactEmail, ContactPhone,
    CryptoKey, Link, Media, Name, Nickname, Note, OnlineService, OrgUnit, Organization, Relation,
    SchedulingAddress, Title,
};
use jmap_vcard::contact::{old_vendor_name, with_current_vendor_names};
use jmap_vcard::{
    VENDOR_BARE_MEMBERS, VENDOR_LIST_SHOW_ADDRESSES, VENDOR_MEMBER_DETAILS, address_label,
    anniversary_date, maps_context, maps_phone_feature, online_service_handle, online_service_uri,
    restore_address_components, restore_name_components, same_crypto_key, same_photo, same_service,
    states_a_point_in_time, states_address, states_address_component, states_anniversary,
    states_assistant, states_calendar, states_context, states_crypto_key, states_email,
    states_group_kind, states_keyword, states_link, states_manager, states_media, states_member,
    states_name, states_name_component, states_nickname, states_note, states_online_service,
    states_org_unit, states_organization, states_phone, states_phone_feature,
    states_scheduling_address, states_spouse, states_title, title_kind,
};
use serde_json::{Map, Value, json};

use crate::{derived_file_as, member_details, stated_file_as};

type RelationPredicate = fn(&str, &Relation) -> bool;

/// The mapped relation types that have dedicated vCard property lines in EDS.
const MAPPED_RELATIONS: &[(&str, RelationPredicate)] = &[
    ("spouse", states_spouse),
    ("manager", states_manager),
    ("assistant", states_assistant),
];

/// Returns the patch from the server's card to the card that Evolution saved.
/// The patch is empty when the edit changed nothing that the mapping shows.
pub fn diff(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
    let mut patch = diff_edits(current, edited);
    whole_set_for_star(&mut patch, "keywords", current.keywords.as_ref());
    patch
}

fn diff_edits(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
    let patch = diff_from(current, edited);
    if patch.is_empty() {
        return patch;
    }
    without_unedited_text(
        patch,
        &diff_from(&through_libebook(current, edited), edited),
    )
}

/// [`diff`] with an entry for each changed email, phone, tag and list member, also
/// where [`diff`] replaces the whole map.
///
/// A save with a base copy compares the edits entry by entry. Thus, a removal
/// of each email does not remove an email that another client added.
/// [`complete_entries`] joins the entries again where the patch needs it.
pub(crate) fn diff_by_entry(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
    let mut patch = diff_edits(current, edited);
    split_whole_map(&mut patch, "emails", current.emails.as_ref());
    split_whole_map(&mut patch, "phones", current.phones.as_ref());
    split_whole_map(&mut patch, "keywords", current.keywords.as_ref());
    split_whole_map(&mut patch, "members", current.members.as_ref());
    split_member_details(&mut patch, current);
    patch
}

/// Replaces the member details in `patch` with one entry for each changed member.
fn split_member_details(patch: &mut Map<String, Value>, current: &ContactCard) {
    let Some(wanted) = patch.remove(VENDOR_MEMBER_DETAILS) else {
        return;
    };
    let mut wanted = wanted.as_object().cloned().unwrap_or_default();
    for (uid, held) in member_details(&with_current_vendor_names(current)) {
        if wanted.get(&uid) == Some(&held) {
            wanted.remove(&uid);
        } else {
            wanted.entry(uid).or_insert(Value::Null);
        }
    }
    for (uid, detail) in wanted {
        patch.insert(detail_path(&uid), detail);
    }
}

fn detail_path(uid: &str) -> String {
    format!("{VENDOR_MEMBER_DETAILS}/{}", escape(uid))
}

/// Joins the entries for the member details in `patch` into the whole property.
///
/// The details of a member that `patch` removes go with it. A member that another
/// client removed gets no details.
fn join_member_details(
    patch: &mut Map<String, Value>,
    current: &ContactCard,
    edited: &ContactCard,
) {
    let current = &*with_current_vendor_names(current);
    let held = member_details(current);
    let mut details = held.clone();
    let uids = held.iter().map(|(uid, _)| uid.clone());
    let uids: BTreeSet<String> = uids
        .chain(member_details(edited).into_iter().map(|(uid, _)| uid))
        .collect();
    for uid in uids {
        let entry = patch.remove(&detail_path(&uid));
        let member = patch.get(&format!("members/{}", escape(&uid)));
        if member.or(entry.as_ref()) == Some(&Value::Null) {
            details.remove(&uid);
        } else if let Some(detail) = entry
            && (member.is_some() || shows_member(current, &uid))
        {
            details.insert(uid, detail);
        }
    }
    if details != held {
        let details = (!details.is_empty()).then_some(Value::Object(details));
        patch.insert(
            VENDOR_MEMBER_DETAILS.to_owned(),
            details.unwrap_or(Value::Null),
        );
    }
}

/// Replaces a `property` entry of `patch` with one entry for each key.
///
/// A `null` removes each entry of `held`, the map of the server copy.
fn split_whole_map<T>(
    patch: &mut Map<String, Value>,
    property: &str,
    held: Option<&BTreeMap<String, T>>,
) {
    match patch.remove(property) {
        Some(Value::Null) => {
            for key in held.into_iter().flat_map(BTreeMap::keys) {
                patch.insert(format!("{property}/{}", escape(key)), Value::Null);
            }
        }
        Some(Value::Object(entries)) => {
            for (key, entry) in entries {
                patch.insert(format!("{property}/{}", escape(&key)), entry);
            }
        }
        Some(other) => {
            patch.insert(property.to_owned(), other);
        }
        None => {}
    }
}

/// Makes the entries of [`diff_by_entry`] a valid patch of `current`.
///
/// RFC 8620 §5.3: the parent of a patch path must exist. A card with no entries
/// gets the whole map. A patch that removes each entry removes the map.
pub(crate) fn complete_entries(
    patch: &mut Map<String, Value>,
    current: &ContactCard,
    edited: &ContactCard,
) {
    join_entries(
        patch,
        "emails",
        current.emails.as_ref(),
        edited.emails.as_ref(),
    );
    join_entries(
        patch,
        "phones",
        current.phones.as_ref(),
        edited.phones.as_ref(),
    );
    join_keywords(patch, current, edited);
    whole_set_for_star(patch, "keywords", current.keywords.as_ref());
    join_member_details(patch, current, edited);
    if current.members.as_ref().is_none_or(BTreeMap::is_empty) {
        join_entries::<bool>(patch, "members", None, edited.members.as_ref());
    }
}

fn join_keywords(patch: &mut Map<String, Value>, current: &ContactCard, edited: &ContactCard) {
    join_entries(
        patch,
        "keywords",
        current.keywords.as_ref(),
        edited.keywords.as_ref(),
    );
}

fn join_entries<T>(
    patch: &mut Map<String, Value>,
    property: &str,
    held: Option<&BTreeMap<String, T>>,
    edited: Option<&BTreeMap<String, T>>,
) {
    let prefix = format!("{property}/");
    let paths: Vec<String> = patch
        .keys()
        .filter(|path| path.starts_with(&prefix))
        .cloned()
        .collect();
    if paths.is_empty() {
        return;
    }
    let held = held.filter(|held| !held.is_empty());
    let Some(held) = held else {
        // No parent on the server: send the added entries as the whole map.
        let mut entries = Map::new();
        for key in edited.into_iter().flat_map(BTreeMap::keys) {
            if let Some(entry) = patch.remove(&format!("{prefix}{}", escape(key)))
                && !entry.is_null()
            {
                entries.insert(key.clone(), entry);
            }
        }
        for path in &paths {
            patch.remove(path);
        }
        if !entries.is_empty() {
            patch.insert(property.to_owned(), Value::Object(entries));
        }
        return;
    };
    let removes_each = held
        .keys()
        .all(|key| patch.get(&format!("{prefix}{}", escape(key))) == Some(&Value::Null));
    if removes_each && paths.iter().all(|path| patch[path].is_null()) {
        for path in &paths {
            patch.remove(path);
        }
        patch.insert(property.to_owned(), Value::Null);
    }
}

/// The card with the text changes that EDS makes without an edit.
///
/// The vCard changes each CR LF or CR to LF, and each NUL to U+FFFD. When the
/// contact editor writes a simple text field back, libebook also trims ASCII
/// whitespace. The editor does not show each entry, so `edited` tells which of
/// the two occurred.
/// Blank text stays, because an entry with no text is a removed entry.
/// EDS keeps the spaces in the fields of a structured name or address.
fn through_libebook(card: &ContactCard, edited: &ContactCard) -> ContactCard {
    let mut edited = edited.clone();
    let saved: BTreeMap<String, &mut String> = simple_texts(&mut edited).into_iter().collect();
    let mut card = card.clone();
    for (place, text) in simple_texts(&mut card) {
        let line_ends = in_libebook(text);
        let trimmed = line_ends.trim_ascii();
        *text = if trimmed.is_empty() || saved.get(&place).is_some_and(|saved| **saved == line_ends)
        {
            line_ends
        } else {
            trimmed.to_owned()
        };
    }
    let name = card.name.iter_mut().flat_map(|name| &mut name.components);
    for component in name.flatten() {
        component.value = in_libebook(&component.value);
    }
    for address in card.addresses.iter_mut().flat_map(|a| a.values_mut()) {
        for component in address.components.iter_mut().flatten() {
            component.value = in_libebook(&component.value);
        }
    }
    card
}

/// The text with LF line ends, and U+FFFD for each NUL.
fn in_libebook(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\0', "\u{fffd}")
}

/// The texts that the contact editor shows in a simple text field, by their place in the card.
fn simple_texts(card: &mut ContactCard) -> Vec<(String, &mut String)> {
    let mut texts = Vec::new();
    let full = card.name.iter_mut().flat_map(|name| &mut name.full);
    texts.extend(full.map(|text| ("name".to_owned(), text)));
    for (key, nickname) in card.nicknames.iter_mut().flatten() {
        texts.push((format!("nicknames/{key}"), &mut nickname.name));
    }
    for (key, email) in card.emails.iter_mut().flatten() {
        texts.push((format!("emails/{key}"), &mut email.address));
    }
    for (key, phone) in card.phones.iter_mut().flatten() {
        texts.push((format!("phones/{key}"), &mut phone.number));
    }
    for (key, organization) in card.organizations.iter_mut().flatten() {
        let name = organization.name.iter_mut();
        texts.extend(name.map(|text| (format!("organizations/{key}"), text)));
        let units = organization.units.iter_mut().flatten();
        for (at, unit) in units.filter(|unit| states_org_unit(unit)).enumerate() {
            texts.push((format!("organizations/{key}/{at}"), &mut unit.name));
        }
    }
    for (key, title) in card.titles.iter_mut().flatten() {
        texts.push((format!("titles/{key}"), &mut title.name));
    }
    for (key, address) in card.addresses.iter_mut().flatten() {
        let full = address.full.iter_mut();
        texts.extend(full.map(|text| (format!("addresses/{key}"), text)));
    }
    for (key, note) in card.notes.iter_mut().flatten() {
        texts.push((format!("notes/{key}"), &mut note.note));
    }
    texts
}

fn diff_from(current: &ContactCard, edited: &ContactCard) -> Map<String, Value> {
    let current = &*with_current_vendor_names(current);
    let edited = &*with_current_vendor_names(edited);
    let mut patch = Map::new();
    diff_name(
        &mut patch,
        without_file_as(current.name.as_ref()).as_ref(),
        without_file_as(edited.name.as_ref()).as_ref(),
    );
    diff_file_as(&mut patch, current, edited);
    diff_nicknames(
        &mut patch,
        current.nicknames.as_ref(),
        edited.nicknames.as_ref(),
    );
    // The vCard of a group shows its `EMAIL` lines as members, not as the
    // group addresses (RFC 9553 §2.3.1), so the edit cannot change them.
    if !states_group_kind(current.kind.as_deref()) && !states_group_kind(edited.kind.as_deref()) {
        diff_emails(&mut patch, current.emails.as_ref(), edited.emails.as_ref());
    }
    diff_phones(&mut patch, current.phones.as_ref(), edited.phones.as_ref());
    diff_organizations(
        &mut patch,
        current.organizations.as_ref(),
        edited.organizations.as_ref(),
    );
    diff_titles(&mut patch, current.titles.as_ref(), edited.titles.as_ref());
    diff_addresses(
        &mut patch,
        current.addresses.as_ref(),
        edited.addresses.as_ref(),
    );
    diff_notes(&mut patch, current.notes.as_ref(), edited.notes.as_ref());
    diff_anniversaries(
        &mut patch,
        current.anniversaries.as_ref(),
        edited.anniversaries.as_ref(),
    );
    diff_links(&mut patch, current.links.as_ref(), edited.links.as_ref());
    diff_calendars(
        &mut patch,
        current.calendars.as_ref(),
        edited.calendars.as_ref(),
    );
    diff_scheduling_addresses(
        &mut patch,
        current.scheduling_addresses.as_ref(),
        edited.scheduling_addresses.as_ref(),
    );
    diff_media(&mut patch, current.media.as_ref(), edited.media.as_ref());
    diff_crypto_keys(
        &mut patch,
        current.crypto_keys.as_ref(),
        edited.crypto_keys.as_ref(),
    );
    diff_online_services(
        &mut patch,
        current.online_services.as_ref(),
        edited.online_services.as_ref(),
    );
    diff_related_to(
        &mut patch,
        current.related_to.as_ref(),
        edited.related_to.as_ref(),
    );
    diff_keywords(&mut patch, current, edited);
    diff_members(
        &mut patch,
        current.members.as_ref(),
        edited.members.as_ref(),
    );
    diff_member_vendor_extra(&mut patch, current, edited);
    diff_list_show_addresses(&mut patch, current, edited);
    patch
}

/// Removes from the server each vendor property that `patch` writes under its
/// new name and `current` still has under its old name.
pub(crate) fn remove_old_vendor_names(patch: &mut Map<String, Value>, current: &ContactCard) {
    let old: Vec<String> = patch
        .keys()
        .filter_map(|name| old_vendor_name(name))
        .filter(|name| current.extra.contains_key(name))
        .collect();
    patch.extend(old.into_iter().map(|name| (name, Value::Null)));
}

/// Patches the mapped relations (`spouse`, `manager`, `assistant`). The line
/// shows the key, so an edit withdraws a relation and adds a relation.
///
/// RFC 9553 §2.1.8 keys `relatedTo` by the related entity. RFC 9555 §2.9.5
/// lets that key be a person's name and not a `uid`. Thus a respelled name is
/// a different entity, and the line stated only the relation type of the old
/// entity. The save withdraws only that relation type:
///
/// - A name removed from the field loses that relation. The entry goes too if
///   that relation was all it held. If the entry also has an unmapped relation
///   (for example `kin`), the entry stays and only the mapped relation goes.
/// - A name added to the field gains the relation. If the card already has an
///   entry with that name, it is the same entity, so the save adds the type to
///   the set. A relation that the user cannot see stays.
fn diff_related_to(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Relation>>,
    edited: Option<&BTreeMap<String, Relation>>,
) {
    let empty = BTreeMap::new();
    let current = current.unwrap_or(&empty);
    let edited = edited.unwrap_or(&empty);

    let mut changes_found = false;
    for &(_, predicate) in MAPPED_RELATIONS {
        let shown: BTreeSet<&String> = current
            .iter()
            .filter(|(key, rel)| predicate(key, rel))
            .map(|(key, _)| key)
            .collect();
        let wanted: BTreeSet<&String> = edited
            .iter()
            .filter(|(key, rel)| predicate(key, rel))
            .map(|(key, _)| key)
            .collect();
        if shown != wanted {
            changes_found = true;
            break;
        }
    }

    if !changes_found {
        return;
    }

    // RFC 8620 §5.3: a card with no `relatedTo` has no path to patch into, so
    // write the property whole.
    if current.is_empty() {
        let wanted_map: BTreeMap<&String, &Relation> = edited
            .iter()
            .filter(|(key, rel)| {
                MAPPED_RELATIONS
                    .iter()
                    .any(|&(_, predicate)| predicate(key, rel))
            })
            .collect();
        if !wanted_map.is_empty() {
            patch.insert("relatedTo".to_owned(), json_of(&wanted_map));
        }
        return;
    }

    // The edit removed every mapped relation, and the vCard showed every
    // relation on the server: remove the whole property.
    let any_wanted = edited.iter().any(|(key, rel)| {
        MAPPED_RELATIONS
            .iter()
            .any(|&(_, predicate)| predicate(key, rel))
    });
    let all_current_shown = current.iter().all(|(key, relation)| {
        relation.extra.keys().all(|member| member == "@type")
            && relation.relation.as_ref().is_some_and(|kinds| {
                !kinds.is_empty()
                    && kinds.keys().all(|kind| {
                        MAPPED_RELATIONS
                            .iter()
                            .any(|&(mapped, predicate)| mapped == kind && predicate(key, relation))
                    })
            })
    });

    if !any_wanted && all_current_shown {
        patch.insert("relatedTo".to_owned(), Value::Null);
        return;
    }

    for &(kind, predicate) in MAPPED_RELATIONS {
        let shown: BTreeMap<&String, &Relation> = current
            .iter()
            .filter(|(key, rel)| predicate(key, rel))
            .collect();
        let wanted: BTreeMap<&String, &Relation> = edited
            .iter()
            .filter(|(key, rel)| predicate(key, rel))
            .collect();

        if shown.keys().eq(wanted.keys()) {
            continue;
        }

        // Relations of this kind that the edit withdrew.
        for (&key, relation) in shown.iter().filter(|(key, _)| !wanted.contains_key(*key)) {
            let path = format!("relatedTo/{}", escape(key));
            let is_only_this_kind = relation.extra.keys().all(|member| member == "@type")
                && relation.relation.iter().flatten().all(|(k, _)| k == kind);

            let is_gaining_other_kind = MAPPED_RELATIONS
                .iter()
                .filter(|&(other_kind, _)| *other_kind != kind)
                .any(|&(_, other_pred)| {
                    edited.get(key).is_some_and(|r| other_pred(key, r))
                        && !current.get(key).is_some_and(|r| other_pred(key, r))
                });

            if is_only_this_kind && !is_gaining_other_kind {
                patch.insert(path, Value::Null);
            } else {
                patch.insert(format!("{path}/relation/{kind}"), Value::Null);
            }
        }

        // Relations of this kind that the edit added.
        for (&key, relation) in wanted.iter().filter(|(key, _)| !shown.contains_key(*key)) {
            let path = format!("relatedTo/{}", escape(key));
            match current.get(key) {
                Some(existing) => match existing.relation.is_some() {
                    true => {
                        patch.insert(format!("{path}/relation/{kind}"), Value::Bool(true));
                    }
                    false => {
                        patch.insert(format!("{path}/relation"), json!({kind: true}));
                    }
                },
                None => {
                    // An earlier mapped kind can have written this entity whole
                    // from the same `edited` value, with this kind included. A
                    // patch into a sub-path of that create is forbidden by
                    // RFC 8620 §5.3, so do not write again.
                    if !patch.contains_key(&path) {
                        patch.insert(path, json_of(relation));
                    }
                }
            }
        }
    }
}

/// Patches group membership (`members`). Only a group card has this property.
///
/// The vCard shows only a member already in the address book ([`states_member`]):
/// an `EMAIL` destination line carries the member's `X-EVOLUTION-DEST-CONTACT-UID`.
/// An edit adds or removes one such line, so the save patches `members/<uid>` by
/// that key. A server-only member detail the vCard cannot show stays untouched.
fn diff_members(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, bool>>,
    edited: Option<&BTreeMap<String, bool>>,
) {
    let empty = BTreeMap::new();
    let current = current.unwrap_or(&empty);
    let edited = edited.unwrap_or(&empty);

    let shown: BTreeSet<&String> = current
        .iter()
        .filter(|&(uid, &active)| states_member(uid, active))
        .map(|(uid, _)| uid)
        .collect();
    let wanted: BTreeSet<&String> = edited
        .iter()
        .filter(|&(uid, &active)| states_member(uid, active))
        .map(|(uid, _)| uid)
        .collect();
    if shown == wanted {
        return;
    }

    // RFC 8620 §5.3: a card with no `members` has no path to patch into, so
    // write the property whole.
    if current.is_empty() {
        if !wanted.is_empty() {
            let whole: BTreeMap<&String, bool> = wanted.iter().map(|&uid| (uid, true)).collect();
            patch.insert("members".to_owned(), json_of(&whole));
        }
        return;
    }

    for &uid in shown.difference(&wanted) {
        patch.insert(format!("members/{}", escape(uid)), Value::Null);
    }
    for &uid in wanted.difference(&shown) {
        patch.insert(format!("members/{}", escape(uid)), Value::Bool(true));
    }
}

/// Patches the vendor contact-list extras (a destination the address book
/// cannot show as a member, and a cached display name or email for a shown
/// member). Neither has a vCard-visible key list to diff entry by entry
/// (see `jmap-vcard`'s `read_group_email_entry`), so a change writes the
/// whole vendor property. Without this, an edit that only adds or changes
/// one of these never reaches the server: `diff_members` patches `members`
/// alone, and these two properties live outside it in `extra`.
///
/// The written value keeps each entry and field that the vCard did not show,
/// as [`merge_named`] does for a list.
fn diff_member_vendor_extra(
    patch: &mut Map<String, Value>,
    current: &ContactCard,
    edited: &ContactCard,
) {
    let wanted = [
        (VENDOR_MEMBER_DETAILS, merge_member_details(current, edited)),
        (
            VENDOR_BARE_MEMBERS,
            merge_bare_members(
                current.extra.get(VENDOR_BARE_MEMBERS),
                edited.extra.get(VENDOR_BARE_MEMBERS),
            ),
        ),
    ];
    for (key, wanted) in wanted {
        if current.extra.get(key) == wanted.as_ref() {
            continue;
        }
        patch.insert(key.to_owned(), wanted.unwrap_or(Value::Null));
    }
}

/// Whether a destination line shows this `name` or `email` field.
fn shows_destination_field(field: &str, value: &Value) -> bool {
    matches!(field, "name" | "email")
        && value.as_str().is_some_and(|text| states_member(text, true))
}

/// Whether the vCard shows `uid` as a member of `card`.
fn shows_member(card: &ContactCard, uid: &str) -> bool {
    card.members
        .as_ref()
        .and_then(|members| members.get(uid))
        .is_some_and(|&active| states_member(uid, active))
}

/// Returns the member details to write: the edited ones, plus each field the
/// vCard did not show. A member that the user removed loses its details.
fn merge_member_details(current: &ContactCard, edited: &ContactCard) -> Option<Value> {
    let details = |card: &ContactCard| {
        card.extra
            .get(VENDOR_MEMBER_DETAILS)
            .and_then(Value::as_object)
            .cloned()
    };
    let mut wanted = details(edited).unwrap_or_default();
    for (uid, detail) in details(current).unwrap_or_default() {
        let shown = shows_member(current, &uid);
        if shown && !shows_member(edited, &uid) {
            continue;
        }
        let Some(fields) = detail.as_object() else {
            // The vCard cannot show a detail that is not an object.
            wanted.entry(uid).or_insert(detail);
            continue;
        };
        let hidden: Vec<_> = fields
            .iter()
            .filter(|(field, value)| !shown || !shows_destination_field(field, value))
            .collect();
        if hidden.is_empty() {
            continue;
        }
        if let Some(entry) = wanted
            .entry(uid)
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
        {
            for (field, value) in hidden {
                entry.entry(field.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    (!wanted.is_empty()).then_some(Value::Object(wanted))
}

/// Returns the bare destinations to write. A list has no keys, so the merge
/// matches by the shown address. A destination with no shown address stays
/// in its place, and a matched one keeps its fields that the vCard did not
/// show.
fn merge_bare_members(current: Option<&Value>, edited: Option<&Value>) -> Option<Value> {
    let shown_email = |item: &Value| {
        item.get("email")
            .filter(|email| shows_destination_field("email", email))
            .cloned()
    };
    let items =
        |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
    let mut spare = items(edited);
    let mut merged = Vec::new();
    for item in items(current) {
        let Some(email) = shown_email(&item) else {
            merged.push(item);
            continue;
        };
        let Some(index) = spare
            .iter()
            .position(|candidate| shown_email(candidate).as_ref() == Some(&email))
        else {
            continue;
        };
        let mut kept = spare.remove(index);
        if let (Some(kept_fields), Some(fields)) = (kept.as_object_mut(), item.as_object()) {
            for (field, value) in fields {
                if !shows_destination_field(field, value) {
                    kept_fields
                        .entry(field.clone())
                        .or_insert_with(|| value.clone());
                }
            }
        }
        merged.push(kept);
    }
    merged.extend(spare);
    (!merged.is_empty()).then_some(Value::Array(merged))
}

/// Patches the tags one at a time, so a tag that a different client added stays.
///
/// A keyword is a bare string, and it is the key of its entry: the patch sets
/// `keywords/<tag>` to `true` or to `null`. A cleared field gives
/// `"keywords": null`, which asks for the RFC 9553 §2.8.2 default of no tags.
///
/// [`states_keyword`] checks the server's set. The user did not see a tag that
/// `CATEGORIES` could not carry, so its absence is not a removal. When the user
/// adds the same tag, the user's value wins.
///
/// The edited side needs no check: each tag on it comes from a content line,
/// and RFC 9553 admits any string as a keyword.
fn diff_keywords(patch: &mut Map<String, Value>, current: &ContactCard, edited: &ContactCard) {
    let empty = BTreeMap::new();
    let held = current.keywords.as_ref().unwrap_or(&empty);
    let wanted = edited.keywords.as_ref().unwrap_or(&empty);
    let path = |tag: &str| format!("keywords/{}", escape(tag));
    for (tag, set) in held {
        if states_keyword(tag, set) && !wanted.contains_key(tag) {
            patch.insert(path(tag), Value::Null);
        }
    }
    for (tag, set) in wanted {
        if held.get(tag) != Some(set) {
            patch.insert(path(tag), set.clone());
        }
    }
    join_keywords(patch, current, edited);
}

/// `name` with no file-as member. [`diff_file_as`] patches that member.
fn without_file_as(name: Option<&Name>) -> Option<Name> {
    name.map(|name| {
        let mut name = name.clone();
        name.extra.retain(|k, _| k != "fileAs" && k != "file_as");
        name
    })
}

/// Patches the file-as (`X-EVOLUTION-FILE-AS`, the File under field).
///
/// The server can state it in `name` or in the card. Evolution shows that
/// value, or one derived from the name when the card states none. A derived
/// value that the user did not change does not go to the server. This
/// includes a derived value that Evolution updates after a name edit.
fn diff_file_as(patch: &mut Map<String, Value>, current: &ContactCard, edited: &ContactCard) {
    let wanted = edited
        .name
        .as_ref()
        .and_then(|name| {
            name.extra
                .get("fileAs")
                .or_else(|| name.extra.get("file_as"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let path = match stated_file_as(current) {
        Some((path, stated)) => {
            if wanted == Some(stated.as_str()) {
                return;
            }
            path
        }
        None => {
            let Some(wanted) = wanted else {
                return;
            };
            if derived_file_as(current).as_deref() == Some(wanted)
                || derived_file_as(edited).as_deref() == Some(wanted)
            {
                return;
            }
            "name/fileAs"
        }
    };
    let value = wanted.map_or(Value::Null, |text| Value::String(text.to_owned()));
    let Some(key) = path.strip_prefix("name/") else {
        patch.insert(path.to_owned(), value);
        return;
    };
    match patch.get_mut("name") {
        // The name goes whole, with its file-as.
        Some(Value::Null) => {}
        Some(Value::Object(name)) => {
            if value.is_null() {
                name.remove(key);
            } else {
                name.insert(key.to_owned(), value);
            }
        }
        Some(_) => {}
        None => match current.name.as_ref() {
            // A cleared file-as that was all of the name clears the name.
            Some(name)
                if value.is_null()
                    && without_file_as(Some(name)).as_ref() == Some(&Name::default()) =>
            {
                patch.insert("name".to_owned(), Value::Null);
            }
            Some(_) => {
                patch.insert(path.to_owned(), value);
            }
            None if !value.is_null() => {
                patch.insert("name".to_owned(), json!({ key: value }));
            }
            None => {}
        },
    }
}

/// Whether `name` has a member that `FN` and `N` do not show, for example
/// `defaultSeparator`. A cleared name keeps such members.
fn has_unmapped_name_metadata(name: &Name) -> bool {
    let mut hidden = name.clone();
    hidden.full = None;
    hidden.components = name
        .components
        .as_ref()
        .map(|components| {
            components
                .iter()
                .filter(|c| !states_name_component(c))
                .cloned()
                .collect::<Vec<_>>()
        })
        .filter(|components| !components.is_empty());
    hidden.extra.retain(|k, _| k != "fileAs" && k != "file_as");
    hidden != Name::default()
}

fn diff_name(patch: &mut Map<String, Value>, current: Option<&Name>, edited: Option<&Name>) {
    let current_stated = current.is_some_and(states_name);
    let edited_stated = edited.is_some_and(states_name);

    if !current_stated && !edited_stated {
        return;
    }

    let (Some(current), Some(edited)) = (current, edited) else {
        match (current, edited) {
            (Some(current), None) => {
                if has_unmapped_name_metadata(current) {
                    if current.full.is_some() {
                        patch.insert("name/full".to_owned(), Value::Null);
                    }
                    // Clear only the components that `N` showed. Keep the others,
                    // as an edit does.
                    let components = current.components.as_deref().unwrap_or_default();
                    let kept: Vec<_> = components
                        .iter()
                        .filter(|c| !states_name_component(c))
                        .collect();
                    if kept.len() != components.len() {
                        patch.insert(
                            "name/components".to_owned(),
                            if kept.is_empty() {
                                Value::Null
                            } else {
                                json_of(&kept)
                            },
                        );
                    }
                } else {
                    patch.insert("name".to_owned(), Value::Null);
                }
            }
            (None, Some(edited)) => {
                patch.insert("name".to_owned(), json_of(edited));
            }
            _ => {}
        }
        return;
    };

    let current_full = current.full.as_deref().filter(|full| !full.is_empty());
    let edited_full = edited.full.as_deref().filter(|full| !full.is_empty());
    if current_full != edited_full {
        patch.insert(
            "name/full".to_owned(),
            edited_full.map_or(Value::Null, |full| Value::String(full.to_owned())),
        );
    }

    // The component list has no keys, so it goes back whole and is merged like
    // an address's components. First split the components that shared one `N`
    // field (for example, a double-barrelled given name). Otherwise the merge
    // reads both halves as deleted and replaced by their join.
    let current_components = current.components.as_deref().unwrap_or_default();
    let merged = merge_named(
        current_components,
        &restore_name_components(
            current_components,
            edited.components.as_deref().unwrap_or_default(),
        ),
        |component| (&component.kind, &component.value),
        states_name_component,
    );
    let merged = (!merged.is_empty()).then_some(merged);
    if current.components.as_ref().filter(|c| !c.is_empty()) != merged.as_ref() {
        patch.insert(
            "name/components".to_owned(),
            merged.map_or(Value::Null, |components| json_of(&components)),
        );
    }
}

fn diff_nicknames(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Nickname>>,
    edited: Option<&BTreeMap<String, Nickname>>,
) {
    diff_entries(
        patch,
        "nicknames",
        current,
        edited,
        states_nickname,
        |patch, path, old, new| {
            // Only the name crosses the vCard, so only the name can change.
            if old.name != new.name {
                patch.insert(format!("{path}/name"), Value::String(new.name.clone()));
            }
        },
    );
}

fn entry_pref(pref: Option<u32>, extra: &BTreeMap<String, Value>) -> Option<u32> {
    pref.or_else(|| {
        extra
            .get("pref")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
    })
}

fn diff_emails(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, ContactEmail>>,
    edited: Option<&BTreeMap<String, ContactEmail>>,
) {
    let edited = rekey_by_value(current, edited, states_email, |email| &email.address);
    diff_entries(
        patch,
        "emails",
        current,
        edited.as_ref(),
        states_email,
        |patch, path, old, new| {
            if old.address != new.address {
                patch.insert(
                    format!("{path}/address"),
                    Value::String(new.address.clone()),
                );
            }
            diff_flags(
                patch,
                path,
                "contexts",
                &old.contexts,
                &new.contexts,
                maps_context,
                maps_context,
            );
            diff_pref(
                patch,
                path,
                entry_pref(old.pref, &old.extra),
                entry_pref(new.pref, &new.extra),
            );
        },
    );
}

/// Puts each edited email and phone under the key of the `base` entry with the same value.
///
/// The edit and the server copy then name an entry with the same key, also when
/// the contact editor numbered the lines again. See [`rekey_by_value`].
pub(crate) fn rekey_to_base(base: &ContactCard, card: &mut ContactCard) {
    card.emails = rekey_by_value(
        base.emails.as_ref(),
        card.emails.as_ref(),
        states_email,
        |email| &email.address,
    );
    card.phones = rekey_by_value(
        base.phones.as_ref(),
        card.phones.as_ref(),
        states_phone,
        |phone| &phone.number,
    );
}

/// Gives each email and phone that the user added a key that the server copy does not use.
///
/// An added entry is one with no key in `base`. Another client can add an entry
/// with the same key, so a change of that entry replaces the other entry.
pub(crate) fn rekey_added(base: &ContactCard, server: &ContactCard, card: &mut ContactCard) {
    rekey_new_keys(
        base.emails.as_ref(),
        server.emails.as_ref(),
        card.emails.as_mut(),
    );
    rekey_new_keys(
        base.phones.as_ref(),
        server.phones.as_ref(),
        card.phones.as_mut(),
    );
}

fn rekey_new_keys<T>(
    base: Option<&BTreeMap<String, T>>,
    server: Option<&BTreeMap<String, T>>,
    edited: Option<&mut BTreeMap<String, T>>,
) {
    let (Some(server), Some(edited)) = (server, edited) else {
        return;
    };
    let in_base = |key: &String| base.is_some_and(|base| base.contains_key(key));
    let clashing: Vec<String> = edited
        .keys()
        .filter(|key| !in_base(key) && server.contains_key(*key))
        .cloned()
        .collect();
    let mut taken: BTreeSet<String> = server.keys().chain(edited.keys()).cloned().collect();
    taken.extend(base.into_iter().flat_map(BTreeMap::keys).cloned());
    for key in clashing {
        let free = free_key(&key, &taken);
        taken.insert(free.clone());
        if let Some(entry) = edited.remove(&key) {
            edited.insert(free, entry);
        }
    }
}

/// Returns the part of a card that the patch entry `path` changes, for the
/// conflict check of a save with a base copy.
///
/// An entry of `emails`, `phones` or `keywords`, a member of a list and its details are
/// units of their own, so that changes of two different entries do not conflict. Every
/// other property is one unit.
pub(crate) fn conflict_unit(path: &str) -> String {
    let mut segments = path.splitn(3, '/');
    let property = segments.next().unwrap_or(path);
    match (property, segments.next()) {
        ("emails" | "phones" | "keywords" | "members" | VENDOR_MEMBER_DETAILS, Some(key)) => {
            format!("{property}/{key}")
        }
        _ => property.to_owned(),
    }
}

fn diff_phones(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, ContactPhone>>,
    edited: Option<&BTreeMap<String, ContactPhone>>,
) {
    let edited = rekey_by_value(current, edited, states_phone, |phone| &phone.number);
    diff_entries(
        patch,
        "phones",
        current,
        edited.as_ref(),
        states_phone,
        |patch, path, old, new| {
            if old.number != new.number {
                patch.insert(format!("{path}/number"), Value::String(new.number.clone()));
            }
            diff_flags(
                patch,
                path,
                "contexts",
                &old.contexts,
                &new.contexts,
                maps_context,
                slotted_context(&old.contexts),
            );
            diff_flags(
                patch,
                path,
                "features",
                &old.features,
                &new.features,
                maps_phone_feature,
                slotted_feature(&old.features),
            );
            diff_pref(
                patch,
                path,
                entry_pref(old.pref, &old.extra),
                entry_pref(new.pref, &new.extra),
            );
        },
    );
}

fn diff_organizations(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Organization>>,
    edited: Option<&BTreeMap<String, Organization>>,
) {
    diff_entries(
        patch,
        "organizations",
        current,
        edited,
        states_organization,
        |patch, path, old, new| {
            let old_name = old.name.as_deref().filter(|name| !name.is_empty());
            let new_name = new.name.as_deref().filter(|name| !name.is_empty());
            if old_name != new_name {
                patch.insert(
                    format!("{path}/name"),
                    new_name.map_or(Value::Null, |name| Value::String(name.to_owned())),
                );
            }
            let units = merge_units(old.units.as_deref(), new.units.as_deref());
            if old.units.as_deref().filter(|u| !u.is_empty()) != units.as_deref() {
                patch.insert(
                    format!("{path}/units"),
                    units.map_or(Value::Null, |units| json_of(&units)),
                );
            }
        },
    );
}

fn diff_titles(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Title>>,
    edited: Option<&BTreeMap<String, Title>>,
) {
    diff_entries(
        patch,
        "titles",
        current,
        edited,
        states_title,
        |patch, path, old, new| {
            if old.name != new.name {
                patch.insert(format!("{path}/name"), Value::String(new.name.clone()));
            }
            // A TITLE that became a ROLE, or the reverse. Compare with the
            // default kind, so that a card with no kind does not get one.
            let kind = title_kind(new.kind.as_deref());
            if title_kind(old.kind.as_deref()) != kind {
                patch.insert(format!("{path}/kind"), Value::String(kind.to_owned()));
            }
        },
    );
}

fn diff_addresses(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Address>>,
    edited: Option<&BTreeMap<String, Address>>,
) {
    diff_entries(
        patch,
        "addresses",
        current,
        edited,
        states_address,
        |patch, path, old, new| {
            let components = merge_components(old.components.as_deref(), new.components.as_deref());
            if old.components.as_deref().filter(|c| !c.is_empty()) != components.as_deref() {
                patch.insert(
                    format!("{path}/components"),
                    components.map_or(Value::Null, |components| json_of(&components)),
                );
            }
            // Compare the `LABEL` line as the emitter writes it. An empty
            // written-out address has no line, so no label is not a clear.
            let label = address_label(new);
            if address_label(old) != label {
                patch.insert(
                    format!("{path}/full"),
                    label.map_or(Value::Null, |full| Value::String(full.to_owned())),
                );
            }
            diff_flags(
                patch,
                path,
                "contexts",
                &old.contexts,
                &new.contexts,
                maps_context,
                slotted_context(&old.contexts),
            );
            diff_pref(
                patch,
                path,
                entry_pref(old.pref, &old.extra),
                entry_pref(new.pref, &new.extra),
            );
        },
    );
}

fn diff_notes(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Note>>,
    edited: Option<&BTreeMap<String, Note>>,
) {
    diff_entries(
        patch,
        "notes",
        current,
        edited,
        states_note,
        |patch, path, old, new| {
            // Only the text crosses the vCard, so only the text can change.
            if old.note != new.note {
                patch.insert(format!("{path}/note"), Value::String(new.note.clone()));
            }
        },
    );
}

fn diff_links(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Link>>,
    edited: Option<&BTreeMap<String, Link>>,
) {
    diff_entries(
        patch,
        "links",
        current,
        edited,
        states_link,
        |patch, path, old, new| {
            if old.uri != new.uri {
                patch.insert(format!("{path}/uri"), Value::String(new.uri.clone()));
            }
            if old.kind != new.kind {
                patch.insert(format!("{path}/kind"), value_or_null(new.kind.as_ref()));
            }
            diff_flags(
                patch,
                path,
                "contexts",
                &old.contexts,
                &new.contexts,
                maps_context,
                maps_context,
            );
        },
    );
}

/// Patches the scheduling addresses (`CALADRURI`) by their URI.
///
/// The line states no other member, so an edit keeps the `pref`, `contexts`
/// and `label` of the server's entry. EDS has no field for the line and keeps
/// it with its `X-JMAP-KEY` when the contact editor saves.
fn diff_scheduling_addresses(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, SchedulingAddress>>,
    edited: Option<&BTreeMap<String, SchedulingAddress>>,
) {
    diff_entries(
        patch,
        "schedulingAddresses",
        current,
        edited,
        states_scheduling_address,
        |patch, path, old, new| {
            if old.uri != new.uri {
                patch.insert(format!("{path}/uri"), Value::String(new.uri.clone()));
            }
        },
    );
}

/// Patches the "Hide addresses" box of a contact list
/// (`X-EVOLUTION-LIST-SHOW-ADDRESSES`).
///
/// The contact list editor writes the line on each save. EDS reads a list
/// with no line as `FALSE`, so an absent flag and `false` are the same value.
/// Thus a first save with the default box writes nothing. A server value
/// that is not a boolean shows as `FALSE` too.
fn diff_list_show_addresses(
    patch: &mut Map<String, Value>,
    current: &ContactCard,
    edited: &ContactCard,
) {
    if !states_group_kind(current.kind.as_deref()) || !states_group_kind(edited.kind.as_deref()) {
        return;
    }
    let shows = |card: &ContactCard| {
        card.extra
            .get(VENDOR_LIST_SHOW_ADDRESSES)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    if shows(current) != shows(edited) {
        patch.insert(
            VENDOR_LIST_SHOW_ADDRESSES.to_owned(),
            Value::Bool(shows(edited)),
        );
    }
}

/// Patches the calendaring resources, which cross on two lines (`CALURI` and
/// `FBURL`).
///
/// The save patches only the URI, as for a link: the other members have no
/// parameter on these lines. The line name states the `kind`, but the user
/// cannot edit it. A move to the other field arrives as a deletion and an
/// addition.
///
/// The key survives Evolution. In libebook-contacts 3.52, a set on
/// `E_CONTACT_CALENDAR_URI` or `E_CONTACT_FREEBUSY_URL` rewrites the value of
/// the first line of that name in place. It keeps the parameters, also
/// `X-JMAP-KEY`, as a set on the home page does. The user can edit only that
/// first line. Other lines of the same name pass through and keep their keys.
fn diff_calendars(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Calendar>>,
    edited: Option<&BTreeMap<String, Calendar>>,
) {
    diff_entries(
        patch,
        "calendars",
        current,
        edited,
        states_calendar,
        |patch, path, old, new| {
            if old.uri != new.uri {
                patch.insert(format!("{path}/uri"), Value::String(new.uri.clone()));
            }
            if old.kind != new.kind {
                patch.insert(format!("{path}/kind"), value_or_null(new.kind.as_ref()));
            }
        },
    );
}

/// Patches the contact's photo, the only media kind that a vCard 3.0 `PHOTO`
/// line states and an Evolution user can change.
///
/// The key does not survive: EDS rebuilds the line from its photo and drops
/// the parameters, as for a date. Thus [`rekey_keyless`] pairs a keyless
/// picture with the picture it replaced. In libebook-contacts 3.52,
/// `E_CONTACT_PHOTO` reports the first `PHOTO` line. A `set` rewrites that line
/// in place and keeps the other lines and their keys. A clear removes only that
/// line. Thus the other pictures come back with their keys.
///
/// [`same_photo`] compares the lines, not the members. A read-back entry can
/// differ from the original: a `data:` URI can lose its base64 padding, and a
/// stated media type becomes `mediaType`. A member comparison would rewrite an
/// untouched picture on each save. When the line changed, the save patches
/// each of `uri` and `mediaType` that differs.
///
/// A server-stated `blobId` photo (RFC 9610 section 2) is resolved locally
/// into an inline `uri` so EDS can show it (`resolve_inline_photos` in
/// `lib.rs`). A vCard has no `blobId` property, so a read-back entry never
/// carries one. [`same_photo`] treats a `blobId` on either side as the whole
/// comparison, so it reads every such photo as edited even when the line is
/// unchanged. Compare the rendered forms instead in that case.
fn diff_media(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Media>>,
    edited: Option<&BTreeMap<String, Media>>,
) {
    let edited = rekey_keyless(current, edited, states_media, |_, _| true);
    diff_entries(
        patch,
        "media",
        current,
        edited.as_ref(),
        states_media,
        |patch, path, old, new| {
            // A `PHOTO` line always states a photo, so `kind` cannot change.
            if old.blob_id.is_some() && new.blob_id.is_none() && same_resolved_photo(old, new) {
                return;
            }
            if same_photo(old, new) {
                return;
            }
            if old.uri != new.uri {
                patch.insert(format!("{path}/uri"), value_or_null(new.uri.as_ref()));
            }
            if old.blob_id != new.blob_id {
                patch.insert(
                    format!("{path}/blobId"),
                    new.blob_id
                        .as_ref()
                        .map_or(Value::Null, |id| Value::String(id.to_string())),
                );
            }
            if old.media_type != new.media_type {
                patch.insert(
                    format!("{path}/mediaType"),
                    value_or_null(new.media_type.as_ref()),
                );
            }
        },
    );
}

/// Patches the certificates and public keys (RFC 9553 §2.6.1).
///
/// The Certificates tab of the Evolution contact editor removes each `KEY`
/// line with `TYPE=X509` or `TYPE=PGP` on every save. Then it writes the list
/// again with no `X-JMAP-KEY` and no `PREF` (`extract_certs` in
/// `e-contact-editor.c`). Thus [`rekey_crypto_keys`] pairs the entries by the
/// line. A paired entry is unchanged, so the save keeps its `pref` and the
/// members the line cannot show. An entry with no pair is an addition or a
/// removal. The editor can also replace the bytes of a certificate, but that
/// edit has no key either, so it is a removal and an addition.
fn diff_crypto_keys(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, CryptoKey>>,
    edited: Option<&BTreeMap<String, CryptoKey>>,
) {
    let edited = rekey_crypto_keys(current, edited);
    // A paired entry states the same line, so it has nothing to patch.
    diff_entries(
        patch,
        "cryptoKeys",
        current,
        edited.as_ref(),
        states_crypto_key,
        |_, _, _, _| {},
    );
}

/// Gives each edited crypto key the key of a server entry with the same line,
/// and gives an addition a key that no server entry has.
///
/// The reader names a keyless line `k1`, `k2` and so on. Such a key can name a
/// different server entry, so a key alone does not pair two entries.
fn rekey_crypto_keys(
    current: Option<&BTreeMap<String, CryptoKey>>,
    edited: Option<&BTreeMap<String, CryptoKey>>,
) -> Option<BTreeMap<String, CryptoKey>> {
    let edited = edited?;
    let empty = BTreeMap::new();
    let current = current.unwrap_or(&empty);
    let mut unclaimed: Vec<(&String, &CryptoKey)> = current
        .iter()
        .filter(|(_, entry)| states_crypto_key(entry))
        .collect();
    let mut taken: BTreeSet<String> = current.keys().cloned().collect();
    let mut rekeyed = BTreeMap::new();
    let mut added = Vec::new();
    for (key, entry) in edited {
        match unclaimed
            .iter()
            .position(|(_, old)| same_crypto_key(old, entry))
        {
            Some(index) => {
                rekeyed.insert(unclaimed.remove(index).0.clone(), entry.clone());
            }
            None => added.push((key, entry)),
        }
    }
    for (key, entry) in added {
        let key = free_key(key, &taken);
        taken.insert(key.clone());
        rekeyed.insert(key, entry.clone());
    }
    Some(rekeyed)
}

/// Whether two media entries render to the same `PHOTO` line, ignoring `blobId`.
///
/// [`same_photo`] takes a `blobId` on either side as the whole answer, so it
/// cannot tell a resolved `blobId` photo apart from an edited one once the
/// read-back drops the `blobId`. Clearing it on both sides first falls
/// through to [`same_photo`]'s own rendered-form comparison.
fn same_resolved_photo(one: &Media, other: &Media) -> bool {
    let mut one = one.clone();
    one.blob_id = None;
    let mut other = other.clone();
    other.blob_id = None;
    same_photo(&one, &other)
}

fn diff_online_services(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, OnlineService>>,
    edited: Option<&BTreeMap<String, OnlineService>>,
) {
    diff_entries(
        patch,
        "onlineServices",
        current,
        edited,
        states_online_service,
        |patch, path, old, new| {
            // Compare the stated handle, not `user`. A handle read from a `uri`
            // comes back as `user`, and a member comparison sees an edit.
            let handle = online_service_handle(new);
            if online_service_handle(old) != handle {
                // RFC 9553 §2.3.2 requires at least one of `uri` or `user`.
                // A cleared handle leaves neither, so remove the entry
                // instead of writing both fields null.
                if handle.is_none() {
                    patch.insert(path.to_owned(), Value::Null);
                    return;
                }
                // Write the rename on its source member. An entry with only a
                // URI gets a new URI with the same scheme.
                let rebuilt = match (&old.user, handle) {
                    (None, Some(handle)) => new
                        .service
                        .as_deref()
                        .or(old.service.as_deref())
                        .and_then(|service| online_service_uri(service, handle)),
                    _ => None,
                };
                match rebuilt {
                    Some(uri) => {
                        patch.insert(format!("{path}/uri"), Value::String(uri));
                    }
                    // Otherwise write `user` and drop the old URI. The URI cannot
                    // be rebuilt, and it names the old handle. `merge_units`
                    // drops a renamed unit's `sortAs` for the same reason.
                    None => {
                        patch.insert(format!("{path}/user"), value_or_null(new.user.as_ref()));
                        if old.uri.is_some() {
                            patch.insert(format!("{path}/uri"), Value::Null);
                        }
                    }
                }
            }
            // The property name states the service, so a change means the key
            // arrived on a different service's line. Compare per RFC 9553 §2.3.2,
            // so the server's spelling stays.
            if !same_service(old.service.as_deref(), new.service.as_deref()) {
                patch.insert(
                    format!("{path}/service"),
                    value_or_null(new.service.as_ref()),
                );
            }
        },
    );
}

fn diff_anniversaries(
    patch: &mut Map<String, Value>,
    current: Option<&BTreeMap<String, Anniversary>>,
    edited: Option<&BTreeMap<String, Anniversary>>,
) {
    // Pair a keyless date by its kind. Evolution has one field per kind.
    let edited = rekey_keyless(current, edited, states_anniversary, |old, new| {
        old.kind == new.kind
    });
    diff_entries(
        patch,
        "anniversaries",
        current,
        edited.as_ref(),
        states_anniversary,
        |patch, path, old, new| {
            // The line states the kind: a birthday became a wedding day, or the
            // reverse.
            if old.kind != new.kind {
                patch.insert(format!("{path}/kind"), Value::String(new.kind.clone()));
            }
            if anniversary_date(old) == anniversary_date(new) {
                return;
            }
            let Some(date) = new.date.as_ref() else {
                return;
            };
            // Patch a day member by member, so other members (for example
            // `calendarScale`) stay. A day replaces a point in time whole,
            // because they are different object types.
            if states_a_point_in_time(old) {
                patch.insert(format!("{path}/date"), date.clone());
                return;
            }
            for member in ["year", "month", "day"] {
                let Some(value) = date.get(member) else {
                    continue;
                };
                if old.date.as_ref().and_then(|old| old.get(member)) != Some(value) {
                    patch.insert(format!("{path}/date/{member}"), value.clone());
                }
            }
        },
    );
}

/// Returns the edited entries of a keyed map under the server's keys, for maps
/// whose key does not survive Evolution.
///
/// Most maps cross with their key in `X-JMAP-KEY`. The dates and the pictures
/// do not: EDS rebuilds those lines from structured fields and drops the
/// parameters (libebook-contacts 3.52 keeps them only on untouched lines).
/// Thus a keyless entry pairs with a server entry that `pairs_with` accepts:
/// the same date kind, or for a picture the first one. Evolution edits only
/// the first `PHOTO` line.
///
/// Candidates pair in order. An entry with a surviving key keeps it and is not
/// a candidate. Otherwise every save swaps two birthdays, of which Evolution
/// shows only the first.
///
/// Only visible entries are candidates, and an invisible entry's key does not
/// count as surviving. The reader makes keys by counting visible entries, so a
/// picture can get the key of a hidden logo. [`diff_entries`] then keeps the
/// invisible entry's key free.
fn rekey_keyless<T: Clone>(
    current: Option<&BTreeMap<String, T>>,
    edited: Option<&BTreeMap<String, T>>,
    is_visible: impl Fn(&T) -> bool,
    pairs_with: impl Fn(&T, &T) -> bool,
) -> Option<BTreeMap<String, T>> {
    let edited = edited?;
    let empty = BTreeMap::new();
    let current = current.unwrap_or(&empty);
    let survived = |key: &String| current.get(key).is_some_and(&is_visible);
    let mut unclaimed: Vec<(&String, &T)> = current
        .iter()
        .filter(|(key, entry)| is_visible(entry) && !edited.contains_key(*key))
        .collect();

    let mut rekeyed = BTreeMap::new();
    for (key, entry) in edited {
        let key = match survived(key) {
            true => key.clone(),
            false => match unclaimed.iter().position(|(_, old)| pairs_with(old, entry)) {
                Some(index) => unclaimed.remove(index).0.clone(),
                None => key.clone(),
            },
        };
        rekeyed.insert(key, entry.clone());
    }
    Some(rekeyed)
}

/// Returns the edited entries under the server keys of the entries with the same value.
///
/// The contact editor writes each `EMAIL` and `TEL` line again without its
/// `X-JMAP-KEY`, so the reader numbers the lines in their order. Without this
/// step, the save removes the server entry and adds a new one. Then the parts
/// that the line cannot show, for example a label, go away.
///
/// An entry keeps its own key when the visible server entry under it has the same
/// value. Otherwise it takes the key of a free visible server entry with the same
/// value. Each other entry keeps its own key, or gets a free key when a paired
/// entry took it.
fn rekey_by_value<T: Clone>(
    current: Option<&BTreeMap<String, T>>,
    edited: Option<&BTreeMap<String, T>>,
    is_visible: impl Fn(&T) -> bool,
    value: impl Fn(&T) -> &str,
) -> Option<BTreeMap<String, T>> {
    let edited = edited?;
    let Some(current) = current else {
        return Some(edited.clone());
    };
    let same = |key: &String, entry: &T| {
        current
            .get(key)
            .is_some_and(|old| is_visible(old) && value(old) == value(entry))
    };
    let mut paired: BTreeMap<&String, &String> = edited
        .iter()
        .filter(|(key, entry)| same(key, entry))
        .map(|(key, _)| (key, key))
        .collect();
    for (key, entry) in edited {
        if paired.contains_key(key) {
            continue;
        }
        let free = current.iter().find(|(server_key, old)| {
            is_visible(old)
                && value(old) == value(entry)
                && !paired.values().any(|taken| taken == server_key)
        });
        if let Some((server_key, _)) = free {
            paired.insert(key, server_key);
        }
    }

    let mut rekeyed: BTreeMap<String, T> = paired
        .iter()
        .map(|(key, server_key)| ((*server_key).clone(), edited[*key].clone()))
        .collect();
    let mut taken: BTreeSet<String> = current.keys().cloned().collect();
    taken.extend(rekeyed.keys().cloned());
    for (key, entry) in edited.iter().filter(|(key, _)| !paired.contains_key(key)) {
        let key = match rekeyed.contains_key(key) {
            true => free_key(key, &taken),
            false => key.clone(),
        };
        taken.insert(key.clone());
        rekeyed.insert(key, entry.clone());
    }
    Some(rekeyed)
}

/// Returns the address components to write: the `ADR` values, plus the
/// components that `ADR` has no field for.
///
/// A list has no keys, so [`merge_named`] merges by kind and value. A kept
/// component keeps its unmapped members, mainly its `phonetic` spelling.
/// [`restore_address_components`] first splits the values that one `ADR` field
/// joined (a street name and its house number).
///
/// An empty edited list is also merged and is not a clear. An `ADR` with all
/// fields cleared, and an address shown only on `LABEL`, both arrive empty.
fn merge_components(
    current: Option<&[AddressComponent]>,
    edited: Option<&[AddressComponent]>,
) -> Option<Vec<AddressComponent>> {
    let current = current.unwrap_or_default();
    let edited = restore_address_components(current, edited.unwrap_or_default());
    let merged = merge_named(
        current,
        &edited,
        |component| (&component.kind, &component.value),
        states_address_component,
    );
    (!merged.is_empty()).then_some(merged)
}

/// Merges a keyless list of named parts (address or name components), which
/// the save writes whole.
///
/// `named` gives the pair that identifies a part. A part with an unchanged
/// pair stays as the server's copy, with its unmapped members. The merge walks
/// the server's list, so an invisible part keeps its position. Thus opening
/// and closing a contact writes nothing. New parts follow in vCard order.
///
/// `was_stated` has the same function as in [`diff_flags`]: a missing part is
/// a deletion only if the line stated it. It checks the whole part, not the
/// kind, because the line omits an empty part even when it has a field.
fn merge_named<T: Clone>(
    current: &[T],
    edited: &[T],
    named: impl Fn(&T) -> (&str, &str),
    was_stated: impl Fn(&T) -> bool,
) -> Vec<T> {
    let mut spare: Vec<&T> = edited.iter().collect();
    let mut merged: Vec<T> = Vec::new();
    for part in current {
        let same = |candidate: &&T| named(candidate) == named(part);
        match spare.iter().position(same) {
            // The part is still on the line: keep the server's copy.
            Some(index) => {
                spare.remove(index);
                merged.push(part.clone());
            }
            // The part is not on the line: keep it if the line never stated it.
            None if !was_stated(part) => merged.push(part.clone()),
            None => {}
        }
    }
    merged.extend(spare.into_iter().cloned());
    merged
}

/// Returns the units to write: the names that `ORG` states, each with the
/// other members of the server's unit of that name.
///
/// A list has no keys, so the merge matches by name. A unit's `sortAs` follows
/// its name. A renamed unit loses its `sortAs`, because the hint is for the
/// old name.
///
/// A missing unit is a deletion only if the line stated it (the `was_stated`
/// rule of [`merge_named`]). A unit with no name has no `ORG` component, so a
/// name match cannot find it. Each such unit goes back after the surviving
/// visible unit that it followed, or at the front. Thus opening and closing a
/// contact writes nothing. The original index is not used, because it moves
/// when an earlier unit is deleted.
///
/// A renamed unit pairs in order with a visible unit that has no other match.
/// It takes that unit's position for the unnamed units, but not its `sortAs`.
///
/// Thus an empty edited list is also merged and is not a deletion of all
/// units. An organisation with only unnamed units states none of them.
fn merge_units(current: Option<&[OrgUnit]>, edited: Option<&[OrgUnit]>) -> Option<Vec<OrgUnit>> {
    let current = current.unwrap_or_default();
    let edited = edited.unwrap_or_default();

    let mut spare: Vec<usize> = current
        .iter()
        .enumerate()
        .filter(|(_, unit)| states_org_unit(unit))
        .map(|(index, _)| index)
        .collect();
    let mut origin_of: Vec<Option<usize>> = Vec::with_capacity(edited.len());
    for unit in edited {
        let origin = spare
            .iter()
            .position(|&index| current[index].name == unit.name)
            .map(|position| spare.remove(position));
        origin_of.push(origin);
    }
    let unresolved_edited: Vec<usize> = origin_of
        .iter()
        .enumerate()
        .filter(|(_, origin)| origin.is_none())
        .map(|(position, _)| position)
        .collect();
    for (edited_position, original_index) in unresolved_edited.into_iter().zip(spare) {
        origin_of[edited_position] = Some(original_index);
    }

    let mut merged: Vec<OrgUnit> = Vec::with_capacity(edited.len());
    let mut merged_index_of: BTreeMap<usize, usize> = BTreeMap::new();
    for (unit, origin) in edited.iter().zip(origin_of) {
        let resolved = match origin {
            Some(original_index) => {
                merged_index_of.insert(original_index, merged.len());
                if current[original_index].name == unit.name {
                    current[original_index].clone()
                } else {
                    unit.clone()
                }
            }
            None => unit.clone(),
        };
        merged.push(resolved);
    }

    let mut anchor: Option<usize> = None;
    let mut shift = 0;
    let mut offset = 0;
    for (index, unit) in current.iter().enumerate() {
        if states_org_unit(unit) {
            if let Some(&position) = merged_index_of.get(&index) {
                anchor = Some(position + shift);
                offset = 0;
            }
        } else {
            let insert_at = anchor
                .map_or(offset, |position| position + 1 + offset)
                .min(merged.len());
            merged.insert(insert_at, unit.clone());
            shift += 1;
            offset += 1;
        }
    }
    (!merged.is_empty()).then_some(merged)
}

/// Patches a keyed map over the entries that the vCard stated. The save writes
/// added entries whole and sets removed entries to null. `diff_entry` compares
/// kept entries member by member.
///
/// The user did not see an invisible entry, so its absence is not an edit:
///
/// - The save never sets it to null.
/// - The save writes a first visible entry by path into the property, because
///   the property exists on the server.
/// - The save moves an addition to a free key if an invisible entry holds its
///   key. The reader makes keys by counting visible entries, so a new title
///   can get the key of a hidden title.
/// - The save writes nothing for an edited entry that is equal to the
///   invisible entry under its key. Thus `diff(card, card)` stays empty.
fn diff_entries<T: serde::Serialize>(
    patch: &mut Map<String, Value>,
    property: &str,
    current: Option<&BTreeMap<String, T>>,
    edited: Option<&BTreeMap<String, T>>,
    is_visible: impl Fn(&T) -> bool,
    diff_entry: impl Fn(&mut Map<String, Value>, &str, &T, &T),
) {
    let empty = BTreeMap::new();
    let current = current.unwrap_or(&empty);
    let edited = edited.unwrap_or(&empty);
    let visible: BTreeMap<&String, &T> = current
        .iter()
        .filter(|(_, entry)| is_visible(entry))
        .collect();
    let hides_something = visible.len() < current.len();

    if visible.is_empty() && edited.is_empty() {
        return;
    }
    if visible.is_empty() && !hides_something {
        patch.insert(property.to_owned(), json_of(edited));
        return;
    }
    if edited.is_empty() {
        if hides_something {
            for key in visible.keys() {
                patch.insert(format!("{property}/{}", escape(key)), Value::Null);
            }
        } else {
            patch.insert(property.to_owned(), Value::Null);
        }
        return;
    }

    let mut taken: BTreeSet<String> = current.keys().cloned().collect();
    for (key, entry) in edited {
        match visible.get(key) {
            Some(existing) => {
                let path = format!("{property}/{}", escape(key));
                diff_entry(patch, &path, existing, entry);
            }
            None if current
                .get(key)
                .is_some_and(|hidden| json_of(hidden) == json_of(entry)) => {}
            None => {
                let key = free_key(key, &taken);
                patch.insert(format!("{property}/{}", escape(&key)), json_of(entry));
                taken.insert(key);
            }
        }
    }
    for key in visible.keys().filter(|key| !edited.contains_key(**key)) {
        patch.insert(format!("{property}/{}", escape(key)), Value::Null);
    }
}

/// Returns the key for an added entry: its own key, or the first free variant.
fn free_key(wanted: &str, taken: &BTreeSet<String>) -> String {
    if !taken.contains(wanted) {
        return wanted.to_owned();
    }
    (2..)
        .map(|index| format!("{wanted}-{index}"))
        .find(|candidate| !taken.contains(candidate))
        .expect("an unbounded sequence has a free element")
}

/// Returns whether the line stated this `contexts` key. [`diff_flags`] uses it
/// before it reads an absent context as a removal.
///
/// vCard 3.0 has no `TYPE` for a `school` context (see [`maps_context`]). Of
/// the two contexts it has, an `ADR` or a `TEL` states only one. EDS puts a
/// line with both into two editor fields, and an edit of one rewrites the
/// line. The omitted context depends on the entry. See
/// [`jmap_vcard::states_context`].
///
/// `EMAIL` uses only [`maps_context`]. EDS files an email line by position
/// (`E_CONTACT_EMAIL_1` to `_4`), not by `TYPE`, so both contexts cross.
fn slotted_context(contexts: &Option<Value>) -> impl Fn(&str) -> bool + '_ {
    move |key| maps_context(key) && states_context(contexts.as_ref(), key)
}

/// Returns whether the `TEL` line stated this `features` key, as
/// [`slotted_context`] does for contexts.
///
/// EDS also picks the phone field by `TYPE`. A voice and fax number fills two
/// separate fields, and with no context it fills no field. See
/// [`jmap_vcard::states_phone_feature`].
fn slotted_feature(features: &Option<Value>) -> impl Fn(&str) -> bool + '_ {
    move |key| maps_phone_feature(key) && states_phone_feature(features.as_ref(), key)
}

/// Patches a boolean map: replaces the members that the mapping can spell and
/// keeps the others.
///
/// The two predicates are different. `was_stated` tells if the line stated the
/// member, so its absence is a removal. `is_mapped` tells if the mapping can
/// read the member, so its presence is an addition. They differ where a line
/// states one of several members ([`slotted_context`], [`slotted_feature`]).
/// If a user moves a number from Home to Business, the old line did not state
/// the new context. A `was_stated` gate on additions then leaves no context.
fn diff_flags(
    patch: &mut Map<String, Value>,
    path: &str,
    property: &str,
    current: &Option<Value>,
    edited: &Option<Value>,
    is_mapped: impl Fn(&str) -> bool,
    was_stated: impl Fn(&str) -> bool,
) {
    let mut merged: Map<String, Value> = match current {
        Some(Value::Object(flags)) => flags.clone(),
        _ => Map::new(),
    };
    merged.retain(|key, _| !was_stated(key));
    if let Some(Value::Object(flags)) = edited {
        merged.extend(
            flags
                .iter()
                .filter(|(key, _)| is_mapped(key))
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }

    let merged = (!merged.is_empty()).then_some(Value::Object(merged));
    let current_normalized = match current {
        Some(Value::Object(flags)) if !flags.is_empty() => current.as_ref(),
        _ => None,
    };
    if current_normalized != merged.as_ref() {
        patch.insert(format!("{path}/{property}"), merged.unwrap_or(Value::Null));
    }
}

/// Patches `pref`. vCard 3.0 has only a flag, so an existing server rank stays.
fn diff_pref(
    patch: &mut Map<String, Value>,
    path: &str,
    current: Option<u32>,
    edited: Option<u32>,
) {
    let wanted = edited.and(current.or(edited));
    if wanted != current {
        patch.insert(
            format!("{path}/pref"),
            wanted.map_or(Value::Null, |rank| Value::Number(rank.into())),
        );
    }
}

/// Escapes a map key for a JSON Pointer (RFC 6901 §3).
fn escape(key: &str) -> String {
    jmap_proto::text::escape_pointer_segment(key)
}

fn value_or_null(value: Option<&String>) -> Value {
    value.map_or(Value::Null, |value| Value::String(value.clone()))
}

/// Serialisation cannot fail: a type built from a vCard holds only strings,
/// numbers and maps of them.
fn json_of<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stalwart refuses the path `keywords/*`.
    #[test]
    fn a_tag_that_is_a_star_goes_out_in_the_whole_set() {
        let card = |tags: Value| -> ContactCard {
            serde_json::from_value(json!({"@type": "Card", "version": "1.0", "keywords": tags}))
                .unwrap()
        };
        let current = card(json!({"work": true, "old": true}));
        let edited = card(json!({"work": true, "*": true}));
        let whole = json!({"keywords": {"work": true, "*": true}});
        assert_eq!(Value::Object(diff(&current, &edited)), whole);

        let mut patch = diff_by_entry(&current, &edited);
        let entries = json!({"keywords/old": null, "keywords/*": true});
        assert_eq!(Value::Object(patch.clone()), entries);
        complete_entries(&mut patch, &current, &edited);
        assert_eq!(Value::Object(patch), whole);
    }

    #[test]
    fn free_key_keeps_the_wanted_key_when_nothing_holds_it() {
        let taken: BTreeSet<String> = ["t1".to_owned()].into_iter().collect();
        assert_eq!(free_key("t2", &taken), "t2");
    }

    #[test]
    fn free_key_counts_up_past_every_variant_already_taken() {
        let taken: BTreeSet<String> = ["t2".to_owned(), "t2-2".to_owned()].into_iter().collect();
        assert_eq!(free_key("t2", &taken), "t2-3");
    }

    /// A new relation with two mapped kinds (one name in both the Manager and
    /// Assistant fields) is one whole-object create. RFC 8620 §5.3 forbids a
    /// patch into a sub-path that the same patch creates.
    #[test]
    fn a_new_relation_stating_two_mapped_kinds_at_once_is_written_once() {
        let current: BTreeMap<String, Relation> = [("Alex Spouse".to_owned(), {
            let mut v = Relation::default();
            v.relation = Some([("spouse".to_owned(), json!(true))].into());
            v
        })]
        .into();
        let mut edited = current.clone();
        edited.insert("Jordan Multi".to_owned(), {
            let mut v = Relation::default();
            v.relation = Some(
                [
                    ("manager".to_owned(), json!(true)),
                    ("assistant".to_owned(), json!(true)),
                ]
                .into(),
            );
            v
        });

        let mut patch = Map::new();
        diff_related_to(&mut patch, Some(&current), Some(&edited));

        let new_entity_keys: Vec<&String> = patch
            .keys()
            .filter(|key| key.contains("Jordan Multi"))
            .collect();
        assert_eq!(
            new_entity_keys,
            vec!["relatedTo/Jordan Multi"],
            "a create and a reach into its own not-yet-existing sub-path in \
             the same patch: {patch:?}"
        );
        assert_eq!(
            patch["relatedTo/Jordan Multi"]["relation"],
            json!({"manager": true, "assistant": true}),
            "{patch:?}"
        );
    }

    #[test]
    fn adding_a_member_to_a_group_card_patches_it_in() {
        let current: BTreeMap<String, bool> = [("a".to_owned(), true)].into();
        let edited: BTreeMap<String, bool> =
            [("a".to_owned(), true), ("b".to_owned(), true)].into();

        let mut patch = Map::new();
        diff_members(&mut patch, Some(&current), Some(&edited));

        assert_eq!(
            patch,
            Map::from_iter([("members/b".to_owned(), json!(true))])
        );
    }

    #[test]
    fn removing_a_member_from_a_group_card_patches_it_out() {
        let current: BTreeMap<String, bool> =
            [("a".to_owned(), true), ("b".to_owned(), true)].into();
        let edited: BTreeMap<String, bool> = [("a".to_owned(), true)].into();

        let mut patch = Map::new();
        diff_members(&mut patch, Some(&current), Some(&edited));

        assert_eq!(
            patch,
            Map::from_iter([("members/b".to_owned(), Value::Null)])
        );
    }

    #[test]
    fn an_unchanged_membership_patches_nothing() {
        let current: BTreeMap<String, bool> =
            [("a".to_owned(), true), ("b".to_owned(), true)].into();
        let edited = current.clone();

        let mut patch = Map::new();
        diff_members(&mut patch, Some(&current), Some(&edited));

        assert!(patch.is_empty(), "{patch:?}");
    }

    /// A new group card with no `members` path yet to patch into (RFC 8620
    /// §5.3) writes the whole property once.
    #[test]
    fn a_first_member_on_a_card_with_none_yet_writes_the_whole_property() {
        let edited: BTreeMap<String, bool> = [("a".to_owned(), true)].into();

        let mut patch = Map::new();
        diff_members(&mut patch, None, Some(&edited));

        assert_eq!(
            patch,
            Map::from_iter([("members".to_owned(), json!({"a": true}))])
        );
    }

    /// A contact list with `extra` and the shown member `a`.
    fn group(extra: BTreeMap<String, Value>) -> ContactCard {
        let mut card = ContactCard::default();
        card.members = Some([("a".to_owned(), true)].into());
        card.extra = extra;
        card
    }

    /// Adding a bare member (a destination with no address-book member) on
    /// an edit writes the whole vendor property, since it has no key to
    /// patch into entry by entry.
    #[test]
    fn adding_a_bare_member_patches_the_whole_vendor_property() {
        let current: BTreeMap<String, Value> = BTreeMap::new();
        let edited: BTreeMap<String, Value> = [(
            VENDOR_BARE_MEMBERS.to_owned(),
            json!([{"email": "outsider@example.com"}]),
        )]
        .into();

        let mut patch = Map::new();
        diff_member_vendor_extra(&mut patch, &group(current), &group(edited));

        assert_eq!(
            patch,
            Map::from_iter([(
                VENDOR_BARE_MEMBERS.to_owned(),
                json!([{"email": "outsider@example.com"}])
            )])
        );
    }

    /// Changing a member's cached display name writes the whole vendor
    /// property, same reason as a bare member.
    #[test]
    fn changing_a_member_detail_patches_the_whole_vendor_property() {
        let current: BTreeMap<String, Value> = [(
            VENDOR_MEMBER_DETAILS.to_owned(),
            json!({"a": {"name": "Old Name"}}),
        )]
        .into();
        let edited: BTreeMap<String, Value> = [(
            VENDOR_MEMBER_DETAILS.to_owned(),
            json!({"a": {"name": "New Name"}}),
        )]
        .into();

        let mut patch = Map::new();
        diff_member_vendor_extra(&mut patch, &group(current), &group(edited));

        assert_eq!(
            patch,
            Map::from_iter([(
                VENDOR_MEMBER_DETAILS.to_owned(),
                json!({"a": {"name": "New Name"}})
            )])
        );
    }

    /// Removing the last bare member clears the vendor property with `null`,
    /// the RFC 8620 §5.3 default for an absent property.
    #[test]
    fn removing_the_last_bare_member_clears_the_vendor_property() {
        let current: BTreeMap<String, Value> = [(
            VENDOR_BARE_MEMBERS.to_owned(),
            json!([{"email": "outsider@example.com"}]),
        )]
        .into();
        let edited: BTreeMap<String, Value> = BTreeMap::new();

        let mut patch = Map::new();
        diff_member_vendor_extra(&mut patch, &group(current), &group(edited));

        assert_eq!(
            patch,
            Map::from_iter([(VENDOR_BARE_MEMBERS.to_owned(), Value::Null)])
        );
    }

    /// An unchanged vendor extra patches nothing.
    #[test]
    fn unchanged_member_vendor_extra_patches_nothing() {
        let current: BTreeMap<String, Value> = [(
            VENDOR_MEMBER_DETAILS.to_owned(),
            json!({"a": {"name": "Same Name"}}),
        )]
        .into();
        let edited = current.clone();

        let mut patch = Map::new();
        diff_member_vendor_extra(&mut patch, &group(current), &group(edited));

        assert!(patch.is_empty(), "{patch:?}");
    }

    #[derive(Clone, serde::Serialize)]
    struct Entry {
        visible: bool,
        text: &'static str,
    }

    fn is_visible(entry: &Entry) -> bool {
        entry.visible
    }

    fn overwrite(patch: &mut Map<String, Value>, path: &str, _current: &Entry, edited: &Entry) {
        patch.insert(path.to_owned(), json_of(edited));
    }

    /// The reader counts only visible entries, so a new title can get the key
    /// of a hidden title (see [`diff_entries`]). The addition moves to a free
    /// key and does not overwrite the hidden entry.
    #[test]
    fn an_addition_that_lands_on_a_hidden_entrys_key_is_moved_off_it() {
        let current: BTreeMap<String, Entry> = [
            (
                "t1".to_owned(),
                Entry {
                    visible: true,
                    text: "CEO",
                },
            ),
            (
                "t2".to_owned(),
                Entry {
                    visible: false,
                    text: "Secret",
                },
            ),
        ]
        .into_iter()
        .collect();
        let edited: BTreeMap<String, Entry> = [
            (
                "t1".to_owned(),
                Entry {
                    visible: true,
                    text: "CEO",
                },
            ),
            (
                "t2".to_owned(),
                Entry {
                    visible: true,
                    text: "New title",
                },
            ),
        ]
        .into_iter()
        .collect();

        let mut patch = Map::new();
        diff_entries(
            &mut patch,
            "titles",
            Some(&current),
            Some(&edited),
            is_visible,
            overwrite,
        );

        assert_eq!(
            patch.get("titles/t2-2"),
            Some(&json!({"visible": true, "text": "New title"}))
        );
        assert_eq!(
            patch.get("titles/t2"),
            None,
            "the hidden entry must not be overwritten"
        );
        assert!(patch.contains_key("titles/t1"));
    }

    /// A card that keeps a hidden photo under its own key has no diff to
    /// itself. The save neither copies the photo to a free key nor touches it.
    #[test]
    fn a_hidden_photo_unchanged_under_its_own_key_patches_nothing() {
        let card: ContactCard = serde_json::from_value(json!({
            "@type": "Card",
            "version": "1.0",
            "uid": "u1",
            "media": {"p1": {"@type": "Media", "kind": "photo", "uri": "aaa://0.jpg"}},
        }))
        .expect("a ContactCard");
        assert!(!states_media(&card.media.as_ref().expect("media")["p1"]));

        assert_eq!(diff(&card, &card), Map::new());
    }

    /// A photo the server states as `blobId` (RFC 9610 section 2) is resolved
    /// locally into an inline `uri` so EDS can show it (`resolve_inline_photos`
    /// in `lib.rs`). The vCard read back from EDS states the same bytes, but a
    /// vCard has no `blobId` property to state. A save must not read the
    /// missing `blobId` as an edit and re-send the photo as a plain `uri`,
    /// which would also drop the `blobId` link the untouched photo still has.
    #[test]
    fn an_unchanged_blob_id_photo_resolved_to_the_same_bytes_patches_nothing() {
        let uri = "data:image/jpeg;base64,aGVsbG8=".to_owned();
        let mut current = BTreeMap::new();
        current.insert(
            "p1".to_owned(),
            Media::from_blob_id("B1")
                .with_kind("photo")
                .with_uri(uri.clone())
                .with_media_type("image/jpeg"),
        );
        let mut edited = BTreeMap::new();
        edited.insert(
            "p1".to_owned(),
            Media::new(uri)
                .with_kind("photo")
                .with_media_type("image/jpeg"),
        );

        let mut patch = Map::new();
        diff_media(&mut patch, Some(&current), Some(&edited));

        assert_eq!(patch, Map::new());
    }

    /// The contact editor of Evolution 3.57 and later writes the photo again
    /// with `TYPE="X-EVOLUTION-UNKNOWN"` on each save, so it reads back with no
    /// media type. The bytes are the same, so a rename must not send the photo.
    #[test]
    fn a_photo_read_back_with_no_type_and_the_same_bytes_patches_nothing() {
        for blob_id in [Some("B5"), None] {
            let mut old = Media::new("data:image/x-test;base64,aGVsbG8=")
                .with_kind("photo")
                .with_media_type("image/x-test");
            if let Some(blob_id) = blob_id {
                old = old.with_blob_id(blob_id);
            }
            let current = BTreeMap::from([("p1".to_owned(), old)]);
            let edited = BTreeMap::from([(
                "p1".to_owned(),
                Media::new("data:;base64,aGVsbG8=").with_kind("photo"),
            )]);

            let mut patch = Map::new();
            diff_media(&mut patch, Some(&current), Some(&edited));

            assert_eq!(patch, Map::new(), "blobId {blob_id:?}");
        }
    }

    /// A photo with new bytes and no type replaces the old one. The save
    /// clears the old type, as no type is known for the new bytes.
    #[test]
    fn a_photo_with_new_bytes_and_no_type_patches_the_uri_and_the_type() {
        let current = BTreeMap::from([(
            "p1".to_owned(),
            Media::from_blob_id("B5")
                .with_kind("photo")
                .with_uri("data:image/png;base64,aGVsbG8=")
                .with_media_type("image/png"),
        )]);
        let edited = BTreeMap::from([(
            "p1".to_owned(),
            Media::new("data:;base64,Z29vZGJ5ZQ==").with_kind("photo"),
        )]);

        let mut patch = Map::new();
        diff_media(&mut patch, Some(&current), Some(&edited));

        assert_eq!(
            patch.get("media/p1/uri"),
            Some(&json!("data:;base64,Z29vZGJ5ZQ=="))
        );
        assert_eq!(patch.get("media/p1/mediaType"), Some(&Value::Null));
        assert_eq!(patch.get("media/p1/blobId"), Some(&Value::Null));
    }

    /// `diff_media`'s guard at the top of its callback must hold all three
    /// conditions (the old side has a `blobId`, the new side has none, and
    /// the resolved bytes match) before it skips the patch. A card where the
    /// new side also states a `blobId` must still patch the new one, even
    /// when the resolved bytes happen to match.
    #[test]
    fn a_changed_blob_id_against_another_blob_id_patches_the_new_one() {
        let uri = "data:image/jpeg;base64,aGVsbG8=".to_owned();
        let mut current = BTreeMap::new();
        current.insert(
            "p1".to_owned(),
            Media::from_blob_id("B1")
                .with_kind("photo")
                .with_uri(uri.clone())
                .with_media_type("image/jpeg"),
        );
        let mut edited = BTreeMap::new();
        edited.insert(
            "p1".to_owned(),
            Media::from_blob_id("B2")
                .with_kind("photo")
                .with_uri(uri)
                .with_media_type("image/jpeg"),
        );

        let mut patch = Map::new();
        diff_media(&mut patch, Some(&current), Some(&edited));

        assert_eq!(patch.get("media/p1/blobId"), Some(&json!("B2")));
        assert_eq!(patch.get("media/p1/uri"), None, "the resolved bytes match");
    }

    /// A `blobId` photo the user actually replaced must patch, even though
    /// `same_resolved_photo` is the only check standing between a skip and a
    /// real edit.
    #[test]
    fn a_blob_id_photo_with_different_bytes_patches_the_new_uri() {
        let mut current = BTreeMap::new();
        current.insert(
            "p1".to_owned(),
            Media::from_blob_id("B1")
                .with_kind("photo")
                .with_uri("data:image/jpeg;base64,aGVsbG8=")
                .with_media_type("image/jpeg"),
        );
        let mut edited = BTreeMap::new();
        edited.insert(
            "p1".to_owned(),
            Media::new("data:image/jpeg;base64,Z29vZGJ5ZQ==")
                .with_kind("photo")
                .with_media_type("image/jpeg"),
        );

        let mut patch = Map::new();
        diff_media(&mut patch, Some(&current), Some(&edited));

        assert_eq!(
            patch.get("media/p1/uri"),
            Some(&json!("data:image/jpeg;base64,Z29vZGJ5ZQ=="))
        );
        assert_eq!(patch.get("media/p1/blobId"), Some(&Value::Null));
    }

    fn relations(entries: &[(&str, &[&str])]) -> BTreeMap<String, Relation> {
        entries
            .iter()
            .map(|(key, kinds)| {
                ((*key).to_owned(), {
                    let mut v = Relation::default();
                    v.relation = Some(
                        kinds
                            .iter()
                            .map(|k| ((*k).to_owned(), json!(true)))
                            .collect(),
                    );
                    v
                })
            })
            .collect()
    }

    /// A change to all mapped relations at the same time is still a change.
    #[test]
    fn respelling_every_mapped_relation_at_once_patches_all_three() {
        let current = relations(&[
            ("Alex", &["spouse"]),
            ("Blair", &["manager"]),
            ("Casey", &["assistant"]),
        ]);
        let edited = relations(&[
            ("Alexa", &["spouse"]),
            ("Blake", &["manager"]),
            ("Cass", &["assistant"]),
        ]);

        let mut patch = Map::new();
        diff_related_to(&mut patch, Some(&current), Some(&edited));

        let keys: BTreeSet<&str> = patch.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "relatedTo/Alex",
                "relatedTo/Alexa",
                "relatedTo/Blair",
                "relatedTo/Blake",
                "relatedTo/Casey",
                "relatedTo/Cass",
            ]
            .into_iter()
            .collect(),
            "{patch:?}"
        );
    }

    /// A name moved from Spouse to Manager keeps the entry. Only the relation
    /// type changes.
    #[test]
    fn a_spouse_who_becomes_the_manager_keeps_the_entry() {
        let current = relations(&[("Kim", &["spouse"])]);
        let edited = relations(&[("Kim", &["manager"])]);

        let mut patch = Map::new();
        diff_related_to(&mut patch, Some(&current), Some(&edited));

        assert_eq!(
            Value::Object(patch),
            json!({
                "relatedTo/Kim/relation/spouse": null,
                "relatedTo/Kim/relation/manager": true,
            })
        );
    }

    fn name(value: Value) -> Name {
        serde_json::from_value(value).expect("a Name")
    }

    fn name_patch(current: Option<&Name>, edited: Option<&Name>) -> Value {
        let mut patch = Map::new();
        diff_name(&mut patch, current, edited);
        Value::Object(patch)
    }

    fn card(value: Value) -> ContactCard {
        serde_json::from_value(value).expect("a ContactCard")
    }

    fn card_patch(current: Value, edited: Value) -> Value {
        Value::Object(diff(&card(current), &card(edited)))
    }

    #[test]
    fn a_cleared_file_as_that_was_all_of_the_name_clears_the_name() {
        assert_eq!(
            card_patch(json!({"name": {"fileAs": "X"}}), json!({})),
            json!({"name": null})
        );
    }

    #[test]
    fn without_file_as_drops_both_spellings_but_keeps_other_extras() {
        let stripped = without_file_as(Some(&name(
            json!({"fileAs": "A", "file_as": "B", "somethingElse": "C"}),
        )))
        .expect("a name");
        assert_eq!(stripped.extra.get("somethingElse"), Some(&json!("C")));
        assert!(!stripped.extra.contains_key("fileAs"));
        assert!(!stripped.extra.contains_key("file_as"));
    }

    #[test]
    fn a_cleared_file_as_next_to_a_name_clears_only_the_file_as() {
        assert_eq!(
            card_patch(
                json!({"name": {"full": "Hans Oldenburg", "fileAs": "X"}}),
                json!({"name": {"full": "Hans Oldenburg"}}),
            ),
            json!({"name/fileAs": null})
        );
    }

    #[test]
    fn a_new_name_takes_its_file_as_along() {
        assert_eq!(
            card_patch(
                json!({}),
                json!({"name": {"full": "Hans Oldenburg", "fileAs": "Hans"}}),
            ),
            json!({"name": {"full": "Hans Oldenburg", "fileAs": "Hans"}})
        );
    }

    #[test]
    fn a_file_as_of_the_card_is_patched_under_its_own_key() {
        assert_eq!(
            card_patch(json!({"file_as": "Y"}), json!({"name": {"fileAs": "Z"}})),
            json!({"file_as": "Z"})
        );
    }

    /// A file-as set alone, with no other name member, on a contact that
    /// states no name at all, still reaches the server.
    #[test]
    fn a_file_as_set_alone_on_a_nameless_contact_creates_the_name() {
        assert_eq!(
            card_patch(json!({}), json!({"name": {"fileAs": "Hans"}})),
            json!({"name": {"fileAs": "Hans"}})
        );
    }

    /// The list editor writes the list name as the file-as too.
    #[test]
    fn a_renamed_list_does_not_write_its_derived_file_as() {
        assert_eq!(
            card_patch(
                json!({"kind": "group", "name": {"full": "Club"}}),
                json!({"kind": "group", "name": {"full": "Club 2", "fileAs": "Club 2"}}),
            ),
            json!({"name/full": "Club 2"})
        );
    }

    /// A cleared name that holds only `FN` and `N` data is removed whole.
    #[test]
    fn clearing_a_plain_name_removes_it_whole() {
        let plain = [
            json!({"full": "Hans Oldenburg"}),
            json!({"components": [{"kind": "surname", "value": "Oldenburg"}]}),
            json!({"full": "Hans", "fileAs": "Oldenburg, Hans"}),
            json!({"full": "Hans", "file_as": "Oldenburg, Hans"}),
        ];
        for current in plain {
            assert_eq!(
                name_patch(Some(&name(current.clone())), None),
                json!({"name": null}),
                "{current}"
            );
        }
    }

    /// A cleared name keeps its unmapped members. Only the shown members go.
    #[test]
    fn clearing_a_name_keeps_the_members_vcard_never_showed() {
        let carrying = [
            json!({"full": "Hans", "isOrdered": true}),
            json!({"full": "Hans", "sortAs": {"surname": "Oldenburg"}}),
            json!({"full": "Hans", "phonetic": "hans"}),
        ];
        for current in carrying {
            assert_eq!(
                name_patch(Some(&name(current.clone())), None),
                json!({"name/full": null}),
                "{current}"
            );
        }
    }

    /// A new name on a card with no name is written whole.
    #[test]
    fn typing_a_name_into_a_card_without_one_writes_it_whole() {
        let edited = name(json!({"full": "Hans Oldenburg"}));
        assert_eq!(
            name_patch(None, Some(&edited)),
            json!({"name": {"full": "Hans Oldenburg"}})
        );
    }

    /// A cleared name keeps the components that `N` has no field for.
    #[test]
    fn clearing_a_name_keeps_the_components_n_cannot_show() {
        let current = name(json!({
            "full": "Hans Oldenburg",
            "components": [
                {"kind": "surname", "value": "Oldenburg"},
                {"kind": "generation", "value": "Jr."},
            ],
        }));
        assert_eq!(
            name_patch(Some(&current), None),
            json!({
                "name/full": null,
                "name/components": [{"kind": "generation", "value": "Jr."}],
            })
        );
    }

    /// A cleared name keeps a component list that `N` cannot show.
    #[test]
    fn clearing_a_name_leaves_a_wholly_unshown_component_list_alone() {
        let current = name(json!({
            "full": "Hans Oldenburg",
            "components": [{"kind": "generation", "value": "Jr."}],
        }));
        assert_eq!(name_patch(Some(&current), None), json!({"name/full": null}));
    }

    /// An edited entry does not pair with a hidden entry of the same kind, and
    /// does not take its key.
    #[test]
    fn rekey_keyless_never_pairs_an_edit_with_a_hidden_entry() {
        let current: BTreeMap<String, (bool, &str)> = [("a1".to_owned(), (false, "birth"))].into();
        let edited: BTreeMap<String, (bool, &str)> = [("x1".to_owned(), (true, "birth"))].into();

        let rekeyed = rekey_keyless(
            Some(&current),
            Some(&edited),
            |entry| entry.0,
            |old, new| old.1 == new.1,
        );

        assert_eq!(rekeyed, Some(edited));
    }

    fn entries(pairs: &[(&str, (bool, &str))]) -> BTreeMap<String, (bool, String)> {
        pairs
            .iter()
            .map(|(key, (visible, value))| ((*key).to_owned(), (*visible, (*value).to_owned())))
            .collect()
    }

    /// An entry whose own key went to a paired entry gets a free key. It does
    /// not replace the paired entry.
    #[test]
    fn rekey_by_value_gives_a_free_key_when_a_paired_entry_took_the_own_key() {
        let current = entries(&[("e1", (true, "a")), ("e2", (true, "b"))]);
        let edited = entries(&[("e1", (true, "b")), ("e2", (true, "x"))]);

        let rekeyed = rekey_by_value(Some(&current), Some(&edited), |e| e.0, |e| &e.1);

        assert_eq!(
            rekeyed,
            Some(entries(&[("e2", (true, "b")), ("e2-2", (true, "x"))]))
        );
    }

    /// Two edited entries with the same value do not pair with one server entry,
    /// and neither pairs with a hidden entry.
    #[test]
    fn rekey_by_value_pairs_each_visible_server_entry_once() {
        let current = entries(&[("e1", (true, "a")), ("h", (false, "b"))]);
        let edited = entries(&[
            ("e1", (true, "a")),
            ("e2", (true, "a")),
            ("e3", (true, "b")),
        ]);

        let rekeyed = rekey_by_value(Some(&current), Some(&edited), |e| e.0, |e| &e.1);

        assert_eq!(rekeyed, Some(edited));
    }

    /// The reader can give a line the key of a hidden entry. Such a line pairs
    /// with the visible entry of the same value, so the save keeps that entry.
    #[test]
    fn rekey_by_value_does_not_keep_the_key_of_a_hidden_entry() {
        let current = entries(&[("e1", (false, "b")), ("e2", (true, "b"))]);
        let edited = entries(&[("e1", (true, "b"))]);

        let rekeyed = rekey_by_value(Some(&current), Some(&edited), |e| e.0, |e| &e.1);

        assert_eq!(rekeyed, Some(entries(&[("e2", (true, "b"))])));
    }

    /// Each unit with no name goes back after the named unit it followed, in
    /// the server's order.
    #[test]
    fn merge_units_puts_every_nameless_unit_back_where_it_was() {
        let unit = |unit: Value| -> OrgUnit { serde_json::from_value(unit).expect("an OrgUnit") };
        let current = [
            unit(json!({"name": "Sales"})),
            unit(json!({"sortAs": "h1"})),
            unit(json!({"name": "EMEA"})),
            unit(json!({"sortAs": "h2"})),
            unit(json!({"sortAs": "h3"})),
        ];
        let edited = [
            unit(json!({"name": "Sales"})),
            unit(json!({"name": "EMEA"})),
        ];

        let merged = merge_units(Some(&current), Some(&edited));

        assert_eq!(merged.as_deref(), Some(&current[..]));
    }

    /// RFC 9553 §2.3.2 requires at least one of `uri` or `user` on an
    /// `onlineServices` entry. Clearing both must remove the entry, not
    /// write a patch that leaves both null.
    #[test]
    fn clearing_both_handle_fields_removes_the_online_service_entry() {
        let current: BTreeMap<String, OnlineService> = [(
            "s1".to_owned(),
            OnlineService::new()
                .with_service("Matrix")
                .with_user("@alice:example.com")
                .with_uri("matrix:@alice:example.com"),
        )]
        .into();
        let edited: BTreeMap<String, OnlineService> =
            [("s1".to_owned(), OnlineService::new().with_service("Matrix"))].into();

        let mut patch = Map::new();
        diff_online_services(&mut patch, Some(&current), Some(&edited));

        assert_eq!(patch.get("onlineServices/s1"), Some(&Value::Null));
        assert_eq!(patch.get("onlineServices/s1/user"), None);
        assert_eq!(patch.get("onlineServices/s1/uri"), None);
    }

    #[test]
    fn a_removed_note_that_is_only_a_space_is_an_edit() {
        let card = |notes: Value| -> ContactCard {
            serde_json::from_value(json!({"@type": "Card", "version": "1.0", "notes": notes}))
                .unwrap()
        };
        let current = card(json!({"n1": {"note": "Berlin "}, "n2": {"note": " "}}));
        let edited = card(json!({"n1": {"note": "Berlin"}}));
        assert_eq!(
            Value::Object(diff(&current, &edited)),
            json!({"notes/n2": null})
        );
    }

    /// The input of a random test: libebook trims these fields, so only a space at an end is not an edit.
    #[test]
    fn a_removed_space_at_an_end_of_a_title_nickname_or_note_is_not_sent() {
        let card = |text: &str| -> ContactCard {
            serde_json::from_value(json!({
                "@type": "Card", "version": "1.0",
                "titles": {"m0": {"name": text, "kind": "title"}},
                "nicknames": {"k1": {"name": text}},
                "notes": {"n1": {"note": text}}
            }))
            .unwrap()
        };
        assert_eq!(Value::Object(diff(&card("f "), &card("f"))), json!({}));
        assert_eq!(Value::Object(diff(&card(" B"), &card("B"))), json!({}));
        assert_eq!(
            Value::Object(diff(&card("f "), &card("g"))),
            json!({"titles/m0/name": "g", "nicknames/k1/name": "g", "notes/n1/note": "g"})
        );
    }

    /// Another client made the card a group while Evolution still shows a
    /// person. The stale person edit must not write its addresses into the group.
    #[test]
    fn a_person_edit_over_a_card_that_became_a_group_keeps_the_group_addresses() {
        let current = json!({
            "@type": "Card", "version": "1.0", "kind": "group",
            "emails": {"e1": {"address": "team@example.com"}},
        });
        let edited = json!({
            "@type": "Card", "version": "1.0",
            "emails": {"e1": {"address": "alex@example.com"}},
        });
        let patch = card_patch(current.clone(), edited.clone());
        assert!(
            patch
                .as_object()
                .unwrap()
                .keys()
                .all(|key| !key.starts_with("emails")),
            "{patch}"
        );
        let patch = card_patch(edited, current);
        assert!(
            patch
                .as_object()
                .unwrap()
                .keys()
                .all(|key| !key.starts_with("emails")),
            "{patch}"
        );
    }

    /// The same change of kind: a person edit must not clear the list flag.
    #[test]
    fn a_person_edit_over_a_card_that_became_a_group_keeps_the_list_flag() {
        let current = json!({
            "@type": "Card", "version": "1.0", "kind": "group",
            VENDOR_LIST_SHOW_ADDRESSES: true,
        });
        let edited = json!({"@type": "Card", "version": "1.0"});
        let patch = card_patch(current.clone(), edited.clone());
        assert!(patch.get(VENDOR_LIST_SHOW_ADDRESSES).is_none(), "{patch}");
        let patch = card_patch(edited, current);
        assert!(patch.get(VENDOR_LIST_SHOW_ADDRESSES).is_none(), "{patch}");
    }

    /// RFC 8620 §5.3: a card with no phones gets the whole map, not a path with no parent.
    #[test]
    fn the_entries_of_a_map_that_the_server_does_not_have_join_into_the_whole_map() {
        let current = card(json!({"@type": "Card", "version": "1.0", "uid": "u"}));
        let edited = card(json!({
            "@type": "Card", "version": "1.0", "uid": "u",
            "phones": {"p1": {"number": "+41 44 111 11 11"}}
        }));

        let mut patch = diff_by_entry(&current, &edited);
        assert!(patch.contains_key("phones/p1"), "{patch:?}");
        complete_entries(&mut patch, &current, &edited);

        assert_eq!(
            Value::Object(patch),
            json!({"phones": {"p1": {"number": "+41 44 111 11 11"}}})
        );
    }

    /// RFC 8620 §5.3: the same for the members of a list. The details are one property.
    #[test]
    fn a_list_with_no_members_on_the_server_gets_the_whole_map() {
        let current = card(json!({
            "@type": "Card", "version": "1.0", "kind": "group", "uid": "u"
        }));
        let edited = card(json!({
            "@type": "Card", "version": "1.0", "kind": "group", "uid": "u",
            "members": {"urn:a/b": true},
            VENDOR_MEMBER_DETAILS: {"urn:a/b": {"email": "a@example.com"}}
        }));

        let mut patch = diff_by_entry(&current, &edited);
        let entries = json!({
            "members/urn:a~1b": true,
            format!("{VENDOR_MEMBER_DETAILS}/urn:a~1b"): {"email": "a@example.com"},
        });
        assert_eq!(Value::Object(patch.clone()), entries);
        complete_entries(&mut patch, &current, &edited);

        assert_eq!(
            Value::Object(patch.clone()),
            Value::Object(diff(&current, &edited))
        );
        assert_eq!(patch["members"], json!({"urn:a/b": true}));
    }
}
