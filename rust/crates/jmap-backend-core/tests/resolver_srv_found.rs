// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// These tests replace the process-wide default `GResolver` with a fake that
// finds an SRV record. Thus they have their own binary: a real lookup in
// another test of the same process would reach the fake.

//! An SRV lookup that finds a record, through a fake `GResolver`.

use std::ffi::{CStr, c_char};
use std::ptr;
use std::sync::Once;

use gio_sys::{GCancellable, GResolver, GResolverClass};
use glib_sys::{GError, GList, gpointer};
use jmap_backend_core::resolver::SystemResolver;
use jmap_client::resolver::{Resolver, SrvTarget};

/// The only name the fake resolver finds.
const RRNAME: &CStr = c"_jmap._tcp.example.org";

/// A long target name, so that a leaked list is clear above the noise.
const TARGET_HOST: &CStr = c"jmap-target-of-the-fake-resolver-in-the-srv-lookup-test.example.org";
const TARGET_PORT: u16 = 8443;

/// Gives one target for [`RRNAME`], and a not-found error for each other name.
unsafe extern "C" fn lookup_service(
    _resolver: *mut GResolver,
    rrname: *const c_char,
    _cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> *mut GList {
    // SAFETY: GLib gives the record name as a valid NUL-terminated string.
    if unsafe { CStr::from_ptr(rrname) } != RRNAME {
        // SAFETY: `error` is the caller's error location; the message is a static string.
        unsafe {
            glib_sys::g_set_error_literal(
                error,
                gio_sys::g_resolver_error_quark(),
                gio_sys::G_RESOLVER_ERROR_NOT_FOUND,
                c"no SRV record in the fake resolver".as_ptr(),
            );
        }
        return ptr::null_mut();
    }
    // SAFETY: the host is a static string; the new target and the list are
    // transfer-full, as `lookup_service` must return them.
    unsafe {
        let target = gio_sys::g_srv_target_new(TARGET_HOST.as_ptr(), TARGET_PORT, 0, 0);
        glib_sys::g_list_append(ptr::null_mut(), target.cast())
    }
}

unsafe extern "C" fn class_init(class: gpointer, _data: gpointer) {
    // SAFETY: the type below is a subclass of `GResolver`, so its class
    // structure starts with `GResolverClass`.
    unsafe { (*class.cast::<GResolverClass>()).lookup_service = Some(lookup_service) };
}

/// Makes a fake resolver the process-wide default, once.
fn install_fake_resolver() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let class_size = u32::try_from(size_of::<GResolverClass>()).unwrap();
        let instance_size = u32::try_from(size_of::<GResolver>()).unwrap();
        // SAFETY: the class and instance sizes are those of the parent, and
        // `class_init` only sets a vfunc of the parent class. `set_default`
        // takes its own reference, so the unref drops only this one.
        unsafe {
            let fake = gobject_sys::g_type_register_static_simple(
                gio_sys::g_resolver_get_type(),
                c"JmapTestSrvFoundResolver".as_ptr(),
                class_size,
                Some(class_init),
                instance_size,
                None,
                0,
            );
            let resolver =
                gobject_sys::g_object_new_with_properties(fake, 0, ptr::null_mut(), ptr::null());
            gio_sys::g_resolver_set_default(resolver.cast());
            gobject_sys::g_object_unref(resolver);
        }
    });
}

fn expected_target() -> SrvTarget {
    SrvTarget {
        host: TARGET_HOST.to_str().unwrap().to_owned(),
        port: TARGET_PORT,
    }
}

#[test]
fn a_found_srv_record_gives_its_host_and_port() {
    install_fake_resolver();
    assert_eq!(
        SystemResolver.lookup_srv("example.org"),
        Some(expected_target())
    );
}

#[test]
fn a_domain_with_no_record_gives_none() {
    install_fake_resolver();
    assert_eq!(SystemResolver.lookup_srv("example.net"), None);
}

/// Bytes that this process allocated and did not free, as in `resolver_retention.rs`.
fn allocated_bytes() -> u64 {
    // SAFETY: no preconditions; returns a plain struct of counters.
    unsafe { libc::mallinfo2() }.uordblks as u64
}

/// The list and the targets of each found record must be freed. A leak keeps
/// about 180 bytes per lookup, so a window of lookups grows far above the noise.
#[test]
fn repeated_found_records_free_their_targets() {
    install_fake_resolver();
    const LOOKUPS: u64 = 1024;
    const WINDOWS: usize = 6;
    const NOISE_FLOOR: u64 = 32 * 1024;
    let mut retained = Vec::with_capacity(WINDOWS);
    for _ in 0..WINDOWS {
        let before = allocated_bytes();
        for _ in 0..LOOKUPS {
            assert_eq!(
                SystemResolver.lookup_srv("example.org"),
                Some(expected_target())
            );
        }
        let growth = allocated_bytes().saturating_sub(before);
        if growth <= NOISE_FLOOR {
            return;
        }
        retained.push(growth);
    }
    panic!(
        "no window of {LOOKUPS} found lookups stayed under the {NOISE_FLOOR}-byte noise floor; \
         bytes retained per window: {retained:?}"
    );
}
