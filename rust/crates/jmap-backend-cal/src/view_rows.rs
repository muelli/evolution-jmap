// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keeps a series in the open views when one of its changed occurrences leaves them.
//!
//! A client gets the removal of one row as the removal of the whole series. EDS sends it when
//! the row goes away, and when its new time or text does not match the view. Thus this module
//! names the rows that stay, after EDS told the views about the change. It does so only for
//! these two cases, because Evolution uses more memory for each notice.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::ptr;

use eds_sys::{
    E_CACHE_EXCLUDE_DELETED, E_CACHE_LOCK_READ, E_CACHE_UNLOCK_NONE, ECalCache, ECalMetaBackend,
    e_cache_contains, e_cache_get, e_cache_lock, e_cache_unlock, e_cal_backend_list_views,
    e_cal_backend_notify_component_modified, e_cal_meta_backend_ref_cache,
    e_data_cal_view_object_matches,
};
use gio_sys::GCancellable;
use glib_sys::{GFALSE, GTRUE, g_list_free, gboolean, gchar, gpointer};
use gobject_sys::{
    G_CONNECT_DEFAULT, GParamSpec, g_object_unref, g_signal_connect_data, g_signal_connect_object,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{read_string, take_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard;

use crate::backend::cache_row;
use crate::missing_files::Rows;

/// An occurrence that this thread changed or removed.
struct Touched {
    /// The address of the backend.
    backend: usize,
    series: String,
    /// The old and the new text of a changed row. `None` for a removed row.
    texts: Option<(CString, CString)>,
}

thread_local! {
    /// EDS writes a row and tells the views in one thread.
    static TOUCHED: RefCell<Vec<Touched>> = const { RefCell::new(Vec::new()) };
}

/// Notes each occurrence that changes in the cache of `backend` or leaves it.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`. It can have no cache yet.
pub(crate) unsafe fn watch(backend: *mut ECalMetaBackend) {
    type Handler = unsafe extern "C" fn(*mut ECalMetaBackend, *mut GParamSpec, gpointer);
    // SAFETY: a live instance, and the handler has the type of the signal.
    unsafe {
        g_signal_connect_data(
            backend.cast(),
            c"notify::cache".as_ptr(),
            gcallback(cache_is_set as Handler),
            ptr::null_mut(),
            None,
            0,
        );
    }
}

/// Connects [`before_remove`] and [`before_put`] to the new cache of `backend`.
unsafe extern "C" fn cache_is_set(
    backend: *mut ECalMetaBackend,
    _property: *mut GParamSpec,
    _user_data: gpointer,
) {
    type Remove = unsafe extern "C" fn(
        *mut ECalCache,
        *const gchar,
        *mut GCancellable,
        gpointer,
        *mut ECalMetaBackend,
    ) -> gboolean;
    type Put = unsafe extern "C" fn(
        *mut ECalCache,
        *const gchar,
        *const gchar,
        *const gchar,
        gpointer,
        gboolean,
        *mut GCancellable,
        gpointer,
        *mut ECalMetaBackend,
    ) -> gboolean;
    // SAFETY: GObject emits the signal on a live instance. Each handler has the type of its
    // signal, and GObject removes it with the backend.
    guard("cache_is_set", (), || unsafe {
        if let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) {
            for (signal, handler) in [
                (c"before-remove", gcallback(before_remove as Remove)),
                (c"before-put", gcallback(before_put as Put)),
            ] {
                g_signal_connect_object(
                    cache.as_ptr().cast(),
                    signal.as_ptr(),
                    handler,
                    backend.cast(),
                    G_CONNECT_DEFAULT,
                );
            }
        }
    });
}

/// Runs while EDS holds the lock of the cache. `FALSE` would stop the removal.
unsafe extern "C" fn before_remove(
    _cache: *mut ECalCache,
    row: *const gchar,
    _cancellable: *mut GCancellable,
    _error: gpointer,
    backend: *mut ECalMetaBackend,
) -> gboolean {
    // SAFETY: EDS gives a NUL-terminated string.
    guard("before_remove", (), || unsafe { note(backend, row, None) });
    GTRUE
}

/// Runs while EDS holds the lock of the cache. `FALSE` would stop the write.
#[allow(clippy::too_many_arguments)] // Matches the signal of EDS.
unsafe extern "C" fn before_put(
    cache: *mut ECalCache,
    row: *const gchar,
    _revision: *const gchar,
    text: *const gchar,
    _columns: gpointer,
    is_replace: gboolean,
    _cancellable: *mut GCancellable,
    _error: gpointer,
    backend: *mut ECalMetaBackend,
) -> gboolean {
    // A new row was in no view.
    if is_replace != GFALSE && !text.is_null() {
        // SAFETY: EDS gives NUL-terminated strings, and the cache still has the old row.
        guard("before_put", (), || unsafe {
            let old = e_cache_get(
                cache.cast(),
                row,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let old = take_string(old).map(|old| cstring_lossy(&old));
            note(
                backend,
                row,
                old.map(|old| (old, CStr::from_ptr(text).to_owned())),
            );
        });
    }
    GTRUE
}

/// Notes the series of `row`, if it is the row of an occurrence.
///
/// # Safety
///
/// `row` must be a NUL-terminated string or NULL.
unsafe fn note(
    backend: *mut ECalMetaBackend,
    row: *const gchar,
    texts: Option<(CString, CString)>,
) {
    // SAFETY: the contract of this function.
    let row = unsafe { read_string(row) }.unwrap_or_default();
    if let Some((series, _)) = row.split_once('\n') {
        TOUCHED.with_borrow_mut(|touched| {
            touched.push(Touched {
                backend: backend as usize,
                series: series.to_owned(),
                texts,
            });
        });
    }
}

/// Tells the views of `backend` about the rows that stay in each noted series.
///
/// Call it after EDS told the views about the change.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`.
unsafe fn tell(backend: *mut ECalMetaBackend) {
    let touched: Vec<_> = TOUCHED.with_borrow_mut(|touched| {
        touched
            .extract_if(.., |touched| touched.backend == backend as usize)
            .collect()
    });
    if touched.is_empty() {
        return;
    }
    // SAFETY: the contract of this function, and `Rows` keeps its components alive.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        // Without the lock, a deletion in another thread could come before an old row.
        e_cache_lock(cache.as_ptr().cast(), E_CACHE_LOCK_READ);
        guard("tell_rows", (), || {
            let mut gone = BTreeSet::new();
            for Touched { series, texts, .. } in touched {
                if texts.is_none_or(|(old, new)| leaves_a_view(backend, &old, &new)) {
                    gone.insert(series);
                }
            }
            for series in gone {
                for row in Rows::of(cache.as_ptr(), &cstring_lossy(&series)).components() {
                    // `Rows` also has the rows that wait for their deletion.
                    let stays = cache_row(row).is_some_and(|name| {
                        let name = cstring_lossy(&name);
                        let kinds = E_CACHE_EXCLUDE_DELETED;
                        e_cache_contains(cache.as_ptr().cast(), name.as_ptr(), kinds) != GFALSE
                    });
                    if stays {
                        e_cal_backend_notify_component_modified(backend.cast(), row, row);
                    }
                }
            }
        });
        e_cache_unlock(cache.as_ptr().cast(), E_CACHE_UNLOCK_NONE);
    }
}

/// Tells if an open view matches `old` and not `new`. EDS then sends a removal to that view.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`.
unsafe fn leaves_a_view(backend: *mut ECalMetaBackend, old: &CStr, new: &CStr) -> bool {
    // SAFETY: the contract of this function. The list owns one reference to each view.
    unsafe {
        let views = e_cal_backend_list_views(backend.cast());
        let mut link = views;
        let mut leaves = false;
        while !link.is_null() {
            let view = (*link).data.cast();
            leaves |= e_data_cal_view_object_matches(view, old.as_ptr()) != GFALSE
                && e_data_cal_view_object_matches(view, new.as_ptr()) == GFALSE;
            g_object_unref((*link).data.cast());
            link = (*link).next;
        }
        g_list_free(views);
        leaves
    }
}

/// Calls [`tell`] at the end of a write of a client.
pub(crate) struct TellAtEnd(*mut ECalMetaBackend);

impl TellAtEnd {
    /// # Safety
    ///
    /// `backend` must stay a live `ECalMetaBackend` for the life of the value.
    pub(crate) unsafe fn new(backend: *mut ECalMetaBackend) -> Self {
        Self(backend)
    }
}

impl Drop for TellAtEnd {
    fn drop(&mut self) {
        // SAFETY: the contract of `new`.
        guard("tell_views", (), || unsafe { tell(self.0) });
    }
}
