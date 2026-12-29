// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapSendLaterExtension`: the `EExtension` on `EMsgComposer`. It adds the
//! *File ▸ Send Later* submenu and gates it on the From account. It sends a
//! click through the message builder of the composer to
//! [`crate::send_later::submit::schedule_send`].
//!
//! The menu layer is `EUIManager`. The extension registers the actions under
//! a group name of its own, not under an existing group. Upstream
//! `e-composer-to-meeting.c` registers its own "composer" group for this
//! extensible in the same way. One call
//! (`e_ui_manager_add_actions_with_eui_data`) makes the actions and adds the
//! `.eui` fragment.
//!
//! The gate runs again at each From change (`notify::identity-uid` of
//! `EComposerHeaderTable`). Level 1 is the transport backend name of the
//! identity. It follows the evolution-ews chain: the identity source, then
//! `[Mail Submission]` `TransportUid`, then the backend name of the transport
//! source. Level 2 is a session fetch off the main loop. Its answer comes
//! back through [`crate::dispatch`], and a generation counter guards it. Thus
//! a slow fetch for the previous account cannot make the menu sensitive for
//! the current account.
//!
//! The menu follows the shell: it is insensitive while the shell is offline.
//! A known account stays, so the menu comes back at once with the network.
//!
//! On success, the extension destroys the composer window, as the usual send
//! path of Evolution does. On refusal, a modal message dialog tells why. The
//! message goes to Drafts first, thus the dialog also tells that a copy can
//! remain there.

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use eds_sys::{
    CamelAddress, CamelInternetAddress, CamelMedium, CamelMimeMessage, EExtension,
    camel_address_decode, camel_address_length, camel_internet_address_get,
    camel_internet_address_new, camel_medium_dup_headers, camel_medium_get_header,
    camel_medium_remove_header, camel_mime_message_get_from, camel_mime_message_get_recipients,
    camel_name_value_array_free, camel_name_value_array_get, camel_name_value_array_get_length,
    e_extension_get_extensible,
};
use evo_sys::{
    EActivity, EHTMLEditor, EMsgComposer, GTK_BUTTONS_CLOSE, GTK_DIALOG_DESTROY_WITH_PARENT,
    GTK_DIALOG_MODAL, GTK_MESSAGE_ERROR, GTK_RESPONSE_CANCEL, GTK_RESPONSE_CLOSE, GTK_RESPONSE_OK,
    GtkWidget, GtkWindow, e_activity_set_cancellable, e_activity_set_text, e_date_edit_get_entry,
    e_date_edit_get_time, e_date_edit_new, e_date_edit_set_show_time, e_date_edit_set_time,
    e_html_editor_get_ui_manager, e_html_editor_new_activity, e_msg_composer_get_editor,
    e_msg_composer_get_header_table, e_msg_composer_get_message, e_msg_composer_get_message_finish,
    e_msg_composer_get_type, gtk_combo_box_get_type, gtk_container_add, gtk_container_get_children,
    gtk_container_set_border_width, gtk_dialog_add_button, gtk_dialog_get_content_area,
    gtk_dialog_new, gtk_dialog_run, gtk_dialog_set_default_response,
    gtk_entry_set_activates_default, gtk_message_dialog_new, gtk_widget_destroy,
    gtk_widget_show_all, gtk_window_set_title, gtk_window_set_transient_for,
};
use evo_sys::{
    EUIAction, EUIActionEntry, EUIActionGroup, GVariant, e_ui_action_group_get_action,
    e_ui_action_set_label, e_ui_action_set_sensitive, e_ui_action_set_tooltip,
    e_ui_manager_add_actions_with_eui_data, e_ui_manager_get_action_group, g_action_get_name,
};
use gio_sys::GAsyncResult;
use glib_sys::{GError, GFALSE, GList, GTRUE, GType, g_error_free, g_list_free, gpointer};
use gobject_sys::{
    GObject, GParamSpec, GTypeInstance, g_object_unref, g_signal_connect_data,
    g_type_check_instance_is_a,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::i18n::{N_, translate, translate_static, translate_with};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::mime::write_message;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::source::ascii_address;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_mail_sync::identity::{self, CHOICE_HEADER};
use jmap_proto::mail::{Envelope, EnvelopeAddress, Identity};

use crate::dispatch;
use crate::hold::Hold;
use crate::link::{self, AccountLink, SendSource};
use crate::send_identity::account::jmap_connect_source;
use crate::send_identity::{self, Settled};
use crate::send_later::schedule::{self, Occurrence, Preset};
use crate::send_later::submit::{self, Scheduled};
use crate::widget;

const STATE: ObjectData<RefCell<SendState>> = ObjectData::new(c"jmap-send-later-state");

const CHECKING: &CStr = N_(c"Checking whether the sending account offers scheduled send…");
const NOT_JMAP: &CStr = N_(c"The selected sending account is not a JMAP account.");
const NOT_OFFERED: &CStr = N_(c"The account’s server does not offer scheduled send.");
const OFFLINE: &CStr = N_(c"You are offline. A message cannot be scheduled until you reconnect.");
// TRANSLATORS: %1$s is the reason the mail server gave.
const NOT_REACHED: &CStr = N_(c"The account’s server could not be asked: %1$s");
const OFFERED: &CStr = N_(c"The server holds the message and sends it at the chosen time.");
// TRANSLATORS: %1$s is the reason the mail server gave.
const REFUSED: &CStr = N_(
    c"The message could not be scheduled: %1$s (a copy may remain in the server’s Drafts folder)",
);
// TRANSLATORS: %1$s is a list with one line for each recipient: the address and the reply of the server.
const PARTLY_REFUSED: &CStr =
    N_(c"The server sends the message at the chosen time, but it refused these recipients:\n%1$s");
const NO_RECIPIENTS: &CStr = N_(c"The message names no recipients.");
const NO_FROM: &CStr = N_(c"The message has no From address.");
const TOO_FAR: &CStr = N_(c"The chosen time is further ahead than the server accepts.");
const NO_CLOCK: &CStr = N_(c"The local calendar could not name the chosen time.");
const STALE: &CStr =
    N_(c"The times in the menu are out of date. Open the menu again and choose a time.");
const NOT_FUTURE: &CStr = N_(c"That time has already passed. Choose one in the future.");
const SEND_TIME_NAME: &CStr = N_(c"Send time");
const SCHEDULING: &CStr = N_(c"Scheduling the message…");

/// The action of the submenu.
type MenuAction = *mut EUIAction;

/// The group that holds the preset actions. The code uses it to update their
/// labels later: "Today, 18:00" is correct only until 18:00.
type MenuActionGroup = *mut EUIActionGroup;

/// The preset and the moment of each menu item, from the top of the menu.
type Shown = Vec<(Preset, Occurrence)>;

/// The state of one composer, kept in a box as qdata on the composer.
struct SendState {
    /// The connected account of the current From identity, after the level-2
    /// fetch answers. A click submits through this account.
    link: Option<Arc<AccountLink>>,
    /// Protects against a slow fetch after a From change: only the newest
    /// fetch applies.
    generation: u64,
    /// True from a click until the server answers. A second click in this
    /// time must not stage and submit a second copy.
    in_flight: bool,
    /// Locks the composer while a send is in flight.
    busy: Option<Busy>,
    /// The shell state that the menu shows. The shell sends more than one
    /// signal for one change, and only the first one runs the gate again.
    offline: bool,
    /// The action of the submenu. Its sensitivity and tooltip are the visible
    /// part of the gate.
    menu_action: MenuAction,
    /// The group that holds the preset actions, used to update their labels.
    action_group: MenuActionGroup,
    /// The preset of each menu item, as the labels show them.
    presets: Shown,
}

impl SendState {
    /// The account and the hold limit of the server for one click. Returns
    /// `None` without a link or while a send is in flight.
    fn begin(&mut self) -> Option<(Arc<AccountLink>, u64)> {
        if self.in_flight {
            return None;
        }
        let link = self.link.clone()?;
        let max_hold = link.features.max_hold?;
        self.in_flight = true;
        Some((link, max_hold))
    }

    /// Allows the next click after a refused send. Returns the lock of the
    /// composer; drop it after the borrow, because the unlock emits signals.
    fn end(&mut self) -> Option<Busy> {
        self.in_flight = false;
        self.busy.take()
    }
}

/// An activity on the editor of the composer. While it exists, Evolution
/// locks the body, the headers and Send, as it does while Send runs.
/// A drop releases the activity, and the composer unlocks.
struct Busy(*mut EActivity);

impl Busy {
    /// Locks `composer` and shows `SCHEDULING` in its activity bar.
    ///
    /// # Safety
    ///
    /// `composer` must be a live composer, on the main loop.
    unsafe fn start(composer: *mut GObject) -> Option<Self> {
        let text = CString::new(translate(SCHEDULING)).unwrap_or_default();
        // SAFETY: per the contract. The new activity is owned (transfer
        // full), and the setters copy their values.
        unsafe {
            let activity = e_html_editor_new_activity(e_msg_composer_get_editor(composer.cast()));
            if activity.is_null() {
                return None;
            }
            // The upload cannot stop, so the bar shows no Cancel button.
            e_activity_set_cancellable(activity, ptr::null_mut());
            e_activity_set_text(activity, text.as_ptr());
            Some(Self(activity))
        }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        // SAFETY: `start` owns one reference, and this releases it.
        unsafe { g_object_unref(self.0.cast()) };
    }
}

static GENERATIONS: AtomicU64 = AtomicU64::new(1);

/// The [`SendState`] of the composer, while the composer is alive.
///
/// # Safety
///
/// `composer` must be a live composer that this extension decorated. The
/// reference must not live longer than one main-loop callback.
unsafe fn state<'a>(composer: *mut GObject) -> Option<&'a RefCell<SendState>> {
    // SAFETY: per the contract. `constructed` sets the data one time.
    unsafe { STATE.get(composer) }
}

/// The Send Later menu of the composer.
pub struct SendLater;

/// The registered `JmapSendLaterExtension` type.
pub type JmapSendLaterExtension = ExtensionObject<SendLater>;

impl Extension for SendLater {
    const TYPE_NAME: &'static CStr = c"JmapSendLaterExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EMsgComposer";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_msg_composer_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// The action names of the preset items, from the top of the menu. A name has
/// the position and not the preset, because the order changes with the clock.
fn action_names() -> impl Iterator<Item = CString> {
    (0..schedule::offered().len())
        .map(|position| CString::new(format!("jmap-send-later-{position}")).unwrap_or_default())
}

/// The `.eui` of the submenu: one item for each offered moment, plus the
/// custom item. The function builds it, not a constant, because
/// [`schedule::offered`] sets how many moments to offer.
///
/// The submenu goes into the `pre-edit-menu`/`custom-actions-placeholder`
/// placeholders of `main-menu`. The composer extensions of evolution-ews use
/// the same pair. The in-tree composer extension `e-composer-to-meeting.c`
/// has the same structure, with one `<item>` in place of a full `<submenu>`.
fn ui_definition() -> CString {
    let mut items = String::new();
    for name in action_names() {
        items.push_str(&format!("<item action='{}'/>", name.to_string_lossy()));
    }
    items.push_str("<separator/><item action='jmap-send-later-custom'/>");
    CString::new(format!(
        "<eui>\
<menu id='main-menu'>\
<placeholder id='pre-edit-menu'><submenu action='file-menu'>\
<placeholder id='custom-actions-placeholder'>\
<submenu action='jmap-send-later-menu'>{items}</submenu>\
</placeholder></submenu></placeholder>\
</menu>\
</eui>"
    ))
    .unwrap_or_default()
}

/// The group name of this extension under `EUIManager`. In the same way,
/// `e-composer-to-meeting.c` registers its own "composer" group for this
/// extensible and does not use an existing group.
const GROUP_NAME: &CStr = c"jmap-send-later";

/// # Safety
///
/// `composer` must be a live composer; `editor` must be its editor.
unsafe fn build_menu(
    composer: *mut EMsgComposer,
    editor: *mut EHTMLEditor,
) -> Option<(MenuAction, MenuActionGroup, Shown)> {
    // SAFETY: the contract of this function makes the editor live.
    let ui_manager = unsafe { e_html_editor_get_ui_manager(editor) };
    if ui_manager.is_null() {
        return None;
    }

    let mut names: Vec<CString> = action_names().collect();
    names.push(CString::new("jmap-send-later-custom").unwrap_or_default());

    let mut entries: Vec<EUIActionEntry> = Vec::with_capacity(1 + names.len());
    entries.push(EUIActionEntry {
        name: c"jmap-send-later-menu".as_ptr(),
        icon_name: ptr::null(),
        label: translate_static(N_(c"Send _Later")),
        accel: ptr::null(),
        tooltip: translate_static(CHECKING),
        activate: None,
        parameter_type: ptr::null(),
        state: ptr::null(),
        change_state: None,
    });
    // One action for each offered moment, plus the custom item. All use
    // `on_activate`, which gets the item from the action name.
    for name in &names {
        let is_custom = name.to_bytes().ends_with(b"-custom");
        entries.push(EUIActionEntry {
            name: name.as_ptr(),
            icon_name: ptr::null(),
            // `e_ui_action_group_add` warns about a NULL label. It runs inside
            // `e_ui_manager_add_actions_with_eui_data`, before `refresh_labels`
            // sets the real label. The menu never shows this placeholder.
            label: if is_custom {
                translate_static(N_(c"_Custom Time…"))
            } else {
                translate_static(N_(c"…"))
            },
            accel: ptr::null(),
            tooltip: ptr::null(),
            activate: Some(on_activate),
            parameter_type: ptr::null(),
            state: ptr::null(),
            change_state: None,
        });
    }

    let ui = ui_definition();
    // SAFETY: the manager is live. The pointers in `entries` are 'static or
    // process-lifetime strings from `translate_static`. Thus the array must
    // stay alive only during this call.
    unsafe {
        e_ui_manager_add_actions_with_eui_data(
            ui_manager,
            GROUP_NAME.as_ptr(),
            ptr::null(),
            entries.as_ptr(),
            entries.len() as std::ffi::c_int,
            composer.cast(),
            ui.as_ptr(),
        );
    }

    // SAFETY: the manager is live.
    let action_group = unsafe { e_ui_manager_get_action_group(ui_manager, GROUP_NAME.as_ptr()) };
    if action_group.is_null() {
        tracing::error!("the Send Later menu could not be merged");
        return None;
    }
    // SAFETY: the group is live; the code found it immediately before.
    let menu_action =
        unsafe { e_ui_action_group_get_action(action_group, c"jmap-send-later-menu".as_ptr()) };
    if menu_action.is_null() {
        return None;
    }
    // SAFETY: the action is live; the code found it immediately before.
    unsafe { set_menu_sensitive(menu_action, action_group, false) };
    // SAFETY: the group is live; the code found it immediately before.
    let presets = unsafe { refresh_labels(action_group) };
    Some((menu_action, action_group, presets))
}

/// Adds the menu (insensitive) and starts the gate.
unsafe fn constructed(extension: *mut EExtension) {
    unsafe {
        // SAFETY: `extension` is live. The extensible is the
        // composer for which GObject made this extension.
        let composer: *mut EMsgComposer = e_extension_get_extensible(extension).cast();
        let editor = e_msg_composer_get_editor(composer);
        let Some((menu_action, action_group, presets)) = build_menu(composer, editor) else {
            return;
        };

        let state = RefCell::new(SendState {
            link: None,
            generation: 0,
            in_flight: false,
            busy: None,
            offline: link::shell_is_offline(),
            menu_action,
            action_group,
            presets,
        });
        STATE.set(composer.cast(), state);
        link::watch_shell(link::default_shell(), composer.cast(), on_shell_changed);
        // Run the gate at each From change, and one time now for the first
        // identity.
        let table = e_msg_composer_get_header_table(composer);
        g_signal_connect_data(
            table.cast(),
            c"notify::identity-uid".as_ptr(),
            gcallback(
                on_identity_changed
                    as unsafe extern "C" fn(*mut GObject, *mut GParamSpec, gpointer),
            ),
            composer.cast(),
            None,
            0,
        );
        gate(composer.cast());
    }
}

/// # Safety
///
/// The GLib signal system calls this; `composer` is the data pointer of the
/// connection.
unsafe extern "C" fn on_identity_changed(
    _table: *mut GObject,
    _pspec: *mut GParamSpec,
    composer: gpointer,
) {
    guard("JmapSendLaterExtension::identity-changed", (), || {
        // SAFETY: the composer is alive, because its header table emitted the
        // signal.
        unsafe { gate(composer.cast()) };
    });
}

/// # Safety
///
/// The GLib signal system calls this; `composer` is the data pointer of the
/// connection.
unsafe extern "C" fn on_shell_changed(_shell: *mut GObject, _pspec: gpointer, composer: gpointer) {
    guard("JmapSendLaterExtension::shell-changed", (), || {
        // SAFETY: the dispose of the composer removes this connection. The
        // shell emits on the main loop.
        unsafe { follow_shell(composer.cast()) };
    });
}

/// Shows the present state of the shell in the menu. Without a known account,
/// the gate runs again.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main loop.
unsafe fn follow_shell(composer: *mut GObject) {
    // SAFETY: the composer is live and decorated, on the main loop, per the contract.
    let (offline, Some(state)) = (unsafe { (link::shell_is_offline(), state(composer)) }) else {
        return;
    };
    {
        let mut state = state.borrow_mut();
        if state.offline == offline {
            return;
        }
        state.offline = offline;
        tracing::trace!(offline, "send-later gate: the shell changed");
        if state.link.is_some() {
            // SAFETY: the action and the group live as long as the composer.
            unsafe {
                set_menu_sensitive(state.menu_action, state.action_group, !offline);
                set_tooltip(
                    state.menu_action,
                    translate(if offline { OFFLINE } else { OFFERED }),
                );
                state.presets = refresh_labels(state.action_group);
            }
            return;
        }
    }
    // SAFETY: per the contract, and the borrow of the state ended.
    unsafe { gate(composer) };
}

/// Makes the menu insensitive with `why` as the tooltip, and removes any old
/// link.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main loop.
unsafe fn refuse_menu(composer: *mut GObject, why: &CStr) {
    // SAFETY: the composer is live and decorated, on the main loop, per the contract.
    let Some(state) = (unsafe { state(composer) }) else {
        return;
    };
    let mut state = state.borrow_mut();
    state.link = None;
    state.generation = GENERATIONS.fetch_add(1, Ordering::SeqCst);
    tracing::trace!(why = ?why, "send-later gate: refused");
    // SAFETY: the group owns the action, which lives as long as the composer.
    // A tooltip is a plain property.
    unsafe {
        set_menu_sensitive(state.menu_action, state.action_group, false);
        set_tooltip(state.menu_action, translate(why));
    }
}

/// # Safety
///
/// `action` must be a live `EUIAction`.
unsafe fn set_tooltip(action: MenuAction, text: String) {
    let text = CString::new(text).unwrap_or_default();
    // SAFETY: the contract makes the action live; the setter copies the string.
    unsafe { e_ui_action_set_tooltip(action, text.as_ptr()) };
}

unsafe fn set_action_sensitive(action: MenuAction, sensitive: bool) {
    // SAFETY: the contract makes the action live.
    unsafe { e_ui_action_set_sensitive(action, if sensitive { GTRUE } else { GFALSE }) };
}

/// The gate, both levels. It runs on the main loop.
///
/// # Safety
///
/// `composer` must be a live decorated composer.
unsafe fn gate(composer: *mut GObject) {
    // The identities of the previous account do not apply.
    // SAFETY: the composer is live, and `gate` runs on the main loop.
    unsafe { send_identity::extension::forget(composer) };

    // Level 1 is synchronous.
    // SAFETY: the composer is live and decorated, and `gate` runs on the main loop.
    let Some(connect_source) = (unsafe { jmap_connect_source(composer) }) else {
        // SAFETY: as above.
        unsafe { refuse_menu(composer, NOT_JMAP) };
        return;
    };

    // Level 2: ask the server off the main loop. The newest request wins.
    // SAFETY: `gate` runs on the main loop, per its own contract.
    let offline = unsafe { link::shell_is_offline() };
    let generation = GENERATIONS.fetch_add(1, Ordering::SeqCst);
    {
        // SAFETY: the composer is live and decorated, and `gate` runs on the main loop.
        let Some(state) = (unsafe { state(composer) }) else {
            // SAFETY: this releases the reference that level 1 gave.
            unsafe { g_object_unref(connect_source.cast()) };
            return;
        };
        let mut state = state.borrow_mut();
        state.link = None;
        state.generation = generation;
        // SAFETY: the action and the group live as long as the composer.
        unsafe {
            set_menu_sensitive(state.menu_action, state.action_group, false);
            set_tooltip(
                state.menu_action,
                translate(if offline { OFFLINE } else { CHECKING }),
            );
            state.presets = refresh_labels(state.action_group);
        }
    }

    if offline {
        // The shell cannot reach the server; do not even try, the way
        // `vacation::page::create` and `filters::page::create` skip their own
        // network call when offline. SAFETY: this releases the reference
        // that level 1 gave; no worker runs to take it.
        unsafe { g_object_unref(connect_source.cast()) };
        return;
    }

    // SAFETY: this takes the reference that level 1 gave.
    let source = unsafe { SendSource::adopt(connect_source) };
    let work = move || {
        // SAFETY: the worker owns the level-1 reference during the closure
        // and releases it immediately after this call.
        let outcome = unsafe { link::connect_account(source.as_ptr()) };
        drop(source);
        // Get the identities now, so that Send does not wait for them.
        outcome.map(|link| {
            let identities = send_identity::extension::identities_of(&link).ok();
            (link, identities)
        })
    };
    let finish = move |composer: *mut GObject, outcome| {
        // SAFETY: `with_strong` gives back the live composer.
        unsafe { apply_gate(composer, generation, outcome) };
    };
    // SAFETY: the contract of this function makes the composer live.
    unsafe { dispatch::spawn_for(composer, work, finish) };
}

/// Sets the sensitivity of the submenu and of each of its items. Under
/// `EUIManager` a submenu row ignores its own action, so only the items can
/// stop a click.
///
/// # Safety
///
/// `menu_action` and `action_group` must be the live menu action and group
/// of one composer, on the main loop.
unsafe fn set_menu_sensitive(
    menu_action: MenuAction,
    action_group: MenuActionGroup,
    sensitive: bool,
) {
    // SAFETY: the contract makes the menu action live.
    unsafe { set_action_sensitive(menu_action, sensitive) };
    if action_group.is_null() {
        return;
    }
    let mut names: Vec<CString> = action_names().collect();
    names.push(CString::new("jmap-send-later-custom").unwrap_or_default());
    for name in &names {
        // SAFETY: the contract makes the group live; it owns its actions.
        let action = unsafe { group_action(action_group, name) };
        if !action.is_null() {
            // SAFETY: a live action of the group, checked non-null above.
            unsafe { set_action_sensitive(action, sensitive) };
        }
    }
}

unsafe fn group_action(action_group: MenuActionGroup, name: &CStr) -> MenuAction {
    // SAFETY: the contract makes the group live.
    unsafe { e_ui_action_group_get_action(action_group, name.as_ptr()) }
}

/// Applies the level-2 answer, but only if no newer gate run replaced it.
///
/// # Safety
///
/// `composer` must be the live composer for which the gate ran, on the main
/// loop.
unsafe fn apply_gate(
    composer: *mut GObject,
    generation: u64,
    outcome: Result<(AccountLink, Option<Vec<Identity>>), String>,
) {
    // SAFETY: the composer is live and decorated, on the main loop, per the contract.
    let Some(state) = (unsafe { state(composer) }) else {
        return;
    };
    let mut state = state.borrow_mut();
    if state.generation != generation {
        return;
    }
    tracing::trace!(
        max_hold = ?outcome.as_ref().ok().and_then(|(link, _)| link.features.max_hold),
        error = ?outcome.as_ref().err(),
        "send-later gate: level 2 answered"
    );
    let outcome = outcome.map(|(link, identities)| {
        let link = Arc::new(link);
        // SAFETY: the composer is live, on the main loop, per the contract.
        unsafe { send_identity::extension::learn(composer, &link, identities) };
        link
    });
    match outcome {
        Ok(link) if link.features.max_hold.is_some() => {
            // SAFETY: the action lives as long as the composer.
            unsafe {
                set_menu_sensitive(state.menu_action, state.action_group, true);
                set_tooltip(state.menu_action, translate(OFFERED));
            }
            state.link = Some(link);
        }
        Ok(_) => {
            // SAFETY: as above.
            unsafe {
                set_menu_sensitive(state.menu_action, state.action_group, false);
                set_tooltip(state.menu_action, translate(NOT_OFFERED));
            }
        }
        Err(message) => {
            // SAFETY: as above.
            unsafe {
                set_menu_sensitive(state.menu_action, state.action_group, false);
                set_tooltip(state.menu_action, translate_with(NOT_REACHED, &[&message]));
            }
        }
    }
}

/// Sets the label of each preset item from the current clock, in the order of
/// time. Returns the preset and the moment of each item.
///
/// The menu build and each gate run call this function. A composer that stays
/// open past one of its suggestions keeps a stale label until [`hold_of_item`]
/// finds it at a click.
///
/// # Safety
///
/// `action_group` must be a live `EUIActionGroup` that holds the actions of
/// this submenu, on the main loop.
unsafe fn refresh_labels(action_group: MenuActionGroup) -> Shown {
    let mut presets = Vec::new();
    if action_group.is_null() {
        return presets;
    }
    for (name, (preset, occurrence)) in action_names().zip(schedule::upcoming()) {
        // SAFETY: the contract makes the group live. The group owns the action
        // (the code skips NULL), and the setter copies the label.
        unsafe {
            let action = group_action(action_group, &name);
            if !action.is_null() {
                let label = CString::new(occurrence.label.as_str()).unwrap_or_default();
                e_ui_action_set_label(action, label.as_ptr());
            }
        }
        presets.push((preset, occurrence));
    }
    presets
}

/// Names the editable entry of `field`'s time combo with the combo's own
/// accessible name.
///
/// `EDateEdit` names the combo itself ("Time", set by upstream
/// `e-dateedit.c`) but never the `GtkComboBox`'s own entry child, a
/// separate accessible object a screen reader can land keyboard focus on.
/// Walks `field`'s children for the one that is a `GtkComboBox`, then that
/// combo's one child, since `GtkComboBox` has no public getter for either.
/// Does nothing if the combo or its entry cannot be found: a GTK version
/// that drops the time combo changes shape, not this field's two other
/// already-named parts.
///
/// # Safety
///
/// `field` must be a live `EDateEdit` widget, on the main thread.
unsafe fn name_time_entry(field: *mut GtkWidget) {
    // SAFETY: per the contract. Each list this function walks is freed
    // right after, never past this call.
    unsafe {
        let children: *mut GList = gtk_container_get_children(field.cast());
        let mut node = children;
        while !node.is_null() {
            let combo = (*node).data as *mut GtkWidget;
            if g_type_check_instance_is_a(combo.cast::<GTypeInstance>(), gtk_combo_box_get_type())
                != GFALSE
            {
                let entry_children: *mut GList = gtk_container_get_children(combo.cast());
                if !entry_children.is_null() {
                    let entry = (*entry_children).data as *mut GtkWidget;
                    let name = widget::get_accessible_name(combo.cast());
                    widget::set_accessible_name(entry.cast(), &name);
                }
                g_list_free(entry_children);
                break;
            }
            node = (*node).next;
        }
        g_list_free(children);
    }
}

/// Builds the custom-time dialog, unshown and not yet run. Returns the
/// dialog and its `EDateEdit` field.
///
/// Split out from [`activate_custom`] so a test can check the dialog's
/// keyboard behaviour without running its nested main loop.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main thread.
unsafe fn build_custom_time_dialog(composer: *mut GObject) -> (*mut GtkWidget, *mut GtkWidget) {
    // SAFETY: the contract makes the composer window live, per the caller.
    // Every widget is new, and the caller owns the returned dialog.
    unsafe {
        let dialog = gtk_dialog_new();
        gtk_window_set_title(dialog.cast(), translate_static(N_(c"Send Later")));
        gtk_window_set_transient_for(dialog.cast(), composer.cast::<GtkWindow>());
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Cancel")),
            GTK_RESPONSE_CANCEL,
        );
        gtk_dialog_add_button(
            dialog.cast(),
            translate_static(N_(c"_Send Later")),
            GTK_RESPONSE_OK,
        );
        // The Send Later button answers Enter too, as GNOME HIG expects of a
        // single-field dialog: a default response for the dialog, and the
        // field's entry forwards Enter to it.
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_OK);

        let field = e_date_edit_new();
        // Show the time part too: a send time needs a time of day.
        e_date_edit_set_show_time(field.cast(), GTRUE);
        gtk_entry_set_activates_default(e_date_edit_get_entry(field.cast()).cast(), GTRUE);
        // No preceding label names this field, unlike the name dialog's
        // visible "Name:" label: a screen reader would otherwise hear only
        // the current date and time, with no indication of what it is for.
        widget::set_accessible_name(field.cast(), &translate(SEND_TIME_NAME));
        // EDateEdit names its time combo "Time", but never names the
        // combo's own editable entry: a screen reader landing focus there
        // (typing a time directly) hears nothing.
        name_time_entry(field);
        // Start one hour ahead, not at "now". "Now" is already in the past
        // when the user reads it.
        let now = glib_sys::g_date_time_new_now_local();
        if !now.is_null() {
            e_date_edit_set_time(field.cast(), glib_sys::g_date_time_to_unix(now) + 3600);
            glib_sys::g_date_time_unref(now);
        }
        let content_area = gtk_dialog_get_content_area(dialog.cast());
        // GNOME HIG: 12px between a dialog's content and its edges.
        gtk_container_set_border_width(content_area.cast(), 12);
        gtk_container_add(content_area.cast(), field);

        (dialog, field)
    }
}

