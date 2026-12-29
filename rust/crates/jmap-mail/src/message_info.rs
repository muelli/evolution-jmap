// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `CamelJmapMessageInfo`: one summary row, in the object form that Camel keeps.
//!
//! The [`MessageSummary`] of `jmap-mail-sync` is the same row, read from an
//! `Email/get`. This module copies most of its columns. Three columns are not
//! a copy:
//!
//! - **The flags word.** Camel keeps the state of a message as bits in one
//!   `guint32`. JMAP keeps it as a set of keywords. The sync layer divides the
//!   keywords into two groups: keywords that have a Camel bit, and keywords
//!   that do not. `flags_word` turns the first group into the word. The second
//!   group becomes the Camel user flags, which Evolution shows as labels.
//! - **The address columns.** JMAP sends `from`, `to` and `cc` as structured
//!   name/address pairs. The Camel summary keeps one display string per header.
//!   `CamelInternetAddress` formats that string and applies the RFC 5322
//!   quoting rules, so `address_list` builds one and uses it.
//! - **The threading columns.** Camel does not keep a `Message-ID`. It keeps
//!   64 bits of an MD5 of it (`CamelSummaryMessageID`), and an array of these
//!   digests for the ancestors. No public function computes a digest, so
//!   `message_id_digest` computes it. Its result must be equal to the result of
//!   `camel_message_info_new_from_headers`: a message that Camel parses locally
//!   goes into the same summary as a row from this module. Different digests
//!   would show one conversation as two threads. `tests/message_info.rs`
//!   compares the result with Camel itself, not with a constant.
//!
//! A fourth column is not a copy and not a computation. Only this provider
//! knows its value, so Camel has no field for it. Thus the row must be a
//! subclass.
//!
//! ## The keywords that the server held at the last listing
//!
//! On the wire, a flag change is a *difference* (`KeywordChange` in
//! `jmap-mail-sync`). A write of the full set would also speak for keywords
//! that no client here knows. A difference needs two ends, but the row has only
//! one. When the user marks a message read, the flags word changes in place:
//! that is the *after*. The *before* (the keywords from the last listing) is
//! lost at that moment, unless the row keeps it.
//!
//! Thus [`JmapMessageInfo`] is a `CamelMessageInfoBase` that also holds the
//! keyword set of the listing. [`new_message_info`] writes the set and
//! [`update_message_info`] renews it. The IMAPX message info has the same shape
//! for the same reason: it keeps a `server_flags` word next to the Camel flags.
//! The column survives a restart through the only method that Camel gives a
//! provider: the `bdata` of the summary database row. `bdata` is one string per
//! row. Each class in the chain appends to it on save, and reads it back in the
//! same order on load. (The row struct is `CamelMIRecord` up to EDS 3.52 and
//! `CamelStoreDBMessageRecord` from 3.58. Only the name changed, so the two
//! vfuncs below use [`eds_sys::compat::CamelSummaryMessageRecord`] and are the
//! same functions on both.)
//!
//! The purpose of the column gives two rules. Tests examine both:
//!
//! - **A row without the column remembers nothing, and loads correctly.** The
//!   empty set is the safe answer: a difference from nothing only adds
//!   keywords. Thus a row whose stored data is older than this column removes
//!   no keywords.
//! - **A clone into a summary of this provider keeps the column.** Without it,
//!   the next flag change of the copy would look like the removal of all the
//!   keywords of the message. The target summary of the copy decides whether
//!   the copy is a row of this type (see `clone`).
//!
//! The row is still built detached, with no summary: the column does not need
//! one. But the class that a *summary* instantiates is a separate question. The
//! subclass in [`crate::summary`] declares this type, so a row read back from
//! the database has this type. `tests/summary.rs` makes sure that the two
//! answers agree.
//!
//! ## The thread id from the server
//!
//! A fifth column, stored in the same way for the same reason. Camel has no
//! field for a thread that the server assigns, only its own guess from digests
//! (`message_id_digest`, above). The thread id does not change: RFC 8621
//! §4.1.1 does not let a message change thread. Thus [`new_message_info`] is
//! the only function that sets it from a listing, and `update_message_info`
//! does not write it. (`load` and `clone` only restore or copy it.) It is
//! stored, not only held in [`MessageSummary`], so that it survives a restart
//! as the keywords column does. The summary does not yet use it to group
//! messages into threads.
//!
//! ## A filing that is still waiting for a connection
//!
//! A sixth column, stored the same way. [`crate::transfer`] moves or copies a
//! message by patching `mailboxIds` on the server; with no connection, it
//! cannot send that patch, so it keeps the patch here instead
//! ([`pending_filing`]/`set_pending_filing`) and marks the row
//! `CAMEL_MESSAGE_FOLDER_FLAGGED`, the mark that already tells
//! [`crate::synchronize`]'s reconnect walk to revisit the row. The column must
//! survive a restart for the same reason the keyword column does: the user's
//! drag already looks done, in this folder's own listing, before the server
//! has agreed.
//!
//! ## A message that is not on the server yet
//!
//! A seventh column. [`crate::append`] uploads a `CamelMimeMessage` the
//! account does not hold with `Email/import`; with no connection, it cannot
//! upload, so `new_pending_append_row` builds a row for the message itself
//! (there is no listing to wait for, unlike an ordinary append) and keeps the
//! destination mailbox here ([`pending_append`]/`set_pending_append`). Unlike
//! a pending filing, the row does *not* get `CAMEL_MESSAGE_FOLDER_FLAGGED`:
//! that mark feeds [`crate::synchronize`]'s existing keyword-diff walk, which
//! would read the new row's uid as a server id and send it a bogus
//! `Email/set`. The reconnect walk that actually uploads a pending append is
//! a later claim's own mechanism, not this one.
//!
//! ## The source of a filing's own copy
//!
//! An eighth column, after the pending-append column, so a row an older
//! version wrote still loads: the cursor finds no data for it and
//! `read_pending_copy_source` answers `None`, the same safe default
//! `read_pending_append` already relies on. `transfer::rechain` needs the
//! mailbox a queued copy came from to rewrite that row once a later move
//! takes the message out of the copy's destination before the copy lands.
//! [`Filing::patch`](jmap_mail_sync::Filing::patch) ignores this column:
//! the server never removes a copy's source.
//!
//! ## The blob of the message
//!
//! The column after the account of a filing. With the `blobId` of the listing, [`crate::message`] opens
//! a message with one request. Without it, it asks for the id first.
//!
//! ## A removal that the user asked for with no connection
//!
//! The column after the blob id. `CAMEL_MESSAGE_DELETED` alone does not destroy a message.
//! An "Expunge" or "Empty Trash" does. With no connection, [`crate::expunge`]
//! records the request here ([`removal_requested`]), and a later walk sends it.
//! An undelete takes the request back (`set_flags`). The last column holds the
//! `Email` state that the request is about ([`removal_state`]).
//!
//! ## The mailbox a junk message came from
//!
//! After the removal column. Only a row in a Junk folder has a value, and the value
//! goes when the row goes.
//!
//! ## The junk click of the user
//!
//! The column after the mailbox. `JunkClick` tells why the flags are not sufficient.
//!
//! ## The keywords that a second row of a message started with
//!
//! The last column. `crate::clicks` tells its purpose.

use std::borrow::Cow;
use std::ffi::CStr;
use std::ptr;
use std::sync::Mutex;

use eds_sys::compat::CamelSummaryMessageRecord;
use eds_sys::{
    CAMEL_MESSAGE_ANSWERED, CAMEL_MESSAGE_ATTACHMENTS, CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_DRAFT,
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_FOLDER_FLAGGED, CAMEL_MESSAGE_FORWARDED,
    CAMEL_MESSAGE_JUNK, CAMEL_MESSAGE_JUNK_LEARN, CAMEL_MESSAGE_NOTJUNK, CAMEL_MESSAGE_SEEN,
    CamelAddress, CamelFolderSummary, CamelMessageFlags, CamelMessageInfo, CamelMessageInfoBase,
    CamelMessageInfoBaseClass, CamelMessageInfoClass, CamelMimeMessage, CamelNamedFlags,
    camel_address_format, camel_folder_summary_info_new_from_message, camel_folder_summary_lock,
    camel_folder_summary_unlock, camel_internet_address_add, camel_internet_address_new,
    camel_message_info_base_get_type, camel_message_info_dup_user_flags,
    camel_message_info_freeze_notifications, camel_message_info_get_abort_notifications,
    camel_message_info_get_flags, camel_message_info_get_folder_flagged,
    camel_message_info_property_lock, camel_message_info_property_unlock,
    camel_message_info_ref_summary, camel_message_info_set_cc,
    camel_message_info_set_date_received, camel_message_info_set_date_sent,
    camel_message_info_set_dirty, camel_message_info_set_flags,
    camel_message_info_set_folder_flagged, camel_message_info_set_from,
    camel_message_info_set_message_id, camel_message_info_set_preview, camel_message_info_set_size,
    camel_message_info_set_subject, camel_message_info_set_to, camel_message_info_set_uid,
    camel_message_info_take_references, camel_message_info_take_user_flags,
    camel_message_info_thaw_notifications, camel_named_flags_free, camel_named_flags_get,
    camel_named_flags_get_length, camel_named_flags_insert, camel_named_flags_new,
    camel_util_bdata_get_number, camel_util_bdata_get_string, camel_util_bdata_put_number,
    camel_util_bdata_put_string,
};
use glib_sys::{
    G_CHECKSUM_MD5, GArray, GFALSE, GString, GTRUE, GType, g_array_append_vals, g_array_sized_new,
    g_checksum_free, g_checksum_get_digest, g_checksum_new, g_checksum_update, g_free, gboolean,
    gchar,
};
use gobject_sys::g_object_new;
use jmap_backend_core::instance::Slot;
use jmap_backend_core::marshal::checked_borrow;
use jmap_backend_core::owned::Owned;
use jmap_backend_core::subclass::{self, ObjectSubclass, register_static};
use jmap_backend_core::trampoline::{guard, log_critical};
use jmap_mail_sync::{Filing, KeywordChange, Keywords, MessageFlags, MessageSummary, OtherAccount};
use jmap_proto::mail::{EmailAddress, keyword};
use jmap_proto::{Id, State};

use crate::folder_info::c_string;
use crate::labels::{evolution_tag, keywords_for, without_removed_labels};

/// The server keywords of a row, in the compact form that the row stores.
type KeywordNames = Box<[Box<str>]>;

/// The instance struct: the Camel row, plus the data that Camel has no field
/// for.
#[repr(C)]
pub struct JmapMessageInfo {
    parent: CamelMessageInfoBase,
    /// The columns that Camel has no field for.
    ///
    /// A [`Slot`], as all instance fields in this crate: the struct arrives
    /// zeroed and is freed without a destructor. A [`Mutex`] because each
    /// refresh writes it, and Camel uses a folder from more than one thread.
    /// One slot for all columns, because Camel holds each row of an open
    /// folder in memory, and each heap block costs an allocator header.
    data: Slot<Mutex<RowData>>,
}

/// The Rust columns of a row. Each accessor locks the row once and holds no
/// other lock in that time.
#[derive(Default)]
struct RowData {
    /// The keywords that the last listing found on the message.
    ///
    /// The names as [`Keywords::iter`] spells them, not a [`Keywords`]. A
    /// `BTreeMap` allocates a node of about 540 bytes for its first entry.
    server: KeywordNames,
    /// The thread id that `Email/get` gave for this message, or `None` if this
    /// provider has no thread id for the row.
    thread: Option<Id>,
    /// A move or copy that [`crate::transfer`] could not send to the server
    /// yet (offline), or `None` if the row carries no such filing. Boxed,
    /// because almost no row has one.
    filing: Option<Box<Filing>>,
    /// An append that [`crate::append`] could not send to the server yet
    /// (offline), or `None` if the row carries no such append. Boxed, as the
    /// filing.
    append: Option<Box<PendingAppend>>,
    /// The `blobId` that the last listing gave, or `None` for a row from
    /// before this column.
    blob: Option<Box<str>>,
    /// The removal that the user asked for with no connection. Boxed, because
    /// few rows have it.
    removal: Option<Box<Removal>>,
    /// The columns that few rows have. Boxed, so that each other row stays small.
    rare: Option<Box<RareColumns>>,
}

/// A removal that waits for a connection.
struct Removal {
    /// See [`removal_state`].
    state: Option<State>,
}

/// The junk columns of a row, and the start of a clone.
#[derive(Default, PartialEq)]
struct RareColumns {
    /// In a Junk folder, the mailbox that the message came from. Not Junk
    /// moves the message back there.
    origin: Option<Id>,
    click: Option<JunkClick>,
    /// See [`start_keywords`].
    start: Option<KeywordNames>,
    /// See [`has_late_filing`].
    late: bool,
    /// See [`can_miss`].
    can_miss: bool,
    /// See [`was_undeleted`].
    undeleted: bool,
    /// See [`got_no_answer`].
    no_answer: bool,
    /// See [`unsure_keywords`].
    unsure: Option<KeywordNames>,
}

/// A click on Mark as Junk or on Not Junk that this provider has not settled.
///
/// The flags cannot tell this. A row can have the flag already, a clone takes
/// the flags of its source, and the spam filter of Evolution clears
/// `CAMEL_MESSAGE_JUNK_LEARN` soon after the click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JunkClick {
    Junk,
    NotJunk,
}

impl JmapMessageInfo {
    /// The locked columns of the row, or `None` if the slot is empty.
    fn data(&self) -> Option<std::sync::MutexGuard<'_, RowData>> {
        let slot = self.data.get()?;
        Some(
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// An append that could not reach the server while offline: the mailbox the
/// message is meant to land in, once [`crate::append`]'s byte store gives up
/// the bytes it kept under this row's own (synthetic) uid.
///
/// Unlike [`Filing`], this is not a JMAP wire patch. `Email/import` (RFC 8621
/// §4.8) takes a mailbox id and an uploaded blob; this struct remembers only
/// the first of those two, because the second is the row's own uid, already
/// the cache key the byte store uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAppend {
    /// The mailbox the message is meant to land in.
    mailbox: Id,
}

impl PendingAppend {
    /// Records an append still waiting to reach `mailbox`.
    pub fn into_mailbox(mailbox: Id) -> Self {
        Self { mailbox }
    }

