// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A watchdog that reports a blocked main loop, for soak and scale runs.
//!
//! The watchdog is off by default. Set [`STALL_ENV_VAR`] to a number of
//! milliseconds to turn it on in each process that loads a module of this
//! repository. A stall is a time over that limit in which the main loop
//! dispatches nothing. The user sees it as a frozen window.
//!
//! ## How it measures
//!
//! A timeout source on the main context records the time of each beat. A
//! watcher thread looks at the last beat. When the loop is blocked for longer
//! than the limit, the watcher sends a signal to the thread that runs the
//! loop. The signal handler records the stack of that thread. At the next
//! beat, the loop thread reports the stall: its duration and that stack.
//!
//! A thread in an uninterruptible wait, for example for the disk, runs the
//! handler only after the wait. The request for a sample stays open until the
//! stall ends, so such a late handler still gives a stack. When the handler
//! does not run in 100 ms, the watcher also reads the state of the
//! thread from `/proc`, during the stall.
//!
//! The frames are return addresses with the object file and the nearest
//! dynamic symbol. Rust code in a module has few dynamic symbols. To find the
//! function, give the offset in the object file to `addr2line`.
//!
//! ## Limits
//!
//! The handler calls glibc's `backtrace`, which reads the unwind tables
//! under the dynamic loader's lock. A thread that is blocked inside
//! `dlopen` then waits for itself. Use the watchdog only for test runs.
//! One watchdog per process: the signal is process-wide, and the copy of
//! this crate in each module has its own statics.

use std::ffi::{CStr, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use glib_sys::{
    GMainContext, GSource, g_source_attach, g_source_destroy, g_source_set_callback,
    g_source_unref, g_timeout_source_new, gboolean, gpointer,
};

/// The env var that turns the watchdog on, e.g. `EVOLUTION_JMAP_STALL_MS=200`.
pub const STALL_ENV_VAR: &str = "EVOLUTION_JMAP_STALL_MS";

/// The most frames that one stack sample keeps.
const MAX_FRAMES: usize = 64;

/// The time that the watcher waits for the handler before it reads the state of the thread.
const SAMPLE_WAIT: Duration = Duration::from_millis(100);

/// The states of [`SAMPLE`].
const IDLE: u8 = 0;
const REQUESTED: u8 = 1;
const WRITING: u8 = 2;
const TAKEN: u8 = 3;

/// Whether a watchdog of this copy of the crate runs.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// The handshake between the watcher thread, the handler and the beat.
static SAMPLE: AtomicU8 = AtomicU8::new(IDLE);

/// The stack sample that the handler writes. Only the loop thread reads it.
static FRAME_COUNT: AtomicUsize = AtomicUsize::new(0);
static FRAMES: [AtomicUsize; MAX_FRAMES] = [const { AtomicUsize::new(0) }; MAX_FRAMES];

unsafe extern "C" {
    /// glibc's `backtrace(3)`, from `<execinfo.h>`.
    fn backtrace(buffer: *mut *mut c_void, size: c_int) -> c_int;
}

/// One frame of the stack of a blocked thread.
#[derive(Debug, Clone)]
pub struct Frame {
    /// The return address, or the address of the interrupted instruction.
    pub address: usize,
    /// The object file that holds the address.
    pub object: Option<String>,
    /// The offset of the address in the object file.
    pub offset: usize,
    /// The nearest dynamic symbol at or below the address.
    pub symbol: Option<String>,
}

impl std::fmt::Display for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let object = self.object.as_deref().unwrap_or("?");
        write!(f, "{:#x} {object}+{:#x}", self.address, self.offset)?;
        if let Some(symbol) = &self.symbol {
            write!(f, " ({symbol})")?;
        }
        Ok(())
    }
}

/// The state of the blocked thread, read from `/proc` during the stall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadState {
    /// The state letter of `/proc/<pid>/task/<tid>/stat`, for example `D` for
    /// an uninterruptible wait or `S` for a sleep.
    pub state: char,
    /// The kernel function that the thread waits in, when the kernel tells it.
    pub wchan: Option<String>,
}

impl std::fmt::Display for ThreadState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.state)?;
        if let Some(wchan) = &self.wchan {
            write!(f, " ({wchan})")?;
        }
        Ok(())
    }
}

/// A time in which the main loop dispatched nothing.
#[derive(Debug, Clone)]
pub struct Stall {
    /// The time that the loop was blocked, at least.
    pub duration: Duration,
    /// The stack of the blocked thread, innermost first. Empty when the
    /// handler did not run before the stall ended, for example with the signal blocked.
    pub frames: Vec<Frame>,
    /// The major page faults of the loop thread in the stall. Each one waited
    /// for a read from the disk, which points to a host that is short of memory.
    pub major_faults: u64,
    /// The state of the blocked thread when the handler did not run in
    /// 100 ms. `None` when the handler ran in time.
    pub thread_state: Option<ThreadState>,
}

