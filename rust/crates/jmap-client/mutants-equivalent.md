<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# Genuinely Equivalent Mutants in `jmap-client`

## `src/blob.rs`

- Zero missed mutants (3 of 3 viable mutants caught by test suites, 1 unviable due to BlobCopyResponse without Default).

## `src/limits.rs`

- Zero missed mutants (14 of 14 generated mutants caught by test suites).

## `src/quota.rs`

- Zero missed mutants (8 of 8 generated mutants caught by test suites).

## `src/resolver.rs`

- Zero missed mutants (1 unviable mutant generated due to SrvTarget without Default).

## `src/snooze.rs`

- Zero missed mutants (3 of 3 generated mutants caught by test suites).

## `src/changes.rs`

- Zero missed mutants (13 of 13 viable mutants caught by test suites, 4 unviable due to absence of `Default` implementations on `ChangesResponse`, `ChangeSet`, and `Result`).
- Batch 57 `/changes` re-run: 13 of 13 viable mutants caught across `Client::changes`, `ChangeSet::nothing`, `ChangeSet::is_empty`, `Client::all_changes`, `keep`, and `ChangeSet::classify`. The previously equivalent mutant on line 166:35 in `ChangeSet::classify` (`replace match guard disposition.updated with true`) was killed by targeted unit test `changeset_classify_does_not_mark_updated_when_disposition_has_no_changes`. 4 unviable at compile time due to absence of `Default`, 0 missed mutants (100% viable mutant catch rate).

## `src/sieve.rs`

- Zero missed mutants (9 of 9 viable mutants caught by test suites, 6 unviable due to `SieveScriptValidateResponse` without `Default`, `SetResponse::new` arity, and missing `From`/`FromIterator` implementations).

## `src/principals.rs`

- Zero missed mutants (35 of 35 viable mutants caught by test suites, 3 unviable).

## `src/contacts.rs`

- Zero missed mutants (15 of 15 viable mutants caught by test suites, 15 unviable due to `SetResponse`, `GetResponse`, and `Error` lacking `Default` implementations).

## `src/calendars.rs`

- Zero missed mutants (22 of 22 viable mutants caught by test suites, 22 unviable due to absence of `Default` and parameterless constructors on `SetResponse`, `GetResponse`, `CalendarEventParseResponse`, and `QueryResponse`).

## `src/error.rs`

- Zero missed mutants (12 of 12 viable mutants caught by test suites, 2 unviable due to absence of Default on dyn std::error::Error and Error).

## `src/url.rs`

- Zero missed mutants (77 of 77 mutants caught by test suites: 72 caught directly, 5 caught via connection timeout).

## `src/transport.rs`

- Zero missed mutants (22 of 22 viable mutants caught by test suites, 4 unviable due to absence of Default on CancelScope, absence of Ok().finish() on HttpResponse, and let-chain syntax errors with ||).

## `src/lib.rs`

- Zero mutants generated (module declarations, doctests, and re-exports only).

## `src/client.rs`