    /// The mailbox this append is meant to land in.
    pub fn mailbox(&self) -> &Id {
        &self.mailbox
    }
}

/// The fixed prefix of a uid this provider invents for a message appended
/// while offline, before the server has assigned a real one.
///
/// RFC 8620 §1.2 lets a server choose any id in the same character class
/// this prefix uses, so the prefix alone, not the character class, is what
/// makes [`synthetic_uid`]'s result tell apart from a server-chosen id on
/// sight.
const SYNTHETIC_UID_PREFIX: &str = "jmap-local-";

/// A uid for a message this provider puts into a folder's summary itself,
/// before `Email/import` (RFC 8621 §4.8) gives the message a server id.
///
/// `crate::append` uses the result both as the row's uid in the summary and
/// as the key its byte store keeps the not-yet-uploaded message under, so a
/// restart finds the row and its bytes under the same name.
pub fn synthetic_uid() -> String {
    let mut octets = [0u8; 16];
    getrandom::fill(&mut octets).expect("the operating system's random source is unavailable");
    let mut uid = String::with_capacity(SYNTHETIC_UID_PREFIX.len() + octets.len() * 2);
    uid.push_str(SYNTHETIC_UID_PREFIX);
    for byte in octets {
        uid.push_str(&format!("{byte:02x}"));
    }
    uid
}

/// Whether `uid` is from [`synthetic_uid`], so the server does not know it.
pub(crate) fn is_synthetic_uid(uid: &str) -> bool {
    uid.starts_with(SYNTHETIC_UID_PREFIX)
}

impl JmapMessageInfo {
    /// The Rust view of a row from Camel, or `None` if the row is not of this
    /// type.
    ///
    /// This function checks the type. A vfunc can assume the type of its first
    /// argument, but a row comes to this crate from a summary. A summary written
    /// before this type existed gives a plain `CamelMessageInfoBase`. To read
    /// such a row as this type is undefined behaviour.
    ///
    /// # Safety
    ///
    /// `info` must be NULL or point at a live `CamelMessageInfo`.
    unsafe fn borrow<'a>(info: *mut CamelMessageInfo) -> Option<&'a Self> {
        // SAFETY: the contract above makes the type check legal, and the
        // check makes the cast inside sound.
        unsafe { checked_borrow(info, message_info_type()) }
    }
}

/// The class struct: the vfunc slots of the parent, with functions of this
/// module in four of them.
#[repr(C)]
pub struct JmapMessageInfoClass {
    parent_class: CamelMessageInfoBaseClass,
}

// SAFETY: both structs are #[repr(C)] and start with the CamelMessageInfoBase
// instance and class structs. The eds-sys test tests/layout.rs checks their
// layouts against `g_type_query`. CamelMessageInfoBase derives from
// CamelMessageInfo, which derives from GObject.
unsafe impl ObjectSubclass for JmapMessageInfo {
    /// `CamelJmapMessageInfo`, as the store and the folder: the Camel
    /// providers use the name `Camel<Protocol>MessageInfo`.
    const NAME: &'static CStr = c"CamelJmapMessageInfo";
    type Instance = JmapMessageInfo;
    type Class = JmapMessageInfoClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { camel_message_info_base_get_type() }
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: the class starts with CamelMessageInfoBaseClass, which
        // starts with CamelMessageInfoClass (the contract above).
        let class = unsafe { &mut (*class).parent_class.parent_class };
        class.load = Some(load);
        class.save = Some(save);
        class.clone = Some(clone);
        class.set_flags = Some(set_flags);
        class.set_user_flag = Some(set_user_flag);
        class.take_user_flags = Some(take_user_flags);
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // Fill the slot now. An empty slot and a slot with an empty set are
        // different answers: an empty slot is a row that this crate cannot
        // speak for, and all readers treat it so.
        //
        // SAFETY: the instance is in construction, so this is the only
        // reference to it.
        unsafe { (*instance).data.init(Mutex::new(RowData::default())) };
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // SAFETY: the instance is in finalization, so nothing can still get
        // to it and no borrow from `get` is alive. Without this, the set
        // leaks once for each row that the folder listed.
        unsafe { (*instance).data.clear() };
    }
}

/// Registers the row type, or returns it if it is already registered.
///
/// The registration is static, as for the store and the folder: a Camel
/// provider is not a `GTypeModule`, so it never unloads a dynamic type.
pub fn message_info_type() -> GType {
    register_static::<JmapMessageInfo>()
}

/// The keywords that the server held when `info` last saw them, or `None` if
/// this provider did not build the row.
///
/// The return value is a copy, not a borrow. The set is behind a mutex, and
/// the row gives no borrow from it. Thus a refresh that renews the set cannot
/// interleave with a synchronisation that reads it.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn server_keywords(info: *mut CamelMessageInfo) -> Option<Keywords> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    let data = row.data()?;
    Some(data.server.iter().map(|name| name.to_string()).collect())
}

/// The keyword set that the row shows *now*: the other end of a flag change.
///
/// [`server_keywords`] is the before and this is the after. The before is a
/// column that only this provider keeps. The after comes from two Camel
/// columns, the flags word and the user flags, because the click of the user
/// changes those. This function is `flags_word` and `set_user_flags` in
/// reverse, over the same bits and names. Thus an unchanged row gives the set
/// that built it, and no change. A label gives the keyword that the server has
/// for it (see `crate::labels`).
///
/// The function reads `attachments` from the word for symmetry, but it has no
/// effect: [`Keywords::new`] ignores it. RFC 8621 §4.1.4 makes `hasAttachment`
/// a property that the server computes, not a label that a client can set.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub unsafe fn row_keywords(info: *mut CamelMessageInfo) -> Keywords {
    // SAFETY: the contract above.
    unsafe {
        let flags = message_flags(camel_message_info_get_flags(info));
        let listed = server_keywords(info).unwrap_or_default();
        let tags: Vec<String> = user_tags(info)
            .into_iter()
            .flat_map(|tag| keywords_for(tag, &listed))
            .collect();
        Keywords::new(&flags, &tags)
    }
}

/// The user flags of the row, as Evolution spells them.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
unsafe fn user_tags(info: *mut CamelMessageInfo) -> Vec<String> {
    // SAFETY: the contract above. `dup_user_flags` gives a copy that this
    // function owns and frees. Thus it is safe to read the copy without the
    // property lock of the row during the walk.
    unsafe {
        let user_flags = camel_message_info_dup_user_flags(info);
        let tags = (0..camel_named_flags_get_length(user_flags))
            .filter_map(|index| {
                let name = camel_named_flags_get(user_flags, index);
                (!name.is_null()).then(|| {
                    decode_camel_label(&CStr::from_ptr(name).to_string_lossy()).into_owned()
                })
            })
            .collect();
        camel_named_flags_free(user_flags);
        tags
    }
}

/// Records the result of one listing, and replaces the set that the row had.
///
/// The function replaces the full set, as for the user flags: a `keywords`
/// object is the full truth about the keywords of the message. Thus a keyword
/// that the listing does not include is no longer on the message.
///
/// For a row of a different type (a row from a summary that is older than this
/// column), the function does nothing. That is the same as an empty set: the
/// difference from nothing adds keywords and removes none.
///
/// After this, the row has no [`unsure_keywords`].
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_server_keywords(info: *mut CamelMessageInfo, keywords: Keywords) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(row) = (unsafe { JmapMessageInfo::borrow(info) }) else {
        return;
    };
    if let Some(mut data) = row.data() {
        data.server = keywords.iter().map(Box::from).collect();
    }
    // SAFETY: the contract above.
    unsafe { set_unsure_keywords(info, Keywords::default()) };
}

/// The keywords that the server can have or miss: a request changed them, and its
/// answer was lost. A listing or an answer ends this.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn unsure_keywords(info: *mut CamelMessageInfo) -> Option<Keywords> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    let data = row.data()?;
    let names = data.rare.as_ref()?.unsure.as_deref()?;
    Some(names.iter().map(|name| name.to_string()).collect())
}

/// Writes the column of [`unsure_keywords`]. The caller marks the row for a save.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn set_unsure_keywords(info: *mut CamelMessageInfo, unsure: Keywords) {
    let names = (!unsure.is_empty()).then(|| unsure.iter().map(Box::from).collect());
    // SAFETY: the contract above.
    unsafe { change_rare(info, |rare| rare.unsure = names) };
}

/// Records that `change`, the full change of the row, was sent and got no answer. A
/// change has the older unsure keywords too. A junk mark needs no record,
/// because the next one always writes both of its keywords.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn note_unsure_keywords(info: *mut CamelMessageInfo, change: &KeywordChange) {
    // SAFETY: the contract above. The lock is recursive.
    unsafe {
        camel_message_info_property_lock(info);
        let change = change.without_junk();
        set_unsure_keywords(info, change.names().map(str::to_owned).collect());
        camel_message_info_property_unlock(info);
        // Camel does not know this column, so nothing else marks the row for a save.
        camel_message_info_set_dirty(info, GTRUE);
    }
}

/// Records that the server can have or miss the two junk keywords. The user took back a junk
/// mark that got no answer, and the row can have the keywords of before the mark again.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn note_unsure_junk(info: *mut CamelMessageInfo) {
    let junk = [keyword::JUNK, keyword::NOT_JUNK].map(str::to_owned);
    // SAFETY: the contract above.
    unsafe {
        let unsure = unsure_keywords(info).unwrap_or_default();
        set_unsure_keywords(info, unsure.iter().map(str::to_owned).chain(junk).collect());
        camel_message_info_set_dirty(info, GTRUE);
    }
}

/// Records that the server has `change`, which a different row of the message sent.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn note_sent_keywords(info: *mut CamelMessageInfo, change: &KeywordChange) {
    // SAFETY: the contract above.
    unsafe {
        let server = server_keywords(info).unwrap_or_default();
        let unsure = unsure_keywords(info).unwrap_or_default();
        let sent = |name: &&str| !change.names().any(|sent| sent.eq_ignore_ascii_case(name));
        let unsure = unsure.iter().filter(sent).map(str::to_owned).collect();
        set_server_keywords(info, server.patched(change));
        set_unsure_keywords(info, unsure);
    }
}

/// Gives what one row knows about the keywords on the server to another row of the
/// message.
///
/// # Safety
///
/// `from` and `to` must be NULL or point at live message infos.
pub(crate) unsafe fn copy_server_keywords(from: *mut CamelMessageInfo, to: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe {
        set_server_keywords(to, server_keywords(from).unwrap_or_default());
        set_unsure_keywords(to, unsure_keywords(from).unwrap_or_default());
    }
}

/// The two ends of the change that the server must get: its keywords and those that the
/// row shows. For each of the [`unsure_keywords`], the first end has the opposite of the
/// second one, so that the change writes it.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`. Lock its properties if a click must
/// not come between the two reads.
pub(crate) unsafe fn compared_keywords(info: *mut CamelMessageInfo) -> (Keywords, Keywords) {
    // SAFETY: the contract above.
    unsafe {
        let shown = row_keywords(info);
        let server = server_keywords(info).unwrap_or_default();
        match unsure_keywords(info) {
            Some(unsure) => (server.opposed_to(&shown, &unsure), shown),
            None => (server, shown),
        }
    }
}

/// The keywords that the row had when a filing gave its message a second row, if one
/// of them was not on the server. `None` for each other row ([`crate::clicks`]).
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn start_keywords(info: *mut CamelMessageInfo) -> Option<Keywords> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    let data = row.data()?;
    let names = data.rare.as_ref()?.start.as_deref()?;
    Some(names.iter().map(|name| name.to_string()).collect())
}

/// Writes the column of [`start_keywords`]. The caller marks the row for a save.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_start_keywords(info: *mut CamelMessageInfo, start: Option<Keywords>) {
    let start = start.map(|names| names.iter().map(Box::from).collect());
    // SAFETY: the contract above.
    unsafe { change_rare(info, |rare| rare.start = start) };
}

/// Whether a filing into the folder of this row can wait on a row of a different
/// folder. That is so if the folder had the message already when the user filed it
/// there offline. The mark can be old, because nothing takes it off when the filing
/// lands.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn has_late_filing(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    unsafe { JmapMessageInfo::borrow(info) }
        .and_then(JmapMessageInfo::data)
        .and_then(|data| Some(data.rare.as_ref()?.late))
        .unwrap_or(false)
}

/// Writes the column of [`has_late_filing`]. The caller marks the row for a save.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_late_filing(info: *mut CamelMessageInfo, late: bool) {
    // SAFETY: the contract above.
    unsafe { change_rare(info, |rare| rare.late = late) };
}

/// Whether the server can have no message in the folder of this row. That is so if a
/// queued move out of it took the place of a filing into the folder, or if a move or a
/// removal was sent and got no answer. If the message comes back, or if the row still shows it, the server
/// needs a filing into the folder. The mark can be old, and the filing then changes nothing.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn can_miss(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    unsafe { JmapMessageInfo::borrow(info) }
        .and_then(JmapMessageInfo::data)
        .and_then(|data| Some(data.rare.as_ref()?.can_miss))
        .unwrap_or(false)
}

/// Writes the column of [`can_miss`], and ends an older [`was_undeleted`]. The caller marks
/// the row for a save.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_can_miss(info: *mut CamelMessageInfo, can_miss: bool) {
    let change = |rare: &mut RareColumns| {
        rare.can_miss = can_miss;
        rare.undeleted = false;
    };
    // SAFETY: the contract above.
    unsafe { change_rare(info, change) };
}

/// Whether the user undeleted a row that [`can_miss`] its message. The server then needs a
/// filing into the folder, or the next refresh removes the row.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn was_undeleted(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    unsafe { JmapMessageInfo::borrow(info) }
        .and_then(JmapMessageInfo::data)
        .and_then(|data| Some(data.rare.as_ref()?.undeleted))
        .unwrap_or(false)
}

/// Shows a row that this provider hid, or that the user deleted before a later step. Returns
/// whether the row changed. It is no undelete of the user ([`was_undeleted`]).
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn take_deletion_off(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above. Camel can take the lock of the summary in the call, so this
    // holds no lock of the row.
    unsafe {
        let before = was_undeleted(info);
        let changed = camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, 0) != GFALSE;
        change_rare(info, |rare| rare.undeleted = before);
        changed
    }
}

/// Writes the column of [`was_undeleted`], if the row [`can_miss`] its message.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn note_undeleted(info: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe { change_rare(info, |rare| rare.undeleted = rare.can_miss) };
}

/// Whether the filing into the folder of this row was sent and got no answer, so the
/// server can have the message there. The mark can be old, because nothing takes it off
/// when the filing lands.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn got_no_answer(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    unsafe { JmapMessageInfo::borrow(info) }
        .and_then(JmapMessageInfo::data)
        .and_then(|data| Some(data.rare.as_ref()?.no_answer))
        .unwrap_or(false)
}

/// Writes the column of [`got_no_answer`]. The caller marks the row for a save.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_no_answer(info: *mut CamelMessageInfo, no_answer: bool) {
    // SAFETY: the contract above.
    unsafe { change_rare(info, |rare| rare.no_answer = no_answer) };
}

/// The thread id that the server assigned to `info`, or `None` if this
/// provider has no thread id for the row.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn server_thread_id(info: *mut CamelMessageInfo) -> Option<Id> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    row.data()?.thread.clone()
}

/// Records the thread id of the row: from the listing in [`new_message_info`],
/// or from the stored data or the original row in `load` and `clone`.
///
/// For a row of a different type, the function does nothing. This is the same
/// fallback that [`set_server_keywords`] uses for a row from a summary that is
/// older than this column.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn set_server_thread_id(info: *mut CamelMessageInfo, thread_id: Option<Id>) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(row) = (unsafe { JmapMessageInfo::borrow(info) }) else {
        return;
    };
    if let Some(mut data) = row.data() {
        data.thread = thread_id;
    }
}

/// The `blobId` that the last listing gave for `info`, or `None` if the row
/// has none.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn server_blob_id(info: *mut CamelMessageInfo) -> Option<Id> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    row.data()?.blob.as_deref().map(Id::new)
}

