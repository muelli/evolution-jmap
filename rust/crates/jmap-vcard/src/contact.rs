// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Map JSContact [`ContactCard`] values to vCard 3.0 for Evolution address books.
//! Emit only round-trippable fields.
//! Preserve unsupported data through `states_*` save checks and
//! `X_JMAP_UID` plus `X_JMAP_KEY` identity lines.

use std::borrow::Cow;
use std::collections::BTreeMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD as BASE64, STANDARD_NO_PAD as BASE64_UNPADDED};
use calcard::common::IanaString;
use calcard::vcard::{
    VCardEntry, VCardParameter, VCardParameterName, VCardParameterValue, VCardProperty, VCardValue,
    VCardValueType,
};
use calcard::{Entry, Parser};
use jmap_proto::contacts::{
    Address, AddressComponent, Anniversary, Calendar, ContactCard, ContactEmail, ContactPhone,
    CryptoKey, Link, Media, Name, NameComponent, Nickname, Note, OnlineService, OrgUnit,
    Organization, Relation, SchedulingAddress, Title,
};
use jmap_proto::text::{
    caret_decoded, caret_encoded, fold_overlong_lines, has_uri_scheme, split_uri, uri_scheme,
};
use serde_json::{Map, Value, json};

use crate::error::VCardError;

/// Store JSContact `uid` when the vCard `UID` stores the JMAP id.
const X_JMAP_UID: &str = "X-JMAP-UID";
/// Store the JSContact map key for an `emails` or `phones` entry.
const X_JMAP_KEY: &str = "X-JMAP-KEY";
/// Marks a `PHOTO` or `KEY` line that states `ENCODING=b`, only while it is parsed.
/// `calcard` drops the parameter and gives bytes that are UTF-8 as text,
/// so the bytes `A:` or an ASCII-armored key would read as a URI.
const X_JMAP_INLINE: &str = "X-JMAP-INLINE";

/// Preserves a truncated vCard 4.0 partial date (`--MM-DD`, `--MMDD`, `--MM`,
/// `---DD`) across `calcard` parsing. `calcard`'s legacy vCard 3.0 date parser
/// misreads leading hyphens as field separators, and its vCard 4.0 parser stops
/// at the inner hyphen of `--MM-DD`.
const X_JMAP_DATE: &str = "X-JMAP-DATE";

/// JSContact name component kinds mapped to vCard `N` field order.
const NAME_COMPONENTS: [(&str, usize); 5] = [
    ("title", 3),
    ("given", 1),
    ("given2", 2),
    ("surname", 0),
    ("credential", 4),
];

/// JSContact `contexts` keys and emitted vCard `TYPE` tokens.
const CONTEXTS: [(&str, &str); 2] = [("work", "WORK"), ("private", "HOME")];

/// The vendor prefix (RFC 9553 §1.8.1) of the names below.
const VENDOR_PREFIX: &str = "muelli.github.io:";

/// The prefix that releases up to 0.9.0 wrote. Contacts on servers still have it.
const OLD_VENDOR_PREFIX: &str = "evolution-jmap.org:";

/// The name that releases up to 0.9.0 used for a vendor property or value.
pub fn old_vendor_name(name: &str) -> Option<String> {
    let name = name.strip_prefix(VENDOR_PREFIX)?;
    Some(format!("{OLD_VENDOR_PREFIX}{name}"))
}

/// The current name for a vendor name that has the old prefix.
fn new_vendor_name(name: &str) -> Option<String> {
    let name = name.strip_prefix(OLD_VENDOR_PREFIX)?;
    Some(format!("{VENDOR_PREFIX}{name}"))
}

/// Gives the old vendor names in `members` their new names. A value that is
/// already there under the new name wins.
fn rename_old_members(members: impl IntoIterator<Item = (String, Value)>) -> Vec<(String, Value)> {
    let (old, mut renamed): (Vec<_>, Vec<_>) = members
        .into_iter()
        .partition(|(name, _)| name.starts_with(OLD_VENDOR_PREFIX));
    for (name, value) in old {
        let name = new_vendor_name(&name).unwrap_or(name);
        if !renamed.iter().any(|(taken, _)| *taken == name) {
            renamed.push((name, value));
        }
    }
    renamed
}

fn has_old_names<'a>(names: impl IntoIterator<Item = &'a String>) -> bool {
    names
        .into_iter()
        .any(|name| name.starts_with(OLD_VENDOR_PREFIX))
}

/// `features` with the current vendor names.
fn current_features(features: &Value) -> Cow<'_, Value> {
    match features {
        Value::Object(flags) if has_old_names(flags.keys()) => Cow::Owned(Value::Object(
            rename_old_members(flags.clone()).into_iter().collect(),
        )),
        _ => Cow::Borrowed(features),
    }
}

/// `card` with the current names for all vendor data that this crate writes.
pub fn with_current_vendor_names(card: &ContactCard) -> Cow<'_, ContactCard> {
    let phones = || card.phones.iter().flat_map(|phones| phones.values());
    let days = || card.anniversaries.iter().flat_map(|days| days.values());
    let is_old = has_old_names(card.extra.keys())
        || days().any(|day| has_old_names(day.extra.keys()))
        || phones().any(|phone| {
            let flags = phone.features.as_ref().and_then(Value::as_object);
            flags.is_some_and(|flags| has_old_names(flags.keys()))
        });
    if !is_old {
        return Cow::Borrowed(card);
    }
    let mut card = card.clone();
    card.extra = rename_old_members(card.extra).into_iter().collect();
    for day in card.anniversaries.iter_mut().flat_map(|d| d.values_mut()) {
        day.extra = rename_old_members(std::mem::take(&mut day.extra))
            .into_iter()
            .collect();
    }
    for phone in card.phones.iter_mut().flat_map(|p| p.values_mut()) {
        phone.features = phone
            .features
            .as_ref()
            .map(|features| current_features(features).into_owned());
    }
    Cow::Owned(card)
}

/// Vendor phone feature for Evolution's Car Phone (`TYPE=CAR`) slot.
pub const VENDOR_PHONE_CAR: &str = "muelli.github.io:car";
/// Vendor phone feature for Evolution's ISDN (`TYPE=ISDN`) slot.
pub const VENDOR_PHONE_ISDN: &str = "muelli.github.io:isdn";
/// Vendor phone feature for Evolution's Callback Phone (`TYPE=X-EVOLUTION-CALLBACK`) slot.
pub const VENDOR_PHONE_CALLBACK: &str = "muelli.github.io:callback";
/// Vendor phone feature for Evolution's Company Phone (`TYPE=X-EVOLUTION-COMPANY`) slot.
pub const VENDOR_PHONE_COMPANY: &str = "muelli.github.io:company";
/// Vendor phone feature for Evolution's Radio (`TYPE=X-EVOLUTION-RADIO`) slot.
pub const VENDOR_PHONE_RADIO: &str = "muelli.github.io:radio";
/// Vendor phone feature for Evolution's Telex (`TYPE=X-EVOLUTION-TELEX`) slot.
pub const VENDOR_PHONE_TELEX: &str = "muelli.github.io:telex";
/// Vendor phone feature for Evolution's Assistant Phone (`TYPE=X-EVOLUTION-ASSISTANT`) slot.
pub const VENDOR_PHONE_ASSISTANT: &str = "muelli.github.io:assistant";

/// JSContact phone `features` and vCard `TYPE` tokens, most specific first.
///
/// Specialized EDS slots precede `voice` so Evolution displays them in their
/// dedicated fields. Standard RFC 9553 features without a dedicated EDS slot
/// (`video`, `text`, `main-number`) follow `voice` so combined numbers keep
/// their Business/Home/Other Phone slot while `states_phone_feature` preserves
/// the unstated feature on save.
const PHONE_FEATURES: [(&str, &str); 15] = [
    ("mobile", "CELL"),
    ("pager", "PAGER"),
    ("fax", "FAX"),
    ("textphone", "X-EVOLUTION-TTYTDD"),
    (VENDOR_PHONE_CAR, "CAR"),
    (VENDOR_PHONE_ISDN, "ISDN"),
    (VENDOR_PHONE_CALLBACK, "X-EVOLUTION-CALLBACK"),
    (VENDOR_PHONE_COMPANY, "X-EVOLUTION-COMPANY"),
    (VENDOR_PHONE_RADIO, "X-EVOLUTION-RADIO"),
    (VENDOR_PHONE_TELEX, "X-EVOLUTION-TELEX"),
    (VENDOR_PHONE_ASSISTANT, "X-EVOLUTION-ASSISTANT"),
    ("voice", "VOICE"),
    ("video", "VIDEO"),
    ("text", "TEXT"),
    ("main-number", "MAIN-NUMBER"),
];

/// Accepted inbound `TYPE` spellings for each JSContact phone feature.
/// Include common aliases and vCard 4.0 / EDS tokens.
const PHONE_FEATURE_TYPES: [(&str, &[&str]); 15] = [
    ("mobile", &["CELL", "MOBILE"]),
    ("pager", &["PAGER"]),
    ("fax", &["FAX"]),
    ("textphone", &["X-EVOLUTION-TTYTDD", "TTYTDD", "TEXTPHONE"]),
    (VENDOR_PHONE_CAR, &["CAR"]),
    (VENDOR_PHONE_ISDN, &["ISDN"]),
    (VENDOR_PHONE_CALLBACK, &["X-EVOLUTION-CALLBACK", "CALLBACK"]),
    (VENDOR_PHONE_COMPANY, &["X-EVOLUTION-COMPANY", "COMPANY"]),
    (VENDOR_PHONE_RADIO, &["X-EVOLUTION-RADIO", "RADIO"]),
    (VENDOR_PHONE_TELEX, &["X-EVOLUTION-TELEX", "TELEX"]),
    (
        VENDOR_PHONE_ASSISTANT,
        &["X-EVOLUTION-ASSISTANT", "ASSISTANT"],
    ),
    ("voice", &["VOICE"]),
    ("video", &["VIDEO"]),
    ("text", &["TEXT"]),
    ("main-number", &["MAIN-NUMBER", "PRIMARY"]),
];

/// JSContact address component kinds mapped to vCard `ADR` field positions.
/// Keep RFC 2426 §3.2.1 wire order.
const ADDRESS_COMPONENTS: [(&str, usize); 7] = [
    ("postOfficeBox", 0),
    ("apartment", 1),
    ("name", 2),
    ("locality", 3),
    ("region", 4),
    ("postcode", 5),
    ("country", 6),
];

/// JSContact kinds that share one `ADR` field.
const JOINED_COMPONENTS: [(&str, &str); 1] = [("number", "name")];

/// JSContact title `kind` values and matching vCard properties.
const TITLE_KINDS: [(&str, &str); 2] = [("title", "TITLE"), ("role", "ROLE")];

/// RFC 2426 §3.7.1 `CATEGORIES`, mapped to EDS `E_CONTACT_CATEGORY_LIST`.
const CATEGORIES: &str = "CATEGORIES";

/// RFC 9553 §2.6.4 media kind written to vCard `PHOTO`.
const PHOTO_KIND: &str = "photo";

/// RFC 2397 scheme for embedded media payloads.
const DATA_SCHEME: &str = "data:";

/// RFC 2397 marker for base64 payloads.
const BASE64_MARKER: &str = ";base64";

/// Media-type prefix for `PHOTO` `TYPE`; see [`image_subtype`].
const IMAGE_PREFIX: &str = "image/";

/// EDS placeholder `PHOTO` type for unknown image MIME types.
/// Treat this as "no media type", not `image/X-EVOLUTION-UNKNOWN`.
const UNKNOWN_TYPE: &str = "X-EVOLUTION-UNKNOWN";

/// `VALUE` token used when `PHOTO` or `KEY` carries a reference, not inline bytes.
const URI_VALUE: &str = "uri";

/// Canonical MIME type for `KEY;TYPE=X509` (matches Evolution's certificate editor).
const X509_MEDIA_TYPE: &str = "application/x-x509-user-cert";

/// Canonical MIME type for `KEY;TYPE=PGP` (RFC 9553 §2.6.1 Figure 35).
const PGP_MEDIA_TYPE: &str = "application/pgp-keys";

/// EDS `KEY` `TYPE` token for X.509 certificates (`E_CONTACT_X509_CERT`).
const X509_TYPE: &str = "X509";

/// EDS `KEY` `TYPE` token for OpenPGP public keys (`E_CONTACT_PGP_CERT`).
const PGP_TYPE: &str = "PGP";

/// Services with an EDS field and their vCard properties.
/// SIP and Twitter are EDS lists with no `HOME` or `WORK` slots.
const ONLINE_SERVICES: [(&str, &str); 12] = [
    ("AIM", "X-AIM"),
    ("Gadu-Gadu", "X-GADUGADU"),
    ("Google Talk", "X-GOOGLE-TALK"),
    ("GroupWise", "X-GROUPWISE"),
    ("ICQ", "X-ICQ"),
    ("Jabber", "X-JABBER"),
    ("MSN", "X-MSN"),
    ("Matrix", "X-MATRIX"),
    ("SIP", "X-SIP"),
    ("Skype", "X-SKYPE"),
    ("Twitter", "X-TWITTER"),
    ("Yahoo", "X-YAHOO"),
];

/// URI schemes accepted as bare handles for each online service.
/// `plain_handle` enforces URI tail constraints.
const SERVICE_SCHEMES: [(&str, &str); 20] = [
    ("AIM", "aim"),
    ("AIM", "aol"),
    ("Gadu-Gadu", "gg"),
    ("Gadu-Gadu", "gadugadu"),
    ("Gadu-Gadu", "gadu"),
    ("Google Talk", "xmpp"),
    ("Google Talk", "gtalk"),
    ("GroupWise", "groupwise"),
    ("GroupWise", "novell"),
    ("ICQ", "icq"),
    ("Jabber", "xmpp"),
    ("Jabber", "jabber"),
    ("MSN", "msn"),
    ("MSN", "msnim"),
    ("Matrix", "matrix"),
    ("SIP", "sip"),
    ("SIP", "sips"),
    ("Skype", "skype"),
    ("Yahoo", "yahoo"),
    ("Yahoo", "ymsgr"),
];

/// Default EDS IM slot when no explicit context is stated.
const DEFAULT_SLOT: &str = "HOME";

/// Vendor anniversary line for EDS 3.52 compatibility.
const X_EVOLUTION_ANNIVERSARY: &str = "X-EVOLUTION-ANNIVERSARY";

/// JSContact anniversary kinds that map to vCard or EDS lines.
const ANNIVERSARY_KINDS: [(&str, &str); 2] =
    [("birth", "BDAY"), ("wedding", X_EVOLUTION_ANNIVERSARY)];

/// Vendor spouse line used for EDS `E_CONTACT_SPOUSE` round-trip.
const X_EVOLUTION_SPOUSE: &str = "X-EVOLUTION-SPOUSE";

/// Vendor line for EDS `E_CONTACT_MANAGER`.
const X_EVOLUTION_MANAGER: &str = "X-EVOLUTION-MANAGER";

/// Vendor line for EDS `E_CONTACT_ASSISTANT`.
const X_EVOLUTION_ASSISTANT: &str = "X-EVOLUTION-ASSISTANT";

/// EDS 3.60 name of a vCard 4.0 `RELATED` line in vCard 3.0 text.
const X_EVOLUTION_RELATED: &str = "X-EVOLUTION-RELATED";

/// EDS 3.60 name of a vCard 4.0 `MEMBER` line in vCard 3.0 text.
const X_EVOLUTION_MEMBER: &str = "X-EVOLUTION-MEMBER";

/// EDS name of a vCard 4.0 `CALADRURI` line in vCard 3.0 text.
/// The vCard 3.0 writer of EDS 3.60 drops a plain `CALADRURI` line.
const X_EVOLUTION_CALADRURI: &str = "X-EVOLUTION-CALADRURI";

/// RFC 9553 §2.1.8 relation types this mapping writes on EDS relation lines.
const SPOUSE_RELATION: &str = "spouse";
const MANAGER_RELATION: &str = "manager";
const ASSISTANT_RELATION: &str = "assistant";

/// EDS line that keeps `E_CONTACT_BLOG_URL`.
const X_EVOLUTION_BLOG_URL: &str = "X-EVOLUTION-BLOG-URL";

/// EDS line that keeps `E_CONTACT_VIDEO_URL`.
const X_EVOLUTION_VIDEO_URL: &str = "X-EVOLUTION-VIDEO-URL";

/// RFC 9553 §2.1.4 card kind for a contact group.
pub const GROUP_KIND: &str = "group";

/// The property that marks a vCard as a contact list in Evolution.
pub const X_EVOLUTION_LIST: &str = "X-EVOLUTION-LIST";

/// The property that says whether a mail to an Evolution contact list shows all addresses.
pub const X_EVOLUTION_LIST_SHOW_ADDRESSES: &str = "X-EVOLUTION-LIST-SHOW-ADDRESSES";

/// The parameter with the contact UID of a contact list member in Evolution.
pub const X_EVOLUTION_DEST_CONTACT_UID: &str = "X-EVOLUTION-DEST-CONTACT-UID";

/// Legacy EDS parameter alias for [`X_EVOLUTION_DEST_CONTACT_UID`].
const X_EVOLUTION_CONTACT_LIST_UID: &str = "X-EVOLUTION-CONTACT-LIST-UID";

/// The parameter with the email address of a contact list member in Evolution.
pub const X_EVOLUTION_DEST_EMAIL: &str = "X-EVOLUTION-DEST-EMAIL";

/// The parameter with the display name of a contact list member in Evolution.
pub const X_EVOLUTION_DEST_NAME: &str = "X-EVOLUTION-DEST-NAME";

/// Vendor property that stores `X-EVOLUTION-LIST-SHOW-ADDRESSES` on a group card.
pub const VENDOR_LIST_SHOW_ADDRESSES: &str = "muelli.github.io:listShowAddresses";

/// Vendor property that stores bare list addresses without a contact UID.
pub const VENDOR_BARE_MEMBERS: &str = "muelli.github.io:bareMembers";

/// Vendor property that stores display names and emails for contact-backed members.
///
/// The field `uid` of an entry is the `uid` of the member card. A vCard has it as the
/// parameter `X-JMAP-UID`, because its member UID is only the server id of that card.
pub const VENDOR_MEMBER_DETAILS: &str = "muelli.github.io:memberDetails";

/// Vendor property that stores an Apple `X-ABLabel` an `Anniversary.kind` cannot
/// hold. RFC 9553 §2.8.1 allows only `birth`, `death`, or `wedding`.
pub const VENDOR_ANNIVERSARY_LABEL: &str = "muelli.github.io:label";

/// Vendor property that keeps an orphan `X-ABLabel` or `X-ABADR` group: one
/// whose companion property is already gone from the card. Each array entry
/// is `{"kind": "label"|"addr", "value": <text>}`.
pub const VENDOR_ORPHAN_GROUPS: &str = "muelli.github.io:orphanGroups";

/// Apple's property for the label of the other lines in its group.
const X_AB_LABEL: &str = "X-ABLabel";

/// DAVx5 and Apple's property for a group's formatted address, normally
/// alongside `ADR` in the same group.
const X_AB_ADR: &str = "X-ABADR";

/// Apple's property for a date that its group's `X-ABLabel` names.
const X_AB_DATE: &str = "X-ABDATE";

/// Whether `kind` states a JSContact group card (`kind: "group"`).
pub fn states_group_kind(kind: Option<&str>) -> bool {
    kind == Some(GROUP_KIND)
}

/// Whether a group `members` entry can be emitted on a contact list `EMAIL` line.
pub fn states_member(member_uid: &str, active: bool) -> bool {
    active && is_drawable_group_token(member_uid)
}

/// Whether `value` is non-empty, trim-stable, and free of control characters that
/// `calcard` drops from parameter values.
fn is_drawable_group_token(value: &str) -> bool {
    !value.is_empty()
        && !value.contains('\r')
        && !edged_with_whitespace(value)
        && !value
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
}

/// JSContact calendar kinds mapped to vCard lines EDS preserves.
const CALENDAR_KINDS: [(&str, &str); 2] = [("calendar", "CALURI"), ("freeBusy", "FBURL")];

/// RFC 9553 §2.2.4 default `kind` for a title with no explicit kind.
const DEFAULT_TITLE_KIND: &str = "title";

/// The kind of a JSContact title with the implicit default filled in.
pub fn title_kind(kind: Option<&str>) -> &str {
    kind.unwrap_or(DEFAULT_TITLE_KIND)
}

/// Whether the vCard mapping covers a JSContact title of this `kind`.
fn maps_title_kind(kind: Option<&str>) -> bool {
    TITLE_KINDS
        .iter()
        .any(|(mapped, _)| *mapped == title_kind(kind))
}

/// Whether the written `N` value states this component.
///
/// A component that it does not state is not removed when it is missing from an edited vCard.
pub fn states_name_component(component: &NameComponent) -> bool {
    !component.value.is_empty() && name_field(&component.kind).is_some()
}

/// Whether a JSContact [`Name`] states any mapped vCard property.
pub fn states_name(name: &Name) -> bool {
    name.full
        .as_deref()
        .filter(|full| !full.is_empty())
        .is_some()
        || derive_full(name).is_some()
        || name
            .components
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(states_name_component)
        || states_file_as(Some(name))
}

