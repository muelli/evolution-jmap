<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Changelog

All notable changes to the `jmap-blocking` crate are documented in this file.
Up to 0.8.2-rc.3, the crate had the name `evolution-jmap-client`.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed
- `CalendarEvent/set` sends `isOwner` and `role` next to the `roles` of a participant.
  Stalwart 1.4 uses only these, so an optional guest became a required one. If a
  server refuses them, the call goes out again without them.

## [0.9.1] - 2026-12-29

### Added
- `Client::principal_query_page` takes a `QueryRequest` and gives the whole
  `QueryResponse`, so a caller can see that the server has more matches.
- `cyrus_push_is_safe` tells if a Cyrus server is new enough for push.
- `RootCertificates` and `ClientBuilder::root_certificates` set the certificate
  authorities that a client trusts, for HTTP, EventSource and WebSocket. The
  default is still the built-in list of Mozilla.
  `UreqTransport::with_timeouts_and_roots` and
  `EventSourceSubscription::start_with_roots` do the same without a client.
- `Client::query_every_id_after` is a `query_every_id` for a caller that has
  the answer for the first page.
- `Client::get_chunked_each` is a `get_chunked` that parses each object on its own.
- `Client::contact_set_and_get` and `Client::event_set_and_get` create or update one
  object and read it back in the same request.
- `Client::contact_list` and `Client::event_list` give a `Listing`: the state, all ids
  and all objects that match a filter. A short list needs one request.
- `UnifiedPushSubscription::canceller` gives a closure that cancels the
  subscription and wakes its receiver, which gets `UnifiedPushItem::Cancelled`.
- `EventSourceSubscription::canceller`, `EventSourceSubscription::cancel_flag`,
  and `WebSocketPushSubscription::canceller` give a closure that cancels the
  subscription, closes any active socket, and wakes its receiver with
  `EventSourceItem::Cancelled` or `WebSocketPushItem::Cancelled`.
- `EventSourceItem::Unauthorized` and `UnifiedPushItem::Unauthorized` report that
  the server refused the credentials of a push connection. Before, push tried the
  same credentials again and again, and the caller did not know it.
- `Client::submit_email_and_update` gives a `SubmittedEmail`: the submission, and
  the reason when the server did not apply the update to the sent email.

### Changed
- The crate needs `jmap-proto` 0.9.1.
- The metadata of an OAuth server with TLS must name endpoints that use TLS or a
  loopback host. Before, the client sent a refresh token or a code verifier also
  to a plain `http` endpoint.
- The EventSource and the WebSocket get the credentials only on the origin of the
  session, as the API calls do. Before, each `https` endpoint in the session
  document got them. A loopback session can still use another loopback port.
- `Client::sieve_script_get` returns an error if the answer is not about the script.
- An idle WebSocket connection and its push subscription sleep until something
  happens. Before, their threads woke 67 times each second.
- The EventSource fallback supervisor and push reconnect backoffs sleep until
  data arrives, the retry timer expires, or the subscription stops. Before,
  each woke 20 times each second.
- `UnifiedPushItem::ModeChanged` also reports a new WebSocket that replaces an
  open one, for example after a new token.
- `Client::contact_get` and `Client::event_get` put an object that does not
  parse or has no `id` in `GetResponse::invalid`. Before, one such object made
  the call fail or was in `list`. `event_get` also puts an event there if the
  server gives no usable answer about the texts of its reminders.
- `Client::event_icalendar_member` returns an error if the answer is not about
  the event. Before, it returned `None`, the same as for an event without the member.
- `Client::unified_push` uses the WebSocket of a Cyrus server from version 3.14
  on. Before, push was off for each Cyrus server. An older Cyrus holds the lock
  of the user while a push connection is open. The client never uses
  EventSource push on Cyrus.

### Fixed
- An EventSource event with more than one `data` line is no longer lost.
- `Client::sieve_script_get` and `Client::current_user_principal` no longer take an
  object with a different id from the answer.
- If the first address of a host never answers, the WebSocket and the event source
  now leave time for its other addresses.
- A WebSocket that the server closes at once now waits before the next connection,
  also when it closes before its first use.
- A request after a suspend of more than 30 seconds does not use the old
  WebSocket. Before, it waited for the request timeout, and a write failed.
- A request after a suspend does not use an idle HTTP connection from before it,
  if the suspend was longer than the idle limit of 15 seconds.
  Before, it waited for the timeout, and a write failed.
- An EventSource stream ends after two ping intervals with no data, if the server
  sends pings. Before, a dead stream ended after 5 minutes. The fallback of the
  WebSocket now asks for a ping each 30 seconds, not each 120 seconds.
