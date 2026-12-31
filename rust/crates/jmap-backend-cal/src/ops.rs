// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Implementation bodies for `ECalMetaBackend` sync vfuncs operating over [`CalSync`].
//! Out-parameters are written and transferred to EDS on success; errors are set on failure.

use eds_sys::{
    E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, E_CLIENT_ERROR_NOT_SUPPORTED,
    E_CLIENT_ERROR_PERMISSION_DENIED, EConflictResolution, ETimezoneCache, ICalComponent,
    e_cal_client_error_create, e_client_error_create, time_t,
};
use glib_sys::{GError, GFALSE, GSList, GTRUE, gboolean, gchar};
use jmap_backend_core::error::{
    fail_bool, fail_invalid, invalid_arg_gerror, message_cstring, out_of_sync_gerror,
    refusal as refused_by_server, set_raw_gerror,
};
use jmap_backend_core::i18n::{translate, translate_with};
pub use jmap_backend_core::marshal::on_conflict;
use jmap_backend_core::marshal::{dup_string, read_string, set_out_list, set_out_string};
use jmap_backend_core::origin;
use jmap_backend_core::refused_uploads::{ClientSave, RefusedSave};
use jmap_cal_sync::color::hex_color;
use jmap_cal_sync::{
    Base, CalSync, ComponentInfo, Itip, OnConflict, SyncError, Transfer, Unscheduled, Unsendable,
    edit_base,
};
use jmap_client::Error;
use jmap_proto::State;

use crate::marshal::{self, TimeZones};
use crate::moved_base;
use crate::scheduling::Removal;

/// Outcome of a `get_changes` operation.
#[derive(Debug)]
pub enum Outcome {
    /// Changes were calculated and out-parameters populated.
    Reported,
    /// Changes cannot be calculated; caller chains up to full cache diffing.
    ListInstead,
    /// Operation failed; GError set.
    Failed,
}

/// Lists all existing components in the calendar for `list_existing_sync`.
///
/// `earlier` gives the cached component of an id. Its lines from the event
/// `iCalendar` member stay while the server copy is unchanged.
///
/// # Safety
///
/// Out-parameters and `error` must be valid pointers per EDS vfunc contracts.
pub unsafe fn list_existing(
    sync: &CalSync,
    earlier: &dyn Fn(&str) -> Option<String>,
    out_new_sync_tag: *mut *mut gchar,
    out_existing_objects: *mut *mut GSList,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    tracing::trace!(account_id, calendar_id, "list_existing vfunc entered");
    tracing::debug!(
        account_id,
        calendar_id,
        "listing existing calendar components"
    );
    let (state, components) = match sync.list_existing_with_earlier(earlier) {
        Ok(listed) => listed,
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                ?failure,
                "listing existing calendar components failed"
            );
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            return unsafe { fail_bool(error, &failure, to_gerror) };
        }
    };

    tracing::debug!(
        account_id,
        calendar_id,
        state = state.as_str(),
        count = components.len(),
        "listed existing calendar components"
    );

    // SAFETY: Out-parameter allocations transfer ownership to caller. Outputs
    // are assigned after all fallible allocations succeed.
    unsafe {
        let existing_objects =
            (!out_existing_objects.is_null()).then(|| marshal::info_list(&components));
        let new_sync_tag = (!out_new_sync_tag.is_null()).then(|| dup_string(state.as_str()));

        if let Some(list) = existing_objects {
            *out_existing_objects = list;
        }
        if let Some(tag) = new_sync_tag {
            *out_new_sync_tag = tag;
        }
    }
    GTRUE
}

/// Computes component changes since `last_sync_tag` for `get_changes_sync`.
///
/// Returns [`Outcome::ListInstead`] if `last_sync_tag` is absent or the server
/// returns `cannotCalculateChanges` (RFC 8620 §5.2). `earlier` is as in [`list_existing`].
///
/// # Safety
///
/// Follows safety requirements of [`list_existing`]. `last_sync_tag` must be null or point to a valid NUL-terminated string.
#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
pub unsafe fn get_changes(
    sync: &CalSync,
    earlier: &dyn Fn(&str) -> Option<String>,
    last_sync_tag: *const gchar,
    _is_repeat: gboolean,
    out_new_sync_tag: *mut *mut gchar,
    out_repeat: *mut gboolean,
    _out_created_objects: *mut *mut GSList,
    out_modified_objects: *mut *mut GSList,
    out_removed_objects: *mut *mut GSList,
    error: *mut *mut GError,
) -> Outcome {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    tracing::trace!(account_id, calendar_id, "get_changes vfunc entered");
    // SAFETY: Caller guarantees valid string or null.
    let Some(tag) = (unsafe { read_string(last_sync_tag) }) else {
        tracing::debug!(
            account_id,
            calendar_id,
            "get_changes called with no last_sync_tag; listing calendar instead"
        );
        return Outcome::ListInstead;
    };

    tracing::debug!(
        account_id,
        calendar_id,
        last_sync_tag = tag.as_str(),
        "getting calendar changes"
    );

    let changes = match sync.get_changes_with_earlier(&State::from(tag), earlier) {
        Ok(changes) => changes,
        Err(failure) if failure.is_cannot_calculate_changes() => {
            tracing::debug!(
                account_id,
                calendar_id,
                "server cannot calculate changes; listing calendar instead"
            );
            return Outcome::ListInstead;
        }
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                ?failure,
                "getting calendar changes failed"
            );
            // SAFETY: `error` satisfies set_raw_gerror contract.
            unsafe { set_raw_gerror(error, to_gerror(&failure)) };
            return Outcome::Failed;
        }
    };

    tracing::debug!(
        account_id,
        calendar_id,
        new_sync_tag = changes.new_state.as_str(),
        changed_count = changes.changed.len(),
        removed_count = changes.removed.len(),
        "reported calendar changes"
    );

    // SAFETY: Out-parameter allocations transfer ownership to caller. Outputs
    // are assigned after all fallible allocations succeed.
    unsafe {
        let modified =
            (!out_modified_objects.is_null()).then(|| marshal::info_list(&changes.changed));
        let removed =
            (!out_removed_objects.is_null()).then(|| marshal::removed_info_list(&changes.removed));
        let new_sync_tag =
            (!out_new_sync_tag.is_null()).then(|| dup_string(changes.new_state.as_str()));

        if let Some(list) = modified {
            *out_modified_objects = list;
        }
        if let Some(list) = removed {
            *out_removed_objects = list;
        }
        if let Some(tag) = new_sync_tag {
            *out_new_sync_tag = tag;
        }
        // Paging occurs inside CalSync::get_changes; signal completion to EDS.
        if !out_repeat.is_null() {
            *out_repeat = GFALSE;
        }
    }
    Outcome::Reported
}

/// Loads a component by UID for `load_component_sync`.
///
/// The component carries the stamp of its server version. The new extra keeps the
/// versions of `extra`, the cached one, for an editor that is still open.
///
/// # Safety
///
/// Follows safety requirements of [`list_existing`]. `uid` and `extra` must be null or point to a valid NUL-terminated string.
pub unsafe fn load_component(
    sync: &CalSync,
    uid: *const gchar,
    extra: *const gchar,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Caller satisfies `load_component_with_retry`'s contract by this function's own.
    unsafe {
        load_component_with_retry(sync, uid, extra, out_component, out_extra, &mut None, error)
    }
}

