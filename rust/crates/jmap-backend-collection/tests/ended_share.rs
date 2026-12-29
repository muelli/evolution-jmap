// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// A calendar that another user stops to share, while the cache here has an event
// that is not on the server. The tests use a real backend with a real registry
// server object and a real cache of EDS, against the mock server.

use std::ffi::CString;
use std::ptr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use eds_sys::{
    E_CACHE_IS_OFFLINE, ESource, e_cache_clear_offline_changes, e_cal_cache_new,
    e_cal_cache_put_component, e_cal_component_new_from_string,
    e_collection_backend_freeze_populate, e_server_side_source_get_exported,
    e_server_side_source_set_remote_deletable, e_source_get_remote_deletable,
    e_source_get_removable, e_source_get_uid, e_source_remove_sync,
};
use glib_sys::{GFALSE, g_main_context_iteration};
use gobject_sys::{g_object_ref, g_object_unref, g_type_class_ref};
use jmap_backend_collection::backend::{JmapCollectionBackend, JmapCollectionBackendClass};
use jmap_backend_collection::fan_out::{Adopted, Collection, adopt};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::subclass::register_static;
use jmap_config::ended_share;
use jmap_mock::MockServer;
use jmap_proto::Id;
use jmap_proto::calendars::CalendarRights;

mod common;
use common::with_timeout_duration;
#[path = "common/account.rs"]
mod account;
use account::{Account, port_of, scratch};

const EVENT: &str = "BEGIN:VEVENT\r\nUID:e1\r\nDTSTART:20270101T100000Z\r\nSUMMARY:Standup\r\n\
                     END:VEVENT\r\n";

/// One test at a time: they share the default main context.
fn in_time(test: impl FnOnce() + Send + 'static) {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    with_timeout_duration(Duration::from_secs(30), test);
}

/// The other user shares the calendar "Team".
fn share(server: &MockServer) {
    let state = server.state();
    let mut state = state.lock().expect("the state of the mock");
    let sharer = state.add_account(Id::new("A2"), "bob@example.com");
    sharer.is_personal = false;
    let id = sharer.seed_calendar("Team", true);
    let calendar = sharer.calendars.get_mut(&id).expect("the new calendar");
    calendar.my_rights = Some(CalendarRights::all());
}

fn stop_sharing(server: &MockServer) {
    let state = server.state();
    let mut state = state.lock().expect("the state of the mock");
    state.accounts.remove(&Id::new("A2")).expect("a share");
}

/// Runs what waits in the default main context, as the registry process does.
fn settle() {
    // SAFETY: NULL is the default context.
    while unsafe { g_main_context_iteration(ptr::null_mut(), GFALSE) } != GFALSE {}
}

fn log_in(account: &Account) {
    account.log_in();
    settle();
}

fn team(account: &Account) -> Owned<ESource> {
    account.calendar("bob@example.com: Team")
}

/// Puts an event in the cache of `child`, or tells the cache that all is on the server.
fn unsent_event(child: &Owned<ESource>, waits: bool) {
    // SAFETY: NUL-terminated strings, a live source, and new objects that this code owns.
    unsafe {
        let uid = read_string(e_source_get_uid(child.as_ptr())).expect("a uid");
        let folder = scratch().join("evolution").join("calendar").join(uid);
        std::fs::create_dir_all(&folder).expect("the folder of the cache");
        let file = folder.join("cache.db").into_os_string();
        let file = CString::new(file.into_encoded_bytes()).expect("no NUL");
        let (none, mut error) = (ptr::null_mut(), ptr::null_mut());
        let cache = e_cal_cache_new(file.as_ptr(), none, &mut error);
        assert!(!cache.is_null(), "no cache");
        let done = if waits {
            let text = CString::new(EVENT).expect("no NUL");
            let event = e_cal_component_new_from_string(text.as_ptr());
            let offline = E_CACHE_IS_OFFLINE;
            let done =
                e_cal_cache_put_component(cache, event, ptr::null(), 0, offline, none, &mut error);
            g_object_unref(event.cast());
            done
        } else {
            e_cache_clear_offline_changes(cache.cast(), none, &mut error)
        };
        assert!(
            done != GFALSE && error.is_null(),
            "the cache did not change"
        );
        g_object_unref(cache.cast());
    }
}

/// What Evolution and the user see of a child.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    exported: bool,
    /// "Delete" removes the source on this computer.
    removable: bool,
    /// "Delete" goes to the server.
    remote_deletable: bool,
    marked: bool,
}

fn seen(child: &Owned<ESource>) -> Seen {
    let child = child.as_ptr();
    // SAFETY: a live child of a collection, which is an `EServerSideSource`.
    unsafe {
        Seen {
            exported: e_server_side_source_get_exported(child.cast()) != GFALSE,
            removable: e_source_get_removable(child) != GFALSE,
            remote_deletable: e_source_get_remote_deletable(child) != GFALSE,
            marked: ended_share::read(child).is_some(),
        }
    }
}

