// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which own address books and calendars of a JMAP account Evolution shows.
//!
//! The collection fan-out makes no source for an own collection with
//! `isSubscribed: false`. Without this page, such a collection stays hidden
//! for ever: Evolution has no other control that sets the property. The page
//! lists each own address book and calendar with a "Show" check box. The box
//! sets `isSubscribed` on the server, and the account then refreshes, so the
//! sidebar follows. Folder > Subscriptions does the same for IMAP folders.
//!
//! - [`model`] holds the data types and the order, with no GTK or network calls.
//! - [`io`] runs the JMAP round trips on worker threads.
//! - [`page`] is the `GtkScrolledWindow` subclass that implements `EMailConfigPage`.
//! - [`extension`] attaches the page to the account editor of a JMAP account.

pub mod extension;
pub mod io;
pub mod model;
pub mod page;
