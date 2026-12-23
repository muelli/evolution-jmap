// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Storage for the active Sieve script remembered across vacation enablement.
//!
//! When vacation is enabled on a server that allows only one active Sieve
//! script (such as Stalwart), the server activates its own vacation script
//! and deactivates the user's active script. When vacation is disabled, the
//! server leaves no script active.
//!
//! To restore the user's script when vacation is disabled, the script's ID
//! and name are remembered in the account settings (`ESourceExtension`
//! `[JMAP Vacation]`) on the account's `ESource`.

use std::ffi::CStr;
use std::ptr;
use std::sync::Mutex;

use eds_sys::{
    E_SOURCE_PARAM_SETTING, ESource, ESourceExtension, ESourceExtensionClass,
    e_source_extension_get_type, e_source_get_extension, e_source_write_sync,
};
use glib_sys::{GError, GFALSE, GType, g_error_free};
use gobject_sys::{
    G_PARAM_READWRITE, G_TYPE_STRING, GObject, GObjectClass, GParamSpec, GValue,
    g_object_class_install_property, g_object_set_property, g_param_spec_string,
    g_value_get_string, g_value_init, g_value_set_string, g_value_unset,
};
use jmap_backend_core::error::cstring_lossy;
use jmap_backend_core::marshal::{extension_if_present, read_string};
use jmap_backend_core::subclass::{ObjectSubclass, register_static};
use jmap_backend_core::trampoline::{guard, log_critical};

/// The keyfile group name: `[JMAP Vacation]` in the `.source` file.
pub const EXTENSION_NAME: &CStr = c"JMAP Vacation";

pub const PROPERTY_SCRIPT_ID: &CStr = c"active-script-id";
pub const PROPERTY_SCRIPT_NAME: &CStr = c"active-script-name";

const PROP_SCRIPT_ID: u32 = 1;
const PROP_SCRIPT_NAME: u32 = 2;

#[derive(Default)]
struct Fields {
    script_id: Option<String>,
    script_name: Option<String>,
}

/// The instance struct of the `[JMAP Vacation]` extension.
#[repr(C)]
pub struct VacationExtension {
    parent: ESourceExtension,
    fields: Mutex<Fields>,
}

/// The class struct of the `[JMAP Vacation]` extension.
#[repr(C)]
pub struct VacationExtensionClass {
    parent_class: ESourceExtensionClass,
}

// SAFETY: both structs are #[repr(C)] and start with ESourceExtension's own
// instance and class structs. ESourceExtension derives from GObject.
unsafe impl ObjectSubclass for VacationExtension {
    const NAME: &'static CStr = c"JmapVacationSettingsExtension";
    type Instance = Self;
    type Class = VacationExtensionClass;

    fn parent_type() -> GType {
        // SAFETY: no arguments, and the type initialises itself.
        unsafe { e_source_extension_get_type() }
    }

    unsafe fn class_init(class: *mut Self::Class) {
        // SAFETY: `class` starts with `ESourceExtensionClass`.
        unsafe { (*class).parent_class.name = EXTENSION_NAME.as_ptr() };

        let object_class = class.cast::<GObjectClass>();
        // SAFETY: `class` starts with `GObjectClass`. The names are static strings, and the
        // class takes the new param specs.
        unsafe {
            (*object_class).set_property = Some(set_property);
            (*object_class).get_property = Some(get_property);

            g_object_class_install_property(
                object_class,
                PROP_SCRIPT_ID,
                g_param_spec_string(
                    PROPERTY_SCRIPT_ID.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    G_PARAM_READWRITE | E_SOURCE_PARAM_SETTING,
                ),
            );
            g_object_class_install_property(
                object_class,
                PROP_SCRIPT_NAME,
                g_param_spec_string(
                    PROPERTY_SCRIPT_NAME.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    ptr::null(),
                    G_PARAM_READWRITE | E_SOURCE_PARAM_SETTING,
                ),
            );
        }
    }

    unsafe fn instance_init(instance: *mut Self::Instance) {
        // SAFETY: newly zeroed instance.
        unsafe {
            ptr::addr_of_mut!((*instance).fields).write(Mutex::new(Fields::default()));
        }
    }

    unsafe fn finalize(instance: *mut Self::Instance) {
        // SAFETY: `instance_init` wrote the fields, and the last reference is gone.
        unsafe { ptr::drop_in_place(ptr::addr_of_mut!((*instance).fields)) };
    }
}

unsafe extern "C" fn set_property(
    object: *mut GObject,
    id: u32,
    value: *mut GValue,
    _pspec: *mut GParamSpec,
) {
    guard("JmapVacationSettingsExtension::set_property", (), || {
        // SAFETY: GObject gives the live string `GValue` of this property.
        let text = unsafe { g_value_get_string(value) };
        let string = if text.is_null() {
            None
        } else {
            // SAFETY: `text` is a non-NULL C string that `value` owns.
            let s = unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned();
            if s.is_empty() { None } else { Some(s) }
        };
        // SAFETY: GObject calls this with a live instance of this `#[repr(C)]` type.
        let ext = unsafe { &*object.cast::<VacationExtension>() };
        let mut fields = ext.fields.lock().unwrap();
        match id {
            PROP_SCRIPT_ID => fields.script_id = string,
            PROP_SCRIPT_NAME => fields.script_name = string,
            _ => log_critical(&format!("unknown property {id}")),
        }
    });
}

