// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `CamelProvider` this module hands to Camel.
//!
//! A provider is a plain C struct, not a GObject: Camel takes the pointer in
//! [`camel_provider_register`] and keeps it for the life of the process without
//! copying it, so whatever this module registers has to stay put and stay
//! valid. Everything the struct points at is therefore either a `'static` C
//! string literal or a `GType`, and the struct itself is leaked on purpose —
//! see [`register`].
//!
//! Registering it is also the only thing the struct does. It carries no
//! behaviour; it says which protocol Camel should route to this module, what
//! Evolution is allowed to offer a JMAP account as, and which types to
//! instantiate. The behaviour lives in those types.

use std::ffi::CStr;
use std::ptr;
use std::sync::OnceLock;

use eds_sys::{
    CAMEL_PROVIDER_CONF_CHECKBOX, CAMEL_PROVIDER_CONF_END, CAMEL_PROVIDER_CONF_SECTION_END,
    CAMEL_PROVIDER_CONF_SECTION_START, CAMEL_PROVIDER_IS_EXTERNAL, CAMEL_PROVIDER_IS_REMOTE,
    CAMEL_PROVIDER_IS_SOURCE, CAMEL_PROVIDER_IS_STORAGE, CAMEL_PROVIDER_STORE,
    CAMEL_PROVIDER_SUPPORTS_SSL, CAMEL_PROVIDER_TRANSPORT, CAMEL_URL_ALLOW_AUTH,
    CAMEL_URL_ALLOW_PASSWORD, CAMEL_URL_ALLOW_PATH, CAMEL_URL_ALLOW_PORT, CAMEL_URL_ALLOW_USER,
    CAMEL_URL_NEED_HOST, CamelProvider, CamelProviderConfEntry, CamelProviderConfType,
    CamelProviderFlags, CamelProviderURLFlags, camel_provider_register,
};
use glib_sys::g_list_append;
use gobject_sys::G_TYPE_INVALID;
use jmap_backend_core::forever::Forever;
use jmap_backend_core::i18n::{DOMAIN, N_};

use crate::sasl::{auth_type, sasl_type};
use crate::store::store_type;
use crate::transport::transport_type;

/// The protocol Camel keys its provider table by.
///
/// It is also the first line of `libcameljmap.urls`, which is how Camel knows
/// to dlopen this module in the first place, and the `BackendName` an account's
/// `.source` file names. `tests/provider.rs` checks the file against this
/// constant so the two cannot drift.
pub const PROTOCOL: &CStr = jmap_backend_core::BACKEND_NAME;

/// What the account type is called in the list Evolution offers.
///
/// Marked with [`N_`] rather than looked up, because the lookup is not ours to
/// make: Camel calls `dgettext` on this string with the provider's
/// `translation_domain` — [`DOMAIN`], bound by this module's entry point —
/// every time it displays it. Translating it here instead would freeze it into
/// whatever locale was current when the module happened to be dlopened.
///
/// A protocol name is not something a language translates, and it is in the
/// catalogue anyway: a translator whose script is not Latin can only
/// transliterate it if it is there to transliterate, and a msgid nobody changes
/// costs a translator one glance.
// TRANSLATORS: the name of an account type, in the list of account types
// Evolution offers when adding an account. A protocol name — leave it as it is
// unless your language writes it in another script.
const NAME: &CStr = N_(c"JMAP");

/// The one-line description shown beneath [`NAME`] in that same list.
///
/// Translated by Camel, for the reason given there.
// TRANSLATORS: the one-line description of the "JMAP" account type, shown
// beneath its name in the list of account types.
const DESCRIPTION: &CStr = N_(c"For reading and storing mail on JMAP servers.");

/// What Evolution may offer a JMAP account as.
///
/// `IS_SOURCE` and `IS_STORAGE` are the two that decide whether the account can
/// receive mail and whether its folders appear in the tree; without them the
/// provider loads and does nothing visible. `SUPPORTS_SSL` is not a claim that
/// the connection is encrypted — it is a claim that the *user may choose* an
/// encrypted one, which is what puts the security options in the account
/// dialog. Refusing plaintext to anywhere but localhost stays where it can
/// actually be enforced, in the client.
///
/// `IS_EXTERNAL` (`camel-enums.h`: "Provider appears in the folder tree but is
/// not created by the mail component") is set for the same reason EWS sets it
/// on its own provider: this store never comes from the mail component's own
/// New Mail Account wizard, which is what that flag distinguishes. The mail
/// child here always originates from a collection account's `ESource`
/// extensions ([`crate::server`], via the collection backend).
const FLAGS: CamelProviderFlags = (CAMEL_PROVIDER_IS_REMOTE
    | CAMEL_PROVIDER_IS_EXTERNAL
    | CAMEL_PROVIDER_IS_SOURCE
    | CAMEL_PROVIDER_IS_STORAGE
    | CAMEL_PROVIDER_SUPPORTS_SSL) as CamelProviderFlags;