/// The limit in [`STALL_ENV_VAR`]: a positive number of milliseconds.
pub fn limit(value: Option<&str>) -> Option<Duration> {
    match value?.trim().parse::<u64>() {
        Ok(0) | Err(_) => None,
        Ok(milliseconds) => Some(Duration::from_millis(milliseconds)),
    }
}

/// Starts a watchdog on the default main context when [`STALL_ENV_VAR`] is
/// set. Each stall goes to the log as a warning. Call it more than once: only
/// the first call does something.
pub fn start_from_env() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let Some(limit) = limit(std::env::var(STALL_ENV_VAR).ok().as_deref()) else {
            return;
        };
        // SAFETY: null is the default main context, which runs until the process ends.
        if let Some(watchdog) = unsafe { watch(std::ptr::null_mut(), limit, log_stall) } {
            // The default main context runs until the process ends.
            std::mem::forget(watchdog);
            tracing::info!("stall watchdog on: limit {} ms", limit.as_millis());
        }
    });
}

fn log_stall(stall: Stall) {
    let frames: Vec<String> = stall.frames.iter().map(Frame::to_string).collect();
    let state = stall
        .thread_state
        .as_ref()
        .map(|state| format!(", thread state {state}"))
        .unwrap_or_default();
    tracing::warn!(
        stall_ms = stall.duration.as_millis() as u64,
        "main loop blocked for at least {} ms, {} major page faults{state}; stack of the blocked thread:\n  {}",
        stall.duration.as_millis(),
        stall.major_faults,
        frames.join("\n  ")
    );
}

/// The state that the beat and the watcher thread share.
struct Shared {
    start: Instant,
    interval: Duration,
    limit: Duration,
    /// The time of the last beat, in nanoseconds after `start`.
    last_beat: AtomicU64,
    /// The number of beats so far.
    beats: AtomicU64,
    /// The major page faults of the loop thread at the last beat.
    major_faults: AtomicU64,
    /// One more than the beat count that the last sample belongs to; 0 for none.
    sampled: AtomicU64,
    /// The thread that runs the loop, known after the first beat.
    thread: OnceLock<libc::pthread_t>,
    /// The kernel id of the thread that runs the loop, known after the first beat.
    tid: OnceLock<libc::pid_t>,
    /// The state that the watcher read in a stall, with the tag of [`Shared::sampled`].
    thread_state: Mutex<Option<(u64, ThreadState)>>,
    stop: AtomicBool,
    report: Box<dyn Fn(Stall) + Send + Sync>,
}

