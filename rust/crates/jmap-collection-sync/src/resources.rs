// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The address books and calendars in the accounts that the layout resolved.
//!
//! [`CollectionLayout`] tells *which account* serves contacts and calendars. It
//! does not tell how many address books and calendars the account holds. JMAP
//! keeps contact cards in `AddressBook`s and events in `Calendar`s (RFC 9610
//! §2, draft-ietf-jmap-calendars §4), with many of each in one account.
//! Evolution shows one source for each address book and each calendar. Thus
//! the fan-out is not three children: it is one child for each collection that
//! the server lists.
//!
//! ## Only what the layout resolved, and only what the user switched on
//!
//! A listing for a capability is sent only when the layout found an account
//! for it. This is not only to save a round trip: RFC 8620 §3.3 makes a server
//! answer a `using` with a capability that it does not advertise with
//! `unknownCapability`. That error fails the *whole request*, not only one
//! call, so the request returns no data.
//!
//! The user's choice is the second gate: a part that the user switched off is
//! not listed. [`Parts`] also tells what a fan-out can conclude from a listing
//! that it did not send.
//!
//! ## What is not shown, and why
//!
//! - **A collection with `isSubscribed == Some(false)`.** Both objects have
//!   this property, with the same meaning: the collection exists, and the user
//!   does not want it. A source for it puts a collection that the user removed
//!   back in the sidebar at each populate.
//! - **But a shared collection is shown, whatever `isSubscribed` says.** The
//!   calendars draft (-33 §4) makes a share start unsubscribed. Only a client of
//!   the sharee can subscribe, and Evolution has no control for it. Stalwart
//!   refuses the subscription (`forbidden`) to a sharee without write rights,
//!   which the draft allows (§4.3, "The server MAY forbid users from
//!   subscribing"). If this module used the flag, each read-only share would
//!   stay hidden.
//! - **An absent `isSubscribed` is a subscription.** The property is optional
//!   in both specifications. If absence meant "unsubscribed", the sidebar would
//!   be empty for each server that omits it.
//! - **A collection with no `id` is not shown.** A child source names its
//!   collection in `[Resource] Identity`. Without an id, there is nothing to
//!   write there, and the child would use the account's default collection.

use std::collections::BTreeMap;

use jmap_client::Client;
use jmap_proto::Id;
use jmap_proto::calendars::{Calendar, CalendarRights};
use jmap_proto::contacts::{AddressBook, AddressBookRights};

use crate::children::{ChildKind, plain};
use crate::layout::{CollectionLayout, ServiceAccount};
use crate::parts::Parts;

/// One address book or calendar, as a child source is made from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    /// The JMAP id. `[Resource] Identity` holds it (after the account id, for a
    /// shared collection), and each method call for this collection uses it.
    pub id: Id,
    /// The name to show. It is never empty: if the server gives no name, the
    /// id is used, because the user cannot tell two blank rows in the sidebar
    /// apart.
    pub name: String,
    /// Whether this is the account's default collection for its kind: the
    /// collection for a card or an event that is created without a collection.
    pub is_default: bool,
    /// `Calendar.color`, unchanged. `None` for an address book (JMAP defines no
    /// such property on `AddressBook`) and for a calendar without a color.
    pub color: Option<String>,
    /// Whether `myRights` permits writes to this collection
    /// (`AddressBookRights`/`CalendarRights::is_writable`). `None` when the
    /// server sent no `myRights`. Then [`crate::children::Child::for_resource`]
    /// uses only the account-wide `read_only`.
    pub writable: Option<bool>,
    /// `myRights.mayDelete` (`AddressBookRights`/`CalendarRights::may_delete`),
    /// unchanged. `None` when the server sent no `myRights`, or sent one without
    /// `mayDelete`. [`crate::children::Child::for_resource`] reads `None` as
    /// "deletable", which is also the EDS default for a child.
    pub deletable: Option<bool>,
    /// `myRights.mayShare`, unchanged. `None` when the server sent no
    /// `myRights`, or sent one without `mayShare`.
    pub shareable: Option<bool>,
}

