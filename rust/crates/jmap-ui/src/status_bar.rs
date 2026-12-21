// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An account editor page's status line, shown as a `GtkInfoBar`.
//!
//! A plain `GtkLabel` gives a status message no colour and no icon, so a
//! server error reads the same as "contacting the server". This wraps the
//! label in the kind of bar Evolution uses for its own alerts, and picks
//! its colour and icon from the kind of message. A close button shows only
//! where the error does not lock the rest of the page (a failed write, for
//! example): the user can dismiss it and keep using the page. A load
//! failure has none, because nothing else on the page works until it
//! reloads; neither does a warning (for example, being offline) or plain
//! information, because each names a state the page is still in.

use std::ffi::c_int;

use evo_sys::{
    GTK_MESSAGE_ERROR, GTK_MESSAGE_INFO, GTK_MESSAGE_WARNING, GTK_RESPONSE_CLOSE, GtkMessageType,
    GtkWidget, gtk_box_pack_start, gtk_container_add, gtk_info_bar_add_button,
    gtk_info_bar_get_content_area, gtk_info_bar_new, gtk_info_bar_set_message_type, gtk_label_new,
    gtk_label_set_text, gtk_label_set_xalign, gtk_scrolled_window_get_type,
    gtk_widget_get_allocated_height, gtk_widget_get_allocated_width, gtk_widget_get_parent,
    gtk_widget_get_preferred_height_for_width, gtk_widget_get_toplevel, gtk_widget_hide,
    gtk_widget_queue_draw, gtk_widget_set_sensitive, gtk_widget_set_visible, gtk_widget_show,
    gtk_window_get_type, gtk_window_resize,
};
use glib_sys::{GFALSE, gpointer};
use gobject_sys::{g_signal_connect_data, g_type_check_instance_is_a};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate_static};

use crate::widget;

// No mnemonic: the dialogs that hold this bar already use Alt+C for "_Cancel".
const CLOSE_LABEL: &std::ffi::CStr = N_(c"Close");

/// The kind of a status message. Picks the info bar's colour and icon, and
/// whether a close button lets the user dismiss it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusKind {
    /// Plain information: the server is being contacted, or there is
    /// nothing to show yet.
    Info,
    /// A condition that locks part of the page, such as being offline.
    Warning,
    /// A failure that does not lock the rest of the page, such as a write
    /// the server refused: the other controls stay usable.
    Error,
    /// A failure that leaves nothing else on the page usable, such as a
    /// failed load: closing the message would not free up anything.
    BlockingError,
}

impl StatusKind {
    fn message_type(self) -> GtkMessageType {
        match self {
            StatusKind::Info => GTK_MESSAGE_INFO,
            StatusKind::Warning => GTK_MESSAGE_WARNING,
            StatusKind::Error | StatusKind::BlockingError => GTK_MESSAGE_ERROR,
        }
    }

    fn closable(self) -> bool {
        self == StatusKind::Error
    }
}

/// A `GtkInfoBar` wrapping one status label and one close button. Copied
/// around like the raw widget pointers this crate's other page state holds.
#[derive(Clone, Copy)]
pub(crate) struct StatusBar {
    bar: *mut GtkWidget,
    label: *mut GtkWidget,
    close: *mut GtkWidget,
}

impl StatusBar {
    /// Builds the bar and packs it at the top of `content`, a vertical box.
    ///
    /// # Safety
    ///
    /// `content` must be a live `GtkBox`, under construction on the main loop.
    pub(crate) unsafe fn build(content: *mut GtkWidget) -> StatusBar {
        // SAFETY: content is a live GtkBox, per the contract. The bar and its
        // children stay alive as long as the page that owns `content` does.
        unsafe {
            let bar = gtk_info_bar_new();
            let area = gtk_info_bar_get_content_area(bar.cast());

            let label = gtk_label_new(std::ptr::null());
            gtk_label_set_xalign(label.cast(), 0.0);
            widget::set_bool_named(label.cast(), c"wrap", true);
            widget::set_enum_named(label.cast(), c"wrap-mode", widget::PANGO_WRAP_WORD_CHAR);
            widget::set_accessible_role(label.cast(), evo_sys::ATK_ROLE_STATUSBAR);
            gtk_container_add(area.cast(), label);

            let close = gtk_info_bar_add_button(
                bar.cast(),
                translate_static(CLOSE_LABEL),
                GTK_RESPONSE_CLOSE,
            );
            gtk_widget_set_visible(close, GFALSE);
            gtk_widget_set_sensitive(close, GFALSE);

            g_signal_connect_data(
                bar.cast(),
                c"response".as_ptr(),
                gcallback(on_response as unsafe extern "C" fn(*mut GtkWidget, c_int, gpointer)),
                std::ptr::null_mut(),
                None,
                0,
            );

            gtk_box_pack_start(content.cast(), bar, GFALSE, GFALSE, 0);
            StatusBar { bar, label, close }
        }
    }

