// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // Verify that the parser does not panic and parsed events reach a fixed point.
    if let Ok(text) = std::str::from_utf8(data) {
        // Exercise time zone and free/busy lookup helpers with arbitrary text.
        let _ = jmap_ical::unique_tzid_to_iana(text);
        let _ = jmap_ical::windows_time_zone_to_iana(text);
        let _ = jmap_ical::resolve_canonical_time_zone(text);
        let _ = jmap_ical::names_time_zone(text);
        let _ = jmap_ical::free_busy_type(text);
        let _ = jmap_ical::freebusy::mailto(text);

        // Exercise availability to VFREEBUSY conversion with arbitrary attendee and dates.
        let date = jmap_proto::state::UtcDate::new(text);
        let _ = jmap_ical::freebusy::instant(&date);
        let period = jmap_proto::principals::BusyPeriod::new(date.clone(), date.clone(), text);
        let _ = jmap_ical::busy_periods_to_vfreebusy(text, &date, &date, &[period]);

        // Exercise keyword mapping with arbitrary tags and values.
        let true_val = serde_json::Value::Bool(true);
        let false_val = serde_json::Value::Bool(false);
        let str_val = serde_json::Value::String(text.to_string());
        let _ = jmap_ical::maps_keyword(text, &true_val);
        let _ = jmap_ical::maps_keyword(text, &false_val);
        let _ = jmap_ical::maps_keyword(text, &str_val);

        // Exercise iCalendar and date-time utility functions with arbitrary text.
        let _ = jmap_ical::event::rrule_entry(text);
        let _ = jmap_ical::event::rrule_to_rule(text, jmap_ical::event::Ends::At(text));
        let _ = jmap_ical::event::parse_ical(text);
        let _ = jmap_ical::event::check_structure(text);
        let _ = jmap_ical::event::normalize_keyword(text);
        let _ = jmap_ical::event::stated_duration(text);
        let _ = jmap_ical::event::period_length(text, text);
        let _ = jmap_ical::event::instant(text);
        let _ = jmap_ical::event::whole_days(text);
        let _ = jmap_ical::event::to_utc_date_time(text);
        let _ = jmap_ical::event::from_utc_date_time(text);
        let _ = jmap_ical::event::to_ical_date_time(text);
        let _ = jmap_ical::event::to_local_date_time(text);
        let _ = jmap_ical::event::offset_seconds(text);
        let _ = jmap_ical::event::at_offset(text, text);
        let _ = jmap_ical::event::from_offset(text, text);
        let _ = jmap_ical::event::to_nday(text);
        let _ = jmap_ical::event::to_month_day(text);
        let _ = jmap_ical::event::to_time_of_day(text);
        let _ = jmap_ical::event::ical_status(text);
        let _ = jmap_ical::event::known_status(text);
        let _ = jmap_ical::event::ical_transparency(text);
        let _ = jmap_ical::event::known_transparency(text);
        let _ = jmap_ical::event::ical_privacy(text);
        let _ = jmap_ical::event::known_privacy(text);
        let _ = jmap_ical::event::fetched_locally(text);
        let _ = jmap_ical::event::is_data_uri(text);
        let _ = jmap_ical::event::names_a_uri(text);
        let _ = jmap_ical::event::is_utc(text);
        let _ = jmap_ical::event::utc_offset(text);
        let _ = jmap_ical::event::date_time_digits(text);
        let _ = jmap_ical::event::at_midnight(text);
        let _ = jmap_ical::event::names_map_entry(text);
        let _ = jmap_ical::event::restricted_name(text);
        let _ = jmap_ical::event::month_token(text);
        let _ = jmap_ical::event::weekday_token(text);
        let _ = jmap_ical::event::strip(text, '-', 4);
        let _ = jmap_ical::event::strip(text, ':', 2);
        let _ = jmap_ical::event::to_duration(data.len() as i64);
        let _ = jmap_ical::event::moved(text, data.len() as i64);
        if let Ok(num) = text.parse::<i64>() {
            let _ = jmap_ical::event::to_duration(num);
            let _ = jmap_ical::event::days_from_civil(num, num, num);
            let _ = jmap_ical::event::days_in_month_of(num, num);
            let _ = jmap_ical::event::moved(text, num);
        }

        if let Ok(event1) = jmap_ical::ical_to_event(text) {
            let ical2 = jmap_ical::event_to_ical(&event1);
            if let Ok(event2) = jmap_ical::ical_to_event(&ical2) {
                let ical3 = jmap_ical::event_to_ical(&event2);
                assert_eq!(
                    ical2, ical3,
                    "Export_2 and Export_3 must be identical fixed point"
                );
                if let Ok(event3) = jmap_ical::ical_to_event(&ical3) {
                    assert_eq!(
                        event2, event3,
                        "Event_2 and Event_3 must be identical fixed point"
                    );
                }
            }

            // Exercise scheduling iCalendar serialization across series and overrides.
            let _ = jmap_ical::scheduling_ical(&event1, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event1, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event1, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event1, text, None);
            if let Some(ref overrides) = event1.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event1, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event1, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event1, "CANCEL", Some(recurrence_id));
                }
            }

            // Exercise property mapping queries and time zone pruning.
            let _ = jmap_ical::maps_alerts(&event1);
            let _ = jmap_ical::maps_time_zone(&event1);

            if let Some(ref keywords) = event1.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event1.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event1, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event1, tzid);
            }

            if let Some(ref rule) = event1.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event1.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event1.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event1.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event1, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event1, recurrence_id, patch);
                }
            }

            let mut pruned = event1.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = jmap_ical::event_to_ical(&pruned);
        }

        // Exercise JSCalendar deserialization and roundtrip from arbitrary JSON.
        if let Ok(event_json) = serde_json::from_str::<jmap_proto::calendars::CalendarEvent>(text) {
            let ical1 = jmap_ical::event_to_ical(&event_json);
            if let Ok(event2) = jmap_ical::ical_to_event(&ical1) {
                let ical2 = jmap_ical::event_to_ical(&event2);
                if let Ok(event3) = jmap_ical::ical_to_event(&ical2) {
                    let ical3 = jmap_ical::event_to_ical(&event3);
                    assert_eq!(
                        ical2, ical3,
                        "Export_2 and Export_3 must be identical fixed point from JSON event"
                    );
                    assert_eq!(
                        event2, event3,
                        "Event_2 and Event_3 must be identical fixed point from JSON event"
                    );
                }
            }

            let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", None);
            let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", None);
            let _ = jmap_ical::scheduling_ical(&event_json, text, None);
            if let Some(ref overrides) = event_json.recurrence_overrides {
                for recurrence_id in overrides.keys() {
                    let _ = jmap_ical::scheduling_ical(&event_json, "REQUEST", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "REPLY", Some(recurrence_id));
                    let _ = jmap_ical::scheduling_ical(&event_json, "CANCEL", Some(recurrence_id));
                }
            }

            let _ = jmap_ical::maps_alerts(&event_json);
            let _ = jmap_ical::maps_time_zone(&event_json);

            if let Some(ref keywords) = event_json.keywords {
                for (key, val) in keywords {
                    let _ = jmap_ical::maps_keyword(key, val);
                }
            }

            if let Some(ref tzid) = event_json.time_zone {
                let _ = jmap_ical::unique_tzid_to_iana(tzid);
                let _ = jmap_ical::windows_time_zone_to_iana(tzid);
                let _ = jmap_ical::resolve_canonical_time_zone(tzid);
                let _ = jmap_ical::time_zone_definition(&event_json, tzid);
                let _ = jmap_ical::names_time_zone(tzid);
                let _ = jmap_ical::defines_time_zone(&event_json, tzid);
            }

            if let Some(ref rule) = event_json.recurrence_rule {
                let _ = jmap_ical::unstateable_until(rule);
                let _ = jmap_ical::maps_recurrence_rule(rule);
            }

            if let Some(ref locations) = event_json.locations {
                let _ = jmap_ical::maps_locations(locations);
            }

            if let Some(ref vlocations) = event_json.virtual_locations {
                let _ = jmap_ical::maps_virtual_locations(vlocations);
            }

            if let Some(ref overrides) = event_json.recurrence_overrides {
                for (recurrence_id, patch) in overrides {
                    let _ = jmap_ical::maps_recurrence_override(&event_json, recurrence_id, patch);
                    let _ = jmap_ical::sends_recurrence_override(&event_json, recurrence_id, patch);
                }
            }

            let mut pruned = event_json.clone();
            jmap_ical::prune_time_zones(&mut pruned);
            let _ = jmap_ical::event_to_ical(&pruned);
        }
    }
});