- An EventSource stream that lived for 30 seconds resets the reconnect backoff,
  also when it ends with an error. Before, each dead stream made the next wait
  longer, up to 30 seconds.
- The WebSocket keepalive counts each part of an answer. Before, it closed a
  connection on which one large answer took longer than the ping timeout.
- A request that the server refuses because of `maxConcurrentRequests` or
  `maxConcurrentUpload` goes out again after a short random time, for up to 5 s.
  The limit counts the requests of all clients of the user, so one client can get
  this refusal although it keeps the limit itself. Before, the call failed at
  once. When the server stays busy for the 5 s, a new request that it refuses in
  the next 10 s fails at once, until the server answers a request
  (for `maxConcurrentUpload`, an upload).
  `ClientBuilder::max_rate_limit_retries(1)` turns all of this off too.
- The state of a `/get` that needs more than one request (`Client::get_chunked`,
  `Client::contact_get` and others) is that of the first request. Before, it was
  that of the last one, so a change to an earlier object went unseen.
- `Client::current_user_principal` gives an error if the server did not answer.
  Before, it gave `None`, the same as for an account without a principal.
- Dropping an old `UnifiedPushSubscription` no longer stops a newer one of the
  same client.
- The session trace and the error about an endpoint without TLS no longer show
  the query of a WebSocket URL or of the endpoint.
- A submission whose `onSuccessUpdateEmail` failed with a method-level error gave
  an error, although the server sent the message. Now it gives the submission.
  A refused update is no longer silent: it is a warning in the log.
- Reconnect backoffs in `WsTransportManager`, `EventSourceSubscription`,
  `WebSocketPushSubscription`, and headerless rate-limit retries in `Client`
  now apply OS-entropy equal jitter (`[0.5, 1.0]`), avoiding lockstep
  reconnect storms and removing the `SystemTime` PRNG seed.
- `EventSourceSubscription` now shares one `connect` deadline across all
  resolved addresses instead of granting a full `connect` timeout to each one.
- `CancelFlag` now wakes waiting threads through a `Condvar` so backoff and
  rate-limit sleeps no longer wake the CPU every 20 to 50 ms.
- `Client::api_call` over WebSocket clears the thread-local HTTP `Retry-After`
  before each attempt, so a `Retry-After` from an earlier HTTP request no
  longer leaks into a WebSocket 429 or method `limit` error.
- `Client::api_call` no longer consumes one of its `max_rate_limit_retries`
  attempts when an idempotent HTTP request moves to a reconnected WebSocket.
- Managed WebSocket reconnect backoff resets to `initial_backoff` only after a
  connection served an API response or stayed open for at least `max_backoff`,
  so a server or proxy that accepts and closes the socket immediately backs off
  instead of reconnecting at `initial_backoff` without end.
- `Client::query_every_id`, and the calls for contacts, events, mailboxes and
  emails that use it, no longer miss an object when another client removes a
  different one between two pages.
- `Client::transfer_email_between_accounts` with `delete_original` and a
  `from_mailbox_id` returns an error and changes nothing if the server gives
  the source without `mailboxIds`. Before, it destroyed the source, also when
  the source was in other mailboxes.
- `Client::transfer_email_between_accounts` with `delete_original` destroys
  the source with `ifInState` of its read (RFC 8620 Section 5.3). If an email
  of the source account changes after the read, the client reads again. After
  three reads it returns the `stateMismatch` error and keeps the source.
  Before, it destroyed the source also when another client had put it into a
  second mailbox after the read.
- `Client::transfer_email_between_accounts` with `delete_original` reads the
  source again when the server refuses to take it out of `from_mailbox_id`.
  If another client took the source out of its other mailbox, the client
  destroys the source. Before, the transfer failed after the import and the
  email was in the two accounts.
- `Client::transfer_email_between_accounts` returns `Error::Transport` when the
  download of the email ends before its `size`, and stores nothing. Before, it
  stored the part that arrived, and `delete_original` then destroyed the source.

## [0.9.0] - 2026-12-22

### Changed
- First release on crates.io, with the name `jmap-blocking`, because crates.io
  already has a crate with the name `jmap-client`. Code uses
  `jmap_blocking::Client`, and log filters use the target `jmap_blocking`. From
  this release on, the crate gets its version numbers independently of the
  evolution-jmap plugin.
- The library reads no environment variables. Before, `JMAP_LIVE_SERVER_REBASE_URLS`
  turned on URL rebasing and `EVOLUTION_JMAP_WEBSOCKET` turned off the
  WebSocket. Use `ClientBuilder::rebase_urls_to_origin` and
  `ClientBuilder::use_websocket` instead. The note about URL rebasing is now a
  `tracing` event at info level. Before, the library wrote it to stderr.
