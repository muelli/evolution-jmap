// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests that the identities of the server reach the alias list of a real
// `[Mail Identity]` source, and that EDS reads that list as Evolution does.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_MAIL_IDENTITY, E_SOURCE_EXTENSION_MAIL_SUBMISSION,
    E_SOURCE_EXTENSION_MAIL_TRANSPORT, ESourceMailIdentity, e_source_backend_set_backend_name,
    e_source_get_extension, e_source_mail_identity_dup_aliases,
    e_source_mail_identity_get_aliases_as_hash_table, e_source_mail_identity_get_type,
    e_source_mail_identity_set_address, e_source_mail_identity_set_aliases,
    e_source_mail_submission_get_type, e_source_mail_submission_set_transport_uid,
    e_source_mail_transport_get_type, e_source_to_string,
};
use glib_sys::{
    GHashTableIter, g_hash_table_destroy, g_hash_table_iter_init, g_hash_table_iter_next,
};
use jmap_backend_collection::aliases::sync_aliases;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::source::OwnedSource;
use jmap_proto::mail::Identity;

const OWN: &str = "vera@example.com";

/// The identity and the transport of one mail account.
struct Mail {
    identity: OwnedSource,
    transport: OwnedSource,
}

impl Mail {
    fn new(backend: &CStr) -> Self {
        let mail = Self {
            identity: OwnedSource::new("mail-identity"),
            transport: OwnedSource::new("mail-transport"),
        };
        // SAFETY: live sources, registered extension types, and setters that
        // copy their NUL-terminated strings.
        unsafe {
            e_source_mail_identity_get_type();
            e_source_mail_submission_get_type();
            e_source_mail_transport_get_type();
            let transport = e_source_get_extension(
                mail.transport.as_ptr(),
                E_SOURCE_EXTENSION_MAIL_TRANSPORT.as_ptr(),
            );
            e_source_backend_set_backend_name(transport.cast(), backend.as_ptr());
            let submission = e_source_get_extension(
                mail.identity.as_ptr(),
                E_SOURCE_EXTENSION_MAIL_SUBMISSION.as_ptr(),
            );
            e_source_mail_submission_set_transport_uid(
                submission.cast(),
                c"mail-transport".as_ptr(),
            );
        }
        mail.set_address(OWN);
        mail
    }

    fn extension(&self) -> *mut ESourceMailIdentity {
        // SAFETY: a live source, which owns the extension.
        unsafe {
            e_source_get_extension(
                self.identity.as_ptr(),
                E_SOURCE_EXTENSION_MAIL_IDENTITY.as_ptr(),
            )
        }
        .cast()
    }

    fn set_address(&self, address: &str) {
        let address = CString::new(address).unwrap();
        // SAFETY: a live extension, and the setter copies the string.
        unsafe { e_source_mail_identity_set_address(self.extension(), address.as_ptr()) };
    }

    fn set_aliases(&self, aliases: &str) {
        let aliases = CString::new(aliases).unwrap();
        // SAFETY: as above.
        unsafe { e_source_mail_identity_set_aliases(self.extension(), aliases.as_ptr()) };
    }

    fn aliases(&self) -> Option<String> {
        // SAFETY: a live extension. The result is `(transfer full)`.
        unsafe { take_string(e_source_mail_identity_dup_aliases(self.extension())) }
    }

    /// The aliases as the composer of Evolution reads them: address to name.
    fn parsed(&self) -> BTreeMap<String, String> {
        let mut parsed = BTreeMap::new();
        // SAFETY: a live extension. The table is `(transfer full)`, with
        // strings for keys and values, and the iterator ends before the table.
        unsafe {
            let table = e_source_mail_identity_get_aliases_as_hash_table(self.extension());
            if table.is_null() {
                return parsed;
            }
            let mut iter: GHashTableIter = std::mem::zeroed();
            g_hash_table_iter_init(&mut iter, table);
            let (mut address, mut name) = (ptr::null_mut(), ptr::null_mut());
            while g_hash_table_iter_next(&mut iter, &mut address, &mut name) != 0 {
                parsed.insert(
                    read_string(address.cast_const().cast()).unwrap(),
                    read_string(name.cast_const().cast()).unwrap_or_default(),
                );
            }
            g_hash_table_destroy(table);
        }
        parsed
    }

    fn sync(&self, identities: &[(&str, &str)]) -> usize {
        let identities: Vec<Identity> = identities
            .iter()
            .map(|(name, email)| Identity::new(*name, *email))
            .collect();
        // SAFETY: live sources.
        unsafe {
            sync_aliases(
                &[self.identity.as_ptr(), self.transport.as_ptr()],
                &identities,
            )
        }
    }
}

fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(address, name)| ((*address).to_owned(), (*name).to_owned()))
        .collect()
}

