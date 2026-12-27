// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::fmt;

/// Why a rule or a [`Format`](crate::Format) cannot become a Sieve script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Error {
    /// The rule has no action.
    NoAction,
    /// A text contains a line feed, a carriage return, or a NUL character.
    InvalidText,
    /// The name of a header field is empty or has a character that RFC 5322
    /// does not permit, for example a colon or a space.
    InvalidHeaderName,
    /// The size is not a whole number from 1 to 2097151.
    InvalidSize,
    /// [`Op::Over`](crate::Op::Over) and [`Op::Under`](crate::Op::Under) compare
    /// only [`Field::Size`](crate::Field::Size), and no other operator does.
    SizeOperator,
    /// The address to redirect to does not have the form `name@domain`.
    InvalidAddress,
    /// The rule discards the message and also files or redirects it.
    DiscardAndDeliver,
    /// The note or the marker of the format is empty or has more than one line.
    InvalidFormat,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoAction => "the rule has no action",
            Self::InvalidText => "a text contains a line break or a NUL character",
            Self::InvalidHeaderName => "the name of the header field is not valid",
            Self::InvalidSize => "the size is not a whole number from 1 to 2097151",
            Self::SizeOperator => "the operator does not agree with the field",
            Self::InvalidAddress => "the address does not have the form name@domain",
            Self::DiscardAndDeliver => "the rule discards the message and also delivers it",
            Self::InvalidFormat => "the note or the marker is not one line of text",
        })
    }
}

impl std::error::Error for Error {}

/// Why a script does not give back rules.
///
/// Show such a script as text, and do not overwrite it without a question to
/// the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReadError {
    /// The script does not start with the two lines of the format. A different
    /// program or a person wrote it.
    NotManaged,
    /// The rule at this index cannot be read. It is damaged, or a later version
    /// of the format wrote it.
    UnknownRule(usize),
    /// The rule at this index can be read, but it is not valid.
    InvalidRule(usize, Error),
    /// The rules can be read, but the script has other content than the rules
    /// give. Somebody changed it by hand.
    Changed,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotManaged => f.write_str("the script is not in this format"),
            Self::UnknownRule(index) => write!(f, "rule {index} cannot be read"),
            Self::InvalidRule(index, error) => write!(f, "rule {index} is not valid: {error}"),
            Self::Changed => f.write_str("the script was changed by hand"),
        }
    }
}

impl std::error::Error for ReadError {}