/// As [`load_component`], setting `retry_uid` to the resolved JMAP id when an
/// attachment failed to download transiently.
///
/// # Safety
///
/// As [`load_component`].
pub(crate) unsafe fn load_component_with_retry(
    sync: &CalSync,
    uid: *const gchar,
    extra: *const gchar,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    retry_uid: &mut Option<String>,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    // SAFETY: Caller guarantees valid strings or null, and valid out-parameters and error slot.
    unsafe {
        let (uid, previous) = (read_string(uid), read_string(extra));
        let Some(uid) = uid else {
            tracing::debug!(
                account_id,
                calendar_id,
                "component was asked for without an identifier"
            );
            return fail_invalid(error, "a component was asked for without an identifier");
        };

        tracing::debug!(
            account_id,
            calendar_id,
            uid = uid.as_str(),
            "loading component"
        );

        // The cached component keeps its lines from the `iCalendar` member while the server copy is unchanged.
        let earlier = previous
            .as_deref()
            .and_then(|previous| edit_base::versions_of(previous).into_iter().next());
        let loaded = match sync.load_component_status(&uid, earlier.as_deref()) {
            Ok(loaded) => loaded,
            Err(failure) => {
                tracing::debug!(
                    account_id,
                    calendar_id,
                    uid = uid.as_str(),
                    ?failure,
                    "loading component failed"
                );
                return fail_bool(error, &failure, to_gerror);
            }
        };

        let ok = give_component(
            sync,
            &loaded.info,
            previous.as_deref(),
            out_component,
            out_extra,
            error,
        );
        if ok != GFALSE && loaded.retry_files {
            *retry_uid = Some(loaded.info.uid);
        }
        ok
    }
}

/// Loads the component that a save just read, for `load_component_sync`.
///
/// `extra` is the one that the save returned. Its most recent version is the server copy.
/// When `reload` is true (a refresh ran since the save), this tries the server first and
/// falls back to the saved copy on any error other than `NotFound`.
///
/// # Safety
///
/// As [`load_component`].
pub unsafe fn load_saved_component(
    sync: &CalSync,
    uid: *const gchar,
    extra: *const gchar,
    reload: bool,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Caller satisfies `load_saved_component_with_retry`'s contract by this function's own.
    unsafe {
        load_saved_component_with_retry(
            sync,
            uid,
            extra,
            reload,
            out_component,
            out_extra,
            &mut None,
            error,
        )
    }
}

/// As [`load_saved_component`], setting `retry_uid` as [`load_component_with_retry`]
/// does after a load from the server.
///
/// # Safety
///
/// As [`load_component`].
#[allow(clippy::too_many_arguments)] // As `load_saved_component`.
pub(crate) unsafe fn load_saved_component_with_retry(
    sync: &CalSync,
    uid: *const gchar,
    extra: *const gchar,
    reload: bool,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    retry_uid: &mut Option<String>,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: the caller guarantees valid strings or NULL, and valid out-parameters and error slot.
    unsafe {
        let (id, previous) = (read_string(uid), read_string(extra));
        let saved = previous
            .as_deref()
            .and_then(|previous| edit_base::versions_of(previous).into_iter().next());
        let (Some(id), Some(icalendar)) = (id, saved) else {
            return load_component_with_retry(
                sync,
                uid,
                extra,
                out_component,
                out_extra,
                retry_uid,
                error,
            );
        };
        let mut retry_files = false;
        let reloaded = match reload {
            true => match sync.load_component_status(&id, Some(&icalendar)) {
                Ok(loaded) => {
                    retry_files = loaded.retry_files;
                    Some(loaded.info)
                }
                Err(failure @ SyncError::NotFound(_)) => {
                    return fail_bool(error, &failure, to_gerror);
                }
                Err(failure) => {
                    tracing::warn!(
                        uid = id.as_str(),
                        ?failure,
                        "reloading just-saved component after concurrent refresh failed; using saved copy"
                    );
                    None
                }
            },
            false => None,
        };
        let info = reloaded.unwrap_or_else(|| ComponentInfo {
            uid: id,
            revision: edit_base::revision_of(&icalendar),
            icalendar,
        });
        let ok = give_component(
            sync,
            &info,
            previous.as_deref(),
            out_component,
            out_extra,
            error,
        );
        if ok != GFALSE && retry_files {
            *retry_uid = Some(info.uid);
        }
        ok
    }
}

/// Gives EDS the component of `info` and its new extra.
///
/// # Safety
///
/// `out_component`, `out_extra` and `error` must be NULL or valid for one write.
unsafe fn give_component(
    sync: &CalSync,
    info: &ComponentInfo,
    previous: Option<&str>,
    out_component: *mut *mut ICalComponent,
    out_extra: *mut *mut gchar,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    let uid = &info.uid;
    let component = marshal::component_from_ical(&marshal::stamped(info));
    // SAFETY: `out_component`, `out_extra`, and `error` satisfy this function's contract.
    unsafe {
        if component.is_null() {
            tracing::debug!(
                account_id,
                calendar_id,
                uid = uid.as_str(),
                "component could not be rendered as iCalendar"
            );
            return fail_invalid(
                error,
                &format!("the event {uid} could not be rendered as iCalendar"),
            );
        }

        tracing::debug!(
            account_id,
            calendar_id,
            uid = uid.as_str(),
            revision = info.revision.as_str(),
            "loaded component"
        );

        if out_component.is_null() {
            marshal::component_unref(component);
        } else {
            *out_component = component;
        }
        // EDS stores the extra with the component and gives it back as the base of an edit.
        set_out_string(out_extra, &edit_base::extra(&info.icalendar, previous));
    }
    GTRUE
}

/// Creates or updates a component for `save_component_sync`.
///
/// `itip` controls server meeting invitation dispatch. An edit with `extra` (the
/// versions that [`load_component`] stored) patches only the properties that the
/// user changed since the version that the stamp of the edit names. It resolves a
/// conflict as `conflict_resolution` asks. A received change has no base: it
/// replaces the event.
///
/// `refused` gets the reason if a later try of the same save gets the same answer.
/// `sent` gets the text of a new event if the server can have it. If the save
/// then fails, the caller gives this text as the `extra` of the next try.
///
/// # Safety
///
/// Follows safety requirements of [`list_existing`]. `instances` must be a valid GSList of `ECalComponent *`,
/// `extra` null or a valid NUL-terminated string, and `zones` null or a valid `ETimezoneCache`.
#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
pub unsafe fn save_component(
    sync: &CalSync,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    instances: *const GSList,
    extra: *const gchar,
    zones: *mut ETimezoneCache,
    itip: Itip,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    refused: &mut Option<RefusedSave>,
    sent: &mut Option<String>,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Caller satisfies `save_component_with_retry`'s contract by this function's own.
    unsafe {
        save_component_with_retry(
            sync,
            overwrite_existing,
            conflict_resolution,
            instances,
            extra,
            &marshal::time_zones_of(instances, zones),
            itip,
            false,
            out_new_uid,
            out_new_extra,
            refused,
            sent,
            &mut None,
            &mut Vec::new(),
            error,
        )
    }
}