/// The *Custom Time…* item: ask for a moment, then schedule the message for
/// it.
///
/// The dialog contains only an `EDateEdit` that shows its time part. The
/// vacation page uses the same widget for dates. It parses typed text and
/// also shows a calendar.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main loop.
unsafe fn activate_custom(composer: *mut GObject) {
    // The server sets the limit, thus the dialog is not necessary without a
    // link.
    // SAFETY: the composer is live and decorated, on the main loop, per the contract.
    let Some(max_hold) = (unsafe { state(composer) }).and_then(|state| {
        let state = state.borrow();
        if state.in_flight {
            return None;
        }
        state.link.as_ref()?.features.max_hold
    }) else {
        return;
    };
    // The shell can destroy the composer while the dialog runs.
    // SAFETY: the contract makes the composer live, on the main thread.
    let composer_hold = unsafe { Hold::new(composer) };

    // SAFETY: the contract makes the composer window live. The dialog owns
    // its field, and this function destroys the dialog.
    let picked = unsafe {
        let (dialog, field) = build_custom_time_dialog(composer);
        let hold = Hold::new(dialog.cast());
        gtk_widget_show_all(dialog);

        let response = gtk_dialog_run(dialog.cast());
        let chosen = (response == GTK_RESPONSE_OK).then(|| e_date_edit_get_time(field.cast()));
        hold.destroy();
        chosen
    };
    let Some(chosen) = picked else {
        return;
    };
    if composer_hold.disposed() {
        return;
    }

    // SAFETY: no arguments; the code releases the object immediately.
    let now = unsafe {
        let now = glib_sys::g_date_time_new_now_local();
        if now.is_null() {
            None
        } else {
            let seconds = glib_sys::g_date_time_to_unix(now);
            glib_sys::g_date_time_unref(now);
            Some(seconds)
        }
    };
    let Some(now) = now else {
        // SAFETY: the contract of this function makes the composer window live.
        unsafe { refuse_send(composer, translate(NO_CLOCK)) };
        return;
    };

    // `e_date_edit_get_time` returns -1 for "no date set". That value is in
    // the past, thus one check covers both cases.
    let hold = chosen - now;
    if hold <= 0 {
        // SAFETY: the composer window is live.
        unsafe { refuse_send(composer, translate(NOT_FUTURE)) };
        return;
    }
    let hold = hold as u64;
    if hold > max_hold {
        // SAFETY: as above.
        unsafe { refuse_send(composer, translate(TOO_FAR)) };
        return;
    }
    // SAFETY: as above.
    unsafe { schedule_hold(composer, hold) };
}

