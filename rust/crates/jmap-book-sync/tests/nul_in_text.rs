// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! EDS keeps C strings, so a NUL in a text reaches Evolution as U+FFFD. A save
//! that does not change this text keeps the text of the server.

mod common;

use common::Fixture;
use serde_json::json;

#[test]
fn a_new_nickname_keeps_a_note_and_a_title_that_hold_a_nul() {
    let fixture = Fixture::start();
    let id = fixture.seed(&fixture.ours, "Vera", "vera@example.com");
    fixture.patch(
        &id,
        json!({
            "notes": {"n1": {"@type": "Note", "note": "met at\0FOSDEM"}},
            "titles": {"t1": {"@type": "Title", "name": "Head\u{0}of sales"}},
        }),
    );
    let vcard = fixture.sync().load_contact(id.as_str()).unwrap().vcard;
    assert!(vcard.contains("met at\u{fffd}FOSDEM"), "{vcard}");
    let before = fixture.card(&id);

    let edited = vcard.replace("END:VCARD", "NICKNAME:Vee\r\nEND:VCARD");
    fixture
        .sync()
        .save_contact(&edited, Some(id.as_str()))
        .unwrap();

    let after = fixture.card(&id);
    assert!(after.nicknames.is_some());
    assert_eq!(after.notes, before.notes);
    assert_eq!(after.titles, before.titles);
}
