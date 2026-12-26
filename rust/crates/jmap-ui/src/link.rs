// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The connection from the `ESource` of an account to a connected client.
//! All features use this module.
//!
//! The vacation page connects from the collection source of the editor.
//! Scheduled send connects from the parent of the transport source.
//! All functions here block on the network or on libsecret. Thus they run
//! only on worker threads ([`crate::dispatch`], or a `GTask` thread for a
//! page submit).
//!
//! The connection procedure is the same as in the backends. `SourceConfig`
//! reads `[Authentication]`/`[Security]` from the source. The credentials
//! have three branches on the authentication method, as
//! `jmap-backend-core::connect` describes:
//!
//! - OAuth 2.0 through `e_source_get_oauth2_access_token_sync`. This works
//!   in the Evolution shell because `jmap_config::module::load` registers
//!   the `EOAuth2Service` there.
//! - An API token from the stored secret.
//! - A password from the stored secret.
//!
//! This module does *not* use the prompt mechanism of EDS. A settings page
//! has no `ESourceCredentialsProvider`. Thus, for an account with no stored
//! secret, this module reports an error and does not prompt. An empty stored
//! secret is sent, as in the backends. If the server refuses it, the 401
//! gives the error.

use std::ffi::{CStr, c_char};
use std::ptr;
use std::time::Duration;

use eds_sys::{ESource, e_source_lookup_password_sync};
use evo_sys::{e_shell_get_default, e_shell_get_network_available, e_shell_get_online};
use glib_sys::{GError, GFALSE, g_error_free, g_free, gpointer};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::deadline::DeadlineCancellable;
use jmap_backend_core::i18n::{translate, translate_with};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::oauth2::TOKEN_FETCH_TOTAL;
use jmap_backend_core::{connect, oauth2, retry, source};
use jmap_client::{Client, Credentials};

use jmap_collection_sync::resources::visible_text;

use crate::session_cache::AccountFeatures;

/// A [`jmap_client::Error`] as a text for a user.
///
/// The `Display` of `Error` is for a log. "HTTP 401" is correct but tells a
/// user nothing, and a user reported this problem. This function gives
/// separate texts for the errors that a user can correct. For all other
/// errors, it uses the `Display` text, which names the layer that failed.
pub fn describe(error: &jmap_client::Error) -> String {
    match error {
        // Only after a token refresh failed (see `AccountLink::call`): the user must sign in again.
        jmap_client::Error::Http { status: 401, .. } => translate(
            c"the server rejected the account's credentials: it may need to be signed in again",
        ),
        jmap_client::Error::Http { status: 403, .. } => {
            translate(c"the server refused: this account is not allowed to do that")
        }
        jmap_client::Error::Http { status: 429, .. } | jmap_client::Error::RateLimited { .. } => {
            describe_rate_limit(error)
        }
        jmap_client::Error::Transport(detail) | jmap_client::Error::Unreachable(detail) => translate_with(
            // TRANSLATORS: %1$s is the network error the transport reported.
            c"the server could not be reached: %1$s",
            &[detail],
        ),
        jmap_client::Error::Set(set_error) => {
            let detail = set_error
                .description
                .as_deref()
                .and_then(visible_text)
                .or_else(|| visible_text(&set_error.error_type))
                .unwrap_or_else(no_reason);
            // TRANSLATORS: %1$s is the reason the mail server gave.
            translate_with(c"the server rejected the change: %1$s", &[&detail])
        }
        // The token is not rejected. The transport did not send the
        // credentials on a redirect to a different host (RFC 7235), and that
        // host answered 401. A new sign-in does not correct this.
        jmap_client::Error::RedirectCredentialsWithheld { requested, followed } => translate_with(
            // TRANSLATORS: %1$s and %2$s are the URLs the server redirected
            // between; they differ in host.
            c"the server at %1$s redirected to %2$s, a different host, so its credentials were not sent there: check the account's host setting",
            &[requested, followed],
        ),
        other => visible_text(&other.to_string()).unwrap_or_else(no_reason),
    }
}

/// [`describe`] for a refused message. The type of the refusal is in the text
/// too, because the administrator of the server needs it.
pub fn describe_submission(error: &jmap_client::Error) -> String {
    if let jmap_client::Error::Set(refusal) = error
        && let Some(error_type) = visible_text(&refusal.error_type)
        && let Some(description) = refusal.description.as_deref().and_then(visible_text)
    {
        return translate_with(
            // TRANSLATORS: %1$s is the type of the refusal, an English keyword
            // such as "forbiddenFrom". %2$s is the reason the mail server gave.
            c"the server refused the message: %1$s (%2$s)",
            &[&error_type, &description],
        );
    }
    describe(error)
}

/// The reason to show when the server sent no visible text.
pub(crate) fn no_reason() -> String {
    // TRANSLATORS: the reason of a refused request when the server sent no readable reason.
    translate(c"the server gave no reason.")
}

/// The sentence for a rate-limited request: the wait time first, as a
/// sentence a user can act on, then the server's own reason in full. The
/// `Display` text already names the wait once, in a log-shaped form; this
/// keeps the whole text rather than trying to strip that out, so no detail
/// of a server's reason is ever cut.
fn describe_rate_limit(error: &jmap_client::Error) -> String {
    let detail = visible_text(&error.to_string()).unwrap_or_else(no_reason);
    match error.rate_limit_retry_after() {
        Some(wait) => translate_with(
            // TRANSLATORS: %1$s is the number of seconds to wait; %2$s is what the mail server said.
            c"the server is busy. Wait %1$s seconds, then try again: %2$s",
            &[&wait.as_secs().to_string(), &detail],
        ),
        None => translate_with(
            // TRANSLATORS: %1$s is what the mail server said.
            c"the server is busy. Try again later: %1$s",
            &[&detail],
        ),
    }
}

