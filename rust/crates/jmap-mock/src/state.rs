// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! In-memory state for the mock server.
//! Store typed objects per account and allocate ids.
//! Track type counters and keep an append-only change log.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::Sender;

use jmap_proto::error::MethodError;
use jmap_proto::push::StateChange;
use jmap_proto::{Id, State};

/// Per-account type counters from [`ServerState::type_state_snapshot`].
pub type TypeStateSnapshot = BTreeMap<Id, BTreeMap<&'static str, u64>>;

/// How the implicit `Email/set` of an accepted `EmailSubmission/set` fails (RFC 8621 §7.5).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SubmissionUpdateFault {
    /// Each update is in `notUpdated` with a `SetError` of this type.
    NotUpdated(String),
    /// The answer is a method-level error of this type.
    Method(String),
}

/// Mock server state for fixture seeding and assertions.
#[non_exhaustive]
pub struct ServerState {
    /// Counter behind the session `state`.
    pub session_state: u64,
    /// Accounts by id.
    pub accounts: BTreeMap<Id, AccountState>,
    /// Method names in call order for request-shape assertions.
    pub method_calls: Vec<String>,
    /// Authenticated API requests dispatched to method handlers over HTTP.
    pub api_requests: usize,
    /// Authenticated API requests dispatched over `/jmap/ws`.
    pub websocket_requests: usize,
    /// Total HTTP request body bytes received on `/jmap` and `/upload/*`.
    pub request_bytes_received: u64,
    /// Requests refused with HTTP 401 before dispatch.
    pub unauthorized_responses: usize,
    /// Capability URNs omitted from the session document.
    pub omitted_capabilities: BTreeSet<String>,
    /// Whether `primaryAccounts` is omitted from the session document.
    pub omit_primary_accounts: bool,
    /// Optional `maxCallsInRequest` at `/api`. `None` means unlimited.
    pub calls_in_request: Option<u64>,
    /// Optional max ids in each `/changes` response. `None` returns all ids.
    pub changes_page_size: Option<u64>,
    /// Whether `/changes` keeps returning non-terminating pages.
    pub changes_never_terminates: bool,
    /// Use Stalwart-style `invalidArguments` for invalid `/changes` `sinceState`.
    pub stalwart_shaped_unrecognized_changes_state: bool,
    /// Optional `Email/get` id limit. `None` uses [`crate::DEFAULT_OBJECTS_IN_GET`].
    pub objects_in_get: Option<u64>,
    /// Whether `Email/get` appends objects the client did not request.
    pub email_get_includes_unrequested: bool,
    /// Whether `Mailbox/get` omits `shareWith` unless named in `properties`.
    pub mailbox_get_omits_unnamed_share_with: bool,
    /// Whether `Mailbox/get` with `ids: null` fails over `maxObjectsInGet`, as Stalwart does.
    pub mailbox_get_refuses_all_over_limit: bool,
    /// Whether `ContactCard/get` rewrites photo media URIs to a local `file:` URI.
    pub contact_photo_uses_file_uri: bool,
    /// Whether `ContactCard` photo `data:` URIs are served as `blobId` plus `mediaType`.
    pub contact_photo_data_uri_as_blob_id: bool,
    /// Whether `ContactCard/set` leaves `uid` unset on a create that omits it,
    /// instead of assigning one (RFC 9553 section 2.1.8 requires a server to
    /// assign one; a real server was found not to).
    pub contact_create_omits_uid: bool,
    /// Whether `ContactCard/set` accepts a `members` key that names no card,
    /// as Stalwart does (RFC 9553 section 2.1.6 does not require a card).
    pub contact_members_any_uid: bool,
    /// Whether `CalendarEvent/get` rewrites link `href` values to a local `file:` URI.
    pub calendar_event_link_uses_file_uri: bool,
    /// Whether `CalendarEvent/get` with `properties` null leaves out the
    /// `iCalendar` member of each alert, as Stalwart does.
    pub alert_ical_only_when_named: bool,
    /// Whether `CalendarEvent/get` with `properties` null leaves out the
    /// `iCalendar` member of each event, as Stalwart does.
    pub event_ical_only_when_named: bool,
    /// Whether `CalendarEvent/get` leaves out an id that no event can have,
    /// instead of naming it in `notFound`, as Stalwart does.
    pub event_get_omits_foreign_ids: bool,
    /// Whether `CalendarEvent/get` for the `uid` of an event gives that event
    /// under its own id, as Cyrus does.
    pub event_get_finds_uids: bool,
    /// Optional max ids per `Email/query` page. `None` returns all ids.
    pub query_page_size: Option<u64>,
    /// Whether `Email/query` keeps returning capped non-empty pages forever.
    pub query_never_terminates: bool,
    /// Whether a capped `ContactCard/query` or `CalendarEvent/query` page omits `limit`.
    pub query_hides_limit: bool,
    /// Optional `maxSizeRequest` in bytes; `None` means unlimited.
    pub size_request: Option<u64>,
    /// Optional `maxSizeUpload` in bytes; `None` means unlimited.
    pub size_upload: Option<u64>,
    /// Largest upload in bytes that a proxy in front of the server passes on; `None` means no proxy.
    pub proxy_size_upload: Option<u64>,
    /// Optional `maxConcurrentRequests`; `None` means unlimited.
    pub max_concurrent_requests: Option<u64>,
    /// Optional `maxConcurrentUpload`; `None` means unlimited.
    pub max_concurrent_upload: Option<u64>,
    /// Route `/.well-known/jmap` to `/jmap/session` in auth redirect tests.
    pub session_via_redirect: bool,
    /// Optional redirect origin for `GET /.well-known/jmap`.
    /// `None` keeps discovery on this origin.
    pub well_known_redirect_to: Option<String>,
    /// Optional origin override for `apiUrl`, `downloadUrl`, `uploadUrl`, and `eventSourceUrl`.
    pub advertise_origin: Option<String>,
    /// Whether shared-account names in the session copy the user account name.
    pub shared_account_name_copies_user: bool,
    /// Optional redirect origin for `GET /download/...`.
    /// `None` serves blobs.
    pub download_via_redirect_to: Option<String>,
    /// Whether `GET /download/...` rejects `Accept: application/json` with `406`.
    pub reject_download_accept_json: bool,
    /// Whether `EmailSubmission/set` create omits echoed `identityId` and `emailId`.
    pub terse_submission_create: bool,
    /// Whether `EmailSubmission/set` create refuses an envelope `mailFrom` that
    /// is not the address of the identity as `forbiddenFrom`.
    pub submission_checks_mail_from: bool,
    /// SMTP reply with which `EmailSubmission/set` create refuses each envelope
    /// sender as `forbiddenMailFrom`.
    pub reject_mail_from: Option<String>,
    /// Whether `ContactCard/set` create keeps only `id` in `created`.
    pub terse_contact_create: bool,
    /// Optional largest `ContactCard` create payload in JSON octets.
    /// Reject a larger payload as `tooLarge` (RFC 8620 section 5.3).
    pub max_contact_size: Option<u64>,
    /// Whether new `AddressBook` and `Calendar` objects default to `isSubscribed: false`.
    pub new_collections_default_unsubscribed: bool,
    /// Whether a new `Mailbox` defaults to `isSubscribed: false`.
    pub new_mailboxes_default_unsubscribed: bool,
    /// Whether `CalendarEvent/set` create returns only `id` in `created`.
    pub terse_calendar_event_create: bool,
    /// Disable scheduling support on this server when true.
    /// Reject `sendSchedulingMessages` in `CalendarEvent/set` as unknown.
    /// See RFC 8620 section 3.9.
    pub without_scheduling: bool,
    /// Whether `CalendarEvent/set` refuses a patch whose parent path does not exist.
    /// Cyrus does this; RFC 8620 section 5.3 requires it.
    /// It then also refuses an update that leaves an override path with no parent.
    /// Stalwart does this; RFC 8984 section 1.4.9 requires it.
    pub calendar_event_patch_needs_parents: bool,
    /// Whether `CalendarEvent/set` ignores the per-user fields of an occurrence if an update
    /// changes no shared property: it stores no new override and keeps a removed one.
    /// The answer is still `updated`. Stalwart 1.3.2 does this.
    pub drops_per_user_overrides: bool,
    /// Optional `maxParticipantsPerEvent` (draft-ietf-jmap-calendars section 5.9).
    /// `None` means no limit, and the capability stays unadvertised.
    pub calendar_max_participants_per_event: Option<u64>,
    /// Whether collection create omits echoed `name` and keeps the server value.
    pub terse_collection_create: bool,
    /// Whether collection create omits `id` to model an RFC-violating server.
    pub id_omitting_collection_create: bool,
    /// Whether collection creates fail with `notCreated/forbidden`.
    pub reject_collection_create: bool,
    /// Whether a new collection gets owner `myRights` with `mayShare: false`.
    pub created_collections_not_shareable: bool,
    /// Optional `maxDelayedSend` value in the submission capability.
    pub max_delayed_send: Option<u64>,
    /// Advertise the Cyrus snooze extension when true.
    /// In this mode, the server accepts `Email.snoozed`.
    pub snooze_extension: bool,
    /// Largest accepted Sieve script source size in octets.
    pub sieve_max_size_script: u64,
    /// Largest number of Sieve scripts this account allows.
    pub sieve_max_number_scripts: Option<u64>,
    /// Largest accepted Sieve script name size in octets.
    pub sieve_max_size_script_name: u64,
    /// Advertised Sieve extension names.
    pub sieve_extensions: Vec<String>,
    /// Mirror VacationResponse enablement to an active server-managed Sieve script.
    pub sieve_vacation_script: bool,
    /// Name of the server-managed vacation Sieve script.
    pub sieve_vacation_script_name: String,
    /// Answer `SieveScript/validate` with a long canned refusal for a script
    /// that contains the trigger text, instead of really validating it. Lets
    /// a GUI scenario reproduce a very long server refusal.
    pub sieve_validate_long_error: bool,
    /// Enable `TaskList/*` and `Task/*` methods and session capability output.
    pub tasks_enabled: bool,
    /// Refuse `Principal/query` with forbidden, modeling Stalwart directory policy.
    pub disable_principal_query: bool,
    /// Answer every `Email/set` update with `notFound`, without removing the
    /// email from the account.
    pub email_update_always_not_found: bool,
    /// Answer every `Email/set` destroy with a `SetError` of this type,
    /// without removing the email from the account.
    pub email_destroy_rejects: Option<String>,
    /// Reject a `Calendar/set` destroy that names the standard
    /// `onDestroyRemoveContents` argument with `invalidArguments`, modeling
    /// Cyrus's pre-standardization `Calendar/set` parser (CYRUS-RFC-FINDINGS.md
    /// Finding 21), which instead expects `onDestroyRemoveEvents`.
    pub calendar_destroy_rejects_remove_contents: bool,
    /// Answer `Mailbox/changes` for this account with a method-level error
    /// of this type, for any `sinceState`.
    pub refuse_mailbox_changes_for: Option<(Id, String)>,
    /// Refuse `Blob/copy` with a method-level error of this type.
    pub refuse_blob_copy: Option<String>,
    /// Answer every `Blob/copy` id in `notCopied` with a `SetError` of this type.
    pub blob_copy_not_copied: Option<String>,
    /// Reject every `Email/import` item in `notCreated` with a `SetError` of this type.
    pub reject_email_import: Option<String>,
    /// Refuse `Email/copy` with a method-level error of this type.
    pub refuse_email_copy: Option<String>,
    /// Answer every `Email/copy` item with `alreadyExists` and this `existingId`.
    pub email_copy_already_exists: Option<Id>,
    /// One-shot failure of the `onSuccessUpdateEmail` of an accepted `EmailSubmission/set`.
    pub fail_next_submission_update: Option<SubmissionUpdateFault>,
    /// Recipients that every `EmailSubmission/set` refuses, with the SMTP reply for each.
    ///
    /// The submission is still `created`; only its `deliveryStatus` says `no`, as on Stalwart.
    pub refused_recipients: BTreeMap<String, String>,
    /// The implicit `Email/set` answer of the current `EmailSubmission/set` (RFC 8621 §7.5).
    pub(crate) implicit_email_set: Option<Result<serde_json::Value, MethodError>>,
    /// One-shot HTTP status failures armed by method name.
    pub fail_next_method_with_status: VecDeque<(String, u16)>,
    /// One-shot `SetError` failures for `Email/set` `update` calls targeting a named id.
    pub fail_next_email_set_update: VecDeque<(Id, String)>,
    /// One-shot `SetError` failures for `Email/set` `destroy` calls targeting a named id.
    pub fail_next_email_set_destroy: VecDeque<(Id, String)>,
    /// Failing advertised capability name when simulated.
    pub failing_capability: Option<String>,
    /// Active hostile scenarios for simulating adversarial server conditions.
    pub hostile_scenarios: BTreeSet<crate::hostile::HostileScenario>,
    /// Cached response for `HostileScenario::ReplayedResponse`.
    pub cached_replayed_response: Option<(u16, serde_json::Value)>,
    /// Number of state evaluations under `HostileScenario::StateBackwards`.
    pub hostile_state_calls: usize,
    /// Connected `/eventsource` subscribers for state-change delivery.
    pub event_source: EventSourceHub,
    /// Name `/eventsource` as `eventSourceUrl` in the session when true.
    pub event_source_advertised: bool,
    /// Advertise and serve `/jmap/ws` (RFC 8887) when true.
    pub websocket_enabled: bool,
    /// Value of `supportsPush` in the advertised `urn:ietf:params:jmap:websocket` capability.
    pub websocket_supports_push: bool,
    /// Reject `/jmap/ws` upgrades with HTTP 503 when true.
    pub refuse_websocket_upgrade: bool,
    /// Optional upgrade fault injected on `/jmap/ws` handshakes.
    pub websocket_upgrade_fault: Option<crate::websocket::WebSocketUpgradeFault>,
    /// One-shot fault: drop the active WebSocket connection immediately after
    /// dispatching the next `Request` frame without sending its response.
    pub websocket_drop_after_dispatch: bool,
    /// Optional artificial per-request delay on `/jmap/ws` to exercise concurrency.
    pub websocket_request_delay: std::time::Duration,
    /// Close a `/jmap/ws` connection that sends no frame for this time, as a server idle limit does.
    pub websocket_idle_limit: Option<std::time::Duration>,
    /// Active `/jmap/ws` connections and push replay history.
    pub websocket: crate::websocket::WebSocketHub,
    /// vCard, iCalendar and iTIP converters from the builder.
    pub(crate) mappers: crate::mappers::Mappers,
}

