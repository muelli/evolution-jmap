// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Client error type.

use jmap_proto::error::{MethodError, RequestError, SetError};

/// An error from a JMAP request, a transfer, or an OAuth 2.0 call.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Network/transport failure after the connect, or TLS.
    Transport(String),
    /// No connection to the server: the name lookup or the connect failed.
    ///
    /// Treat it as [`Error::Transport`]. A caller can also go offline on it.
    Unreachable(String),
    /// Non-success HTTP status.
    ///
    /// Includes parsed problem details when provided (RFC 8620 Section 3.6.1).
    Http {
        /// The HTTP status code.
        status: u16,
        /// The problem details of the response, if it had valid ones.
        problem: Option<RequestError>,
    },
    /// Method-level error response (RFC 8620 Section 3.6.2).
    Method(MethodError),
    /// Per-record `/set` failure (RFC 8620 Section 5.3), such as a rejected create.
    Set(SetError),
    /// Serialization or deserialization error.
    Json(serde_json::Error),
    /// Valid JSON that violates the protocol, such as a missing response for a call ID.
    Protocol(String),
    /// The operation was cancelled via [`crate::transport::CancelFlag`].
    ///
    /// A request that was sent before the cancel can still take effect on the server.
    Cancelled,
    /// Payload exceeds `maxSizeUpload` (RFC 8620 Section 6.1).
    ///
    /// The client detects this limit locally without querying the server.
    /// Callers can inspect the size and limit values to show progress or link the file.
    TooLarge {
        /// The size of the payload in bytes.
        size: u64,
        /// The `maxSizeUpload` of the server in bytes.
        limit: u64,
    },
    /// Request size exceeds `maxSizeRequest` (RFC 8620 Section 2).
    ///
    /// Unlike blob uploads, callers can usually split oversized requests into batches.
    /// Returns this error when a single ID alone exceeds the limit.
    RequestTooLarge {
        /// The size of the request in bytes.
        size: u64,
        /// The `maxSizeRequest` of the server in bytes.
        limit: u64,
    },
    /// Response exceeds the expected byte limit (see [`crate::limits`]).
    ///
    /// The client aborts reading rather than buffering excessive data.
    /// Only the limit is known because the full body was not read.
    ResponseTooLarge {
        /// The largest response the client reads, in bytes.
        limit: u64,
    },
    /// OAuth 2.0 token endpoint refused a grant (RFC 6749 Section 5.2).
    ///
    /// Token endpoints return HTTP 400 for multiple distinct failure conditions.
    /// The response error code distinguishes cases such as `invalid_grant` from `invalid_client`.
    OAuthTokenRefused {
        /// The `error` code of the response, such as `invalid_grant`.
        error: String,
        /// The `error_description` of the response, if it has one.
        description: Option<String>,
    },
    /// Blob download redirected to an unexpected origin.
    ///
    /// The transport drops credentials on cross-host redirects per RFC 7235.
    /// The client rejects redirected responses to prevent accepting untrusted content.
    ///
    /// `rebase_note` contains origin details when URL rebasing was active.
    CrossOriginRedirect {
        /// The URL that the client asked for.
        requested: String,
        /// The URL that the redirect went to.
        followed: String,
        /// The note of the URL rebase, if the client rebased the session URLs.
        rebase_note: Option<String>,
    },
    /// Cross-origin redirect omitted credentials and received HTTP 401.
    ///
    /// The transport withholds credentials on cross-origin redirects per RFC 7235.
    /// This represents a connection routing failure rather than an invalid token.
    /// Callers must not trigger re-authentication prompts for this error.
    RedirectCredentialsWithheld {
        /// The URL that the client asked for.
        requested: String,
        /// The URL that the redirect went to.
        followed: String,
    },
    /// Creation reference broken by `maxObjectsInSet` chunk boundary (RFC 8620 Section 5.3).
    ///
    /// The client cannot resolve the reference before creating the referenced object.
    ChunkBoundaryReferenceBroken {
        /// The creation id that a later chunk refers to.
        creation_id: String,
        /// Why the client cannot keep the reference.
        reason: String,
    },
    /// A later chunk of a split `/set` failed after the server applied earlier chunks.
    ///
    /// `committed` holds the merged results of the applied chunks. Do not send those objects again.
    /// After a transport error, the server can also have applied the chunk that failed.
    SetPartiallyApplied {
        /// The merged results of the chunks that the server applied.
        committed: Box<jmap_proto::methods::SetResponse<serde_json::Value>>,
        /// The error of the chunk that failed.
        cause: Box<Error>,
    },
    /// Rate limit or resource limit exceeded (HTTP 429 or RFC 8620 limit).
    ///
    /// For non-idempotent operations, the client surfaces this error without retrying.
    RateLimited {
        /// How long the server asks the client to wait, from `Retry-After`.
        retry_after: Option<std::time::Duration>,
        /// The method that hit the limit, if the limit is per method.
        method: Option<String>,
        /// The problem details of the response, if it had valid ones.
        problem: Option<RequestError>,
    },
}

