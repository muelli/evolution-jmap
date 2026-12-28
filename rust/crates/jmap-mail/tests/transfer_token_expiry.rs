// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-account transfer when an OAuth 2.0 access token expires mid-move.
//!
//! A cross-account move runs two server writes: first it copies (or imports)
//! the message into the destination account, then it removes the original from
//! the source account. If the bearer token expires between those two steps,
//! refreshing the token and retrying the whole transfer from step 1 creates a
//! duplicate message in the destination account.

use std::ffi::{CStr, CString, c_char, c_int};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use eds_sys::{
    CamelNetworkSettings, CamelService, CamelSession, CamelSessionClass,
    camel_network_settings_set_auth_mechanism, camel_service_get_uid, camel_service_ref_settings,
    camel_session_get_type,
};
use gio_sys::{GCancellable, g_initable_new};
use glib_sys::{GError, GTRUE, gboolean, gchar, gpointer};
use gobject_sys::{GObject, g_object_new, g_object_unref, g_type_register_static_simple};
use jmap_backend_core::oauth2::OAUTH2_METHOD;
use jmap_client::transport::{HttpRequest, HttpResponse, Transport, TransportError, UreqTransport};
use jmap_client::{Client, Credentials};
use jmap_mail::provider::register;
use jmap_mail::store::{JmapStore, store_type};
use jmap_mail_sync::{Filing, MailSync, OtherAccount};
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

const OLD_TOKEN: &str = "mail-transfer-old-token";
const FRESH_TOKEN: &str = "mail-transfer-fresh-token";

unsafe extern "C" fn scripted_token(
    _session: *mut CamelSession,
    service: *mut CamelService,
    token: *mut *mut c_char,
    expires_in: *mut c_int,
    _cancellable: *mut GCancellable,
    _error: *mut *mut GError,
) -> gboolean {
    // SAFETY: live service whose uid is owned by the service.
    let uid = unsafe { CStr::from_ptr(camel_service_get_uid(service)) }.to_string_lossy();
    assert_eq!(uid, "refresh", "unexpected service uid: {uid}");
    // SAFETY: caller owns out-parameters; GLib allocates the returned string.
    unsafe {
        *token = glib_sys::g_strdup(c"mail-transfer-fresh-token".as_ptr());
        *expires_in = 3600;
    }
    GTRUE
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: GLib passes the class struct for our `CamelSession` subclass.
    let class = unsafe { &mut *class.cast::<CamelSessionClass>() };
    class.get_oauth2_access_token_sync = Some(scripted_token);
}

fn scripted_session_type() -> glib_sys::GType {
    static TYPE: OnceLock<glib_sys::GType> = OnceLock::new();
    *TYPE.get_or_init(|| {
        // SAFETY: unique type name and exact `CamelSessionClass`/`CamelSession` sizes.
        let gtype = unsafe {
            g_type_register_static_simple(
                camel_session_get_type(),
                c"JmapTestTransferTokenExpirySession".as_ptr(),
                size_of::<CamelSessionClass>() as u32,
                Some(class_init),
                size_of::<CamelSession>() as u32,
                None,
                0,
            )
        };
        assert_ne!(gtype, 0, "registering scripted session type failed");
        gtype
    })
}

static ACCOUNTS: AtomicUsize = AtomicUsize::new(0);

struct ScriptedStore {
    session: *mut GObject,
    service: *mut CamelService,
    directory: PathBuf,
}

impl ScriptedStore {
    fn new(uid: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "jmap-mail-transfer-token-expiry-{}-{}",
            std::process::id(),
            ACCOUNTS.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).expect("create test directory");
        let dir = CString::new(directory.to_string_lossy().as_ref()).expect("valid dir path");
        let uid = CString::new(uid).expect("valid uid");
        let provider = register();
        // SAFETY: variadic GObject construction with matching property types and NULL terminator.
        unsafe {
            let session = g_object_new(
                scripted_session_type(),
                c"user-data-dir".as_ptr(),
                dir.as_ptr(),
                c"user-cache-dir".as_ptr(),
                dir.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(!session.is_null(), "session creation failed");

            let mut error: *mut GError = ptr::null_mut();
            let service = g_initable_new(
                store_type(),
                ptr::null_mut(),
                &mut error,
                c"session".as_ptr(),
                session,
                c"provider".as_ptr(),
                provider,
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<gchar>(),
            );
            assert!(
                !service.is_null() && error.is_null(),
                "store creation failed"
            );

            let settings = camel_service_ref_settings(service.cast());
            assert!(!settings.is_null(), "store settings missing");
            let method = CString::new(OAUTH2_METHOD).expect("valid method");
            camel_network_settings_set_auth_mechanism(
                settings.cast::<CamelNetworkSettings>(),
                method.as_ptr(),
            );
            g_object_unref(settings.cast());

            Self {
                session,
                service: service.cast(),
                directory,
            }
        }
    }

