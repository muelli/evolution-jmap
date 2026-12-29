// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One name for each call that has a different shape in the EDS releases that
//! this crate supports.
//!
//! Elsewhere, `eds-sys` exports only what the installed headers declare, and a
//! caller writes each call as that EDS spells it. This fails when two supported
//! releases spell one operation differently. EDS 3.60 removed the format
//! argument of `e_vcard_to_string` and added a version argument to
//! `e_contact_date_to_string`. Without a wrapper, each call site needs its own
//! `#[cfg]`, and a build-script cfg does not reach dependent crates.
//!
//! Thus this module resolves each difference once, and the tree calls the
//! wrapper. `build.rs` feature-detects each `#[cfg]` from the generated
//! bindings (see its `EDS_FEATURES`), not from a version comparison. The two
//! arms are written so that a wrong detection is a compile error on one leg,
//! not a silently different vCard.
//!
//! This module does not hide an API that EDS removed. `CamelFolderSearch` is
//! not in 3.60 because the base class now does all of its work. A fake object
//! here would hide that, so its call site keeps a `#[cfg]` gate and
//! `docs/eds-version-matrix.md` records it. This module contains only
//! operations that both releases have with different spellings.

use crate::{EContactDate, EVCard, GPtrArray, gchar};

/// The text of `evc` with all of its properties and parameters, as a new
/// string that the caller frees with `g_free`.
///
/// Before 3.60, the text is vCard 3.0, and each line stays as it is, also on a
/// vCard 4.0 card. On 3.60, a request for vCard 3.0 converts a vCard 4.0 card.
/// That conversion renames `IMPP`, `RELATED` and other properties, and it
/// drops each parameter that vCard 3.0 does not define, for example `CC`,
/// `GEO` and `TZ` of `ADR`. Thus on 3.60 a vCard 4.0 card stays vCard 4.0,
/// and other cards become vCard 3.0. The mapping in `jmap-vcard` reads both.
///
/// # Safety
///
/// `evc` must be a valid, non-NULL pointer to a live `EVCard` (or to an object
/// that derives from it, such as an `EContact`).
pub unsafe fn e_vcard_to_string_without_loss(evc: *mut EVCard) -> *mut gchar {
    #[cfg(eds_vcard_version_enum)]
    // SAFETY: the caller guarantees `evc`. `E_VCARD_VERSION_30` and
    // `E_VCARD_VERSION_40` are the names that this EDS uses for the versions.
    unsafe {
        let version = match crate::e_vcard_get_version(evc) {
            crate::E_VCARD_VERSION_40 => crate::E_VCARD_VERSION_40,
            _ => crate::E_VCARD_VERSION_30,
        };
        crate::e_vcard_convert_to_string(evc, version)
    }

    #[cfg(not(eds_vcard_version_enum))]
    // SAFETY: as above, with the spelling before 3.60 of a vCard 3.0 request.
    unsafe {
        crate::e_vcard_to_string(evc, crate::EVC_FORMAT_VCARD_30)
    }
}

/// `dt` in the format of a vCard 3.0 `BDAY` or `ANNIVERSARY` line, as a new
/// string that the caller frees with `g_free`.
///
/// As for [`e_vcard_to_string_without_loss`]: on 3.60 the call takes the version.
/// A default version can make the two legs write different date formats.
///
/// # Safety
///
/// `dt` must be a valid, non-NULL pointer to an `EContactDate`.
pub unsafe fn e_contact_date_to_string_vcard_30(dt: *mut EContactDate) -> *mut gchar {
    #[cfg(eds_vcard_version_enum)]
    // SAFETY: the caller guarantees `dt`.
    unsafe {
        crate::e_contact_date_to_string(dt, crate::E_VCARD_VERSION_30)
    }

    #[cfg(not(eds_vcard_version_enum))]
    // SAFETY: as above. Before 3.60, the call has no version argument.
    unsafe {
        crate::e_contact_date_to_string(dt)
    }
}

/// One row of the summary database: the struct that the `load` and `save`
/// vfuncs of a `CamelMessageInfo` subclass receive.
///
/// 3.52 calls it `CamelMIRecord`. 3.58 changed the name to
/// `CamelStoreDBMessageRecord` and moved it into `camel-store-db.h`. Both
/// structs are public and have the `bdata` field for the column of the
/// provider. The vfunc signatures are otherwise identical, so an alias is
/// sufficient.
#[cfg(camel_summary_records)]
pub type CamelSummaryMessageRecord = crate::CamelMIRecord;
#[cfg(not(camel_summary_records))]
pub type CamelSummaryMessageRecord = crate::CamelStoreDBMessageRecord;

