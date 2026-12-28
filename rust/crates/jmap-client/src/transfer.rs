// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cross-account email copy and move within one JMAP session using `Blob/copy`
//! (RFC 8620 Section 6.3) and `Email/import` (RFC 8621 Section 4.8), with
//! fallback to `download_blob` plus `upload_blob`.

use std::collections::BTreeMap;

use jmap_proto::error::{SetError, set};
use jmap_proto::mail::{Email, EmailImport};
use jmap_proto::methods::{BlobCopyRequest, SetRequest};
use jmap_proto::session::{CAPABILITY_CORE, CAPABILITY_MAIL};
use jmap_proto::{Id, State, UtcDate};
use serde_json::{Value, json};

use crate::client::Client;
use crate::error::Error;
use crate::limits::MAX_BLOB_BYTES;
use crate::set::expect_destroyed;

const MESSAGE_MEDIA_TYPE: &str = "message/rfc822";
const TRANSFER_SOURCE_PROPERTIES: &[&str] = &[
    "id",
    "blobId",
    "size",
    "keywords",
    "receivedAt",
    "mailboxIds",
];
/// The reads of a move for its source: at most this many `Email/get` calls
/// before a destroy that keeps failing on `stateMismatch` gives its error.
const SOURCE_READS: u32 = 3;
/// Small extra headroom above `Email.size` for download bounds, capped at
/// [`MAX_BLOB_BYTES`].
const DOWNLOAD_SIZE_HEADROOM: u64 = 64 * 1024;

/// Specification for copying or moving one email between two accounts in the
/// same JMAP session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossAccountEmailTransfer {
    /// Source account id holding `email_id`.
    pub from_account_id: Id,
    /// Destination account id receiving the imported email.
    pub to_account_id: Id,
    /// Source email id in `from_account_id`.
    pub email_id: Id,
    /// Source mailbox id for a move. When `Some` and the source email also
    /// belongs to other mailboxes, only this mailbox is removed instead of
    /// destroying the email across the whole source account. When `None` and
    /// `delete_original` is true, the source email is destroyed.
    pub from_mailbox_id: Option<Id>,
    /// Destination mailbox id in `to_account_id`.
    pub to_mailbox_id: Id,
    /// Optional override for keywords on the imported email. When `None`, the
    /// source email's keywords from `Email/get` are preserved.
    pub keywords: Option<BTreeMap<String, bool>>,
    /// Optional override for `receivedAt` on the imported email. When `None`,
    /// the source email's `receivedAt` from `Email/get` is preserved.
    pub received_at: Option<UtcDate>,
    /// Whether to remove or destroy the source email after `Email/import`
    /// succeeds.
    pub delete_original: bool,
}

/// How the message blob reached the destination account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BlobTransferPath {
    /// Server copied the blob directly via `Blob/copy` (RFC 8620 Section 6.3).
    BlobCopy,
    /// Client fell back to `download_blob` plus `upload_blob` after
    /// `Blob/copy` was refused or reported the blob in `notCopied`.
    DownloadUploadFallback,
}

/// Result of [`Client::transfer_email_between_accounts`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CrossAccountTransferOutcome {
    /// Newly imported email id in `to_account_id`.
    pub imported_email_id: Id,
    /// Destination blob id passed to `Email/import`.
    pub destination_blob_id: Id,
    /// Whether `Blob/copy` succeeded or fell back to download and upload.
    pub path: BlobTransferPath,
    /// Whether the source email was removed from its mailbox or destroyed.
    pub source_removed: bool,
}

