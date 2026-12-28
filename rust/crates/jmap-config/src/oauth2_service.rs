// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `EOAuth2Service` implementation: the vtable that uses the storage in
//! [`oauth2`].
//!
//! ## Which slots are filled
//!
//! This comes from the installed EDS's own `e-oauth2-service.c`
//! (`gitlab.gnome.org/GNOME/evolution-data-server`, tag 3.52.3), not only from
//! the header. The header has no `(transfer …)` or behaviour annotation for
//! the vfuncs of this interface. Each wrapper function has one of three
//! shapes, and the shape of a vfunc decides if [`Vtable`] fills it:
//!
//! - **No default.** `get_name`, `get_display_name`, `get_client_id` and
//!   `get_authentication_uri` are `NULL` in the interface's own
//!   `default_init`. `eds-sys/tests/oauth2.rs`'s
//!   `the_slots_eds_leaves_empty_are_the_ones_a_service_must_fill` makes sure
//!   of this. If a slot is empty, the wrapper's `g_return_val_if_fail` returns
//!   NULL and the service cannot authenticate. This module fills them.
//! - **A default that runs only if the slot is empty.** `get_refresh_uri`,
//!   `get_redirect_uri` and `get_client_secret` have a real default (an OOB
//!   URN, `NULL` and `NULL`). The wrapper always calls the vtable entry, with
//!   no guard and no "try mine first". The values of this service change for
//!   each account (the token endpoint of a deployment, the registered redirect
//!   URI, and a secret that only some servers issue). Thus the generic default
//!   is wrong, and this module fills all three. Each reads [`oauth2`]'s
//!   storage directly.
//! - **A default that always runs first, also if the slot is filled.**
//!   `can_process`, `guess_can_process`, `prepare_authentication_uri_query`,
//!   `prepare_get_token_form` and `prepare_refresh_token_form` each call their
//!   own `eos_default_*` body *unconditionally*. Then they call a filled slot,
//!   but only if that slot is not the same function pointer as the default.
//!   That check stops the default from recursion into itself for a type that
//!   did not override the slot. The RFC 6749 default builds the query and both
//!   token forms from `get_client_id`/`get_client_secret`/`get_redirect_uri`,
//!   accepts or declines a source by its `[Authentication] method`, and
//!   declines all hostname guesses. A service that adds nothing to this does
//!   not need to fill these slots. `can_process` and `guess_can_process` are
//!   that case and stay empty: a match on `[Authentication] method` is
//!   sufficient, and no hostname pattern is useful (each deployment is a
//!   different server).
//!
//!   This module fills the other three of the five. Live deployments need
//!   parameters that the RFC 6749 default does not know: a `scope`
//!   (`error=invalid_scope`), an RFC 8707 `resource` (`error=invalid_target`)
//!   and RFC 7636 PKCE (`error=invalid_request`). All three errors came from
//!   Fastmail on 2026-08-23. These slots only add: the next section gives the
//!   rule that makes this safe. `e-oauth2-service-google.c`/`-outlook.c` show
//!   EDS's own services with the same rule.
//!
//! `extract_authorization_code` and `extract_error_message` are the fourth
//! and last pair. They have no anti-recursion guard and a real default
//! (`e_oauth2_service_util_extract_from_uri` on the URI of the page that the
//! browser opened). `extract_error_message` has nothing account-specific to
//! add and stays empty. `extract_authorization_code` is filled as a chain
//! link: it calls the saved default, and then refuses a code without the
//! RFC 6749 section 10.12 `state` that this module sent for the account. EDS
//! before 3.62 sends no `state`, and Stalwart 1.2.1 refuses a request without one.
//!
//! Thus seven vfuncs are filled. Each returns a `'static` constant or a borrow
//! of [`oauth2`]'s own storage. None computes a string that must be freed.
//! [`oauth2`]'s module docs say that this ownership shape is why that storage
//! exists. The three `prepare_*` slots are also filled, as *additive hooks*
//! (see the next section), and so is `extract_authorization_code`.
//!
//! ## An additive hook, not a chain link
//!
//! For the third shape above, the filled slot is **not** a chain link and
//! must not call EDS's default itself. `e_oauth2_service_default_init`
//! (3.52.3) installs `eos_default_prepare_authentication_uri_query` and the
//! two related defaults into the interface vtable (`e-oauth2-service.c:320`,
//! `:322`, `:324`). Thus the slot that a subclass's `interface_init` receives
//! is not NULL. But each public wrapper (`:648`, `:822`, `:895`) calls its
//! `eos_default_*` body *directly and unconditionally* before it dispatches to
//! the vtable. It skips the vtable only if the vtable still holds that same
//! default (`:654`, `:828`, `:901`). Thus a filled slot that also calls the
//! saved default runs the default two times.
//!
//! EDS's own services follow this convention, so it is not only one reading
//! of the wrapper. `eos_google_prepare_authentication_uri_query` and
//! `eos_outlook_prepare_authentication_uri_query`/`_prepare_refresh_token_form`
//! each set only their own keys, and they do not save or call the default.
//! This crate does the same. The double call that it made before caused no
//! damage: `e_oauth2_service_util_set_to_form` inserts or removes, so a
//! repeat is idempotent, and the wrapper thus shows no difference. But it
//! doubled each `get_client_id`/`get_client_secret`/`get_redirect_uri`
//! dispatch. Also, it would silently corrupt a future default that appends
//! and does not replace. `tests/oauth2_service.rs` makes sure of the rule: it
//! dispatches the slots directly.
//!
//! ## What this module does not do
//!
//! It does not set `[Authentication] method` to [`NAME`].
//! [`backend::insert_entries`](crate::backend) does that (it fills the
//! authentication combo that the account configuration writes from), and so
//! does the successful-discovery result of
//! [`config_lookup`](crate::config_lookup). Thus an account gets to this
//! service through either path, not only through a manually edited
//! `.source` keyfile.
//!
//! Type registration is not on that list now. Each `e_module_load` entry
//! point calls [`register`]. Thus an `EOAuth2Services` in a process that
//! loaded such a module finds the type. [`jmap_backend_core::oauth2`] needs
//! this before it can recognise a source with [`NAME`] as OAuth 2.0 and get
//! its access token.
//!
//! The tests here use the same method as `eds-sys/tests/oauth2.rs` for the raw
//! ABI: a temporary instance, dispatched through EDS's own
//! `e_oauth2_service_*()` wrappers.

