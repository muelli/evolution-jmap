// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Traces the EDS-native iCalendar text <-> `ICalComponent` marshal boundary.
//!
//! This is distinct from `jmap-cal-sync`'s iCalendar text <-> `CalendarEvent`
//! boundary, already traced: here the text crosses into and out of the
//! native EDS `ICalComponent` the vfuncs hand to and take from EDS.

use jmap_backend_cal::marshal;
use jmap_tracing_capture::capture;
use tracing::Level;

const EVENT_ICAL: &str = "BEGIN:VEVENT\r\n\
UID:20260810T090000-1234@evolution\r\n\
SUMMARY:Standup\r\n\
DTSTART:20260810T070000Z\r\n\
DURATION:PT30M\r\n\
END:VEVENT\r\n";

#[test]
fn component_from_ical_traces_the_icalendar_text_for_eds() {
    let (component, entries) = capture(|| marshal::component_from_ical(EVENT_ICAL));
    assert!(!component.is_null());
    // SAFETY: `component` is the non-NULL `ICalComponent` just returned.
    unsafe { marshal::component_unref(component) };

    assert!(
        entries
            .iter()
            .any(|(level, name, value)| *level == Level::TRACE
                && name == "icalendar"
                && value == EVENT_ICAL),
        "expected a TRACE icalendar field with the iCalendar text, got {entries:?}"
    );
}

#[test]
fn ical_from_component_traces_the_icalendar_text_from_eds() {
    // Without a subscriber, this call could turn off the trace that the other test waits for.
    let (component, _) = capture(|| marshal::component_from_ical(EVENT_ICAL));
    assert!(!component.is_null());

    // SAFETY: `component` is the valid `ICalComponent` constructed above.
    let (icalendar, entries) = capture(|| unsafe { marshal::ical_from_component(component) });
    let icalendar = icalendar.expect("a valid ICalComponent renders to iCalendar text");

    assert!(
        entries
            .iter()
            .any(|(level, name, value)| *level == Level::TRACE
                && name == "icalendar"
                && value == &icalendar),
        "expected a TRACE icalendar field with the iCalendar text, got {entries:?}"
    );

    // SAFETY: `component` is the owned `ICalComponent` constructed above.
    unsafe { marshal::component_unref(component) };
}