/// As [`save_component`], setting `retry_uid` to the saved JMAP id when an
/// attachment failed to download transiently.
///
/// `lost_occurrences` gets the titles of [`LoadedComponent::lost_occurrences`].
///
/// `moves_here` tells that the event waits for its deletion from another calendar. Then the
/// save also adds it to this one.
///
/// # Safety
///
/// As [`save_component`].
#[allow(clippy::too_many_arguments)] // C vfunc signature requires all parameters.
pub(crate) unsafe fn save_component_with_retry(
    sync: &CalSync,
    overwrite_existing: gboolean,
    conflict_resolution: EConflictResolution,
    instances: *const GSList,
    extra: *const gchar,
    zones: &TimeZones,
    itip: Itip,
    moves_here: bool,
    out_new_uid: *mut *mut gchar,
    out_new_extra: *mut *mut gchar,
    refused: &mut Option<RefusedSave>,
    sent: &mut Option<String>,
    retry_uid: &mut Option<String>,
    lost_occurrences: &mut Vec<String>,
    error: *mut *mut GError,
) -> gboolean {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    tracing::trace!(account_id, calendar_id, "save_component vfunc entered");
    let is_overwrite = overwrite_existing != GFALSE;

    // SAFETY: Caller guarantees valid GSList shape.
    let Some(mut saved) = (unsafe { marshal::icalendar_with_zones(instances, zones) }) else {
        tracing::debug!(
            account_id,
            calendar_id,
            "component to save has no master instance to send"
        );
        let reason = if instances.is_null() {
            "there is no event to save".to_owned()
        } else {
            day_without_series()
        };
        *refused = Some(RefusedSave::Because(reason.clone()));
        // SAFETY: `error` satisfies fail_invalid contract.
        return unsafe { fail_invalid(error, &reason) };
    };

    // SAFETY: the caller guarantees a valid string or NULL.
    let mut extra = unsafe { read_string(extra) };
    let kept = extra.as_deref().unwrap_or_default();
    if let Some(text) = jmap_cal_sync::in_zone_of_series(&saved.icalendar, kept) {
        saved.icalendar = text;
    }
    // The stamp never goes to the server.
    let (icalendar, _) = edit_base::unstamp(&saved.icalendar);
    let (icalendar, _) = edit_base::without_property(&icalendar, EDITION);
    let (icalendar, given_base) = edit_base::without_property(&icalendar, GIVEN_BASE);
    let here = origin::of_client(sync.client(), sync.account_id());
    let given_base = given_base.and_then(|value| moved_base::decoded(&value, &here));
    let kept = extra.as_deref().unwrap_or_default();
    let stamp = edit_base::oldest_stamp(&saved.icalendar, kept);
    // The editor of an event that moves here can stay open, and its next save needs this version.
    let shown_before_move = stamp.as_deref().and_then(|stamp| {
        let version = edit_base::base_for(given_base.as_deref(), Some(stamp));
        version.ok().flatten()
    });
    let given_sent = moved_base::sent_for(&icalendar, &here).and_then(|(given, uid)| {
        let given = edit_base::with_sent_of(&given, extra.as_deref().unwrap_or_default());
        let base = base_after_create(sync, &given, &uid)?;
        Some((base, uid))
    });
    let (icalendar, _) = edit_base::without_property(&icalendar, GIVEN_SENT);
    let (mut icalendar, given_uid) = edit_base::without_property(&icalendar, GIVEN_UID);

    // EDS calls the first offline edit of an occurrence a create, also in a row of the server.
    let edited_row = saved.uid.clone().filter(|_| {
        !is_overwrite && given_uid.is_none() && extra.as_deref().is_some_and(has_version)
    });
    let existing_uid = if !is_overwrite {
        // Local UID is ignored on create; server assigns identifier.
        None
    } else {
        match saved.uid {
            Some(uid) => Some(uid),
            // Editing without a UID would duplicate rather than update; report invalid argument.
            None => {
                tracing::debug!(
                    account_id,
                    calendar_id,
                    "component was edited without an identifier"
                );
                // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
                return unsafe {
                    fail_invalid(error, "a component was edited without an identifier")
                };
            }
        }
    };

    // An occurrence from an open editor can be older than the other rows of the series.
    let is_from_editor = given_base.is_none() && given_sent.is_none() && given_uid.is_none();
    let is_edit = existing_uid.is_some() || edited_row.is_some();
    let kept = extra.as_deref().filter(|_| is_from_editor);
    let unknown =
        kept.and_then(|kept| jmap_cal_sync::unknown_stamp_of_series(&saved.icalendar, kept));
    let stamp = unknown.or(stamp);
    let given_base = given_base.or_else(|| {
        let extra = extra.as_deref().filter(|_| is_from_editor && is_edit)?;
        jmap_cal_sync::base_of_rows(&saved.icalendar, extra)
    });

    // A series that moved here can be a new event, and its occurrences then come as edits.
    let given_base = given_base.and_then(|given| {
        let id = existing_uid.as_deref();
        let base = edit_base::versions_of(&given).into_iter().next()?;
        let is_same = id.is_none_or(|id| moved_base::is_version_of(&base, id));
        let extra = extra.as_deref().unwrap_or_default();
        is_same.then(|| (base, edit_base::with_sent_of(&given, extra)))
    });

    // An update with no answer can be on the server.
    let after_sent = |uid: &str, base: String, extra: &str| {
        let sent = edit_base::sent_after(extra, &base);
        sync.version_after(uid, &base, &sent).unwrap_or(base)
    };
    // A create has no base. A received change has one only when EDS merged it into a cached copy.
    let base_icalendar = match (&existing_uid, itip) {
        // The cache does not have the version of an event that moved here.
        (Some(uid), Itip::Send | Itip::Suppress) if given_base.is_some() => {
            given_base.map(|(base, given)| after_sent(uid, base, &given))
        }
        (None, Itip::Send | Itip::Suppress) if given_base.is_some() => {
            // Only the event with the id of the base joins this calendar.
            let id = given_uid.as_deref().map(jmap_cal_sync::unescaped_text);
            let id = id.or_else(|| edited_row.clone());
            given_base.map(|(base, given)| match id {
                Some(id) if moved_base::is_version_of(&base, &id) => after_sent(&id, base, &given),
                _ => base,
            })
        }
        // An occurrence of a new series that moved here comes after the series.
        (Some(_), Itip::Send | Itip::Suppress) if given_sent.is_some() => {
            given_sent.as_ref().map(|(sent, _)| sent.clone())
        }
        (None, _) => None,
        (Some(_), Itip::Received { .. }) if stamp.is_none() => None,
        (Some(uid), _) => match edit_base::base_for(extra.as_deref(), stamp.as_deref()) {
            Ok(base) => {
                let extra = extra.as_deref().unwrap_or_default();
                base.map(|base| after_sent(uid, base, extra))
            }
            Err(_) => {
                tracing::debug!(
                    account_id,
                    calendar_id,
                    uid = uid.as_str(),
                    stamp = stamp.as_deref(),
                    "the edited copy names a version that the cache no longer keeps"
                );
                let failure = SyncError::OutOfSync(uid.clone());
                *refused = refused_save(&failure);
                // SAFETY: `error` satisfies fail_bool contract.
                return unsafe { fail_bool(error, &failure, to_gerror) };
            }
        },
    };
    let base = base_icalendar.as_deref().map(|icalendar| Base {
        icalendar,
        on_conflict: on_conflict(conflict_resolution),
    });

    tracing::debug!(
        account_id,
        calendar_id,
        overwrite_existing = is_overwrite,
        existing_uid = existing_uid.as_deref(),
        ?itip,
        has_base = base.is_some(),
        "saving component"
    );

    let sent_before = sent.clone();
    let saved = match &existing_uid {
        // Only the text of a move or a copy has this property.
        Some(uid) if given_uid.is_some() => {
            sync.save_returned_component_status(base, &icalendar, uid, itip)
        }
        Some(uid) if moves_here => sync.save_moved_component_status(base, &icalendar, uid, itip),
        // An upload has no client that removes the event from another calendar next.
        Some(uid) if ClientSave::runs() && !matches!(itip, Itip::Received { .. }) => {
            sync.save_shown_component_status(base, &icalendar, uid, itip)
        }
        Some(uid) => sync.save_component_since_status(base, &icalendar, Some(uid), itip),
        None => {
            // The row of a new event has no server version, only the text of an upload with no answer.
            // The row of an edited occurrence has versions, and an open editor can need them.
            let has_versions = edited_row.is_some()
                && stamp.is_some()
                && edit_base::base_for(extra.as_deref(), stamp.as_deref()).is_ok();
            let earlier = match itip {
                Itip::Received { .. } => None,
                Itip::Send | Itip::Suppress if has_versions => extra.clone(),
                Itip::Send | Itip::Suppress => extra.take(),
            };
            let earlier = earlier.and_then(|extra| {
                let (uid, _) = sent_name(&extra)?;
                Some((base_after_create(sync, &extra, &uid)?, uid))
            });
            let (earlier, sent_uid) = earlier.unzip();
            // An editor that was open during an upload gives the text that it showed.
            let shown = edited_row.as_ref().zip(base);
            let shown = shown.filter(|(row, base)| moved_base::is_version_of(base.icalendar, row));
            // Another client can have taken back the changes of an older occurrence. The edit
            // then has no value to give way to.
            let gives_way = has_versions && shown.is_none();
            let earlier = shown.map(|(_, base)| base.icalendar.to_owned()).or(earlier);
            let transfer = match (&given_sent, itip) {
                (_, Itip::Received { .. }) => Ok(Transfer::Create),
                (Some((_, uid)), _) => {
                    // The event keeps the uid of that create.
                    let (text, _) = edit_base::without_property(&icalendar, "X-JMAP-UID");
                    icalendar = edit_base::with_property(&text, "VEVENT", "X-JMAP-UID", uid);
                    let id = sync.in_account(uid);
                    id.map(|id| id.map_or(Transfer::Create, Transfer::Join))
                }
                (None, _) => {
                    transfer_of(sync, &icalendar, given_uid.as_deref(), sent_uid.as_deref())
                }
            };
            // An upload from this calendar is newer than the one from the calendar before.
            let sent_base = given_sent.as_ref().map(|(sent, _)| Base {
                icalendar: earlier.as_ref().unwrap_or(sent),
                on_conflict: OnConflict::KeepLocal,
            });
            // The create came after the move that brought a server version of the original.
            let base = sent_base.or(base);
            let joined = match transfer {
                Err(failure) => Some(Err(failure)),
                Ok(Transfer::Create) => None,
                Ok(Transfer::Copy(uid)) => {
                    let (text, _) = edit_base::without_property(&icalendar, "X-JMAP-UID");
                    icalendar = edit_base::with_property(&text, "VEVENT", "X-JMAP-UID", &uid);
                    None
                }
                Ok(Transfer::Join(id)) => {
                    match sync.save_joined_component_status(base, &id, &icalendar, itip) {
                        // The original is gone since the query, so this is a new event.
                        Err(failure) if failure.is_not_found() => None,
                        joined => Some(joined),
                    }
                }
            };
            joined.unwrap_or_else(|| {
                // EDS decides only about an event that the server has. A new event is only here.
                let on_conflict = if gives_way {
                    on_conflict(conflict_resolution)
                } else {
                    OnConflict::KeepLocal
                };
                let earlier = earlier.as_deref().map(|icalendar| Base {
                    icalendar,
                    on_conflict,
                });
                sync.save_new_component_status(earlier, &icalendar, itip, &mut || {
                    *sent = Some(icalendar.clone());
                })
            })
        }
    };
    let loaded = match saved {
        Ok(loaded) => loaded,
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                overwrite_existing = is_overwrite,
                existing_uid = existing_uid.as_deref(),
                ?failure,
                "saving component failed"
            );
            if refused_by_answer(&failure) {
                *sent = sent_before;
            }
            *refused = refused_save(&failure);
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            return unsafe { fail_bool(error, &failure, to_gerror) };
        }
    };
    *lost_occurrences = loaded.lost_occurrences;
    let info = loaded.info;
    if loaded.retry_files {
        *retry_uid = Some(info.uid.clone());
    }

    tracing::debug!(
        account_id,
        calendar_id,
        uid = info.uid.as_str(),
        revision = info.revision.as_str(),
        "saved component"
    );

    let mut new_extra = edit_base::extra(&info.icalendar, extra.as_deref());
    if let Some(shown) =
        shown_before_move.filter(|shown| moved_base::is_version_of(shown, &info.uid))
    {
        new_extra = edit_base::with_base(&new_extra, &shown);
    }
    // SAFETY: the out-parameters receive ownership of the allocated strings.
    unsafe {
        set_out_string(out_new_uid, &info.uid);
        set_out_string(out_new_extra, &new_extra);
    }
    GTRUE
}