impl Client {
    /// Copy or move one email between two accounts in the same JMAP session.
    ///
    /// Reads source metadata (`blobId`, `size`, `keywords`, `receivedAt`,
    /// `mailboxIds`), copies the blob via `Blob/copy`, imports it into
    /// `to_account_id` via `Email/import`, and removes or destroys the source
    /// only when `delete_original` is true and the import succeeded.
    ///
    /// When `Blob/copy` is refused by the server or reports the blob in
    /// `notCopied`, falls back to downloading the blob from `from_account_id`
    /// and uploading it to `to_account_id` before calling `Email/import`.
    pub fn transfer_email_between_accounts(
        &self,
        transfer: &CrossAccountEmailTransfer,
    ) -> Result<CrossAccountTransferOutcome, Error> {
        let (source, state) = self.transfer_source(
            &transfer.from_account_id,
            &transfer.email_id,
            TRANSFER_SOURCE_PROPERTIES,
        )?;
        let Some(source) = source else {
            return Err(Error::Set(SetError::new(set::NOT_FOUND)));
        };
        let source_blob_id = source.blob_id.ok_or_else(|| {
            Error::Protocol(format!(
                "Email/get returned {} without a blobId",
                transfer.email_id
            ))
        })?;
        // A move destroys a source that is in no other mailbox. Without
        // `mailboxIds`, that choice cannot be made, so nothing is changed.
        if transfer.delete_original
            && transfer.from_mailbox_id.is_some()
            && source.mailbox_ids.is_none()
        {
            return Err(Error::Protocol(format!(
                "Email/get returned {} without mailboxIds",
                transfer.email_id
            )));
        }

        let (destination_blob_id, path) = self.copy_or_fallback_blob(
            &transfer.from_account_id,
            &transfer.to_account_id,
            &transfer.email_id,
            &source_blob_id,
            source.size,
        )?;

        let mut import =
            EmailImport::new(destination_blob_id.clone(), transfer.to_mailbox_id.clone());
        let keywords = transfer.keywords.as_ref().or(source.keywords.as_ref());
        if let Some(keywords) = keywords {
            for (keyword, &present) in keywords {
                if present {
                    import = import.keyword(keyword.clone());
                }
            }
        }
        if let Some(received_at) = transfer
            .received_at
            .as_ref()
            .or(source.received_at.as_ref())
        {
            import = import.received_at(received_at.clone());
        }

        let imported = self.email_import(&transfer.to_account_id, &import)?;
        let imported_email_id = imported.id.ok_or_else(|| {
            Error::Protocol("Email/import created a message without an id".to_owned())
        })?;

        let source_removed = if transfer.delete_original {
            self.remove_transfer_source(
                &transfer.from_account_id,
                &transfer.email_id,
                transfer.from_mailbox_id.as_ref(),
                source.mailbox_ids.unwrap_or_default(),
                state,
            )?;
            true
        } else {
            false
        };

        Ok(CrossAccountTransferOutcome {
            imported_email_id,
            destination_blob_id,
            path,
            source_removed,
        })
    }

    /// Copy `source_blob_id` into `to_account_id` via `Blob/copy`, falling back
    /// to download and upload when the server refuses `Blob/copy` or reports
    /// the blob in `notCopied`.
    fn copy_or_fallback_blob(
        &self,
        from_account_id: &Id,
        to_account_id: &Id,
        email_id: &Id,
        source_blob_id: &Id,
        source_size: Option<u64>,
    ) -> Result<(Id, BlobTransferPath), Error> {
        let request = BlobCopyRequest::new(
            from_account_id.clone(),
            to_account_id.clone(),
            [source_blob_id.clone()],
        );
        match self.blob_copy_expecting(&request, is_blob_copy_refusal) {
            Ok(response) => {
                if let Some(dest_blob_id) = response
                    .copied
                    .as_ref()
                    .and_then(|copied| copied.get(source_blob_id))
                {
                    return Ok((dest_blob_id.clone(), BlobTransferPath::BlobCopy));
                }
                tracing::debug!(
                    from_account = from_account_id.as_str(),
                    to_account = to_account_id.as_str(),
                    blob_id = source_blob_id.as_str(),
                    not_copied = ?response.not_copied,
                    "Blob/copy did not copy blob, falling back to download and upload"
                );
            }
            Err(err) if is_blob_copy_refusal(&err) => {
                tracing::debug!(
                    from_account = from_account_id.as_str(),
                    to_account = to_account_id.as_str(),
                    blob_id = source_blob_id.as_str(),
                    %err,
                    "Blob/copy refused, falling back to download and upload"
                );
            }
            Err(err) => return Err(err),
        }

        let uploaded_blob_id = self.download_and_upload_blob(
            from_account_id,
            to_account_id,
            email_id,
            source_blob_id,
            source_size,
        )?;
        Ok((uploaded_blob_id, BlobTransferPath::DownloadUploadFallback))
    }

    /// Download `source_blob_id` from `from_account_id` and upload it to
    /// `to_account_id`, checking `maxSizeUpload` before downloading.
    fn download_and_upload_blob(
        &self,
        from_account_id: &Id,
        to_account_id: &Id,
        email_id: &Id,
        source_blob_id: &Id,
        source_size: Option<u64>,
    ) -> Result<Id, Error> {
        if let (Some(limit), Some(size)) = (self.session().max_size_upload(), source_size)
            && size > limit
        {
            return Err(Error::TooLarge { size, limit });
        }

        let ceiling = source_size
            .map(|size| {
                size.saturating_add(DOWNLOAD_SIZE_HEADROOM)
                    .min(MAX_BLOB_BYTES)
            })
            .unwrap_or(MAX_BLOB_BYTES);
        let bytes =
            self.download_blob(from_account_id, source_blob_id, email_id.as_str(), ceiling)?;
        // A response with no `Content-Length` can end early without an error.
        // The caller then destroys the original, so a part is not enough.
        let received = bytes.len() as u64;
        if let Some(size) = source_size
            && received < size
        {
            return Err(Error::Transport(format!(
                "the download of a message ended after {received} of {size} bytes"
            )));
        }
        let uploaded = self.upload_blob(to_account_id, MESSAGE_MEDIA_TYPE, bytes)?;
        Ok(uploaded.blob_id)
    }

