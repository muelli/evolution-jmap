// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `get_message_sync`: the vfunc that opens a message from a message list row.
//!
//! A row from [`crate::refresh`] holds only list data. This vfunc returns the
//! full `CamelMimeMessage`. [`MailSync::message_source_as`] downloads the
//! RFC 5322 bytes with the blob id of the row, or asks for the blob id first.
//! The Camel parser makes the object, so all parts of Camel agree about the
//! message.
//!
//! `camel_data_wrapper_construct_from_data_sync` parses the downloaded buffer
//! directly. A `CamelStreamMem` adds more FFI and no value. The message is in
//! memory twice during the parse.
//!
//! An `Email` is immutable (RFC 8621 §4.1), so [`crate::cache`] keeps the
//! download, one file for each message. The vfunc reads the cache before it
//! connects, so a cached message opens offline. The cache key is the uid,
//! because a server can change the blob id (see [`MailSync::message_source_as`]).
//!
//! The `cancellable` is [`observe`]d for the full call. A cancelled open writes
//! nothing to the cache, because the cache write occurs after the full download.
//!
//! [`MailSync::message_source_as`]: jmap_mail_sync::MailSync::message_source_as

use std::ptr;

#[cfg(not(camel_folder_get_uids))]
use eds_sys::camel_pstring_free;
use eds_sys::{
    CAMEL_FOLDER_ERROR_INVALID, CamelDataWrapper, CamelFolder, CamelFolderClass, CamelMimeMessage,
    camel_data_wrapper_construct_from_data_sync, camel_folder_error_quark,
    camel_folder_get_folder_summary, camel_folder_summary_get, camel_message_info_get_size,
    camel_mime_message_new, camel_pstring_strdup,
};
use gio_sys::GCancellable;
#[cfg(camel_folder_get_uids)]
use glib_sys::g_ptr_array_new;
use glib_sys::{GError, GFALSE, GPtrArray, g_error_new_literal, g_ptr_array_add, gchar, gssize};
#[cfg(not(camel_folder_get_uids))]
use glib_sys::{g_ptr_array_new_with_free_func, gpointer};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::{fail, set_raw_gerror};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::{guard, guard_ptr};
use jmap_mail_sync::ListedBlob;
use jmap_proto::Id;

use crate::cache::MessageCache;
use crate::connect::StoreError;
use crate::folder::{JmapFolder, parent_store};
use crate::message_info::{is_synthetic_uid, server_blob_id};
use crate::summary::summary_origin;

/// Installs the message vfuncs on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point at an initialised class struct that starts with a
/// `CamelFolderClass`. All descendants of `CamelFolder` agree with this.
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.get_message_sync = Some(get_message_sync);
    vfuncs.get_message_cached = Some(get_message_cached);
    // EDS 3.58 renamed this slot from `get_uncached_uids` to
    // `dup_uncached_uids` and changed how its caller frees the result; see
    // `new_uncached_uids_array`.
    #[cfg(camel_folder_get_uids)]
    {
        vfuncs.get_uncached_uids = Some(get_uncached_uids);
    }
    #[cfg(not(camel_folder_get_uids))]
    {
        vfuncs.dup_uncached_uids = Some(get_uncached_uids);
    }
}

