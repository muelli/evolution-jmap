<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# jmap-blocking

A JMAP client for Rust that needs no async runtime.

[JMAP](https://jmap.io/) is the JSON protocol for email, contacts, and
calendars. `jmap-blocking` connects to a JMAP server, reads its session, and
gives you typed calls for mail, contacts, calendars, and more. Each call
blocks the thread until the server answers. You do not need Tokio or another
async runtime, and you can send the HTTP requests through your own code.

## What you can use it for

- A desktop or command-line program that reads and changes mail, contacts, or
  calendars on a JMAP server, such as Fastmail, Stalwart, or Cyrus.
- A sync engine: get the changes since a known state, get the changed objects,
  and use push to learn when the server has new changes.
- A program that already has an HTTP stack, or that must send all traffic
  through one: implement the `Transport` trait, and the client sends each
  request through it.
- A program that signs in with OAuth 2.0: find the authorization server,
  register a client, and get and refresh tokens with PKCE.

The evolution-jmap plugin for GNOME Evolution uses this crate for all of its
server traffic.

## What it does

- Connect: from a URL (`/.well-known/jmap`) or from a domain (DNS SRV, through
  a `Resolver` that you supply). The client reads the session and tells you
  when the session changes on the server.
- Requests: the client batches method calls, and it splits large requests to
  keep to the limits of the server (`maxSizeRequest`, `maxCallsInRequest`,
  `maxObjectsInGet`, and `maxObjectsInSet`). Method errors and `/set` errors
  become typed `Error` values.
- Data types: core (RFC 8620), mail (RFC 8621), contacts (RFC 9610),
  calendars (JMAP Calendars draft), principals and sharing (RFC 9670), quotas
  (RFC 9425), Sieve scripts (RFC 9661), and blobs (RFC 9404). The types come
  from the [`jmap-proto`](https://crates.io/crates/jmap-proto) crate.
- Blobs: upload and download with size limits, and copy mail between accounts.
- Changes: `/changes` with all pages followed, folded into one `ChangeSet`.
- Push: EventSource (RFC 8620) and JMAP over WebSocket (RFC 8887), with
  reconnects. If the WebSocket fails, the client can use EventSource instead.
- Cancel: a `CancelFlag` stops a call from another thread.
- Safety: on a redirect to another origin, the client does not send the
  credentials. It reads no more than a set limit of each response. The `Debug`
  output of credentials and tokens never shows a password or a token.

## What it does not do

- It has no async API. For an async client, use another crate, such as
  `jmap-client`.
- It is not a server. To test your code against a JMAP server in memory, use
  [`jmap-mock`](https://crates.io/crates/jmap-mock).
- It does not convert iCalendar or vCard. You get JSCalendar and JSContact
  objects.
- It keeps no local copy of the data. Your program keeps the states and the
  objects that it needs.

## Example: read the mailboxes

```rust,no_run
use jmap_blocking::proto::session::CAPABILITY_MAIL;
use jmap_blocking::{Client, Credentials};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::connect(
        "https://jmap.example.com",
        Credentials::basic("alice@example.com", "app-password"),
    )?;
    let account = client.primary_account(CAPABILITY_MAIL)?;

    for mailbox in client.mailbox_get(&account)?.list {
        println!("{}: {} unread", mailbox.name, mailbox.unread_emails.unwrap_or(0));
    }
    Ok(())
}
```

## Example: follow changes and push

```rust,no_run
use std::time::Duration;

use jmap_blocking::proto::session::CAPABILITY_MAIL;
use jmap_blocking::{Client, Credentials, EventSourceItem};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::connect("https://jmap.example.com", Credentials::bearer("token"))?;
    let account = client.primary_account(CAPABILITY_MAIL)?;
    let mut state = client.email_state(&account)?;

    let push = client.event_source(&["Email"])?;
    loop {
        match push.recv_item_timeout(Duration::from_secs(60)) {
            Some(EventSourceItem::State(_)) | Some(EventSourceItem::Reconnected { .. }) => {
                let changes = client.all_changes(&account, "Email", &state)?;
                println!("{} new emails", changes.created.len());
                state = changes.new_state;
            }
            _ => {}
        }
    }
}
```

## Example: use your own HTTP code

Turn off the default features to leave out `ureq`:

```toml
[dependencies]
jmap-blocking = { version = "0.9", default-features = false }
```

Then give the client a `Transport`:

```rust,no_run
use jmap_blocking::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use jmap_blocking::{Client, Credentials};

struct MyHttp;

impl Transport for MyHttp {
    fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        // Send request.method to request.url with request.headers and
        // request.body. Read no more than request.max_response_bytes.
        todo!()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::builder()
        .transport(MyHttp)
        .connect("https://jmap.example.com", Credentials::bearer("token"))?;
    println!("signed in as {}", client.session().username);
    Ok(())
}
```

## Example: test your code against jmap-mock

```rust
use jmap_blocking::proto::mail::Mailbox;
use jmap_blocking::proto::session::CAPABILITY_MAIL;
use jmap_blocking::{Client, Credentials};
use jmap_mock::MockServer;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::builder().start();
    let client = Client::connect(server.origin(), Credentials::none())?;
    let account = client.primary_account(CAPABILITY_MAIL)?;

    client.mailbox_create(&account, &Mailbox::new("Receipts"))?;

    let mailboxes = client.mailbox_get(&account)?.list;
    assert!(mailboxes.iter().any(|mailbox| mailbox.name == "Receipts"));
    Ok(())
}
```

## Certificate authorities

The client trusts the list of Mozilla that is built in. To trust other
certificate authorities instead, for example those of the system, give them to
the client in DER form:

```rust,no_run
use jmap_blocking::{Client, Credentials, RootCertificates};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let ca = std::fs::read("my-ca.der")?;
    let client = Client::builder()
        .root_certificates(RootCertificates::from_der([ca]))
        .connect("https://jmap.example.com", Credentials::bearer("token"))?;
    println!("signed in as {}", client.session().username);
    Ok(())
}
```

## Feature flags

| Feature | Default | What it gives |
|---|---|---|
| `transport-ureq` | Yes | The built-in HTTP transport, with `ureq`. |
| `websocket` | Yes | JMAP over WebSocket (RFC 8887). It turns on `rustls`. |
| `rustls` | Yes | TLS with rustls and the webpki roots, for EventSource and WebSocket connections. Without it, an `https` EventSource URL fails. |
| `live-server` | No | Only for tests in the source repository. It has no effect in the published crate. |

## Minimum Supported Rust Version

Rust 1.97.

## License

AGPL-3.0-or-later.
