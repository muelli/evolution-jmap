// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for the fan-out: the changes that one authenticated login makes to the
// children of a collection. The tests use real `ESource`s and a real `jmap-mockd`.
//
// A trait holds the five `ECollectionBackend` methods of the fan-out, so the
// collection here is a test double. All other parts are real:
//
// - `e_source_new_with_uid` makes the sources, as EDS does for a keyfile source.
// - The real backend function `apply` writes the settings.
// - `resource_id_of`, which the `dup_resource_id` vfunc also uses, reads the
//   resource ids.
// - The collections come from a running mock server.
//
// Only the part that needs a session bus is a test double.

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_CALENDAR,
    E_SOURCE_EXTENSION_MAIL_IDENTITY, E_SOURCE_EXTENSION_MAIL_SUBMISSION,
    E_SOURCE_EXTENSION_MAIL_TRANSPORT, ESource, ESourceAuthentication,
    e_source_authentication_get_host, e_source_authentication_get_port,
    e_source_authentication_get_type, e_source_backend_set_backend_name, e_source_get_display_name,
    e_source_get_extension, e_source_has_extension, e_source_mail_identity_dup_aliases,
    e_source_mail_identity_get_type, e_source_mail_identity_set_address,
    e_source_mail_submission_get_type, e_source_mail_submission_set_transport_uid,
    e_source_mail_transport_get_type, e_source_new_with_uid, e_source_selectable_dup_color,
    e_source_selectable_set_color, e_source_set_display_name,
};
use glib_sys::GFALSE;
use gobject_sys::{GObject, g_object_ref, g_object_unref};
use jmap_backend_collection::authenticate::Login;
use jmap_backend_collection::collection_source::Server;
use jmap_backend_collection::fan_out::{Adopted, Populated, adopt, apply_fanout, fan_out};
use jmap_backend_collection::follow_push::Watch;
use jmap_backend_collection::resource_id::resource_id_of;
use jmap_backend_core::marshal::take_string;
use jmap_backend_core::source::ConnectTarget;
use jmap_client::Credentials;
use jmap_collection_sync::child_source::{Connection, EXTENSION_AUTHENTICATION};
use jmap_collection_sync::{
    ChildKind, CollectionLayout, Fanout, Parts, Resource, ServiceAccount, Setting,
};
use jmap_mock::{AccountState, DEFAULT_ACCOUNT_ID, MockServer, ServerState};
use jmap_proto::Id;

mod common;
use common::{with_timeout, with_timeout_duration};

static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A live `ESource` with the one reference that `e_source_new_with_uid` gives.
struct Source(*mut ESource);

impl Source {
    fn new(uid: &str) -> Self {
        let uid = CString::new(uid).expect("no NUL in a test uid");
        let mut error = ptr::null_mut();
        // SAFETY: a NUL-terminated uid, the default main context and a GError
        // out-parameter are the documented arguments.
        let source = unsafe { e_source_new_with_uid(uid.as_ptr(), ptr::null_mut(), &mut error) };
        assert!(!source.is_null(), "e_source_new_with_uid failed");
        Self(source)
    }

    /// A new reference. The two `ECollectionBackend` getters of the trait give
    /// one, and the fan-out consumes it.
    fn dup(&self) -> *mut ESource {
        // SAFETY: a live GObject this test holds a reference to.
        unsafe { g_object_ref(self.0.cast()) }.cast()
    }