/// Whether a name states the "File under" text of Evolution (`X-EVOLUTION-FILE-AS`).
pub fn states_file_as(name: Option<&Name>) -> bool {
    let Some(name) = name else {
        return false;
    };
    name.extra
        .get("fileAs")
        .or_else(|| name.extra.get("file_as"))
        .and_then(Value::as_str)
        .map(str::trim)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// The position in the vCard `N` value a JSContact name component kind is
/// written into, or `None` for a kind the value has no field for.
fn name_field(kind: &str) -> Option<usize> {
    NAME_COMPONENTS
        .iter()
        .find(|(mapped, _)| *mapped == kind)
        .map(|(_, index)| *index)
}

/// Whether the vCard mapping covers a JSContact `contexts` key.
pub fn maps_context(key: &str) -> bool {
    CONTEXTS.iter().any(|(mapped, _)| *mapped == key)
}

/// Selects the emitted context `TYPE`, or `None` when none is mappable.
///
/// Multiple mapped contexts collapse to [`DEFAULT_SLOT`].
fn context_slot(contexts: Option<&Value>) -> Option<&'static str> {
    let stated = type_names(&CONTEXTS, contexts);
    match stated.len() {
        0 => None,
        1 => Some(stated[0]),
        _ => Some(DEFAULT_SLOT),
    }
}

/// Whether the line written for an entry with these `contexts` states this
/// context.
///
/// A context that it does not state is not removed when it is missing from an edited vCard.
pub fn states_context(contexts: Option<&Value>, key: &str) -> bool {
    let Some(slot) = context_slot(contexts) else {
        return false;
    };
    CONTEXTS
        .iter()
        .any(|(mapped, name)| *mapped == key && *name == slot)
}

/// Whether the vCard mapping covers a JSContact phone `features` key.
pub fn maps_phone_feature(key: &str) -> bool {
    let renamed = new_vendor_name(key);
    let key = renamed.as_deref().unwrap_or(key);
    PHONE_FEATURES.iter().any(|(mapped, _)| *mapped == key)
}

/// The emitted phone-feature `TYPE`, or `None` if none is mappable.
fn feature_slot(features: Option<&Value>) -> Option<&'static str> {
    let features = features.map(current_features);
    type_names(&PHONE_FEATURES, features.as_deref())
        .into_iter()
        .next()
}

/// Whether the line written for a phone with these `features` states this
/// feature.
///
/// A feature omitted by `feature_slot` is preserved, not treated as deleted.
pub fn states_phone_feature(features: Option<&Value>, key: &str) -> bool {
    let Some(slot) = feature_slot(features) else {
        return false;
    };
    let renamed = new_vendor_name(key);
    let key = renamed.as_deref().unwrap_or(key);
    PHONE_FEATURES
        .iter()
        .any(|(mapped, name)| *mapped == key && *name == slot)
}

/// Whether this component can be stated on an `ADR` line and has a value.
pub fn states_address_component(component: &AddressComponent) -> bool {
    !component.value.is_empty() && address_field(&component.kind).is_some()
}

/// The `ADR` field a component of this kind is stated in, whether it has one
/// to itself or shares it with another kind.
fn address_field(kind: &str) -> Option<usize> {
    if let Some((_, index)) = ADDRESS_COMPONENTS
        .iter()
        .find(|(mapped, _)| *mapped == kind)
    {
        return Some(*index);
    }
    let (_, onto) = JOINED_COMPONENTS
        .iter()
        .find(|(mapped, _)| *mapped == kind)?;
    ADDRESS_COMPONENTS
        .iter()
        .find(|(mapped, _)| mapped == onto)
        .map(|(_, index)| *index)
}

/// Whether an address shows in the vCard, as `ADR` or as `LABEL`.
pub fn states_address(address: &Address) -> bool {
    address_fields(address).is_some() || address_label(address).is_some()
}

/// The non-empty text a `LABEL` line can state for this address.
pub fn address_label(address: &Address) -> Option<&str> {
    address.full.as_deref().filter(|full| !full.is_empty())
}

/// Whether a note contains text a `NOTE` line can state.
pub fn states_note(note: &Note) -> bool {
    !note.note.is_empty()
}

/// Whether a nickname contains text a `NICKNAME` line can state.
pub fn states_nickname(nickname: &Nickname) -> bool {
    !nickname.name.is_empty()
}

/// Whether a link has a URI and a kind this mapping can emit.
pub fn states_link(link: &Link) -> bool {
    !link.uri.is_empty()
        && !edged_with_whitespace(&link.uri)
        && !link.uri.contains('\r')
        && maps_link_kind(link.kind.as_deref())
}

/// Whether this link kind maps to an emitted vCard line.
fn maps_link_kind(kind: Option<&str>) -> bool {
    matches!(kind, None | Some("blog") | Some("video"))
}

/// Whether a calendar has a URI and a mapped calendar kind.
pub fn states_calendar(calendar: &Calendar) -> bool {
    !calendar.uri.is_empty() && calendar_property(calendar.kind.as_deref()).is_some()
}

/// Whether a scheduling address has a URI a `CALADRURI` line can state.
pub fn states_scheduling_address(address: &SchedulingAddress) -> bool {
    !address.uri.is_empty() && !edged_with_whitespace(&address.uri) && !address.uri.contains('\r')
}

/// The vCard property a mapped calendar kind is stated on.
fn calendar_property(kind: Option<&str>) -> Option<&'static str> {
    let kind = kind?;
    CALENDAR_KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map(|(_, property)| *property)
}

/// The calendar `kind` a line of this name states, the inverse of
/// [`calendar_property`].
fn calendar_kind(property: &str) -> Option<&'static str> {
    CALENDAR_KINDS
        .iter()
        .find(|(_, name)| *name == property)
        .map(|(kind, _)| *kind)
}

/// Whether a relation states the given relation type.
fn has_relation_type(relation: &Relation, expected: &str) -> bool {
    relation
        .relation
        .as_ref()
        .and_then(|types| types.get(expected))
        == Some(&Value::Bool(true))
}

/// Whether this relation states a spouse with a stable display name.
pub fn states_spouse(key: &str, relation: &Relation) -> bool {
    has_relation_type(relation, SPOUSE_RELATION) && names_a_person(key)
}

/// Whether this relation states a manager with a stable display name.
pub fn states_manager(key: &str, relation: &Relation) -> bool {
    has_relation_type(relation, MANAGER_RELATION) && names_a_person(key)
}

/// Whether this relation states an assistant with a stable display name.
pub fn states_assistant(key: &str, relation: &Relation) -> bool {
    has_relation_type(relation, ASSISTANT_RELATION) && names_a_person(key)
}

/// Whether this relation states only the marriage marker.
/// Keep no relation entry when this returns `true`.
///
/// `@type` in `extra` is metadata. Any other member counts as data.
pub fn states_nothing_but_the_marriage(relation: &Relation) -> bool {
    relation.extra.keys().all(|member| member == "@type")
        && relation
            .relation
            .iter()
            .flatten()
            .all(|(kind, _)| kind == SPOUSE_RELATION)
}

/// Whether a `relatedTo` key is a stable person name for write and readback.
fn names_a_person(key: &str) -> bool {
    !key.is_empty() && !names_a_uri(key) && !edged_with_whitespace(key) && !key.contains('\r')
}

/// Whether `value` starts with an RFC 3986 scheme and `:`.
fn names_a_uri(value: &str) -> bool {
    has_uri_scheme(value)
}

/// Whether `value` is a usable RFC 3986 URI key for a vCard 4.0 `RELATED` entry.
fn names_a_related_uri(value: &str) -> bool {
    split_uri(value).is_some_and(|(_, rest)| {
        !rest.is_empty()
            && !value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
    })
}

/// Reads the JSContact `relatedTo` key from a vCard 4.0 `RELATED` entry.
///
/// Accepts RFC 3986 URIs (RFC 6350 §6.6.6 default `VALUE=uri`) and plain
/// person names (`VALUE=text` or untyped). Rejects explicit `VALUE=uri` with
/// a non-URI value, unsupported `VALUE` types, empty values, and malformed URIs.
fn read_related_key(entry: &VCardEntry) -> Option<String> {
    let key = entry_text(entry);
    let value_type = entry_param(entry, "VALUE");
    let accepted = match value_type.as_deref() {
        Some(kind) if kind.eq_ignore_ascii_case("uri") => names_a_related_uri(&key),
        Some(kind) if kind.eq_ignore_ascii_case("text") => {
            names_a_person(&key) || names_a_related_uri(&key)
        }
        Some(_) => false,
        None => names_a_person(&key) || names_a_related_uri(&key),
    };
    accepted.then_some(key)
}

/// Normalizes a single relation type token to its JSContact `relatedTo` key.
fn normalize_relation_type(clean: &str) -> String {
    match clean.to_ascii_lowercase().as_str() {
        "spouse" | "partner" => SPOUSE_RELATION.to_owned(),
        "manager" => MANAGER_RELATION.to_owned(),
        "assistant" => ASSISTANT_RELATION.to_owned(),
        other => other.to_owned(),
    }
}

/// Reads all JSContact relation types from a vCard 4.0 `RELATED` entry.
///
/// Collects comma-separated and repeated `TYPE` parameters, ignores `PREF`
/// tokens, falls back to any companion Apple `X-ABLabel`, and defaults to
/// `"contact"` when no relation type is stated.
fn read_related_types(entry: &VCardEntry, group_labels: &BTreeMap<&str, String>) -> Vec<String> {
    let mut types = Vec::new();
    for param in &entry.params {
        if !param.name.as_str().eq_ignore_ascii_case("TYPE") {
            continue;
        }
        let raw = param_text(&param.value);
        for token in raw.trim_matches('"').split(',') {
            let clean = clean_apple_label(token.trim().trim_matches('"'));
            if clean.is_empty() || clean.eq_ignore_ascii_case("pref") {
                continue;
            }
            let normalized = normalize_relation_type(clean);
            if !types.contains(&normalized) {
                types.push(normalized);
            }
        }
    }
    if !types.is_empty() {
        return types;
    }
    if let Some(group) = entry.group.as_deref()
        && let Some(raw_label) = group_labels.get(group)
    {
        let clean = clean_apple_label(raw_label);
        if !clean.is_empty() {
            return vec![normalize_relation_type(clean)];
        }
    }
    vec!["contact".to_owned()]
}

/// Whether this media entry shows in the vCard, as `PHOTO`.
///
/// It must be a photo with data that a `PHOTO` line can carry.
pub fn states_media(media: &Media) -> bool {
    photo(media).is_some()
}

/// Render one media entry as `PHOTO`, or return `None`.
///
/// Return `None` for non-photo kinds, empty URIs, or invalid `data:` base64.
fn photo(media: &Media) -> Option<Photo<'_>> {
    if media.kind.as_deref() != Some(PHOTO_KIND) {
        return None;
    }
    let uri = media.uri.as_deref()?;
    if uri.is_empty() {
        return None;
    }
    let Some(parsed) = data_uri(uri) else {
        return states_remote_photo_uri(uri).then_some(Photo::Uri(uri));
    };
    if !parsed.base64 {
        return None;
    }
    let stated = parsed.media_type.unwrap_or_default();
    Some(Photo::Inline {
        subtype: image_subtype(media.media_type.as_deref().unwrap_or(stated)),
        base64: BASE64.encode(decoded(parsed.payload)?),
    })
}

/// Whether two media entries render to the same `PHOTO` line.
///
/// Compare rendered forms so base64 padding, media-type case, and known
/// subtype aliases (such as `jpg` and `jpeg`) do not create false edits.
/// Equal bytes with no media type on one side are the same photo.
/// The contact editor of Evolution 3.57 and later drops the type of an unchanged photo.
pub fn same_photo(one: &Media, other: &Media) -> bool {
    if one.blob_id.is_some() || other.blob_id.is_some() {
        return one.blob_id == other.blob_id;
    }
    match (photo(one), photo(other)) {
        (None, None) => true,
        (Some(Photo::Uri(one)), Some(Photo::Uri(other))) => one == other,
        (
            Some(Photo::Inline {
                subtype: one,
                base64: ours,
            }),
            Some(Photo::Inline {
                subtype: other,
                base64: theirs,
            }),
        ) => {
            ours == theirs
                && match (one, other) {
                    (Some(one), Some(other)) => same_image_subtype(one, other),
                    _ => true,
                }
        }
        _ => false,
    }
}

/// Canonical subtype name for comparing image media-type aliases.
fn canonical_image_subtype(subtype: &str) -> &str {
    if subtype.eq_ignore_ascii_case("jpg") || subtype.eq_ignore_ascii_case("pjpeg") {
        "jpeg"
    } else if subtype.eq_ignore_ascii_case("x-png") {
        "png"
    } else if subtype.eq_ignore_ascii_case("tif") {
        "tiff"
    } else if subtype.eq_ignore_ascii_case("svg") {
        "svg+xml"
    } else if subtype.eq_ignore_ascii_case("x-bmp") || subtype.eq_ignore_ascii_case("x-ms-bmp") {
        "bmp"
    } else if subtype.eq_ignore_ascii_case("x-icon")
        || subtype.eq_ignore_ascii_case("vnd.microsoft.icon")
    {
        "ico"
    } else {
        subtype
    }
}

/// Whether two `image/*` subtypes name the same image format.
fn same_image_subtype(one: &str, other: &str) -> bool {
    canonical_image_subtype(one).eq_ignore_ascii_case(canonical_image_subtype(other))
}

/// What a `PHOTO` line states: the bytes, or where to fetch them.
enum Photo<'a> {
    /// Inline image bytes plus optional subtype for `TYPE`.
    Inline {
        subtype: Option<&'a str>,
        base64: String,
    },
    /// URI form for cards that reference, not embed, a picture.
    Uri(&'a str),
}

/// Return the subtype from an `image/*` media type for `PHOTO` `TYPE`.
///
/// Non-image types return `None` because EDS reconstructs `image/<TYPE>`.
fn image_subtype(media_type: &str) -> Option<&str> {
    // Media-type parameters (`;charset=`) are not part of the type name.
    let name = media_type.split(';').next().unwrap_or_default().trim();
    strip_prefix_ci(name, IMAGE_PREFIX).filter(|subtype| !subtype.is_empty())
}

/// Decode base64 payload bytes.
/// Accept padded and unpadded forms.
fn decoded(payload: &str) -> Option<Vec<u8>> {
    BASE64
        .decode(payload)
        .or_else(|_| BASE64_UNPADDED.decode(payload))
        .ok()
}

/// Parsed fields from an RFC 2397 `data:` URI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct DataUri<'a> {
    /// Optional media type before payload bytes.
    pub media_type: Option<&'a str>,
    /// Whether the metadata ends with `;base64`.
    pub base64: bool,
    /// Payload text after the first comma.
    pub payload: &'a str,
}

/// Parse an RFC 2397 `data:` URI.
///
/// Match `data:` and `;base64` markers case-insensitively.
pub fn data_uri(value: &str) -> Option<DataUri<'_>> {
    let rest = strip_prefix_ci(value, DATA_SCHEME)?;
    let (metadata, payload) = rest.split_once(',')?;
    let (metadata, base64) = if let Some(trimmed) = strip_suffix_ci(metadata, BASE64_MARKER) {
        (trimmed, true)
    } else {
        (metadata, false)
    };
    let media_type = (!metadata.is_empty()).then_some(metadata);
    Some(DataUri {
        media_type,
        base64,
        payload,
    })
}

/// Whether this URI names a remote photo location to keep as `VALUE=uri`.
fn states_remote_photo_uri(uri: &str) -> bool {
    uri_scheme(uri).is_some_and(|scheme| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

/// Whether this URI scheme is outside the accepted photo forms.
fn states_unsupported_photo_uri(uri: &str) -> bool {
    uri_scheme(uri).is_some_and(|scheme| {
        !scheme.eq_ignore_ascii_case("http")
            && !scheme.eq_ignore_ascii_case("https")
            && !scheme.eq_ignore_ascii_case("data")
    })
}

/// Whether this value looks like a URI reference with an empty scheme.
fn states_empty_scheme_photo_uri(uri: &str) -> bool {
    uri.starts_with("://")
}

/// Whether this crypto key shows in the vCard, as `KEY`.
pub fn states_crypto_key(key: &CryptoKey) -> bool {
    crypto_key(key).is_some()
}

/// Render one crypto key entry as `KEY`, or return `None`.
///
/// Return `None` for empty URIs, unsupported schemes, non-base64 `data:` URIs,
/// or invalid/empty base64 payloads.
fn crypto_key(key: &CryptoKey) -> Option<CryptoKeyForm<'_>> {
    if key.uri.is_empty() {
        return None;
    }
    if strip_prefix_ci(&key.uri, DATA_SCHEME).is_some() {
        let parsed = data_uri(&key.uri)?;
        if !parsed.base64 {
            return None;
        }
        let bytes = decoded(parsed.payload)?;
        if bytes.is_empty() {
            return None;
        }
        let stated = key
            .media_type
            .as_deref()
            .or(parsed.media_type)
            .unwrap_or_default();
        return Some(CryptoKeyForm::Inline {
            key_type: crypto_key_type(stated),
            base64: BASE64.encode(bytes),
        });
    }
    states_remote_crypto_key_uri(&key.uri).then_some(CryptoKeyForm::Uri(&key.uri))
}

/// Whether two crypto key entries render to the same `KEY` line.
///
/// Compare rendered forms so base64 padding and X.509/PGP MIME aliases do not
/// create false edits.
pub fn same_crypto_key(one: &CryptoKey, other: &CryptoKey) -> bool {
    match (crypto_key(one), crypto_key(other)) {
        (None, None) => one.extra.get("blobId") == other.extra.get("blobId"),
        (Some(CryptoKeyForm::Uri(a)), Some(CryptoKeyForm::Uri(b))) => a == b,
        (
            Some(CryptoKeyForm::Inline {
                key_type: t1,
                base64: b1,
            }),
            Some(CryptoKeyForm::Inline {
                key_type: t2,
                base64: b2,
            }),
        ) => t1 == t2 && b1 == b2,
        _ => false,
    }
}

/// What a `KEY` line states: inline bytes with optional `X509`/`PGP` type, or a URI reference.
enum CryptoKeyForm<'a> {
    Inline {
        key_type: Option<&'static str>,
        base64: String,
    },
    Uri(&'a str),
}

/// Map a certificate or public-key MIME type to its EDS `KEY` `TYPE` token.
///
/// Unknown media types return `None` so EDS does not misclassify them as X.509 or PGP.
fn crypto_key_type(media_type: &str) -> Option<&'static str> {
    let name = media_type.split(';').next().unwrap_or_default().trim();
    if name.eq_ignore_ascii_case(X509_MEDIA_TYPE)
        || name.eq_ignore_ascii_case("application/x-x509-ca-cert")
        || name.eq_ignore_ascii_case("application/x-x509-cert")
        || name.eq_ignore_ascii_case("application/pkix-cert")
    {
        Some(X509_TYPE)
    } else if name.eq_ignore_ascii_case(PGP_MEDIA_TYPE)
        || name.eq_ignore_ascii_case("application/pgp")
    {
        Some(PGP_TYPE)
    } else {
        None
    }
}

/// Whether this URI names a remote key reference that `KEY;VALUE=uri` can carry.
fn states_remote_crypto_key_uri(uri: &str) -> bool {
    !uri.is_empty()
        && !edged_with_whitespace(uri)
        && !uri.contains(['\r', '\n'])
        && uri_scheme(uri).is_some_and(|scheme| {
            scheme.eq_ignore_ascii_case("http")
                || scheme.eq_ignore_ascii_case("https")
                || scheme.eq_ignore_ascii_case("openpgp4fpr")
                || scheme.eq_ignore_ascii_case("ldap")
                || scheme.eq_ignore_ascii_case("ldaps")
        })
}

/// Case-insensitive prefix strip used for URI schemes and media types.
fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let start = value.get(..prefix.len())?;
    start
        .eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

/// Return `value` without `suffix`, with the compare rule of [`strip_prefix_ci`].
fn strip_suffix_ci<'a>(value: &'a str, suffix: &str) -> Option<&'a str> {
    let split = value.len().checked_sub(suffix.len())?;
    let end = value.get(split..)?;
    end.eq_ignore_ascii_case(suffix).then(|| &value[..split])
}

/// Whether an online-service entry can be emitted as a visible handle.
pub fn states_online_service(service: &OnlineService) -> bool {
    drawn_service(service).is_some()
}

/// Return mapped property and handle for a service entry ready to emit.
fn drawn_service(service: &OnlineService) -> Option<(&'static str, &str)> {
    let property = service_property(service.service.as_deref()?)?;
    let handle = online_service_handle(service)?;
    let drawable = !handle.is_empty() && !handle.contains('\r') && !edged_with_whitespace(handle);
    drawable.then_some((property, handle))
}

/// The handle of a service: `user` when present, or else a plain handle from `uri`.
pub fn online_service_handle(service: &OnlineService) -> Option<&str> {
    match service.user.as_deref() {
        Some(user) => Some(user),
        None => handle_in_uri(service.service.as_deref()?, service.uri.as_deref()?),
    }
}

