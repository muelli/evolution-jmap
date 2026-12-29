// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapUndoDeleteShellExtension`: the info bar with "Undo" after a collection
//! delete.
//!
//! An `EExtension` on `E_TYPE_SHELL_VIEW`. It works only on the views with the
//! names `"calendar"` and `"addressbook"`, and each view shows only its own kind
//! of collection. The view watches the `source-added` and `source-changed`
//! signals of `ESourceRegistry`. When a source gets a due time, the view submits
//! an `EAlert` to its shell content. The alert has an Undo button and closes at
//! the due time. A share that ended gives a warning with no button.
//!
//! `e_alert_add_widget` adds the button, not `e_alert_add_action`. The action
//! type of that function is `GtkAction` before 3.55 and `EUIAction` after it.
//! A widget is the same in both versions.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_uint};
use std::ptr;
use std::time::SystemTime;

use eds_sys::{
    EExtension, ESource, ESourceRegistry, e_extension_get_extensible, e_source_get_uid,
    e_source_registry_list_sources, e_source_write, e_source_write_finish,
};
use evo_sys::{
    EAlert, EShellView, GDK_CONTROL_MASK, GDK_KEY_z, GTK_RESPONSE_CLOSE, GdkEventKey, GtkButton,
    e_alert_add_widget, e_alert_new, e_alert_response, e_alert_set_primary_text,
    e_alert_sink_submit_alert, e_alert_start_timer, e_shell_get_default, e_shell_get_registry,
    e_shell_view_get_name, e_shell_view_get_shell_content, e_shell_view_get_shell_window,
    e_shell_view_get_type, e_shell_view_is_active, gdk_event_get_keyval, gdk_event_get_state,
    gtk_button_clicked, gtk_button_new_with_mnemonic, gtk_widget_show,
};
use gio_sys::GAsyncResult;
use glib_sys::{
    GError, GFALSE, GList, GTRUE, GType, g_error_free, g_list_free_full, gboolean, gpointer,
};
use gobject_sys::{
    GClosure, GObject, g_object_ref, g_object_unref, g_signal_connect_data, g_signal_connect_object,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::message_cstring;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::i18n::{N_, translate_static, translate_with};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_collection_sync::ChildKind;
use jmap_collection_sync::pending::Due;

use crate::hold::Hold;
use crate::undo_delete::notice::{Deleted, Notice, take_back_undo, undo, view_kind};

/// The Undo of a deferred delete in the calendar and contacts views.
pub struct UndoDeleteShell;

/// The registered `JmapUndoDeleteShellExtension` type.
pub type JmapUndoDeleteShellExtension = ExtensionObject<UndoDeleteShell>;

impl Extension for UndoDeleteShell {
    const TYPE_NAME: &'static CStr = c"JmapUndoDeleteShellExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EShellView";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_shell_view_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// The set of shown deletes on the view.
const SHOWN: ObjectData<Shown> = ObjectData::new(c"jmap-undo-delete-shown");

/// The deletes that a view showed an info bar for: the uid and the due time.
/// A new delete of the same source has a new due time, and gets a new info bar.
/// For a share that ended, the time is that of its mark.
type Shown = RefCell<HashSet<(String, i64)>>;

/// The Undo button of the info bar this view shows now, if any.
const ACTIVE: ObjectData<Active> = ObjectData::new(c"jmap-undo-delete-active");

/// A weak reference to the button. Once the info bar closes, GTK finalizes
/// the button, and this reports no button again without a reset of its own.
type Active = RefCell<Option<WeakBackend>>;

/// On a calendar or contacts view, connects to the registry and shows the deletes that are pending now.
unsafe fn constructed(extension: *mut EExtension) {
    unsafe {
        // SAFETY: `extension` is live. The extensible is the shell
        // view of this extension.
        let view: *mut EShellView = e_extension_get_extensible(extension).cast();
        let Some(kind) = read_string(e_shell_view_get_name(view))
            .as_deref()
            .and_then(view_kind)
        else {
            return;
        };
        let shell = e_shell_get_default();
        if shell.is_null() {
            return;
        }
        let registry = e_shell_get_registry(shell);
        if registry.is_null() {
            return;
        }

        SHOWN.set(view.cast(), Shown::default());
        ACTIVE.set(view.cast(), Active::default());

        // The view is the object of the connection, so GLib disconnects the
        // handlers when the view is finalized.
        // A share can start while Evolution runs, and end later.
        for signal in [c"source-added", c"source-changed"] {
            g_signal_connect_object(
                registry.cast(),
                signal.as_ptr(),
                gcallback(
                    on_source_changed
                        as unsafe extern "C" fn(*mut ESourceRegistry, *mut ESource, gpointer),
                ),
                view.cast(),
                0,
            );
        }

        // Item 174: Ctrl+Z undoes the delete while the bar shows. The key
        // reaches the window before the widget the user's focus is on, so
        // the connection is here, not on the bar itself (a stock
        // `EAlertBar` never takes focus). `view` is the data object, so
        // GLib disconnects this handler too when the view is finalized.
        let window = e_shell_view_get_shell_window(view);
        if !window.is_null() {
            g_signal_connect_object(
                window.cast(),
                c"key-press-event".as_ptr(),
                gcallback(
                    on_window_key_press
                        as unsafe extern "C" fn(
                            *mut GObject,
                            *mut GdkEventKey,
                            gpointer,
                        ) -> gboolean,
                ),
                view.cast(),
                0,
            );
        }

        // A delete can be pending when Evolution starts.
        let sources: *mut GList = e_source_registry_list_sources(registry, ptr::null());
        let mut link = sources;
        while !link.is_null() {
            consider(view, kind, (*link).data.cast());
            link = (*link).next;
        }
        g_list_free_full(sources, Some(unref));
    }
}

unsafe extern "C" fn unref(object: gpointer) {
    // SAFETY: a reference that the list owns.
    unsafe { g_object_unref(object.cast()) };
}

/// Whether a key event is the Ctrl+Z shortcut for Undo.
#[allow(non_upper_case_globals)]
fn is_undo_shortcut(keyval: c_uint, mod_state: c_uint) -> bool {
    keyval == GDK_KEY_z && (mod_state & GDK_CONTROL_MASK) != 0
}

/// Clicks this view's Undo button for Ctrl+Z, while the window shows the
/// view and an info bar is up. Every other key reaches its usual target.
///
/// `gtk_button_clicked` only emits the button's `clicked` signal; it does
/// not move the keyboard focus, so this keeps the focus right where Ctrl+Z
/// found it.
///
/// # Safety
///
/// The GLib signal system calls this. `view` is the shell view
/// `constructed` connected, and it is alive. `event` is a live `GdkEventKey`.
unsafe extern "C" fn on_window_key_press(
    _window: *mut GObject,
    event: *mut GdkEventKey,
    view: gpointer,
) -> gboolean {
    guard(
        "JmapUndoDeleteShellExtension::key-press",
        GFALSE,
        // SAFETY: `constructed` connected this handler for the live view, per
        // the contract. The window gives a live `event`.
        || unsafe {
            let view = view.cast::<EShellView>();
            if e_shell_view_is_active(view) == GFALSE {
                return GFALSE;
            }
            let mut keyval: c_uint = 0;
            let mut mod_state: c_uint = 0;
            // SAFETY: `event` is the live `GdkEventKey` this signal emission
            // passed, the same cast `on_source_key_press` uses.
            gdk_event_get_keyval(event.cast(), &mut keyval);
            gdk_event_get_state(event.cast(), &mut mod_state);
            if !is_undo_shortcut(keyval, mod_state) {
                return GFALSE;
            }
            let Some(active) = ACTIVE.get(view.cast()) else {
                return GFALSE;
            };
            let clicked = active.borrow().as_ref().is_some_and(|button| {
                button
                    .with_strong(|button| gtk_button_clicked(button.cast::<GtkButton>()))
                    .is_some()
            });
            if clicked { GTRUE } else { GFALSE }
        },
    )
}

/// # Safety
///
/// The GLib signal system calls this. `view` is the shell view of the
/// connection, and it is alive.
unsafe extern "C" fn on_source_changed(
    _registry: *mut ESourceRegistry,
    source: *mut ESource,
    view: gpointer,
) {
    guard(
        "JmapUndoDeleteShellExtension::source-changed",
        (),
        // SAFETY: `constructed` connected this handler for the live view, per the contract.
        // The registry gives a live `source`.
        || unsafe {
            let view = view.cast::<EShellView>();
            // SAFETY: a live view, and its name is a static string.
            if let Some(kind) = read_string(e_shell_view_get_name(view))
                .as_deref()
                .and_then(view_kind)
            {
                consider(view, kind, source);
            }
        },
    );
}

/// Shows the info bar for `source` if a delete of it is pending, or if it is a
/// share that ended, and the view did not show it before.
///
/// # Safety
///
/// `view` must be a live shell view that `constructed` gave the set of shown
/// deletes. `source` must be a valid `ESource`.
unsafe fn consider(view: *mut EShellView, kind: ChildKind, source: *mut ESource) {
    // SAFETY: a valid source by the contract of this function.
    let Some(deleted) = (unsafe { Deleted::read(source) }) else {
        return;
    };
    if deleted.kind != kind {
        return;
    }
    if deleted.is_shared() {
        // SAFETY: the contract of this function.
        unsafe { jmap_config::ended_share::watch(source) };
    }
    if let Some((primary, secondary)) = deleted.refusal() {
        // SAFETY: the contract of this function. The write needs no callback:
        // if it fails, the next start of Evolution shows the warning again.
        unsafe {
            // First, so that a second window does not show the warning too.
            jmap_config::delete_refused::write(source, None);
            e_source_write(source, ptr::null_mut(), None, ptr::null_mut());
            warn(view, &primary, &secondary);
        }
        return;
    }
    let ended = deleted.ended_share();
    let notice = deleted.notice(SystemTime::now());
    let since = match (&ended, &notice) {
        (Some(_), _) => deleted.ended,
        (None, Some(_)) => deleted.due.map(Due::stamp),
        (None, None) => None,
    };
    let Some(since) = since else {
        return;
    };
    // SAFETY: a valid source. The uid is a string that the source owns.
    let Some(uid) = (unsafe { read_string(e_source_get_uid(source)) }) else {
        return;
    };
    // SAFETY: `constructed` set the data before it connected the handler, and
    // the view frees it only when it is finalized.
    let Some(shown) = (unsafe { SHOWN.get(view.cast()) }) else {
        return;
    };
    // Only the main thread uses the set, and no borrow is open.
    if !shown.borrow_mut().insert((uid, since)) {
        return;
    }
    // SAFETY: the contract of this function.
    unsafe {
        if let Some((primary, secondary)) = ended {
            warn(view, &primary, &secondary);
        } else if let Some(notice) = notice {
            show(view, source, &notice);
        }
    }
}

/// Shows a warning in the content of `view`.
///
/// # Safety
///
/// `view` must be a live shell view, on the main loop.
unsafe fn warn(view: *mut EShellView, primary: &str, secondary: &str) {
    let (primary, secondary) = (message_cstring(primary), message_cstring(secondary));
    // SAFETY: the contract of this function. The view owns the content, and the
    // content keeps its own reference to the alert.
    unsafe {
        let alert: *mut EAlert = e_alert_new(
            c"system:simple-warning".as_ptr(),
            secondary.as_ptr(),
            ptr::null::<c_char>(),
        );
        if alert.is_null() {
            return;
        }
        e_alert_set_primary_text(alert, primary.as_ptr());
        e_alert_sink_submit_alert(e_shell_view_get_shell_content(view).cast(), alert);
        g_object_unref(alert.cast());
    }
}

/// The data of the Undo button: the source and the alert of the info bar.
struct UndoData {
    /// A strong reference.
    source: *mut ESource,
    /// A strong reference. The content shows an error if the undo fails.
    content: *mut GObject,
    /// A weak reference. The alert holds the button, so a strong reference
    /// makes a cycle.
    alert: WeakBackend,
    /// A weak reference to the view that shows the info bar.
    view: WeakBackend,
}

impl Drop for UndoData {
    fn drop(&mut self) {
        // SAFETY: the references that `show` took, released one time.
        unsafe {
            g_object_unref(self.source.cast());
            g_object_unref(self.content);
        }
    }
}

/// Makes the alert and submits it to the content of `view`.
///
/// # Safety
///
/// `view` must be a live shell view, and `source` a valid `ESource`.
unsafe fn show(view: *mut EShellView, source: *mut ESource, notice: &Notice) {
    let (Ok(primary), Ok(secondary)) = (
        CString::new(notice.primary.as_str()),
        CString::new(notice.secondary.as_str()),
    ) else {
        return;
    };
    // SAFETY: the view is live by the contract of this function. The view owns
    // the content. `system:simple-info` has one argument, the secondary text,
    // and the list of arguments ends with NULL.
    unsafe {
        let content = e_shell_view_get_shell_content(view);
        let alert: *mut EAlert = e_alert_new(
            c"system:simple-info".as_ptr(),
            secondary.as_ptr(),
            ptr::null::<c_char>(),
        );
        if alert.is_null() {
            return;
        }
        e_alert_set_primary_text(alert, primary.as_ptr());

        let button = gtk_button_new_with_mnemonic(translate_static(N_(c"_Undo")));
        gtk_widget_show(button);
        // Item 174: Ctrl+Z clicks this button. A later delete on the same
        // view replaces it; closing this one (Undo or the timeout) finalizes
        // the button, so `on_window_key_press` then finds no live button to
        // click, with no reset of its own needed.
        if let Some(active) = ACTIVE.get(view.cast()) {
            *active.borrow_mut() = Some(WeakBackend::new(button.cast()));
        }
        let data = Box::new(UndoData {
            source: g_object_ref(source.cast()).cast(),
            content: g_object_ref(content.cast()).cast(),
            alert: WeakBackend::new(alert.cast()),
            view: WeakBackend::new(view.cast()),
        });
        g_signal_connect_data(
            button.cast(),
            c"clicked".as_ptr(),
            gcallback(on_undo_clicked as unsafe extern "C" fn(*mut GObject, gpointer)),
            Box::into_raw(data).cast(),
            Some(free_undo_data),
            0,
        );
        // The alert takes the floating reference of the button.
        e_alert_add_widget(alert, button);
        e_alert_start_timer(alert, notice.seconds);
        e_alert_sink_submit_alert(content.cast(), alert);
        g_object_unref(alert.cast());
    }
}

unsafe extern "C" fn free_undo_data(data: gpointer, _closure: *mut GClosure) {
    // SAFETY: the box that `show` gave to the handler, freed one time.
    drop(unsafe { Box::from_raw(data.cast::<UndoData>()) });
}

/// Undoes the delete, sends the source to the registry and closes the info bar.
///
/// # Safety
///
/// The GLib signal system calls this. `data` is the [`UndoData`] of the button.
unsafe extern "C" fn on_undo_clicked(_button: *mut GObject, data: gpointer) {
    guard("JmapUndoDeleteShellExtension::undo", (), || unsafe {
        // SAFETY: the handler owns the data until the button is finalized.
        let data = &*data.cast::<UndoData>();
        let due = undo(data.source);
        // SAFETY: `data.content` is a live GObject, held strongly by `data`
        // itself for the full life of this call.
        let written = Box::new(WrittenContent {
            content: data.content,
            hold: Hold::new(data.content),
            view: data.view.with_strong(|view| WeakBackend::new(view)),
            due,
        });
        e_source_write(
            data.source,
            ptr::null_mut(),
            Some(on_written),
            Box::into_raw(written).cast(),
        );
        data.alert.with_strong(|alert| {
            // SAFETY: a strong reference for the call.
            e_alert_response(alert.cast(), GTK_RESPONSE_CLOSE);
        });
    });
}

/// The content of a pending "source written" callback, plus a hold that
/// detects a destroy of its window while the write is in flight.
struct WrittenContent {
    /// Same object as `hold` holds. Using it as an `EAlertSink` is only
    /// correct while `hold` is not disposed.
    content: *mut GObject,
    hold: Hold,
    /// The view that shows the info bar again after a refusal.
    view: Option<WeakBackend>,
    /// The due time that the undo cleared.
    due: Option<Due>,
}

/// Builds the alert text for a failed undo write, unless the shell destroyed
/// the content's window while the write was in flight: then there is nothing
/// left to show it in.
fn written_outcome(reason: &str, hold: &Hold) -> Option<String> {
    tracing::warn!("the undo of a collection delete was not saved: {reason}");
    if hold.disposed() {
        return None;
    }
    Some(translate_with(
        // TRANSLATORS: %1$s is the reason from the registry.
        c"The delete could not be undone: %1$s",
        &[reason],
    ))
}

/// Shows the info bar of `source` again, with the time that is left, so that
/// the user can click Undo again.
///
/// # Safety
///
/// `view` must be a live shell view that `constructed` gave the set of shown
/// deletes. `source` must be a valid `ESource`.
unsafe fn offer_again(view: *mut EShellView, source: *mut ESource, due: Due) {
    // SAFETY: the contract of this function. The strings belong to their objects.
    unsafe {
        let uid = read_string(e_source_get_uid(source));
        let kind = read_string(e_shell_view_get_name(view));
        if let (Some(uid), Some(shown)) = (uid, SHOWN.get(view.cast())) {
            shown.borrow_mut().remove(&(uid, due.stamp()));
        }
        if let Some(kind) = kind.as_deref().and_then(view_kind) {
            consider(view, kind, source);
        }
    }
}

/// Shows an error in the content if the registry refused the undo, and offers
/// the undo again.
///
/// # Safety
///
/// GIO calls this once with the source of the write and the [`WrittenContent`]
/// that `on_undo_clicked` boxed.
unsafe extern "C" fn on_written(source: *mut GObject, result: *mut GAsyncResult, data: gpointer) {
    guard("JmapUndoDeleteShellExtension::written", (), || unsafe {
        // SAFETY: `on_undo_clicked` boxed this for exactly this call.
        let written = Box::from_raw(data.cast::<WrittenContent>());
        let mut error: *mut GError = ptr::null_mut();
        if e_source_write_finish(source.cast(), result, &mut error) == GFALSE {
            let reason = if error.is_null() {
                String::new()
            } else {
                read_string((*error).message).unwrap_or_default()
            };
            if let Some(due) = written.due {
                take_back_undo(source.cast(), due);
                if let Some(view) = &written.view {
                    view.with_strong(|view| offer_again(view.cast(), source.cast(), due));
                }
            }
            // The shell can destroy the content's window while the write
            // runs; then there is no window left to show the alert in.
            if let Some(text) = written_outcome(&reason, &written.hold)
                && let Ok(text) = CString::new(text)
            {
                let alert = e_alert_new(
                    c"system:simple-error".as_ptr(),
                    text.as_ptr(),
                    ptr::null::<c_char>(),
                );
                if !alert.is_null() {
                    e_alert_sink_submit_alert(written.content.cast(), alert);
                    g_object_unref(alert.cast());
                }
            }
            if !error.is_null() {
                g_error_free(error);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use gobject_sys::{G_TYPE_OBJECT, g_object_new_with_properties, g_object_run_dispose};

    use super::*;

    /// A bare `GObject`, which needs no EDS, no D-Bus and no display.
    fn plain_object() -> *mut GObject {
        // SAFETY: this sets no properties, so the count is zero and both
        // arrays can be NULL.
        unsafe { g_object_new_with_properties(G_TYPE_OBJECT, 0, ptr::null_mut(), ptr::null()) }
    }

    /// Before the window is destroyed, a write failure builds an alert.
    #[test]
    fn a_write_failure_builds_an_alert_while_the_window_is_live() {
        let object = plain_object();
        // SAFETY: `object` is live, and this test holds one reference.
        let hold = unsafe { Hold::new(object) };
        assert!(written_outcome("boom", &hold).is_some());
        // SAFETY: releases the test's own reference, the last one.
        unsafe { g_object_unref(object) };
    }

    /// The shell can destroy the content's window while the write is in
    /// flight. `on_written` must not build an alert for a window that is
    /// gone, even though `WrittenContent::hold` still keeps the object from
    /// finalizing.
    #[test]
    fn a_write_failure_builds_no_alert_once_the_window_is_destroyed() {
        let object = plain_object();
        // SAFETY: `object` is live, and this test holds one reference.
        let hold = unsafe { Hold::new(object) };
        // SAFETY: `object` is live. This simulates `gtk_widget_destroy`
        // disposing the window while the hold's own reference remains.
        unsafe { g_object_run_dispose(object) };
        assert_eq!(
            written_outcome("boom", &hold),
            None,
            "must not build an alert for a destroyed window"
        );
        // SAFETY: releases the test's own reference, the last one.
        unsafe { g_object_unref(object) };
    }

    /// Item 174: Ctrl+Z is the shortcut for Undo.
    #[test]
    fn ctrl_z_is_the_undo_shortcut() {
        assert!(is_undo_shortcut(GDK_KEY_z, GDK_CONTROL_MASK));
    }

    /// Z alone, with no modifier, is a normal typed letter, not the shortcut.
    #[test]
    fn z_alone_is_not_the_undo_shortcut() {
        assert!(!is_undo_shortcut(GDK_KEY_z, 0));
    }

    /// Ctrl held for a different key is not the Undo shortcut either.
    #[test]
    fn ctrl_without_z_is_not_the_undo_shortcut() {
        assert!(!is_undo_shortcut(0xff0d, GDK_CONTROL_MASK));
    }
}
