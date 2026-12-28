// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! A JMAP server for tests.
//!
//! [JMAP] is the JSON protocol for email, contacts, and calendars. This crate
//! runs a small JMAP server inside your test process. The server keeps all of
//! its data in memory. Your test puts data in, points the client under test at
//! [`MockServer::origin`], and then reads the server state to check what the
//! client did. [`MockServerBuilder`] sets the sign-in method, the limits, and
//! [`Faults`] or [`HostileScenario`]s that make the server act like a buggy or
//! hostile server.
//!
//! The server listens on `127.0.0.1` over plain HTTP. It is a test tool: do not
//! use it as a real mail server. The `jmap-mockd` program in this package runs
//! the same server as a separate process, for tests in other languages.
//!
//! # Example
//!
//! ```
//! use jmap_mock::{EmailSeed, MockServer};
//!
//! let server = MockServer::builder().start();
//! let account_id = server.account_id();
//! server.with_account_mut(account_id.clone(), |account| {
//!     let inbox = account.seed_mailbox("Inbox", Some("inbox"));
//!     account.seed_email(EmailSeed::new(
//!         inbox,
//!         ("Bob", "bob@example.com"),
//!         "Lunch?",
//!         "At noon?",
//!         "2026-12-22T09:00:00Z",
//!     ));
//! });
//!
//! // Run the client under test against `server.origin()` here.
//!
//! let emails = server.with_account(account_id, |account| account.emails.len());
//! assert_eq!(emails, 1);
//! ```
//!
//! [JMAP]: https://jmap.io/

mod auth;
mod blob;
mod calendars;
mod collection;
mod contacts;
mod dispatch;
mod eventsource;
mod hold;
pub mod hostile;
mod mail;
mod mappers;
mod message;
mod patch;
mod principals;
mod quota;
pub mod scale;
mod scheduling;
mod server;
mod setops;
mod sieve;
mod state;
mod tasks;
mod time;
mod websocket;
#[cfg(test)]
mod wire_tests;

pub use hold::{EventSourceHold, HoldPoint, MethodHold};
pub use hostile::HostileScenario;
pub use mail::EmailSeed;
pub use mappers::{IcalParser, ItipWriter, VcardParser};
pub use scale::{ScaleSeedOptions, seed_scale_account};
pub use server::{
    DEFAULT_ACCOUNT_ID, DEFAULT_ACCOUNT_NAME, DEFAULT_CALLS_IN_REQUEST, DEFAULT_OBJECTS_IN_GET,
    DEFAULT_SIZE_REQUEST, DEFAULT_SIZE_UPLOAD, Faults, MockServer, MockServerBuilder,
};
pub use state::{
    AccountState, Blob, Change, ChangeKind, EventSourceHub, RecordedSchedulingMessage,
    RecordedSubmission, ServerState, Store, SubmissionUpdateFault,
};
pub use websocket::WebSocketUpgradeFault;

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