/// Records the `blobId` of the row, and reports whether it changed. `None`
/// keeps the one that the row has.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn set_server_blob_id(info: *mut CamelMessageInfo, blob_id: Option<&Id>) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) };
    let (Some(mut data), Some(id)) = (row.and_then(JmapMessageInfo::data), blob_id) else {
        return false;
    };
    let changed = data.blob.as_deref() != Some(id.as_str());
    if changed {
        data.blob = Some(id.as_str().into());
    }
    changed
}

/// Writes the `blobId` of a later listing into a row that exists.
///
/// The message list does not show it, so a new one is no change to report. The
/// row is only marked for the next save of the summary.
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn renew_blob_id(info: *mut CamelMessageInfo, blob_id: Option<&Id>) {
    // SAFETY: the contract above.
    unsafe {
        if set_server_blob_id(info, blob_id) {
            camel_message_info_set_dirty(info, GTRUE);
        }
    }
}

/// The filing that [`crate::transfer`] could not send while offline, if the
/// row carries one, or `None` if this provider did not build the row or the
/// row has no pending filing.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn pending_filing(info: *mut CamelMessageInfo) -> Option<Filing> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    row.data()?.filing.as_deref().cloned()
}

/// Writes `next` on the row, but only while the row still holds `expected`.
/// It gives back `Err` with the filing the row holds instead.
///
/// [`crate::transfer::replay_filing`] reads a filing, sends it, and writes
/// the answer back. The row is not locked across that request, and another
/// thread can queue a filing on the row in that window. The read and the
/// write here share the lock of the slot, so the caller either replaces the
/// filing it sent or learns which other filing to answer for.
///
/// A row that this provider did not build carries no filing at all. The call
/// then writes nothing and reports `Ok`, the same silence
/// [`set_pending_filing`] keeps for such a row.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn swap_pending_filing(
    info: *mut CamelMessageInfo,
    expected: Option<&Filing>,
    next: Option<Filing>,
) -> Result<(), Option<Filing>> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let data = unsafe { JmapMessageInfo::borrow(info) }.and_then(JmapMessageInfo::data);
    let Some(mut data) = data else {
        return Ok(());
    };
    if data.filing.as_deref() != expected {
        return Err(data.filing.as_deref().cloned());
    }
    let changed = data.filing.as_deref() != next.as_ref();
    data.filing = next.map(Box::new);
    drop(data);
    if changed {
        // SAFETY: the contract above. The lock of the slot is free again.
        unsafe { camel_message_info_set_dirty(info, GTRUE) };
    }
    Ok(())
}

/// Records the filing that a move or copy could not send while offline, or
/// clears it once the filing lands or the row gives up on it.
///
/// The next save of the summary writes only dirty rows. The mark for the server
/// makes a row dirty only if it is new, so a changed filing does it here.
///
/// For a row of a different type, the function does nothing. This is the same
/// fallback that [`set_server_keywords`] uses for a row from a summary that is
/// older than this column.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_pending_filing(info: *mut CamelMessageInfo, filing: Option<Filing>) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(row) = (unsafe { JmapMessageInfo::borrow(info) }) else {
        return;
    };
    let changed = row.data().is_some_and(|mut data| {
        let changed = data.filing.as_deref() != filing.as_ref();
        data.filing = filing.map(Box::new);
        changed
    });
    if changed {
        // SAFETY: the contract above. The lock of the slot is free again.
        unsafe { camel_message_info_set_dirty(info, GTRUE) };
    }
}

/// Drops the queued filing of a row, if it has one, and shows the row again if
/// the filing is a move. Returns whether there was a filing.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn drop_pending_filing(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above.
    unsafe {
        let Some(filing) = pending_filing(info) else {
            return false;
        };
        set_pending_filing(info, None);
        if filing.out_of_mailbox().is_some() {
            take_deletion_off(info);
        }
        camel_message_info_set_dirty(info, GTRUE);
        true
    }
}

/// Whether the row holds a removal that [`crate::expunge`] could not send.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn removal_requested(info: *mut CamelMessageInfo) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) };
    row.and_then(JmapMessageInfo::data)
        .is_some_and(|data| data.removal.is_some())
}

/// The `Email` state that the waiting removal is about. The user did not see
/// a later change of another client. `None` for a request of an older version,
/// or of a folder with no state.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn removal_state(info: *mut CamelMessageInfo) -> Option<State> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) };
    row.and_then(JmapMessageInfo::data)?
        .removal
        .as_ref()?
        .state
        .clone()
}

/// Records that the user asked for the removal of a row that is marked
/// deleted, with the state for [`removal_state`]. Returns whether the row
/// holds a new request. An earlier request keeps its state.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn request_removal(info: *mut CamelMessageInfo, state: Option<State>) -> bool {
    // SAFETY: the contract above. The lock is recursive. It stops an undelete
    // between the read of the mark and the write of the request.
    unsafe {
        camel_message_info_property_lock(info);
        let deleted = camel_message_info_get_flags(info) & CAMEL_MESSAGE_DELETED != 0;
        let new = deleted && !removal_requested(info) && set_removal(info, Some(Removal { state }));
        camel_message_info_property_unlock(info);
        if new {
            camel_message_info_set_dirty(info, GTRUE);
        }
        new
    }
}

/// Writes the state for [`removal_state`], if the row still holds a request.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
pub(crate) unsafe fn move_removal_state(info: *mut CamelMessageInfo, state: State) {
    // SAFETY: the contract above. The locks stop an undelete between the question and the
    // write.
    unsafe {
        with_summary_and_row(info, || {
            if removal_requested(info) {
                set_removal(info, Some(Removal { state: Some(state) }));
                camel_message_info_set_dirty(info, GTRUE);
            }
        });
    }
}

/// Writes the removal columns. Returns `false` for a row of a different type.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn set_removal(info: *mut CamelMessageInfo, removal: Option<Removal>) -> bool {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) };
    row.and_then(JmapMessageInfo::data)
        .map(|mut data| data.removal = removal.map(Box::new))
        .is_some()
}

/// The mailbox that a message in a Junk folder came from, if this provider
/// knows it.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn junk_origin(info: *mut CamelMessageInfo) -> Option<Id> {
    // SAFETY: the contract above.
    unsafe { JmapMessageInfo::borrow(info) }?
        .data()?
        .rare
        .as_deref()?
        .origin
        .clone()
}

/// Records the mailbox that a message in a Junk folder came from.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_junk_origin(info: *mut CamelMessageInfo, origin: Option<Id>) {
    // SAFETY: the contract above.
    unsafe { change_rare(info, |junk| junk.origin = origin) };
}

/// The junk click that waits on the row.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn junk_click(info: *mut CamelMessageInfo) -> Option<JunkClick> {
    // SAFETY: the contract above.
    unsafe { JmapMessageInfo::borrow(info) }?
        .data()?
        .rare
        .as_deref()?
        .click
}

/// Records a junk click, or settles it. Tells whether the value is new.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_junk_click(info: *mut CamelMessageInfo, click: Option<JunkClick>) -> bool {
    // SAFETY: the contract above.
    unsafe { change_rare(info, |junk| std::mem::replace(&mut junk.click, click)) }
        .is_some_and(|before| before != click)
}

/// Settles the `sent` click. A different click during the request stays.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn settle_junk_click(info: *mut CamelMessageInfo, sent: Option<JunkClick>) {
    // SAFETY: the contract above.
    unsafe {
        change_rare(info, |junk| {
            junk.click = junk.click.filter(|now| Some(*now) != sent)
        })
    };
}

/// Changes the rare columns of a row, and frees them when they are empty.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
unsafe fn change_rare<T>(
    info: *mut CamelMessageInfo,
    change: impl FnOnce(&mut RareColumns) -> T,
) -> Option<T> {
    // SAFETY: the contract above.
    let mut data = unsafe { JmapMessageInfo::borrow(info) }?.data()?;
    let mut rare = data
        .rare
        .take()
        .map_or_else(RareColumns::default, |rare| *rare);
    let answer = change(&mut rare);
    data.rare = (rare != RareColumns::default()).then(|| Box::new(rare));
    Some(answer)
}

/// The append that [`crate::append`] could not send while offline, if the
/// row carries one, or `None` if this provider did not build the row or the
/// row has no pending append.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub unsafe fn pending_append(info: *mut CamelMessageInfo) -> Option<PendingAppend> {
    // SAFETY: the contract above, and `borrow` checks the type.
    let row = unsafe { JmapMessageInfo::borrow(info) }?;
    row.data()?.append.as_deref().cloned()
}

/// Records the append that a message could not send while offline, or clears
/// it once the append lands or the row gives up on it.
///
/// For a row of a different type, the function does nothing. This is the same
/// fallback that [`set_server_keywords`] uses for a row from a summary that is
/// older than this column.
///
/// # Safety
///
/// `info` must be NULL or point at a live `CamelMessageInfo`.
pub(crate) unsafe fn set_pending_append(
    info: *mut CamelMessageInfo,
    append: Option<PendingAppend>,
) {
    // SAFETY: the contract above, and `borrow` checks the type.
    let Some(row) = (unsafe { JmapMessageInfo::borrow(info) }) else {
        return;
    };
    if let Some(mut data) = row.data() {
        data.append = append.map(Box::new);
    }
}

/// Builds the local row for a message [`crate::append`] could not upload
/// while offline, from the message's own headers, and marks it pending for
/// `mailbox`.
///
/// Camel's own `camel_folder_summary_info_new_from_message` reads the columns
/// the headers answer (subject, addresses, the sent date). This function
/// writes the two columns the message itself cannot answer, the same two
/// [`update_message_info`] writes from a listing: the flags and labels of the
/// row [`crate::append`]'s caller passed, and the arrival date it carries.
/// The uid is [`synthetic_uid`]'s own, standing in for the id `Email/import`
/// has not given the message yet.
///
/// Returns NULL if Camel could not build a row at all (an invalid summary or
/// message; see the wrapped function).
///
/// # Safety
///
/// `summary` must be live, and `message` a live `CamelMimeMessage`.
pub(crate) unsafe fn new_pending_append_row(
    summary: *mut CamelFolderSummary,
    message: *mut CamelMimeMessage,
    uid: &str,
    keywords: &Keywords,
    received_at: Option<i64>,
    mailbox: Id,
) -> *mut CamelMessageInfo {
    // SAFETY: the contract above.
    let info = unsafe { camel_folder_summary_info_new_from_message(summary, message) };
    if info.is_null() {
        return info;
    }
    let (flags, tags) = keywords.split();
    // SAFETY: `info` is the row built above, which this function owns until
    // it returns it. Every setter below needs only a live row.
    unsafe {
        without_queueing(info, || {
            camel_message_info_set_uid(info, c_string(uid).as_ptr());
            camel_message_info_set_flags(info, FLAGS_FROM_JMAP, flags_word(&flags));
            set_user_flags(info, &tags);
            camel_message_info_set_date_received(info, received_at.unwrap_or(0));
        });
        set_pending_append(info, Some(PendingAppend::into_mailbox(mailbox)));
    }
    info
}

