// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The dialog that asks which identity to try.
//!
//! It opens while the client reads the identities again, because the user can
//! have added one since the composer opened. If one covers the address now, or
//! if there is nothing to choose from, the dialog closes itself and the message
//! goes on.

use std::cell::RefCell;
use std::ffi::{CStr, c_int};
use std::ptr;

use evo_sys::{
    ATK_ROLE_STATUSBAR, GTK_ORIENTATION_HORIZONTAL, GTK_ORIENTATION_VERTICAL, GTK_RESPONSE_CANCEL,
    GTK_RESPONSE_OK, GtkWidget, GtkWindow, gtk_box_new, gtk_box_pack_start,
    gtk_combo_box_get_active, gtk_combo_box_set_active, gtk_combo_box_text_append,
    gtk_combo_box_text_new, gtk_container_add, gtk_container_set_border_width,
    gtk_dialog_add_button, gtk_dialog_get_content_area, gtk_dialog_new, gtk_dialog_response,
    gtk_dialog_run, gtk_dialog_set_default_response, gtk_dialog_set_response_sensitive,
    gtk_label_new, gtk_label_new_with_mnemonic, gtk_label_set_mnemonic_widget, gtk_label_set_text,
    gtk_label_set_xalign, gtk_widget_grab_focus, gtk_widget_set_hexpand, gtk_widget_set_visible,
    gtk_widget_show_all, gtk_window_set_title, gtk_window_set_transient_for,
};
use glib_sys::{GFALSE, GTRUE};
use gobject_sys::GObject;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::i18n::{N_, translate_static, translate_with};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::source::ascii_address;
use jmap_collection_sync::resources::visible_text;
use jmap_mail_sync::identity::{Choice, choices_for};
use jmap_proto::mail::Identity;

use super::Settled;
use crate::dispatch;
use crate::hold::Hold;
use crate::widget;

// TRANSLATORS: an identity is an address that the mail server lets the account
// send from.
const TITLE: &CStr = N_(c"Choose an Identity");
const CHECKING: &CStr = N_(c"Checking which addresses this account can send from…");
// TRANSLATORS: %1$s is the email address in the From line of the message.
const NO_IDENTITY: &CStr = N_(c"The server lists no identity for %1$s.");
// TRANSLATORS: %1$s is the email address in the From line of the message.
const CONSEQUENCE: &CStr = N_(
    c"You can try to send the message with one of the identities of this account. The message still says that it is from %1$s. Delivery failure reports go to the address of the chosen identity. The server can refuse the message.",
);
const IDENTITY_LABEL: &CStr = N_(c"_Identity:");
const SEND_LABEL: &CStr = N_(c"_Try to Send");

/// The dialog closed itself: there is no question.
const RESPONSE_GO_ON: c_int = 1;

const TEXT_WIDTH_CHARS: c_int = 56;

/// The state of one dialog, as qdata on it.
struct Ui {
    /// The sender address as the user wrote it.
    shown: String,
    /// The sender address as the transport gets it.
    address: String,
    /// The identities from before the dialog, for a fetch that fails.
    known: Option<Vec<Identity>>,
    /// The addresses in the order of the rows of `combo`.
    offered: Vec<String>,
    headline: *mut GtkWidget,
    consequence: *mut GtkWidget,
    row: *mut GtkWidget,
    combo: *mut GtkWidget,
}

static UI: ObjectData<RefCell<Ui>> = ObjectData::new(c"jmap-send-identity-dialog");

/// Asks which identity to try for a message from `address`.
///
/// `fetch` runs on a worker thread and gives the identities. `known` is an
/// older list, or `None`.
///
/// # Safety
///
/// `parent` must be NULL or a live window, on the main loop. This function runs
/// a nested main loop.
pub(crate) unsafe fn ask<F>(
    parent: *mut GtkWindow,
    address: &str,
    known: Option<Vec<Identity>>,
    fetch: F,
) -> Settled
where
    F: FnOnce() -> Result<Vec<Identity>, String> + Send + 'static,
{
    // SAFETY: the dialog is new, and the hold keeps it until this block ends.
    unsafe {
        let dialog = build(parent, address, known);
        let hold = Hold::new(dialog.cast());
        dispatch::spawn_for(dialog.cast(), fetch, |dialog, outcome| {
            // `spawn_for` gives a live dialog, on the main loop.
            show(dialog, outcome);
        });
        let response = gtk_dialog_run(dialog.cast());
        let settled = answer(dialog.cast(), response);
        hold.destroy();
        settled
    }
}