impl ServerState {
    /// The paging settings of `ContactCard/query` and `CalendarEvent/query`.
    pub(crate) fn query_paging(&self) -> QueryPaging {
        QueryPaging {
            page_size: self.query_page_size,
            hides_limit: self.query_hides_limit,
        }
    }

    /// Creates a state with no accounts.
    pub fn new() -> Self {
        Self {
            session_state: 1,
            accounts: BTreeMap::new(),
            method_calls: Vec::new(),
            api_requests: 0,
            websocket_requests: 0,
            request_bytes_received: 0,
            unauthorized_responses: 0,
            omitted_capabilities: BTreeSet::new(),
            omit_primary_accounts: false,
            calls_in_request: Some(crate::DEFAULT_CALLS_IN_REQUEST),
            changes_page_size: None,
            changes_never_terminates: false,
            stalwart_shaped_unrecognized_changes_state: false,
            objects_in_get: None,
            email_get_includes_unrequested: false,
            mailbox_get_omits_unnamed_share_with: false,
            mailbox_get_refuses_all_over_limit: false,
            contact_photo_uses_file_uri: false,
            contact_photo_data_uri_as_blob_id: false,
            contact_create_omits_uid: false,
            contact_members_any_uid: false,
            calendar_event_link_uses_file_uri: false,
            alert_ical_only_when_named: false,
            event_ical_only_when_named: false,
            event_get_omits_foreign_ids: false,
            event_get_finds_uids: false,
            query_page_size: None,
            query_never_terminates: false,
            query_hides_limit: false,
            size_request: Some(crate::DEFAULT_SIZE_REQUEST),
            size_upload: Some(crate::DEFAULT_SIZE_UPLOAD),
            proxy_size_upload: None,
            max_concurrent_requests: Some(4),
            max_concurrent_upload: Some(4),
            session_via_redirect: false,
            well_known_redirect_to: None,
            advertise_origin: None,
            shared_account_name_copies_user: false,
            download_via_redirect_to: None,
            reject_download_accept_json: false,
            terse_submission_create: false,
            submission_checks_mail_from: false,
            reject_mail_from: None,
            terse_contact_create: false,
            max_contact_size: None,
            new_collections_default_unsubscribed: false,
            new_mailboxes_default_unsubscribed: false,
            terse_calendar_event_create: false,
            without_scheduling: false,
            calendar_event_patch_needs_parents: false,
            drops_per_user_overrides: false,
            calendar_max_participants_per_event: None,
            terse_collection_create: false,
            id_omitting_collection_create: false,
            reject_collection_create: false,
            created_collections_not_shareable: false,
            max_delayed_send: None,
            snooze_extension: false,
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
            sieve_vacation_script_name: "vacation".to_owned(),
            sieve_validate_long_error: false,
            tasks_enabled: false,
            disable_principal_query: false,
            email_update_always_not_found: false,
            email_destroy_rejects: None,
            calendar_destroy_rejects_remove_contents: false,
            refuse_mailbox_changes_for: None,
            refuse_blob_copy: None,
            blob_copy_not_copied: None,
            reject_email_import: None,
            refuse_email_copy: None,
            email_copy_already_exists: None,
            fail_next_submission_update: None,
            refused_recipients: BTreeMap::new(),
            implicit_email_set: None,
            fail_next_method_with_status: VecDeque::new(),
            fail_next_email_set_update: VecDeque::new(),
            fail_next_email_set_destroy: VecDeque::new(),
            failing_capability: None,
            hostile_scenarios: BTreeSet::new(),
            cached_replayed_response: None,
            hostile_state_calls: 0,
            event_source: EventSourceHub::new(),
            event_source_advertised: true,
            websocket_enabled: false,
            websocket_supports_push: true,
            refuse_websocket_upgrade: false,
            websocket_upgrade_fault: None,
            websocket_drop_after_dispatch: false,
            websocket_request_delay: std::time::Duration::ZERO,
            websocket_idle_limit: None,
            websocket: crate::websocket::WebSocketHub::default(),
            mappers: crate::mappers::Mappers::default(),
        }
    }

