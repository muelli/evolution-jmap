<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# jmap-vcard

Converts JMAP contacts to vCard and back.

[JMAP](https://jmap.io/) servers such as Fastmail, Stalwart, and Cyrus IMAP give
contacts as JSContact (RFC 9553). Most address books, and the `.vcf` files that
they exchange, use vCard. This crate converts between the two. The contacts are
the `ContactCard` type of [jmap-proto](https://crates.io/crates/jmap-proto).

## What you can use it for

- Show the contacts of a JMAP server in a program that reads vCard.
- Import and export `.vcf` files.
- Connect CardDAV and JMAP.

The evolution-jmap plugin for GNOME Evolution uses this crate for all address
books.

## What it does

- Writes vCard 3.0. Reads vCard 2.1, 3.0, and 4.0.
- **Contacts**: names, nicknames, email addresses, phones, postal addresses,
  organisations, titles, notes, links, birthdays and anniversaries, relations,
  tags, photos, and keys.
- **Messaging**: Jabber, Matrix, SIP, and other services.
- **Contact lists**: JSContact groups with their members.
- **Labels of Apple Contacts** (`X-ABLabel`).
- **Hostile input**: no `unsafe` code and fuzz tests. The tests also read exports
  of Google Contacts, Outlook, iCloud, Thunderbird, Nextcloud, and others.

## What it does not do

- It does not write vCard 4.0.
- It reads only the first vCard of a text. Split a file with more than one first.
- It has no network code. Use a JMAP client such as
  [jmap-blocking](https://crates.io/crates/jmap-blocking).

## Example: read and write vCard

```rust
use jmap_vcard::{card_to_vcard, vcard_to_card};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c1\r\nFN:Ada Lovelace\r\n\
        N:Lovelace;Ada;;;\r\nEMAIL;TYPE=WORK:ada@example.org\r\nEND:VCARD\r\n";

    let mut card = vcard_to_card(text)?;
    let emails = card.emails.as_mut().expect("an email address");
    let email = emails.values_mut().next().expect("an email address");
    assert_eq!(email.address, "ada@example.org");

    email.address = "ada@example.com".into();
    assert!(card_to_vcard(&card).contains("ada@example.com"));
    Ok(())
}
```

## Example: save an edit and lose nothing

vCard 3.0 cannot show all data of a JSContact card. If you replace the card on
the server with the edited text, the rest is gone. Before you treat a missing
entry as removed, ask the `states_*` functions whether the text showed it:

```rust
use jmap_proto::contacts::ContactCard;
use jmap_vcard::{card_to_vcard, states_media, vcard_to_card};
use serde_json::json;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let on_server: ContactCard = serde_json::from_value(json!({
        "@type": "Card",
        "version": "1.0",
        "id": "C1",
        "uid": "c1",
        "name": {"full": "Ada Lovelace"},
        "media": {"m1": {"kind": "logo", "uri": "https://example.org/logo.png"}}
    }))?;

    let edited = vcard_to_card(&card_to_vcard(&on_server))?;
    assert!(edited.media.is_none());

    // The vCard did not show the logo, so the user did not remove it.
    let media = on_server.media.as_ref().expect("the logo");
    assert!(!states_media(&media["m1"]));
    Ok(())
}
```

[VCARD-MAPPING.md](https://github.com/muelli/evolution-jmap/blob/master/docs/VCARD-MAPPING.md)
describes each property.

## Good to know

- The output is made for GNOME Evolution. It has `X-EVOLUTION-*` lines for data
  that vCard 3.0 has no line for. Other programs can ignore these lines.
- Data of Evolution that JSContact has no property for is in vendor properties
  that start with `muelli.github.io:`. Version 0.9.0 wrote the prefix
  `evolution-jmap.org:`. The crate still reads it.
- `X-JMAP-KEY` parameters and the `X-JMAP-UID` line carry the keys of the entries
  and the JSContact `uid`. Keep them when you edit the text.

## Stability

The API is what [docs.rs](https://docs.rs/jmap-vcard) shows. The crate has other public
modules for the tests of the evolution-jmap repository. They can change in any
release.

Before 1.0, a breaking change goes from 0.9 to 0.10. The version numbers are
independent of the evolution-jmap plugin.

## Minimum Supported Rust Version

Rust 1.97.

## License

AGPL-3.0-or-later. The `LICENSE` file has the full text.
