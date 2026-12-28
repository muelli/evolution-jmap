// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The certificate authorities (CAs) that the plugin trusts.
//!
//! These are the CAs that are installed on the system, as for the IMAP and
//! CalDAV accounts of Evolution. So a server with a certificate from a
//! private CA works when the administrator installed that CA.
//!
//! In a Flatpak sandbox, the certificate files are those of the runtime.
//! There, GnuTLS gives the CAs of the host.

use std::sync::OnceLock;
use std::time::Duration;

use jmap_client::RootCertificates;
use jmap_client::transport::UreqTransport;
use rustls_native_certs::CertificateResult;

/// The CAs that are installed on the system. The process reads them once.
pub fn system_roots() -> RootCertificates {
    static ROOTS: OnceLock<RootCertificates> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            select_roots(
                crate::flatpak::is_sandbox(),
                crate::gnutls_trust::host_cas,
                rustls_native_certs::load_native_certs,
            )
        })
        .clone()
}

/// An HTTP transport that trusts [`system_roots`], for a request without a client.
pub fn transport(timeout: Duration) -> UreqTransport {
    UreqTransport::with_timeouts_and_roots(timeout, timeout, timeout, &system_roots())
}

/// In a sandbox, asks `host` first. Uses `files` when `host` has no CA.
fn select_roots(
    sandbox: bool,
    host: impl FnOnce() -> Result<Vec<Vec<u8>>, String>,
    files: impl FnOnce() -> CertificateResult,
) -> RootCertificates {
    if sandbox {
        match host() {
            Ok(certificates) if !certificates.is_empty() => {
                tracing::debug!(count = certificates.len(), "trusting the CAs of the host");
                return RootCertificates::from_der(certificates);
            }
            Ok(_) => tracing::warn!("found no CAs of the host, using those of the sandbox"),
            Err(error) => tracing::warn!(
                %error,
                "could not read the CAs of the host, using those of the sandbox"
            ),
        }
    }
    roots_from(files())
}

/// Uses the built-in list when the system has no CA certificates at all.
fn roots_from(found: CertificateResult) -> RootCertificates {
    for error in &found.errors {
        tracing::warn!(%error, "could not read a CA certificate of the system");
    }
    if found.certs.is_empty() {
        tracing::warn!("found no CA certificates on the system, using the built-in list");
        return RootCertificates::default();
    }
    tracing::debug!(
        count = found.certs.len(),
        "trusting the CA certificates of the system"
    );
    RootCertificates::from_der(found.certs.iter().map(AsRef::<[u8]>::as_ref))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One certificate in the files, `host` on the host.
    fn selected(sandbox: bool, host: Result<Vec<Vec<u8>>, String>) -> String {
        let files = || {
            let mut found = CertificateResult::default();
            found.certs.push(vec![0x30].into());
            found
        };
        format!("{:?}", select_roots(sandbox, || host, files))
    }

    #[test]
    fn a_sandbox_trusts_the_cas_of_the_host() {
        let host = Ok(vec![vec![0x30], vec![0x31]]);
        assert_eq!(selected(true, host), "RootCertificates(2 given)");
    }

    #[test]
    fn a_sandbox_without_cas_of_the_host_uses_the_files() {
        assert_eq!(selected(true, Ok(vec![])), "RootCertificates(1 given)");
        assert_eq!(
            selected(true, Err("no".into())),
            "RootCertificates(1 given)"
        );
    }

    #[test]
    fn outside_a_sandbox_the_files_count() {
        let host = Ok(vec![vec![0x30], vec![0x31]]);
        assert_eq!(selected(false, host), "RootCertificates(1 given)");
    }

    #[test]
    fn no_certificate_on_the_system_means_the_built_in_list() {
        let roots = roots_from(CertificateResult::default());
        assert_eq!(format!("{roots:?}"), "RootCertificates(built-in)");
    }
}