/// Return the handle from a service URI that names one plain handle.
fn handle_in_uri<'a>(service: &str, uri: &'a str) -> Option<&'a str> {
    let wanted = normalised_service(service);
    let (stated, handle) = uri.split_once(':')?;
    // RFC 3986 §3.1 says URI schemes compare case-insensitively.
    let matches = SERVICE_SCHEMES.iter().any(|(name, scheme)| {
        normalised_service(name) == wanted && stated.eq_ignore_ascii_case(scheme)
    });
    (matches && plain_handle(handle)).then_some(handle)
}

/// Return `<scheme>:<handle>` for services with a plain-handle URI form.
///
/// Return `None` when no compatible scheme exists or the handle is not URI-safe.
pub fn online_service_uri(service: &str, handle: &str) -> Option<String> {
    let scheme = service_scheme(service)?;
    plain_handle(handle).then(|| format!("{scheme}:{handle}"))
}

/// Whether a URI tail is a bare handle safe for read and write paths.
///
/// Rejects paths, queries, fragments, percent-encoding, and whitespace.
fn plain_handle(handle: &str) -> bool {
    !handle.is_empty()
        && !handle.contains(['/', '?', '#', '%'])
        && !handle
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
}

/// Return the URI scheme for handles at this service.
fn service_scheme(service: &str) -> Option<&'static str> {
    let wanted = normalised_service(service);
    SERVICE_SCHEMES
        .iter()
        .find(|(name, _)| normalised_service(name) == wanted)
        .map(|(_, scheme)| *scheme)
}

/// Return the vCard property used for handles at this service.
fn service_property(service: &str) -> Option<&'static str> {
    let wanted = normalised_service(service);
    ONLINE_SERVICES
        .iter()
        .find(|(name, _)| normalised_service(name) == wanted)
        .map(|(_, property)| *property)
}

/// Whether the service stores a handle as a URI, not as `user`.
/// A SIP address is a URI (RFC 3261 §19.1).
fn keeps_uri(service: &str) -> bool {
    same_service(Some(service), Some("SIP"))
}

/// Return `(user, uri)` for a handle read from the vCard line of a service.
fn read_handle(service: &str, handle: String) -> (Option<String>, Option<String>) {
    if !keeps_uri(service) {
        return (Some(handle), None);
    }
    if handle_in_uri(service, &handle).is_some() {
        return (None, Some(handle));
    }
    match online_service_uri(service, &handle) {
        Some(uri) => (None, Some(uri)),
        None => (Some(handle), None),
    }
}

/// The service name for a mapped IM property, using [`ONLINE_SERVICES`] spelling.
fn service_of(property: &str) -> Option<&'static str> {
    ONLINE_SERVICES
        .iter()
        .find(|(_, mapped)| *mapped == property)
        .map(|(name, _)| *name)
}

/// Whether two service names are equivalent for mapping lookups.
/// Compare case-insensitively. Ignore punctuation and spacing aliases.
pub fn same_service(one: Option<&str>, other: Option<&str>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => normalised_service(one) == normalised_service(other),
        (None, None) => true,
        _ => false,
    }
}

/// Service name normalised for lookups.
/// Remove non-alphanumeric characters and lowercase the rest.
fn normalised_service(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Return the EDS IM slot for this service entry.
/// Read JSContact `contexts` first. Use [`DEFAULT_SLOT`] for ambiguous or unsupported contexts.
fn service_slot(service: &OnlineService) -> &'static str {
    let context = |name: &str| {
        service
            .contexts
            .as_ref()
            .or_else(|| service.extra.get("contexts"))
            .and_then(|contexts| contexts.get(name))
            == Some(&Value::Bool(true))
    };
    match context("work") && !context("private") {
        true => "WORK",
        false => DEFAULT_SLOT,
    }
}

/// Whether one `keywords` entry can be emitted on `CATEGORIES`.
/// Accept only `true` set members with non-empty, trim-stable names and no carriage return.
pub fn states_keyword(tag: &str, set: &Value) -> bool {
    set == &Value::Bool(true)
        && !tag.is_empty()
        && !tag.contains('\r')
        && !edged_with_whitespace(tag)
}

/// Whether a tag has leading or trailing ASCII whitespace.
/// This wider check rejects tags that EDS can trim and rename on the next save.
fn edged_with_whitespace(tag: &str) -> bool {
    let whitespace = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r'];
    tag.starts_with(whitespace) || tag.ends_with(whitespace)
}

/// The tags to write on `CATEGORIES`, in stable sorted order.
fn drawn_tags(card: &ContactCard) -> Vec<&str> {
    card.keywords
        .iter()
        .flatten()
        .filter(|(tag, set)| states_keyword(tag, set))
        .map(|(tag, _)| tag.as_str())
        .collect()
}

/// Build the JSContact `keywords` Set from all `CATEGORIES` lines.
/// Return `None` when no non-empty tags exist.
/// This keeps absence distinct from an explicit empty set in save comparisons.
fn read_keywords(entries: &[VCardEntry]) -> Option<BTreeMap<String, Value>> {
    let tags: BTreeMap<String, Value> = entries
        .iter()
        .filter(|entry| entry.name.as_str().eq_ignore_ascii_case(CATEGORIES))
        .flat_map(entry_components)
        .filter(|tag| !tag.is_empty())
        .map(|tag| (tag, Value::Bool(true)))
        .collect();
    (!tags.is_empty()).then_some(tags)
}

/// Whether an email address shows in the vCard.
pub fn states_email(email: &ContactEmail) -> bool {
    !email.address.is_empty()
}

/// Whether a phone number shows in the vCard.
pub fn states_phone(phone: &ContactPhone) -> bool {
    !phone.number.is_empty()
}

/// Whether a title shows in the vCard.
///
/// The title must have a mapped `kind` and a non-empty `name`.
pub fn states_title(title: &Title) -> bool {
    !title.name.is_empty() && maps_title_kind(title.kind.as_deref())
}

/// Whether an organisation shows in the vCard.
pub fn states_organization(organization: &Organization) -> bool {
    organization_components(organization).is_some()
}

/// Whether this org unit appears in the emitted `ORG` line.
///
/// Do not emit units with empty names. They cannot round-trip through edits.
pub fn states_org_unit(unit: &OrgUnit) -> bool {
    !unit.name.is_empty()
}

/// Whether an anniversary shows in the vCard.
///
/// The anniversary must have a mapped `kind` and a value that resolves to one day.
pub fn states_anniversary(anniversary: &Anniversary) -> bool {
    anniversary_property(&anniversary.kind).is_some() && anniversary_date(anniversary).is_some()
}

/// The day that the vCard line of an anniversary states, if it states one.
///
/// JSContact has more than one form for a day. Compare anniversaries by this value.
pub fn anniversary_date(anniversary: &Anniversary) -> Option<String> {
    let date = anniversary.date.as_ref()?;
    // Read timestamp days in UTC. The vCard line names no other zone.
    let day = if let Some(utc) = date.get("utc").and_then(Value::as_str) {
        read_day(utc)?
    } else {
        let day = Day {
            year: member(date, "year")?,
            month: member(date, "month")?,
            day: member(date, "day")?,
        };
        day.is_a_date().then_some(day)?
    };
    day.survives_the_field_it_lands_in().then(|| day.text())
}

/// Whether the anniversary has a `Timestamp`, not a calendar day.
pub fn states_a_point_in_time(anniversary: &Anniversary) -> bool {
    anniversary
        .date
        .as_ref()
        .is_some_and(|date| date.get("utc").is_some())
}

/// The vCard property an anniversary of this `kind` is stated on.
fn anniversary_property(kind: &str) -> Option<&'static str> {
    ANNIVERSARY_KINDS
        .iter()
        .find(|(mapped, _)| *mapped == kind)
        .map(|(_, name)| *name)
}

/// Earliest year `e_contact_date_to_string()` writes in libebook-contacts 3.52.
/// See [`Day::survives_the_field_it_lands_in`].
const EARLIEST_YEAR: u32 = 1000;

/// One calendar day, which is all a vCard 3.0 day line can state.
struct Day {
    year: u32,
    month: u32,
    day: u32,
}

impl Day {
    /// The day in RFC 2426 §3.1.5 form (`YYYY-MM-DD`).
    fn text(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// Whether the numbers describe a calendar day.
    ///
    /// Rejects impossible month/day combinations.
    fn is_a_date(&self) -> bool {
        (1..=9999).contains(&self.year)
            && (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
    }

    /// Whether EDS round-trips this day without rewriting it.
    ///
    /// `e_contact_date_to_string()` clamps years to
    /// [`EARLIEST_YEAR`]`..=9999`, while parsing accepts lower years.
    /// Years below [`EARLIEST_YEAR`] are omitted to avoid save churn.
    fn survives_the_field_it_lands_in(&self) -> bool {
        self.year >= EARLIEST_YEAR
    }

    /// The day as the `PartialDate` a save writes when the user retyped one.
    #[cfg(test)]
    #[allow(dead_code)]
    fn json(&self) -> Value {
        PartialDate {
            year: Some(self.year),
            month: Some(self.month),
            day: Some(self.day),
        }
        .json()
    }
}

/// A JSContact `PartialDate` (RFC 9553 §1.5.2) with optional year, month, and day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PartialDate {
    year: Option<u32>,
    month: Option<u32>,
    day: Option<u32>,
}

impl PartialDate {
    /// Whether the present fields are in range and obey RFC 9553 §1.5.2:
    /// at least one component is set, and `year` + `day` requires `month`.
    fn is_valid(&self) -> bool {
        if self.year.is_none() && self.month.is_none() && self.day.is_none() {
            return false;
        }
        if self.year.is_some() && self.month.is_none() && self.day.is_some() {
            return false;
        }
        self.year.is_none_or(|y| (1..=9999).contains(&y))
            && self.month.is_none_or(|m| (1..=12).contains(&m))
            && self.day.is_none_or(|d| (1..=31).contains(&d))
    }

    /// The JSContact `PartialDate` object with only the present components.
    fn json(&self) -> Value {
        let mut map = Map::new();
        map.insert("@type".to_owned(), Value::String("PartialDate".to_owned()));
        if let Some(year) = self.year {
            map.insert("year".to_owned(), json!(year));
        }
        if let Some(month) = self.month {
            map.insert("month".to_owned(), json!(month));
        }
        if let Some(day) = self.day {
            map.insert("day".to_owned(), json!(day));
        }
        Value::Object(map)
    }

    /// Canonical vCard spelling preserved across `calcard` parsing when needed.
    fn canonical_date(&self) -> Option<String> {
        match (self.year, self.month, self.day) {
            (Some(y), Some(m), Some(d)) => Some(format!("{y:04}-{m:02}-{d:02}")),
            (Some(y), Some(m), None) => Some(format!("{y:04}-{m:02}")),
            (Some(y), None, None) => Some(format!("{y:04}")),
            (None, Some(m), Some(d)) => Some(format!("--{m:02}-{d:02}")),
            (None, Some(m), None) => Some(format!("--{m:02}")),
            (None, None, Some(d)) => Some(format!("---{d:02}")),
            _ => None,
        }
    }