/// Everything one JMAP login fans out into.
///
/// The [`CollectionLayout`] answers "which account". The vectors answer "which
/// collections are in it". Together they give all the children of a populate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fanout {
    /// The parts that the discovery used. [`Fanout::listed`] uses them, so its
    /// conclusions agree with what was asked.
    pub parts: Parts,
    pub layout: CollectionLayout,
    /// Sorted by `sortOrder`, then name, then id. The children are created in
    /// this order. Empty when the login offers no contacts, when the contacts
    /// part is off, *or* when the account holds no address book. A new account
    /// is not an error.
    pub address_books: Vec<Resource>,
    pub calendars: Vec<Resource>,
    /// The accounts shared with this login that offer contacts or calendars
    /// ([`CollectionLayout::shared_accounts`]), each with its listings. Each
    /// such account in the session is here, also if not listed. Thus a missing
    /// account means that the share is gone.
    pub shared: Vec<SharedListing>,
}

/// The collections of one shared account, as far as they were listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedListing {
    pub account: ServiceAccount,
    /// `None` when the address books were not listed: the account does not
    /// offer contacts, the user switched contacts off, or the listing failed.
    /// Only `Some` lets a populate conclude that a collection is gone.
    pub address_books: Option<Vec<Resource>>,
    /// As [`SharedListing::address_books`], for calendars.
    pub calendars: Option<Vec<Resource>>,
}

impl SharedListing {
    /// What was listed of `kind`, if it was.
    pub fn listing(&self, kind: ChildKind) -> Option<&[Resource]> {
        match kind {
            ChildKind::AddressBook => self.address_books.as_deref(),
            ChildKind::Calendar => self.calendars.as_deref(),
        }
    }
}

impl Fanout {
    /// Reads the session document, then lists the collections of the accounts
    /// that it resolved, for the parts that are switched on.
    ///
    /// A part that is off sends no request, so its vector is empty, also if
    /// the server holds collections. Use [`Fanout::listed`] to tell this from
    /// an account that holds no collection of that kind.
    ///
    /// The error is the `jmap_client` error, not a wrapper: each call that can
    /// fail here is a `jmap_client` call. The GObject layer maps that type to
    /// Evolution's error codes.
    pub fn discover(client: &Client, parts: Parts) -> Result<Self, jmap_client::Error> {
        let layout = CollectionLayout::from_session(&client.session());

        let address_books = match layout.contacts.as_ref().filter(|_| parts.contacts) {
            Some(account) => resources(client.address_books(&account.id)?, Subscription::Honoured),
            None => Vec::new(),
        };
        let calendars = match layout.calendars.as_ref().filter(|_| parts.calendars) {
            Some(account) => resources(client.calendars(&account.id)?, Subscription::Honoured),
            None => Vec::new(),
        };

        // A failed listing of a shared account does not stop the populate. The
        // owner can withdraw the grant after the session fetch. The listing
        // stays `None`, so the existing children of the share stay.
        let shared = CollectionLayout::shared_accounts(&client.session())
            .into_iter()
            .map(|service| {
                let account = service.account;
                let address_books = (service.contacts && parts.contacts)
                    .then(|| client.address_books(&account.id))
                    .and_then(|listing| shared_resources(&account, "address books", listing));
                let calendars = (service.calendars && parts.calendars)
                    .then(|| client.calendars(&account.id))
                    .and_then(|listing| shared_resources(&account, "calendars", listing));
                SharedListing {
                    account,
                    address_books,
                    calendars,
                }
            })
            .collect();

        Ok(Self {
            parts,
            layout,
            address_books,
            calendars,
            shared,
        })
    }
}

/// The name to show for a collection that the server calls `name`. It is never
/// blank (see [`Resource::name`]).
///
/// It is public because `create_resource_sync` must apply the same rule to the
/// collection that it creates. The server can change the requested name to a
/// blank name, and the sidebar must not show a row without text.
pub fn shown_name(name: &str, id: &Id) -> String {
    if name.contains(is_visible) {
        name.to_owned()
    } else {
        id.to_string()
    }
}

/// [`shown_name`] without the characters that change the order of the text
/// or start a new line. A name from the server goes through this before a label shows it.
pub fn shown_plain_name(name: &str, id: &Id) -> String {
    plain(&shown_name(name, id))
}

