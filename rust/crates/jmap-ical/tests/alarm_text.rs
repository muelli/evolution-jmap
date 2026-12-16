// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The text of a reminder: the `DESCRIPTION` of a `VALARM` (RFC 5545 §3.6.6).
//! RFC 8984 gives an Alert no text, so the text goes in the Alert's `iCalendar`
//! member, as the JSCalendar to iCalendar draft states and as Stalwart stores a
//! `VALARM` that arrives over CalDAV.

use jmap_ical::event::maps_alerts;
use jmap_ical::{event_to_ical, ical_to_event};
use jmap_proto::calendars::CalendarEvent;
use serde_json::{Value, json};

fn with_valarm(summary: &str, valarm_lines: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:alarm-text\r\nDTSTART:20260115T120000Z\r\n\
         DURATION:PT1H\r\n{summary}\
         BEGIN:VALARM\r\nUID:k1\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
         {valarm_lines}END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn the_alert(event: &CalendarEvent) -> &Value {
    event
        .alerts
        .as_ref()
        .and_then(|alerts| alerts.get("k1"))
        .expect("the reminder is read")
}

/// The Alert that Stalwart returns for a `VALARM` with a text of its own.
fn stalwart_alert(properties: Value) -> Value {
    json!({
        "@type": "Alert",
        "trigger": {"@type": "OffsetTrigger", "offset": "-PT15M"},
        "action": "display",
        "iCalendar": {"name": "valarm", "properties": properties},
    })
}

fn titled_event(alert: Value) -> CalendarEvent {
    let mut event = CalendarEvent::default();
    event.title = Some("Birthday party".to_owned());
    event.start = Some("2026-01-15T13:00:00".to_owned());
    event.time_zone = Some("Europe/Berlin".to_owned());
    event.duration = Some("PT1H".to_owned());
    event.alerts = Some([("k1".to_owned(), alert)].into());
    event
}

fn description_lines(ics: &str) -> Vec<String> {
    ics.replace("\r\n ", "")
        .lines()
        .filter(|line| line.starts_with("DESCRIPTION"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_reminder_text_of_its_own_is_kept_in_the_alert() {
    let event = ical_to_event(&with_valarm(
        "SUMMARY:Birthday party\r\n",
        "DESCRIPTION:Bring the cake\r\n",
    ))
    .unwrap();

    assert_eq!(
        the_alert(&event)["iCalendar"],
        json!({
            "@type": "ICalComponent",
            "name": "valarm",
            "properties": [["description", {}, "text", "Bring the cake"]],
        })
    );
}

#[test]
fn a_reminder_text_that_repeats_the_title_adds_nothing() {
    // Evolution writes the title as the text of every reminder with no message of
    // its own, and updates it when the title changes.
    let event = ical_to_event(&with_valarm(
        "SUMMARY:Birthday party\r\n",
        "DESCRIPTION:Birthday party\r\n",
    ))
    .unwrap();

    assert_eq!(the_alert(&event).get("iCalendar"), None);
}

#[test]
fn the_text_evolution_puts_on_a_reminder_of_an_untitled_event_adds_nothing() {
    let event = ical_to_event(&with_valarm(
        "",
        "DESCRIPTION:Untitled appointment\r\nX-EVOLUTION-NEEDS-DESCRIPTION:1\r\n",
    ))
    .unwrap();

    assert_eq!(the_alert(&event).get("iCalendar"), None);
}

#[test]
fn a_reminder_with_a_text_of_its_own_is_drawn_with_that_text() {
    let event = titled_event(stalwart_alert(json!([[
        "description",
        {},
        "unknown",
        "Bring the cake"
    ]])));

    assert!(maps_alerts(&event));
    let ics = event_to_ical(&event);
    assert_eq!(
        description_lines(&ics),
        ["DESCRIPTION:Bring the cake"],
        "{ics}"
    );
}

#[test]
fn a_reminder_text_survives_a_round_trip() {
    let event = titled_event(stalwart_alert(json!([[
        "description",
        {},
        "text",
        "Bring the cake, and candles"
    ]])));

    let again = ical_to_event(&event_to_ical(&event)).unwrap();

    assert_eq!(
        the_alert(&again)["iCalendar"]["properties"],
        json!([["description", {}, "text", "Bring the cake, and candles"]])
    );
}

#[test]
fn a_reminder_with_more_than_a_text_is_not_drawn() {
    // A mail reminder from CalDAV also states its recipient and subject. The save
    // replaces the reminders whole, so the ones it cannot draw stay unedited.
    let event = titled_event(stalwart_alert(json!([
        ["description", {}, "unknown", "Bring the cake"],
        ["summary", {}, "unknown", "Party"],
    ])));

    assert!(!maps_alerts(&event));
    assert!(!event_to_ical(&event).contains("BEGIN:VALARM"));
}

#[test]
fn a_reminder_text_with_parameters_is_not_drawn() {
    let event = titled_event(stalwart_alert(json!([[
        "description",
        {"language": "de"},
        "text",
        "Kuchen mitbringen"
    ]])));

    assert!(!maps_alerts(&event));
}

/// A weekly series with one reminder, and a moved second instance with
/// `instance_alarm` as its own `VALARM` lines.
fn series_with_instance_alarm(instance_alarm: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\n\
         BEGIN:VEVENT\r\nUID:alarm-series\r\nDTSTART:20260115T120000Z\r\n\
         DURATION:PT1H\r\nSUMMARY:Choir\r\nRRULE:FREQ=WEEKLY;COUNT=4\r\n\
         BEGIN:VALARM\r\nUID:k1\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
         DESCRIPTION:Bring the music\r\nEND:VALARM\r\nEND:VEVENT\r\n\
         BEGIN:VEVENT\r\nUID:alarm-series\r\nRECURRENCE-ID:20260122T120000Z\r\n\
         DTSTART:20260122T130000Z\r\nDURATION:PT1H\r\nSUMMARY:Choir\r\n\
         BEGIN:VALARM\r\nUID:k1\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\n\
         {instance_alarm}END:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// The `DESCRIPTION` lines of the `VALARM` in the component with `RECURRENCE-ID`.
fn instance_alarm_texts(ics: &str) -> Vec<String> {
    let unfolded = ics.replace("\r\n ", "");
    let instance = unfolded
        .split("BEGIN:VEVENT")
        .find(|vevent| vevent.contains("RECURRENCE-ID"))
        .unwrap_or_else(|| panic!("no instance in {ics}"));
    let alarm = instance
        .split("BEGIN:VALARM")
        .nth(1)
        .unwrap_or_else(|| panic!("no reminder on the instance in {ics}"));
    alarm
        .lines()
        .filter(|line| line.starts_with("DESCRIPTION"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_reminder_text_of_a_moved_instance_is_kept_in_its_override() {
    let event = ical_to_event(&series_with_instance_alarm(
        "DESCRIPTION:Bring the music and a chair\r\n",
    ))
    .unwrap();

    let overrides = event.recurrence_overrides.as_ref().expect("an override");
    let patch = overrides.values().next().unwrap();
    let alerts = override_alerts(&event, patch);
    assert_eq!(
        alerts["k1"]["iCalendar"]["properties"],
        json!([["description", {}, "text", "Bring the music and a chair"]]),
        "{patch}"
    );
}

#[test]
fn the_reminder_text_of_a_moved_instance_survives_a_round_trip() {
    let event = ical_to_event(&series_with_instance_alarm(
        "DESCRIPTION:Bring the music and a chair\r\n",
    ))
    .unwrap();

    let ics = event_to_ical(&event);

    assert_eq!(
        instance_alarm_texts(&ics),
        ["DESCRIPTION:Bring the music and a chair"],
        "{ics}"
    );
}

#[test]
fn a_reminder_text_the_server_patches_into_an_instance_is_drawn() {
    // Stalwart states the text of an instance reminder as a patch below the
    // series reminder, not as a whole `alerts` map.
    let mut event = titled_event(stalwart_alert(json!([[
        "description",
        {},
        "unknown",
        "Bring the cake"
    ]])));
    event.recurrence_rule = Some(
        serde_json::from_value(
            json!({"@type": "RecurrenceRule", "frequency": "weekly", "count": 4}),
        )
        .unwrap(),
    );
    event.recurrence_overrides = Some(
        [(
            "2026-01-22T13:00:00".to_owned(),
            json!({
                "start": "2026-01-22T14:00:00",
                "alerts/k1/iCalendar": {
                    "name": "valarm",
                    "properties": [["description", {}, "unknown", "Bring the candles"]],
                },
            }),
        )]
        .into(),
    );

    let ics = event_to_ical(&event);

    assert_eq!(
        instance_alarm_texts(&ics),
        ["DESCRIPTION:Bring the candles"],
        "{ics}"
    );
}

/// The reminders of the instance an override `patch` describes.
fn override_alerts(event: &CalendarEvent, patch: &Value) -> Value {
    jmap_ical::event::override_fields(event, patch)
        .and_then(|mut fields| fields.remove("alerts"))
        .unwrap_or_else(|| serde_json::to_value(&event.alerts).unwrap())
}
