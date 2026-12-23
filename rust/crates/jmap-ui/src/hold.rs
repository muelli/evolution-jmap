// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A strong reference that keeps a widget alive across a nested main loop.
//!
//! `gtk_dialog_run` runs a nested main loop. In that loop, the shell can
//! destroy the window that holds the widget, and the last reference to the
//! widget can go. Then its qdata is freed, and a caller that still uses the
//! qdata after the dialog uses freed memory. [`Hold`] keeps the object and
//! its qdata until the caller ends. [`Hold::disposed`] tells the caller if a
//! destroy ran in the meantime: then the children of the widget are gone.
//! [`Hold::destroy`] destroys the widget at the end, also after a destroy
//! in the nested loop.

use gobject_sys::{GObject, g_object_ref, g_object_run_dispose, g_object_unref};
use jmap_backend_core::weak::WeakBackend;

/// A strong reference, plus a weak one that dispose clears.
pub struct Hold {
    object: *mut GObject,
    weak: Option<WeakBackend>,
    destroy: bool,
}

impl Hold {
    /// Takes a strong and a weak reference to `object`.
    ///
    /// # Safety
    ///
    /// `object` must be a live GObject, on the main thread.
    pub unsafe fn new(object: *mut GObject) -> Self {
        // SAFETY: per the contract. `Drop` releases the reference.
        unsafe {
            g_object_ref(object.cast());
            Self {
                object,
                weak: Some(WeakBackend::new(object)),
                destroy: false,
            }
        }
    }

    /// True once dispose ran on the object, for example from
    /// `gtk_widget_destroy`. `g_object_run_dispose` clears weak references.
    pub fn disposed(&self) -> bool {
        self.weak
            .as_ref()
            .and_then(|weak| weak.with_strong(|_| ()))
            .is_none()
    }

    /// Destroys the object, then ends the hold. Use it for a dialog after
    /// `gtk_dialog_run`. If a destroy already ran in the nested loop, the
    /// hold kept the object, so the second destroy is on a live object.
    pub fn destroy(mut self) {
        self.destroy = true;
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Clear the weak reference before the object can finalize.
        drop(self.weak.take());
        // SAFETY: `new` took this reference, thus the object is live. For a
        // GTK 3 widget, `gtk_widget_destroy` is `g_object_run_dispose`.
        unsafe {
            if self.destroy {
                g_object_run_dispose(self.object);
            }
            g_object_unref(self.object.cast());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use glib_sys::gpointer;
    use gobject_sys::{
        G_TYPE_OBJECT, g_object_new_with_properties, g_object_run_dispose, g_object_set_data_full,
    };

    use super::*;

    unsafe extern "C" fn count_finalize(data: gpointer) {
        // SAFETY: the test passes a pointer to its live counter.
        unsafe { &*data.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
    }

    /// A destroy during the hold shows as disposed, and the object finalizes
    /// only when the hold ends, not when its owner lets go.
    #[test]
    fn a_hold_outlives_a_dispose_and_the_last_other_reference() {
        let finalized = AtomicUsize::new(0);
        // SAFETY: a new plain GObject, and this test owns its reference.
        unsafe {
            let object =
                g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null());
            // GObject frees qdata in finalize, not in dispose.
            g_object_set_data_full(
                object,
                c"probe".as_ptr(),
                ptr::from_ref(&finalized) as gpointer,
                Some(count_finalize),
            );
            let hold = Hold::new(object);
            assert!(!hold.disposed());
            g_object_run_dispose(object);
            g_object_unref(object);
            assert!(hold.disposed());
            assert_eq!(finalized.load(Ordering::SeqCst), 0);
            drop(hold);
        }
        assert_eq!(finalized.load(Ordering::SeqCst), 1);
    }

    static DESTROYS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn count_destroy(_widget: *mut GObject, _data: gpointer) {
        DESTROYS.fetch_add(1, Ordering::SeqCst);
    }

    /// The emits of "destroy" on a new window, with a destroy before
    /// [`Hold::destroy`] if `before` is set. `None` without a display.
    fn destroys_of_a_window(before: bool) -> Option<usize> {
        unsafe extern "C" {
            fn gtk_init_check(
                argc: *mut std::ffi::c_int,
                argv: *mut *mut *mut std::ffi::c_char,
            ) -> glib_sys::gboolean;
            fn gtk_window_new(kind: std::ffi::c_int) -> *mut evo_sys::GtkWidget;
        }
        DESTROYS.store(0, Ordering::SeqCst);
        // SAFETY: GTK stays on the test thread. The window is live until the
        // hold ends.
        unsafe {
            if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == glib_sys::GFALSE {
                eprintln!("skipped: no display for GTK");
                return None;
            }
            let window: *mut GObject = gtk_window_new(0).cast();
            gobject_sys::g_signal_connect_data(
                window,
                c"destroy".as_ptr(),
                jmap_backend_core::callback::gcallback(
                    count_destroy as unsafe extern "C" fn(*mut GObject, gpointer),
                ),
                ptr::null_mut(),
                None,
                0,
            );
            let hold = Hold::new(window);
            if before {
                evo_sys::gtk_widget_destroy(window.cast());
            }
            hold.destroy();
        }
        Some(DESTROYS.load(Ordering::SeqCst))
    }

    /// `destroy` destroys a widget that nothing destroyed yet.
    #[test]
    fn destroy_destroys_a_live_widget() {
        crate::gtk_test_main::run(|| {
            if let Some(destroys) = destroys_of_a_window(false) {
                assert_eq!(destroys, 1, "the hold did not destroy the window");
            }
        });
    }

    /// A second destroy of a widget emits no second "destroy": GTK 3
    /// removes the signal handlers of a widget in its first destroy.
    #[test]
    fn destroy_after_a_destroy_emits_no_second_destroy_signal() {
        crate::gtk_test_main::run(|| {
            if let Some(destroys) = destroys_of_a_window(true) {
                assert_eq!(destroys, 1, "the second destroy emitted again");
            }
        });
    }
}