/// The property that `backend.rs` adds to an event that Evolution moves or copies here.
pub(crate) const GIVEN_UID: &str = "X-JMAP-GIVEN-UID";

/// The property with the server version of an event that Evolution moves here, as Base64.
///
/// In an edit from an editor that was open during an upload, it has the text of that editor.
///
/// See [`moved_base`]. The server never gets it.
pub(crate) const GIVEN_BASE: &str = "X-JMAP-GIVEN-BASE";

/// The property with the text that a create with no answer sent for an event that then moves
/// here, as Base64.
///
/// See [`moved_base`]. The server never gets it.
pub(crate) const GIVEN_SENT: &str = "X-JMAP-GIVEN-SENT";

/// The property that marks the extra of an event that came back over its waiting deletion.
///
/// The extra is then the text of a create with no answer, and no server version.
const CREATED_AGAIN: &str = "X-JMAP-CREATED-AGAIN";

/// The extra for an event that came back, whose create sent `sent` and got no answer.
pub(crate) fn extra_of_return(sent: &str) -> String {
    edit_base::with_property(sent, "VEVENT", CREATED_AGAIN, "TRUE")
}

/// Whether `extra` is from [`extra_of_return`].
pub(crate) fn is_extra_of_return(extra: &str) -> bool {
    let sent = edit_base::versions_of(extra).into_iter().next();
    sent.is_some_and(|sent| {
        edit_base::without_property(&sent, CREATED_AGAIN)
            .1
            .is_some()
    })
}

