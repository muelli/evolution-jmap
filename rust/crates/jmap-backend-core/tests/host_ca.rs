// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The CAs of the host reach a Flatpak through a PKCS #11 module. This test
//! gives GnuTLS such a module with a trust store of its own. The environment
//! selects the module, so this file holds one test only.

#[path = "../../jmap-client/tests/common/tls_front.rs"]
#[allow(dead_code)]
mod tls_front;

use std::fs;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// The trust module of p11-kit has the path of its store built in.
const STORE: &[u8] = b"/etc/ssl/certs/ca-certificates.crt";

/// A CA that is trusted for `emailProtection` only (`openssl x509 -addtrust`).
const MAIL_ONLY_CA: &str = "\
-----BEGIN TRUSTED CERTIFICATE-----
MIIBhjCCASugAwIBAgIUPvk+sg96Pd1jgcyZI528jQDnuJYwCgYIKoZIzj0EAwIw
FzEVMBMGA1UEAwwMTWFpbCBvbmx5IENBMCAXDTI2MTIyODE2MDgxNloYDzIxMjYx
MjA0MTYwODE2WjAXMRUwEwYDVQQDDAxNYWlsIG9ubHkgQ0EwWTATBgcqhkjOPQIB
BggqhkjOPQMBBwNCAATJvNoa6aFESwfF/gNvKwO4oe4njjWM2wDwCreInkUPUxpW
jgAwyBzmG+E44XGfYeLEXFpp7ahp5zuvfkzLBe79o1MwUTAdBgNVHQ4EFgQUzrsk
ePtwU3tgtWStzW8gEzYw9EIwHwYDVR0jBBgwFoAUzrskePtwU3tgtWStzW8gEzYw
9EIwDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQDAgNJADBGAiEAnkHlzEH7cuij
0lqWB8uDnHKX5oCMXDY6fT8mC4GHA9sCIQDHz9c8ZVUsxjaZ7STk7q2X5MKIU0sn
8o1/O0BD5k+8cTAMMAoGCCsGAQUFBwME
-----END TRUSTED CERTIFICATE-----
";

/// A CA of the distribution that the administrator of the host blocked.
const BLOCKED_CA: &str = "\
-----BEGIN CERTIFICATE-----
MIIBgjCCASegAwIBAgIUaUjluXDNCnm1DT3sPt+g5ft1JPkwCgYIKoZIzj0EAwIw
FTETMBEGA1UEAwwKQmxvY2tlZCBDQTAgFw0yNjEyMjgxNjA5MDVaGA8yMTI2MTIw
NDE2MDkwNVowFTETMBEGA1UEAwwKQmxvY2tlZCBDQTBZMBMGByqGSM49AgEGCCqG
SM49AwEHA0IABOYVAIhZRvrqYnj+X9Cp66lx2OSmSpksR1X8qOSoH/IAIgfj2TRS
GkFNmF+q0e5tG2vXwj92j8XFrBQMTk4iYL+jUzBRMB0GA1UdDgQWBBQnsEK0RQrF
XBFEdUnfwlNqSWSrFDAfBgNVHSMEGDAWgBQnsEK0RQrFXBFEdUnfwlNqSWSrFDAP
BgNVHRMBAf8EBTADAQH/MAoGCCqGSM49BAMCA0kAMEYCIQD38BBvE3i27Qs7RYop
ni1iES34cFj105fxE0bzJlM1mQIhAN4eFNZSpVLgBkOvkfqC+x5HKdXuwyEPBpRd
IjrG/H1E
-----END CERTIFICATE-----
";

/// The user that the test becomes when it starts as root.
const NOBODY: libc::uid_t = 65534;

/// The command that runs the module in another process, as Flatpak does.
const REMOTE: &str = "/usr/bin/p11-kit remote";

#[test]
fn only_the_cas_of_the_host_for_servers_are_found() {
    let installed = format!(
        "/usr/lib/{}-linux-gnu/pkcs11/p11-kit-trust.so",
        std::env::consts::ARCH
    );
    let Ok(mut module) = fs::read(&installed) else {
        eprintln!("skipping: {installed} is not installed (package p11-kit-modules)");
        return;
    };
    let Some(at) = module.windows(STORE.len()).position(|part| part == STORE) else {
        eprintln!("skipping: the trust module has another store than on Ubuntu");
        return;
    };

    // p11-kit ignores XDG_CONFIG_HOME for root, for example in a container.
    // SAFETY: plain system calls. Nothing in this process needs root after this point.
    unsafe {
        if libc::geteuid() == 0 {
            assert_eq!(libc::setuid(NOBODY), 0);
        }
    }

    // The new path must fit into the place of the old one.
    let root = format!("/tmp/jmap-ca-{}", std::process::id());
    let root = Path::new(&root);
    let store = root.join("ca");
    let anchors = store.join("anchors");
    let config = root.join("pkcs11/modules");
    fs::create_dir_all(&anchors).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(store.join("blocklist")).unwrap();
    let mut path = store.to_str().unwrap().as_bytes().to_vec();
    assert!(path.len() <= STORE.len());
    path.resize(STORE.len(), b'/');
    module[at..at + STORE.len()].copy_from_slice(&path);
    let copy = root.join("trust.so");
    fs::write(&copy, module).unwrap();

    let private_ca = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        STANDARD.encode(tls_front::CA)
    );
    fs::write(anchors.join("private.pem"), private_ca).unwrap();
    fs::write(anchors.join("mail.pem"), MAIL_ONLY_CA).unwrap();
    fs::write(anchors.join("blocked.pem"), BLOCKED_CA).unwrap();
    fs::write(store.join("blocklist/blocked.pem"), BLOCKED_CA).unwrap();
    fs::write(
        config.join("host.module"),
        format!("remote: |{REMOTE} {}\ntrust-policy: yes\n", copy.display()),
    )
    .unwrap();
    // The CAs of this computer stay out.
    fs::write(config.join("p11-kit-trust.module"), "enable-in: nothing\n").unwrap();

    // SAFETY: no other thread runs yet, because this is the only test of this file.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", root) };
    let found = jmap_backend_core::gnutls_trust::host_cas();
    let _ = fs::remove_dir_all(root);

    assert_eq!(found.expect("GnuTLS reads the CAs"), [tls_front::CA]);
}
