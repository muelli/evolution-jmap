// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `JmapExternalPhotoExtension`: the placeholder for an externally hosted
//! contact photo in the address book preview.
//!
//! A vCard can carry its photo as a URL (`PHOTO;VALUE=uri:https://...`)
//! instead of as bytes. Evolution's contact formatter copies that URL into an
//! `<img src>` without asking. Neither Evolution 3.52.3 nor 3.60.2 actually
//! requests it, so the user sees a broken image icon and cannot read where
//! the image claims to be. This extension puts the URL in front of the user
//! instead.
//!
//! The extensible type is `EWebView`, not `EABContactDisplay`. Evolution
//! installs a header for the parent only: `addressbook/gui/widgets/` ships
//! `eab-config.h` and nothing else, and `libeabwidgets` has no pkg-config
//! file. So the class names the public parent, and `constructed` tests the
//! real type by name. That test is sound exactly there and not in
//! `class_init`: `e_extensible_load_extensions` runs while an instance of the
//! subclass exists, so the subclass is registered by then, whereas
//! `class_init` runs for the first extensible of any type in the process.
//!
//! The extension therefore attaches to every `EWebView` and returns at once
//! for all but the address book preview. One small object per web view is the
//! price of not linking a private library.
//!
//! The "Load image" button's class is a fresh, unguessable value per render
//! ([`script::fresh_load_class`]), not a fixed string: Evolution's contact
//! formatter pastes the photo URI into the page without escaping it, so a
//! vCard field can inject arbitrary markup, including a forged button of a
//! guessed fixed class. [`e_web_view_register_element_clicked`] matches a
//! click by the clicked element's whole class, so a fixed class would let a
//! forged element reach the real click handler and fetch an attacker URL.
//! A class chosen fresh, after the forged markup was already written into
//! the vCard, closes that: a forger cannot guess a value this crate has not
//! picked yet.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::ptr;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use eds_sys::{EExtension, e_extension_get_extensible};
use evo_sys::{
    EWebView, GtkAllocation, e_web_view_get_type, e_web_view_jsc_run_script_take,
    e_web_view_register_element_clicked,
};
use glib_sys::{GType, g_strdup, gpointer};
use gobject_sys::{
    GObject, GTypeInstance, g_signal_connect_data, g_type_check_instance_is_a, g_type_from_name,
};
use jmap_backend_core::callback::gcallback;
use jmap_backend_core::extension::{Extension, ExtensionObject};
use jmap_backend_core::i18n::{N_, translate};
use jmap_backend_core::trampoline::guard;

use crate::dispatch;
use crate::external_photo::{fetch, script};
use crate::link;

/// The type name of the address book preview, the one `EWebView` subclass
/// this extension works on.
const CONTACT_DISPLAY: &CStr = c"EABContactDisplay";

/// The text above the URL. It says what the user is looking at, which is the
/// whole of the placeholder's job: no separate warning follows it.
const LABEL: &CStr = N_(c"Externally hosted image");

/// The text of the button that fetches the photo.
const LOAD_ACTION: &CStr = N_(c"Load image");

const OFFLINE: &CStr = N_(c"You are offline. The image cannot be loaded until you reconnect.");
const NOT_LOADED: &CStr = N_(c"The image could not be loaded.");

/// The placeholder for an externally hosted contact photo.
pub struct ExternalPhoto;

/// The registered `JmapExternalPhotoExtension` type.
pub type JmapExternalPhotoExtension = ExtensionObject<ExternalPhoto>;

impl Extension for ExternalPhoto {
    const TYPE_NAME: &'static CStr = c"JmapExternalPhotoExtension";
    const EXTENSIBLE_NAME: &'static CStr = c"EWebView";

    fn extensible_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_web_view_get_type() }
    }

    unsafe fn constructed(extension: *mut EExtension) {
        // SAFETY: the contract of this method.
        unsafe { constructed(extension) }
    }
}

/// Connects the one signal this extension needs, for an address book preview
/// and for nothing else.
unsafe fn constructed(extension: *mut EExtension) {
    // SAFETY: `extension` is live, and its extensible is a live `EWebView`.
    unsafe {
        let view: *mut EWebView = e_extension_get_extensible(extension).cast();
        if !is_contact_display(view) {
            return;
        }
        g_signal_connect_data(
            view.cast(),
            c"content-loaded".as_ptr(),
            gcallback(
                on_content_loaded as unsafe extern "C" fn(*mut GObject, *const c_char, gpointer),
            ),
            ptr::null_mut(),
            None,
            0,
        );
    }
    tracing::trace!("external photo: an address book preview loaded the extension");
}

/// Whether `view` is the address book preview.
///
/// The type is looked up by name on every call. The lookup answers the
/// invalid type until `libeabwidgets` is in the process, and a cached answer
/// from before that moment would never become right.
///
/// # Safety
///
/// `view` must be a live `EWebView`.
unsafe fn is_contact_display(view: *mut EWebView) -> bool {
    // SAFETY: `view` is live per the contract. A name the type system does
    // not know answers 0, which `g_type_check_instance_is_a` rejects.
    unsafe {
        let display = g_type_from_name(CONTACT_DISPLAY.as_ptr());
        display != 0 && g_type_check_instance_is_a(view.cast::<GTypeInstance>(), display) != 0
    }
}