    /// Broadcast `change` to both `/eventsource` and push-enabled `/jmap/ws`
    /// connections.
    pub fn broadcast_state_change(&mut self, change: &StateChange) {
        self.event_source.broadcast(change);
        self.websocket.broadcast(change);
    }

    /// Whether a specific hostile scenario is enabled.
    pub fn has_hostile(&self, scenario: crate::hostile::HostileScenario) -> bool {
        self.hostile_scenarios.contains(&scenario)
    }

    /// Adds an empty account, or replaces the account with this id, and returns it.
    pub fn add_account(&mut self, id: impl Into<Id>, name: impl Into<String>) -> &mut AccountState {
        let id = id.into();
        self.accounts.insert(id.clone(), AccountState::new(name));
        self.accounts.get_mut(&id).expect("just inserted")
    }

    /// Returns the account with this id.
    pub fn account(&self, id: &Id) -> Option<&AccountState> {
        self.accounts.get(id)
    }

    /// Returns the account with this id for changes.
    pub fn account_mut(&mut self, id: &Id) -> Option<&mut AccountState> {
        self.accounts.get_mut(id)
    }

    /// Returns the session state as a JMAP `State`.
    pub fn session_state(&self) -> State {
        State::new(self.session_state.to_string())
    }

    /// Per-account state counters for pushed types and `/changes`.
    pub fn type_state_snapshot(&self) -> TypeStateSnapshot {
        self.accounts
            .iter()
            .map(|(id, account)| {
                let types = BTreeMap::from([
                    ("Mailbox", account.mailboxes.state_counter()),
                    ("Email", account.emails.state_counter()),
                    ("Thread", account.threads.state_counter()),
                    ("ContactCard", account.contact_cards.state_counter()),
                    ("AddressBook", account.address_books.state_counter()),
                    ("Calendar", account.calendars.state_counter()),
                    ("CalendarEvent", account.calendar_events.state_counter()),
                    ("TaskList", account.task_lists.state_counter()),
                    ("Task", account.tasks.state_counter()),
                    (
                        "ShareNotification",
                        account.share_notifications.state_counter(),
                    ),
                    (
                        "CalendarEventNotification",
                        account.calendar_event_notifications.state_counter(),
                    ),
                    (
                        "VacationResponse",
                        account.vacation_response.state_counter(),
                    ),
                ]);
                (id.clone(), types)
            })
            .collect()
    }

