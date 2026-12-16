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
    gtk_label_set_text, gtk_label_set_xalign, gtk_widget_hide, gtk_widget_set_sensitive,
    gtk_widget_set_visible, gtk_widget_show,
};
use glib_sys::{GFALSE, gpointer};
use gobject_sys::g_signal_connect_data;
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
            }
        }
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
