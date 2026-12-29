// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The failures of one walk over a folder, and the alerts for the user.
//!
//! A vfunc returns one error, but a walk can meet a different refusal for each
//! row. A refusal that no retry changes also undoes the change of the user, and
//! no later walk reports it again. [`Failures`] thus gives the other reasons to
//! the user in one alert.

use eds_sys::{
    CAMEL_SESSION_ALERT_WARNING, CamelFolder, CamelService, camel_folder_get_full_name,
    camel_folder_get_parent_store, camel_service_ref_session, camel_session_user_alert,
};
use jmap_backend_core::error::message_cstring;
use jmap_backend_core::i18n::translate_with;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;

use crate::connect::StoreError;

/// The largest number of reasons in one alert. A server can name the message in
/// its reason, and then each message has a different one.
const MOST_REASONS: usize = 5;

/// The failures of one walk.
#[derive(Default)]
pub(crate) struct Failures {
    first: Option<StoreError>,
    /// The different reasons after the first one that no retry changes.
    others: Vec<String>,
}

impl Failures {
    pub(crate) fn add(&mut self, problem: StoreError) {
        let Some(first) = &self.first else {
            self.first = Some(problem);
            return;
        };
        if !problem.refuses_retry() {
            return;
        }
        let reason = problem.to_string();
        if reason != first.to_string() && !self.others.contains(&reason) {
            self.others.push(reason);
        }
    }

    pub(crate) fn any(&self) -> bool {
        self.first.is_some()
    }

    /// The first failure, for the error of the vfunc. The user gets the other
    /// reasons in an alert.
    ///
    /// # Safety
    ///
    /// `folder` must point at a live `CamelFolder` with a parent store.
    pub(crate) unsafe fn report(mut self, folder: *mut CamelFolder) -> Option<StoreError> {
        if !self.others.is_empty() {
            if self.others.len() > MOST_REASONS {
                self.others.truncate(MOST_REASONS);
                self.others.push("…".to_owned());
            }
            // SAFETY: the contract above. `read_string` copies the name.
            unsafe {
                let name = read_string(camel_folder_get_full_name(folder)).unwrap_or_default();
                warn_user(
                    folder,
                    &translate_with(
                        // TRANSLATORS: shown when the server refused several changes at the same time, such as read marks or deletions. %1$s is the name of the folder, %2$s is the list of the reasons, one on each line.
                        c"More changes in the folder “%1$s” failed:\n%2$s",
                        &[&name, &self.others.join("\n")],
                    ),
                );
            }
        }
        self.first
    }
}

/// Shows `text` to the user as a warning of the account of `folder`.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder` with a parent store.
pub(crate) unsafe fn warn_user(folder: *mut CamelFolder, text: &str) {
    // SAFETY: the contract above. The folder keeps its store alive.
    unsafe { warn_user_of(camel_folder_get_parent_store(folder).cast(), text) };
}

/// Shows `text` to the user as a warning of the account of `service`.
///
/// # Safety
///
/// `service` must point at a live `CamelService`.
pub(crate) unsafe fn warn_user_of(service: *mut CamelService, text: &str) {
    let message = message_cstring(text);
    // SAFETY: the contract above. `Owned` releases the reference to the session.
    unsafe {
        let Some(session) = Owned::from_raw(camel_service_ref_session(service)) else {
            return;
        };
        camel_session_user_alert(
            session.as_ptr(),
            service,
            CAMEL_SESSION_ALERT_WARNING,
            message.as_ptr(),
        );
    }
}