/// `CamelMessageInfoClass.save`: appends our columns to the stored data
/// of the row.
///
/// The keyword count comes first, then the names, because [`load`] reads this
/// format. The function writes each name with `camel_util_bdata_put_string`
/// and does not join them. `bdata` is one string for the full class chain, and
/// a keyword can contain a space, a digit or a dash. The length-prefixed Camel
/// encoding prevents a keyword from coming back as two.
///
/// # Safety
///
/// Camel calls this with a live row of this type, a record to fill and the
/// string that the chain builds.
unsafe extern "C" fn save(
    info: *const CamelMessageInfo,
    record: *mut CamelSummaryMessageRecord,
    bdata: *mut GString,
) -> gboolean {
    guard_row("save", info.cast_mut(), GFALSE, || {
        // SAFETY: a chain-up to the save of the parent, on an instance of a
        // type derived from it, with the unchanged arguments from Camel.
        let chained = unsafe { parent_class() }
            .and_then(|class| class.save)
            .map_or(GFALSE, |save| unsafe { save(info, record, bdata) });
        if chained == GFALSE {
            return GFALSE;
        }

        // SAFETY: `info` is a row of this type, so the set is there. `bdata`
        // is the live GString that Camel builds. Each name is NUL-terminated,
        // and the call copies it.
        unsafe {
            let keywords = server_keywords(info.cast_mut()).unwrap_or_default();
            camel_util_bdata_put_number(bdata, keywords.len() as i64);
            for name in keywords.iter() {
                camel_util_bdata_put_string(bdata, c_string(name).as_ptr());
            }
        }

        // SAFETY: `info` is a row of this type, so the field is there. `bdata`
        // is the same live GString that has the keywords.
        unsafe {
            match server_thread_id(info.cast_mut()) {
                Some(id) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(bdata, c_string(id.as_str()).as_ptr());
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // SAFETY: `info` is a row of this type, so the field is there. One
        // read of the slot: a second, separate read here could race a
        // concurrent `set_pending_filing` and pair this filing's own column
        // with a later filing's copy-source column.
        let filing = unsafe { pending_filing(info.cast_mut()) };

        // SAFETY: `info` is a row of this type, so the field is there.
        // `bdata` is the same live GString that has the keywords and the
        // thread id. A presence flag, the destination mailbox id, then a
        // second presence flag and the source mailbox id, present only for
        // a move (`Filing::out_of_mailbox`), then a third presence flag and
        // the owner account id, present only alongside the source mailbox
        // id and only for a shared account (`Filing::origin_owner`).
        // [`read_pending_filing`] reads this back in the same order.
        unsafe {
            match &filing {
                Some(filing) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(
                        bdata,
                        c_string(filing.into_mailbox().as_str()).as_ptr(),
                    );
                    match filing.out_of_mailbox() {
                        Some(out_of) => {
                            camel_util_bdata_put_number(bdata, 1);
                            camel_util_bdata_put_string(bdata, c_string(out_of.as_str()).as_ptr());
                            match filing.origin_owner() {
                                Some(owner) => {
                                    camel_util_bdata_put_number(bdata, 1);
                                    camel_util_bdata_put_string(
                                        bdata,
                                        c_string(owner.as_str()).as_ptr(),
                                    );
                                }
                                None => camel_util_bdata_put_number(bdata, 0),
                            }
                        }
                        None => camel_util_bdata_put_number(bdata, 0),
                    }
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // SAFETY: `info` is a row of this type, so the field is there.
        // `bdata` is the same live GString that has the three columns above.
        // A presence flag and the destination mailbox id, present only for a
        // pending append. [`read_pending_append`] reads this back in the
        // same order.
        unsafe {
            match pending_append(info.cast_mut()) {
                Some(append) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(
                        bdata,
                        c_string(append.mailbox().as_str()).as_ptr(),
                    );
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // SAFETY: `info` is a row of this type, so the field is there.
        // `bdata` is the same live GString that has the four columns above.
        // A presence flag and the source mailbox id, present only for a
        // pending filing that is a copy with a known source, then a second
        // presence flag and the owner account id, present only alongside
        // the source mailbox id and only for a shared account
        // (`Filing::origin_owner`). [`read_pending_copy_source`] reads this
        // back in the same order.
        unsafe {
            match filing
                .as_ref()
                .and_then(|filing| filing.copy_source().map(|source| (source, filing)))
            {
                Some((source, filing)) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(bdata, c_string(source.as_str()).as_ptr());
                    match filing.origin_owner() {
                        Some(owner) => {
                            camel_util_bdata_put_number(bdata, 1);
                            camel_util_bdata_put_string(bdata, c_string(owner.as_str()).as_ptr());
                        }
                        None => camel_util_bdata_put_number(bdata, 0),
                    }
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // SAFETY: `bdata` is the same live GString that has the five columns
        // above. The account of the destination, for a pending filing into a
        // different account: 0 for none, 1 for the own account of the store,
        // 2 and the account id for a shared account.
        // [`read_pending_other_account`] reads this back.
        unsafe {
            match filing.as_ref().and_then(Filing::other_account) {
                None => camel_util_bdata_put_number(bdata, OTHER_ACCOUNT_NONE),
                Some(OtherAccount::Own) => camel_util_bdata_put_number(bdata, OTHER_ACCOUNT_OWN),
                Some(OtherAccount::Shared(id)) => {
                    camel_util_bdata_put_number(bdata, OTHER_ACCOUNT_SHARED);
                    camel_util_bdata_put_string(bdata, c_string(id.as_str()).as_ptr());
                }
            }
        }

        // SAFETY: as above. A presence flag and the blob id.
        unsafe {
            match server_blob_id(info.cast_mut()) {
                Some(id) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(bdata, c_string(id.as_str()).as_ptr());
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // SAFETY: as above. 1 for a removal that waits, 0 for none.
        unsafe {
            let removal = removal_requested(info.cast_mut());
            camel_util_bdata_put_number(bdata, i64::from(removal));
        }

        // SAFETY: `bdata` is the same live GString that has the columns
        // above. An older version does not read past them.
        unsafe {
            match junk_origin(info.cast_mut()) {
                Some(origin) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(bdata, c_string(origin.as_str()).as_ptr());
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
            let click = match junk_click(info.cast_mut()) {
                None => 0,
                Some(JunkClick::Junk) => CLICKED_JUNK,
                Some(JunkClick::NotJunk) => CLICKED_NOT_JUNK,
            };
            camel_util_bdata_put_number(bdata, click);
        }

        // SAFETY: as above. A presence flag and the state of the removal.
        unsafe {
            match removal_state(info.cast_mut()) {
                Some(state) => {
                    camel_util_bdata_put_number(bdata, 1);
                    camel_util_bdata_put_string(bdata, c_string(state.as_str()).as_ptr());
                }
                None => camel_util_bdata_put_number(bdata, 0),
            }
        }

        // The number of keywords plus one, then the names. 0 is a row with no set.
        let put_names = |names: Option<Keywords>| {
            // SAFETY: as above.
            unsafe {
                let count = names.as_ref().map_or(0, |names| names.len() as i64 + 1);
                camel_util_bdata_put_number(bdata, count);
                for name in names.iter().flat_map(Keywords::iter) {
                    camel_util_bdata_put_string(bdata, c_string(name).as_ptr());
                }
            }
        };
        // SAFETY: a live row.
        put_names(unsafe { start_keywords(info.cast_mut()) });

        // SAFETY: as above. One bit for each of the four marks.
        unsafe {
            let late = has_late_filing(info.cast_mut()).then_some(LATE_FILING);
            let can_miss = can_miss(info.cast_mut()).then_some(CAN_MISS);
            let no_answer = got_no_answer(info.cast_mut()).then_some(NO_ANSWER);
            let undeleted = was_undeleted(info.cast_mut()).then_some(UNDELETED);
            let marks = [late, can_miss, no_answer, undeleted].into_iter().flatten();
            camel_util_bdata_put_number(bdata, marks.sum());
        }

        // SAFETY: a live row.
        put_names(unsafe { unsure_keywords(info.cast_mut()) });
        GTRUE
    })
}

/// The values of the first number of the other-account column.
const OTHER_ACCOUNT_NONE: i64 = 0;
const OTHER_ACCOUNT_OWN: i64 = 1;
const OTHER_ACCOUNT_SHARED: i64 = 2;

/// The values of the junk click column.
const CLICKED_JUNK: i64 = 1;
const CLICKED_NOT_JUNK: i64 = 2;

/// The bits of the column of marks: [`has_late_filing`], [`can_miss`], [`got_no_answer`] and
/// [`was_undeleted`].
const LATE_FILING: i64 = 1;
const CAN_MISS: i64 = 2;
const NO_ANSWER: i64 = 4;
const UNDELETED: i64 = 8;

/// `CamelMessageInfoClass.load`: reads our columns back from the stored
/// data.
///
/// If the count goes past the end of the string, the record is truncated or
/// foreign. This is not an error. The reads stop at the first missing name, and
/// the row keeps the keywords that *were* stored. A failure result would drop
/// the full row, with all its other columns, because of one optional column.
///
/// # Safety
///
/// Camel calls this with a live row of this type, its stored record, and the
/// cursor that the chain reads through.
unsafe extern "C" fn load(
    info: *mut CamelMessageInfo,
    record: *const CamelSummaryMessageRecord,
    cursor: *mut *mut gchar,
) -> gboolean {
    guard_row("load", info, GFALSE, || {
        // SAFETY: chain up first. The cursor reads in the order of the write,
        // and the fields of the parent come first.
        let chained = unsafe { parent_class() }
            .and_then(|class| class.load)
            .map_or(GFALSE, |load| unsafe { load(info, record, cursor) });
        if chained == GFALSE {
            return GFALSE;
        }

        // An older version stored the labels as the server spells them.
        //
        // SAFETY: `info` is a live row.
        unsafe {
            let tags = user_tags(info);
            if !tags.is_empty() {
                set_user_flags(info, &tags);
            }
        }

        // SAFETY: the cursor belongs to Camel and points into the `bdata` of
        // the record. `get_string` moves it forward and returns a `g_malloc`ed
        // string, or NULL when no data remains.
        let names = unsafe {
            let count = camel_util_bdata_get_number(cursor, 0);
            read_names(cursor, count)
        };

        // SAFETY: `info` is a row of this type, because of the guard above.
        unsafe { set_server_keywords(info, names) };

        // SAFETY: after the reads above, the cursor is immediately after the
        // keywords column. `save` wrote the thread-id column at that position.
        let thread_id = unsafe {
            let present = camel_util_bdata_get_number(cursor, 0) != 0;
            present
                .then(|| camel_util_bdata_get_string(cursor, ptr::null()))
                .filter(|raw| !raw.is_null())
                .map(|raw| {
                    let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
                    g_free(raw.cast());
                    Id::new(text)
                })
        };
        // SAFETY: `info` is a row of this type, because of the guard above.
        unsafe { set_server_thread_id(info, thread_id) };

        // SAFETY: after the reads above, the cursor is immediately after the
        // keywords and thread-id columns. `save` wrote the pending-filing
        // column at that position.
        let filing = unsafe { read_pending_filing(cursor) };

        // SAFETY: after the reads above, the cursor is immediately after the
        // keywords, thread-id and pending-filing columns. `save` wrote the
        // pending-append column at that position.
        let append = unsafe { read_pending_append(cursor) };
        // SAFETY: `info` is a row of this type, because of the guard above.
        unsafe { set_pending_append(info, append) };

        // SAFETY: after the reads above, the cursor is immediately after the
        // keywords, thread-id, pending-filing and pending-append columns.
        // `save` wrote the pending-copy-source column at that position.
        let copy_source = unsafe { read_pending_copy_source(cursor) };
        let filing = match (filing, copy_source) {
            (Some(filing), Some((source, owner))) if filing.out_of_mailbox().is_none() => Some(
                Filing::copied_from_account(source, owner, filing.into_mailbox().clone()),
            ),
            (filing, _) => filing,
        };
        // SAFETY: after the reads above, the cursor is immediately after the
        // pending-copy-source column. `save` wrote the other-account column
        // at that position.
        let other_account = unsafe { read_pending_other_account(cursor) };
        let filing = match (filing, other_account) {
            (Some(filing), Some(account)) => Some(filing.into_other_account(account)),
            (filing, _) => filing,
        };
        // SAFETY: `info` is a row of this type, because of the guard above.
        unsafe { set_pending_filing(info, filing) };

        // SAFETY: the cursor is after the other-account column, where `save`
        // wrote the blob id. A row from before this column has no data there.
        unsafe { set_server_blob_id(info, read_id_column(cursor).as_ref()) };

        // SAFETY: the cursor is after the blob id. A row from before the
        // removal column has no data there, and 0 is the default.
        let removal = unsafe { camel_util_bdata_get_number(cursor, 0) == 1 };

        // SAFETY: as above. The two junk columns are next, and a row from
        // before them gives `None`.
        unsafe {
            set_junk_origin(info, read_id_column(cursor));
            let click = match camel_util_bdata_get_number(cursor, 0) {
                CLICKED_JUNK => Some(JunkClick::Junk),
                CLICKED_NOT_JUNK => Some(JunkClick::NotJunk),
                _ => None,
            };
            set_junk_click(info, click);
        }

        // SAFETY: as above. The state of the removal is the next column.
        unsafe {
            let state = read_id_column(cursor).map(|state| State::new(state.as_str()));
            set_removal(info, removal.then_some(Removal { state }));
        }

        // SAFETY: as above. The start keywords are the next column.
        unsafe {
            let count = camel_util_bdata_get_number(cursor, 0);
            let start = (count > 0).then(|| read_names(cursor, count - 1));
            set_start_keywords(info, start);
        }

        // SAFETY: as above. The four marks are the next column.
        unsafe {
            let marks = camel_util_bdata_get_number(cursor, 0);
            set_late_filing(info, marks & LATE_FILING != 0);
            set_can_miss(info, marks & CAN_MISS != 0);
            set_no_answer(info, marks & NO_ANSWER != 0);
            if marks & UNDELETED != 0 {
                note_undeleted(info);
            }
        }

        // SAFETY: as above. The unsure keywords are the last column.
        unsafe {
            let count = camel_util_bdata_get_number(cursor, 0);
            set_unsure_keywords(info, read_names(cursor, count - 1));
        }
        GTRUE
    })
}

/// Reads up to `count` keywords, and stops at the end of the data.
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past
/// every column before this one.
unsafe fn read_names(cursor: *mut *mut gchar, count: i64) -> Keywords {
    // SAFETY: the contract above. `get_string` moves the cursor and returns a
    // `g_malloc`ed string, or NULL when no data remains.
    let name = |_| unsafe {
        let name = camel_util_bdata_get_string(cursor, ptr::null());
        if name.is_null() {
            return None;
        }
        let text = CStr::from_ptr(name).to_string_lossy().into_owned();
        g_free(name.cast());
        Some(text)
    };
    (0..count).map_while(name).collect()
}

/// Reads a presence flag and, if set, an id: the shape every optional
/// mailbox or account column after the keywords shares.
///
/// If the record is truncated or older than this column, the presence flag
/// defaults to 0 (`camel_util_bdata_get_number`'s own fallback for a cursor
/// with no data left), so this returns `None`, the same safe degradation
/// [`load`]'s keyword count already relies on.
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past
/// every column before this one.
unsafe fn read_id_column(cursor: *mut *mut gchar) -> Option<Id> {
    // SAFETY: the contract above. `get_string` moves the cursor and returns a
    // `g_malloc`ed string, or NULL when no data remains.
    unsafe {
        if camel_util_bdata_get_number(cursor, 0) == 0 {
            return None;
        }
        let raw = camel_util_bdata_get_string(cursor, ptr::null());
        if raw.is_null() {
            return None;
        }
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        g_free(raw.cast());
        Some(Id::new(text))
    }
}

/// Reads the pending-filing column that [`save`] writes after the thread id:
/// a presence flag, the destination mailbox id, then [`read_id_column`] for
/// the source mailbox id (present only for a move) and, right after it,
/// again for the owner account id (present only alongside the source
/// mailbox id, and only for a shared account).
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past the
/// keyword and thread-id columns.
unsafe fn read_pending_filing(cursor: *mut *mut gchar) -> Option<Filing> {
    // SAFETY: the contract above.
    unsafe {
        if camel_util_bdata_get_number(cursor, 0) == 0 {
            return None;
        }
        let into_raw = camel_util_bdata_get_string(cursor, ptr::null());
        if into_raw.is_null() {
            return None;
        }
        let into = Id::new(CStr::from_ptr(into_raw).to_string_lossy().into_owned());
        g_free(into_raw.cast());

        let out_of = read_id_column(cursor);
        let origin_owner = if out_of.is_some() {
            read_id_column(cursor)
        } else {
            None
        };

        Some(match out_of {
            Some(out_of) => Filing::moved_from_account(out_of, origin_owner, into),
            None => Filing::copied_into(into),
        })
    }
}

/// Reads the other-account column that [`save`] writes. A record from
/// before this column has no data there, and gives `None`.
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past
/// every column before this one.
unsafe fn read_pending_other_account(cursor: *mut *mut gchar) -> Option<OtherAccount> {
    // SAFETY: the contract above. `get_string` moves the cursor and returns a
    // `g_malloc`ed string, or NULL when no data remains.
    unsafe {
        match camel_util_bdata_get_number(cursor, OTHER_ACCOUNT_NONE) {
            OTHER_ACCOUNT_OWN => Some(OtherAccount::Own),
            OTHER_ACCOUNT_SHARED => {
                let raw = camel_util_bdata_get_string(cursor, ptr::null());
                if raw.is_null() {
                    return None;
                }
                let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
                g_free(raw.cast());
                Some(OtherAccount::Shared(Id::new(text)))
            }
            _ => None,
        }
    }
}

/// Reads the pending-append column that [`save`] writes after the
/// pending-filing column: [`read_id_column`] for the destination mailbox id.
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past the
/// keyword, thread-id and pending-filing columns.
unsafe fn read_pending_append(cursor: *mut *mut gchar) -> Option<PendingAppend> {
    // SAFETY: the contract above.
    unsafe { read_id_column(cursor).map(PendingAppend::into_mailbox) }
}

/// Reads the pending-copy-source column that [`save`] writes after the
/// pending-append column: [`read_id_column`] for the source mailbox id,
/// then, if present, again right after it for the owner account id
/// (present only for a shared account).
///
/// # Safety
///
/// `cursor` must be the cursor [`load`] receives, already advanced past the
/// keyword, thread-id, pending-filing and pending-append columns.
unsafe fn read_pending_copy_source(cursor: *mut *mut gchar) -> Option<(Id, Option<Id>)> {
    // SAFETY: the contract above.
    unsafe {
        let source = read_id_column(cursor)?;
        let owner = read_id_column(cursor);
        Some((source, owner))
    }
}

/// `CamelMessageInfoClass.clone`: gives our columns to the copy.
///
/// This function does not select which copies get them. The clone of the parent
/// builds its result from the *summary* of the copy: it is
/// `camel_message_info_new` on that summary. Thus a row cloned into a summary of
/// this provider comes back as this type. A row cloned into no summary comes
/// back as a plain `CamelMessageInfoBase`, and this function does not change it.
/// For this reason, the write uses the checked accessor, not the instance
/// struct. A copy of a different type is in a folder that has no JMAP keywords.
///
/// To override the full clone and force the type, this function must rebuild
/// all columns of the row. That is the work of the parent, and the override
/// would silently not copy a column that Camel adds in the future.
///
/// # Safety
///
/// Camel calls this with a live row of this type.
unsafe extern "C" fn clone(
    info: *const CamelMessageInfo,
    summary: *mut CamelFolderSummary,
) -> *mut CamelMessageInfo {
    guard_row("clone", info.cast_mut(), ptr::null_mut(), || {
        // SAFETY: a chain-up to the clone of the parent with the arguments from
        // Camel. The caller owns the row that it returns.
        let copy = unsafe { parent_class() }
            .and_then(|class| class.clone)
            .map_or(ptr::null_mut(), |clone| unsafe { clone(info, summary) });

        // SAFETY: `copy` is NULL or a live row, and both accessors check the
        // type.
        unsafe {
            copy_server_keywords(info.cast_mut(), copy);
            if let Some(thread_id) = server_thread_id(info.cast_mut()) {
                set_server_thread_id(copy, Some(thread_id));
            }
            if let Some(filing) = pending_filing(info.cast_mut()) {
                set_pending_filing(copy, Some(filing));
            }
            if let Some(append) = pending_append(info.cast_mut()) {
                set_pending_append(copy, Some(append));
            }
            set_server_blob_id(copy, server_blob_id(info.cast_mut()).as_ref());
            if removal_requested(info.cast_mut()) {
                let state = removal_state(info.cast_mut());
                set_removal(copy, Some(Removal { state }));
            }
            set_junk_origin(copy, junk_origin(info.cast_mut()));
            set_start_keywords(copy, start_keywords(info.cast_mut()));
        }
        copy
    })
}

/// `CamelMessageInfoClass.set_flags`: also records a junk click. An undelete
/// takes a waiting removal back, and the row remembers it ([`was_undeleted`]).
///
/// Without that, a message that the user undeletes and deletes again would be
/// destroyed, although a delete alone destroys nothing.
///
/// Evolution sets `CAMEL_MESSAGE_JUNK_LEARN` for a click only. Camel sets all
/// bits at once when it loads or clones a row, which is not a click.
///
/// # Safety
///
/// Camel calls this with a live row of this type, and holds its property lock.
unsafe extern "C" fn set_flags(info: *mut CamelMessageInfo, mask: u32, set: u32) -> gboolean {
    guard_row("set_flags", info, GFALSE, || {
        // SAFETY: a live row. The property lock of Camel is recursive.
        let was_deleted =
            unsafe { camel_message_info_get_flags(info) } & CAMEL_MESSAGE_DELETED != 0;
        // SAFETY: a chain-up with the arguments from Camel.
        let changed = unsafe { parent_class() }
            .and_then(|class| class.set_flags)
            .map_or(GFALSE, |set_flags| unsafe { set_flags(info, mask, set) });
        if mask & !set & CAMEL_MESSAGE_DELETED != 0 {
            // SAFETY: a live row of this type.
            unsafe {
                set_removal(info, None);
                if was_deleted {
                    note_undeleted(info);
                }
            }
        }
        let new = mask & set;
        let click = match new & (CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_NOTJUNK) {
            _ if mask & CAMEL_MESSAGE_FOLDER_FLAGGED != 0 => None,
            _ if new & CAMEL_MESSAGE_JUNK_LEARN == 0 => None,
            CAMEL_MESSAGE_JUNK => Some(JunkClick::Junk),
            CAMEL_MESSAGE_NOTJUNK => Some(JunkClick::NotJunk),
            _ => None,
        };
        // A second click can set the flags that the row has. `TRUE` puts the
        // row on the work list all the same.
        // SAFETY: `info` is a live row.
        let changed = match click.is_some() && unsafe { set_junk_click(info, click) } {
            true => GTRUE,
            false => changed,
        };
        if mask & CAMEL_MESSAGE_FOLDER_FLAGGED == 0 {
            // SAFETY: a live row, and Camel holds its property lock.
            unsafe { queue_with_change(info, changed) };
        }
        changed
    })
}

/// `CamelMessageInfoClass.set_user_flag`: also marks the row as waiting, see
/// [`queue_with_change`].
///
/// # Safety
///
/// Camel calls this with a live row of this type, and holds its property lock.
/// `name` is a live string.
unsafe extern "C" fn set_user_flag(
    info: *mut CamelMessageInfo,
    name: *const gchar,
    state: gboolean,
) -> gboolean {
    guard_row("set_user_flag", info, GFALSE, || {
        // SAFETY: a chain-up with the arguments from Camel.
        unsafe {
            let changed = parent_class()
                .and_then(|class| class.set_user_flag)
                .map_or(GFALSE, |set_user_flag| set_user_flag(info, name, state));
            queue_with_change(info, changed);
            changed
        }
    })
}

/// `CamelMessageInfoClass.take_user_flags`: also marks the row as waiting, see
/// [`queue_with_change`].
///
/// # Safety
///
/// Camel calls this with a live row of this type, and holds its property lock.
/// The parent takes the ownership of `flags`.
unsafe extern "C" fn take_user_flags(
    info: *mut CamelMessageInfo,
    flags: *mut CamelNamedFlags,
) -> gboolean {
    guard_row("take_user_flags", info, GFALSE, || {
        // SAFETY: a chain-up with the arguments from Camel.
        unsafe {
            let changed = parent_class()
                .and_then(|class| class.take_user_flags)
                .map_or(GFALSE, |take_user_flags| take_user_flags(info, flags));
            queue_with_change(info, changed);
            changed
        }
    })
}

/// Marks the row as waiting for the server under the same lock as the change.
///
/// Camel sets this mark itself, but only after it released the lock. A refresh
/// between the two sees a change with no mark, and writes the listing over it.
/// Camel sets no mark while it loads or clones a row, and neither does this.
///
/// # Safety
///
/// `info` must be a live row of this type, and its property lock must be held.
unsafe fn queue_with_change(info: *mut CamelMessageInfo, changed: gboolean) {
    // SAFETY: the contract above. The parent writes the word and tells nobody.
    unsafe {
        if changed == GFALSE || camel_message_info_get_abort_notifications(info) != GFALSE {
            return;
        }
        if let Some(set_flags) = parent_class().and_then(|class| class.set_flags) {
            let mark = CAMEL_MESSAGE_FOLDER_FLAGGED;
            set_flags(info, mark, mark);
        }
    }
}

/// The class that the overrides of this module chain up to.
///
/// This is `g_type_class_peek` of the parent type, not the class of the
/// instance. With a subclass of this type, the class of the instance points
/// back at these same functions, and the recursion overflows the stack. The
/// finalize trampoline in `jmap-backend-core` uses the same rule.
///
/// # Safety
///
/// An instance of this type must exist. This makes sure that the class of its
/// parent is initialised and alive.
unsafe fn parent_class<'a>() -> Option<&'a CamelMessageInfoClass> {
    // SAFETY: the contract above.
    unsafe { subclass::parent_class::<CamelMessageInfoClass>(JmapMessageInfo::parent_type()) }
}

/// Runs one vfunc body, but not on a row of a different type.
///
/// The type check is not a defence against Camel, which dispatches the vfuncs
/// of a class only on instances of that class. The check lets the *bodies*
/// above use the instance struct without a check of their own. The panic guard
/// applies the rule for all `extern "C"` functions in this repository: a Rust
/// panic must never cross into C.
fn guard_row<T>(
    what: &str,
    info: *mut CamelMessageInfo,
    fallback: T,
    body: impl FnOnce() -> T,
) -> T {
    // SAFETY: `info` is the argument that Camel dispatched on, so it is NULL or
    // a live instance.
    if unsafe { JmapMessageInfo::borrow(info) }.is_none() {
        log_critical(&format!(
            "CamelJmapMessageInfo::{what} called on a row of another type"
        ));
        return fallback;
    }
    guard(what, fallback, body)
}

/// The summary row for one message. The caller owns it.
///
/// It is never NULL in practice: `g_object_new` on a concrete type does not
/// fail. But the function returns the pointer as the Camel functions do, not as
/// a reference, because its only caller gives it directly to a summary.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub unsafe fn new_message_info(
    summary: *mut CamelFolderSummary,
    message: &MessageSummary,
) -> *mut CamelMessageInfo {
    // Construct the row directly, not through `camel_message_info_new`. That
    // function reads the type from a *summary*, which this function also takes,
    // for a different reason: `summary` is Camel's own construct-only property
    // (`camel_message_info_new` sets it the same way). Without it, the row's
    // back-pointer to its summary stays NULL forever: Camel has no setter for
    // it after construction, and `camel_folder_summary_add` does not fill it
    // in either. A row with no back-pointer cannot tell its summary about a
    // later flag change: `camel_message_info_update_summary_and_folder` reads
    // the pointer first and does nothing at all when it is NULL, so a flag the
    // user sets afterwards never updates the folder's unread/junk counts and
    // never fires `CamelFolder`'s `changed` signal. The type this module
    // registers ([`crate::summary`]) is always the summary's own type, so
    // passing `summary` here does not change which subclass `g_object_new`
    // builds.
    //
    // SAFETY: a variadic construct call on a registered type, with `summary`
    // live by this function's contract and `"summary"` its real property name.
    let info = unsafe {
        g_object_new(
            message_info_type(),
            c"summary".as_ptr(),
            summary,
            ptr::null::<gchar>(),
        )
    }
    .cast::<CamelMessageInfo>();
    if info.is_null() {
        return info;
    }

    // Each setter below emits a property notification and marks the row as
    // waiting for the server. [`without_queueing`] prevents this, so the full
    // build is inside it, not only the two columns of `update_message_info`.
    // A row from a listing has no change from the user, so it must not go on
    // the work list of the folder. The bit of a new row is clear, so the
    // restore keeps it clear.
    //
    // SAFETY: `info` is a new info that this function owns. Each string is
    // NUL-terminated, and the setter copies it. `take_references` gets the
    // references array and its ownership.
    unsafe {
        without_queueing(info, || {
            camel_message_info_set_uid(info, c_string(message.uid.as_str()).as_ptr());
            // The "changed" result is not meaningful for a new row. The full
            // row is the change, and the caller reports it as an addition.
            let _ = update_message_info(info, message);

            set_string(
                info,
                camel_message_info_set_subject,
                message.subject.as_deref().map(close_bidi).as_deref(),
            );
            set_string(
                info,
                camel_message_info_set_from,
                address_list(&message.from).as_deref(),
            );
            set_string(
                info,
                camel_message_info_set_to,
                address_list(&message.to).as_deref(),
            );
            set_string(
                info,
                camel_message_info_set_cc,
                address_list(&message.cc).as_deref(),
            );
            set_string(
                info,
                camel_message_info_set_preview,
                message.preview.as_deref().map(close_bidi).as_deref(),
            );

            camel_message_info_set_size(info, message.size);
            camel_message_info_set_date_received(info, message.received_at.unwrap_or(0));
            camel_message_info_set_date_sent(info, date_sent(message));

            if let Some(id) = &message.message_id {
                camel_message_info_set_message_id(info, message_id_digest(id));
            }
            let ancestors = references_array(&message.references);
            if !ancestors.is_null() {
                camel_message_info_take_references(info, ancestors);
            }
            set_server_thread_id(info, message.thread_id.clone());
            set_server_blob_id(info, message.blob_id.as_ref());
        });
    }

    info
}

/// The Date column. With no `sentAt`, Camel uses the received date, then the current time.
fn date_sent(message: &MessageSummary) -> i64 {
    message.sent_at.or(message.received_at).unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs() as i64)
    })
}

/// Writes the columns that a later listing of the same message can change.
///
/// All properties of a JMAP `Email` are immutable, except `keywords` and
/// `mailboxIds` (RFC 8621 §4.1). A message never gets a new subject, sender
/// or `Message-ID`. The mailbox is not a column of the row: it is
/// the folder that holds the row. Thus a refresh writes only the flags and the
/// labels. The server can change only these, and [`crate::summary`] rewrites
/// only these for a row that exists. [`new_message_info`] writes all other
/// columns once, and calls this function for these two.
///
/// Returns whether one of the two columns changed. The two Camel setters give
/// this answer: each returns whether it changed the value. The summary uses it
/// to decide whether the row goes into the diff of the refresh. The two setters
/// run as two statements before the `||`, because `||` short-circuits: if the
/// flags change, the labels must still be written.
///
/// The writes are inside `without_queueing`. A listing comes from the server,
/// and the bit that the setters set means the opposite.
///
/// ## The data below the listing
///
/// If the row has a change that is not sent yet, the listing does not replace
/// it (see `outstanding_change`). A refresh timer can fire between the click of
/// the user and the synchronisation. Its listing is from before the click. To
/// write that listing as it is would undo the click on screen. Also, the row
/// would then show the same set that it remembers from the server. The next
/// synchronisation would find no difference, and would never send the change.
/// Thus the function writes the listing with the outstanding change applied
/// again on top.
///
/// In both cases, the remembered set becomes the *listing*, never the set that
/// the row shows. This keeps the two ends of the next difference correct. Thus
/// a change that the server already has does not go again: applied to a
/// listing that has it, it changes nothing, and the diff is empty.
///
/// `attachments` comes from the listing in both cases. It is the only bit of the
/// word that is not a keyword (RFC 8621 §4.1.4 makes the server compute
/// `hasAttachment`), so the keyword set of the replay cannot hold it.
///
/// # Safety
///
/// `info` must be a live message info.
pub unsafe fn update_message_info(info: *mut CamelMessageInfo, message: &MessageSummary) -> bool {
    // SAFETY: the contract above.
    unsafe { update_listed_columns(info, &message.flags, &message.tags) }
}

/// [`update_message_info`] with only the two inputs that it reads: the flags
/// and the labels of the listing.
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn update_listed_columns(
    info: *mut CamelMessageInfo,
    listed_flags: &MessageFlags,
    listed_tags: &[String],
) -> bool {
    let listed = Keywords::new(listed_flags, listed_tags);

    // SAFETY: the caller guarantees the info. The mask keeps the setter away
    // from the bits that this provider does not control. `set_user_flags`
    // gives its flag set to Camel with its ownership. The thaw comes after the
    // unlock, because it takes the lock of the summary.
    unsafe {
        camel_message_info_freeze_notifications(info);
        // A click between the read and the write would be undone.
        camel_message_info_property_lock(info);
        let outstanding = outstanding_change(info);
        let waits = outstanding.is_some();
        let replayed = match outstanding {
            Some((before, after)) => without_removed_labels(
                listed.patched(&KeywordChange::between(&before, &after)),
                &before,
                &after,
            ),
            None => listed.clone(),
        };
        let (mut flags, tags) = replayed.split();
        flags.attachments = listed_flags.attachments;

        let (word, labels) = without_queueing(info, || {
            let word = camel_message_info_set_flags(info, FLAGS_FROM_JMAP, flags_word(&flags));
            let labels = set_user_flags(info, &tags);
            (word, labels)
        });
        // A change of another client is not a later click of the user here. A row
        // that waits for nothing has no click at all.
        if let Some(start) = start_keywords(info) {
            let before = server_keywords(info).unwrap_or_default();
            let start = match waits {
                true => start.patched(&KeywordChange::between(&before, &listed)),
                false => listed.clone(),
            };
            set_start_keywords(info, Some(start));
        }
        // Renew the remembered set too, but do not include it in the result.
        // The message list does not show it, so a listing that only spells a
        // keyword differently is not a change. A keyword that the server
        // really added also changes a flag or a label, and the result
        // includes that change.
        set_server_keywords(info, listed);
        camel_message_info_property_unlock(info);
        camel_message_info_thaw_notifications(info);
        word != GFALSE || labels != GFALSE
    }
}

/// The user change that the row still holds: a listing must keep it, not
/// replace it.
///
/// The two ends are the two columns of the row, which are also the two that
/// [`crate::synchronize`] uses: the keywords of the last listing and the
/// keywords that the row shows now. Thus this is the same patch that the next
/// synchronisation sends, read as a change that is still waiting.
///
/// The result is the two ends of the change, or `None` if Camel does not
/// mark the row as waiting for the server. The bit decides, not the two sets.
/// A row with no waiting change takes the full answer from the server. This is the usual case, and the only
/// way that a row with old data becomes correct again. If the sets differ but
/// the bit is clear, nothing waits to send that difference.
///
/// # Safety
///
/// `info` must be a live message info.
unsafe fn outstanding_change(info: *mut CamelMessageInfo) -> Option<(Keywords, Keywords)> {
    // SAFETY: the contract above. Both accessors read the columns of the row.
    unsafe {
        if camel_message_info_get_folder_flagged(info) == GFALSE {
            return None;
        }
        Some(compared_keywords(info))
    }
}

/// Takes `refused`, a change that the server does not accept, back from what the
/// row shows.
///
/// A change that the user made after `refused` was read stays. The result tells
/// if there is one. The caller sets or clears the mark of the row.
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn undo_refused_change(
    info: *mut CamelMessageInfo,
    refused: &KeywordChange,
) -> bool {
    // SAFETY: the contract above. The mask and the ownership of the flag set are
    // those of `update_listed_columns`.
    unsafe {
        let server = server_keywords(info).unwrap_or_default();
        let newer = KeywordChange::between(&server.patched(refused), &row_keywords(info));
        let (mut flags, tags) = server.patched(&newer).split();
        flags.attachments = message_flags(camel_message_info_get_flags(info)).attachments;
        without_queueing(info, || {
            camel_message_info_set_flags(info, FLAGS_FROM_JMAP, flags_word(&flags));
            set_user_flags(info, &tags);
        });
        !newer.is_empty()
    }
}

/// Runs `change` with the summary of the row locked, and then the row.
///
/// A change that makes the row dirty locks the summary. A save of the folder holds the
/// summary and locks each row, so a change that holds only the row can stop both for good.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
unsafe fn with_summary_and_row(info: *mut CamelMessageInfo, change: impl FnOnce()) {
    // SAFETY: the contract above. Both locks are recursive, and `summary` stays alive until
    // its unlock.
    unsafe {
        let summary = Owned::from_raw(camel_message_info_ref_summary(info));
        if let Some(summary) = &summary {
            camel_folder_summary_lock(summary.as_ptr());
        }
        camel_message_info_property_lock(info);
        change();
        camel_message_info_property_unlock(info);
        if let Some(summary) = &summary {
            camel_folder_summary_unlock(summary.as_ptr());
        }
    }
}

/// Applies `change`, a click on a different row of the message, to what the row
/// shows and to its [`start_keywords`]. The row then waits for the server.
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn take_clicks(info: *mut CamelMessageInfo, change: &KeywordChange) {
    // SAFETY: the contract above. The thaw comes after the unlock, because it
    // notifies the folder. The mask is that of `update_listed_columns`.
    unsafe {
        camel_message_info_freeze_notifications(info);
        with_summary_and_row(info, || {
            let (mut flags, tags) = row_keywords(info).patched(change).split();
            flags.attachments = message_flags(camel_message_info_get_flags(info)).attachments;
            camel_message_info_set_flags(info, FLAGS_FROM_JMAP, flags_word(&flags));
            set_user_flags(info, &tags);
            if let Some(start) = start_keywords(info) {
                set_start_keywords(info, Some(start.patched(change)));
            }
        });
        camel_message_info_thaw_notifications(info);
    }
}

/// Removes a row from the work list of the folder.
///
/// Use it after an unwanted add to the work list. `camel_folder_summary_add`
/// marks each row as waiting for the server. That is correct for its usual
/// caller, which appends a message that the user wrote. It is not correct for
/// [`crate::summary`], which adds rows that the server just sent. A row from a
/// listing has no user change: it did not exist a moment before.
///
/// This is not [`without_queueing`], because the two have different purposes.
/// That function keeps the bit as it was, for a row that existed and possibly
/// waits already. This function sets the bit to "nothing waits".
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn clear_pending_write(info: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe { camel_message_info_set_folder_flagged(info, GFALSE) };
}

/// Writes the columns of a row from a listing, and keeps the position of the
/// row on the work list of the folder unchanged.
///
/// Each Camel column setter sets `FOLDER_FLAGGED` on the row when it changes a
/// value. The bit means "this row must go to the server". That is correct for
/// the usual caller of the setter (a user click on a message), but here the
/// data *comes* from the server. If a listing kept the bit, each row that it
/// wrote would go on the work list that [`crate::synchronize`] walks. A refresh
/// would then send the full mailbox back to the server.
///
/// The function restores the bit, and does not clear it. The difference is
/// important for a row whose flags the user changed just before the refresh.
/// That row still waits for its write. To clear the bit would remove it from the
/// work list and silently lose the change. [`update_message_info`] handles the
/// columns of such a row: it applies the outstanding change on top of the
/// listing. Together, the two functions let a refresh and a synchronisation
/// interleave, and neither undoes the other.
///
/// The function also freezes the notifications during the write, for the same
/// reason as the Camel builders: a column-by-column rewrite would show as many
/// separate changes to one message. The freeze does not make the restore work,
/// because each setter sets the bit when it runs, not on thaw. But the restore
/// must occur before the thaw, so that the folder gets the final state of the
/// row.
///
/// # Safety
///
/// `info` must be a live message info.
unsafe fn without_queueing<T>(info: *mut CamelMessageInfo, write: impl FnOnce() -> T) -> T {
    // SAFETY: the caller guarantees the info. The freeze and the thaw are a
    // matched pair, and the two flag calls read and write the same accessor.
    unsafe {
        camel_message_info_freeze_notifications(info);
        let queued = camel_message_info_get_folder_flagged(info);
        let written = write();
        camel_message_info_set_folder_flagged(info, queued);
        camel_message_info_thaw_notifications(info);
        written
    }
}

/// Replaces the user flags of the row (the Evolution labels) with the labels of
/// the listing.
///
/// The function replaces the full set, not each name, because the keyword set
/// is the full truth about the labels of a message. If the server stops sending
/// a keyword, another client removed it, and only its absence tells Camel. Thus
/// an empty set is correct. The text columns are different: there, the summary
/// database keeps an empty value and an absent value as different things. User
/// flags are one joined string, which cannot show "absent".
///
/// Returns the Camel result: whether the new set is different from the old set.
///
/// # Safety
///
/// `info` must be a live message info.
unsafe fn set_user_flags(info: *mut CamelMessageInfo, tags: &[String]) -> glib_sys::gboolean {
    // SAFETY: this function builds the set and gives it to `take_user_flags`,
    // which consumes it in all cases. Each name is a NUL-terminated string, and
    // the set copies it.
    unsafe {
        let flags = camel_named_flags_new();
        for tag in tags {
            let tag = evolution_tag(tag);
            camel_named_flags_insert(flags, c_string(&encode_camel_label(&tag)).as_ptr());
        }
        camel_message_info_take_user_flags(info, flags)
    }
}

/// Gives the flags and the labels of one row to another row of the message.
///
/// # Safety
///
/// `from` and `to` must be live message infos.
pub(crate) unsafe fn copy_keywords(from: *mut CamelMessageInfo, to: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe {
        let flags = camel_message_info_get_flags(from);
        camel_message_info_set_flags(to, FLAGS_FROM_JMAP, flags);
        set_user_flags(to, &user_tags(from));
    }
}

/// Gives the junk mark of one row, or its absence, to another row of the message.
/// A click on that other row does not count any more.
///
/// # Safety
///
/// `from` and `to` must be live message infos.
pub(crate) unsafe fn copy_junk_mark(from: *mut CamelMessageInfo, to: *mut CamelMessageInfo) {
    let marks = CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_NOTJUNK;
    // SAFETY: the contract above.
    unsafe {
        camel_message_info_set_flags(to, marks, camel_message_info_get_flags(from));
        set_junk_click(to, None);
    }
}

/// Takes the junk mark and the click of the user off the row, and shows the
/// mark that the server has.
///
/// # Safety
///
/// `info` must be a live message info.
pub(crate) unsafe fn undo_junk_mark(info: *mut CamelMessageInfo) {
    let marks = CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_NOTJUNK;
    // SAFETY: the contract above.
    unsafe {
        let (flags, _) = server_keywords(info).unwrap_or_default().split();
        camel_message_info_set_flags(
            info,
            marks | CAMEL_MESSAGE_JUNK_LEARN,
            flags_word(&flags) & marks,
        );
        set_junk_click(info, None);
    }
}

/// Sets one text column, or keeps it unset if the message does not have it.
///
/// The difference is important. Camel writes the summary to a database and
/// reads it back. There, an empty string is a header that was present and
/// blank, not an absent header.
///
/// # Safety
///
/// `info` must be a live message info, and `setter` must be a Camel column
/// setter for it.
unsafe fn set_string(
    info: *mut CamelMessageInfo,
    setter: unsafe extern "C" fn(
        *mut CamelMessageInfo,
        *const glib_sys::gchar,
    ) -> glib_sys::gboolean,
    value: Option<&str>,
) {
    let Some(value) = value else { return };
    // SAFETY: the copy stays alive during the call, and the setter copies the
    // string.
    unsafe { setter(info, c_string(value).as_ptr()) };
}

/// The bits of the flags word that this provider controls.
///
/// This is the mask for `camel_message_info_set_flags`. Thus a refresh keeps
/// all other bits that Camel put in the word. `DELETED` and `FOLDER_FLAGGED`
/// are local marks. If a refresh cleared them because the server did not send
/// them, it would undo a deletion that waits for an expunge.
const FLAGS_FROM_JMAP: CamelMessageFlags = CAMEL_MESSAGE_SEEN
    | CAMEL_MESSAGE_ANSWERED
    | CAMEL_MESSAGE_FLAGGED
    | CAMEL_MESSAGE_DRAFT
    | CAMEL_MESSAGE_FORWARDED
    | CAMEL_MESSAGE_JUNK
    | CAMEL_MESSAGE_NOTJUNK
    | CAMEL_MESSAGE_ATTACHMENTS;

/// The keywords that have a Camel bit, as a flags word.
///
/// One pair for each field of [`MessageFlags`], which is one pair for each bit
/// that the sync layer controls. Camel controls all other bits: `DELETED`
/// because JMAP has no deleted keyword, `SECURE` and `ANSWERED_ALL` because
/// they come from the analysis of a fetched message.
fn flags_word(flags: &MessageFlags) -> CamelMessageFlags {
    let mut word = 0;
    for (set, bit) in [
        (flags.seen, CAMEL_MESSAGE_SEEN),
        (flags.answered, CAMEL_MESSAGE_ANSWERED),
        (flags.flagged, CAMEL_MESSAGE_FLAGGED),
        (flags.draft, CAMEL_MESSAGE_DRAFT),
        (flags.forwarded, CAMEL_MESSAGE_FORWARDED),
        (flags.junk, CAMEL_MESSAGE_JUNK),
        (flags.not_junk, CAMEL_MESSAGE_NOTJUNK),
        (flags.attachments, CAMEL_MESSAGE_ATTACHMENTS),
    ] {
        if set {
            word |= bit;
        }
    }
    word
}

/// The reverse of [`flags_word`]: the keywords with a Camel bit that this word
/// sets.
///
/// The list of pairs is a second copy of the list in `flags_word`. Keep the two
/// lists identical, so that each function is the inverse of the other. A bit
/// in only one list is a flag that the folder writes to the server and never
/// reads back, or the opposite.
fn message_flags(word: CamelMessageFlags) -> MessageFlags {
    let mut flags = MessageFlags::default();
    for (field, bit) in [
        (&mut flags.seen, CAMEL_MESSAGE_SEEN),
        (&mut flags.answered, CAMEL_MESSAGE_ANSWERED),
        (&mut flags.flagged, CAMEL_MESSAGE_FLAGGED),
        (&mut flags.draft, CAMEL_MESSAGE_DRAFT),
        (&mut flags.forwarded, CAMEL_MESSAGE_FORWARDED),
        (&mut flags.junk, CAMEL_MESSAGE_JUNK),
        (&mut flags.not_junk, CAMEL_MESSAGE_NOTJUNK),
        (&mut flags.attachments, CAMEL_MESSAGE_ATTACHMENTS),
    ] {
        *field = word & bit != 0;
    }
    flags
}

/// True if `c` is an explicit Unicode bidirectional control: an embedding,
/// an override or an isolate.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// True if `text` carries an explicit Unicode bidirectional control: an
/// embedding, an override or an isolate.
fn has_bidi_control(text: &str) -> bool {
    text.chars().any(is_bidi_control)
}

/// `text` with each direction control closed at its end, so an override in it
/// cannot reach the text that the message list shows after it.
///
/// This adds nothing at the start: a search for the start of a subject, and
/// Camel's threading by subject, compare the first characters.
fn close_bidi(text: &str) -> Cow<'_, str> {
    const PDF: char = '\u{202c}';
    const PDI: char = '\u{2069}';
    if !text.contains(['\u{202a}', '\u{202b}', PDF, '\u{202d}', '\u{202e}'])
        && !text.contains(['\u{2066}', '\u{2067}', '\u{2068}', PDI])
    {
        return Cow::Borrowed(text);
    }
    let mut closed = String::with_capacity(text.len() + PDI.len_utf8());
    // The control that closes each open level.
    let mut open = Vec::new();
    let mut isolates = 0_usize;
    for c in text.chars() {
        match c {
            '\u{202a}' | '\u{202b}' | '\u{202d}' | '\u{202e}' => open.push(PDF),
            '\u{2066}'..='\u{2068}' => {
                open.push(PDI);
                isolates += 1;
            }
            PDF if open.last() == Some(&PDF) => {
                open.pop();
            }
            PDI if isolates > 0 => {
                // It also closes the embeddings inside the isolate (UAX 9, X6a).
                while open.pop() == Some(PDF) {}
                isolates -= 1;
            }
            // It closes nothing here, but it could close a level of the caller.
            PDF | PDI => continue,
            _ => {}
        }
        closed.push(c);
    }
    closed.extend(open.iter().rev());
    Cow::Owned(closed)
}

/// A keyword, with a space, `%`, NUL, CR, LF or a bidi control character
/// percent-encoded so it survives Camel's own `labels` summary database
/// column unchanged, and never reaches it raw.
///
/// `message_info_save`/`message_info_load` (`camel-message-info.c`) join the
/// column's names with one literal space and split back on the same
/// character, so an unescaped space in a keyword reads back as two keywords.
/// Escaping `%` first keeps the encoding reversible; escaping NUL, CR and LF
/// here also keeps them out of the string before `c_string` would otherwise
/// replace them with U+FFFD, a second, unrelated loss the same column had.
/// A bidi control (see [`is_bidi_control`]) is escaped for a third reason:
/// Evolution's message list shows a user flag as a label next to the other
/// columns in the same row, so an unpaired override in a keyword could
/// otherwise change their reading direction, the same risk [`close_bidi`]
/// closes for the subject and preview columns. Closing the override instead
/// of escaping it is not safe here: [`decode_camel_label`] must give back the
/// exact original keyword for the diff this crate sends to the server, and
/// the closing marks would become part of that keyword.
/// [`decode_camel_label`] reverses this.
fn encode_camel_label(tag: &str) -> Cow<'_, str> {
    if !tag.contains([' ', '%', '\0', '\r', '\n']) && !has_bidi_control(tag) {
        return Cow::Borrowed(tag);
    }
    let mut encoded = String::with_capacity(tag.len());
    for c in tag.chars() {
        match c {
            ' ' => encoded.push_str("%20"),
            '%' => encoded.push_str("%25"),
            '\0' => encoded.push_str("%00"),
            '\r' => encoded.push_str("%0D"),
            '\n' => encoded.push_str("%0A"),
            c if is_bidi_control(c) => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).as_bytes() {
                    encoded.push_str(&format!("%{byte:02X}"));
                }
            }
            _ => encoded.push(c),
        }
    }
    Cow::Owned(encoded)
}

/// Reverses [`encode_camel_label`].
///
/// A `%` not followed by two hex digits is foreign, not this crate's own
/// encoding (an older row, or a label another tool wrote); it is kept
/// verbatim rather than treated as a decode error, so a row this function
/// does not fully recognise still comes back whole.
///
/// This works a byte at a time, not a char at a time: [`encode_camel_label`]
/// escapes a bidi control one UTF-8 byte per `%XX`, so a multi-byte
/// character comes back as several consecutive escapes that only decode to
/// the right character once every one of its bytes is collected.
fn decode_camel_label(tag: &str) -> Cow<'_, str> {
    if !tag.contains('%') {
        return Cow::Borrowed(tag);
    }
    let bytes = tag.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = tag
                .get(index + 1..index + 3)
                .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()));
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                decoded.push(byte);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    Cow::Owned(String::from_utf8_lossy(&decoded).into_owned())
}

