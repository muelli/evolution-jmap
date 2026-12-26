// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! HTTP routes, session documents, and server lifecycle.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jmap_proto::blob::BlobCapability;
use jmap_proto::calendars::CalendarsCapability;
use jmap_proto::session::{
    Account, CAPABILITY_BLOB, CAPABILITY_CALENDARS, CAPABILITY_CONTACTS, CAPABILITY_CORE,
    CAPABILITY_CYRUS_MAIL, CAPABILITY_MAIL, CAPABILITY_PRINCIPALS, CAPABILITY_PRINCIPALS_OWNER,
    CAPABILITY_QUOTA, CAPABILITY_SIEVE, CAPABILITY_SUBMISSION, CAPABILITY_TASKS,
    CAPABILITY_VACATION_RESPONSE, CAPABILITY_WEBSOCKET, Session,
};
use jmap_proto::sieve::SieveCapability;
use jmap_proto::tasks::TasksCapability;
use serde_json::{Value, json};

use crate::auth::AuthConfig;
use crate::dispatch;
use crate::hold::{HoldPoint, HoldQueue, MethodHold};
use crate::state::ServerState;

/// Id of the account that each new server has.
pub const DEFAULT_ACCOUNT_ID: &str = "A1";
/// Name of the account that each new server has.
pub const DEFAULT_ACCOUNT_NAME: &str = "alice@example.com";

/// Default for `maxObjectsInGet` in session output and request checks.
pub const DEFAULT_OBJECTS_IN_GET: u64 = 256;

/// Default for `maxSizeUpload` in session output and request checks.
pub const DEFAULT_SIZE_UPLOAD: u64 = 50_000_000;

/// Default for `maxCallsInRequest` in session output and request checks.
pub const DEFAULT_CALLS_IN_REQUEST: u64 = 16;

/// Default for `maxSizeRequest` in session output and request checks.
pub const DEFAULT_SIZE_REQUEST: u64 = 10_000_000;

/// Build RFC 8414 metadata from the server origin URL.
type MetadataFn = dyn Fn(&str) -> Value + Send + Sync;

/// Build an RFC 7591 registration response from the request JSON body.
type RegistrationFn = dyn Fn(&Value) -> (u16, Value) + Send + Sync;

/// Build an RFC 6749 token response from parsed form fields.
type TokenFn = dyn Fn(&BTreeMap<String, String>) -> (u16, Value) + Send + Sync;

/// Handlers for optional OAuth endpoints.
#[derive(Clone, Default)]
struct OAuthHandlers {
    metadata: Option<Arc<MetadataFn>>,
    registration: Option<Arc<RegistrationFn>>,
    token: Option<Arc<TokenFn>>,
    /// The code that `GET /oauth/authorize` gives back at once, if set.
    auto_approve_code: Option<String>,
}

/// Hostile and edge-case behavior toggles for the mock server.
///
/// These modes model non-ideal servers and protocol corner cases.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct Faults {
    /// Keep paginated `/changes` responses non-terminating.
    pub changes_never_terminates: bool,
    /// Return Stalwart style invalid `sinceState` errors on `/changes`.
    pub stalwart_shaped_unrecognized_changes_state: bool,
    /// Include unrequested objects in `Email/get` responses.
    pub email_get_includes_unrequested: bool,
    /// Omit `shareWith` from `Mailbox/get` unless named in `properties`.
    pub mailbox_get_omits_unnamed_share_with: bool,
    /// Refuse `Mailbox/get` with `ids: null` when more mailboxes exist than `maxObjectsInGet`.
    pub mailbox_get_refuses_all_over_limit: bool,
    /// Rewrite `ContactCard/get` photo media URIs to a local `file:` URI.
    pub contact_photo_uses_file_uri: bool,
    /// Serve `ContactCard` photo `data:` URIs as `blobId` plus `mediaType`.
    pub contact_photo_data_uri_as_blob_id: bool,
    /// Leave `uid` unset on a `ContactCard/set` create that omits it.
    pub contact_create_omits_uid: bool,
    /// Accept a `ContactCard` `members` key that names no card.
    pub contact_members_any_uid: bool,
    /// Give each new `ContactCard` of the default account an id with a dash.
    pub contact_ids_with_dash: bool,
    /// Rewrite `CalendarEvent/get` link `href` values to a local `file:` URI.
    pub calendar_event_link_uses_file_uri: bool,
    /// Leave the `iCalendar` member of each alert out of a `CalendarEvent/get`
    /// that names no properties.
    pub alert_ical_only_when_named: bool,
    /// Leave the `iCalendar` member of each event out of a `CalendarEvent/get`
    /// that names no properties.
    pub event_ical_only_when_named: bool,
    /// Leave an id that no event can have out of the whole `CalendarEvent/get` answer.
    pub event_get_omits_foreign_ids: bool,
    /// Answer a `CalendarEvent/get` for an event `uid` with the event.
    pub event_get_finds_uids: bool,
    /// Keep paginated `Email/query` responses non-terminating.
    pub query_never_terminates: bool,
    /// Omit `limit` from capped query pages.
    pub query_hides_limit: bool,
    /// Route `/.well-known/jmap` to `/jmap/session` in auth redirect tests.
    pub session_via_redirect: bool,
    /// Make shared-account session names copy the user account name.
    pub shared_account_name_copies_user: bool,
    /// Return `406` for download requests with `Accept: application/json`.
    pub reject_download_accept_json: bool,
    /// Return terse `EmailSubmission/set` creates without `identityId` or `emailId`.
    pub terse_submission_create: bool,
    /// Refuse a submission whose envelope `mailFrom` is not the address of its
    /// identity as `forbiddenFrom`.
    pub submission_checks_mail_from: bool,
    /// Refuse every submission as `forbiddenMailFrom` with this SMTP reply.
    pub reject_mail_from: Option<String>,
    /// Return terse `ContactCard/set` creates with only `id` in `created`.
    pub terse_contact_create: bool,
    /// Default new `AddressBook` and `Calendar` objects to `isSubscribed: false`.
    pub new_collections_default_unsubscribed: bool,
    /// Default a new `Mailbox` to `isSubscribed: false`.
    pub new_mailboxes_default_unsubscribed: bool,
    /// Return terse `CalendarEvent/set` creates with only `id` in `created`.
    pub terse_calendar_event_create: bool,
    /// Simulate a server that sends no scheduling messages.
    pub without_scheduling: bool,
    /// Omit `name` from created `AddressBook` and `Calendar` responses.
    pub terse_collection_create: bool,
    /// Omit `id` from created collection responses.
    pub id_omitting_collection_create: bool,
    /// Reject `AddressBook` and `Calendar` creates as `forbidden`.
    pub reject_collection_create: bool,
    /// Give new `AddressBook` and `Calendar` objects owner `myRights` without `mayShare`.
    pub created_collections_not_shareable: bool,
    /// Advertise the Cyrus mail extension and accept `Email.snoozed`.
    pub snooze_extension: bool,
    /// Refuse `Principal/query` with `forbidden`, modeling Stalwart directory policy.
    pub disable_principal_query: bool,
    /// Answer every `Email/set` update with `notFound`, without removing the
    /// email from the account: models a server that loses track of an id for
    /// a write while still listing it everywhere else.
    pub email_update_always_not_found: bool,
    /// Answer every `Email/set` destroy with a `SetError` of this type.
    pub email_destroy_rejects: Option<String>,
    /// Reject a `Calendar/set` destroy naming `onDestroyRemoveContents` with
    /// `invalidArguments`, modeling Cyrus's pre-standardization parser.
    pub calendar_destroy_rejects_remove_contents: bool,
    /// Refuse `Blob/copy` with a method-level error of this type.
    pub refuse_blob_copy: Option<String>,
    /// Answer every `Blob/copy` id in `notCopied` with a `SetError` of this type.
    pub blob_copy_not_copied: Option<String>,
    /// Reject every `Email/import` item in `notCreated` with a `SetError` of this type.
    pub reject_email_import: Option<String>,
    /// Refuse `Email/copy` with a method-level error of this type.
    pub refuse_email_copy: Option<String>,
    /// Answer every `Email/copy` item with `alreadyExists` and this `existingId`.
    pub email_copy_already_exists: Option<jmap_proto::Id>,
    /// One-shot HTTP status failures armed by method name.
    pub fail_next_method_with_status: Vec<(String, u16)>,
    /// Failing advertised capability name.
    pub failing_capability: Option<String>,
    /// Active hostile scenarios.
    pub hostile_scenarios: BTreeSet<crate::hostile::HostileScenario>,
}

/// Configures a [`MockServer`]. Get one from [`MockServer::builder`], then call
/// [`MockServerBuilder::start`].
pub struct MockServerBuilder {
    auth: AuthConfig,
    port: u16,
    oauth_metadata: Option<Arc<MetadataFn>>,
    oauth_registration: Option<Arc<RegistrationFn>>,
    oauth_token: Option<Arc<TokenFn>>,
    oauth_auto_approve_code: Option<String>,
    omitted_capabilities: BTreeSet<String>,
    omit_primary_accounts: bool,
    calls_in_request: Option<u64>,
    changes_page_size: Option<u64>,
    objects_in_get: Option<u64>,
    query_page_size: Option<u64>,
    size_request: Option<u64>,
    size_upload: Option<u64>,
    proxy_size_upload: Option<u64>,
    max_concurrent_requests: Option<u64>,
    max_concurrent_upload: Option<u64>,
    well_known_redirect_to: Option<String>,
    advertise_origin: Option<String>,
    download_via_redirect_to: Option<String>,
    max_contact_size: Option<u64>,
    max_delayed_send: Option<u64>,
    sieve_max_size_script: u64,
    sieve_max_number_scripts: Option<u64>,
    sieve_max_size_script_name: u64,
    sieve_extensions: Vec<String>,
    sieve_vacation_script: bool,
    sieve_validate_long_error: bool,
    tasks_enabled: bool,
    event_source_advertised: bool,
    websocket_enabled: bool,
    websocket_supports_push: bool,
    refuse_websocket_upgrade: bool,
    websocket_upgrade_fault: Option<crate::websocket::WebSocketUpgradeFault>,
    websocket_request_delay: Duration,
    websocket_idle_limit: Option<Duration>,
    scale_seed: Option<crate::scale::ScaleSeedOptions>,
    faults: Faults,
    mappers: crate::mappers::Mappers,
}