/// Whether `extra` has a server version, or for a new event the text of a create.
///
/// The row of a moved event can have only updates with no answer.
pub(crate) fn has_version(extra: &str) -> bool {
    !edit_base::versions_of(extra).is_empty()
}

/// The uid and the title in the create with no answer whose text is in `extra`.
pub(crate) fn sent_name(extra: &str) -> Option<(String, String)> {
    let sent = edit_base::versions_of(extra).into_iter().next()?;
    jmap_cal_sync::created_name(&sent)
}

/// The base of the next save of the event `uid`, whose create got no answer.
///
/// `extra` has the text of that create, and of the updates after it that also got no answer.
fn base_after_create(sync: &CalSync, extra: &str, uid: &str) -> Option<String> {
    let sent = edit_base::versions_of(extra).into_iter().next()?;
    let updates = edit_base::sent_after(extra, &sent);
    let shown = if updates.is_empty() {
        None
    } else {
        // The save asks the server again, and reports an error.
        let id = sync.in_account(uid).ok().flatten();
        id.and_then(|id| sync.version_after(&id, &sent, &updates))
    };
    Some(shown.unwrap_or_else(|| without_private(&sent)))
}

/// The property with the name of a text that waits for its upload, see [`jmap_backend_core::editions`].
///
/// The server never gets it.
pub(crate) const EDITION: &str = "X-JMAP-EDITION";

/// `text` without the properties that `backend.rs` adds.
pub(crate) fn without_private(text: &str) -> String {
    let (text, _) = edit_base::without_property(text, EDITION);
    let (text, _) = edit_base::without_property(&text, GIVEN_SENT);
    let (text, _) = edit_base::without_property(&text, GIVEN_BASE);
    let (text, _) = edit_base::without_property(&text, CREATED_AGAIN);
    edit_base::without_property(&text, GIVEN_UID).0
}

/// `text` with the stamp and the properties of `backend.rs` that `row` has, and no others.
///
/// Without them, the save does not find an event that came from another calendar.
pub(crate) fn with_private_of(text: &str, row: &str) -> String {
    const UID: &str = "X-JMAP-UID";
    let text = edit_base::unstamp(&without_private(text)).0;
    let mut text = edit_base::without_property(&text, UID).0;
    if let Some(stamp) = edit_base::unstamp(row).1 {
        text = edit_base::stamp(&text, "VEVENT", &stamp);
    }
    for name in [
        UID,
        EDITION,
        GIVEN_SENT,
        GIVEN_BASE,
        CREATED_AGAIN,
        GIVEN_UID,
    ] {
        if let Some(value) = edit_base::without_property(row, name).1 {
            text = edit_base::with_property(&text, "VEVENT", name, &value);
        }
    }
    text
}

/// How the new event `icalendar` gets into the calendar, if Evolution moved or copied it.
///
/// `sent` is the uid in an earlier create of the event that got no answer.
fn transfer_of(
    sync: &CalSync,
    icalendar: &str,
    given_uid: Option<&str>,
    sent: Option<&str>,
) -> Result<Transfer, SyncError> {
    match (given_uid, jmap_cal_sync::created_name(icalendar)) {
        (Some(given), Some((uid, _))) => {
            let given = jmap_cal_sync::unescaped_text(given);
            sync.transfer(&uid, &given, sent)
        }
        // The client did not keep our properties, so the text has the uid of the row.
        (None, Some((uid, _))) => match sent.filter(|sent| *sent != uid) {
            Some(sent) if sync.holding(sent)?.is_some() => Ok(Transfer::Copy(sent.to_owned())),
            _ => Ok(Transfer::Create),
        },
        _ => Ok(Transfer::Create),
    }
}

/// Destroys a component for `remove_component_sync`.
///
/// `refused` gets the reason if the server refused the removal and a later try cannot succeed.
///
/// # Safety
///
/// Follows safety requirements of [`list_existing`]. `uid` must be null or point to a valid NUL-terminated string.
pub unsafe fn remove_component(
    sync: &CalSync,
    uid: *const gchar,
    removal: impl Into<Removal>,
    refused: &mut Option<String>,
    error: *mut *mut GError,
) -> gboolean {
    let removal = removal.into();
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    // SAFETY: Caller guarantees valid string or null.
    let raw_uid = unsafe { read_string(uid) };
    tracing::trace!(
        account_id,
        calendar_id,
        uid = raw_uid.as_deref(),
        "remove_component vfunc entered"
    );
    let Some(uid) = raw_uid else {
        tracing::debug!(
            account_id,
            calendar_id,
            "component was removed without an identifier"
        );
        // SAFETY: `error` satisfies fail_invalid contract.
        return unsafe { fail_invalid(error, "a component was removed without an identifier") };
    };

    tracing::debug!(
        account_id,
        calendar_id,
        uid = uid.as_str(),
        ?removal,
        "removing component"
    );

    let removed = match removal {
        Removal::ThisCalendar(itip) => sync.remove_component_with(&uid, itip),
        Removal::Cancelled => sync.remove_cancelled(&uid),
        Removal::Moved(to, itip) => sync.remove_moved(&uid, &to, itip),
    };
    match removed {
        Ok(()) => {
            tracing::debug!(
                account_id,
                calendar_id,
                uid = uid.as_str(),
                "removed component"
            );
            GTRUE
        }
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                uid = uid.as_str(),
                ?failure,
                "removing component failed"
            );
            *refused = match &failure {
                SyncError::Client(failure) => refused_by_server(failure).map(str::to_owned),
                SyncError::Unscheduled(reason) => Some(unscheduled(reason)),
                _ => None,
            };
            // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
            unsafe { fail_bool(error, &failure, to_gerror) }
        }
    }
}

/// What happened to a noted deletion of an event whose create had no answer.
pub(crate) enum LateRemoval {
    /// The server does not have the event, or the user sees it and kept it.
    Done,
    /// The server refused for good, with this reason for the user.
    Refused(String),
    /// A later try can succeed.
    Failed(SyncError),
}

/// Removes the event with the uid `uid`, if the server has it.
///
/// Keeps an event if `is_wanted` is false for its id. `removal_of` tells how the event with
/// an id goes.
pub(crate) fn remove_created(
    sync: &CalSync,
    uid: &str,
    removal_of: impl Fn(&str) -> Removal,
    is_wanted: impl Fn(&str) -> bool,
) -> LateRemoval {
    let removed = sync.holding(uid).and_then(|id| {
        let Some(id) = id.filter(|id| is_wanted(id)) else {
            return Ok(());
        };
        match removal_of(&id) {
            Removal::ThisCalendar(itip) => sync.remove_component_with(&id, itip),
            Removal::Cancelled => sync.remove_cancelled(&id),
            Removal::Moved(to, itip) => sync.remove_moved(&id, &to, itip),
        }
    });
    let Err(failure) = removed else {
        return LateRemoval::Done;
    };
    tracing::debug!(uid, ?failure, "removing an event that has no row failed");
    match refused_save(&failure) {
        Some(RefusedSave::Deleted) => LateRemoval::Done,
        Some(RefusedSave::Because(reason)) => LateRemoval::Refused(reason),
        None => LateRemoval::Failed(failure),
    }
}