/// An addr-spec, with any `<`, `>`, `,` or bidi control replaced.
///
/// `camel_internet_address_format_address` quotes a display name that
/// contains one of these characters, but always inserts the addr-spec raw
/// into `<%s>` with no quoting at all. A hostile server's address containing
/// one of them would close the angle bracket early and open a second,
/// forged address in the same From/To/Cc summary cell that filters and
/// vfolders read. A bidi control would show the address in another order.
/// U+FFFD keeps the entry visibly broken and single, the same treatment
/// `c_string` gives a NUL, CR or LF.
fn safe_addr_spec(email: &str) -> Cow<'_, str> {
    let forbidden = |c: char| matches!(c, '<' | '>' | ',') || is_bidi_control(c);
    if email.contains(forbidden) {
        Cow::Owned(email.replace(forbidden, "\u{fffd}"))
    } else {
        Cow::Borrowed(email)
    }
}

/// One address header, as the single string that the Camel summary keeps.
///
/// The function uses `CamelInternetAddress` and does not join the parts here.
/// A display name can contain a comma, a quote or a backslash. RFC 5322 gives
/// the quoting rules for these, and Camel already implements them. `None` for a
/// header that the message does not have. This is different from a header that
/// Camel keeps as empty.
fn address_list(addresses: &[EmailAddress]) -> Option<String> {
    if addresses.is_empty() {
        return None;
    }

    // SAFETY: this scope constructs and fills the address object, and releases
    // it when `address` drops at the end. Nothing else gets the object. Each
    // string is NUL-terminated and copied. `camel_address_format` returns a
    // `g_malloc`ed string that this function frees.
    unsafe {
        let address = Owned::from_raw(camel_internet_address_new())?;
        for entry in addresses {
            let name = entry
                .name
                .as_deref()
                .map(|name| c_string(&close_bidi(name)));
            let email = c_string(&safe_addr_spec(&entry.email));
            camel_internet_address_add(
                address.as_ptr(),
                name.as_ref().map_or(ptr::null(), |name| name.as_ptr()),
                email.as_ptr(),
            );
        }

        let formatted = camel_address_format(address.as_ptr().cast::<CamelAddress>());
        if formatted.is_null() {
            return None;
        }
        let text = CStr::from_ptr(formatted).to_string_lossy().into_owned();
        g_free(formatted.cast());
        Some(text)
    }
}