    /// Canonical truncated vCard 4.0 spelling for yearless partial dates.
    fn canonical_truncated(&self) -> Option<String> {
        match (self.year, self.month, self.day) {
            (None, Some(m), Some(d)) => Some(format!("--{m:02}-{d:02}")),
            (None, Some(m), None) => Some(format!("--{m:02}")),
            (None, None, Some(d)) => Some(format!("---{d:02}")),
            _ => None,
        }
    }
}

/// Parse an ASCII decimal slice of exact width into a `u32`.
fn parse_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// Parse a full or partial vCard date (RFC 6350 §4.3.1, RFC 9555 §2.5.1).
///
/// Accepts `YYYY-MM-DD`, `YYYYMMDD`, `YYYY-MM`, `YYYY`, `--MM-DD`, `--MMDD`,
/// `--MM`, and `---DD`, plus trailing `T...` time text on complete-day forms.
fn read_partial_date(text: &str) -> Option<PartialDate> {
    let (date_part, has_time) = match text.split_once(['T', 't']) {
        Some((date, rest)) => {
            if rest.is_empty()
                || (!rest.as_bytes()[0].is_ascii_digit() && rest.as_bytes()[0] != b'-')
            {
                return None;
            }
            (date, true)
        }
        None => (text, false),
    };
    let b = date_part.as_bytes();
    let parsed = match b.len() {
        // YYYY-MM-DD
        10 if b[4] == b'-' && b[7] == b'-' => PartialDate {
            year: Some(parse_digits(&b[0..4])?),
            month: Some(parse_digits(&b[5..7])?),
            day: Some(parse_digits(&b[8..10])?),
        },
        // YYYYMMDD
        8 => PartialDate {
            year: Some(parse_digits(&b[0..4])?),
            month: Some(parse_digits(&b[4..6])?),
            day: Some(parse_digits(&b[6..8])?),
        },
        // --MM-DD
        7 if b[0] == b'-' && b[1] == b'-' && b[4] == b'-' => PartialDate {
            year: None,
            month: Some(parse_digits(&b[2..4])?),
            day: Some(parse_digits(&b[5..7])?),
        },
        // YYYY-MM (reduced precision: no trailing time)
        7 if !has_time && b[4] == b'-' => PartialDate {
            year: Some(parse_digits(&b[0..4])?),
            month: Some(parse_digits(&b[5..7])?),
            day: None,
        },
        // --MMDD
        6 if b[0] == b'-' && b[1] == b'-' => PartialDate {
            year: None,
            month: Some(parse_digits(&b[2..4])?),
            day: Some(parse_digits(&b[4..6])?),
        },
        // ---DD
        5 if b[0] == b'-' && b[1] == b'-' && b[2] == b'-' => PartialDate {
            year: None,
            month: None,
            day: Some(parse_digits(&b[3..5])?),
        },
        // --MM (reduced precision: no trailing time)
        4 if !has_time && b[0] == b'-' && b[1] == b'-' => PartialDate {
            year: None,
            month: Some(parse_digits(&b[2..4])?),
            day: None,
        },
        // YYYY (reduced precision: no trailing time)
        4 if !has_time => PartialDate {
            year: Some(parse_digits(&b[0..4])?),
            month: None,
            day: None,
        },
        _ => return None,
    };
    parsed.is_valid().then_some(parsed)
}

/// Read a full or partial date from a parsed vCard date property entry.
///
/// Rejects `VALUE=text` (free-form text per RFC 6350 §6.2.5), honors the
/// internal `X-JMAP-DATE` preservation marker for truncated dates, and drops
/// the placeholder year when `X-APPLE-OMIT-YEAR` matches the parsed year.
fn read_entry_partial_date(entry: &VCardEntry) -> Option<PartialDate> {
    if entry_param(entry, "VALUE").is_some_and(|value| value.eq_ignore_ascii_case("text")) {
        return None;
    }
    let mut date = match entry_last_param(entry, X_JMAP_DATE) {
        Some(raw) if raw.eq_ignore_ascii_case("INVALID") => return None,
        Some(raw) if !raw.eq_ignore_ascii_case("NONE") => read_partial_date(&raw)?,
        _ => read_partial_date(&entry_text(entry))?,
    };
    if let Some(omit) =
        entry_param(entry, "X-APPLE-OMIT-YEAR").and_then(|value| value.trim().parse::<u32>().ok())
        && date.year == Some(omit)
        && date.month.is_some()
    {
        date.year = None;
    }
    Some(date)
}

/// Return the day from an anniversary line, or `None`.
///
/// Accept both `YYYY-MM-DD` and `YYYYMMDD`.
/// `e_contact_date_from_string()` accepts both forms.
/// Drop trailing time text for compatibility.
fn read_day(text: &str) -> Option<Day> {
    let digits: String = text
        .split(['T', 't'])
        .next()?
        .chars()
        .filter(|character| *character != '-')
        .collect();
    if digits.len() != 8 || !digits.chars().all(|character| character.is_ascii_digit()) {
        return None;
    }
    let day = Day {
        year: digits[0..4].parse().ok()?,
        month: digits[4..6].parse().ok()?,
        day: digits[6..8].parse().ok()?,
    };
    day.is_a_date().then_some(day)
}

/// One numeric member of a JSContact date object.
fn member(date: &Value, name: &str) -> Option<u32> {
    date.get(name)?.as_u64()?.try_into().ok()
}

/// Return the inner label from an Apple `_$!<LabelName>!$_` marker.
/// Return trimmed input text when no marker exists.
fn clean_apple_label(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("_$!<")
        .and_then(|s| s.strip_suffix(">!$_"))
    {
        inner.trim()
    } else {
        trimmed
    }
}

/// Apple labels that the reader maps to a type, a feature or a kind.
/// An `X-ABLabel` with one of these texts does not read back as a label.
const TYPED_APPLE_LABELS: [&str; 22] = [
    "anniversary",
    "birth",
    "birthday",
    "blog",
    "cell",
    "death",
    "fax",
    "home",
    "home fax",
    "home page",
    "homefax",
    "homepage",
    "iphone",
    "main",
    "mobile",
    "other",
    "pager",
    "school",
    "wedding",
    "work",
    "work fax",
    "workfax",
];

/// Whether `label` reads back unchanged from an Apple `X-ABLabel` line.
fn writes_as_apple_label(label: &str) -> bool {
    !label.is_empty()
        && clean_apple_label(label) == label
        && !TYPED_APPLE_LABELS
            .iter()
            .any(|typed| label.eq_ignore_ascii_case(typed))
}

/// The text `label` member of an entry that keeps it among its unnamed members.
fn extra_label(extra: &BTreeMap<String, Value>) -> Option<&str> {
    extra.get("label").and_then(Value::as_str)
}

/// Record `label` for the last entry in `entries` if it can read back.
fn note_label(labels: &mut Vec<(usize, String)>, entries: &[VCardEntry], label: Option<&str>) {
    if let Some(label) = label.filter(|label| writes_as_apple_label(label)) {
        labels.push((entries.len() - 1, label.to_owned()));
    }
}

/// Put each labelled entry in its own `itemN` group with an `X-ABLabel` line.
/// RFC 9553 `label` has no vCard 3.0 property. Apple and DAVx5 use this group form.
fn group_labelled_entries(entries: &mut Vec<VCardEntry>, labels: Vec<(usize, String)>) {
    // Insert from the end, so that the recorded indexes stay valid.
    for (number, (index, label)) in labels.into_iter().enumerate().rev() {
        let group = format!("item{}", number + 1);
        entries[index].group = Some(group.clone());
        entries.insert(
            index + 1,
            VCardEntry::new(VCardProperty::Other(X_AB_LABEL.to_owned()))
                .with_group(Some(group))
                .with_value(label),
        );
    }
}

/// Writes back an orphan `X-ABLabel` or `X-ABADR` group ([`VENDOR_ORPHAN_GROUPS`]):
/// one with no companion property left to attach a label to. Each gets its
/// own `itemN` group, numbered after `group_labelled_entries`'s groups so the
/// names stay unique.
fn emit_orphan_groups(card: &ContactCard, entries: &mut Vec<VCardEntry>, start: usize) {
    let Some(orphans) = card
        .extra
        .get(VENDOR_ORPHAN_GROUPS)
        .and_then(Value::as_array)
    else {
        return;
    };
    for (offset, orphan) in orphans.iter().enumerate() {
        let Some(orphan) = orphan.as_object() else {
            continue;
        };
        let Some(kind) = orphan.get("kind").and_then(Value::as_str) else {
            continue;
        };
        let Some(value) = orphan.get("value").and_then(Value::as_str) else {
            continue;
        };
        let property = match kind {
            "label" => X_AB_LABEL,
            "addr" => X_AB_ADR,
            _ => continue,
        };
        let group = format!("item{}", start + offset + 1);
        entries.push(
            VCardEntry::new(VCardProperty::Other(property.to_owned()))
                .with_group(Some(group))
                .with_value(value.to_owned()),
        );
    }
}

/// Writes one contact card as vCard 3.0 text.
///
/// The text leaves out data that vCard 3.0 cannot carry. See the
/// [crate documentation](crate) on how to save an edited vCard.
pub fn card_to_vcard(card: &ContactCard) -> String {
    let card = &*with_current_vendor_names(card);
    let mut entries = Vec::new();
    let mut labels = Vec::new();

    // EDS caches contacts by vCard `UID` and returns it on load and remove.
    // Write server id to `UID`. Keep JSContact `uid` on `X-JMAP-UID`.
    // The two fields use different namespaces.
    let vcard_uid = card
        .id
        .as_ref()
        .map(|id| id.as_str())
        .or(card.uid.as_deref());
    if let Some(uid) = vcard_uid {
        entries.push(VCardEntry::new(VCardProperty::Uid).with_value(uid.to_owned()));
    }
    // A `uid` equal to `UID` reads back from `UID`.
    if let Some(uid) = card
        .uid
        .as_ref()
        .filter(|uid| Some(uid.as_str()) != vcard_uid)
    {
        entries.push(
            VCardEntry::new(VCardProperty::Other(X_JMAP_UID.to_owned())).with_value(uid.clone()),
        );
    }

    if let Some(name) = &card.name {
        // Match `read_name`: treat an empty `full` value as absent for one fixed point.
        let full = name
            .full
            .as_deref()
            .filter(|full| !full.is_empty())
            .map(str::to_owned)
            .or_else(|| derive_full(name));
        if let Some(full) = full {
            entries.push(VCardEntry::new(VCardProperty::Fn).with_value(full));
        }
        if let Some(fields) = name_fields(name) {
            entries.push(
                VCardEntry::new(VCardProperty::N)
                    .with_values(fields.into_iter().map(VCardValue::Text).collect()),
            );
        }
    }

    let explicit_file_as = card
        .name
        .as_ref()
        .and_then(|n| n.extra.get("fileAs").or_else(|| n.extra.get("file_as")))
        .or_else(|| card.extra.get("fileAs"))
        .or_else(|| card.extra.get("file_as"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    // Evolution's Contact List Editor shows only `E_CONTACT_FILE_AS` as a
    // list's name. Give a group card its full name there too, or an
    // imported list shows no name at all in that editor.
    let file_as = explicit_file_as.or_else(|| {
        states_group_kind(card.kind.as_deref())
            .then(|| card.name.as_ref().and_then(|n| n.full.as_deref()))
            .flatten()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    });
    if let Some(file_as) = file_as {
        entries.push(
            VCardEntry::new(VCardProperty::Other("X-EVOLUTION-FILE-AS".to_owned()))
                .with_value(file_as),
        );
    }

    // Write one `NICKNAME` line per key to match EDS behavior.
    for (key, nickname) in card.nicknames.iter().flatten() {
        if !states_nickname(nickname) {
            continue;
        }
        entries.push(
            VCardEntry::new(VCardProperty::Nickname)
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_value(nickname.name.clone()),
        );
    }

    if states_group_kind(card.kind.as_deref()) {
        emit_group_entries(card, &mut entries);
    } else {
        let mut emails: Vec<_> = card.emails.iter().flatten().collect();
        emails.sort_by_key(|(key, email)| (email.pref.unwrap_or(u32::MAX), *key));
        for (key, email) in emails {
            if !states_email(email) {
                continue;
            }
            let mut params = vec![VCardParameter::new(
                VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                param_value_text(key),
            )];
            for type_name in type_names(&CONTEXTS, email.contexts.as_ref()) {
                params.push(VCardParameter::typ(param_value_text(type_name)));
            }
            if email.pref.is_some() {
                // vCard 3.0 has no ranking, only a preferred flag.
                params.push(VCardParameter::typ(param_value_text("PREF")));
            }
            entries.push(
                VCardEntry::new(VCardProperty::Email)
                    .with_params(params)
                    .with_value(email.address.clone()),
            );
            note_label(&mut labels, &entries, email.label());
        }
    }

    let mut phones: Vec<_> = card.phones.iter().flatten().collect();
    phones.sort_by_key(|(key, phone)| (phone.pref.unwrap_or(u32::MAX), *key));
    for (key, phone) in phones {
        if !states_phone(phone) {
            continue;
        }
        let mut params = vec![VCardParameter::new(
            VCardParameterName::Other(X_JMAP_KEY.to_owned()),
            param_value_text(key),
        )];
        if let Some(type_name) = context_slot(phone.contexts.as_ref()) {
            params.push(VCardParameter::typ(param_value_text(type_name)));
        }
        if let Some(type_name) = feature_slot(phone.features.as_ref()) {
            params.push(VCardParameter::typ(param_value_text(type_name)));
        }
        if phone.pref.is_some() {
            params.push(VCardParameter::typ(param_value_text("PREF")));
        }
        entries.push(
            VCardEntry::new(VCardProperty::Tel)
                .with_params(params)
                .with_value(phone.number.clone()),
        );
        note_label(&mut labels, &entries, phone.label());
    }

    let mut addresses: Vec<_> = card.addresses.iter().flatten().collect();
    addresses.sort_by_key(|(key, address)| (address_pref(address).unwrap_or(u32::MAX), *key));
    for (key, address) in addresses {
        let mut type_params = Vec::new();
        if let Some(slot) = context_slot(address.contexts.as_ref()) {
            type_params.push(VCardParameter::typ(param_value_text(slot)));
        }
        if address_pref(address).is_some() {
            type_params.push(VCardParameter::typ(param_value_text("PREF")));
        }
        if let Some(fields) = address_fields(address) {
            let mut params = vec![VCardParameter::new(
                VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                param_value_text(key),
            )];
            params.extend(type_params.clone());
            entries.push(
                VCardEntry::new(VCardProperty::Adr)
                    .with_params(params)
                    .with_values(fields.into_iter().map(VCardValue::Text).collect()),
            );
            note_label(&mut labels, &entries, extra_label(&address.extra));
        }
        // Write the same address for envelopes on RFC 2426 §3.2.2 `LABEL`.
        // Place `LABEL` after its `ADR` line.
        // Emit `LABEL` alone when no `ADR` line exists.
        if let Some(full) = address_label(address) {
            let mut params = vec![VCardParameter::new(
                VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                param_value_text(key),
            )];
            params.extend(type_params);
            entries.push(
                VCardEntry::new(VCardProperty::Other("LABEL".to_owned()))
                    .with_params(params)
                    .with_value(full.to_owned()),
            );
        }
    }

    for (key, organization) in card.organizations.iter().flatten() {
        let Some(components) = organization_components(organization) else {
            continue;
        };
        entries.push(
            VCardEntry::new(VCardProperty::Org)
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_values(components.into_iter().map(VCardValue::Text).collect()),
        );
    }

    for (key, title) in card.titles.iter().flatten() {
        if !states_title(title) {
            continue;
        }
        let Some((_, name)) = TITLE_KINDS
            .iter()
            .find(|(kind, _)| *kind == title_kind(title.kind.as_deref()))
        else {
            continue;
        };
        let prop = if *name == "TITLE" {
            VCardProperty::Title
        } else {
            VCardProperty::Role
        };
        entries.push(
            VCardEntry::new(prop)
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_value(title.name.clone()),
        );
    }

    for (key, note) in card.notes.iter().flatten() {
        if !states_note(note) {
            continue;
        }
        entries.push(
            VCardEntry::new(VCardProperty::Note)
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_value(note.note.clone()),
        );
    }

    let mut links: Vec<_> = card.links.iter().flatten().collect();
    links.sort_by_key(|(key, link)| (link.pref.unwrap_or(u32::MAX), *key));
    for (key, link) in links {
        if !states_link(link) {
            continue;
        }
        let prop = match link.kind.as_deref() {
            None => VCardProperty::Url,
            Some("blog") => VCardProperty::Other(X_EVOLUTION_BLOG_URL.to_owned()),
            Some("video") => VCardProperty::Other(X_EVOLUTION_VIDEO_URL.to_owned()),
            _ => continue,
        };
        let mut params = vec![VCardParameter::new(
            VCardParameterName::Other(X_JMAP_KEY.to_owned()),
            param_value_text(key),
        )];
        for type_name in type_names(&CONTEXTS, link.contexts.as_ref()) {
            params.push(VCardParameter::typ(param_value_text(type_name)));
        }
        entries.push(
            VCardEntry::new(prop)
                .with_params(params)
                .with_value(link.uri.clone()),
        );
        note_label(
            &mut labels,
            &entries,
            link.label.as_deref().or_else(|| extra_label(&link.extra)),
        );
    }

    // Emit supported calendar kinds on their EDS-backed vCard lines.
    for (key, calendar) in card.calendars.iter().flatten() {
        let Some(name) = calendar_property(calendar.kind.as_deref()) else {
            continue;
        };
        if calendar.uri.is_empty() {
            continue;
        }
        let prop = if name == "CALURI" {
            VCardProperty::Caluri
        } else {
            VCardProperty::Fburl
        };
        entries.push(
            VCardEntry::new(prop)
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_value(calendar.uri.clone()),
        );
        note_label(&mut labels, &entries, calendar.label.as_deref());
    }

    // Emit scheduling addresses on `X-EVOLUTION-CALADRURI` lines in `(pref, key)` order with stable keys.
    let mut scheduling_addresses: Vec<_> = card.scheduling_addresses.iter().flatten().collect();
    scheduling_addresses.sort_by_key(|(key, address)| (address.pref.unwrap_or(u32::MAX), *key));
    for (key, address) in scheduling_addresses {
        if !states_scheduling_address(address) {
            continue;
        }
        entries.push(
            VCardEntry::new(VCardProperty::Other(X_EVOLUTION_CALADRURI.to_owned()))
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                // An `X-` line is text by default. `VALUE=uri` keeps `;` and `,` unescaped.
                .with_param(VCardParameter::new(
                    VCardParameterName::Value,
                    VCardParameterValue::ValueType(VCardValueType::Uri),
                ))
                .with_value(address.uri.clone()),
        );
        note_label(&mut labels, &entries, address.label.as_deref());
    }

    // Write contact photos on `PHOTO`.
    // Inline values keep subtype metadata.
    // URI references use `VALUE=uri`.
    // See [`photo`] for media kinds that do not emit a line.
    for (key, media) in card.media.iter().flatten() {
        match photo(media) {
            None => continue,
            Some(Photo::Inline { subtype, base64 }) => {
                let mut params = vec![VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                )];
                if let Some(subtype) = subtype {
                    params.push(VCardParameter::typ(param_value_text(subtype)));
                }
                params.push(VCardParameter::new(
                    VCardParameterName::Other("ENCODING".to_owned()),
                    param_value_text("b"),
                ));
                entries.push(
                    VCardEntry::new(VCardProperty::Photo)
                        .with_params(params)
                        .with_value(base64),
                );
            }
            // EDS ignores URI photos without `VALUE=uri`. Include it.
            Some(Photo::Uri(uri)) => {
                entries.push(
                    VCardEntry::new(VCardProperty::Photo)
                        .with_param(VCardParameter::new(
                            VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                            param_value_text(key),
                        ))
                        .with_param(VCardParameter::new(
                            VCardParameterName::Value,
                            param_value_text("uri"),
                        ))
                        .with_value(uri.to_owned()),
                );
            }
        }
    }

    // Write contact certificates and public keys on `KEY`.
    // Sort by `(pref, key)` so the preferred certificate lands first for EDS.
    // Remote URIs omit `TYPE=X509`/`TYPE=PGP` so EDS does not read URL text as
    // raw certificate bytes.
    let mut crypto_keys: Vec<_> = card.crypto_keys.iter().flatten().collect();
    crypto_keys.sort_by_key(|(key, item)| (item.pref.unwrap_or(u32::MAX), *key));
    for (key, item) in crypto_keys {
        match crypto_key(item) {
            None => continue,
            Some(CryptoKeyForm::Inline { key_type, base64 }) => {
                let mut params = vec![VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                )];
                if let Some(key_type) = key_type {
                    params.push(VCardParameter::typ(param_value_text(key_type)));
                }
                params.push(VCardParameter::new(
                    VCardParameterName::Other("ENCODING".to_owned()),
                    param_value_text("b"),
                ));
                entries.push(
                    VCardEntry::new(VCardProperty::Key)
                        .with_params(params)
                        .with_value(base64),
                );
            }
            Some(CryptoKeyForm::Uri(uri)) => {
                entries.push(
                    VCardEntry::new(VCardProperty::Key)
                        .with_param(VCardParameter::new(
                            VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                            param_value_text(key),
                        ))
                        .with_param(VCardParameter::new(
                            VCardParameterName::Value,
                            param_value_text(URI_VALUE),
                        ))
                        .with_value(uri.to_owned()),
                );
            }
        }
    }

    // Write each service on its EDS slot line and include `TYPE`.
    for (key, service) in card.online_services.iter().flatten() {
        let Some((property, handle)) = drawn_service(service) else {
            continue;
        };
        entries.push(
            VCardEntry::new(VCardProperty::Other(property.to_owned()))
                .with_param(VCardParameter::new(
                    VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                    param_value_text(key),
                ))
                .with_param(VCardParameter::typ(param_value_text(service_slot(service))))
                .with_value(handle.to_owned()),
        );
        note_label(&mut labels, &entries, service.label.as_deref());
    }

    for (key, anniversary) in card.anniversaries.iter().flatten() {
        let Some(date) = anniversary_date(anniversary) else {
            continue;
        };
        let apple_label = anniversary
            .extra
            .get(VENDOR_ANNIVERSARY_LABEL)
            .and_then(Value::as_str)
            .filter(|label| writes_as_apple_label(label));
        if anniversary.kind == "wedding"
            && let Some(label) = apple_label
        {
            // A named date is not the wedding date that Evolution shows.
            // Give it back in the Apple form that it came in.
            entries.push(
                VCardEntry::new(VCardProperty::Other(X_AB_DATE.to_owned()))
                    .with_param(VCardParameter::new(
                        VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                        param_value_text(key),
                    ))
                    .with_value(date),
            );
            note_label(&mut labels, &entries, Some(label));
        } else if anniversary.kind == "birth" {
            entries.push(
                VCardEntry::new(VCardProperty::Bday)
                    .with_param(VCardParameter::new(
                        VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                        param_value_text(key),
                    ))
                    .with_value(date),
            );
        } else if anniversary.kind == "wedding" {
            // Emit both lines for compatibility with EDS 3.52 and EDS 3.60+.
            entries.push(
                VCardEntry::new(VCardProperty::Other(X_EVOLUTION_ANNIVERSARY.to_owned()))
                    .with_param(VCardParameter::new(
                        VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                        param_value_text(key),
                    ))
                    .with_value(date.clone()),
            );
            entries.push(
                VCardEntry::new(VCardProperty::Other("ANNIVERSARY".to_owned()))
                    .with_param(VCardParameter::new(
                        VCardParameterName::Other(X_JMAP_KEY.to_owned()),
                        param_value_text(key),
                    ))
                    .with_value(date),
            );
        }
    }

    // Emit only spouse, manager, and assistant relations. EDS exposes only these slots.
    // Omit `X-JMAP-KEY`. RFC 9553 keys `relatedTo` by related entity name.
    for (key, relation) in card.related_to.iter().flatten() {
        if states_spouse(key, relation) {
            entries.push(
                VCardEntry::new(VCardProperty::Other(X_EVOLUTION_SPOUSE.to_owned()))
                    .with_value(key.clone()),
            );
        }
        if states_manager(key, relation) {
            entries.push(
                VCardEntry::new(VCardProperty::Other(X_EVOLUTION_MANAGER.to_owned()))
                    .with_value(key.clone()),
            );
        }
        if states_assistant(key, relation) {
            entries.push(
                VCardEntry::new(VCardProperty::Other(X_EVOLUTION_ASSISTANT.to_owned()))
                    .with_value(key.clone()),
            );
        }
    }

    // Emit all mappable tags on one `CATEGORIES` line.
    // Tags identify themselves. This line omits `X-JMAP-KEY`.
    let tags = drawn_tags(card);
    if !tags.is_empty() {
        entries.push(
            VCardEntry::new(VCardProperty::Categories).with_values(
                tags.into_iter()
                    .map(|tag| VCardValue::Text(tag.to_owned()))
                    .collect(),
            ),
        );
    }

    let orphan_group_start = labels.len();
    group_labelled_entries(&mut entries, labels);
    emit_orphan_groups(card, &mut entries, orphan_group_start);
    let mut out = String::from("BEGIN:VCARD\r\nVERSION:3.0\r\n");
    for entry in &entries {
        entry
            .write_to(&mut out, true)
            .expect("writing to String never fails");
    }
    out.push_str("END:VCARD\r\n");
    fold_overlong_lines(out)
}

/// Unpacks quoted comma-separated `TYPE="a,b"` parameters on `RELATED` lines
/// into repeated `TYPE` parameters so `calcard` does not drop non-IANA tokens
/// (such as `manager`, `assistant`, or custom relation labels).
fn normalize_related_type_params(header: &str) -> Option<String> {
    let mut changed = false;
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    for (idx, ch) in header.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parts.push(&header[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[start..]);

    let mut out = String::with_capacity(header.len());
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        if i > 0
            && let Some((name, val)) = part.split_once('=')
            && name.trim().eq_ignore_ascii_case("TYPE")
            && val.len() >= 2
            && val.starts_with('"')
            && val.ends_with('"')
            && val[1..val.len() - 1].contains(',')
        {
            changed = true;
            let inner = &val[1..val.len() - 1];
            let mut first = true;
            for token in inner.split(',') {
                if !first {
                    out.push(';');
                }
                first = false;
                out.push_str(name);
                out.push('=');
                if token.contains([';', ':']) {
                    out.push('"');
                    out.push_str(token);
                    out.push('"');
                } else {
                    out.push_str(token);
                }
            }
        } else {
            out.push_str(part);
        }
    }
    changed.then_some(out)
}

/// Normalize extended ISO 8601 values on calendar properties before `calcard`
/// parses them.
///
/// This import shim keeps day and timezone fields across supported vCard
/// versions.
fn normalize_vcard_dates(vcard: &str) -> String {
    let mut out = String::with_capacity(vcard.len());
    let mut remaining = vcard;
    let mut in_qp_continuation = false;
    while !remaining.is_empty() {
        let (line_with_ending, rest) = match remaining.find('\n') {
            Some(pos) => (&remaining[..=pos], &remaining[pos + 1..]),
            None => (remaining, ""),
        };
        remaining = rest;

        let line_trimmed_ending = line_with_ending.trim_end_matches(['\r', '\n']);
        let ending = &line_with_ending[line_trimmed_ending.len()..];

        // Pass quoted-printable soft-wrapped continuation lines straight through so
        // `calcard` decodes `=\r\n` without losing leading literal spaces or
        // rewriting property-like text inside the encoded value.
        if in_qp_continuation {
            in_qp_continuation = line_trimmed_ending.ends_with('=');
            out.push_str(line_with_ending);
            continue;
        }

        // Orphaned continuation lines must never be rewritten as new properties.
        if line_trimmed_ending.starts_with([' ', '\t']) {
            out.push_str(line_with_ending);
            continue;
        }

        // Unfold RFC 2425 / RFC 6350 folded continuation lines before property
        // inspection and before `calcard` parses them. Unfolding here prevents
        // continuation lines from being mistaken for properties and avoids
        // `calcard`'s tokenizer dropping repeated spaces or tabs in unquoted
        // parameter values after a fold. Stop unfolding once a header states
        // `QUOTED-PRINTABLE` so `=\r\n` soft breaks keep leading literal spaces.
        let mut owned_logical: Option<(String, &str)> = None;
        let is_qp_already = split_vcard_property_line(line_trimmed_ending)
            .is_some_and(|(header, _)| states_quoted_printable(header));
        if !is_qp_already && remaining.starts_with([' ', '\t']) {
            let mut buf = line_trimmed_ending.to_owned();
            let mut last_ending = ending;
            while remaining.starts_with([' ', '\t']) {
                if split_vcard_property_line(&buf)
                    .is_some_and(|(header, _)| states_quoted_printable(header))
                {
                    break;
                }
                let (cont_with_ending, next_rest) = match remaining.find('\n') {
                    Some(pos) => (&remaining[..=pos], &remaining[pos + 1..]),
                    None => (remaining, ""),
                };
                remaining = next_rest;
                let cont_trimmed = cont_with_ending.trim_end_matches(['\r', '\n']);
                last_ending = &cont_with_ending[cont_trimmed.len()..];
                buf.push_str(&cont_trimmed[1..]);
            }
            owned_logical = Some((buf, last_ending));
        }

        let (logical_line, logical_ending) = match owned_logical.as_ref() {
            Some((buf, end)) => (buf.as_str(), *end),
            None => (line_trimmed_ending, ending),
        };

        if let Some((header, value)) = split_vcard_property_line(logical_line) {
            if states_quoted_printable(header) {
                in_qp_continuation = logical_line.ends_with('=');
                if let Some((buf, end)) = owned_logical {
                    out.push_str(&buf);
                    out.push_str(end);
                } else {
                    out.push_str(line_with_ending);
                }
                continue;
            }
            let prop_name = header
                .split(';')
                .next()
                .unwrap_or(header)
                .rsplit('.')
                .next()
                .unwrap_or(header)
                .trim();
            if is_date_property_name(prop_name) {
                if states_value_text(header) {
                    out.push_str(header);
                    out.push(':');
                    out.push_str(value);
                    out.push_str(logical_ending);
                    continue;
                }
                match read_partial_date(value) {
                    Some(parsed) => {
                        let preserve = parsed.canonical_truncated().or_else(|| {
                            // `calcard`'s vCard 3.0 legacy parser saturates compact
                            // `YYYYMMDDTHHMMSS±HHMM` timestamps into `year = 65535`,
                            // while its vCard 4.0 parser drops the day on extended
                            // `YYYY-MM-DDTHH:MM:SS±HH:MM`. Preserve the parsed date.
                            value
                                .split_once(['T', 't'])
                                .is_some_and(|(_, time)| time.contains(['+', '-']))
                                .then(|| parsed.canonical_date())
                                .flatten()
                        });
                        if let Some(canonical) = preserve {
                            out.push_str(header);
                            out.push(';');
                            out.push_str(X_JMAP_DATE);
                            out.push('=');
                            out.push_str(&canonical);
                            out.push(':');
                            out.push_str(value);
                            out.push_str(logical_ending);
                            continue;
                        }
                        let normalized_val = normalize_date_value(value);
                        out.push_str(header);
                        if has_param_name(header, X_JMAP_DATE) {
                            out.push(';');
                            out.push_str(X_JMAP_DATE);
                            out.push_str("=NONE");
                        }
                        out.push(':');
                        out.push_str(&normalized_val);
                        out.push_str(logical_ending);
                        continue;
                    }
                    None if !has_param_name(header, "ENCODING") => {
                        out.push_str(header);
                        out.push(';');
                        out.push_str(X_JMAP_DATE);
                        out.push_str("=INVALID:");
                        out.push_str(value);
                        out.push_str(logical_ending);
                        continue;
                    }
                    None => {}
                }
            }
            if (prop_name.eq_ignore_ascii_case("RELATED")
                || prop_name.eq_ignore_ascii_case(X_EVOLUTION_RELATED))
                && let Some(rewritten) = normalize_related_type_params(header)
            {
                out.push_str(&rewritten);
                out.push(':');
                out.push_str(value);
                out.push_str(logical_ending);
                continue;
            }
            if (prop_name.eq_ignore_ascii_case("PHOTO") || prop_name.eq_ignore_ascii_case("KEY"))
                && states_base64_encoding(header)
            {
                let compact: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                if !compact.is_empty() && decoded(&compact).is_some() {
                    out.push_str(&without_encoding_param(header));
                    out.push(';');
                    out.push_str(X_JMAP_INLINE);
                    out.push_str("=B64:");
                    out.push_str(&compact);
                    out.push_str(logical_ending);
                    continue;
                }
            }
            if prop_name.eq_ignore_ascii_case("PHOTO") && states_base64_encoding(header) {
                out.push_str(header);
                out.push(';');
                out.push_str(X_JMAP_INLINE);
                out.push_str("=TRUE:");
                out.push_str(value);
                out.push_str(logical_ending);
                continue;
            }
            if prop_name.eq_ignore_ascii_case("KEY") && states_base64_encoding(header) {
                let compact: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
                let valid = !compact.is_empty() && decoded(&compact).is_some();
                out.push_str(header);
                out.push(';');
                out.push_str(X_JMAP_INLINE);
                out.push_str(if valid { "=TRUE:" } else { "=INVALID:" });
                out.push_str(if valid { &compact } else { value });
                out.push_str(logical_ending);
                continue;
            }
            if prop_name.eq_ignore_ascii_case("KEY")
                && strip_prefix_ci(value.trim(), DATA_SCHEME).is_some()
            {
                let valid = data_uri(value.trim()).is_some_and(|parsed| {
                    if parsed.base64 {
                        decoded(parsed.payload).is_some_and(|bytes| !bytes.is_empty())
                    } else {
                        !parsed.payload.is_empty()
                    }
                });
                if !valid {
                    out.push_str(header);
                    out.push(';');
                    out.push_str(X_JMAP_INLINE);
                    out.push_str("=INVALID:");
                    out.push_str(value);
                    out.push_str(logical_ending);
                    continue;
                }
            }
        }
        if let Some((buf, end)) = owned_logical {
            out.push_str(&buf);
            out.push_str(end);
        } else {
            out.push_str(line_with_ending);
        }
    }
    out
}

/// The property header with its `ENCODING` parameter removed.
fn without_encoding_param(header: &str) -> String {
    header
        .split(';')
        .enumerate()
        .filter(|(index, param)| {
            *index == 0
                || !param
                    .split_once('=')
                    .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("ENCODING"))
        })
        .map(|(_, param)| param)
        .collect::<Vec<_>>()
        .join(";")
}