    fn store(&self) -> &JmapStore {
        // SAFETY: `service` is a live `JmapStore` constructed with `store_type()`.
        unsafe { &*self.service.cast::<JmapStore>() }
    }
}

impl Drop for ScriptedStore {
    fn drop(&mut self) {
        // SAFETY: each field holds one owned reference.
        unsafe {
            g_object_unref(self.service.cast());
            g_object_unref(self.session);
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Rotates the server's bearer token once right after `Email/copy` returns HTTP 200,
/// so the subsequent source-removal request hits HTTP 401.
struct RotateAfterCopyTransport {
    inner: UreqTransport,
    rotate: Arc<dyn Fn() + Send + Sync>,
    rotated: AtomicBool,
}

impl Transport for RotateAfterCopyTransport {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let is_copy = request
            .body
            .and_then(|body| std::str::from_utf8(body).ok())
            .is_some_and(|text| text.contains("\"Email/copy\""));
        let response = self.inner.execute(request)?;
        if is_copy && response.status == 200 && !self.rotated.swap(true, Ordering::SeqCst) {
            (self.rotate)();
        }
        Ok(response)
    }
}

#[test]
fn cross_account_move_token_expiry_before_source_delete_must_not_duplicate_copy() {
    let server = Arc::new(MockServer::builder().bearer_token(OLD_TOKEN).start());
    let own_account = server.account_id();
    let shared_account = Id::new("shared-owner");

    let (own_inbox, shared_archive, own_uid) = {
        let state = server.state();
        let mut state = state.lock().unwrap();

        let own = state.account_mut(&own_account).unwrap();
        let own_inbox = own.seed_mailbox("Inbox", Some(role::INBOX));
        let own_uid = own.seed_email(
            EmailSeed::new(
                own_inbox.clone(),
                ("Alice", "alice@example.com"),
                "Quarterly plan",
                "Body text.",
                "2026-01-15T09:00:00Z",
            )
            .raw_source(
                b"From: Alice <alice@example.com>\r\n\
                  To: Bob <bob@example.com>\r\n\
                  Subject: Quarterly plan\r\n\
                  Message-ID: <quarterly-plan@example.com>\r\n\
                  \r\n\
                  Body text.\r\n"
                    .to_vec(),
            ),
        );

        let shared = state.add_account(shared_account.clone(), "bob@example.com");
        shared.is_personal = false;
        let shared_archive = shared.seed_mailbox("Archive", None);
        (own_inbox, shared_archive, own_uid)
    };

    let server_for_rotate = Arc::clone(&server);
    let transport = RotateAfterCopyTransport {
        inner: UreqTransport::default(),
        rotate: Arc::new(move || server_for_rotate.set_bearer_token(FRESH_TOKEN)),
        rotated: AtomicBool::new(false),
    };
    let client = Client::builder()
        .use_websocket(false)
        .transport(transport)
        .connect(server.origin(), Credentials::bearer(OLD_TOKEN))
        .expect("connect");

    let scripted = ScriptedStore::new("refresh");
    scripted
        .store()
        .store_connection(MailSync::new(client, own_account.clone()));

    let filing = Filing::moved(own_inbox, shared_archive)
        .into_other_account(OtherAccount::Shared(shared_account.clone()));
    scripted
        .store()
        .transfer_between_accounts(&own_uid, None, &filing)
        .expect("move should finish after refreshing the expired token");

    let (own_count, shared_count) = {
        let state = server.state();
        let state = state.lock().unwrap();
        (
            state.account(&own_account).unwrap().emails.len(),
            state.account(&shared_account).unwrap().emails.len(),
        )
    };
    assert_eq!(own_count, 0, "source message must be removed after move");
    assert_eq!(
        shared_count, 1,
        "refreshing an expired token before source deletion must not copy the message twice"
    );
}