/// The 64 bits that Camel keeps in place of a `Message-ID`.
///
/// `CamelSummaryMessageID` is a union of a `guint64` and eight bytes. Camel
/// fills the bytes from the start of an MD5 of the header value without the
/// angle brackets. The JMAP `messageId` property is exactly that value. Thus
/// the union read as an integer is a native-endian load of those eight bytes,
/// which is what `from_ne_bytes` does.
///
/// MD5 is not a security decision here, and this module does not select it.
/// All Camel summaries on disk use this digest, and this value is compared only
/// with other values of the same kind.
fn message_id_digest(message_id: &str) -> u64 {
    let mut digest = [0u8; 16];
    let mut length = digest.len();

    // SAFETY: this block creates, updates and frees the checksum. The buffer
    // belongs to this function and `length` is its true size, as
    // `g_checksum_get_digest` requires (it refuses a buffer too small for the
    // algorithm and writes no digest).
    unsafe {
        let checksum = g_checksum_new(G_CHECKSUM_MD5);
        g_checksum_update(checksum, message_id.as_ptr(), message_id.len() as isize);
        g_checksum_get_digest(checksum, digest.as_mut_ptr(), &mut length);
        g_checksum_free(checksum);
    }

    let (head, _) = digest.split_at(size_of::<u64>());
    u64::from_ne_bytes(
        head.try_into()
            .expect("eight bytes of a sixteen-byte digest"),
    )
}

