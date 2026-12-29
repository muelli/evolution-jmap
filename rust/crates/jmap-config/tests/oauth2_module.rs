// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests that `e_module_load` registers the `[JMAP OAuth2]` extension type of
//! this crate. `jmap-backend-collection/tests/oauth2_extension.rs` has the same
//! test for the other process that parses the account sources of this project.
//!
//! Evolution's shell process (which loads this module) parses each `ESource`
//! that it receives from the registry over D-Bus into a local `ESource`. It
//! uses the same `e_source_get_extension` name lookup as
//! `evolution-source-registry`. If the shell has not registered the
//! `[JMAP OAuth2]` extension type before it parses the source of an OAuth2
//! account, this process also silently ignores the group. The account editor
//! (`insert_widgets`, `commit_changes`) runs in this process, thus a
//! `read`/`apply` call usually registers the type first. But the generic source
//! code of Evolution reads an account that opens for *editing* before
//! `check_complete`/`insert_widgets` of this crate run. Thus the registration
//! cannot wait for those calls.

use std::ptr;

use eds_sys::{ESource, e_source_get_extension, e_source_new_with_uid};
use glib_sys::GFALSE;
use gobject_sys::{GTypeModule, g_object_new, g_object_unref, g_type_module_use};
use jmap_backend_core::subclass::register_static;
use jmap_backend_core::test_module;
use jmap_config::added_aliases::EXTENSION_NAME as ADDED_ALIASES;
use jmap_config::delete_refused::EXTENSION_NAME as DELETE_REFUSED;
use jmap_config::ended_share::EXTENSION_NAME as ENDED_SHARE;
use jmap_config::module::{load, unload};
use jmap_config::oauth2::EXTENSION_NAME;
use jmap_config::pending_delete::EXTENSION_NAME as PENDING_DELETE;
use jmap_config::registry_version::EXTENSION_NAME as REGISTRY_VERSION;
use jmap_config::server_color::EXTENSION_NAME as SERVER_COLOR;
use jmap_config::server_name::EXTENSION_NAME as SERVER_NAME;
use jmap_config::share_rights::EXTENSION_NAME as SHARE_RIGHTS;

// Initialise the parent classes of the Evolution types before the tests start threads.
jmap_backend_core::initialise_parents_before_main!(
    jmap_config::backend::JmapConfigServiceBackend,
    jmap_config::config_lookup::JmapConfigLookup,
    jmap_config::source_config::JmapBookConfig,
    jmap_config::source_config::JmapCalConfig,
);

// A `GTypeModule` in place of the `EModule` that Evolution loads this crate
// as. `tests/textdomain.rs` and `tests/module.rs` use the same substitute.
test_module!(
    TestModule,
    c"JmapConfigOAuth2ExtensionTestModule",
    load = load,
    unload = unload
);

/// A source that `e_source_get_extension` has not examined before. This test
/// does not call `jmap_config::oauth2::apply`/`read`. It calls only the raw EDS
/// entry point that the source parser of Evolution calls.
fn fresh_source() -> *mut ESource {
    let uid =
        std::ffi::CString::new("jmap-config-oauth2-extension-test").expect("no NUL in a literal");
    let mut error = ptr::null_mut();
    // SAFETY: a NUL-terminated uid, the default main context and a GError
    // out-parameter are the documented arguments.
    let source = unsafe { e_source_new_with_uid(uid.as_ptr(), ptr::null_mut(), &mut error) };
    assert!(!source.is_null(), "e_source_new_with_uid failed");
    source
}

#[test]
fn the_module_load_registers_the_oauth2_extension_type() {
    let gtype = register_static::<TestModule>();
    assert_ne!(gtype, 0, "the stand-in module type did not register");

    // SAFETY: the type is registered, and GTypeModule has no construct
    // properties of its own.
    let module = unsafe { g_object_new(gtype, ptr::null()) }.cast::<GTypeModule>();
    assert!(!module.is_null(), "g_object_new returned NULL");

    // SAFETY: `module` is a GTypeModule. This call keeps its reference and
    // never releases it. Evolution's shell does the same while it needs the
    // module.
    assert_ne!(
        unsafe { g_type_module_use(module) },
        GFALSE,
        "the module would not load at all"
    );

    let source = fresh_source();
    // SAFETY: `source` is a live, new source. `EXTENSION_NAME` is a 'static
    // NUL-terminated string. No `jmap_config::oauth2` function runs first,
    // thus a NULL here means that the module load did not register the type.
    let extension = unsafe { e_source_get_extension(source, EXTENSION_NAME.as_ptr()) };
    assert!(
        !extension.is_null(),
        "e_module_load did not register the [JMAP OAuth2] extension type — \
         Evolution's own source parsing would silently drop that group in \
         this process before anything calls jmap_config::oauth2::apply/read \
         on the same source"
    );
    // SAFETY: as above. The module load also registers the pending-delete type.
    let pending = unsafe { e_source_get_extension(source, PENDING_DELETE.as_ptr()) };
    assert!(
        !pending.is_null(),
        "e_module_load did not register the [JMAP Pending Delete] extension type"
    );
    // SAFETY: as above. The module load also registers the registry-version type.
    let version = unsafe { e_source_get_extension(source, REGISTRY_VERSION.as_ptr()) };
    assert!(
        !version.is_null(),
        "e_module_load did not register the [JMAP Registry Module] extension type"
    );
    // SAFETY: as above. The module load also registers the share-rights type.
    let share = unsafe { e_source_get_extension(source, SHARE_RIGHTS.as_ptr()) };
    assert!(
        !share.is_null(),
        "e_module_load did not register the [JMAP Share Rights] extension type"
    );
    // SAFETY: as above. The module load also registers the server-name type.
    let server_name = unsafe { e_source_get_extension(source, SERVER_NAME.as_ptr()) };
    assert!(
        !server_name.is_null(),
        "e_module_load did not register the [JMAP Server Name] extension type"
    );
    // SAFETY: as above. The module load also registers the type of the added aliases.
    let added = unsafe { e_source_get_extension(source, ADDED_ALIASES.as_ptr()) };
    assert!(
        !added.is_null(),
        "e_module_load did not register the [JMAP Aliases] extension type"
    );

    // SAFETY: as above. The module load also registers the server-color type.
    let server_color = unsafe { e_source_get_extension(source, SERVER_COLOR.as_ptr()) };
    assert!(
        !server_color.is_null(),
        "e_module_load did not register the [JMAP Server Color] extension type"
    );

    // SAFETY: as above. The module load also registers the delete-refused type.
    let refused = unsafe { e_source_get_extension(source, DELETE_REFUSED.as_ptr()) };
    assert!(
        !refused.is_null(),
        "e_module_load did not register the [JMAP Delete Refused] extension type"
    );

    // SAFETY: as above. The module load also registers the ended-share type.
    let ended = unsafe { e_source_get_extension(source, ENDED_SHARE.as_ptr()) };
    assert!(
        !ended.is_null(),
        "e_module_load did not register the [JMAP Ended Share] extension type"
    );

    // SAFETY: a live source this test created.
    unsafe { g_object_unref(source.cast()) };
}
