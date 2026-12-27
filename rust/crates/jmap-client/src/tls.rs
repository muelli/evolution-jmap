// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The certificate authorities that a connection trusts.

use std::sync::Arc;
#[cfg(feature = "rustls")]
use std::sync::OnceLock;

#[cfg(feature = "rustls")]
use rustls::{ClientConfig, RootCertStore};

/// The certificate authorities that a client trusts.
///
/// The default is the list of Mozilla that is built into this crate. Use
/// [`from_der`](Self::from_der) to trust other authorities instead, for
/// example those that are installed on the system. A clone shares the list.
#[derive(Clone, Default)]
pub struct RootCertificates {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    /// `None` is the built-in list.
    certificates: Option<Vec<Vec<u8>>>,
    #[cfg(feature = "rustls")]
    config: OnceLock<Arc<ClientConfig>>,
}

impl RootCertificates {
    /// Trusts only `certificates`, each in DER form.
    ///
    /// A certificate that does not parse is ignored. If none is left, each
    /// `https` connection fails.
    pub fn from_der(certificates: impl IntoIterator<Item = impl Into<Vec<u8>>>) -> Self {
        Self {
            inner: Arc::new(Inner {
                certificates: Some(certificates.into_iter().map(Into::into).collect()),
                ..Inner::default()
            }),
        }
    }

    /// The certificates, or `None` for the built-in list.
    #[cfg(feature = "transport-ureq")]
    pub(crate) fn certificates(&self) -> Option<&[Vec<u8>]> {
        self.inner.certificates.as_deref()
    }

    /// The rustls configuration of the EventSource and WebSocket connections.
    #[cfg(feature = "rustls")]
    pub(crate) fn client_config(&self) -> Arc<ClientConfig> {
        let config = self.inner.config.get_or_init(|| {
            let mut roots = RootCertStore::empty();
            match &self.inner.certificates {
                Some(certificates) => {
                    roots.add_parsable_certificates(
                        certificates.iter().map(|der| der.as_slice().into()),
                    );
                }
                None => roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            }
            Arc::new(
                crate::tls_client_config_builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            )
        });
        Arc::clone(config)
    }
}

impl std::fmt::Debug for RootCertificates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner.certificates {
            Some(certificates) => write!(f, "RootCertificates({} given)", certificates.len()),
            None => f.write_str("RootCertificates(built-in)"),
        }
    }
}
