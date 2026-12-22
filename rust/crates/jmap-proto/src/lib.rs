// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

//! Rust types for [JMAP], the JSON protocol for email, contacts, and
//! calendars.
//!
//! A JMAP client and a JMAP server exchange JSON documents. This crate gives
//! you these documents as Rust structs and enums: the session resource, the
//! request and response envelopes, the arguments and results of the standard
//! methods, and the data objects such as `Email`, `Mailbox`, `ContactCard`,
//! or `CalendarEvent`. Use it to write a JMAP client, server, or test tool
//! without writing or parsing the JSON by hand. The crate does no networking:
//! send the JSON with the HTTP or WebSocket library of your choice.
//!
//! The types follow these specifications:
//!
//! - [RFC 8620] JMAP core: session object, request/response envelopes,
//!   `Id`/`State` primitives, method-level and set-level errors.
//! - [RFC 8621] JMAP for Mail: `Mailbox`, `Email`, `Identity`,
//!   `EmailSubmission` (feature `mail`).
//! - [RFC 9610] JMAP for Contacts: `AddressBook`, `ContactCard` carrying
//!   JSContact ([RFC 9553]) cards (feature `contacts`).
//! - [draft-ietf-jmap-calendars] JMAP for Calendars: `Calendar`,
//!   `CalendarEvent` carrying JSCalendar ([RFC 8984]) events, `ParticipantIdentity`
//!   (feature `calendars`).
//! - [RFC 9670] JMAP Sharing: the `Principal` object, `ShareNotification`,
//!   and availability calculation (feature `principals`).
//! - [RFC 9749] JMAP Web Push VAPID: `WebPushVapidCapability`.
//! - [RFC 9425] JMAP for Quotas: the `Quota` object and `/query` filter.
//! - [RFC 9404] JMAP Blob Management: `Blob/get` and `Blob/upload`.
//! - [RFC 9661] JMAP for Sieve Scripts: `SieveScript`, `SieveScript/validate`.
//! - [RFC 8887] JMAP Subprotocol for WebSocket: `Request`, `Response`,
//!   `RequestError`, `WebSocketPushEnable`, `WebSocketPushDisable`.
//! - [draft-ietf-jmap-filenode] JMAP File Storage: `FileNode`, `FileNodeCapability`.
//! - [draft-ietf-jmap-refplus] JMAP Enhanced Result References: `RefPlusCapability`.
//! - [draft-ietf-jmap-metadata] JMAP Metadata: `MetadataCapability`, `MetadataFilterCondition`.
//! - [draft-ietf-jmap-mail-sharing] JMAP Mail Sharing: `MailShareCapability`, `MailboxRights`.
//!
//! [JMAP]: https://jmap.io/
//! [RFC 8620]: https://www.rfc-editor.org/rfc/rfc8620
//! [RFC 8621]: https://www.rfc-editor.org/rfc/rfc8621
//! [RFC 9610]: https://www.rfc-editor.org/rfc/rfc9610
//! [RFC 9553]: https://www.rfc-editor.org/rfc/rfc9553
//! [RFC 8984]: https://www.rfc-editor.org/rfc/rfc8984
//! [draft-ietf-jmap-calendars]: https://datatracker.ietf.org/doc/draft-ietf-jmap-calendars/
//! [RFC 9670]: https://www.rfc-editor.org/rfc/rfc9670
//! [RFC 9749]: https://www.rfc-editor.org/rfc/rfc9749
//! [RFC 9425]: https://www.rfc-editor.org/rfc/rfc9425
//! [RFC 9404]: https://www.rfc-editor.org/rfc/rfc9404
//! [RFC 9661]: https://www.rfc-editor.org/rfc/rfc9661
//! [RFC 8887]: https://www.rfc-editor.org/rfc/rfc8887
//! [draft-ietf-jmap-filenode]: https://datatracker.ietf.org/doc/draft-ietf-jmap-filenode/
//! [draft-ietf-jmap-refplus]: https://datatracker.ietf.org/doc/draft-ietf-jmap-refplus/
//! [draft-ietf-jmap-metadata]: https://datatracker.ietf.org/doc/draft-ietf-jmap-metadata/
//! [draft-ietf-jmap-mail-sharing]: https://datatracker.ietf.org/doc/draft-ietf-jmap-mail-sharing/
//!
//! # Stability
//!
//! Types tied to a published RFC follow normal semantic versioning: a
//! breaking change to their wire shape is a major version bump (or, before
//! 1.0, a minor one, per Cargo's pre-1.0 convention).
//!
//! Types tied to an active IETF draft instead of a published RFC do not get
//! that guarantee, even after this crate reaches 1.0: the [`filenode`] and
//! [`metadata`] modules, `RefPlusCapability` in [`session`], the
//! mail-sharing capability types in [`mail`], and every type behind the
//! `calendars` feature. Their wire format tracks a draft that has not
//! stopped moving, so a future draft revision can force a breaking change
//! in a minor version bump. A Cargo feature flag only ever turns a type on
//! or off; it does not promise its wire shape is frozen. See each module's
//! doc comment for its draft name and revision.
//!
//! # Examples
//!
//! Ask a server for two emails and read the answer:
//!
//! ```rust
//! # #[cfg(feature = "mail")]
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use jmap_proto::mail::Email;
//! use jmap_proto::methods::{GetRequest, GetResponse};
//! use jmap_proto::request::Request;
//! use jmap_proto::response::Response;
//!
//! let request = Request::new(["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"])
//!     .call(
//!         "Email/get",
//!         &GetRequest::ids("u1", ["M1", "M2"]).properties(["subject", "from"]),
//!         "c1",
//!     )?;
//! let body = serde_json::to_string(&request)?;
//! assert!(body.contains("Email/get"));
//!
//! // Send `body` in a POST request to the session's `apiUrl`, with any HTTP
//! // client. The server answers with JSON like this:
//! let answer = r#"{
//!     "methodResponses": [["Email/get", {
//!         "accountId": "u1",
//!         "state": "42",
//!         "list": [{
//!             "id": "M1",
//!             "subject": "Lunch?",
//!             "from": [{"name": "Ada", "email": "ada@example.org"}]
//!         }],
//!         "notFound": ["M2"]
//!     }, "c1"]],
//!     "sessionState": "s1"
//! }"#;
//!
//! let response: Response = serde_json::from_str(answer)?;
//! let emails: GetResponse<Email> = response.method_responses[0].parse()?;
//! assert_eq!(emails.list[0].subject.as_deref(), Some("Lunch?"));
//! assert_eq!(emails.not_found[0].as_str(), "M2");
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "mail"))]
//! # fn main() {}
//! ```