    /// Effective `maxObjectsInGet` for session output and request checks.
    pub fn objects_in_get(&self) -> u64 {
        self.objects_in_get.unwrap_or(crate::DEFAULT_OBJECTS_IN_GET)
    }
}

impl Default for ServerState {
    fn default() -> Self {
        Self::new()
    }
}

/// One `/eventsource` subscriber with an optional `types` filter.
struct Subscriber {
    sender: Sender<Vec<u8>>,
    types: Option<BTreeSet<String>>,
}

/// Active `/eventsource` subscribers (RFC 8620 §7.3).
#[derive(Default)]
pub struct EventSourceHub {
    subscribers: Vec<Subscriber>,
    /// Holds the response head of a new subscriber while set.
    pub(crate) hold: Option<std::sync::Arc<crate::hold::HoldGate>>,
}

impl EventSourceHub {
    /// Creates a hub with no subscribers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register one subscriber and return the SSE byte receiver.
    /// `None` means the subscriber listens to all types.
    pub fn subscribe(
        &mut self,
        types: Option<BTreeSet<String>>,
    ) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.subscribers.push(Subscriber { sender, types });
        receiver
    }

    /// Send `change` after optional type filtering.
    /// Drop disconnected subscribers and keep connected non-matches.
    pub fn broadcast(&mut self, change: &StateChange) {
        self.subscribers.retain(
            |subscriber| match filter_for(change, subscriber.types.as_ref()) {
                Some(filtered) => subscriber
                    .sender
                    .send(crate::eventsource::format_state_event(&filtered))
                    .is_ok(),
                None => true,
            },
        );
    }

    /// Return the number of connected `/eventsource` clients.
    /// [`crate::MockServer::wait_for_event_source_subscriber`] reads this value.
    pub fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }
}