/// A declined event that the server still has, because its removal failed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PendingRemoval {
    /// The server and the account of the event: another server can use the same id.
    pub origin: String,
    /// The server id of the event.
    pub uid: String,
}

/// Sends the user's answer from a mail, and returns the id of its event.
///
/// The text does not have the changed days of a declined series, so a save of the text would
/// remove them. Only an event that the server does not have is saved.
fn answer_mail(sync: &CalSync, icalendar: &str, cached: bool) -> Result<String, SyncError> {
    match sync.answer_known(icalendar, cached) {
        Ok(Some(id)) => return Ok(id),
        Ok(None) | Err(SyncError::NotFound(_)) => {}
        Err(failure) => return Err(failure),
    }
    sync.save_component_with(icalendar, None, Itip::Received { reply: true })
        .map(|info| info.uid)
}

/// Sends the user's answer in `icalendar` to its organizer.
///
/// The server keeps the event only if `cached`. Else EDS stores nothing, so
/// the server must not. When `!cached`, if the cleanup removal fails
/// transiently after the answer succeeded, `pending_removal` receives the
/// event so a later refresh can remove it before fetching changes.
pub fn answer_outcome(
    sync: &CalSync,
    icalendar: &str,
    cached: bool,
    pending_removal: &mut Option<PendingRemoval>,
) -> Result<(), SyncError> {
    let outcome = match sync.answer_occurrences(icalendar) {
        Ok(Some(_)) => Ok(()),
        Err(failure) => Err(failure),
        Ok(None) if jmap_cal_sync::is_reply(icalendar) => {
            sync.answer_known(icalendar, true).map(|_| ())
        }
        Ok(None) => answer_mail(sync, icalendar, cached).and_then(|id| {
            if cached {
                Ok(())
            } else {
                sync.remove_component_with(&id, Itip::Received { reply: false })
                    .inspect_err(|failure| {
                        let permanent = matches!(
                            failure,
                            SyncError::Client(err) if refused_by_server(err).is_some()
                        );
                        if !permanent {
                            *pending_removal = Some(PendingRemoval {
                                origin: origin::of_client(sync.client(), sync.account_id()),
                                uid: id,
                            });
                        }
                    })
            }
        }),
    };
    tracing::debug!(
        cached,
        ok = outcome.is_ok(),
        pending_removal = pending_removal.as_ref().map(|event| event.uid.as_str()),
        "sent the answer to an invitation"
    );
    outcome
}

/// Sends the user's answer in `icalendar` to its organizer, for `receive_objects_sync`.
///
/// The server keeps the event only if `cached`. Else EDS stores nothing, so the server must not.
/// An answer to occurrences only goes into the series on the server, which stays.
///
/// # Safety
///
/// `error` must be null or a valid `GError **`.
pub unsafe fn answer(
    sync: &CalSync,
    icalendar: &str,
    cached: bool,
    error: *mut *mut GError,
) -> gboolean {
    let mut pending_removal = None;
    match answer_outcome(sync, icalendar, cached, &mut pending_removal) {
        Ok(()) => GTRUE,
        // SAFETY: `error` is NULL or a valid `GError **`, by this function's contract.
        Err(failure) => unsafe { fail_bool(error, &failure, to_gerror) },
    }
}

/// The message for a deletion made offline that the server refused with `reason`.
pub(crate) fn removal_refused(title: &str, reason: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when an event that the user deleted offline is back in the calendar. %1$s is the title of the event and %2$s is the reason from the server.
        c"The server did not delete the event “%1$s”: %2$s",
        &[title, reason],
    )
}

/// The message for a save made offline that the server refused with `reason`.
pub(crate) fn save_refused(title: &str, reason: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when the server refuses an event that the user added or changed offline. %1$s is the title of the event and %2$s is the reason.
        c"The server did not accept the event “%1$s”, so your change is only on this computer: %2$s",
        &[title, reason],
    )
}

/// The message for an offline change of an event that another client deleted.
pub(crate) fn changed_after_deletion(title: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when the user changed an event offline, and the event is no longer on the server. %1$s is the title of the event.
        c"The event “%1$s” was deleted on the server, so your change to it was not saved",
        &[title],
    )
}

/// The message for an event that goes to the server without a file that nobody has.
pub(crate) fn saved_without_file(title: &str, name: &str) -> String {
    translate_with(
        // TRANSLATORS: shown when an event with an attachment waited for its upload, and somebody deleted the file. %1$s is the title of the event and %2$s is the name of the file.
        c"The event “%1$s” was saved without the file “%2$s”, because the file is no longer on this computer",
        &[title, name],
    )
}

fn refused_save(failure: &SyncError) -> Option<RefusedSave> {
    let reason = match failure {
        SyncError::NotFound(_) => return Some(RefusedSave::Deleted),
        SyncError::Client(
            Error::Protocol(_) | Error::TooLarge { .. } | Error::RequestTooLarge { .. },
        )
        | SyncError::ICal(_)
        | SyncError::OutOfSync(_) => failure.to_string(),
        SyncError::Client(error) => refused_by_server(error)?.to_owned(),
        SyncError::Unsendable(reason) => refusal(reason),
        SyncError::Unscheduled(reason) => unscheduled(reason),
        SyncError::OwnMeeting => own_meeting(),
        SyncError::AttachmentTooLarge {
            filename,
            size,
            limit,
        } => attachment_too_large(filename, *size, *limit),
        SyncError::TooManyParticipants { count, limit } => too_many_participants(*count, *limit),
    };
    Some(RefusedSave::Because(reason))
}

/// Whether the server gave an answer that it did not make the event.
fn refused_by_answer(failure: &SyncError) -> bool {
    matches!(
        failure,
        SyncError::Client(Error::Set(_))
            | SyncError::Unscheduled(_)
            | SyncError::TooManyParticipants { .. }
    )
}

/// Allocates a `GError` for `failure`, mapping `NotFound` to `E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND`.
pub fn to_gerror(failure: &SyncError) -> *mut GError {
    match failure {
        SyncError::Client(error) => jmap_backend_core::error::to_gerror(error),
        SyncError::NotFound(_) => {
            let message = message_cstring(&failure.to_string());
            // SAFETY: code is valid enum value and message is copied.
            unsafe {
                e_cal_client_error_create(E_CAL_CLIENT_ERROR_OBJECT_NOT_FOUND, message.as_ptr())
            }
        }
        SyncError::ICal(_) => invalid_arg_gerror(&failure.to_string()),
        SyncError::OutOfSync(_) => out_of_sync_gerror(&failure.to_string()),
        SyncError::Unsendable(reason) => invalid_arg_gerror(&refusal(reason)),
        SyncError::Unscheduled(reason @ Unscheduled::Unreachable { .. }) => {
            invalid_arg_gerror(&unscheduled(reason))
        }
        SyncError::Unscheduled(reason @ Unscheduled::NotImplemented) => {
            let message = message_cstring(&unscheduled(reason));
            // SAFETY: code is valid enum value and message is copied.
            unsafe { e_client_error_create(E_CLIENT_ERROR_NOT_SUPPORTED, message.as_ptr()) }
        }
        SyncError::OwnMeeting => {
            let message = message_cstring(&own_meeting());
            // SAFETY: code is valid enum value and message is copied.
            unsafe { e_client_error_create(E_CLIENT_ERROR_PERMISSION_DENIED, message.as_ptr()) }
        }
        SyncError::AttachmentTooLarge {
            filename,
            size,
            limit,
        } => invalid_arg_gerror(&attachment_too_large(filename, *size, *limit)),
        SyncError::TooManyParticipants { count, limit } => {
            invalid_arg_gerror(&too_many_participants(*count, *limit))
        }
    }
}