- The new `rustls` feature (on by default, and turned on by `websocket`) holds
  rustls, ring, and the webpki roots. Without it, an `https` EventSource URL
  fails. The TLS setup gives the ring provider to rustls directly and no longer
  installs a default `CryptoProvider` for the whole process.
- These enums are `#[non_exhaustive]`, so a `match` on them needs a wildcard
  arm: `Error`, `TransportError`, `Credentials`, `EventSourceItem`,
  `WebSocketPushItem`, `UnifiedPushItem`, `TransportMode`,
  `CloseHandshakeOutcome`, `BlobTransferPath`, `Activation`, and
  `SieveSetErrorKind`.
- These structs that the library returns are `#[non_exhaustive]`, so other
  crates cannot build them with a struct expression: `ChangeSet`,
  `AuthorizationServer`, `ClientRegistration`, `TokenResponse`, and
  `CrossAccountTransferOutcome`. `ChangeSet::new` gives an empty change set.
- `Credentials` implements `PartialEq`, `Eq`, and `Hash`, so a caller can see
  that the login changed without a `match`.
- `Client::upload_blob` takes any `impl AsRef<[u8]>`, such as a `Vec<u8>`, an
  array, or a slice. `Client::upload_blob_slice` is removed. Use
  `Client::upload_blob`.
- The documentation no longer shows the parsers that only tests and fuzz targets
  use, such as `eventsource::parse_stream` and `websocket::parse_websocket_url`.
  They stay public.
- Every public item has documentation. The README says what the crate is for,
  and its examples compile as doctests.
- The package contains the license text.

## [0.8.2-rc.3] - 2026-12-22

## [0.8.2-rc.2] - 2026-12-16

### Changed
- The license is now AGPL-3.0-or-later. It was GPL-3.0-or-later.

## [0.8.2-rc.1] - 2026-12-13

### Added
- `Client::event_set_with_scheduling`: chunked `CalendarEvent/set` with explicit `sendSchedulingMessages` handling and `invalidArguments` fallback when false.

### Changed
- `Client::event_create`, `event_create_with_scheduling`, `event_update`, `event_update_with_scheduling`, `event_destroy`, and `event_destroy_with_scheduling` now send `"sendSchedulingMessages": false` explicitly when scheduling is false (preventing servers such as Cyrus 3.13 from scheduling on an omitted argument), falling back to omitting the argument on `invalidArguments` for servers that do not implement it.

## [0.8.1] - 2026-12-05

### Added
- `Error::Unreachable` and `TransportError::Unreachable`: the name lookup or the connect to the server failed. Before, these were `Error::Transport`, which is now only for failures after the connect and for TLS. An exhaustive `match` on `Error` needs the new arm.
- `UnifiedPushItem::FallbackConnected`: the fallback EventSource stream of a `UnifiedPushSubscription` connected, for the first time or after a drop. Before, the subscription dropped the connect and reconnect reports of that stream.
- `EventSourceItem::Connected` and `WebSocketPushItem::Connected`: the first connection attempt gave a stream. A caller refreshes on it, because a change from before the stream gets no push. A first connect after a failed attempt is still `Reconnected`. An exhaustive `match` on these enums needs the new arm.
- `Client::sieve_scripts_with_state`, which also returns the `SieveScript/get` state, for an `ifInState` guard on a later `SieveScript/set` (RFC 8620 Section 5.3).
- `Error::is_state_mismatch`, also for the failed part of an `Error::SetPartiallyApplied`.
- `Client::vacation_response_get_with_state` and `Client::vacation_response_set`, for the same `ifInState` guard on a `VacationResponse/set`.
- `Client::calendar_event_state`, alongside the existing `Client::contact_state`, so a listing sync can read the state before its query instead of after. (`8549e224`)
- Response validation against the request and prior session state: an unexpected,
  duplicate, or out-of-order method call id, a replayed response, or a `sessionState`
  that regresses are now rejected, and the `Authorization` header is withheld from a
  foreign origin or an insecure scheme. (`bf2bfaf2`)
- `eventsource::parse_response_head`, `parse_stream`, and `parse_chunked_stream`, exposed for fuzzing the `EventSource` stream parser. (`c61599d4`)

### Changed
- `Client::upload_blob`: planned breaking change to take borrowed data (`&[u8]`) instead of owned `Vec<u8>` at the next breaking release. Callers can use `Client::upload_blob_slice` in the meantime.

## [0.6.0] - 2026-10-30