    /// The GObject reference count. A test asserts it, so that a reference that
    /// `adopt` does not release, or releases twice, causes a failure.
    fn ref_count(&self) -> u32 {
        // SAFETY: a live GObject. `ref_count` is a field of the instance struct.
        unsafe { (*self.0.cast::<GObject>()).ref_count }
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // SAFETY: this is the last reference. The call under test consumed each
        // reference that the test gave out.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

/// A test double for the `ECollectionBackend` calls of a fan-out.
#[derive(Default)]
struct Collection {
    /// The existing children of this collection, in the order that
    /// `e_collection_backend_list_*_sources` gives.
    existing: Vec<Source>,
    /// Resource ids that `new_child` takes from the cache of previous sessions,
    /// not creates. These children are not new, so `populate` already exported
    /// them.
    cached: Vec<(String, Source)>,
    /// Resource ids for which `new_child` returns NULL.
    refused: Vec<String>,
    /// Each created child, in order.
    created: RefCell<Vec<(String, Source)>>,
    /// Each child given to `e_source_registry_server_add_source`.
    published: RefCell<Vec<*mut ESource>>,
    /// The trait methods in call order, so that the tests can assert the order.
    calls: RefCell<Vec<&'static str>>,
    /// Each `set_remote_deletable` call, by the resource id of its child. The
    /// double records the calls and does not set the `ESource` property. These
    /// fixtures are plain sources, not the `EServerSideSource`s that
    /// `e_server_side_source_set_remote_deletable` needs.
    remote_deletable: RefCell<Vec<(String, bool)>>,
    /// The colours of the calendars, task lists and memo lists of other
    /// accounts, as the registry has them.
    other_colors: Vec<String>,
    /// The watch of each `follow` call, and the order of that call.
    followed: RefCell<Vec<Watch>>,
    /// The number of local creates and deletes of a collection so far.
    local_changes: Cell<u64>,
    /// The mail sources of the account.
    mail: Vec<Source>,
    /// When true, a local create starts while the fan-out lists the children.
    create_while_listing: bool,
}

impl Collection {
    fn refusing(resource_id: &str) -> Self {
        Self {
            refused: vec![resource_id.to_owned()],
            ..Self::default()
        }
    }

    /// The resource ids of the children it created, in order.
    fn created_ids(&self) -> Vec<String> {
        self.created
            .borrow()
            .iter()
            .map(|(resource_id, _)| resource_id.clone())
            .collect()
    }

    /// The resource ids of the children it exported.
    fn published_ids(&self) -> Vec<String> {
        self.published
            .borrow()
            .iter()
            .map(|source| {
                // SAFETY: this collection still holds a reference to each
                // published pointer.
                unsafe { resource_id_of(*source) }
                    .expect("a child was exported with no resource id on it")
            })
            .collect()
    }

    /// The created source for `resource_id`, so that a test can read its
    /// properties.
    fn child(&self, resource_id: &str) -> *mut ESource {
        self.created
            .borrow()
            .iter()
            .find(|(id, _)| id == resource_id)
            .map(|(_, source)| source.0)
            .unwrap_or_else(|| panic!("no child was created for {resource_id}"))
    }

    /// The last `deletable` argument of `set_remote_deletable` for
    /// `resource_id`, or `None` if there was no call for it.
    fn remote_deletable_of(&self, resource_id: &str) -> Option<bool> {
        self.remote_deletable
            .borrow()
            .iter()
            .rev()
            .find(|(id, _)| id == resource_id)
            .map(|(_, deletable)| *deletable)
    }
}

// SAFETY: each returned pointer is a valid `ESource` with its own reference,
// from `g_object_ref` immediately before the return.
unsafe impl jmap_backend_collection::fan_out::Collection for Collection {
    fn new_child(&self, resource_id: &str) -> *mut ESource {
        self.calls.borrow_mut().push("new_child");

        if self.refused.iter().any(|id| id == resource_id) {
            return ptr::null_mut();
        }
        if let Some((_, cached)) = self.cached.iter().find(|(id, _)| id == resource_id) {
            return cached.dup();
        }
        // EDS finds an exported child in the registry and gives it again.
        if let Some(exported) =
            self.created.borrow().iter().find(|(id, source)| {
                id == resource_id && self.published.borrow().contains(&source.0)
            })
        {
            return exported.1.dup();
        }

        let source = Source::new(&format!("jmap-{resource_id}"));
        let handed_out = source.dup();
        self.created
            .borrow_mut()
            .push((resource_id.to_owned(), source));
        handed_out
    }

    fn is_new_child(&self, child: *mut ESource) -> bool {
        // The EDS rule: a source that this populate created is new. A source
        // from the cache of previous sessions is not new.
        self.created
            .borrow()
            .iter()
            .any(|(_, source)| source.0 == child)
    }

    fn is_exported(&self, child: *mut ESource) -> bool {
        // The registry has each child that `publish` received.
        self.published.borrow().contains(&child)
    }

    fn publish(&self, child: *mut ESource) {
        self.calls.borrow_mut().push("publish");
        self.published.borrow_mut().push(child);
    }

    fn existing_children(&self) -> Vec<*mut ESource> {
        self.calls.borrow_mut().push("existing_children");
        if self.create_while_listing {
            self.local_changes.set(self.local_changes.get() + 1);
        }
        self.existing.iter().map(Source::dup).collect()
    }

    fn mail_sources(&self) -> Vec<*mut ESource> {
        self.mail.iter().map(Source::dup).collect()
    }

    fn used_colors(&self) -> Vec<String> {
        // The registry also holds each child that this fan-out exported.
        let published = self.published.borrow();
        let mut used = self.other_colors.clone();
        // SAFETY: this collection still holds a reference to each published child.
        used.extend(
            published
                .iter()
                .filter_map(|child| unsafe { calendar_color(*child) }),
        );
        used
    }

    fn set_remote_deletable(&self, child: *mut ESource, deletable: bool) {
        self.calls.borrow_mut().push("set_remote_deletable");
        // SAFETY: each source here comes from `new_child`, a previous
        // `existing_children` or the cache, and is alive for this call.
        // `unwrap_or_default` is necessary because a test that gives `adopt` no
        // settings writes no identity, and this call still occurs.
        let resource_id = unsafe { resource_id_of(child) }.unwrap_or_default();
        self.remote_deletable
            .borrow_mut()
            .push((resource_id, deletable));
    }

    fn local_change_mark(&self) -> u64 {
        self.local_changes.get()
    }

    fn local_change_since(&self, mark: u64) -> bool {
        self.local_changes.get() != mark
    }

    fn follow(&self, client: jmap_client::Client, watch: Watch) {
        self.calls.borrow_mut().push("follow");
        drop(client);
        self.followed.borrow_mut().push(watch);
    }
}

/// The server that the account names. This is intentionally not the address of
/// the mock. The children must get the connection from the collection source,
/// and different strings let a test see if discovery supplied the URL instead.
fn connection() -> Connection {
    Connection {
        host: "jmap.example.com".to_owned(),
        port: Some(8443),
        user: Some("vera@example.com".to_owned()),
        auth_method: Some("plain/password".to_owned()),
        secure: true,
    }
}

fn account() -> ServiceAccount {
    ServiceAccount {
        id: Id::new(DEFAULT_ACCOUNT_ID),
        name: "Vera Vibes".to_owned(),
        read_only: false,
    }
}

fn resource(id: &str) -> Resource {
    Resource {
        id: Id::new(id),
        name: format!("Collection {id}"),
        is_default: false,
        color: None,
        writable: None,
        deletable: None,
        shareable: None,
    }
}

/// A login with both collection kinds. The parts filter the vectors as
/// [`Fanout::discover`] does.
fn fanout(parts: Parts, address_books: &[&str], calendars: &[&str]) -> Fanout {
    Fanout {
        shared: Vec::new(),
        parts,
        layout: CollectionLayout {
            mail: None,
            contacts: Some(account()),
            calendars: Some(account()),
        },
        address_books: address_books
            .iter()
            .copied()
            .filter(|_| parts.contacts)
            .map(resource)
            .collect(),
        calendars: calendars
            .iter()
            .copied()
            .filter(|_| parts.calendars)
            .map(resource)
            .collect(),
    }
}

/// A child source in the state that a populate gives it.
fn written_child(kind: ChildKind, collection: &str) -> Source {
    let resource_id = kind.resource_id(&Id::new(collection));
    let source = Source::new(&format!("jmap-{resource_id}"));
    let child = jmap_collection_sync::Child {
        resource_id,
        kind,
        display_name: format!("Collection {collection}"),
        account_id: Id::new(DEFAULT_ACCOUNT_ID),
        collection_id: Id::new(collection),
        is_default: false,
        color: None,
        read_only: false,
        remote_deletable: true,
        shareable: true,
    };
    // SAFETY: a live source that this process owns.
    unsafe {
        jmap_backend_collection::child_source::apply(source.0, &child.settings(&connection()))
    }
    .expect("a child this backend wrote");
    source
}

fn login(origin: &str, parts: Parts) -> Login {
    Login {
        server: Server {
            target: ConnectTarget::Origin(origin.to_owned()),
            connection: connection(),
            rebase_urls: false,
        },
        parts,
        credentials: Credentials::none(),
    }
}

/// Runs `f` on the default account of the mock.
fn with_account(server: &MockServer, f: impl FnOnce(&mut AccountState)) {
    let state = server.state();
    let mut state: std::sync::MutexGuard<'_, ServerState> =
        state.lock().expect("the mock server thread is alive");
    let id = Id::new(DEFAULT_ACCOUNT_ID);
    f(state.account_mut(&id).expect("the default account"));
}

/// The `[Authentication]` host and port of a child.
fn host_and_port(source: *mut ESource) -> (Option<String>, u16) {
    // SAFETY: no arguments, and the type system initialises itself.
    unsafe { e_source_authentication_get_type() };
    assert!(
        // SAFETY: a live source, and a header constant.
        unsafe { e_source_has_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr()) }
            != GFALSE,
        "a child with no [Authentication] reaches no server"
    );
    // SAFETY: the extension is present, and the source owns it.
    unsafe {
        let auth: *mut ESourceAuthentication =
            e_source_get_extension(source, E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr()).cast();
        (
            jmap_backend_core::marshal::read_string(e_source_authentication_get_host(auth)),
            e_source_authentication_get_port(auth),
        )
    }
}

/// The colour of the calendar extension, or `None` without that extension.
///
/// # Safety
///
/// `source` must be a live `ESource`.
unsafe fn calendar_color(source: *mut ESource) -> Option<String> {
    // SAFETY: a live source; the extension is owned by the source.
    unsafe {
        if e_source_has_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr()) == GFALSE {
            return None;
        }
        let selectable = e_source_get_extension(source, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        let color = e_source_selectable_dup_color(selectable.cast());
        let value = jmap_backend_core::marshal::read_string(color);
        glib_sys::g_free(color.cast());
        value
    }
}

fn calendar_fanout(calendars: Vec<Resource>) -> Fanout {
    Fanout {
        shared: Vec::new(),
        parts: Parts::ALL,
        layout: CollectionLayout {
            mail: None,
            contacts: None,
            calendars: Some(account()),
        },
        address_books: Vec::new(),
        calendars,
    }
}

#[test]
fn a_new_calendar_without_a_server_colour_gets_the_first_free_palette_colour() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection {
        other_colors: vec!["#62a0ea".to_owned(), "#1C71D8".to_owned()],
        ..Collection::default()
    };
    let calendars = vec![resource("c1"), resource("c2")];
    // SAFETY: the collection satisfies the trait's contract.
    let report = unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(calendars),
            &connection(),
            false,
        )
    };
    assert_eq!(report.children.len(), 2, "{report:?}");

    let colors: Vec<_> = report
        .children
        .iter()
        // SAFETY: the collection holds each created child.
        .map(|id| unsafe { calendar_color(collection.child(id)) })
        .collect();
    assert_eq!(
        colors,
        vec![Some("#57e389".to_owned()), Some("#2ec27e".to_owned())],
        "each new calendar takes the next colour that no other calendar uses"
    );
}

