// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Keeps a series in the open views when the row of one of its occurrences goes away.
//!
//! A client gets the removal of one row as the removal of the whole series. Thus this module
//! names the rows that stay, after EDS told the views about the removal.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ptr;

use eds_sys::{
    E_CACHE_EXCLUDE_DELETED, ECalCache, ECalMetaBackend, e_cache_contains,
    e_cal_backend_notify_component_modified, e_cal_meta_backend_ref_cache,
};
use gio_sys::GCancellable;
use glib_sys::{GFALSE, GTRUE, gboolean, gchar, gpointer};
use gobject_sys::{G_CONNECT_DEFAULT, GParamSpec, g_signal_connect_data, g_signal_connect_object};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard;

use crate::backend::cache_row;
use crate::missing_files::Rows;

thread_local! {
    /// The series that lost the row of an occurrence in this thread, with the address of
    /// their backend. EDS removes a row and tells the views in one thread.
    static LOST: RefCell<BTreeSet<(usize, String)>> = const { RefCell::new(BTreeSet::new()) };
}

/// Notes each occurrence that leaves the cache of `backend`.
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

/// Connects [`before_remove`] to the new cache of `backend`.
unsafe extern "C" fn cache_is_set(
    backend: *mut ECalMetaBackend,
    _property: *mut GParamSpec,
    _user_data: gpointer,
) {
    type Handler = unsafe extern "C" fn(
        *mut ECalCache,
        *const gchar,
        *mut GCancellable,
        gpointer,
        *mut ECalMetaBackend,
    ) -> gboolean;
    // SAFETY: GObject emits the signal on a live instance. The handler has the type of its
    // signal, and GObject removes it with the backend.
    guard("cache_is_set", (), || unsafe {
        if let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) {
            g_signal_connect_object(
                cache.as_ptr().cast(),
                c"before-remove".as_ptr(),
                gcallback(before_remove as Handler),
                backend.cast(),
                G_CONNECT_DEFAULT,
            );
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
    guard("before_remove", (), || {
        // SAFETY: EDS gives a NUL-terminated string.
        let row = unsafe { read_string(row) }.unwrap_or_default();
        if let Some((series, _)) = row.split_once('\n') {
            LOST.with_borrow_mut(|lost| lost.insert((backend as usize, series.to_owned())));
        }
    });
    GTRUE
}

/// Tells the views of `backend` about the rows that stay in each noted series.
///
/// Call it after EDS told the views about the removal.
///
/// # Safety
///
/// `backend` must be a live `ECalMetaBackend`.
unsafe fn tell(backend: *mut ECalMetaBackend) {
    let lost: Vec<_> = LOST.with_borrow_mut(|lost| {
        lost.extract_if(.., |(address, _)| *address == backend as usize)
            .collect()
    });
    if lost.is_empty() {
        return;
    }
    // SAFETY: the contract of this function, and `Rows` keeps its components alive.
    unsafe {
        let Some(cache) = Owned::from_raw(e_cal_meta_backend_ref_cache(backend)) else {
            return;
        };
        for (_, series) in lost {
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