/// How a contact or event query cuts its matches into one page.
#[derive(Clone, Copy)]
pub(crate) struct QueryPaging {
    page_size: Option<u64>,
    hides_limit: bool,
}

impl QueryPaging {
    /// The page of `matches` at `position`, and the `limit` that the response reports.
    pub(crate) fn page(
        self,
        matches: impl Iterator<Item = Id>,
        position: i64,
        asked: Option<u64>,
    ) -> (Vec<Id>, Option<u64>) {
        let asked = asked.unwrap_or(u64::MAX);
        let ids = matches
            .skip(position.max(0) as usize)
            .take(asked.min(self.page_size.unwrap_or(u64::MAX)) as usize)
            .collect();
        let limit = self.page_size.filter(|&page_size| page_size < asked);
        (ids, limit.filter(|_| !self.hides_limit))
    }
}

/// Return `change` narrowed to `types`. `None` keeps all types.
/// Return `None` when no account has a matching type.
fn filter_for(change: &StateChange, types: Option<&BTreeSet<String>>) -> Option<StateChange> {
    let Some(types) = types else {
        return Some(change.clone());
    };
    let changed: BTreeMap<Id, BTreeMap<String, State>> = change
        .changed
        .iter()
        .filter_map(|(id, type_state)| {
            let narrowed: BTreeMap<String, State> = type_state
                .iter()
                .filter(|(type_name, _)| types.contains(*type_name))
                .map(|(type_name, state)| (type_name.clone(), state.clone()))
                .collect();
            (!narrowed.is_empty()).then(|| (id.clone(), narrowed))
        })
        .collect();
    (!changed.is_empty()).then(|| StateChange::new(changed))
}

