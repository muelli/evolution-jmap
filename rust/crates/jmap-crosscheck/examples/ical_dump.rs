// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Prints every difference between our JSCalendar and `ical-rs`'s, over the
//! fixtures, the mock seed and generated events, and writes each case into
//! the directory given as the argument for `libical_expand.py`.

#[path = "../tests/common/generate.rs"]
mod generate;

use std::{fs, path::Path};

use jmap_crosscheck::ical::{self, Difference};
use proptest::{
    strategy::{Strategy, ValueTree},
    test_runner::TestRunner,
};
use serde_json::{Value, json};

const GENERATED: usize = 300;

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: ical_dump <output directory>");
    let dir = Path::new(&dir);
    fs::create_dir_all(dir).expect("the output directory can be made");

    for (name, text) in ical::fixtures() {
        let event = jmap_ical::ical_to_event(&text).expect("our mapping reads the fixture");
        let ours = serde_json::to_value(&event).unwrap();
        report(dir, &name, &text, &event, &ours);
    }
    for event in ical::seed_events() {
        let name = format!("seed-{}", event.id.as_ref().unwrap().as_str());
        let text = jmap_ical::event_to_ical(&event);
        let ours = serde_json::to_value(&event).unwrap();
        report(dir, &name, &text, &event, &ours);
    }
    let mut runner = TestRunner::deterministic();
    let strategy = generate::arb_vcalendar();
    for index in 0..GENERATED {
        let text = strategy.new_tree(&mut runner).unwrap().current();
        let event = jmap_ical::ical_to_event(&text).expect("our mapping reads a generated event");
        let ours = serde_json::to_value(&event).unwrap();
        report(dir, &format!("generated-{index:03}"), &text, &event, &ours);
    }
}

fn report(
    dir: &Path,
    name: &str,
    text: &str,
    event: &jmap_proto::calendars::CalendarEvent,
    ours: &Value,
) {
    let theirs = ical::their_event(text).expect("ical-rs reads the case");
    for Difference { path, ours, theirs } in ical::differences(
        &ical::normalize_event(ours),
        &ical::normalize_event(&theirs),
    ) {
        let show = |value: Option<Value>| value.map_or("-".to_owned(), |value| value.to_string());
        println!("{name}\t{path}\t{}\t{}", show(ours), show(theirs));
    }

    let our_text = jmap_ical::event_to_ical(event);
    let uid = event
        .id
        .as_ref()
        .map(|id| id.as_str().to_owned())
        .unwrap_or_default();
    let Some((from, until)) = event.start.as_deref().and_then(ical::year_window) else {
        return;
    };
    let theirs_orig = ical::their_instants(text, &uid, from, until).unwrap();
    let theirs_ours = ical::their_instants(&our_text, &uid, from, until).unwrap();
    fs::write(dir.join(format!("{name}.orig.ics")), text).unwrap();
    fs::write(dir.join(format!("{name}.ours.ics")), &our_text).unwrap();
    let case = json!({
        "uid": uid,
        "from": from,
        "until": until,
        "theirs_orig": theirs_orig,
        "theirs_ours": theirs_ours,
    });
    fs::write(dir.join(format!("{name}.json")), case.to_string()).unwrap();
}