/// `EWebView::content-loaded` has one `G_TYPE_STRING` parameter, the id of
/// the frame that finished (`e-web-view.c`). The handler must declare it, or
/// the id goes into the user-data slot.
///
/// The script is idempotent, so a second frame in the same page costs one
/// script run and changes nothing: it finds the button it already made and
/// only gives it the fresh class this call just picked.
///
/// `e_web_view_register_element_clicked` is called here, not in
/// `constructed`, for two reasons: Evolution forgets every registration on
/// each new content load, and a fresh [`script::fresh_load_class`] is picked
/// each time anyway, so the class must be registered again regardless. It
/// runs after the script, not before, so the registration is never live
/// without a button of that same class already in the page.
unsafe extern "C" fn on_content_loaded(
    object: *mut GObject,
    _frame_id: *const c_char,
    _user_data: gpointer,
) {
    guard("JmapExternalPhotoExtension::content-loaded", (), || {
        let load_class = script::fresh_load_class();
        let Ok(placeholder) = CString::new(script::placeholder_script(
            &translate(LABEL),
            &translate(LOAD_ACTION),
            &load_class,
        )) else {
            return;
        };
        let Ok(load_class) = CString::new(load_class) else {
            return;
        };
        // SAFETY: `object` is the live `EWebView` that emitted the signal,
        // and an `EWebView` starts with a `WebKitWebView` (checked by
        // `evo-sys`'s `tests/web_view.rs`). The callee frees the script with
        // `g_free`, so the copy it gets comes from GLib, not from Rust.
        // `e_web_view_register_element_clicked` re-scans the current
        // document for `load_class` elements once it is called, which is
        // why it runs after the script above, not before.
        unsafe {
            e_web_view_jsc_run_script_take(
                object.cast(),
                g_strdup(placeholder.as_ptr()),
                ptr::null_mut(),
            );
            e_web_view_register_element_clicked(
                object.cast(),
                load_class.as_ptr(),
                Some(on_load_clicked),
                ptr::null_mut(),
            );
        }
    });
}

/// Runs `script` in `web_view`. A script with a NUL does not run.
///
/// # Safety
///
/// `web_view` must be a live `EWebView`, on the main loop.
unsafe fn run_script(web_view: *mut EWebView, script: String) {
    let Ok(script) = CString::new(script) else {
        return;
    };
    // SAFETY: an `EWebView` starts with a `WebKitWebView`. The callee frees
    // the script with `g_free`.
    unsafe {
        e_web_view_jsc_run_script_take(web_view.cast(), g_strdup(script.as_ptr()), ptr::null_mut());
    }
}

/// `EWebViewElementClickedFunc`: called when the "Load image" button is
/// clicked. `element_value` is the button's `value` attribute, the photo URL
/// copied verbatim from the document by the placeholder script. This still
/// trusts that value, but only an element of the fresh class `on_content_
/// loaded` just registered can ever reach this function at all, and a
/// forger writing a vCard field cannot know that class in advance.
///
/// # Safety
///
/// `web_view` is the live `EWebView` that is clicked in. Evolution owns it
/// for the duration of this call, but does not keep it alive beyond that, so
/// the fetch itself only touches `web_view` again through the weak reference
/// [`dispatch::spawn_for`] takes.
unsafe extern "C" fn on_load_clicked(
    web_view: *mut EWebView,
    _iframe_id: *const c_char,
    _element_id: *const c_char,
    _element_class: *const c_char,
    element_value: *const c_char,
    _element_position: *const GtkAllocation,
    _user_data: *mut c_void,
) {
    guard("JmapExternalPhotoExtension::element-clicked", (), || {
        if element_value.is_null() {
            return;
        }
        // SAFETY: GLib hands this callback a NUL-terminated string it owns;
        // this code does not keep the pointer past the call.
        let Ok(url) = unsafe { CStr::from_ptr(element_value) }.to_str() else {
            return;
        };
        let lower = url.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            // The placeholder script only ever gives this button an http(s)
            // URL. A mismatch here means the document changed under it.
            return;
        }
        // SAFETY: a click comes on the main loop, and `web_view` is live.
        unsafe {
            if link::shell_is_offline() {
                run_script(web_view, script::failed_script(url, &translate(OFFLINE)));
                return;
            }
        }
        let url = url.to_owned();
        let fetched = url.clone();
        let work = move || fetch::fetch_external_photo(&fetched);
        let finish = move |owner: *mut GObject, outcome: Result<fetch::Photo, String>| {
            let script = match outcome {
                Ok(photo) => {
                    let data_uri = format!(
                        "data:{};base64,{}",
                        photo.media_type,
                        BASE64.encode(photo.bytes)
                    );
                    script::loaded_script(&url, &data_uri)
                }
                Err(message) => {
                    tracing::debug!(%message, "external photo: the fetch did not produce one");
                    script::failed_script(&url, &translate(NOT_LOADED))
                }
            };
            // SAFETY: `owner` is the live `EWebView` that the weak reference
            // of `spawn_for` resolved.
            unsafe { run_script(owner.cast(), script) };
        };
        // SAFETY: `web_view` is live for the duration of this call, per the
        // contract of this function.
        unsafe { dispatch::spawn_for(web_view.cast(), work, finish) };
    });
}

// `on_content_loaded` reads one local `load_class` into both the script and
// the registration call, so the two cannot drift apart the way two separate
// constants in two files once could; see `script`'s own tests for the
// class-generation and script-templating properties this relies on.