impl Error {
    /// Return true if a chunk boundary broke a creation-id reference.
    pub fn is_chunk_boundary_reference_broken(&self) -> bool {
        matches!(self, Self::ChunkBoundaryReferenceBroken { .. })
    }
    /// Return true if the server refused incremental sync due to state mismatch (RFC 8620 Section 5.2).
    ///
    /// Callers fall back to a full sync when this occurs.
    pub fn is_cannot_calculate_changes(&self) -> bool {
        matches!(
            self,
            Self::Method(error)
                if error.error_type == jmap_proto::error::method::CANNOT_CALCULATE_CHANGES
        )
    }

    /// Return true if the server returned `accountNotFound` (RFC 8620 Section 3.6.2).
    ///
    /// A shared account answers this once its grantor revokes the share.
    pub fn is_account_not_found(&self) -> bool {
        matches!(
            self,
            Self::Method(error)
                if error.error_type == jmap_proto::error::method::ACCOUNT_NOT_FOUND
        )
    }

    /// Return true if the server returned `unknownMethod` (RFC 8620 Section 3.6.2).
    pub fn is_unknown_method(&self) -> bool {
        matches!(
            self,
            Self::Method(error)
                if error.error_type == jmap_proto::error::method::UNKNOWN_METHOD
        )
    }

    /// Return true if a `/set` failed its `ifInState` check (RFC 8620 Section 5.3).
    /// For [`Error::SetPartiallyApplied`], the error of the failed part decides.
    pub fn is_state_mismatch(&self) -> bool {
        match self {
            Self::Method(error) => error.error_type == jmap_proto::error::method::STATE_MISMATCH,
            Self::SetPartiallyApplied { cause, .. } => cause.is_state_mismatch(),
            _ => false,
        }
    }

    /// Return true if the server rejected the request with HTTP 401.
    ///
    /// Indicates an expired or invalid bearer token.
    /// For [`Error::SetPartiallyApplied`], the error of the failed part decides.
    pub fn is_unauthorized(&self) -> bool {
        match self {
            Self::Http { status: 401, .. } => true,
            Self::SetPartiallyApplied { cause, .. } => cause.is_unauthorized(),
            _ => false,
        }
    }

    /// Return true if credentials were withheld during cross-origin redirect and resulted in HTTP 401.
    pub fn is_redirect_credentials_withheld(&self) -> bool {
        matches!(self, Self::RedirectCredentialsWithheld { .. })
    }

    /// Return true if `/changes` returned `invalidArguments` for an unknown state.
    ///
    /// Some non-conforming servers return `invalidArguments` instead of `cannotCalculateChanges` (RFC 8620 Section 5.2).
    /// This method inspects the error description to identify this behavior.
    pub fn is_unrecognized_changes_state(&self) -> bool {
        matches!(
            self,
            Self::Method(error)
                if error.error_type == jmap_proto::error::method::INVALID_ARGUMENTS
                    && error
                        .description
                        .as_deref()
                        .is_some_and(|description| description.to_lowercase().contains("state"))
        )
    }

    /// Return true if the error indicates incremental sync is impossible and a full resync is needed.
    ///
    /// This returns true for RFC 8620 Section 5.2 `cannotCalculateChanges`, as well as
    /// non-conforming servers that return `invalidArguments` with a description mentioning state.
    pub fn needs_full_resync(&self) -> bool {
        self.is_cannot_calculate_changes() || self.is_unrecognized_changes_state()
    }