    /// Reads the email `email_id` with `properties`, and the `Email` state of
    /// the read. One id is one request, so the state is that of this read.
    fn transfer_source(
        &self,
        account_id: &Id,
        email_id: &Id,
        properties: &[&str],
    ) -> Result<(Option<Email>, State), Error> {
        let response = self.get_chunked(
            &[CAPABILITY_CORE, CAPABILITY_MAIL],
            "Email/get",
            account_id,
            std::slice::from_ref(email_id),
            Some(properties),
            |email: &Email| email.id.as_ref(),
        )?;
        let source = response
            .list
            .into_iter()
            .find(|email| email.id.as_ref() == Some(email_id));
        Ok((source, response.state))
    }

    /// Remove the source email from `from_mailbox_id` when it also lives in
    /// another mailbox, or destroy it from `from_account_id` when
    /// `from_mailbox_id` is its only mailbox (or unspecified).
    ///
    /// `mailboxes` and `state` come from one read of the source. The destroy
    /// of a source in `from_mailbox_id` only carries `ifInState` of that read
    /// (RFC 8620 5.3), so a mailbox that another client adds after the read
    /// keeps the email. On `stateMismatch` this reads again, at most
    /// [`SOURCE_READS`] reads in total; after the last one, it gives the
    /// error and destroys nothing.
    ///
    /// When the server refuses to take the source out of `from_mailbox_id`,
    /// this reads again, and gives the refusal if the mailboxes are the same.
    fn remove_transfer_source(
        &self,
        from_account_id: &Id,
        email_id: &Id,
        from_mailbox_id: Option<&Id>,
        mut mailboxes: BTreeMap<Id, bool>,
        mut state: State,
    ) -> Result<(), Error> {
        let not_found_is_done = |result: Result<(), Error>| match result {
            Err(Error::Set(set_err)) if set_err.error_type == set::NOT_FOUND => Ok(()),
            other => other,
        };
        let Some(from_mb) = from_mailbox_id else {
            return not_found_is_done(self.email_destroy(from_account_id, email_id));
        };
        let mut reads = 1;
        loop {
            // Another client took the source out of the mailbox first.
            if mailboxes.get(from_mb) != Some(&true) {
                return Ok(());
            }
            let unfiled = mailboxes
                .iter()
                .any(|(mb_id, &present)| present && mb_id != from_mb);
            let result = if unfiled {
                let pointer = format!("mailboxIds/{from_mb}");
                self.email_update(from_account_id, email_id, json!({ pointer: Value::Null }))
            } else {
                let request = SetRequest::<Email>::new(from_account_id.clone())
                    .destroy(email_id.clone())
                    .if_in_state(state.clone());
                self.email_set(&request)
                    .and_then(|response| expect_destroyed(&response, email_id))
            };
            match not_found_is_done(result) {
                // A message changed after the read. The source can be in a
                // second mailbox now, so read again.
                Err(error) if error.is_state_mismatch() && reads < SOURCE_READS => {
                    reads += 1;
                    let (source, read_state) =
                        self.transfer_source(from_account_id, email_id, &["id", "mailboxIds"])?;
                    let Some(source) = source else {
                        return Ok(());
                    };
                    mailboxes = source.mailbox_ids.ok_or_else(|| {
                        Error::Protocol(format!("Email/get returned {email_id} without mailboxIds"))
                    })?;
                    state = read_state;
                }
                // The server refuses an update that leaves the source in no
                // mailbox (RFC 8621 Section 4.6). Another client can have
                // taken it out of the other mailbox, so read again.
                Err(Error::Set(refusal)) if unfiled && reads < SOURCE_READS => {
                    reads += 1;
                    let (source, read_state) =
                        self.transfer_source(from_account_id, email_id, &["id", "mailboxIds"])?;
                    let Some(source) = source else {
                        return Ok(());
                    };
                    let now = source.mailbox_ids.ok_or_else(|| {
                        Error::Protocol(format!("Email/get returned {email_id} without mailboxIds"))
                    })?;
                    // The same mailboxes: the refusal has a different cause.
                    if now == mailboxes {
                        return Err(Error::Set(refusal));
                    }
                    mailboxes = now;
                    state = read_state;
                }
                other => return other,
            }
        }
    }
}

/// Whether a `Blob/copy` error is a server refusal that should fall back to
/// download and upload, rather than an auth, cancellation, or transport error.
fn is_blob_copy_refusal(error: &Error) -> bool {
    matches!(error, Error::Method(_) | Error::Set(_))
}