/// Fetches one message and parses it.
///
/// Returns a new reference on success, or NULL and sets the error on failure.
unsafe extern "C" fn get_message_sync(
    folder: *mut CamelFolder,
    message_uid: *const gchar,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> *mut CamelMimeMessage {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours, a
    // NUL-terminated uid, and an out-parameter that is NULL or writable and
    // currently NULL.
    unsafe {
        guard_ptr("get_message_sync", error, || {
            // SAFETY: Camel keeps its cancellable alive for the duration of the
            // call, so it outlives this observation. The observation lets Stop
            // cancel the requests below.
            let _cancel = observe(cancellable);

            // The Camel wrapper rejects a NULL uid, so this branch catches an
            // empty uid. Report a missing message: a vfunc must not abort the
            // process.
            let Some(uid) = read_string(message_uid) else {
                return fail(
                    error,
                    &StoreError::NoMessage(String::new()),
                    StoreError::to_gerror,
                );
            };
            let uid = Id::new(uid);

            // Read the cache before the connection, so a cached message opens
            // offline. This is the same lookup as `get_message_cached`, for
            // callers that call this vfunc directly.
            let message = cached_message(folder, message_uid);
            if !message.is_null() {
                return message;
            }

            let Some(store) = parent_store(folder) else {
                return fail(error, &StoreError::Disconnected, StoreError::to_gerror);
            };
            // On another server, the id of an old row can name a different message.
            if let (Some(rows), Some(server)) = (rows_origin(folder), store.origin())
                && !crate::origin::same(&rows, &server)
            {
                let gone = StoreError::NoMessage(uid.as_str().to_owned());
                return fail(error, &gone, StoreError::to_gerror);
            }
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);

            let listed = listed_blob(folder, message_uid);
            let source = match store.message_source(&uid, owner.as_ref(), listed.as_ref()) {
                Ok(source) => source,
                Err(failure) => return fail(error, &failure, StoreError::to_gerror),
            };
            // Cache the bytes before the parse. A later Camel release can parse
            // a message that this release rejects, and no second download is
            // necessary.
            if let Some(cache) = cache_of_rows(folder) {
                cache.store(uid.as_str(), &source, listed_size(folder, message_uid));
            }
            parse(&source, error)
        })
    }
}

/// Returns a cached message without `camel_folder_lock`.
///
/// `camel_folder_get_message_sync` calls this vfunc first, and calls the locked
/// `get_message_sync` only on a miss. This vfunc makes no request, so it does
/// not observe the `cancellable`.
///
/// NULL means a miss, which is not an error. The slot has no `GError`
/// out-parameter.
unsafe extern "C" fn get_message_cached(
    folder: *mut CamelFolder,
    message_uid: *const gchar,
    _cancellable: *mut GCancellable,
) -> *mut CamelMimeMessage {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours and a
    // NUL-terminated uid.
    unsafe {
        guard("get_message_cached", ptr::null_mut(), || {
            cached_message(folder, message_uid)
        })
    }
}

/// Of `uids`, the ones with no valid cached copy yet.
///
/// `CamelOfflineFolderClass::downsync_sync`'s default implementation (behind
/// "Download messages for offline use" and "Copy folder content locally")
/// calls this vfunc to learn which messages still need fetching, then fetches
/// only those. `CamelFolder`'s own base implementation, which answers when no
/// subclass installs this slot, reports every uid as uncached, unconditionally
/// (`camel-folder.c`'s `folder_get_uncached_uids`): without this vfunc, a
/// downsync would redownload the whole folder every time it runs, including
/// messages already read and cached.
unsafe extern "C" fn get_uncached_uids(
    folder: *mut CamelFolder,
    uids: *mut GPtrArray,
    error: *mut *mut GError,
) -> *mut GPtrArray {
    // SAFETY: Camel's contract for the vfunc: a valid instance of ours, a live
    // `GPtrArray` of NUL-terminated uids, and an out-parameter that is NULL or
    // writable and currently NULL.
    unsafe {
        guard_ptr("get_uncached_uids", error, || {
            let cache = cache_of_rows(folder);
            let result = new_uncached_uids_array();
            for index in 0..(*uids).len {
                // SAFETY: `uids` holds `len` live, NUL-terminated strings.
                let raw: *const gchar = (*uids).pdata.add(index as usize).read().cast();
                let present = cache.is_some_and(|cache| {
                    read_string(raw)
                        .is_some_and(|uid| cache.contains(&uid, listed_size(folder, raw)))
                });
                // The server has no message under a local uid to download.
                let local = read_string(raw).is_some_and(|uid| is_synthetic_uid(&uid));
                if !present && !local {
                    // A pooled string, the element type `new_uncached_uids_array`'s
                    // result expects on every EDS this crate supports.
                    g_ptr_array_add(result, camel_pstring_strdup(raw).cast_mut().cast());
                }
            }
            result
        })
    }
}

