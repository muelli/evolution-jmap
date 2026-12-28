// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Server Filters page in the Evolution account editor.
//!
//! JMAP has this function in RFC 9661 (`SieveScript`, one set of scripts
//! for each account, at most one active). Evolution has no equivalent and
//! no backend hook; the pattern is [`crate::vacation`].
//!
//! The module is divided by what each part needs to run:
//!
//! - [`rules`] has the format of the managed script and the messages for
//!   invalid rules. The `sieve-rules` crate has the rules, and converts them
//!   to Sieve and back.
//! - [`form`] is the staged state of the page: the scripts, the edits the
//!   user made, which buttons are usable, and what one submit writes.
//! - [`rule_form`] is the staged state of rules mode: the managed script's
//!   rule list and one rule's own editing dialog. [`rule_dialog`] reads and
//!   writes the second of those; `page.rs` takes up the first in a later
//!   step.
//! - [`rule_dialog`] is the modal dialog that edits one rule. Its own pure
//!   half decides what each combo offers and how an index maps back to the
//!   model.
//! - [`completion`] is the pure candidate list for step (c)'s completion:
//!   commands, tests, tagged arguments and extension names, gated by the
//!   account's `sieve_extensions` capability.
//! - [`cache`] reads and writes the on-disk cache of step (c)'s cold-start
//!   half: the last loaded scripts, shown read-only when a page opens
//!   already offline.
//! - [`io`] does the round trips over a connected
//!   [`jmap_client::Client`]. It runs on worker threads only.
//! - [`page`] is the `GtkScrolledWindow` subclass that implements
//!   `EMailConfigPage`.
//! - [`extension`] is the `EExtension` on `EMailConfigNotebook`. It checks
//!   the backend name of the account and adds the page.
//! - [`validate`] is a local, offline syntax check of the text-mode script,
//!   for the editor to show a problem before the Check button's own round
//!   trip to the server.
//! - [`external_editor`] picks the command for step (d)'s "Edit in External
//!   Editor" button: the External Editor plugin's GSettings key, then
//!   `$VISUAL`, then `$EDITOR`, else the desktop's default handler.
//! - [`highlight`] finds the language and style files for the colours of the
//!   text-mode editor, also when the modules are in a prefix of their own.
//!
//! Only [`page`], [`extension`], [`highlight`] and the second half of [`rule_dialog`] have
//! FFI. Every decision those widgets show belongs to [`form`] or to the
//! pure half of [`rule_dialog`], both of which have unit tests.

pub mod cache;
pub mod completion;
pub mod extension;
pub mod external_editor;
pub mod form;
pub mod highlight;
pub mod io;
pub mod page;
pub mod rule_dialog;
pub mod rule_form;
pub mod rules;
pub mod validate;