/// The one header record that Camel keeps for each folder, beside those rows.
///
/// `CamelFIRecord` before 3.58, `CamelStoreDBFolderRecord` after it. One of
/// the two vfuncs that take it also changed shape (see `summary_header_save`
/// in the `summary` module of `jmap-mail`). Thus this alias is necessary but
/// not sufficient.
#[cfg(camel_summary_records)]
pub type CamelSummaryFolderRecord = crate::CamelFIRecord;
#[cfg(not(camel_summary_records))]
pub type CamelSummaryFolderRecord = crate::CamelStoreDBFolderRecord;

/// Every uid that has a row in the summary, as an array that the caller owns
/// and frees with [`summary_free_uids`].
///
/// `camel_folder_summary_get_array` up to 3.56, `camel_folder_summary_dup_uids`
/// from 3.58. In both, the array holds its own reference to each uid string.
/// Thus a caller can remove a row from the summary during a walk of the
/// snapshot: the string being read stays valid and the walk is not disturbed.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn summary_dup_uids(summary: *mut crate::CamelFolderSummary) -> *mut GPtrArray {
    #[cfg(camel_summary_records)]
    // SAFETY: the caller guarantees the summary. The accessor takes the lock
    // of the summary.
    unsafe {
        crate::camel_folder_summary_get_array(summary)
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above, with the spelling from 3.58.
    unsafe {
        crate::camel_folder_summary_dup_uids(summary)
    }
}

/// The uids of the rows that still have changes for the server (the
/// `FOLDER_FLAGGED` work list of Camel). Ownership is as for
/// [`summary_dup_uids`].
///
/// `camel_folder_summary_get_changed` up to 3.56,
/// `camel_folder_summary_dup_changed` from 3.58.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn summary_dup_changed(summary: *mut crate::CamelFolderSummary) -> *mut GPtrArray {
    #[cfg(camel_summary_records)]
    // SAFETY: the caller guarantees the summary. The accessor takes the lock
    // of the summary.
    unsafe {
        crate::camel_folder_summary_get_changed(summary)
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above, with the spelling from 3.58.
    unsafe {
        crate::camel_folder_summary_dup_changed(summary)
    }
}

/// The 64-bit hash of a `Message-ID` that Camel uses for threads. Camel
/// computes it, and its summary stores the same value.
///
/// `camel_folder_search_util_hash_message_id` in `camel-folder-search.h`. From
/// 3.58 that header is gone, and the identical function is
/// `camel_search_util_hash_message_id` in `camel-search-utils.h`. Only the name
/// changed: the two arguments and the `guint64` result are the same.
///
/// The `camel_folder_search_object` probe selects the arm, because EDS removed
/// these helpers together with that header. A wrong selection is not silent:
/// each arm names a function, and an EDS without that name fails to compile.
///
/// # Safety
///
/// `message_id` must be NULL or a valid NUL-terminated string.
pub unsafe fn search_hash_message_id(
    message_id: *const gchar,
    needs_decode: glib_sys::gboolean,
) -> u64 {
    #[cfg(camel_folder_search_object)]
    // SAFETY: the caller guarantees the string. The call only reads it.
    unsafe {
        crate::camel_folder_search_util_hash_message_id(message_id, needs_decode)
    }

    #[cfg(not(camel_folder_search_object))]
    // SAFETY: as above, with the name from 3.58.
    unsafe {
        crate::camel_search_util_hash_message_id(message_id, needs_decode)
    }
}

/// Every uid that has a message in the folder, as an array that the caller owns
/// and frees with [`folder_free_uids`].
///
/// Up to 3.56, `camel_folder_get_uids` returns an array of the folder, which
/// `camel_folder_free_uids` gives back. From 3.58, `camel_folder_dup_uids`
/// returns a reference-counted `GPtrArray`. The old pair borrows and the new
/// call copies. Thus they are interchangeable only for a caller that reads the
/// array and then releases it. The wrapper contract requires this, and all
/// callers in this repository do this.
///
/// [`summary_dup_uids`] gives the same data through the summary. Camel changed
/// both names in the same release, but kept two calls.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
pub unsafe fn folder_dup_uids(folder: *mut crate::CamelFolder) -> *mut GPtrArray {
    #[cfg(camel_folder_get_uids)]
    // SAFETY: the caller guarantees the folder. `folder_free_uids` releases the
    // array, and on this release gives it back to the folder.
    unsafe {
        crate::camel_folder_get_uids(folder)
    }

    #[cfg(not(camel_folder_get_uids))]
    // SAFETY: as above, with the spelling from 3.58.
    unsafe {
        crate::camel_folder_dup_uids(folder)
    }
}

