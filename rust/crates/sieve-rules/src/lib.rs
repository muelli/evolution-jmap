// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![doc = include_str!("../README.md")]

mod error;
mod format;
mod rule;

pub use error::{Error, ReadError};
pub use format::Format;
pub use rule::{Action, Combine, Condition, Field, Folder, Op, Rule};