#[test]
fn a_calendar_without_a_server_colour_keeps_its_first_local_colour_as_the_known_one() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection::default();
    let populate = || {
        // SAFETY: the collection satisfies the trait's contract.
        let report = unsafe {
            apply_fanout(
                &collection,
                &calendar_fanout(vec![resource("c1")]),
                &connection(),
                false,
            )
        };
        collection.child(&report.children[0])
    };
    let child = populate();
    // SAFETY: the collection holds the created child.
    let picked = unsafe { calendar_color(child) };
    assert!(picked.is_some());
    // SAFETY: as above.
    assert_eq!(unsafe { jmap_config::server_color::read(child) }, picked);

    // SAFETY: as above. The user changes the colour, and the next fan-out runs.
    unsafe {
        let selectable = e_source_get_extension(child, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(selectable.cast(), c"#33d17a".as_ptr());
    }
    let child = populate();
    // SAFETY: as above.
    unsafe {
        assert_eq!(calendar_color(child).as_deref(), Some("#33d17a"));
        assert_eq!(jmap_config::server_color::read(child), picked);
    }
}

#[test]
fn a_server_colour_wins_over_the_local_pick() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection::default();
    let mut calendar = resource("c1");
    calendar.color = Some("#ff8800".to_owned());
    // SAFETY: the collection satisfies the trait's contract.
    let report = unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![calendar]),
            &connection(),
            false,
        )
    };
    let child = collection.child(&report.children[0]);
    // SAFETY: the collection holds the created child.
    assert_eq!(unsafe { calendar_color(child) }.as_deref(), Some("#ff8800"));
}

