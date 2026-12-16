// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card with custom labels opens and closes in Evolution with no write.
//! The labels cross as Apple `X-ABLabel` groups and read back unchanged.

use jmap_book_sync::patch::diff;
use jmap_vcard::{card_to_vcard, vcard_to_card};
use serde_json::json;

#[test]
fn opening_and_closing_a_card_with_labels_writes_nothing() {
    let card = serde_json::from_value(json!({
        "@type": "Card",
        "version": "1.0",
        "id": "c1",
        "uid": "urn:uuid:labels-round-trip",
        "name": {"full": "Label Keeper"},
        "emails": {
            "e1": {"address": "keeper@uni.example", "label": "Uni"},
            "e2": {"address": "keeper@work.example", "contexts": {"work": true}, "label": "Chess Club"},
            "e3": {"address": "keeper@typed.example", "label": "Work"},
        },
        "phones": {"p1": {"number": "+41 44 000 00 00", "label": "Holiday Flat"}},
        "addresses": {
            "a1": {"components": [{"kind": "locality", "value": "Basel"}], "label": "Summer House"},
        },
        "links": {"l1": {"uri": "https://keeper.example/", "label": "Portfolio"}},
        "onlineServices": {"s1": {"service": "Jabber", "user": "keeper@chat.example", "label": "Chat Server"}},
        "anniversaries": {
            "y1": {"kind": "wedding", "date": {"@type": "PartialDate", "year": 2010, "month": 5, "day": 4}},
            "y2": {
                "kind": "wedding",
                "date": {"@type": "PartialDate", "year": 2019, "month": 6, "day": 1},
                "evolution-jmap.org:label": "Graduation",
            },
        },
    }))
    .expect("card");

    let written = card_to_vcard(&card);
    let read_back = vcard_to_card(&written).expect("parse written card");
    let patch = diff(&card, &read_back);
    assert!(patch.is_empty(), "patch {patch:?} for:\n{written}");
    assert!(written.contains(".X-ABDATE;"), "{written}");
    assert!(!written.contains("X-ABLabel:Work"), "{written}");
}
