// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The CAs of the host, for a Flatpak sandbox.
//!
//! Flatpak gives the CAs of the host to the sandbox only through a PKCS #11
//! module. The certificate files in the sandbox are those of the runtime.
//! GnuTLS reads the module, and GIO uses GnuTLS.
//!
//! This code loads the library at run time. So the packages do not depend on
//! it, and a runtime without it only loses the CAs of the host.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr::null_mut;

/// The library in the GNOME runtime.
const LIBRARY: &CStr = c"libgnutls.so.30";

/// `GNUTLS_X509_FMT_DER`
const FORMAT_DER: c_uint = 0;
/// `GNUTLS_E_SHORT_MEMORY_BUFFER`
const SHORT_BUFFER: c_int = -51;
/// `GNUTLS_KP_TLS_WWW_SERVER`
const TLS_SERVER: &CStr = c"1.3.6.1.5.5.7.3.1";

/// `GNUTLS_PKCS11_OBJ_FLAG_` `MARK_TRUSTED`, `PRESENT_IN_TRUSTED_MODULE`,
/// `MARK_CA`, `OVERWRITE_TRUSTMOD_EXT` and `CRT`.
///
/// `OVERWRITE_TRUSTMOD_EXT` puts the limits of the trust store into the
/// certificate. Without it, a CA for mail only looks like a CA for servers.
const TRUSTED_CAS: c_uint = 1 << 1 | 1 << 10 | 1 << 11 | 1 << 14 | 1 << 18;
/// `GNUTLS_PKCS11_OBJ_FLAG_` `RETRIEVE_DISTRUSTED` and `PRESENT_IN_TRUSTED_MODULE`.
const BLOCKED: c_uint = 1 << 8 | 1 << 10;
/// All PKCS #11 modules.
const ANY_MODULE: &CStr = c"pkcs11:";

type ListImport =
    unsafe extern "C" fn(*mut *mut *mut c_void, *mut c_uint, *const c_char, c_uint) -> c_int;
type ObjectDeinit = unsafe extern "C" fn(*mut c_void);
type CrtInit = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
type CrtImport = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type CrtCheckPurpose = unsafe extern "C" fn(*mut c_void, *const c_char, c_uint) -> c_uint;
type CrtIsKnown = unsafe extern "C" fn(*const c_char, *mut c_void, c_uint) -> c_uint;
type CrtExport = unsafe extern "C" fn(*mut c_void, c_uint, *mut c_void, *mut usize) -> c_int;
type CrtDeinit = unsafe extern "C" fn(*mut c_void);
type Free = unsafe extern "C" fn(*mut c_void);

struct GnuTls {
    list_import: ListImport,
    object_deinit: ObjectDeinit,
    crt_init: CrtInit,
    crt_import: CrtImport,
    crt_check_purpose: CrtCheckPurpose,
    crt_is_known: CrtIsKnown,
    crt_export: CrtExport,
    crt_deinit: CrtDeinit,
    free: Free,
}

/// Returns the CAs that the host trusts for servers, as DER.
pub fn host_cas() -> Result<Vec<Vec<u8>>, String> {
    GnuTls::load(LIBRARY)?.trusted_cas()
}

