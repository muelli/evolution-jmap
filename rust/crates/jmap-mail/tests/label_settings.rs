// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A label that the user made keeps its exact tag, which only Evolution's
//! settings hold. This binary has one test, because the test changes the
//! process environment and counts the settings objects of the process.

use std::ffi::{CStr, c_char};
use std::ptr;

use eds_sys::{camel_message_info_get_user_flag, camel_message_info_set_user_flag};
use gio_sys::{g_settings_new, g_settings_set_strv};
use glib_sys::GFALSE;
use gobject_sys::g_object_unref;
use jmap_mail::label_settings_made;
use jmap_mail::message_info::{new_message_info, row_keywords, server_keywords};
use jmap_mail_sync::{KeywordChange, MessageFlags, MessageSummary};
use jmap_proto::Id;

#[test]
fn a_label_with_a_non_ascii_name_has_the_tag_of_evolution_and_can_be_removed() {
    // SAFETY: the only test of this binary, so no other thread reads the
    // environment.
    unsafe { std::env::set_var("GSETTINGS_BACKEND", "memory") };
    set_labels(&[
        c"I_mportant:#EF2929",
        c"\u{c4}rger:rgb(239,41,41)|&AMQ-rger",
        c"\u{4f11}\u{6687}:#F57900|&TxFmhw-",
    ]);

    let known: [(&str, &CStr); 3] = [
        ("&amq-rger", c"&AMQ-rger"),
        ("&txfmhw-", c"&TxFmhw-"),
        ("&aow-ther", c"&aow-ther"),
    ];
    for (listed, tag) in known {
        // SAFETY: NULL is a valid summary. The row is live until the unref.
        unsafe {
            let info = new_message_info(ptr::null_mut(), &listed_with(listed));
            assert_ne!(
                camel_message_info_get_user_flag(info, tag.as_ptr()),
                GFALSE,
                "{listed}"
            );
            let before = server_keywords(info).expect("a row of this provider");
            assert!(KeywordChange::between(&before, &row_keywords(info)).is_empty());

            camel_message_info_set_user_flag(info, tag.as_ptr(), GFALSE);
            assert_eq!(
                KeywordChange::between(&before, &row_keywords(info)).patch(),
                serde_json::json!({format!("keywords/{listed}"): null})
            );
            g_object_unref(info.cast());
        }
    }

    // A label that the user adds later is known to the next row.
    set_labels(&[c"\u{e9}t\u{e9}:#000000|&AOk-t&AOk-"]);
    for _ in 0..100 {
        // SAFETY: NULL is a valid summary. The row is live until the unref.
        unsafe {
            let info = new_message_info(ptr::null_mut(), &listed_with("&aok-t&aok-"));
            assert_ne!(
                camel_message_info_get_user_flag(info, c"&AOk-t&AOk-".as_ptr()),
                GFALSE
            );
            g_object_unref(info.cast());
        }
    }
    // Each row reads the labels, but the process makes one settings object.
    assert_eq!(label_settings_made(), 1);
}

/// Writes `labels` to the `labels` key of Evolution's mail settings.
fn set_labels(labels: &[&CStr]) {
    let mut entries: Vec<*const c_char> = labels.iter().map(|label| label.as_ptr()).collect();
    entries.push(ptr::null());
    // SAFETY: the schema comes with Evolution. `entries` is NULL-terminated.
    unsafe {
        let settings = g_settings_new(c"org.gnome.evolution.mail".as_ptr());
        assert_ne!(
            g_settings_set_strv(settings, c"labels".as_ptr(), entries.as_ptr()),
            GFALSE
        );
        g_object_unref(settings.cast());
    }
}

/// A message of the listing with the one keyword `listed`.
fn listed_with(listed: &str) -> MessageSummary {
    MessageSummary {
        uid: Id::new("Em0001"),
        blob_id: None,
        thread_id: None,
        flags: MessageFlags::default(),
        tags: vec![listed.to_owned()],
        size: 0,
        received_at: None,
        sent_at: None,
        subject: None,
        from: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        message_id: None,
        references: Vec::new(),
        preview: None,
    }
}
