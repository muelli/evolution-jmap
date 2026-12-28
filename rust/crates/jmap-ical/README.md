<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# jmap-ical

Converts JMAP calendar events to iCalendar and back.

[JMAP](https://jmap.io/) servers such as Fastmail, Stalwart, and Cyrus IMAP give
calendar events as JSCalendar (RFC 8984). Most calendar programs, and the `.ics`
files and invitations that they exchange, use iCalendar (RFC 5545). This crate
converts between the two. The events are the `CalendarEvent` type of
[jmap-proto](https://crates.io/crates/jmap-proto).

## What you can use it for

- Show the events of a JMAP server in a program that reads iCalendar.
- Import and export `.ics` files.
- Connect CalDAV and JMAP.
- Send and read invitations.

The evolution-jmap plugin for GNOME Evolution uses this crate for all calendars.

## What it does

- **Events**: title, description, start, duration, status, privacy, priority,
  colour, places, conferences, links, tags, and attendees.
- **Recurring events**: the rule, removed and added dates, and changed
  occurrences.
- **Time zones**: IANA names, Windows names, and time zones that the file
  defines itself.
- **Alarms**: relative and absolute, as display, sound, or email.
- **Attached files**: as inline data.
- **Scheduling**: invitations, replies, and cancellations (iTIP), and free/busy
  times.
- **Data with no JSCalendar property**: `COMMENT` and `X-` lines stay in the
  `iCalendar` member of the event, without their parameters.
- **Hostile input**: no `unsafe` code, a limit on the nesting depth, and fuzz
  tests. The tests also read exports of Google Calendar, Outlook, Apple Calendar,
  Thunderbird, Nextcloud, and others.

## What it does not do

- It reads and writes `VEVENT` and writes `VFREEBUSY`. It does not convert tasks
  (`VTODO`) or journals (`VJOURNAL`).
- It does not list the dates of a recurring event.
- It has no network code. Use a JMAP client such as
  [jmap-blocking](https://crates.io/crates/jmap-blocking).

## Example: read and write iCalendar

```rust
use jmap_ical::{event_to_ical, ical_to_event};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
        BEGIN:VEVENT\r\nUID:lunch-1\r\nSUMMARY:Lunch\r\n\
        DTSTART;TZID=Europe/Berlin:20260112T120000\r\nDURATION:PT1H\r\n\
        RRULE:FREQ=WEEKLY;COUNT=4\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    let mut event = ical_to_event(text)?;
    assert_eq!(event.start.as_deref(), Some("2026-01-12T12:00:00"));
    assert_eq!(event.time_zone.as_deref(), Some("Europe/Berlin"));

    event.title = Some("Long lunch".into());
    event.duration = Some("PT2H".into());
    let text = event_to_ical(&event);
    assert!(text.contains("SUMMARY:Long lunch\r\n"));
    assert!(text.contains("DURATION:PT2H\r\n"));
    Ok(())
}
```

## Example: import a file into a JMAP calendar

`ical_to_event` puts the `UID` of the file into `id`. That is not an id of your
server. Move it to `uid`, so that later updates and replies find the event:

```rust
use jmap_ical::ical_to_event;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\n\
        BEGIN:VEVENT\r\nUID:lunch-1@example.org\r\nSUMMARY:Lunch\r\n\
        DTSTART:20260112T120000Z\r\nDURATION:PT1H\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";

    let mut event = ical_to_event(text)?;
    let from_file = event.id.take().map(|id| id.to_string());
    event.uid = event.uid.take().or(from_file);
    assert_eq!(event.uid.as_deref(), Some("lunch-1@example.org"));

    // Set `calendar_ids`, and send the event in `CalendarEvent/set`.
    Ok(())
}
```

## Example: save an edit and lose nothing

iCalendar cannot show all data of a JSCalendar event. If you replace the event on
the server with the edited text, the rest is gone. Compare the edited event with
what the text showed before, and send only the differences:

```rust
use jmap_ical::{MAPPED_PROPERTIES, event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Map, Value, json};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let on_server: CalendarEvent = serde_json::from_value(json!({
        "@type": "Event",
        "id": "E1",
        "uid": "lunch-1",
        "title": "Lunch",
        "start": "2026-01-12T12:00:00",
        "timeZone": "Europe/Berlin",
        "duration": "PT1H",
        "example.com:table": 7
    }))?;

    // The user edits the text in a calendar program.
    let shown = event_to_ical(&on_server);
    let edited = shown.replace("SUMMARY:Lunch", "SUMMARY:Long lunch");

    let before = serde_json::to_value(ical_to_event(&shown)?)?;
    let after = serde_json::to_value(ical_to_event(&edited)?)?;
    let patch: Map<String, Value> = MAPPED_PROPERTIES
        .iter()
        .filter(|name| before.get(**name) != after.get(**name))
        .map(|name| (name.to_string(), after.get(*name).cloned().unwrap_or(Value::Null)))
        .collect();

    // Send this patch in `CalendarEvent/set`. The table number stays.
    assert_eq!(Value::Object(patch), json!({"title": "Long lunch"}));
    Ok(())
}
```

For places, links, attendees, alarms, and recurring events, ask the `maps_*`
functions first. They say whether the text showed the whole value.
[ICAL-MAPPING.md](https://github.com/muelli/evolution-jmap/blob/master/docs/ICAL-MAPPING.md)
describes each property.

## Good to know

- **Time zone database.** To convert the end of a recurrence rule between UTC and
  local time, the crate needs the time zone database of the system
  (`/usr/share/zoneinfo`). Windows and small container images do not have it.
  Then an end that the crate read in UTC stays in UTC, which JMAP does not
  accept, and an end from a JMAP server is written in local time. On such
  systems, put a copy of the database in your program with this line in your
  `Cargo.toml`:

  ```toml
  jiff = { version = "1", default-features = false, features = ["tzdb-bundle-always"] }
  ```

- The `PRODID` of the output is `-//evolution-jmap//JMAP calendar backend//EN`.

## Stability

The API is what [docs.rs](https://docs.rs/jmap-ical) shows. The crate has other public
modules for the tests of the evolution-jmap repository. They can change in any
release.

Before 1.0, a breaking change goes from 0.9 to 0.10. The version numbers are
independent of the evolution-jmap plugin.

## Minimum Supported Rust Version

Rust 1.97.

## License

AGPL-3.0-or-later. The `LICENSE` file has the full text.
