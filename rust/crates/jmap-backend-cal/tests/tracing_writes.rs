// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Structured tracing tests for `jmap-backend-cal`.
//!
//! Test structured fields on tracing events during calendar operations.

use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CAL_OBJ_MOD_ALL, E_CAL_OPERATION_FLAG_NONE, E_CONFLICT_RESOLUTION_KEEP_LOCAL,
    E_SOURCE_AUTHENTICATION_ACCEPTED, E_SOURCE_AUTHENTICATION_REJECTED,
    E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY, ECalBackendSync, ECalComponent,
    e_cal_backend_sync_create_objects, e_cal_backend_sync_modify_objects,
    e_cal_component_new_from_string, e_cal_meta_backend_info_free,
    e_source_authentication_set_host, e_source_authentication_set_port, e_source_get_extension,
    e_source_security_set_secure,
};
use glib_sys::{
    GError, GFALSE, GSList, GTRUE, g_free, g_slist_free, g_slist_free_full, g_slist_prepend, gchar,
};
use gobject_sys::g_object_unref;
use jmap_backend_cal::connect::{self, open_calendar};
use jmap_backend_cal::ops::{self, Outcome};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::source::OwnedSource;
use jmap_cal_sync::Itip;
use jmap_client::Credentials;
use jmap_mock::MockServer;
use jmap_tracing_capture::capture;
use tracing::Level;

const NEW_EVENT: &str = "BEGIN:VEVENT\r\n\
                         UID:20260810T090000-1234@evolution\r\n\
                         SUMMARY:Standup\r\n\
                         DTSTART:20260810T070000Z\r\n\
                         DURATION:PT30M\r\n\
                         END:VEVENT\r\n";

const WINDOW_START: i64 = 1_788_220_800;
const WINDOW_END: i64 = 1_788_307_200;

fn has(captured: &[(Level, String, String)], level: Level, name: &str, value: &str) -> bool {
    captured
        .iter()
        .any(|(l, n, v)| *l == level && n == name && v == value)
}

mod common;
use common::Fixture;
use common::live::LiveCalBackend;

struct TestSource(OwnedSource);

impl TestSource {
    fn new(origin: &str) -> Self {
        let source = OwnedSource::new("jmap-tracing-cal-source");

        let (host, port) = origin
            .trim_start_matches("http://")
            .split_once(':')
            .expect("the mock origin has a port");
        let host = CString::new(host).unwrap();
        unsafe {
            let auth =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr());
            e_source_authentication_set_host(auth.cast(), host.as_ptr());
            e_source_authentication_set_port(auth.cast(), port.parse().unwrap());
            let sec = e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(sec.cast(), 0);
        }
        Self(source)
    }
}

fn instance(vevent: &str) -> *mut ECalComponent {
    let text = CString::new(vevent).unwrap();
    let component = unsafe { e_cal_component_new_from_string(text.as_ptr()) };
    assert!(!component.is_null(), "the instance did not parse");
    component
}

fn instance_list(components: &[*mut ECalComponent]) -> *mut GSList {
    let mut list = ptr::null_mut();
    for component in components.iter().rev() {
        list = unsafe { g_slist_prepend(list, component.cast()) };
    }
    list
}

unsafe fn drop_instances(list: *mut GSList, components: &[*mut ECalComponent]) {
    unsafe {
        g_slist_free(list);
        for component in components {
            g_object_unref(component.cast());
        }
    }
}

#[test]
fn open_calendar_traces_account_id_and_calendar_id() {
    let fixture = Fixture::start();
    let config = fixture.config();

    let (_, captured) = capture(|| {
        let _ = open_calendar(&config, Credentials::none()).expect("opened");
    });

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in open_calendar, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in open_calendar, got {captured:?}"
    );
}

#[test]
fn list_existing_traces_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let result = unsafe {
            ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error)
        };
        assert_eq!(result, GTRUE);
    });

    unsafe {
        if !sync_tag.is_null() {
            g_free(sync_tag.cast());
        }
        if !objects.is_null() {
            g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in list_existing, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in list_existing, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "state"),
        "expected state field in list_existing, got {captured:?}"
    );
}

#[test]
fn list_existing_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error)
        };
    });

    unsafe {
        if !sync_tag.is_null() {
            g_free(sync_tag.cast());
        }
        if !objects.is_null() {
            g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on list_existing entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id at TRACE on list_existing entry, got {captured:?}"
    );
}