/// Which parts of an account URL mean anything for JMAP.
///
/// `NEED_HOST` rather than `ALLOW_HOST`: there is no local flavour of JMAP, so
/// an account without a server is not a degraded account, it is not an account.
/// `ALLOW_PATH` because a JMAP session lives at a path — `/.well-known/jmap` by
/// convention, but only by convention. The credential parts are `ALLOW` and not
/// `NEED` because on this backend they come from `ESourceAuthentication` and
/// libsecret, not from anything typed into a URL.
const URL_FLAGS: CamelProviderURLFlags = (CAMEL_URL_NEED_HOST
    | CAMEL_URL_ALLOW_PORT
    | CAMEL_URL_ALLOW_PATH
    | CAMEL_URL_ALLOW_USER
    | CAMEL_URL_ALLOW_AUTH
    | CAMEL_URL_ALLOW_PASSWORD) as CamelProviderURLFlags;

/// The account options that the account editor shows on its Receiving
/// Options page, as a leaked array that ends with `CAMEL_PROVIDER_CONF_END`.
///
/// The editor binds each check box to the settings property with the same
/// name. `stay-synchronized` is a property of `CamelOfflineSettings`, and
/// [`crate::offline_sync`] reads it. IMAPX and EWS offer the same check box,
/// off by default.
///
/// The array is leaked, not `static`: `camel_provider_register` writes the
/// translated text into each entry, and Camel keeps the pointer for the life
/// of the process.
fn extra_conf() -> *mut CamelProviderConfEntry {
    fn entry(
        type_: CamelProviderConfType,
        name: Option<&'static CStr>,
        text: Option<&'static CStr>,
        value: Option<&'static CStr>,
    ) -> CamelProviderConfEntry {
        let raw = |string: Option<&'static CStr>| string.map_or(ptr::null(), CStr::as_ptr);
        CamelProviderConfEntry {
            type_,
            name: raw(name),
            depname: ptr::null(),
            text: raw(text),
            value: raw(value),
        }
    }
    let entries = vec![
        entry(
            CAMEL_PROVIDER_CONF_SECTION_START,
            Some(c"general"),
            // TRANSLATORS: the title of a group of account options.
            Some(N_(c"Options")),
            None,
        ),
        entry(
            CAMEL_PROVIDER_CONF_CHECKBOX,
            Some(c"stay-synchronized"),
            // TRANSLATORS: an account option. When it is on, all mail of all
            // folders is copied to the computer, for use offline.
            Some(N_(c"Synchroni_ze remote mail locally in all folders")),
            Some(c"0"),
        ),
        entry(CAMEL_PROVIDER_CONF_SECTION_END, None, None, None),
        entry(CAMEL_PROVIDER_CONF_END, None, None, None),
    ];
    Box::leak(entries.into_boxed_slice()).as_mut_ptr()
}

/// The registered provider, a pointer Camel and this module both hold.
static PROVIDER: OnceLock<Forever<CamelProvider>> = OnceLock::new();