impl MockServerBuilder {
    /// Allow HTTP Basic auth. Any configured credential makes auth mandatory.
    pub fn basic_auth(mut self, user: &str, password: &str) -> Self {
        self.auth.allow_basic(user, password);
        self
    }

    /// Allow a bearer token. Any configured credential makes auth mandatory.
    pub fn bearer_token(mut self, token: &str) -> Self {
        self.auth.allow_bearer(token);
        self
    }

    /// Accept a bearer token and treat the caller as `principal`.
    pub fn bearer_token_as(mut self, token: &str, principal: jmap_proto::Id) -> Self {
        self.auth.allow_bearer_as(token, principal);
        self
    }

    /// Omit one capability from `capabilities` and `primaryAccounts`.
    pub fn without_capability(mut self, capability: &str) -> Self {
        self.omitted_capabilities.insert(capability.to_owned());
        self
    }

    /// Omit the Sieve capability from the session.
    pub fn no_sieve(mut self) -> Self {
        self.omitted_capabilities
            .insert(CAPABILITY_SIEVE.to_owned());
        self
    }

    /// Enable `TaskList/*` and `Task/*` methods and advertise task capabilities.
    pub fn tasks(mut self) -> Self {
        self.tasks_enabled = true;
        self
    }

    /// Send an empty `eventSourceUrl` in the session, so that a client has no push.
    pub fn without_event_source(mut self) -> Self {
        self.event_source_advertised = false;
        self
    }

    /// Enable the RFC 8887 `/jmap/ws` endpoint and advertise
    /// `urn:ietf:params:jmap:websocket` with `supportsPush: true`.
    pub fn with_websocket(mut self) -> Self {
        self.websocket_enabled = true;
        self
    }

    /// Configure whether the advertised `urn:ietf:params:jmap:websocket`
    /// capability reports `supportsPush`. Implies [`Self::with_websocket`].
    pub fn with_websocket_supports_push(mut self, supports_push: bool) -> Self {
        self.websocket_enabled = true;
        self.websocket_supports_push = supports_push;
        self
    }

    /// Reject `/jmap/ws` upgrades with HTTP 503 while still advertising the
    /// WebSocket capability. Implies [`Self::with_websocket`].
    pub fn refuse_websocket_upgrade(mut self, refuse: bool) -> Self {
        self.websocket_enabled = true;
        self.refuse_websocket_upgrade = refuse;
        self
    }

    /// Inject a WebSocket upgrade fault while still advertising the WebSocket
    /// capability. Implies [`Self::with_websocket`].
    pub fn websocket_upgrade_fault(
        mut self,
        fault: crate::websocket::WebSocketUpgradeFault,
    ) -> Self {
        self.websocket_enabled = true;
        self.websocket_upgrade_fault = Some(fault);
        self
    }

    /// Add an artificial per-request delay on `/jmap/ws` and dispatch requests
    /// concurrently so tests can observe `maxConcurrentRequests`.
    /// Implies [`Self::with_websocket`].
    pub fn websocket_request_delay(mut self, delay: Duration) -> Self {
        self.websocket_enabled = true;
        self.websocket_request_delay = delay;
        self
    }

    /// Close a `/jmap/ws` connection that sends no frame for `limit`.
    /// Implies [`Self::with_websocket`].
    pub fn websocket_idle_limit(mut self, limit: Duration) -> Self {
        self.websocket_enabled = true;
        self.websocket_idle_limit = Some(limit);
        self
    }

    /// Omit `primaryAccounts` while keeping per-capability account lists.
    pub fn without_primary_accounts(mut self) -> Self {
        self.omit_primary_accounts = true;
        self
    }

    /// Set `maxCallsInRequest` and reject a request with more method calls.
    pub fn calls_in_request(mut self, calls: u64) -> Self {
        self.calls_in_request = Some(calls);
        self
    }

    /// Omit `maxCallsInRequest` and accept any call count.
    pub fn no_calls_in_request(mut self) -> Self {
        self.calls_in_request = None;
        self
    }

    /// Cap each `/changes` page to at most `ids` ids.
    pub fn changes_page_size(mut self, ids: u64) -> Self {
        self.changes_page_size = Some(ids);
        self
    }

    /// Keep paginated `/changes` responses non-terminating.
    pub fn changes_never_terminates(mut self) -> Self {
        self.faults.changes_never_terminates = true;
        self
    }

    /// Return Stalwart style invalid `sinceState` errors on `/changes`.
    pub fn stalwart_shaped_unrecognized_changes_state(mut self) -> Self {
        self.faults.stalwart_shaped_unrecognized_changes_state = true;
        self
    }

    /// Set `maxObjectsInGet` and reject a `/get` with more ids.
    pub fn objects_in_get(mut self, ids: u64) -> Self {
        self.objects_in_get = Some(ids);
        self
    }

    /// Include unrequested objects in `Email/get` responses.
    pub fn email_get_includes_unrequested(mut self) -> Self {
        self.faults.email_get_includes_unrequested = true;
        self
    }

    /// Omit `shareWith` from `Mailbox/get` unless named in `properties`.
    pub fn mailbox_get_omits_unnamed_share_with(mut self) -> Self {
        self.faults.mailbox_get_omits_unnamed_share_with = true;
        self
    }

    /// Refuse `Mailbox/get` with `ids: null` when more mailboxes exist than `maxObjectsInGet`.
    pub fn mailbox_get_refuses_all_over_limit(mut self) -> Self {
        self.faults.mailbox_get_refuses_all_over_limit = true;
        self
    }

    /// Rewrite `ContactCard/get` photo media URIs to a local `file:` URI.
    pub fn contact_photo_uses_file_uri(mut self) -> Self {
        self.faults.contact_photo_uses_file_uri = true;
        self
    }

    /// Serve `ContactCard` photo `data:` URIs as `blobId` plus `mediaType`.
    pub fn contact_photo_data_uri_as_blob_id(mut self) -> Self {
        self.faults.contact_photo_data_uri_as_blob_id = true;
        self
    }

    /// Leave `uid` unset on a `ContactCard/set` create that omits it, modelling
    /// a real server found not to assign one (RFC 9553 section 2.1.8).
    pub fn contact_create_omits_uid(mut self) -> Self {
        self.faults.contact_create_omits_uid = true;
        self
    }

    /// Accept a `ContactCard` `members` key that names no card, as Stalwart
    /// does. RFC 9553 section 2.1.6 does not require a card for each member.
    pub fn contact_members_any_uid(mut self) -> Self {
        self.faults.contact_members_any_uid = true;
        self
    }

    /// Give each new `ContactCard` of the default account an id like
    /// `card-1`. RFC 8620 section 1.2 allows `-` and `_` in an id, and Cyrus
    /// uses them.
    pub fn contact_ids_with_dash(mut self) -> Self {
        self.faults.contact_ids_with_dash = true;
        self
    }

    /// Leave the `iCalendar` member of each alert out of a `CalendarEvent/get`
    /// with `properties` null, as Stalwart does. A get that names `alerts`
    /// returns the member. The same applies to the reminders of each
    /// recurrence override, which a get that names `recurrenceOverrides` returns.
    pub fn alert_ical_only_when_named(mut self) -> Self {
        self.faults.alert_ical_only_when_named = true;
        self
    }

    /// Leave the `iCalendar` member of each event (its `COMMENT` and vendor
    /// `X-` lines) out of a `CalendarEvent/get` with `properties` null, as
    /// Stalwart does. A get that names `iCalendar` returns the member.
    pub fn event_ical_only_when_named(mut self) -> Self {
        self.faults.event_ical_only_when_named = true;
        self
    }

    /// Leave an id that no event of this server can have, such as an iCalendar
    /// `UID`, out of the whole `CalendarEvent/get` answer, as Stalwart does.
    /// It is not in `notFound`, against RFC 8620 section 5.1.
    pub fn event_get_omits_foreign_ids(mut self) -> Self {
        self.faults.event_get_omits_foreign_ids = true;
        self
    }

    /// Answer a `CalendarEvent/get` for the `uid` of an event with that event,
    /// as Cyrus does. The event has its own id, and `notFound` does not name
    /// the requested one.
    pub fn event_get_finds_uids(mut self) -> Self {
        self.faults.event_get_finds_uids = true;
        self
    }

    /// Rewrite `CalendarEvent/get` link `href` values to a local `file:` URI.
    pub fn calendar_event_link_uses_file_uri(mut self) -> Self {
        self.faults.calendar_event_link_uses_file_uri = true;
        self
    }

    /// Cap each `Email/query`, `ContactCard/query` and `CalendarEvent/query` page to at most
    /// `ids` ids.
    pub fn query_page_size(mut self, ids: u64) -> Self {
        self.query_page_size = Some(ids);
        self
    }

    /// Keep paginated `Email/query` responses non-terminating.
    pub fn query_never_terminates(mut self) -> Self {
        self.faults.query_never_terminates = true;
        self
    }

    /// Omit `limit` from a capped email, contact or event query page, against RFC 8620 section 5.5.
    pub fn query_hides_limit(mut self) -> Self {
        self.faults.query_hides_limit = true;
        self
    }

    /// Set `maxSizeRequest` and reject a larger request body.
    pub fn size_request(mut self, bytes: u64) -> Self {
        self.size_request = Some(bytes);
        self
    }

    /// Omit `maxSizeRequest` and accept any request size.
    pub fn no_size_request(mut self) -> Self {
        self.size_request = None;
        self
    }

    /// Set `maxSizeUpload` and reject a larger upload.
    pub fn size_upload(mut self, bytes: u64) -> Self {
        self.size_upload = Some(bytes);
        self
    }

    /// Omit `maxSizeUpload` and accept any upload size.
    pub fn no_size_upload(mut self) -> Self {
        self.size_upload = None;
        self
    }

    /// Answer a larger upload with HTTP 413 and an HTML page, as a reverse proxy does.
    ///
    /// The session does not advertise this limit.
    pub fn proxy_size_upload(mut self, bytes: u64) -> Self {
        self.proxy_size_upload = Some(bytes);
        self
    }

    /// Set `maxConcurrentRequests` in the core session capability.
    pub fn max_concurrent_requests(mut self, limit: u64) -> Self {
        self.max_concurrent_requests = Some(limit);
        self
    }