/// The meaning of `response`. All responses but the two of the dialog are a
/// cancel: Escape, the close button, or the end of the composer.
///
/// # Safety
///
/// `dialog` must be an object from [`build`] that is not finalized.
unsafe fn answer(dialog: *mut GObject, response: c_int) -> Settled {
    match response {
        RESPONSE_GO_ON => Settled::Proceed(None),
        GTK_RESPONSE_OK => {
            // SAFETY: per the contract. The dialog is live after a response.
            let choice = unsafe { UI.get(dialog) }.and_then(|ui| {
                let ui = ui.borrow();
                // SAFETY: the combo is a child of the live dialog.
                let active = unsafe { gtk_combo_box_get_active(ui.combo.cast()) };
                let identity = ui.offered.get(usize::try_from(active).ok()?)?;
                Some(Choice {
                    address: ui.address.clone(),
                    identity: identity.clone(),
                })
            });
            choice.map_or(Settled::Cancelled, |choice| Settled::Proceed(Some(choice)))
        }
        _ => Settled::Cancelled,
    }
}

/// Builds the dialog in its first state: the client reads the identities.
///
/// # Safety
///
/// As [`ask`]. The caller owns the dialog and must destroy it.
unsafe fn build(
    parent: *mut GtkWindow,
    address: &str,
    known: Option<Vec<Identity>>,
) -> *mut GtkWidget {
    // SAFETY: each widget is new, and the dialog holds them. The setters copy
    // their strings.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(TITLE));
        gtk_window_set_transient_for(dialog.cast(), parent);
        widget::set_bool_named(dialog.cast(), c"modal", true);
        widget::set_bool_named(dialog.cast(), c"destroy-with-parent", true);
        widget::set_bool_named(dialog.cast(), c"resizable", false);
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Cancel")),
            GTK_RESPONSE_CANCEL,
        );
        gtk_dialog_add_button(dialog.cast(), translate_static(SEND_LABEL), GTK_RESPONSE_OK);
        gtk_dialog_set_response_sensitive(dialog.cast(), GTK_RESPONSE_OK, GFALSE);
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let content_area = gtk_dialog_get_content_area(dialog.cast());
        gtk_container_set_border_width(content_area.cast(), 12);
        // The space between the identity and the buttons.
        widget::set_int_named(content_area.cast(), c"spacing", 12);
        let content = gtk_box_new(GTK_ORIENTATION_VERTICAL, 12);
        gtk_container_add(content_area.cast(), content);

        let headline = text_label();
        // A screen reader reads a new text of a status bar.
        widget::set_accessible_role(headline.cast(), ATK_ROLE_STATUSBAR);
        gtk_label_set_text(headline.cast(), translate_static(CHECKING));
        gtk_box_pack_start(content.cast(), headline, GFALSE, GFALSE, 0);
        let consequence = text_label();
        gtk_box_pack_start(content.cast(), consequence, GFALSE, GFALSE, 0);

        let row = gtk_box_new(GTK_ORIENTATION_HORIZONTAL, 6);
        let label = gtk_label_new_with_mnemonic(translate_static(IDENTITY_LABEL));
        let combo = gtk_combo_box_text_new();
        gtk_label_set_mnemonic_widget(label.cast(), combo);
        gtk_widget_set_hexpand(combo, GTRUE);
        gtk_box_pack_start(row.cast(), label, GFALSE, GFALSE, 0);
        gtk_box_pack_start(row.cast(), combo, GTRUE, GTRUE, 0);
        gtk_box_pack_start(content.cast(), row, GFALSE, GFALSE, 0);

        gtk_widget_show_all(content);
        gtk_widget_set_visible(consequence, GFALSE);
        gtk_widget_set_visible(row, GFALSE);

        UI.set(
            dialog.cast(),
            RefCell::new(Ui {
                shown: address.to_owned(),
                address: ascii_address(address).into_owned(),
                known,
                offered: Vec::new(),
                headline,
                consequence,
                row,
                combo,
            }),
        );
        dialog
    }
}