/// The inline bytes of a `PHOTO` or `KEY` line that states `X-JMAP-INLINE`.
///
/// The value `B64` marks base64 text that this crate decodes, so `calcard` cannot read the bytes as a URI.
fn inline_bytes(entry: &VCardEntry, raw_text: String) -> Vec<u8> {
    let b64 = entry_param(entry, X_JMAP_INLINE).is_some_and(|v| v.eq_ignore_ascii_case("B64"));
    if b64 && let Some(bytes) = decoded(&raw_text) {
        return bytes;
    }
    entry_binary(entry).map_or_else(|| raw_text.into_bytes(), <[u8]>::to_vec)
}

/// Whether a property header states `ENCODING=b` (vCard 3.0) or
/// `ENCODING=BASE64` (vCard 2.1).
fn states_base64_encoding(header: &str) -> bool {
    header.split(';').skip(1).any(|param| {
        param.split_once('=').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("ENCODING")
                && (value.eq_ignore_ascii_case("b") || value.eq_ignore_ascii_case("BASE64"))
        })
    })
}

/// Whether a property header states `ENCODING=QUOTED-PRINTABLE` or bare
/// vCard 2.1 `QUOTED-PRINTABLE`.
fn states_quoted_printable(header: &str) -> bool {
    header.split(';').skip(1).any(|param| {
        let trimmed = param.trim();
        trimmed.eq_ignore_ascii_case("QUOTED-PRINTABLE")
            || trimmed.split_once('=').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("ENCODING")
                    && value
                        .trim()
                        .trim_matches('"')
                        .eq_ignore_ascii_case("QUOTED-PRINTABLE")
            })
    })
}

/// Whether a property header states `VALUE=text`.
fn states_value_text(header: &str) -> bool {
    header.split(';').skip(1).any(|param| {
        param.split_once('=').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("VALUE")
                && value.trim().trim_matches('"').eq_ignore_ascii_case("text")
        })
    })
}

/// Whether a property header contains a parameter with the given name.
fn has_param_name(header: &str, wanted: &str) -> bool {
    header.split(';').skip(1).any(|param| {
        param
            .split_once('=')
            .map_or(param, |(name, _)| name)
            .trim()
            .eq_ignore_ascii_case(wanted)
    })
}

fn is_date_property_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("BDAY")
        || name.eq_ignore_ascii_case("ANNIVERSARY")
        || name.eq_ignore_ascii_case("DEATHDATE")
        || name.eq_ignore_ascii_case(X_EVOLUTION_ANNIVERSARY)
        || name.eq_ignore_ascii_case("X-ABDATE")
        || name.eq_ignore_ascii_case("X-AB-DATE")
}

fn split_vcard_property_line(line: &str) -> Option<(&str, &str)> {
    let mut in_quotes = false;
    for (idx, byte) in line.bytes().enumerate() {
        match byte {
            b'"' => in_quotes = !in_quotes,
            b':' if !in_quotes => {
                return Some((&line[..idx], &line[idx + 1..]));
            }
            _ => {}
        }
    }
    None
}

fn normalize_date_value(val: &str) -> String {
    let bytes = val.as_bytes();
    if bytes.len() == 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        // Convert extended `YYYY-MM-DD` dates to basic `YYYYMMDD`.
        let year = &val[0..4];
        let month = &val[5..7];
        let day = &val[8..10];
        format!("{year}{month}{day}")
    } else if bytes.len() > 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && matches!(bytes[10], b'T' | b't')
    {
        // Convert extended `YYYY-MM-DDT...` timestamps to basic format.
        let year = &val[0..4];
        let month = &val[5..7];
        let day = &val[8..10];
        let mut out = format!("{year}{month}{day}T");
        for ch in val[11..].chars() {
            if ch != ':' {
                out.push(ch);
            }
        }
        out
    } else {
        val.to_owned()
    }
}

/// Reads a vCard (2.1, 3.0, or 4.0) into a contact card. If the text has more
/// than one vCard, reads only the first.
///
/// The `id` of the card is the `UID` of the vCard. For a vCard that did not come
/// from [`card_to_vcard`], that is not a JMAP id: remove it before you create the
/// card on a server.
///
/// # Errors
///
/// Returns an error if the text is not one complete vCard.
pub fn vcard_to_card(vcard: &str) -> Result<ContactCard, VCardError> {
    let normalized = normalize_vcard_dates(vcard);
    let card = match Parser::new(&normalized).strict().entry() {
        Entry::VCard(card) => card,
        Entry::UnterminatedComponent(_) => return Err(VCardError::Unterminated),
        Entry::InvalidLine(line) => return Err(VCardError::Malformed(line)),
        _ => return Err(VCardError::NotAVCard),
    };
    let text = |name: &str| {
        card.entries
            .iter()
            .find(|entry| entry.name.as_str().eq_ignore_ascii_case(name))
            .map(entry_text)
            .filter(|value| !value.is_empty())
    };

    let is_eds_list = card.entries.iter().any(|entry| {
        entry.name.as_str().eq_ignore_ascii_case(X_EVOLUTION_LIST)
            && entry_text(entry).trim().eq_ignore_ascii_case("TRUE")
    });
    let is_vcard4_group = card
        .entries
        .iter()
        .find(|entry| entry.name.as_str().eq_ignore_ascii_case("KIND"))
        .is_some_and(|entry| entry_text(entry).trim().eq_ignore_ascii_case(GROUP_KIND));
    let is_group = is_eds_list || is_vcard4_group;

    let name = read_name(&card.entries);
    let mut nicknames = BTreeMap::new();
    let mut emails = BTreeMap::new();
    let mut members = BTreeMap::new();
    let mut member_details = Map::new();
    let mut bare_members = Vec::new();
    let mut phones = BTreeMap::new();
    let mut addresses = BTreeMap::new();
    let mut organizations = BTreeMap::new();
    let mut titles = BTreeMap::new();
    let mut notes = BTreeMap::new();
    let mut anniversaries: BTreeMap<String, Anniversary> = BTreeMap::new();
    let mut links = BTreeMap::new();
    let mut calendars = BTreeMap::new();
    let mut scheduling_addresses = BTreeMap::new();
    let mut media = BTreeMap::new();
    let mut crypto_keys = BTreeMap::new();
    let mut online_services = BTreeMap::new();
    let mut related_to = BTreeMap::new();

    let mut group_labels = BTreeMap::new();
    for entry in &card.entries {
        if let Some(group) = entry.group.as_deref()
            && entry.name.as_str().eq_ignore_ascii_case("X-ABLabel")
        {
            let text = entry_text(entry);
            if !text.is_empty() {
                group_labels.insert(group, text);
            }
        }
    }

    // An `X-ABLabel` or `X-ABADR` alone in its group has no companion
    // property left to attach to (the property it labelled is already gone).
    // Keep its text so a later write does not lose it.
    let mut group_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for entry in &card.entries {
        if let Some(group) = entry.group.as_deref() {
            *group_counts.entry(group).or_insert(0) += 1;
        }
    }
    let mut orphan_groups = Vec::new();
    for entry in &card.entries {
        let Some(group) = entry.group.as_deref() else {
            continue;
        };
        if group_counts.get(group).copied() != Some(1) {
            continue;
        }
        let kind = if entry.name.as_str().eq_ignore_ascii_case(X_AB_LABEL) {
            "label"
        } else if entry.name.as_str().eq_ignore_ascii_case(X_AB_ADR) {
            "addr"
        } else {
            continue;
        };
        let text = entry_text(entry);
        if text.is_empty() {
            continue;
        }
        orphan_groups.push(serde_json::json!({"kind": kind, "value": text}));
    }

    for entry in &card.entries {
        let name_upper = entry.name.as_str().to_ascii_uppercase();
        match name_upper.as_str() {
            "NICKNAME" => {
                // Parse as RFC 2426 `text-list`, matching calcard and EDS.
                // Unescaped commas stay in one nickname instead of splitting it.
                let mut nickname = Nickname::new(entry_text_list(entry));
                nickname.contexts = read_flags(&CONTEXTS, entry);
                nickname.pref = read_pref(entry);
                if !states_nickname(&nickname) {
                    continue;
                }
                nicknames.insert(entry_key(entry, "k", &nicknames), nickname);
            }
            "MEMBER" | X_EVOLUTION_MEMBER if is_group => {
                let member = entry_text(entry);
                if states_member(&member, true) {
                    members.insert(member, true);
                }
            }
            "EMAIL" if is_eds_list => {
                read_group_email_entry(entry, &mut members, &mut member_details, &mut bare_members);
            }
            "EMAIL" => {
                let address = entry_text(entry);
                if address.is_empty() {
                    continue;
                }
                let mut contexts = read_flags(&CONTEXTS, entry);
                let mut extra = BTreeMap::new();
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    match clean.to_ascii_lowercase().as_str() {
                        "work" | "school" => {
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"work": true}));
                            }
                        }
                        "home" => {
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"private": true}));
                            }
                        }
                        "other" => {}
                        _ => {
                            extra.insert("label".to_owned(), Value::String(clean.to_owned()));
                        }
                    }
                }
                let mut email = ContactEmail::new(address);
                email.contexts = contexts;
                email.pref = read_pref(entry);
                email.extra = extra;
                emails.insert(entry_key(entry, "e", &emails), email);
            }
            "TEL" => {
                let number = entry_text(entry);
                if number.is_empty() {
                    continue;
                }
                let mut contexts = read_flags(&CONTEXTS, entry);
                let mut features = read_phone_flags(entry);
                let mut extra = BTreeMap::new();
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    let clean_lower = clean.to_ascii_lowercase();
                    match clean_lower.as_str() {
                        "mobile" | "cell" | "iphone" => {
                            let mut map = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = map.as_object_mut() {
                                obj.insert("mobile".to_owned(), Value::Bool(true));
                            }
                            features = Some(map);
                        }
                        "pager" => {
                            let mut map = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = map.as_object_mut() {
                                obj.insert("pager".to_owned(), Value::Bool(true));
                            }
                            features = Some(map);
                        }
                        "workfax" | "work fax" => {
                            let mut fmap = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = fmap.as_object_mut() {
                                obj.insert("fax".to_owned(), Value::Bool(true));
                            }
                            features = Some(fmap);
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"work": true}));
                            }
                        }
                        "homefax" | "home fax" => {
                            let mut fmap = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = fmap.as_object_mut() {
                                obj.insert("fax".to_owned(), Value::Bool(true));
                            }
                            features = Some(fmap);
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"private": true}));
                            }
                        }
                        "fax" => {
                            let mut fmap = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = fmap.as_object_mut() {
                                obj.insert("fax".to_owned(), Value::Bool(true));
                            }
                            features = Some(fmap);
                        }
                        "work" | "school" => {
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"work": true}));
                            }
                        }
                        "home" => {
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"private": true}));
                            }
                        }
                        "main" => {
                            let mut fmap = features.unwrap_or_else(|| serde_json::json!({}));
                            if let Some(obj) = fmap.as_object_mut() {
                                obj.insert("voice".to_owned(), Value::Bool(true));
                            }
                            features = Some(fmap);
                            if contexts.is_none() {
                                contexts = Some(serde_json::json!({"work": true}));
                            }
                        }
                        "other" => {}
                        _ => {
                            extra.insert("label".to_owned(), Value::String(clean.to_owned()));
                        }
                    }
                }
                let mut phone = ContactPhone::new(number);
                phone.contexts = contexts;
                phone.features = features;
                phone.pref = read_pref(entry);
                phone.extra = extra;
                phones.insert(entry_key(entry, "p", &phones), phone);
            }
            "ADR" => {
                let group_label = entry
                    .group
                    .as_deref()
                    .and_then(|g| group_labels.get(g))
                    .map(String::as_str);
                let Some(address) = read_address(entry, group_label) else {
                    continue;
                };
                addresses.insert(entry_key(entry, "a", &addresses), address);
            }
            "ORG" => {
                let Some(organization) = read_organization(entry) else {
                    continue;
                };
                organizations.insert(entry_key(entry, "o", &organizations), organization);
            }
            "TITLE" | "ROLE" => {
                let Some(title) = read_title(entry) else {
                    continue;
                };
                titles.insert(entry_key(entry, "t", &titles), title);
            }
            "NOTE" => {
                let note = Note::new(entry_text(entry));
                if !states_note(&note) {
                    continue;
                }
                notes.insert(entry_key(entry, "n", &notes), note);
            }
            "URL" | X_EVOLUTION_BLOG_URL | X_EVOLUTION_VIDEO_URL => {
                // Read URI text as one value.
                // `calcard` does not split URI commas or semicolons.
                // Query tags stay inside the URI the line states.
                let mut kind = if name_upper == "URL" {
                    None
                } else if name_upper == X_EVOLUTION_BLOG_URL {
                    Some("blog".to_owned())
                } else {
                    Some("video".to_owned())
                };
                let mut contexts = read_flags(&CONTEXTS, entry);
                let mut extra = BTreeMap::new();
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    let clean_lower = clean.to_ascii_lowercase();
                    match clean_lower.as_str() {
                        "homepage" | "home page" => {
                            kind = None;
                        }
                        "blog" => {
                            kind = Some("blog".to_owned());
                        }
                        "work" | "school" => {
                            contexts = Some(serde_json::json!({"work": true}));
                        }
                        "home" => {
                            contexts = Some(serde_json::json!({"private": true}));
                        }
                        "other" => {}
                        _ => {
                            extra.insert("label".to_owned(), Value::String(clean.to_owned()));
                        }
                    }
                }
                let link = {
                    let mut v = Link::default();
                    v.uri = entry_text(entry);
                    v.kind = kind;
                    v.contexts = contexts;
                    v.pref = read_pref(entry);
                    v.extra = extra;
                    v
                };
                if !states_link(&link) {
                    continue;
                }
                links.insert(entry_key(entry, "l", &links), link);
            }
            // `CALURI` and `FBURL` share one map, so keys must stay disjoint.
            "CALURI" | "FBURL" => {
                let uri = entry_text(entry);
                if uri.is_empty() {
                    continue;
                }
                let mut contexts = None;
                let mut label = None;
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    match clean.to_ascii_lowercase().as_str() {
                        "work" | "school" => contexts = Some(serde_json::json!({"work": true})),
                        "home" => contexts = Some(serde_json::json!({"private": true})),
                        "other" | "" => {}
                        _ => label = Some(clean.to_owned()),
                    }
                }
                let mut calendar = Calendar::default();
                calendar.kind = calendar_kind(&name_upper).map(str::to_owned);
                calendar.uri = uri;
                calendar.contexts = contexts;
                calendar.media_type = entry_param(entry, "MEDIATYPE")
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
                calendar.pref = read_pref(entry);
                calendar.label = label;
                calendar.extra = BTreeMap::new();
                calendars.insert(entry_key(entry, "c", &calendars), calendar);
            }
            "CALADRURI" | X_EVOLUTION_CALADRURI => {
                let mut address = SchedulingAddress::new(entry_text(entry));
                if !states_scheduling_address(&address) {
                    continue;
                }
                let mut contexts = None;
                let mut label = None;
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    match clean.to_ascii_lowercase().as_str() {
                        "work" | "school" => contexts = Some(serde_json::json!({"work": true})),
                        "home" => contexts = Some(serde_json::json!({"private": true})),
                        "other" | "" => {}
                        _ => label = Some(clean.to_owned()),
                    }
                }
                address.contexts = contexts;
                address.pref = read_pref(entry);
                address.label = label;
                scheduling_addresses.insert(entry_key(entry, "s", &scheduling_addresses), address);
            }
            "PHOTO" => {
                let Some(photo) = read_photo(entry) else {
                    continue;
                };
                media.insert(entry_key(entry, "m", &media), photo);
            }
            "KEY" => {
                let Some(key) = read_crypto_key(entry) else {
                    continue;
                };
                crypto_keys.insert(entry_key(entry, "k", &crypto_keys), key);
            }
            "RELATED" | X_EVOLUTION_RELATED => {
                let Some(key) = read_related_key(entry) else {
                    continue;
                };
                let relation_types = read_related_types(entry, &group_labels);
                let entry_rel = related_to.entry(key).or_insert_with(|| {
                    let mut v = Relation::new();
                    v.relation = Some(BTreeMap::new());
                    v
                });
                let types = entry_rel.relation.get_or_insert_with(BTreeMap::new);
                for relation_type in relation_types {
                    types.insert(relation_type, Value::Bool(true));
                }
            }
            // Keep each related-name line that EDS exposes, or save can drop data.
            // This path keys by line text and ignores `X-JMAP-KEY`.
            X_EVOLUTION_SPOUSE
            | X_EVOLUTION_MANAGER
            | X_EVOLUTION_ASSISTANT
            | "X-ABRELATEDNAMES"
            | "X-AB-RELATED-NAMES" => {
                let name = entry_text(entry);
                if !names_a_person(&name) {
                    continue;
                }
                let relation_type = if name_upper == X_EVOLUTION_SPOUSE {
                    SPOUSE_RELATION.to_owned()
                } else if name_upper == X_EVOLUTION_MANAGER {
                    MANAGER_RELATION.to_owned()
                } else if name_upper == X_EVOLUTION_ASSISTANT {
                    ASSISTANT_RELATION.to_owned()
                } else if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    if clean.is_empty() {
                        "contact".to_owned()
                    } else {
                        normalize_relation_type(clean)
                    }
                } else {
                    continue;
                };
                let entry_rel = related_to.entry(name).or_insert_with(|| {
                    let mut v = Relation::new();
                    v.relation = Some(BTreeMap::new());
                    v
                });
                let types = entry_rel.relation.get_or_insert_with(BTreeMap::new);
                types.insert(relation_type, Value::Bool(true));
            }
            "BDAY"
            | "ANNIVERSARY"
            | "DEATHDATE"
            | X_EVOLUTION_ANNIVERSARY
            | "X-ABDATE"
            | "X-AB-DATE" => {
                if name_upper == "X-ABDATE" || name_upper == "X-AB-DATE" {
                    if let Some(date) = read_entry_partial_date(entry) {
                        let raw_label = entry
                            .group
                            .as_deref()
                            .and_then(|group| group_labels.get(group));
                        let mut extra = BTreeMap::new();
                        // RFC 9553 Section 2.8.1 allows only `birth`, `death`, or
                        // `wedding` for `kind`. An Apple label that is none of
                        // these has no home on `kind`; keep its text in a vendor
                        // property instead of sending an invalid `kind` value
                        // that a server refuses or strips.
                        let kind = match raw_label.map(|raw| clean_apple_label(raw)) {
                            Some(clean) => match clean.to_ascii_lowercase().as_str() {
                                "anniversary" | "wedding" => "wedding".to_owned(),
                                "birthday" | "birth" => "birth".to_owned(),
                                "death" => "death".to_owned(),
                                "" => "wedding".to_owned(),
                                _ => {
                                    extra.insert(
                                        VENDOR_ANNIVERSARY_LABEL.to_owned(),
                                        Value::String(clean.to_owned()),
                                    );
                                    "wedding".to_owned()
                                }
                            },
                            None => "wedding".to_owned(),
                        };
                        let anniversary = {
                            let mut v = Anniversary::default();
                            v.kind = kind;
                            v.date = Some(date.json());
                            v.extra = extra;
                            v
                        };
                        let key = entry_param(entry, X_JMAP_KEY).filter(|k| !k.is_empty());
                        if let Some(k) = key.as_deref()
                            && let Some(existing) = anniversaries.get(k)
                            && existing.kind == anniversary.kind
                            && existing.date == anniversary.date
                        {
                            continue;
                        }
                        if key.is_none()
                            && anniversaries.values().any(|existing| {
                                existing.kind == anniversary.kind
                                    && existing.date == anniversary.date
                            })
                        {
                            continue;
                        }
                        anniversaries.insert(entry_key(entry, "y", &anniversaries), anniversary);
                    }
                } else if let Some(anniversary) = read_anniversary(entry) {
                    let key = entry_param(entry, X_JMAP_KEY).filter(|k| !k.is_empty());
                    if let Some(k) = key.as_deref()
                        && let Some(existing) = anniversaries.get(k)
                        && existing.kind == anniversary.kind
                        && existing.date == anniversary.date
                    {
                        continue;
                    }
                    if key.is_none()
                        && anniversaries.values().any(|existing| {
                            existing.kind == anniversary.kind && existing.date == anniversary.date
                        })
                    {
                        continue;
                    }
                    anniversaries.insert(entry_key(entry, "y", &anniversaries), anniversary);
                }
            }
            "IMPP" => {
                let Some(entry_obj) = read_impp(entry, &group_labels) else {
                    continue;
                };
                online_services.insert(entry_key(entry, "s", &online_services), entry_obj);
            }
            // EDS stores IM handles on these `X-` lines.
            // Skip services this mapping does not state.
            // Do not read `TYPE`: the slot name selects the service.
            name => {
                let Some(service) = service_of(name) else {
                    continue;
                };
                let handle = entry_text(entry);
                if handle.is_empty() {
                    continue;
                }
                let mut label = None;
                if let Some(group) = entry.group.as_deref()
                    && let Some(raw_label) = group_labels.get(group)
                {
                    let clean = clean_apple_label(raw_label);
                    if !clean.is_empty() && !clean.eq_ignore_ascii_case("other") {
                        label = Some(clean.to_owned());
                    }
                }
                let (user, uri) = read_handle(service, handle);
                let mut entry_obj = OnlineService::new().with_service(service.to_owned());
                entry_obj.user = user;
                entry_obj.uri = uri;
                entry_obj.label = label;
                online_services.insert(entry_key(entry, "s", &online_services), entry_obj);
            }
        }
    }

    // Read `LABEL` after `ADR` so labels attach to parsed addresses.
    for entry in card
        .entries
        .iter()
        .filter(|entry| entry.name.as_str().eq_ignore_ascii_case("LABEL"))
    {
        let full = entry_text(entry);
        if full.is_empty() {
            continue;
        }
        let contexts = read_flags(&CONTEXTS, entry);
        let key = label_entry(entry, contexts.as_ref(), &addresses, &full);
        let address = addresses.entry(key).or_insert_with(|| {
            let mut address = Address::default();
            address.contexts = contexts;
            address
        });
        address.full = Some(full);
        if let Some(pref) = read_pref(entry)
            && !address.extra.contains_key("pref")
        {
            address
                .extra
                .insert("pref".to_owned(), serde_json::Value::from(pref));
        }
    }

    let mut contact_card = ContactCard::default();
    contact_card.id = text("UID").map(Into::into);
    // Membership depends on the EDS source being served.
    // The backend fills it in during create.
    contact_card.address_book_ids = None;
    contact_card.card_type = Some("Card".to_owned());
    contact_card.version = Some("1.0".to_owned());
    // Without `X-JMAP-UID`, `UID` gives the uid (RFC 9555 2.11.8).
    contact_card.uid = text(X_JMAP_UID).or_else(|| text("UID"));
    contact_card.name = name;
    contact_card.nicknames = (!nicknames.is_empty()).then_some(nicknames);
    contact_card.emails = (!emails.is_empty()).then_some(emails);
    contact_card.phones = (!phones.is_empty()).then_some(phones);
    contact_card.addresses = (!addresses.is_empty()).then_some(addresses);
    contact_card.organizations = (!organizations.is_empty()).then_some(organizations);
    contact_card.titles = (!titles.is_empty()).then_some(titles);
    contact_card.notes = (!notes.is_empty()).then_some(notes);
    contact_card.anniversaries = (!anniversaries.is_empty()).then_some(anniversaries);
    contact_card.links = (!links.is_empty()).then_some(links);
    contact_card.calendars = (!calendars.is_empty()).then_some(calendars);
    contact_card.scheduling_addresses =
        (!scheduling_addresses.is_empty()).then_some(scheduling_addresses);
    // vCard 3.0 exposes media through `PHOTO` only.
    // Other media kinds stay absent here and stay in save-path extras.
    contact_card.media = (!media.is_empty()).then_some(media);
    contact_card.online_services = (!online_services.is_empty()).then_some(online_services);
    contact_card.keywords = read_keywords(&card.entries);
    // Keep only relations represented by mapped vCard lines on read.
    // Keep other relation kinds in extras.
    contact_card.related_to = (!related_to.is_empty()).then_some(related_to);
    contact_card.crypto_keys = (!crypto_keys.is_empty()).then_some(crypto_keys);
    contact_card.directories = None;
    contact_card.personal_info = None;
    contact_card.speak_to_as = None;
    contact_card.preferred_languages = None;
    contact_card.localizations = None;
    let mut card_extra = BTreeMap::new();
    if is_group {
        contact_card.kind = Some(GROUP_KIND.to_owned());
        contact_card.members = (!members.is_empty()).then_some(members);
        if let Some(show) = read_list_show_addresses(&card.entries) {
            card_extra.insert(VENDOR_LIST_SHOW_ADDRESSES.to_owned(), Value::Bool(show));
        }
        if !member_details.is_empty() {
            card_extra.insert(
                VENDOR_MEMBER_DETAILS.to_owned(),
                Value::Object(member_details),
            );
        }
        if !bare_members.is_empty() {
            card_extra.insert(VENDOR_BARE_MEMBERS.to_owned(), Value::Array(bare_members));
        }
    } else {
        contact_card.kind = None;
    }
    if !orphan_groups.is_empty() {
        card_extra.insert(VENDOR_ORPHAN_GROUPS.to_owned(), Value::Array(orphan_groups));
    }
    contact_card.extra = card_extra;
    Ok(contact_card)
}