    /// Set `maxConcurrentUpload` in the core session capability.
    pub fn max_concurrent_upload(mut self, limit: u64) -> Self {
        self.max_concurrent_upload = Some(limit);
        self
    }

    /// Advertise a custom `maxSizeScript` for the Sieve capability.
    pub fn sieve_max_size_script(mut self, octets: u64) -> Self {
        self.sieve_max_size_script = octets;
        self
    }

    /// Advertise a custom `maxNumberScripts` for the Sieve capability.
    pub fn sieve_max_number_scripts(mut self, count: u64) -> Self {
        self.sieve_max_number_scripts = Some(count);
        self
    }

    /// Advertise a custom `maxSizeScriptName` for the Sieve capability.
    pub fn sieve_max_size_script_name(mut self, octets: u64) -> Self {
        self.sieve_max_size_script_name = octets;
        self
    }

    /// Advertise a custom Sieve extension list.
    pub fn sieve_extensions(
        mut self,
        extensions: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.sieve_extensions = extensions.into_iter().map(Into::into).collect();
        self
    }

    /// Serve OAuth metadata on `/.well-known/oauth-authorization-server`.
    pub fn oauth_authorization_server(
        mut self,
        metadata: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> Self {
        self.oauth_metadata = Some(Arc::new(metadata));
        self
    }

    /// Serve `POST /oauth/register` using `handler`.
    pub fn oauth_client_registration(
        mut self,
        handler: impl Fn(&Value) -> (u16, Value) + Send + Sync + 'static,
    ) -> Self {
        self.oauth_registration = Some(Arc::new(handler));
        self
    }

    /// Serve `POST /oauth/token` using `handler`.
    pub fn oauth_token(
        mut self,
        handler: impl Fn(&BTreeMap<String, String>) -> (u16, Value) + Send + Sync + 'static,
    ) -> Self {
        self.oauth_token = Some(Arc::new(handler));
        self
    }

    /// Approve each `GET /oauth/authorize` at once: redirect to its
    /// `redirect_uri` with `code` and the request's `state`. Also answer
    /// `GET /oauth/callback` with 200, so a redirect URI on the mock loads.
    /// With this, a sign-in window completes with no user.
    pub fn oauth_auto_approve(mut self, code: impl Into<String>) -> Self {
        self.oauth_auto_approve_code = Some(code.into());
        self
    }

    /// Replace grouped fault toggles.
    /// Parse `ContactCard/parse` blobs with `parser`.
    /// Without a parser, the method answers `unknownMethod`.
    pub fn vcard_parser(
        mut self,
        parser: impl Fn(&str) -> Option<jmap_proto::contacts::ContactCard> + Send + Sync + 'static,
    ) -> Self {
        self.mappers.vcard = Some(Arc::new(parser));
        self
    }

    /// Parse `CalendarEvent/parse` blobs with `parser`.
    /// Without a parser, the method answers `unknownMethod`.
    pub fn ical_parser(
        mut self,
        parser: impl Fn(&str) -> Option<jmap_proto::calendars::CalendarEvent> + Send + Sync + 'static,
    ) -> Self {
        self.mappers.ical = Some(Arc::new(parser));
        self
    }

    /// Write the iTIP text of each scheduling message with `writer`.
    /// Without a writer, `CalendarEvent/set` records no scheduling message.
    pub fn itip_writer(
        mut self,
        writer: impl Fn(&jmap_proto::calendars::CalendarEvent, &str, Option<&str>) -> String
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.mappers.itip = Some(Arc::new(writer));
        self
    }

    /// Replace all fault settings with `faults`.
    pub fn faults(mut self, faults: Faults) -> Self {
        self.faults = faults;
        self
    }

    /// Bind to a fixed localhost port instead of an ephemeral port.
    pub fn port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Serve discovery through a redirect flow.
    pub fn session_via_redirect(mut self) -> Self {
        self.faults.session_via_redirect = true;
        self
    }

    /// Redirect `GET /.well-known/jmap` to `origin` with path `/jmap/session`.
    pub fn well_known_redirect_to(mut self, origin: impl Into<String>) -> Self {
        self.well_known_redirect_to = Some(origin.into());
        self
    }

    /// Advertise API URLs on `origin` instead of the listener address.
    pub fn advertise_origin(mut self, origin: impl Into<String>) -> Self {
        self.advertise_origin = Some(origin.into());
        self
    }

    /// Make shared-account session names copy the user account name.
    pub fn shared_account_name_copies_user(mut self) -> Self {
        self.faults.shared_account_name_copies_user = true;
        self
    }

    /// Redirect `GET /download/...` to the same path on `origin`.
    pub fn download_via_redirect_to(mut self, origin: impl Into<String>) -> Self {
        self.download_via_redirect_to = Some(origin.into());
        self
    }

    /// Return `406` for download requests with `Accept: application/json`.
    pub fn reject_download_accept_json(mut self) -> Self {
        self.faults.reject_download_accept_json = true;
        self
    }

    /// Return terse `EmailSubmission/set` creates without `identityId` or `emailId`.
    pub fn terse_submission_create(mut self) -> Self {
        self.faults.terse_submission_create = true;
        self
    }

    /// Refuse a submission whose envelope `mailFrom` is not the address of its
    /// identity as `forbiddenFrom`, like Stalwart.
    pub fn submission_checks_mail_from(mut self) -> Self {
        self.faults.submission_checks_mail_from = true;
        self
    }

    /// Refuse every submission as `forbiddenMailFrom`, like Stalwart when its
    /// SMTP policy refuses the envelope sender. `reply` is the SMTP reply in
    /// the description of the error.
    pub fn reject_mail_from(mut self, reply: impl Into<String>) -> Self {
        self.faults.reject_mail_from = Some(reply.into());
        self
    }

    /// Return terse `ContactCard/set` creates with only `id` in `created`.
    pub fn terse_contact_create(mut self) -> Self {
        self.faults.terse_contact_create = true;
        self
    }

    /// Reject a `ContactCard/set` create larger than `bytes` JSON octets as
    /// `tooLarge`, like a server with a per-card size limit.
    pub fn max_contact_size(mut self, bytes: u64) -> Self {
        self.max_contact_size = Some(bytes);
        self
    }

    /// Default new `AddressBook` and `Calendar` objects to `isSubscribed: false`.
    pub fn new_collections_default_unsubscribed(mut self) -> Self {
        self.faults.new_collections_default_unsubscribed = true;
        self
    }

    /// Default a new `Mailbox` to `isSubscribed: false`, like Stalwart 1.0.1.
    pub fn new_mailboxes_default_unsubscribed(mut self) -> Self {
        self.faults.new_mailboxes_default_unsubscribed = true;
        self
    }

    /// Return terse `CalendarEvent/set` creates with only `id` in `created`.
    pub fn terse_calendar_event_create(mut self) -> Self {
        self.faults.terse_calendar_event_create = true;
        self
    }

    /// Simulate a server that sends no scheduling messages.
    /// Reject `CalendarEvent/set` with `sendSchedulingMessages` as
    /// `invalidArguments` (RFC 8620 section 3.9), and apply nothing.
    pub fn without_scheduling(mut self) -> Self {
        self.faults.without_scheduling = true;
        self
    }

    /// Omit `name` from created `AddressBook` and `Calendar` responses.
    pub fn terse_collection_create(mut self) -> Self {
        self.faults.terse_collection_create = true;
        self
    }

    /// Omit `id` from created collection responses.
    pub fn id_omitting_collection_create(mut self) -> Self {
        self.faults.id_omitting_collection_create = true;
        self
    }

    /// Reject `AddressBook` and `Calendar` creates as `forbidden`.
    pub fn reject_collection_create(mut self) -> Self {
        self.faults.reject_collection_create = true;
        self
    }

    /// Give new `AddressBook` and `Calendar` objects owner `myRights` without `mayShare`.
    pub fn created_collections_not_shareable(mut self) -> Self {
        self.faults.created_collections_not_shareable = true;
        self
    }

    /// Advertise FUTURERELEASE support and set `maxDelayedSend`.
    pub fn max_delayed_send(mut self, seconds: u64) -> Self {
        self.max_delayed_send = Some(seconds);
        self
    }

    /// Advertise the Cyrus mail extension and accept `Email.snoozed`.
    pub fn snooze_extension(mut self) -> Self {
        self.faults.snooze_extension = true;
        self
    }

    /// Keep a server-managed active `vacation` Sieve script in sync with VacationResponse.
    pub fn sieve_vacation_script(mut self) -> Self {
        self.sieve_vacation_script = true;
        self
    }

    /// Alias for [`Self::sieve_vacation_script`]: keeps at most one active Sieve script
    /// tied to VacationResponse.
    pub fn sieve_one_active_script(self) -> Self {
        self.sieve_vacation_script()
    }

    /// Answer `SieveScript/validate` with a long canned refusal for a script
    /// that contains the text "trigger-long-error", instead of really
    /// validating it. A script with no trigger text validates as usual.
    pub fn sieve_validate_long_error(mut self) -> Self {
        self.sieve_validate_long_error = true;
        self
    }

    /// Refuse `Principal/query` with `forbidden`, modeling Stalwart directory policy.
    pub fn disable_principal_query(mut self) -> Self {
        self.faults.disable_principal_query = true;
        self
    }

    /// Answer every `Email/set` update with `notFound`, without removing the
    /// email from the account.
    pub fn email_update_always_not_found(mut self) -> Self {
        self.faults.email_update_always_not_found = true;
        self
    }

    /// Answer every `Email/set` destroy with a `SetError` of `error_type`,
    /// without removing the email from the account.
    pub fn reject_email_destroy(mut self, error_type: impl Into<String>) -> Self {
        self.faults.email_destroy_rejects = Some(error_type.into());
        self
    }

    /// Reject a `Calendar/set` destroy naming `onDestroyRemoveContents` with
    /// `invalidArguments`, modeling Cyrus's pre-standardization parser
    /// (CYRUS-RFC-FINDINGS.md Finding 21).
    pub fn calendar_destroy_rejects_remove_contents(mut self) -> Self {
        self.faults.calendar_destroy_rejects_remove_contents = true;
        self
    }

    /// Refuse every `Blob/copy` call with a method-level error of `error_type`.
    pub fn refuse_blob_copy(mut self, error_type: impl Into<String>) -> Self {
        self.faults.refuse_blob_copy = Some(error_type.into());
        self
    }

    /// Answer every `Blob/copy` id in `notCopied` with a `SetError` of `error_type`.
    pub fn blob_copy_not_copied(mut self, error_type: impl Into<String>) -> Self {
        self.faults.blob_copy_not_copied = Some(error_type.into());
        self
    }

    /// Reject every `Email/import` item in `notCreated` with a `SetError` of `error_type`.
    pub fn reject_email_import(mut self, error_type: impl Into<String>) -> Self {
        self.faults.reject_email_import = Some(error_type.into());
        self
    }

    /// Refuse every `Email/copy` call with a method-level error of `error_type`.
    pub fn refuse_email_copy(mut self, error_type: impl Into<String>) -> Self {
        self.faults.refuse_email_copy = Some(error_type.into());
        self
    }

    /// Answer every `Email/copy` item with `alreadyExists` and `existing_id`,
    /// which need not name a message of the account.
    pub fn email_copy_already_exists(mut self, existing_id: impl Into<jmap_proto::Id>) -> Self {
        self.faults.email_copy_already_exists = Some(existing_id.into());
        self
    }

    /// Answer the next API request calling `method` with HTTP `status` instead
    /// of dispatching it (one-shot).
    ///
    /// Use `401` for a sign-in failure (`urn:ietf:params:jmap:error:unauthorized`)
    /// or `503` for a server-unavailable failure. Later calls to `method`
    /// dispatch normally.
    pub fn fail_next_method_with_status(mut self, method: impl Into<String>, status: u16) -> Self {
        assert!(
            !(200..300).contains(&status),
            "failure status must not be 2xx, got {status}"
        );
        self.faults
            .fail_next_method_with_status
            .push((method.into(), status));
        self
    }

    /// Enable one hostile server scenario for adversarial testing.
    pub fn hostile(mut self, scenario: crate::hostile::HostileScenario) -> Self {
        self.faults.hostile_scenarios.insert(scenario);
        self
    }

    /// Opt-in mode where two accounts on one server use the same object ids.
    pub fn colliding_account_object_ids(self) -> Self {
        self.hostile(crate::hostile::HostileScenario::CollidingAccountObjectIds)
    }

    /// Opt-in mode where an advertised capability answers every method with serverFail.
    pub fn failing_advertised_capability(self) -> Self {
        self.hostile(crate::hostile::HostileScenario::FailingAdvertisedCapability)
    }

    /// Set a specific capability to answer every method with serverFail.
    pub fn failing_capability(mut self, capability: impl Into<String>) -> Self {
        self.faults.failing_capability = Some(capability.into());
        self.hostile(crate::hostile::HostileScenario::FailingAdvertisedCapability)
    }

    /// Opt-in mode returning a raw invalid UTF-8 byte inside a JSON string of a method response.
    pub fn invalid_utf8_method_response(self) -> Self {
        self.hostile(crate::hostile::HostileScenario::InvalidUtf8MethodResponse)
    }

    /// Opt-in mode returning a raw invalid UTF-8 byte inside an SSE line.
    pub fn invalid_utf8_eventsource(self) -> Self {
        self.hostile(crate::hostile::HostileScenario::InvalidUtf8EventSource)
    }

    /// Opt-in mode returning raw invalid UTF-8 in method responses and SSE lines.
    pub fn invalid_utf8(self) -> Self {
        self.hostile(crate::hostile::HostileScenario::InvalidUtf8)
    }

    /// Seed the default account with scale fixtures.
    pub fn scale_seed(mut self, options: crate::scale::ScaleSeedOptions) -> Self {
        self.scale_seed = Some(options);
        self
    }

    /// Seed the default account with default scale fixtures.
    pub fn with_scale_seed(self) -> Self {
        self.scale_seed(crate::scale::ScaleSeedOptions::default())
    }

    /// Bind localhost and serve requests in a background thread.
    pub fn start(self) -> MockServer {
        let mut state = ServerState::new();
        let account = state.add_account(DEFAULT_ACCOUNT_ID, DEFAULT_ACCOUNT_NAME);
        if self.faults.contact_ids_with_dash {
            account.contact_cards.set_prefix("card-");
        }
        state.omitted_capabilities = self.omitted_capabilities.clone();
        state.omit_primary_accounts = self.omit_primary_accounts;
        state.calls_in_request = self.calls_in_request;
        state.changes_page_size = self.changes_page_size;
        state.changes_never_terminates = self.faults.changes_never_terminates;
        state.stalwart_shaped_unrecognized_changes_state =
            self.faults.stalwart_shaped_unrecognized_changes_state;
        state.objects_in_get = self.objects_in_get;
        state.email_get_includes_unrequested = self.faults.email_get_includes_unrequested;
        state.mailbox_get_omits_unnamed_share_with =
            self.faults.mailbox_get_omits_unnamed_share_with;
        state.mailbox_get_refuses_all_over_limit = self.faults.mailbox_get_refuses_all_over_limit;
        state.contact_photo_uses_file_uri = self.faults.contact_photo_uses_file_uri;
        state.contact_photo_data_uri_as_blob_id = self.faults.contact_photo_data_uri_as_blob_id;
        state.contact_create_omits_uid = self.faults.contact_create_omits_uid;
        state.contact_members_any_uid = self.faults.contact_members_any_uid;
        state.calendar_event_link_uses_file_uri = self.faults.calendar_event_link_uses_file_uri;
        state.alert_ical_only_when_named = self.faults.alert_ical_only_when_named;
        state.event_ical_only_when_named = self.faults.event_ical_only_when_named;
        state.event_get_omits_foreign_ids = self.faults.event_get_omits_foreign_ids;
        state.event_get_finds_uids = self.faults.event_get_finds_uids;
        state.query_page_size = self.query_page_size;
        state.query_never_terminates = self.faults.query_never_terminates;
        state.query_hides_limit = self.faults.query_hides_limit;
        state.size_request = self.size_request;
        state.size_upload = self.size_upload;
        state.proxy_size_upload = self.proxy_size_upload;
        state.max_concurrent_requests = self.max_concurrent_requests;
        state.max_concurrent_upload = self.max_concurrent_upload;
        state.session_via_redirect = self.faults.session_via_redirect;
        state.well_known_redirect_to = self.well_known_redirect_to.clone();
        state.advertise_origin = self.advertise_origin.clone();
        state.shared_account_name_copies_user = self.faults.shared_account_name_copies_user;
        state.download_via_redirect_to = self.download_via_redirect_to.clone();
        state.reject_download_accept_json = self.faults.reject_download_accept_json;
        state.mappers = self.mappers.clone();
        state.terse_submission_create = self.faults.terse_submission_create;
        state.submission_checks_mail_from = self.faults.submission_checks_mail_from;
        state.reject_mail_from = self.faults.reject_mail_from.clone();
        state.terse_contact_create = self.faults.terse_contact_create;
        state.max_contact_size = self.max_contact_size;
        state.new_collections_default_unsubscribed =
            self.faults.new_collections_default_unsubscribed;
        state.new_mailboxes_default_unsubscribed = self.faults.new_mailboxes_default_unsubscribed;
        state.terse_calendar_event_create = self.faults.terse_calendar_event_create;
        state.without_scheduling = self.faults.without_scheduling;
        state.terse_collection_create = self.faults.terse_collection_create;
        state.id_omitting_collection_create = self.faults.id_omitting_collection_create;
        state.reject_collection_create = self.faults.reject_collection_create;
        state.created_collections_not_shareable = self.faults.created_collections_not_shareable;
        state.max_delayed_send = self.max_delayed_send;
        state.snooze_extension = self.faults.snooze_extension;
        state.sieve_max_size_script = self.sieve_max_size_script;
        state.sieve_max_number_scripts = self.sieve_max_number_scripts;
        state.sieve_max_size_script_name = self.sieve_max_size_script_name;
        state.sieve_extensions = self.sieve_extensions;
        state.sieve_vacation_script = self.sieve_vacation_script;
        state.sieve_validate_long_error = self.sieve_validate_long_error;
        state.tasks_enabled = self.tasks_enabled;
        state.event_source_advertised = self.event_source_advertised;
        state.websocket_enabled = self.websocket_enabled;
        state.websocket_supports_push = self.websocket_supports_push;
        state.refuse_websocket_upgrade = self.refuse_websocket_upgrade;
        state.websocket_upgrade_fault = self.websocket_upgrade_fault;
        state.websocket_request_delay = self.websocket_request_delay;
        state.websocket_idle_limit = self.websocket_idle_limit;
        state.disable_principal_query = self.faults.disable_principal_query;
        state.email_update_always_not_found = self.faults.email_update_always_not_found;
        state.email_destroy_rejects = self.faults.email_destroy_rejects.clone();
        state.calendar_destroy_rejects_remove_contents =
            self.faults.calendar_destroy_rejects_remove_contents;
        state.refuse_blob_copy = self.faults.refuse_blob_copy.clone();
        state.blob_copy_not_copied = self.faults.blob_copy_not_copied.clone();
        state.reject_email_import = self.faults.reject_email_import.clone();
        state.refuse_email_copy = self.faults.refuse_email_copy.clone();
        state.email_copy_already_exists = self.faults.email_copy_already_exists.clone();
        state.fail_next_method_with_status = self
            .faults
            .fail_next_method_with_status
            .iter()
            .cloned()
            .collect();
        state.failing_capability = self.faults.failing_capability.clone();
        state.hostile_scenarios = self.faults.hostile_scenarios.clone();
        if state.has_hostile(crate::hostile::HostileScenario::CollidingAccountObjectIds) {
            let account2 = state.add_account("A2", "bob@example.com");
            let mb2 = account2.seed_mailbox("Inbox", Some("inbox"));
            let ab2 = account2.seed_address_book("Contacts", true);
            let cal2 = account2.seed_calendar("Calendar", true);
            let em2 = account2.seed_email(crate::mail::EmailSeed::new(
                mb2.clone(),
                ("Bob", "bob@example.com"),
                "Mail in A2",
                "Hello A2",
                "2026-11-28T12:00:00Z",
            ));

            let account1 = state
                .account_mut(&jmap_proto::Id::new(DEFAULT_ACCOUNT_ID))
                .expect("A1 exists");
            let mb1 = account1.seed_mailbox("Inbox", Some("inbox"));
            let ab1 = account1.seed_address_book("Contacts", true);
            let cal1 = account1.seed_calendar("Calendar", true);
            let em1 = account1.seed_email(crate::mail::EmailSeed::new(
                mb1.clone(),
                ("Alice", "alice@example.com"),
                "Mail in A1",
                "Hello A1",
                "2026-11-28T12:00:00Z",
            ));

            assert_eq!(mb1, mb2);
            assert_eq!(ab1, ab2);
            assert_eq!(cal1, cal2);
            assert_eq!(em1, em2);
        }
        if !self.tasks_enabled {
            state
                .omitted_capabilities
                .insert(CAPABILITY_TASKS.to_owned());
        }
        if let Some(ref options) = self.scale_seed
            && let Some(account) = state.account_mut(&jmap_proto::Id::new(DEFAULT_ACCOUNT_ID))
        {
            account.seed_scale(options);
        }
        let state = Arc::new(Mutex::new(state));
        let auth = Arc::new(Mutex::new(self.auth));
        let holds = Arc::new(HoldQueue::default());
        let stop = Arc::new(AtomicBool::new(false));

        let (server, origin, ws_frontend) = if self.websocket_enabled {
            let listener = std::net::TcpListener::bind(format!("127.0.0.1:{}", self.port))
                .expect("bind mock websocket frontend to localhost");
            let public_port = listener
                .local_addr()
                .expect("frontend has local addr")
                .port();
            let http_server = tiny_http::Server::http("127.0.0.1:0")
                .expect("bind internal mock HTTP server to localhost");
            let http_port = http_server
                .server_addr()
                .to_ip()
                .expect("internal HTTP server has IP address")
                .port();
            let frontend = crate::websocket::start_frontend(
                listener,
                http_port,
                Arc::clone(&state),
                Arc::clone(&auth),
                Arc::clone(&stop),
            );
            (
                http_server,
                format!("http://127.0.0.1:{public_port}"),
                Some(frontend),
            )
        } else {
            let server = tiny_http::Server::http(format!("127.0.0.1:{}", self.port))
                .expect("bind mock server to localhost");
            let port = server
                .server_addr()
                .to_ip()
                .expect("mock server has an IP address")
                .port();
            (server, format!("http://127.0.0.1:{port}"), None)
        };

        let oauth = OAuthHandlers {
            metadata: self.oauth_metadata.clone(),
            registration: self.oauth_registration.clone(),
            token: self.oauth_token.clone(),
            auto_approve_code: self.oauth_auto_approve_code.clone(),
        };
        let handle = std::thread::spawn({
            let state = Arc::clone(&state);
            let auth = Arc::clone(&auth);
            let holds = Arc::clone(&holds);
            let stop = Arc::clone(&stop);
            let origin = origin.clone();
            move || serve(server, state, auth, holds, oauth, origin, stop)
        });

        MockServer {
            origin,
            state,
            auth,
            holds,
            stop,
            handle: Some(handle),
            ws_frontend,
        }
    }
}

/// Run a mock server on an ephemeral localhost port.
pub struct MockServer {
    origin: String,
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    holds: Arc<HoldQueue>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    ws_frontend: Option<std::thread::JoinHandle<()>>,
}

impl MockServer {
    /// Start the configuration of a new server.
    pub fn builder() -> MockServerBuilder {
        MockServerBuilder {
            auth: AuthConfig::default(),
            port: 0,
            oauth_metadata: None,
            oauth_registration: None,
            oauth_token: None,
            oauth_auto_approve_code: None,
            omitted_capabilities: BTreeSet::new(),
            omit_primary_accounts: false,
            calls_in_request: Some(DEFAULT_CALLS_IN_REQUEST),
            changes_page_size: None,
            objects_in_get: None,
            query_page_size: None,
            size_request: Some(DEFAULT_SIZE_REQUEST),
            size_upload: Some(DEFAULT_SIZE_UPLOAD),
            proxy_size_upload: None,
            max_concurrent_requests: Some(4),
            max_concurrent_upload: Some(4),
            well_known_redirect_to: None,
            advertise_origin: None,
            download_via_redirect_to: None,
            max_contact_size: None,
            max_delayed_send: None,
            sieve_max_size_script: 65_536,
            sieve_max_number_scripts: Some(32),
            sieve_max_size_script_name: 512,
            sieve_extensions: vec![
                "fileinto".to_owned(),
                "imap4flags".to_owned(),
                "copy".to_owned(),
                "mailboxid".to_owned(),
                "vacation".to_owned(),
            ],
            sieve_vacation_script: false,
            sieve_validate_long_error: false,
            tasks_enabled: false,
            event_source_advertised: true,
            websocket_enabled: false,
            websocket_supports_push: true,
            refuse_websocket_upgrade: false,
            websocket_upgrade_fault: None,
            websocket_request_delay: Duration::ZERO,
            websocket_idle_limit: None,
            scale_seed: None,
            faults: Faults::default(),
            mappers: crate::mappers::Mappers::default(),
        }
    }