/// Builds the provider and hands it to Camel, once per process.
///
/// Returns the registered struct, which is `'static` because it is leaked: a
/// `Box` that is never reclaimed. That is deliberate and not a leak in the
/// sense that matters — Camel stores the bare pointer in a table it never
/// clears, and a provider it can still hand out through `camel_provider_get`
/// after the module dropped the allocation would be a use-after-free in some
/// other process's mail client.
///
/// Idempotent because the entry point is not guaranteed to be reached only
/// once. A second call that built a second struct would leave Camel's table
/// pointing at one of them while earlier callers held the other — two
/// providers for one protocol, disagreeing about nothing today and about the
/// transport slot tomorrow.
pub fn register() -> &'static CamelProvider {
    let registered = PROVIDER.get_or_init(|| {
        // Resolved before the struct is built rather than inside it: both types
        // have to exist before Camel can be told to instantiate them.
        let store = store_type();
        // The mail the account sends, as against the mail it holds. Two
        // services with no pointer between them, which is Camel's shape rather
        // than JMAP's — see `crate::transport`. Naming the type here is only
        // safe because its class installs `send_to_sync`: Camel dispatches
        // sending through the class, and a transport slot naming a type that
        // cannot send is a GLib critical the first time the user presses Send.
        let transport = transport_type();

        let mut object_types = [G_TYPE_INVALID; 2];
        object_types[CAMEL_PROVIDER_STORE as usize] = store;
        object_types[CAMEL_PROVIDER_TRANSPORT as usize] = transport;

        // Registering the mechanism type *is* publishing the mechanism —
        // `camel_sasl_authtype` walks `CAMEL_TYPE_SASL`'s children rather than
        // consulting a table anything adds to, so this call is what makes the
        // lookup answer. Done here, alongside the other two types, because
        // this is the one function Camel is guaranteed to have reached before
        // anything can authenticate a JMAP account.
        sasl_type();
        // SAFETY: appending to a NULL list allocates a fresh one, and the
        // element is `crate::sasl`'s `'static` auth type. The list is never
        // freed, which is what `authtypes` below requires.
        let authtypes = unsafe { g_list_append(ptr::null_mut(), auth_type().cast()) };

        let provider = Box::new(CamelProvider {
            protocol: PROTOCOL.as_ptr(),
            name: NAME.as_ptr(),
            description: DESCRIPTION.as_ptr(),
            // Exactly "mail": evolution-mail filters the provider list by this
            // string, so anything else is a provider that loads and is never
            // offered.
            domain: c"mail".as_ptr(),
            flags: FLAGS,
            url_flags: URL_FLAGS,
            // The options of the Receiving Options page of the account
            // editor. See [`extra_conf`].
            extra_conf: extra_conf(),
            port_entries: ptr::null_mut(),
            // Camel's offer to guess an account's settings from an address.
            // Nothing to guess here: a JMAP account is discovered from its
            // session object, which is [`crate::server`]'s job and needs a
            // connection rather than a callback on a struct. Dropped from the
            // struct in EDS 3.58, so on a newer EDS there is not even a slot
            // to decline: see the note on `url_equal`.
            #[cfg(camel_provider_auto_detect)]
            auto_detect: None,
            object_types,
            // The mechanisms the provider advertises, which for this one is
            // exactly [`crate::sasl`]'s. Not a claim that a SASL exchange
            // happens — authentication is Bearer or Basic over HTTPS — but the
            // list `EAuthComboBox` builds the account editor's
            // *Authentication type* combo from, so a NULL here is an account
            // whose OAuth 2.0 choice the editor cannot show or offer.
            //
            // The list is leaked with the struct, and for the same reason: the
            // pointer is read out of Camel's table for as long as the process
            // runs. `g_list_append` on a NULL list allocates the first (and
            // only) link.
            authtypes,
            // Only consulted by the CamelURL-keyed service cache, which
            // nothing reaches on a registry-configured account; NULL makes
            // Camel use its own defaults.
            //
            // EDS 3.60 removed these two fields, and 3.58 `auto_detect`. The
            // fields are
            // `#[cfg]`-gated rather than the struct being built from zeroed
            // memory on purpose: naming every field keeps this a struct
            // literal, so a field some future EDS *adds* is a compile error
            // here instead of a silent NULL, which is the whole point of the
            // version matrix in `docs/eds-version-matrix.md`.
            #[cfg(camel_provider_url_helpers)]
            url_hash: None,
            #[cfg(camel_provider_url_helpers)]
            url_equal: None,
            // Not NULL, which in this struct means "a provider in the EDS
            // source tree, translated with EDS's catalogue". These strings are
            // ours, so the domain is ours — the same constant the module's
            // entry point binds, because Camel looking a name up in a domain
            // nothing bound would search the host process's idea of where
            // catalogues live. There is no catalogue installed under this
            // domain yet, and gettext falls back to the untranslated string
            // when there is none, which is the honest outcome.
            translation_domain: DOMAIN.as_ptr(),
            priv_: ptr::null_mut(),
        });

        let provider = Box::into_raw(provider);
        // SAFETY: the struct is leaked, so it outlives the call and every
        // later `camel_provider_get`; every pointer in it is 'static.
        unsafe { camel_provider_register(provider) };
        // SAFETY: leaked, so nothing can free it or move it, and nothing
        // writes to it after registration, which happens before it is
        // published.
        unsafe { Forever::new(provider) }
    });

    // SAFETY: the pointer came from `Box::into_raw` above, was never freed,
    // and is not written to after registration.
    unsafe { &*registered.as_ptr() }
}