#[test]
fn a_second_fan_out_with_no_forget_between_gives_an_exported_calendar_no_second_colour() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // EDS forgets its new sources only before an idle populate. The populate
    // after an account edit is direct, so the second fan-out still sees the
    // child of the first one as new.
    let collection = Collection::default();
    let fanout = calendar_fanout(vec![resource("c1")]);
    // SAFETY: the collection satisfies the trait's contract.
    let first = unsafe { apply_fanout(&collection, &fanout, &connection(), false) };
    let child = collection.child(&first.children[0]);
    // SAFETY: the collection holds the created child.
    let picked = unsafe { calendar_color(child) };
    assert!(picked.is_some(), "the first fan-out gives a colour");

    // SAFETY: as above.
    unsafe { apply_fanout(&collection, &fanout, &connection(), false) };

    // SAFETY: as above.
    assert_eq!(
        unsafe { calendar_color(child) },
        picked,
        "an exported calendar keeps the colour of its first fan-out"
    );
    assert_eq!(
        collection.published_ids(),
        first.children,
        "an exported calendar is not exported a second time"
    );
}

#[test]
fn a_calendar_from_the_cache_keeps_its_colour() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cached = written_child(ChildKind::Calendar, "c1");
    // SAFETY: a live source with a calendar extension.
    unsafe {
        let selectable = e_source_get_extension(cached.0, E_SOURCE_EXTENSION_CALENDAR.as_ptr());
        e_source_selectable_set_color(selectable.cast(), c"#c061cb".as_ptr());
    }
    let resource_id = ChildKind::Calendar.resource_id(&Id::new("c1"));
    let collection = Collection {
        cached: vec![(resource_id.clone(), cached)],
        other_colors: vec!["#62a0ea".to_owned()],
        ..Collection::default()
    };
    // SAFETY: the collection satisfies the trait's contract.
    unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![resource("c1")]),
            &connection(),
            false,
        )
    };
    let child = &collection.cached[0].1;
    // SAFETY: a live source this test holds.
    assert_eq!(
        unsafe { calendar_color(child.0) }.as_deref(),
        Some("#c061cb"),
        "the colour of a calendar from an earlier session is the user's choice"
    );
}

#[test]
fn an_address_book_gets_no_colour() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection::default();
    // SAFETY: the collection satisfies the trait's contract.
    let report = unsafe {
        apply_fanout(
            &collection,
            &fanout_of(vec![resource("b1")]),
            &connection(),
            false,
        )
    };
    let child = collection.child(&report.children[0]);
    // SAFETY: the collection holds the created child.
    assert_eq!(unsafe { calendar_color(child) }, None);
}

fn display_name(source: *mut ESource) -> Option<String> {
    // SAFETY: a live source. The source owns the name that it returns.
    unsafe { jmap_backend_core::marshal::read_string(e_source_get_display_name(source)) }
}

/// Sets the display name of `source`, as the calendar properties dialog of
/// Evolution does.
fn rename(source: *mut ESource, name: &str) {
    let name = CString::new(name).expect("no NUL in a test name");
    // SAFETY: a live source, and the setter copies the string.
    unsafe { e_source_set_display_name(source, name.as_ptr()) };
}

fn named(id: &str, name: &str) -> Resource {
    Resource {
        name: name.to_owned(),
        ..resource(id)
    }
}

#[test]
fn a_name_that_the_user_gave_a_calendar_stays_after_the_next_fan_out() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection::default();
    // SAFETY: the collection satisfies the trait's contract.
    let first = unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![named("c1", "Personal")]),
            &connection(),
            false,
        )
    };
    let child = collection.child(&first.children[0]);
    assert_eq!(display_name(child).as_deref(), Some("Personal"));

    // The account lets the user rename a child. No server call sends the name.
    rename(child, "Family");
    // SAFETY: as above.
    unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![named("c1", "Personal")]),
            &connection(),
            false,
        )
    };
    assert_eq!(
        display_name(child).as_deref(),
        Some("Family"),
        "a fan-out wrote the server name over the name of the user"
    );

    // A rename by another client also does not replace the name of the user.
    // SAFETY: as above.
    unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![named("c1", "Home")]),
            &connection(),
            false,
        )
    };
    assert_eq!(display_name(child).as_deref(), Some("Family"));
}

#[test]
fn a_calendar_that_the_user_did_not_rename_takes_the_new_server_name() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let collection = Collection::default();
    // SAFETY: the collection satisfies the trait's contract.
    let first = unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![named("c1", "Personal")]),
            &connection(),
            false,
        )
    };
    let child = collection.child(&first.children[0]);
    // SAFETY: as above.
    unsafe {
        apply_fanout(
            &collection,
            &calendar_fanout(vec![named("c1", "Home")]),
            &connection(),
            false,
        )
    };
    assert_eq!(display_name(child).as_deref(), Some("Home"));
}

#[test]
fn a_name_that_the_user_gave_an_address_book_from_the_cache_stays() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let resource_id = ChildKind::AddressBook.resource_id(&Id::new("b1"));
    let collection = Collection {
        cached: vec![(resource_id, written_child(ChildKind::AddressBook, "b1"))],
        ..Collection::default()
    };
    let fanout = fanout_of(vec![named("b1", "Friends")]);
    // SAFETY: the collection satisfies the trait's contract.
    unsafe { apply_fanout(&collection, &fanout, &connection(), false) };
    let child = collection.cached[0].1.0;
    assert_eq!(display_name(child).as_deref(), Some("Friends"));

    rename(child, "Old friends");
    // SAFETY: as above.
    unsafe { apply_fanout(&collection, &fanout, &connection(), false) };
    assert_eq!(display_name(child).as_deref(), Some("Old friends"));
}

