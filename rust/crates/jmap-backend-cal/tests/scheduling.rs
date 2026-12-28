// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Who tells the guests, from the backend's side (`docs/MEETING-SCHEDULING.md`
//! section 4): the capabilities that tell Evolution not to mail the guests
//! itself, and the per-change flag that says the user chose not to send.

use std::collections::BTreeMap;

use eds_sys::{
    E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER, E_CAL_OPERATION_FLAG_CONFLICT_USE_NEWER,
    E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, E_CAL_OPERATION_FLAG_NONE, ECalBackendClass,
    ECalBackendSyncClass,
};
use gobject_sys::{g_type_class_ref, g_type_class_unref};
use jmap_backend_cal::backend::{JmapCalBackend, JmapCalBackendClass, parent_class};
use jmap_backend_cal::scheduling::{
    BACKEND_CAPABILITIES, CAL_EMAIL_ADDRESS_PROPERTY, CREATE_MESSAGES,
    ITIP_SUPPRESS_ON_REMOVE_SUPPORTED, NO_ALARM_REPEAT, NO_PROCEDURE_ALARMS, NO_THISANDPRIOR,
    Removal, SAVE_SCHEDULES, capabilities, dismissal, itip, normalize_calendar_email,
    preferred_email_address, received, removal,
};
use jmap_backend_core::subclass::register_static;
use jmap_cal_sync::Itip;
use jmap_proto::calendars::ParticipantIdentity;

/// A real invitation: `received` must not mark this as an import.
const REQUEST: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n";
/// The iTIP shape of a plain import or backup restore (RFC 5546 1.4).
const PUBLISH: &str = "BEGIN:VCALENDAR\r\nMETHOD:PUBLISH\r\nEND:VCALENDAR\r\n";
/// Also the shape of a plain import: no `METHOD` at all.
const NO_METHOD: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nEND:VCALENDAR\r\n";

fn split(caps: &str) -> Vec<&str> {
    caps.split(',').filter(|cap| !cap.is_empty()).collect()
}

// ---------------------------------------------------------------------------
// the capability string

#[test]
fn the_capability_names_are_the_ones_e_cal_util_h_defines() {
    // `E_CAL_STATIC_CAPABILITY_*` are `#define`d strings, so bindgen has
    // nothing to hand back and a typo here would be a capability Evolution
    // never matches, and every guest mailed twice.
    assert_eq!(CREATE_MESSAGES, "create-messages");
    assert_eq!(SAVE_SCHEDULES, "save-schedules");
    assert_eq!(
        ITIP_SUPPRESS_ON_REMOVE_SUPPORTED,
        "itip-suppress-on-remove-supported"
    );
    assert_eq!(NO_ALARM_REPEAT, "no-alarm-repeat");
    assert_eq!(NO_PROCEDURE_ALARMS, "no-procedure-alarms");
    assert_eq!(NO_THISANDPRIOR, "no-thisandprior");
    assert_eq!(CAL_EMAIL_ADDRESS_PROPERTY, c"cal-email-address");
}

#[test]
fn the_inherited_capabilities_gain_the_backend_ones() {
    let caps = capabilities(Some("refresh-supported,alarm-description"));
    let version = jmap_backend_core::version::capability();
    let mut expected = vec!["refresh-supported", "alarm-description"];
    expected.extend_from_slice(&BACKEND_CAPABILITIES);
    expected.push(&version);
    assert_eq!(split(&caps), expected);
}

#[test]
fn with_nothing_inherited_the_answer_has_no_empty_entry() {
    let version = jmap_backend_core::version::capability();
    let mut expected = BACKEND_CAPABILITIES.to_vec();
    expected.push(&version);
    assert_eq!(split(&capabilities(None)), expected);
    assert_eq!(capabilities(Some("")), capabilities(None));
}

#[test]
fn a_scheduling_capability_already_inherited_is_not_listed_twice() {
    let caps = capabilities(Some("create-messages,no-thisandprior,refresh-supported"));
    assert_eq!(
        split(&caps)
            .iter()
            .filter(|cap| **cap == CREATE_MESSAGES)
            .count(),
        1
    );
    assert_eq!(
        split(&caps)
            .iter()
            .filter(|cap| **cap == NO_THISANDPRIOR)
            .count(),
        1
    );
    assert!(split(&caps).contains(&"refresh-supported"));
}