/// Data for one account.
#[non_exhaustive]
pub struct AccountState {
    /// Account name in the session.
    pub name: String,
    /// `Mailbox` objects.
    pub mailboxes: Store<jmap_proto::mail::Mailbox>,
    /// `Email` objects.
    pub emails: Store<jmap_proto::mail::Email>,
    /// `Thread` objects (RFC 8621 §3), updated with `emails`.
    pub threads: Store<jmap_proto::mail::Thread>,
    /// `Identity` objects.
    pub identities: Store<jmap_proto::mail::Identity>,
    /// `EmailSubmission` objects.
    pub submissions: Store<jmap_proto::mail::EmailSubmission>,
    /// `VacationResponse` singleton (RFC 8621 §8.1), seeded as `"singleton"`.
    pub vacation_response: Store<jmap_proto::mail::VacationResponse>,
    /// `Quota` objects (RFC 9425 §2), seeded once and read only for clients.
    pub quotas: Store<jmap_proto::quota::Quota>,
    /// `SieveScript` objects (RFC 9661 §2.1), seeded empty.
    pub sieve_scripts: Store<jmap_proto::sieve::SieveScript>,
    /// Accepted `EmailSubmission` records for test assertions.
    pub outbox: Vec<RecordedSubmission>,
    /// iTIP scheduling messages from `CalendarEvent/set`, stored for assertions.
    pub scheduling_outbox: Vec<RecordedSchedulingMessage>,
    /// `ParticipantIdentity` objects (draft-ietf-jmap-calendars-28 §3), seeded in tests.
    pub participant_identities: Store<jmap_proto::calendars::ParticipantIdentity>,
    /// `AddressBook` objects.
    pub address_books: Store<jmap_proto::contacts::AddressBook>,
    /// `ContactCard` objects.
    pub contact_cards: Store<jmap_proto::contacts::ContactCard>,
    /// `Calendar` objects.
    pub calendars: Store<jmap_proto::calendars::Calendar>,
    /// `CalendarEvent` objects.
    pub calendar_events: Store<jmap_proto::calendars::CalendarEvent>,
    /// `TaskList` objects.
    pub task_lists: Store<jmap_proto::tasks::TaskList>,
    /// `Task` objects.
    pub tasks: Store<jmap_proto::tasks::Task>,
    /// `Principal` objects.
    pub principals: Store<jmap_proto::principals::Principal>,
    /// `ShareNotification` records (RFC 9670 §4), keyed by recipient id.
    /// Keep this per account because this mock maps one bearer token to one account.
    pub share_notifications: Store<(Id, jmap_proto::principals::ShareNotification)>,
    /// `CalendarEventNotification` records keyed by recipient id.
    /// This store uses the same one-account mapping model.
    pub calendar_event_notifications: Store<(Id, jmap_proto::calendars::CalendarEventNotification)>,
    /// Principal id reported as `currentUserPrincipalId` (RFC 9670 §2.5).
    /// `None` omits it.
    pub current_user_principal_id: Option<Id>,
    /// Session `isPersonal` value for this account (RFC 8620 §1.6.2).
    /// `false` marks an account shared with the login (RFC 9670).
    pub is_personal: bool,
    /// Whether the session lists this account only while one of its address
    /// books or calendars shares something. A change of `shareWith` then
    /// changes the session state, as on Stalwart.
    pub listed_only_when_shared: bool,
    /// Uploaded and seeded blobs by blob id.
    pub blobs: BTreeMap<Id, Blob>,
    next_blob_id: u64,
}