/// Whether the shell is offline: the user chose File > Work Offline, or no
/// network is reachable. A page checks this before its own network call, so
/// it can report "you are offline" at once instead of waiting out the
/// connection timeout and then showing a generic transport-error sentence.
///
/// A missing shell singleton (no shell instance running) is treated as
/// online: there is no evidence either way.
///
/// # Safety
///
/// Must run on the main loop: it reads the shell's `online` and
/// `network-available` properties, which are only ever written from there.
pub unsafe fn shell_is_offline() -> bool {
    #[cfg(test)]
    if let Some(offline) = SHELL_OFFLINE_IN_TEST.get() {
        return offline;
    }
    // SAFETY: the process owns the shell singleton, the same call
    // `connect_source_of` and `shown_views` already make.
    let shell = unsafe { e_shell_get_default() };
    if shell.is_null() {
        return false;
    }
    // SAFETY: `shell` is non-null, checked above, and lives for the process.
    unsafe { e_shell_get_online(shell) == GFALSE || e_shell_get_network_available(shell) == GFALSE }
}

/// The shell singleton, or NULL when no shell runs. A page watches its
/// `online` and `network-available` properties.
///
/// In a test, this is the stand-in object of a [`TestShell`] on this thread.
///
/// # Safety
///
/// Call on the main loop.
pub(crate) unsafe fn default_shell() -> *mut gobject_sys::GObject {
    #[cfg(test)]
    {
        let shell = TEST_SHELL.get();
        if !shell.is_null() {
            return shell;
        }
    }
    // SAFETY: no arguments; the shell singleton is NULL or lives for the process.
    unsafe { e_shell_get_default().cast() }
}

/// Connects `handler` to `notify::online` and `notify::network-available` of
/// the shell, with `object` as its data. The dispose of `object` removes both
/// connections. A NULL shell connects nothing.
///
/// # Safety
///
/// `object` must be live, and `shell` NULL or a live shell. `handler` must
/// accept `object` as its last argument. Call on the main loop.
pub(crate) unsafe fn watch_shell(
    shell: *mut gobject_sys::GObject,
    object: *mut gobject_sys::GObject,
    handler: unsafe extern "C" fn(*mut gobject_sys::GObject, gpointer, gpointer),
) {
    if shell.is_null() {
        return;
    }
    for signal in [c"notify::online", c"notify::network-available"] {
        // SAFETY: both objects are live, per the contract. The connection
        // ends when either object is disposed.
        unsafe {
            gobject_sys::g_signal_connect_object(
                shell.cast(),
                signal.as_ptr(),
                gcallback(handler),
                object,
                gobject_sys::G_CONNECT_DEFAULT,
            )
        };
    }
}

#[cfg(test)]
thread_local! {
    /// The stand-in shell of [`default_shell`] in a test, or NULL.
    static TEST_SHELL: std::cell::Cell<*mut gobject_sys::GObject> =
        const { std::cell::Cell::new(ptr::null_mut()) };
}

/// A plain object that stands in for the shell on this thread until the drop.
/// A page that is built while it exists watches it, as it watches the shell.
#[cfg(test)]
pub(crate) struct TestShell {
    object: *mut gobject_sys::GObject,
    _offline: ShellOffline,
}

#[cfg(test)]
impl TestShell {
    /// Installs a stand-in shell that is online or offline.
    pub(crate) fn install(offline: bool) -> Self {
        // SAFETY: a new plain object; this guard owns the one reference.
        let object = unsafe {
            gobject_sys::g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            )
        };
        TEST_SHELL.set(object);
        Self {
            object,
            _offline: ShellOffline::set(offline),
        }
    }

    /// Changes the online state and emits `notify::online`, as the shell does.
    ///
    /// # Safety
    ///
    /// Call on the main loop of the test.
    pub(crate) unsafe fn set_offline(&self, offline: bool) {
        SHELL_OFFLINE_IN_TEST.set(Some(offline));
        // SAFETY: the object is live until the drop. A handler of `notify`
        // ignores the pspec, but the signal needs a valid one.
        unsafe {
            let pspec = gobject_sys::g_param_spec_boolean(
                c"online".as_ptr(),
                ptr::null(),
                ptr::null(),
                GFALSE,
                gobject_sys::G_PARAM_READABLE,
            );
            gobject_sys::g_param_spec_ref_sink(pspec);
            gobject_sys::g_signal_emit_by_name(self.object, c"notify::online".as_ptr(), pspec);
            gobject_sys::g_param_spec_unref(pspec);
        }
    }
}

#[cfg(test)]
impl Drop for TestShell {
    fn drop(&mut self) {
        TEST_SHELL.set(ptr::null_mut());
        // SAFETY: the reference that `install` took.
        unsafe { gobject_sys::g_object_unref(self.object) };
    }
}

