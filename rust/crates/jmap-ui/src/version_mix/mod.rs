// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A bar in Evolution when the JMAP services run a different version.
//!
//! After an upgrade, the registry and the factories keep the old module until
//! they exit. The registry writes its version to the account source, and the
//! book and calendar backends give theirs as a capability.

pub mod compare;
pub mod shell_ext;