/// Releases an array that [`folder_dup_uids`] returned.
///
/// Up to 3.56, the release is a method of the folder,
/// `camel_folder_free_uids(folder, array)`, so a class can get back what its
/// `get_uids` lent. From 3.58, it is an unref. Thus the wrapper also takes the
/// folder.
///
/// # Safety
///
/// `array` must be an array that [`folder_dup_uids`] returned for `folder`,
/// and that is not yet freed.
pub unsafe fn folder_free_uids(folder: *mut crate::CamelFolder, array: *mut GPtrArray) {
    #[cfg(camel_folder_get_uids)]
    // SAFETY: the caller contract makes sure that the array and folder match.
    unsafe {
        crate::camel_folder_free_uids(folder, array);
    }

    #[cfg(not(camel_folder_get_uids))]
    // SAFETY: as above. From 3.58, the caller owns the array, and the release
    // does not use the folder.
    unsafe {
        let _ = folder;
        glib_sys::g_ptr_array_unref(array);
    }
}

/// Sets `path` as the state file of `folder` and reads the persistent
/// properties of the folder from it, such as its offline option.
///
/// Up to 3.56, the calls are on `CamelObject`, and the folder copies the path.
/// From 3.60, they are on `CamelFolder`, and the folder takes a copy that the
/// caller allocates.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
pub unsafe fn folder_read_state(folder: *mut crate::CamelFolder, path: &core::ffi::CStr) {
    #[cfg(camel_object_state)]
    // SAFETY: the caller guarantees the folder, which is a `CamelObject`. The
    // folder copies the path. A missing file leaves the defaults in place.
    unsafe {
        crate::camel_object_set_state_filename(folder.cast(), path.as_ptr());
        crate::camel_object_state_read(folder.cast());
    }

    #[cfg(not(camel_object_state))]
    // SAFETY: as above. The folder takes the new copy and frees it.
    unsafe {
        crate::camel_folder_take_state_filename(folder, glib_sys::g_strdup(path.as_ptr()));
        crate::camel_folder_load_state(folder);
    }
}

/// Writes the persistent properties of `folder` to its state file. Returns
/// `false` when the write fails. From 3.60, Camel does not tell, and the
/// result is always `true`.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder` with a state file from
/// [`folder_read_state`].
pub unsafe fn folder_write_state(folder: *mut crate::CamelFolder) -> bool {
    #[cfg(camel_object_state)]
    // SAFETY: the caller guarantees the folder, which is a `CamelObject`.
    unsafe {
        crate::camel_object_state_write(folder.cast()) == 0
    }

    #[cfg(not(camel_object_state))]
    // SAFETY: as above.
    unsafe {
        crate::camel_folder_save_state(folder);
        true
    }
}

