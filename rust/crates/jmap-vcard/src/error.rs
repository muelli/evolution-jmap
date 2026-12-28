// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Define parse errors for vCard input.

/// Classify why input is not a valid vCard.
/// Treat unknown semantic fields as absent so partial contacts still load.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VCardError {
    /// Input does not start with `BEGIN:VCARD`.
    NotAVCard,
    /// `BEGIN:VCARD` was never closed by `END:VCARD`.
    Unterminated,
    /// A content line does not use the `name:value` form.
    Malformed(String),
}

impl std::fmt::Display for VCardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAVCard => f.write_str("not a vCard: missing BEGIN:VCARD"),
            Self::Unterminated => f.write_str("truncated vCard: missing END:VCARD"),
            Self::Malformed(line) => write!(f, "malformed vCard content line: {line}"),
        }
    }
}

impl std::error::Error for VCardError {}