impl AccountState {
    /// Whether an address book or a calendar of this account shares something.
    pub fn shares_a_collection(&self) -> bool {
        let shares = |share_with: Option<usize>| share_with.is_some_and(|count| count > 0);
        self.address_books
            .iter()
            .any(|(_, book)| shares(book.share_with.as_ref().map(BTreeMap::len)))
            || self
                .calendars
                .iter()
                .any(|(_, calendar)| shares(calendar.share_with.as_ref().map(BTreeMap::len)))
    }

    /// Creates an account with this name. It has a `VacationResponse` and a
    /// `Quota`, and no other objects.
    pub fn new(name: impl Into<String>) -> Self {
        let mut vacation_response = Store::new("VR");
        vacation_response.seed_with_id(
            Id::from("singleton"),
            jmap_proto::mail::VacationResponse::new(false).with_id("singleton"),
        );
        let mut quotas = Store::new("Q");
        quotas.seed_with_id(
            Id::from("Q1"),
            jmap_proto::quota::Quota::new(
                "Q1",
                "Mail",
                jmap_proto::quota::quota_resource_type::OCTETS,
                0,
                1_073_741_824,
                jmap_proto::quota::quota_scope::ACCOUNT,
                [jmap_proto::quota::quota_data_type::MAIL],
            ),
        );
        Self {
            name: name.into(),
            mailboxes: Store::new("M"),
            emails: Store::new("E"),
            threads: Store::new("T"),
            identities: Store::new("I"),
            submissions: Store::new("S"),
            vacation_response,
            quotas,
            sieve_scripts: Store::new("SV"),
            outbox: Vec::new(),
            scheduling_outbox: Vec::new(),
            participant_identities: Store::new("PI"),
            address_books: Store::new("AB"),
            contact_cards: Store::new("C"),
            calendars: Store::new("CAL"),
            calendar_events: Store::new("CE"),
            task_lists: Store::new("TL"),
            tasks: Store::new("TK"),
            principals: Store::new("P"),
            share_notifications: Store::new("SN"),
            calendar_event_notifications: Store::new("CEN"),
            current_user_principal_id: None,
            is_personal: true,
            listed_only_when_shared: false,
            blobs: BTreeMap::new(),
            next_blob_id: 1,
        }
    }

    /// Returns a new blob id.
    pub fn alloc_blob_id(&mut self) -> Id {
        let id = Id::new(format!("B{}", self.next_blob_id));
        self.next_blob_id += 1;
        id
    }

    /// Stores a blob and returns its new id.
    pub fn add_blob(&mut self, content_type: impl Into<String>, data: Vec<u8>) -> Id {
        let id = self.alloc_blob_id();
        self.blobs.insert(
            id.clone(),
            Blob {
                content_type: content_type.into(),
                data,
            },
        );
        id
    }

    /// Seed the account with scale test data.
    pub fn seed_scale(&mut self, options: &crate::scale::ScaleSeedOptions) {
        crate::scale::seed_scale_account(self, options);
    }
}

/// An uploaded or seeded binary blob.
pub struct Blob {
    /// Media type of the blob.
    pub content_type: String,
    /// Content of the blob.
    pub data: Vec<u8>,
}

/// A submission the mock accepted for delivery.
#[non_exhaustive]
pub struct RecordedSubmission {
    /// Id of the `EmailSubmission`.
    pub id: Id,
    /// Id of the email to send.
    pub email_id: Id,
    /// Id of the identity that sends it.
    pub identity_id: Id,
    /// SMTP envelope of the submission.
    pub envelope: jmap_proto::mail::Envelope,
}

/// Scheduling message queued in [`AccountState::scheduling_outbox`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecordedSchedulingMessage {
    /// iTIP method from `jmap_proto::calendars::scheduling_method`.
    pub method: String,
    /// Id of the `CalendarEvent`.
    pub event_id: Id,
    /// `uid` of the event, if it has one.
    pub uid: Option<String>,
    /// Sender `calendarAddress`.
    pub sender: Option<String>,
    /// Recipient `calendarAddress`.
    pub recipient: String,
    /// Instance identifier when this concerns one recurrence only.
    pub recurrence_id: Option<String>,
    /// `VCALENDAR` body with `METHOD`, built by `scheduling::build_ical`.
    pub ical: String,
}