#[test]
fn the_identities_of_the_server_become_aliases_with_their_names() {
    let mail = Mail::new(c"jmap");
    let server = [
        ("Vera", OWN),
        ("Sales, North", "sales@example.com"),
        ("Jürgen", "jw@example.com"),
        ("", "plain@example.com"),
    ];
    assert_eq!(mail.sync(&server), 1);
    assert_eq!(
        mail.parsed(),
        map(&[
            ("sales@example.com", "Sales, North"),
            ("jw@example.com", "Jürgen"),
            ("plain@example.com", ""),
        ])
    );
    // SAFETY: a live source. The result is `(transfer full)`.
    let file = unsafe { take_string(e_source_to_string(mail.identity.as_ptr(), ptr::null_mut())) };
    let file = file.unwrap();
    let line = |key: &str| file.lines().find_map(|line| line.strip_prefix(key));
    assert!(file.contains("[JMAP Aliases]\nAdded="), "{file}");
    assert_eq!(line("Added="), line("Aliases="), "{file}");
    assert_eq!(mail.sync(&server), 0, "a second run wrote the source again");
}

/// The server has the domain in ASCII, and the user wrote it as it reads.
#[test]
fn the_own_address_with_an_internationalised_domain_is_no_alias() {
    let mail = Mail::new(c"jmap");
    mail.set_address("vera@m\u{fc}nchen.example");
    assert_eq!(mail.sync(&[("Vera", "vera@xn--mnchen-3ya.example")]), 0);
    assert_eq!(mail.aliases(), None);
}

#[test]
fn an_alias_that_the_user_wrote_with_an_internationalised_domain_is_not_added_again() {
    let mail = Mail::new(c"jmap");
    mail.set_aliases("info@b\u{fc}cher.example");
    let server = [("Vera", OWN), ("Info", "info@xn--bcher-kva.example")];
    assert_eq!(mail.sync(&server), 0);
    assert_eq!(mail.parsed(), map(&[("info@b\u{fc}cher.example", "")]));
}

#[test]
fn only_an_alias_that_the_server_gave_goes_away() {
    let mail = Mail::new(c"jmap");
    mail.set_aliases("Mine <mine@example.org>, bare@example.org");
    mail.sync(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    assert_eq!(mail.parsed().len(), 3);

    assert_eq!(mail.sync(&[("Vera", OWN)]), 1);
    assert_eq!(
        mail.parsed(),
        map(&[("mine@example.org", "Mine"), ("bare@example.org", "")])
    );
}

#[test]
fn an_alias_that_the_user_adds_again_stays_when_the_server_drops_it() {
    let mail = Mail::new(c"jmap");
    let server = [("Vera", OWN), ("Sales", "sales@example.com")];
    mail.sync(&server);
    mail.set_aliases("");
    mail.sync(&server);
    mail.set_aliases("My sales <sales@example.com>");
    mail.sync(&[("Vera", OWN)]);
    assert_eq!(mail.parsed(), map(&[("sales@example.com", "My sales")]));
}

#[test]
fn an_address_that_evolution_reads_differently_is_no_alias() {
    for address in [
        "a@x..com",
        "a@x[.com",
        "a@x\\.com",
        "a..b@x.com",
        ".a@x.com",
        "a@@x.com",
    ] {
        let mail = Mail::new(c"jmap");
        mail.sync(&[
            ("Vera", OWN),
            ("Bad", address),
            ("Sales", "sales@example.com"),
        ]);
        assert_eq!(
            mail.parsed(),
            map(&[("sales@example.com", "Sales")]),
            "{address}"
        );
    }
}

#[test]
fn an_alias_with_an_unusual_name_goes_when_the_server_drops_it() {
    let long = "Sales ".repeat(40);
    for name in [
        "\"Sales\"",
        "Sales \\ North",
        "sales@example.com",
        "Sales <north>",
        "Sales, North; South:",
        "=?utf-8?q?Sales?=",
        "Sales  (North)",
        "Jürgen \u{1f600}",
        long.as_str(),
    ] {
        let mail = Mail::new(c"jmap");
        let server = [("Vera", OWN), (name, "sales@example.com")];
        mail.sync(&server);
        assert_eq!(mail.parsed().len(), 1, "{name}");
        assert_eq!(mail.sync(&server), 0, "{name}");
        mail.sync(&[("Vera", OWN)]);
        assert!(mail.parsed().is_empty(), "{name}");
    }
}

#[test]
fn the_last_alias_leaves_an_unset_list() {
    let mail = Mail::new(c"jmap");
    mail.sync(&[("Vera", OWN), ("Sales", "sales@example.com")]);
    mail.sync(&[("Vera", OWN)]);
    assert_eq!(mail.aliases(), None);
}

#[test]
fn an_alias_that_the_user_deleted_stays_deleted() {
    let mail = Mail::new(c"jmap");
    let server = [("Vera", OWN), ("Sales", "sales@example.com")];
    mail.sync(&server);
    mail.set_aliases("");
    assert_eq!(mail.sync(&server), 0);
    assert!(mail.parsed().is_empty());
}

#[test]
fn an_identity_that_sends_through_another_server_stays_as_it_is() {
    let mail = Mail::new(c"smtp");
    assert_eq!(
        mail.sync(&[("Vera", OWN), ("Sales", "sales@example.com")]),
        0
    );
    assert_eq!(mail.aliases(), None);
}

#[test]
fn an_identity_without_an_address_gets_no_alias() {
    let mail = Mail::new(c"jmap");
    mail.set_address("");
    assert_eq!(mail.sync(&[("Vera", OWN)]), 0);
    assert_eq!(mail.aliases(), None);
}