/// The error for an occurrence of a series that is not in the calendar, when a different event
/// has the `UID` of that series.
pub fn unknown_series_gerror() -> *mut GError {
    invalid_arg_gerror(&translate(
        // TRANSLATORS: shown when the user copies or moves a repeating event to a calendar of another account, and that calendar has a different event with the same internal identifier.
        c"This repeating event was not saved, because a different event in this calendar uses the same identifier. To have it in this calendar, create it there as a new event.",
    ))
}

/// The message for a received change of a meeting that the user organizes.
fn own_meeting() -> String {
    translate(
        // TRANSLATORS: shown when an invitation or import tries to change a meeting that the user organizes.
        c"You organize this meeting. A received invitation or an import cannot change its guests or its organizer, or delete it.",
    )
}

/// The message for an occurrence whose series the calendar does not have.
fn day_without_series() -> String {
    translate(
        // TRANSLATORS: shown when the user imports or accepts one day of a repeating event, and the calendar does not have the repeating event.
        c"This is one day of a repeating event that is not in this calendar. One day alone cannot be saved. Add the complete repeating event instead.",
    )
}

/// Translates user-facing message when an event has more participants than
/// the server's `maxParticipantsPerEvent` limit allows.
fn too_many_participants(count: u64, limit: Option<u64>) -> String {
    let count_text = count.to_string();
    match limit {
        Some(limit) => {
            let limit_text = limit.to_string();
            translate_with(
                // TRANSLATORS: shown when a calendar event has more participants than the server allows. %1$s is the participant count, %2$s is the server's limit.
                c"This event has %1$s participants. The server allows at most %2$s, so the event was not saved. Ask the server administrator to raise the limit.",
                &[count_text.as_str(), limit_text.as_str()],
            )
        }
        None => translate_with(
            // TRANSLATORS: shown when a calendar event has more participants than the server allows. %1$s is the participant count.
            c"This event has %1$s participants, more than the server allows, so the event was not saved. Ask the server administrator to raise the limit.",
            &[count_text.as_str()],
        ),
    }
}

/// Translates user-facing message when an attachment exceeds `maxSizeUpload`.
fn attachment_too_large(filename: &str, size: u64, limit: Option<u64>) -> String {
    let size_text = size.to_string();
    match limit {
        Some(limit) => {
            let limit_text = limit.to_string();
            translate_with(
                // TRANSLATORS: shown when a file attached to a calendar event exceeds the server upload limit. %1$s is the filename, %2$s is the file size in bytes, and %3$s is the server limit in bytes.
                c"The attachment \"%1$s\" (%2$s bytes) exceeds the server upload limit (%3$s bytes), so the event was not saved.",
                &[filename, size_text.as_str(), limit_text.as_str()],
            )
        }
        None => translate_with(
            // TRANSLATORS: shown when a file attached to a calendar event exceeds the server upload limit. %1$s is the filename and %2$s is the file size in bytes.
            c"The attachment \"%1$s\" (%2$s bytes) exceeds the server upload limit, so the event was not saved.",
            &[filename, size_text.as_str()],
        ),
    }
}

/// Translates user-facing message when server cannot schedule the change.
fn unscheduled(reason: &Unscheduled) -> String {
    match reason {
        Unscheduled::Unreachable { addresses } if addresses.is_empty() => translate(
            // TRANSLATORS: shown when the server refused to send a meeting's invitations.
            c"The server cannot send meeting invitations to every guest, so the change was not saved. Check that each guest has a valid email address.",
        ),
        Unscheduled::Unreachable { addresses } => translate_with(
            // TRANSLATORS: shown when the server refused to send a meeting's invitations. %1$s is a comma-separated list of guest addresses.
            c"The server cannot send meeting invitations to every guest, so the change was not saved. It has no way to reach: %1$s.",
            &[addresses.join(", ").as_str()],
        ),
        Unscheduled::NotImplemented => translate(
            // TRANSLATORS: shown when the server does not send meeting invitations.
            c"This server cannot send meeting invitations, so the change was not saved. To save it, choose not to send the invitations.",
        ),
    }
}

/// Translates user-facing refusal message for recurrence constraints.
fn refusal(reason: &Unsendable) -> String {
    match reason {
        Unsendable::RecurrenceEnd { until, zone } => translate_with(
            // TRANSLATORS: shown when a new recurring appointment could not be saved.
            c"This event repeats until %1$s, and the time zone it is in, %2$s, is not defined in this calendar entry in a way that instant can be converted out of — so the event was not created. Stating the recurrence as a repeat count works instead.",
            &[until.as_str(), zone.as_str()],
        ),
        Unsendable::Recurrence => translate(
            // TRANSLATORS: shown when a new recurring appointment could not be saved.
            c"This event repeats in a way that cannot be stored on the server, so it was not created. Stating the recurrence as a repeat count is the spelling that always works.",
        ),
    }
}

/// Outcome of a `get_free_busy` query.
#[derive(Debug)]
pub enum FreeBusyOutcome {
    /// Out-parameters are populated; caller returns without chaining up.
    Reported,
    /// No busy periods known; caller chains up to parent cache search.
    NothingKnown,
    /// Operation failed; GError set.
    Failed,
}

/// Queries busy periods of specified attendees for `get_free_busy_sync`.
///
/// # Safety
///
/// `users` must be a valid GSList of NUL-terminated strings; out-parameters and `error` valid per EDS contracts.
pub unsafe fn get_free_busy(
    sync: &CalSync,
    users: *const GSList,
    start: time_t,
    end: time_t,
    out_freebusy: *mut *mut GSList,
    error: *mut *mut GError,
) -> FreeBusyOutcome {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    // SAFETY: Caller guarantees valid list of strings.
    let users = unsafe { marshal::user_list(users) };
    if users.is_empty() {
        tracing::debug!(
            account_id,
            calendar_id,
            "get_free_busy called with empty user list; falling through to parent"
        );
        return FreeBusyOutcome::NothingKnown;
    }

    let (Some(utc_start), Some(utc_end)) = (marshal::utc_date(start), marshal::utc_date(end))
    else {
        tracing::debug!(
            account_id,
            calendar_id,
            start,
            end,
            "get_free_busy called with invalid time range; falling through to parent"
        );
        return FreeBusyOutcome::NothingKnown;
    };

    tracing::debug!(
        account_id,
        calendar_id,
        user_count = users.len(),
        start,
        end,
        "querying free-busy"
    );

    let answers = match sync.free_busy(&users, &utc_start, &utc_end) {
        Ok(answers) => answers,
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                user_count = users.len(),
                ?failure,
                "querying free-busy failed"
            );
            // SAFETY: `error` satisfies set_raw_gerror contract.
            unsafe { fail_bool(error, &failure, to_gerror) };
            return FreeBusyOutcome::Failed;
        }
    };
    if answers.is_empty() {
        tracing::debug!(
            account_id,
            calendar_id,
            "querying free-busy returned no answers; falling through to parent"
        );
        return FreeBusyOutcome::NothingKnown;
    }

    tracing::debug!(
        account_id,
        calendar_id,
        answer_count = answers.len(),
        "querying free-busy returned answers"
    );

    // SAFETY: Out-parameter list allocations transfer ownership to caller.
    unsafe { set_out_list(out_freebusy, || marshal::free_busy_list(&answers)) };
    FreeBusyOutcome::Reported
}