impl GnuTls {
    /// Never unloads the library, because GIO can use it too.
    fn load(library: &CStr) -> Result<Self, String> {
        // SAFETY: `library` is a C string.
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return Err(format!("{} does not load", library.to_string_lossy()));
        }
        let symbol = |name: &CStr| {
            // SAFETY: `handle` is a loaded library, and `name` is a C string.
            let address = unsafe { libc::dlsym(handle, name.as_ptr()) };
            if address.is_null() {
                return Err(format!("no function {}", name.to_string_lossy()));
            }
            Ok(address)
        };
        let list_import = symbol(c"gnutls_pkcs11_obj_list_import_url4")?;
        let object_deinit = symbol(c"gnutls_pkcs11_obj_deinit")?;
        let crt_init = symbol(c"gnutls_x509_crt_init")?;
        let crt_import = symbol(c"gnutls_x509_crt_import_pkcs11")?;
        let crt_check_purpose = symbol(c"gnutls_x509_crt_check_key_purpose")?;
        let crt_is_known = symbol(c"gnutls_pkcs11_crt_is_known")?;
        let crt_export = symbol(c"gnutls_x509_crt_export")?;
        let crt_deinit = symbol(c"gnutls_x509_crt_deinit")?;
        let free = symbol(c"gnutls_free")?;
        // SAFETY: no address is null, and each type is the prototype in the
        // headers of this soname. `gnutls_free` is a variable with a function
        // pointer that is never null.
        unsafe {
            Ok(Self {
                list_import: std::mem::transmute::<*mut c_void, ListImport>(list_import),
                object_deinit: std::mem::transmute::<*mut c_void, ObjectDeinit>(object_deinit),
                crt_init: std::mem::transmute::<*mut c_void, CrtInit>(crt_init),
                crt_import: std::mem::transmute::<*mut c_void, CrtImport>(crt_import),
                crt_check_purpose: std::mem::transmute::<*mut c_void, CrtCheckPurpose>(
                    crt_check_purpose,
                ),
                crt_is_known: std::mem::transmute::<*mut c_void, CrtIsKnown>(crt_is_known),
                crt_export: std::mem::transmute::<*mut c_void, CrtExport>(crt_export),
                crt_deinit: std::mem::transmute::<*mut c_void, CrtDeinit>(crt_deinit),
                free: *free.cast::<Free>(),
            })
        }
    }

    fn trusted_cas(&self) -> Result<Vec<Vec<u8>>, String> {
        let mut objects = null_mut();
        let mut count = 0;
        // SAFETY: both places are valid, and the URL is a C string.
        let status = unsafe {
            (self.list_import)(&mut objects, &mut count, ANY_MODULE.as_ptr(), TRUSTED_CAS)
        };
        if status < 0 {
            return Err(format!("GnuTLS error {status}"));
        }
        let mut found = Vec::new();
        for index in 0..count as usize {
            // SAFETY: `objects` has `count` objects.
            let object = unsafe { *objects.add(index) };
            found.extend(self.server_ca(object));
            // SAFETY: this code owns `object`, and nothing uses it after this.
            unsafe { (self.object_deinit)(object) };
        }
        // SAFETY: GnuTLS allocated `objects`, or it is null.
        unsafe { (self.free)(objects.cast()) };
        Ok(found)
    }

    /// Returns `None` for a certificate that is not for TLS servers, or that
    /// the host blocks. The list also has a blocked CA that is an anchor too.
    /// `object` must be a PKCS #11 object of GnuTLS.
    fn server_ca(&self, object: *mut c_void) -> Option<Vec<u8>> {
        let mut crt = null_mut();
        // SAFETY: `crt` is a valid place.
        if unsafe { (self.crt_init)(&mut crt) } < 0 {
            return None;
        }
        // SAFETY: `crt` and `object` are initialized, and both strings are C strings.
        let usable = unsafe {
            (self.crt_import)(crt, object) >= 0
                && (self.crt_check_purpose)(crt, TLS_SERVER.as_ptr(), 0) != 0
                && (self.crt_is_known)(ANY_MODULE.as_ptr(), crt, BLOCKED) == 0
        };
        let der = if usable { self.export(crt) } else { None };
        // SAFETY: this code owns `crt`, and nothing uses it after this.
        unsafe { (self.crt_deinit)(crt) };
        der
    }

    /// `crt` must be an initialized certificate.
    fn export(&self, crt: *mut c_void) -> Option<Vec<u8>> {
        let mut size = 0;
        // SAFETY: for a size of 0, GnuTLS writes only the necessary size.
        let status = unsafe { (self.crt_export)(crt, FORMAT_DER, null_mut(), &mut size) };
        if status != SHORT_BUFFER {
            return None;
        }
        let mut der = vec![0_u8; size];
        // SAFETY: `der` has `size` bytes.
        let status =
            unsafe { (self.crt_export)(crt, FORMAT_DER, der.as_mut_ptr().cast(), &mut size) };
        der.truncate(size);
        (status == 0).then_some(der)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_library_is_an_error() {
        assert!(GnuTls::load(c"libgnutls-of-no-system.so.0").is_err());
    }

    #[test]
    fn a_library_without_the_functions_is_an_error() {
        assert!(GnuTls::load(c"libc.so.6").is_err());
    }
}