#[test]
fn a_fan_out_gives_its_client_to_the_push_follower_after_the_children() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The list of collections follows push only when each successful
        // fan-out hands over its client. It does so last: a push can then only
        // start a new fan-out, never interrupt this one.
        let server = MockServer::builder().start();
        with_account(&server, |account| {
            account.seed_calendar("Work", true);
        });

        let collection = Collection::default();
        // SAFETY: the collection satisfies the trait's contract.
        unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
            .expect("the mock answers every listing the fan-out sends");

        let followed = collection.followed.borrow();
        assert_eq!(followed.len(), 1, "one fan-out, one hand-over");
        assert_eq!(followed[0].accounts, vec![Id::new(DEFAULT_ACCOUNT_ID)]);
        assert_eq!(followed[0].types, vec!["AddressBook", "Calendar"]);
        assert_eq!(collection.calls.borrow().last(), Some(&"follow"));
    });
}

/// The identity and the transport of a mail account at vera@example.com.
fn mail_account() -> Vec<Source> {
    let (identity, transport) = (Source::new("mail-identity"), Source::new("mail-transport"));
    // SAFETY: live sources, registered extension types, and setters that copy
    // their NUL-terminated strings.
    unsafe {
        e_source_mail_identity_get_type();
        e_source_mail_submission_get_type();
        e_source_mail_transport_get_type();
        e_source_backend_set_backend_name(
            e_source_get_extension(transport.0, E_SOURCE_EXTENSION_MAIL_TRANSPORT.as_ptr()).cast(),
            c"jmap".as_ptr(),
        );
        e_source_mail_submission_set_transport_uid(
            e_source_get_extension(identity.0, E_SOURCE_EXTENSION_MAIL_SUBMISSION.as_ptr()).cast(),
            c"mail-transport".as_ptr(),
        );
        e_source_mail_identity_set_address(
            e_source_get_extension(identity.0, E_SOURCE_EXTENSION_MAIL_IDENTITY.as_ptr()).cast(),
            c"vera@example.com".as_ptr(),
        );
    }
    vec![identity, transport]
}

/// The alias list after a fan-out against a server with one more identity.
fn aliases_after_a_fan_out(parts: Parts) -> Option<String> {
    let server = MockServer::builder().start();
    with_account(&server, |account| {
        account.seed_identity("Sales", "sales@example.com");
    });
    let collection = Collection {
        mail: mail_account(),
        ..Collection::default()
    };
    // EDS holds a reference until it emits `changed`.
    let references = collection.mail[0].ref_count();
    // SAFETY: the collection satisfies the trait's contract.
    unsafe { fan_out(&collection, &login(server.origin(), parts)) }.expect("the mock answers");
    assert_eq!(
        collection.mail[0].ref_count(),
        references,
        "the fan-out kept a source"
    );
    // SAFETY: a live source with the extension. The result is `(transfer full)`.
    unsafe {
        take_string(e_source_mail_identity_dup_aliases(
            e_source_get_extension(
                collection.mail[0].0,
                E_SOURCE_EXTENSION_MAIL_IDENTITY.as_ptr(),
            )
            .cast(),
        ))
    }
}

#[test]
fn a_fan_out_adds_the_identities_of_the_server_to_the_aliases() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        let aliases = aliases_after_a_fan_out(Parts::ALL).expect("no alias was added");
        assert!(aliases.contains("Sales <sales@example.com>"), "{aliases}");
    });
}

#[test]
fn a_fan_out_with_mail_switched_off_leaves_the_aliases() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        let parts = Parts {
            mail: false,
            ..Parts::ALL
        };
        assert_eq!(aliases_after_a_fan_out(parts), None);
    });
}

#[test]
fn every_collection_the_login_holds_becomes_a_child_of_the_collection() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The full fan-out: after one login, each address book and calendar from
        // the server is a child source with the server of the account.
        let server = MockServer::builder().start();
        with_account(&server, |account| {
            account.seed_address_book("Personal", true);
            account.seed_address_book("Shared", false);
            account.seed_calendar("Work", true);
        });

        let collection = Collection::default();
        // SAFETY: the collection satisfies the trait's contract.
        let report = unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
            .expect("the mock answers every listing the fan-out sends");

        assert_eq!(report.children.len(), 3, "{report:?}");
        assert_eq!(collection.created_ids(), report.children);
        assert_eq!(
            collection.published_ids(),
            report.children,
            "a child that is created and not exported is a child Evolution cannot see"
        );
        assert_eq!(
            report,
            Populated {
                children: report.children.clone(),
                ..Populated::default()
            },
            "nothing failed, so nothing is reported as having failed"
        );
    });
}

#[test]
fn every_child_reads_back_under_the_resource_id_it_was_created_under() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // EDS needs this pairing. For each child, `dup_resource_id` must return
        // the string that the fan-out gave to `e_collection_backend_new_child`.
        // If not, EDS deletes the cache of the child.
        let server = MockServer::builder().start();
        with_account(&server, |account| {
            account.seed_address_book("Personal", true);
            account.seed_calendar("Work", true);
        });

        let collection = Collection::default();
        // SAFETY: as above.
        let report = unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
            .expect("the mock answers every listing the fan-out sends");

        assert_eq!(report.children.len(), 2, "{report:?}");
        for resource_id in &report.children {
            let source = collection.child(resource_id);
            assert_eq!(
                // SAFETY: a source this collection still holds a reference to.
                unsafe { resource_id_of(source) }.as_deref(),
                Some(resource_id.as_str()),
            );
        }
    });
}