use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use eds_sys::{
    EOAuth2Service, EOAuth2ServiceBase, EOAuth2ServiceBaseClass, EOAuth2ServiceInterface, ESource,
    e_oauth2_service_base_get_type, e_oauth2_service_get_type, e_source_get_uid,
};
use glib_sys::{
    GFALSE, GHashTable, GTRUE, GType, g_free, g_hash_table_lookup, g_hash_table_replace, g_strdup,
    g_strndup, gboolean,
};
use jmap_backend_core::i18n::{self, N_};
use jmap_backend_core::subclass::{InterfaceDecl, InterfaceImpl, ObjectSubclass};
use jmap_backend_core::trampoline::guard;

use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::read_string;
use jmap_client::oauth::PkceVerifier;
use zeroize::Zeroizing;

use crate::oauth2;

/// The return value of `e_oauth2_service_get_name`. The user does not see it,
/// so it is not translated. The configuration UI must write this value as
/// `[Authentication] method`, or the default match of `can_process` (see the
/// module docs) never accepts the source.
///
/// This is a re-export, not a new literal. `jmap-mail`'s named `CamelSasl` must
/// give the same string as its `authproto`, and it cannot see this crate. Thus
/// the literal is in a crate that both can use. See
/// [`jmap_backend_core::oauth2::OAUTH2_SERVICE_NAME`] for the three places
/// that must agree.
pub const NAME: &CStr = jmap_backend_core::oauth2::OAUTH2_SERVICE_NAME;

/// Registers [`Service`] with `type_module`. If the running EDS has its own
/// `EOAuth2ServiceDynamic`, it registers nothing and that service controls the
/// account.
///
/// All modules call this function, not `register_dynamic::<Service>`
/// directly. Thus the decision to stand down is made one time, here, not in
/// each module with a `#[cfg]` and a `build.rs` that emits it again. The
/// decision reads
/// [`EDS_HAS_DYNAMIC_OAUTH2`](jmap_backend_core::oauth2::EDS_HAS_DYNAMIC_OAUTH2),
/// a `const bool`, so the compiler removes the unused branch on both build types.
///
/// The stand-down is necessary. This service and upstream's would both accept
/// `can_process` for an account whose method names either one.
/// `e_oauth2_services_find` returns the first match in a list, and this crate
/// does not control the order of that list. Also, an unused registration
/// still puts an inactive "JMAP" entry in Evolution's *Authentication type*
/// combo, because `e_auth_combo_box_update_available` builds that list from
/// the registered services.
///
/// # Safety
///
/// `type_module` must be the `GTypeModule *` the caller's `e_module_load` was
/// passed, alive for the duration of the call.
pub unsafe fn register(type_module: *mut gobject_sys::GTypeModule) {
    if jmap_backend_core::oauth2::EDS_HAS_DYNAMIC_OAUTH2 {
        // No migration, by design. An account configured with an older EDS
        // keeps the method "JMAP" and its `[JMAP OAuth2]` group. A build that
        // takes this branch reads neither, so the account stops and must be
        // configured again. Do not add migration code here. A migration
        // cannot move the stored tokens: the keyring key is
        // `OAuth2::<service name>[user][credential-store-id]`, so the new
        // service cannot see the old tokens.
        return;
    }
    // SAFETY: a live `GTypeModule` by this function's contract.
    unsafe { jmap_backend_core::subclass::register_dynamic::<Service>(type_module) };
}

/// The instance struct: only [`EOAuth2ServiceBase`]'s own state. This service
/// has no per-instance storage. All its return values are `'static` or come
/// through the `source` argument of each per-account vfunc.
#[repr(C)]
pub struct Service {
    parent: EOAuth2ServiceBase,
}

/// The class struct: only [`EOAuth2ServiceBaseClass`]'s own state.
#[repr(C)]
pub struct ServiceClass {
    parent_class: EOAuth2ServiceBaseClass,
}

// SAFETY: both structs are #[repr(C)] and start with EOAuth2ServiceBase's own
// instance/class structs. EOAuth2ServiceBase is `struct { EExtension parent; }`
// and EExtension derives from GObject (eds-sys/tests/oauth2.rs checks this).
unsafe impl ObjectSubclass for Service {
    const NAME: &'static CStr = c"JmapOAuth2Service";
    type Instance = Service;
    type Class = ServiceClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_oauth2_service_base_get_type() }
    }

    fn interfaces() -> Vec<InterfaceDecl> {
        vec![InterfaceDecl::filled_by::<Vtable>()]
    }
}

/// Fills [`Service`]'s copy of `EOAuth2ServiceInterface`. The module docs tell
/// which slots and why.
pub struct Vtable;

// SAFETY: `EOAuth2ServiceInterface` is bindgen's `#[repr(C)]` binding of the
// interface struct of `e_oauth2_service_get_type`, and it starts with
// `GTypeInterface`. eds-sys's tests/oauth2.rs checks the shape of the interface.
unsafe impl InterfaceImpl for Vtable {
    type Vtable = EOAuth2ServiceInterface;

