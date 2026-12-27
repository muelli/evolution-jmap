// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tag that Evolution gives a label, and the keyword that the server has
//! for it.
//!
//! A server returns each keyword in lowercase (RFC 8621 §4.1.1), but Evolution
//! finds the name and the colour of a label by its exact tag. The tags of the
//! built-in labels and of a label with a non-ASCII name have capitals.

use std::borrow::Cow;
use std::ptr;
use std::sync::OnceLock;
#[cfg(feature = "testing")]
use std::sync::atomic::{AtomicUsize, Ordering};

use gio_sys::{
    GSettings, g_settings_get_strv, g_settings_new_full, g_settings_schema_has_key,
    g_settings_schema_source_get_default, g_settings_schema_source_lookup, g_settings_schema_unref,
};
use glib_sys::{GTRUE, g_strfreev};
use jmap_backend_core::marshal::read_string;
use jmap_mail_sync::Keywords;

/// The keyword and the tag of each built-in label, the same pairs as in
/// `imapx_rename_label_flag` of Camel's IMAP provider. Thunderbird uses the
/// same keywords.
const BUILT_IN: [(&str, &str); 5] = [
    ("$label1", "$Labelimportant"),
    ("$label2", "$Labelwork"),
    ("$label3", "$Labelpersonal"),
    ("$label4", "$Labeltodo"),
    ("$label5", "$Labellater"),
];

/// The built-in label that `name` stands for, as a keyword or as a tag.
fn built_in(name: &str) -> Option<(&'static str, &'static str)> {
    BUILT_IN
        .into_iter()
        .find(|(keyword, tag)| name.eq_ignore_ascii_case(keyword) || name.eq_ignore_ascii_case(tag))
}

/// The tag under which Evolution knows `keyword`, or `keyword` itself.
pub(crate) fn evolution_tag(keyword: &str) -> Cow<'_, str> {
    if let Some((_, tag)) = built_in(keyword) {
        return Cow::Borrowed(tag);
    }
    // Evolution lowercases a name, so only the `&...-` of modified UTF-7 has capitals.
    if keyword.contains('&')
        && let Some(tag) = known_spelling(keyword, label_tags())
    {
        return Cow::Owned(tag);
    }
    Cow::Borrowed(keyword)
}

/// The tag in `tags` that is `keyword` without regard to ASCII case.
fn known_spelling(keyword: &str, tags: Vec<String>) -> Option<String> {
    if tags.iter().any(|tag| tag == keyword) {
        return None;
    }
    tags.into_iter()
        .find(|tag| tag.eq_ignore_ascii_case(keyword))
}

/// The keywords that `tag` stands for: each name that `listed` has for the
/// label, so that a removal removes them all, or the name for a new label.
pub(crate) fn keywords_for(tag: String, listed: &Keywords) -> Vec<String> {
    let Some(label) = built_in(&tag) else {
        return vec![tag];
    };
    let names: Vec<String> = listed
        .iter()
        .filter(|name| built_in(name) == Some(label))
        .map(str::to_owned)
        .collect();
    if names.is_empty() {
        vec![label.0.to_owned()]
    } else {
        names
    }
}

/// `replayed` without each keyword for a built-in label that the change from
/// `before` to `after` removes.
///
/// A listing can name the label with another keyword than `before`. The
/// removal then applies to that keyword too.
pub(crate) fn without_removed_labels(
    replayed: Keywords,
    before: &Keywords,
    after: &Keywords,
) -> Keywords {
    let kept = |label| after.iter().any(|name| built_in(name) == Some(label));
    let removed: Vec<_> = before
        .iter()
        .filter_map(built_in)
        .filter(|label| !kept(*label))
        .collect();
    if removed.is_empty() {
        return replayed;
    }
    replayed
        .iter()
        .filter(|name| built_in(name).is_none_or(|label| !removed.contains(&label)))
        .map(str::to_owned)
        .collect()
}

/// The tags of the labels in Evolution's settings. Empty when Evolution's
/// schema is not installed.
fn label_tags() -> Vec<String> {
    let Some(settings) = mail_settings() else {
        return Vec::new();
    };
    let mut tags = Vec::new();
    // SAFETY: live settings with this key. The caller owns the array.
    let labels = unsafe { g_settings_get_strv(settings, c"labels".as_ptr()) };
    // SAFETY: a NULL-terminated array of strings, live until it is freed below.
    unsafe {
        let mut label = labels;
        while !(*label).is_null() {
            if let Some(text) = read_string(*label) {
                tags.extend(tag_of(&text).map(str::to_owned));
            }
            label = label.add(1);
        }
    }
    // SAFETY: this function owns the array and does not use it again.
    unsafe { g_strfreev(labels) };
    tags
}