    /// A placeholder with no real widgets, for a test that builds a page's
    /// state by hand to check state logic with no display, and never shows
    /// or reads this bar.
    #[cfg(test)]
    pub(crate) fn null() -> StatusBar {
        StatusBar {
            bar: std::ptr::null_mut(),
            label: std::ptr::null_mut(),
            close: std::ptr::null_mut(),
        }
    }

    /// The label inside the bar. No production caller reads a status
    /// message back; this exists for a test that checks the text shown.
    #[cfg(test)]
    pub(crate) fn label(&self) -> *mut GtkWidget {
        self.label
    }

    /// The bar itself, for a test that checks its colour.
    #[cfg(test)]
    pub(crate) fn bar(&self) -> *mut GtkWidget {
        self.bar
    }

    /// The close button, for a test that checks whether it can be used.
    #[cfg(test)]
    pub(crate) fn close_button(&self) -> *mut GtkWidget {
        self.close
    }

    /// Shows `text` with the colour and icon of `kind`. An empty `text`
    /// hides the bar.
    ///
    /// # Safety
    ///
    /// The bar and its children must still be live.
    pub(crate) unsafe fn set(&self, text: &str, kind: StatusKind) {
        let c_text = cstring_lossy(text);
        // SAFETY: the label, the bar and the close button are live children
        // of the page.
        unsafe {
            gtk_label_set_text(self.label.cast(), c_text.as_ptr());
            if text.is_empty() {
                gtk_widget_hide(self.bar);
            } else {
                gtk_info_bar_set_message_type(self.bar.cast(), kind.message_type());
                let closable = widget::flag(kind.closable());
                gtk_widget_set_visible(self.close, closable);
                gtk_widget_set_sensitive(self.close, closable);
                gtk_widget_show(self.bar);
                grow_toplevel_if_clipped(self.bar);
                queue_toplevel_redraw(self.bar);
            }
        }
    }
}

/// Queues a full redraw of the bar's toplevel window.
///
/// A message that changes the bar's height can leave a stale row where the
/// previous, shorter message used to end: a partial redraw misses it under
/// some window managers. A full redraw of the toplevel always repaints it.
///
/// # Safety
///
/// `bar` must be a live widget.
unsafe fn queue_toplevel_redraw(bar: *mut GtkWidget) {
    // SAFETY: bar is live, per the contract; its toplevel stays live as long
    // as bar does.
    unsafe {
        let toplevel = gtk_widget_get_toplevel(bar);
        if g_type_check_instance_is_a(toplevel.cast(), gtk_window_get_type()) != GFALSE {
            gtk_widget_queue_draw(toplevel);
        }
    }
}

/// Grows the bar's toplevel window when its enclosing `GtkScrolledWindow`
/// gives it less height than it now needs.
///
/// Every account editor page that holds this bar (Sharing, Delegates,
/// Filters, Vacation) is itself a `GtkScrolledWindow`, so a wrapped page
/// scrolls instead of growing when its content needs more room. The visible
/// frame of that `GtkScrolledWindow` keeps the size it had before the
/// message changed, even once the bar itself needs more height, so a long
/// message just clips instead of scrolling into view. This walks up to that
/// `GtkScrolledWindow`, if any, and widens the toplevel window by the part
/// of the bar's now-needed height that the frame does not cover.
///
/// A changed label already invalidates its own cached size on the spot, so
/// asking for the bar's preferred height at its current width gives today's
/// answer at once, before the next main-loop turn reallocates anything.
///
/// # Safety
///
/// `bar` must be a live widget.
unsafe fn grow_toplevel_if_clipped(bar: *mut GtkWidget) {
    // SAFETY: each ancestor this walk reaches is a live widget, because a
    // widget's parent stays alive as long as the widget itself does.
    unsafe {
        let mut ancestor = gtk_widget_get_parent(bar);
        while !ancestor.is_null()
            && g_type_check_instance_is_a(ancestor.cast(), gtk_scrolled_window_get_type()) == GFALSE
        {
            ancestor = gtk_widget_get_parent(ancestor);
        }
        if ancestor.is_null() {
            return;
        }
        let scroller = ancestor;

        let bar_width = gtk_widget_get_allocated_width(bar);
        let frame_height = gtk_widget_get_allocated_height(scroller);
        if bar_width <= 0 || frame_height <= 0 {
            return;
        }
        let mut minimum = 0;
        let mut needed = 0;
        gtk_widget_get_preferred_height_for_width(bar, bar_width, &mut minimum, &mut needed);
        let overflow = needed - frame_height;
        if overflow <= 0 {
            return;
        }

        let toplevel = gtk_widget_get_toplevel(scroller);
        if g_type_check_instance_is_a(toplevel.cast(), gtk_window_get_type()) == GFALSE {
            return;
        }
        let width = gtk_widget_get_allocated_width(toplevel);
        let height = gtk_widget_get_allocated_height(toplevel);
        if width <= 0 || height <= 0 {
            return;
        }
        gtk_window_resize(toplevel.cast(), width, height + overflow);
    }
}