/// A new, empty array ready to collect uncached uids into, with the ownership
/// contract the installed vfunc slot's caller expects of the result on this
/// EDS.
///
/// Before EDS 3.58, `get_uncached_uids`'s caller frees the result with
/// `camel_folder_free_uids`, which releases each pooled string itself; giving
/// the array its own free function here would free those strings twice. From
/// 3.58, `dup_uncached_uids`'s caller frees the result with a plain
/// `g_ptr_array_unref`, so the array needs a free function for its pooled
/// strings, or they leak.
fn new_uncached_uids_array() -> *mut GPtrArray {
    #[cfg(camel_folder_get_uids)]
    // SAFETY: no preconditions.
    unsafe {
        g_ptr_array_new()
    }
    #[cfg(not(camel_folder_get_uids))]
    // SAFETY: `free_pstring` matches `GDestroyNotify`, and every element this
    // array ever holds is a pooled string, `free_pstring`'s contract.
    unsafe {
        g_ptr_array_new_with_free_func(Some(free_pstring))
    }
}

/// Frees one element of [`new_uncached_uids_array`]'s result, as a
/// `GDestroyNotify`.
///
/// # Safety
///
/// `ptr` must be a pooled string from `camel_pstring_strdup`, as every element
/// [`get_uncached_uids`] adds to that array is.
#[cfg(not(camel_folder_get_uids))]
unsafe extern "C" fn free_pstring(ptr: gpointer) {
    // SAFETY: the caller's contract above.
    unsafe { camel_pstring_free(ptr.cast()) }
}

/// The cached copy of `message_uid` in `folder`, or NULL for a miss.
///
/// A folder with no cache, a cache of another server and an entry that fails
/// the checks of [`MessageCache::load`] are also misses. [`get_message_cached`] and
/// [`get_message_sync`] both use this function.
///
/// [`MessageCache::load`]: crate::cache::MessageCache::load
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `message_uid` at a live
/// NUL-terminated string.
unsafe fn cached_message(
    folder: *mut CamelFolder,
    message_uid: *const gchar,
) -> *mut CamelMimeMessage {
    // SAFETY: the contract above.
    unsafe {
        let Some(uid) = read_string(message_uid) else {
            return ptr::null_mut();
        };
        if is_synthetic_uid(&uid) {
            return queued_message(folder, &uid);
        }
        let cache = cache_of_rows(folder);
        // The size in the row identifies a truncated entry (see [`crate::cache`]).
        let listed = listed_size(folder, message_uid);
        let Some(source) = cache.and_then(|cache| cache.load(uid.as_str(), listed)) else {
            return ptr::null_mut();
        };
        // A parse failure here is silent and is a miss. The download in
        // `get_message_sync` then replaces the entry.
        parse(&source, ptr::null_mut())
    }
}

/// The message that [`crate::append`] keeps under `uid` until its upload, or
/// NULL. These bytes are the only copy, and no server has them.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
unsafe fn queued_message(folder: *mut CamelFolder, uid: &str) -> *mut CamelMimeMessage {
    // SAFETY: the contract above, and `parse` accepts a NULL error.
    unsafe {
        let queue = JmapFolder::borrow(folder).and_then(JmapFolder::pending_append_cache);
        match queue.map(|queue| queue.load(uid)) {
            Some(Ok(Some(source))) => parse(&source, ptr::null_mut()),
            _ => ptr::null_mut(),
        }
    }
}

/// The origin of the rows of `folder` (see [`crate::origin`]), if it is known.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
pub(crate) unsafe fn rows_origin(folder: *mut CamelFolder) -> Option<String> {
    // SAFETY: the contract above. The summary is borrowed from the folder.
    unsafe { summary_origin(camel_folder_get_folder_summary(folder)) }
}

/// The message cache of `folder`, if its entries and the rows of the folder are
/// from the same server.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder` that stays alive for `'a`.
unsafe fn cache_of_rows<'a>(folder: *mut CamelFolder) -> Option<&'a MessageCache> {
    // SAFETY: the contract above.
    let (folder, origin) = unsafe { (JmapFolder::borrow(folder), rows_origin(folder)) };
    folder?
        .cache()
        .filter(|cache| cache.holds(origin.as_deref()))
}

