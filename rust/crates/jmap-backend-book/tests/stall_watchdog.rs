// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verifies that loading the address book module starts the main-loop stall
//! watchdog when `EVOLUTION_JMAP_STALL_MS` is set.
//!
//! Spawns a fresh child invocation of this test binary so `EVOLUTION_JMAP_STALL_MS`
//! is in the child's environment from startup, without mutating process state.

use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use glib_sys::{
    GFALSE, g_idle_source_new, g_main_context_default, g_main_context_iteration, g_source_attach,
    g_source_set_callback, g_source_unref, gboolean, gpointer,
};
use gobject_sys::{GTypeModule, g_object_new, g_type_module_use};
use jmap_backend_book::module::{load, unload};
use jmap_backend_core::stall::STALL_ENV_VAR;
use jmap_backend_core::subclass::register_static;
use jmap_backend_core::test_module;
use jmap_tracing_capture::capture;
use tracing::Level;

const CHILD_ENV: &str = "JMAP_BOOK_STALL_WATCHDOG_CHILD";
const LIMIT_MS: u64 = 100;
const BLOCK: Duration = Duration::from_millis(450);

static BLOCKED: AtomicBool = AtomicBool::new(false);

test_module!(
    TestModule,
    c"JmapBookStallWatchdogTestModule",
    load = load,
    unload = unload
);

unsafe extern "C" fn block_once(_data: gpointer) -> gboolean {
    std::thread::sleep(BLOCK);
    BLOCKED.store(true, Ordering::Release);
    GFALSE
}

/// Iterates the default context for `time`, and at least once.
fn iterate_default_for(time: Duration) {
    // SAFETY: `g_main_context_default` returns the process's global default context.
    let context = unsafe { g_main_context_default() };
    let end = Instant::now() + time;
    loop {
        // SAFETY: only this test thread iterates the default context in this child process.
        if unsafe { g_main_context_iteration(context, GFALSE) } == GFALSE {
            std::thread::sleep(Duration::from_millis(2));
        }
        if Instant::now() >= end {
            break;
        }
    }
}

fn run_child() {
    let (_, events) = capture(|| {
        let gtype = register_static::<TestModule>();
        assert_ne!(gtype, 0, "stand-in module type did not register");

        // SAFETY: `gtype` is registered and `GTypeModule` takes no construct properties.
        let module = unsafe { g_object_new(gtype, ptr::null()) }.cast::<GTypeModule>();
        assert!(!module.is_null(), "g_object_new returned NULL");

        // SAFETY: `module` is a live `GTypeModule` pointer.
        assert_ne!(
            unsafe { g_type_module_use(module) },
            GFALSE,
            "module failed to load"
        );

        // Let the watchdog record its initial beat on this thread.
        iterate_default_for(Duration::from_millis(150));

        // Block the default main loop longer than `LIMIT_MS`.
        // SAFETY: `g_idle_source_new` creates a new source; `g_source_attach` takes a ref.
        unsafe {
            let source = g_idle_source_new();
            g_source_set_callback(source, Some(block_once), ptr::null_mut(), None);
            g_source_attach(source, ptr::null_mut());
            g_source_unref(source);
        }

        // The next beat reports the stall. Count its time from the end of the block, which can be late.
        while !BLOCKED.load(Ordering::Acquire) {
            iterate_default_for(Duration::ZERO);
        }
        iterate_default_for(Duration::from_millis(250));
    });

    let armed = events.iter().any(|(level, name, value)| {
        *level == Level::INFO && name == "message" && value.contains("stall watchdog on")
    });
    assert!(
        armed,
        "module load did not arm the stall watchdog when {STALL_ENV_VAR} was set; captured: {events:#?}"
    );

    let warned = events.iter().any(|(level, name, value)| {
        *level == Level::WARN
            && name == "message"
            && value.contains("main loop blocked for at least")
    });
    assert!(
        warned,
        "blocking the default main loop after module load emitted no stall warning; captured: {events:#?}"
    );
}

#[test]
fn module_load_starts_the_stall_watchdog_from_env() {
    if std::env::var_os(CHILD_ENV).is_some() {
        run_child();
        return;
    }

    let exe = std::env::current_exe().expect("current test binary path");
    let output = Command::new(exe)
        .args([
            "--exact",
            "module_load_starts_the_stall_watchdog_from_env",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env(STALL_ENV_VAR, LIMIT_MS.to_string())
        .output()
        .expect("spawn child test process");

    assert!(
        output.status.success(),
        "child failed ({:?})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
