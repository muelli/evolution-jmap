// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stall watchdog reports a blocked main loop with its duration and stack.
//!
//! This file is a test binary of its own, because the watchdog installs a
//! handler for a process-wide signal. Each file in `tests/` gets its own
//! process.

use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use glib_sys::{
    GFALSE, GMainContext, GTRUE, g_idle_source_new, g_main_context_iteration, g_main_context_new,
    g_main_context_unref, g_source_attach, g_source_set_callback, g_source_unref, gboolean,
    gpointer,
};
use jmap_backend_core::stall::{self, Stall};

// Wide margins, so a busy test machine does not look like a stall.
const LIMIT: Duration = Duration::from_millis(250);
const BLOCK: Duration = Duration::from_millis(1000);

/// Only one watchdog can run in a process, so each test that starts one holds this lock.
static ONE_WATCHDOG: Mutex<()> = Mutex::new(());

fn one_watchdog() -> MutexGuard<'static, ()> {
    ONE_WATCHDOG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Blocks the thread that runs it. The test looks for this frame in the stack.
#[inline(never)]
fn block_the_loop() {
    std::thread::sleep(BLOCK);
}

unsafe extern "C" fn block_once(_data: gpointer) -> gboolean {
    block_the_loop();
    GFALSE
}

unsafe extern "C" fn pause_briefly(_data: gpointer) -> gboolean {
    std::thread::sleep(LIMIT / 4);
    GFALSE
}

/// Runs one idle callback on `context`.
fn add_idle(context: *mut GMainContext, callback: unsafe extern "C" fn(gpointer) -> gboolean) {
    // SAFETY: the source is new; `g_source_attach` takes its own reference.
    unsafe {
        let source = g_idle_source_new();
        g_source_set_callback(source, Some(callback), std::ptr::null_mut(), None);
        g_source_attach(source, context);
        g_source_unref(source);
    }
}

/// Iterates `context` on this thread for `time`, also when it has no source.
fn iterate_for(context: *mut GMainContext, time: Duration) {
    let end = Instant::now() + time;
    while Instant::now() < end {
        // SAFETY: this thread is the only thread that iterates `context`.
        if unsafe { g_main_context_iteration(context, GFALSE) } == GFALSE {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Iterates `context` until the watchdog reports a stall. The report comes
/// from the loop, so a fixed time is too short on a machine with a slow disk.
fn next_stall(context: *mut GMainContext, stalls: &mpsc::Receiver<Stall>) -> Stall {
    let end = Instant::now() + Duration::from_secs(30);
    while Instant::now() < end {
        if let Ok(stall) = stalls.try_recv() {
            return stall;
        }
        iterate_for(context, Duration::from_millis(10));
    }
    panic!("the blocked loop is not reported");
}

/// Whether a frame address is in the body of `block_the_loop`.
fn in_block_the_loop(address: usize) -> bool {
    let start = block_the_loop as fn() as usize;
    (start..start + 256).contains(&address)
}

/// Whether the ThreadSanitizer runtime is linked into this test binary.
fn under_thread_sanitizer() -> bool {
    // SAFETY: the name is a NUL-terminated string, and the result is only compared.
    !unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"__tsan_init".as_ptr()) }.is_null()
}

#[test]
fn a_stall_over_the_limit_is_reported_with_its_duration_and_the_blocked_stack() {
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    iterate_for(context, Duration::from_millis(300));
    add_idle(context, pause_briefly);
    iterate_for(context, Duration::from_millis(300));
    assert!(
        watched.stalls.try_recv().is_err(),
        "a loop that runs, or pauses under the limit, has no stall"
    );

    add_idle(context, block_once);
    let stall = next_stall(context, &watched.stalls);
    assert!(
        stall.duration >= BLOCK - LIMIT / 2 && stall.duration < BLOCK * 3,
        "the stall lasted about {BLOCK:?}, reported {:?}",
        stall.duration
    );
    // ThreadSanitizer holds a signal back until the thread leaves the sleep.
    // The sample is then too late, so the stack is checked only without it.
    if !under_thread_sanitizer() {
        assert!(
            stall
                .frames
                .iter()
                .any(|frame| in_block_the_loop(frame.address)),
            "the stack of the blocked thread has `block_the_loop`: {:#?}",
            stall.frames
        );
        assert!(
            stall.frames.iter().any(|frame| frame
                .symbol
                .as_deref()
                .is_some_and(|name| name.contains("nanosleep"))),
            "the blocked thread was in a sleep: {:#?}",
            stall.frames
        );
    }
    iterate_for(context, Duration::from_millis(300));
    assert!(
        watched.stalls.try_recv().is_err(),
        "one stall gives one report"
    );
}

/// Runs one dispatch of `context`. It waits for a source to be ready.
fn dispatch_once(context: *mut GMainContext) {
    // SAFETY: this thread is the only thread that iterates `context`.
    unsafe { g_main_context_iteration(context, GTRUE) };
}

/// A watchdog on a new context that sends each stall to `stalls`.
/// The drop stops the watchdog, also when the test fails.
struct Watched {
    context: *mut GMainContext,
    watchdog: Option<stall::Watchdog>,
    stalls: mpsc::Receiver<Stall>,
}

impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.stop();
        }
        // SAFETY: the watchdog removed its source; nothing else holds the context.
        unsafe { g_main_context_unref(self.context) };
    }
}