impl Shared {
    fn now(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// A running watchdog. [`Watchdog::stop`] ends it.
pub struct Watchdog {
    shared: Arc<Shared>,
    source: *mut GSource,
    watcher: Option<JoinHandle<()>>,
    previous: libc::sigaction,
}

/// Starts a watchdog on `context` (null for the default main context).
///
/// `report` runs on the thread that runs the loop, once for each stall over
/// `limit`. Returns `None` when a watchdog already runs in this process, or
/// when another component uses the signal.
///
/// # Safety
///
/// `context` must be null or a live `GMainContext`. One thread must iterate
/// it until [`Watchdog::stop`] returns, and that thread must stay alive.
pub unsafe fn watch(
    context: *mut GMainContext,
    limit: Duration,
    report: impl Fn(Stall) + Send + Sync + 'static,
) -> Option<Watchdog> {
    if ACTIVE.swap(true, Ordering::AcqRel) {
        return None;
    }
    let Some(previous) = install_handler() else {
        ACTIVE.store(false, Ordering::Release);
        tracing::info!("stall watchdog not started here: its signal already has a handler");
        return None;
    };
    let interval = (limit / 4).clamp(Duration::from_millis(5), Duration::from_secs(1));
    let shared = Arc::new(Shared {
        start: Instant::now(),
        interval,
        limit,
        last_beat: AtomicU64::new(0),
        beats: AtomicU64::new(0),
        major_faults: AtomicU64::new(0),
        sampled: AtomicU64::new(0),
        thread: OnceLock::new(),
        tid: OnceLock::new(),
        thread_state: Mutex::new(None),
        stop: AtomicBool::new(false),
        report: Box::new(report),
    });
    let milliseconds = u32::try_from(interval.as_millis()).unwrap_or(u32::MAX);
    // SAFETY: the source is new. Its callback data is a strong reference that
    // `release` drops when GLib destroys the source. `context` is null or a
    // live context, by the contract of this function.
    let source = unsafe {
        let source = g_timeout_source_new(milliseconds);
        g_source_set_callback(
            source,
            Some(beat),
            Arc::into_raw(Arc::clone(&shared)) as gpointer,
            Some(release),
        );
        g_source_attach(source, context);
        source
    };
    let watcher_shared = Arc::clone(&shared);
    let watcher = std::thread::Builder::new()
        .name("jmap-stall-watchdog".into())
        .spawn(move || run_watcher(&watcher_shared))
        .ok();
    Some(Watchdog {
        shared,
        source,
        watcher,
        previous,
    })
}

impl Watchdog {
    /// Stops the watcher, removes the beat and gives the signal back.
    pub fn stop(mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        // SAFETY: `source` is the source that `watch` attached; this is the
        // reference that `watch` kept. `previous` came from `sigaction`.
        unsafe {
            g_source_destroy(self.source);
            g_source_unref(self.source);
            libc::sigaction(signal(), &self.previous, std::ptr::null_mut());
        }
        SAMPLE.store(IDLE, Ordering::Release);
        ACTIVE.store(false, Ordering::Release);
    }
}

/// The signal that asks the loop thread for a stack sample.
fn signal() -> c_int {
    libc::SIGRTMIN() + 5
}

/// Installs [`take_sample`] for [`signal`] if nothing else handles it.
/// Returns the disposition to restore.
fn install_handler() -> Option<libc::sigaction> {
    // SAFETY: `sigaction` reads and writes plain structs that live on this stack.
    unsafe {
        let mut previous: libc::sigaction = std::mem::zeroed();
        if libc::sigaction(signal(), std::ptr::null(), &mut previous) != 0
            || previous.sa_sigaction != libc::SIG_DFL
        {
            return None;
        }
        // The first call of `backtrace` loads libgcc_s. Do it here, not in the handler.
        let mut warm_up = [std::ptr::null_mut(); 4];
        backtrace(warm_up.as_mut_ptr(), warm_up.len() as c_int);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = take_sample as extern "C" fn(c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(signal(), &action, std::ptr::null_mut()) != 0 {
            return None;
        }
        Some(previous)
    }
}

/// The signal handler: records the stack of the thread that it interrupts.
extern "C" fn take_sample(_signal: c_int) {
    if SAMPLE
        .compare_exchange(REQUESTED, WRITING, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    // SAFETY: `backtrace` writes at most `MAX_FRAMES` pointers to the buffer.
    // errno belongs to the interrupted code, so the handler restores it.
    unsafe {
        let errno = *libc::__errno_location();
        let mut buffer = [std::ptr::null_mut(); MAX_FRAMES];
        let count = backtrace(buffer.as_mut_ptr(), MAX_FRAMES as c_int).max(0) as usize;
        for (slot, frame) in FRAMES.iter().zip(buffer.iter().take(count)) {
            slot.store(*frame as usize, Ordering::Relaxed);
        }
        FRAME_COUNT.store(count.min(MAX_FRAMES), Ordering::Relaxed);
        *libc::__errno_location() = errno;
    }
    SAMPLE.store(TAKEN, Ordering::Release);
}

/// The beat on the loop thread. Reports a stall when the gap is too long.
unsafe extern "C" fn beat(data: gpointer) -> gboolean {
    // SAFETY: `data` is the strong reference that `watch` gave to the source.
    let shared = unsafe { &*(data as *const Shared) };
    // SAFETY: `pthread_self` and `gettid` have no preconditions.
    let (thread, tid) = unsafe { (libc::pthread_self(), libc::gettid()) };
    shared.thread.get_or_init(|| thread);
    shared.tid.get_or_init(|| tid);
    let now = shared.now();
    let previous = shared.last_beat.swap(now, Ordering::AcqRel);
    let count = shared.beats.fetch_add(1, Ordering::AcqRel);
    let faults = thread_major_faults();
    let previous_faults = shared.major_faults.swap(faults, Ordering::AcqRel);
    // The stall ends here. A handler that runs after this line writes nothing.
    // The handler runs on this thread, so it cannot be in the middle of a write.
    let _ = SAMPLE.compare_exchange(REQUESTED, IDLE, Ordering::AcqRel, Ordering::Acquire);
    let wanted = shared.sampled.load(Ordering::Acquire) == count + 1;
    let frames = take_frames(wanted);
    let thread_state = shared
        .thread_state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .filter(|(tag, _)| wanted && *tag == count + 1)
        .map(|(_, state)| state);
    let blocked =
        Duration::from_nanos(now.saturating_sub(previous)).saturating_sub(shared.interval);
    if count > 0 && blocked > shared.limit {
        crate::trampoline::guard("stall report", (), || {
            (shared.report)(Stall {
                duration: blocked,
                frames,
                major_faults: faults.saturating_sub(previous_faults),
                thread_state,
            })
        });
    }
    glib_sys::GTRUE
}

/// The major page faults of the calling thread so far, 0 when unknown.
fn thread_major_faults() -> u64 {
    // SAFETY: `rusage` holds only integers, so all zero bits are a valid value,
    // and `getrusage` writes only to it.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_THREAD, &mut usage) != 0 {
            return 0;
        }
        usage
    };
    u64::try_from(usage.ru_majflt).unwrap_or(0)
}

/// Returns the sample of the handler when `wanted`, and makes room for the next one.
fn take_frames(wanted: bool) -> Vec<Frame> {
    if SAMPLE.load(Ordering::Acquire) != TAKEN {
        return Vec::new();
    }
    let count = FRAME_COUNT.load(Ordering::Relaxed);
    let addresses: Vec<usize> = FRAMES
        .iter()
        .take(count)
        .map(|slot| slot.load(Ordering::Relaxed))
        .collect();
    SAMPLE.store(IDLE, Ordering::Release);
    if wanted {
        addresses.into_iter().map(describe).collect()
    } else {
        Vec::new()
    }
}

/// Names the object file and the nearest dynamic symbol of `address`.
fn describe(address: usize) -> Frame {
    let mut frame = Frame {
        address,
        object: None,
        offset: address,
        symbol: None,
    };
    // SAFETY: `Dl_info` holds only pointers and integers, so all zero bits are a valid value.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: `dladdr` fills `info` and accepts any address.
    let found = unsafe { libc::dladdr(address as *const c_void, &mut info) };
    if found == 0 {
        return frame;
    }
    if !info.dli_fname.is_null() {
        // SAFETY: a non-null `dli_fname` is a string that the loader keeps.
        let path = unsafe { CStr::from_ptr(info.dli_fname) }.to_string_lossy();
        frame.object = Some(path.rsplit('/').next().unwrap_or(&path).to_owned());
        frame.offset = address.wrapping_sub(info.dli_fbase as usize);
    }
    if !info.dli_sname.is_null() {
        // SAFETY: a non-null `dli_sname` is a string that the loader keeps.
        let name = unsafe { CStr::from_ptr(info.dli_sname) }.to_string_lossy();
        let into = address.wrapping_sub(info.dli_saddr as usize);
        frame.symbol = Some(format!("{name}+{into:#x}"));
    }
    frame
}

/// Drops the strong reference of the beat source.
unsafe extern "C" fn release(data: gpointer) {
    // SAFETY: `data` is the pointer that `Arc::into_raw` made in `watch`.
    drop(unsafe { Arc::from_raw(data as *const Shared) });
}

/// The watcher thread: asks for a stack sample once in each long stall.
fn run_watcher(shared: &Shared) {
    while !shared.stop.load(Ordering::Acquire) {
        std::thread::sleep(shared.interval);
        let Some(&thread) = shared.thread.get() else {
            continue;
        };
        // Read the count before the time, so a beat in between looks short.
        let count = shared.beats.load(Ordering::Acquire);
        let since = shared
            .now()
            .saturating_sub(shared.last_beat.load(Ordering::Acquire));
        if Duration::from_nanos(since) <= shared.limit + shared.interval
            || shared.sampled.load(Ordering::Acquire) == count + 1
        {
            continue;
        }
        if SAMPLE
            .compare_exchange(IDLE, REQUESTED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            continue;
        }
        shared.sampled.store(count + 1, Ordering::Release);
        // SAFETY: `thread` runs the loop. The loop of a watchdog outlives the
        // watchdog, and `stop` joins this thread.
        unsafe { libc::pthread_kill(thread, signal()) };
        let deadline = Instant::now() + SAMPLE_WAIT;
        while SAMPLE.load(Ordering::Acquire) != TAKEN && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        // The request stays open: the next beat gives it up.
        if SAMPLE.load(Ordering::Acquire) != TAKEN
            && let Some(state) = shared.tid.get().and_then(|&tid| read_thread_state(tid))
        {
            *shared
                .thread_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((count + 1, state));
        }
    }
}

/// Reads the state of the thread `tid` of this process from `/proc`.
fn read_thread_state(tid: libc::pid_t) -> Option<ThreadState> {
    let task = format!("/proc/self/task/{tid}");
    let stat = std::fs::read_to_string(format!("{task}/stat")).ok()?;
    let state = state_of_stat(&stat)?;
    let wchan = std::fs::read_to_string(format!("{task}/wchan"))
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty() && text != "0");
    Some(ThreadState { state, wchan })
}

/// The state letter of a `stat` line. The name of the thread is in
/// parentheses and can hold spaces and parentheses, so the state is the
/// first letter after the last `)`.
fn state_of_stat(stat: &str) -> Option<char> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.trim_start().chars().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_shows_the_object_the_offset_and_the_symbol() {
        let frame = Frame {
            address: 0x7f00_1234,
            object: Some("libjmap.so".to_owned()),
            offset: 0x1234,
            symbol: Some("e_book_backend_open+0x10".to_owned()),
        };
        assert_eq!(
            frame.to_string(),
            "0x7f001234 libjmap.so+0x1234 (e_book_backend_open+0x10)"
        );
        let unknown = Frame {
            address: 0x10,
            object: None,
            offset: 0x10,
            symbol: None,
        };
        assert_eq!(unknown.to_string(), "0x10 ?+0x10");
    }