/// Emit `X-EVOLUTION-LIST` lines and destination `EMAIL` lines for a group card.
fn emit_group_entries(card: &ContactCard, entries: &mut Vec<VCardEntry>) {
    entries.push(
        VCardEntry::new(VCardProperty::Other(X_EVOLUTION_LIST.to_owned()))
            .with_value("TRUE".to_owned()),
    );
    if let Some(show) = card
        .extra
        .get(VENDOR_LIST_SHOW_ADDRESSES)
        .and_then(Value::as_bool)
    {
        let flag = if show { "TRUE" } else { "FALSE" };
        entries.push(
            VCardEntry::new(VCardProperty::Other(
                X_EVOLUTION_LIST_SHOW_ADDRESSES.to_owned(),
            ))
            .with_value(flag.to_owned()),
        );
    }

    let details_map = card
        .extra
        .get(VENDOR_MEMBER_DETAILS)
        .and_then(Value::as_object);
    for (member_uid, &active) in card.members.iter().flatten() {
        if !states_member(member_uid, active) {
            continue;
        }
        let detail_obj = details_map
            .and_then(|m| m.get(member_uid))
            .and_then(Value::as_object);
        let name = detail_obj
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
            .filter(|s| is_drawable_group_token(s));
        let email = detail_obj
            .and_then(|d| d.get("email"))
            .and_then(Value::as_str)
            .filter(|s| is_drawable_group_token(s));

        let mut params = Vec::new();
        let card_uid = detail_obj
            .and_then(|d| d.get("uid"))
            .and_then(Value::as_str)
            .filter(|s| is_drawable_group_token(s));
        if let Some(card_uid) = card_uid {
            params.push(VCardParameter::new(
                VCardParameterName::Other(X_JMAP_UID.to_owned()),
                param_value_text(card_uid),
            ));
        }
        params.push(VCardParameter::new(
            VCardParameterName::Other(X_EVOLUTION_DEST_CONTACT_UID.to_owned()),
            param_value_text(member_uid),
        ));
        if let Some(name) = name {
            params.push(VCardParameter::new(
                VCardParameterName::Other(X_EVOLUTION_DEST_NAME.to_owned()),
                param_value_text(name),
            ));
        }
        if let Some(email) = email {
            params.push(VCardParameter::new(
                VCardParameterName::Other(X_EVOLUTION_DEST_EMAIL.to_owned()),
                param_value_text(email),
            ));
        }
        let value = match (name, email) {
            (Some(n), Some(e)) => destination_text(n, e),
            (None, Some(e)) => e.to_owned(),
            _ => member_uid.clone(),
        };
        entries.push(
            VCardEntry::new(VCardProperty::Email)
                .with_params(params)
                .with_value(value),
        );
    }

    if let Some(bare_list) = card
        .extra
        .get(VENDOR_BARE_MEMBERS)
        .and_then(Value::as_array)
    {
        for item in bare_list {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let Some(email) = obj
                .get("email")
                .and_then(Value::as_str)
                .filter(|s| is_drawable_group_token(s))
            else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| is_drawable_group_token(s));
            let mut params = Vec::new();
            if let Some(name) = name {
                params.push(VCardParameter::new(
                    VCardParameterName::Other(X_EVOLUTION_DEST_NAME.to_owned()),
                    param_value_text(name),
                ));
            }
            params.push(VCardParameter::new(
                VCardParameterName::Other(X_EVOLUTION_DEST_EMAIL.to_owned()),
                param_value_text(email),
            ));
            let value = match name {
                Some(n) => destination_text(n, email),
                None => email.to_owned(),
            };
            entries.push(
                VCardEntry::new(VCardProperty::Email)
                    .with_params(params)
                    .with_value(value),
            );
        }
    }
}

/// Read `X-EVOLUTION-LIST-SHOW-ADDRESSES` as a boolean when present.
fn read_list_show_addresses(entries: &[VCardEntry]) -> Option<bool> {
    let raw = entries
        .iter()
        .find(|entry| {
            entry
                .name
                .as_str()
                .eq_ignore_ascii_case(X_EVOLUTION_LIST_SHOW_ADDRESSES)
        })
        .map(entry_text)?;
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("TRUE") {
        Some(true)
    } else if trimmed.eq_ignore_ascii_case("FALSE") {
        Some(false)
    } else {
        None
    }
}

/// Read one `EMAIL` destination line from an `X-EVOLUTION-LIST:TRUE` vCard.
fn read_group_email_entry(
    entry: &VCardEntry,
    members: &mut BTreeMap<String, bool>,
    member_details: &mut Map<String, Value>,
    bare_members: &mut Vec<Value>,
) {
    let member_uid = entry_param(entry, X_EVOLUTION_DEST_CONTACT_UID)
        .or_else(|| entry_param(entry, X_EVOLUTION_CONTACT_LIST_UID))
        .filter(|uid| states_member(uid, true));
    let dest_name =
        entry_param(entry, X_EVOLUTION_DEST_NAME).filter(|s| is_drawable_group_token(s));
    let dest_email =
        entry_param(entry, X_EVOLUTION_DEST_EMAIL).filter(|s| is_drawable_group_token(s));
    let raw_text = entry_text(entry);

    if let Some(uid) = member_uid {
        members.insert(uid.clone(), true);
        let (parsed_name, parsed_email) =
            if raw_text == uid || dest_email.as_deref() == Some(raw_text.as_str()) {
                (None, None)
            } else {
                parse_destination_value(&raw_text)
            };
        let name = dest_name.or(parsed_name);
        let email = dest_email.or_else(|| parsed_email.filter(|e| e != &uid));
        let card_uid = entry_param(entry, X_JMAP_UID).filter(|s| is_drawable_group_token(s));
        if name.is_some() || email.is_some() || card_uid.is_some() {
            let detail = member_details
                .entry(uid)
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(obj) = detail.as_object_mut() {
                if let Some(n) = name {
                    obj.insert("name".to_owned(), Value::String(n));
                }
                if let Some(e) = email {
                    obj.insert("email".to_owned(), Value::String(e));
                }
                if let Some(card_uid) = card_uid {
                    obj.insert("uid".to_owned(), Value::String(card_uid));
                }
            }
        }
    } else {
        let (parsed_name, parsed_email) = if dest_email.as_deref() == Some(raw_text.as_str()) {
            (None, None)
        } else {
            parse_destination_value(&raw_text)
        };
        let name = dest_name.or(parsed_name);
        let email = dest_email.or(parsed_email);
        let Some(email) = email.filter(|s| is_drawable_group_token(s)) else {
            return;
        };
        let mut bare = Map::new();
        if let Some(n) = name.filter(|s| is_drawable_group_token(s)) {
            bare.insert("name".to_owned(), Value::String(n));
        }
        bare.insert("email".to_owned(), Value::String(email));
        bare_members.push(Value::Object(bare));
    }
}

/// Returns the `EMAIL` value of a list member, as `e_destination_get_address` writes it.
///
/// EDS reads the value as an address list and takes the first address. Thus a
/// name with a special character of RFC 5322 §3.2.3 is a quoted string.
fn destination_text(name: &str, email: &str) -> String {
    const SPECIALS: &str = "()<>[]:;@\\,.\"";
    if !name.contains(|c| SPECIALS.contains(c)) {
        return format!("{name} <{email}>");
    }
    let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{quoted}\" <{email}>")
}

/// Extract display name and email from an EDS destination `EMAIL` value.
fn parse_destination_value(raw: &str) -> (Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if let Some(without_gt) = trimmed.strip_suffix('>')
        && let Some((before, inside)) = without_gt.rsplit_once('<')
    {
        let email = inside.trim().to_owned();
        let Some(email) = Some(email).filter(|s| is_drawable_group_token(s)) else {
            return (None, None);
        };
        let name_trimmed = before.trim();
        let unquoted = if name_trimmed.len() >= 2
            && name_trimmed.starts_with('"')
            && name_trimmed.ends_with('"')
        {
            name_trimmed[1..name_trimmed.len() - 1]
                .replace("\\\"", "\"")
                .replace("\\\\", "\\")
        } else {
            name_trimmed.to_owned()
        };
        let name = Some(unquoted).filter(|s| is_drawable_group_token(s));
        return (name, Some(email));
    }
    let email = Some(trimmed.to_owned()).filter(|s| is_drawable_group_token(s));
    (None, email)
}

/// Decode one `PHOTO` line into one media entry.
///
/// Read URI references (`VALUE=uri`) and inline image bytes.
/// `calcard` already applies transfer decoding.
/// Read `Text` and `Binary` values as-is.
/// Derive media type from `MEDIATYPE` or normalized `TYPE`.
fn read_photo(entry: &VCardEntry) -> Option<Media> {
    let raw_text = entry_text(entry);
    let states_value_uri =
        entry_param(entry, "VALUE").is_some_and(|value| value.eq_ignore_ascii_case(URI_VALUE));

    let media_type_param = entry_param(entry, "MEDIATYPE")
        .or_else(|| {
            entry_param(entry, "TYPE")
                .filter(|subtype| {
                    !subtype.eq_ignore_ascii_case(UNKNOWN_TYPE)
                        && !matches!(
                            subtype.to_ascii_uppercase().as_str(),
                            "WORK" | "HOME" | "PREF" | "OTHER"
                        )
                })
                .map(|subtype| {
                    if subtype.contains('/') {
                        subtype
                    } else {
                        format!("{IMAGE_PREFIX}{subtype}")
                    }
                })
        })
        .or_else(|| {
            entry.params.iter().find_map(|param| {
                let name = param.name.as_str();
                is_known_image_subtype(name).then(|| format!("{IMAGE_PREFIX}{name}"))
            })
        })
        .or_else(|| entry_binary_content_type(entry).map(str::to_owned));

    // `PHOTO` can only state images.
    // Drop non-image types so parse and emit stay symmetric.
    let media_type = media_type_param.filter(|mt| image_subtype(mt).is_some());

    // Inline bytes are never a URI, whatever they look like.
    let inline = entry_param(entry, X_JMAP_INLINE).is_some();

    let pref = read_pref(entry);

    if states_value_uri && !inline {
        if states_remote_photo_uri(&raw_text) {
            return (!raw_text.is_empty()).then(|| photo_entry(raw_text, media_type, pref));
        }
        if !raw_text.is_empty() {
            return None;
        }
    }

    if !inline && states_remote_photo_uri(&raw_text) {
        return (!raw_text.is_empty()).then(|| photo_entry(raw_text, media_type, pref));
    }

    if !inline && states_unsupported_photo_uri(&raw_text) {
        return None;
    }

    if !inline && states_empty_scheme_photo_uri(&raw_text) {
        return None;
    }

    let (bytes, stated_media_type) = if inline {
        (inline_bytes(entry, raw_text), None)
    } else if strip_prefix_ci(&raw_text, DATA_SCHEME).is_some() {
        if let Some(parsed) = data_uri(&raw_text) {
            let stated = parsed
                .base64
                .then_some(parsed.media_type)
                .flatten()
                .map(str::to_owned);
            let bytes =
                decoded(parsed.payload).or_else(|| entry_binary(entry).map(<[u8]>::to_vec))?;
            (bytes, stated)
        } else {
            let bytes = entry_binary(entry)?.to_vec();
            (bytes, None)
        }
    } else if let Some(bytes) = entry_binary(entry) {
        (bytes.to_vec(), None)
    } else {
        (raw_text.into_bytes(), None)
    };

    if bytes.is_empty() {
        return None;
    }

    let media_type = media_type
        .or_else(|| stated_media_type.filter(|mt| image_subtype(mt).is_some()))
        .or_else(|| sniffed_image_type(&bytes).map(str::to_owned));
    let uri = format!(
        "{DATA_SCHEME}{}{BASE64_MARKER},{}",
        media_type.as_deref().unwrap_or_default(),
        BASE64.encode(&bytes)
    );
    Some(photo_entry(uri, media_type, pref))
}

/// The media type that the first bytes of a common image format state, or `None`.
///
/// The contact editor of Evolution 3.57 and later writes a photo with no type.
fn sniffed_image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

fn is_known_image_subtype(subtype: &str) -> bool {
    matches!(
        subtype.to_ascii_uppercase().as_str(),
        "JPEG"
            | "JPG"
            | "PNG"
            | "GIF"
            | "TIFF"
            | "TIF"
            | "BMP"
            | "WEBP"
            | "SVG"
            | "SVG+XML"
            | "HEIC"
            | "AVIF"
            | "ICO"
    )
}

/// A media entry for a contact picture.
/// `PHOTO` states this kind, so this reader accepts only this kind.
fn photo_entry(uri: String, media_type: Option<String>, pref: Option<u32>) -> Media {
    {
        let mut media = Media::default();
        media.kind = Some(PHOTO_KIND.to_owned());
        media.uri = Some(uri);
        media.media_type = media_type;
        media.pref = pref;
        media.extra = BTreeMap::new();
        media
    }
}

