// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapVersionMixShellExtension`: a bar in each shell view when a JMAP
//! service runs a version different from Evolution's own module.
//!
//! The extension reads the version of the registry module from each enabled
//! account source. It reads the version of the book and calendar backends
//! from the capabilities of the clients that Evolution opened. A change in the
//! registry or in the client cache starts a check again in an idle callback.
//! The bar goes when the difference goes. A bar that the user closed comes
//! back only for a different text.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char};
use std::ptr;

use eds_sys::{
    E_SOURCE_EXTENSION_ADDRESS_BOOK, E_SOURCE_EXTENSION_CALENDAR, E_SOURCE_EXTENSION_MEMO_LIST,
    E_SOURCE_EXTENSION_TASK_LIST, EExtension, ESource, ESourceBackend, ESourceRegistry,
    e_extension_get_extensible, e_source_backend_get_backend_name, e_source_get_extension,
    e_source_has_extension, e_source_registry_check_enabled, e_source_registry_list_sources,
};
use evo_sys::{
    EAlert, EClient, EClientCache, EShellView, GTK_RESPONSE_CLOSE, e_alert_new, e_alert_response,
    e_alert_set_primary_text, e_alert_sink_submit_alert, e_client_cache_ref_cached_client,
    e_client_get_capabilities, e_shell_get_client_cache, e_shell_get_default, e_shell_get_registry,
    e_shell_view_get_shell_content, e_shell_view_get_type,
};
use glib_sys::{
    GFALSE, GList, GSList, GType, g_idle_add_full, g_list_free_full, gboolean, gpointer,
};
use gobject_sys::{G_CONNECT_SWAPPED, GObject, g_object_unref, g_signal_connect_object};
use jmap_backend_core::BACKEND_NAME;
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::marshal::read_string;
use jmap_backend_core::object_data::ObjectData;
use jmap_backend_core::trampoline::guard;
use jmap_backend_core::weak::WeakBackend;
use jmap_backend_core::{flatpak, module_file, version};
use jmap_config::registry_version;

use crate::version_mix::compare::{
    Notice, Observed, Service, differences, notice, observed_from_capabilities,
};

/// The bar about a version mix in each shell view.
pub struct VersionMixShell;

/// The registered `JmapVersionMixShellExtension` type.
pub type JmapVersionMixShellExtension = ExtensionObject<VersionMixShell>;