/// An empty label that wraps its text.
///
/// # Safety
///
/// Call on the main loop. The caller owns the floating widget.
unsafe fn text_label() -> *mut GtkWidget {
    // SAFETY: the label is new, and the property names are those of GtkLabel.
    unsafe {
        let label = gtk_label_new(ptr::null());
        gtk_label_set_xalign(label.cast(), 0.0);
        widget::set_bool_named(label.cast(), c"wrap", true);
        widget::set_enum_named(label.cast(), c"wrap-mode", widget::PANGO_WRAP_WORD_CHAR);
        widget::set_int_named(label.cast(), c"max-width-chars", TEXT_WIDTH_CHARS);
        label
    }
}

/// Shows the identities to choose from, or closes the dialog if there is no
/// question.
///
/// # Safety
///
/// `dialog` must be a live dialog from [`build`], on the main loop.
unsafe fn show(dialog: *mut GObject, outcome: Result<Vec<Identity>, String>) {
    // SAFETY: the dialog is live, per the contract.
    let Some(cell) = (unsafe { UI.get(dialog) }) else {
        return;
    };
    let mut ui = cell.borrow_mut();
    let identities = match outcome {
        Ok(identities) => Some(identities),
        Err(reason) => {
            tracing::warn!(reason, "could not read the identities before the send");
            ui.known.take()
        }
    };
    let choices = identities
        .as_deref()
        .and_then(|identities| choices_for(identities, &ui.address))
        .unwrap_or_default();
    if choices.is_empty() {
        drop(ui);
        // SAFETY: the dialog is live. The borrow is over, because the response
        // runs handlers.
        unsafe { gtk_dialog_response(dialog.cast(), RESPONSE_GO_ON) };
        return;
    }

    let address = visible_text(&ui.shown).unwrap_or_default();
    let headline = cstring_lossy(&translate_with(NO_IDENTITY, &[&address]));
    let consequence = cstring_lossy(&translate_with(CONSEQUENCE, &[&address]));
    // SAFETY: the widgets are children of the live dialog, and the calls copy
    // the strings.
    unsafe {
        gtk_label_set_text(ui.headline.cast(), headline.as_ptr());
        gtk_label_set_text(ui.consequence.cast(), consequence.as_ptr());
        for identity in &choices {
            let text = cstring_lossy(&row_text(identity));
            gtk_combo_box_text_append(ui.combo.cast(), ptr::null(), text.as_ptr());
        }
        gtk_combo_box_set_active(ui.combo.cast(), nearest(&choices, &ui.address));
        gtk_widget_set_visible(ui.consequence, GTRUE);
        gtk_widget_set_visible(ui.row, GTRUE);
        gtk_dialog_set_response_sensitive(dialog.cast(), GTK_RESPONSE_OK, GTRUE);
        // The dialog opened with the focus on Cancel.
        gtk_widget_grab_focus(ui.combo);
    }
    ui.offered = choices
        .iter()
        .map(|identity| identity.email.clone())
        .collect();
}

/// The row to select first: an identity in the domain of `address`, or the
/// first row.
fn nearest(choices: &[&Identity], address: &str) -> c_int {
    let domain = |address: &str| {
        address
            .rsplit_once('@')
            .map(|(_, domain)| domain.to_ascii_lowercase())
    };
    let wanted = domain(address);
    choices
        .iter()
        .position(|identity| wanted.is_some() && domain(&identity.email) == wanted)
        .and_then(|index| c_int::try_from(index).ok())
        .unwrap_or(0)
}