#[test]
fn each_child_is_written_with_the_server_the_account_names() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The children get the connection from the collection `ESource`, not
        // from the discovery URL. The origin comes from the same read. Otherwise
        // a child could get contacts from a server that the account does not name.
        let server = MockServer::builder().start();
        with_account(&server, |account| {
            account.seed_address_book("Personal", true);
        });

        let collection = Collection::default();
        // SAFETY: as above.
        let report = unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
            .expect("the mock answers every listing the fan-out sends");

        let source = collection.child(&report.children[0]);
        assert_eq!(
            host_and_port(source),
            (Some("jmap.example.com".to_owned()), 8443)
        );
        assert_eq!(
            display_name(source).as_deref(),
            Some("Personal"),
            "the sidebar row is named the way the server names the collection"
        );
    });
}

#[test]
fn a_child_carries_the_accounts_rebase_opt_in_and_keeps_it_in_step() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // ROADMAP item 179(c): without this, the child's own later connect
        // resolves the real host a tunnelled account's `[JMAP Rebase]`
        // opt-in exists to hide.
        let resource_id = ChildKind::AddressBook.resource_id(&Id::new("AB1"));

        let collection = Collection::default();
        // SAFETY: as above.
        unsafe { adopt(&collection, &resource_id, &[], true, true) };
        let source = collection.child(&resource_id);
        assert!(
            // SAFETY: a source this collection still holds a reference to.
            unsafe { jmap_backend_core::rebase::rebase_urls(source) },
            "a newly created child must carry the account's own opt-in"
        );

        // `adopt` also runs on each rediscovery of an existing child (see
        // `a_rediscovery_with_changed_rights_updates_remote_deletable_on_the_
        // existing_child` above). The account's own opt-in must follow the
        // same rule: a cached child already rebased is not stuck with that
        // value once the account turns the opt-in off.
        let previously_rebased = Source::new("jmap-cached-rebase");
        // SAFETY: a fresh source this test holds the only reference to.
        unsafe { jmap_backend_core::rebase::write(previously_rebased.0, true) };
        let cached = Collection {
            cached: vec![(resource_id.clone(), previously_rebased)],
            ..Collection::default()
        };
        // SAFETY: as above.
        unsafe { adopt(&cached, &resource_id, &[], true, false) };
        let cached_source = cached.cached[0].1.0;
        assert!(
            // SAFETY: as above.
            !unsafe { jmap_backend_core::rebase::rebase_urls(cached_source) },
            "an existing child must follow the account's opt-in when it changes"
        );
    });
}

/// A fan-out of only the address books of one account. A test can then set the
/// `deletable` field of each `Resource`. `fanout()` always sets `deletable` to
/// `None`.
fn fanout_of(resources: Vec<Resource>) -> Fanout {
    Fanout {
        shared: Vec::new(),
        parts: Parts::ALL,
        layout: CollectionLayout {
            mail: None,
            contacts: Some(account()),
            calendars: None,
        },
        address_books: resources,
        calendars: Vec::new(),
    }
}

#[test]
fn a_childs_may_delete_reaches_set_remote_deletable_and_absence_stays_deletable() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // `myRights.mayDelete` goes to the EDS `remote-deletable` through
        // `Resource::deletable` -> `Child::remote_deletable` ->
        // `Collection::set_remote_deletable`. An absent `myRights` is the usual
        // case, and it must not mean "not deletable".
        let mut locked = resource("AB1");
        locked.deletable = Some(false);
        let collection = Collection::default();

        // SAFETY: as above.
        unsafe {
            apply_fanout(
                &collection,
                &fanout_of(vec![locked, resource("AB2")]),
                &connection(),
                false,
            )
        };

        assert_eq!(
            collection.remote_deletable_of(&ChildKind::AddressBook.resource_id(&Id::new("AB1"))),
            Some(false),
            "myRights said not deletable"
        );
        assert_eq!(
            collection.remote_deletable_of(&ChildKind::AddressBook.resource_id(&Id::new("AB2"))),
            Some(true),
            "absent myRights stays deletable"
        );
    });
}

#[test]
fn a_rediscovery_with_changed_rights_updates_remote_deletable_on_the_existing_child() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // `offer_deletion` in `child_added` runs only once, when a child is
        // first exported. Thus `adopt`, which runs on each fan-out, must apply a
        // change of rights to an existing child.
        let cached_id = ChildKind::AddressBook.resource_id(&Id::new("AB1"));
        let collection = Collection {
            cached: vec![(cached_id.clone(), Source::new("jmap-cached"))],
            ..Collection::default()
        };

        let mut deletable = resource("AB1");
        deletable.deletable = Some(true);
        // SAFETY: as above.
        unsafe {
            apply_fanout(
                &collection,
                &fanout_of(vec![deletable]),
                &connection(),
                false,
            )
        };
        assert_eq!(collection.remote_deletable_of(&cached_id), Some(true));

        let mut now_locked = resource("AB1");
        now_locked.deletable = Some(false);
        // SAFETY: as above.
        unsafe {
            apply_fanout(
                &collection,
                &fanout_of(vec![now_locked]),
                &connection(),
                false,
            )
        };
        assert_eq!(
            collection.remote_deletable_of(&cached_id),
            Some(false),
            "a rights change on an existing child must reach it on rediscovery, \
             not only on the child's first mint"
        );
    });
}