    fn gtype() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_oauth2_service_get_type() }
    }

    unsafe fn interface_init(vtable: *mut Self::Vtable) {
        // SAFETY: the contract of `InterfaceImpl::interface_init` applies. This
        // is the copy of the vtable for this type, and nothing else can reach it yet.
        let vtable = unsafe { &mut *vtable };
        vtable.get_name = Some(get_name);
        vtable.get_display_name = Some(get_display_name);
        vtable.get_client_id = Some(get_client_id);
        vtable.get_client_secret = Some(get_client_secret);
        vtable.get_authentication_uri = Some(get_authentication_uri);
        vtable.get_refresh_uri = Some(get_refresh_uri);
        vtable.get_redirect_uri = Some(get_redirect_uri);
        // These three slots already hold EDS's own defaults (3.52.3
        // `e_oauth2_service_default_init`), which build the standard RFC 6749
        // query and both token forms. Their replacement removes nothing: each
        // public wrapper runs its default *itself*, unconditionally, before it
        // dispatches here (see "An additive hook, not a chain link" in the
        // module docs). Thus these bodies only add.
        vtable.prepare_authentication_uri_query = Some(prepare_authentication_uri_query);
        vtable.prepare_get_token_form = Some(prepare_get_token_form);
        vtable.prepare_refresh_token_form = Some(prepare_refresh_token_form);
        // This slot holds EDS's default here, and its wrapper calls only the
        // slot. Thus the replacement calls the saved default itself.
        DEFAULT_EXTRACT.get_or_init(|| vtable.extract_authorization_code);
        vtable.extract_authorization_code = Some(extract_authorization_code);
    }
}

/// The signature of the `extract_authorization_code` slot.
type ExtractFn = unsafe extern "C" fn(
    *mut EOAuth2Service,
    *mut ESource,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut *mut c_char,
) -> gboolean;

/// EDS's own `extract_authorization_code`, saved before [`Vtable`] replaces it.
static DEFAULT_EXTRACT: OnceLock<Option<ExtractFn>> = OnceLock::new();

/// Accepts the code of a redirect only if the redirect carries a `state` that
/// [`prepare_authentication_uri_query`] sent for this account (RFC 6749
/// section 10.12). Any other code comes from a request that this account did
/// not make.
///
/// A refused code gives the "failed response" result of the EDS contract:
/// `TRUE` and no code. The prompter then closes the dialog. A `FALSE` result
/// is not safe: the prompter can then use the full URI as the code.
unsafe extern "C" fn extract_authorization_code(
    service: *mut EOAuth2Service,
    source: *mut ESource,
    page_title: *const c_char,
    page_uri: *const c_char,
    page_content: *const c_char,
    out_authorization_code: *mut *mut c_char,
) -> gboolean {
    guard(
        "JmapOAuth2Service::extract_authorization_code",
        GFALSE,
        // SAFETY: EDS calls this vfunc with a valid `source`, strings that are
        // NULL or NUL-terminated, and an out pointer that is NULL or valid.
        // The default vfunc gets them unchanged. After a `TRUE` result, a
        // non-NULL `*out_authorization_code` is a `g_malloc` string of the caller.
        || unsafe {
            let Some(Some(default)) = DEFAULT_EXTRACT.get().copied() else {
                return GFALSE;
            };
            let recognised = default(
                service,
                source,
                page_title,
                page_uri,
                page_content,
                out_authorization_code,
            );
            if recognised == GFALSE || out_authorization_code.is_null() {
                return recognised;
            }
            // A source without a uid got no state, as it got no PKCE challenge.
            let Some(uid) = read_string(e_source_get_uid(source)) else {
                return recognised;
            };
            let state = read_string(page_uri).and_then(|uri| response_state(&uri));
            let accepted = state.as_deref().is_some_and(|state| {
                issued_states()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .was_issued(&uid, state, Instant::now())
            });
            if accepted {
                // The token form must carry the verifier of this URI, not of the newest URI.
                if let Some(state) = state
                    && let Some(code) = read_string(*out_authorization_code)
                {
                    pkce_verifiers()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .choose(uid, state, code, Instant::now());
                }
            } else if !(*out_authorization_code).is_null() {
                g_free((*out_authorization_code).cast());
                *out_authorization_code = ptr::null_mut();
                tracing::warn!(
                    account_uid = %uid,
                    has_state = state.is_some(),
                    "refused an OAuth 2.0 authorization code: its state was not \
                     sent for this account"
                );
            }
            GTRUE
        },
    )
}

/// Returns the `state` of the authorization response in `uri`, as the EDS
/// prompter finds the response. The query is examined first, then the
/// fragment. The first one with a `code`, an `error` or an
/// `error_description` is the response. Its `state` must be in that same part.
fn response_state(uri: &str) -> Option<String> {
    let (before_fragment, fragment) = match uri.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (uri, None),
    };
    let query = before_fragment.split_once('?').map(|(_, query)| query);
    [query, fragment].into_iter().flatten().find_map(|part| {
        let form = decode_form(part);
        let is_response = ["code", "error", "error_description"]
            .iter()
            .any(|key| form.get(*key).is_some_and(|value| !value.is_empty()));
        is_response.then(|| form.get("state").cloned().unwrap_or_default())
    })
}

/// Decodes `application/x-www-form-urlencoded` data as libsoup's
/// `soup_form_decode` does. A pair without `=` or with a bad escape is
/// skipped, and the last value of a repeated name is used.
fn decode_form(data: &str) -> HashMap<String, String> {
    data.split('&')
        .filter_map(|pair| {
            let (name, value) = pair.split_once('=')?;
            Some((form_unescape(name)?, form_unescape(value)?))
        })
        .collect()
}

/// Decodes one form component: `+` is a space, and `%XX` is one octet.
fn form_unescape(text: &str) -> Option<String> {
    let mut octets = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        octets.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                u8::try_from(high * 16 + low).ok()?
            }
            other => other,
        });
    }
    String::from_utf8(octets).ok()
}

