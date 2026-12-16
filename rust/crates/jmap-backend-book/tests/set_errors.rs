// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Server `SetError` handling on create, modify and remove through the
//! `EBookMetaBackend` vfuncs.
//!
//! `jmap-backend-cal` has the same cases in `tests/set_errors.rs`.

use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{Arc, Mutex};

use eds_sys::{
    E_CLIENT_ERROR_OTHER_ERROR, E_CONFLICT_RESOLUTION_FAIL, EBookMetaBackend,
    EBookMetaBackendClass, EContact, e_client_error_quark,
};
use glib_sys::{GError, GFALSE, GTRUE, g_error_free, g_free, gboolean, gchar};
use gobject_sys::{g_type_class_ref, g_type_class_unref};
use jmap_backend_book::backend::{JmapBookBackend, JmapBookBackendClass};
use jmap_backend_book::marshal;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::subclass::register_static;
use jmap_book_sync::BookSync;
use jmap_client::transport::{
    HttpMethod, HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
};
use jmap_client::{Client, Credentials};
use serde_json::{Map, Value, json};

mod common;
use common::{Detached, Fixture};

/// The class EDS dispatches through, referenced for the duration of a call.
struct Class(*mut JmapBookBackendClass);

impl Class {
    fn get() -> Self {
        let gtype = register_static::<JmapBookBackend>();
        assert_ne!(gtype, 0, "the backend type did not register");
        // SAFETY: referencing the registered class runs class_init and returns the class struct.
        Self(unsafe { g_type_class_ref(gtype) }.cast())
    }

    fn vfuncs(&self) -> &EBookMetaBackendClass {
        // SAFETY: the class is referenced and leads with the parent's struct.
        unsafe { &(*self.0).parent_class }
    }
}

impl Drop for Class {
    fn drop(&mut self) {
        // SAFETY: releases the single reference acquired in `get`.
        unsafe { g_type_class_unref(self.0.cast()) };
    }
}

/// Which `/set` sub-operation the transport intercepted and rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RejectedOp {
    Create,
    Update(String),
    Destroy(String),
}

#[derive(Clone)]
struct Rejection {
    error_type: &'static str,
    description: &'static str,
}

#[derive(Clone, Default)]
struct SetErrorSwitch {
    armed: Arc<Mutex<Option<Rejection>>>,
    intercepted: Arc<Mutex<Vec<RejectedOp>>>,
}

impl SetErrorSwitch {
    fn reject_set(&self, error_type: &'static str, description: &'static str) {
        *self.armed.lock().unwrap() = Some(Rejection {
            error_type,
            description,
        });
    }

    fn intercepted(&self) -> Vec<RejectedOp> {
        self.intercepted.lock().unwrap().clone()
    }
}

/// Forwards every request to the mock server except `ContactCard/set` while a
/// rejection is armed, which answers with a JMAP `SetError` without touching
/// the mock server.
struct SetErrorTransport {
    inner: UreqTransport,
    switch: SetErrorSwitch,
}

impl Transport for SetErrorTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let armed = self.switch.armed.lock().unwrap().clone();
        if let (HttpMethod::Post, Some(rejection), Some(body)) =
            (request.method, armed, request.body)
            && let Some(response_body) =
                reject_contact_card_set(body, &rejection, &self.switch.intercepted)
        {
            return Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                body: response_body,
                final_url: request.url.to_owned(),
            });
        }
        self.inner.execute(request)
    }
}

fn reject_contact_card_set(
    body: &[u8],
    rejection: &Rejection,
    intercepted: &Mutex<Vec<RejectedOp>>,
) -> Option<Vec<u8>> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let calls = payload.get("methodCalls")?.as_array()?;
    let mut responses = Vec::new();
    let mut matched = false;
    for call in calls {
        let tuple = call.as_array()?;
        let method = tuple.first()?.as_str()?;
        let args = tuple.get(1)?;
        let call_id = tuple.get(2)?.as_str()?;
        if method != "ContactCard/set" {
            return None;
        }
        matched = true;
        let account_id = args.get("accountId")?.as_str()?;
        let err_obj = json!({
            "type": rejection.error_type,
            "description": rejection.description,
        });
        let mut resp_args = Map::new();
        resp_args.insert("accountId".to_owned(), Value::String(account_id.to_owned()));
        resp_args.insert("oldState".to_owned(), Value::String("1".to_owned()));
        resp_args.insert("newState".to_owned(), Value::String("1".to_owned()));
        if let Some(create) = args.get("create").and_then(Value::as_object) {
            let mut not_created = Map::new();
            for key in create.keys() {
                not_created.insert(key.clone(), err_obj.clone());
                intercepted.lock().unwrap().push(RejectedOp::Create);
            }
            resp_args.insert("notCreated".to_owned(), Value::Object(not_created));
        }
        if let Some(update) = args.get("update").and_then(Value::as_object) {
            let mut not_updated = Map::new();
            for key in update.keys() {
                not_updated.insert(key.clone(), err_obj.clone());
                intercepted
                    .lock()
                    .unwrap()
                    .push(RejectedOp::Update(key.clone()));
            }
            resp_args.insert("notUpdated".to_owned(), Value::Object(not_updated));
        }
        if let Some(destroy) = args.get("destroy").and_then(Value::as_array) {
            let mut not_destroyed = Map::new();
            for id in destroy.iter().filter_map(Value::as_str) {
                not_destroyed.insert(id.to_owned(), err_obj.clone());
                intercepted
                    .lock()
                    .unwrap()
                    .push(RejectedOp::Destroy(id.to_owned()));
            }
            resp_args.insert("notDestroyed".to_owned(), Value::Object(not_destroyed));
        }
        responses.push(json!(["ContactCard/set", resp_args, call_id]));
    }
    if !matched {
        return None;
    }
    let envelope = json!({
        "methodResponses": responses,
        "sessionState": "1",
    });
    serde_json::to_vec(&envelope).ok()
}

