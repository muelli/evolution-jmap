// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! With the env var set, `start_from_env` starts the watchdog on the default
//! main context, and a stall goes to the log with its stack.
//!
//! The test runs again as a child process with the env var set, so that no
//! test changes the environment of a running process.

use std::process::Command;
use std::time::{Duration, Instant};

use glib_sys::{
    GFALSE, g_idle_source_new, g_main_context_default, g_main_context_iteration, g_source_attach,
    g_source_set_callback, g_source_unref, gboolean, gpointer,
};
use jmap_backend_core::stall::{self, STALL_ENV_VAR};
use jmap_tracing_capture::capture;
use tracing::Level;

const CHILD_ENV: &str = "JMAP_CORE_STALL_FROM_ENV_CHILD";
const BLOCK: Duration = Duration::from_millis(600);

unsafe extern "C" fn block_once(_data: gpointer) -> gboolean {
    std::thread::sleep(BLOCK);
    GFALSE
}

/// Iterates the default main context on this thread for `time`.
fn iterate_default_for(time: Duration) {
    // SAFETY: the default context lives for the process.
    let context = unsafe { g_main_context_default() };
    let end = Instant::now() + time;
    while Instant::now() < end {
        // SAFETY: only this thread iterates the default context in the child.
        if unsafe { g_main_context_iteration(context, GFALSE) } == GFALSE {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Whether the ThreadSanitizer runtime is linked into this test binary.
fn under_thread_sanitizer() -> bool {
    // SAFETY: the name is a NUL-terminated string, and the result is only compared.
    !unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"__tsan_init".as_ptr()) }.is_null()
}

fn run_child() {
    let (_, events) = capture(|| {
        stall::start_from_env();
        stall::start_from_env();
        iterate_default_for(Duration::from_millis(200));
        // SAFETY: the source is new; `g_source_attach` takes its own reference.
        unsafe {
            let source = g_idle_source_new();
            g_source_set_callback(source, Some(block_once), std::ptr::null_mut(), None);
            g_source_attach(source, std::ptr::null_mut());
            g_source_unref(source);
        }
        iterate_default_for(BLOCK + Duration::from_millis(300));
    });
    let messages = |level: Level| -> Vec<String> {
        events
            .iter()
            .filter(|(at, name, _)| *at == level && name == "message")
            .map(|(_, _, value)| value.clone())
            .collect()
    };
    assert_eq!(
        messages(Level::INFO),
        vec!["stall watchdog on: limit 100 ms".to_owned()],
        "one start: {events:#?}"
    );
    let warnings = messages(Level::WARN);
    assert_eq!(
        warnings.len(),
        1,
        "one stall gives one warning: {events:#?}"
    );
    assert!(
        warnings[0].starts_with("main loop blocked for at least "),
        "{warnings:?}"
    );
    if !under_thread_sanitizer() {
        assert!(
            warnings[0].contains("stack of the blocked thread:\n  0x")
                && warnings[0].contains("nanosleep"),
            "the warning shows the frames: {warnings:?}"
        );
    }
}

#[test]
fn start_from_env_logs_a_stall_with_its_stack() {
    if std::env::var_os(CHILD_ENV).is_some() {
        run_child();
        return;
    }
    let exe = std::env::current_exe().expect("the path of this test binary");
    let output = Command::new(exe)
        .args([
            "--exact",
            "start_from_env_logs_a_stall_with_its_stack",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env(STALL_ENV_VAR, "100")
        .output()
        .expect("a child test process");
    assert!(
        output.status.success(),
        "child failed ({:?})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