/// The ancestors, as the `GArray` of digests that the Camel threader uses. NULL
/// for a message with no ancestors, because the threader walks an empty array
/// for no result at each rebuild.
///
/// The function reverses the order. `references` comes oldest first, with the
/// `In-Reply-To` parent last, as in the headers. The Camel builder keeps the
/// chain nearest ancestor first. Its threader starts at the front and takes the
/// first ancestor that the folder has. In header order, each reply in a long
/// thread would attach to the root of the conversation, not to its parent.
///
/// The caller gets the array and its ownership, for `take_references`.
fn references_array(references: &[String]) -> *mut GArray {
    if references.is_empty() {
        return ptr::null_mut();
    }

    // SAFETY: this block allocates the array with `guint64` elements, as the
    // documentation of `camel_message_info_take_references` specifies. Each
    // append copies eight bytes from a local.
    unsafe {
        let array = g_array_sized_new(
            GFALSE,
            GFALSE,
            size_of::<u64>() as u32,
            references.len() as u32,
        );
        for reference in references.iter().rev() {
            let digest = message_id_digest(reference);
            g_array_append_vals(array, ptr::from_ref(&digest).cast(), 1);
        }
        array
    }
}

/// The pending-filing column, which `tests/message_info.rs` cannot exercise
/// from outside the crate: unlike the keyword and thread-id columns, nothing
/// public builds a row that already carries one (only [`crate::transfer`]'s
/// own, crate-private [`set_pending_filing`] does). These tests call it
/// directly instead, the way [`crate::transfer`] does.
#[cfg(test)]
mod pending_filing_tests {
    use eds_sys::compat::CamelSummaryMessageRecord;
    use eds_sys::{
        camel_message_info_get_dirty, camel_message_info_get_uid, camel_message_info_load,
        camel_message_info_save,
    };
    use glib_sys::{g_free, g_string_free, g_string_new};
    use gobject_sys::g_object_unref;
    use jmap_mail_sync::MessageFlags;

    use super::*;

    fn row(uid: &str) -> MessageSummary {
        MessageSummary {
            uid: Id::new(uid),
            blob_id: None,
            thread_id: None,
            flags: MessageFlags::default(),
            tags: Vec::new(),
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

    /// A row this crate built always has the slot, so `None` here means no
    /// filing is pending, not "this provider did not build the row" (the
    /// fallback [`pending_filing`]'s own doc names for a foreign row).
    #[test]
    fn a_fresh_row_has_no_pending_filing() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0100")) };
        assert!(!info.is_null());

        // SAFETY: `info` is a live message info this test owns.
        unsafe {
            assert!(pending_filing(info).is_none());
            g_object_unref(info.cast());
        }
    }

    /// What [`set_pending_filing`] stores is exactly what [`pending_filing`]
    /// reads back, with no trip through the summary database.
    #[test]
    fn a_pending_filing_set_on_a_row_is_read_back() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0101")) };
        assert!(!info.is_null());
        let filing = Filing::moved(Id::new("M1"), Id::new("M2"));

        // SAFETY: `info` is a live message info this test owns.
        unsafe {
            set_pending_filing(info, Some(filing.clone()));
            assert_eq!(pending_filing(info), Some(filing));
            g_object_unref(info.cast());
        }
    }

    /// A row with no waiting change takes the listing. What it showed before is then
    /// no click of the user, so its start follows the listing too.
    #[test]
    fn a_listing_on_a_row_that_waits_for_nothing_leaves_no_later_click() {
        let message = row("Em0050");
        // SAFETY: NULL is a valid summary for a row that no folder holds, and the
        // test owns the one reference to it.
        unsafe {
            let info = new_message_info(ptr::null_mut(), &message);
            set_start_keywords(info, Some(row_keywords(info)));
            let seen: Keywords = ["$seen".to_owned()].into_iter().collect();
            take_clicks(info, &KeywordChange::between(&Keywords::default(), &seen));
            assert_eq!(start_keywords(info), Some(seen));
            clear_pending_write(info);

            update_message_info(info, &message);

            assert_eq!(start_keywords(info), Some(row_keywords(info)));
            gobject_sys::g_object_unref(info.cast());
        }
    }

    /// The next save of the summary skips a row that is not dirty. A row can
    /// have the mark for the server from before, so only the filing tells.
    #[test]
    fn a_changed_filing_makes_the_row_dirty() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0103")) };
        assert!(!info.is_null());
        let filing = Filing::moved(Id::new("M1"), Id::new("M2"));
        let steps = [
            (None, Some(filing.clone()), true),
            (Some(filing.clone()), Some(filing.clone()), false),
            (Some(filing), None, true),
        ];
        for swaps in [false, true] {
            for (before, after, dirty) in steps.clone() {
                // SAFETY: `info` is a live message info this test owns.
                let marked = unsafe {
                    camel_message_info_set_dirty(info, GFALSE);
                    match swaps {
                        true => {
                            let swapped = swap_pending_filing(info, before.as_ref(), after);
                            assert_eq!(swapped, Ok(()));
                        }
                        false => set_pending_filing(info, after),
                    }
                    camel_message_info_get_dirty(info) != GFALSE
                };
                assert_eq!(marked, dirty, "swaps: {swaps}, before: {before:?}");
            }
        }
        // SAFETY: the reference of this test.
        unsafe { g_object_unref(info.cast()) };
    }

    /// A move survives the same round trip through the summary database as
    /// the keywords and thread-id columns, through the same `save` and
    /// `load` entry points.
    #[test]
    fn a_pending_move_survives_a_trip_through_the_summary_database() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0102")) };
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("Em0102")) };
        assert!(!info.is_null() && !restored.is_null());
        let filing = Filing::moved(Id::new("Inbox"), Id::new("Archive"));

        // SAFETY: both infos are live and owned here. The record is zeroed,
        // the state Camel hands `save` one in, and every string `save`
        // leaves in it is read back before it goes out of scope.
        unsafe {
            set_pending_filing(info, Some(filing.clone()));

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE,
                "the row would not save"
            );

            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "the row would not load"
            );

            assert_eq!(pending_filing(restored), Some(filing));
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// A waiting removal survives the summary database, and only an undelete
    /// takes it back.
    #[test]
    fn a_waiting_removal_is_stored_until_the_undelete() {
        let set = |info, flags| {
            // SAFETY: `info` is a live message info this test owns.
            unsafe { camel_message_info_set_flags(info, CAMEL_MESSAGE_DELETED, flags) };
        };
        // SAFETY: as the move test above.
        unsafe {
            let info = new_message_info(ptr::null_mut(), &row("Em0110"));
            let restored = new_message_info(ptr::null_mut(), &row("Em0110"));
            let state = Some(State::new("s7"));
            assert!(
                !request_removal(info, state.clone()),
                "the user did not delete this row"
            );
            set(info, CAMEL_MESSAGE_DELETED);
            assert!(request_removal(info, state.clone()));
            assert!(
                !request_removal(info, None),
                "the row holds the request already"
            );

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE
            );
            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE
            );
            assert!(removal_requested(restored));
            assert_eq!(removal_state(restored), state);

            set(restored, CAMEL_MESSAGE_DELETED);
            assert!(removal_requested(restored));
            set(restored, 0);
            assert!(!removal_requested(restored));
            set(restored, CAMEL_MESSAGE_DELETED);
            assert!(!removal_requested(restored), "a delete is not a removal");

            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// A copy has no source mailbox, so the second presence flag the move
    /// test above exercises must round-trip as absent, not as a move whose
    /// source happens to be empty.
    #[test]
    fn a_pending_copy_survives_a_trip_through_the_summary_database() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0103")) };
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("Em0103")) };
        assert!(!info.is_null() && !restored.is_null());
        let filing = Filing::copied_into(Id::new("Archive"));

        // SAFETY: as the move test above.
        unsafe {
            set_pending_filing(info, Some(filing.clone()));

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE,
                "the row would not save"
            );

            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "the row would not load"
            );

            assert_eq!(pending_filing(restored), Some(filing));
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// The account of the destination survives the same trip, for a filing
    /// into a shared account and for one into the own account. Without it,
    /// the replay after a restart files into a mailbox of the wrong account.
    #[test]
    fn a_pending_filing_into_a_different_account_survives_a_trip_through_the_summary_database() {
        let filings = [
            Filing::moved(Id::new("M1"), Id::new("M1"))
                .into_other_account(OtherAccount::Shared(Id::new("acct-bob"))),
            Filing::copied_from_account(Id::new("M1"), Some(Id::new("acct-bob")), Id::new("M2"))
                .into_other_account(OtherAccount::Own),
        ];
        for filing in filings {
            // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
            let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0106")) };
            let restored = unsafe { new_message_info(ptr::null_mut(), &row("Em0106")) };
            assert!(!info.is_null() && !restored.is_null());

            // SAFETY: as the move test above.
            unsafe {
                set_pending_filing(info, Some(filing.clone()));

                let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
                let bdata = g_string_new(ptr::null());
                assert_ne!(
                    camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                    GFALSE,
                    "the row would not save"
                );

                record.bdata = (*bdata).str;
                let mut cursor = record.bdata;
                assert_ne!(
                    camel_message_info_load(
                        restored,
                        ptr::addr_of!(record),
                        ptr::addr_of_mut!(cursor)
                    ),
                    GFALSE,
                    "the row would not load"
                );

                assert_eq!(pending_filing(restored), Some(filing));
                free_saved_strings(&mut record);
                g_string_free(bdata, GTRUE);
                g_object_unref(restored.cast());
                g_object_unref(info.cast());
            }
        }
    }

    /// A copy's own source mailbox, the column `crate::transfer::rechain`
    /// needs to rewrite that row once a later move takes the message out of
    /// the copy's destination before the copy lands, survives the same trip.
    #[test]
    fn a_pending_copy_with_a_known_source_survives_a_trip_through_the_summary_database() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0105")) };
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("Em0105")) };
        assert!(!info.is_null() && !restored.is_null());
        let filing = Filing::copied_from(Id::new("Inbox"), Id::new("Archive"));

        // SAFETY: as the move test above.
        unsafe {
            set_pending_filing(info, Some(filing.clone()));

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE,
                "the row would not save"
            );

            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "the row would not load"
            );

            assert_eq!(pending_filing(restored), Some(filing));
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// A move's origin owner (item 192 row R4: the account a shared mailbox
    /// id might collide with one of this store's own) survives the same
    /// trip, so a queued-filing rechain after a restart still opens the
    /// right folder, not the first match of a colliding id.
    #[test]
    fn a_pending_moves_origin_owner_survives_a_trip_through_the_summary_database() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0106")) };
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("Em0106")) };
        assert!(!info.is_null() && !restored.is_null());
        let filing = Filing::moved_from_account(
            Id::new("Inbox"),
            Some(Id::new("agent-shared-owner")),
            Id::new("Archive"),
        );

        // SAFETY: as the move test above.
        unsafe {
            set_pending_filing(info, Some(filing.clone()));

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE,
                "the row would not save"
            );

            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "the row would not load"
            );

            assert_eq!(pending_filing(restored), Some(filing));
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// A row stored before this column existed loads as carrying no pending
    /// filing. This is the same conservative fallback the keywords and
    /// thread-id columns use: `camel_util_bdata_get_number`'s own default
    /// for a cursor with no data left is 0, which this column reads as "no
    /// filing pending".
    #[test]
    fn a_row_stored_without_the_filing_column_loads_as_remembering_none() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("Em0104")) };
        assert!(!info.is_null());

        // SAFETY: a record whose bdata is the empty string, as a summary
        // that wrote no provider data at all leaves behind.
        unsafe {
            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(c"".as_ptr());
            record.uid = camel_message_info_get_uid(info);
            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;

            assert_ne!(
                camel_message_info_load(info, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "a row with no provider data would not load"
            );

            assert!(pending_filing(info).is_none());
            g_string_free(bdata, GTRUE);
            g_object_unref(info.cast());
        }
    }

    /// Frees the strings that `save` puts in the heap fields of `record`, the
    /// same cleanup `tests/message_info.rs` does for its own round trips.
    ///
    /// # Safety
    ///
    /// `record` must come from one `camel_message_info_save` call.
    unsafe fn free_saved_strings(record: &mut CamelSummaryMessageRecord) {
        for field in [
            &mut record.part,
            &mut record.labels,
            &mut record.usertags,
            &mut record.cinfo,
            &mut record.userheaders,
            &mut record.preview,
        ] {
            // SAFETY: `save` allocates each field with GLib, or leaves it NULL.
            unsafe { g_free((*field).cast()) };
            *field = ptr::null_mut();
        }
    }
}