/// Parse a vCard 4.0 `IMPP` line into a JSContact [`OnlineService`] entry
/// (RFC 9553 §2.3.2; RFC 9555 §2.3.20, §2.3.24, §2.7.2).
///
/// Preserves `SERVICE-TYPE` (or Apple `X-SERVICE-TYPE`), `USERNAME`,
/// `TYPE` contexts, numeric `PREF`, and unknown or action/query URIs.
/// Bare handles on EDS-slotted schemes without `USERNAME` continue to store
/// `user` without `uri` so Evolution round-trips stay minimal.
fn read_impp(entry: &VCardEntry, group_labels: &BTreeMap<&str, String>) -> Option<OnlineService> {
    let raw_uri = entry_text(entry);
    let (scheme, rest) = raw_uri.split_once(':')?;
    if !has_uri_scheme(&raw_uri)
        || rest.is_empty()
        || raw_uri
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }

    let service_param = entry_param(entry, "SERVICE-TYPE")
        .or_else(|| entry_param(entry, "X-SERVICE-TYPE"))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let username_param = entry_param(entry, "USERNAME").filter(|value| !value.is_empty());

    let scheme_service = if scheme.eq_ignore_ascii_case("xmpp") {
        Some("Jabber")
    } else {
        SERVICE_SCHEMES
            .iter()
            .find(|(_, candidate)| candidate.eq_ignore_ascii_case(scheme))
            .map(|(service, _)| *service)
    };

    let service = service_param.or_else(|| scheme_service.map(str::to_owned));
    let (user, uri) = if let Some(username) = username_param {
        (Some(username), Some(raw_uri))
    } else if let Some(service_name) = service.as_deref()
        && service_property(service_name).is_some()
        && !keeps_uri(service_name)
        && let Some(handle) = handle_in_uri(service_name, &raw_uri)
    {
        (Some(handle.to_owned()), None)
    } else {
        (None, Some(raw_uri))
    };

    let mut contexts = read_flags(&CONTEXTS, entry);
    let mut label = None;
    if let Some(group) = entry.group.as_deref()
        && let Some(raw_label) = group_labels.get(group)
    {
        let clean = clean_apple_label(raw_label);
        match clean.to_ascii_lowercase().as_str() {
            "work" | "school" => {
                if contexts.is_none() {
                    contexts = Some(serde_json::json!({"work": true}));
                }
            }
            "home" => {
                if contexts.is_none() {
                    contexts = Some(serde_json::json!({"private": true}));
                }
            }
            "other" | "" => {}
            _ => label = Some(clean.to_owned()),
        }
    }

    let mut entry_obj = OnlineService::new();
    entry_obj.service = service;
    entry_obj.user = user;
    entry_obj.uri = uri;
    entry_obj.contexts = contexts;
    entry_obj.pref = read_pref(entry);
    entry_obj.label = label;
    Some(entry_obj)
}

/// Decode one `KEY` line into one [`CryptoKey`] entry.
///
/// Accepts inline binary certificates/keys (`ENCODING=b`/`BASE64`, vCard 4.0
/// `data:` URIs) and remote key URI references (`http`, `https`, `openpgp4fpr`,
/// `ldap`, `ldaps`). Bare non-URI text and disallowed URI schemes return `None`.
fn read_crypto_key(entry: &VCardEntry) -> Option<CryptoKey> {
    let inline_marker = entry_param(entry, X_JMAP_INLINE);
    if inline_marker
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("INVALID"))
    {
        return None;
    }
    let inline = inline_marker.is_some();

    let raw_text = entry_text(entry);
    let states_value_uri =
        entry_param(entry, "VALUE").is_some_and(|value| value.eq_ignore_ascii_case(URI_VALUE));
    let pref = read_pref(entry);

    let media_type = entry_param(entry, "MEDIATYPE")
        .map(|value| value.trim().to_owned())
        .filter(|value| value.contains('/'))
        .or_else(|| read_key_type_param(entry))
        .or_else(|| {
            entry.params.iter().find_map(|param| {
                let name = param.name.as_str();
                if name.eq_ignore_ascii_case(X509_TYPE) {
                    Some(X509_MEDIA_TYPE.to_owned())
                } else if name.eq_ignore_ascii_case(PGP_TYPE) {
                    Some(PGP_MEDIA_TYPE.to_owned())
                } else {
                    None
                }
            })
        })
        .or_else(|| entry_binary_content_type(entry).map(str::to_owned));

    if inline {
        let bytes = inline_bytes(entry, raw_text);
        if bytes.is_empty() {
            return None;
        }
        let uri = format!(
            "{DATA_SCHEME}{}{BASE64_MARKER},{}",
            media_type.as_deref().unwrap_or_default(),
            BASE64.encode(&bytes)
        );
        return Some(crypto_key_entry(uri, media_type, pref));
    }

    if strip_prefix_ci(&raw_text, DATA_SCHEME).is_some() {
        let parsed = data_uri(&raw_text)?;
        if !parsed.base64 {
            return None;
        }
        let bytes = decoded(parsed.payload)?;
        if bytes.is_empty() {
            return None;
        }
        let media_type = media_type.or_else(|| {
            parsed
                .media_type
                .map(str::trim)
                .filter(|mt| !mt.is_empty())
                .map(str::to_owned)
        });
        let uri = format!(
            "{DATA_SCHEME}{}{BASE64_MARKER},{}",
            media_type.as_deref().unwrap_or_default(),
            BASE64.encode(&bytes)
        );
        return Some(crypto_key_entry(uri, media_type, pref));
    }

    if states_remote_crypto_key_uri(&raw_text) {
        return Some(crypto_key_entry(raw_text, media_type, pref));
    }

    if !states_value_uri && let Some(bytes) = entry_binary(entry) {
        if bytes.is_empty() {
            return None;
        }
        let uri = format!(
            "{DATA_SCHEME}{}{BASE64_MARKER},{}",
            media_type.as_deref().unwrap_or_default(),
            BASE64.encode(bytes)
        );
        return Some(crypto_key_entry(uri, media_type, pref));
    }

    None
}

/// Extract a media type from `TYPE` parameter tokens on `KEY`.
///
/// Scans all `TYPE` parameters and comma-separated tokens so `TYPE=WORK,X509`
/// and `TYPE=WORK;TYPE=PGP` both resolve their key type.
fn read_key_type_param(entry: &VCardEntry) -> Option<String> {
    for param in &entry.params {
        if !param.name.as_str().eq_ignore_ascii_case("TYPE") {
            continue;
        }
        let text = param_text(&param.value);
        for token in text.trim_matches('"').split(',') {
            let token = token.trim().trim_matches('"');
            if token.is_empty()
                || token.eq_ignore_ascii_case(UNKNOWN_TYPE)
                || matches!(
                    token.to_ascii_uppercase().as_str(),
                    "WORK" | "HOME" | "PREF" | "OTHER"
                )
            {
                continue;
            }
            if token.eq_ignore_ascii_case(X509_TYPE) {
                return Some(X509_MEDIA_TYPE.to_owned());
            }
            if token.eq_ignore_ascii_case(PGP_TYPE) {
                return Some(PGP_MEDIA_TYPE.to_owned());
            }
            if token.contains('/') {
                return Some(token.to_owned());
            }
        }
    }
    None
}

fn crypto_key_entry(uri: String, media_type: Option<String>, pref: Option<u32>) -> CryptoKey {
    let mut key = CryptoKey::default();
    key.uri = uri;
    key.media_type = media_type;
    key.pref = pref;
    key
}

/// The title a `TITLE` or `ROLE` line states, or `None` when empty.
///
/// Omit the default kind so reading back an untyped source card stays
/// patch-free.
fn read_title(entry: &VCardEntry) -> Option<Title> {
    let name = entry_text(entry);
    if name.is_empty() {
        return None;
    }
    let kind = TITLE_KINDS
        .iter()
        .find(|(_, mapped)| mapped.eq_ignore_ascii_case(entry.name.as_str()))
        .map(|(kind, _)| *kind)
        .filter(|kind| *kind != DEFAULT_TITLE_KIND);
    let mut title = Title::default();
    title.name = name;
    title.kind = kind.map(str::to_owned);
    title.extra = BTreeMap::new();
    Some(title)
}

/// The anniversary a calendar-property line states, or `None` when no valid
/// full or partial date parses.
///
/// Kind follows the line name directly: `BDAY` means `birth`, `ANNIVERSARY`
/// and `X-EVOLUTION-ANNIVERSARY` mean `wedding`, and `DEATHDATE` means `death`.
fn read_anniversary(entry: &VCardEntry) -> Option<Anniversary> {
    let kind = if entry.name.as_str().eq_ignore_ascii_case("BDAY") {
        "birth"
    } else if entry.name.as_str().eq_ignore_ascii_case("ANNIVERSARY")
        || entry
            .name
            .as_str()
            .eq_ignore_ascii_case(X_EVOLUTION_ANNIVERSARY)
    {
        "wedding"
    } else if entry.name.as_str().eq_ignore_ascii_case("DEATHDATE") {
        "death"
    } else {
        return None;
    };
    let mut v = Anniversary::default();
    v.kind = kind.to_owned();
    v.date = Some(read_entry_partial_date(entry)?.json());
    Some(v)
}

/// The seven `ADR` fields for an address, or `None` when no mapped component
/// has text.
///
/// Keep empty fields. Field position carries meaning.
fn address_fields(address: &Address) -> Option<Vec<String>> {
    let components = address.components.as_ref()?;
    let mut fields = vec![String::new(); ADDRESS_COMPONENTS.len()];
    let mut any = false;
    for component in components {
        let Some(index) = address_field(&component.kind) else {
            continue;
        };
        if component.value.is_empty() {
            continue;
        }
        // Components that share a field are joined with spaces in source order.
        if !fields[index].is_empty() {
            fields[index].push(' ');
        }
        fields[index].push_str(&component.value);
        any = true;
    }
    any.then_some(fields)
}

/// Components from an edited `ADR` line, restoring split source parts when a
/// shared field still equals its original joined text.
///
/// Keep one component for shared fields on round trip.
/// Split boundaries are ambiguous.
/// `restore_shared_fields` repairs unchanged joined text.
pub fn restore_address_components(
    current: &[AddressComponent],
    edited: &[AddressComponent],
) -> Vec<AddressComponent> {
    restore_shared_fields(
        current,
        edited,
        ADDRESS_COMPONENTS.map(|(_, index)| index),
        |component| address_field(&component.kind),
        |component| component.value.as_str(),
    )
}

/// Restores split `N` components when an edited field still equals the
/// server-joined value.
///
/// RFC 9553 §2.2.1 allows repeated `given` parts to share one `N` slot.
pub fn restore_name_components(
    current: &[NameComponent],
    edited: &[NameComponent],
) -> Vec<NameComponent> {
    restore_shared_fields(
        current,
        edited,
        NAME_COMPONENTS.map(|(_, index)| index),
        |component| name_field(&component.kind),
        |component| component.value.as_str(),
    )
}

/// Restores split components when an edited shared field still equals the
/// original joined text.
///
/// Shared fields round-trip as one component. Unchanged joined text is
/// re-split; edited text stays merged.
fn restore_shared_fields<T: Clone>(
    current: &[T],
    edited: &[T],
    fields: impl IntoIterator<Item = usize>,
    field: impl Fn(&T) -> Option<usize>,
    value: impl Fn(&T) -> &str,
) -> Vec<T> {
    let mut restored = edited.to_vec();
    for index in fields {
        let parts: Vec<&T> = current
            .iter()
            .filter(|part| field(part) == Some(index) && !value(part).is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        let joined = parts
            .iter()
            .map(|part| value(part))
            .collect::<Vec<_>>()
            .join(" ");
        let mut stated = restored
            .iter()
            .enumerate()
            .filter(|(_, part)| field(part) == Some(index));
        let at = match (stated.next(), stated.next()) {
            (Some((at, part)), None) if value(part) == joined => at,
            _ => continue,
        };
        restored.splice(at..=at, parts.into_iter().cloned());
    }
    restored
}

/// The preference rank from `Address.pref` or `extra["pref"]`.
fn address_pref(address: &Address) -> Option<u32> {
    address.pref.or_else(|| {
        address
            .extra
            .get("pref")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
    })
}

/// Parse an RFC 8605 §3.1 / RFC 9553 §2.5.1 two-letter ISO 3166-1 alpha-2
/// country code from an `ADR` `CC` parameter, normalized to uppercase.
fn read_country_code(entry: &VCardEntry) -> Option<String> {
    let raw = entry_param(entry, "CC")?;
    let trimmed = raw.trim();
    if trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(trimmed.to_ascii_uppercase())
    } else {
        None
    }
}

/// Whether `text` matches an RFC 5870 §3.3 decimal number (`[ "-" ] 1*DIGIT [ "." 1*DIGIT ]`).
fn is_geo_number(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() {
        return false;
    }
    let mut parts = digits.split('.');
    let integer = parts.next().unwrap_or("");
    let fraction = parts.next();
    if parts.next().is_some() || integer.is_empty() || !integer.bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// Parse an RFC 6350 §5.10 / RFC 5870 `geo:` URI from an `ADR` `GEO`
/// parameter into `Address.coordinates`, normalizing the scheme to `geo:`.
fn read_coordinates(entry: &VCardEntry) -> Option<String> {
    let raw = entry_param(entry, "GEO")?;
    let trimmed = raw.trim();
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    if !trimmed.get(..4)?.eq_ignore_ascii_case("geo:") {
        return None;
    }
    let body = &trimmed[4..];
    let mut segments = body.split(';');
    let position = segments.next()?;
    let mut coords = position.split(',');
    let (lat_str, lon_str) = (coords.next()?, coords.next()?);
    let alt_str = coords.next();
    if coords.next().is_some() || !is_geo_number(lat_str) || !is_geo_number(lon_str) {
        return None;
    }
    let lat: f64 = lat_str.parse().ok()?;
    let lon: f64 = lon_str.parse().ok()?;
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    if let Some(alt_str) = alt_str
        && (!is_geo_number(alt_str) || !alt_str.parse::<f64>().is_ok_and(f64::is_finite))
    {
        return None;
    }
    for param in segments {
        if param.is_empty() {
            return None;
        }
        let (name, value) = match param.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (param, None),
        };
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || value.is_some_and(str::is_empty)
        {
            return None;
        }
    }
    Some(format!("geo:{body}"))
}

/// Parse an RFC 6350 §5.11 / RFC 9553 §2.5.1 IANA Time Zone Database name
/// from an `ADR` `TZ` parameter into `Address.time_zone`.
///
/// Rejects UTC offsets, URIs, and display names that are not IANA zone names.
fn read_time_zone(entry: &VCardEntry) -> Option<String> {
    let raw = entry_param(entry, "TZ")?;
    let trimmed = raw.trim();
    if trimmed.len() < 2 {
        return None;
    }
    let valid = trimmed.split('/').all(|segment| {
        let mut bytes = segment.bytes();
        bytes
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
    });
    valid.then(|| trimmed.to_owned())
}

/// The address an `ADR` line states, or `None` when every field and parameter is empty.
fn read_address(entry: &VCardEntry, group_label: Option<&str>) -> Option<Address> {
    let fields = entry_components(entry);
    let mut components = Vec::new();
    for (kind, index) in ADDRESS_COMPONENTS {
        let Some(value) = fields.get(index).filter(|value| !value.is_empty()) else {
            continue;
        };
        components.push(AddressComponent::new(kind, value));
    }
    let full = entry_param(entry, "LABEL").filter(|label| !label.is_empty());
    let country_code = read_country_code(entry);
    let coordinates = read_coordinates(entry);
    let time_zone = read_time_zone(entry);
    if components.is_empty()
        && full.is_none()
        && country_code.is_none()
        && coordinates.is_none()
        && time_zone.is_none()
    {
        return None;
    }
    let mut extra = BTreeMap::new();
    if let Some(pref) = read_pref(entry) {
        extra.insert("pref".to_owned(), serde_json::Value::from(pref));
    }
    let mut contexts = read_flags(&CONTEXTS, entry);
    if let Some(raw_label) = group_label {
        let clean = clean_apple_label(raw_label);
        match clean.to_ascii_lowercase().as_str() {
            "work" | "school" => {
                if contexts.is_none() {
                    contexts = Some(serde_json::json!({"work": true}));
                }
            }
            "home" => {
                if contexts.is_none() {
                    contexts = Some(serde_json::json!({"private": true}));
                }
            }
            "other" => {}
            _ => {
                extra.insert("label".to_owned(), Value::String(clean.to_owned()));
            }
        }
    }
    let mut address = Address::default();
    address.components = (!components.is_empty()).then_some(components);
    address.contexts = contexts;
    address.full = full;
    address.country_code = country_code;
    address.coordinates = coordinates;
    address.time_zone = time_zone;
    address.extra = extra;
    Some(address)
}

/// The `ORG` components for an organisation, name first then units, or `None`
/// when both are empty.
///
/// Units without a name keep an empty first component so slot 0 remains the
/// organisation-name field.
fn organization_components(organization: &Organization) -> Option<Vec<String>> {
    let name = organization.name.clone().unwrap_or_default();
    let units: Vec<String> = organization
        .units
        .iter()
        .flatten()
        .filter(|unit| !unit.name.is_empty())
        .map(|unit| unit.name.clone())
        .collect();
    if name.is_empty() && units.is_empty() {
        return None;
    }
    let mut components = vec![name];
    components.extend(units);
    Some(components)
}

/// The organisation an `ORG` line states, or `None` when all components are
/// empty.
fn read_organization(entry: &VCardEntry) -> Option<Organization> {
    let components = entry_components(entry);
    let name = components.first().filter(|name| !name.is_empty()).cloned();
    let units: Vec<OrgUnit> = components
        .iter()
        .skip(1)
        .filter(|unit| !unit.is_empty())
        .map(|unit| OrgUnit::new(unit))
        .collect();
    if name.is_none() && units.is_empty() {
        return None;
    }
    Some({
        let mut v = Organization::default();
        v.name = name;
        v.units = (!units.is_empty()).then_some(units);
        v
    })
}

/// Picks the `addresses` key for a `LABEL` line.
///
/// Prefer explicit `X-JMAP-KEY` when it does not conflict. Otherwise match by
/// context and label text, then allocate a new key.
/// EDS can synthesize `LABEL` lines without preserving `X-JMAP-KEY`.
fn label_entry(
    entry: &VCardEntry,
    contexts: Option<&Value>,
    addresses: &BTreeMap<String, Address>,
    full: &str,
) -> String {
    let unlabelled_or_matching =
        |address: &Address| address.full.is_none() || address.full.as_deref() == Some(full);
    if let Some(key) = entry_param(entry, X_JMAP_KEY).filter(|key| !key.is_empty())
        && addresses.get(&key).is_none_or(unlabelled_or_matching)
    {
        return key;
    }
    if let Some((key, _)) = addresses.iter().find(|(_, address)| {
        unlabelled_or_matching(address) && address.contexts.as_ref() == contexts
    }) {
        return key.clone();
    }
    entry_key(entry, "a", addresses)
}

/// The JSContact map key for an entry: use the round-tripped key first.
/// If it is absent, use the first free `e1`, `e2`, … for a vCard without one.
fn entry_key<T>(entry: &VCardEntry, prefix: &str, taken: &BTreeMap<String, T>) -> String {
    if let Some(key) = entry_param(entry, X_JMAP_KEY).filter(|key| !key.is_empty())
        && !taken.contains_key(&key)
    {
        return key;
    }
    (1..)
        .map(|index| format!("{prefix}{index}"))
        .find(|candidate| !taken.contains_key(candidate))
        .expect("an unbounded sequence has a free element")
}

/// The five vCard `N` fields, or `None` if the card names no components.
fn name_fields(name: &Name) -> Option<Vec<String>> {
    let components = name.components.as_ref()?;
    let mut fields = vec![String::new(); 5];
    let mut any = false;
    for component in components {
        let Some(index) = name_field(&component.kind) else {
            continue;
        };
        if component.value.is_empty() {
            continue;
        }
        // Same-kind components share one vCard field and are split again by
        // `restore_name_components` on readback.
        if !fields[index].is_empty() {
            fields[index].push(' ');
        }
        fields[index].push_str(&component.value);
        any = true;
    }
    any.then_some(fields)
}