/// One object change kind for the changes log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChangeKind {
    /// The object was created.
    Created,
    /// The object was updated.
    Updated,
    /// The object was destroyed.
    Destroyed,
}

/// One change-log entry: object `id` changed at state `state`.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Change {
    /// Store state after the change.
    pub state: u64,
    /// What happened to the object.
    pub kind: ChangeKind,
    /// Id of the object.
    pub id: Id,
}

/// Typed object store with monotonic state and prefixed ids.
pub struct Store<T> {
    prefix: &'static str,
    next_id: u64,
    state: u64,
    objects: BTreeMap<Id, T>,
    changes: Vec<Change>,
}

impl<T> Store<T> {
    /// Creates an empty store. Each new id is `prefix` followed by a number.
    pub fn new(prefix: &'static str) -> Self {
        Self {
            prefix,
            next_id: 1,
            state: 1,
            objects: BTreeMap::new(),
            changes: Vec::new(),
        }
    }

    /// Sets the text in front of the number of each new id.
    pub fn set_prefix(&mut self, prefix: &'static str) {
        self.prefix = prefix;
    }

    /// Returns a new id.
    pub fn alloc_id(&mut self) -> Id {
        let id = Id::new(format!("{}{}", self.prefix, self.next_id));
        self.next_id += 1;
        id
    }

    /// Returns the store state as a JMAP `State`.
    pub fn state(&self) -> State {
        State::new(self.state.to_string())
    }

    /// Returns the store state as a number.
    pub fn state_counter(&self) -> u64 {
        self.state
    }

    /// Returns the object with this id.
    pub fn get(&self, id: &Id) -> Option<&T> {
        self.objects.get(id)
    }

    /// Returns the object with this id for changes. A change through it does not
    /// change the state and is not in the change log.
    pub fn get_mut(&mut self, id: &Id) -> Option<&mut T> {
        self.objects.get_mut(id)
    }

    /// Whether the store has an object with this id.
    pub fn contains(&self, id: &Id) -> bool {
        self.objects.contains_key(id)
    }

    /// Iterates over the objects in id order.
    pub fn iter(&self) -> impl Iterator<Item = (&Id, &T)> {
        self.objects.iter()
    }

    /// Number of objects.
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// Whether the store has no objects.
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Insert without a state bump, for fixture seeding.
    pub fn seed(&mut self, value: T) -> Id {
        let id = self.alloc_id();
        self.objects.insert(id.clone(), value);
        id
    }

    /// Insert under a caller-chosen id without a state bump.
    pub fn seed_with_id(&mut self, id: Id, value: T) {
        self.objects.insert(id, value);
    }

    /// Apply staged mutations as one state transition.
    /// Record one state bump in the change log.
    pub fn transaction<R>(&mut self, f: impl FnOnce(&mut Transaction<'_, T>) -> R) -> R {
        let mut transaction = Transaction {
            store: self,
            staged: Vec::new(),
        };
        let result = f(&mut transaction);
        let staged = std::mem::take(&mut transaction.staged);
        if !staged.is_empty() {
            self.state += 1;
            let state = self.state;
            self.changes.extend(
                staged
                    .into_iter()
                    .map(|(kind, id)| Change { state, kind, id }),
            );
        }
        result
    }

    /// All changes after the given state counter value.
    pub fn changes_since(&self, since: u64) -> impl Iterator<Item = &Change> {
        self.changes
            .iter()
            .filter(move |change| change.state > since)
    }
}

/// Mutation staging handle used inside [`Store::transaction`].
pub struct Transaction<'a, T> {
    store: &'a mut Store<T>,
    staged: Vec<(ChangeKind, Id)>,
}

impl<T> Transaction<'_, T> {
    pub fn alloc_id(&mut self) -> Id {
        self.store.alloc_id()
    }

    pub fn get(&self, id: &Id) -> Option<&T> {
        self.store.objects.get(id)
    }

    pub fn contains(&self, id: &Id) -> bool {
        self.store.objects.contains_key(id)
    }

    pub fn create(&mut self, id: Id, value: T) {
        self.store.objects.insert(id.clone(), value);
        self.staged.push((ChangeKind::Created, id));
    }

    pub fn update(&mut self, id: &Id, value: T) -> bool {
        if !self.store.objects.contains_key(id) {
            return false;
        }
        self.store.objects.insert(id.clone(), value);
        self.staged.push((ChangeKind::Updated, id.clone()));
        true
    }

    pub fn destroy(&mut self, id: &Id) -> bool {
        if self.store.objects.remove(id).is_none() {
            return false;
        }
        self.staged.push((ChangeKind::Destroyed, id.clone()));
        true
    }
}