/// Outcome of a calendar color change evaluation.
#[derive(Debug)]
pub enum ColorOutcome {
    /// Color matches baseline; no change sent.
    Unchanged,
    /// Color differed and was pushed to server; contains updated baseline.
    Pushed(Option<String>),
    /// The server already has the colour, for example after a change by
    /// another client. Nothing is sent; contains the updated baseline.
    Adopted(Option<String>),
    /// The server permanently refused the colour change (for example on a
    /// read-only calendar). Do not retry until the user changes it again.
    Refused,
    /// Push failed transiently; baseline remains unchanged and a later
    /// refresh can retry.
    Failed,
    /// Server rejected the request with HTTP 401; caller can refresh OAuth 2.0
    /// credentials and retry once.
    Unauthorized,
}

/// Whether the server has a colour that is not `current`, `baseline` or `shown`,
/// the server colour of the last fan-out.
///
/// Makes no request if `current` is the baseline. A failed read gives false.
pub fn color_was_replaced(
    sync: &CalSync,
    current: Option<&str>,
    baseline: Option<&str>,
    shown: Option<&str>,
) -> bool {
    let current = current.map(hex_color);
    let baseline = baseline.map(hex_color);
    if current == baseline {
        return false;
    }
    let Ok(Some(server)) = sync.server_color() else {
        return false;
    };
    let server = Some(hex_color(&server));
    let shown = shown.map(hex_color);
    let replaced =
        ![current.as_ref(), baseline.as_ref(), shown.as_ref()].contains(&server.as_ref());
    if replaced {
        tracing::debug!(
            account_id = sync.account_id().as_str(),
            calendar_id = sync.calendar_id().as_str(),
            ?current,
            ?server,
            "another client changed the calendar color; the local change is dropped"
        );
    }
    replaced
}

/// Evaluates and pushes local calendar color edits for `source_changed`.
pub fn on_source_changed(
    sync: &CalSync,
    current: Option<&str>,
    baseline: Option<&str>,
) -> ColorOutcome {
    let account_id = sync.account_id().as_str();
    let calendar_id = sync.calendar_id().as_str();
    // Evolution 3.57.1 and later store `rgb(...)`. Compare and send the `#rrggbb` form.
    let current = current.map(hex_color);
    let current = current.as_deref();
    let baseline = baseline.map(hex_color);
    let baseline = baseline.as_deref();
    if current == baseline {
        tracing::debug!(
            account_id,
            calendar_id,
            current,
            baseline,
            "calendar color unchanged"
        );
        return ColorOutcome::Unchanged;
    }
    // The collection writes a server colour change to the source too.
    // If the read fails with 401, let the caller refresh credentials before writing.
    // For other read failures, the push below decides.
    match sync.server_color() {
        Ok(server) if server.as_deref().map(hex_color).as_deref() == current => {
            tracing::debug!(
                account_id,
                calendar_id,
                current,
                baseline,
                "calendar color already on the server"
            );
            return ColorOutcome::Adopted(server);
        }
        Err(ref failure) if failure.is_unauthorized() => {
            tracing::debug!(
                account_id,
                calendar_id,
                current,
                ?failure,
                "reading server calendar color got 401"
            );
            return ColorOutcome::Unauthorized;
        }
        Ok(_) | Err(_) => {}
    }
    tracing::debug!(
        account_id,
        calendar_id,
        current,
        baseline,
        "pushing calendar color change"
    );
    match sync.set_color(current) {
        Ok(()) => {
            tracing::debug!(
                account_id,
                calendar_id,
                current,
                "pushed calendar color change"
            );
            ColorOutcome::Pushed(current.map(str::to_owned))
        }
        Err(failure) => {
            tracing::debug!(
                account_id,
                calendar_id,
                current,
                ?failure,
                "pushing calendar color change failed"
            );
            match &failure {
                failure if failure.is_unauthorized() => ColorOutcome::Unauthorized,
                SyncError::Client(error) if refused_by_server(error).is_some() => {
                    ColorOutcome::Refused
                }
                _ => ColorOutcome::Failed,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_gets_the_stamp_and_the_names_of_its_row() {
        let text = |lines: &str| format!("BEGIN:VEVENT\r\nUID:1\r\n{lines}END:VEVENT\r\n");
        let edited = text("X-JMAP-BASE:old\r\nX-JMAP-EDITION:e1\r\nX-JMAP-GIVEN-BASE:b\r\n");
        let row =
            text("X-JMAP-BASE:new\r\nX-JMAP-EDITION:e2\r\nX-JMAP-UID:u\r\nX-JMAP-GIVEN-UID:g\r\n");
        let of_row = |text: &str| {
            let names = ["X-JMAP-BASE", "X-JMAP-UID", EDITION, GIVEN_UID, GIVEN_BASE];
            names.map(|name| edit_base::without_property(text, name).1)
        };
        let result = with_private_of(&edited, &row);
        assert_eq!(of_row(&result), of_row(&row), "{result}");
        assert_eq!(of_row(&result)[0].as_deref(), Some("new"));
    }

    #[test]
    fn only_an_error_that_stays_is_a_refused_save() {
        let because = |failure: SyncError| {
            let text = failure.to_string();
            (failure, Some(RefusedSave::Because(text)))
        };
        let uid = || "CE1".to_owned();
        let too_many = SyncError::TooManyParticipants {
            count: 3,
            limit: Some(2),
        };
        let reason = too_many_participants(3, Some(2));
        let cases = [
            (SyncError::NotFound(uid()), Some(RefusedSave::Deleted)),
            (too_many, Some(RefusedSave::Because(reason))),
            (
                SyncError::OwnMeeting,
                Some(RefusedSave::Because(own_meeting())),
            ),
            because(SyncError::OutOfSync(uid())),
            because(SyncError::Client(Error::Protocol("no event".into()))),
            because(SyncError::Client(Error::RequestTooLarge {
                size: 2,
                limit: 1,
            })),
            because(SyncError::Client(Error::TooLarge { size: 2, limit: 1 })),
            (SyncError::Client(Error::Transport("reset".into())), None),
            (SyncError::Client(Error::Unreachable("dns".into())), None),
            (SyncError::Client(Error::Cancelled), None),
            (
                SyncError::Client(Error::Http {
                    status: 503,
                    problem: None,
                }),
                None,
            ),
        ];
        for (failure, expected) in cases {
            assert_eq!(refused_save(&failure), expected, "{failure:?}");
        }
    }
}
