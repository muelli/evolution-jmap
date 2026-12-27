// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A mail sync that a `SIGKILL` stops at a random point.
//!
//! Evolution can stop at any point: a crash, the OOM killer, a session that
//! ends. The next start must find a summary that one refresh brings back in
//! line with the server. A `SIGKILL` keeps the written pages of the kernel, so
//! this test does not cover a power loss. This test runs the sync in a child process, which is this test
//! binary again ([`child_syncs_until_killed`]). The parent changes the
//! mailbox on the mock server, starts the child, and kills it at a random
//! time. After all rounds, a clean refresh in this process must give the rows,
//! flags and counts that the server holds.
//!
//! The child saves the summary from a second thread while the refresh runs.
//! Evolution does the same: the main loop saves a folder after its changes,
//! while a worker thread still applies the refresh. Thus a kill can land in
//! a listing, in a delta, or in either transaction of a save.

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use common::Account;
use eds_sys::compat::{summary_dup_uids, summary_free_uids};
use eds_sys::{
    CAMEL_MESSAGE_FLAGGED, CAMEL_MESSAGE_SEEN, CAMEL_STORE_FOLDER_NONE, CamelFolder,
    CamelFolderSummary, camel_folder_get_folder_summary, camel_folder_refresh_info_sync,
    camel_folder_summary_get, camel_folder_summary_get_saved_count,
    camel_folder_summary_get_unread_count, camel_folder_summary_save, camel_message_info_get_flags,
    camel_store_get_folder_sync,
};
use glib_sys::{GError, GFALSE, g_clear_error, gpointer};
use gobject_sys::{GParamSpec, g_object_unref, g_signal_connect_data};
use jmap_client::{Client, Credentials};
use jmap_mail_sync::MailSync;
use jmap_mock::{EmailSeed, MockServer};
use jmap_proto::Id;
use jmap_proto::mail::role;

const DIRECTORY: &str = "JMAP_SIGKILL_REPLAY_DIRECTORY";
const ORIGIN: &str = "JMAP_SIGKILL_REPLAY_ORIGIN";
const ACCOUNT: &str = "JMAP_SIGKILL_REPLAY_ACCOUNT";
/// Set: the child saves the summary when the refresh adds its first row, then exits.
const STOP_IN_APPLY: &str = "JMAP_SIGKILL_REPLAY_STOP_IN_APPLY";

/// The number of kills. The upgrade and integrity plan asks for 50.
const ROUNDS: usize = 50;
/// The kills of a very fast refresh still come from this range.
const SHORTEST_RANGE: Duration = Duration::from_millis(50);

/// Messages in the inbox at the start.
const MESSAGES: usize = 300;

/// A small generator, so a failing seed can be run again (`JMAP_SIGKILL_REPLAY_SEED`).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }
}

/// A folder pointer that the save thread can hold. Camel locks the summary
/// for each save, so a save from a second thread is what Evolution does too.
struct SharedFolder(*mut CamelFolder);

// SAFETY: the folder lives until the save thread is joined, and
// `camel_folder_summary_save` takes the summary lock itself.
unsafe impl Send for SharedFolder {}

