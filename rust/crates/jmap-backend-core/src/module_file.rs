// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The file of this module on disk, and a check that it is still the file
//! that the process loaded.
//!
//! A package upgrade replaces the module files. A process that started
//! before the upgrade keeps the old code until it exits. Such a process
//! cannot see the new version, but it can see that the file at its own path
//! is a different file. It then writes one warning to the log.
//!
//! Each module file has its own copy of this crate, so each module checks
//! its own file.

use std::ffi::{CStr, OsStr, c_void};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use glib_sys::{
    GMainContext, g_source_attach, g_source_get_id, g_source_set_callback, g_source_unref,
    g_timeout_source_new_seconds, gboolean, gpointer,
};

/// The time between two checks of the timer, in seconds.
const CHECK_SECONDS: u32 = 300;

/// The identity of a file: its device and its inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    device: u64,
    inode: u64,
}

impl FileId {
    /// Reads the identity of the file at `path`. It follows symbolic links.
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// What happened to the file of a module after the process loaded it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The path holds a different file, as after a package upgrade.
    Replaced,
    /// The path holds no file, as after the removal of the package.
    Removed,
}

impl Change {
    fn verb(self) -> &'static str {
        match self {
            Change::Replaced => "replaced",
            Change::Removed => "removed",
        }
    }
}

/// Compares the file that the process loaded with the result of a new read
/// of its path. A read that fails for another reason than a missing file
/// proves nothing, so it is no change.
pub fn compare(loaded: FileId, now: std::io::Result<FileId>) -> Option<Change> {
    match now {
        Ok(now) if now == loaded => None,
        Ok(_) => Some(Change::Replaced),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(Change::Removed),
        Err(_) => None,
    }
}

/// The file of one module and the state of its warning.
#[derive(Debug)]
pub struct Watch {
    module: String,
    path: PathBuf,
    loaded: FileId,
    warned: AtomicBool,
}

impl Watch {
    /// Records the file at `path` as the file that the process loaded for
    /// `module`. Call it when the module loads.
    pub fn record(module: &str, path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            module: module.to_owned(),
            path: path.to_owned(),
            loaded: FileId::of(path)?,
            warned: AtomicBool::new(false),
        })
    }

    /// Reads the path again. The first call that finds a change writes a
    /// warning with [`crate::version::STRING`] to the log.
    pub fn check(&self) -> Option<Change> {
        let change = compare(self.loaded, FileId::of(&self.path))?;
        if !self.warned.swap(true, Ordering::AcqRel) {
            let process = crate::version::process_name();
            let version = crate::version::STRING;
            let module = self.module.as_str();
            let message = self.warning(change, &process, crate::flatpak::is_sandbox());
            let path = self.path.display().to_string();
            tracing::warn!(
                target: "evolution_jmap::version",
                process = process.as_str(),
                module,
                version,
                path = path.as_str(),
                change = change.verb(),
                "{message}"
            );
        }
        Some(change)
    }

    /// The text of the warning about `change` for the log of `process`.
    fn warning(&self, change: Change, process: &str, sandbox: bool) -> String {
        let version = crate::version::STRING;
        let path = self.path.display();
        let module = &self.module;
        // An update of the extension leaves no file at the path in a running sandbox.
        let verb = match change {
            Change::Removed if sandbox => "updated or removed",
            _ => change.verb(),
        };
        let mut text = format!(
            "{version}: the file {path} of {module} was {verb} after {process} loaded it. \
             {process} runs the old file until it starts again"
        );
        if sandbox {
            text.push_str(&format!(
                ". To restart all parts, quit Evolution, run \"{}\" in a terminal, \
                 and start Evolution again",
                crate::flatpak::KILL_COMMAND
            ));
        }
        text
    }
}

/// The watch of this module file, or `None` when its path is not known.
static WATCH: OnceLock<Option<Watch>> = OnceLock::new();