#[test]
fn a_child_created_now_is_exported_and_one_drawn_from_the_cache_is_not() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // `e_collection_backend_new_child` can return a child from the cache of
        // previous sessions. The `populate` that claimed that child exported it.
        // Like the EDS collection backend, this backend exports only new sources.
        // Otherwise `add_source` would occur twice for one source.
        let cached_id = ChildKind::AddressBook.resource_id(&Id::new("AB1"));
        let collection = Collection {
            cached: vec![(cached_id.clone(), Source::new("jmap-cached"))],
            ..Collection::default()
        };

        // SAFETY: as above.
        let report = unsafe {
            apply_fanout(
                &collection,
                &fanout(Parts::ALL, &["AB1", "AB2"], &[]),
                &connection(),
                false,
            )
        };

        assert_eq!(report.children.len(), 2, "both children were written");
        assert_eq!(
            collection.published_ids(),
            [ChildKind::AddressBook.resource_id(&Id::new("AB2"))],
            "only the child this fan-out created is exported"
        );
        assert_eq!(
            // SAFETY: the cached source is alive for the duration of this test.
            unsafe { resource_id_of(collection.cached[0].1.0) }.as_deref(),
            Some(cached_id.as_str()),
            "a cached child is written again, so a collection renamed on the \
             server reaches the sidebar"
        );
    });
}

#[test]
fn nothing_is_exported_before_all_of_it_is_written() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The rule of `child_source`: if a setting cannot be written, the child
        // can be without a necessary property. Without `[Resource] Identity`, EDS
        // deletes the cache. Without `[Authentication] Host`, the child has no
        // server. A child that is not exported has neither problem.
        let collection = Collection::default();
        let unwritable = [
            Setting {
                group: EXTENSION_AUTHENTICATION,
                key: "Host",
                value: "jmap.example.com".to_owned(),
            },
            Setting {
                group: EXTENSION_AUTHENTICATION,
                key: "Port",
                value: "not a port".to_owned(),
            },
        ];

        // SAFETY: as above.
        let adopted = unsafe { adopt(&collection, "addressbook:AB1", &unwritable, true, false) };

        assert!(
            matches!(adopted, Adopted::Abandoned(_)),
            "{adopted:?} is not an abandoned child"
        );
        assert!(
            collection.published.borrow().is_empty(),
            "a half-written child was exported"
        );
    });
}

#[test]
fn adopt_releases_exactly_the_reference_new_child_handed_over() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // `e_collection_backend_new_child` is `(transfer full)`. If `adopt`
        // keeps the reference after it returns, the source leaks. If it releases
        // the reference twice, it frees a source that a different owner holds.
        // That owner is the registry server for a new exported child, or the
        // cache for a cached child.
        //
        // This test writes no settings (`&[]`). One setting creates an EDS
        // extension, and that extension holds its own reference on the source.
        // That reference belongs to EDS, not to `adopt`.
        let cached_id = ChildKind::AddressBook.resource_id(&Id::new("AB1"));
        let new_id = ChildKind::AddressBook.resource_id(&Id::new("AB2"));
        let collection = Collection {
            cached: vec![(cached_id.clone(), Source::new("jmap-cached"))],
            ..Collection::default()
        };

        // SAFETY: the collection satisfies the trait's contract.
        let cached_adopted = unsafe { adopt(&collection, &cached_id, &[], true, false) };
        assert_eq!(cached_adopted, Adopted::Written { published: false });
        let (_, source) = collection
            .cached
            .iter()
            .find(|(id, _)| *id == cached_id)
            .expect("the cached child is still in the fixture");
        assert_eq!(
            source.ref_count(),
            1,
            "a child drawn from the cache kept the reference `new_child` handed over, \
             or lost its own"
        );

        // SAFETY: as above.
        let new_adopted = unsafe { adopt(&collection, &new_id, &[], true, false) };
        assert_eq!(new_adopted, Adopted::Written { published: true });
        let created = collection.created.borrow();
        let (_, source) = created
            .iter()
            .find(|(id, _)| *id == new_id)
            .expect("AB2 was created");
        assert_eq!(
            source.ref_count(),
            1,
            "a newly created, exported child kept the reference `new_child` handed over, \
             or lost its own"
        );
    });
}

#[test]
fn a_resource_id_eds_refuses_costs_that_child_and_no_other() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // `e_collection_backend_new_child` warns and returns NULL when it cannot
        // claim a resource. Then only that child is missing from the sidebar. The
        // fan-out must not stop at the first NULL.
        let refused = ChildKind::AddressBook.resource_id(&Id::new("AB1"));
        let collection = Collection::refusing(&refused);

        // SAFETY: as above.
        let report = unsafe {
            apply_fanout(
                &collection,
                &fanout(Parts::ALL, &["AB1", "AB2"], &["Cal1"]),
                &connection(),
                false,
            )
        };

        assert_eq!(report.uncreated, [refused]);
        assert_eq!(
            report.children,
            [
                ChildKind::AddressBook.resource_id(&Id::new("AB2")),
                ChildKind::Calendar.resource_id(&Id::new("Cal1")),
            ]
        );
    });
}

#[test]
fn the_children_the_login_no_longer_warrants_are_removed() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The removal part of a populate. These sources have no D-Bus object, so
        // EDS refuses the removal. The test checks which children the fan-out
        // tried to remove, as the report shows.
        let collection = Collection {
            existing: vec![
                written_child(ChildKind::AddressBook, "AB2"),
                written_child(ChildKind::AddressBook, "AB1"),
            ],
            ..Collection::default()
        };

        // SAFETY: as above.
        let report = unsafe {
            apply_fanout(
                &collection,
                &fanout(Parts::ALL, &["AB1"], &[]),
                &connection(),
                false,
            )
        };

        let attempted: Vec<&str> = report
            .not_removed
            .iter()
            .map(|failure| failure.resource_id.as_str())
            .collect();
        assert_eq!(
            attempted,
            [ChildKind::AddressBook.resource_id(&Id::new("AB2"))],
            "the child whose collection the server still lists must stay"
        );
    });
}