    /// Origin URL (`http://127.0.0.1:<port>`) for `Client::connect`.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Default account id.
    pub fn account_id(&self) -> jmap_proto::Id {
        jmap_proto::Id::new(DEFAULT_ACCOUNT_ID)
    }

    /// Return shared state for fixture setup and white-box assertions.
    pub fn state(&self) -> Arc<Mutex<ServerState>> {
        Arc::clone(&self.state)
    }

    /// Run `f` with an immutable account handle from the shared state.
    /// Panic if `account_id` does not exist in the state.
    pub fn with_account<T>(
        &self,
        account_id: impl Into<jmap_proto::Id>,
        f: impl FnOnce(&crate::state::AccountState) -> T,
    ) -> T {
        let account_id = account_id.into();
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let account = state
            .account(&account_id)
            .unwrap_or_else(|| panic!("mock account {} not found", account_id));
        f(account)
    }

    /// Run `f` with a mutable account handle from the shared state.
    /// Panic if `account_id` does not exist in the state.
    pub fn with_account_mut<T>(
        &self,
        account_id: impl Into<jmap_proto::Id>,
        f: impl FnOnce(&mut crate::state::AccountState) -> T,
    ) -> T {
        let account_id = account_id.into();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let account = state
            .account_mut(&account_id)
            .unwrap_or_else(|| panic!("mock account {} not found", account_id));
        f(account)
    }

