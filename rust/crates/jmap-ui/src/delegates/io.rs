// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The round trip of the Delegates page, over the [`crate::link`]
//! connection. [`load`] reads the list; [`revoke`] and [`grant`] are the
//! page's writes (ROADMAP item 164's Revoke and Add buttons): each sets
//! both delegation levels for one principal, then lists again. [`revoke`]
//! is [`grant`] with both levels at `None`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;

use jmap_backend_core::i18n::translate;
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::source::ascii_host;
use jmap_client::Client;
use jmap_proto::Id;
use jmap_proto::session::{
    CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_MAIL, CAPABILITY_PRINCIPALS,
};

use crate::delegation::{
    self, AddressBookDelegationLevel, CalendarDelegationLevel, Delegate, MailDelegationLevel,
    PrincipalSearch, WriteError,
};
use crate::link::{self, AccountLink};
use crate::unicode::composed;

/// What the load found: the delegates, whether the account's session offers
/// either capability `shareWith` delegation needs, and a best-effort
/// principal id to display label map (item 179(f)). A session with neither
/// capability is not an error; the page shows a status instead of a list. A
/// principal id missing from `labels` (no principals capability, or the
/// server could not resolve it) falls back to showing the raw id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub delegates: Vec<Delegate>,
    pub offered: bool,
    pub labels: BTreeMap<Id, String>,
}

/// Best-effort name/email labels for `delegates`' principal ids, on the
/// session's principals capability account. Returns an empty map when the
/// session offers no such account or there is nothing to resolve.
fn resolve_labels(client: &Client, delegates: &[Delegate]) -> BTreeMap<Id, String> {
    if delegates.is_empty() {
        return BTreeMap::new();
    }
    let Some(account_id) = client
        .session()
        .resolve_primary_account(CAPABILITY_PRINCIPALS)
        .cloned()
    else {
        return BTreeMap::new();
    };
    let ids: Vec<Id> = delegates.iter().map(|d| d.principal_id.clone()).collect();
    delegation::resolve_principal_labels(client, &account_id, &ids)
}

/// The resolved capability accounts, and the delegate list built from them.
fn list(
    client: &Client,
    calendars_account: &Option<Id>,
    contacts_account: &Option<Id>,
    mail_account: &Option<Id>,
) -> Result<Vec<Delegate>, jmap_client::Error> {
    let calendars = match calendars_account {
        Some(account_id) => client.calendars(account_id)?,
        None => Vec::new(),
    };
    let address_books = match contacts_account {
        Some(account_id) => client.address_books(account_id)?,
        None => Vec::new(),
    };
    let mailboxes = match mail_account {
        Some(account_id) => client.mailbox_get(account_id)?.list,
        None => Vec::new(),
    };
    Ok(delegation::list_delegates(
        &calendars,
        &address_books,
        &mailboxes,
    ))
}

/// Lists every delegate the account's own calendars, address books and
/// Inbox subtree name in `shareWith` (`Calendar/get`, `AddressBook/get` and
/// `Mailbox/get`, `ids: null`, on whichever of the three capability
/// accounts the session resolves; usually the same account for all three).
pub fn load(link: &AccountLink) -> Result<Loaded, String> {
    link.call(|client| {
        let session = client.session();
        let calendars_account = session
            .resolve_primary_account(CAPABILITY_CALENDARS)
            .cloned();
        let contacts_account = session
            .resolve_primary_account(CAPABILITY_CONTACTS)
            .cloned();
        let mail_account = session.resolve_primary_account(CAPABILITY_MAIL).cloned();
        let offered =
            calendars_account.is_some() || contacts_account.is_some() || mail_account.is_some();
        let delegates = list(client, &calendars_account, &contacts_account, &mail_account)?;
        let labels = resolve_labels(client, &delegates);
        Ok(Loaded {
            delegates,
            offered,
            labels,
        })
    })
    .map_err(|error| link::describe(&error))
}

/// Sets `principal_id`'s calendar, address book and mail access to
/// `calendar_level`, `address_book_level` and `mail_level` (on every one of
/// the account's own calendars and address books, and the Inbox subtree for
/// mail, the write side of [`crate::delegation::list_delegates`]'s per-type
/// highest-level read), then lists again so the page shows the result
/// without a second round trip.
pub fn grant(
    link: &AccountLink,
    principal_id: &Id,
    calendar_level: CalendarDelegationLevel,
    address_book_level: AddressBookDelegationLevel,
    mail_level: MailDelegationLevel,
) -> Result<Loaded, WriteError<Loaded>> {
    write_levels(
        link,
        principal_id,
        Some(calendar_level),
        Some(address_book_level),
        Some(mail_level),
    )
}

/// [`grant`] for the kinds that are `Some`. A kind at `None` gets no write and
/// keeps the shares of the person, also a share made after the page loaded.
pub fn change(
    link: &AccountLink,
    principal_id: &Id,
    calendar_level: Option<CalendarDelegationLevel>,
    address_book_level: Option<AddressBookDelegationLevel>,
    mail_level: Option<MailDelegationLevel>,
) -> Result<Loaded, WriteError<Loaded>> {
    write_levels(
        link,
        principal_id,
        calendar_level,
        address_book_level,
        mail_level,
    )
}

/// [`grant`] for a new delegate: a kind at `None` keeps the shares that the
/// person has already, for example from the Sharing page.
pub fn add(
    link: &AccountLink,
    principal_id: &Id,
    calendar_level: CalendarDelegationLevel,
    address_book_level: AddressBookDelegationLevel,
    mail_level: MailDelegationLevel,
) -> Result<Loaded, WriteError<Loaded>> {
    write_levels(
        link,
        principal_id,
        Some(calendar_level).filter(|level| *level != CalendarDelegationLevel::None),
        Some(address_book_level).filter(|level| *level != AddressBookDelegationLevel::None),
        Some(mail_level).filter(|level| *level != MailDelegationLevel::None),
    )
}