/// Records the file of this module and starts a timer on the default main
/// context that checks it. Only the first call does something.
pub fn start(module: &str) {
    let mut first = false;
    let watch = WATCH.get_or_init(|| {
        first = true;
        let path = own_path()?;
        match Watch::record(module, &path) {
            Ok(watch) => Some(watch),
            Err(error) => {
                tracing::debug!("no file check for {module}: {}: {error}", path.display());
                None
            }
        }
    });
    if let (true, Some(watch)) = (first, watch.as_ref()) {
        // SAFETY: null is the default main context. `WATCH` is a static.
        unsafe { attach(std::ptr::null_mut(), CHECK_SECONDS, watch) };
    }
}

/// Checks the file of this module now. `None` also when [`start`] did not
/// run or did not find the file.
pub fn check() -> Option<Change> {
    WATCH.get()?.as_ref()?.check()
}

/// The path of the object file that holds this code: the module file in a
/// process that loaded a module, else the executable.
pub fn own_path() -> Option<PathBuf> {
    static ANCHOR: u8 = 0;
    // SAFETY: `Dl_info` holds only pointers and integers, so all zero bits are a valid value.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: `dladdr` fills `info` and accepts any address.
    let found = unsafe { libc::dladdr((&raw const ANCHOR).cast::<c_void>(), &mut info) };
    if found == 0 || info.dli_fname.is_null() {
        return None;
    }
    // SAFETY: a non-null `dli_fname` is a string that the loader keeps.
    let name = unsafe { CStr::from_ptr(info.dli_fname) };
    Some(PathBuf::from(OsStr::from_bytes(name.to_bytes())))
}

/// Attaches a timer to `context` (null for the default main context) that
/// calls [`Watch::check`] each `seconds`. The timer removes itself after the
/// check found a change. Returns the id of the source.
///
/// # Safety
///
/// `context` must be null or a live `GMainContext`.
unsafe fn attach(context: *mut GMainContext, seconds: u32, watch: &'static Watch) -> u32 {
    // SAFETY: the source is new, and `context` is null or live by the
    // contract. The callback data is a static, so it needs no release.
    unsafe {
        let source = g_timeout_source_new_seconds(seconds);
        g_source_set_callback(
            source,
            Some(tick),
            std::ptr::from_ref(watch).cast_mut().cast(),
            None,
        );
        g_source_attach(source, context);
        let id = g_source_get_id(source);
        g_source_unref(source);
        id
    }
}