unsafe extern "C" fn get_property(
    object: *mut GObject,
    id: u32,
    value: *mut GValue,
    _pspec: *mut GParamSpec,
) {
    guard("JmapVacationSettingsExtension::get_property", (), || {
        // SAFETY: GObject calls this with a live instance of this `#[repr(C)]` type.
        let ext = unsafe { &*object.cast::<VacationExtension>() };
        let fields = ext.fields.lock().unwrap();
        let string = match id {
            PROP_SCRIPT_ID => fields.script_id.as_deref(),
            PROP_SCRIPT_NAME => fields.script_name.as_deref(),
            _ => None,
        };
        let c_str = string.map(cstring_lossy);
        // SAFETY: `value` is the live string `GValue` of this property. The call copies the string.
        unsafe {
            g_value_set_string(value, c_str.as_deref().map_or(ptr::null(), CStr::as_ptr));
        }
    });
}

/// Registers [`VacationExtension`] statically with the GObject type system.
pub fn ensure_registered() {
    register_static::<VacationExtension>();
}

/// A remembered Sieve script ID and name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RememberedScript {
    pub id: String,
    pub name: String,
}

/// Accessor for remembering and restoring the user's active Sieve script.
pub trait VacationSettings: Send + Sync {
    fn load_remembered_script(&self) -> Option<RememberedScript>;
    fn store_remembered_script(&self, script: Option<&RememberedScript>);
}

/// In-memory implementation of [`VacationSettings`] for tests and fallbacks.
#[derive(Debug, Default)]
pub struct InMemorySettings {
    stored: Mutex<Option<RememberedScript>>,
}

impl InMemorySettings {
    pub fn new() -> Self {
        Self::default()
    }
}

impl VacationSettings for InMemorySettings {
    fn load_remembered_script(&self) -> Option<RememberedScript> {
        self.stored.lock().unwrap().clone()
    }

    fn store_remembered_script(&self, script: Option<&RememberedScript>) {
        *self.stored.lock().unwrap() = script.cloned();
    }
}

/// Sends `source` to the registry (`e_source_write_sync`). The call blocks,
/// so use it on a worker thread only.
pub(crate) fn write_to_registry(source: &crate::link::SendSource) -> Result<(), String> {
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: `SendSource` keeps the source alive. A NULL cancellable and a
    // writable out-parameter. This code owns the error and frees it.
    unsafe {
        if e_source_write_sync(source.as_ptr(), ptr::null_mut(), &mut error) != GFALSE {
            return Ok(());
        }
        let message = if error.is_null() {
            None
        } else {
            read_string((*error).message)
        };
        if !error.is_null() {
            g_error_free(error);
        }
        Err(message.unwrap_or_default())
    }
}

/// The number of writes that [`SourceSettings::write_stored`] tries.
const WRITE_ATTEMPTS: usize = 3;

/// Settings backed by an `ESource`.
pub struct SourceSettings {
    source: *mut ESource,
    /// The value of the last store. Then the source must go to the registry.
    stored: Mutex<Option<Option<RememberedScript>>>,
}

impl SourceSettings {
    /// Create a new settings adapter for `source`.
    ///
    /// # Safety
    ///
    /// `source` must be a valid `ESource` while the returned value lives.
    pub unsafe fn new(source: *mut ESource) -> Self {
        Self {
            source,
            stored: Mutex::new(None),
        }
    }

    /// True when a store changed the source.
    pub fn stored(&self) -> bool {
        self.stored.lock().unwrap().is_some()
    }

    /// Sends the source to the registry with `write` after a store.
    ///
    /// EDS 3.61.2 and later reload a committed source later, in an idle. This
    /// reload can reset the stored script before `write` reads the source.
    /// Then this function stores the script again and writes again.
    pub(crate) fn write_stored(
        &self,
        source: &crate::link::SendSource,
        write: fn(&crate::link::SendSource) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(wanted) = self.stored.lock().unwrap().clone() else {
            return Ok(());
        };
        for _ in 0..WRITE_ATTEMPTS {
            write(source)?;
            if self.load_remembered_script() == wanted {
                return Ok(());
            }
            self.store_remembered_script(wanted.as_ref());
        }
        Err(format!(
            "a reload reset the remembered script {WRITE_ATTEMPTS} times"
        ))
    }
}

// SAFETY: the caller of `new` keeps the source alive. `e_source_get_extension`
// takes the property lock of the source, and a `Mutex` guards the fields.
unsafe impl Send for SourceSettings {}
// SAFETY: the `&self` methods use only the locked paths of `Send`.
unsafe impl Sync for SourceSettings {}

