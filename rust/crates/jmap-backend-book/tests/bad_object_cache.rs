// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The EDS cache keeps the copy of a card while the server gives bad answers
//! about it, and gets the new version after the server recovers.

mod common;
#[path = "../../jmap-book-sync/tests/common/spoil.rs"]
mod spoil;

use common::{Fixture, live::LiveBookBackend};
use jmap_backend_book::backend::JmapBookBackend;
use jmap_book_sync::BookSync;
use serde_json::{Value, json};
use spoil::{Spoil, spoiled_client};

#[test]
fn a_cached_contact_survives_bad_answers_of_different_kinds() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Ada", "ada@example.org");
    let backend = LiveBookBackend::new(&fixture.server, &fixture.ours);
    backend.refresh();
    let before = backend.cached_contact_vcard(id.as_str());
    let rename = |name: &str| {
        fixture
            .client()
            .contact_update(&fixture.account_id, &id, json!({"name/full": name}))
            .unwrap();
    };
    let spoil = Spoil::default();
    let sync = BookSync::new(
        spoiled_client(fixture.server.origin(), &spoil),
        fixture.account_id.clone(),
        fixture.ours.clone(),
    );

    // A full listing, because the server does not know the state.
    spoil.set(id.as_str(), "uid", json!(7));
    rename("Ada New");
    // SAFETY: `backend` owns the live instance, and the tag is a C string.
    unsafe {
        (*backend.raw.cast::<JmapBookBackend>()).store_connection(sync);
        eds_sys::e_book_meta_backend_set_sync_tag(backend.raw, c"expired".as_ptr());
    }
    backend.refresh();
    let asked = spoil.take_asked();
    assert!(
        asked.iter().any(|ids| ids.contains(&id.to_string())),
        "{asked:?}"
    );
    assert_eq!(backend.cached_contact_vcard(id.as_str()), before);
    spoil.clear();
    backend.refresh();
    assert!(
        backend
            .cached_contact_vcard(id.as_str())
            .contains("Ada New")
    );

    // Deltas. The second and third bad answers come to the retry.
    rename("Ada Back");
    for (property, value) in [
        ("uid", json!(7)),
        ("addressBookIds", Value::Null),
        ("id", Value::Null),
    ] {
        spoil.set(id.as_str(), property, value);
        backend.refresh();
        assert!(
            backend
                .try_cached_contact_vcard(id.as_str())
                .is_some_and(|vcard| vcard.contains("Ada New")),
            "after a bad {property}: {:?}",
            backend.cached_contacts()
        );
    }
    spoil.clear();
    backend.refresh();
    assert!(
        backend
            .cached_contact_vcard(id.as_str())
            .contains("Ada Back")
    );
}
