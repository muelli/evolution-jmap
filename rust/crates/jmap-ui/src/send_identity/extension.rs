// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapSendIdentityExtension`: the `EExtension` on `EMsgComposer` that asks
//! for an identity before Send.
//!
//! The composer emits `presend` before it builds the message, for Send and for
//! Save to Outbox. A handler that returns `FALSE` stops the send. This handler
//! runs after the handlers of Evolution, so the question comes last.
//!
//! The composer emits `send` and `save-to-outbox` with the finished message.
//! It loads its extensions before Evolution connects to these signals. Thus
//! this handler runs first, and the message that Evolution sends or saves has
//! the header. A draft does not get it.

use std::cell::RefCell;
use std::ffi::c_char;
use std::sync::Arc;

use eds_sys::{
    CamelMimeMessage, EExtension, camel_medium_remove_header, camel_medium_set_header,
    e_extension_get_extensible,
};
use evo_sys::{EActivity, EMsgComposer, e_msg_composer_get_type};
use glib_sys::{GFALSE, GTRUE, GType, gboolean, gpointer};
use gobject_sys::{G_CONNECT_AFTER, GObject, g_signal_connect_data};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::source::ascii_address;
use jmap_backend_core::trampoline::guard;
use jmap_mail_sync::identity::{CHOICE_HEADER, Choice, choices_for};
use jmap_proto::mail::Identity;

use super::account::{from_address, jmap_connect_source};
use super::{Settled, dialog};
use crate::hold::Hold;
use crate::link::{self, AccountLink, SendSource};

/// The state of one composer, as qdata on it.
#[derive(Default)]
struct SenderState {
    /// The account of the current From, when its connection is open.
    link: Option<Arc<AccountLink>>,
    /// The identities of that account.
    identities: Option<Vec<Identity>>,
    /// The answer of the user for the send in progress.
    choice: Option<Choice>,
    /// True while the dialog runs.
    asking: bool,
}

static STATE: ObjectData<RefCell<SenderState>> = ObjectData::new(c"jmap-send-identity-state");

/// The question for an identity, on one composer.
pub struct SendIdentity;

/// The registered `JmapSendIdentityExtension` type.
pub type JmapSendIdentityExtension = ExtensionObject<SendIdentity>;

impl Extension for SendIdentity {
    const TYPE_NAME: &'static std::ffi::CStr = c"JmapSendIdentityExtension";
    const EXTENSIBLE_NAME: &'static std::ffi::CStr = c"EMsgComposer";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_msg_composer_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the extensible is the live composer. The state and the
        // connections end with it, and each handler has the signature of its
        // signal.
        unsafe {
            let composer: *mut GObject = e_extension_get_extensible(extension).cast();
            STATE.set(composer, RefCell::default());
            g_signal_connect_data(
                composer,
                c"presend".as_ptr(),
                gcallback(
                    on_presend as unsafe extern "C" fn(*mut EMsgComposer, gpointer) -> gboolean,
                ),
                std::ptr::null_mut(),
                None,
                G_CONNECT_AFTER,
            );
            for signal in [c"send", c"save-to-outbox"] {
                g_signal_connect_data(
                    composer,
                    signal.as_ptr(),
                    gcallback(
                        on_message
                            as unsafe extern "C" fn(
                                *mut EMsgComposer,
                                *mut CamelMimeMessage,
                                *mut EActivity,
                                gpointer,
                            ),
                    ),
                    std::ptr::null_mut(),
                    None,
                    0,
                );
            }
        }
    }
}

/// The identities of the account of `link`. Blocks: call on a worker thread.
pub(crate) fn identities_of(link: &AccountLink) -> Result<Vec<Identity>, String> {
    link.call(|client| client.identities(&link.features.account_id))
        .map_err(|error| link::describe(&error))
}

/// Forgets the account of `composer`, after a change of From.
///
/// # Safety
///
/// `composer` must be a live composer, on the main loop.
pub(crate) unsafe fn forget(composer: *mut GObject) {
    // SAFETY: per the contract.
    if let Some(state) = unsafe { STATE.get(composer) } {
        let mut state = state.borrow_mut();
        state.link = None;
        state.identities = None;
    }
}

/// Keeps the connection and the identities of the current From of `composer`.
///
/// # Safety
///
/// As [`forget`].
pub(crate) unsafe fn learn(
    composer: *mut GObject,
    link: &Arc<AccountLink>,
    identities: Option<Vec<Identity>>,
) {
    // SAFETY: per the contract.
    if let Some(state) = unsafe { STATE.get(composer) } {
        let mut state = state.borrow_mut();
        state.link = Some(link.clone());
        state.identities = identities;
    }
}