/// Releases an array that one of the two summary accessors above returned.
///
/// 3.52 has a dedicated `camel_folder_summary_free_array`. From 3.58, the
/// array is a reference-counted `GPtrArray` with a free function for its
/// elements, so `g_ptr_array_unref` frees the array and its uids. The wrong
/// call causes a silent leak of the strings, thus this wrapper.
///
/// # Safety
///
/// `array` must be an array returned by [`summary_dup_uids`] or
/// [`summary_dup_changed`] and not yet freed.
pub unsafe fn summary_free_uids(array: *mut GPtrArray) {
    #[cfg(camel_summary_records)]
    // SAFETY: the caller guarantees that the array came from the matching
    // accessor.
    unsafe {
        crate::camel_folder_summary_free_array(array);
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above. From 3.58, the array owns its elements, and one unref
    // frees the array and the elements.
    unsafe {
        glib_sys::g_ptr_array_unref(array);
    }
}

/// Calls `each` with the name and the `bdata` of each folder header in the
/// summary database of `store`. Returns whether the read worked.
///
/// From 3.58, the callback of a select returns `TRUE` to go on, not 0.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`. `each` must not use the database.
pub unsafe fn store_db_folders(
    store: *mut crate::CamelStore,
    each: &mut dyn FnMut(&core::ffi::CStr, &core::ffi::CStr),
) -> bool {
    type Each<'a> = &'a mut dyn FnMut(&core::ffi::CStr, &core::ffi::CStr);

    unsafe extern "C" fn row(
        each: glib_sys::gpointer,
        columns: core::ffi::c_int,
        values: *mut *mut gchar,
        _names: *mut *mut gchar,
    ) -> core::ffi::c_int {
        // SAFETY: `each` is the reference below. SQLite gives `columns` values,
        // each NULL or a NUL-terminated string that lives for this call.
        unsafe {
            if columns == 2 && !(*values).is_null() && !(*values.add(1)).is_null() {
                (*each.cast::<Each<'_>>())(
                    core::ffi::CStr::from_ptr(*values),
                    core::ffi::CStr::from_ptr(*values.add(1)),
                );
            }
        }
        #[cfg(camel_summary_records)]
        return 0;
        #[cfg(not(camel_summary_records))]
        return glib_sys::GTRUE;
    }

    // A deleted folder that was open can leave a header, but no table with rows.
    #[cfg(camel_summary_records)]
    let statement = c"SELECT folder_name, bdata FROM folders WHERE folder_name COLLATE NOCASE IN \
                      (SELECT name FROM sqlite_master WHERE type = 'table')"
        .as_ptr();
    #[cfg(not(camel_summary_records))]
    let statement = c"SELECT folder_name, bdata FROM folders".as_ptr();
    let mut each: Each<'_> = each;
    let data = (&raw mut each).cast();
    let error = core::ptr::null_mut();
    #[cfg(camel_summary_records)]
    // SAFETY: a live store has a database, and `data` lives for the call.
    unsafe {
        crate::camel_db_select(
            crate::camel_store_get_db(store),
            statement,
            Some(row),
            data,
            error,
        ) == 0
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above. A `CamelStoreDB` is a `CamelDB`.
    unsafe {
        let db = crate::camel_store_get_db(store).cast();
        crate::camel_db_exec_select(db, statement, Some(row), data, error) != glib_sys::GFALSE
    }
}

/// Gives the rows of the folder `old` the path `new` in the summary database.
/// Returns whether that worked. It fails if `new` has rows.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`, and no open folder may have one of
/// the two paths.
pub unsafe fn store_db_rename_folder(
    store: *mut crate::CamelStore,
    old: &core::ffi::CStr,
    new: &core::ffi::CStr,
) -> bool {
    let error = core::ptr::null_mut();
    #[cfg(camel_summary_records)]
    // SAFETY: a live store has a database. The strings live for the call.
    unsafe {
        let db = crate::camel_store_get_db(store);
        drop_leftovers(db, new);
        crate::camel_db_rename_folder(db, old.as_ptr(), new.as_ptr(), error) == 0
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above.
    unsafe {
        let db = crate::camel_store_get_db(store);
        store_db_path_is_free(store, new);
        crate::camel_store_db_rename_folder(db, old.as_ptr(), new.as_ptr(), error)
            != glib_sys::GFALSE
    }
}

/// Whether a folder can get the path `path` in the summary database. Removes what a
/// folder with no rows left there.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`, and no open folder may have the path.
pub unsafe fn store_db_path_is_free(store: *mut crate::CamelStore, path: &core::ffi::CStr) -> bool {
    #[cfg(camel_summary_records)]
    // SAFETY: a live store has a database. The string lives for the call.
    unsafe {
        drop_leftovers(crate::camel_store_get_db(store), path)
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above.
    unsafe {
        // A folder that only opened has a header and an empty table, which hold the name.
        let id =
            crate::camel_store_db_get_folder_id(crate::camel_store_get_db(store), path.as_ptr());
        id == 0
            || finds_row(store, &format!("SELECT 1 FROM messages_{id} LIMIT 1")) == Some(false)
                && store_db_delete_folder(store, path)
    }
}

/// Removes what a folder with no rows can leave: its header, its empty table and
/// its version table. A folder that only opened leaves such a table.
///
/// A rename to this path needs a free name. This function
/// does nothing if `folder` has a table with rows, or if the version table is
/// the table of a different folder. Returns whether the path is free.
///
/// # Safety
///
/// `db` must point at a live `CamelDB`.
#[cfg(camel_summary_records)]
unsafe fn drop_leftovers(db: *mut crate::CamelDB, folder: &core::ffi::CStr) -> bool {
    unsafe extern "C" fn found(
        used: glib_sys::gpointer,
        _columns: core::ffi::c_int,
        _values: *mut *mut gchar,
        _names: *mut *mut gchar,
    ) -> core::ffi::c_int {
        // SAFETY: the `used` below, which lives for the select.
        unsafe { *used.cast::<bool>() = true };
        0
    }

    // `%q` of SQLite. SQLite compares table names without case.
    let name = folder.to_string_lossy().replace('\'', "''");
    let text = |statement: String| std::ffi::CString::new(statement).unwrap_or_default();
    let other = text(format!(
        "SELECT 1 FROM folders WHERE folder_name = '{name}_version' COLLATE NOCASE"
    ));
    let table = text(format!(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{name}' COLLATE NOCASE"
    ));
    let rows = text(format!("SELECT 1 FROM '{name}' LIMIT 1"));
    let drop = text(format!("DROP TABLE IF EXISTS '{name}_version'"));
    let error = core::ptr::null_mut();
    // Whether the statement gives a row. `None` if it failed.
    let finds = |statement: &core::ffi::CStr| {
        let mut any = false;
        // SAFETY: the contract above. The string and `any` live for the call.
        let result = unsafe {
            let data = (&raw mut any).cast();
            crate::camel_db_select(db, statement.as_ptr(), Some(found), data, error)
        };
        (result == 0).then_some(any)
    };
    let is_free = finds(&other) == Some(false)
        && match finds(&table) {
            Some(true) => finds(&rows) == Some(false),
            answer => answer == Some(false),
        };
    // SAFETY: the contract above. The strings live for the calls.
    unsafe {
        if is_free {
            crate::camel_db_delete_folder(db, folder.as_ptr(), error);
            crate::camel_db_command(db, drop.as_ptr(), error);
        }
    }
    is_free
}

/// Whether a row of `folder` in the summary database has a change that is not on the
/// server. `None` if the read failed.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`, and `folder` must have a header there
/// ([`store_db_folders`]).
pub unsafe fn store_db_folder_waits(
    store: *mut crate::CamelStore,
    folder: &core::ffi::CStr,
) -> Option<bool> {
    // `%q` of SQLite.
    #[cfg(camel_summary_records)]
    let table = folder.to_string_lossy().replace('\'', "''");
    #[cfg(not(camel_summary_records))]
    // SAFETY: a live store has a database, and the name lives for the call.
    let table = match unsafe {
        crate::camel_store_db_get_folder_id(crate::camel_store_get_db(store), folder.as_ptr())
    } {
        0 => return Some(false),
        id => format!("messages_{id}"),
    };
    let mark = crate::CAMEL_MESSAGE_FOLDER_FLAGGED;
    // SAFETY: the contract above.
    unsafe {
        finds_row(
            store,
            &format!("SELECT 1 FROM '{table}' WHERE flags & {mark} LIMIT 1"),
        )
    }
}

/// Whether `statement` gives a row. `None` if the read failed.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`.
unsafe fn finds_row(store: *mut crate::CamelStore, statement: &str) -> Option<bool> {
    unsafe extern "C" fn found(
        any: glib_sys::gpointer,
        _columns: core::ffi::c_int,
        _values: *mut *mut gchar,
        _names: *mut *mut gchar,
    ) -> core::ffi::c_int {
        // SAFETY: the `any` below, which lives for the select.
        unsafe { *any.cast::<bool>() = true };
        #[cfg(camel_summary_records)]
        return 0;
        #[cfg(not(camel_summary_records))]
        return glib_sys::GTRUE;
    }

    let statement = std::ffi::CString::new(statement).ok()?;
    let mut any = false;
    let data = (&raw mut any).cast();
    let error = core::ptr::null_mut();
    #[cfg(camel_summary_records)]
    // SAFETY: a live store has a database. The string and `any` live for the call.
    let read = unsafe {
        let db = crate::camel_store_get_db(store);
        crate::camel_db_select(db, statement.as_ptr(), Some(found), data, error) == 0
    };
    #[cfg(not(camel_summary_records))]
    // SAFETY: as above. A `CamelStoreDB` is a `CamelDB`.
    let read = unsafe {
        let db = crate::camel_store_get_db(store).cast();
        crate::camel_db_exec_select(db, statement.as_ptr(), Some(found), data, error)
            != glib_sys::GFALSE
    };
    read.then_some(any)
}

/// Removes the header and the rows of `folder` from the summary database. Returns
/// whether that worked.
///
/// # Safety
///
/// `store` must point at a live `CamelStore`, and `folder` must not be open.
pub unsafe fn store_db_delete_folder(
    store: *mut crate::CamelStore,
    folder: &core::ffi::CStr,
) -> bool {
    let error = core::ptr::null_mut();
    #[cfg(camel_summary_records)]
    // SAFETY: a live store has a database. The string lives for the call.
    unsafe {
        crate::camel_db_delete_folder(crate::camel_store_get_db(store), folder.as_ptr(), error) == 0
    }

    #[cfg(not(camel_summary_records))]
    // SAFETY: as above.
    unsafe {
        let db = crate::camel_store_get_db(store);
        crate::camel_store_db_delete_folder(db, folder.as_ptr(), error) != glib_sys::GFALSE
    }
}