/// Starts a watchdog on a new context.
fn watched(limit: Duration) -> Watched {
    // SAFETY: a new context, owned by the test.
    let context = unsafe { g_main_context_new() };
    let (sender, stalls) = mpsc::channel::<Stall>();
    // SAFETY: the test thread iterates `context` until the drop of `Watched` stops the watchdog.
    let watchdog = unsafe {
        stall::watch(context, limit, move |stall| {
            let _ = sender.send(stall);
        })
    };
    let watched = Watched {
        context,
        watchdog,
        stalls,
    };
    assert!(watched.watchdog.is_some(), "the watchdog starts");
    watched
}

/// The time before the loop runs for the first time is not a stall.
/// Evolution can start the watchdog before its main loop runs.
#[test]
fn the_time_before_the_first_beat_is_not_a_stall() {
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    std::thread::sleep(BLOCK);
    iterate_for(context, Duration::from_millis(300));
    assert!(
        watched.stalls.try_recv().is_err(),
        "a loop that started late has no stall"
    );
}

/// A beat comes once in each interval, so the reported stall excludes one interval.
#[test]
fn the_reported_duration_excludes_the_expected_interval() {
    // The limit gives an interval of 250 ms, a wide margin for a busy machine.
    let limit = Duration::from_secs(1);
    let interval = limit / 4;
    let block = Duration::from_secs(2);
    let _one = one_watchdog();
    let watched = watched(limit);
    let context = watched.context;

    // The block starts directly after a beat, so the gap is the block plus a few milliseconds.
    dispatch_once(context);
    dispatch_once(context);
    std::thread::sleep(block);
    dispatch_once(context);
    let stall = watched
        .stalls
        .recv_timeout(Duration::from_secs(2))
        .expect("the blocked loop is reported");
    assert!(
        stall.duration >= block - interval - interval / 2 && stall.duration < block - interval / 2,
        "a gap of {block:?} is a stall of about {:?}, reported {:?}",
        block - interval,
        stall.duration
    );
}

#[test]
fn the_limit_comes_from_a_number_of_milliseconds() {
    assert_eq!(stall::limit(Some("200")), Some(Duration::from_millis(200)));
    assert_eq!(stall::limit(Some(" 50 ")), Some(Duration::from_millis(50)));
    assert_eq!(stall::limit(None), None);
    assert_eq!(stall::limit(Some("")), None);
    assert_eq!(stall::limit(Some("0")), None);
    assert_eq!(stall::limit(Some("fast")), None);
}

/// A mapped file page that is not in memory, so the first read of it is a major page fault.
struct ColdPage {
    address: *mut libc::c_void,
    length: usize,
}

impl ColdPage {
    /// Maps a new file on disk and drops its pages from the page cache.
    /// `None` when the system keeps them, for example on a tmpfs.
    fn new() -> Option<ColdPage> {
        use std::io::Write;
        use std::os::fd::AsRawFd;

        // Tests run in parallel threads of one process, so each page gets its own file.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("stall-cold-page-{}-{number}", std::process::id()));
        let length = 64 * 4096;
        let mut file = std::fs::File::create(&path).ok()?;
        file.write_all(&vec![7u8; length]).ok()?;
        file.sync_all().ok()?;
        drop(file);
        let file = std::fs::File::open(&path).ok()?;
        let _ = std::fs::remove_file(&path);
        // SAFETY: a new read-only shared mapping of an open file; the mapping keeps
        // the file alive after the close. The fadvise and mincore calls only read
        // the mapping and the page cache.
        unsafe {
            let address = libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            );
            if address == libc::MAP_FAILED {
                return None;
            }
            let page = ColdPage { address, length };
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
            let mut resident = vec![0u8; length / 4096];
            if libc::mincore(address, length, resident.as_mut_ptr()) != 0
                || resident.iter().any(|flags| flags & 1 != 0)
            {
                return None;
            }
            Some(page)
        }
    }
}

impl Drop for ColdPage {
    fn drop(&mut self) {
        // SAFETY: `new` made this mapping, and nothing uses it after the drop.
        unsafe { libc::munmap(self.address, self.length) };
    }
}

/// The mapping that `read_cold_page_and_block` reads.
static COLD_PAGE: std::sync::atomic::AtomicPtr<u8> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

unsafe extern "C" fn read_cold_page_and_block(_data: gpointer) -> gboolean {
    let page = COLD_PAGE.load(std::sync::atomic::Ordering::Acquire);
    // SAFETY: the test keeps the mapping until the loop ran this callback.
    let _ = unsafe { std::ptr::read_volatile(page) };
    block_the_loop();
    GFALSE
}