#[warn(missing_docs)]
pub mod blob;
#[cfg(feature = "calendars")]
#[warn(missing_docs)]
pub mod calendars;
#[cfg(feature = "contacts")]
#[warn(missing_docs)]
pub mod contacts;
#[warn(missing_docs)]
pub mod date;
#[warn(missing_docs)]
pub mod error;
#[warn(missing_docs)]
pub mod filenode;
#[warn(missing_docs)]
pub mod id;
#[cfg(feature = "mail")]
#[warn(missing_docs)]
pub mod mail;
#[warn(missing_docs)]
pub mod metadata;
#[warn(missing_docs)]
pub mod methods;
#[cfg(feature = "principals")]
#[warn(missing_docs)]
pub mod principals;
#[warn(missing_docs)]
pub mod push;
#[warn(missing_docs)]
pub mod quota;
#[warn(missing_docs)]
pub mod request;
#[warn(missing_docs)]
pub mod response;
#[warn(missing_docs)]
pub mod session;
#[warn(missing_docs)]
pub mod sieve;
#[warn(missing_docs)]
pub mod state;
#[cfg(feature = "calendars")]
#[warn(missing_docs)]
pub mod tasks;
pub mod text;
#[warn(missing_docs)]
pub mod websocket;

pub use id::Id;
pub use state::{State, UtcDate};

#[cfg(all(doctest, feature = "mail"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