#[test]
fn a_fan_out_removes_no_child_when_a_local_create_started_after_its_discovery() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The server listing of this fan-out is older than a collection that a
        // local create made. The child of that create is not in the listing,
        // but the fan-out must not remove it. The next fan-out removes what is
        // really obsolete.
        let server = MockServer::builder().start();
        with_account(&server, |account| {
            account.seed_address_book("Personal", true);
        });
        let attempted = |create_while_listing: bool| {
            let collection = Collection {
                existing: vec![written_child(ChildKind::AddressBook, "NEW")],
                create_while_listing,
                ..Collection::default()
            };
            // SAFETY: the collection satisfies the trait's contract.
            let report = unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
                .expect("the mock answers every listing the fan-out sends");
            report
                .not_removed
                .iter()
                .map(|failure| failure.resource_id.clone())
                .collect::<Vec<_>>()
        };

        assert_eq!(
            attempted(false),
            [ChildKind::AddressBook.resource_id(&Id::new("NEW"))],
            "with no local change, a child that the server does not list goes"
        );
        assert_eq!(
            attempted(true),
            Vec::<String>::new(),
            "a child of a local create that the listing cannot know stays"
        );
    });
}

#[test]
fn a_fan_out_adds_no_child_for_a_collection_that_a_local_create_did_not_export_yet() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The refresh timer can start a fan-out after the create made the
        // collection on the server, and before it exported its own source.
        let server = MockServer::builder().start();
        let id = server.with_account_mut(server.account_id(), |account| {
            account.seed_address_book("Personal", true)
        });
        let run = |create_while_listing: bool, existing: Vec<Source>| {
            let collection = Collection {
                existing,
                create_while_listing,
                ..Collection::default()
            };
            // SAFETY: the collection satisfies the trait's contract.
            let report = unsafe { fan_out(&collection, &login(server.origin(), Parts::ALL)) }
                .expect("the mock answers every listing the fan-out sends");
            (report.children, collection.published_ids())
        };
        let resource_id = ChildKind::AddressBook.resource_id(&id);

        let (_, published) = run(false, Vec::new());
        assert_eq!(published, std::slice::from_ref(&resource_id));
        let (written, published) = run(true, Vec::new());
        assert_eq!((written, published), (Vec::new(), Vec::new()));
        let known = vec![written_child(ChildKind::AddressBook, id.as_str())];
        let (written, _) = run(true, known);
        assert_eq!(
            written,
            [resource_id],
            "a child that exists gets its changes"
        );
    });
}

#[test]
fn the_children_a_collection_has_are_listed_before_any_new_one_is_created() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The removal is correct only with this order. A list made after the
        // creation would contain the new children of this fan-out. Only the
        // answer of `Fanout::is_obsolete` would then prevent their removal.
        let collection = Collection::default();

        // SAFETY: as above.
        unsafe {
            apply_fanout(
                &collection,
                &fanout(Parts::ALL, &["AB1"], &[]),
                &connection(),
                false,
            )
        };

        let calls = collection.calls.borrow();
        assert_eq!(
            calls.first(),
            Some(&"existing_children"),
            "the children were listed after something else happened: {calls:?}"
        );
    });
}

#[test]
fn a_part_the_user_switched_off_creates_no_child_and_removes_none() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The dormant case. With contacts disabled, the fan-out does not list
        // address books, so it creates none. It keeps the children of that part,
        // so that the same source with its cache and uid comes back later.
        let collection = Collection {
            existing: vec![written_child(ChildKind::AddressBook, "AB1")],
            ..Collection::default()
        };
        let contacts_off = Parts {
            contacts: false,
            ..Parts::ALL
        };

        // SAFETY: as above.
        let report = unsafe {
            apply_fanout(
                &collection,
                &fanout(contacts_off, &["AB1"], &[]),
                &connection(),
                false,
            )
        };

        assert_eq!(report, Populated::default(), "{report:?}");
        assert!(collection.created_ids().is_empty());
    });
}

#[test]
fn a_login_that_cannot_be_reached_touches_no_child() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    with_timeout(|| {
        // The connection error occurs before the fan-out lists, creates or removes
        // children. Thus a server that is down does not empty the sidebar.
        let collection = Collection {
            existing: vec![written_child(ChildKind::AddressBook, "AB1")],
            ..Collection::default()
        };

        // No service listens on loopback port 1, so the refusal is immediate.
        // SAFETY: as above.
        let failure = unsafe { fan_out(&collection, &login("http://127.0.0.1:1", Parts::ALL)) };

        assert!(
            failure.is_err(),
            "a dead server answered a session document"
        );
        assert!(
            collection.calls.borrow().is_empty(),
            "the collection was touched"
        );
        assert_eq!(
            // SAFETY: the source is alive for the duration of this test.
            unsafe { resource_id_of(collection.existing[0].0) }.as_deref(),
            Some(ChildKind::AddressBook.resource_id(&Id::new("AB1")).as_str()),
            "the child that was there is still there"
        );
    });
}

#[test]
#[should_panic(expected = "test timed out after")]
fn a_blocked_fan_out_test_times_out_and_fails_fast() {
    with_timeout_duration(std::time::Duration::from_millis(50), || {
        std::thread::park();
    });
}