/// `Name <address>`, or the address if the identity has no name.
fn row_text(identity: &Identity) -> String {
    let address = visible_text(&identity.email).unwrap_or_default();
    match visible_text(&identity.name) {
        Some(name) => format!("{name} <{address}>"),
        None => address,
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_char;
    use std::sync::mpsc;

    use evo_sys::{gtk_dialog_get_widget_for_response, gtk_label_get_text};
    use glib_sys::{
        G_SOURCE_CONTINUE, G_SOURCE_REMOVE, g_idle_add, g_idle_remove_by_data, gboolean, gpointer,
    };
    use jmap_proto::Id;

    use super::*;

    unsafe extern "C" {
        fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
        fn gtk_widget_get_sensitive(widget: *mut GtkWidget) -> gboolean;
        fn gtk_window_list_toplevels() -> *mut glib_sys::GList;
    }

    const FROM: &str = "itvks@example.com";

    fn identity(name: &str, email: &str) -> Identity {
        let mut identity = Identity::new(name, email);
        identity.id = Some(Id::new(email));
        identity
    }

    fn two() -> Vec<Identity> {
        vec![
            identity("Alice", "alice@example.net"),
            identity("Alice at work", "alice@example.com"),
        ]
    }

    /// What a test does with the open dialog: returns the response, or `None`
    /// to look again later.
    type Act = fn(*mut GObject, &Ui) -> Option<c_int>;

    unsafe extern "C" fn act_on_dialog(data: gpointer) -> gboolean {
        // SAFETY: `data` is the `Act` of `asked`, and the toplevels are live.
        unsafe {
            let act = *data.cast::<Act>();
            let list = gtk_window_list_toplevels();
            let mut node = list;
            let mut found = None;
            while !node.is_null() {
                let window: *mut GObject = (*node).data.cast();
                if let Some(ui) = UI.get(window)
                    && let Some(response) = act(window, &ui.borrow())
                {
                    found = Some((window, response));
                }
                node = (*node).next;
            }
            glib_sys::g_list_free(list);
            match found {
                Some((dialog, response)) => {
                    gtk_dialog_response(dialog.cast(), response);
                    G_SOURCE_REMOVE
                }
                None => G_SOURCE_CONTINUE,
            }
        }
    }

    /// Runs the dialog for [`FROM`] and lets `act` answer it. `None` with no
    /// display.
    fn asked(
        known: Option<Vec<Identity>>,
        fetched: Result<Vec<Identity>, String>,
        act: Option<Act>,
    ) -> Option<Settled> {
        asked_for(FROM, known, fetched, act)
    }

    /// [`asked`] for a message from `address`.
    fn asked_for(
        address: &'static str,
        known: Option<Vec<Identity>>,
        fetched: Result<Vec<Identity>, String>,
        act: Option<Act>,
    ) -> Option<Settled> {
        let (result, wait) = mpsc::channel();
        crate::gtk_test_main::run(move || {
            // SAFETY: GTK stays on this thread, and `act` outlives the dialog.
            unsafe {
                if gtk_init_check(ptr::null_mut(), ptr::null_mut()) == GFALSE {
                    eprintln!("skipped: no display for GTK");
                    result.send(None).unwrap();
                    return;
                }
                if let Some(act) = &act {
                    g_idle_add(Some(act_on_dialog), ptr::from_ref(act) as gpointer);
                }
                let settled = ask(ptr::null_mut(), address, known, move || fetched);
                if let Some(act) = &act {
                    // An `act` that found no question still waits.
                    g_idle_remove_by_data(ptr::from_ref(act) as gpointer);
                }
                result.send(Some(settled)).unwrap();
            }
        });
        wait.recv().unwrap()
    }

    fn text_of(label: *mut GtkWidget) -> String {
        // SAFETY: the label is live, and its text is NUL-terminated.
        unsafe { CStr::from_ptr(gtk_label_get_text(label.cast())) }
            .to_string_lossy()
            .into_owned()
    }

    fn chose(email: &str) -> Settled {
        Settled::Proceed(Some(Choice {
            address: FROM.to_owned(),
            identity: email.to_owned(),
        }))
    }

    #[test]
    fn the_chosen_identity_is_the_answer() {
        let settled = asked(
            None,
            Ok(two()),
            Some(|dialog, ui| {
                if ui.offered.is_empty() {
                    return None;
                }
                assert!(text_of(ui.headline).contains(FROM));
                let consequence = text_of(ui.consequence);
                assert!(consequence.contains(FROM), "{consequence}");
                assert!(
                    consequence.contains("failure reports go to the address"),
                    "{consequence}"
                );
                // SAFETY: the dialog and its widgets are live.
                unsafe {
                    let send = gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);
                    assert_ne!(gtk_widget_get_sensitive(send), GFALSE);
                    // The row in the domain of the sender comes first.
                    assert_eq!(gtk_combo_box_get_active(ui.combo.cast()), 1);
                    gtk_combo_box_set_active(ui.combo.cast(), 0);
                }
                Some(GTK_RESPONSE_OK)
            }),
        );
        if let Some(settled) = settled {
            assert_eq!(settled, chose("alice@example.net"));
        }
    }

    #[test]
    fn cancel_leaves_the_message_unsent() {
        let settled = asked(
            None,
            Ok(two()),
            Some(|_, ui| (!ui.offered.is_empty()).then_some(GTK_RESPONSE_CANCEL)),
        );
        if let Some(settled) = settled {
            assert_eq!(settled, Settled::Cancelled);
        }
    }

    /// Before the answer of the server there is nothing to choose, but Cancel
    /// works.
    #[test]
    fn cancel_works_while_the_client_reads_the_identities() {
        let settled = asked(
            None,
            Ok(two()),
            Some(|dialog, ui| {
                if ui.offered.is_empty() {
                    // SAFETY: the dialog is live.
                    unsafe {
                        let send =
                            gtk_dialog_get_widget_for_response(dialog.cast(), GTK_RESPONSE_OK);
                        assert_eq!(gtk_widget_get_sensitive(send), GFALSE);
                    }
                }
                Some(GTK_RESPONSE_CANCEL)
            }),
        );
        if let Some(settled) = settled {
            assert_eq!(settled, Settled::Cancelled);
        }
    }

    #[test]
    fn no_question_stays_when_an_identity_covers_the_address_now() {
        let mut identities = two();
        identities.push(identity("", FROM));
        if let Some(settled) = asked(Some(two()), Ok(identities), None) {
            assert_eq!(settled, Settled::Proceed(None));
        }
    }

    /// The transport gets the address with its domain in ASCII.
    #[test]
    fn an_internationalised_domain_is_the_same_address_in_both_forms() {
        let typed = "vera@m\u{fc}nchen.example";
        let ascii = "vera@xn--mnchen-3ya.example";
        let covered = vec![identity("Vera", ascii)];
        // A question is a failure: Cancel ends it.
        let act: Act = |_, ui| (!ui.offered.is_empty()).then_some(GTK_RESPONSE_CANCEL);
        if let Some(settled) = asked_for(typed, None, Ok(covered), Some(act)) {
            assert_eq!(settled, Settled::Proceed(None));
        }
        let settled = asked_for(
            typed,
            None,
            Ok(two()),
            Some(|_, ui| {
                (!ui.offered.is_empty()).then(|| {
                    assert!(text_of(ui.headline).contains("vera@m\u{fc}nchen.example"));
                    GTK_RESPONSE_OK
                })
            }),
        );
        if let Some(settled) = settled {
            let Settled::Proceed(Some(choice)) = settled else {
                panic!("no choice: {settled:?}");
            };
            assert_eq!(choice.address, ascii);
        }
    }

    #[test]
    fn a_failed_fetch_offers_the_known_identities_or_leaves_it_to_the_send() {
        let failed = || Err("no connection".to_owned());
        if let Some(settled) = asked(None, failed(), None) {
            assert_eq!(settled, Settled::Proceed(None));
        }
        let settled = asked(
            Some(two()),
            failed(),
            Some(|_, ui| (!ui.offered.is_empty()).then_some(GTK_RESPONSE_OK)),
        );
        if let Some(settled) = settled {
            assert_eq!(settled, chose("alice@example.com"));
        }
    }

    #[test]
    fn an_account_with_no_identity_to_offer_asks_nothing() {
        let wildcard = vec![identity("Any", "*@example.net")];
        if let Some(settled) = asked(None, Ok(wildcard), None) {
            assert_eq!(settled, Settled::Proceed(None));
        }
    }

    #[test]
    fn a_row_shows_the_name_and_the_address() {
        assert_eq!(
            row_text(&identity("Alice", "alice@example.com")),
            "Alice <alice@example.com>"
        );
        assert_eq!(
            row_text(&identity("", "alice@example.com")),
            "alice@example.com"
        );
    }
}