/// Returns a new `state`: 16 random octets in hex, as EDS 3.62's default
/// makes. Hex is safe because some providers echo `+` or `/` incorrectly.
fn new_state() -> String {
    let mut octets = [0u8; 16];
    getrandom::fill(&mut octets).expect("the operating system's random source is unavailable");
    octets.iter().map(|octet| format!("{octet:02x}")).collect()
}

/// The `state` values sent in authorization requests, keyed by source UID.
fn issued_states() -> &'static Mutex<States> {
    static STATES: OnceLock<Mutex<States>> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new(States::default()))
}

/// The maximum number of `state` values kept for one account. The prompter
/// builds a new request for each "Open in browser" and "Copy URL", and the
/// user can complete any of them.
const MAX_STATES_PER_ACCOUNT: usize = 8;

/// The `state` values sent for each account, with the time of each request.
/// A value stays valid for [`VERIFIER_LIFETIME`], because the prompter can
/// give the same redirect more than one time. A `state` is not a secret after
/// the redirect, so it is not wiped.
#[derive(Default)]
struct States(HashMap<String, Vec<(String, Instant)>>);

impl States {
    fn issue(&mut self, uid: String, state: String, now: Instant) {
        self.evict_expired(now);
        let issued = self.0.entry(uid).or_default();
        issued.push((state, now));
        let excess = issued.len().saturating_sub(MAX_STATES_PER_ACCOUNT);
        issued.drain(..excess);
    }

    fn was_issued(&mut self, uid: &str, state: &str, now: Instant) -> bool {
        self.evict_expired(now);
        self.0
            .get(uid)
            .is_some_and(|issued| issued.iter().any(|(sent, _)| sent == state))
    }

    fn evict_expired(&mut self, now: Instant) {
        self.0.retain(|_, issued| {
            issued.retain(|(_, sent)| now.saturating_duration_since(*sent) < VERIFIER_LIFETIME);
            !issued.is_empty()
        });
    }
}

/// Adds the registered RFC 6749 §3.3 `scope` (which the discovery worker stores
/// on the source) to the authorization request, after EDS's default builds the
/// standard query. Also adds the `resource` and the PKCE challenge.
///
/// The scope is sent explicitly. The server decides if an omitted `scope` gets
/// the registered scope, and Fastmail returned `error=invalid_scope` for that
/// omission (seen live 2026-08-23). A source with no stored scope (a
/// deployment that advertises none) gets no `scope`.
unsafe extern "C" fn prepare_authentication_uri_query(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
    uri_query: *mut GHashTable,
) {
    guard(
        "JmapOAuth2Service::prepare_authentication_uri_query",
        (),
        // SAFETY: EDS calls this vfunc with a valid `source` and a live table
        // of strings that frees its keys and values with `g_free`. It checks
        // both for NULL before the call.
        || unsafe {
            let uid = read_string(e_source_get_uid(source));
            let scope = oauth2::scope(source);
            let has_scope = read_string(scope).is_some();
            if has_scope {
                // The table frees both key and value (EDS builds it with g_free
                // destroyers), so both are new copies.
                g_hash_table_replace(
                    uri_query,
                    g_strdup(c"scope".as_ptr()).cast(),
                    g_strdup(scope).cast(),
                );
            }
            add_resource(source, uri_query);
            // RFC 6749 section 10.12. A `state` that a newer EDS default
            // already set is kept, because that prompter checks its own value.
            let state = if let Some(ref uid) = uid {
                let state =
                    read_string(g_hash_table_lookup(uri_query, c"state".as_ptr().cast()).cast())
                        .unwrap_or_else(|| {
                            let state = new_state();
                            g_hash_table_replace(
                                uri_query,
                                g_strdup(c"state".as_ptr()).cast(),
                                g_strdup(cstring_lossy(&state).as_ptr()).cast(),
                            );
                            state
                        });
                issued_states()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .issue(uid.clone(), state.clone(), Instant::now());
                Some(state)
            } else {
                None
            };
            let has_state = state.is_some();
            // RFC 7636 PKCE. EDS 3.52 does not know it (its libedataserver
            // contains no `code_challenge`: checked with `strings`, not
            // assumed). A provider can require it for public clients: Fastmail
            // advertises only S256, and its consent flow returns
            // `error=invalid_request` for a request without a challenge (seen
            // live 2026-08-23, when scope and resource were already correct).
            // The verifier is stashed with the source UID and the `state` of
            // this URI. `extract_authorization_code` chooses the verifier of the
            // returned `state`, and `prepare_get_token_form` redeems it (see
            // [`Verifiers`]).
            //
            // All or nothing: a challenge is added only after its verifier is
            // stashed. A source without a uid has no stash key and no `state`.
            // A challenge that nobody can redeem is worse than no challenge: RFC 7636
            // section 4.6 requires the server to reject the code exchange
            // that follows. The result would be a silent authentication failure
            // without a known cause. Without a challenge, the result is the
            // well-defined "no PKCE" request (EDS's own default query without
            // this addition), which all deployments that this project targets
            // accept.
            let has_pkce = if let (Some(uid), Some(state)) = (&uid, state) {
                let verifier = PkceVerifier::generate();
                pkce_verifiers()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .stash(
                        uid.clone(),
                        state,
                        Zeroizing::new(verifier.secret().to_owned()),
                        Instant::now(),
                    );
                g_hash_table_replace(
                    uri_query,
                    g_strdup(c"code_challenge".as_ptr()).cast(),
                    g_strdup(cstring_lossy(&verifier.challenge()).as_ptr()).cast(),
                );
                g_hash_table_replace(
                    uri_query,
                    g_strdup(c"code_challenge_method".as_ptr()).cast(),
                    g_strdup(c"S256".as_ptr()).cast(),
                );
                true
            } else {
                // EDS's public API cannot make a source that gets here:
                // `e_source_new*` assigns a uid if the caller gives none. This
                // fallback is a cheap protection against a source without a
                // uid. It warns and is not silent, because a plain debug! hid
                // the failure that this branch prevents.
                tracing::warn!(
                    "source has no uid; omitting the PKCE challenge rather than \
                     sending one whose verifier cannot be stashed and so can \
                     never be redeemed"
                );
                false
            };
            tracing::debug!(
                account_uid = ?uid,
                has_scope,
                has_state,
                has_pkce,
                "prepared OAuth 2.0 authentication uri query"
            );
        },
    );
}