/// The body of [`grant`], [`change`] and [`add`]. A kind at `None` gets no write.
///
/// When the server refuses one collection, the collections before it are
/// written. The error then has the list after these writes.
fn write_levels(
    link: &AccountLink,
    principal_id: &Id,
    calendar_level: Option<CalendarDelegationLevel>,
    address_book_level: Option<AddressBookDelegationLevel>,
    mail_level: Option<MailDelegationLevel>,
) -> Result<Loaded, WriteError<Loaded>> {
    link.call(|client| {
        let session = client.session();
        let calendars_account = session
            .resolve_primary_account(CAPABILITY_CALENDARS)
            .cloned();
        let contacts_account = session
            .resolve_primary_account(CAPABILITY_CONTACTS)
            .cloned();
        let mail_account = session.resolve_primary_account(CAPABILITY_MAIL).cloned();
        if let (Some(account_id), Some(calendar_level)) = (&calendars_account, calendar_level) {
            delegation::commit_calendar_delegation(
                client,
                account_id,
                principal_id,
                calendar_level,
            )?;
        }
        if let (Some(account_id), Some(address_book_level)) =
            (&contacts_account, address_book_level)
        {
            delegation::commit_address_book_delegation(
                client,
                account_id,
                principal_id,
                address_book_level,
            )?;
        }
        if let (Some(account_id), Some(mail_level)) = (&mail_account, mail_level) {
            delegation::commit_mail_delegation(client, account_id, principal_id, mail_level)?;
        }
        Ok(())
    })
    .map_err(|error| WriteError::Refused {
        reason: delegation::describe_share_error(&error, principal_id),
        // With no connection, a read only waits for a second timeout.
        loaded: match error {
            jmap_client::Error::Transport(_) | jmap_client::Error::Unreachable(_) => None,
            _ => load(link).ok(),
        },
    })?;
    load(link).map_err(WriteError::ReloadFailed)
}

/// Clears `principal_id`'s calendar, address book and mail access. [`grant`]
/// with every level at `None`.
pub fn revoke(link: &AccountLink, principal_id: &Id) -> Result<Loaded, WriteError<Loaded>> {
    grant(
        link,
        principal_id,
        CalendarDelegationLevel::None,
        AddressBookDelegationLevel::None,
        MailDelegationLevel::None,
    )
}

/// Looks up principals matching `text` for the Add dialog's picker
/// (`crate::delegation::search_principals`, on the account the session
/// resolves for `urn:ietf:params:jmap:principals`). A session with no such
/// account answers the same `QueryRefused` fallback as a server that
/// refuses the query, so the dialog always has one fallback to show.
/// A text with `@` also finds the address in another spelling.
pub fn search(link: &AccountLink, text: &str) -> Result<PrincipalSearch, String> {
    link.call(|client| {
        let session = client.session();
        let Some(account_id) = session
            .resolve_primary_account(CAPABILITY_PRINCIPALS)
            .cloned()
        else {
            return Ok(PrincipalSearch::QueryRefused);
        };
        if text.contains('@') {
            search_address(client, &account_id, text)
        } else {
            delegation::search_principals(client, &account_id, text)
        }
    })
    .map_err(|error| link::describe(&error))
}

/// The principals that the server finds for `text`, a part of an address or a
/// whole one, and those of the directory that match it in another spelling.
///
/// A server that compares the exact case finds only one spelling.
fn search_address(
    client: &Client,
    account_id: &Id,
    text: &str,
) -> Result<PrincipalSearch, jmap_client::Error> {
    let mut found = Vec::new();
    let mut complete = true;
    for query in address_queries(text) {
        match delegation::search_principals(client, account_id, &query)? {
            PrincipalSearch::QueryRefused => return Ok(PrincipalSearch::QueryRefused),
            PrincipalSearch::Found(principals) => found.extend(principals),
            PrincipalSearch::FoundPart(principals) => {
                complete = false;
                found.extend(principals);
            }
        }
    }
    match delegation::every_address(client, account_id) {
        // After a 401, the caller gets a new token and tries again.
        Err(error)
            if found.is_empty()
                || matches!(error, jmap_client::Error::Http { status: 401, .. }) =>
        {
            return Err(error);
        }
        Err(_) | Ok(None) => complete = false,
        Ok(Some(directory)) => {
            // A directory with entries has each match, also those that a search left out.
            complete |= !directory.is_empty();
            let part = folded(text);
            // The text filter of RFC 9670 section 2.4.1 also looks in the description.
            found.extend(directory.into_iter().filter(|principal| {
                let email = principal.email.as_deref().unwrap_or_default();
                let description = principal.description.as_deref().unwrap_or_default();
                same_address(email, text)
                    || spellings(email)
                        .iter()
                        .any(|email| folded(email).contains(&part))
                    || folded(&principal.name).contains(&part)
                    || folded(description).contains(&part)
            }));
        }
    }
    let mut seen = BTreeSet::new();
    found.retain(|principal| seen.insert(principal.id.clone()));
    Ok(if complete {
        PrincipalSearch::Found(found)
    } else {
        PrincipalSearch::FoundPart(found)
    })
}

/// Resolves what the Add dialog's principal field holds to a principal id
/// (item 185(b)). The field used to take only a principal id; typing an
/// address into it failed the write with the server's "Invalid account id".
/// Anything with no `@` is already an id, the manual-entry fallback item 164
/// shipped with; anything with one is looked up by [`search`] and resolved to
/// the one principal with that address (see `same_address`). It refuses rather
/// than guesses.
pub fn resolve_principal(link: &AccountLink, text: &str) -> Result<Id, String> {
    if !text.contains('@') {
        return Ok(Id::new(text));
    }
    match search(link, text)? {
        PrincipalSearch::QueryRefused => Err(translate(
            c"this server cannot look up an address; use Find to search for the principal",
        )),
        PrincipalSearch::FoundPart(_) => Err(translate(
            c"could not check the whole directory for this address; use Find to pick the principal",
        )),
        PrincipalSearch::Found(principals) => pick_by_email(principals, text),
    }
}

/// Query strings to send for an email address: the typed text first, then its
/// [`composed`] form if that is different, plus the
/// ASCII and Unicode spellings of its domain when either spells the domain
/// differently (for example `anna@xn--bcher-kva.example` alongside
/// `anna@bücher.example`). A directory that matches literal text only can then
/// still find the principal regardless of which domain form it stores.
fn address_queries(text: &str) -> Vec<String> {
    let mut queries = vec![text.to_owned()];
    let text = composed(text);
    if text != queries[0] {
        queries.push(text.clone());
    }
    let Some((local, domain)) = text.rsplit_once('@') else {
        return queries;
    };
    let mut push_domain = |candidate: &str| {
        if !candidate.is_empty() && !candidate.eq_ignore_ascii_case(domain) {
            let address = format!("{local}@{candidate}");
            if !queries.contains(&address) {
                queries.push(address);
            }
        }
    };
    let ascii = ascii_host(domain);
    push_domain(&ascii);
    let has_ace_label = ascii.split('.').any(|label| {
        label
            .as_bytes()
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"xn--"))
    });
    if (!ascii.is_ascii() || has_ace_label)
        && let Some(unicode) = unicode_host(&ascii.to_ascii_lowercase())
        && ascii_host(&unicode).eq_ignore_ascii_case(&ascii)
    {
        push_domain(&unicode);
    }
    queries
}