    #[test]
    fn the_state_comes_after_the_last_parenthesis_of_the_name() {
        assert_eq!(state_of_stat("42 (pool) S 1 42"), Some('S'));
        assert_eq!(state_of_stat("42 (a) D (b)) D 1 42"), Some('D'));
        assert_eq!(state_of_stat("42 (pool"), None);
        assert_eq!(state_of_stat("42 (pool)"), None);
    }

    #[test]
    fn a_thread_state_shows_its_letter_and_its_wait() {
        let state = ThreadState {
            state: 'D',
            wchan: Some("folio_wait_bit_common".to_owned()),
        };
        assert_eq!(state.to_string(), "D (folio_wait_bit_common)");
        let plain = ThreadState {
            state: 'S',
            wchan: None,
        };
        assert_eq!(plain.to_string(), "S");
    }

    #[test]
    fn a_frame_names_the_object_file_of_its_address() {
        let address = describe as fn(usize) -> Frame as usize;
        let frame = describe(address);
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            frame.object.as_deref(),
            exe.file_name().and_then(|name| name.to_str())
        );
        assert!(frame.offset < address, "the offset is from the file base");
    }

    /// Iterates `context` on this thread for `time`.
    fn iterate_for(context: *mut GMainContext, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            // SAFETY: this thread is the only thread that iterates `context`.
            unsafe { glib_sys::g_main_context_iteration(context, glib_sys::GFALSE) };
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    extern "C" fn other_handler(_signal: c_int) {}

    /// One test for all of these steps: the signal and [`ACTIVE`] belong to the process.
    #[test]
    fn the_watchdog_shares_its_signal_and_starts_again_after_stop() {
        let limit = Duration::from_millis(200);
        // SAFETY: a new context, owned by this test.
        let context = unsafe { glib_sys::g_main_context_new() };

        // SAFETY: plain structs on this stack.
        let mut other: libc::sigaction = unsafe { std::mem::zeroed() };
        other.sa_sigaction = other_handler as extern "C" fn(c_int) as libc::sighandler_t;
        // SAFETY: as above.
        assert_eq!(
            unsafe { libc::sigaction(signal(), &other, std::ptr::null_mut()) },
            0
        );
        // SAFETY: this thread iterates `context`.
        let taken = unsafe { watch(context, limit, |_| {}) };
        assert!(taken.is_none(), "the watchdog took a signal with a handler");
        // SAFETY: plain structs on this stack.
        let mut kept: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        unsafe { libc::sigaction(signal(), std::ptr::null(), &mut kept) };
        assert_eq!(
            kept.sa_sigaction, other.sa_sigaction,
            "the other handler stays"
        );
        other.sa_sigaction = libc::SIG_DFL;
        // SAFETY: as above.
        assert_eq!(
            unsafe { libc::sigaction(signal(), &other, std::ptr::null_mut()) },
            0
        );

        for _ in 0..2 {
            // SAFETY: this thread iterates `context` until the stop.
            let watchdog =
                unsafe { watch(context, limit, |_| {}) }.expect("the watchdog starts after a stop");
            iterate_for(context, Duration::from_millis(600));
            assert_eq!(
                watchdog.shared.sampled.load(Ordering::Acquire),
                0,
                "a running loop gets no stack sample"
            );
            watchdog.stop();
        }
        // SAFETY: the watchdog removed its source; nothing else holds the context.
        unsafe { glib_sys::g_main_context_unref(context) };
    }
}