/// The PKCE verifiers that wait for their token exchange, keyed by source UID.
/// They are in memory only: a verifier is a per-flow secret that must not be
/// in the on-disk keyfile. Both parts of the flow run in the same process (the
/// process of the credentials prompter).
fn pkce_verifiers() -> &'static Mutex<Verifiers> {
    static VERIFIERS: OnceLock<Mutex<Verifiers>> = OnceLock::new();
    VERIFIERS.get_or_init(|| Mutex::new(Verifiers::default()))
}

/// The maximum time that a stashed verifier waits for its token exchange. EDS
/// does not tell an `EOAuth2Service` when the user closes the consent window.
/// Without this limit, the verifier of an abandoned flow stays for the life of
/// the process. The limit must include the user's time on the consent page
/// and the lifetime of the code, which RFC 6749 section 4.1.2 recommends to be
/// ten minutes or less. A verifier older than this is for a consent that
/// nobody will complete. If the user completes it, the exchange has no
/// verifier, the server refuses it, and EDS asks for consent again.
const VERIFIER_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// One verifier that waits for its token exchange.
struct Pending {
    /// The `state` of the authorization URI that carries the challenge.
    state: String,
    /// Wiped at each drop: when dropped for a newer URI, redeemed or evicted.
    secret: Zeroizing<String>,
    stashed: Instant,
}

/// The accepted redirect of a sign-in that waits for its token exchange.
struct Accepted {
    code: Zeroizing<String>,
    /// The `state` of the redirect, which names its [`Pending`].
    state: String,
    at: Instant,
}

/// The PKCE verifiers that wait for their token exchange, keyed by source UID.
///
/// The prompter builds a new URI for each "Open in browser" and "Copy URL",
/// and the user can sign in through any of them. Thus each account keeps the
/// verifiers of its newest [`MAX_STATES_PER_ACCOUNT`] URIs, each with its
/// `state`. [`choose`](Self::choose) records the `state` and the code of the
/// redirect, and [`redeem`](Self::redeem) gives the verifier for that code. Two
/// sign-ins of one account can end at the same time, so the code is necessary.
///
/// Each verifier is a [`Zeroizing`] secret. Thus its bytes are overwritten
/// when a newer URI pushes it out, when the caller drops it after
/// [`redeem`](Self::redeem), and when it is evicted. Eviction runs on each
/// stash and redeem, for all accounts, and drops all entries older than
/// [`VERIFIER_LIFETIME`]. A move of a `Pending` (on insert, or when the map
/// grows) moves the `String`'s pointer, not the heap bytes. Thus no unwiped
/// copy stays.
///
/// Not covered: `jmap_client::oauth::PkceVerifier`, from which the generated
/// secret is copied, does not wipe its own copy on drop.
#[derive(Default)]
struct Verifiers {
    pending: HashMap<String, Vec<Pending>>,
    accepted: HashMap<String, Vec<Accepted>>,
}

impl Verifiers {
    fn stash(&mut self, uid: String, state: String, secret: Zeroizing<String>, now: Instant) {
        self.evict_expired(now);
        let pending = self.pending.entry(uid).or_default();
        pending.retain(|older| older.state != state);
        pending.push(Pending {
            state,
            secret,
            stashed: now,
        });
        let excess = pending.len().saturating_sub(MAX_STATES_PER_ACCOUNT);
        pending.drain(..excess);
    }

    /// Records that `code` came with `state`, so that [`redeem`](Self::redeem)
    /// gives the verifier of `state` for it.
    fn choose(&mut self, uid: String, state: String, code: String, now: Instant) {
        self.evict_expired(now);
        self.accepted.entry(uid).or_default().push(Accepted {
            code: Zeroizing::new(code),
            state,
            at: now,
        });
    }

    /// Removes and returns the verifier for `code` of `uid`, if it is stashed
    /// and its lifetime did not end. For a code with no recorded `state`, it is
    /// the verifier of the newest URI. It is not copied: a verifier is
    /// single-use.
    ///
    /// The other verifiers of `uid` are dropped too, but not those of a different
    /// accepted code. The code exchange ends the flow, and the prompter builds
    /// new URIs for a new sign-in.
    fn redeem(&mut self, uid: &str, code: &str, now: Instant) -> Option<Zeroizing<String>> {
        self.evict_expired(now);
        let mut accepted = self.accepted.remove(uid).unwrap_or_default();
        let state = accepted
            .iter()
            .position(|it| it.code.as_str() == code)
            .map(|index| accepted.swap_remove(index).state);
        let (others, mut pending): (Vec<_>, Vec<_>) = self
            .pending
            .remove(uid)
            .unwrap_or_default()
            .into_iter()
            .partition(|it| {
                state.as_ref() != Some(&it.state) && accepted.iter().any(|a| a.state == it.state)
            });
        if !accepted.is_empty() {
            self.accepted.insert(uid.to_owned(), accepted);
        }
        if !others.is_empty() {
            self.pending.insert(uid.to_owned(), others);
        }
        let index = match state {
            Some(state) => pending.iter().position(|it| it.state == state)?,
            None => pending.len().checked_sub(1)?,
        };
        Some(pending.swap_remove(index).secret)
    }