impl Extension for VersionMixShell {
    const TYPE_NAME: &'static CStr = c"JmapVersionMixShellExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EShellView";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_shell_view_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// The source extensions of the clients that a factory serves, and the service of each.
const CLIENT_KINDS: [(&CStr, Service); 4] = [
    (E_SOURCE_EXTENSION_ADDRESS_BOOK, Service::AddressBooks),
    (E_SOURCE_EXTENSION_CALENDAR, Service::Calendars),
    (E_SOURCE_EXTENSION_TASK_LIST, Service::Calendars),
    (E_SOURCE_EXTENSION_MEMO_LIST, Service::Calendars),
];

/// The registry signals that can change the version of the accounts.
const REGISTRY_SIGNALS: [&CStr; 5] = [
    c"source-added",
    c"source-changed",
    c"source-removed",
    c"source-enabled",
    c"source-disabled",
];

/// The client cache signals that can change the version of a backend.
const CACHE_SIGNALS: [&CStr; 3] = [c"client-created", c"client-notify", c"backend-died"];

/// The state of the bar of one view.
#[derive(Default)]
struct Bar {
    /// The secondary text of the last bar, also after the user closed it.
    text: Option<String>,
    /// A weak reference to the alert of the last bar.
    alert: Option<WeakBackend>,
    /// An idle check is waiting.
    pending: bool,
}

/// The bar state on the view.
const BAR: ObjectData<RefCell<Bar>> = ObjectData::new(c"jmap-version-mix-bar");

thread_local! {
    /// The last text in the log, so that the views do not log the same text each.
    static LOGGED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Connects the view to the registry and the client cache, and checks one time.
///
/// # Safety
///
/// `extension` must be a live extension of a shell view, on the main loop.
unsafe fn constructed(extension: *mut EExtension) {
    // SAFETY: per the contract. The shell owns the registry and the client
    // cache. Each connection has the view as its object, so GLib disconnects
    // it when the view is finalized.
    unsafe {
        let view: *mut EShellView = e_extension_get_extensible(extension).cast();
        let shell = e_shell_get_default();
        if view.is_null() || shell.is_null() {
            return;
        }
        BAR.set(view.cast(), RefCell::default());
        let handler = gcallback(on_change as unsafe extern "C" fn(gpointer));
        let registry = e_shell_get_registry(shell);
        if !registry.is_null() {
            for signal in REGISTRY_SIGNALS {
                g_signal_connect_object(
                    registry.cast(),
                    signal.as_ptr(),
                    handler,
                    view.cast(),
                    G_CONNECT_SWAPPED,
                );
            }
        }
        let cache = e_shell_get_client_cache(shell);
        if !cache.is_null() {
            for signal in CACHE_SIGNALS {
                g_signal_connect_object(
                    cache.cast(),
                    signal.as_ptr(),
                    handler,
                    view.cast(),
                    G_CONNECT_SWAPPED,
                );
            }
        }
        schedule(view);
    }
}

/// The handler of each signal. `G_CONNECT_SWAPPED` gives the view first;
/// the handler does not read the other arguments.
///
/// # Safety
///
/// The GLib signal system calls this. `view` is the live shell view of the connection.
unsafe extern "C" fn on_change(view: gpointer) {
    guard("JmapVersionMixShellExtension::change", (), || {
        // SAFETY: the view is live during the emission.
        unsafe { schedule(view.cast()) }
    });
}

/// Starts one idle check of `view`, unless a check is already waiting.
///
/// # Safety
///
/// `view` must be a live shell view, on the main loop.
unsafe fn schedule(view: *mut EShellView) {
    // SAFETY: per the contract. GLib calls `run_check` one time and then `drop_check`.
    unsafe {
        let Some(bar) = BAR.get(view.cast()) else {
            return;
        };
        {
            let mut bar = bar.borrow_mut();
            if bar.pending {
                return;
            }
            bar.pending = true;
        }
        let weak = Box::new(WeakBackend::new(view.cast::<GObject>()));
        g_idle_add_full(
            glib_sys::G_PRIORITY_DEFAULT_IDLE,
            Some(run_check),
            Box::into_raw(weak).cast(),
            Some(drop_check),
        );
    }
}

unsafe extern "C" fn run_check(data: gpointer) -> gboolean {
    guard("JmapVersionMixShellExtension::check", GFALSE, || {
        // SAFETY: `data` is the box of `schedule`, alive until `drop_check`.
        let weak = unsafe { &*data.cast::<WeakBackend>() };
        weak.with_strong(|view| {
            // SAFETY: a strong reference to the view for the call.
            unsafe {
                if let Some(bar) = BAR.get(view) {
                    bar.borrow_mut().pending = false;
                }
                check(view.cast());
            }
        });
        GFALSE
    })
}

unsafe extern "C" fn drop_check(data: gpointer) {
    // SAFETY: the box of `schedule`, and GLib calls this one time.
    drop(unsafe { Box::from_raw(data.cast::<WeakBackend>()) });
}

/// Compares the versions now, and shows, changes or closes the bar of `view`.
///
/// # Safety
///
/// `view` must be a live shell view, on the main loop.
unsafe fn check(view: *mut EShellView) {
    // SAFETY: per the contract. The shell owns the registry and the cache.
    let observed = unsafe {
        let shell = e_shell_get_default();
        if shell.is_null() {
            return;
        }
        let registry = e_shell_get_registry(shell);
        if registry.is_null() {
            return;
        }
        observe(registry, e_shell_get_client_cache(shell))
    };
    let found = differences(version::STRING, &observed);
    let notice = notice(version::STRING, &found, flatpak::is_sandbox());
    // SAFETY: per the contract.
    unsafe { update(view, notice) };
}

/// Reads the versions of the services from the enabled sources.
///
/// # Safety
///
/// `registry` must be a live registry. `cache` must be a live client cache, or NULL.
unsafe fn observe(
    registry: *mut ESourceRegistry,
    cache: *mut EClientCache,
) -> Vec<(Service, Observed)> {
    let mut observed = Vec::new();
    // SAFETY: per the contract. The list holds a reference to each source,
    // and `g_list_free_full` releases them.
    unsafe {
        let sources: *mut GList = e_source_registry_list_sources(registry, ptr::null());
        let mut link = sources;
        while !link.is_null() {
            let source: *mut ESource = (*link).data.cast();
            link = (*link).next;
            if e_source_registry_check_enabled(registry, source) == GFALSE {
                continue;
            }
            if let Some(text) = registry_version::read(source) {
                observed.push((Service::Accounts, Observed::Version(text)));
            }
            if !cache.is_null() {
                observe_clients(cache, source, &mut observed);
            }
        }
        g_list_free_full(sources, Some(unref));
    }
    observed
}

/// Adds what the open clients of a JMAP `source` tell to `observed`.
///
/// # Safety
///
/// `cache` must be a live client cache, and `source` a valid `ESource`.
unsafe fn observe_clients(
    cache: *mut EClientCache,
    source: *mut ESource,
    observed: &mut Vec<(Service, Observed)>,
) {
    for (extension_name, service) in CLIENT_KINDS {
        // SAFETY: per the contract. `e_source_get_extension` runs only for an
        // extension that the source has, so it adds none. The cache gives a
        // client with a reference, and this function releases it.
        unsafe {
            if e_source_has_extension(source, extension_name.as_ptr()) == GFALSE {
                continue;
            }
            let backend: *mut ESourceBackend =
                e_source_get_extension(source, extension_name.as_ptr()).cast();
            if read_string(e_source_backend_get_backend_name(backend)).as_deref()
                != BACKEND_NAME.to_str().ok()
            {
                continue;
            }
            let client: *mut EClient =
                e_client_cache_ref_cached_client(cache, source, extension_name.as_ptr());
            if client.is_null() {
                continue;
            }
            let capabilities = capabilities_of(client);
            g_object_unref(client.cast());
            observed.push((service, observed_from_capabilities(&capabilities)));
        }
    }
}

/// Returns the capabilities of `client`.
///
/// # Safety
///
/// `client` must be a live `EClient`.
unsafe fn capabilities_of(client: *mut EClient) -> Vec<String> {
    let mut capabilities = Vec::new();
    // SAFETY: per the contract. The client owns the list and its strings.
    unsafe {
        let mut link: *const GSList = e_client_get_capabilities(client);
        while !link.is_null() {
            if let Some(text) = read_string((*link).data.cast::<c_char>()) {
                capabilities.push(text);
            }
            link = (*link).next;
        }
    }
    capabilities
}

unsafe extern "C" fn unref(object: gpointer) {
    // SAFETY: a reference that the list owns.
    unsafe { g_object_unref(object.cast()) };
}

/// Shows, changes or closes the bar of `view` for `notice`.
///
/// # Safety
///
/// `view` must be a live shell view, on the main loop.
unsafe fn update(view: *mut EShellView, notice: Option<Notice>) {
    // SAFETY: per the contract. The borrow ends before the alert calls.
    let old_alert = unsafe {
        let Some(bar) = BAR.get(view.cast()) else {
            return;
        };
        let mut bar = bar.borrow_mut();
        let text = notice.as_ref().map(|notice| notice.secondary.clone());
        if bar.text == text {
            return;
        }
        bar.text = text;
        bar.alert.take()
    };
    if let Some(alert) = old_alert {
        alert.with_strong(|alert| {
            // SAFETY: a strong reference for the call.
            unsafe { e_alert_response(alert.cast(), GTK_RESPONSE_CLOSE) };
        });
    }
    let Some(notice) = notice else {
        return;
    };
    log_once(&notice);
    // The check logs a warning if the file of this module changed on disk.
    let _ = module_file::check();
    // SAFETY: per the contract.
    let alert = unsafe { show(view, &notice) };
    // SAFETY: per the contract.
    if let (Some(alert), Some(bar)) = (alert, unsafe { BAR.get(view.cast()) }) {
        bar.borrow_mut().alert = Some(alert);
    }
}

/// Writes the notice to the log one time for each text.
fn log_once(notice: &Notice) {
    LOGGED.with(|logged| {
        let mut logged = logged.borrow_mut();
        if logged.as_deref() != Some(notice.secondary.as_str()) {
            tracing::warn!(
                "the JMAP services run a different version: {}",
                notice.secondary.replace('\n', " ")
            );
            *logged = Some(notice.secondary.clone());
        }
    });
}

/// Submits the bar to the content of `view`. Returns a weak reference to the alert.
///
/// # Safety
///
/// `view` must be a live shell view, on the main loop.
unsafe fn show(view: *mut EShellView, notice: &Notice) -> Option<WeakBackend> {
    let (Ok(primary), Ok(secondary)) = (
        CString::new(notice.primary.as_str()),
        CString::new(notice.secondary.as_str()),
    ) else {
        return None;
    };
    // SAFETY: per the contract. The view owns the content.
    // `system:simple-warning` has one argument, the secondary text, and the
    // list of arguments ends with NULL. The content holds the alert after
    // the submit, so this function releases its own reference.
    unsafe {
        let content = e_shell_view_get_shell_content(view);
        if content.is_null() {
            return None;
        }
        let alert: *mut EAlert = e_alert_new(
            c"system:simple-warning".as_ptr(),
            secondary.as_ptr(),
            ptr::null::<c_char>(),
        );
        if alert.is_null() {
            return None;
        }
        e_alert_set_primary_text(alert, primary.as_ptr());
        let weak = WeakBackend::new(alert.cast());
        e_alert_sink_submit_alert(content.cast(), alert);
        g_object_unref(alert.cast());
        Some(weak)
    }
}

#[cfg(test)]
mod tests {
    use jmap_tracing_capture::capture;
    use tracing::Level;

    use super::*;

    fn notice_with(secondary: &str) -> Notice {
        Notice {
            primary: "The JMAP services run a different version.".to_owned(),
            secondary: secondary.to_owned(),
        }
    }

    /// The number of warnings that `log_once` writes for each notice in turn.
    fn warnings_for(notices: &[Notice]) -> Vec<usize> {
        notices
            .iter()
            .map(|notice| {
                let ((), captured) = capture(|| log_once(notice));
                captured
                    .iter()
                    .filter(|(level, _, _)| *level == Level::WARN)
                    .count()
            })
            .collect()
    }

    /// Each view checks the versions, but the log gets each text one time.
    /// A changed text goes to the log again.
    #[test]
    fn the_log_gets_each_version_text_one_time() {
        let first = notice_with("Mail runs 0.8.1.\nEvolution runs 0.8.2.");
        let second = notice_with("Mail runs 0.8.2.\nEvolution runs 0.8.3.");
        assert_eq!(
            warnings_for(&[first.clone(), first.clone(), second, first]),
            [1, 0, 1, 1]
        );
    }
}
