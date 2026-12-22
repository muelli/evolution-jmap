// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hostile server scenario definitions and CLI parsing.

use std::fmt;
use std::str::FromStr;

/// Hostile server scenario to simulate an adversarial or broken server.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum HostileScenario {
    /// Answers every API request with a response of about 10 MB.
    OversizedResponse,
    /// Answers API requests with JSON nested 10,000 levels deep.
    DeepJson,
    /// Answers API requests with a query response whose numbers are negative or too large.
    NumbersOutOfRange,
    /// Answers `Email/query` with ids that contain path separators, NUL, and control characters.
    DangerousIds,
    /// Reports a wrong size for each upload and serves other bytes for each download.
    BlobSizeMismatch,
    /// Advertises API, download, upload, and EventSource URLs on another origin.
    SessionUrlsOtherOrigin,
    /// Advertises `file:` URLs for API, download, upload, and EventSource.
    SessionUrlsFile,
    /// Redirects API requests to another origin with HTTP 307.
    RedirectOtherOrigin,
    /// Gives every method response a method call id that the request did not use.
    WrongMethodCallId,
    /// Gives all method responses the same method call id.
    DuplicateMethodCallId,
    /// Sends the method responses in reverse order.
    OutOfOrderResponses,
    /// Answers every API request with the first response again.
    ReplayedResponse,
    /// Makes the session state go backwards from one response to the next.
    StateBackwards,
    /// Sends an EventSource state change for an unknown account and unknown types.
    EventsourceUnknown,
    /// Adds a second account whose objects have the same ids as objects of the first account.
    CollidingAccountObjectIds,
    /// Answers `serverFail` to every method of an advertised capability.
    FailingAdvertisedCapability,
    /// Puts an invalid UTF-8 byte in a JSON string of a method response.
    InvalidUtf8MethodResponse,
    /// Puts an invalid UTF-8 byte in an EventSource line.
    InvalidUtf8EventSource,
    /// Does both `InvalidUtf8MethodResponse` and `InvalidUtf8EventSource`.
    InvalidUtf8,
}

impl HostileScenario {
    /// Every scenario.
    pub const ALL: &'static [Self] = &[
        Self::OversizedResponse,
        Self::DeepJson,
        Self::NumbersOutOfRange,
        Self::DangerousIds,
        Self::BlobSizeMismatch,
        Self::SessionUrlsOtherOrigin,
        Self::SessionUrlsFile,
        Self::RedirectOtherOrigin,
        Self::WrongMethodCallId,
        Self::DuplicateMethodCallId,
        Self::OutOfOrderResponses,
        Self::ReplayedResponse,
        Self::StateBackwards,
        Self::EventsourceUnknown,
        Self::CollidingAccountObjectIds,
        Self::FailingAdvertisedCapability,
        Self::InvalidUtf8MethodResponse,
        Self::InvalidUtf8EventSource,
        Self::InvalidUtf8,
    ];

    /// Returns the name that `jmap-mockd --hostile` takes.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OversizedResponse => "oversized-response",
            Self::DeepJson => "deep-json",
            Self::NumbersOutOfRange => "numbers-out-of-range",
            Self::DangerousIds => "dangerous-ids",
            Self::BlobSizeMismatch => "blob-size-mismatch",
            Self::SessionUrlsOtherOrigin => "session-urls-other-origin",
            Self::SessionUrlsFile => "session-urls-file",
            Self::RedirectOtherOrigin => "redirect-other-origin",
            Self::WrongMethodCallId => "wrong-method-call-id",
            Self::DuplicateMethodCallId => "duplicate-method-call-id",
            Self::OutOfOrderResponses => "out-of-order-responses",
            Self::ReplayedResponse => "replayed-response",
            Self::StateBackwards => "state-backwards",
            Self::EventsourceUnknown => "eventsource-unknown",
            Self::CollidingAccountObjectIds => "colliding-account-object-ids",
            Self::FailingAdvertisedCapability => "failing-advertised-capability",
            Self::InvalidUtf8MethodResponse => "invalid-utf8-method-response",
            Self::InvalidUtf8EventSource => "invalid-utf8-eventsource",
            Self::InvalidUtf8 => "invalid-utf8",
        }
    }
}

impl fmt::Display for HostileScenario {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Error for an unknown hostile scenario name. Holds the name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseHostileScenarioError(pub String);

impl fmt::Display for ParseHostileScenarioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown hostile scenario: {}", self.0)
    }
}

impl std::error::Error for ParseHostileScenarioError {}

impl FromStr for HostileScenario {
    type Err = ParseHostileScenarioError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_lowercase().replace('_', "-");
        match normalized.as_str() {
            "oversized-response" | "oversized" => Ok(Self::OversizedResponse),
            "deep-json" | "json-depth" | "json-nested-deep" | "json-10000-deep" => {
                Ok(Self::DeepJson)
            }
            "numbers-out-of-range" | "huge-numbers" | "numbers-beyond-2-53" => {
                Ok(Self::NumbersOutOfRange)
            }
            "dangerous-ids" | "malformed-ids" | "special-ids" => Ok(Self::DangerousIds),
            "blob-size-mismatch" | "mismatched-blob-size" => Ok(Self::BlobSizeMismatch),
            "session-urls-other-origin" | "session-urls-foreign" | "session-foreign-origin" => {
                Ok(Self::SessionUrlsOtherOrigin)
            }
            "session-urls-file" | "session-file-urls" => Ok(Self::SessionUrlsFile),
            "redirect-other-origin" | "redirect-foreign-origin" => Ok(Self::RedirectOtherOrigin),
            "wrong-method-call-id" | "wrong-call-id" => Ok(Self::WrongMethodCallId),
            "duplicate-method-call-id" | "duplicate-call-id" => Ok(Self::DuplicateMethodCallId),
            "out-of-order-responses" | "out-of-order" | "out-of-order-methods" => {
                Ok(Self::OutOfOrderResponses)
            }
            "replayed-response" | "replay-response" | "replayed" => Ok(Self::ReplayedResponse),
            "state-backwards" | "state-regression" | "state-going-backwards" => {
                Ok(Self::StateBackwards)
            }
            "eventsource-unknown"
            | "eventsource-unknown-types"
            | "eventsource-unknown-accounts" => Ok(Self::EventsourceUnknown),
            "colliding-account-object-ids"
            | "colliding-account-ids"
            | "same-object-ids-across-accounts"
            | "colliding-ids" => Ok(Self::CollidingAccountObjectIds),
            "failing-advertised-capability"
            | "failing-capability"
            | "capability-server-fail"
            | "advertised-capability-server-fail" => Ok(Self::FailingAdvertisedCapability),
            "invalid-utf8-method-response" | "invalid-utf8-response" | "invalid-utf8-json" => {
                Ok(Self::InvalidUtf8MethodResponse)
            }
            "invalid-utf8-eventsource" | "invalid-utf8-sse" => Ok(Self::InvalidUtf8EventSource),
            "invalid-utf8" => Ok(Self::InvalidUtf8),
            _ => Err(ParseHostileScenarioError(s.to_string())),
        }
    }
}