/// The `activate` handler of all submenu items. It reads the action name and
/// gives it to [`dispatch_activation`] after the signal returns.
///
/// # Safety
///
/// The GLib signal system calls this; `composer` is the data pointer of the
/// connection.
unsafe extern "C" fn on_activate(
    action: *mut EUIAction,
    _value: *mut GVariant,
    composer: gpointer,
) {
    guard("JmapSendLaterExtension::activate", (), || {
        // SAFETY: GLib emits on this live action. `EUIAction` implements
        // `GAction`, and the `GAction` API gives the name. The accessors of
        // `EUIAction` give the *map* name of a stateful action, which is a
        // different value.
        let name = unsafe { read_string(g_action_get_name(action.cast())) };
        // SAFETY: the composer is live, because its menu emitted.
        unsafe {
            dispatch::after_signal(
                composer.cast(),
                "JmapSendLaterExtension::activate",
                move |composer| dispatch_activation(name.as_deref(), composer.cast()),
            );
        }
    });
}

/// The dispatch that the `activate` handlers of both menu layers share. It
/// gets the clicked item from the action name (each layer reads the name
/// differently, see the two `on_activate` functions). Thus a new preset needs
/// only a line in [`schedule::offered`], not a new trampoline.
fn dispatch_activation(name: Option<&str>, composer: gpointer) {
    // SAFETY: `after_signal` holds a strong reference to the composer.
    unsafe {
        match chosen(name) {
            Some(Choice::Custom) => activate_custom(composer.cast()),
            Some(Choice::Item(position)) => activate(composer.cast(), position),
            None => {}
        }
    }
}

