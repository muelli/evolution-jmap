// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! JMAP Blob Management (RFC 9404): `Blob/get`, `Blob/upload`, and
//! `Blob/lookup`; plus `Blob/copy` (RFC 8620 §5.7).

use jmap_proto::blob::{
    BlobGetRequest, BlobGetResponse, BlobLookupRequest, BlobLookupResponse, BlobUploadRequest,
    BlobUploadResponse,
};
use jmap_proto::methods::{BlobCopyRequest, BlobCopyResponse};
use jmap_proto::session::{CAPABILITY_BLOB, CAPABILITY_CORE};

use crate::client::Client;
use crate::error::Error;

const USING: &[&str] = &[CAPABILITY_CORE, CAPABILITY_BLOB];

impl Client {
    /// Retrieve blob data and metadata (`Blob/get`, RFC 9404 §2.1).
    pub fn blob_get(&self, request: &BlobGetRequest) -> Result<BlobGetResponse, Error> {
        let arguments = self.single_call(USING, "Blob/get", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Upload one or more blobs (`Blob/upload`, RFC 9404 §2.2).
    pub fn blob_upload(&self, request: &BlobUploadRequest) -> Result<BlobUploadResponse, Error> {
        let arguments = self.single_call(USING, "Blob/upload", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Discover which objects reference a blob (`Blob/lookup`, RFC 9404 §2.3).
    pub fn blob_lookup(&self, request: &BlobLookupRequest) -> Result<BlobLookupResponse, Error> {
        let arguments = self.single_call(USING, "Blob/lookup", request)?;
        Ok(serde_json::from_value(arguments)?)
    }

    /// Copy blobs from one account to another (`Blob/copy`, RFC 8620 §6.3).
    ///
    /// RFC 8620 defines `Blob/copy` under `urn:ietf:params:jmap:core`, but
    /// Stalwart requires `urn:ietf:params:jmap:blob` in `using` as well.
    /// Include `CAPABILITY_BLOB` when the server advertises it, and send only
    /// `CAPABILITY_CORE` otherwise.
    pub fn blob_copy(&self, request: &BlobCopyRequest) -> Result<BlobCopyResponse, Error> {
        self.blob_copy_expecting(request, |_| false)
    }

    /// Copy blobs like [`Self::blob_copy`], logging errors matched by
    /// `extra_handled` at DEBUG when the caller handles them.
    pub(crate) fn blob_copy_expecting(
        &self,
        request: &BlobCopyRequest,
        extra_handled: impl FnOnce(&Error) -> bool,
    ) -> Result<BlobCopyResponse, Error> {
        let using: &[&str] = if self.session().capabilities.contains_key(CAPABILITY_BLOB) {
            USING
        } else {
            &[CAPABILITY_CORE]
        };
        let arguments = self.single_call_expecting(using, "Blob/copy", request, extra_handled)?;
        Ok(serde_json::from_value(arguments)?)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use jmap_proto::methods::BlobCopyRequest;
    use jmap_proto::session::{CAPABILITY_BLOB, CAPABILITY_CORE};
    use serde_json::json;

    use crate::client::{Client, Credentials};
    use crate::transport::{HttpMethod, HttpRequest, HttpResponse, Transport, TransportError};

    struct RecordingTransport {
        session: serde_json::Value,
        api_bodies: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    impl Transport for RecordingTransport {
        fn execute(&self, req: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            if req.method == HttpMethod::Get {
                return Ok(HttpResponse {
                    status: 200,
                    content_type: Some("application/json".to_owned()),
                    body: self.session.to_string().into_bytes(),
                    final_url: req.url.to_owned(),
                });
            }
            let body: serde_json::Value =
                serde_json::from_slice(req.body.unwrap_or_default()).expect("valid JSON request");
            self.api_bodies.lock().unwrap().push(body);
            let response = json!({
                "sessionState": "s1",
                "methodResponses": [[
                    "Blob/copy",
                    {
                        "fromAccountId": "a1",
                        "accountId": "a2",
                        "copied": { "b1": "b2" }
                    },
                    "c0"
                ]]
            });
            Ok(HttpResponse {
                status: 200,
                content_type: Some("application/json".to_owned()),
                body: response.to_string().into_bytes(),
                final_url: req.url.to_owned(),
            })
        }
    }

    fn test_session(with_blob_capability: bool) -> serde_json::Value {
        let mut capabilities = serde_json::Map::new();
        capabilities.insert(
            CAPABILITY_CORE.to_owned(),
            json!({
                "maxSizeUpload": 50000000,
                "maxConcurrentUpload": 4,
                "maxSizeRequest": 10000000,
                "maxConcurrentRequests": 4,
                "maxCallsInRequest": 16,
                "maxObjectsInGet": 500,
                "maxObjectsInSet": 500,
                "collationAlgorithms": ["i;ascii-numeric"]
            }),
        );
        if with_blob_capability {
            capabilities.insert(CAPABILITY_BLOB.to_owned(), json!({}));
        }
        json!({
            "capabilities": capabilities,
            "accounts": {
                "a1": { "name": "own", "isPersonal": true, "isReadOnly": false, "accountCapabilities": {} },
                "a2": { "name": "shared", "isPersonal": false, "isReadOnly": false, "accountCapabilities": {} }
            },
            "primaryAccounts": { "urn:ietf:params:jmap:core": "a1" },
            "username": "own",
            "apiUrl": "https://example.test/api",
            "downloadUrl": "https://example.test/download/{accountId}/{blobId}/{name}?type={type}",
            "uploadUrl": "https://example.test/upload/{accountId}",
            "eventSourceUrl": "https://example.test/events",
            "state": "s1"
        })
    }

    #[test]
    fn blob_copy_uses_only_core_when_blob_capability_is_absent() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let client = Client::builder()
            .transport(RecordingTransport {
                session: test_session(false),
                api_bodies: Arc::clone(&bodies),
            })
            .connect("https://example.test", Credentials::none())
            .expect("connect");

        let response = client
            .blob_copy(&BlobCopyRequest::new("a1", "a2", ["b1"]))
            .expect("blob_copy");
        assert_eq!(
            response
                .copied
                .as_ref()
                .and_then(|map| map.get(&jmap_proto::Id::new("b1")))
                .map(|id| id.as_str()),
            Some("b2")
        );

        let recorded = bodies.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0]["using"], json!([CAPABILITY_CORE]));
    }

    #[test]
    fn blob_copy_includes_blob_capability_when_advertised() {
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let client = Client::builder()
            .transport(RecordingTransport {
                session: test_session(true),
                api_bodies: Arc::clone(&bodies),
            })
            .connect("https://example.test", Credentials::none())
            .expect("connect");

        client
            .blob_copy(&BlobCopyRequest::new("a1", "a2", ["b1"]))
            .expect("blob_copy");

        let recorded = bodies.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(
            recorded[0]["using"],
            json!([CAPABILITY_CORE, CAPABILITY_BLOB])
        );
    }
}