/// The child half. It does nothing in a normal test run, because the parent
/// alone sets the variables.
#[test]
fn child_syncs_until_killed() {
    let (Ok(directory), Ok(origin), Ok(account_id)) = (
        std::env::var(DIRECTORY),
        std::env::var(ORIGIN),
        std::env::var(ACCOUNT),
    ) else {
        return;
    };
    let account = Account::open_at(PathBuf::from(&directory)).keep_directory();
    let client = Client::connect(&origin, Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, Id::from(account_id)));
    let folder = open_inbox(&account);
    std::fs::write(marker(Path::new(&directory)), b"").expect("the marker file");

    if std::env::var_os(STOP_IN_APPLY).is_some() {
        // SAFETY: a live folder of ours. The handler gets the folder, which
        // lives until the process exits in the handler.
        unsafe {
            let summary = camel_folder_get_folder_summary(folder);
            let handler: unsafe extern "C" fn(gpointer, *mut GParamSpec, gpointer) = save_and_exit;
            g_signal_connect_data(
                summary.cast(),
                c"notify::saved-count".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(gpointer, *mut GParamSpec, gpointer),
                    unsafe extern "C" fn(),
                >(handler)),
                folder.cast(),
                None,
                0,
            );
        }
        refresh(folder);
        panic!("the refresh added no row");
    }

    let done = Arc::new(AtomicBool::new(false));
    let saver = {
        let done = Arc::clone(&done);
        let shared = SharedFolder(folder);
        std::thread::spawn(move || {
            let shared = shared;
            while !done.load(Ordering::Relaxed) {
                // SAFETY: see `SharedFolder`.
                unsafe { save(shared.0) };
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    refresh(folder);
    done.store(true, Ordering::Relaxed);
    saver.join().expect("the save thread");
    // SAFETY: the folder this process opened, with no other user left.
    unsafe {
        save(folder);
        g_object_unref(folder.cast());
    }
}

#[test]
fn a_sync_killed_at_random_points_agrees_with_the_server_after_one_refresh() {
    let seed = std::env::var("JMAP_SIGKILL_REPLAY_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |time| time.as_nanos() as u64)
        });
    eprintln!("JMAP_SIGKILL_REPLAY_SEED={seed}");
    let mut random = Random(seed | 1);

    let server = MockServer::builder()
        .query_page_size(40)
        .objects_in_get(40)
        .changes_page_size(25)
        .start();
    let account_id = server.account_id();
    let (inbox, archive) = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        let archive = account.seed_mailbox("Archive", Some(role::ARCHIVE));
        for n in 0..MESSAGES {
            let mut seed = EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                &format!("Message {n}"),
                "Body.",
                "2026-01-15T09:30:00Z",
            );
            if n % 3 == 0 {
                seed = seed.keyword("$seen");
            }
            account.seed_email(seed);
        }
        (inbox, archive)
    };

    let scratch = std::env::temp_dir().join(format!("jmap-sigkill-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).expect("a scratch directory");

    // An uncut run after every fourth kill moves the saved state forward, so
    // later kills hit a delta, not only the first listing. The last
    // one gives the time range for the kills: with the longest one, a single
    // slow run on a busy machine makes most later kills miss the refresh.
    let mut uncut = SHORTEST_RANGE;
    let mut kills = 0;
    let mut round = 0;
    while kills < ROUNDS {
        if round > 0 {
            change_mailbox(&server, &inbox, &archive, &mut random);
        }
        round += 1;
        if round % 5 == 0 {
            let (finished, took) = run_child(&scratch, &server, Duration::MAX);
            assert!(finished, "seed {seed}: an uncut child did not finish");
            uncut = took.max(SHORTEST_RANGE);
            continue;
        }
        // Half of the kills come early, because a delta is much shorter than
        // the first listing.
        let mut range = uncut.as_micros() as u64 + 1;
        if random.below(2) == 0 {
            range = range / 20 + 1;
        }
        let delay = Duration::from_micros(random.below(range));
        let (finished, _) = run_child(&scratch, &server, delay);
        if !finished {
            kills += 1;
        }
        assert!(
            round < 4 * ROUNDS,
            "seed {seed}: too few kills hit a refresh"
        );
    }
    eprintln!("{kills} kills in {round} rounds; the last uncut refresh took {uncut:?}");

    let account = Account::open_at(scratch.clone()).keep_directory();
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let folder = open_inbox(&account);
    refresh(folder);

    let expected = server_inbox(&server, &inbox);
    // SAFETY: the folder this process opened, with a summary.
    let (rows, _, _) = unsafe { summary_rows(folder) };
    let missing: Vec<_> = expected
        .keys()
        .filter(|id| !rows.contains_key(*id))
        .collect();
    let extra: Vec<_> = rows
        .keys()
        .filter(|id| !expected.contains_key(*id))
        .collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "seed {seed}: rows differ from the server, missing {missing:?}, extra {extra:?}"
    );
    let wrong: Vec<_> = expected
        .iter()
        .filter(|(id, flags)| rows.get(*id) != Some(flags))
        .map(|(id, flags)| (id, flags, rows.get(id)))
        .collect();
    assert!(
        wrong.is_empty(),
        "seed {seed}: flags differ from the server (id, server, row): {wrong:?}"
    );
    // SAFETY: the reference `open_inbox` gave, saved first as Evolution does.
    unsafe {
        save(folder);
        g_object_unref(folder.cast());
    }
    drop(account);

    // A kill between the two writes of a Camel save leaves the folder counts
    // of the previous save. Camel counts them again at the next save, and
    // reads them at the next start. Thus check them at a next start.
    let account = Account::open_at(scratch.clone());
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let folder = open_inbox(&account);
    // SAFETY: the folder this process opened, with a summary.
    let (_, saved, unread) = unsafe { summary_rows(folder) };
    let unseen = expected.values().filter(|flags| !flags.0).count();
    assert_eq!(
        (saved, unread),
        (expected.len(), unseen),
        "seed {seed}: the folder counts differ from the rows"
    );
    // SAFETY: the reference `open_inbox` gave.
    unsafe { g_object_unref(folder.cast()) };
}

/// A save in the middle of a refresh, and then the end of the process.
///
/// Evolution saves a folder from its main loop while a worker thread applies
/// a refresh. A crash after such a save leaves a summary on disk with the new
/// rows of an unfinished refresh.
///
/// # Safety
///
/// `folder` must be a live folder with a summary.
unsafe extern "C" fn save_and_exit(_summary: gpointer, _pspec: *mut GParamSpec, folder: gpointer) {
    // Camel notifies before it inserts the row, so the second notify is the
    // first one with a new row in the summary.
    static NOTIFIES: AtomicUsize = AtomicUsize::new(0);
    if NOTIFIES.fetch_add(1, Ordering::Relaxed) == 0 {
        return;
    }
    // SAFETY: the contract above. The summary lock is recursive, so a save
    // from inside the refresh does not block.
    unsafe { save(folder.cast()) };
    std::process::exit(0);
}

#[test]
fn a_crash_after_a_save_in_a_refresh_does_not_keep_a_message_the_server_deleted() {
    let server = MockServer::builder().start();
    let account_id = server.account_id();
    let inbox = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        let inbox = account.seed_mailbox("Inbox", Some(role::INBOX));
        for n in 0..3 {
            account.seed_email(EmailSeed::new(
                inbox.clone(),
                ("Bob", "bob@example.com"),
                &format!("Message {n}"),
                "Body.",
                "2026-01-15T09:30:00Z",
            ));
        }
        inbox
    };
    let scratch = std::env::temp_dir().join(format!("jmap-stop-in-apply-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).expect("a scratch directory");

    // The first start lists the inbox and saves it with its state.
    assert!(run_child_as(&scratch, &server, Duration::MAX, false).0);

    // Two messages arrive. The next start saves the first new row, then the
    // process ends.
    let arrived: Vec<Id> = {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        (0..2)
            .map(|n| {
                account.deliver_email(EmailSeed::new(
                    inbox.clone(),
                    ("Carol", "carol@example.com"),
                    &format!("New {n}"),
                    "Body.",
                    "2026-02-01T08:00:00Z",
                ))
            })
            .collect()
    };
    assert!(run_child_as(&scratch, &server, Duration::MAX, true).0);

    // Another client deletes both messages before the next start.
    {
        let state = server.state();
        let mut state = state.lock().unwrap();
        let account = state.account_mut(&account_id).unwrap();
        for id in &arrived {
            assert!(account.destroy_email(id));
        }
    }

    let account = Account::open_at(scratch.clone());
    let client = Client::connect(server.origin(), Credentials::none()).expect("connected");
    account.connect(MailSync::new(client, account_id.clone()));
    let folder = open_inbox(&account);
    refresh(folder);
    // SAFETY: the folder this process opened, with a summary.
    let (rows, _, _) = unsafe { summary_rows(folder) };
    let expected = server_inbox(&server, &inbox);
    assert_eq!(
        rows.keys().collect::<Vec<_>>(),
        expected.keys().collect::<Vec<_>>(),
        "the rows differ from the server after one refresh"
    );
    // SAFETY: the reference `open_inbox` gave.
    unsafe { g_object_unref(folder.cast()) };
}

/// Starts the child and kills it `delay` after its refresh starts, if it
/// still runs. Reports whether it finished by itself, and how long the
/// refresh ran, from the marker file to the exit.
fn run_child(directory: &Path, server: &MockServer, delay: Duration) -> (bool, Duration) {
    run_child_as(directory, server, delay, false)
}

/// [`run_child`], with a child that ends itself in the refresh if
/// `stop_in_apply` is set ([`save_and_exit`]).
fn run_child_as(
    directory: &Path,
    server: &MockServer,
    delay: Duration,
    stop_in_apply: bool,
) -> (bool, Duration) {
    let _ = std::fs::remove_file(marker(directory));
    let mut command = Command::new(std::env::current_exe().expect("this test binary"));
    if stop_in_apply {
        command.env(STOP_IN_APPLY, "1");
    }
    let mut child = command
        .args(["--exact", "child_syncs_until_killed", "--test-threads=1"])
        .env(DIRECTORY, directory)
        .env(ORIGIN, server.origin())
        .env(ACCOUNT, server.account_id().as_str())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("the child starts");
    let mut refreshing: Option<Instant> = None;
    loop {
        if refreshing.is_none() && marker(directory).exists() {
            refreshing = Some(Instant::now());
        }
        let ran = refreshing.map_or(Duration::ZERO, |start| start.elapsed());
        if let Some(status) = child.try_wait().expect("the child status") {
            assert!(status.success(), "the child failed: {status}");
            return (true, ran);
        }
        if refreshing.is_some() && ran >= delay {
            // `Child::kill` sends SIGKILL on Unix.
            child.kill().expect("SIGKILL to the child");
            let status = child.wait().expect("the killed child");
            // The child can finish between the check above and the kill.
            return (status.success(), ran);
        }
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// Changes the server the way other clients do between two starts: new
/// mail, flag changes, deletes, and moves out of the inbox.
fn change_mailbox(server: &MockServer, inbox: &Id, archive: &Id, random: &mut Random) {
    let account_id = server.account_id();
    let state = server.state();
    let mut state = state.lock().unwrap();
    let account = state.account_mut(&account_id).unwrap();
    for n in 0..random.below(8) {
        account.deliver_email(EmailSeed::new(
            inbox.clone(),
            ("Carol", "carol@example.com"),
            &format!("New {n}"),
            "Body.",
            "2026-02-01T08:00:00Z",
        ));
    }
    let ids: Vec<Id> = account
        .emails
        .iter()
        .filter(|(_, email)| in_mailbox(email.mailbox_ids.as_ref(), inbox))
        .map(|(id, _)| id.clone())
        .collect();
    for _ in 0..random.below(20) {
        let id = &ids[random.below(ids.len() as u64) as usize];
        let keyword = if random.below(2) == 0 {
            "$seen"
        } else {
            "$flagged"
        };
        account.emails.transaction(|emails| {
            if let Some(mut email) = emails.get(id).cloned() {
                let keywords = email.keywords.get_or_insert_with(BTreeMap::new);
                if keywords.remove(keyword).is_none() {
                    keywords.insert(keyword.to_owned(), true);
                }
                emails.update(id, email);
            }
        });
    }
    for _ in 0..random.below(4) {
        let id = &ids[random.below(ids.len() as u64) as usize];
        if random.below(2) == 0 {
            account.destroy_email(id);
        } else {
            account.emails.transaction(|emails| {
                if let Some(mut email) = emails.get(id).cloned() {
                    email.mailbox_ids = Some(BTreeMap::from([(archive.clone(), true)]));
                    emails.update(id, email);
                }
            });
        }
    }
}

/// The file the child writes when the folder is open and the refresh starts.
fn marker(directory: &Path) -> PathBuf {
    directory.join("refreshing")
}

fn in_mailbox(mailbox_ids: Option<&BTreeMap<Id, bool>>, mailbox: &Id) -> bool {
    mailbox_ids.is_some_and(|ids| ids.get(mailbox) == Some(&true))
}

/// Each inbox message on the server, with its (seen, flagged) pair.
fn server_inbox(server: &MockServer, inbox: &Id) -> BTreeMap<String, (bool, bool)> {
    let account_id = server.account_id();
    let state = server.state();
    let state = state.lock().unwrap();
    let account = state.account(&account_id).unwrap();
    account
        .emails
        .iter()
        .filter(|(_, email)| in_mailbox(email.mailbox_ids.as_ref(), inbox))
        .map(|(id, email)| {
            let has = |name: &str| {
                email
                    .keywords
                    .as_ref()
                    .is_some_and(|keywords| keywords.get(name) == Some(&true))
            };
            (id.as_str().to_owned(), (has("$seen"), has("$flagged")))
        })
        .collect()
}

/// Each row of the folder with its (seen, flagged) pair, and the saved and
/// unread counts of the summary.
///
/// # Safety
///
/// `folder` must be a live folder of this provider.
unsafe fn summary_rows(folder: *mut CamelFolder) -> (BTreeMap<String, (bool, bool)>, usize, usize) {
    // SAFETY: the contract above. Each row reference is released after use,
    // and the array goes back through the free function of its accessor.
    unsafe {
        let summary: *mut CamelFolderSummary = camel_folder_get_folder_summary(folder);
        assert!(!summary.is_null(), "the folder has no summary");
        let uids = summary_dup_uids(summary);
        let mut rows = BTreeMap::new();
        for index in 0..(*uids).len as usize {
            let uid = (*(*uids).pdata.add(index)).cast::<std::ffi::c_char>();
            let info = camel_folder_summary_get(summary, uid);
            assert!(!info.is_null(), "a uid of the summary has no row");
            let flags = camel_message_info_get_flags(info);
            g_object_unref(info.cast());
            rows.insert(
                CStr::from_ptr(uid).to_string_lossy().into_owned(),
                (
                    flags & CAMEL_MESSAGE_SEEN != 0,
                    flags & CAMEL_MESSAGE_FLAGGED != 0,
                ),
            );
        }
        summary_free_uids(uids);
        let saved = camel_folder_summary_get_saved_count(summary) as usize;
        let unread = camel_folder_summary_get_unread_count(summary) as usize;
        (rows, saved, unread)
    }
}

fn open_inbox(account: &Account) -> *mut CamelFolder {
    let path = CString::new("Inbox").expect("a path with no NUL");
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live store of ours, a path alive across the call, and an
    // out-parameter that is writable and NULL.
    let folder = unsafe {
        camel_store_get_folder_sync(
            account.store,
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        )
    };
    assert!(
        !folder.is_null() && error.is_null(),
        "the inbox would not open"
    );
    folder
}

fn refresh(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: a live folder of ours, and a writable, NULL out-parameter.
    let ok = unsafe { camel_folder_refresh_info_sync(folder, ptr::null_mut(), &mut error) };
    assert_ne!(ok, GFALSE, "the inbox would not refresh");
}

/// # Safety
///
/// `folder` must be a live folder with a summary.
unsafe fn save(folder: *mut CamelFolder) {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the contract above, and a writable, NULL out-parameter.
    unsafe {
        camel_folder_summary_save(camel_folder_get_folder_summary(folder), &mut error);
        g_clear_error(&mut error);
    }
}
