// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-collection sharing for JMAP mail folders, address books and calendars
//! (RFC 9670).
//!
//! Unlike [`crate::delegates`], which grants account-wide delegation across all
//! calendars, address books, and the Inbox subtree at once, this module lets a
//! user inspect and edit `shareWith` entries on one mail folder, address book
//! or calendar at a time.
//!
//! Principal lookup, display labels, and directory-off fallback are reused from
//! [`crate::delegation`] and [`crate::delegates::io`].
//!
//! - [`model`] holds pure Rust data types, rights mapping, sorting, and state
//!   predicates with no GTK or network calls.
//! - [`io`] runs the JMAP round trips over [`crate::link::AccountLink`] on
//!   worker threads.
//! - [`page`] is the `GtkScrolledWindow` subclass implementing
//!   `EMailConfigPage`.
//! - [`extension`] is the `EExtension` on `EMailConfigNotebook` that attaches
//!   the page to JMAP accounts.

pub mod extension;
pub mod io;
pub mod model;
pub mod page;