fn backend_with_fault(fixture: &Fixture) -> (Detached, SetErrorSwitch) {
    let switch = SetErrorSwitch::default();
    let transport = SetErrorTransport {
        inner: UreqTransport::default(),
        switch: switch.clone(),
    };
    let client = Client::builder()
        .transport(transport)
        .connect(fixture.server.origin(), Credentials::none())
        .expect("connect mock");
    let sync = BookSync::new(client, fixture.account_id.clone(), fixture.ours.clone());
    (Detached::with_sync(sync), switch)
}

/// Reads the domain, code and message from `error` and frees it.
///
/// # Safety
///
/// `error` must be non-NULL and point to an owned `GError`.
unsafe fn take_gerror(error: *mut GError) -> (u32, i32, String) {
    assert!(!error.is_null(), "the call failed without setting a GError");
    // SAFETY: `error` is an owned non-NULL GError by the contract of this helper.
    unsafe {
        let domain = (*error).domain;
        let code = (*error).code;
        let message = if (*error).message.is_null() {
            String::new()
        } else {
            CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned()
        };
        g_error_free(error);
        (domain, code, message)
    }
}

/// Calls `load_contact_sync` and returns the stamped vCard and `extra`.
fn load_contact(this: *mut EBookMetaBackend, uid: &str) -> (String, String) {
    let class = Class::get();
    let uid = CString::new(uid).unwrap();
    let mut contact: *mut EContact = ptr::null_mut();
    let mut extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live instance, valid UID, NULL cancellable and valid out-parameters.
    unsafe {
        let ok = class.vfuncs().load_contact_sync.expect("load_contact_sync")(
            this,
            uid.as_ptr(),
            ptr::null(),
            &mut contact,
            &mut extra,
            ptr::null_mut(),
            &mut error,
        );
        assert_eq!(ok, GTRUE, "load_contact_sync failed");
        assert!(error.is_null(), "load_contact_sync set an error");
        assert!(
            !contact.is_null(),
            "load_contact_sync returned NULL contact"
        );
        let vcard = marshal::vcard_from_contact(contact).expect("rendered vcard");
        let extra_text = read_string(extra).expect("load_contact_sync returned NULL extra");
        g_free(extra.cast());
        marshal::contact_unref(contact);
        (vcard, extra_text)
    }
}

/// Calls `save_contact_sync` and returns `(ok, new_uid, new_extra, error)`.
fn save_contact(
    this: *mut EBookMetaBackend,
    overwrite_existing: gboolean,
    vcard: &str,
    extra: Option<&str>,
) -> (gboolean, *mut gchar, *mut gchar, *mut GError) {
    let class = Class::get();
    let contact = marshal::contact_from_vcard(vcard);
    assert!(!contact.is_null(), "vCard did not parse");
    let extra_c = extra.map(|s| CString::new(s).unwrap());
    let mut new_uid: *mut gchar = ptr::null_mut();
    let mut new_extra: *mut gchar = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live instance and contact, valid optional extra, writable out-parameters.
    let ok = unsafe {
        let ok = class.vfuncs().save_contact_sync.expect("save_contact_sync")(
            this,
            overwrite_existing,
            E_CONFLICT_RESOLUTION_FAIL,
            contact,
            extra_c.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
            0,
            &mut new_uid,
            &mut new_extra,
            ptr::null_mut(),
            &mut error,
        );
        marshal::contact_unref(contact);
        ok
    };
    (ok, new_uid, new_extra, error)
}

fn remove_contact(this: *mut EBookMetaBackend, uid: &str) -> (gboolean, *mut GError) {
    let class = Class::get();
    let uid = CString::new(uid).unwrap();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: live instance, valid UID string and writable error pointer.
    let ok = unsafe {
        class
            .vfuncs()
            .remove_contact_sync
            .expect("remove_contact_sync")(
            this,
            E_CONFLICT_RESOLUTION_FAIL,
            uid.as_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            ptr::null_mut(),
            &mut error,
        )
    };
    (ok, error)
}