    /// Return true if the failure was caused by rate limiting or resource limits.
    ///
    /// Matches [`Error::RateLimited`], HTTP 429, request limit problems,
    /// method limit errors, or set rate limit errors.
    /// For [`Error::SetPartiallyApplied`], the error of the failed part decides.
    pub fn is_rate_limited(&self) -> bool {
        match self {
            Self::RateLimited { .. } => true,
            Self::Http { status: 429, .. } => true,
            Self::Http {
                problem: Some(problem),
                ..
            } => problem.error_type == jmap_proto::error::request::LIMIT,
            Self::Method(method_error) => method_error.error_type == "limit",
            Self::Set(set_error) => {
                set_error.error_type == jmap_proto::error::set::RATE_LIMIT
                    || set_error.error_type == "limit"
            }
            Self::SetPartiallyApplied { cause, .. } => cause.is_rate_limited(),
            _ => false,
        }
    }

    /// Return the `Retry-After` duration if specified by the server.
    pub fn rate_limit_retry_after(&self) -> Option<std::time::Duration> {
        match self {
            Self::RateLimited { retry_after, .. } => *retry_after,
            Self::Http {
                problem: Some(problem),
                ..
            } => crate::client::extract_problem_retry_after(problem),
            Self::Method(method_error) => crate::client::extract_method_retry_after(method_error),
            Self::Set(set_error) => crate::client::extract_set_error_retry_after(set_error),
            Self::SetPartiallyApplied { cause, .. } => cause.rate_limit_retry_after(),
            _ => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Transport(message) => write!(f, "transport error: {message}"),
            Error::Unreachable(message) => write!(f, "server unreachable: {message}"),
            Error::Http { status, problem } => match problem {
                Some(problem) => write!(
                    f,
                    "HTTP {status}: {} ({})",
                    problem.error_type,
                    problem.detail.as_deref().unwrap_or("no detail")
                ),
                None => write!(f, "HTTP {status}"),
            },
            Error::Method(error) => write!(
                f,
                "method error: {} ({})",
                error.error_type,
                error.description.as_deref().unwrap_or("no description")
            ),
            Error::Set(error) => {
                write!(
                    f,
                    "set error: {} ({})",
                    error.error_type,
                    error.description.as_deref().unwrap_or("no description")
                )?;
                // Include invalid properties in error output when present.
                if let Some(properties) = error
                    .properties
                    .as_deref()
                    .filter(|properties| !properties.is_empty())
                {
                    write!(f, " [properties: {}]", properties.join(", "))?;
                }
                Ok(())
            }
            Error::Json(error) => write!(f, "JSON error: {error}"),
            Error::Protocol(message) => write!(f, "protocol error: {message}"),
            Error::Cancelled => f.write_str("operation cancelled"),
            Error::TooLarge { size, limit } => write!(
                f,
                "{size} bytes is larger than the {limit} bytes this account accepts in one upload"
            ),
            Error::RequestTooLarge { size, limit } => write!(
                f,
                "{size} bytes is larger than the {limit} bytes this account accepts in one request"
            ),
            Error::ResponseTooLarge { limit } => write!(
                f,
                "the server's answer is larger than the {limit} bytes this request allowed for it"
            ),
            Error::OAuthTokenRefused { error, description } => write!(
                f,
                "OAuth 2.0 token request refused: {error} ({})",
                description.as_deref().unwrap_or("no description")
            ),
            Error::CrossOriginRedirect {
                requested,
                followed,
                rebase_note,
            } => {
                write!(
                    f,
                    "download redirected from {requested} to a different origin \
                     ({followed}); refusing to treat its answer as the blob"
                )?;
                if let Some(note) = rebase_note {
                    write!(f, " ({note})")?;
                }
                Ok(())
            }
            Error::RedirectCredentialsWithheld {
                requested,
                followed,
            } => write!(
                f,
                "request redirected from {requested} to a different origin \
                 ({followed}); credentials were withheld and the server answered 401"
            ),
            Error::ChunkBoundaryReferenceBroken {
                creation_id,
                reason,
            } => write!(
                f,
                "creation reference #{creation_id} broken by chunk boundary: {reason}"
            ),
            Error::SetPartiallyApplied { cause, .. } => {
                write!(
                    f,
                    "split /set failed after earlier chunks were applied: {cause}"
                )
            }
            Error::RateLimited {
                retry_after,
                method,
                problem,
            } => {
                write!(f, "rate limit exceeded (HTTP 429 / limit)")?;
                if let Some(method) = method {
                    write!(f, " on {method}")?;
                }
                if let Some(retry_after) = retry_after {
                    write!(f, ", retry after {}s", retry_after.as_secs())?;
                }
                if let Some(detail) = problem.as_ref().and_then(|p| p.detail.as_deref()) {
                    write!(f, ": {detail}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Json(error) => Some(error),
            Error::SetPartiallyApplied { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::Json(error)
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[test]
    fn a_set_error_display_names_the_offending_properties() {
        let error = Error::Set(
            jmap_proto::error::SetError::new("invalidProperties")
                .with_properties(["start", "duration"]),
        );
        assert_eq!(
            error.to_string(),
            "set error: invalidProperties (no description) [properties: start, duration]"
        );
    }

    #[test]
    fn a_set_error_without_properties_reads_as_before() {
        let error =
            Error::Set(jmap_proto::error::SetError::new("forbidden").with_description("nope"));
        assert_eq!(error.to_string(), "set error: forbidden (nope)");
    }

    #[test]
    fn invalid_arguments_mentioning_state_is_an_unrecognized_changes_state() {
        assert!(
            Error::Method(
                jmap_proto::error::MethodError::new("invalidArguments")
                    .with_description("invalid JMAP State at line 1 column 42")
            )
            .is_unrecognized_changes_state(),
            "this is the exact shape real Stalwart answers an unrecognized sinceState with"
        );
    }

    #[test]
    fn invalid_arguments_about_something_else_is_not_an_unrecognized_changes_state() {
        assert!(
            !Error::Method(
                jmap_proto::error::MethodError::new("invalidArguments")
                    .with_description("accountId is not a valid id")
            )
            .is_unrecognized_changes_state(),
            "an invalidArguments about a different argument must not be swallowed"
        );
        assert!(
            !Error::Method(jmap_proto::error::MethodError::new("invalidArguments"))
                .is_unrecognized_changes_state(),
            "no description at all gives nothing to recognize the state-shaped case by"
        );
    }

    #[test]
    fn cannot_calculate_changes_is_not_also_an_unrecognized_changes_state() {
        assert!(
            !Error::Method(jmap_proto::error::MethodError::new(
                "cannotCalculateChanges"
            ))
            .is_unrecognized_changes_state(),
            "the two predicates stay disjoint so a caller can tell which server shape it saw"
        );
    }

    #[test]
    fn only_http_401_is_unauthorized() {
        assert!(
            Error::Http {
                status: 401,
                problem: None,
            }
            .is_unauthorized()
        );
        assert!(
            !Error::Http {
                status: 403,
                problem: None,
            }
            .is_unauthorized()
        );
        assert!(!Error::Transport("connection refused".into()).is_unauthorized());
    }

    #[test]
    fn cannot_calculate_changes_predicate_exactness() {
        let cannot_calc = Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::CANNOT_CALCULATE_CHANGES,
        ));
        assert!(cannot_calc.is_cannot_calculate_changes());

        let invalid_args = Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::INVALID_ARGUMENTS,
        ));
        assert!(!invalid_args.is_cannot_calculate_changes());

        let http = Error::Http {
            status: 400,
            problem: None,
        };
        assert!(!http.is_cannot_calculate_changes());

        let transport = Error::Transport("failed".into());
        assert!(!transport.is_cannot_calculate_changes());
    }

    #[test]
    fn needs_full_resync_reports_true_for_cannot_calculate_changes_and_unrecognized_state() {
        let cannot_calc = Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::CANNOT_CALCULATE_CHANGES,
        ));
        assert!(cannot_calc.needs_full_resync());

        let invalid_args_state = Error::Method(
            jmap_proto::error::MethodError::new(jmap_proto::error::method::INVALID_ARGUMENTS)
                .with_description("unrecognized state string"),
        );
        assert!(invalid_args_state.needs_full_resync());

        let invalid_args_no_desc = Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::INVALID_ARGUMENTS,
        ));
        assert!(!invalid_args_no_desc.needs_full_resync());

        let invalid_args_other = Error::Method(
            jmap_proto::error::MethodError::new(jmap_proto::error::method::INVALID_ARGUMENTS)
                .with_description("unknown filter condition"),
        );
        assert!(!invalid_args_other.needs_full_resync());

        let not_found = Error::Method(jmap_proto::error::MethodError::new("notFound"));
        assert!(!not_found.needs_full_resync());

        let http = Error::Http {
            status: 400,
            problem: None,
        };
        assert!(!http.needs_full_resync());

        let transport = Error::Transport("connection reset".into());
        assert!(!transport.needs_full_resync());
    }

    #[test]
    fn is_account_not_found_reports_true_only_for_that_method_error() {
        let revoked = Error::Method(jmap_proto::error::MethodError::new(
            jmap_proto::error::method::ACCOUNT_NOT_FOUND,
        ));
        assert!(revoked.is_account_not_found());

        let not_found = Error::Method(jmap_proto::error::MethodError::new("notFound"));
        assert!(!not_found.is_account_not_found());

        let transport = Error::Transport("connection reset".into());
        assert!(!transport.is_account_not_found());
    }

    #[test]
    fn redirect_credentials_withheld_predicate_exactness() {
        let withheld = Error::RedirectCredentialsWithheld {
            requested: "https://example.com/api".into(),
            followed: "https://other.com/api".into(),
        };
        assert!(withheld.is_redirect_credentials_withheld());

        let http_401 = Error::Http {
            status: 401,
            problem: None,
        };
        assert!(!http_401.is_redirect_credentials_withheld());

        let cross_origin = Error::CrossOriginRedirect {
            requested: "https://example.com/dl".into(),
            followed: "https://other.com/dl".into(),
            rebase_note: None,
        };
        assert!(!cross_origin.is_redirect_credentials_withheld());

        let transport = Error::Transport("failed".into());
        assert!(!transport.is_redirect_credentials_withheld());
    }

    #[test]
    fn error_source_returns_some_only_for_json_variant() {
        use std::error::Error as StdError;

        let json_err: Result<serde_json::Value, _> = serde_json::from_str("{invalid");
        let error = Error::Json(json_err.unwrap_err());
        assert!(error.source().is_some());

        let transport = Error::Transport("failed".into());
        assert!(transport.source().is_none());

        let http = Error::Http {
            status: 500,
            problem: None,
        };
        assert!(http.source().is_none());

        let method = Error::Method(jmap_proto::error::MethodError::new("unknown"));
        assert!(method.source().is_none());
    }

    fn partially_applied(cause: Error) -> Error {
        Error::SetPartiallyApplied {
            committed: Box::new(jmap_proto::methods::SetResponse::new("a", "s")),
            cause: Box::new(cause),
        }
    }

    #[test]
    fn a_state_mismatch_is_reported_also_from_a_partial_set() {
        let mismatch = || Error::Method(jmap_proto::error::MethodError::new("stateMismatch"));
        assert!(mismatch().is_state_mismatch());
        assert!(partially_applied(mismatch()).is_state_mismatch());
        assert!(
            !Error::Method(jmap_proto::error::MethodError::new(
                "cannotCalculateChanges"
            ))
            .is_state_mismatch()
        );
    }

    #[test]
    fn a_partial_set_reports_the_401_of_its_failed_part() {
        let error = partially_applied(Error::Http {
            status: 401,
            problem: None,
        });
        assert!(error.is_unauthorized());
        let error = partially_applied(Error::Transport("connection reset".into()));
        assert!(!error.is_unauthorized());
    }

    #[test]
    fn a_partial_set_reports_the_rate_limit_of_its_failed_part() {
        let retry_after = Some(std::time::Duration::from_secs(7));
        let error = partially_applied(Error::RateLimited {
            retry_after,
            method: Some("CalendarEvent/set".into()),
            problem: None,
        });
        assert!(error.is_rate_limited());
        assert_eq!(error.rate_limit_retry_after(), retry_after);
        let error = partially_applied(Error::Transport("connection reset".into()));
        assert!(!error.is_rate_limited());
        assert_eq!(error.rate_limit_retry_after(), None);
    }
}
