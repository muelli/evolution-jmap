// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The cache that keeps a fetched message, so that the next open does not
//! download it again.
//!
//! [`crate::message`] makes mail from a row with two round trips: an
//! `Email/get` for the blob id, then the blob. RFC 8621 §4.1 makes an `Email`
//! immutable, so a second open of the same row always gives the same bytes.
//! Without a cache, the two round trips of each open are waste. Also, a message
//! that the user has read becomes unreadable when the network goes away, in a
//! provider whose store is a `CamelOfflineStore`.
//!
//! Camel's own providers keep these bytes in a `CamelDataCache`: a directory,
//! one subdirectory for each kind of cached data, and one file for each entry,
//! named by a key. IMAPX keeps its message cache in one. This module is the safe
//! wrapper. It has three operations, and all of them are best-effort.
//!
//! ## Best-effort is the contract, not a shortcut
//!
//! No function here gives a failure to the caller as an error, and
//! [`MessageCache::open`] returns `None`, not a `Result`. A cache is an
//! optimisation over a fetch that works. A full disk, a directory that the user
//! made read-only, or an entry that another process removed during a read: with
//! each of these, mail must still open, only slower. An error for them would
//! make a working account into a broken one. Also, no caller can use the error.
//! The caller is a vfunc, and its error out-parameter is for the case where the
//! message cannot be produced at all.
//!
//! ## One cache per folder, one entry per message
//!
//! A JMAP email id identifies a message in the *account*. The same message in
//! two mailboxes has the same id in both, because a JMAP mailbox is more like a
//! label than a directory. Thus the key is the uid alone and the directory is
//! the account's directory. A message in five mailboxes is one file, not five.
//! The folder holds the cache object (see [`crate::folder`]), because the folder
//! knows the cache directory of the store at a well-defined moment.
//!
//! ## A uid becomes a file name
//!
//! RFC 8620 §1.2 limits an id to URL-safe characters. This layer depends on
//! that limit, because `camel_data_cache_add` joins the key onto a path. Without
//! a check, a server that answers `Email/query` with `../../../.config/autostart`
//! can choose where this provider writes. Thus `valid_key` checks each key
//! against the grammar of the RFC, and this module does not cache a key that
//! fails the check.
//!
//! ## An entry is checked against its row
//!
//! One `write_all` writes an entry, and then the stream closes. A write that
//! fails removes the entry. But if the process stops between the write and the
//! removal, a short file stays. Camel's parser reads that file as a *complete*
//! message with a truncated body, because MIME has no length.
//!
//! Thus every operation takes the size that the row of the folder claims. This
//! is the `size` of RFC 8621 §4.1, which the specification defines as the
//! octets of exactly the bytes that the `blobId` references. An entry shorter
//! than that size is not a message. [`load`] removes such an entry and does not
//! serve it. [`store`] does not write one, for the same reason that it does not
//! write an empty one: an entry that the cache does not serve is a syscall that
//! only makes a miss. [`MessageCache::filename`] refuses one too, because a
//! caller of `CamelFolderClass::get_filename` ("View Source") opens that path
//! directly and shows whatever is in it, with no size check of its own.
//!
//! **Shorter, not different.** This check prevents truncation, and truncation
//! always gives a short file. A server whose `size` is too small by a byte has
//! a *reporting* fault. An exact comparison would make that message one that
//! the cache can never keep, so each open costs two more round trips forever.
//! A mail client that accepts an entry that is too long stays usable. A client
//! that downloads again each message from a slightly incorrect server does not.
//!
//! [`load`]: MessageCache::load
//! [`store`]: MessageCache::store
//!
//! ## The bound: an entry survives when it is not used, not forever
//!
//! A cache that only grows fills the disk. Thus the cache removes an entry that
//! nobody opened for `UNUSED_FOR`. `CamelDataCache` has two clocks. This module
//! uses `set_expire_access`, the atime of the file, and not `set_expire_age`,
//! its mtime. An `Email` is immutable, so its mtime is only the time of its
//! *download*. A bound on age alone removes a message that the user reads each
//! week at the same time as a message they read once. That spends a round trip
//! on the wrong message.
//!
//! atime is a weaker signal than it looks. `relatime`, the usual mount option,
//! updates it only once a day, and `noatime` never updates it. But both fail in
//! the safe direction here. A resolution of one day is small against a bound of
//! one month. With `noatime`, the atime stays at the time of the write, so the
//! bound becomes the age bound. An entry that stays too long costs a file. An
//! entry removed too early costs a round trip.
//!
//! **The sweep is lazy, and this is not a quota.** Camel expires a bucket when a
//! lookup goes into it, at most once an hour. Thus nothing is removed from an
//! account that nobody opens. The bound limits a cache by time, not by a number
//! of megabytes. A real quota must be our own code
//! (`camel_data_cache_foreach_remove` is the hook), and its size is a question
//! for the user. This bound needs no answer from the user.
//!
//! ## What is not here yet
//!
//! **A setting.** `UNUSED_FOR` is a constant, not a setting, because Camel has
//! no place for it. The `limit-by-age` of `CamelOfflineSettings` controls which
//! messages are *downloaded* for offline use, not how long the cache keeps a
//! downloaded message. If this module used it, the offline window of an account
//! would also be the bound of its cache, without notice. A setting of our own
//! needs a field in an account editor, which is not the work of this file.
//!
//! ## The write goes through a rename
//!
//! An entry becomes visible at its path in one step, never as a part of a
//! message that grows. A reader that holds the path, "View Source" above all,
//! opens the complete file or no file.
//!
//! EDS 3.62 added `camel_data_cache_add_atomic`/`commit_atomic`/`discard_atomic`.
//! These write under a temporary name in the same directory, and rename the file
//! into place only after the full write. [`store`] uses this path when the
//! installed EDS has it (the `camel_data_cache_atomic` marker of `eds-sys`, the
//! same probe style as each other version gap in this tree). On 3.52-3.61,
//! which this project also builds against, `write_through_rename` does the same
//! two steps in Rust. `camel_data_cache_add` alone is not enough there: it opens
//! the final path, and GLib writes through a temporary file of its own only when
//! a file is already at that path. The first write of an entry thus goes
//! directly to the path.
//!
//! The size check stays in both cases. It catches a server that reports an
//! incorrect `size`, and a rename does not.
//!
//! [`store`]: MessageCache::store