#[test]
fn normalize_calendar_email_strips_mailto_and_rejects_non_emails() {
    assert_eq!(
        normalize_calendar_email("mailto:alice@example.com").as_deref(),
        Some("alice@example.com")
    );
    assert_eq!(
        normalize_calendar_email("  MAILTO:Bob@Example.org?subject=hi  ").as_deref(),
        Some("Bob@Example.org")
    );
    assert_eq!(
        normalize_calendar_email("carol@example.net").as_deref(),
        Some("carol@example.net")
    );
    assert_eq!(normalize_calendar_email("admin"), None);
    assert_eq!(normalize_calendar_email("mailto:"), None);
    assert_eq!(normalize_calendar_email("@example.com"), None);
    assert_eq!(normalize_calendar_email("alice@"), None);
    assert_eq!(normalize_calendar_email("a@b@c.example"), None);
    assert_eq!(normalize_calendar_email("alice @example.com"), None);
    assert_eq!(normalize_calendar_email("https://example.com/cal"), None);
}

#[test]
fn a_login_name_with_a_wide_character_across_byte_seven_is_read() {
    assert_eq!(normalize_calendar_email("андрей"), None);
    assert_eq!(
        normalize_calendar_email("андрей@example.com").as_deref(),
        Some("андрей@example.com")
    );
}

#[test]
fn preferred_email_address_follows_identity_then_session_then_source_order() {
    let non_default = ParticipantIdentity::new("Alias")
        .with_calendar_address("mailto:alias@example.com")
        .is_default(false);
    let default_id = ParticipantIdentity::new("Primary")
        .with_calendar_address("mailto:primary@example.com")
        .is_default(true);
    let mut send_to_only = ParticipantIdentity::new("IMIP").is_default(false);
    send_to_only.send_to = Some(BTreeMap::from([(
        "imip".to_owned(),
        "mailto:imip@example.com".to_owned(),
    )]));

    assert_eq!(
        preferred_email_address(
            &[non_default.clone(), default_id],
            Some("session@example.com"),
            Some("source@example.com"),
        )
        .as_deref(),
        Some("primary@example.com")
    );
    assert_eq!(
        preferred_email_address(
            &[send_to_only],
            Some("session@example.com"),
            Some("source@example.com"),
        )
        .as_deref(),
        Some("imip@example.com")
    );
    assert_eq!(
        preferred_email_address(&[], Some("session@example.com"), Some("source@example.com"))
            .as_deref(),
        Some("session@example.com")
    );
    assert_eq!(
        preferred_email_address(&[], Some("plain-user"), Some("source@example.com")).as_deref(),
        Some("source@example.com")
    );
    assert_eq!(
        preferred_email_address(&[], Some("plain-user"), Some("other-user")),
        None
    );
}

// ---------------------------------------------------------------------------
// the per-change flag

#[test]
fn a_change_with_no_flags_lets_the_server_send() {
    assert_eq!(itip(E_CAL_OPERATION_FLAG_NONE), Itip::Send);
}

#[test]
fn disable_itip_message_suppresses_this_change() {
    assert_eq!(
        itip(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE),
        Itip::Suppress
    );
}

#[test]
fn disable_itip_message_is_read_as_one_bit_among_the_conflict_flags() {
    assert_eq!(
        itip(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE | E_CAL_OPERATION_FLAG_CONFLICT_USE_NEWER),
        Itip::Suppress
    );
    assert_eq!(itip(E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER), Itip::Send);
}

#[test]
fn a_received_change_is_marked_received_and_keeps_the_users_choice() {
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_NONE, REQUEST)),
        Itip::Received { reply: true }
    );
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, REQUEST)),
        Itip::Received { reply: false }
    );
    assert_eq!(itip(E_CAL_OPERATION_FLAG_NONE), Itip::Send);
}

#[test]
fn a_received_change_stays_received_on_a_thread_with_no_mark() {
    // EDS queues a change it cannot send with its opflags (e-cal-meta-backend.c
    // ecmb_create_object_sync), and later uploads it on another thread.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let out = (
            itip(received(E_CAL_OPERATION_FLAG_NONE, REQUEST)),
            itip(received(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, REQUEST)),
        );
        let _ = done_tx.send(out);
    });
    let replayed = done_rx
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("replay thread finished within timeout");
    handle.join().unwrap();
    assert_eq!(
        replayed,
        (
            Itip::Received { reply: true },
            Itip::Received { reply: false }
        )
    );
}

#[test]
fn the_received_mark_is_one_bit_outside_the_eds_flags() {
    let flags =
        E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER | E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE;
    assert_eq!(
        received(flags, REQUEST) & flags,
        flags,
        "the other flags pass through"
    );
    let mark = received(flags, REQUEST) & !flags;
    assert_eq!(mark.count_ones(), 1, "the mark is one bit");
    // EDS 3.52 to master define bits 0 to 4. The cache keeps the flags as a guint32.
    assert_eq!(mark & 0x1f, 0, "the mark is not an EDS flag");
    assert!(mark < 1 << 31, "the mark stays positive in a gint");
}