/// Evolution's mail settings, made once for the process.
///
/// A new object for each row costs a schema lookup, and with dconf two D-Bus
/// messages. A read from this object still gives the current value. Its change
/// signals go to the main context of the first caller, and no code connects to them.
fn mail_settings() -> Option<*mut GSettings> {
    static SETTINGS: OnceLock<Option<MailSettings>> = OnceLock::new();
    SETTINGS
        .get_or_init(open_mail_settings)
        .as_ref()
        .map(|settings| settings.0)
}

/// A `GSettings` object that lives until the process ends.
struct MailSettings(*mut GSettings);

// SAFETY: a read of a key does not change the object (GLib
// `g_settings_read_from_backend`), and the object is never freed. Each read goes
// to the default backend, which a new object for each read used too.
unsafe impl Send for MailSettings {}
// SAFETY: as for `Send`. No code writes through this object.
unsafe impl Sync for MailSettings {}

/// Makes the settings object for the `labels` key, or `None` when the schema
/// or the key is not installed.
fn open_mail_settings() -> Option<MailSettings> {
    // SAFETY: no arguments. GLib keeps the source.
    let source = unsafe { g_settings_schema_source_get_default() };
    if source.is_null() {
        return None;
    }
    // SAFETY: a live source. This function owns the schema that it returns.
    let schema = unsafe {
        g_settings_schema_source_lookup(source, c"org.gnome.evolution.mail".as_ptr(), GTRUE)
    };
    if schema.is_null() {
        return None;
    }
    let mut settings = None;
    // SAFETY: a live schema.
    if unsafe { g_settings_schema_has_key(schema, c"labels".as_ptr()) } != 0 {
        // SAFETY: a live schema. NULL selects the default backend and path. The
        // object keeps its own reference to the schema.
        let made = unsafe { g_settings_new_full(schema, ptr::null_mut(), ptr::null()) };
        #[cfg(feature = "testing")]
        SETTINGS_MADE.fetch_add(1, Ordering::Relaxed);
        settings = Some(MailSettings(made));
    }
    // SAFETY: this function owns the schema and does not use it again.
    unsafe { g_settings_schema_unref(schema) };
    settings
}

/// The count of the `GSettings` objects that this module made.
#[cfg(feature = "testing")]
static SETTINGS_MADE: AtomicUsize = AtomicUsize::new(0);

/// The count of the `GSettings` objects that this module made. Only for tests.
#[cfg(feature = "testing")]
pub fn settings_made() -> usize {
    SETTINGS_MADE.load(Ordering::Relaxed)
}

/// The tag in one entry of the setting, `<name>:<colour>|<tag>`. Only the
/// built-in labels can have an entry without a tag.
fn tag_of(label: &str) -> Option<&str> {
    label.splitn(3, [':', '|']).nth(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(names: &[&str]) -> Keywords {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn names(keywords: &Keywords) -> Vec<&str> {
        keywords.iter().collect()
    }

    #[test]
    fn a_removed_label_removes_each_keyword_for_it_in_the_listing() {
        let replayed = set(&["$label2", "$label3", "custom"]);
        let before = set(&["$labelwork", "$label3"]);
        let after = set(&["$label3"]);
        let result = without_removed_labels(replayed, &before, &after);
        assert_eq!(names(&result), ["$label3", "custom"]);
    }

    #[test]
    fn a_label_that_stays_under_another_keyword_is_not_removed() {
        let replayed = set(&["$label2"]);
        let before = set(&["$labelwork"]);
        let after = set(&["$label2"]);
        let result = without_removed_labels(replayed, &before, &after);
        assert_eq!(names(&result), ["$label2"]);
    }

    #[test]
    fn a_removed_keyword_that_is_no_label_changes_nothing_here() {
        let replayed = set(&["custom", "$label1"]);
        let before = set(&["other", "$label1"]);
        let after = set(&["$label1"]);
        let result = without_removed_labels(replayed, &before, &after);
        assert_eq!(names(&result), ["$label1", "custom"]);
    }
}