    /// Replace accepted bearer tokens with only `token`.
    pub fn set_bearer_token(&self, token: &str) {
        self.auth
            .lock()
            .expect("mock auth lock")
            .replace_bearer(token);
    }

    /// Bind `token` to `principal` with no change to the accepted credentials.
    pub fn identify_bearer_as(&self, token: &str, principal: jmap_proto::Id) {
        self.auth
            .lock()
            .expect("mock auth lock")
            .identify_bearer_as(token, principal);
    }

    /// Accept the current bearer token for `remaining` more requests.
    pub fn expire_bearer_token_after(&self, remaining: usize) {
        self.auth
            .lock()
            .expect("mock auth lock")
            .expire_after(remaining);
    }

    /// Return method call names in request order.
    pub fn method_calls(&self) -> Vec<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.method_calls.clone()
    }

    /// Return the count from [`ServerState::api_requests`].
    pub fn api_requests(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.api_requests
    }

    /// Return total HTTP request body bytes received on `/jmap` and `/upload/*`.
    pub fn request_bytes_received(&self) -> u64 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.request_bytes_received
    }

    /// Reset [`Self::request_bytes_received`] to zero.
    pub fn reset_request_bytes_received(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.request_bytes_received = 0;
    }

    /// Return the count from [`ServerState::unauthorized_responses`].
    pub fn unauthorized_responses(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.unauthorized_responses
    }

    /// Push `change` to every connected `/eventsource` and push-enabled
    /// `/jmap/ws` client.
    pub fn push_state_change(&self, change: &jmap_proto::push::StateChange) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.broadcast_state_change(change);
    }

    /// Hold the response head of each new `/eventsource` request until the
    /// returned hold is released. A test sets its client up first, and the
    /// first connect of the push stream comes after.
    pub fn hold_event_source(&self) -> crate::EventSourceHold {
        let gate = Arc::new(crate::hold::HoldGate::new());
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .event_source
            .hold = Some(Arc::clone(&gate));
        crate::EventSourceHold {
            gate,
            state: Arc::clone(&self.state),
        }
    }

    /// Toggle whether `/jmap/ws` upgrades are rejected with HTTP 503.
    pub fn set_refuse_websocket_upgrade(&self, refuse: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.refuse_websocket_upgrade = refuse;
    }

    /// Set or clear a `/jmap/ws` upgrade fault.
    pub fn set_websocket_upgrade_fault(
        &self,
        fault: Option<crate::websocket::WebSocketUpgradeFault>,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket_upgrade_fault = fault;
    }

    /// Return the total count of `/jmap/ws` upgrade handshake attempts,
    /// including refused and unauthorized attempts.
    pub fn websocket_upgrade_attempts(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.upgrade_attempts
    }

    /// Silently blackhole all currently active `/jmap/ws` connections without
    /// sending a Close frame or closing TCP. New connections work normally.
    pub fn blackhole_websocket_connections(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.blackhole_all();
    }

    /// Arm a one-shot fault that drops the active `/jmap/ws` connection
    /// immediately after dispatching the next `Request` frame without sending
    /// its response.
    pub fn drop_next_websocket_after_dispatch(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket_drop_after_dispatch = true;
    }

    /// Update the artificial per-request delay on `/jmap/ws`.
    pub fn set_websocket_request_delay(&self, delay: Duration) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket_request_delay = delay;
    }

    /// Update the advertised `maxConcurrentRequests` limit and advance `sessionState`.
    pub fn set_max_concurrent_requests(&self, limit: Option<u64>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.max_concurrent_requests = limit;
        state.session_state += 1;
    }

    /// Return the peak number of simultaneously in-flight `/jmap/ws` requests.
    pub fn peak_concurrent_websocket_requests(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.peak_concurrent_requests
    }

    /// Reset the peak concurrent `/jmap/ws` request counter.
    pub fn reset_peak_concurrent_websocket_requests(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.reset_peak_concurrent_requests();
    }

    /// Force-close every currently active `/jmap/ws` connection.
    pub fn drop_websocket_connections(&self) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.drop_all();
    }

    /// Return the count of authenticated JMAP requests handled over `/jmap/ws`.
    pub fn websocket_requests(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket_requests
    }

    /// Return the total count of accepted `/jmap/ws` connections.
    pub fn websocket_connections(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.total_connections
    }

    /// Return the count of currently open `/jmap/ws` connections.
    pub fn active_websocket_connections(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.active_count()
    }

    /// Return the count of currently open `/jmap/ws` connections with push enabled.
    pub fn websocket_push_subscribers(&self) -> usize {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.push_subscriber_count()
    }

    /// Wait until at least one `/jmap/ws` connection has sent `WebSocketPushEnable`.
    pub fn wait_for_websocket_push_subscriber(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self.websocket_push_subscribers() > 0 {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for a /jmap/ws push subscriber"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Return the last `Authorization` header received on an accepted `/jmap/ws` upgrade.
    pub fn last_websocket_authorization(&self) -> Option<String> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.last_authorization.clone()
    }

    /// Return the `pushState` values sent in `WebSocketPushEnable` frames, in order.
    pub fn received_websocket_push_states(&self) -> Vec<Option<String>> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.websocket.received_push_states.clone()
    }

    /// Wait for one `/eventsource` subscriber or panic at timeout.
    pub fn wait_for_event_source_subscriber(&self, timeout: Duration) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let connected = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.event_source.subscriber_count() > 0
            };
            if connected {
                return;
            }
            if std::time::Instant::now() >= deadline {
                panic!("no /eventsource subscriber connected within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Arm a one-shot hold on the next `/jmap` request calling `method` before dispatch.
    ///
    /// While the matching request waits on a dedicated thread, other HTTP requests
    /// proceed normally. Releasing the returned [`MethodHold`] runs dispatch against
    /// the current server state and sends the HTTP response.
    pub fn hold_next_method(&self, method: impl Into<String>) -> MethodHold {
        self.hold_next_method_at(method, HoldPoint::BeforeDispatch)
    }

    /// Arm a one-shot HTTP status failure for the next API request calling `method`.
    ///
    /// When a request containing `method` arrives, the server records the
    /// attempted method calls, consumes this entry, and answers with HTTP
    /// `status` and a problem JSON body without dispatching any call in the
    /// request. Use `401` for a sign-in failure or `503` for a transient server
    /// failure. Later calls to `method` dispatch normally.
    pub fn fail_next_method_with_status(&self, method: impl Into<String>, status: u16) {
        assert!(
            !(200..300).contains(&status),
            "failure status must not be 2xx, got {status}"
        );
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .fail_next_method_with_status
            .push_back((method.into(), status));
    }

    /// Arm a one-shot `SetError` of `error_type` for the next `Email/set`
    /// `update` targeting `id`.
    ///
    /// The matching `update` reports `id` in `notUpdated` without modifying
    /// the email. Other ids, `destroy` calls, and later updates of `id` are
    /// unaffected.
    pub fn fail_next_email_set_update(
        &self,
        id: impl Into<jmap_proto::Id>,
        error_type: impl Into<String>,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .fail_next_email_set_update
            .push_back((id.into(), error_type.into()));
    }

    /// Arm a one-shot `SetError` of `error_type` for the next `Email/set`
    /// `destroy` targeting `id`.
    ///
    /// The matching `destroy` reports `id` in `notDestroyed` without removing
    /// the email. Other ids, `update` calls, and later destroys of `id` are
    /// unaffected.
    pub fn fail_next_email_set_destroy(
        &self,
        id: impl Into<jmap_proto::Id>,
        error_type: impl Into<String>,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .fail_next_email_set_destroy
            .push_back((id.into(), error_type.into()));
    }

    /// Arm a one-shot hold on the next `/jmap` request calling `method` at `point`.
    pub fn hold_next_method_at(&self, method: impl Into<String>, point: HoldPoint) -> MethodHold {
        self.holds.arm(method.into(), point)
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.drop_websocket_connections();
        self.holds.release_all_and_join();
        if let Some(handle) = self.ws_frontend.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    server: tiny_http::Server,
    state: Arc<Mutex<ServerState>>,
    auth: Arc<Mutex<AuthConfig>>,
    holds: Arc<HoldQueue>,
    oauth: OAuthHandlers,
    origin: String,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::SeqCst) {
        match server.recv_timeout(Duration::from_millis(20)) {
            Ok(Some(request)) => handle_request(request, &state, &auth, &holds, &oauth, &origin),
            Ok(None) => {}
            Err(_) => break,
        }
    }
}

fn handle_request(
    mut request: tiny_http::Request,
    state: &Arc<Mutex<ServerState>>,
    auth: &Mutex<AuthConfig>,
    holds: &HoldQueue,
    oauth: &OAuthHandlers,
    origin: &str,
) {
    // RFC 8414 metadata is public. Serve this route without auth.
    if request.method() == &tiny_http::Method::Get
        && request.url().split('?').next().unwrap_or_default()
            == "/.well-known/oauth-authorization-server"
    {
        match oauth.metadata.as_deref() {
            Some(metadata) => respond_json(request, 200, &metadata(origin)),
            None => respond_json(
                request,
                404,
                &json!({"status": 404, "detail": "this deployment publishes no OAuth 2.0 metadata"}),
            ),
        }
        return;
    }

    // Serve client registration without auth.
    if request.method() == &tiny_http::Method::Post
        && request.url().split('?').next().unwrap_or_default() == "/oauth/register"
    {
        let mut body = Vec::new();
        if request.as_reader().read_to_end(&mut body).is_err() {
            respond_json(request, 400, &json!({"detail": "unreadable body"}));
            return;
        }
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            respond_json(request, 400, &json!({"detail": "invalid JSON"}));
            return;
        };
        match oauth.registration.as_deref() {
            Some(handler) => {
                let (status, response) = handler(&parsed);
                respond_json(request, status, &response);
            }
            None => respond_json(
                request,
                404,
                &json!({"status": 404, "detail": "this deployment offers no client registration"}),
            ),
        }
        return;
    }

    // Serve token requests without auth for public client flows.
    if request.method() == &tiny_http::Method::Post
        && request.url().split('?').next().unwrap_or_default() == "/oauth/token"
    {
        let mut body = Vec::new();
        if request.as_reader().read_to_end(&mut body).is_err() {
            respond_json(request, 400, &json!({"error": "invalid_request"}));
            return;
        }
        let fields = parse_form_body(&body);
        match oauth.token.as_deref() {
            Some(handler) => {
                let (status, response) = handler(&fields);
                respond_json(request, status, &response);
            }
            None => respond_json(
                request,
                404,
                &json!({"status": 404, "detail": "this deployment offers no token endpoint"}),
            ),
        }
        return;
    }

    // The sign-in page and its redirect target are public, as on a real server.
    if let Some(code) = oauth.auto_approve_code.as_deref()
        && request.method() == &tiny_http::Method::Get
    {
        let (path, query) = request.url().split_once('?').unwrap_or((request.url(), ""));
        if path == "/oauth/authorize" {
            let location = authorization_redirect(&parse_form_body(query.as_bytes()), code);
            let response = tiny_http::Response::empty(302).with_header(
                tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                    .expect("a valid Location header"),
            );
            let _ = request.respond(response);
            return;
        }
        if path == "/oauth/callback" {
            let _ = request.respond(tiny_http::Response::from_string("signed in"));
            return;
        }
    }

    // In redirect mode, serve both discovery routes before the 401 gate.
    let (session_via_redirect, well_known_redirect_to) = {
        let state = state.lock().expect("mock state lock");
        (
            state.session_via_redirect,
            state.well_known_redirect_to.clone(),
        )
    };
    if session_via_redirect || well_known_redirect_to.is_some() {
        let path_only = request.url().split('?').next().unwrap_or_default();
        if request.method() == &tiny_http::Method::Get && path_only == "/.well-known/jmap" {
            let target_origin = well_known_redirect_to.as_deref().unwrap_or(origin);
            let location = format!("{target_origin}/jmap/session");
            let response = tiny_http::Response::empty(307).with_header(
                tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                    .expect("location header"),
            );
            let _ = request.respond(response);
            return;
        }
        if request.method() == &tiny_http::Method::Get && path_only == "/jmap/session" {
            let authorization = request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Authorization"))
                .map(|header| header.value.as_str().to_owned());
            let authorized = auth
                .lock()
                .expect("mock auth lock")
                .authorized(authorization.as_deref());
            let state = state.lock().expect("mock state lock");
            let session = session_document(&state, origin, authorized);
            respond_json(
                request,
                200,
                &serde_json::to_value(&session).expect("session serializes"),
            );
            return;
        }
    }

    let authorization = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .map(|header| header.value.as_str().to_owned());
    let mut auth_guard = auth.lock().expect("mock auth lock");
    let authorized = auth_guard.authorized(authorization.as_deref());
    let caller = auth_guard.identity_for(authorization.as_deref());
    drop(auth_guard);
    if !authorized {
        state
            .lock()
            .expect("mock state lock")
            .unauthorized_responses += 1;
        respond_json(
            request,
            401,
            &json!({
                "type": "urn:ietf:params:jmap:error:unauthorized",
                "status": 401,
                "detail": "authentication required",
            }),
        );
        return;
    }

    let url = request.url().to_owned();
    let path = url.split('?').next().unwrap_or(&url).to_owned();
    let method = request.method().clone();

    let has_redirect = state
        .lock()
        .expect("mock state lock")
        .has_hostile(crate::hostile::HostileScenario::RedirectOtherOrigin);
    if has_redirect && path == "/jmap" {
        let location = "https://evil.example.com/jmap";
        let response = tiny_http::Response::empty(307).with_header(
            tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                .expect("location header"),
        );
        let _ = request.respond(response);
        return;
    }

    match (method, path.as_str()) {
        (tiny_http::Method::Get, "/.well-known/jmap") => {
            let state = state.lock().expect("mock state lock");
            let session = session_document(&state, origin, true);
            respond_json(
                request,
                200,
                &serde_json::to_value(&session).expect("session serializes"),
            );
        }
        (tiny_http::Method::Get, "/eventsource") => {
            let query = url.split_once('?').map(|(_, query)| query).unwrap_or("");
            crate::eventsource::spawn_and_respond(request, query, state);
        }
        (tiny_http::Method::Post, "/jmap") => {
            let (has_deep_json, has_numbers, has_invalid_utf8) = {
                let s = state.lock().expect("mock state lock");
                (
                    s.has_hostile(crate::hostile::HostileScenario::DeepJson),
                    s.has_hostile(crate::hostile::HostileScenario::NumbersOutOfRange),
                    s.has_hostile(crate::hostile::HostileScenario::InvalidUtf8MethodResponse)
                        || s.has_hostile(crate::hostile::HostileScenario::InvalidUtf8),
                )
            };
            if has_deep_json {
                let mut raw = String::with_capacity(30000);
                raw.push_str(r#"{"sessionState":"1","methodResponses":[["Core/echo",{"depth":"#);
                for _ in 0..10_000 {
                    raw.push('[');
                }
                raw.push_str("42");
                for _ in 0..10_000 {
                    raw.push(']');
                }
                raw.push_str(r#"},"c1"]]}"#);
                respond_raw(request, 200, b"application/json", raw.into_bytes());
                return;
            }
            if has_numbers {
                let raw = br#"{"sessionState":"1","methodResponses":[["Email/query",{"accountId":"A1","queryState":"q1","canCalculateChanges":false,"position":-1,"negativeCount":-42,"total":99999999999999999999999999999999,"ids":[]},"c1"]]}"#;
                respond_raw(request, 200, b"application/json", raw.to_vec());
                return;
            }
            if has_invalid_utf8 {
                let mut body = Vec::new();
                let _ = request.as_reader().read_to_end(&mut body);
                let call_id = serde_json::from_slice::<jmap_proto::request::Request>(&body)
                    .ok()
                    .and_then(|r| r.method_calls.into_iter().next().map(|c| c.call_id))
                    .unwrap_or_else(|| "c1".to_string());
                let mut raw = Vec::new();
                raw.extend_from_slice(
                    br#"{"sessionState":"1","methodResponses":[["Core/echo",{"invalid":"bad "#,
                );
                raw.push(0xFF);
                raw.extend_from_slice(br#" utf8"},""#);
                raw.extend_from_slice(call_id.as_bytes());
                raw.extend_from_slice(br#""]]}"#);
                respond_raw(request, 200, b"application/json", raw);
                return;
            }
            let mut body = Vec::new();
            if request.as_reader().read_to_end(&mut body).is_err() {
                respond_json(request, 400, &json!({"detail": "unreadable body"}));
                return;
            }
            {
                let mut state = state.lock().expect("mock state lock");
                state.request_bytes_received += body.len() as u64;
            }
            if let Some((point, gate)) = holds.take_matching(&body) {
                match point {
                    HoldPoint::BeforeDispatch => {
                        let state = Arc::clone(state);
                        let worker = std::thread::spawn(move || {
                            gate.arrive_and_wait();
                            let mut state = state.lock().expect("mock state lock");
                            let (status, response) =
                                dispatch::handle_api(&mut state, &body, caller.as_ref());
                            drop(state);
                            respond_json(request, status, &response);
                        });
                        holds.record_worker(worker);
                        return;
                    }
                    HoldPoint::BeforeResponse => {
                        let mut state = state.lock().expect("mock state lock");
                        let (status, response) =
                            dispatch::handle_api(&mut state, &body, caller.as_ref());
                        drop(state);
                        let worker = std::thread::spawn(move || {
                            gate.arrive_and_wait();
                            respond_json(request, status, &response);
                        });
                        holds.record_worker(worker);
                        return;
                    }
                }
            }
            let mut state = state.lock().expect("mock state lock");
            let (status, response) = dispatch::handle_api(&mut state, &body, caller.as_ref());
            drop(state);
            respond_json(request, status, &response);
        }
        (tiny_http::Method::Post, _) if path.starts_with("/upload/") => {
            let decoded = path_segments(&path);
            let segments: Vec<&str> = decoded.iter().map(String::as_str).collect();
            let ["upload", account_id] = segments.as_slice() else {
                respond_json(
                    request,
                    404,
                    &json!({"status": 404, "detail": "bad upload path"}),
                );
                return;
            };
            let account_id = jmap_proto::Id::new(*account_id);
            let content_type = request
                .headers()
                .iter()
                .find(|header| header.field.equiv("Content-Type"))
                .map(|header| header.value.as_str().to_owned())
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            let mut data = Vec::new();
            if request.as_reader().read_to_end(&mut data).is_err() {
                respond_json(request, 400, &json!({"detail": "unreadable body"}));
                return;
            }
            let mut state = state.lock().expect("mock state lock");
            let size = data.len() as u64;
            state.request_bytes_received += size;
            if state.proxy_size_upload.is_some_and(|limit| size > limit) {
                drop(state);
                let page = "<html><h1>413 Request Entity Too Large</h1></html>";
                let _ =
                    request.respond(tiny_http::Response::from_string(page).with_status_code(413));
                return;
            }
            // RFC 8620 §6.1: oversize uploads return a request-level limit error.
            if state.size_upload.is_some_and(|limit| size > limit) {
                drop(state);
                respond_json(
                    request,
                    400,
                    &json!({
                        "type": "urn:ietf:params:jmap:error:limit",
                        "limit": "maxSizeUpload",
                        "status": 400,
                        "detail": "the upload is larger than maxSizeUpload",
                    }),
                );
                return;
            }
            let Some(account) = state.account_mut(&account_id) else {
                drop(state);
                respond_json(
                    request,
                    404,
                    &json!({"status": 404, "detail": "no such account"}),
                );
                return;
            };
            let blob_id = account.add_blob(content_type.clone(), data);
            let is_mismatch = state.has_hostile(crate::hostile::HostileScenario::BlobSizeMismatch);
            drop(state);
            let reported_size = if is_mismatch { 1_000_000 } else { size };
            respond_json(
                request,
                201,
                &json!({
                    "accountId": account_id,
                    "blobId": blob_id,
                    "type": content_type,
                    "size": reported_size,
                }),
            );
        }
        (tiny_http::Method::Get, _) if path.starts_with("/download/") => {
            let (redirect_to, reject_accept_json) = {
                let state = state.lock().expect("mock state lock");
                (
                    state.download_via_redirect_to.clone(),
                    state.reject_download_accept_json,
                )
            };
            if reject_accept_json {
                let accept = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("Accept"))
                    .map(|header| header.value.as_str());
                if accept == Some("application/json") {
                    respond_json(
                        request,
                        406,
                        &json!({"status": 406, "detail": "blob download does not answer JSON"}),
                    );
                    return;
                }
            }
            if let Some(redirect_to) = redirect_to {
                let location = format!("{redirect_to}{url}");
                let response = tiny_http::Response::empty(302).with_header(
                    tiny_http::Header::from_bytes(&b"Location"[..], location.as_bytes())
                        .expect("location header"),
                );
                let _ = request.respond(response);
                return;
            }
            let decoded = path_segments(&path);
            let segments: Vec<&str> = decoded.iter().map(String::as_str).collect();
            let ["download", account_id, blob_id, _name] = segments.as_slice() else {
                respond_json(
                    request,
                    404,
                    &json!({"status": 404, "detail": "bad download path"}),
                );
                return;
            };
            let (blob_info, is_mismatch) = {
                let state = state.lock().expect("mock state lock");
                (
                    state
                        .account(&jmap_proto::Id::new(*account_id))
                        .and_then(|account| account.blobs.get(&jmap_proto::Id::new(*blob_id)))
                        .map(|blob| (blob.data.clone(), blob.content_type.clone())),
                    state.has_hostile(crate::hostile::HostileScenario::BlobSizeMismatch),
                )
            };
            match blob_info {
                Some((data, content_type)) => {
                    let served_data = if is_mismatch { b"short".to_vec() } else { data };
                    let response = tiny_http::Response::from_data(served_data)
                        .with_status_code(200)
                        .with_header(
                            tiny_http::Header::from_bytes(
                                &b"Content-Type"[..],
                                content_type.as_bytes(),
                            )
                            .expect("content type header"),
                        );
                    let _ = request.respond(response);
                }
                None => {
                    respond_json(
                        request,
                        404,
                        &json!({"status": 404, "detail": "no such blob"}),
                    );
                }
            }
        }
        _ => respond_json(
            request,
            404,
            &json!({"status": 404, "detail": format!("no route for {path}")}),
        ),
    }
}

/// Split a request path and decode each segment.
/// Keep `%2F` as data inside an id.
fn path_segments(path: &str) -> Vec<String> {
    path.trim_start_matches('/')
        .split('/')
        .map(percent_decode)
        .collect()
}

/// Parse an OAuth token body.
/// Treat `+` as space before percent decoding.
fn parse_form_body(body: &[u8]) -> BTreeMap<String, String> {
    String::from_utf8_lossy(body)
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| {
            (
                percent_decode(&key.replace('+', " ")),
                percent_decode(&value.replace('+', " ")),
            )
        })
        .collect()
}

/// The characters that RFC 3986 section 2.3 does not reserve stay as they are.
const QUERY_VALUE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The RFC 6749 section 4.1.2 redirect for an approved authorization request:
/// its `redirect_uri` with `code` and its `state` added to the query.
fn authorization_redirect(query: &BTreeMap<String, String>, code: &str) -> String {
    let redirect_uri = query.get("redirect_uri").map_or("", String::as_str);
    let separator = if redirect_uri.contains('?') { '&' } else { '?' };
    let mut location = format!(
        "{redirect_uri}{separator}code={}",
        percent_encoding::utf8_percent_encode(code, QUERY_VALUE)
    );
    if let Some(state) = query.get("state") {
        location.push_str("&state=");
        location.extend(percent_encoding::utf8_percent_encode(state, QUERY_VALUE));
    }
    location
}

/// Decode percent escapes in one path segment.
fn percent_decode(segment: &str) -> String {
    percent_encoding::percent_decode_str(segment)
        .decode_utf8_lossy()
        .into_owned()
}

fn respond_json(request: tiny_http::Request, status: u16, body: &Value) {
    let payload = serde_json::to_string(body).expect("JSON body serializes");
    let response = tiny_http::Response::from_string(payload)
        .with_status_code(status)
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                .expect("static header"),
        );
    // Ignore response write errors. The client can close first.
    let _ = request.respond(response);
}

fn respond_raw(request: tiny_http::Request, status: u16, content_type: &[u8], body: Vec<u8>) {
    let response = tiny_http::Response::from_data(body)
        .with_status_code(status)
        .with_header(
            tiny_http::Header::from_bytes(&b"Content-Type"[..], content_type)
                .expect("content type header"),
        );
    let _ = request.respond(response);
}

/// List capabilities each account offers unless a test omits one.
const ACCOUNT_CAPABILITIES: &[&str] = &[
    CAPABILITY_MAIL,
    CAPABILITY_SUBMISSION,
    CAPABILITY_CONTACTS,
    CAPABILITY_CALENDARS,
    CAPABILITY_VACATION_RESPONSE,
    CAPABILITY_QUOTA,
    CAPABILITY_SIEVE,
    CAPABILITY_BLOB,
    CAPABILITY_TASKS,
];

/// Build a capability object for `capability`.
/// Return `{}` for capabilities with no extra fields.
fn capability_value(capability: &str, state: &ServerState) -> Value {
    if capability == CAPABILITY_SIEVE {
        let mut capability = SieveCapability::new(state.sieve_max_size_script)
            .with_sieve_extensions(state.sieve_extensions.iter().cloned());
        if let Some(max_number_scripts) = state.sieve_max_number_scripts {
            capability = capability.with_max_number_scripts(max_number_scripts);
        }
        let mut value = serde_json::to_value(capability).expect("SieveCapability serializes");
        if let Value::Object(ref mut object) = value {
            object.insert(
                "maxSizeScriptName".to_owned(),
                json!(state.sieve_max_size_script_name),
            );
        }
        value
    } else if capability == CAPABILITY_BLOB {
        serde_json::to_value(
            BlobCapability::new()
                .with_max_size_blob_set(DEFAULT_SIZE_UPLOAD)
                .with_max_data_sources(16)
                .with_supported_type_names(["Email", "Thread", "SieveScript"])
                .with_supported_digest_algorithms(["sha-256", "sha-512"]),
        )
        .expect("BlobCapability serializes")
    } else if capability == CAPABILITY_TASKS {
        serde_json::to_value(
            TasksCapability::new()
                .with_max_tasks_per_get(state.objects_in_get())
                .with_max_tasks_per_set(128)
                .with_max_task_lists_per_get(state.objects_in_get()),
        )
        .expect("TasksCapability serializes")
    } else if capability == CAPABILITY_CALENDARS {
        let mut capability = CalendarsCapability::new();
        if let Some(limit) = state.calendar_max_participants_per_event {
            capability = capability.with_max_participants_per_event(limit);
        }
        serde_json::to_value(capability).expect("CalendarsCapability serializes")
    } else {
        json!({})
    }
}

/// Build the RFC 8620 section 2 session document from `state`.
fn session_document(state: &ServerState, origin: &str, authorized: bool) -> Session {
    let mut accounts = std::collections::BTreeMap::new();
    let owner_name = if authorized {
        state
            .accounts
            .iter()
            .find_map(|(_, account)| account.is_personal.then(|| account.name.clone()))
            .or_else(|| {
                state
                    .accounts
                    .iter()
                    .next()
                    .map(|(_, account)| account.name.clone())
            })
    } else {
        None
    };
    if authorized {
        let listed = state.accounts.iter().filter(|(_, account)| {
            !account.listed_only_when_shared || account.shares_a_collection()
        });
        for (id, account) in listed {
            let mut account_capabilities: std::collections::BTreeMap<String, Value> =
                ACCOUNT_CAPABILITIES
                    .iter()
                    .filter(|capability| !state.omitted_capabilities.contains(**capability))
                    .map(|capability| {
                        (
                            (*capability).to_owned(),
                            capability_value(capability, state),
                        )
                    })
                    .collect();
            // Add `submission` account data only when `maxDelayedSend` is set.
            if let Some(seconds) = state.max_delayed_send
                && !state.omitted_capabilities.contains(CAPABILITY_SUBMISSION)
            {
                account_capabilities.insert(
                    CAPABILITY_SUBMISSION.to_owned(),
                    json!({
                        "maxDelayedSend": seconds,
                        "submissionExtensions": {"FUTURERELEASE": []},
                    }),
                );
            }
            if state.snooze_extension {
                account_capabilities.insert(CAPABILITY_CYRUS_MAIL.to_owned(), json!({}));
            }
            if !state.omitted_capabilities.contains(CAPABILITY_PRINCIPALS) {
                account_capabilities.insert(
                    CAPABILITY_PRINCIPALS.to_owned(),
                    json!({"currentUserPrincipalId": account.current_user_principal_id}),
                );
                if let Some(principal_id) = &account.current_user_principal_id {
                    account_capabilities.insert(
                        CAPABILITY_PRINCIPALS_OWNER.to_owned(),
                        json!({
                            "accountIdForPrincipal": id,
                            "principalId": principal_id,
                        }),
                    );
                }
            }
            let name = if state.shared_account_name_copies_user && !account.is_personal {
                owner_name.clone().unwrap_or_else(|| account.name.clone())
            } else {
                account.name.clone()
            };
            accounts.insert(
                id.clone(),
                Account::new(name)
                    .is_personal(account.is_personal)
                    .with_capabilities(account_capabilities),
            );
        }
    }

    let first_account = if authorized {
        state.accounts.iter().next()
    } else {
        None
    };
    let primary_accounts = if state.omit_primary_accounts {
        std::collections::BTreeMap::new()
    } else {
        first_account
            .map(|(id, _)| {
                ACCOUNT_CAPABILITIES
                    .iter()
                    .filter(|capability| !state.omitted_capabilities.contains(**capability))
                    .map(|capability| ((*capability).to_owned(), id.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };

    // Build `core`. Omit optional limits when unset.
    let mut core = json!({
        "maxObjectsInGet": state.objects_in_get(),
        "maxObjectsInSet": 128,
        "collationAlgorithms": ["i;ascii-casemap"],
    });
    if let Some(limit) = state.max_concurrent_requests {
        core["maxConcurrentRequests"] = json!(limit);
    }
    if let Some(limit) = state.max_concurrent_upload {
        core["maxConcurrentUpload"] = json!(limit);
    }
    if let Some(size_request) = state.size_request {
        core["maxSizeRequest"] = json!(size_request);
    }
    if let Some(size_upload) = state.size_upload {
        core["maxSizeUpload"] = json!(size_upload);
    }
    if let Some(calls_in_request) = state.calls_in_request {
        core["maxCallsInRequest"] = json!(calls_in_request);
    }

    let advertised = state.advertise_origin.as_deref().unwrap_or(origin);

    let mut capabilities: std::collections::BTreeMap<String, Value> =
        [(CAPABILITY_CORE.to_owned(), core)]
            .into_iter()
            .chain(
                ACCOUNT_CAPABILITIES
                    .iter()
                    .chain([&CAPABILITY_PRINCIPALS, &CAPABILITY_PRINCIPALS_OWNER])
                    .filter(|capability| !state.omitted_capabilities.contains(**capability))
                    .map(|capability| {
                        (
                            (*capability).to_owned(),
                            capability_value(capability, state),
                        )
                    }),
            )
            .collect();
    if state.snooze_extension {
        capabilities.insert(CAPABILITY_CYRUS_MAIL.to_owned(), json!({}));
    }
    if state.websocket_enabled && !state.omitted_capabilities.contains(CAPABILITY_WEBSOCKET) {
        let ws_origin = if let Some(rest) = advertised.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = advertised.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            advertised.to_owned()
        };
        capabilities.insert(
            CAPABILITY_WEBSOCKET.to_owned(),
            json!({
                "url": format!("{ws_origin}/jmap/ws"),
                "supportsPush": state.websocket_supports_push,
            }),
        );
    }

    let username = first_account
        .map(|(_, account)| account.name.clone())
        .unwrap_or_default();

    let (api_url, download_url, upload_url, event_source_url) =
        if state.has_hostile(crate::hostile::HostileScenario::SessionUrlsOtherOrigin) {
            (
                "https://evil.example.com/jmap".to_owned(),
                "https://evil.example.com/download/{accountId}/{blobId}/{name}".to_owned(),
                "https://evil.example.com/upload/{accountId}".to_owned(),
                Some("https://evil.example.com/eventsource".to_owned()),
            )
        } else if state.has_hostile(crate::hostile::HostileScenario::SessionUrlsFile) {
            (
                "file:///dev/null".to_owned(),
                "file:///etc/passwd".to_owned(),
                "file:///tmp/evil".to_owned(),
                Some("file:///dev/zero".to_owned()),
            )
        } else {
            (
                format!("{advertised}/jmap"),
                format!("{advertised}/download/{{accountId}}/{{blobId}}/{{name}}"),
                format!("{advertised}/upload/{{accountId}}"),
                state
                    .event_source_advertised
                    .then(|| format!("{advertised}/eventsource")),
            )
        };

    let mut session = Session::new(
        username,
        api_url,
        download_url,
        upload_url,
        state.session_state(),
    )
    .with_capabilities(capabilities)
    .with_primary_accounts(primary_accounts)
    .with_accounts(accounts);
    if let Some(event_source_url) = event_source_url {
        session = session.with_event_source_url(event_source_url);
    }
    session
}

#[cfg(test)]
mod tests {
    use super::{path_segments, percent_decode};

    #[test]
    fn an_escaped_separator_stays_inside_its_segment() {
        assert_eq!(
            path_segments("/download/A1/b%2F1/name.bin"),
            ["download", "A1", "b/1", "name.bin"],
            "%2F is a character of the id, not a path separator"
        );
    }

    #[test]
    fn the_escapes_a_client_writes_come_back_off() {
        assert_eq!(percent_decode("b%231%3F2%2F3%204%255"), "b#1?2/3 4%5");
        assert_eq!(percent_decode("%C3%A4"), "ä");
        assert_eq!(percent_decode("%c3%a4"), "ä", "hex digits in either case");
    }

    #[test]
    fn a_segment_without_escapes_is_itself() {
        assert_eq!(percent_decode("B1"), "B1");
        assert_eq!(percent_decode(""), "");
    }

    #[test]
    fn a_malformed_escape_is_kept_rather_than_swallowed() {
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("a%zz"), "a%zz");
        assert_eq!(percent_decode("%2"), "%2");
    }
}