/// The menu item that an action name identifies.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Custom,
    /// A preset, by its position in the menu.
    Item(usize),
}

/// Reads the clicked menu item from the action name. Returns `None` for a name
/// that this extension does not own.
fn chosen(name: Option<&str>) -> Option<Choice> {
    let item = name?.strip_prefix("jmap-send-later-")?;
    tracing::trace!(item, "send-later: menu item activated");
    if item == "custom" {
        Some(Choice::Custom)
    } else {
        item.parse().ok().map(Choice::Item)
    }
}

/// The data that one click carries into the async message build.
struct PendingSchedule {
    link: Arc<AccountLink>,
    hold: u64,
    /// The identity that the user chose, if no identity covers the sender.
    choice: Option<identity::Choice>,
    /// Cleared when the composer closes during the build.
    open: WeakBackend,
}

/// The hold for a click on the item at `position`, or the reason for a refusal.
///
/// The menu can be older than the clock. The message must not go out at a moment that the
/// label does not name, so a click on a stale item only updates the labels.
///
/// # Safety
///
/// The action group of `state` must be NULL or live, on the main loop.
unsafe fn hold_of_item(state: &mut SendState, position: usize) -> Result<u64, &'static CStr> {
    let (preset, shown) = state.presets.get(position).ok_or(NO_CLOCK)?;
    let occurrence = schedule::resolve(*preset).ok_or(NO_CLOCK)?;
    if occurrence.is_same_moment(shown) {
        return Ok(occurrence.hold);
    }
    // SAFETY: the contract of this function.
    state.presets = unsafe { refresh_labels(state.action_group) };
    Err(STALE)
}

/// A preset click.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main loop.
unsafe fn activate(composer: *mut GObject, position: usize) {
    // SAFETY: the composer is live and decorated, on the main loop, per the contract. The
    // borrow ends before the dialog runs.
    unsafe {
        let hold = state(composer).map_or(Err(NO_CLOCK), |state| {
            hold_of_item(&mut state.borrow_mut(), position)
        });
        match hold {
            Ok(hold) => schedule_hold(composer, hold),
            Err(reason) => refuse_send(composer, translate(reason)),
        }
    }
}

/// Holds for `hold` seconds: checks the value against the server limit, then
/// asks the composer for its message, as Send does. The presets and the
/// custom-time dialog both use this function. The dialog checks the limit
/// too, but this function checks it again, so that one location owns the
/// rule.
///
/// # Safety
///
/// `composer` must be a live decorated composer, on the main loop.
unsafe fn schedule_hold(composer: *mut GObject, hold: u64) {
    let Some((link, max_hold)) =
        // SAFETY: the composer is live and decorated, on the main loop, per the contract.
        (unsafe { state(composer) }).and_then(|state| state.borrow_mut().begin())
    else {
        // A race let a click through the insensitive menu, or a send is
        // already in flight.
        return;
    };
    // The shell can go offline while the custom-time dialog is open.
    // SAFETY: this runs on the main loop, per the contract.
    if unsafe { link::shell_is_offline() } {
        // SAFETY: the contract of this function makes the composer live.
        unsafe { refuse_scheduled(composer, translate(OFFLINE)) };
        return;
    }
    if hold > max_hold {
        // SAFETY: the contract of this function makes the composer live.
        unsafe { refuse_scheduled(composer, translate(TOO_FAR)) };
        return;
    }
    // Ask as Send does, before the composer locks.
    // SAFETY: the contract of this function makes the composer live. The hold
    // keeps it, because the shell can destroy it while the dialog runs.
    let (settled, closed) = unsafe {
        let hold = Hold::new(composer);
        let settled = send_identity::extension::settle(composer);
        if settled == Settled::Cancelled
            && let Some(state) = state(composer)
        {
            state.borrow_mut().in_flight = false;
        }
        (settled, hold.disposed())
    };
    let Settled::Proceed(choice) = settled else {
        return;
    };
    if closed {
        return;
    }

    // SAFETY: the contract of this function makes the composer live.
    unsafe {
        let busy = Busy::start(composer);
        if let Some(state) = state(composer) {
            state.borrow_mut().busy = busy;
        }
    }

    // SAFETY: the contract of this function makes the composer live.
    let open = unsafe { WeakBackend::new(composer) };
    let pending = Box::new(PendingSchedule {
        link,
        hold,
        choice,
        open,
    });
    // SAFETY: the composer is live. The box goes through GIO to `got_message`,
    // which takes it back one time only.
    unsafe {
        e_msg_composer_get_message(
            composer.cast(),
            glib_sys::G_PRIORITY_DEFAULT,
            ptr::null_mut(),
            Some(got_message),
            Box::into_raw(pending).cast(),
        );
    }
}

