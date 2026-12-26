// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The choice of an identity for a sender address that no identity covers.
//!
//! A JMAP submission names an identity (RFC 8621 §7). The user can write a From
//! address for which the server lists none. The server can still accept such a
//! message, so the client does not refuse it. It asks the user which identity
//! to try. The From address of the message stays, and the address of the chosen
//! identity becomes the envelope sender.
//!
//! A `CamelTransport` cannot show a dialog, thus the question comes from the
//! composer, before Send:
//!
//! - [`account`] finds the JMAP account and the sender address of a composer.
//! - [`dialog`] asks the user.
//! - [`extension`] is the `EExtension` on `EMsgComposer`. It asks at `presend`
//!   and puts the answer into the message at `send` and `save-to-outbox`. The
//!   transport reads it there: see [`jmap_mail_sync::identity::CHOICE_HEADER`].
//!
//! Send Later has no `presend` and calls `extension::settle` itself.
//!
//! With no answer to ask about (offline, no connection), the message goes on
//! without a choice, and the user gets the answer of the server to the send.

pub mod account;
pub mod dialog;
pub mod extension;

use jmap_mail_sync::identity::Choice;

/// What to do with a message.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Settled {
    /// Send it, with the choice of the user if there was a question.
    Proceed(Option<Choice>),
    /// Leave it unsent.
    Cancelled,
}