#[cfg(test)]
thread_local! {
    /// The answer of [`shell_is_offline`] in a test. A test has no shell.
    static SHELL_OFFLINE_IN_TEST: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Sets the answer of [`shell_is_offline`] on this thread until the drop.
#[cfg(test)]
pub(crate) struct ShellOffline;

#[cfg(test)]
impl ShellOffline {
    pub(crate) fn set(offline: bool) -> Self {
        SHELL_OFFLINE_IN_TEST.set(Some(offline));
        Self
    }
}

#[cfg(test)]
impl Drop for ShellOffline {
    fn drop(&mut self) {
        SHELL_OFFLINE_IN_TEST.set(None);
    }
}

/// The outcome of a page's connect-and-load worker: either the server
/// answered, the shell was offline so the page never tried, or the attempt
/// failed. Kept separate from an ordinary load error so a page can show its
/// own "you are offline" message instead of a transport-error sentence built
/// around a timeout that never actually ran.
pub enum LoadOutcome<T> {
    Loaded(T),
    Offline,
    Failed(String),
}

/// A connected client and the session data about its account.
///
/// This is the connection of a page to the server. The load and all later
/// submits share it through an `Arc`.
pub struct AccountLink {
    pub client: Client,
    pub features: AccountFeatures,
    /// The source of this connection. It stays alive so that
    /// [`AccountLink::call`] can refresh and install an expired OAuth 2.0
    /// access token. `None` for a method whose credential does not expire
    /// (a stored password, an API token). For such a method, a 401 means
    /// that the credential is wrong, not old.
    refreshable: Option<SendSource>,
}

/// An owned `ESource` reference that can move to a worker thread, or stay in
/// an [`AccountLink`] that threads share. The drop releases the reference, on
/// the thread that drops it.
///
/// `ESource` is a GObject, so its reference count is atomic. The getters
/// that this crate calls take the property lock of the source. The EDS
/// backends read their sources from worker threads on the same basis.
pub(crate) struct SendSource(*mut ESource);

// SAFETY: see the doc of the type. Reference counting is thread-safe, and
// EDS itself makes each call through the pointer from its worker threads.
unsafe impl Send for SendSource {}
// SAFETY: a shared reference gives only the pointer. The calls through it are
// thread-safe, as for `Send`.
unsafe impl Sync for SendSource {}

impl SendSource {
    /// Take ownership of `source`, a reference that the caller owns.
    ///
    /// # Safety
    ///
    /// `source` must be a live `ESource`, and the caller must own the
    /// reference and give it away. The wrapper releases it one time, on drop.
    pub(crate) unsafe fn adopt(source: *mut ESource) -> Self {
        Self(source)
    }

    /// The source. It stays alive while `self` is alive.
    pub(crate) fn as_ptr(&self) -> *mut ESource {
        self.0
    }

    /// A second reference to the same source.
    pub(crate) fn another_ref(&self) -> Self {
        // SAFETY: `self` keeps the source alive. The new wrapper owns the
        // new reference and releases it one time, on drop.
        Self(unsafe { gobject_sys::g_object_ref(self.0.cast()).cast() })
    }
}

impl Drop for SendSource {
    fn drop(&mut self) {
        // SAFETY: the reference that `adopt` took, released one time.
        unsafe { gobject_sys::g_object_unref(self.0.cast()) };
    }
}

impl AccountLink {
    /// A link on a client that is already connected, with no token to refresh.
    ///
    /// A test against the mock uses this (no `ESource`, no OAuth 2.0). By
    /// design, this is the only constructor other than [`connect_account`].
    pub fn without_refresh(client: Client, features: AccountFeatures) -> Self {
        Self {
            client,
            features,
            refreshable: None,
        }
    }

    /// Run one JMAP call. If the server answers 401, refresh the OAuth 2.0
    /// access token of the account and try the call again one time.
    ///
    /// The EDS backends use the same control flow
    /// ([`jmap_backend_core::retry::retry_once_after`]). It lets a session
    /// continue after its token expires. Fastmail access tokens last
    /// approximately one hour. An account editor or a composer can stay open
    /// much longer, and the stored refresh token stays valid. Without this
    /// method, a save after one hour fails with a 401. Before this method
    /// existed, that failure occurred.
    ///
    /// All server calls in this crate go through this method. Do not call
    /// `link.client` directly: this method exists to prevent that bug.
    pub fn call<T>(
        &self,
        mut op: impl FnMut(&Client) -> Result<T, jmap_client::Error>,
    ) -> Result<T, jmap_client::Error> {
        retry::retry_once_after(
            || op(&self.client),
            jmap_client::Error::is_unauthorized,
            || self.refresh_token(),
        )
    }

    /// Get a new access token and install it on the client.
    ///
    /// `false` when there is no token to refresh or the refresh failed.
    /// Then the caller reports the original 401.
    fn refresh_token(&self) -> bool {
        self.refresh_token_within(TOKEN_FETCH_TOTAL)
    }

    /// [`Self::refresh_token`] with the deadline of the token fetch as a parameter.
    fn refresh_token_within(&self, total: Duration) -> bool {
        let Some(source) = self.refreshable.as_ref() else {
            return false;
        };
        let deadline = DeadlineCancellable::new(total);
        // SAFETY: a live source, which `SendSource` keeps referenced for the
        // life of this link, and a cancellable that `deadline` keeps alive.
        match unsafe { oauth2::access_token(source.as_ptr(), deadline.as_ptr()) } {
            Ok(token) => {
                tracing::debug!("refreshed the UI module's OAuth 2.0 access token");
                self.client.set_credentials(Credentials::bearer(token));
                true
            }
            Err(failure) => {
                let timed_out = deadline.expired();
                tracing::debug!(%failure, timed_out, "could not refresh the access token");
                false
            }
        }
    }
}

/// Connect as the account that `source` configures.
///
/// `source` is the *collection* source of the editor if the account has one.
/// For a JMAP account, `[Authentication]` and `[Security]` are in that
/// source. Otherwise, `source` is the mail-account source.
///
/// The error is the text for the user. Most errors are the same translated
/// messages that the backends put in their `GError`s.
///
/// # Safety
///
/// `source` must be a valid `ESource`, and the caller must keep it alive for
/// the duration of the call. This function blocks: never call it on the
/// main loop.
pub unsafe fn connect_account(source: *mut ESource) -> Result<AccountLink, String> {
    // SAFETY: the contract of this function.
    unsafe { connect_account_within(source, TOKEN_FETCH_TOTAL) }
}

/// [`connect_account`] with the deadline of the token fetch as a parameter.
///
/// # Safety
///
/// As [`connect_account`].
unsafe fn connect_account_within(
    source: *mut ESource,
    total: Duration,
) -> Result<AccountLink, String> {
    // SAFETY: `source` is valid per this function's contract.
    let config = unsafe { source::SourceConfig::from_source(source) }
        .map_err(|failure| gerror_message(failure.to_gerror()))?;

    // SAFETY: as above. The backends choose the method with the same function.
    let scheme = unsafe { connect::AuthScheme::of(source) };
    // Only the API-token and password schemes call this libsecret lookup.
    // SAFETY: a valid source, as above.
    let password = || unsafe { stored_password(source) };
    // Only the OAuth 2.0 scheme reads the cancellable, for its token fetch.
    let deadline = DeadlineCancellable::new(total);
    // SAFETY: a valid source, as above, and a cancellable that `deadline` keeps alive.
    let credentials = unsafe {
        connect::resolve_credentials(
            source,
            scheme,
            config.user.as_deref(),
            password,
            deadline.as_ptr(),
        )
    }
    .map_err(|failure| {
        if deadline.expired() {
            // TRANSLATORS: the OAuth 2.0 service of the account gave no access token before the time limit.
            translate(c"the sign-in service did not answer in time")
        } else {
            gerror_message(failure.to_gerror())
        }
    })?;
    drop(deadline);

    let client = source::connect(&config.target, config.rebase_urls, credentials)
        .map_err(|error| error.to_string())?;

    let features = AccountFeatures::from_session(&client.session())
        .ok_or_else(|| translate(c"the session document names no usable mail account"))?;

    // Only an OAuth 2.0 credential expires. For the other methods, a 401
    // means a wrong password or token, and a retry sends the same one.
    let refreshable = (scheme == connect::AuthScheme::OAuth2).then(|| {
        // SAFETY: `source` is valid for this call, by the contract of the
        // function. The link owns the reference taken here until it drops.
        unsafe { SendSource::adopt(gobject_sys::g_object_ref(source.cast()).cast()) }
    });

    Ok(AccountLink {
        client,
        features,
        refreshable,
    })
}

/// The password (or API token) that EDS stores for `source`, if any.
///
/// # Safety
///
/// `source` must be a valid `ESource`. This function blocks (libsecret over
/// D-Bus).
unsafe fn stored_password(source: *mut ESource) -> Option<String> {
    let mut raw: *mut c_char = ptr::null_mut();
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a valid source, no cancellable, and two writable out-parameters.
    // This call owns the returned string and the returned error.
    unsafe { e_source_lookup_password_sync(source, ptr::null_mut(), &mut raw, &mut error) };
    if !error.is_null() {
        // OAuth accounts usually have no stored secret. For other accounts,
        // log the error before the connection fails with its own text.
        // SAFETY: a GError that this call owns. `message` belongs to the struct.
        let message = unsafe { read_string((*error).message) };
        tracing::debug!(?message, "no stored password for the account source");
        // SAFETY: owned, freed one time.
        unsafe { g_error_free(error) };
    }
    // SAFETY: NULL or the g_malloc string that e_source_lookup_password_sync gave.
    unsafe { owned_secret(raw) }
}

/// A copy of the stored secret `raw`. This function frees `raw`.
///
/// An empty secret stays `Some("")`, as in the backends: it is sent, and the
/// server decides. Only a missing secret gives `None`.
///
/// # Safety
///
/// `raw` must be NULL or a NUL-terminated string allocated by GLib, which
/// the caller gives to this function.
unsafe fn owned_secret(raw: *mut c_char) -> Option<String> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string that this call owns. Copied, then freed.
    let password = unsafe { CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: the GLib string that the caller gave.
    unsafe { g_free(raw.cast()) };
    Some(password)
}

/// The message of one `GError` as the text for the user. This function frees
/// the error.
///
/// The callers here (`SourceError::to_gerror`, `ConnectError::to_gerror`)
/// always give an error. For a NULL, this function returns a placeholder text
/// and does not crash, because it runs in the Evolution process.
fn gerror_message(error: *mut GError) -> String {
    if error.is_null() {
        return translate(c"no further detail was given");
    }
    // SAFETY: a live GError that this function owns. The message belongs to
    // the struct, and the copy occurs before the free.
    let message = unsafe { read_string((*error).message) }
        .unwrap_or_else(|| translate(c"no further detail was given"));
    // SAFETY: owned, freed one time.
    unsafe { g_error_free(error) };
    message
}

#[cfg(test)]
mod describe_tests {
    use std::collections::BTreeMap;

    use jmap_client::Error;

    use super::describe;

    #[test]
    fn a_401_reads_as_sign_in_again() {
        let error = Error::Http {
            status: 401,
            problem: None,
        };
        let text = describe(&error);
        assert!(text.contains("signed in again"));
        assert!(
            !text.contains('\u{2014}'),
            "{text:?} should not hold an em dash"
        );
    }

    #[test]
    fn redirect_credentials_withheld_names_the_host_change_not_the_401() {
        let error = Error::RedirectCredentialsWithheld {
            requested: "https://api.fastmail.com./.well-known/jmap".into(),
            followed: "https://api.fastmail.com/jmap/session".into(),
        };
        let message = describe(&error);
        assert!(
            message.contains("api.fastmail.com"),
            "expected the message to name the hosts involved, got: {message}"
        );
        assert!(
            !message.contains("answered 401") && !message.contains("sign in"),
            "expected a redirect explanation, not the raw Display text or a \
             sign-in prompt (signing in again cannot fix a dropped redirect \
             header), got: {message}"
        );
        assert!(
            !message.contains('\u{2014}'),
            "{message:?} should not hold an em dash"
        );
    }

    #[test]
    fn a_429_with_no_retry_after_still_reads_as_a_sentence() {
        let error = Error::Http {
            status: 429,
            problem: None,
        };
        let message = describe(&error);
        assert!(
            message.contains("busy") && message.contains("Try again"),
            "expected a sentence, not the raw Display text, got: {message}"
        );
    }

    #[test]
    fn a_429_with_a_retry_after_reads_the_wait_as_a_sentence() {
        let error = Error::Http {
            status: 429,
            problem: Some(
                jmap_proto::error::RequestError::new("urn:ietf:params:jmap:error:limit")
                    .with_detail("too many uploads")
                    .with_extra(BTreeMap::from([(
                        "retryAfter".to_owned(),
                        serde_json::json!(265),
                    )])),
            ),
        };
        let message = describe(&error);
        assert!(
            message.contains("265") && message.contains("try again"),
            "expected a sentence with the wait in it, got: {message}"
        );
    }

    #[test]
    fn a_403_reads_as_not_allowed_not_as_a_sign_in_prompt() {
        let error = Error::Http {
            status: 403,
            problem: None,
        };
        let text = describe(&error);
        assert!(text.contains("not allowed"));
        assert!(
            !text.contains("signed in again"),
            "{text:?} should not ask for a new sign-in: the account is not rejected"
        );
    }

    #[test]
    fn a_transport_error_names_the_network_detail() {
        let error = Error::Transport("could not resolve host".into());
        let text = describe(&error);
        assert!(text.contains("could not be reached"));
        assert!(text.contains("could not resolve host"));
    }

    #[test]
    fn an_error_with_no_dedicated_sentence_falls_back_to_its_display_text() {
        let text = describe(&Error::Cancelled);
        assert_eq!(text, "operation cancelled");
    }

    /// A reason from the server must not turn the order of the sentence
    /// around it, for example with U+202E.
    #[test]
    fn a_reason_from_the_server_cannot_turn_the_text_around() {
        use jmap_proto::error::{MethodError, SetError};

        let turned = "\u{202e}txt.exe\u{2066} done";
        for error in [
            Error::Set(SetError::new("forbidden").with_description(turned)),
            Error::Method(MethodError::new("serverFail").with_description(turned)),
        ] {
            let text = describe(&error);
            assert!(
                !text.contains(['\u{202e}', '\u{2066}']),
                "a control of the text direction reached the user: {text:?}"
            );
            assert!(text.contains("txt.exe"), "the reason is gone: {text:?}");
        }
    }

    #[test]
    fn a_rate_limited_error_keeps_the_servers_own_text_in_full() {
        let error = Error::RateLimited {
            retry_after: Some(std::time::Duration::from_secs(265)),
            method: Some("upload".into()),
            problem: Some(
                jmap_proto::error::RequestError::new("urn:ietf:params:jmap:error:limit")
                    .with_detail("You have exceeded the rate limit for this account"),
            ),
        };
        let message = describe(&error);
        assert!(
            message.contains("265"),
            "expected the wait in seconds, got: {message}"
        );
        assert!(
            message.contains("You have exceeded the rate limit for this account"),
            "expected the server's own detail kept in full, got: {message}"
        );
    }
}

#[cfg(test)]
mod shell_is_offline_tests {
    use super::shell_is_offline;

    /// `cargo test` never runs inside the Evolution shell, so no shell
    /// singleton exists. A page must read that as online: there is no
    /// evidence of an offline shell, so it tries its network call and
    /// reports the real failure if one occurs.
    #[test]
    fn with_no_shell_singleton_the_account_is_treated_as_online() {
        // SAFETY: this test's process never calls `e_shell_get_default`'s
        // constructor path, so the singleton stays unset; reading it is safe
        // from any thread.
        assert!(!unsafe { shell_is_offline() });
    }
}

#[cfg(test)]
mod send_source_tests {
    use std::ffi::CString;
    use std::ptr;

    use eds_sys::e_source_new_with_uid;
    use gobject_sys::{GObject, g_object_ref, g_object_unref};

    use super::SendSource;

    fn ref_count(object: *mut GObject) -> u32 {
        // SAFETY: a live GObject. `ref_count` is its public counter, with
        // atomic updates. This reads it one time.
        unsafe { (*object).ref_count }
    }

    #[test]
    fn a_send_source_releases_its_reference_on_the_thread_that_drops_it() {
        let uid = CString::new("jmap-ui-send-source-test").expect("no NUL in a literal");
        let mut error = ptr::null_mut();
        // SAFETY: the documented arguments: a NUL-terminated uid, no D-Bus
        // object, and a GError out-parameter.
        let source = unsafe { e_source_new_with_uid(uid.as_ptr(), ptr::null_mut(), &mut error) };
        assert!(!source.is_null(), "e_source_new_with_uid failed");
        let object = source.cast::<GObject>();

        // SAFETY: a live source. The wrapper gets the new reference.
        let shared = unsafe { SendSource::adopt(g_object_ref(object.cast()).cast()) };
        assert_eq!(shared.as_ptr(), source);
        assert_eq!(ref_count(object), 2);

        std::thread::spawn(move || {
            let shared = shared;
            assert_eq!(ref_count(shared.as_ptr().cast()), 2);
        })
        .join()
        .expect("the worker thread panicked");

        assert_eq!(ref_count(object), 1, "the worker's drop released one ref");
        // SAFETY: the reference that `e_source_new_with_uid` returned.
        unsafe { g_object_unref(object.cast()) };
    }
}

#[cfg(test)]
mod owned_secret_tests {
    use glib_sys::g_strdup;

    use super::owned_secret;

    #[test]
    fn an_empty_stored_secret_stays_a_secret() {
        // SAFETY: a literal, copied into a GLib string that `owned_secret` frees.
        let secret = unsafe { owned_secret(g_strdup(c"".as_ptr())) };
        assert_eq!(secret.as_deref(), Some(""));
    }

    #[test]
    fn a_stored_secret_is_copied() {
        // SAFETY: as above.
        let secret = unsafe { owned_secret(g_strdup(c"s3cret".as_ptr())) };
        assert_eq!(secret.as_deref(), Some("s3cret"));
    }

    #[test]
    fn no_stored_secret_is_none() {
        // SAFETY: NULL is allowed.
        assert_eq!(unsafe { owned_secret(std::ptr::null_mut()) }, None);
    }
}

#[cfg(test)]
mod gerror_message_tests {
    use std::ffi::CString;

    use glib_sys::{g_error_new_literal, g_quark_from_static_string};

    use super::gerror_message;

    #[test]
    fn the_text_is_the_message_of_the_error() {
        let message = CString::new("the host is not a URL").expect("no NUL in a literal");
        // SAFETY: a static domain string, and a NUL-terminated message that
        // the call copies. The new error goes to `gerror_message`, which frees it.
        let error = unsafe {
            g_error_new_literal(
                g_quark_from_static_string(c"jmap-ui-test".as_ptr()),
                1,
                message.as_ptr(),
            )
        };
        assert_eq!(gerror_message(error), "the host is not a URL");
    }

    #[test]
    fn a_null_error_gives_a_placeholder_text() {
        assert!(!gerror_message(std::ptr::null_mut()).is_empty());
    }

    /// A live `GError` with no message text is as uninformative as a NULL
    /// error: the same placeholder applies.
    #[test]
    fn a_live_error_with_an_empty_message_gives_a_placeholder_text() {
        // SAFETY: a static domain string, and an empty NUL-terminated
        // message. `gerror_message` frees the error.
        let error = unsafe {
            g_error_new_literal(
                g_quark_from_static_string(c"jmap-ui-test".as_ptr()),
                1,
                c"".as_ptr(),
            )
        };
        assert!(!gerror_message(error).is_empty());
    }
}

#[cfg(test)]
mod refresh_token_tests {
    use std::ffi::{CString, c_char, c_int};
    use std::ptr;
    use std::sync::OnceLock;

    use eds_sys::{ESource, ESourceClass, e_source_get_type, e_source_get_uid};
    use gio_sys::GCancellable;
    use glib_sys::{GError, GFALSE, GTRUE, GType, gboolean, gpointer};
    use gobject_sys::g_type_register_static_simple;
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;

    use super::{AccountLink, SendSource};
    use crate::session_cache::AccountFeatures;

    /// The answer of the scripted token vfunc, chosen by the uid's prefix so
    /// that parallel tests do not share state. Mirrors
    /// `jmap-backend-core`'s `tests/oauth2_token_outcomes.rs`, the only
    /// other place EDS's token vfunc is scripted this way.
    unsafe extern "C" fn scripted_token(
        source: *mut ESource,
        cancellable: *mut GCancellable,
        token: *mut *mut c_char,
        expires_in: *mut c_int,
        error: *mut *mut GError,
    ) -> gboolean {
        // SAFETY: EDS calls the vfunc with a live source, whose uid it owns.
        let uid = unsafe { std::ffi::CStr::from_ptr(e_source_get_uid(source)) }.to_string_lossy();
        match uid.split_once(':').map_or(&*uid, |(key, _)| key) {
            "token" => {
                // SAFETY: `token` and `expires_in` are the caller's
                // out-parameters; the token is a GLib allocation the caller frees.
                unsafe {
                    *token = glib_sys::g_strdup(c"refreshed-token".as_ptr());
                    *expires_in = 3600;
                }
                GTRUE
            }
            "refused" => {
                // SAFETY: `error` is the caller's out-parameter, and the call
                // copies the message.
                unsafe {
                    glib_sys::g_set_error_literal(
                        error,
                        gio_sys::g_io_error_quark(),
                        gio_sys::G_IO_ERROR_CONNECTION_REFUSED,
                        c"invalid_grant".as_ptr(),
                    )
                };
                GFALSE
            }
            // A token endpoint that sends bytes with no end: the fetch ends
            // only when the caller cancels it.
            "slow" => {
                let start = std::time::Instant::now();
                while start.elapsed() < SLOW_FETCH {
                    // SAFETY: NULL or the live cancellable of the caller, and
                    // the caller's error out-parameter.
                    if !cancellable.is_null()
                        && unsafe {
                            gio_sys::g_cancellable_set_error_if_cancelled(cancellable, error)
                        } != GFALSE
                    {
                        return GFALSE;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                // SAFETY: `error` is the caller's out-parameter, and the call
                // copies the message.
                unsafe {
                    glib_sys::g_set_error_literal(
                        error,
                        gio_sys::g_io_error_quark(),
                        gio_sys::G_IO_ERROR_TIMED_OUT,
                        c"the slow token fetch ended by itself".as_ptr(),
                    )
                };
                GFALSE
            }
            other => panic!("no scripted answer for {other}"),
        }
    }

    /// The time that the "slow" token fetch takes when nothing cancels it.
    pub(super) const SLOW_FETCH: std::time::Duration = std::time::Duration::from_secs(8);

    unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
        // SAFETY: GLib calls this with the class struct of the type below,
        // whose size is `ESourceClass`.
        let class = unsafe { &mut *class.cast::<ESourceClass>() };
        class.get_oauth2_access_token_sync = Some(scripted_token);
    }

    /// The `ESource` subclass with the scripted token vfunc, registered once.
    pub(super) fn scripted_type() -> GType {
        static TYPE: OnceLock<GType> = OnceLock::new();
        *TYPE.get_or_init(|| {
            // SAFETY: a new type name, and the sizes of the structs that the
            // parent type uses. GLib copies the name.
            let gtype = unsafe {
                g_type_register_static_simple(
                    e_source_get_type(),
                    c"JmapUiTestScriptedTokenSource".as_ptr(),
                    size_of::<ESourceClass>() as u32,
                    Some(class_init),
                    size_of::<ESource>() as u32,
                    None,
                    0,
                )
            };
            assert_ne!(gtype, 0, "registering the scripted source type failed");
            gtype
        })
    }

    /// A scripted source, adopted into a [`SendSource`] so that
    /// `refresh_token` reads its uid through the real `oauth2::access_token`
    /// path, released on drop.
    fn scripted_send_source(uid: &str) -> SendSource {
        let uid = CString::new(uid).expect("no NUL in a test uid");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: the property list is NUL-terminated, the uid outlives the
        // call, and `ESource` is a `GInitable`.
        let object = unsafe {
            gio_sys::g_initable_new(
                scripted_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        };
        assert!(error.is_null(), "initialising the scripted source failed");
        assert!(!object.is_null());
        // SAFETY: a live source, and this call's only reference to it.
        unsafe { SendSource::adopt(object.cast()) }
    }

    /// A link to the mock, with `refreshable` set to a scripted source: the
    /// same shape `connect_account` builds for an OAuth 2.0 account.
    fn linked_with_refreshable(server: &MockServer, uid: &str) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).expect("a mail account");
        AccountLink {
            client,
            features,
            refreshable: Some(scripted_send_source(uid)),
        }
    }

    #[test]
    fn a_working_refresh_installs_the_new_token_and_reports_success() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "token:a");
        assert!(link.refresh_token());
    }

    #[test]
    fn a_refused_refresh_reports_failure_and_does_not_panic() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "refused:a");
        assert!(!link.refresh_token());
    }

    /// EDS gives the token request no total time. A token endpoint that
    /// sends a byte now and then holds the fetch, and a second fetch for the
    /// same account waits for the first.
    #[test]
    fn a_refresh_that_gets_no_answer_ends_at_its_deadline() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "slow:a");

        let start = std::time::Instant::now();
        let refreshed = link.refresh_token_within(std::time::Duration::from_millis(300));
        let took = start.elapsed();

        assert!(!refreshed, "a fetch that was stopped gives no token");
        assert!(
            took < SLOW_FETCH / 2,
            "the token refresh did not stop at its deadline: it took {took:?}"
        );
    }

    /// `AccountLink::call` is the only path a page or a composer extension
    /// uses; this is the retry branch that a password or API-token link
    /// (`jmap-ui/tests/link.rs`) cannot reach, because only an OAuth 2.0
    /// link has a token to refresh.
    #[test]
    fn a_401_is_retried_once_after_a_successful_refresh() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "token:a");

        let mut attempts = 0;
        let answer = link.call(|_| {
            attempts += 1;
            if attempts == 1 {
                Err(jmap_client::Error::Http {
                    status: 401,
                    problem: None,
                })
            } else {
                Ok(attempts)
            }
        });

        assert_eq!(
            answer.ok(),
            Some(2),
            "the second attempt should have run and won"
        );
        assert_eq!(attempts, 2);
    }

    /// A large save goes out in parts, and the token can expire between them.
    #[test]
    fn a_401_in_a_later_part_of_a_save_is_retried_after_a_refresh() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "token:a");

        let mut attempts = 0;
        let answer = link.call(|_| {
            attempts += 1;
            if attempts > 1 {
                return Ok(attempts);
            }
            Err(jmap_client::Error::SetPartiallyApplied {
                committed: Box::new(jmap_proto::methods::SetResponse::new(
                    server.account_id(),
                    jmap_proto::State::new("s1"),
                )),
                cause: Box::new(jmap_client::Error::Http {
                    status: 401,
                    problem: None,
                }),
            })
        });

        assert_eq!(answer.ok(), Some(2));
    }

    #[test]
    fn a_401_is_sent_only_once_when_the_refresh_itself_is_refused() {
        let server = MockServer::builder().start();
        let link = linked_with_refreshable(&server, "refused:a");

        let mut attempts = 0;
        let answer: Result<(), jmap_client::Error> = link.call(|_| {
            attempts += 1;
            Err(jmap_client::Error::Http {
                status: 401,
                problem: None,
            })
        });

        assert!(matches!(
            answer,
            Err(jmap_client::Error::Http { status: 401, .. })
        ));
        assert_eq!(
            attempts, 1,
            "a refused refresh must not be followed by a second attempt"
        );
    }
}