### Added
- `Client::sieve_capability`, `Client::sieve_script_text`, `Client::sieve_script_put` (with `Activation`), and `jmap_client::sieve::set_error_kind` with `SieveSetErrorKind`, for a Sieve filter editor.
- `Error::needs_full_resync` to detect an RFC 8620 §5.2 answer that means incremental sync is impossible and a full resync is required.
- `Error::is_unknown_method`; `Client::participant_identities` now returns an empty list instead of an error when the server answers `unknownMethod`, matching Fastmail.
- Sorting support in `query_every_id`.
- `expect_updated` and `expect_destroyed`, alongside the existing `expect_created`, for evaluating a single-object `/set` response.
- `/set` request chunking across `maxObjectsInSet`, with creation ids resolved by the server across chunks, matching the existing `/get` chunking.
- A generic chunked `/get` implementation (`single_call` with a `maxSizeRequest` split) shared by every `/get` call site.

### Changed
- `Principal/getAvailability` now declares the `principals:availability` capability it uses, as RFC 8620 §3.3 and draft-ietf-jmap-calendars §2.2 require; a server enforcing that strictly (Stalwart 1.0) used to reject the call.
- A connection origin is now normalized: scheme and host lower-cased, default ports (80, 443) and userinfo dropped, and a trailing root dot removed, so a redirect to the same host under a different spelling keeps its credentials.
- `http`/`https` URL schemes are recognized case-insensitively in push (EventSource) and redirect handling.
- A partial `/set` failure now reports the actual `401` or `429` of its failed part instead of hiding it.
- HTTP `429` and object-limit errors are now retried with a backoff instead of failing the call, without duplicating any write.

### Fixed
- A redirect that would leave TLS, a session that sends credentials off TLS, or a session document from another origin is now refused.
- An EventSource request header or URL containing a control character, a CR/LF pair, or a confusing host is now refused.
- `SieveScript/set`'s wire shape now matches the server's actual answer shape (found testing against Cyrus).
- Credentials no longer appear in the `Debug` output of `Client`.
- A `/get` answer's objects that the request did not name are now dropped from the result, and one with no id can still be reported to the caller.

## [0.5.0] - 2026-10-10

### Added
- Comprehensive crate `README.md` with positioning against async incumbents, feature flags, MSRV, license, scope, and missing doc gap tracking.
- Minimal working example doctest on crate root and integration test suite `tests/readme.rs`.
- Package metadata: repository URL, readme reference, keywords, categories, and standalone cargo package verification.
- Added `Client::is_anonymous()` predicate to detect unauthenticated 200 OK session responses.
- Added `Client::current_user_principal()` and `Client::current_user_principal_id()` with fallback resolution past server account ID mismatches.
- Added tolerant handling for server-omitted properties on `Mailbox/set` create, `CalendarEventNotification/set` destroy, and `ParticipantIdentity/get`.
- Added request batch chunking and enforcement across `maxObjectsInGet` and `maxCallsInRequest`.

### Changed
- Normalized array-wrapped parsed contact cards in `Client::contact_card_parse`.
- Cleaned private intra-doc links in `oauth` module documentation.

## [0.4.0] - 2026-09-11

### Added
- Free/busy and availability queries via `Principal/getAvailability`.
- Live-server test coverage for ACL sharing and ShareNotification delivery across Mailbox, Calendar, and AddressBook.
- Push notification streaming over EventSource (`EventSourceSubscription`).
- RFC 9404 Blob management (`Blob/copy`, `Blob/get`, `Blob/upload`).
- RFC 9425 Quota querying and verification.
- Property-based testing of the untrusted-server boundary via proptest.

## [0.3.0] - 2026-08-19

### Added
- RFC 8414 OAuth 2.0 authorization server metadata discovery.
- RFC 7591 dynamic client registration.
- RFC 7636 PKCE authorization code exchange and token refresh.
- RFC 8620 §2.2 DNS SRV autodiscovery seam (`Resolver`).
- Opt-in transparent URL rebasing (`rebase_urls_to_origin`) for reverse proxy and NAT traversal.
- First-class cancellation via `CancelFlag`.

## [0.2.0] - 2026-07-24

### Added
- Full mail operations: `Mailbox/set` create, update, and destroy, `Email/import`, `EmailSubmission/set`.
- RFC 9610 contacts CRUD: `AddressBook` and `ContactCard`.
- Calendars draft CRUD: `Calendar` and `CalendarEvent`.
- Incremental synchronization via `/changes` with multi-page resumption and aggregation (`Client::all_changes`).

## [0.1.0] - 2026-06-15

### Added
- Initial release of blocking JMAP client: session discovery (`/.well-known/jmap`), Basic and Bearer authentication, method batching against API endpoints, and pluggable `Transport` trait.
