// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Finds a suspend of the computer, which can end a connection with no sign of it.

use std::time::{Duration, Instant, SystemTime};

/// Finds a suspend of the computer: on Linux, [`Instant`] does not count that time.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SuspendWatch {
    monotonic: Instant,
    with_suspend: Option<Duration>,
}

impl SuspendWatch {
    pub(crate) fn new() -> Self {
        Self {
            monotonic: Instant::now(),
            with_suspend: time_with_suspend(),
        }
    }

    /// The time that the computer was suspended since [`SuspendWatch::new`].
    pub(crate) fn suspended(&self) -> Duration {
        let (Some(start), Some(now)) = (self.with_suspend, time_with_suspend()) else {
            return Duration::ZERO;
        };
        now.saturating_sub(start)
            .saturating_sub(self.monotonic.elapsed())
    }

    /// Move the start back by `time`, but not for [`Instant`], as a suspend does.
    #[cfg(test)]
    pub(crate) fn pretend_suspend(&mut self, time: Duration) {
        let start = self.with_suspend.unwrap();
        self.with_suspend = Some(start.checked_sub(time).expect("a longer uptime"));
    }
}

/// The time since a fixed moment, with the time of each suspend.
///
/// The system clock can step while a request runs, so Linux uses the time since the boot.
fn time_with_suspend() -> Option<Duration> {
    if cfg!(target_os = "linux") {
        parse_uptime(&std::fs::read_to_string("/proc/uptime").ok()?)
    } else {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
    }
}

/// Read the first field of `/proc/uptime`, in seconds.
fn parse_uptime(text: &str) -> Option<Duration> {
    let seconds = text.split_whitespace().next()?.parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uptime_is_the_first_field_in_seconds() {
        assert_eq!(
            parse_uptime("221304.65 851234.10\n"),
            Some(Duration::from_millis(221_304_650))
        );
        for text in ["", "up 3 days", "-1.00 2.00", "NaN 1.00"] {
            assert_eq!(parse_uptime(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_clock_with_suspends_can_be_read_here() {
        assert!(time_with_suspend().is_some());
        assert!(SuspendWatch::new().suspended() < Duration::from_secs(1));
    }
}
