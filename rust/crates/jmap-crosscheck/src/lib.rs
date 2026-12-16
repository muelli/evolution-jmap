// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![forbid(unsafe_code)]

//! Cross-checks our JSContact (RFC 9553) and JSCalendar (RFC 8984) mapping
//! against an independent oracle: Pimalaya's `vcard-rs` and `ical-rs`.
//!
//! No shipped crate depends on this one. It exists only to compare our own
//! `jmap-vcard`/`jmap-ical` output with a second implementation's, over the
//! same fixtures, and to record where the two disagree.
//!
//! Both oracle crates are pinned to an exact version: they are young, 0.x,
//! and break their own API between releases. A pin stops an unannounced
//! upstream release from failing this crate's build; the pin is raised by
//! hand, on purpose, when there is a reason to.

pub mod ical;

use serde_json::Value;
use vcard::tree::{cst::VcardCst, error::VcardParseError};

/// Our mapping's JSContact output for a vCard text, as the oracle comparison
/// sees it: the same JSON a [`serde_json::Value`] comparison with
/// [`their_jscontact`] can use.
///
/// # Errors
///
/// Returns the mapping's own error when `vcard_text` does not parse.
pub fn our_jscontact(vcard_text: &str) -> Result<Value, jmap_vcard::VCardError> {
    let card = jmap_vcard::vcard_to_card(vcard_text)?;
    Ok(serde_json::to_value(card).expect("a ContactCard always serializes"))
}

/// `vcard-rs`'s JSContact output for the same vCard text, as the independent
/// oracle.
///
/// # Errors
///
/// Returns the parse error when `vcard_text` does not parse.
pub fn their_jscontact(vcard_text: &str) -> Result<Value, VcardParseError> {
    let cst = VcardCst::parse(vcard_text)?;
    Ok(cst.decode().to_jscontact())
}

#[cfg(test)]
mod tests {
    use ical::tree::cst::IcalCst;
    use vcard::tree::cst::VcardCst;

    #[test]
    fn vcard_rs_decodes_a_minimal_vcard_to_jscontact() {
        let card = b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Jane Doe\r\nEND:VCARD\r\n";
        let cst = VcardCst::parse(card).expect("a minimal vCard 3.0 parses");
        let jscontact = cst.decode().to_jscontact();
        assert_eq!(jscontact["name"]["full"], "Jane Doe");
    }

    #[test]
    fn ical_rs_decodes_a_minimal_vevent_to_jscalendar() {
        let event = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART:20260101T000000Z\r\nSUMMARY:Test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let cst = IcalCst::parse(event).expect("a minimal VEVENT parses");
        let jscalendar = cst.decode().to_jscalendar();
        assert_eq!(jscalendar["entries"][0]["uid"], "1");
    }
}