#[test]
fn only_a_received_cancel_removes_the_event_from_each_calendar() {
    let cancel = REQUEST.replace(
        "REQUEST\r\n",
        "cancel\r\nBEGIN:VEVENT\r\nSTATUS:cancelled\r\nEND:VEVENT\r\n",
    );
    let flags = received(E_CAL_OPERATION_FLAG_NONE, &cancel);
    assert_eq!(removal(flags), Removal::Cancelled);
    // The save of a series without one cancelled date needs the received mark.
    assert_eq!(itip(flags), Itip::Received { reply: true });

    // A declined invitation goes out of this calendar only.
    let declined = received(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, REQUEST);
    assert_eq!(removal(declined), Itip::Received { reply: false }.into());
    assert_eq!(removal(E_CAL_OPERATION_FLAG_NONE), Itip::Send.into());
}

// ---------------------------------------------------------------------------
// telling an import from a real invitation

#[test]
fn a_plain_import_never_earns_a_reply() {
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_NONE, PUBLISH)),
        Itip::Received { reply: false }
    );
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_NONE, NO_METHOD)),
        Itip::Received { reply: false }
    );
}

#[test]
fn a_plain_import_stays_unreplied_even_without_disable_itip_message() {
    // `PUBLISH`/no-`METHOD` forces `reply: false` on its own: the user never
    // asked to suppress anything, the payload itself is not a real invitation.
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER, PUBLISH)),
        Itip::Received { reply: false }
    );
}

#[test]
fn a_real_invitation_keeps_the_users_choice_of_reply() {
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_NONE, REQUEST)),
        Itip::Received { reply: true }
    );
    assert_eq!(
        itip(received(E_CAL_OPERATION_FLAG_DISABLE_ITIP_MESSAGE, REQUEST)),
        Itip::Received { reply: false }
    );
}

#[test]
fn the_import_mark_is_one_more_bit_outside_the_eds_flags_and_distinct_from_received() {
    let not_imported = received(E_CAL_OPERATION_FLAG_NONE, REQUEST);
    let imported = received(E_CAL_OPERATION_FLAG_NONE, PUBLISH);
    let mark = imported & !not_imported;
    assert_eq!(
        mark.count_ones(),
        1,
        "the import mark is one additional bit"
    );
    assert_eq!(mark & 0x1f, 0, "the mark is not an EDS flag");
    assert!(mark < 1 << 31, "the mark stays positive in a gint");
}

#[test]
fn a_reminder_dismissal_never_asks_the_server_to_send() {
    // EDS's reminder watcher dismisses with no flags (e-reminder-watcher.c).
    assert_eq!(itip(dismissal(E_CAL_OPERATION_FLAG_NONE)), Itip::Suppress);
    assert_eq!(
        itip(dismissal(E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER)),
        Itip::Suppress
    );
    assert_eq!(
        dismissal(E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER)
            & E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER,
        E_CAL_OPERATION_FLAG_CONFLICT_KEEP_SERVER,
        "the other flags pass through"
    );
}

// ---------------------------------------------------------------------------
// the vfunc

#[test]
fn class_init_installs_get_backend_property_over_the_meta_backends() {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: Referencing the registered class invokes class_init and returns the class struct.
    let class: *mut JmapCalBackendClass = unsafe { g_type_class_ref(gtype) }.cast();
    // SAFETY: the class is referenced and leads with the parent's.
    let ours: &ECalBackendClass = unsafe { &(*class).parent_class.parent_class.parent_class };
    let theirs = &parent_class()
        .expect("the parent class is registered")
        .parent_class
        .parent_class;

    let ours = ours.impl_get_backend_property.expect("installed");
    let theirs = theirs
        .impl_get_backend_property
        .expect("the meta backend answers capabilities, so there is one to chain up to");
    assert_ne!(ours as usize, theirs as usize);

    // SAFETY: the reference taken above is given back exactly once.
    unsafe { g_type_class_unref(class.cast()) };
}

#[test]
fn class_init_installs_receive_objects_sync_over_the_meta_backends() {
    let gtype = register_static::<JmapCalBackend>();
    // SAFETY: Referencing the registered class invokes class_init and returns the class struct.
    let class: *mut JmapCalBackendClass = unsafe { g_type_class_ref(gtype) }.cast();
    // SAFETY: the class is referenced and leads with the parent's.
    let ours: &ECalBackendSyncClass = unsafe { &(*class).parent_class.parent_class };
    let theirs = &parent_class()
        .expect("the parent class is registered")
        .parent_class;

    let ours = ours.receive_objects_sync.expect("installed");
    let theirs = theirs
        .receive_objects_sync
        .expect("the meta backend receives objects, so there is one to chain up to");
    assert_ne!(ours as usize, theirs as usize);

    // SAFETY: the reference taken above is given back exactly once.
    unsafe { g_type_class_unref(class.cast()) };
}
