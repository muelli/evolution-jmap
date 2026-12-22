<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# jmap-mock

A JMAP server for tests.

[JMAP](https://jmap.io/) is the JSON protocol for email, contacts, and
calendars. If you write a JMAP client, you must test it against a server. A
real server is slow to set up and difficult to reset, and it seldom shows the
errors that your client must handle. `jmap-mock` is a small JMAP server that
keeps all of its data in memory. It starts in milliseconds, inside your test
or as the `jmap-mockd` program, and it can act like a slow, limited, buggy, or
hostile server on request.

## What you can use it for

- Integration tests of a JMAP client in Rust: start a server in each test, put
  mail, contacts, and calendar data in, let the client work, and then read the
  server state to check what the client did.
- Tests of a JMAP client in any other language: run `jmap-mockd` from a shell
  script, Python, or a CI job, and point the client at it.
- Tests of error handling: limits, paging that never ends, redirects, wrong
  method call ids, invalid UTF-8, state that goes backwards, and more.
- Manual tries with curl or a real client against a server that you can reset.

The evolution-jmap plugin for GNOME Evolution uses this crate for its
integration and GUI tests.

## What It Is

- `MockServer` starts a local HTTP server with mutable account state.
- `MockServerBuilder` configures auth, protocol limits, and hostile server behaviour.
- `MockServer::state`, `with_account`, and `with_account_mut` let tests seed fixtures
  and inspect server results.
- `jmap-mockd` runs the same server as a standalone process for shell and Python tests.

The server supports:

- JMAP core (RFC 8620): the session resource, API requests with result
  references, `/changes`, uploads, downloads, and EventSource push. JMAP over
  WebSocket (RFC 8887).
- Mail (RFC 8621): mailboxes, threads, emails, identities, email submission, and
  the vacation response.
- Contacts (RFC 9610), calendars (JMAP Calendars draft), tasks (JMAP Tasks
  draft), principals and sharing (RFC 9670), quotas (RFC 9425), and Sieve
  scripts (RFC 9661).
- Sign-in: none, HTTP Basic, bearer tokens, and the OAuth 2.0 endpoints that a
  client needs to get a token.

The server listens on `127.0.0.1` over plain HTTP and keeps no data on disk.
It is a test tool: do not use it as a real mail server.

The server prints each API request and response to the standard output. In a
Rust test, `cargo test` shows that output only when the test fails.

## Modes

`jmap-mock` supports both normal and hostile modes.

- Auth and session controls: `basic_auth`, `bearer_token`, `without_capability`,
  `without_primary_accounts`.
- Limit and pagination controls: `calls_in_request`, `changes_page_size`,
  `query_page_size`, `objects_in_get`, `size_request`, `size_upload`.
- Fault injection controls through `Faults` (for example non-terminating paging,
  unrequested objects, local `file:` URI rewrites, `data:` contact-photo
  `blobId` serving, redirected discovery, terse create responses).
- Adversarial hostile server modes via `jmap-mockd --hostile <scenario>` and
  `MockServerBuilder::hostile` (`oversized-response`, `deep-json`,
  `numbers-out-of-range`, `dangerous-ids`, `blob-size-mismatch`,
  `session-urls-file`, `session-urls-other-origin`, `redirect-other-origin`,
  `wrong-method-call-id`, `duplicate-method-call-id`, `out-of-order-responses`,
  `replayed-response`, `state-backwards`, `eventsource-unknown`).
- OAuth endpoints for integration tests: `oauth_authorization_server`,
  `oauth_client_registration`, `oauth_token`.

Run `jmap-mockd --help` for CLI flags that map to these builder modes.

## jmap-mockd from a shell

Install the program with `cargo install jmap-mock`. Start a server on port 8080
with an account for `alice@example.com` and some mail, contacts, and calendar
data:

```sh
jmap-mockd
```

In another shell, get the session resource:

```sh
curl -sS http://127.0.0.1:8080/.well-known/jmap | jq .
```

With `--port 0`, the server takes a free port. Read the origin from the line
that starts with `listening:`, which contains JSON. `jmap-mockd --help` lists
all options.

For completion of the options in bash, add this line to `~/.bashrc`:

```sh
source <(jmap-mockd --completions bash)
```

`--completions` also takes `zsh`, `fish`, `elvish`, and `powershell`.

### Seed file

With `--seed PATH`, the server starts with the accounts in a JSON file instead
of the default data:

```json
{
  "accounts": [
    {
      "id": "A1",
      "name": "alice@example.com",
      "mailboxes": [
        {"id": "inbox", "name": "Inbox", "role": "inbox"}
      ],
      "emails": [
        {
          "mailboxId": "inbox",
          "from": {"name": "Bob", "email": "bob@example.com"},
          "subject": "Lunch?",
          "textBody": "At noon?",
          "receivedAt": "2026-12-22T09:00:00Z",
          "keywords": ["$seen"]
        }
      ]
    }
  ]
}
```

An account can also have `isPersonal`, `cards` (JSContact `ContactCard`
objects), and `events` (JSCalendar `CalendarEvent` objects). An email can also
have `to`, `cc`, `bcc`, `headers`, `attachments` (each with `name`,
`contentType`, and text `content`), `bodyIsHtml`, and `rawSourceBase64` (the
whole message, Base64-encoded).

## jmap-mockd from Python

```python
import json
import subprocess
import urllib.request

proc = subprocess.Popen(
    ["jmap-mockd", "--port", "0", "--oauth2"],
    stdout=subprocess.PIPE,
    text=True,
)

line = proc.stdout.readline().strip()
origin = line.removeprefix("jmap-mockd listening on ")
session_url = f"{origin}/.well-known/jmap"
with urllib.request.urlopen(session_url) as response:
    session = json.load(response)

print(session["apiUrl"])
proc.terminate()
proc.wait()
```

## Example: test a client against the mock server

Add the crate to your tests:

```toml
[dev-dependencies]
jmap-mock = "0.9"
```

Then start a server, give it data, run the client under test, and check the
result:

```rust
use jmap_mock::{EmailSeed, MockServer};

// Start a server on a free port. It has one account, A1, for alice@example.com.
let server = MockServer::builder().basic_auth("alice", "secret").start();
let account_id = server.account_id();

// Put an email in the account.
server.with_account_mut(account_id.clone(), |account| {
    let inbox = account.seed_mailbox("Inbox", Some("inbox"));
    account.seed_email(
        EmailSeed::new(
            inbox,
            ("Bob", "bob@example.com"),
            "Lunch?",
            "At noon?",
            "2026-12-22T09:00:00Z",
        )
        .keyword("$seen"),
    );
});

// Give the client under test this session URL and the credentials, and let it
// do its work.
let session_url = format!("{}/.well-known/jmap", server.origin());
assert!(session_url.starts_with("http://127.0.0.1:"));

// Then check what the client did, for example which emails it sent.
let sent = server.with_account(account_id, |account| account.outbox.len());
assert_eq!(sent, 0);
```

`examples/client_smoke.rs` sends a real request with a plain HTTP client. Run it
with `cargo run -p jmap-mock --example client_smoke`.

## vCard, iCalendar and iTIP converters

The mock does not convert vCard or iCalendar text itself. Give it converters on the
builder:

- `vcard_parser()`: converts the blobs of `ContactCard/parse`.
- `ical_parser()`: converts the blobs of `CalendarEvent/parse`.
- `itip_writer()`: writes the iTIP text of each scheduling message that
  `CalendarEvent/set` records.

Without a parser, the parse method answers `unknownMethod`. Without a writer,
`CalendarEvent/set` records no scheduling message.

```rust
use jmap_mock::MockServer;
use jmap_proto::contacts::ContactCard;

let server = MockServer::builder()
    .vcard_parser(|text| text.starts_with("BEGIN:VCARD").then(ContactCard::default))
    .start();
```

## Feature flags

- `sieve-parse` (default): checks Sieve scripts with the `sieve-rs` parser.
  Without it, the server uses a smaller built-in check.
- `cli` (default): builds the `jmap-mockd` program with clap. It also turns on
  `sieve-parse`. Tests that use only the library can set
  `default-features = false` and do not build clap.

## Minimum Supported Rust Version

Rust 1.97.

## License

AGPL-3.0-or-later.