#[test]
fn get_changes_traces_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    // List existing entries to get the state tag under the capture guard.
    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    capture(|| unsafe {
        ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error);
        if !objects.is_null() {
            g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
        }
    });
    assert!(!sync_tag.is_null());

    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();

    let (_, captured) = capture(|| {
        let outcome = unsafe {
            ops::get_changes(
                &sync,
                &|_| None,
                sync_tag,
                GFALSE,
                &mut new_sync_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                &mut error,
            )
        };
        assert!(matches!(outcome, Outcome::Reported));
    });

    unsafe {
        g_free(sync_tag.cast());
        if !new_sync_tag.is_null() {
            g_free(new_sync_tag.cast());
        }
        if !modified.is_null() {
            g_slist_free_full(modified, Some(e_cal_meta_backend_info_free));
        }
        if !removed.is_null() {
            g_slist_free_full(removed, Some(e_cal_meta_backend_info_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in get_changes, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in get_changes, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "last_sync_tag"),
        "expected last_sync_tag in get_changes, got {captured:?}"
    );
}

#[test]
fn get_changes_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let mut sync_tag: *mut gchar = ptr::null_mut();
    let mut objects: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    capture(|| unsafe {
        ops::list_existing(&sync, &|_| None, &mut sync_tag, &mut objects, &mut error);
        if !objects.is_null() {
            g_slist_free_full(objects, Some(e_cal_meta_backend_info_free));
        }
    });
    assert!(!sync_tag.is_null());

    let mut new_sync_tag: *mut gchar = ptr::null_mut();
    let mut repeat = GFALSE;
    let mut created: *mut GSList = ptr::null_mut();
    let mut modified: *mut GSList = ptr::null_mut();
    let mut removed: *mut GSList = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::get_changes(
                &sync,
                &|_| None,
                sync_tag,
                GFALSE,
                &mut new_sync_tag,
                &mut repeat,
                &mut created,
                &mut modified,
                &mut removed,
                &mut error,
            )
        };
    });

    unsafe {
        g_free(sync_tag.cast());
        if !new_sync_tag.is_null() {
            g_free(new_sync_tag.cast());
        }
        if !modified.is_null() {
            g_slist_free_full(modified, Some(e_cal_meta_backend_info_free));
        }
        if !removed.is_null() {
            g_slist_free_full(removed, Some(e_cal_meta_backend_info_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on get_changes entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id at TRACE on get_changes entry, got {captured:?}"
    );
}

#[test]
fn save_load_and_remove_component_trace_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let components = [instance(NEW_EVENT)];
    let list = instance_list(&components);

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured_save) = capture(|| {
        let result = unsafe {
            ops::save_component(
                &sync,
                GFALSE,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                list,
                ptr::null(),
                ptr::null_mut(),
                Itip::Send,
                &mut new_uid,
                &mut extra,
                &mut None,
                &mut None,
                &mut error,
            )
        };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_save,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in save_component, got {captured_save:?}"
    );
    assert!(
        has(
            &captured_save,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in save_component, got {captured_save:?}"
    );
    assert!(
        has(&captured_save, Level::DEBUG, "overwrite_existing", "false"),
        "expected overwrite_existing in save_component, got {captured_save:?}"
    );

    assert!(!new_uid.is_null());
    // SAFETY: the save hands over its extra, a GLib string or NULL.
    unsafe { g_free(extra.cast()) };
    extra = ptr::null_mut();
    let uid_str = unsafe { CStr::from_ptr(new_uid).to_str().unwrap() };

    let mut loaded_component = ptr::null_mut();
    let (_, captured_load) = capture(|| {
        let result = unsafe {
            ops::load_component(
                &sync,
                new_uid,
                ptr::null(),
                &mut loaded_component,
                &mut extra,
                &mut error,
            )
        };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_load,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in load_component, got {captured_load:?}"
    );
    // SAFETY: the load hands over its extra, a GLib string or NULL.
    unsafe { g_free(extra.cast()) };
    assert!(
        has(
            &captured_load,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in load_component, got {captured_load:?}"
    );
    assert!(
        has(&captured_load, Level::DEBUG, "uid", uid_str),
        "expected uid in load_component, got {captured_load:?}"
    );

    let (_, captured_remove) = capture(|| {
        let result =
            unsafe { ops::remove_component(&sync, new_uid, Itip::Send, &mut None, &mut error) };
        assert_eq!(result, GTRUE);
    });

    assert!(
        has(
            &captured_remove,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in remove_component, got {captured_remove:?}"
    );
    assert!(
        has(
            &captured_remove,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in remove_component, got {captured_remove:?}"
    );
    assert!(
        has(&captured_remove, Level::DEBUG, "uid", uid_str),
        "expected uid in remove_component, got {captured_remove:?}"
    );

    unsafe {
        g_free(new_uid.cast());
        if !loaded_component.is_null() {
            jmap_backend_cal::marshal::component_unref(loaded_component);
        }
        drop_instances(list, &components);
    }
}

#[test]
fn connect_from_source_traces_structured_fields() {
    let fixture = Fixture::start();
    let source = TestSource::new(fixture.server.origin());
    let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let sync = unsafe {
            connect::connect(
                source.0.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut auth_result,
                &mut error,
            )
        };
        assert!(sync.is_some());
    });

    assert_eq!(auth_result, E_SOURCE_AUTHENTICATION_ACCEPTED);
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in connect, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in connect, got {captured:?}"
    );
}

#[test]
fn connect_traces_the_account_uid_at_entry() {
    let fixture = Fixture::start();
    let source = TestSource::new(fixture.server.origin());
    let mut auth_result = E_SOURCE_AUTHENTICATION_REJECTED;
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            connect::connect(
                source.0.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                &mut auth_result,
                &mut error,
            )
        };
    });

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            "jmap-tracing-cal-source"
        ),
        "expected the source uid at TRACE on connect_sync entry, got {captured:?}"
    );
}