/// The timer callback. It keeps the timer while the file is the loaded file.
unsafe extern "C" fn tick(data: gpointer) -> gboolean {
    // SAFETY: `data` is the `&'static Watch` that `attach` gave to the source.
    let watch = unsafe { &*data.cast::<Watch>() };
    let change = crate::trampoline::guard("module file check", None, || watch.check());
    if change.is_some() {
        glib_sys::GFALSE
    } else {
        glib_sys::GTRUE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A new directory for one test.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jmap-module-file-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Replaces `path` as a package manager does: a new file, then a rename.
    fn replace(path: &Path) {
        let new = path.with_extension("dpkg-new");
        std::fs::write(&new, b"new build").unwrap();
        std::fs::rename(&new, path).unwrap();
    }

    #[test]
    fn a_file_that_did_not_change_is_no_change() {
        let dir = scratch("same");
        let path = dir.join("module.so");
        std::fs::write(&path, b"old build").unwrap();
        let watch = Watch::record("jmap-test", &path).unwrap();
        assert_eq!(watch.check(), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_replaced_by_a_rename_is_replaced() {
        let dir = scratch("replaced");
        let path = dir.join("module.so");
        std::fs::write(&path, b"old build").unwrap();
        let watch = Watch::record("jmap-test", &path).unwrap();
        replace(&path);
        assert_eq!(watch.check(), Some(Change::Replaced));
        assert_eq!(watch.check(), Some(Change::Replaced), "the result stays");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_is_gone_is_removed() {
        let dir = scratch("removed");
        let path = dir.join("module.so");
        std::fs::write(&path, b"old build").unwrap();
        let watch = Watch::record("jmap-test", &path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(watch.check(), Some(Change::Removed));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn in_a_sandbox_the_warning_names_the_update_and_the_command() {
        let watch = Watch {
            module: "jmap-test".to_owned(),
            path: "/app/module.so".into(),
            loaded: FileId {
                device: 1,
                inode: 2,
            },
            warned: AtomicBool::new(false),
        };
        let version = crate::version::STRING;
        assert_eq!(
            watch.warning(Change::Removed, "evolution", false),
            format!(
                "{version}: the file /app/module.so of jmap-test was removed after evolution \
                 loaded it. evolution runs the old file until it starts again"
            )
        );
        for (change, verb) in [
            (Change::Removed, "updated or removed"),
            (Change::Replaced, "replaced"),
        ] {
            assert_eq!(
                watch.warning(change, "evolution", true),
                format!(
                    "{version}: the file /app/module.so of jmap-test was {verb} after evolution \
                     loaded it. evolution runs the old file until it starts again. To restart \
                     all parts, quit Evolution, run \"flatpak kill org.gnome.Evolution\" in a \
                     terminal, and start Evolution again"
                )
            );
        }
    }

    #[test]
    fn a_read_that_fails_for_another_reason_is_no_change() {
        let loaded = FileId {
            device: 1,
            inode: 2,
        };
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(compare(loaded, Err(denied)), None);
        let other_device = FileId {
            device: 3,
            inode: 2,
        };
        assert_eq!(compare(loaded, Ok(other_device)), Some(Change::Replaced));
    }

    #[test]
    fn a_symbolic_link_to_the_same_file_is_no_change() {
        let dir = scratch("link");
        let path = dir.join("module.so");
        std::fs::write(&path, b"old build").unwrap();
        let link = dir.join("link.so");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let watch = Watch::record("jmap-test", &link).unwrap();
        assert_eq!(watch.check(), None);
        replace(&path);
        assert_eq!(watch.check(), Some(Change::Replaced));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_own_path_is_the_object_file_of_this_code() {
        let own = own_path().expect("dladdr knows the test binary");
        assert_eq!(
            std::fs::canonicalize(own).unwrap(),
            std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap()
        );
    }

    #[test]
    fn the_timer_finds_the_change_and_then_removes_itself() {
        let dir = scratch("timer");
        let path = dir.join("module.so");
        std::fs::write(&path, b"old build").unwrap();
        let watch: &'static Watch = Box::leak(Box::new(Watch::record("jmap-test", &path).unwrap()));
        // SAFETY: the context is new and this test owns it. `id` is the id
        // of a source of this context.
        unsafe {
            let context = glib_sys::g_main_context_new();
            let id = attach(context, 1, watch);
            let deadline = Instant::now() + Duration::from_millis(2500);
            while Instant::now() < deadline {
                glib_sys::g_main_context_iteration(context, glib_sys::GFALSE);
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!watch.warned.load(Ordering::Acquire), "no change yet");
            assert!(
                !glib_sys::g_main_context_find_source_by_id(context, id).is_null(),
                "the timer stays while the file is the loaded file"
            );
            replace(&path);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !watch.warned.load(Ordering::Acquire) && Instant::now() < deadline {
                glib_sys::g_main_context_iteration(context, glib_sys::GFALSE);
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(
                watch.warned.load(Ordering::Acquire),
                "the timer did not check"
            );
            assert!(
                glib_sys::g_main_context_find_source_by_id(context, id).is_null(),
                "the timer is still there after it found the change"
            );
            glib_sys::g_main_context_unref(context);
            // SAFETY: the `Box::leak` above made `watch`, and its source is gone.
            drop(Box::from_raw(std::ptr::from_ref(watch).cast_mut()));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
