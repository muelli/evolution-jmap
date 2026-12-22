// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The event source reader traces the raw data of every frame.

use std::io::Cursor;
use std::sync::mpsc;

use jmap_blocking::CancelFlag;
use jmap_blocking::eventsource::parse_stream;
use jmap_tracing_capture::{capture, has};
use tracing::Level;

#[test]
fn stream_events_traces_the_raw_event_and_data_of_every_frame() {
    let raw = b"event: ping\ndata: {\"interval\":60}\n\nevent: state\ndata: {\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}\n\n";
    let (sender, _receiver) = mpsc::channel();
    let (result, captured) =
        capture(|| parse_stream(Cursor::new(&raw[..]), &CancelFlag::new(), &sender));
    result.expect("no I/O error");

    assert!(
        has(&captured, Level::TRACE, "data", "{\"interval\":60}"),
        "expected the ping frame's data traced, got {captured:?}"
    );
    assert!(
        has(
            &captured,
            Level::TRACE,
            "data",
            "{\"@type\":\"StateChange\",\"changed\":{\"a1\":{\"Mailbox\":\"1\"}}}"
        ),
        "expected the state frame's data traced, got {captured:?}"
    );
}