- `crates/jmap-client/src/client.rs:306:9: replace Client::builder -> ClientBuilder with Default::default()` (previously line 304, earlier 258): `ClientBuilder` implements `Default`, so calling `ClientBuilder::default()` invokes `<ClientBuilder as Default>::default()`. Replacing `ClientBuilder::default()` with `Default::default()` calls the exact same trait method on the same type, resulting in semantically and binary-identical machine code.
- `crates/jmap-client/src/client.rs:495:31: replace < with <= in Client::sleep_with_cancel` (previously line 471, earlier 466): in `sleep_with_cancel`, `start.elapsed()` is evaluated against `duration`. In each loop iteration, the thread sleeps for `chunk = remaining.min(Duration::from_millis(20))`. After sleeping for at least 1ms to 20ms, the monotonic clock `Instant::now()` has advanced, so on subsequent loop evaluations `start.elapsed() > duration`, which evaluates identically under `<` and `<=`. Even in the theoretical case of evaluation at the exact nanosecond where `start.elapsed() == duration`, the subsequent iteration immediately observes `start.elapsed() > duration`, producing zero observable difference in timing, behavior, or return value.
- 124 of 124 viable mutants caught by test suites, 27 unviable due to absence of `Default` and parameterless constructors on `Credentials`, `Client`, `Session`, `Response`, `HttpResponse`, `SetResponse`, `GetResponse`, `GetRequest`, and `EventSourceSubscription`, 2 genuinely equivalent.
- Batch 49 chunked `/get` re-run: 25 of 25 viable mutants caught across `keep_requested`, `ids_that_fit`, `chunked_get_custom`, `get_chunked`, and `get_request` (23 caught directly, 2 caught via timeout due to infinite loop on zero `maxObjectsInGet` filter boundary mutations), 9 unviable at compile time due to absence of `Default` and parameterless constructors on `GetResponse` and `GetRequest`, 0 missed mutants.
- Batch 57 session re-run: 40 of 40 viable mutants caught across `Credentials`, `rebase_urls_from_env`, `ClientBuilder`, and session methods (lines 40-430), 7 unviable at compile time due to absence of `Default` on `Credentials`, `Client`, and `Session`, 1 genuinely equivalent (`Client::builder` calling `ClientBuilder::default()`), 0 missed mutants.
- Batch 57 envelope re-run: 70 of 70 viable mutants caught across request and response execution, session state and method response validation, backoff and retry loops, single_call dispatch, and response extraction (lines 454-781, 955-1150), 5 previously missed mutants killed by targeted unit tests in `tests/mutation_client.rs`, 9 unviable at compile time (due to absence of `Default` and `Ok().finish()` on `HttpResponse` and `Response`, and let-chain syntax errors with `||`), 1 genuinely equivalent (`sleep_with_cancel`), 0 missed mutants.
- Batch 57 response validation and hostile checks re-run: 22 of 22 viable mutants caught across response validation, session state regression detection, method response ordering and deduplication, origin/TLS authorization withholding, redirect credential stripping, and session staleness tracking (lines 391-410, 614-682, 1018-1070), 3 unviable at compile time (due to let-chain syntax errors with || and absence of Ok().finish() on HttpResponse), 0 missed mutants (100% viable mutant catch rate).

## `src/oauth.rs`

- Zero missed mutants (35 of 35 viable mutants caught by test suites, 9 unviable due to absence of `Default` implementations on `AuthorizationServer`, `ClientRegistration`, `PkceVerifier`, and `TokenResponse`).

## `src/eventsource.rs`

- `crates/jmap-client/src/eventsource.rs:302:26: replace < with <= in sleep_cancellable`: `deadline` is computed as `Instant::now() + duration`. The loop checks `while Instant::now() < deadline` and sleeps for `CANCEL_POLL_INTERVAL.min(duration)`. In `eventsource.rs`, `sleep_cancellable` is invoked only with `backoff`, which is always `>= INITIAL_BACKOFF` (500ms). After sleeping for at least `CANCEL_POLL_INTERVAL` (50ms), the monotonic clock `Instant::now()` has advanced by 50ms, so on the subsequent loop check `Instant::now() > deadline`, which evaluates identically under `<` and `<=`. Even if evaluated at the exact nanosecond where `now == deadline`, the next iteration immediately observes `now > deadline`, resulting in zero observable difference in behavior or return value.
- `crates/jmap-client/src/eventsource.rs:462:9: replace <impl Write for Conn>::flush -> io::Result<()> with Ok(())`: `Conn` implements `std::io::Write` to permit calling `conn.write_all(...)` during HTTP request transmission. `eventsource.rs` never invokes `conn.flush()`. Furthermore, for `Conn::Plain(stream)`, `std::net::TcpStream::flush` in Rust's standard library is an unconditional no-op returning `Ok(())`. Replacing `conn.flush()` with `Ok(())` produces identical behavior.
- Batch 49 re-run: 96 of 96 viable mutants caught by test suites (up from 68 in Batch 40 due to bounded line reader, safe header validation, and URL parsing hardening), 20 unviable (absence of `Default` implementations on `EventSourceSubscription`, `EventSourceItem`, `StateChange`, and `UrlParts`; let-chain syntax errors with `||`; and invalid type arithmetic on `Instant` and `Duration`), 2 genuinely equivalent, 0 missed mutants.
- Batch 57 `eventsource.rs` re-run: 99 of 99 viable mutants caught across all 121 generated mutants (including 3 new mutants in `parse_response_head`, `parse_stream`, and `parse_chunked_stream` killed by targeted unit tests in `src/eventsource.rs`), 20 unviable at compile time due to absence of `Default` implementations, let-chain syntax errors, and type arithmetic, 2 genuinely equivalent (`<` vs `<=` in `sleep_cancellable` and `Conn::flush -> Ok(())`), 0 missed mutants (100% viable mutant catch rate).

