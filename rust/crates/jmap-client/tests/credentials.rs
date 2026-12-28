// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `Debug` output of a credential type must not show a secret. A log
//! line or a panic message can contain this output.

use jmap_blocking::Credentials;

const PASSWORD: &str = "pw-7c1e9a54-secret";
const ACCESS: &str = "at-0b3d22f1-secret";

#[test]
fn basic_credentials_debug_shows_the_user_but_not_the_password() {
    let shown = format!("{:?}", Credentials::basic("vera@example.com", PASSWORD));
    assert!(!shown.contains(PASSWORD), "{shown}");
    assert!(shown.contains("vera@example.com"), "{shown}");
    let pretty = format!("{:#?}", Credentials::basic("vera@example.com", PASSWORD));
    assert!(!pretty.contains(PASSWORD), "{pretty}");
}

#[test]
fn bearer_credentials_debug_does_not_show_the_token() {
    let shown = format!("{:?}", Credentials::Bearer(ACCESS.to_owned()));
    assert!(!shown.contains(ACCESS), "{shown}");
    assert!(shown.contains("Bearer"), "{shown}");
}

#[test]
fn no_credentials_debug_is_unchanged() {
    assert_eq!(format!("{:?}", Credentials::none()), "None");
}