    fn evict_expired(&mut self, now: Instant) {
        self.pending.retain(|_, pending| {
            pending.retain(|it| now.saturating_duration_since(it.stashed) < VERIFIER_LIFETIME);
            !pending.is_empty()
        });
        self.accepted.retain(|_, accepted| {
            accepted.retain(|it| now.saturating_duration_since(it.at) < VERIFIER_LIFETIME);
            !accepted.is_empty()
        });
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }
}

/// Adds the stored RFC 8707 `resource` indicator to `table` if the source has
/// one. For a source without one (the discovery probe could not find it, or
/// the deployment is older than resource indicators), the request stays as
/// EDS's default built it.
///
/// # Safety
///
/// `source` must be a valid `ESource` and `table` a live `GHashTable` with
/// `g_free` destroyers for both halves.
unsafe fn add_resource(source: *mut ESource, table: *mut GHashTable) {
    // SAFETY: the caller's contract applies.
    unsafe {
        let resource = oauth2::resource(source);
        if read_string(resource).is_some() {
            g_hash_table_replace(
                table,
                g_strdup(c"resource".as_ptr()).cast(),
                g_strdup(resource).cast(),
            );
        }
    }
}

/// Adds the `resource` and the PKCE verifier to the token form. RFC 8707 §2.2:
/// the resource is named when the code is redeemed, not only at authorization.
/// A deployment that requires it at one step requires it at both (Fastmail's
/// `error=invalid_target`, seen live 2026-08-23, is the authorization part).
unsafe extern "C" fn prepare_get_token_form(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
    authorization_code: *const c_char,
    form: *mut GHashTable,
) {
    // SAFETY: EDS calls this vfunc with a valid `source` and a live `form` of
    // strings that frees its keys and values with `g_free`. It checks both
    // for NULL before the call.
    guard("JmapOAuth2Service::prepare_get_token_form", (), || unsafe {
        let uid = read_string(e_source_get_uid(source));
        let code = Zeroizing::new(read_string(authorization_code).unwrap_or_default());
        add_resource(source, form);
        // Redeem the PKCE verifier from the authorization query (RFC 7636 §4.5).
        // It is removed, not copied: a verifier is single-use.
        let has_pkce = if let Some(ref uid) = uid
            && let Some(verifier) = pkce_verifiers()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .redeem(uid, &code, Instant::now())
        {
            // Copied directly into the form's own allocation, with no
            // intermediate `CString` that is freed unwiped. EDS frees the
            // form's copy. A verifier is base64url, so it has no NUL that
            // stops `g_strndup`.
            g_hash_table_replace(
                form,
                g_strdup(c"code_verifier".as_ptr()).cast(),
                g_strndup(verifier.as_ptr().cast(), verifier.len()).cast(),
            );
            true
        } else {
            // A warning on purpose. If the authorization request had a
            // challenge, RFC 7636 section 4.6 requires the server to reject the
            // exchange of this form, and the user sees only a consent window
            // that opens again. At debug! level, logs usually do not capture
            // it, and it looks the same as the correct "this deployment did not
            // use PKCE" case. Thus the journal did not show the cause.
            tracing::warn!(
                account_uid = ?uid,
                "no stashed PKCE verifier for this account; the authorization \
                 request may have carried a challenge, in which case the server \
                 is expected to reject this code exchange"
            );
            false
        };
        tracing::debug!(
            account_uid = ?uid,
            has_pkce,
            "prepared OAuth 2.0 get token form"
        );
    });
}

/// Adds the `resource` to the refresh grant form, as [`prepare_get_token_form`]
/// does. A refresh needs no PKCE verifier.
unsafe extern "C" fn prepare_refresh_token_form(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
    refresh_token: *const c_char,
    form: *mut GHashTable,
) {
    guard(
        "JmapOAuth2Service::prepare_refresh_token_form",
        (),
        // SAFETY: EDS calls this vfunc with a valid `source`, a NUL-terminated
        // `refresh_token` and a live `form` of strings that frees its keys
        // and values with `g_free`. It checks each for NULL before the call.
        || unsafe {
            let uid = read_string(e_source_get_uid(source));
            add_resource(source, form);
            let has_refresh_token = read_string(refresh_token).is_some();
            tracing::debug!(
                account_uid = ?uid,
                has_refresh_token,
                "prepared OAuth 2.0 refresh token form"
            );
        },
    );
}

unsafe extern "C" fn get_name(_service: *mut EOAuth2Service) -> *const c_char {
    guard("JmapOAuth2Service::get_name", ptr::null(), || NAME.as_ptr())
}

/// The only string here that the user sees: the account editor's label for
/// this service. Thus it goes through [`i18n::translate_static`] and does not
/// return [`NAME`]. It has the `N_` mark for `xgettext` because this function
/// does the lookup. `provider.rs`'s strings are different: a `CamelProvider`
/// calls `dgettext` on a `'static` constant.
unsafe extern "C" fn get_display_name(_service: *mut EOAuth2Service) -> *const c_char {
    guard("JmapOAuth2Service::get_display_name", ptr::null(), || {
        i18n::translate_static(N_(c"JMAP"))
    })
}

unsafe extern "C" fn get_client_id(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
) -> *const c_char {
    // SAFETY: EDS calls this vfunc with a valid `source`; it checks that before the call.
    guard("JmapOAuth2Service::get_client_id", ptr::null(), || unsafe {
        trace_entry("get_client_id", source);
        oauth2::client_id(source)
    })
}

unsafe extern "C" fn get_client_secret(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
) -> *const c_char {
    guard(
        "JmapOAuth2Service::get_client_secret",
        ptr::null(),
        // SAFETY: EDS calls this vfunc with a valid `source`; it checks that before the call.
        || unsafe {
            trace_entry("get_client_secret", source);
            oauth2::client_secret(source)
        },
    )
}