#[test]
fn save_component_traces_entry_at_trace() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let components = [instance(NEW_EVENT)];
    let list = instance_list(&components);

    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let result = unsafe {
            ops::save_component(
                &sync,
                GFALSE,
                E_CONFLICT_RESOLUTION_KEEP_LOCAL,
                list,
                ptr::null(),
                ptr::null_mut(),
                Itip::Send,
                &mut new_uid,
                &mut extra,
                &mut None,
                &mut None,
                &mut error,
            )
        };
        assert_eq!(result, GTRUE);
    });

    unsafe {
        if !new_uid.is_null() {
            g_free(new_uid.cast());
        }
        if !extra.is_null() {
            g_free(extra.cast());
        }
        drop_instances(list, &components);
    }

    assert!(
        has(
            &captured,
            Level::TRACE,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id at TRACE on save_component entry, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id at TRACE on save_component entry, got {captured:?}"
    );
}

#[test]
fn get_free_busy_traces_structured_fields() {
    let fixture = Fixture::start();
    {
        let state = fixture.server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&fixture.server.account_id()).unwrap();
        account.seed_principal(
            jmap_proto::principals::Principal::new("bob@example.com")
                .with_type("individual")
                .with_email("bob@example.com"),
        );
    }

    let sync = fixture.sync();
    let user_cstr = CString::new("bob@example.com").unwrap();
    let mut user_list = ptr::null_mut();
    user_list = unsafe { g_slist_prepend(user_list, user_cstr.as_ptr() as *mut _) };

    let mut out: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        let outcome = unsafe {
            ops::get_free_busy(
                &sync,
                user_list,
                WINDOW_START,
                WINDOW_END,
                &mut out,
                &mut error,
            )
        };
        assert!(matches!(outcome, ops::FreeBusyOutcome::Reported));
    });

    unsafe {
        g_slist_free(user_list);
        if !out.is_null() {
            g_slist_free_full(out, Some(g_free));
        }
    }

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in get_free_busy, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in get_free_busy, got {captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(lvl, name, _)| *lvl == Level::DEBUG && name == "user_count"),
        "expected user_count in get_free_busy, got {captured:?}"
    );
}

#[test]
fn on_source_changed_traces_structured_fields() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let (_, captured) = capture(|| {
        let outcome = ops::on_source_changed(&sync, Some("#ff00ff"), Some("#62a0ea"));
        assert!(matches!(outcome, ops::ColorOutcome::Pushed(_)));
    });

    assert!(
        has(
            &captured,
            Level::DEBUG,
            "account_id",
            fixture.server.account_id().as_ref()
        ),
        "expected account_id in on_source_changed, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::DEBUG,
            "calendar_id",
            fixture.ours.as_ref()
        ),
        "expected calendar_id in on_source_changed, got {captured:?}"
    );
}