#[test]
fn a_server_set_error_on_create_fails_and_leaves_the_server_unchanged() {
    let fixture = Fixture::start();
    let (mut backend, switch) = backend_with_fault(&fixture);
    switch.reject_set("forbidden", "creation refused by server");

    let vcard =
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada Okafor\r\nEMAIL:ada@example.com\r\nEND:VCARD\r\n";
    let (ok, new_uid, new_extra, error) = save_contact(backend.as_ptr(), GFALSE, vcard, None);

    assert_eq!(ok, GFALSE, "create with server SetError must return FALSE");
    assert!(
        new_uid.is_null(),
        "failed create must not write out_new_uid"
    );
    assert!(
        new_extra.is_null(),
        "failed create must not write out_new_extra"
    );
    // SAFETY: `save_contact` returned FALSE and transferred ownership of `error`.
    let (domain, code, message) = unsafe { take_gerror(error) };
    // SAFETY: quark lookup has no preconditions.
    assert_eq!(domain, unsafe { e_client_error_quark() }, "error domain");
    assert_eq!(code, E_CLIENT_ERROR_OTHER_ERROR as i32, "error code");
    assert!(
        message.contains("forbidden") && message.contains("creation refused by server"),
        "expected SetError details in GError message, got: {message}"
    );
    assert_eq!(switch.intercepted(), vec![RejectedOp::Create]);
    assert_eq!(
        fixture.contacts_on_the_server(),
        0,
        "failed create must leave the server empty"
    );
}

#[test]
fn a_server_set_error_on_modify_fails_and_leaves_the_server_unchanged() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Vera Oldenburg", "vera@example.com");
    let (mut backend, switch) = backend_with_fault(&fixture);

    let (vcard, extra) = load_contact(backend.as_ptr(), id.as_str());
    let edited = vcard.replace("FN:Vera Oldenburg", "FN:Vera Updated");
    switch.reject_set("forbidden", "update refused by server");

    let (ok, new_uid, new_extra, error) =
        save_contact(backend.as_ptr(), GTRUE, &edited, Some(&extra));

    assert_eq!(ok, GFALSE, "modify with server SetError must return FALSE");
    assert!(
        new_uid.is_null(),
        "failed modify must not write out_new_uid"
    );
    assert!(
        new_extra.is_null(),
        "failed modify must not write out_new_extra"
    );
    // SAFETY: `save_contact` returned FALSE and transferred ownership of `error`.
    let (domain, code, message) = unsafe { take_gerror(error) };
    // SAFETY: quark lookup has no preconditions.
    assert_eq!(domain, unsafe { e_client_error_quark() }, "error domain");
    assert_eq!(code, E_CLIENT_ERROR_OTHER_ERROR as i32, "error code");
    assert!(
        message.contains("forbidden") && message.contains("update refused by server"),
        "expected SetError details in GError message, got: {message}"
    );
    assert_eq!(
        switch.intercepted(),
        vec![RejectedOp::Update(id.to_string())]
    );
    let stored = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    assert!(
        stored.contains("FN:Vera Oldenburg"),
        "failed modify changed the server copy: {stored}"
    );
}

#[test]
fn a_server_set_error_on_remove_fails_and_leaves_the_server_unchanged() {
    let fixture = Fixture::start();
    let id = fixture.seed_default("Vera Oldenburg", "vera@example.com");
    let (mut backend, switch) = backend_with_fault(&fixture);
    switch.reject_set("forbidden", "removal refused by server");

    let (ok, error) = remove_contact(backend.as_ptr(), id.as_str());

    assert_eq!(ok, GFALSE, "remove with server SetError must return FALSE");
    // SAFETY: `remove_contact` returned FALSE and transferred ownership of `error`.
    let (domain, code, message) = unsafe { take_gerror(error) };
    // SAFETY: quark lookup has no preconditions.
    assert_eq!(domain, unsafe { e_client_error_quark() }, "error domain");
    assert_eq!(code, E_CLIENT_ERROR_OTHER_ERROR as i32, "error code");
    assert!(
        message.contains("forbidden") && message.contains("removal refused by server"),
        "expected SetError details in GError message, got: {message}"
    );
    assert_eq!(
        switch.intercepted(),
        vec![RejectedOp::Destroy(id.to_string())]
    );
    assert_eq!(
        fixture.contacts_on_the_server(),
        1,
        "failed remove must keep the contact on the server"
    );
}

#[test]
fn removing_an_unknown_contact_reports_the_server_not_found_set_error() {
    let fixture = Fixture::start();
    let mut backend = Detached::with_sync(fixture.sync());

    let (ok, error) = remove_contact(backend.as_ptr(), "no-such-contact");

    assert_eq!(ok, GFALSE, "removing an unknown contact must return FALSE");
    // SAFETY: `remove_contact` returned FALSE and transferred ownership of `error`.
    let (domain, code, message) = unsafe { take_gerror(error) };
    // SAFETY: quark lookup has no preconditions.
    assert_eq!(domain, unsafe { e_client_error_quark() }, "error domain");
    assert_eq!(code, E_CLIENT_ERROR_OTHER_ERROR as i32, "error code");
    assert!(
        message.contains("notFound"),
        "expected notFound SetError in GError message, got: {message}"
    );
}
