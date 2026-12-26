// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! JMAP-only features in the UI of Evolution.
//!
//! The Camel provider and the EDS backends supply the data that the existing
//! Evolution surfaces can show. This crate supplies the features that they
//! cannot show:
//!
//! - a vacation autoresponder page in the account editor,
//! - a server filters page in the account editor, for server-side Sieve,
//! - scheduled send in the composer,
//! - snooze in the message list,
//! - an info bar with "Undo" after the delete of a calendar or an address
//!   book,
//! - a placeholder, instead of a silent `<img src>`, for a contact photo
//!   that a vCard gives as an http(s) URL.
//!
//! Evolution has no concept of these server features and no backend hook for
//! them. Upstream, scheduled send is GNOME/evolution#411 and snooze is
//! GNOME/evolution#374.
//!
//! Each feature is an `EExtension` that [`module::load`] registers. The
//! registration comes from `module-jmap-configuration.so`, the same file that
//! holds the account-setup module. Each feature has two gates:
//!
//! 1. A synchronous check on the `ESource`/`CamelProvider` ("is this account
//!    a JMAP account?") decides if the UI exists.
//! 2. The server-side facts in [`session_cache`] decide if the UI is
//!    sensitive.

#![cfg_attr(not(test), deny(clippy::undocumented_unsafe_blocks))]

pub mod delegates;
pub mod delegation;
pub mod dispatch;
pub mod external_photo;
pub mod filters;
#[cfg(test)]
pub(crate) mod gtk_test_main;
pub mod hold;
pub mod link;
pub mod module;
pub mod open_folder;
pub mod page_extension;
pub(crate) mod page_load;
#[cfg(test)]
mod page_surface_tests;
pub(crate) mod person_picker;
pub mod send_identity;
pub mod send_later;
pub mod session_cache;
pub mod share_menu;
pub mod sharing;
pub mod snooze;
pub(crate) mod status_bar;
pub mod subscriptions;
pub(crate) mod tree_list;
pub mod undo_delete;
pub(crate) mod unicode;
pub mod vacation;
pub mod version_mix;
pub mod widget;