#[test]
fn remove_component_traces_the_uid_at_entry() {
    let fixture = Fixture::start();
    let sync = fixture.sync();

    let uid = CString::new("no-such-component").unwrap();
    let mut error = ptr::null_mut();

    let (_, captured) = capture(|| {
        let _ = unsafe {
            ops::remove_component(&sync, uid.as_ptr(), Itip::Send, &mut None, &mut error)
        };
    });

    unsafe {
        if !error.is_null() {
            glib_sys::g_error_free(error);
        }
    }

    assert!(
        has(&captured, Level::TRACE, "uid", "no-such-component"),
        "expected uid at TRACE on remove_component entry, got {captured:?}"
    );
}

/// Creates `ical` through EDS and returns the uid that EDS keeps it under.
fn create_through_eds(backend: &LiveCalBackend, ical: &str) -> String {
    let c_ical = CString::new(ical).unwrap();
    let mut uids: *mut GSList = ptr::null_mut();
    let mut components: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live backend, a one-node list that points at `c_ical`, and
    // out-parameters that this function frees.
    unsafe {
        let objects = g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast());
        e_cal_backend_sync_create_objects(
            backend.raw.cast::<ECalBackendSync>(),
            ptr::null_mut(),
            ptr::null_mut(),
            objects,
            E_CAL_OPERATION_FLAG_NONE,
            &mut uids,
            &mut components,
            &mut error,
        );
        g_slist_free(objects);
        assert!(error.is_null(), "create_objects_sync failed");
        let uid = read_string((*uids).data.cast::<gchar>()).expect("a uid");
        g_slist_free_full(uids, Some(g_free));
        eds_sys::e_util_free_nullable_object_slist(components);
        uid
    }
}

#[test]
fn create_objects_sync_traces_entry_at_trace() {
    let server = MockServer::builder().start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Work", true)
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();

    let (_, captured) = capture(|| {
        let _ = create_through_eds(&backend, NEW_EVENT);
    });

    assert!(
        has(&captured, Level::TRACE, "context", "create_objects_sync"),
        "expected create_objects_sync vfunc entry trace, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "count", "1"),
        "expected a calobj count of 1 in the create_objects_sync entry trace, got {captured:?}"
    );
}

#[test]
fn modify_objects_sync_traces_entry_at_trace() {
    let server = MockServer::builder().start();
    let calendar = server.with_account_mut(server.account_id(), |account| {
        account.seed_calendar("Work", true)
    });
    let backend = LiveCalBackend::new(&server, &calendar);
    backend.refresh();
    let uid = create_through_eds(&backend, NEW_EVENT);

    let edited = NEW_EVENT.replace("UID:20260810T090000-1234@evolution", &format!("UID:{uid}"));
    let c_ical = CString::new(edited).unwrap();
    let mut old_components: *mut GSList = ptr::null_mut();
    let mut new_components: *mut GSList = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();

    let (_, captured) = capture(|| {
        // SAFETY: a live backend, a one-node list that points at `c_ical`, and
        // out-parameters that this function frees.
        unsafe {
            let objects = g_slist_prepend(ptr::null_mut(), c_ical.as_ptr().cast_mut().cast());
            e_cal_backend_sync_modify_objects(
                backend.raw.cast::<ECalBackendSync>(),
                ptr::null_mut(),
                ptr::null_mut(),
                objects,
                E_CAL_OBJ_MOD_ALL,
                E_CAL_OPERATION_FLAG_NONE,
                &mut old_components,
                &mut new_components,
                &mut error,
            );
            g_slist_free(objects);
        }
    });

    unsafe {
        assert!(error.is_null(), "modify_objects_sync failed");
        eds_sys::e_util_free_nullable_object_slist(old_components);
        eds_sys::e_util_free_nullable_object_slist(new_components);
    }

    assert!(
        has(&captured, Level::TRACE, "context", "modify_objects_sync"),
        "expected modify_objects_sync vfunc entry trace, got {captured:?}"
    );
    assert!(
        has(&captured, Level::TRACE, "count", "1"),
        "expected a calobj count of 1 in the modify_objects_sync entry trace, got {captured:?}"
    );
}