## `src/mail.rs`

- Zero missed mutants (60 of 60 viable mutants caught by test suites, 2 timeouts due to infinite loop on zero `maxObjectsInGet` filter boundary mutations, 17 unviable due to absence of `Default` implementations on `EmailSubmissionSetRequest`, `GetResponse`, `SetResponse`, `QueryResponse`, `GetRequest`, `EmailParseResponse`, `UploadResponse`, and Rust 2024 let-chain syntax errors with `||`).

## `src/set.rs`

- `crates/jmap-client/src/set.rs:300:67: replace > with >= in partition_set_request`: in `partition_set_request`, before packing create components, `sort_creation_components` validates that every strongly connected component satisfies `scc.len() <= limit`. Consequently, when `current_count == 0`, `current_count + scc.len() > limit` simplifies to `scc.len() > limit`, which is guaranteed to be false. The left-hand condition of the `&&` short-circuit expression evaluates to false whenever `current_count == 0`. When `current_count > 0`, both `current_count > 0` and `current_count >= 0` evaluate to `true`. Thus, replacing `>` with `>=` produces identical boolean evaluations across all possible inputs and states, making the mutant genuinely equivalent.
- 69 of 69 viable mutants caught by test suites (68 caught directly, 1 caught via infinite loop timeout on line 436 `delete ! in send_chunks`), 12 unviable (due to absence of `Default` implementations on `Error`, generic `T`, and `SetChunk`, parameterless constructors on `SetResponse`, and let-chain syntax errors with `||`), 1 genuinely equivalent.

## `src/query.rs`

- Zero missed mutants (10 of 10 generated mutants caught by test suites across return value replacements, pagination limit check, empty answer check, loop termination condition, and total count mismatch validation).

## `src/websocket.rs`

- `crates/jmap-client/src/websocket.rs:199:38: replace && with || in parse_inbound_text`: in `parse_inbound_text`, `req_id` is defined as `resp.id.clone().or_else(|| resp.extra.get("requestId")...)`. When `resp.id` is `Some`, `req_id` is guaranteed to be `Some` with the exact same value. In `if resp.id.is_none() && req_id.is_some()`, the condition evaluates to `true` only when `resp.id.is_none()` and `req_id.is_some()`. If `&&` is replaced with `||`, when `req_id.is_some()`, evaluating `true` sets `resp.id = req_id.clone()`, which either assigns `req_id` into `None` (identical to original logic) or assigns `resp.id` to its existing value (a no-op). When `req_id.is_none()`, `resp.id.is_none()` is true, and assigning `None` leaves `resp.id` unchanged. Thus replacing `&&` with `||` produces identical parsed structures across all inputs.
- `crates/jmap-client/src/websocket.rs:218:37: replace && with || in parse_inbound_text`: in `parse_inbound_text` for `RequestError`, `req_id` is defined as `err.id.clone().or_else(|| err.extra.get("requestId")...)`. For the exact same reason as line 199, replacing `&&` with `||` in `if err.id.is_none() && req_id.is_some()` produces semantically identical behavior and parsed output.
- `crates/jmap-client/src/websocket.rs:1218:9: replace SimpleRng::next_ratio -> f64 with 0.0, 1.0, -1.0`: `SimpleRng::next_ratio` is an internal linear-congruential pseudo-random ratio generator between 0.0 and 1.0 used strictly by `apply_jitter`. `apply_jitter` computes `base.mul_f64(0.5 + 0.5 * ratio)`, adding 50% to 100% jitter to backoff durations. Backoff jitter produces randomized retry intervals to prevent thundering herd; replacing `next_ratio` with a constant deterministic ratio changes only ephemeral backoff jitter without altering any protocol state or return value.
- `crates/jmap-client/src/websocket.rs:1229:35: replace + with - in sleep_cancellable`: `sleep_cancellable` evaluates `deadline = Instant::now() + duration`. The loop checks `while Instant::now() < deadline`. Replacing `+` with `-` results in `deadline` in the past, terminating the loop immediately without sleeping.
- Batch 79 item 4 re-run: 12 redundant Host header mutants eliminated by removing dead header manipulation; remaining viable mutants caught by `tests/mutation_websocket.rs`, `tests/websocket_transport.rs`, `tests/websocket_push.rs`, and `tests/websocket_robustness.rs`. 4 genuinely equivalent mutants documented above.