/// A display name assembled from the components, for a card that has none.
fn derive_full(name: &Name) -> Option<String> {
    let components = name.components.as_ref()?;
    let mut parts = Vec::new();
    for (kind, _) in NAME_COMPONENTS {
        for component in components {
            if component.kind == kind && !component.value.is_empty() {
                parts.push(component.value.as_str());
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn read_name(entries: &[VCardEntry]) -> Option<Name> {
    let find = |name: &str| {
        entries
            .iter()
            .find(|entry| entry.name.as_str().eq_ignore_ascii_case(name))
    };

    let full = find("FN").map(entry_text).filter(|f| !f.is_empty());
    let fields = find("N").map(entry_components).unwrap_or_default();

    // Read only the kind and value that each `N` field states.
    // RFC 9553 §2.2.1 `phonetic` data has no vCard 3.0 slot here.
    // The save path restores it on the matching component.
    // RFC 9555 §2.5.5: the components follow the `N` fields from left to right.
    let mut components = Vec::new();
    for (index, value) in fields.iter().enumerate() {
        let Some((kind, _)) = NAME_COMPONENTS.iter().find(|(_, at)| *at == index) else {
            continue;
        };
        if !value.is_empty() {
            components.push(NameComponent::new(*kind, value.as_str()));
        }
    }

    let mut extra = BTreeMap::new();
    if let Some(file_as) = find("X-EVOLUTION-FILE-AS")
        .or_else(|| find("FILE-AS"))
        .or_else(|| find("X-FILE-AS"))
        .map(entry_text)
        .filter(|f| !f.is_empty())
    {
        extra.insert("fileAs".to_string(), Value::String(file_as));
    }

    // No FN, no usable N, and no fileAs means the card names nobody.
    // Do not split FN to guess `N` fields.
    // A wrong guess could be saved on the next write.
    if full.is_none() && components.is_empty() && extra.is_empty() {
        return None;
    }
    let mut name = Name::default();
    name.components = (!components.is_empty()).then_some(components);
    name.full = full;
    name.extra = extra;
    Some(name)
}

/// vCard `TYPE` values for the JSContact boolean map `value`.
fn type_names(table: &[(&str, &'static str)], value: Option<&Value>) -> Vec<&'static str> {
    let Some(Value::Object(flags)) = value else {
        return Vec::new();
    };
    table
        .iter()
        .filter(|(key, _)| flags.get(*key) == Some(&Value::Bool(true)))
        .map(|(_, type_name)| *type_name)
        .collect()
}

/// The JSContact boolean map for the `TYPE` values present on `entry`.
fn read_flags(table: &[(&str, &str)], entry: &VCardEntry) -> Option<Value> {
    let flags: Map<String, Value> = table
        .iter()
        .filter(|(_, type_name)| entry_has_type(entry, type_name))
        .map(|(key, _)| ((*key).to_owned(), Value::Bool(true)))
        .collect();
    (!flags.is_empty()).then_some(Value::Object(flags))
}

/// The JSContact phone `features` boolean map for the `TYPE` values present on a `TEL` entry.
fn read_phone_flags(entry: &VCardEntry) -> Option<Value> {
    let flags: Map<String, Value> = PHONE_FEATURE_TYPES
        .iter()
        .filter(|(_, types)| {
            types
                .iter()
                .any(|type_name| entry_has_type(entry, type_name))
        })
        .map(|(key, _)| ((*key).to_owned(), Value::Bool(true)))
        .collect();
    (!flags.is_empty()).then_some(Value::Object(flags))
}

/// A vCard parameter value with RFC 6868 caret escapes applied.
fn param_value_text(value: impl AsRef<str>) -> VCardParameterValue {
    VCardParameterValue::Text(caret_encoded(value.as_ref()))
}

fn param_text(value: &VCardParameterValue) -> String {
    match value {
        VCardParameterValue::Text(text) => caret_decoded(text),
        VCardParameterValue::Integer(number) => number.to_string(),
        VCardParameterValue::Timestamp(stamp) => stamp.to_string(),
        VCardParameterValue::Bool(true) => "TRUE".to_owned(),
        VCardParameterValue::Bool(false) => "FALSE".to_owned(),
        VCardParameterValue::ValueType(kind) => kind.as_str().to_owned(),
        VCardParameterValue::Type(kind) => kind.as_str().to_owned(),
        VCardParameterValue::Calscale(scale) => scale.as_str().to_owned(),
        VCardParameterValue::Level(level) => level.as_str().to_owned(),
        VCardParameterValue::Phonetic(system) => system.as_str().to_owned(),
        _ => String::new(),
    }
}

fn value_text(value: &VCardValue) -> Option<String> {
    match value {
        VCardValue::Text(text) => Some(text.clone()),
        VCardValue::Component(items) => Some(items.join(",")),
        VCardValue::PartialDateTime(date) => {
            let day = date.day.or_else(|| {
                // calcard can parse the second `-` into `tz_hour` on date-only values.
                // Use it as fallback day only when no time component is present.
                (date.hour.is_none() && date.minute.is_none() && date.second.is_none())
                    .then_some(date.tz_hour)
                    .flatten()
                    .filter(|d| (1..=31).contains(d))
            });
            if let (Some(y), Some(m), Some(d)) = (date.year, date.month, day) {
                Some(format!("{y:04}-{m:02}-{d:02}"))
            } else {
                let mut text = String::new();
                date.format_as_vcard(&mut text, &VCardValueType::DateAndOrTime)
                    .ok()?;
                Some(text)
            }
        }
        VCardValue::Integer(number) => Some(number.to_string()),
        VCardValue::Float(number) => Some(number.to_string()),
        VCardValue::Boolean(true) => Some("TRUE".to_owned()),
        VCardValue::Boolean(false) => Some("FALSE".to_owned()),
        VCardValue::Kind(kind) => Some(kind.as_str().to_owned()),
        VCardValue::Sex(sex) => Some(sex.as_str().to_owned()),
        _ => None,
    }
}

fn entry_text(entry: &VCardEntry) -> String {
    entry_components(entry).join(";")
}

fn entry_text_list(entry: &VCardEntry) -> String {
    entry_components(entry).join(",")
}

fn entry_components(entry: &VCardEntry) -> Vec<String> {
    entry.values.iter().filter_map(value_text).collect()
}

fn entry_binary(entry: &VCardEntry) -> Option<&[u8]> {
    entry.values.iter().find_map(|value| match value {
        VCardValue::Binary(data) => Some(data.data.as_slice()),
        _ => None,
    })
}

fn entry_binary_content_type(entry: &VCardEntry) -> Option<&str> {
    entry.values.iter().find_map(|value| match value {
        VCardValue::Binary(data) => data.content_type.as_deref(),
        _ => None,
    })
}

fn entry_param(entry: &VCardEntry, name: &str) -> Option<String> {
    entry
        .params
        .iter()
        .find(|param| param.name.as_str().eq_ignore_ascii_case(name))
        .map(|param| param_text(&param.value))
}

fn entry_last_param(entry: &VCardEntry, name: &str) -> Option<String> {
    entry
        .params
        .iter()
        .rfind(|param| param.name.as_str().eq_ignore_ascii_case(name))
        .map(|param| param_text(&param.value))
}

/// Parse an RFC 6350 §5.3 / RFC 9553 §1.5.3 preference rank (`1..=100`).
///
/// Prefers an explicit numeric `PREF=<1..=100>` parameter over boolean vCard
/// 2.1/3.0 forms (bare `PREF` or `TYPE=PREF`), which map to rank `1`.
/// Out-of-range or non-numeric `PREF` values are ignored.
fn read_pref(entry: &VCardEntry) -> Option<u32> {
    let mut bare_pref = false;
    for param in &entry.params {
        if !param.name.as_str().eq_ignore_ascii_case("PREF") {
            continue;
        }
        match &param.value {
            VCardParameterValue::Integer(rank) => {
                if (1..=100).contains(rank) {
                    return Some(*rank);
                }
            }
            VCardParameterValue::Text(text) => {
                let decoded = caret_decoded(text);
                let trimmed = decoded.trim().trim_matches('"').trim();
                if trimmed.is_empty() {
                    bare_pref = true;
                } else if let Ok(rank) = trimmed.parse::<u32>()
                    && (1..=100).contains(&rank)
                {
                    return Some(rank);
                }
            }
            VCardParameterValue::Null => {
                bare_pref = true;
            }
            _ => {}
        }
    }
    (bare_pref || entry_has_type_token(entry, "PREF")).then_some(1)
}

fn entry_has_type_token(entry: &VCardEntry, value: &str) -> bool {
    entry.params.iter().any(|param| {
        param.name.as_str().eq_ignore_ascii_case("TYPE")
            && param_text(&param.value)
                .trim_matches('"')
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(value))
    })
}

fn entry_has_type(entry: &VCardEntry, value: &str) -> bool {
    entry.params.iter().any(|param| {
        if param.name.as_str().eq_ignore_ascii_case("TYPE") {
            let text = param_text(&param.value);
            text.trim_matches('"')
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(value))
        } else {
            param.name.as_str().eq_ignore_ascii_case(value)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        VCardEntry, VCardProperty, data_uri, entry_key, entry_text, entry_text_list,
        fold_overlong_lines, normalize_vcard_dates, service_of, split_vcard_property_line,
        states_unsupported_photo_uri,
    };
    use calcard::common::CalendarScale;
    use calcard::vcard::{
        VCardKind, VCardLevel, VCardParameterValue, VCardPhonetic, VCardSex, VCardValue,
    };
    use jmap_proto::text::MAX_LINE_OCTETS;
    use std::collections::BTreeMap;

    fn unfold_lines(vcard: &str) -> String {
        let mut unfolded = String::with_capacity(vcard.len());
        for line in vcard.split("\r\n") {
            if let Some(continued) = line.strip_prefix(' ') {
                unfolded.push_str(continued);
            } else {
                if !unfolded.is_empty() {
                    unfolded.push_str("\r\n");
                }
                unfolded.push_str(line);
            }
        }
        unfolded
    }

    #[test]
    fn service_of_returns_the_mapped_service_name() {
        assert_eq!(service_of("X-SKYPE"), Some("Skype"));
        assert_eq!(service_of("X-MATRIX"), Some("Matrix"));
    }

    #[test]
    fn service_of_rejects_unknown_properties() {
        assert_eq!(service_of("X-UNKNOWN-SERVICE"), None);
        assert_eq!(service_of("FN"), None);
    }

    #[test]
    fn states_unsupported_photo_uri_keeps_data_scheme() {
        assert!(!states_unsupported_photo_uri(
            "data:image/png;base64,QUJDRA=="
        ));
        assert!(!states_unsupported_photo_uri(
            "DATA:image/png;base64,QUJDRA=="
        ));
        assert!(states_unsupported_photo_uri("file:///home/user/photo.png"));
        assert!(states_unsupported_photo_uri("ftp://example.test/photo.png"));
    }

    #[test]
    fn data_uri_parses_case_insensitive_data_and_base64_markers() {
        let parsed = data_uri("DATA:image/png;BASE64,QUJDRA==").expect("parse data URI");

        assert_eq!(parsed.media_type, Some("image/png"));
        assert!(parsed.base64);
        assert_eq!(parsed.payload, "QUJDRA==");
    }

    #[test]
    fn data_uri_parses_media_type_free_base64_payloads() {
        let parsed = data_uri("data:;base64,QUJDRA==").expect("parse data URI");

        assert_eq!(parsed.media_type, None);
        assert!(parsed.base64);
        assert_eq!(parsed.payload, "QUJDRA==");
    }

    #[test]
    fn data_uri_marks_non_base64_payloads() {
        let parsed = data_uri("data:text/plain,Hello%20World").expect("parse data URI");

        assert_eq!(parsed.media_type, Some("text/plain"));
        assert!(!parsed.base64);
        assert_eq!(parsed.payload, "Hello%20World");
    }

    #[test]
    fn data_uri_rejects_non_data_uris_and_missing_payload_separator() {
        assert!(data_uri("https://example.test/photo.png").is_none());
        assert!(data_uri("data:image/png;base64QUJDRA==").is_none());
    }

    #[test]
    fn param_value_text_encodes_line_feed_with_rfc6868_escape() {
        assert_eq!(
            super::param_value_text("one\ntwo"),
            VCardParameterValue::Text("one^ntwo".to_owned())
        );
    }

    #[test]
    fn param_value_text_encodes_carriage_return_sequences_as_line_feed() {
        assert_eq!(
            super::param_value_text("one\r\ntwo"),
            VCardParameterValue::Text("one^ntwo".to_owned())
        );
        assert_eq!(
            super::param_value_text("one\rtwo"),
            VCardParameterValue::Text("one^ntwo".to_owned())
        );
    }

    #[test]
    fn param_text_decodes_rfc6868_line_feed_escape_sequences() {
        assert_eq!(
            super::param_text(&VCardParameterValue::Text("one^ntwo".to_owned())),
            "one\ntwo".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Text("one^Ntwo".to_owned())),
            "one\ntwo".to_owned()
        );
    }

    #[test]
    fn fold_overlong_lines_wraps_when_all_logical_lines_are_overlong() {
        let first = "A".repeat(MAX_LINE_OCTETS + 1);
        let second = "B".repeat(MAX_LINE_OCTETS + 5);
        let input = format!("{first}\r\n{second}");

        let folded = fold_overlong_lines(input.clone());

        assert_ne!(folded, input);
        assert_eq!(unfold_lines(&folded), input);
        assert!(
            folded
                .split("\r\n")
                .filter(|line| !line.is_empty())
                .all(|line| line.len() <= MAX_LINE_OCTETS)
        );
    }

    #[test]
    fn fold_overlong_lines_keeps_existing_line_boundaries() {
        let short = "SHORT";
        let long = "C".repeat(MAX_LINE_OCTETS + 6);
        let input = format!("{short}\r\n{long}\r\n");

        let folded = fold_overlong_lines(input.clone());

        assert!(!folded.starts_with("\r\n"));
        assert_eq!(unfold_lines(&folded), input);
    }

    #[test]
    fn fold_overlong_lines_does_not_emit_trailing_continuation_marker() {
        let input = format!("{}\r\n", "D".repeat((MAX_LINE_OCTETS * 2) - 1));

        let folded = fold_overlong_lines(input.clone());

        assert_eq!(folded.matches("\r\n ").count(), 1);
        assert!(!folded.ends_with("\r\n "));
        assert_eq!(unfold_lines(&folded), input);
    }

    #[test]
    fn fold_overlong_lines_splits_utf8_only_at_character_boundaries() {
        let input = format!("{}éXYZ\r\n", "E".repeat(MAX_LINE_OCTETS - 1));

        let folded = fold_overlong_lines(input.clone());
        let mut segments = folded.split("\r\n ");
        let first = segments.next().expect("folded output has first segment");

        assert_eq!(first.len(), MAX_LINE_OCTETS - 1);
        assert_eq!(unfold_lines(&folded), input);
    }

    #[test]
    fn fold_overlong_lines_keeps_escape_pairs_on_the_same_physical_line() {
        let input = format!(
            "{}\\;{}\r\n",
            "F".repeat(MAX_LINE_OCTETS - 1),
            "G".repeat(12)
        );

        let folded = fold_overlong_lines(input.clone());
        let mut lines = folded.split("\r\n ");
        let first = lines.next().expect("folded output has first line");
        let continued = lines.next().expect("folded output has continuation line");

        assert_eq!(first.len(), MAX_LINE_OCTETS - 1);
        assert!(!first.ends_with('\\'));
        assert!(continued.starts_with("\\;"));
        assert_eq!(unfold_lines(&folded), input);
    }

    #[test]
    fn fold_overlong_lines_limits_continuation_payload_width() {
        let input = format!("{}\r\n", "H".repeat((MAX_LINE_OCTETS * 3) + 10));

        let folded = fold_overlong_lines(input.clone());
        let lines = folded.split("\r\n").filter(|line| !line.is_empty());
        let continuation_count = lines.clone().filter(|line| line.starts_with(' ')).count();

        assert!(continuation_count >= 2);
        assert!(lines.clone().all(|line| line.len() <= MAX_LINE_OCTETS));
        assert!(
            lines
                .filter(|line| line.starts_with(' '))
                .all(|line| line[1..].len() < MAX_LINE_OCTETS)
        );
        assert_eq!(unfold_lines(&folded), input);
    }

    #[test]
    fn normalize_vcard_dates_only_touches_date_properties() {
        // RFC 6350 section 6.6.2 defines NOTE as free text, not date data.
        // RFC 6350 section 6.2.5 defines BDAY as date-and-or-time data.
        let input = "NOTE:2026-04-12\r\nBDAY:2026-04-12\r\n";

        let normalized = normalize_vcard_dates(input);

        assert_eq!(normalized, "NOTE:2026-04-12\r\nBDAY:20260412\r\n");
    }

    #[test]
    fn normalize_vcard_dates_unfolds_without_rewriting_continuation_lines() {
        let input = "UID:long\r\n BDAY:not-a-date\r\n\tBDAY:2026-04-12\r\n PHOTO;ENCODING=b:AAAA\r\n KEY;ENCODING=b:AAAA\r\n";

        let normalized = normalize_vcard_dates(input);

        assert_eq!(
            normalized,
            "UID:longBDAY:not-a-dateBDAY:2026-04-12PHOTO;ENCODING=b:AAAAKEY;ENCODING=b:AAAA\r\n"
        );
    }

    #[test]
    fn normalize_vcard_dates_normalizes_x_abdate_extension_values() {
        // RFC 6350 section 3.8 allows X- extension properties in vCards.
        // RFC 6350 section 4.3 uses the basic date format when separators are removed.
        let input = "X-ABDATE:2026-04-12\r\n";

        let normalized = normalize_vcard_dates(input);

        assert_eq!(normalized, "X-ABDATE:20260412\r\n");
    }

    #[test]
    fn normalize_vcard_dates_normalizes_anniversary_timestamps() {
        // RFC 6350 section 6.2.6 defines ANNIVERSARY as date-and-or-time data.
        // RFC 6350 section 4.3 uses the basic time format without separators.
        let input = "ANNIVERSARY:2026-04-12T01:02:03Z\r\n";

        let normalized = normalize_vcard_dates(input);

        assert_eq!(normalized, "ANNIVERSARY:20260412T010203Z\r\n");
    }

    #[test]
    fn split_vcard_property_line_ignores_colons_inside_quoted_parameters() {
        // RFC 6350 section 3.3 requires quoted parameter text to be parsed as one value.
        let line = "ITEM1.ANNIVERSARY;LABEL=\"one:two\":2026-04-12";

        let split = split_vcard_property_line(line);

        assert_eq!(
            split,
            Some(("ITEM1.ANNIVERSARY;LABEL=\"one:two\"", "2026-04-12"))
        );
    }

    #[test]
    fn split_vcard_property_line_splits_simple_property_lines() {
        // RFC 6350 section 3.3 uses the first unquoted colon to separate value text.
        let line = "BDAY:2026-04-12";

        let split = split_vcard_property_line(line);

        assert_eq!(split, Some(("BDAY", "2026-04-12")));
    }

    #[test]
    fn entry_key_skips_taken_generated_keys() {
        let entry = VCardEntry::new(VCardProperty::Email).with_value("one@example.com".to_owned());
        let taken = BTreeMap::from([("e1".to_owned(), ())]);

        assert_eq!(entry_key(&entry, "e", &taken), "e2");
    }

    #[test]
    fn entry_text_join_modes_keep_item_order() {
        let entry = VCardEntry::new(VCardProperty::N).with_values(vec![
            VCardValue::Text("Doe".to_owned()),
            VCardValue::Text("Jane".to_owned()),
        ]);

        assert_eq!(entry_text(&entry), "Doe;Jane");
        assert_eq!(entry_text_list(&entry), "Doe,Jane");
    }

    #[test]
    fn param_text_keeps_typed_parameter_text_for_round_trip_checks() {
        // RFC 6350 section 3.3 carries parameters as text in content lines.
        // RFC 6350 sections 4.3.5 and 4.5 define TIMESTAMP and INTEGER text forms.
        // RFC 6350 section 5.8 defines CALSCALE as an IANA token parameter.
        assert_eq!(
            super::param_text(&VCardParameterValue::Integer(42)),
            "42".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Timestamp(1_725_210_000)),
            "1725210000".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Bool(true)),
            "TRUE".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Bool(false)),
            "FALSE".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::ValueType(super::VCardValueType::Uri)),
            "URI".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Calscale(CalendarScale::Gregorian)),
            "GREGORIAN".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Level(VCardLevel::Expert)),
            "EXPERT".to_owned()
        );
        assert_eq!(
            super::param_text(&VCardParameterValue::Phonetic(VCardPhonetic::Script)),
            "SCRIPT".to_owned()
        );
    }

    #[test]
    fn value_text_keeps_typed_value_text_for_round_trip_checks() {
        // RFC 6350 section 3.3 carries property values as text in content lines.
        // RFC 6350 sections 6.1.4 and 6.2.7 define KIND and GENDER text tokens.
        assert_eq!(
            super::value_text(&VCardValue::Integer(42)),
            Some("42".to_owned())
        );
        assert_eq!(
            super::value_text(&VCardValue::Float(3.5)),
            Some("3.5".to_owned())
        );
        assert_eq!(
            super::value_text(&VCardValue::Boolean(true)),
            Some("TRUE".to_owned())
        );
        assert_eq!(
            super::value_text(&VCardValue::Boolean(false)),
            Some("FALSE".to_owned())
        );
        assert_eq!(
            super::value_text(&VCardValue::Kind(VCardKind::Individual)),
            Some("INDIVIDUAL".to_owned())
        );
        assert_eq!(
            super::value_text(&VCardValue::Sex(VCardSex::Unknown)),
            Some("U".to_owned())
        );
    }

    #[test]
    fn states_name_treats_file_as_as_a_stated_name_signal() {
        // RFC 6350 section 3.8 allows X- extension properties in vCard content.
        // `X-EVOLUTION-FILE-AS` is this mapping's file-as extension signal.
        let mut extra = BTreeMap::new();
        extra.insert(
            "fileAs".to_owned(),
            super::Value::String("Example, Alice".to_owned()),
        );

        let mut name = super::Name::default();
        name.extra = extra;

        assert!(super::states_name(&name));
    }
}