impl VacationSettings for SourceSettings {
    fn load_remembered_script(&self) -> Option<RememberedScript> {
        ensure_registered();
        let ext =
            // SAFETY: the source is live, per the contract of `new`. The type is registered above.
            unsafe { extension_if_present::<VacationExtension>(self.source, EXTENSION_NAME) }?;
        // SAFETY: the source owns the extension, and the source is live.
        let fields = unsafe { &*ext }.fields.lock().unwrap();
        match (&fields.script_id, &fields.script_name) {
            (Some(id), Some(name)) if !id.is_empty() && !name.is_empty() => {
                Some(RememberedScript {
                    id: id.clone(),
                    name: name.clone(),
                })
            }
            _ => None,
        }
    }

    fn store_remembered_script(&self, script: Option<&RememberedScript>) {
        ensure_registered();
        *self.stored.lock().unwrap() = Some(script.cloned());
        let ext: *mut VacationExtension =
            // SAFETY: the source is live, per the contract of `new`. The type is registered above.
            unsafe { e_source_get_extension(self.source, EXTENSION_NAME.as_ptr()).cast() };
        let (id_c, name_c) = match script {
            Some(s) => (Some(cstring_lossy(&s.id)), Some(cstring_lossy(&s.name))),
            None => (None, None),
        };
        for (prop_name, val_c) in [(PROPERTY_SCRIPT_ID, id_c), (PROPERTY_SCRIPT_NAME, name_c)] {
            // SAFETY: `ext` is a live extension of the source. This block initialises
            // and unsets `gval`.
            unsafe {
                let mut gval: GValue = std::mem::zeroed();
                g_value_init(&mut gval, G_TYPE_STRING);
                g_value_set_string(
                    &mut gval,
                    val_c.as_deref().map_or(ptr::null(), CStr::as_ptr),
                );
                g_object_set_property(ext.cast(), prop_name.as_ptr(), &gval);
                g_value_unset(&mut gval);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use glib_sys::{GFALSE, g_main_context_iteration};
    use jmap_backend_core::source::OwnedSource;

    use super::{RememberedScript, SourceSettings, VacationSettings, write_to_registry};
    use crate::link::SendSource;

    /// The extension keeps the values that it gets, and it frees them with the
    /// source. Run under LeakSanitizer (`ci/leak-check.sh`) to see a leak.
    /// The main context runs at the end: its "changed" idle holds the source.
    #[test]
    fn a_remembered_script_round_trips_and_is_freed_with_the_source() {
        let source = OwnedSource::new("jmap-vacation-settings");
        {
            // SAFETY: `source` owns a live ESource until the end of this block.
            let settings = unsafe { SourceSettings::new(source.as_ptr()) };
            let script = RememberedScript {
                id: "script-1".to_owned(),
                name: "my rules".to_owned(),
            };
            settings.store_remembered_script(Some(&script));
            assert_eq!(settings.load_remembered_script(), Some(script));
        }
        drop(source);
        // SAFETY: this test thread is the only user of the default context.
        while unsafe { g_main_context_iteration(std::ptr::null_mut(), GFALSE) } != GFALSE {}
    }

    /// `vacation/io.rs` clears the remembered script once it restores the
    /// user's own script. A clear that leaves the old value in place would
    /// restore a stale script the next time vacation turns off.
    #[test]
    fn a_cleared_script_is_forgotten() {
        let source = OwnedSource::new("jmap-vacation-settings-clear");
        // SAFETY: `source` owns a live ESource until the end of this block.
        let settings = unsafe { SourceSettings::new(source.as_ptr()) };
        let script = RememberedScript {
            id: "script-1".to_owned(),
            name: "my rules".to_owned(),
        };
        settings.store_remembered_script(Some(&script));
        assert_eq!(settings.load_remembered_script(), Some(script));

        settings.store_remembered_script(None);
        assert_eq!(settings.load_remembered_script(), None);
    }

    /// The page writes the source to the registry only after a store.
    #[test]
    fn stored_is_set_by_a_store_only() {
        let source = OwnedSource::new("jmap-vacation-settings-stored");
        // SAFETY: `source` owns a live ESource until the end of this test.
        let settings = unsafe { SourceSettings::new(source.as_ptr()) };
        assert!(!settings.stored());
        assert_eq!(settings.load_remembered_script(), None);
        assert!(!settings.stored(), "a load is not a store");

        settings.store_remembered_script(None);
        assert!(settings.stored());
        drop(source);
        // SAFETY: this test thread is the only user of the default context.
        while unsafe { g_main_context_iteration(std::ptr::null_mut(), GFALSE) } != GFALSE {}
    }

    /// A source that no registry knows cannot be written.
    #[test]
    fn a_write_of_a_source_without_a_registry_reports_the_error() {
        let source = OwnedSource::new("jmap-vacation-settings-write");
        // SAFETY: `source` is live, and the new reference goes to the wrapper.
        let send =
            unsafe { SendSource::adopt(gobject_sys::g_object_ref(source.as_ptr().cast()).cast()) };

        let error = write_to_registry(&send).unwrap_err();

        assert!(!error.is_empty(), "the error names the cause");
    }
}