#[cfg(test)]
pub(crate) mod connect_account_tests {
    use std::ffi::{CString, c_char};
    use std::ptr;

    use eds_sys::{
        E_SOURCE_EXTENSION_AUTHENTICATION, E_SOURCE_EXTENSION_SECURITY,
        e_source_authentication_set_host, e_source_authentication_set_method,
        e_source_authentication_set_port, e_source_authentication_set_user, e_source_get_extension,
        e_source_security_set_secure,
    };
    use glib_sys::{GError, GFALSE};
    use jmap_backend_core::api_token::API_TOKEN_METHOD;
    use jmap_backend_core::oauth2::OAUTH2_METHOD;
    use jmap_mock::MockServer;

    use super::refresh_token_tests::{SLOW_FETCH, scripted_type};
    use super::{AccountLink, SendSource, connect_account, connect_account_within};

    /// A source with `[Authentication]` set as a settings page reads it, and
    /// plain HTTP, as the mock serves it. The uid prefix selects the answer
    /// of the scripted token vfunc.
    pub(crate) fn account_source(
        uid: &str,
        host: Option<&str>,
        port: u16,
        user: Option<&str>,
        method: &str,
    ) -> SendSource {
        let uid = CString::new(uid).expect("no NUL in a test uid");
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a NUL-terminated property list, a uid that outlives the
        // call, and `ESource` is a `GInitable`.
        let object = unsafe {
            gio_sys::g_initable_new(
                scripted_type(),
                ptr::null_mut(),
                &mut error,
                c"uid".as_ptr(),
                uid.as_ptr(),
                ptr::null::<c_char>(),
            )
        };
        assert!(error.is_null() && !object.is_null(), "no test source");
        // SAFETY: a live source, and this call's only reference to it.
        let source = unsafe { SendSource::adopt(object.cast()) };
        // SAFETY: a live source and a header constant. The source owns the extension.
        let auth = unsafe {
            e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_AUTHENTICATION.as_ptr())
        };
        let host = host.map(|host| CString::new(host).expect("no NUL in a test host"));
        let user = user.map(|user| CString::new(user).expect("no NUL in a test user"));
        let method = CString::new(method).expect("no NUL in a test method");
        // SAFETY: a live extension and NUL-terminated strings, which the setters copy.
        unsafe {
            if let Some(host) = &host {
                e_source_authentication_set_host(auth.cast(), host.as_ptr());
            }
            e_source_authentication_set_port(auth.cast(), port);
            if let Some(user) = &user {
                e_source_authentication_set_user(auth.cast(), user.as_ptr());
            }
            e_source_authentication_set_method(auth.cast(), method.as_ptr());
        }
        // SAFETY: as above, for the `[Security]` extension.
        unsafe {
            let security =
                e_source_get_extension(source.as_ptr(), E_SOURCE_EXTENSION_SECURITY.as_ptr());
            e_source_security_set_secure(security.cast(), GFALSE);
        }
        source
    }

    pub(crate) fn mock_port(server: &MockServer) -> u16 {
        let port = server.origin().rsplit(':').next().expect("a port");
        port.trim_end_matches('/').parse().expect("a numeric port")
    }

    fn connect(source: &SendSource) -> Result<AccountLink, String> {
        // SAFETY: a live source for the whole call. A test thread can block.
        unsafe { connect_account(source.as_ptr()) }
    }

    fn api_token_method() -> &'static str {
        API_TOKEN_METHOD.to_str().expect("an ASCII method name")
    }

    #[test]
    fn an_account_with_no_host_names_the_missing_server() {
        let source = account_source("token:no-host", None, 0, None, "plain/password");
        let error = connect(&source).err().expect("no server to connect to");
        assert!(error.contains("does not name a JMAP server"), "{error}");
    }

    #[test]
    fn a_password_account_with_no_user_connects_without_credentials() {
        let server = MockServer::builder().start();
        let source = account_source(
            "token:password",
            Some("127.0.0.1"),
            mock_port(&server),
            None,
            "plain/password",
        );
        let link = connect(&source).expect("an open mock accepts no credentials");
        assert_eq!(link.features.account_id, server.account_id());
        assert!(link.refreshable.is_none(), "a password does not expire");
    }

    #[test]
    fn a_password_account_with_a_user_and_no_stored_password_asks_for_one() {
        let server = MockServer::builder().start();
        let source = account_source(
            "token:no-password",
            Some("127.0.0.1"),
            mock_port(&server),
            Some("vera@example.com"),
            "plain/password",
        );
        let error = connect(&source).err().expect("no password to send");
        assert!(error.contains("has no password yet"), "{error}");
    }

    #[test]
    fn an_api_token_account_with_no_stored_token_asks_for_one() {
        let server = MockServer::builder().start();
        let source = account_source(
            "token:no-api-token",
            Some("127.0.0.1"),
            mock_port(&server),
            None,
            api_token_method(),
        );
        let error = connect(&source).err().expect("no token to send");
        assert!(error.contains("has no password yet"), "{error}");
    }

    #[test]
    fn an_oauth2_account_connects_with_its_token_and_can_refresh_it() {
        let server = MockServer::builder().start();
        let source = account_source(
            "token:oauth2",
            Some("127.0.0.1"),
            mock_port(&server),
            Some("vera@example.com"),
            OAUTH2_METHOD,
        );
        let link = connect(&source).expect("a token from the scripted service");
        let kept = link
            .refreshable
            .as_ref()
            .expect("an OAuth 2.0 token expires");
        assert_eq!(
            kept.as_ptr(),
            source.as_ptr(),
            "the link keeps its own source"
        );
    }

    /// The first token fetch of a page has the same deadline as a refresh,
    /// and the user reads why the page did not connect.
    #[test]
    fn an_oauth2_account_whose_token_fetch_gets_no_answer_fails_at_the_deadline() {
        let server = MockServer::builder().start();
        let source = account_source(
            "slow:oauth2",
            Some("127.0.0.1"),
            mock_port(&server),
            Some("vera@example.com"),
            OAUTH2_METHOD,
        );

        let start = std::time::Instant::now();
        // SAFETY: a live source for the call.
        let outcome = unsafe {
            connect_account_within(source.as_ptr(), std::time::Duration::from_millis(300))
        };
        let took = start.elapsed();

        assert!(
            took < SLOW_FETCH / 2,
            "the connect did not stop at the deadline of the token fetch: it took {took:?}"
        );
        let message = outcome.err().expect("no token, so no connection");
        assert!(
            message.contains("did not answer in time"),
            "the message does not name the cause: {message}"
        );
    }

    #[test]
    fn an_oauth2_account_whose_token_is_refused_does_not_connect() {
        let server = MockServer::builder().start();
        let source = account_source(
            "refused:oauth2",
            Some("127.0.0.1"),
            mock_port(&server),
            Some("vera@example.com"),
            OAUTH2_METHOD,
        );
        let error = connect(&source).err().expect("no token, no connection");
        assert_eq!(error, "invalid_grant", "the refusal of the token service");
    }

    #[test]
    fn a_server_that_cannot_be_reached_gives_an_error_text() {
        let server = MockServer::builder().start();
        let port = mock_port(&server);
        drop(server);
        let source = account_source(
            "token:gone",
            Some("127.0.0.1"),
            port,
            None,
            "plain/password",
        );
        let error = connect(&source).err().expect("nothing listens on the port");
        assert!(!error.is_empty());
    }

    #[test]
    fn a_session_with_no_mail_account_is_refused() {
        let server = MockServer::builder()
            .without_capability("urn:ietf:params:jmap:mail")
            .start();
        let source = account_source(
            "token:no-mail",
            Some("127.0.0.1"),
            mock_port(&server),
            None,
            "plain/password",
        );
        let error = connect(&source).err().expect("no mail account");
        assert!(error.contains("no usable mail account"), "{error}");
    }
}