/// Decides with the user how to send the message of `composer`. Only a sender
/// address of a JMAP account that no identity covers gives a question.
///
/// # Safety
///
/// `composer` must be a live composer window, on the main loop. This function
/// can run a nested main loop, and the composer can be destroyed in it.
pub(crate) unsafe fn settle(composer: *mut GObject) -> Settled {
    // SAFETY: the composer is live, per the contract.
    let (source, address, state) = unsafe {
        let Some(source) = jmap_connect_source(composer) else {
            return Settled::Proceed(None);
        };
        // This takes the reference of `jmap_connect_source`.
        let source = SendSource::adopt(source);
        let (Some(address), Some(state)) = (from_address(composer), STATE.get(composer)) else {
            return Settled::Proceed(None);
        };
        (source, address, state)
    };
    let (link, known) = {
        let state = state.borrow();
        if state.asking {
            return Settled::Cancelled;
        }
        (state.link.clone(), state.identities.clone())
    };
    let choices = known
        .as_deref()
        .map(|identities| choices_for(identities, &ascii_address(&address)));
    if matches!(choices, Some(None)) {
        return Settled::Proceed(None);
    }
    // SAFETY: this runs on the main loop, per the contract.
    let offline = unsafe { link::shell_is_offline() };
    if offline && choices.is_none() {
        // The message goes to the Outbox, and the server answers later.
        return Settled::Proceed(None);
    }

    let fetch = move || {
        if offline {
            return Err("offline".to_owned());
        }
        match link {
            Some(link) => identities_of(&link),
            // SAFETY: `source` is a live source, and this is a worker thread.
            None => identities_of(&unsafe { link::connect_account(source.as_ptr()) }?),
        }
    };
    state.borrow_mut().asking = true;
    // SAFETY: per the contract. The hold keeps the composer and its state
    // until the borrow below.
    unsafe {
        let hold = Hold::new(composer);
        let settled = dialog::ask(composer.cast(), &address, known, fetch);
        state.borrow_mut().asking = false;
        if hold.disposed() {
            return Settled::Cancelled;
        }
        settled
    }
}

/// # Safety
///
/// The GLib signal system calls this with a live composer.
unsafe extern "C" fn on_presend(composer: *mut EMsgComposer, _data: gpointer) -> gboolean {
    guard("JmapSendIdentityExtension::presend", GTRUE, || {
        let composer = composer.cast::<GObject>();
        // SAFETY: the emission keeps the composer. No borrow is active during
        // the nested main loop of `settle`.
        unsafe {
            let keep = |choice| {
                if let Some(state) = STATE.get(composer) {
                    state.borrow_mut().choice = choice;
                }
            };
            keep(None);
            match settle(composer) {
                Settled::Proceed(choice) => {
                    keep(choice);
                    GTRUE
                }
                Settled::Cancelled => GFALSE,
            }
        }
    })
}

/// Puts the choice into the finished message. Without a choice, it removes the
/// header: a redirect keeps the headers of the original message.
///
/// # Safety
///
/// The GLib signal system calls this with a live composer and a live message.
unsafe extern "C" fn on_message(
    composer: *mut EMsgComposer,
    message: *mut CamelMimeMessage,
    _activity: *mut EActivity,
    _data: gpointer,
) {
    guard("JmapSendIdentityExtension::message", (), || {
        // SAFETY: both objects are live for the emission.
        unsafe {
            let choice = STATE
                .get(composer.cast())
                .and_then(|state| state.borrow().choice.clone());
            mark(message, choice.as_ref());
        }
    });
}

/// # Safety
///
/// `message` must be a live message.
unsafe fn mark(message: *mut CamelMimeMessage, choice: Option<&Choice>) {
    let name = cstring_lossy(CHOICE_HEADER);
    let name: *const c_char = name.as_ptr();
    // SAFETY: the message is live, and the calls copy the strings.
    unsafe {
        camel_medium_remove_header(message.cast(), name);
        if let Some(choice) = choice {
            let value = cstring_lossy(&choice.to_header());
            camel_medium_set_header(message.cast(), name, value.as_ptr());
        }
    }
}

#[cfg(test)]
mod tests {
    use eds_sys::{camel_medium_get_header, camel_mime_message_new};
    use gobject_sys::g_object_unref;
    use jmap_backend_core::marshal::read_string;

    use super::*;

    /// A header that a stranger wrote into a redirected message has no effect.
    #[test]
    fn only_the_choice_of_the_user_is_in_the_message() {
        let name = cstring_lossy(CHOICE_HEADER);
        let choice = Choice {
            address: "bob@example.com".to_owned(),
            identity: "alice@example.com".to_owned(),
        };
        // SAFETY: a new message that this test owns.
        unsafe {
            let message = camel_mime_message_new();
            let header = || read_string(camel_medium_get_header(message.cast(), name.as_ptr()));
            camel_medium_set_header(message.cast(), name.as_ptr(), c"<x@y> <z@y>".as_ptr());
            mark(message, None);
            assert_eq!(header(), None);

            mark(message, Some(&choice));
            let value = header().expect("the choice");
            assert_eq!(Choice::from_header(&value), Some(choice));
            g_object_unref(message.cast());
        }
    }
}