/// A host that is short of memory makes the loop wait for pages from the disk.
/// The report counts these major page faults, so a reader can tell such a
/// stall from a stall in the code on the stack.
#[test]
fn a_stall_reports_the_major_page_faults_of_the_loop_thread() {
    let Some(page) = ColdPage::new() else {
        eprintln!("skipped: the system keeps the pages of the file in memory");
        return;
    };
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    iterate_for(context, Duration::from_millis(300));
    add_idle(context, block_once);
    let plain = next_stall(context, &watched.stalls);

    COLD_PAGE.store(page.address.cast(), std::sync::atomic::Ordering::Release);
    add_idle(context, read_cold_page_and_block);
    let paging = next_stall(context, &watched.stalls);
    drop(page);

    assert_eq!(plain.major_faults, 0, "a sleep reads no page from the disk");
    assert!(
        paging.major_faults >= 1,
        "the read of a page that is not in memory is a major fault: {paging:?}"
    );
}

/// The first report counts only the faults after the first beat. The faults
/// of the thread before the watchdog started are not part of any stall.
#[test]
fn the_first_report_counts_no_page_fault_from_before_the_watchdog() {
    let Some(page) = ColdPage::new() else {
        eprintln!("skipped: the system keeps the pages of the file in memory");
        return;
    };
    // SAFETY: `new` mapped the page, and the page lives until the drop below.
    let _ = unsafe { std::ptr::read_volatile(page.address.cast::<u8>()) };
    drop(page);
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    std::thread::sleep(BLOCK);
    iterate_for(context, Duration::from_millis(300));
    add_idle(context, block_once);
    let first = next_stall(context, &watched.stalls);

    assert_eq!(
        first.major_faults, 0,
        "the read before the watchdog started is no fault of this stall: {first:?}"
    );
}

/// Blocks the loop with all signals held, like a thread in a wait that a
/// signal cannot break. `release` says if the mask goes back before the return.
#[inline(never)]
fn block_with_signals_held(release: bool) {
    // SAFETY: plain signal sets on this stack; the mask belongs to this thread.
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_BLOCK, &all, std::ptr::null_mut());
        std::thread::sleep(BLOCK);
        if release {
            libc::pthread_sigmask(libc::SIG_UNBLOCK, &all, std::ptr::null_mut());
        }
    }
}

/// Whether a frame address is in the body of `block_with_signals_held`.
fn in_block_with_signals_held(address: usize) -> bool {
    let start = block_with_signals_held as fn(bool) as usize;
    (start..start + 512).contains(&address)
}

unsafe extern "C" fn block_and_release_late(_data: gpointer) -> gboolean {
    block_with_signals_held(true);
    GFALSE
}

unsafe extern "C" fn block_and_keep_signals_held(_data: gpointer) -> gboolean {
    block_with_signals_held(false);
    GFALSE
}

/// A thread in a long wait runs the handler only after the wait. The
/// request stays open until the stall ends, so a late handler still gives
/// the stack. The state of the thread comes from the time of the stall.
#[test]
fn a_handler_that_runs_late_in_the_stall_still_gives_the_stack() {
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    iterate_for(context, Duration::from_millis(300));
    add_idle(context, block_and_release_late);
    let stall = next_stall(context, &watched.stalls);

    assert!(
        stall
            .frames
            .iter()
            .any(|frame| in_block_with_signals_held(frame.address)),
        "the late handler gives the stack of the stalled code: {:#?}",
        stall.frames
    );
    let state = stall.thread_state.expect("the state taken in the stall");
    assert_eq!(state.state, 'S', "the thread slept in the stall: {state:?}");
}

/// A stall that ends before the handler runs has no stack, but the state of
/// the thread in the stall. The beat gives up the request, so the next stall
/// gets a request and a stack of its own.
#[test]
fn a_stall_with_no_stack_gives_the_state_and_the_next_stall_its_own_request() {
    let _one = one_watchdog();
    let watched = watched(LIMIT);
    let context = watched.context;

    iterate_for(context, Duration::from_millis(300));
    add_idle(context, block_and_keep_signals_held);
    let held = next_stall(context, &watched.stalls);
    add_idle(context, block_and_release_late);
    let next = next_stall(context, &watched.stalls);

    assert!(held.frames.is_empty(), "no handler ran: {:#?}", held.frames);
    let state = held.thread_state.expect("the state taken in the stall");
    assert_eq!(state.state, 'S', "the thread slept in the stall: {state:?}");
    assert!(
        next.frames
            .iter()
            .any(|frame| in_block_with_signals_held(frame.address)),
        "the next stall has its own stack: {:#?}",
        next.frames
    );
}

/// A test that fails with a running watchdog stops it, so the next test can start one.
#[test]
fn a_failed_test_stops_its_watchdog() {
    let _one = one_watchdog();
    let failed = std::panic::catch_unwind(|| {
        let _watched = watched(LIMIT);
        panic!("a failed test");
    });
    assert!(failed.is_err());
    let _watched = watched(LIMIT);
}