/// `address` as stored, and with its domain in the ASCII and the Unicode form
/// (RFC 5890), so that a part of the address in either form matches.
fn spellings(address: &str) -> Vec<String> {
    let mut spellings = vec![address.to_owned()];
    if let Some((local, domain)) = address.rsplit_once('@') {
        let ascii = ascii_host(domain).to_ascii_lowercase();
        if let Some(unicode) = unicode_host(&ascii) {
            spellings.push(format!("{local}@{unicode}"));
        }
        spellings.push(format!("{local}@{ascii}"));
    }
    spellings
}

/// `host` with an internationalised name in its Unicode form, as GLib decodes
/// `xn--` labels (RFC 5890).
fn unicode_host(host: &str) -> Option<String> {
    let c_host = CString::new(host).ok()?;
    // SAFETY: `c_host` is a NUL-terminated string. `g_hostname_to_unicode`
    // returns NULL or a newly allocated GLib string that `take_string` frees.
    unsafe { take_string(glib_sys::g_hostname_to_unicode(c_host.as_ptr())) }
}

/// Picks the one principal of `principals` whose email is the address `email`
/// (see [`same_address`]). Deduplicates repeated entries for the same
/// principal id, and fails clearly on zero or on more than one distinct match,
/// rather than guessing.
fn pick_by_email(
    principals: Vec<jmap_proto::principals::Principal>,
    email: &str,
) -> Result<Id, String> {
    let mut chosen: Option<jmap_proto::principals::Principal> = None;
    for principal in principals {
        if !principal
            .email
            .as_deref()
            .is_some_and(|e| same_address(e, email))
        {
            continue;
        }
        if let Some(first) = &chosen {
            if first.id.is_some() && first.id == principal.id {
                continue;
            }
            return Err(translate(
                c"more than one principal has this address; use Find to pick one",
            ));
        }
        chosen = Some(principal);
    }
    let Some(first) = chosen else {
        return Err(translate(
            c"no principal has this address; use Find to search by name",
        ));
    };
    first
        .id
        .ok_or_else(|| translate(c"the server did not send an id for this principal"))
}

/// `text` for a comparison that ignores the case and the encoding of accents.
fn folded(text: &str) -> String {
    composed(&text.to_lowercase())
}

