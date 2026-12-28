// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

use crate::Error;

/// One filter rule: conditions, and the actions for a message that meets them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rule {
    /// The name that the user sees.
    pub name: String,
    /// A rule that is not enabled stays in the script, but does nothing.
    pub enabled: bool,
    /// How the conditions combine.
    pub combine: Combine,
    /// A rule with no condition applies to every message.
    pub conditions: Vec<Condition>,
    /// The actions, in the order that the user sees. The script sets flags first,
    /// because a flag has no effect on a message that is already filed.
    pub actions: Vec<Action>,
    /// Whether the rules after this one are skipped when this one applies.
    pub stop: bool,
}

/// How the conditions of a [`Rule`] combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Combine {
    /// The message must meet all conditions.
    All,
    /// The message must meet at least one condition.
    Any,
}

/// One condition: a field, how to compare it, and the value to compare it with.
///
/// Comparisons do not distinguish `a` from `A`. This applies to ASCII letters
/// only (`i;ascii-casemap`, RFC 4790 Section 9.2): `ä` and `Ä` are different.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Condition {
    /// The part of the message to compare.
    pub field: Field,
    /// How to compare.
    pub op: Op,
    /// The value. For [`Field::Size`], a whole number of kilobytes (1024 bytes),
    /// from 1 to 2097151.
    pub value: String,
}

/// The part of a message that a [`Condition`] compares.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Field {
    /// The addresses in `From`, without the names.
    From,
    /// The addresses in `To`, without the names.
    To,
    /// The addresses in `Cc`, without the names.
    Cc,
    /// The addresses in `To` and `Cc`, without the names.
    ToOrCc,
    /// The subject.
    Subject,
    /// The header field with this name, for example `List-Id`.
    Header(String),
    /// The size of the message.
    Size,
}

/// How a [`Condition`] compares its field with its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Op {
    /// The field contains the value.
    Contains,
    /// The field does not contain the value.
    NotContains,
    /// The field is equal to the value.
    Is,
    /// The field matches the value as a pattern: `*` is any text, `?` is one
    /// character, and `\` before one of them removes its special meaning.
    Matches,
    /// The message is larger. Only for [`Field::Size`].
    Over,
    /// The message is smaller. Only for [`Field::Size`].
    Under,
}

/// What a [`Rule`] does with a message.
///
/// A message that no rule moves, redirects, or discards stays in the inbox.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Action {
    /// Files the message in the folder.
    MoveTo(Folder),
    /// Files a copy of the message in the folder.
    CopyTo(Folder),
    /// Marks the message as read.
    MarkRead,
    /// Flags the message as important.
    Flag,
    /// Sends the message to a different address.
    Redirect {
        /// The address, without a name: `name@domain`.
        address: String,
        /// Whether a copy stays here.
        keep: bool,
    },
    /// Deletes the message without a reply to the sender.
    Discard,
}

/// A folder to file messages in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Folder {
    /// The mailbox ID (RFC 8474), if you know it. In JMAP, this is the `id` of the
    /// `Mailbox`. With it, the rule still finds a folder that got a new name, if
    /// [`Format::mailboxid`](crate::Format::mailboxid) is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The full name of the folder, in the form that the server uses in Sieve
    /// scripts, for example `Lists/Rust`.
    pub name: String,
}

/// The largest size in kilobytes. Every Sieve server must accept numbers up to
/// 2^31 - 1 (RFC 5228 Section 2.4.1).
const MAX_SIZE: u32 = (i32::MAX / 1024) as u32;

impl Rule {
    /// Checks that a Sieve script can state the rule. Gives the first problem.
    pub fn validate(&self) -> Result<(), Error> {
        one_line(&self.name)?;
        if self.actions.is_empty() {
            return Err(Error::NoAction);
        }
        self.conditions.iter().try_for_each(Condition::validate)?;
        self.actions.iter().try_for_each(Action::validate)?;
        let discards = self.actions.contains(&Action::Discard);
        let delivers = self.actions.iter().any(|action| {
            matches!(
                action,
                Action::MoveTo(_) | Action::CopyTo(_) | Action::Redirect { .. }
            )
        });
        if discards && delivers {
            return Err(Error::DiscardAndDeliver);
        }
        Ok(())
    }
}

impl Condition {
    /// Checks that a Sieve script can state the condition.
    pub fn validate(&self) -> Result<(), Error> {
        one_line(&self.value)?;
        if let Field::Header(name) = &self.field
            && !is_field_name(name)
        {
            return Err(Error::InvalidHeaderName);
        }
        let is_size = self.field == Field::Size;
        if is_size != matches!(self.op, Op::Over | Op::Under) {
            return Err(Error::SizeOperator);
        }
        if is_size && !is_size_value(&self.value) {
            return Err(Error::InvalidSize);
        }
        Ok(())
    }
}

impl Action {
    /// Checks that a Sieve script can state the action.
    pub fn validate(&self) -> Result<(), Error> {
        match self {
            Self::MoveTo(folder) | Self::CopyTo(folder) => {
                one_line(folder.id.as_deref().unwrap_or_default())?;
                one_line(&folder.name)
            }
            Self::Redirect { address, .. } => {
                one_line(address)?;
                if is_address(address) {
                    Ok(())
                } else {
                    Err(Error::InvalidAddress)
                }
            }
            Self::MarkRead | Self::Flag | Self::Discard => Ok(()),
        }
    }
}

/// Refuses line breaks and NUL. RFC 5228 Section 2.4.2 permits a carriage return
/// in a string only before a line feed.
pub(crate) fn one_line(text: &str) -> Result<(), Error> {
    if text.contains(['\n', '\r', '\0']) {
        return Err(Error::InvalidText);
    }
    Ok(())
}

/// Tells whether the text is a `field-name` of RFC 5322 Section 3.6.8.
fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b':')
}

/// Tells whether the text is a size that every server accepts. `parse` alone also
/// accepts a `+`, which is not a Sieve number.
fn is_size_value(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_digit())
        && value
            .parse()
            .is_ok_and(|size: u32| (1..=MAX_SIZE).contains(&size))
}

/// Tells whether the text has the form `name@domain`. The server checks the rest.
fn is_address(address: &str) -> bool {
    address.split_once('@').is_some_and(|(name, domain)| {
        !name.is_empty() && !domain.is_empty() && !domain.contains('@')
    }) && !address.contains(|c: char| c.is_whitespace() || c.is_control())
}