/// Receives the finished message of the composer. It removes the bookkeeping
/// headers of the editor, writes the message, reads the envelope from it, and
/// gives all of it to the worker.
///
/// # Safety
///
/// GIO calls this with the composer as `source_object` and the box that
/// `schedule_hold` leaked as `user_data`.
unsafe extern "C" fn got_message(
    source_object: *mut GObject,
    result: *mut GAsyncResult,
    user_data: gpointer,
) {
    guard("JmapSendLaterExtension::got-message", (), || {
        // SAFETY: this takes back the box that `schedule_hold` leaked, one time
        // only.
        let pending = unsafe { Box::from_raw(user_data.cast::<PendingSchedule>()) };
        let composer = source_object;

        // SAFETY: GIO gave the composer and the result. The message and the
        // error come back owned (transfer full); the code releases both below.
        let (written, envelope) = unsafe {
            let mut error: *mut GError = ptr::null_mut();
            let message = e_msg_composer_get_message_finish(composer.cast(), result, &mut error);
            if message.is_null() {
                let why = if error.is_null() {
                    translate(c"no further detail was given")
                } else {
                    let why = read_string((*error).message)
                        .unwrap_or_else(|| translate(c"no further detail was given"));
                    g_error_free(error);
                    why
                };
                refuse_unless_closed(composer, &pending.open, translate_with(REFUSED, &[&why]));
                return;
            }
            strip_evolution_headers(message);
            let written = write_message(message);
            let envelope = envelope_of(message);
            g_object_unref(message.cast());
            (written, envelope)
        };

        let bytes = match written {
            Ok(bytes) => bytes,
            Err(unwritable) => {
                // SAFETY: this arm owns a new GError; the code copies its message
                // and frees it.
                let why = unsafe {
                    let gerror = unwritable.into_gerror(gio_sys::g_io_error_quark(), 0);
                    let why = read_string((*gerror).message)
                        .unwrap_or_else(|| translate(c"no further detail was given"));
                    g_error_free(gerror);
                    why
                };
                // SAFETY: the GIO source_object is a live composer window.
                unsafe {
                    refuse_unless_closed(composer, &pending.open, translate_with(REFUSED, &[&why]))
                };
                return;
            }
        };
        let envelope = match envelope {
            Ok(envelope) => envelope,
            Err(why) => {
                // SAFETY: as above.
                unsafe { refuse_unless_closed(composer, &pending.open, translate(why)) };
                return;
            }
        };

        let PendingSchedule {
            link,
            hold,
            choice,
            open,
        } = *pending;
        let work = move || submit::schedule_send(&link, bytes, envelope, choice.as_ref(), hold);
        let finish = move |composer: *mut GObject, outcome: Result<Scheduled, String>| match outcome
        {
            Ok(Scheduled { send_at, refused }) => {
                tracing::debug!(send_at, "message scheduled; closing the composer");
                // SAFETY: `with_strong` gives back the live composer window.
                // The user can close it while the dialog runs. Evolution
                // also destroys it after a successful send.
                unsafe {
                    if !refused.is_empty() {
                        refuse_unless_closed(
                            composer,
                            &open,
                            translate_with(PARTLY_REFUSED, &[&refused.to_string()]),
                        );
                    }
                    let busy = state(composer).and_then(|state| state.borrow_mut().busy.take());
                    drop(busy);
                    if open.with_strong(|_| ()).is_some() {
                        gtk_widget_destroy(composer.cast());
                    }
                }
            }
            // SAFETY: `with_strong` gives back a live composer object.
            Err(why) => unsafe {
                refuse_unless_closed(composer, &open, translate_with(REFUSED, &[&why]))
            },
        };
        // SAFETY: the GIO source_object is a live composer window.
        unsafe { dispatch::spawn_for(composer, work, finish) };
    });
}

/// Removes the `X-Evolution-*` bookkeeping headers (identity, transport, Fcc)
/// that the composer writes into the message, and [`CHOICE_HEADER`]. The server
/// must not get them.
///
/// # Safety
///
/// `message` must be a live `CamelMimeMessage`.
unsafe fn strip_evolution_headers(message: *mut CamelMimeMessage) {
    // SAFETY: the contract makes the message live. The code frees the
    // duplicated array and copies the names before a removal changes the
    // header list.
    unsafe {
        let medium = message.cast::<CamelMedium>();
        let headers = camel_medium_dup_headers(medium);
        if headers.is_null() {
            return;
        }
        let mut doomed = Vec::new();
        for index in 0..camel_name_value_array_get_length(headers) {
            let mut name: *const std::ffi::c_char = ptr::null();
            let mut value: *const std::ffi::c_char = ptr::null();
            if camel_name_value_array_get(headers, index, &mut name, &mut value) != GFALSE
                && let Some(name) = read_string(name)
                && (name.to_ascii_lowercase().starts_with("x-evolution")
                    || name.eq_ignore_ascii_case(CHOICE_HEADER))
                && let Ok(name) = CString::new(name)
            {
                doomed.push(name);
            }
        }
        camel_name_value_array_free(headers);
        for name in doomed {
            camel_medium_remove_header(medium, name.as_ptr());
        }
    }
}

/// The SMTP envelope from the headers of the message: From is `mailFrom`,
/// and each To/Cc/Bcc entry is a recipient. A redirect has a Resent-From
/// header: then Resent-From and the Resent-To/Cc/Bcc entries apply. The usual
/// transport of Evolution sends to the same set.
///
/// # Safety
///
/// `message` must be a live `CamelMimeMessage`.
unsafe fn envelope_of(message: *mut CamelMimeMessage) -> Result<Envelope, &'static CStr> {
    // SAFETY: the message is live. The address objects and their strings
    // belong to the message, and the code reads them before its release.
    unsafe {
        let resent_from = camel_medium_get_header(message.cast(), c"Resent-From".as_ptr());
        let (mail_from, kinds) = if resent_from.is_null() {
            let from = first_address(camel_mime_message_get_from(message));
            (from, [c"To", c"Cc", c"Bcc"])
        } else {
            let list = camel_internet_address_new();
            camel_address_decode(list.cast(), resent_from);
            let from = first_address(list);
            g_object_unref(list.cast());
            (from, [c"Resent-To", c"Resent-Cc", c"Resent-Bcc"])
        };
        let mail_from = mail_from.ok_or(NO_FROM)?;

        let mut recipients = Vec::new();
        for kind in kinds {
            let list = camel_mime_message_get_recipients(message, kind.as_ptr());
            if list.is_null() {
                continue;
            }
            for index in 0..camel_address_length(list.cast::<CamelAddress>()) {
                let mut name: *const std::ffi::c_char = ptr::null();
                let mut address: *const std::ffi::c_char = ptr::null();
                if camel_internet_address_get(list, index, &mut name, &mut address) != GFALSE
                    && let Some(address) = read_string(address)
                {
                    recipients.push(EnvelopeAddress::new(ascii_address(&address)));
                }
            }
        }
        if recipients.is_empty() {
            return Err(NO_RECIPIENTS);
        }
        let mail_from = EnvelopeAddress::new(ascii_address(&mail_from));
        Ok(Envelope::new(mail_from, recipients))
    }
}

/// The first address in `list`, if there is one.
///
/// # Safety
///
/// `list` must be NULL or a live `CamelInternetAddress`.
unsafe fn first_address(list: *mut CamelInternetAddress) -> Option<String> {
    if list.is_null() {
        return None;
    }
    let mut name: *const std::ffi::c_char = ptr::null();
    let mut address: *const std::ffi::c_char = ptr::null();
    // SAFETY: the contract makes the list live; the code copies the strings,
    // which belong to the list.
    unsafe {
        (camel_internet_address_get(list, 0, &mut name, &mut address) != GFALSE)
            .then(|| read_string(address))
            .flatten()
    }
}

/// Ends the send in flight, then shows `text` as [`refuse_send`] does. The
/// user can click again after this.
///
/// # Safety
///
/// `composer` must be a live composer window, on the main loop.
unsafe fn refuse_scheduled(composer: *mut GObject, text: String) {
    // SAFETY: per the contract. The borrow ends before the dialog runs.
    unsafe {
        let busy = state(composer).and_then(|state| state.borrow_mut().end());
        drop(busy);
        refuse_send(composer, text);
    }
}

/// Refuses as [`refuse_scheduled`] does while the composer is open. A closed
/// composer gets no dialog: the refusal goes to the log only.
///
/// # Safety
///
/// `composer` must be a live object, on the main loop. `open` is a weak
/// reference to it from before the message build.
unsafe fn refuse_unless_closed(composer: *mut GObject, open: &WeakBackend, text: String) {
    if open.with_strong(|_| ()).is_none() {
        tracing::warn!(reason = %text, "the scheduled send failed after the composer closed");
        return;
    }
    // SAFETY: per the contract; dispose did not run on the composer.
    unsafe { refuse_scheduled(composer, text) };
}

