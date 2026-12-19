// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Traces the EDS-native vCard text <-> `EContact` marshal boundary.
//!
//! This is distinct from `jmap-book-sync`'s vCard text <-> `ContactCard`
//! boundary, already traced: here the text crosses into and out of the
//! native EDS `EContact` the vfuncs hand to and take from EDS.

use eds_sys::e_contact_new_from_vcard;
use jmap_backend_book::marshal;
use jmap_tracing_capture::capture;
use tracing::Level;

const CONTACT_VCARD: &str = "BEGIN:VCARD\r\n\
VERSION:3.0\r\n\
FN:Alice Example\r\n\
N:Example;Alice;;;\r\n\
EMAIL;TYPE=WORK:alice@example.com\r\n\
END:VCARD\r\n";

#[test]
fn contact_from_vcard_traces_the_vcard_text_for_eds() {
    let (contact, entries) = capture(|| marshal::contact_from_vcard(CONTACT_VCARD));
    assert!(!contact.is_null());
    // SAFETY: `contact` is the non-NULL `EContact` `contact_from_vcard` just returned.
    unsafe { marshal::contact_unref(contact) };

    assert!(
        entries
            .iter()
            .any(|(level, name, value)| *level == Level::TRACE
                && name == "vcard"
                && value == CONTACT_VCARD),
        "expected a TRACE vcard field with the vCard text, got {entries:?}"
    );
}

#[test]
fn vcard_from_contact_traces_the_vcard_text_from_eds() {
    // SAFETY: `CONTACT_VCARD` is a valid NUL-terminated vCard; `e_contact_new_from_vcard`
    // returns a new owned `EContact`.
    let contact = unsafe {
        let text = std::ffi::CString::new(CONTACT_VCARD).unwrap();
        e_contact_new_from_vcard(text.as_ptr())
    };
    assert!(!contact.is_null());

    // SAFETY: `contact` is the valid `EContact` constructed above.
    let (vcard, entries) = capture(|| unsafe { marshal::vcard_from_contact(contact) });
    let vcard = vcard.expect("a valid EContact renders to vCard text");

    assert!(
        entries
            .iter()
            .any(|(level, name, value)| *level == Level::TRACE
                && name == "vcard"
                && value == &vcard),
        "expected a TRACE vcard field with the vCard text, got {entries:?}"
    );

    // SAFETY: `contact` is the owned `EContact` constructed above.
    unsafe { marshal::contact_unref(contact) };
}
