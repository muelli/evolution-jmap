// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]
#![warn(missing_docs)]

//! Converts between JMAP contacts and vCard.
//!
//! JMAP servers give contacts as JSContact ([RFC 9553]). Most address books use
//! vCard. [`card_to_vcard`] writes vCard 3.0, and [`vcard_to_card`] reads vCard
//! 2.1, 3.0, and 4.0. The contacts are [`ContactCard`] values of `jmap-proto`.
//!
//! ```
//! use jmap_vcard::{card_to_vcard, vcard_to_card};
//!
//! let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:c1\r\nFN:Ada Lovelace\r\n\
//!     N:Lovelace;Ada;;;\r\nEMAIL;TYPE=WORK:ada@example.org\r\nEND:VCARD\r\n";
//!
//! let card = vcard_to_card(text)?;
//! let emails = card.emails.as_ref().unwrap();
//! assert_eq!(emails["e1"].address, "ada@example.org");
//!
//! assert!(card_to_vcard(&card).contains("FN:Ada Lovelace\r\n"));
//! # Ok::<(), jmap_vcard::VCardError>(())
//! ```
//!
//! # Save an edited contact
//!
//! vCard 3.0 cannot show all data of a JSContact card. Do not replace the card
//! on the server with the result of [`vcard_to_card`]. Instead:
//!
//! 1. Read the text that you gave to the user with [`vcard_to_card`]. This is
//!    the baseline.
//! 2. Read the edited text with [`vcard_to_card`] and compare the two cards.
//! 3. Send only the differences as a patch.
//! 4. If an entry of the server is missing from the edited card, ask the
//!    `states_*` function for it. If it returns `false`, the text did not show
//!    the entry, so the user did not remove it.
//!
//! [`restore_name_components`] and [`restore_address_components`] give back the
//! name and address parts that one vCard field joins.
//!
//! # Evolution
//!
//! The vCard text is made for GNOME Evolution. It has `X-EVOLUTION-*` lines for
//! data that vCard 3.0 has no line for, such as a spouse or a contact list.
//! Other programs can ignore these lines. Data of Evolution that JSContact has no
//! property for is in vendor properties (the `VENDOR_*` constants).
//!
//! [RFC 9553]: https://www.rfc-editor.org/rfc/rfc9553
//! [`ContactCard`]: jmap_proto::contacts::ContactCard

// The modules are public for the evolution-jmap workspace and its tests only.
// The root exports are the API.
#[doc(hidden)]
pub mod contact;
#[doc(hidden)]
pub mod error;

pub use contact::{
    DataUri, GROUP_KIND, VENDOR_BARE_MEMBERS, VENDOR_LIST_SHOW_ADDRESSES, VENDOR_MEMBER_DETAILS,
    VENDOR_ORPHAN_GROUPS, VENDOR_PHONE_ASSISTANT, VENDOR_PHONE_CALLBACK, VENDOR_PHONE_CAR,
    VENDOR_PHONE_COMPANY, VENDOR_PHONE_ISDN, VENDOR_PHONE_RADIO, VENDOR_PHONE_TELEX,
    X_EVOLUTION_DEST_CONTACT_UID, X_EVOLUTION_DEST_EMAIL, X_EVOLUTION_DEST_NAME, X_EVOLUTION_LIST,
    X_EVOLUTION_LIST_SHOW_ADDRESSES, address_label, anniversary_date, card_to_vcard, data_uri,
    maps_context, maps_phone_feature, online_service_handle, online_service_uri,
    restore_address_components, restore_name_components, same_crypto_key, same_photo, same_service,
    states_a_point_in_time, states_address, states_address_component, states_anniversary,
    states_assistant, states_calendar, states_context, states_crypto_key, states_email,
    states_file_as, states_group_kind, states_keyword, states_link, states_manager, states_media,
    states_member, states_name, states_name_component, states_nickname, states_note,
    states_nothing_but_the_marriage, states_online_service, states_org_unit, states_organization,
    states_phone, states_phone_feature, states_scheduling_address, states_spouse, states_title,
    title_kind, vcard_to_card,
};
pub use error::VCardError;

/// Compiles and runs the examples of the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
