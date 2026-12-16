// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verify the `--delay-method` flag of `jmap-mockd`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

mod common;

use common::Mockd;

const DELAY: Duration = Duration::from_millis(1500);

fn call(mockd: &Mockd, method: &str, arguments: Value) -> (Duration, Value) {
    let body = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail",
                  "urn:ietf:params:jmap:vacationresponse"],
        "methodCalls": [[method, arguments, "c0"]],
    });
    let payload = serde_json::to_vec(&body).expect("serialize API request");
    let start = Instant::now();
    let (status, _, body) = mockd.request("POST", "/jmap", &payload);
    let elapsed = start.elapsed();
    assert!(status.contains("200"), "{status}");
    (
        elapsed,
        serde_json::from_str(&body).expect("a response JSON body"),
    )
}

fn vacation_set(mockd: &Mockd, subject: &str) -> (Duration, Value) {
    call(
        mockd,
        "VacationResponse/set",
        json!({"accountId": "A1", "update": {"singleton": {"subject": subject}}}),
    )
}

#[test]
fn each_call_of_the_named_method_waits_and_other_methods_do_not() {
    let mockd = Mockd::spawn(&["--delay-method", "VacationResponse/set:1500"]);

    for subject in ["first", "second"] {
        let (elapsed, response) = vacation_set(&mockd, subject);
        assert!(elapsed >= DELAY, "the call of {subject:?} took {elapsed:?}");
        assert!(
            response["methodResponses"][0][1]["updated"]
                .get("singleton")
                .is_some(),
            "{response}"
        );
    }

    let (elapsed, response) = call(
        &mockd,
        "VacationResponse/get",
        json!({"accountId": "A1", "ids": ["singleton"]}),
    );
    assert!(elapsed < DELAY, "a different method took {elapsed:?}");
    assert_eq!(
        response["methodResponses"][0][1]["list"][0]["subject"],
        "second"
    );
}

#[test]
fn a_call_that_overlaps_a_held_call_of_the_same_method_also_waits() {
    let mockd = Mockd::spawn(&["--delay-method", "VacationResponse/set:1500"]);

    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| vacation_set(&mockd, "first"));
        std::thread::sleep(Duration::from_millis(300));
        let second = scope.spawn(|| vacation_set(&mockd, "second"));
        (
            first.join().expect("first call"),
            second.join().expect("second call"),
        )
    });
    assert!(first.0 >= DELAY, "the first call took {:?}", first.0);
    assert!(
        second.0 >= DELAY,
        "the call during the hold of the first took {:?}",
        second.0
    );
}