/// Builds the modal explanation dialog `refuse_send` runs, without running it.
///
/// # Safety
///
/// `composer` must be a live composer window, on the main loop.
unsafe fn build_refusal_dialog(composer: *mut GObject, text: &CStr) -> *mut GtkWidget {
    // SAFETY: the contract makes the window live. The "%s" format stops
    // printf from parsing the text.
    unsafe {
        let dialog = gtk_message_dialog_new(
            composer.cast::<GtkWindow>(),
            GTK_DIALOG_MODAL | GTK_DIALOG_DESTROY_WITH_PARENT,
            GTK_MESSAGE_ERROR,
            GTK_BUTTONS_CLOSE,
            c"%s".as_ptr(),
            text.as_ptr(),
        );
        // Close answers Enter too: a default response for the dialog.
        gtk_dialog_set_default_response(dialog.cast(), GTK_RESPONSE_CLOSE);
        dialog
    }
}

/// Shows a modal explanation on the composer. The composer stays open.
///
/// # Safety
///
/// `composer` must be a live composer window, on the main loop.
unsafe fn refuse_send(composer: *mut GObject, text: String) {
    let text = CString::new(text).unwrap_or_default();
    // SAFETY: the contract makes the window live. The code runs and destroys
    // the dialog before it returns.
    unsafe {
        let dialog = build_refusal_dialog(composer, &text);
        // A destroy of the composer destroys the dialog, and the run then
        // drops the last reference.
        let hold = Hold::new(dialog.cast());
        gtk_dialog_run(dialog.cast());
        hold.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_messages_are_full_sentences() {
        for message in [
            NOT_JMAP,
            NOT_OFFERED,
            OFFLINE,
            OFFERED,
            NO_RECIPIENTS,
            NO_FROM,
            TOO_FAR,
            NO_CLOCK,
            STALE,
            NOT_FUTURE,
        ] {
            let text = message.to_str().unwrap();
            assert!(text.ends_with('.'), "{text:?} should end with a period");
            assert!(
                !text.contains('\u{2014}'),
                "{text:?} should not hold an em dash"
            );
        }
    }

    #[test]
    fn each_action_name_reads_back_as_its_position() {
        assert_eq!(action_names().count(), schedule::offered().len());
        for (position, name) in action_names().enumerate() {
            let name = name.to_str().unwrap();
            assert_eq!(chosen(Some(name)), Some(Choice::Item(position)), "{name}");
        }
    }

    #[test]
    fn the_custom_item_and_foreign_names_are_told_apart() {
        assert_eq!(chosen(Some("jmap-send-later-custom")), Some(Choice::Custom));
        assert_eq!(chosen(Some("jmap-send-later-nonsense")), None);
        assert_eq!(chosen(Some("custom")), None);
        assert_eq!(chosen(None), None);
    }

    #[test]
    fn the_menu_definition_names_every_action() {
        let ui = ui_definition();
        let ui = ui.to_str().unwrap();
        for name in action_names().chain([c"jmap-send-later-custom".to_owned()]) {
            let attribute = format!("action='{}'", name.to_str().unwrap());
            assert!(ui.contains(&attribute), "{attribute} is not in {ui}");
        }
        assert!(ui.contains("action='jmap-send-later-menu'"), "{ui}");
    }

    /// A [`SendState`] with a link to a mock that offers the hold.
    fn linked_state(server: &jmap_mock::MockServer) -> SendState {
        let client =
            jmap_client::Client::connect(server.origin(), jmap_client::Credentials::none())
                .unwrap();
        let features = crate::session_cache::AccountFeatures::from_session(&client.session())
            .expect("a mail account");
        SendState {
            link: Some(Arc::new(AccountLink::without_refresh(client, features))),
            generation: 0,
            in_flight: false,
            busy: None,
            offline: false,
            menu_action: ptr::null_mut(),
            action_group: ptr::null_mut(),
            presets: Vec::new(),
        }
    }

    unsafe extern "C" {
        fn e_ui_action_group_new(name: *const std::ffi::c_char) -> MenuActionGroup;
        fn e_ui_action_group_add(group: MenuActionGroup, action: MenuAction);
        fn e_ui_action_new(
            map_name: *const std::ffi::c_char,
            action_name: *const std::ffi::c_char,
            parameter_type: *const glib_sys::GVariantType,
        ) -> MenuAction;
        fn e_ui_action_get_label(action: MenuAction) -> *const std::ffi::c_char;
        fn e_ui_action_get_sensitive(action: MenuAction) -> glib_sys::gboolean;
        fn e_ui_action_get_tooltip(action: MenuAction) -> *const std::ffi::c_char;
    }

    /// An open composer that knows its account keeps the menu in step with
    /// the shell, with no new request, and also when the signal repeats.
    #[test]
    fn the_menu_of_an_open_composer_follows_the_shell() {
        let server = jmap_mock::MockServer::builder()
            .max_delayed_send(86_400)
            .start();
        let shell = link::TestShell::install(false);
        // SAFETY: each object is new, and this test owns it until the end. A
        // plain object stands in for the composer.
        unsafe {
            let group = e_ui_action_group_new(GROUP_NAME.as_ptr());
            let add = |name: &CStr| {
                let action = e_ui_action_new(GROUP_NAME.as_ptr(), name.as_ptr(), ptr::null());
                // A missing label gives a warning, and `observe` in a parallel test counts it.
                e_ui_action_set_label(action, name.as_ptr());
                e_ui_action_group_add(group, action);
                action
            };
            let menu = add(c"jmap-send-later-menu");
            let custom = add(c"jmap-send-later-custom");
            let composer: *mut GObject = gobject_sys::g_object_new_with_properties(
                gobject_sys::G_TYPE_OBJECT,
                0,
                ptr::null_mut(),
                ptr::null(),
            );
            let mut linked = linked_state(&server);
            linked.menu_action = menu;
            linked.action_group = group;
            STATE.set(composer, RefCell::new(linked));
            link::watch_shell(link::default_shell(), composer, on_shell_changed);

            let shown = || {
                (
                    e_ui_action_get_sensitive(custom) != GFALSE,
                    read_string(e_ui_action_get_tooltip(menu)).unwrap_or_default(),
                )
            };
            let text = |message: &CStr| message.to_str().unwrap().to_owned();
            for offline in [true, true, false, false, true] {
                shell.set_offline(offline);
                let message = if offline { OFFLINE } else { OFFERED };
                assert_eq!(shown(), (!offline, text(message)));
            }

            // After the composer goes, a signal of the shell finds nothing.
            g_object_unref(composer);
            shell.set_offline(false);
            assert_eq!(shown(), (false, text(OFFLINE)));
            for object in [menu, custom] {
                g_object_unref(object.cast());
            }
            g_object_unref(group.cast());
        }
    }

    /// A composer can stay open past a suggestion, or past midnight.
    #[test]
    fn a_click_on_a_stale_item_sends_nothing_and_updates_the_labels() {
        type Age = fn(&mut Occurrence);
        let passed: Age = |shown| shown.at = shown.at.map(|at| at - 86_400);
        let before_midnight: Age = |shown| shown.label = "Another Day, 08:00".to_owned();
        let server = jmap_mock::MockServer::builder()
            .max_delayed_send(86_400)
            .start();
        for age in [passed, before_midnight] {
            // SAFETY: the test owns the new objects until the end.
            unsafe {
                let group = e_ui_action_group_new(GROUP_NAME.as_ptr());
                let actions: Vec<_> = action_names()
                    .map(|name| {
                        let action =
                            e_ui_action_new(GROUP_NAME.as_ptr(), name.as_ptr(), ptr::null());
                        e_ui_action_set_label(action, c"Another Day, 08:00".as_ptr());
                        e_ui_action_group_add(group, action);
                        action
                    })
                    .collect();
                let mut state = linked_state(&server);
                state.action_group = group;
                state.presets = schedule::upcoming();
                let last = state.presets.len() - 1;
                age(&mut state.presets[last].1);

                assert_eq!(hold_of_item(&mut state, last), Err(STALE));
                let label = read_string(e_ui_action_get_label(actions[last])).unwrap();
                assert_eq!(label, state.presets[last].1.label);
                for position in 0..=last {
                    let hold = hold_of_item(&mut state, position).unwrap();
                    assert!(hold.abs_diff(state.presets[position].1.hold) < 60);
                }
                assert_eq!(hold_of_item(&mut state, last + 1), Err(NO_CLOCK));

                for action in actions {
                    g_object_unref(action.cast());
                }
                g_object_unref(group.cast());
            }
        }
    }

    #[test]
    fn a_second_click_while_a_send_is_in_flight_starts_nothing() {
        let server = jmap_mock::MockServer::builder()
            .max_delayed_send(86_400)
            .start();
        let mut state = linked_state(&server);

        let first = state.begin();
        assert_eq!(first.map(|(_, max_hold)| max_hold), Some(86_400));
        // The first send is still uploading: a second click must not stage
        // and submit a second copy.
        assert!(state.begin().is_none(), "a second send started");
    }

    #[test]
    fn a_refused_send_allows_the_next_click() {
        let server = jmap_mock::MockServer::builder()
            .max_delayed_send(86_400)
            .start();
        let mut state = linked_state(&server);

        assert!(state.begin().is_some());
        state.end();
        assert!(
            state.begin().is_some(),
            "the retry after a refusal was refused"
        );
    }

    /// The scheduled send takes the envelope and the uploaded headers from
    /// the message that the composer builds.
    mod message {
        use eds_sys::{
            camel_data_wrapper_construct_from_stream_sync, camel_mime_message_new,
            camel_stream_mem_new_with_buffer,
        };

        use super::*;

        /// A `CamelMimeMessage` parsed from `raw`. The caller releases it.
        fn parse(raw: &str) -> *mut CamelMimeMessage {
            // SAFETY: the stream copies the bytes. The code releases the
            // stream after the parse and gives the message to the caller.
            unsafe {
                let message = camel_mime_message_new();
                let stream = camel_stream_mem_new_with_buffer(raw.as_ptr().cast(), raw.len());
                let parsed = camel_data_wrapper_construct_from_stream_sync(
                    message.cast(),
                    stream,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                g_object_unref(stream.cast());
                assert_ne!(parsed, GFALSE, "the test message does not parse");
                message
            }
        }

        /// The envelope of `raw` as text: `MAIL FROM`, then each `RCPT TO`.
        fn envelope(raw: &str) -> Result<(String, Vec<String>), &'static CStr> {
            let message = parse(raw);
            // SAFETY: `parse` gives a live message; the code releases it.
            let envelope = unsafe {
                let envelope = envelope_of(message);
                g_object_unref(message.cast());
                envelope
            };
            envelope.map(|envelope| {
                let recipients = envelope.rcpt_to.into_iter().map(|to| to.email);
                (envelope.mail_from.email, recipients.collect())
            })
        }

        #[test]
        fn each_to_cc_and_bcc_address_is_a_recipient() {
            let envelope = envelope(
                "From: Alice <alice@example.com>\r\n\
                 To: Bob <bob@example.com>, carol@example.com\r\n\
                 Cc: dave@example.org\r\n\
                 Bcc: Erin <erin@example.net>\r\n\
                 Subject: Later\r\n\r\nBody\r\n",
            );
            assert_eq!(
                envelope,
                Ok((
                    "alice@example.com".to_owned(),
                    vec![
                        "bob@example.com".to_owned(),
                        "carol@example.com".to_owned(),
                        "dave@example.org".to_owned(),
                        "erin@example.net".to_owned(),
                    ],
                ))
            );
        }

        /// Camel does this conversion for Send, but not for Send Later.
        #[test]
        fn an_internationalised_domain_goes_out_in_ascii() {
            let envelope = envelope(
                "From: Vera <vera@m\u{fc}nchen.example>\r\n\
                 To: Bob <bob@b\u{fc}cher.example>\r\n\
                 Subject: Later\r\n\r\nBody\r\n",
            );
            assert_eq!(
                envelope,
                Ok((
                    "vera@xn--mnchen-3ya.example".to_owned(),
                    vec!["bob@xn--bcher-kva.example".to_owned()],
                ))
            );
        }

        #[test]
        fn a_message_with_no_from_is_refused() {
            let envelope = envelope("To: bob@example.com\r\nSubject: Later\r\n\r\nBody\r\n");
            assert_eq!(envelope, Err(NO_FROM));
        }

        #[test]
        fn a_message_with_only_a_from_is_refused() {
            let envelope = envelope("From: alice@example.com\r\nSubject: Later\r\n\r\nBody\r\n");
            assert_eq!(envelope, Err(NO_RECIPIENTS));
        }

        #[test]
        fn a_redirected_message_goes_to_its_resent_recipients_only() {
            // The composer of a redirect keeps the original From, To and Cc,
            // and adds the Resent-* headers. Evolution sends to the Resent-*
            // recipients, from the Resent-From address.
            let envelope = envelope(
                "From: Olga <olga@example.org>\r\n\
                 To: alice@example.com\r\n\
                 Cc: oscar@example.org\r\n\
                 Subject: Original\r\n\
                 Resent-From: Alice <alice@example.com>\r\n\
                 Resent-To: Bob <bob@example.com>\r\n\
                 Resent-Cc: carol@example.com\r\n\
                 Resent-Bcc: erin@example.net\r\n\r\nBody\r\n",
            );
            assert_eq!(
                envelope,
                Ok((
                    "alice@example.com".to_owned(),
                    vec![
                        "bob@example.com".to_owned(),
                        "carol@example.com".to_owned(),
                        "erin@example.net".to_owned(),
                    ],
                ))
            );
        }

        #[test]
        fn a_redirect_with_no_resent_recipients_is_refused() {
            let envelope = envelope(
                "From: olga@example.org\r\n\
                 To: alice@example.com\r\n\
                 Resent-From: alice@example.com\r\n\
                 Subject: Original\r\n\r\nBody\r\n",
            );
            assert_eq!(envelope, Err(NO_RECIPIENTS));
        }

        #[test]
        fn the_bookkeeping_headers_of_evolution_are_not_uploaded() {
            let message = parse(
                "From: alice@example.com\r\n\
                 To: bob@example.com\r\n\
                 Bcc: erin@example.net\r\n\
                 X-Evolution-Identity: 1a2b3c\r\n\
                 X-Evolution-Fcc: folder://local/Sent\r\n\
                 x-evolution-transport: 4d5e6f\r\n\
                 X-Mailer: Evolution 3.56.2\r\n\
                 Subject: Later\r\n\r\nBody\r\n",
            );
            // SAFETY: `parse` gives a live message; the code releases it after
            // it reads the written bytes.
            let written = unsafe {
                strip_evolution_headers(message);
                let medium = message.cast::<CamelMedium>();
                assert!(
                    camel_medium_get_header(medium, c"X-Evolution-Identity".as_ptr()).is_null()
                );
                let written = write_message(message).ok().expect("the message is written");
                g_object_unref(message.cast());
                written
            };
            let text = String::from_utf8(written).unwrap();
            let lower = text.to_ascii_lowercase();
            for gone in [
                "x-evolution-identity",
                "x-evolution-fcc",
                "x-evolution-transport",
            ] {
                assert!(!lower.contains(gone), "{gone} is in {text}");
            }
            for kept in [
                "Bcc: erin@example.net",
                "X-Mailer: Evolution",
                "Subject: Later",
                "Body",
            ] {
                assert!(text.contains(kept), "{kept} is not in {text}");
            }
        }
    }

    mod modal {
        use std::os::raw::{c_char, c_int};
        use std::sync::Mutex;

        use evo_sys::{gtk_container_get_border_width, gtk_window_get_default_widget};
        use glib_sys::{
            G_LOG_LEVEL_CRITICAL, G_LOG_LEVEL_WARNING, G_SOURCE_REMOVE, GList, GLogLevelFlags,
            g_idle_add, g_list_free, g_log_set_default_handler, gboolean,
        };
        use gobject_sys::{
            g_object_get, g_object_set_data_full, g_type_check_instance_is_a, g_type_from_name,
        };

        use super::*;

        unsafe extern "C" {
            fn gtk_init_check(argc: *mut c_int, argv: *mut *mut *mut c_char) -> gboolean;
            fn gtk_window_new(kind: c_int) -> *mut GtkWidget;
            fn gtk_window_list_toplevels() -> *mut GList;
            fn gtk_dialog_response(dialog: *mut GtkWidget, response: c_int);
        }

        // Both tests share one GTK main thread, thus one lock serializes them.
        static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        static SERIAL: Mutex<()> = Mutex::new(());

        fn note(event: &'static str) {
            EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(event);
        }

        unsafe extern "C" fn logged(
            domain: *const c_char,
            level: GLogLevelFlags,
            message: *const c_char,
            _data: gpointer,
        ) {
            // SAFETY: GLib passes NUL-terminated strings or NULL.
            let (domain, message) = unsafe { (read_string(domain), read_string(message)) };
            if level & (G_LOG_LEVEL_CRITICAL | G_LOG_LEVEL_WARNING) != 0 {
                eprintln!("{domain:?}: {message:?}");
                note("critical");
            }
        }

        /// Runs `body` with a fresh event list and a note for each warning or
        /// critical. A freed object or a wrong type shows as a critical.
        fn observe(body: impl FnOnce()) -> Vec<&'static str> {
            let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
            // SAFETY: the handler only takes a lock.
            let previous = unsafe { g_log_set_default_handler(Some(logged), ptr::null_mut()) };
            body();
            // SAFETY: restores the handler that was set before.
            unsafe { g_log_set_default_handler(previous, ptr::null_mut()) };
            EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }

        fn display() -> bool {
            // SAFETY: no arguments.
            unsafe { gtk_init_check(ptr::null_mut(), ptr::null_mut()) != GFALSE }
        }

        unsafe extern "C" fn window_finalized(_data: gpointer) {
            note("window finalized");
        }

        unsafe extern "C" fn dialog_finalized(_data: gpointer) {
            note("dialog finalized");
        }

        /// Calls `visit` on every toplevel `GtkDialog`.
        unsafe fn each_dialog(visit: impl Fn(*mut GObject)) {
            // SAFETY: the list and its windows are live on this thread. The
            // list is freed below; GTK owns the windows.
            unsafe {
                let dialog_type = g_type_from_name(c"GtkDialog".as_ptr());
                let list = gtk_window_list_toplevels();
                let mut node = list;
                while !node.is_null() {
                    let window = (*node).data;
                    if g_type_check_instance_is_a(window.cast(), dialog_type) != GFALSE {
                        visit(window.cast());
                    }
                    node = (*node).next;
                }
                g_list_free(list);
            }
        }

        unsafe extern "C" fn close_window(window: gpointer) -> gboolean {
            // SAFETY: the test window is live until this call destroys it.
            unsafe { gtk_widget_destroy(window.cast()) };
            note("window destroyed");
            G_SOURCE_REMOVE
        }

        /// Probes the running dialog, then destroys its parent window.
        unsafe extern "C" fn probe_and_close(window: gpointer) -> gboolean {
            // SAFETY: the dialog runs, thus it is live; the probes end with it.
            unsafe {
                each_dialog(|dialog| {
                    g_object_set_data_full(
                        dialog,
                        c"probe".as_ptr(),
                        dialog.cast(),
                        Some(dialog_finalized),
                    );
                });
                close_window(window)
            }
        }

        unsafe extern "C" fn answer_ok(_data: gpointer) -> gboolean {
            // SAFETY: as in `each_dialog`.
            unsafe {
                each_dialog(|dialog| {
                    note("dialog answered");
                    gtk_dialog_response(dialog.cast(), GTK_RESPONSE_OK);
                });
            }
            G_SOURCE_REMOVE
        }

        /// The shell destroys the composer while the Custom Time dialog runs,
        /// then the user clicks Send Later. The composer must stay alive
        /// until the action ends, and the action must not continue on it.
        /// Needs a display; skips without one.
        #[test]
        fn destroying_the_composer_during_the_custom_time_dialog_stops_the_action() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder()
                    .max_delayed_send(86_400)
                    .start();
                let events = observe(|| {
                    // SAFETY: GTK stays on this thread. GTK owns the only
                    // reference to the window, as it does for a composer.
                    unsafe {
                        let window: *mut GObject = gtk_window_new(0).cast();
                        STATE.set(window, RefCell::new(linked_state(&server)));
                        g_object_set_data_full(
                            window,
                            c"probe".as_ptr(),
                            window.cast(),
                            Some(window_finalized),
                        );
                        gtk_widget_show_all(window.cast());
                        // Both run inside the nested main loop of the dialog, in order.
                        g_idle_add(Some(close_window), window.cast());
                        g_idle_add(Some(answer_ok), ptr::null_mut());
                        activate_custom(window);
                    }
                    note("action returned");
                });
                assert_eq!(
                    events,
                    [
                        "window destroyed",
                        "dialog answered",
                        "window finalized",
                        "action returned"
                    ]
                );
            });
        }

        unsafe extern "C" fn answer_close(_data: gpointer) -> gboolean {
            // SAFETY: as in `each_dialog`.
            unsafe {
                each_dialog(|dialog| {
                    note("dialog closed");
                    gtk_dialog_response(dialog.cast(), GTK_RESPONSE_CLOSE);
                });
            }
            G_SOURCE_REMOVE
        }

        /// The shell goes offline between the click and the send. The user
        /// gets a refusal, and the next click works again. Needs a display;
        /// skips without one.
        #[test]
        fn a_send_after_the_shell_went_offline_is_refused_with_a_dialog() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder()
                    .max_delayed_send(86_400)
                    .start();
                let _offline = link::ShellOffline::set(true);
                let events = observe(|| {
                    // SAFETY: GTK stays on this thread, and the window lives
                    // until the destroy.
                    unsafe {
                        let window: *mut GObject = gtk_window_new(0).cast();
                        STATE.set(window, RefCell::new(linked_state(&server)));
                        gtk_widget_show_all(window.cast());
                        g_idle_add(Some(answer_close), ptr::null_mut());
                        schedule_hold(window, 600);
                        assert!(!state(window).unwrap().borrow().in_flight);
                        gtk_widget_destroy(window.cast());
                    }
                });
                assert_eq!(events, ["dialog closed"]);
            });
        }

        /// Something destroys the Custom Time dialog while it runs. The
        /// action then makes no call on the freed dialog. Needs a display;
        /// skips without one.
        #[test]
        fn a_custom_time_dialog_destroyed_while_it_runs_is_not_destroyed_again() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let server = jmap_mock::MockServer::builder()
                    .max_delayed_send(86_400)
                    .start();
                let events = observe(|| {
                    // SAFETY: GTK stays on this thread. The idle runs in the
                    // nested loop of the dialog. The window is destroyed below.
                    unsafe {
                        let window: *mut GObject = gtk_window_new(0).cast();
                        STATE.set(window, RefCell::new(linked_state(&server)));
                        g_idle_add(Some(crate::gtk_test_main::destroy_dialogs), ptr::null_mut());
                        activate_custom(window);
                        gtk_widget_destroy(window.cast());
                    }
                    note("action returned");
                });
                assert_eq!(events, ["action returned"]);
            });
        }

        /// GNOME HIG: every flow works with the keyboard only. The
        /// custom-time dialog has one field, so Enter after typing or
        /// picking a time should confirm, the same as clicking Send Later.
        /// Needs a display; skips without one.
        #[test]
        fn the_custom_time_dialog_lets_enter_confirm_it() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                // SAFETY: a plain toplevel window stands in for the live
                // composer; `build_custom_time_dialog` only passes it to
                // `gtk_window_set_transient_for`. Both widgets are destroyed
                // before returning.
                unsafe {
                    let window: *mut GObject = gtk_window_new(0).cast();
                    let (dialog, field) = build_custom_time_dialog(window);

                    assert!(
                        !gtk_window_get_default_widget(dialog.cast()).is_null(),
                        "the dialog has no default response: Enter would do nothing"
                    );
                    let mut activates_default: gboolean = GFALSE;
                    g_object_get(
                        e_date_edit_get_entry(field.cast()).cast(),
                        c"activates-default".as_ptr(),
                        &mut activates_default as *mut gboolean,
                        ptr::null::<c_char>(),
                    );
                    assert_ne!(
                        activates_default, GFALSE,
                        "the field's entry does not activate the default: Enter would do nothing"
                    );

                    gtk_widget_destroy(dialog);
                    gtk_widget_destroy(window.cast());
                }
            });
        }

        /// GNOME HIG: 12px between a dialog's content and its edges. Needs
        /// a display; skips without one.
        #[test]
        fn the_custom_time_dialog_has_a_hig_content_margin() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                // SAFETY: as above.
                unsafe {
                    let window: *mut GObject = gtk_window_new(0).cast();
                    let (dialog, _field) = build_custom_time_dialog(window);

                    let content_area = gtk_dialog_get_content_area(dialog.cast());
                    assert_eq!(
                        gtk_container_get_border_width(content_area.cast()),
                        12,
                        "the content area has no HIG margin: content touches the dialog's edges"
                    );

                    gtk_widget_destroy(dialog);
                    gtk_widget_destroy(window.cast());
                }
            });
        }

        /// No label precedes the field: a screen reader needs its own
        /// accessible name instead. Needs a display; skips without one.
        #[test]
        fn the_custom_time_field_has_an_accessible_name() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                // SAFETY: as above.
                unsafe {
                    let window: *mut GObject = gtk_window_new(0).cast();
                    let (dialog, field) = build_custom_time_dialog(window);

                    assert_eq!(
                        widget::get_accessible_name(field.cast()),
                        translate(SEND_TIME_NAME),
                        "the field keeps no name a screen reader can announce"
                    );

                    gtk_widget_destroy(dialog);
                    gtk_widget_destroy(window.cast());
                }
            });
        }

        /// The shell destroys the composer while a refusal shows. The dialog
        /// goes with its parent, and `gtk_dialog_run` then drops its own
        /// reference. The final destroy must not touch a freed dialog. Needs
        /// a display; skips without one.
        #[test]
        fn destroying_the_composer_during_a_refusal_keeps_the_dialog_until_its_destroy() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let events = observe(|| {
                    // SAFETY: as above.
                    unsafe {
                        let window: *mut GObject = gtk_window_new(0).cast();
                        gtk_widget_show_all(window.cast());
                        g_idle_add(Some(probe_and_close), window.cast());
                        refuse_send(window, "refused".to_owned());
                    }
                    note("refusal returned");
                });
                assert_eq!(
                    events,
                    ["window destroyed", "dialog finalized", "refusal returned"]
                );
            });
        }

        /// The user closes the composer while it builds the message, and the
        /// build fails. GIO still holds the composer, but no error dialog may
        /// show for a closed window. Needs a display; skips without one.
        #[test]
        fn a_refusal_after_the_composer_closed_shows_no_dialog() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                let events = observe(|| {
                    // SAFETY: the test holds a reference, as GIO does for the
                    // source object, so the destroyed window stays a live
                    // object until the unref below.
                    unsafe {
                        let window: *mut GObject = gtk_window_new(0).cast();
                        gobject_sys::g_object_ref(window.cast());
                        gtk_widget_show_all(window.cast());
                        let open = WeakBackend::new(window);
                        gtk_widget_destroy(window.cast());
                        let answer = g_idle_add(Some(answer_ok), ptr::null_mut());
                        refuse_unless_closed(window, &open, "refused".to_owned());
                        note("refusal returned");
                        if !events_contain("dialog answered") {
                            glib_sys::g_source_remove(answer);
                        }
                        g_object_unref(window.cast());
                    }
                });
                assert_eq!(events, ["refusal returned"]);
            });
        }

        fn events_contain(event: &str) -> bool {
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&event)
        }

        /// GNOME HIG: every flow works with the keyboard only. The refusal
        /// dialog has one button (Close), so Enter should dismiss it. Needs
        /// a display; skips without one.
        #[test]
        fn the_refusal_dialog_lets_enter_confirm_it() {
            crate::gtk_test_main::run(|| {
                if !display() {
                    eprintln!("skipped: no display for GTK");
                    return;
                }
                // SAFETY: a plain toplevel window stands in for the live
                // composer; `build_refusal_dialog` only passes it to
                // `gtk_window_set_transient_for`. Both widgets are destroyed
                // before returning.
                unsafe {
                    let window: *mut GObject = gtk_window_new(0).cast();
                    let text = CString::new("refused").unwrap();
                    let dialog = build_refusal_dialog(window, &text);

                    assert!(
                        !gtk_window_get_default_widget(dialog.cast()).is_null(),
                        "the dialog has no default response: Enter would do nothing"
                    );

                    gtk_widget_destroy(dialog);
                    gtk_widget_destroy(window.cast());
                }
            });
        }
    }
}