use std::ffi::{CStr, CString};
use std::fs::{DirBuilder, File, OpenOptions};
use std::hash::{BuildHasher, RandomState};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use eds_sys::{
    CamelDataCache, CamelFolder, CamelFolderClass, camel_data_cache_clear, camel_data_cache_get,
    camel_data_cache_get_filename, camel_data_cache_new, camel_data_cache_remove,
    camel_data_cache_set_expire_access, camel_data_cache_set_expire_enabled, time_t,
};
#[cfg(camel_data_cache_atomic)]
use eds_sys::{
    camel_data_cache_add_atomic, camel_data_cache_commit_atomic, camel_data_cache_discard_atomic,
};
use gio_sys::{g_input_stream_read, g_io_stream_close, g_io_stream_get_input_stream};
#[cfg(camel_data_cache_atomic)]
use gio_sys::{g_io_stream_get_output_stream, g_output_stream_write_all};
#[cfg(camel_data_cache_atomic)]
use glib_sys::GFALSE;
use glib_sys::{GError, GTRUE, g_clear_error, g_free, gchar};
use jmap_backend_core::error::fail;
use jmap_backend_core::marshal::{dup_string, read_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::{guard_ptr, log_critical, log_critical_for_message};

use crate::connect::StoreError;
use crate::folder::JmapFolder;
use crate::message::{listed_size, rows_origin};

/// The subdirectory of the entries, below the cache directory of the account.
///
/// It has a name and is not empty, because a `CamelDataCache` uses a path *and*
/// a key. The path separates the kinds of cached data of one account. A provider
/// that puts messages at the root has no place for the next kind. IMAPX uses
/// `"cur"`, as in a maildir. This name tells what the files are.
const MESSAGES: &CStr = c"messages";

/// The file in the cache directory that names the origin of the entries (see
/// [`MessageCache::adopt_origin`]).
const ORIGIN_FILE: &str = "jmap-origin";

/// The quantity of data that one read takes from an entry. A message is one file
/// and is read fully. The buffer only sets the number of `read` calls.
const CHUNK: usize = 64 * 1024;

/// The time an entry survives without an open, before the next lookup near it
/// removes it. The module docs tell why this is an atime and a constant.
///
/// Thirty days: long enough to keep the message from last month, short enough
/// not to keep a year of mail. If the bound is wrong, the cost is one
/// `Email/get` and one blob download for a message that the user opens again.
/// Each open had that cost before this cache existed. Thus the failure of the
/// bound is the behaviour that the cache replaced.
const UNUSED_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The message cache of the account.
pub struct MessageCache {
    /// The Camel object, behind a lock of our own.
    ///
    /// Camel documents no thread-safety guarantee for `CamelDataCache`. Camel
    /// uses a folder from many threads at once: a refresh and two message opens
    /// can be in progress together. The lock is held for the IO of one entry
    /// and never during a network fetch, because the fetch is the part of an
    /// open that must overlap.
    cache: Mutex<Owned<CamelDataCache>>,
    /// The path of the origin file of the account.
    origin_file: PathBuf,
}

// SAFETY: this reference is the only one to the `CamelDataCache` that this
// process holds. It is created here, it is released when the `Owned` drops with
// this struct, and no accessor gives it out. Each use of it goes through the
// `Mutex` above, so two threads cannot reach the object at once. `Owned` itself
// is neither `Send` nor `Sync` (its own docs tell why). This pair of manual
// impls overrides that default because of the invariant above.
unsafe impl Send for MessageCache {}
// SAFETY: as for `Send` above.
unsafe impl Sync for MessageCache {}

impl MessageCache {
    /// Opens (and creates) the cache under `directory`, or returns `None`.
    ///
    /// `camel_data_cache_new` makes the directory, so this call fails when the
    /// cache directory of the account cannot exist. It returns `None`, not an
    /// error, as the module contract tells: the caller continues without a
    /// cache. It logs a critical, because a cache directory that cannot be made
    /// is a broken installation, not a temporary condition. Without a log line,
    /// the only symptom is slow mail.
    pub fn open(directory: &str) -> Option<Self> {
        Self::open_bounded(directory, UNUSED_FOR)
    }

    /// The same, but the caller gives the bound, not `UNUSED_FOR`.
    ///
    /// The policy is in one constant and the mechanism takes a parameter. Thus a
    /// test can see an entry go without a wait of one month and without an
    /// atime of its own. Camel reads the age from the filesystem, so a forged
    /// age tests `utimes`, not this code.
    pub fn open_bounded(directory: &str, unused_for: Duration) -> Option<Self> {
        let path = CString::new(directory).ok()?;
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a NUL-terminated path that is alive during the call, and an
        // out-parameter that is writable and NULL. The reference that
        // `camel_data_cache_new` returns is ours. `cache` releases it on each
        // path that does not return it in `Self`.
        let Some(cache) =
            (unsafe { Owned::from_raw(camel_data_cache_new(path.as_ptr(), &mut error)) })
        else {
            log_critical(&format!(
                "no message cache under {directory}: {}",
                // SAFETY: `error` is NULL or an owned GError from the failed
                // call.
                unsafe { describe(error) }
            ));
            // SAFETY: `error` is NULL or an owned GError that this function
            // asked for, and this function is its only holder.
            unsafe { g_clear_error(&mut error) };
            return None;
        };
        // A created cache and an error cannot both occur, but a GError from a
        // successful call would leak.
        // SAFETY: as above.
        unsafe { g_clear_error(&mut error) };

        // Camel reads the bound as a `time_t`, and -1 means "no bound". Thus a
        // duration too large for a `time_t` becomes the largest bound, and does
        // not wrap to the value that stops the sweep. A fresh `CamelDataCache`
        // already has expiry enabled, so only the bound (initially -1) changes.
        // SAFETY: the cache is the live object from above, and neither call
        // borrows anything.
        unsafe {
            camel_data_cache_set_expire_enabled(cache.as_ptr(), GTRUE);
            camel_data_cache_set_expire_access(
                cache.as_ptr(),
                time_t::try_from(unused_for.as_secs()).unwrap_or(time_t::MAX),
            );
        }

        Some(Self {
            cache: Mutex::new(cache),
            origin_file: Path::new(directory).join(ORIGIN_FILE),
        })
    }

    /// Makes `origin` the origin of the entries, and removes all entries when
    /// the cache holds those of a different origin.
    ///
    /// The key of an entry is the `Email` id, and two servers can give the same
    /// id to different messages. The size check of [`Self::load`] does not
    /// catch an old entry that is longer than the new message. Thus a change of
    /// the server or the account removes the entries. The origin file is for
    /// the account directory, not for one folder, because the entries are.
    ///
    /// A cache with no origin file adopts `origin` and keeps its entries. Such
    /// a cache was written before this file existed. Best-effort, as each
    /// operation here: when the file cannot be written, the next call removes
    /// the entries again.
    pub fn adopt_origin(&self, origin: &str) {
        let cache = self.lock();
        let known = std::fs::read_to_string(&self.origin_file).ok();
        if known
            .as_deref()
            .is_some_and(|known| crate::origin::same(known, origin))
        {
            return;
        }
        if known.is_some() {
            // SAFETY: a live cache and a NUL-terminated path that is alive
            // during the call.
            unsafe { camel_data_cache_clear(cache.as_ptr(), MESSAGES.as_ptr()) };
        }
        let written = self.origin_file.with_extension("new");
        if std::fs::write(&written, origin)
            .and_then(|()| std::fs::rename(&written, &self.origin_file))
            .is_err()
        {
            let _ = std::fs::remove_file(&written);
        }
    }

    /// Whether the entries belong to the rows of a folder with this `origin`.
    ///
    /// The folders of an account share the cache. After a change of server, the
    /// first folder that refreshes changes the origin of the entries. The rows
    /// of the other folders keep the old origin until their own refresh. A side
    /// with no known origin matches, as in [`Self::adopt_origin`].
    pub fn holds(&self, origin: Option<&str>) -> bool {
        let Some(origin) = origin else {
            return true;
        };
        let _entries = self.lock();
        std::fs::read_to_string(&self.origin_file)
            .map_or(true, |known| crate::origin::same(&known, origin))
    }

    /// The cached bytes for `uid`, if any, checked against the size that the
    /// row of the folder claims. See `claimed` for what a claim is.
    ///
    /// `None` covers each reason for no bytes: never stored, removed, not
    /// readable, damaged, or a key that this cache does not look up. The caller
    /// does the same for all of them: it fetches the message.
    pub fn load(&self, uid: &str, listed: Option<u32>) -> Option<Vec<u8>> {
        let key = self.key(uid)?;
        let cache = self.lock();

        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live cache (the constructor makes the pointer non-NULL, and
        // only `Drop` makes it invalid), two NUL-terminated strings that are
        // alive during the call, and a NULL error out-parameter. On a hit, the
        // returned reference is ours. `stream` releases it on each exit from
        // this scope.
        let Some(stream) = (unsafe {
            Owned::from_raw(camel_data_cache_get(
                cache.as_ptr(),
                MESSAGES.as_ptr(),
                key.as_ptr(),
                &mut error,
            ))
        }) else {
            // A miss (no file) is the usual result, so no log. The GError must
            // still be cleared.
            // SAFETY: as above.
            unsafe { g_clear_error(&mut error) };
            return None;
        };
        // SAFETY: as above.
        unsafe { g_clear_error(&mut error) };

        // SAFETY: `stream` is an owned `GIOStream` from the call above. Its
        // input stream is borrowed from it, and `stream` lives longer.
        let source = unsafe { read_all(g_io_stream_get_input_stream(stream.as_ptr()), uid) };
        // SAFETY: this closes the reference that this function owns, and
        // `stream` releases it on each exit from this scope. A close of a
        // failed stream is defined. Its error is not important, because
        // `source` tells if the read succeeded.
        unsafe {
            g_io_stream_close(stream.as_ptr(), ptr::null_mut(), ptr::null_mut());
        }

        let source = source?;
        // An empty entry is not a message, and an entry shorter than the
        // message is not one either. A process that stops between `add` and
        // the write leaves both. RFC 5322 has no zero-octet document.
        // `camel_data_cache_get` above already refuses an on-disk empty file
        // with its own error, silently, before this point: the empty check
        // here only catches a narrower race, a file its stat found non-empty
        // that a concurrent write then truncates before this read. Camel's
        // parser makes a message from the short case, and the caller then
        // serves it and does not fetch, for as long as the entry survives.
        let damage = if source.is_empty() {
            Some("it has nothing in it".to_owned())
        } else {
            claimed(listed)
                .filter(|listed| source.len() < *listed as usize)
                .map(|listed| {
                    format!(
                        "it is {} octets where the message is {listed}",
                        source.len()
                    )
                })
        };
        let Some(damage) = damage else {
            return Some(source);
        };

        log_critical_for_message(
            uid,
            &format!("the cached copy of message {uid} was dropped: {damage}"),
        );
        // Removed, not only refused: nothing serves it. If it stays, it costs
        // disk and gives this log line at each open until the bound removes it.
        // But each open resets the atime that the bound measures. A successful
        // fetch writes the entry again. A failed fetch leaves the cache without
        // this message, which is correct.
        // SAFETY: as above. This code cannot act on a failure of the removal.
        unsafe {
            camel_data_cache_remove(
                cache.as_ptr(),
                MESSAGES.as_ptr(),
                key.as_ptr(),
                ptr::null_mut(),
            );
        }
        None
    }

    /// Caches `source` as the bytes of `uid`, and tells if the write succeeded.
    ///
    /// `listed` is the size that the row of the folder claims, as in [`load`].
    ///
    /// The result lets a test tell a refusal from a success. The caller ignores
    /// it, because the caller does the same in both cases.
    ///
    /// This function never leaves an entry that it cannot write fully. A short
    /// file is not only a failed cache write. It is a message that opens
    /// without part of its body at each later open. A failed write leaves the
    /// entry that was there before, which is a complete message: RFC 8621
    /// §4.1 makes an `Email` immutable, so the bytes under a uid do not
    /// change.
    ///
    /// [`load`]: MessageCache::load
    pub fn store(&self, uid: &str, source: &[u8], listed: Option<u32>) -> bool {
        let Some(key) = self.key(uid) else {
            return false;
        };
        if source.is_empty() {
            // [`MessageCache::load`] does not serve this entry, so a write only
            // spends a syscall on a miss. A message with no bytes is not a
            // message, and the cache is not the place to correct its cause.
            return false;
        }
        if let Some(listed) = claimed(listed).filter(|listed| source.len() < *listed as usize) {
            // `load` does not serve this entry either. Here the bytes come
            // directly from the network, so the server disagrees with itself;
            // no crash is the cause. Log it, because the visible symptom is a
            // message that downloads again at each open.
            log_critical_for_message(
                uid,
                &format!(
                    "message {uid} arrived as {} octets where its row says {listed}, and is not cached",
                    source.len()
                ),
            );
            return false;
        }
        let cache = self.lock();
        write_entry(&cache, MESSAGES, &key, source, uid)
    }

    /// Whether a valid, undamaged entry for `uid` already exists, without
    /// reading its bytes.
    ///
    /// `CamelOfflineFolderClass::downsync_sync`'s default implementation
    /// (the one behind "Download messages for offline use" and "Copy folder
    /// content locally") asks this question once for every message in a
    /// folder, so it must not pay for a full read each time the way [`load`]
    /// does. The size check against `listed` matches `load`'s: a file
    /// shorter than the row's claimed size is damage, not a cached message,
    /// and must not count as present, or a truncated entry could never be
    /// downloaded again.
    ///
    /// [`load`]: MessageCache::load
    pub fn contains(&self, uid: &str, listed: Option<u32>) -> bool {
        // `filename` now makes the same undamaged-and-the-right-size check
        // this function needs; the one thing it does not check, because a
        // caller that opens the raw path is allowed to rely on an unfetched
        // message instead, is that the file exists at all.
        self.filename(uid, listed)
            .is_some_and(|path| Path::new(&path).is_file())
    }

    /// The path on disk of the entry for `uid`, also if it is not cached yet,
    /// checked against the size that the row of the folder claims, the same
    /// check [`Self::load`] makes. See `claimed` for what a claim is.
    ///
    /// `camel_data_cache_get_filename` only computes a path, the same path
    /// that `camel_data_cache_add`/`_get` use internally. Thus this function
    /// returns a path also for a message that was never fetched. The
    /// `get_filename` of `camel-imapx-folder.c` does the same: it returns the
    /// computed path without an existence test. This is safe for the same
    /// reason as there. Each caller of `CamelFolderClass::get_filename` treats a
    /// path that it cannot open as "no local copy", and reads the message in a
    /// different way. "View Source" in `e-mail-formatter-source.c` is this
    /// fallback, and it is the whole reason for the size check below: that
    /// caller, unlike [`Self::load`], opens the file directly and shows
    /// whatever bytes are in it, with no check of its own. A process that
    /// stopped mid-write, the same gap [`Self::load`]'s own doc describes,
    /// would otherwise show the user a silently truncated message instead of
    /// the correct, complete one the in-memory `CamelMimeMessage` still holds.
    /// A path that was never fetched is not this damage, so it still passes
    /// through unchecked: no caller reads the path as a promise that the file
    /// exists.
    ///
    /// The size check runs here, and the caller opens the path later. Only
    /// the rename of `write_through_rename` closes that gap: it keeps a write
    /// that starts in between out of the path, where this check cannot see
    /// it and the caller's own open would find it.
    ///
    /// `None` for an invalid uid, for the same reason that `Self::key`
    /// refuses: a uid that is not a valid JMAP id is never a file name that
    /// this cache creates. `None` also for a file this check finds damaged.
    ///
    /// [`load`]: MessageCache::load
    pub fn filename(&self, uid: &str, listed: Option<u32>) -> Option<String> {
        let key = self.key(uid)?;
        let cache = self.lock();
        let path = entry_path(&cache, MESSAGES, &key)?;

        // A path with nothing at it yet is not damage, only an unfetched
        // message; leave the existence test to the caller's own open, as the
        // doc above explains. A path whose file exists is checked by length
        // alone, the same signal `Self::load` and `Self::contains` use,
        // because the damage this guards against is a short write, not a
        // wrong one.
        let Ok(metadata) = std::fs::metadata(&path) else {
            return Some(path);
        };
        let len = metadata.len();
        let damaged = len == 0 || claimed(listed).is_some_and(|listed| len < u64::from(listed));
        if damaged { None } else { Some(path) }
    }

    /// A uid as the file name that it becomes, or `None` if it cannot be one.
    fn key(&self, uid: &str) -> Option<CString> {
        if !valid_key(uid) {
            log_critical_for_message(
                uid,
                &format!("message id {uid:?} is not a JMAP id and will not be cached"),
            );
            return None;
        }
        // The check makes this unreachable, because a NUL is not URL-safe. It
        // is still not an `expect`, because an error here is a panic in a vfunc.
        CString::new(uid).ok()
    }

    /// A poisoned lock means that an operation panicked during an entry. The
    /// lock guards a reference to a live Camel object, which a panic cannot
    /// damage. Thus the code continues, and the failure does not stop the
    /// account.
    fn lock(&self) -> MutexGuard<'_, Owned<CamelDataCache>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Distinguishes the temporary files of two writes that run at once. See
/// [`write_through_rename`].
static TEMPORARY_NAMES: AtomicU64 = AtomicU64::new(0);

/// How many names [`write_through_rename`] tries before it gives up. Each one
/// is already unlikely to exist.
const TEMPORARY_NAME_TRIES: u32 = 8;

/// The path that `cache` computes for `key` in `subdir`, also when no file is
/// there yet.
///
/// `camel_data_cache_get_filename` computes the path alone, the same path
/// `camel_data_cache_get` opens. [`MessageCache::filename`] tells what a
/// caller may expect to find at it.
fn entry_path(cache: &Owned<CamelDataCache>, subdir: &CStr, key: &CStr) -> Option<String> {
    // SAFETY: a live cache and two NUL-terminated strings that are alive
    // during the call. The returned pointer is a fresh `g_malloc`'d string
    // that this call owns.
    let raw =
        unsafe { camel_data_cache_get_filename(cache.as_ptr(), subdir.as_ptr(), key.as_ptr()) };
    // SAFETY: `raw` is NULL or the fresh allocation above, read before the one
    // free below. `read_string` copies it and keeps no borrow.
    let path = unsafe { read_string(raw) };
    // SAFETY: `raw` is NULL or a `g_malloc`'d pointer that this call owns.
    // `g_free` on NULL is a defined no-op.
    unsafe { g_free(raw.cast()) };
    path
}

/// Writes `source` under a temporary name in the directory of `path`, then
/// renames it onto `path`.
///
/// [`write_entry`]'s 3.52-3.61 arm uses this instead of
/// `camel_data_cache_add`, which opens the final path itself. GLib writes
/// through a temporary file of its own only when a file is already at that
/// path (`handle_overwrite_open` in `glocalfileoutputstream.c`). The *first*
/// write of an entry thus goes directly to the path, where a reader that got
/// the path from [`MessageCache::filename`] can read a part of a message as
/// if it were the whole one. A rename gives that reader the complete file or
/// no file.
///
/// Plain Rust, kept outside the `camel_data_cache_atomic` gate so it has unit
/// tests on every installed EDS, the same as [`file_has_len`]. The store also
/// writes its folder-tree cache file through it.
pub(crate) fn write_through_rename(path: &str, source: &[u8]) -> std::io::Result<()> {
    if let Some(directory) = Path::new(path).parent() {
        // Camel gives a bucket directory the access of its owner alone.
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
    }
    let (temporary, mut file) = create_temporary(path)?;
    let mut written = file.write_all(source);
    // The rename takes the file as it is, so close it first.
    drop(file);
    if written.is_ok() {
        written = std::fs::rename(&temporary, path);
    }
    if written.is_err() {
        // Nothing reads a temporary file, and the sweep removes only a file
        // that is old enough. Remove it here.
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// The next hash this process has not tried yet, from [`TEMPORARY_NAMES`].
fn next_temporary_value() -> u64 {
    RandomState::new().hash_one(TEMPORARY_NAMES.fetch_add(1, Ordering::Relaxed))
}

/// The six-character suffix, in `g_mkstemp`'s alphabet, that `value` picks.
fn temporary_name_from(mut value: u64) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

    let mut name = String::from(".");
    for _ in 0..(ATOMIC_TEMP_SUFFIX_LEN - 1) {
        name.push(char::from(ALPHABET[value as usize % ALPHABET.len()]));
        value /= ALPHABET.len() as u64;
    }
    name
}

/// A new, empty file beside `path`, and its name.
///
/// The name takes the same six characters of `g_mkstemp`'s alphabet, and thus
/// the same [`ATOMIC_TEMP_SUFFIX_LEN`] of a file name, that the 3.62+ arm
/// takes: `valid_key` keeps every key below that margin already. `create_new`
/// makes the file the writer's own, so two writes at once cannot share it.
fn create_temporary(path: &str) -> std::io::Result<(String, File)> {
    create_temporary_from(path, next_temporary_value)
}

/// [`create_temporary`], with its source of name values given by the caller.
/// A test can force an actual name collision with a generator of its own,
/// where production always uses [`next_temporary_value`].
fn create_temporary_from(
    path: &str,
    mut next_value: impl FnMut() -> u64,
) -> std::io::Result<(String, File)> {
    let mut last = None;
    for _ in 0..TEMPORARY_NAME_TRIES {
        let temporary = format!("{path}{}", temporary_name_from(next_value()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| ErrorKind::AlreadyExists.into()))
}

/// Whether the file at `path` holds exactly `expected_len` bytes.
///
/// [`write_entry`]'s 3.62+ arm uses this to tell a cache entry that
/// `commit_atomic` already renamed into place, complete, from one it never
/// wrote: both a missing file and a short or long one answer `false`. Plain
/// Rust, kept outside the `camel_data_cache_atomic` gate so it has unit tests
/// on every installed EDS, not only 3.62+.
#[cfg_attr(not(camel_data_cache_atomic), allow(dead_code))]
fn file_has_len(path: &str, expected_len: usize) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.len() == expected_len as u64)
}

/// Writes `source` under `key` in `subdir` of `cache`, and tells if the write
/// succeeded. Two implementations of one contract (see "The write goes
/// through a rename" in the module docs): the 3.52-3.61 arm renames through
/// [`write_through_rename`], the 3.62+ arm through `commit_atomic`. Neither
/// puts a short file under `key` at any moment of a failed write: on the
/// 3.62+ arm, a `commit_atomic` failure after a successful rename still
/// counts as success, because the rename already left the full entry at
/// `key`; see [`file_has_len`].
///
/// `uid` only names the entry in a log line. This is `pub(crate)` so
/// [`crate::pending_append_cache::PendingAppendCache::store`] can reuse it:
/// the all-or-nothing write is the same for both kinds of entry, only the
/// check of what is worth writing differs, and that check stays with each
/// caller.
pub(crate) fn write_entry(
    cache: &Owned<CamelDataCache>,
    subdir: &CStr,
    key: &CString,
    source: &[u8],
    uid: &str,
) -> bool {
    #[cfg(not(camel_data_cache_atomic))]
    let stored = {
        let Some(path) = entry_path(cache, subdir, key) else {
            log_critical_for_message(
                uid,
                &format!("message {uid} could not be cached: it has no path in this cache"),
            );
            return false;
        };
        match write_through_rename(&path, source) {
            Ok(()) => true,
            Err(error) => {
                log_critical_for_message(
                    uid,
                    &format!("message {uid} could not be cached: {error}"),
                );
                false
            }
        }
    };

    #[cfg(camel_data_cache_atomic)]
    // SAFETY: `add_atomic` returns a stream open on a temporary file in the
    // directory of the final file. This code owns the stream until it gives it to
    // `commit_atomic` or `discard_atomic` below. Each of the two takes
    // ownership of it: it closes the stream and releases the busy-bag
    // reservation of `add_atomic`, for either result of the write.
    let stored = unsafe {
        let mut error: *mut GError = ptr::null_mut();
        let Some(stream) = Owned::from_raw(camel_data_cache_add_atomic(
            cache.as_ptr(),
            subdir.as_ptr(),
            key.as_ptr(),
            &mut error,
        )) else {
            log_critical_for_message(
                uid,
                &format!("message {uid} could not be cached: {}", describe(error)),
            );
            g_clear_error(&mut error);
            return false;
        };

        // The output stream is borrowed from `stream`, and `source` is a
        // live buffer of the given length. No close here: both calls
        // below close the stream when they take ownership of it.
        let mut written: usize = 0;
        let written_all = g_output_stream_write_all(
            g_io_stream_get_output_stream(stream.as_ptr()),
            source.as_ptr().cast_mut().cast(),
            source.len(),
            &mut written,
            ptr::null_mut(),
            &mut error,
        ) != GFALSE
            && written == source.len();

        let stored = if written_all {
            // `into_raw` gives the stream to `commit_atomic`, which
            // consumes it. A second release from the `Drop` of `stream`
            // would free it twice. `commit_atomic` opens a stream on the
            // renamed file. Only its presence is necessary, so
            // `Owned::from_raw(..).is_some()` checks it and drops it.
            let committed = Owned::from_raw(camel_data_cache_commit_atomic(
                cache.as_ptr(),
                stream.into_raw(),
                &mut error,
            ))
            .is_some();
            // `commit_atomic` can also fail after its own rename already
            // succeeded, when only its post-rename reopen of the committed
            // file fails (EACCES, EMFILE and similar, per
            // `camel-data-cache.c`). Nothing removes the renamed file on
            // that path, so the entry is complete at `key` either way; a
            // file of the written length there is that case, not a dropped
            // write.
            committed
                || entry_path(cache, subdir, key)
                    .is_some_and(|path| file_has_len(&path, source.len()))
        } else {
            // `discard_atomic` takes ownership of `stream` in the same
            // way, closes it, and removes the temporary file. It gives
            // no error.
            camel_data_cache_discard_atomic(cache.as_ptr(), stream.into_raw());
            false
        };

        if !stored {
            log_critical_for_message(
                uid,
                &format!(
                    "message {uid} was cached incompletely and has been dropped: {}",
                    describe(error)
                ),
            );
        }
        g_clear_error(&mut error);
        stored
    };

    stored
}

/// Installs the vfunc on a class whose first member is a `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point to an initialised class struct that starts with a
/// `CamelFolderClass`. Each descendant of `CamelFolder` has one.
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.get_filename = Some(get_filename);
}

/// Returns the path on disk where `uid` is cached, or would be cached. "Save
/// Message As", "View Source" and similar actions read the raw message bytes
/// from this path, and do not ask Camel to serialize the message again.
///
/// On success, a path, also if no file is there yet. NULL with the error set
/// when the folder has no cache, the cache holds the messages of another
/// server, `uid` is not a valid key, or the entry on disk is damaged (shorter
/// than the row's claimed size). See [`MessageCache::filename`] for why the usual, unfetched case needs no
/// check, and why a damaged one is refused.
unsafe extern "C" fn get_filename(
    folder: *mut CamelFolder,
    uid: *const gchar,
    error: *mut *mut GError,
) -> *mut gchar {
    // SAFETY: the Camel contract for the vfunc: a valid instance of ours, a
    // NUL-terminated uid that is alive during the call, and an out-parameter
    // that is NULL, or writable and NULL.
    unsafe {
        guard_ptr("get_filename", error, || {
            // SAFETY: `folder` and `uid` meet the vfunc contract above, read
            // before `uid` is consumed into an owned `String` below.
            let listed = listed_size(folder, uid);
            let origin = rows_origin(folder);
            let Some(uid) = read_string(uid) else {
                return fail(error, &StoreError::NoLocalFile, StoreError::to_gerror);
            };
            let Some(this) = JmapFolder::borrow(folder) else {
                return fail(error, &StoreError::NoLocalFile, StoreError::to_gerror);
            };
            let Some(cache) = this.cache().filter(|cache| cache.holds(origin.as_deref())) else {
                return fail(error, &StoreError::NoLocalFile, StoreError::to_gerror);
            };
            match cache.filename(&uid, listed) {
                Some(path) => dup_string(&path),
                None => fail(error, &StoreError::NoLocalFile, StoreError::to_gerror),
            }
        })
    }
}

/// The size that a summary row claims, from the number that it holds.
///
/// Zero is not a claim. Camel's counter holds zero for a row that never got a
/// size. `MessageSummary` leaves zero for an `Email` that arrived without a
/// size. A row from a summary database that is older than the column also has
/// zero. RFC 5322 has no zero-octet message, so zero cannot be a true size. As
/// a claim, zero is satisfied by each entry, which is harmless. This function
/// makes that rule explicit, so the code does not depend on an accident.
fn claimed(listed: Option<u32>) -> Option<u32> {
    listed.filter(|listed| *listed != 0)
}

/// The bytes `camel_data_cache_add_atomic` appends to a key for its temporary
/// file, `.XXXXXX` (`g_mkstemp`'s own placeholder, `camel-data-cache.c`). A
/// key at the RFC's own 255-byte limit would make a 262-byte file name on
/// EDS 3.62+, past most filesystems' 255-byte name limit, so `store` would
/// fail there alone, forever, for that one message. `valid_key` stays below
/// this margin so the same key is cacheable on every supported EDS version.
const ATOMIC_TEMP_SUFFIX_LEN: usize = ".XXXXXX".len();

/// Whether `key` is an id that RFC 8620 §1.2 allows, and thus a file name that
/// this cache can create on every supported EDS version.
///
/// This is almost the grammar of the RFC: one to 255 characters of
/// `A-Za-z0-9_-`, narrowed to `255 - ATOMIC_TEMP_SUFFIX_LEN` so a key this
/// module accepts is cacheable whether or not the installed EDS has the
/// atomic store path. Each part of it is necessary. The character set keeps
/// a key in one directory and refuses `.` and `..`, the two most dangerous
/// names. The ban on the empty string stops a key that names the directory
/// itself. The RFC only asks a server to try to avoid a leading dash, so
/// that an id is not read as a command-line option; this cache never passes
/// a key as a bare argument, so a leading dash is not refused here.
pub(crate) fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 255 - ATOMIC_TEMP_SUFFIX_LEN
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// Reads an entry to its end, or returns `None` if it cannot read all of it.
///
/// A partial read is not half a message. The bytes are a MIME document, and a
/// truncated one parses into a message with a truncated body and no error.
/// Thus a failed read discards its bytes and does not return them.
///
/// `uid` names the entry in the log line of a failed read. It is the
/// identifier of the caller, because the stream has no identifier.
///
/// # Safety
///
/// `input` must point to a live `GInputStream`.
pub(crate) unsafe fn read_all(input: *mut gio_sys::GInputStream, uid: &str) -> Option<Vec<u8>> {
    let mut source: Vec<u8> = Vec::new();
    let mut chunk = [0u8; CHUNK];
    loop {
        let mut error: *mut GError = ptr::null_mut();
        // SAFETY: a live stream by the contract above, a local buffer of the
        // given length, and an error out-parameter that is NULL at each pass.
        let read = unsafe {
            g_input_stream_read(
                input,
                chunk.as_mut_ptr().cast(),
                chunk.len(),
                ptr::null_mut(),
                &mut error,
            )
        };
        if read < 0 {
            // SAFETY: `error` is NULL or the GError that the failed read set.
            let detail = unsafe { describe(error) };
            log_critical_for_message(
                uid,
                &format!("the cached copy of message {uid} could not be read: {detail}"),
            );
            // SAFETY: an owned GError or NULL.
            unsafe { g_clear_error(&mut error) };
            return None;
        }
        // SAFETY: as above. A successful read sets no error, and a clear of
        // NULL is a no-op.
        unsafe { g_clear_error(&mut error) };
        if read == 0 {
            return Some(source);
        }
        // A non-negative `gssize` fits a `usize` on each platform that Rust
        // supports, and `read` is at most `chunk.len()`.
        source.extend_from_slice(&chunk[..read as usize]);
    }
}

/// The message of a GError, for a log line. `"(no detail)"` for a NULL, which a
/// Camel function can leave. A log line that ends with nothing looks truncated.
///
/// # Safety
///
/// `error` must be NULL or point to a live `GError`.
pub(crate) unsafe fn describe(error: *mut GError) -> String {
    // SAFETY: the contract above. The message of a live GError is a
    // NUL-terminated string that the GError owns.
    unsafe {
        error
            .as_ref()
            .and_then(|error| jmap_backend_core::marshal::read_string(error.message))
            .unwrap_or_else(|| "(no detail)".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ATOMIC_TEMP_SUFFIX_LEN, Ordering, TEMPORARY_NAME_TRIES, TEMPORARY_NAMES, UNUSED_FOR,
        create_temporary, create_temporary_from, file_has_len, temporary_name_from, valid_key,
        write_through_rename,
    };

    /// `UNUSED_FOR` is the eviction bound the module docs promise: thirty days,
    /// not some other count of seconds from the same multiplication.
    #[test]
    fn unused_for_is_thirty_days_in_seconds() {
        assert_eq!(UNUSED_FOR.as_secs(), 2_592_000);
    }

    /// `255 - ATOMIC_TEMP_SUFFIX_LEN` is the last length a key's temporary
    /// file still fits in a 255-byte file name on EDS 3.62+.
    #[test]
    fn a_key_up_to_the_atomic_margin_is_valid() {
        assert!(valid_key(&"a".repeat(248)));
    }

    /// A key past the margin is refused, even though RFC 8620 §1.2 allows it,
    /// because its atomic temporary file would not fit a 255-byte file name.
    #[test]
    fn a_key_past_the_atomic_margin_is_not_valid() {
        for length in [249, 255] {
            assert!(
                !valid_key(&"a".repeat(length)),
                "a {length}-byte key was accepted"
            );
        }
    }

    /// A file of exactly the expected length is a complete entry, the shape
    /// `commit_atomic` leaves behind when its rename succeeds but its own
    /// post-rename reopen then fails.
    #[test]
    fn a_file_of_the_expected_length_has_that_length() {
        let file = tempfile_with(b"hello");
        assert!(file_has_len(file.to_str().unwrap(), 5));
        std::fs::remove_file(file).unwrap();
    }

    /// A short file is not a complete entry: a genuinely incomplete write,
    /// not one that only failed to reopen after a full rename.
    #[test]
    fn a_short_file_does_not_have_the_expected_length() {
        let file = tempfile_with(b"hel");
        assert!(!file_has_len(file.to_str().unwrap(), 5));
        std::fs::remove_file(file).unwrap();
    }

    /// A path with nothing at it is not a complete entry either: the rename
    /// itself failed, the shape `discard_atomic` leaves behind.
    #[test]
    fn a_missing_file_does_not_have_the_expected_length() {
        assert!(!file_has_len("/nonexistent/path/for/jmap-mail-tests", 5));
    }

    /// The first write of an entry makes the directory of its bucket, which
    /// `camel_data_cache_get_filename` only computes and does not create.
    #[test]
    fn a_write_through_rename_makes_the_directory_of_the_path() {
        let directory = scratch_directory();
        let path = directory.join("3f").join("M1");
        let path = path.to_str().unwrap();

        write_through_rename(path, b"a message").unwrap();

        assert_eq!(std::fs::read(path).unwrap(), b"a message");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// The temporary file is the writer's own, and the rename consumes it.
    /// One left behind would become an entry of its own under the sweep.
    #[test]
    fn a_write_through_rename_leaves_no_temporary_file() {
        let directory = scratch_directory();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("M1");

        write_through_rename(path.to_str().unwrap(), b"a message").unwrap();

        let left: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left, vec![path], "a temporary file stayed: {left:?}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// A write that cannot start leaves nothing at the path. Here the parent
    /// of the directory is a file, so the directory cannot be made.
    #[test]
    fn a_write_through_rename_that_fails_leaves_nothing() {
        let blocker = tempfile_with(b"not a directory");
        let path = blocker.join("3f").join("M1");

        let refused = write_through_rename(path.to_str().unwrap(), b"a message");

        assert!(refused.is_err(), "a write into a file succeeded");
        assert!(!path.exists());
        std::fs::remove_file(blocker).unwrap();
    }

    /// A write that fails after the temporary file exists removes that file.
    /// Here a directory is at the path, so the rename fails, as a full disk
    /// fails the write. A temporary file left behind is disk that nothing
    /// reads.
    #[test]
    fn a_write_through_rename_that_fails_at_the_rename_leaves_no_temporary_file() {
        let directory = scratch_directory();
        let path = directory.join("M1");
        std::fs::create_dir_all(path.join("in-the-way")).unwrap();

        let refused = write_through_rename(path.to_str().unwrap(), b"a message");

        assert!(refused.is_err(), "a rename onto a directory succeeded");
        let left: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left, vec![path], "a temporary file stayed: {left:?}");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// A name that is taken at each try ends the call with `AlreadyExists`
    /// after `TEMPORARY_NAME_TRIES` tries. It does not loop for ever.
    #[test]
    fn create_temporary_stops_after_its_tries_when_each_name_is_taken() {
        let directory = scratch_directory();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("M1");
        let path = path.to_str().unwrap();
        std::fs::write(format!("{path}{}", temporary_name_from(1)), b"taken").unwrap();
        let mut tries = 0;

        let refused = create_temporary_from(path, || {
            tries += 1;
            assert!(tries <= TEMPORARY_NAME_TRIES, "the call did not stop");
            1
        });

        assert_eq!(
            refused.map(|(name, _)| name).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(tries, TEMPORARY_NAME_TRIES);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// The temporary name takes exactly the margin that `valid_key` keeps
    /// free, so a key this cache accepts always has a name for its write.
    #[test]
    fn a_temporary_name_takes_the_margin_of_a_key() {
        let directory = scratch_directory();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("M1");
        let path = path.to_str().unwrap();

        let (temporary, file) = create_temporary(path).unwrap();

        drop(file);
        assert_eq!(temporary.len(), path.len() + ATOMIC_TEMP_SUFFIX_LEN);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// The six random characters are not all one repeat of the first. Each
    /// comes from its own digit of the hash, not a division by the wrong
    /// amount that leaves every later digit equal to the first.
    #[test]
    fn a_temporary_name_does_not_repeat_one_character() {
        let directory = scratch_directory();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("M1");
        let path = path.to_str().unwrap();

        let (temporary, file) = create_temporary(path).unwrap();
        drop(file);

        let suffix = &temporary[path.len() + 1..];
        let first = suffix.chars().next().unwrap();
        assert!(
            suffix.chars().any(|c| c != first),
            "every character of {suffix:?} is the same"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    /// An error that is not a name collision ends the call at once; the
    /// retry loop is only for `ErrorKind::AlreadyExists`. A missing
    /// directory gives such an error without depending on a name clash.
    #[test]
    fn create_temporary_returns_at_once_on_an_error_that_is_not_a_collision() {
        let path = std::env::temp_dir().join(format!(
            "jmap-mail-cache-missing-directory-{}",
            std::process::id()
        ));
        let path = path.join("M1");
        let path = path.to_str().unwrap();

        // Parallel tests also take names, so one call can see more than its
        // own. Use the smallest count: a retry takes 8 names on each call.
        let fewest = (0..5)
            .map(|_| {
                let before = TEMPORARY_NAMES.load(Ordering::Relaxed);
                let result = create_temporary(path);
                let after = TEMPORARY_NAMES.load(Ordering::Relaxed);
                assert!(result.is_err(), "a missing directory did not fail the open");
                after - before
            })
            .min();

        assert_eq!(
            fewest,
            Some(1),
            "the call retried an error that was not a collision"
        );
    }

    /// A real name collision retries with the next value instead of ending
    /// the call at once. The first value's file exists before the call, so
    /// the open of it fails with `AlreadyExists`; only the second value's
    /// file is free.
    #[test]
    fn create_temporary_retries_past_a_real_name_collision() {
        let directory = scratch_directory();
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("M1");
        let path = path.to_str().unwrap();

        std::fs::write(format!("{path}{}", temporary_name_from(1)), b"taken").unwrap();
        let mut values = [1u64, 2u64].into_iter();

        let (temporary, file) =
            create_temporary_from(path, move || values.next().unwrap()).unwrap();

        drop(file);
        assert_eq!(temporary, format!("{path}{}", temporary_name_from(2)));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    fn scratch_directory() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "jmap-mail-cache-unit-{}-{}",
            std::process::id(),
            TEMPORARY_NAMES.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn tempfile_with(bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!(
            "jmap-mail-cache-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, bytes).unwrap();
        path
    }
}
