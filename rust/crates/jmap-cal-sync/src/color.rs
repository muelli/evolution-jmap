// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Write-back of the calendar colour (`source_changed`).
//!
//! The colour of `ESourceSelectable` is the only calendar property that a user
//! can edit locally without the usual EDS component save. The colour picker in
//! the calendar-properties dialog writes it directly to the `ESource`. Thus it
//! needs its own, smaller `Calendar/set` call, and does not use
//! [`crate::CalSync::save_component`].
//!
//! Evolution 3.57.1 and later store the colour as the text of
//! `gdk_rgba_to_string`, for example `rgb(145,65,172)`. The JMAP calendars
//! draft wants a CSS3 colour name or a hexadecimal value, so [`hex_color`]
//! changes that text to `#rrggbb`.

use std::borrow::Cow;

use serde_json::{Value, json};

use crate::CalSync;
use crate::error::SyncError;

impl CalSync {
    /// Sends a colour edit. `None` clears the colour, which agrees with the
    /// omitted-or-empty rule of the read path for `Calendar.color`.
    pub fn set_color(&self, color: Option<&str>) -> Result<(), SyncError> {
        let color = color.map(hex_color);
        let color = color.as_deref();
        let account_id = self.account_id().to_string();
        let calendar_id = self.calendar_id().to_string();
        tracing::debug!(account_id, calendar_id, color, "pushing calendar colour");
        let patch: Value = json!({ "color": color });
        if let Err(error) =
            self.client()
                .calendar_update(self.account_id(), self.calendar_id(), patch)
        {
            tracing::warn!(
                account_id,
                calendar_id,
                %error,
                "calendar colour push failed"
            );
            return Err(error.into());
        }
        Ok(())
    }

    /// Reads the colour of the calendar on the server. An empty colour is
    /// `None`, as on the read path.
    pub fn server_color(&self) -> Result<Option<String>, SyncError> {
        let response = self
            .client()
            .calendar_get(self.account_id(), std::slice::from_ref(self.calendar_id()))?;
        Ok(response
            .list
            .into_iter()
            .find(|calendar| calendar.id.as_ref() == Some(self.calendar_id()))
            .and_then(|calendar| calendar.color)
            .filter(|color| !color.is_empty()))
    }
}

/// Returns `color` as lowercase `#rrggbb` if it is a CSS `rgb()` or `rgba()`
/// colour or a `#rrggbb` value. Other text comes back unchanged.
///
/// The alpha of `rgba()` goes, because `#rrggbb` cannot hold it.
pub fn hex_color(color: &str) -> Cow<'_, str> {
    let text = color.trim();
    if let Some(digits) = text.strip_prefix('#')
        && digits.len() == 6
        && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Cow::Owned(format!("#{}", digits.to_ascii_lowercase()));
    }
    match rgb_channels(text) {
        Some([red, green, blue]) => Cow::Owned(format!("#{red:02x}{green:02x}{blue:02x}")),
        None => Cow::Borrowed(color),
    }
}

/// Reads the red, green and blue channels of a CSS `rgb()` or `rgba()` colour.
fn rgb_channels(text: &str) -> Option<[u8; 3]> {
    let lower = text.to_ascii_lowercase();
    let inner = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    let (channels, alpha) = match parts.as_slice() {
        [red, green, blue] => ([*red, *green, *blue], None),
        [red, green, blue, alpha] => ([*red, *green, *blue], Some(*alpha)),
        _ => return None,
    };
    if let Some(alpha) = alpha {
        let value = match alpha.strip_suffix('%') {
            Some(percent) => percent.parse::<f64>().ok()? / 100.0,
            None => alpha.parse::<f64>().ok()?,
        };
        if !(0.0..=1.0).contains(&value) {
            return None;
        }
    }
    let mut out = [0u8; 3];
    for (slot, channel) in out.iter_mut().zip(channels) {
        *slot = match channel.strip_suffix('%') {
            Some(percent) => {
                let value = percent.parse::<f64>().ok()?;
                if !(0.0..=100.0).contains(&value) {
                    return None;
                }
                // The range check above keeps the value in 0..=255.
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let byte = (value * 255.0 / 100.0).round() as u8;
                byte
            }
            None => channel.parse::<u8>().ok()?,
        };
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::hex_color;

    #[test]
    fn an_rgb_colour_of_gdk_becomes_hexadecimal() {
        assert_eq!(hex_color("rgb(145,65,172)"), "#9141ac");
        assert_eq!(hex_color(" RGB( 0 , 255 , 16 ) "), "#00ff10");
    }

    #[test]
    fn an_rgba_colour_loses_its_alpha() {
        assert_eq!(hex_color("rgba(145,65,172,0.5)"), "#9141ac");
        assert_eq!(hex_color("rgba(145,65,172,50%)"), "#9141ac");
        assert_eq!(hex_color("rgb(145,65,172,1)"), "#9141ac");
    }

    #[test]
    fn percentage_channels_are_scaled_to_a_byte() {
        assert_eq!(hex_color("rgb(100%,0%,50%)"), "#ff0080");
    }

    #[test]
    fn a_hexadecimal_colour_becomes_lowercase() {
        assert_eq!(hex_color("#9141AC"), "#9141ac");
    }

    #[test]
    fn other_text_comes_back_unchanged() {
        for text in [
            "rebeccapurple",
            "#abc",
            "#12345g",
            "rgb(256,0,0)",
            "rgb(-1,0,0)",
            "rgb(1,2)",
            "rgb(1,2,3,4,5)",
            "rgba(1,2,3,2)",
            "rgb(101%,0%,0%)",
            "rgb(1,2,3",
            "rgb(1.5,2,3)",
            "",
        ] {
            assert_eq!(hex_color(text), text, "{text}");
        }
    }
}