/// The size in octets in the summary row for `message_uid`, or `None` if there
/// is no row.
///
/// [`crate::message_info`] writes the `Email` `size` into the row. RFC 8621 §4.1
/// defines it as the size of the `blobId` data, which the cache holds.
///
/// A folder that has no refresh yet has no rows. `None` is not an error: the
/// cache then stores and loads the entry without a size check.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`, and `message_uid` must be a live
/// NUL-terminated string.
pub(crate) unsafe fn listed_size(
    folder: *mut CamelFolder,
    message_uid: *const gchar,
) -> Option<u32> {
    // SAFETY: the contract above. The summary is borrowed from the folder.
    // `summary_get` returns a reference that this function owns, and `info`
    // releases it at the end of the scope.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return None;
        }
        let info = Owned::from_raw(camel_folder_summary_get(summary, message_uid))?;
        Some(camel_message_info_get_size(info.as_ptr()))
    }
}

/// The blob in the summary row for `message_uid`, or `None` if there is no row
/// or the row has no blob id.
///
/// # Safety
///
/// As [`listed_size`].
unsafe fn listed_blob(folder: *mut CamelFolder, message_uid: *const gchar) -> Option<ListedBlob> {
    // SAFETY: the contract above. `info` releases its reference at the end of
    // the scope.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return None;
        }
        let info = Owned::from_raw(camel_folder_summary_get(summary, message_uid))?;
        // The row has 0 for a message with no `size`.
        let size = camel_message_info_get_size(info.as_ptr());
        Some(ListedBlob {
            id: server_blob_id(info.as_ptr())?,
            size: (size != 0).then_some(size.into()),
        })
    }
}

/// Parses the downloaded bytes into a `CamelMimeMessage`.
///
/// The Camel parse error passes through unchanged. A service error would report
/// a malformed message as a broken account.
///
/// # Safety
///
/// As [`set_raw_gerror`] for `error`.
unsafe fn parse(source: &[u8], error: *mut *mut GError) -> *mut CamelMimeMessage {
    // SAFETY: a new message is a valid `CamelDataWrapper`, `source` is a live
    // buffer of the given length, and the error out-parameter is a local that
    // starts NULL. `message` releases its reference at the end of the scope,
    // unless `into_raw` gives it to the caller on success.
    unsafe {
        let Some(message) = Owned::from_raw(camel_mime_message_new()) else {
            // `camel_mime_message_new` does not fail in practice. A NULL gets the
            // same report as a parse failure with no error.
            set_raw_gerror(
                error,
                g_error_new_literal(
                    camel_folder_error_quark(),
                    CAMEL_FOLDER_ERROR_INVALID as i32,
                    c"the downloaded message could not be parsed".as_ptr(),
                ),
            );
            return ptr::null_mut();
        };
        let mut inner: *mut GError = ptr::null_mut();
        let parsed = camel_data_wrapper_construct_from_data_sync(
            message.as_ptr().cast::<CamelDataWrapper>(),
            source.as_ptr().cast(),
            // A Rust slice is at most `isize::MAX` bytes, so this saturation
            // does not occur. A negative length means "NUL-terminated" to GIO,
            // and a read past the buffer end.
            gssize::try_from(source.len()).unwrap_or(gssize::MAX),
            ptr::null_mut(),
            &mut inner,
        );
        if parsed == GFALSE {
            if inner.is_null() {
                // Camel logs a critical for a vfunc that returns NULL with no
                // error, so make one. The code is `INVALID`, not `INVALID_UID`,
                // because the bytes are bad, not the uid.
                inner = g_error_new_literal(
                    camel_folder_error_quark(),
                    CAMEL_FOLDER_ERROR_INVALID as i32,
                    c"the downloaded message could not be parsed".as_ptr(),
                );
            }
            set_raw_gerror(error, inner);
            return ptr::null_mut();
        }
        message.into_raw()
    }
}