/// Whether `a` and `b` are the same address: the [`folded`] local part, and
/// the domain in its ASCII form (RFC 5890) in any case.
fn same_address(a: &str, b: &str) -> bool {
    match (a.rsplit_once('@'), b.rsplit_once('@')) {
        (Some((a_local, a_domain)), Some((b_local, b_domain))) => {
            folded(a_local) == folded(b_local)
                && ascii_host(a_domain).eq_ignore_ascii_case(&ascii_host(b_domain))
        }
        _ => folded(a) == folded(b),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use jmap_client::transport::{
        HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
    };
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::Id;
    use jmap_proto::principals::Principal;
    use serde_json::{Value, json};

    use super::{add, grant, load, resolve_principal, revoke, search};
    use crate::delegation::{
        AddressBookDelegationLevel, CalendarDelegationLevel, MailDelegationLevel, PrincipalSearch,
        WriteError, commit_address_book_delegation, commit_calendar_delegation,
        commit_mail_delegation,
    };
    use crate::link::AccountLink;
    use crate::session_cache::AccountFeatures;

    pub(crate) fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    pub(crate) type Edit = fn(&mut Value);

    /// Changes the method calls of each request and the answers to them.
    struct Rewrite {
        inner: UreqTransport,
        calls: Edit,
        answers: Edit,
    }

    impl Transport for Rewrite {
        fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            let Some(body) = request.body else {
                return self.inner.execute(request);
            };
            let mut body: Value = serde_json::from_slice(body).unwrap();
            for call in body["methodCalls"].as_array_mut().unwrap() {
                (self.calls)(call);
                if call[0] == "expired token" {
                    return Ok(HttpResponse {
                        status: 401,
                        content_type: None,
                        body: vec![],
                        final_url: request.url.to_owned(),
                    });
                }
            }
            let body = body.to_string();
            let mut response = self.inner.execute(HttpRequest {
                body: Some(body.as_bytes()),
                ..request
            })?;
            let mut answer: Value = serde_json::from_slice(&response.body).unwrap();
            for method in answer["methodResponses"].as_array_mut().unwrap() {
                (self.answers)(method);
            }
            response.body = answer.to_string().into_bytes();
            Ok(response)
        }
    }

    pub(crate) fn rewritten_link_to(
        server: &MockServer,
        calls: Edit,
        answers: Edit,
    ) -> AccountLink {
        let client = Client::builder()
            .transport(Rewrite {
                inner: UreqTransport::default(),
                calls,
                answers,
            })
            .connect(server.origin(), Credentials::none())
            .unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    /// Seeds one principal for each of `emails` and gives their ids.
    pub(crate) fn seed(server: &MockServer, emails: &[&str]) -> Vec<Id> {
        server.with_account_mut(server.account_id(), |a| {
            emails
                .iter()
                .map(|email| a.seed_principal(Principal::new("Someone").with_email(*email)))
                .collect()
        })
    }

    #[test]
    fn load_lists_no_delegates_on_a_fresh_account() {
        let server = MockServer::builder().start();
        let loaded = load(&link_to(&server)).unwrap();
        assert!(loaded.offered);
        assert_eq!(loaded.delegates, vec![]);
    }

    #[test]
    fn load_lists_a_delegate_committed_across_the_accounts_own_collections() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
            account.seed_address_book("Contacts", false);
        }
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_calendar_delegation(&alice, &account_id, &bob, CalendarDelegationLevel::Author)
            .unwrap();
        commit_address_book_delegation(
            &alice,
            &account_id,
            &bob,
            AddressBookDelegationLevel::Reviewer,
        )
        .unwrap();

        let loaded = load(&link_to(&server)).unwrap();

        assert_eq!(loaded.delegates.len(), 1);
        assert_eq!(loaded.delegates[0].principal_id, bob);
        assert_eq!(
            loaded.delegates[0].calendar_level,
            CalendarDelegationLevel::Author
        );
        assert_eq!(
            loaded.delegates[0].address_book_level,
            AddressBookDelegationLevel::Reviewer
        );
    }

    #[test]
    fn load_resolves_a_delegates_name_and_email_from_the_server() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        let bob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
            account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"))
        };
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_calendar_delegation(&alice, &account_id, &bob, CalendarDelegationLevel::Author)
            .unwrap();

        let loaded = load(&link_to(&server)).unwrap();

        assert_eq!(
            loaded.labels.get(&bob).map(String::as_str),
            Some("Bob Jones <bob@example.com>")
        );
    }

    #[test]
    fn load_leaves_an_unresolvable_principal_out_of_the_labels_map() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
        }
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_calendar_delegation(&alice, &account_id, &bob, CalendarDelegationLevel::Author)
            .unwrap();

        let loaded = load(&link_to(&server)).unwrap();

        assert_eq!(loaded.delegates.len(), 1, "the delegate itself still lists");
        assert!(
            !loaded.labels.contains_key(&bob),
            "no principal record exists for this id, so no label"
        );
    }

    #[test]
    fn load_resolves_a_mail_share_on_the_inbox_subtree() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", Some(jmap_proto::mail::role::INBOX));
        }
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_mail_delegation(&alice, &account_id, &bob, MailDelegationLevel::Author).unwrap();

        let loaded = load(&link_to(&server)).unwrap();

        assert_eq!(loaded.delegates.len(), 1);
        assert_eq!(loaded.delegates[0].principal_id, bob);
        assert_eq!(loaded.delegates[0].mail_level, MailDelegationLevel::Author);
    }

    #[test]
    fn load_and_grant_are_offered_from_mail_alone_with_neither_calendars_nor_contacts() {
        let server = MockServer::builder()
            .without_capability(jmap_proto::session::CAPABILITY_CALENDARS)
            .without_capability(jmap_proto::session::CAPABILITY_CONTACTS)
            .start();
        let link = link_to(&server);

        let loaded = load(&link).unwrap();

        assert!(
            loaded.offered,
            "mail delegation alone still offers the page"
        );
        assert_eq!(loaded.delegates, vec![]);
        let granted = grant(
            &link,
            &Id::new("P-bob"),
            CalendarDelegationLevel::None,
            AddressBookDelegationLevel::None,
            MailDelegationLevel::Author,
        )
        .unwrap();
        assert!(granted.offered, "grant");
    }

    #[test]
    fn load_and_grant_are_offered_from_calendars_alone() {
        let server = MockServer::builder()
            .without_capability(jmap_proto::session::CAPABILITY_CONTACTS)
            .without_capability(jmap_proto::session::CAPABILITY_MAIL)
            .start();
        // `AccountFeatures` needs mail, so take them from a full server with the same account.
        let full = MockServer::builder().start();
        let features = link_to(&full).features;
        assert_eq!(features.account_id, server.account_id());
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let link = AccountLink::without_refresh(client, features);

        assert!(load(&link).unwrap().offered, "load");
        let granted = grant(
            &link,
            &Id::new("P-bob"),
            CalendarDelegationLevel::Author,
            AddressBookDelegationLevel::None,
            MailDelegationLevel::None,
        )
        .unwrap();
        assert!(granted.offered, "grant");
    }

    #[test]
    fn revoke_clears_both_levels_and_the_delegate_drops_from_the_list() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
            account.seed_address_book("Contacts", false);
        }
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_calendar_delegation(&alice, &account_id, &bob, CalendarDelegationLevel::Editor)
            .unwrap();
        commit_address_book_delegation(
            &alice,
            &account_id,
            &bob,
            AddressBookDelegationLevel::Author,
        )
        .unwrap();
        assert_eq!(load(&link_to(&server)).unwrap().delegates.len(), 1);

        let loaded = revoke(&link_to(&server), &bob).unwrap();

        assert_eq!(loaded.delegates, vec![], "bob should no longer be listed");
        assert_eq!(load(&link_to(&server)).unwrap().delegates, vec![]);
    }

    #[test]
    fn grant_adds_a_delegate_with_the_chosen_levels() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
            account.seed_address_book("Contacts", false);
        }
        assert_eq!(load(&link_to(&server)).unwrap().delegates, vec![]);

        let loaded = grant(
            &link_to(&server),
            &bob,
            CalendarDelegationLevel::Reviewer,
            AddressBookDelegationLevel::Author,
            MailDelegationLevel::None,
        )
        .unwrap();

        assert_eq!(loaded.delegates.len(), 1);
        assert_eq!(loaded.delegates[0].principal_id, bob);
        assert_eq!(
            loaded.delegates[0].calendar_level,
            CalendarDelegationLevel::Reviewer
        );
        assert_eq!(
            loaded.delegates[0].address_book_level,
            AddressBookDelegationLevel::Author
        );
        assert_eq!(load(&link_to(&server)).unwrap().delegates.len(), 1);
    }

    #[test]
    fn grant_writes_a_mail_share_on_the_inbox_subtree() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&account_id)
                .unwrap()
                .seed_mailbox("Inbox", Some(jmap_proto::mail::role::INBOX));
        }
        assert_eq!(load(&link_to(&server)).unwrap().delegates, vec![]);

        let loaded = grant(
            &link_to(&server),
            &bob,
            CalendarDelegationLevel::None,
            AddressBookDelegationLevel::None,
            MailDelegationLevel::Author,
        )
        .unwrap();

        assert_eq!(loaded.delegates.len(), 1);
        assert_eq!(loaded.delegates[0].principal_id, bob);
        assert_eq!(loaded.delegates[0].mail_level, MailDelegationLevel::Author);
        assert_eq!(
            load(&link_to(&server)).unwrap().delegates[0].mail_level,
            MailDelegationLevel::Author
        );
    }

    #[test]
    fn grant_changes_an_existing_delegates_levels() {
        let bob = Id::new("P-bob");
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
        }
        let alice = Client::connect(server.origin(), Credentials::none()).unwrap();
        commit_calendar_delegation(&alice, &account_id, &bob, CalendarDelegationLevel::Reviewer)
            .unwrap();

        let loaded = grant(
            &link_to(&server),
            &bob,
            CalendarDelegationLevel::Editor,
            AddressBookDelegationLevel::None,
            MailDelegationLevel::None,
        )
        .unwrap();

        assert_eq!(
            loaded.delegates[0].calendar_level,
            CalendarDelegationLevel::Editor
        );
    }

    /// The calendars take the new share, then the server refuses the address
    /// books. The page needs the list with the calendar share.
    #[test]
    fn a_refused_kind_gives_the_list_after_the_kinds_before_it() {
        let server = MockServer::builder().start();
        let bob = server.with_account_mut(server.account_id(), |a| {
            a.seed_calendar("Work", false);
            a.seed_address_book("Personal", false);
            a.seed_principal(Principal::new("Bob"))
        });
        let refuse = |call: &mut Value| {
            if call[0] == "AddressBook/set" {
                call[0] = "Refused/set".into();
            }
        };

        let error = add(
            &rewritten_link_to(&server, refuse, |_| ()),
            &bob,
            CalendarDelegationLevel::Reviewer,
            AddressBookDelegationLevel::Reviewer,
            MailDelegationLevel::None,
        )
        .err();

        let Some(WriteError::Refused {
            loaded: Some(loaded),
            ..
        }) = error
        else {
            panic!("the refusal has no list");
        };
        let found = &loaded.delegates[0];
        assert_eq!(found.principal_id, bob);
        assert_eq!(found.calendar_level, CalendarDelegationLevel::Reviewer);
        assert_eq!(found.address_book_level, AddressBookDelegationLevel::None);
    }

    /// The share is on the server, so a failed read after it is no refusal.
    #[test]
    fn a_failed_read_after_a_grant_is_not_a_refusal() {
        let server = MockServer::builder().start();
        let bob = server.with_account_mut(server.account_id(), |a| {
            a.seed_calendar("Work", false);
            a.seed_principal(Principal::new("Bob"))
        });
        let refuse = |call: &mut Value| {
            if call[0] == "AddressBook/get" {
                call[0] = "Refused/get".into();
            }
        };

        let error = add(
            &rewritten_link_to(&server, refuse, |_| ()),
            &bob,
            CalendarDelegationLevel::Reviewer,
            AddressBookDelegationLevel::None,
            MailDelegationLevel::None,
        )
        .err();

        assert!(matches!(error, Some(WriteError::ReloadFailed(_))));
        let after = load(&link_to(&server)).unwrap();
        assert_eq!(after.delegates[0].principal_id, bob);
    }

    #[test]
    fn revoking_an_unknown_principal_is_not_an_error() {
        let server = MockServer::builder().start();
        let account_id = server.account_id();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&account_id).unwrap();
            account.seed_calendar("Work", false);
        }
        let loaded = revoke(&link_to(&server), &Id::new("P-nobody")).unwrap();
        assert_eq!(loaded.delegates, vec![]);
    }

    #[test]
    fn search_finds_a_seeded_principal_by_name() {
        let server = MockServer::builder().start();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&server.account_id())
                .unwrap()
                .seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
        }

        let found = search(&link_to(&server), "Bob").unwrap();

        let PrincipalSearch::Found(principals) = found else {
            panic!("expected Found, got {found:?}");
        };
        assert_eq!(principals.len(), 1);
        assert_eq!(principals[0].name, "Bob Jones");
    }

    #[test]
    fn search_falls_back_when_the_server_refuses_the_query() {
        let server = MockServer::builder().disable_principal_query().start();

        let found = search(&link_to(&server), "anything").unwrap();

        assert_eq!(found, PrincipalSearch::QueryRefused);
    }

    #[test]
    fn resolve_principal_leaves_a_plain_id_unchanged() {
        let server = MockServer::builder().start();

        let resolved = resolve_principal(&link_to(&server), "P-bob").unwrap();

        assert_eq!(resolved, Id::new("P-bob"));
    }

    #[test]
    fn resolve_principal_looks_up_a_single_matching_address() {
        let server = MockServer::builder().start();
        let bob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            state
                .account_mut(&server.account_id())
                .unwrap()
                .seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"))
        };

        let resolved = resolve_principal(&link_to(&server), "bob@example.com").unwrap();

        assert_eq!(resolved, bob);
    }

    #[test]
    fn pick_by_email_matches_case_insensitively() {
        let bob = Id::new("P-bob");
        let principals = vec![
            Principal::new("Bob Jones")
                .with_email("bob@example.com")
                .with_id(bob.clone()),
        ];

        let resolved = super::pick_by_email(principals, "Bob@Example.com").unwrap();

        assert_eq!(resolved, bob);
    }

    #[test]
    fn pick_by_email_matches_a_non_ascii_letter_in_another_case() {
        let anna = Id::new("P-anna");
        let principals = vec![
            Principal::new("Anna")
                .with_email("jürgen@bücher.example")
                .with_id(anna.clone()),
        ];

        let resolved = super::pick_by_email(principals, "JÜRGEN@BÜCHER.example").unwrap();

        assert_eq!(resolved, anna);
    }

    #[test]
    fn pick_by_email_matches_a_domain_in_its_ascii_form() {
        let anna = Id::new("P-anna");
        for (stored, typed) in [
            ("anna@xn--bcher-kva.example", "anna@bücher.example"),
            ("anna@bücher.example", "anna@xn--bcher-kva.example"),
        ] {
            let principals = vec![
                Principal::new("Anna")
                    .with_email(stored)
                    .with_id(anna.clone()),
            ];

            let resolved = super::pick_by_email(principals, typed);

            assert_eq!(resolved, Ok(anna.clone()), "{stored} typed as {typed}");
        }
    }

    #[test]
    fn resolve_principal_fails_with_no_match() {
        let server = MockServer::builder().start();

        let error = resolve_principal(&link_to(&server), "nobody@example.com").unwrap_err();

        assert!(error.contains("no principal"), "{error}");
    }

    #[test]
    fn resolve_principal_fails_with_more_than_one_match() {
        let server = MockServer::builder().start();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.seed_principal(Principal::new("Bob Jones").with_email("bob@example.com"));
            account.seed_principal(Principal::new("Bob Smith").with_email("bob@example.com"));
        }

        let error = resolve_principal(&link_to(&server), "bob@example.com").unwrap_err();

        assert!(error.contains("more than one"), "{error}");
    }

    #[test]
    fn resolve_principal_fails_clearly_when_the_server_refuses_the_query() {
        let server = MockServer::builder().disable_principal_query().start();

        let error = resolve_principal(&link_to(&server), "bob@example.com").unwrap_err();

        assert!(error.contains("Find"), "{error}");
    }

    #[test]
    fn resolve_principal_finds_unicode_domain_from_ascii_form() {
        let server = MockServer::builder().start();
        let id = server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(Principal::new("Anna").with_email("anna@bücher.example"))
        });
        let link = link_to(&server);

        assert_eq!(
            resolve_principal(&link, "anna@bücher.example"),
            Ok(id.clone())
        );
        assert_eq!(
            resolve_principal(&link, "anna@xn--bcher-kva.example"),
            Ok(id.clone())
        );
        assert_eq!(
            resolve_principal(&link, "anna@XN--BCHER-KVA.example"),
            Ok(id)
        );
    }

    #[test]
    fn resolve_principal_finds_ascii_domain_from_unicode_form() {
        let server = MockServer::builder().start();
        let id = server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(Principal::new("Anna").with_email("anna@xn--bcher-kva.example"))
        });
        let link = link_to(&server);

        assert_eq!(
            resolve_principal(&link, "anna@xn--bcher-kva.example"),
            Ok(id.clone())
        );
        assert_eq!(
            resolve_principal(&link, "anna@bücher.example"),
            Ok(id.clone())
        );
        assert_eq!(resolve_principal(&link, "anna@BÜCHER.example"), Ok(id));
    }

    #[test]
    fn resolve_principal_deduplicates_same_principal_found_by_both_domain_queries() {
        let server = MockServer::builder().start();
        let id = server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(
                Principal::new("Anna (anna@xn--bcher-kva.example)")
                    .with_email("anna@bücher.example"),
            )
        });
        let link = link_to(&server);

        assert_eq!(
            resolve_principal(&link, "anna@bücher.example"),
            Ok(id.clone())
        );
        assert_eq!(
            resolve_principal(&link, "anna@xn--bcher-kva.example"),
            Ok(id)
        );
    }

    #[test]
    fn resolve_principal_reports_ambiguity_across_unicode_and_ascii_domains() {
        let server = MockServer::builder().start();
        server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(Principal::new("Anna Unicode").with_email("anna@bücher.example"));
            a.seed_principal(Principal::new("Anna Ascii").with_email("anna@xn--bcher-kva.example"));
        });
        let link = link_to(&server);

        for typed in ["anna@bücher.example", "anna@xn--bcher-kva.example"] {
            let error = resolve_principal(&link, typed).unwrap_err();
            assert!(error.contains("more than one"), "{typed}: {error}");
        }
    }

    #[test]
    fn resolve_principal_reports_ambiguity_for_two_unicode_matches_queried_in_ascii() {
        let server = MockServer::builder().start();
        server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(Principal::new("Anna One").with_email("anna@bücher.example"));
            a.seed_principal(Principal::new("Anna Two").with_email("anna@bücher.example"));
        });

        let error = resolve_principal(&link_to(&server), "anna@xn--bcher-kva.example").unwrap_err();

        assert!(error.contains("more than one"), "{error}");
    }

    #[test]
    fn pick_by_email_deduplicates_same_id_and_keeps_ambiguity_check() {
        let anna = Id::new("P-anna");
        let duplicate = vec![
            Principal::new("Anna")
                .with_email("anna@bücher.example")
                .with_id(anna.clone()),
            Principal::new("Anna")
                .with_email("anna@bücher.example")
                .with_id(anna.clone()),
        ];
        assert_eq!(
            super::pick_by_email(duplicate, "anna@xn--bcher-kva.example"),
            Ok(anna.clone())
        );

        let distinct = vec![
            Principal::new("Anna One")
                .with_email("anna@bücher.example")
                .with_id(anna),
            Principal::new("Anna Two")
                .with_email("anna@xn--bcher-kva.example")
                .with_id(Id::new("P-anna-2")),
        ];
        let error = super::pick_by_email(distinct, "anna@bücher.example").unwrap_err();
        assert!(error.contains("more than one"), "{error}");

        let missing_ids = vec![
            Principal::new("Anna One").with_email("anna@bücher.example"),
            Principal::new("Anna Two").with_email("anna@bücher.example"),
        ];
        let error = super::pick_by_email(missing_ids, "anna@bücher.example").unwrap_err();
        assert!(error.contains("more than one"), "{error}");
    }

    #[test]
    fn resolve_principal_ignores_unrelated_hit_from_first_query() {
        let server = MockServer::builder().start();
        let anna = server.with_account_mut(server.account_id(), |a| {
            a.seed_principal(
                Principal::new("anna@xn--bcher-kva.example").with_email("other@example.com"),
            );
            a.seed_principal(Principal::new("Anna").with_email("anna@bücher.example"))
        });

        assert_eq!(
            resolve_principal(&link_to(&server), "anna@xn--bcher-kva.example"),
            Ok(anna)
        );
    }

    #[test]
    fn resolve_principal_finds_an_address_stored_in_another_case() {
        for (stored, typed) in [
            ("jürgen@example.org", "JÜRGEN@example.org"),
            ("JÜRGEN@example.org", "jürgen@example.org"),
            ("Bob@Example.ORG", "bob@example.org"),
            ("jürgen@Bücher.Example", "Jürgen@xn--bcher-kva.example"),
        ] {
            let server = MockServer::builder().start();
            let ids = seed(&server, &["other@example.org", stored]);

            let resolved = resolve_principal(&link_to(&server), typed);

            assert_eq!(resolved, Ok(ids[1].clone()), "{stored} typed as {typed}");
        }
    }

    #[test]
    fn resolve_principal_reports_ambiguity_for_addresses_in_another_case() {
        for (stored, typed) in [
            (
                ["jürgen@bücher.example", "JÜRGEN@bücher.example"],
                "jürgen@xn--bcher-kva.example",
            ),
            (["bob@example.org", "bob@Example.org"], "bob@example.org"),
            (["bob@example.org", "BOB@example.org"], "Bob@example.org"),
        ] {
            let server = MockServer::builder().start();
            seed(&server, &stored);

            let error = resolve_principal(&link_to(&server), typed).unwrap_err();

            assert!(error.contains("more than one"), "{typed}: {error}");
        }
    }

    #[test]
    fn resolve_principal_matches_an_accent_in_one_or_two_characters() {
        let spellings = [
            "j\u{fc}rgen@example.org",
            "ju\u{308}rgen@example.org",
            "JU\u{308}RGEN@example.org",
        ];
        for (stored, typed) in [(0, 1), (1, 0), (2, 0), (0, 2)] {
            let server = MockServer::builder().start();
            let ids = seed(&server, &[spellings[stored], "jurgen@example.org"]);
            let link = link_to(&server);
            let resolved = resolve_principal(&link, spellings[typed]);
            assert_eq!(resolved, Ok(ids[0].clone()), "{stored} {typed}");

            seed(&server, &[spellings[typed]]);
            let error = resolve_principal(&link, spellings[typed]).unwrap_err();
            assert!(error.contains("more than one"), "{error}");
        }

        let server = MockServer::builder().start();
        let ids = seed(&server, &["anna@b\u{fc}cher.example"]);
        let resolved = resolve_principal(&link_to(&server), "anna@bu\u{308}cher.example");
        assert_eq!(resolved, Ok(ids[0].clone()));
    }

    #[test]
    fn resolve_principal_skips_a_person_without_a_readable_address() {
        let server = MockServer::builder().start();
        let ids = seed(
            &server,
            &["bob@example.org", "list@x", "null@x", "number@x", "no@x"],
        );
        let link = rewritten_link_to(
            &server,
            |_| {},
            |answer| {
                if answer[0] != "Principal/get" {
                    return;
                }
                for principal in answer[1]["list"].as_array_mut().unwrap() {
                    match principal["email"].as_str().unwrap() {
                        "list@x" => principal["email"] = json!(["bob@example.org"]),
                        "null@x" => principal["email"] = json!(null),
                        "number@x" => principal["email"] = json!(5),
                        "no@x" => drop(principal.as_object_mut().unwrap().remove("email")),
                        _ => {}
                    }
                }
            },
        );
        assert_eq!(
            resolve_principal(&link, "bob@example.org"),
            Ok(ids[0].clone())
        );
    }

    #[test]
    fn resolve_principal_reads_the_address_of_a_person_with_an_unreadable_name() {
        let server = MockServer::builder().start();
        seed(&server, &["bob@example.org", "BOB@example.org"]);
        let link = rewritten_link_to(
            &server,
            |_| {},
            |answer| {
                if answer[0] == "Principal/get" {
                    for principal in answer[1]["list"].as_array_mut().unwrap() {
                        principal["name"] = json!(["Bob"]);
                    }
                }
            },
        );
        let error = resolve_principal(&link, "bob@example.org").unwrap_err();
        assert!(error.contains("more than one"), "{error}");
    }

    #[test]
    fn resolve_principal_reads_every_page_of_the_directory() {
        for hides_limit in [false, true] {
            let mut builder = MockServer::builder().query_page_size(2);
            if hides_limit {
                builder = builder.query_hides_limit();
            }
            let server = builder.start();
            let ids = seed(
                &server,
                &["a@x.org", "b@x.org", "bob@x.org", "c@x.org", "ANNA@x.org"],
            );
            let link = link_to(&server);
            assert_eq!(resolve_principal(&link, "anna@x.org"), Ok(ids[4].clone()));

            seed(&server, &["d@x.org", "BOB@x.org"]);
            let error = resolve_principal(&link, "bob@x.org").unwrap_err();
            assert!(error.contains("more than one"), "{error}");

            let error = resolve_principal(&link, "carl@x.org").unwrap_err();
            assert!(error.contains("no principal"), "{error}");
        }
    }

    #[test]
    fn resolve_principal_refuses_when_the_directory_list_is_not_complete() {
        let answers: [(&str, Edit); 6] = [
            ("the total is larger than the list", |answer| {
                if answer[0] == "Principal/query" {
                    answer[1]["total"] = json!(3);
                }
            }),
            ("the total is too large", |answer| {
                if answer[0] == "Principal/query" {
                    answer[1]["total"] = json!(1_000_000);
                }
            }),
            ("the pages repeat and there is no total", |answer| {
                if answer[0] == "Principal/query" {
                    answer[1]["ids"] = json!(["P1"]);
                    answer[1].as_object_mut().unwrap().remove("total");
                }
            }),
            ("the list changes between two pages", |answer| {
                if answer[0] == "Principal/query" {
                    answer[1]["queryState"] = answer[1]["position"].to_string().into();
                    answer[1].as_object_mut().unwrap().remove("total");
                }
            }),
            ("an object is missing", |answer| {
                if answer[0] == "Principal/get" {
                    let list = answer[1]["list"].as_array_mut().unwrap();
                    list.retain(|principal| principal["email"] != "BOB@example.org");
                }
            }),
            ("an object repeats in the place of another", |answer| {
                if answer[0] == "Principal/get" {
                    let list = answer[1]["list"].as_array_mut().unwrap();
                    *list = vec![list[0].clone(); list.len()];
                }
            }),
        ];
        for (reason, rewrite) in answers {
            let server = MockServer::builder().start();
            seed(&server, &["bob@example.org", "BOB@example.org"]);
            let link = rewritten_link_to(&server, |_| {}, rewrite);

            let error = resolve_principal(&link, "bob@example.org").unwrap_err();

            assert!(error.contains("whole directory"), "{reason}: {error}");
        }
    }

    #[test]
    fn resolve_principal_does_not_download_a_very_large_directory() {
        let server = MockServer::builder().start();
        seed(&server, &["bob@example.org"]);
        seed(&server, &["other@example.org"; 10_000]);

        let error = resolve_principal(&link_to(&server), "bob@example.org").unwrap_err();

        assert!(error.contains("whole directory"), "{error}");
        let calls = server.method_calls();
        let principal: Vec<&String> = calls.iter().filter(|c| c.starts_with("Pr")).collect();
        assert_eq!(
            principal,
            ["Principal/query", "Principal/get", "Principal/query"]
        );
    }

    #[test]
    fn resolve_principal_refuses_when_the_server_refuses_to_list_the_directory() {
        let server = MockServer::builder().start();
        seed(&server, &["bob@example.org"]);
        let link = rewritten_link_to(
            &server,
            |call| {
                if call[1]["filter"]["text"] == "@" {
                    call[1]["filter"] = json!("too short");
                }
            },
            |_| {},
        );

        let error = resolve_principal(&link, "bob@example.org").unwrap_err();

        assert!(error.contains("whole directory"), "{error}");
    }

    /// Stalwart finds a whole address in any case, and nothing for a part of one.
    #[test]
    fn resolve_principal_trusts_a_server_that_looks_up_whole_addresses() {
        let server = MockServer::builder().start();
        let ids = seed(&server, &["jürgen@example.org", "other@example.org"]);
        let link = rewritten_link_to(
            &server,
            |call| {
                if let Some(text) = call[1]["filter"]["text"].as_str() {
                    let text = match text.starts_with('@') {
                        true => "nothing".to_owned(),
                        false => text.to_lowercase(),
                    };
                    call[1]["filter"]["text"] = text.into();
                }
            },
            |_| {},
        );

        assert_eq!(
            resolve_principal(&link, "JÜRGEN@example.org"),
            Ok(ids[0].clone())
        );
        assert_eq!(
            resolve_principal(&link, "ju\u{308}rgen@example.org"),
            Ok(ids[0].clone())
        );
        let gets = |calls: Vec<String>| calls.iter().filter(|c| *c == "Principal/get").count();
        assert_eq!(
            gets(server.method_calls()),
            2,
            "only the match is downloaded"
        );
    }

    #[test]
    fn resolve_principal_refuses_a_part_of_the_matches_for_a_whole_address() {
        let server = MockServer::builder().start();
        seed(&server, &["bob@example.org"]);
        let link = rewritten_link_to(
            &server,
            |call| {
                if call[1]["filter"]["text"] == "@" {
                    call[1]["filter"]["text"] = "nothing".into();
                }
            },
            |answer| {
                if answer[1]["total"] == 1 {
                    answer[1]["total"] = json!(2);
                }
            },
        );
        let error = resolve_principal(&link, "bob@example.org").unwrap_err();
        assert!(error.contains("whole directory"), "{error}");
    }

    #[test]
    fn search_tells_a_part_of_the_matches_from_all_of_them() {
        let no_total: Edit = |answer| {
            answer[1].as_object_mut().unwrap().remove("total");
        };
        let no_carl: Edit = |answer| {
            if answer[0] == "Principal/get" {
                let list = answer[1]["list"].as_array_mut().unwrap();
                list.retain(|principal| principal["email"] != "carl@x.org");
            }
        };
        let emails = ["anna@x.org", "carl@x.org", "dora@x.org"];
        for (answers, people, all) in [
            (no_total, 0, true),
            (no_total, 2, true),
            (no_total, 3, false),
            (no_carl, 1, true),
            (no_carl, 2, false),
        ] {
            let server = MockServer::builder().query_page_size(2).start();
            seed(&server, &emails[..people]);
            let link = rewritten_link_to(&server, |_| {}, answers);
            let found = search(&link, "Someone").unwrap();
            assert_eq!(matches!(found, PrincipalSearch::Found(_)), all, "{found:?}");
        }
    }

    #[test]
    fn search_shows_the_found_people_when_the_directory_read_fails() {
        let bad_get: Edit = |call| {
            if call[1]["ids"].as_array().is_some_and(|ids| ids.len() == 2) {
                call[1]["accountId"] = "wrong".into();
            }
        };
        let no_token: Edit = |call| {
            if call[1]["ids"].as_array().is_some_and(|ids| ids.len() == 2) {
                call[0] = "expired token".into();
            }
        };
        let server = MockServer::builder().start();
        seed(&server, &["bob@x.org", "carl@x.org"]);
        let link = rewritten_link_to(&server, bad_get, |_| {});

        let found = search(&link, "bob@x.org").unwrap();
        let PrincipalSearch::FoundPart(people) = found else {
            panic!("the directory is not complete: {found:?}");
        };
        assert_eq!(people.len(), 1);
        let error = resolve_principal(&link, "bob@x.org").unwrap_err();
        assert!(error.contains("whole directory"), "{error}");

        search(&link, "nobody@x.org").expect_err("nobody was found");
        let link = rewritten_link_to(&server, no_token, |_| {});
        search(&link, "bob@x.org").expect_err("the caller must get a new token");
    }

    #[test]
    fn search_for_an_address_lists_each_match_of_the_directory_once() {
        let server = MockServer::builder().query_page_size(1).start();
        let mut ids = seed(&server, &["bob@x.org", "notbob@x.org", "carl@x.org"]);
        ids[2] = server.with_account_mut(server.account_id(), |account| {
            account.seed_principal(Principal::new("BOB@x.org").with_email("mallory@y.org"))
        });

        let found = search(&link_to(&server), "bob@x.org").unwrap();

        let PrincipalSearch::Found(principals) = found else {
            panic!("the directory is complete: {found:?}");
        };
        let found: Vec<Id> = principals.into_iter().filter_map(|p| p.id).collect();
        assert_eq!(found, ids);
    }

    /// The ids of the people that [`search`] finds for `text`, and whether the list is complete.
    fn search_ids(link: &AccountLink, text: &str) -> (Vec<Id>, bool) {
        let (principals, all) = match search(link, text).unwrap() {
            PrincipalSearch::Found(principals) => (principals, true),
            PrincipalSearch::FoundPart(principals) => (principals, false),
            PrincipalSearch::QueryRefused => panic!("the mock answers the query"),
        };
        let mut ids: Vec<Id> = principals.into_iter().filter_map(|p| p.id).collect();
        ids.sort();
        (ids, all)
    }

    #[test]
    fn search_for_an_address_finds_a_person_whom_only_the_description_matches() {
        let server = MockServer::builder().query_page_size(2).start();
        let mut ids = seed(&server, &["anna@x.org", "bob@x.org"]);
        ids.push(server.with_account_mut(server.account_id(), |account| {
            let carl = Principal::new("Carl").with_email("carl@y.org");
            account.seed_principal(carl.with_description("Also at carl@x.org"))
        }));
        ids.sort();

        assert_eq!(search_ids(&link_to(&server), "@x.org"), (ids, true));
    }

    #[test]
    fn search_for_a_part_of_an_address_finds_the_other_spelling_of_the_domain() {
        let server = MockServer::builder().start();
        let ids = seed(
            &server,
            &[
                "ANNA@xn--bcher-kva.example",
                "bert@b\u{fc}cher.example",
                "carl@x.org",
            ],
        );
        let link = link_to(&server);

        for typed in ["anna@b\u{fc}cher", "Anna@bu\u{308}cher.ex", "@B\u{dc}CHER"] {
            let (found, all) = search_ids(&link, typed);
            assert!(found.contains(&ids[0]) && all, "{typed}: {found:?}");
        }
        for typed in ["BERT@xn--bcher-kva", "@xn--bcher-kva.example"] {
            let (found, all) = search_ids(&link, typed);
            assert!(found.contains(&ids[1]) && all, "{typed}: {found:?}");
        }
        assert_eq!(search_ids(&link, "@b\u{fc}ch").0.len(), 2);
    }

    #[test]
    fn address_queries_adds_only_other_spellings() {
        assert_eq!(
            super::address_queries("bob@example.com"),
            vec!["bob@example.com"]
        );
        assert_eq!(
            super::address_queries("Bob@Example.COM"),
            vec!["Bob@Example.COM"]
        );
        assert_eq!(
            super::address_queries("anna@bücher.example"),
            vec!["anna@bücher.example", "anna@xn--bcher-kva.example"]
        );
        assert_eq!(
            super::address_queries("anna@xn--bcher-kva.example"),
            vec!["anna@xn--bcher-kva.example", "anna@bücher.example"]
        );
        assert_eq!(
            super::address_queries("anna@BÜCHER.example"),
            vec![
                "anna@BÜCHER.example",
                "anna@xn--bcher-kva.example",
                "anna@bücher.example"
            ]
        );
        assert_eq!(
            super::address_queries("bo\u{308}b@bu\u{308}cher.example"),
            vec![
                "bo\u{308}b@bu\u{308}cher.example",
                "b\u{f6}b@b\u{fc}cher.example",
                "b\u{f6}b@xn--bcher-kva.example"
            ]
        );
        assert_eq!(super::address_queries("anna@"), vec!["anna@"]);
        assert_eq!(
            super::address_queries("anna@xn--invalid---"),
            vec!["anna@xn--invalid---"]
        );
        assert_eq!(super::address_queries("anna@xn--!"), vec!["anna@xn--!"]);
    }
}