const SHARED: Seen = Seen {
    exported: true,
    removable: false,
    remote_deletable: true,
    marked: false,
};
const ENDED: Seen = Seen {
    exported: true,
    removable: true,
    remote_deletable: false,
    marked: true,
};

/// An account with a share that ended while an event waited.
fn ended(uid: &str) -> (MockServer, Account, Owned<ESource>) {
    let server = MockServer::builder().start();
    share(&server);
    let account = Account::new(uid, port_of(&server));
    // A populate also logs in. EDS never runs two logins of one account together.
    // SAFETY: a live backend.
    unsafe { e_collection_backend_freeze_populate(account.backend) };
    log_in(&account);
    let child = team(&account);
    assert_eq!(seen(&child), SHARED);
    unsent_event(&child, true);
    stop_sharing(&server);
    log_in(&account);
    (server, account, child)
}

#[test]
fn an_ended_share_with_an_unsent_event_stays_and_can_be_removed_here() {
    in_time(|| {
        let (server, account, child) = ended("jmap-ended-remove");
        assert_eq!(seen(&child), ENDED);

        let requests = server.api_requests();
        // SAFETY: a live child. This is what EDS does for "Delete" of a removable source.
        let removed =
            unsafe { e_source_remove_sync(child.as_ptr(), ptr::null_mut(), ptr::null_mut()) };
        settle();

        assert_ne!(removed, GFALSE);
        assert!(!seen(&child).exported);
        assert_eq!(server.api_requests(), requests, "a request to the server");
        log_in(&account);
        assert_eq!(account.calendars(), Vec::<String>::new());
    });
}

#[test]
fn a_second_login_keeps_the_time_of_the_mark() {
    in_time(|| {
        let (_server, account, child) = ended("jmap-ended-again");
        // SAFETY: a live source.
        unsafe { ended_share::write(child.as_ptr(), Some(5)) };

        log_in(&account);

        assert_eq!(seen(&child), ENDED);
        // SAFETY: a live source.
        assert_eq!(unsafe { ended_share::read(child.as_ptr()) }, Some(5));
    });
}

#[test]
fn an_ended_share_goes_when_nothing_waits() {
    in_time(|| {
        let (_server, account, child) = ended("jmap-ended-sent");
        unsent_event(&child, false);

        log_in(&account);

        assert!(!seen(&child).exported);
    });
}

/// A collection whose one child exists. EDS gives the same source for its resource id.
///
/// EDS cannot do this for a backend that no factory made, as in [`Account`].
struct OneChild<'a>(&'a Owned<ESource>);

// SAFETY: `new_child` gives a reference of its own. No other method gives a source.
unsafe impl Collection for OneChild<'_> {
    fn new_child(&self, _resource_id: &str) -> *mut ESource {
        // SAFETY: a live source.
        unsafe { g_object_ref(self.0.as_ptr().cast()).cast() }
    }

    fn is_new_child(&self, _child: *mut ESource) -> bool {
        false
    }

    fn is_exported(&self, _child: *mut ESource) -> bool {
        true
    }

    fn publish(&self, _child: *mut ESource) {}

    fn existing_children(&self) -> Vec<*mut ESource> {
        Vec::new()
    }

    fn set_remote_deletable(&self, child: *mut ESource, deletable: bool) {
        // SAFETY: a live child, which is an `EServerSideSource`.
        unsafe { e_server_side_source_set_remote_deletable(child.cast(), deletable.into()) };
    }
}

#[test]
fn a_share_that_returns_is_a_usual_share_again() {
    in_time(|| {
        let (_server, _account, child) = ended("jmap-ended-returns");

        // SAFETY: the methods of `OneChild` obey the contract of `Collection`.
        let adopted = unsafe { adopt(&OneChild(&child), "calendar:A2/CAL1", &[], true, false) };
        settle();

        assert_eq!(adopted, Adopted::Written { published: false });
        assert_eq!(seen(&child), SHARED);
    });
}

/// After a restart of the registry with no network, no login tells that the share ended.
#[test]
fn an_ended_share_can_be_removed_after_a_restart_with_no_login() {
    in_time(|| {
        let (server, account, child) = ended("jmap-ended-restart");
        let port = port_of(&server);
        drop((child, account, server));

        let account = Account::new("jmap-ended-restart", port);
        // SAFETY: a live instance of the type whose class has the vfunc.
        unsafe {
            let class = g_type_class_ref(register_static::<JmapCollectionBackend>())
                .cast::<JmapCollectionBackendClass>();
            let populate = (*class).parent_class.populate.expect("no populate vfunc");
            populate(account.backend);
        }

        assert_eq!(seen(&team(&account)), ENDED);
    });
}