/// The pending-append column, the same shape as [`pending_filing_tests`]
/// above: nothing public builds a row that already carries one (only
/// [`crate::append`]'s own, crate-private [`set_pending_append`] does).
#[cfg(test)]
mod pending_append_tests {
    use eds_sys::compat::CamelSummaryMessageRecord;
    use eds_sys::{camel_message_info_get_uid, camel_message_info_load, camel_message_info_save};
    use glib_sys::{g_free, g_string_free, g_string_new};
    use gobject_sys::g_object_unref;
    use jmap_mail_sync::MessageFlags;

    use super::*;

    pub(super) fn row(uid: &str) -> MessageSummary {
        MessageSummary {
            uid: Id::new(uid),
            blob_id: None,
            thread_id: None,
            flags: MessageFlags::default(),
            tags: Vec::new(),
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

    /// A row this crate built always has the slot, so `None` here means no
    /// append is pending, not "this provider did not build the row" (the
    /// fallback [`pending_append`]'s own doc names for a foreign row).
    #[test]
    fn a_fresh_row_has_no_pending_append() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("jmap-local-0100")) };
        assert!(!info.is_null());

        // SAFETY: `info` is a live message info this test owns.
        unsafe {
            assert!(pending_append(info).is_none());
            g_object_unref(info.cast());
        }
    }

    /// What [`set_pending_append`] stores is exactly what [`pending_append`]
    /// reads back, with no trip through the summary database.
    #[test]
    fn a_pending_append_set_on_a_row_is_read_back() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("jmap-local-0101")) };
        assert!(!info.is_null());
        let append = PendingAppend::into_mailbox(Id::new("Drafts"));

        // SAFETY: `info` is a live message info this test owns.
        unsafe {
            set_pending_append(info, Some(append.clone()));
            assert_eq!(pending_append(info), Some(append));
            g_object_unref(info.cast());
        }
    }

    /// A pending append survives the same round trip through the summary
    /// database as the keywords, thread-id and pending-filing columns,
    /// through the same `save` and `load` entry points.
    #[test]
    fn a_pending_append_survives_a_trip_through_the_summary_database() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("jmap-local-0102")) };
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("jmap-local-0102")) };
        assert!(!info.is_null() && !restored.is_null());
        let append = PendingAppend::into_mailbox(Id::new("Drafts"));

        // SAFETY: both infos are live and owned here. The record is zeroed,
        // the state Camel hands `save` one in, and every string `save`
        // leaves in it is read back before it goes out of scope.
        unsafe {
            set_pending_append(info, Some(append.clone()));

            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE,
                "the row would not save"
            );

            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "the row would not load"
            );

            assert_eq!(pending_append(restored), Some(append));
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
        }
    }

    /// A row stored before this column existed loads as carrying no pending
    /// append. This is the same conservative fallback the other three
    /// columns use: `camel_util_bdata_get_number`'s own default for a cursor
    /// with no data left is 0, which this column reads as "no append
    /// pending".
    #[test]
    fn a_row_stored_without_the_append_column_loads_as_remembering_none() {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("jmap-local-0103")) };
        assert!(!info.is_null());

        // SAFETY: a record whose bdata is the empty string, as a summary
        // that wrote no provider data at all leaves behind.
        unsafe {
            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(c"".as_ptr());
            record.uid = camel_message_info_get_uid(info);
            record.bdata = (*bdata).str;
            let mut cursor = record.bdata;

            assert_ne!(
                camel_message_info_load(info, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE,
                "a row with no provider data would not load"
            );

            assert!(pending_append(info).is_none());
            g_string_free(bdata, GTRUE);
            g_object_unref(info.cast());
        }
    }

    /// The junk columns of a new row that loads what `save` wrote. `cut` takes
    /// the end of the stored columns away.
    fn junk_after_a_save(
        origin: Option<Id>,
        click: Option<JunkClick>,
        cut: &str,
    ) -> (Option<PendingAppend>, Option<Id>, Option<JunkClick>) {
        // SAFETY: NULL is a valid summary; `new_message_info` tolerates it.
        let info = unsafe { new_message_info(ptr::null_mut(), &row("M1")) };
        // SAFETY: as above.
        let restored = unsafe { new_message_info(ptr::null_mut(), &row("M1")) };
        // SAFETY: both infos are live and owned here, and the record is zeroed
        // as Camel does it. Every string of it outlives its use.
        unsafe {
            set_pending_append(info, Some(PendingAppend::into_mailbox(Id::new("Drafts"))));
            set_junk_origin(info, origin);
            set_junk_click(info, click);
            let mut record: CamelSummaryMessageRecord = std::mem::zeroed();
            let bdata = g_string_new(ptr::null());
            assert_ne!(
                camel_message_info_save(info, ptr::addr_of_mut!(record), bdata),
                GFALSE
            );
            let stored = CStr::from_ptr((*bdata).str).to_str().unwrap();
            let stored = c_string(stored.strip_suffix(cut).expect("the last column"));
            record.bdata = stored.as_ptr().cast_mut();
            let mut cursor = record.bdata;
            assert_ne!(
                camel_message_info_load(restored, ptr::addr_of!(record), ptr::addr_of_mut!(cursor)),
                GFALSE
            );
            let loaded = (
                pending_append(restored),
                junk_origin(restored),
                junk_click(restored),
            );
            free_saved_strings(&mut record);
            g_string_free(bdata, GTRUE);
            g_object_unref(restored.cast());
            g_object_unref(info.cast());
            loaded
        }
    }

    #[test]
    fn the_junk_columns_survive_a_trip_through_the_summary_database() {
        for origin in [None, Some(Id::new("Projects"))] {
            for click in [None, Some(JunkClick::Junk), Some(JunkClick::NotJunk)] {
                let (_, loaded, clicked) = junk_after_a_save(origin.clone(), click, "");
                assert_eq!((&loaded, clicked), (&origin, click));
            }
        }
    }

    /// An older version does not write the last two columns.
    #[test]
    fn a_row_stored_without_the_junk_columns_loads_with_its_other_columns() {
        let (append, origin, click) = junk_after_a_save(None, None, " 0 0");
        assert_eq!(append, Some(PendingAppend::into_mailbox(Id::new("Drafts"))));
        assert_eq!((origin, click), (None, None));
    }

    /// Only the flags of the two menu items are a click. A listing, a load and
    /// the spam filter set the same bits in another way.
    #[test]
    fn only_a_click_of_the_user_is_a_junk_click() {
        // SAFETY: NULL is a valid summary, and the row is live until the end.
        unsafe {
            let info = new_message_info(ptr::null_mut(), &row("M1"));
            let learn = CAMEL_MESSAGE_JUNK_LEARN;
            let both = CAMEL_MESSAGE_JUNK | CAMEL_MESSAGE_NOTJUNK;
            camel_message_info_set_flags(info, both, CAMEL_MESSAGE_JUNK);
            assert_eq!(junk_click(info), None);
            camel_message_info_set_flags(info, !0, CAMEL_MESSAGE_JUNK | learn);
            assert_eq!(junk_click(info), None);
            camel_message_info_set_flags(info, both | learn, CAMEL_MESSAGE_NOTJUNK | learn);
            assert_eq!(junk_click(info), Some(JunkClick::NotJunk));
            camel_message_info_set_flags(info, learn, 0);
            assert_eq!(junk_click(info), Some(JunkClick::NotJunk));
            // The flags are the same as after the last click.
            set_junk_click(info, None);
            camel_message_info_set_flags(info, learn, learn);
            set_junk_click(info, None);
            camel_message_info_set_folder_flagged(info, GFALSE);
            camel_message_info_set_flags(info, both | learn, CAMEL_MESSAGE_NOTJUNK | learn);
            assert_eq!(junk_click(info), Some(JunkClick::NotJunk));
            assert_ne!(camel_message_info_get_folder_flagged(info), GFALSE);
            g_object_unref(info.cast());
        }
    }

    /// Two calls never collide: `synthetic_uid`'s own randomness, not a
    /// counter this test could outrun, keeps a restart from reusing one
    /// still-pending append's uid for a different message.
    #[test]
    fn synthetic_uid_is_fresh_and_tagged_each_time() {
        let a = synthetic_uid();
        let b = synthetic_uid();
        assert_ne!(a, b);
        for uid in [&a, &b] {
            assert!(uid.starts_with(SYNTHETIC_UID_PREFIX), "{uid}");
        }
    }

    /// Frees the strings that `save` puts in the heap fields of `record`, the
    /// same cleanup [`pending_filing_tests`]'s own copy does.
    ///
    /// # Safety
    ///
    /// `record` must come from one `camel_message_info_save` call.
    unsafe fn free_saved_strings(record: &mut CamelSummaryMessageRecord) {
        for field in [
            &mut record.part,
            &mut record.labels,
            &mut record.usertags,
            &mut record.cinfo,
            &mut record.userheaders,
            &mut record.preview,
        ] {
            // SAFETY: `save` allocates each field with GLib, or leaves it NULL.
            unsafe { g_free((*field).cast()) };
            *field = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod lock_order_tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use gobject_sys::g_object_unref;

    use super::pending_append_tests::row;
    use super::*;
    use crate::summary::summary_type;

    /// A pointer that a thread of the test uses while the test holds its reference.
    struct Shared<T>(*mut T);

    impl<T> Clone for Shared<T> {
        fn clone(&self) -> Self {
            *self
        }
    }

    impl<T> Copy for Shared<T> {}

    // SAFETY: Camel locks the row and the summary itself, and `is_free_during` joins its threads.
    unsafe impl<T> Send for Shared<T> {}

    impl<T> Shared<T> {
        fn get(self) -> *mut T {
            self.0
        }
    }

    /// Whether another thread gets the lock of the row while `change` waits for the summary.
    ///
    /// A save of the folder holds the summary and then locks each row. If `change` keeps the
    /// row, the two wait for each other for good.
    fn is_free_during(change: impl FnOnce(*mut CamelMessageInfo) + Send) -> bool {
        // SAFETY: the test owns the summary and the row until all threads have ended.
        unsafe {
            let summary = g_object_new(summary_type(), std::ptr::null());
            let summary = Shared(summary.cast::<CamelFolderSummary>());
            let info = Shared(new_message_info(summary.get(), &row("Em0200")));
            set_removal(info.get(), Some(Removal { state: None }));
            camel_message_info_set_dirty(info.get(), GFALSE);

            camel_folder_summary_lock(summary.get());
            let free = thread::scope(|scope| {
                let changes = scope.spawn(move || change(info.get()));
                thread::sleep(Duration::from_millis(300));
                assert!(
                    !changes.is_finished(),
                    "the change does not need the summary"
                );
                let (locked, is_locked) = mpsc::channel();
                scope.spawn(move || {
                    camel_message_info_property_lock(info.get());
                    let _ = locked.send(());
                    camel_message_info_property_unlock(info.get());
                });
                let free = is_locked.recv_timeout(Duration::from_secs(2)).is_ok();
                camel_folder_summary_unlock(summary.get());
                free
            });
            g_object_unref(info.get().cast());
            g_object_unref(summary.get().cast());
            free
        }
    }

    #[test]
    fn a_shared_click_does_not_hold_the_row_while_it_waits_for_the_summary() {
        let seen: Keywords = ["$seen".to_owned()].into_iter().collect();
        let click = KeywordChange::between(&Keywords::default(), &seen);
        // SAFETY: `is_free_during` gives a live row.
        assert!(is_free_during(|info| unsafe { take_clicks(info, &click) }));
    }

    #[test]
    fn a_new_state_of_a_removal_does_not_hold_the_row_while_it_waits_for_the_summary() {
        // SAFETY: `is_free_during` gives a live row.
        assert!(is_free_during(|info| unsafe {
            move_removal_state(info, State::new("s2"))
        }));
    }
}