/// Hides the bar when the user clicks its close button. The next call to
/// [`StatusBar::set`] shows it again.
unsafe extern "C" fn on_response(bar: *mut GtkWidget, response_id: c_int, _data: gpointer) {
    if response_id == GTK_RESPONSE_CLOSE {
        // SAFETY: the emitter is the live bar; hiding it does not destroy it.
        unsafe { gtk_widget_hide(bar) };
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_char;

    use evo_sys::{
        GTK_ORIENTATION_VERTICAL, gtk_box_new, gtk_info_bar_get_message_type, gtk_info_bar_response,
    };
    use glib_sys::{GTRUE, gboolean};

    use super::*;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
        fn gtk_widget_get_visible(widget: *mut GtkWidget) -> gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> gboolean;
        fn gtk_bin_get_child(bin: *mut GtkWidget) -> *mut GtkWidget;
        fn gtk_label_get_mnemonic_keyval(label: *mut GtkWidget) -> u32;
        fn gtk_window_new(kind: c_int) -> *mut GtkWidget;
        fn gtk_scrolled_window_new(
            hadjustment: *mut std::ffi::c_void,
            vadjustment: *mut std::ffi::c_void,
        ) -> *mut GtkWidget;
        fn gtk_widget_set_size_request(widget: *mut GtkWidget, width: c_int, height: c_int);
        fn gtk_widget_show_all(widget: *mut GtkWidget);
        fn gtk_widget_destroy(widget: *mut GtkWidget);
        fn gtk_events_pending() -> gboolean;
        fn gtk_main_iteration() -> gboolean;
    }

    /// Runs the main loop until the display has answered a resize.
    fn settle() {
        let end = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < end {
            // SAFETY: GTK is initialised on this thread.
            while unsafe { gtk_events_pending() } != GFALSE {
                // SAFETY: as above.
                unsafe { gtk_main_iteration() };
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// `GtkScrolledWindow`'s `hscrollbar-policy` value (`gtkscrolledwindow.h`:
    /// NEVER = 2), the same every account editor page sets.
    const GTK_POLICY_NEVER: c_int = 2;

    /// Layout: a page like Sharing or Delegates is itself a
    /// `GtkScrolledWindow`. A long message must still fit in full, not be
    /// clipped by the frame the page had before the message grew. Needs a
    /// display; skips without one.
    #[test]
    fn a_long_message_grows_the_window_instead_of_clipping() {
        crate::gtk_test_main::run(|| {
            // SAFETY: GTK stays on this test thread.
            if unsafe { gtk_init_check(std::ptr::null_mut(), std::ptr::null_mut()) } == GFALSE {
                eprintln!("skipped: no display for GTK");
                return;
            }
            // SAFETY: a plain window and scrolled page stand in for the
            // account editor and one of its pages; every widget here is
            // destroyed before returning.
            unsafe {
                let window = gtk_window_new(0);
                gtk_widget_set_size_request(window, 420, -1);

                let scroller = gtk_scrolled_window_new(std::ptr::null_mut(), std::ptr::null_mut());
                widget::set_enum_named(scroller.cast(), c"hscrollbar-policy", GTK_POLICY_NEVER);
                gtk_container_add(window.cast(), scroller);

                let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 6);
                gtk_container_add(scroller.cast(), content);
                let status = StatusBar::build(content.cast());

                gtk_widget_show_all(window);
                settle();

                // A long message, written only after the page already
                // settled on its first, smaller size: the actual order the
                // operator's Sharing page error arrived in.
                status.set(
                    "the share could not be added: this server cannot look up an \
                     address; use Find to search for the principal. This message \
                     repeats to force several wrapped lines at this narrow a width: \
                     this server cannot look up an address; use Find to search for \
                     the principal.",
                    StatusKind::Error,
                );
                settle();

                let label_width = gtk_widget_get_allocated_width(status.label());
                let mut minimum = 0;
                let mut natural = 0;
                gtk_widget_get_preferred_height_for_width(
                    status.label(),
                    label_width,
                    &mut minimum,
                    &mut natural,
                );
                assert!(
                    gtk_widget_get_allocated_height(scroller) >= natural,
                    "the page's allocated height ({}) does not cover the label's \
                     natural height ({natural}) at width {label_width}: the message clips",
                    gtk_widget_get_allocated_height(scroller),
                );

                gtk_widget_destroy(window);
            }
        });
    }

    /// `GDK_KEY_VoidSymbol`: the keyval of a label with no mnemonic.
    const NO_MNEMONIC: u32 = 0x00ff_ffff;

    /// A content box with a status bar, or `None` with no display to build on.
    unsafe fn bar_for_test() -> Option<StatusBar> {
        // SAFETY: a fresh box, built on the test thread.
        unsafe {
            if gtk_init_check(std::ptr::null_mut(), std::ptr::null_mut()) == GFALSE {
                eprintln!("skipped: no display for GTK");
                return None;
            }
            let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 0);
            Some(StatusBar::build(content.cast()))
        }
    }

    #[test]
    fn each_kind_picks_its_message_type_and_whether_a_close_button_shows() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the bar is live until this closure returns.
            let Some(status) = (unsafe { bar_for_test() }) else {
                return;
            };
            for (kind, message_type, close_button) in [
                (StatusKind::Info, GTK_MESSAGE_INFO, GFALSE),
                (StatusKind::Warning, GTK_MESSAGE_WARNING, GFALSE),
                (StatusKind::Error, GTK_MESSAGE_ERROR, GTRUE),
                (StatusKind::BlockingError, GTK_MESSAGE_ERROR, GFALSE),
            ] {
                // SAFETY: status is live.
                unsafe { status.set("a message", kind) };
                assert_eq!(
                    unsafe { gtk_info_bar_get_message_type(status.bar().cast()) },
                    message_type
                );
                assert_eq!(
                    unsafe { gtk_widget_get_visible(status.close_button()) },
                    close_button
                );
                assert_eq!(
                    unsafe { gtk_widget_get_sensitive(status.close_button()) },
                    close_button,
                    "a hidden close button must not stay a usable control"
                );
            }
        });
    }

    /// Before, every status was a plain `GtkLabel`: no close button, no way
    /// to tell an error from "contacting the server" except by reading it.
    #[test]
    fn an_empty_status_hides_the_bar_and_a_later_one_shows_it_again() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the bar is live until this closure returns.
            let Some(status) = (unsafe { bar_for_test() }) else {
                return;
            };
            unsafe { status.set("not shared with anyone", StatusKind::Info) };
            assert_eq!(unsafe { gtk_widget_get_visible(status.bar()) }, GTRUE);

            unsafe { status.set("", StatusKind::Info) };
            assert_eq!(unsafe { gtk_widget_get_visible(status.bar()) }, GFALSE);

            unsafe { status.set("not shared with anyone", StatusKind::Info) };
            assert_eq!(unsafe { gtk_widget_get_visible(status.bar()) }, GTRUE);
        });
    }

    #[test]
    fn closing_an_error_hides_it_and_the_next_status_shows_the_bar_again() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the bar is live until this closure returns.
            let Some(status) = (unsafe { bar_for_test() }) else {
                return;
            };
            unsafe { status.set("the share could not be added", StatusKind::Error) };
            assert_eq!(unsafe { gtk_widget_get_visible(status.bar()) }, GTRUE);

            // SAFETY: a stand-in for a click on the bar's own close button.
            unsafe { gtk_info_bar_response(status.bar().cast(), GTK_RESPONSE_CLOSE) };
            assert_eq!(
                unsafe { gtk_widget_get_visible(status.bar()) },
                GFALSE,
                "the close button did not hide the bar"
            );

            unsafe { status.set("offline", StatusKind::Warning) };
            assert_eq!(
                unsafe { gtk_widget_get_visible(status.bar()) },
                GTRUE,
                "a later status stayed hidden after the bar was closed"
            );
        });
    }

    /// The bar sits in dialogs that already have a "_Cancel" button, such as
    /// the Find dialog. A "_Close" button there gave Alt+C to two buttons.
    #[test]
    fn the_close_button_takes_no_alt_key_from_the_dialog_it_is_in() {
        crate::gtk_test_main::run(|| {
            // SAFETY: the bar is live until this closure returns.
            let Some(status) = (unsafe { bar_for_test() }) else {
                return;
            };
            // SAFETY: the bar is live; its close button is a GtkButton with a label child.
            let keyval = unsafe {
                status.set("the search failed", StatusKind::Error);
                gtk_label_get_mnemonic_keyval(gtk_bin_get_child(status.close_button()))
            };
            assert_eq!(
                keyval, NO_MNEMONIC,
                "the close button has an Alt key that can clash with the dialog's own buttons"
            );
        });
    }
}