/// Appends its id to each name that looks the same as another name of the same kind.
///
/// `row` gives the kind, the id and the shown name of a row. `composed` gives
/// the canonical composition of a text (Unicode NFC), which `std` does not have.
/// It repeats while a longer name looks the same as a name that has no id yet.
pub fn tell_names_apart<T, K: Ord>(
    rows: &mut [T],
    composed: impl Fn(&str) -> String,
    row: impl Fn(&mut T) -> (K, &Id, &mut String),
) {
    let mut has_id = vec![false; rows.len()];
    loop {
        let mut alike: BTreeMap<(K, String), Vec<usize>> = BTreeMap::new();
        for (index, item) in rows.iter_mut().enumerate() {
            let (kind, _, name) = row(item);
            alike
                .entry((kind, composed(&look(name))))
                .or_default()
                .push(index);
        }
        let mut changed = false;
        for index in alike.into_values().filter(|same| same.len() > 1).flatten() {
            if !std::mem::replace(&mut has_id[index], true) {
                let (_, id, name) = row(&mut rows[index]);
                let id = visible_address(id.as_str()).unwrap_or_default();
                name.push_str(&format!(" ({id})"));
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

/// What a reader sees of `name`: its visible characters, with one space for each gap.
///
/// Only for a comparison. It also drops the joiners and variation selectors
/// that change the look of some scripts and emoji.
pub fn look(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| if is_blank(c) { ' ' } else { c })
        .filter(|&c| c == ' ' || is_visible(c))
        .collect();
    spaced
        .split(' ')
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// True if `c` shows as a gap: white space, a filler letter or the blank Braille pattern.
fn is_blank(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '\u{115f}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{ffa0}'
        )
}

/// `text` from another person as one line for display, or `None` if nothing in
/// it is visible.
///
/// The result has no character that changes the order of the text beside it,
/// and no wide gap that pushes that text away. The joiners stay, because emoji
/// and the Persian and Indic scripts need them.
pub fn visible_text(text: &str) -> Option<String> {
    // Tag characters spell the region of a flag emoji, for example Scotland.
    let has_flag = text.contains('\u{1f3f4}');
    let spaced: String = text
        .chars()
        .filter(|c| match c {
            '\u{ad}' | '\u{200b}' | '\u{2060}'..='\u{206f}' | '\u{feff}' => false,
            '\u{e0000}'..='\u{e007f}' => has_flag,
            _ => true,
        })
        .map(|c| if is_blank(c) { ' ' } else { c })
        .collect();
    let line = plain(&spaced)
        .split(' ')
        .filter(|word| word.contains(is_visible))
        .collect::<Vec<_>>()
        .join(" ");
    (!line.is_empty()).then_some(line)
}

/// `address` from another person for display, or `None` if nothing in it is
/// visible.
///
/// Each character stays, so two different addresses never look the same. A
/// character that a reader cannot see shows as `[U+XXXX]`, and a literal `[`
/// before `U+` shows as `[U+005B]` so literal marker text cannot match an
/// invisible character. A joiner between two visible non-ASCII characters
/// stays, because the Persian and Indic scripts need it.
pub fn visible_address(address: &str) -> Option<String> {
    let address = address.trim();
    if !address.contains(is_visible) {
        return None;
    }
    let chars: Vec<char> = address.chars().collect();
    let script_letter = |at: Option<&char>| at.is_some_and(|&c| !c.is_ascii() && is_visible(c));
    let mut shown = String::with_capacity(address.len());
    for (at, &c) in chars.iter().enumerate() {
        let joins_word = matches!(c, '\u{200c}' | '\u{200d}')
            && at > 0
            && script_letter(chars.get(at - 1))
            && script_letter(chars.get(at + 1));
        let starts_marker =
            c == '[' && chars.get(at + 1) == Some(&'U') && chars.get(at + 2) == Some(&'+');
        if !starts_marker && (c == ' ' || is_visible(c) || joins_word) {
            shown.push(c);
        } else {
            shown.push_str(&format!("[U+{:04X}]", u32::from(c)));
        }
    }
    Some(shown)
}

/// True if a reader can see `c`. The list is Unicode's
/// `Default_Ignorable_Code_Point`, which `std` does not have, and the blank
/// Braille pattern.
fn is_visible(c: char) -> bool {
    !(c.is_control()
        || c.is_whitespace()
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'..='\u{1160}'
                | '\u{17b4}'..='\u{17b5}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff0}'..='\u{fff8}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        ))
}

/// The collections of a shared account's listing that get a child, or `None`
/// with a warning when the listing failed.
///
/// `accountNotSupportedByMethod` is not a failure. A server's
/// `accountCapabilities` names what an account supports on its own, not what
/// it shares with this login: an account that shares only mail can still list
/// contacts and calendars there, and then answer this error for both. Read it
/// as the server's definite "nothing of this kind is shared", the same
/// conclusion as an empty listing.
fn shared_resources<C: Collection>(
    account: &ServiceAccount,
    what: &str,
    listing: Result<Vec<C>, jmap_client::Error>,
) -> Option<Vec<Resource>> {
    match listing {
        Ok(listing) => Some(resources(listing, Subscription::Ignored)),
        Err(jmap_client::Error::Method(error))
            if error.error_type == jmap_proto::error::method::ACCOUNT_NOT_SUPPORTED_BY_METHOD =>
        {
            Some(Vec::new())
        }
        Err(error) => {
            tracing::warn!(
                account_id = %account.id,
                %error,
                "could not list the {what} of a shared account; keeping its children"
            );
            None
        }
    }
}

/// Whether a listing removes the collections with `isSubscribed: false`: yes
/// for the user's own accounts, no for shared accounts (see the module doc).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Subscription {
    Honoured,
    Ignored,
}

/// The collections of a `/get` listing that get a child, in display order.
fn resources<C: Collection>(listing: Vec<C>, subscription: Subscription) -> Vec<Resource> {
    let mut resources: Vec<(u32, Resource)> = listing
        .into_iter()
        .filter_map(|collection| {
            if subscription == Subscription::Honoured && collection.is_subscribed() == Some(false) {
                tracing::trace!(
                    name = collection.name(),
                    "collection hidden: isSubscribed is false"
                );
                return None;
            }
            let Some(id) = collection.id().cloned() else {
                tracing::trace!(name = collection.name(), "collection dropped: no id");
                return None;
            };
            let name = shown_name(collection.name(), &id);
            tracing::trace!(id = id.as_str(), name = %name, "collection kept");
            Some((
                collection.sort_order(),
                Resource {
                    id,
                    name,
                    is_default: collection.is_default() == Some(true),
                    color: collection.color(),
                    writable: collection.writable(),
                    deletable: collection.deletable(),
                    shareable: collection.shareable(),
                },
            ))
        })
        .collect();

    // Sort by `sortOrder`, then by name for equal values. RFC 8621 §2 states
    // this for `Mailbox`, and both collection specifications copy the property.
    // The id is the last tie-break, so that two collections with the same name
    // have the same order at each populate.
    resources.sort_by(|(left_order, left), (right_order, right)| {
        left_order
            .cmp(right_order)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });

    resources
        .into_iter()
        .map(|(_, resource)| resource)
        .collect()
}

/// The properties an `AddressBook` and a `Calendar` share.
///
/// Different documents define the two objects, but the shared properties have
/// the same names in both. Thus the selection is written once, and a rule for
/// address books also applies to calendars.
trait Collection {
    fn id(&self) -> Option<&Id>;
    fn name(&self) -> &str;
    /// 0 when absent, as both specifications define.
    fn sort_order(&self) -> u32;
    fn is_default(&self) -> Option<bool>;
    fn is_subscribed(&self) -> Option<bool>;
    /// `Calendar.color`. `None` for each `AddressBook`, which has no such
    /// property.
    fn color(&self) -> Option<String>;
    /// `myRights.is_writable()`, or `None` when the server sent no `myRights`
    /// for this collection (see [`Resource::writable`]).
    fn writable(&self) -> Option<bool>;
    /// `myRights.mayDelete`, or `None` when the server sent no `myRights`, or
    /// sent one without `mayDelete` (see [`Resource::deletable`]).
    fn deletable(&self) -> Option<bool>;
    /// `myRights.mayShare`, or `None` when the server sent no `myRights`, or
    /// sent one without `mayShare` (see [`Resource::shareable`]).
    fn shareable(&self) -> Option<bool>;
}

impl Collection for AddressBook {
    fn id(&self) -> Option<&Id> {
        self.id.as_ref()
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn sort_order(&self) -> u32 {
        self.sort_order.unwrap_or(0)
    }
    fn is_default(&self) -> Option<bool> {
        self.is_default
    }
    fn is_subscribed(&self) -> Option<bool> {
        self.is_subscribed
    }
    fn color(&self) -> Option<String> {
        None
    }
    fn writable(&self) -> Option<bool> {
        self.my_rights.as_ref().map(AddressBookRights::is_writable)
    }
    fn deletable(&self) -> Option<bool> {
        self.my_rights.as_ref().and_then(|rights| rights.may_delete)
    }
    fn shareable(&self) -> Option<bool> {
        self.my_rights.as_ref().and_then(|rights| rights.may_share)
    }
}

impl Collection for Calendar {
    fn id(&self) -> Option<&Id> {
        self.id.as_ref()
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn sort_order(&self) -> u32 {
        self.sort_order.unwrap_or(0)
    }
    fn is_default(&self) -> Option<bool> {
        self.is_default
    }
    fn is_subscribed(&self) -> Option<bool> {
        self.is_subscribed
    }
    fn color(&self) -> Option<String> {
        self.color.clone()
    }
    fn writable(&self) -> Option<bool> {
        self.my_rights.as_ref().map(CalendarRights::is_writable)
    }
    fn deletable(&self) -> Option<bool> {
        self.my_rights.as_ref().and_then(|rights| rights.may_delete)
    }
    fn shareable(&self) -> Option<bool> {
        self.my_rights.as_ref().and_then(|rights| rights.may_share)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(id: Option<&str>, name: &str) -> AddressBook {
        let book = AddressBook::new(name);
        match id {
            Some(id) => book.with_id(Id::new(id)),
            None => book,
        }
    }

    fn names(listing: Vec<AddressBook>) -> Vec<String> {
        resources(listing, Subscription::Honoured)
            .into_iter()
            .map(|resource| resource.name)
            .collect()
    }

    /// The names of `rows`, each an id and a name, after [`tell_names_apart`].
    fn told_apart(rows: &[(&str, &str)]) -> Vec<String> {
        let mut rows: Vec<(Id, String)> = rows
            .iter()
            .map(|(id, name)| (Id::new(*id), (*name).to_owned()))
            .collect();
        tell_names_apart(&mut rows, str::to_owned, |(id, name)| ((), id, name));
        rows.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn each_of_three_names_that_look_alike_gets_its_id() {
        assert_eq!(
            told_apart(&[
                ("A", "Team"),
                ("B", "Te\u{200c}am"),
                ("C", " Team\u{3164}"),
                ("D", "Teams"),
            ]),
            ["Team (A)", "Te\u{200c}am (B)", " Team\u{3164} (C)", "Teams"]
        );
    }

    #[test]
    fn a_name_that_looks_like_an_added_id_gets_its_own_id() {
        assert_eq!(
            told_apart(&[
                ("A", "Team"),
                ("B", "Team"),
                ("C", "Team\u{a0}(A)\u{200d}"),
                ("D", "Team (A) (C)"),
            ]),
            [
                "Team (A)",
                "Team (B)",
                "Team\u{a0}(A)\u{200d} (C)",
                "Team (A) (C) (D)"
            ]
        );
    }

    #[test]
    fn an_added_id_shows_its_invisible_characters() {
        assert_eq!(
            told_apart(&[("A", "Team"), ("A\u{202e}", "Team")]),
            ["Team (A)", "Team (A[U+202E])"]
        );
    }

    #[test]
    fn a_collection_saying_nothing_about_subscription_is_kept() {
        // Both specifications make `isSubscribed` optional. An absent value does
        // not mean that the user hid the collection.
        assert_eq!(names(vec![book(Some("AB1"), "Personal")]), ["Personal"]);
    }

    #[test]
    fn a_collection_with_no_id_is_dropped_rather_than_pointed_somewhere() {
        // Without an id, `[Resource] Identity` stays empty, and the backend
        // uses the account's *default* collection. That shows the wrong address
        // book under the correct name.
        let listing = vec![book(None, "Nameless"), book(Some("AB2"), "Personal")];
        assert_eq!(names(listing), ["Personal"]);
    }

    #[test]
    fn a_collection_the_server_named_nothing_is_shown_under_its_id() {
        // Both specifications require `name`, so this server is not compliant.
        // Without the id as name, the sidebar would show a blank row.
        let resources = resources(vec![book(Some("AB7"), "   ")], Subscription::Honoured);
        assert_eq!(resources[0].name, "AB7");
    }

    #[test]
    fn equal_sort_orders_are_broken_by_name_and_then_by_id() {
        let mut same_name_late = book(Some("AB9"), "Shared");
        same_name_late.sort_order = Some(5);
        let mut same_name_early = book(Some("AB1"), "Shared");
        same_name_early.sort_order = Some(5);
        let mut first = book(Some("AB5"), "Personal");
        first.sort_order = Some(5);

        let resources = resources(
            vec![same_name_late, first, same_name_early],
            Subscription::Honoured,
        );
        assert_eq!(
            resources
                .iter()
                .map(|resource| resource.id.as_str())
                .collect::<Vec<_>>(),
            ["AB5", "AB1", "AB9"],
            "the same listing has to produce the same child order every \
             populate, or Evolution is handed a reshuffled account"
        );
    }

    #[test]
    fn the_accounts_default_collection_is_reported_as_one() {
        let mut default = book(Some("AB1"), "Personal");
        default.is_default = Some(true);
        let plain = book(Some("AB2"), "Shared");

        let resources = resources(vec![default, plain], Subscription::Honoured);
        assert!(resources[0].is_default);
        assert!(
            !resources[1].is_default,
            "an absent isDefault is not the default"
        );
    }

    #[test]
    fn my_rights_absent_leaves_writable_none_and_present_is_read_through() {
        // Absent `myRights` gives `None`, so `Child::for_resource` uses the
        // account-wide `read_only` only.
        assert_eq!(
            resources(vec![book(Some("AB1"), "Personal")], Subscription::Honoured)[0].writable,
            None
        );

        let mut locked = book(Some("AB2"), "Read-only share");
        locked.my_rights = Some(AddressBookRights::default().with_may_write(false));
        assert_eq!(
            resources(vec![locked], Subscription::Honoured)[0].writable,
            Some(false)
        );

        let calendar_own_only = Calendar::new("Work")
            .with_id(Id::new("Cal1"))
            .with_my_rights(
                CalendarRights::default()
                    .with_may_write_all(false)
                    .with_may_write_own(true),
            );
        assert_eq!(
            resources(vec![calendar_own_only], Subscription::Honoured)[0].writable,
            Some(true)
        );
    }

    #[test]
    fn my_rights_absent_leaves_deletable_none_and_present_is_read_through() {
        // As the `writable` test, for `mayDelete`: an absent `myRights`, or one
        // without `mayDelete`, gives `None`, not a value.
        assert_eq!(
            resources(vec![book(Some("AB1"), "Personal")], Subscription::Honoured)[0].deletable,
            None
        );

        let mut undeletable = book(Some("AB2"), "Locked share");
        undeletable.my_rights = Some(AddressBookRights::default().with_may_delete(false));
        assert_eq!(
            resources(vec![undeletable], Subscription::Honoured)[0].deletable,
            Some(false)
        );

        let calendar = Calendar::new("Work")
            .with_id(Id::new("Cal1"))
            .with_my_rights(CalendarRights::default().with_may_delete(true));
        assert_eq!(
            resources(vec![calendar], Subscription::Honoured)[0].deletable,
            Some(true)
        );
    }

    #[test]
    fn my_rights_absent_leaves_shareable_none_and_present_is_read_through() {
        assert_eq!(
            resources(vec![book(Some("AB1"), "Personal")], Subscription::Honoured)[0].shareable,
            None
        );

        let mut unshareable = book(Some("AB2"), "Team");
        unshareable.my_rights = Some(AddressBookRights::default().with_may_share(false));
        assert_eq!(
            resources(vec![unshareable], Subscription::Honoured)[0].shareable,
            Some(false)
        );

        let calendar = Calendar::new("Work")
            .with_id(Id::new("Cal1"))
            .with_my_rights(CalendarRights::default().with_may_share(false));
        assert_eq!(
            resources(vec![calendar], Subscription::Honoured)[0].shareable,
            Some(false)
        );
    }

    #[test]
    fn a_calendars_color_is_carried_and_an_address_books_never_is() {
        // `AddressBook` has no `color` property, so its color is always `None`.
        // A `Calendar` keeps the server's value unchanged.
        let calendar = Calendar::new("Work")
            .with_id(Id::new("Cal1"))
            .with_color("#ff8800");
        assert_eq!(
            resources(vec![calendar], Subscription::Honoured)[0].color,
            Some("#ff8800".to_owned())
        );

        assert_eq!(
            resources(vec![book(Some("AB1"), "Personal")], Subscription::Honoured)[0].color,
            None
        );
    }

    #[test]
    fn a_calendar_the_server_named_no_color_for_carries_none() {
        let calendar = Calendar::new("Work").with_id(Id::new("Cal1"));
        assert_eq!(
            resources(vec![calendar], Subscription::Honoured)[0].color,
            None
        );
    }

    #[test]
    fn a_shared_collection_is_kept_whatever_its_subscription_says() {
        let mut unsubscribed = book(Some("AB1"), "Team");
        unsubscribed.is_subscribed = Some(false);

        assert_eq!(
            resources(vec![unsubscribed.clone()], Subscription::Honoured),
            [],
            "the user's own unsubscribed collection stays hidden"
        );
        assert_eq!(
            resources(vec![unsubscribed], Subscription::Ignored)[0].name,
            "Team",
            "a share starts unsubscribed and Evolution cannot subscribe to it"
        );
    }

    #[test]
    fn a_calendars_order_default_and_rights_are_read_from_the_calendar() {
        let late = Calendar::new("Alpha")
            .with_id(Id::new("Cal1"))
            .with_sort_order(2);
        let early = Calendar::new("Beta")
            .with_id(Id::new("Cal2"))
            .with_sort_order(1)
            .is_default(true)
            .with_my_rights(
                CalendarRights::default()
                    .with_may_write_all(false)
                    .with_may_write_own(false)
                    .with_may_delete(false),
            );

        let resources = resources(vec![late, early], Subscription::Honoured);

        assert_eq!(
            resources
                .iter()
                .map(|resource| resource.id.as_str())
                .collect::<Vec<_>>(),
            ["Cal2", "Cal1"],
            "a lower sortOrder comes first, also before a lower name"
        );
        assert!(resources[0].is_default);
        assert_eq!(resources[0].writable, Some(false));
        assert_eq!(resources[0].deletable, Some(false));
    }

    #[test]
    fn account_not_supported_by_method_is_an_empty_listing_not_a_kept_failure() {
        // A shared account can list contacts and calendars in its own
        // accountCapabilities while sharing only mail: that capability
        // describes the account, not what this login can see of it. Stalwart
        // answers accountNotSupportedByMethod for such an account's
        // AddressBook/get and Calendar/get. This is the server's definite
        // answer, not a failed request: read it as "nothing to show", so a
        // withdrawn share still removes the account's old children.
        let account = ServiceAccount {
            id: Id::new("mail-only"),
            name: "owner@example.com".to_owned(),
            read_only: false,
        };
        let error = jmap_client::Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::ACCOUNT_NOT_SUPPORTED_BY_METHOD,
        ));

        let listing = shared_resources::<AddressBook>(&account, "address books", Err(error));

        assert_eq!(
            listing,
            Some(Vec::new()),
            "accountNotSupportedByMethod must not be read as a failed listing"
        );
    }

    #[test]
    fn a_different_method_error_keeps_the_existing_children() {
        // Unlike accountNotSupportedByMethod, a different error gives no
        // definite answer about the share. Read it as a failed request, so
        // the account's existing children stay instead of being cleared.
        let account = ServiceAccount {
            id: Id::new("shared"),
            name: "owner@example.com".to_owned(),
            read_only: false,
        };
        let error = jmap_client::Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::SERVER_FAIL,
        ));

        let listing = shared_resources::<AddressBook>(&account, "address books", Err(error));

        assert_eq!(
            listing, None,
            "a server failure must not be read as an empty listing"
        );
    }

    fn decode_visible_address(shown: &str) -> String {
        let mut decoded = String::new();
        let mut rest = shown;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("[U+") {
                let end = after.find(']').expect("marker closes with ]");
                let code =
                    u32::from_str_radix(&after[..end], 16).expect("marker holds uppercase hex");
                decoded.push(char::from_u32(code).expect("marker holds a valid Unicode scalar"));
                rest = &after[end + 1..];
            } else {
                let c = rest.chars().next().unwrap();
                decoded.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        decoded
    }

    #[test]
    fn visible_address_escapes_literal_marker_syntax_so_distinct_addresses_never_collide() {
        let cases = [
            "\"a\u{200b}b\"@example.org",
            "\"a[U+200B]b\"@example.org",
            "\"a[U+005B]U+200B]b\"@example.org",
            "\"a[U+005B]b\"@example.org",
            "\"a[\u{200b}]b\"@example.org",
            "\"a[[U+200B]]b\"@example.org",
            "\"a[U+\u{200b}]b\"@example.org",
            "\"a[U+\"@example.org",
            "\"a[U+005B]U+\"@example.org",
            "\"a[u+200b]b\"@example.org",
            "\"a[1]b\"@example.org",
            "alice@[2001:db8::1]",
            "a\u{202e}b@example.org",
            "a[U+202E]b@example.org",
            "a\u{e0061}b@example.org",
            "a[U+E0061]b@example.org",
            "\u{645}\u{6cc}\u{200c}\u{62e}\u{648}@example.org",
            "\"a  b\"@example.org",
            "\"a b\"@example.org",
        ];

        let mut outputs = std::collections::BTreeSet::new();
        for address in cases {
            let shown = visible_address(address).expect("address has visible characters");
            assert_eq!(
                decode_visible_address(&shown),
                address,
                "visible_address must stay invertible for {address:?} (got {shown:?})"
            );
            assert!(
                outputs.insert(shown.clone()),
                "collision on {shown:?} for {address:?}"
            );
        }

        assert_eq!(
            visible_address("alice@[2001:db8::1]").as_deref(),
            Some("alice@[2001:db8::1]")
        );
        assert_eq!(
            visible_address("\"a[u+200b]b\"@example.org").as_deref(),
            Some("\"a[u+200b]b\"@example.org")
        );
        assert_eq!(
            visible_address("\"a[Ua]b\"@example.org").as_deref(),
            Some("\"a[Ua]b\"@example.org")
        );
        assert_eq!(
            visible_address("\"a[+200B]b\"@example.org").as_deref(),
            Some("\"a[+200B]b\"@example.org")
        );
    }
    #[test]
    fn visible_text_keeps_the_text_that_a_reader_sees() {
        assert_eq!(
            visible_text("Alice Liddell").as_deref(),
            Some("Alice Liddell")
        );
    }

    #[test]
    fn visible_text_of_only_invisible_characters_is_none() {
        assert_eq!(visible_text(""), None);
        assert_eq!(visible_text("\u{200b}\u{feff}\u{ad}"), None);
        assert_eq!(visible_text("\u{3164} \u{2800}"), None);
    }

    #[test]
    fn visible_text_drops_the_invisible_characters_inside_a_word() {
        assert_eq!(
            visible_text("Al\u{ad}i\u{200b}c\u{2060}e\u{feff}").as_deref(),
            Some("Alice")
        );
    }

    /// Tag characters spell the region of a flag. With no flag, they only hide text.
    #[test]
    fn visible_text_keeps_tag_characters_only_after_a_flag() {
        assert_eq!(
            visible_text("Bob\u{e0041}\u{e007f}").as_deref(),
            Some("Bob")
        );
        let scotland = "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}";
        assert_eq!(visible_text(scotland).as_deref(), Some(scotland));
    }

    /// The Persian script needs a joiner between two of its letters.
    #[test]
    fn visible_address_keeps_a_joiner_between_two_letters_of_a_script() {
        let address = "\u{645}\u{200c}\u{6cc}@example.org";
        assert_eq!(visible_address(address).as_deref(), Some(address));
    }

    /// A joiner beside an ASCII character, or at the start, joins no script letters.
    #[test]
    fn visible_address_marks_a_joiner_that_is_not_between_two_script_letters() {
        for (address, shown) in [
            (
                "b\u{200c}\u{6cc}@example.org",
                "b[U+200C]\u{6cc}@example.org",
            ),
            (
                "\u{6cc}\u{200c}b@example.org",
                "\u{6cc}[U+200C]b@example.org",
            ),
            ("b\u{200d}c@example.org", "b[U+200D]c@example.org"),
            ("\u{200c}\u{6cc}@example.org", "[U+200C]\u{6cc}@example.org"),
        ] {
            assert_eq!(
                visible_address(address).as_deref(),
                Some(shown),
                "{address:?}"
            );
        }
    }
}