unsafe extern "C" fn get_authentication_uri(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
) -> *const c_char {
    guard(
        "JmapOAuth2Service::get_authentication_uri",
        ptr::null(),
        // SAFETY: EDS calls this vfunc with a valid `source`; it checks that before the call.
        || unsafe {
            trace_entry("get_authentication_uri", source);
            oauth2::authorization_endpoint(source)
        },
    )
}

unsafe extern "C" fn get_refresh_uri(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
) -> *const c_char {
    guard(
        "JmapOAuth2Service::get_refresh_uri",
        ptr::null(),
        // SAFETY: EDS calls this vfunc with a valid `source`; it checks that before the call.
        || unsafe {
            trace_entry("get_refresh_uri", source);
            oauth2::token_endpoint(source)
        },
    )
}

unsafe extern "C" fn get_redirect_uri(
    _service: *mut EOAuth2Service,
    source: *mut ESource,
) -> *const c_char {
    guard(
        "JmapOAuth2Service::get_redirect_uri",
        ptr::null(),
        // SAFETY: EDS calls this vfunc with a valid `source`; it checks that before the call.
        || unsafe {
            trace_entry("get_redirect_uri", source);
            oauth2::redirect_uri(source)
        },
    )
}

/// Traces the source uid at the entry of a getter vfunc, before it reads any
/// value. Never logs a client secret or a URI: only the vfunc name and uid.
///
/// # Safety
///
/// `source` must be a valid `ESource`, as each getter vfunc's own contract
/// requires.
unsafe fn trace_entry(vfunc: &str, source: *mut ESource) {
    // SAFETY: the caller's contract applies.
    let uid = unsafe { read_string(e_source_get_uid(source)) };
    tracing::trace!(account_uid = uid.as_deref(), vfunc, "vfunc entered");
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use zeroize::Zeroizing;

    use super::{
        MAX_STATES_PER_ACCOUNT, States, VERIFIER_LIFETIME, Verifiers, new_state, response_state,
    };

    #[test]
    fn the_response_state_comes_from_the_part_that_holds_the_response() {
        let state = |uri: &str| response_state(uri);
        assert_eq!(
            state("https://c.example/cb?code=x&state=s1").as_deref(),
            Some("s1")
        );
        assert_eq!(
            state("https://c.example/cb#code=x&state=s1").as_deref(),
            Some("s1")
        );
        assert_eq!(
            state("https://c.example/cb?error=e&state=s1").as_deref(),
            Some("s1")
        );
        assert_eq!(
            state("https://c.example/cb?state=a&code=x#state=b").as_deref(),
            Some("a")
        );
        assert_eq!(
            state("https://c.example/cb?state=a#code=x").as_deref(),
            Some("")
        );
        assert_eq!(state("https://c.example/cb?code=x").as_deref(), Some(""));
        assert_eq!(state("https://c.example/cb?state=a"), None, "no response");
        assert_eq!(
            state("https://c.example/cb?code=&state=a"),
            None,
            "an empty code"
        );
        assert_eq!(
            state("org.gnome:/cb?code=x&state=a%2Bb+c").as_deref(),
            Some("a+b c")
        );
        assert_eq!(
            state("https://c.example/cb?code=x&state=%zz").as_deref(),
            Some("")
        );
        assert_eq!(
            state("https://c.example/cb?code=x&state=a&state=b").as_deref(),
            Some("b")
        );
    }

    #[test]
    fn a_state_is_valid_only_for_its_account_and_its_lifetime() {
        let then = Instant::now();
        let mut states = States::default();
        states.issue("uid".to_owned(), "s1".to_owned(), then);
        assert!(states.was_issued("uid", "s1", then));
        assert!(states.was_issued("uid", "s1", then), "not single-use");
        assert!(!states.was_issued("other", "s1", then));
        assert!(!states.was_issued("uid", "s2", then));
        assert!(!states.was_issued("uid", "s1", then + VERIFIER_LIFETIME));
    }

    #[test]
    fn only_the_newest_states_of_an_account_are_kept() {
        let now = Instant::now();
        let mut states = States::default();
        for index in 0..=MAX_STATES_PER_ACCOUNT {
            states.issue("uid".to_owned(), index.to_string(), now);
        }
        assert!(!states.was_issued("uid", "0", now));
        assert!(states.was_issued("uid", "1", now));
        assert!(states.was_issued("uid", &MAX_STATES_PER_ACCOUNT.to_string(), now));
    }

    #[test]
    fn a_new_state_is_hex_and_different_each_time() {
        let state = new_state();
        assert_eq!(state.len(), 32);
        assert!(state.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(state, new_state());
    }

    fn secret(value: &str) -> Zeroizing<String> {
        Zeroizing::new(value.to_owned())
    }

    #[test]
    fn a_verifier_is_redeemed_once_as_a_wiping_secret() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash("uid".to_owned(), "s-first".to_owned(), secret("first"), now);
        // The type annotation is the test: a value that leaves the map wipes itself.
        let redeemed: Zeroizing<String> = verifiers.redeem("uid", "code", now).expect("stashed");
        assert_eq!(redeemed.as_str(), "first");
        assert!(verifiers.redeem("uid", "code", now).is_none(), "single-use");
    }

    #[test]
    fn a_repeated_authorization_keeps_the_earlier_verifiers() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash("uid".to_owned(), "s-first".to_owned(), secret("first"), now);
        verifiers.stash(
            "uid".to_owned(),
            "s-second".to_owned(),
            secret("second"),
            now,
        );
        assert_eq!(verifiers.len(), 2);
        verifiers.choose(
            "uid".to_owned(),
            "s-first".to_owned(),
            "code".to_owned(),
            now,
        );
        assert_eq!(
            verifiers
                .redeem("uid", "code", now)
                .expect("stashed")
                .as_str(),
            "first"
        );
        assert_eq!(verifiers.len(), 0, "the exchange ends the flow");
        assert!(verifiers.redeem("uid", "code", now).is_none(), "single-use");
    }

    #[test]
    fn with_no_chosen_state_the_newest_verifier_is_redeemed() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash("uid".to_owned(), "s-first".to_owned(), secret("first"), now);
        verifiers.stash(
            "uid".to_owned(),
            "s-second".to_owned(),
            secret("second"),
            now,
        );
        assert_eq!(
            verifiers
                .redeem("uid", "code", now)
                .expect("stashed")
                .as_str(),
            "second"
        );
    }

    #[test]
    fn two_sign_ins_of_one_account_that_end_together_keep_their_verifiers() {
        for order in [["a", "b"], ["b", "a"]] {
            let now = Instant::now();
            let mut verifiers = Verifiers::default();
            for name in ["a", "b", "abandoned"] {
                verifiers.stash("uid".to_owned(), name.to_owned(), secret(name), now);
            }
            for name in ["a", "b"] {
                let code = format!("code-{name}");
                verifiers.choose("uid".to_owned(), name.to_owned(), code, now);
            }
            for name in order {
                let verifier = verifiers.redeem("uid", &format!("code-{name}"), now);
                assert_eq!(verifier.expect("stashed").as_str(), name);
            }
            assert_eq!(verifiers.len(), 0);
            assert!(verifiers.accepted.is_empty());
        }
    }

    #[test]
    fn an_accepted_code_that_nobody_exchanges_is_evicted() {
        let then = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.choose("uid".to_owned(), "s".to_owned(), "code".to_owned(), then);
        verifiers.stash(
            "other".to_owned(),
            "s".to_owned(),
            secret("v"),
            then + VERIFIER_LIFETIME,
        );
        assert!(verifiers.accepted.is_empty());
    }

    #[test]
    fn a_chosen_state_with_no_verifier_redeems_nothing() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash("uid".to_owned(), "s-first".to_owned(), secret("first"), now);
        verifiers.choose(
            "uid".to_owned(),
            "s-unknown".to_owned(),
            "code".to_owned(),
            now,
        );
        assert!(
            verifiers.redeem("uid", "code", now).is_none(),
            "not another URI's verifier"
        );
        assert_eq!(verifiers.len(), 0);
    }

    #[test]
    fn only_the_newest_verifiers_of_an_account_are_kept() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        for index in 0..=MAX_STATES_PER_ACCOUNT {
            verifiers.stash("uid".to_owned(), index.to_string(), secret("v"), now);
        }
        assert_eq!(verifiers.len(), MAX_STATES_PER_ACCOUNT);
        verifiers.choose("uid".to_owned(), "0".to_owned(), "code".to_owned(), now);
        assert!(
            verifiers.redeem("uid", "code", now).is_none(),
            "the oldest is gone"
        );
        for index in 1..=MAX_STATES_PER_ACCOUNT {
            verifiers.stash("uid".to_owned(), index.to_string(), secret("v"), now);
        }
        verifiers.choose("uid".to_owned(), "1".to_owned(), "code".to_owned(), now);
        assert!(verifiers.redeem("uid", "code", now).is_some());
    }

    #[test]
    fn a_stash_with_a_known_state_replaces_its_verifier() {
        let now = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash("uid".to_owned(), "s".to_owned(), secret("first"), now);
        verifiers.stash("uid".to_owned(), "s".to_owned(), secret("second"), now);
        assert_eq!(verifiers.len(), 1);
        verifiers.choose("uid".to_owned(), "s".to_owned(), "code".to_owned(), now);
        assert_eq!(
            verifiers
                .redeem("uid", "code", now)
                .expect("stashed")
                .as_str(),
            "second"
        );
    }

    #[test]
    fn a_verifier_is_redeemable_until_its_lifetime_ends() {
        let then = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash(
            "uid".to_owned(),
            "s-first".to_owned(),
            secret("first"),
            then,
        );
        let just_in_time = then + VERIFIER_LIFETIME - Duration::from_secs(1);
        assert!(verifiers.redeem("uid", "code", just_in_time).is_some());

        verifiers.stash(
            "uid".to_owned(),
            "s-first".to_owned(),
            secret("first"),
            then,
        );
        assert!(
            verifiers
                .redeem("uid", "code", then + VERIFIER_LIFETIME)
                .is_none(),
            "a verifier at the end of its lifetime belongs to an abandoned consent"
        );
    }

    #[test]
    fn an_abandoned_verifier_is_evicted_by_another_accounts_stash() {
        let then = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash(
            "abandoned".to_owned(),
            "s-first".to_owned(),
            secret("first"),
            then,
        );
        verifiers.stash(
            "recent".to_owned(),
            "s-second".to_owned(),
            secret("second"),
            then,
        );
        let later = then + VERIFIER_LIFETIME;
        verifiers.stash(
            "next".to_owned(),
            "s-third".to_owned(),
            secret("third"),
            later,
        );
        assert_eq!(verifiers.len(), 1, "only the fresh stash survives");
        assert!(verifiers.redeem("next", "code", later).is_some());
    }

    #[test]
    fn an_abandoned_verifier_is_evicted_by_another_accounts_redeem() {
        let then = Instant::now();
        let mut verifiers = Verifiers::default();
        verifiers.stash(
            "abandoned".to_owned(),
            "s-first".to_owned(),
            secret("first"),
            then,
        );
        assert!(
            verifiers
                .redeem("other", "code", then + VERIFIER_LIFETIME)
                .is_none()
        );
        assert_eq!(verifiers.len(), 0);
    }

    #[test]
    fn the_lifetime_outlasts_the_recommended_code_lifetime() {
        // RFC 6749 section 4.1.2 recommends ten minutes or less for the code
        // only. The consent page comes before the code.
        assert!(VERIFIER_LIFETIME > Duration::from_secs(10 * 60));
    }
}
