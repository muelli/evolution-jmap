// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify shared-account name spoofing flags on standalone `jmap-mockd`.

mod common;

use common::Mockd;

#[test]
fn hostile_flag_makes_shared_account_name_match_username() {
    let mockd = Mockd::spawn(&["--shared-account-name-copies-user"]);

    let (status, _, body) = mockd.request("GET", "/.well-known/jmap", b"");

    assert!(status.contains("200"), "{status}");
    let session: serde_json::Value = serde_json::from_str(&body).expect("a session JSON body");
    assert_eq!(session["accounts"]["A2"]["isPersonal"], false);
    assert_eq!(session["accounts"]["A2"]["name"], session["username"]);
}
