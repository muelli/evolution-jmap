// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which command opens the script text in an external editor (item 180
//! step (d)).
//!
//! Precedence, argv, temp-file and spawn logic, plus the GSettings read
//! [`gsettings_command`] feeds into [`choose_command`]. [`read_if_changed`]
//! tells a poll loop whether [`write_temp_file`]'s path changed since its
//! last check. [`reap_in_background`] waits for a still-running [`spawn`]ed
//! child a closed page can no longer poll, so it does not sit as a zombie.

use std::ffi::CStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::ptr;

use gio_sys::{
    g_settings_get_user_value, g_settings_new_full, g_settings_schema_has_key,
    g_settings_schema_source_get_default, g_settings_schema_source_lookup, g_settings_schema_unref,
};
use glib_sys::{GTRUE, g_variant_get_string, g_variant_unref};
use gobject_sys::g_object_unref;
use jmap_backend_core::marshal::read_string;

use crate::filters::cache;

/// The external editor command to run, or [`EditorCommand::Default`] when
/// no command is configured. The page refuses to edit then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorCommand {
    /// Run this command line.
    Command(String),
    /// No command is configured anywhere. The page shows an error, because
    /// the default handler of the desktop gives no child process to watch.
    Default,
}

/// Picks the editor command, in the External Editor plugin's own order:
/// its GSettings `command` key first, then `$VISUAL`, then `$EDITOR`,
/// else [`EditorCommand::Default`]. A present but blank or whitespace-only
/// value is treated as absent, so an empty GSettings key falls through to
/// the environment instead of running nothing.
pub fn choose_command(
    gsettings_command: Option<&str>,
    visual: Option<&str>,
    editor: Option<&str>,
) -> EditorCommand {
    [gsettings_command, visual, editor]
        .into_iter()
        .find_map(|candidate| {
            let trimmed = candidate?.trim();
            (!trimmed.is_empty()).then(|| EditorCommand::Command(trimmed.to_string()))
        })
        .unwrap_or(EditorCommand::Default)
}

/// Reads the External Editor plugin's own `command` GSettings key
/// (`org.gnome.evolution.plugin.external-editor`), for [`choose_command`]'s
/// first precedence source. `None` when the plugin's schema is not
/// installed, has no such key, the user never set it, or it holds an
/// empty string.
pub fn gsettings_command() -> Option<String> {
    gsettings_string(c"org.gnome.evolution.plugin.external-editor", c"command")
}

/// Reads a string key's user-set value from an installed GSettings schema,
/// or `None` when the schema is not installed, has no such key, the user
/// never set it, or it holds an empty string.
///
/// This reads the user's own value, not the schema's compiled-in default:
/// the External Editor plugin's schema defaults `command` to `gedit`, a
/// program this host may not have, and a user who never touched the key
/// must read as "no editor configured", not as a silent choice of that
/// default.
///
/// `g_settings_new` aborts the whole process when `schema_id` names a
/// schema GLib has not registered, so this looks `schema_id` up through
/// `GSettingsSchemaSource` first: an uninstalled plugin's schema then
/// reads as a plain `None`, never a crash.
fn gsettings_string(schema_id: &CStr, key: &CStr) -> Option<String> {
    // SAFETY: `g_settings_schema_source_get_default` returns GLib's own
    // singleton (transfer none); nothing here frees it.
    let source = unsafe { g_settings_schema_source_get_default() };
    if source.is_null() {
        return None;
    }
    // SAFETY: `source` is non-null; `schema_id` is a valid NUL-terminated
    // string for the call's duration. The returned schema, if any, is
    // transfer full and unreffed below on every path.
    let schema = unsafe { g_settings_schema_source_lookup(source, schema_id.as_ptr(), GTRUE) };
    if schema.is_null() {
        return None;
    }
    // SAFETY: `schema` is non-null, owned by this call until the unref
    // below; `key` is a valid NUL-terminated string for the call's
    // duration.
    let has_key = unsafe { g_settings_schema_has_key(schema, key.as_ptr()) } != 0;
    let value = has_key
        .then(|| {
            // SAFETY: `schema` is non-null; NULL backend and path select
            // GLib's default backend and the schema's own path.
            let settings = unsafe { g_settings_new_full(schema, ptr::null_mut(), ptr::null()) };
            if settings.is_null() {
                return None;
            }
            // SAFETY: `settings` is non-null; `key` was just confirmed
            // present on its schema. Transfer full: null when the user
            // never set the key, otherwise a reference this call owns until
            // the unref below.
            let variant = unsafe { g_settings_get_user_value(settings, key.as_ptr()) };
            let value = if variant.is_null() {
                None
            } else {
                // SAFETY: `variant` is non-null; its string is borrowed
                // for the variant's lifetime, read here before the unref.
                let text = unsafe { read_string(g_variant_get_string(variant, ptr::null_mut())) };
                // SAFETY: `variant` is owned by this call.
                unsafe { g_variant_unref(variant) };
                text
            };
            // SAFETY: `settings` is a GObject this call owns.
            unsafe { g_object_unref(settings.cast()) };
            value
        })
        .flatten();
    // SAFETY: `schema` is owned by this call; every path above returns
    // before reaching here, so this runs exactly once.
    unsafe { g_settings_schema_unref(schema) };
    value
}

/// Splits an editor command line into an argv, with `file_path` appended
/// as its final argument. `command` is the string inside
/// [`EditorCommand::Command`]; the [`EditorCommand::Default`] case has no
/// command line to build an argv from.
///
/// Mirrors the GNOME External Editor plugin: the configured command plus
/// the file path, shell-word split so quoting in `command` still works.
/// The file path itself is appended whole, not shell-split, so a space in
/// the path stays one argument.
///
/// Returns `None` when `command` does not parse as a shell word sequence
/// (for example, an unmatched quote) or names no program at all.
pub fn build_argv(command: &str, file_path: &Path) -> Option<Vec<String>> {
    let mut argv = shlex::split(command)?;
    if argv.is_empty() {
        return None;
    }
    argv.push(file_path.to_string_lossy().into_owned());
    Some(argv)
}

/// The directory for the file of the editor.
///
/// A Flatpak has its own `/tmp`. An editor on the host sees only the cache
/// directory at the same path.
pub fn script_dir() -> io::Result<PathBuf> {
    script_dir_for(jmap_backend_core::flatpak::is_sandbox())
}

fn script_dir_for(sandbox: bool) -> io::Result<PathBuf> {
    if !sandbox {
        return Ok(std::env::temp_dir());
    }
    let dir = cache::cache_dir();
    cache::create_private_dir(&dir)?;
    Ok(dir)
}

/// Writes `script_text` to a new, private file inside `dir` and returns
/// its path, for a later step to spawn an external editor on.
///
/// The file is mode 600 from creation, with no window where it is
/// readable by another local account, and its name is unpredictable, so
/// another local process cannot pre-create or symlink the path before
/// this call opens it. Retries on a name collision; gives up after a
/// bounded number of tries.
pub fn write_temp_file(dir: &Path, script_text: &str) -> io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let pid = std::process::id();
    for attempt in 0..100u32 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(
            "evolution-jmap-filter-{pid}-{nanos}-{attempt}.sieve"
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(script_text.as_bytes())?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique external-editor temp file",
    ))
}

/// Starts `argv` as a child process: `argv[0]` is the program, the rest
/// are its arguments. Returns the running [`Child`] so the caller can
/// wait for it to finish editing before reloading the temp file.
///
/// Returns an error when `argv` is empty or the program cannot start
/// (not found, not executable, and so on).
pub fn spawn(argv: &[String]) -> io::Result<Child> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty external editor argv"))?;
    std::process::Command::new(program).args(args).spawn()
}

/// Waits for `child` on a detached thread, for a caller that must not block
/// its own thread until the editor exits.
///
/// `std::process::Child` does not wait on drop. A child nothing ever calls
/// `wait` on again becomes a zombie once it exits, holding its process-table
/// entry until this process itself exits. The page this module's session
/// belongs to stops polling `child` (`try_wait`) the moment it is closed,
/// which is exactly when the editor is still open as often as not; this
/// gives the one `wait` call such a child still needs somewhere to finish
/// without holding up the page's own teardown.
pub fn reap_in_background(mut child: Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// What [`write_temp_file`]'s path held last time a poll loop checked it,
/// for [`read_if_changed`] to compare against.
pub struct FileSnapshot(String);

/// Reads `path`'s current content, to compare against on a later poll.
pub fn snapshot_file(path: &Path) -> io::Result<FileSnapshot> {
    Ok(FileSnapshot(std::fs::read_to_string(path)?))
}

/// Re-reads `path` and returns its new content when it differs from
/// `since`, or `None` when the external editor has not written a
/// different script to it yet.
///
/// Compares content, not the file's modify time: a poll loop ties this
/// to a timer, not a filesystem event, so a save that lands within one
/// tick's resolution of the last poll is still caught, and a rewrite of
/// the same text (for example, the editor's own "save" on an unchanged
/// buffer) is correctly not reported as a change.
pub fn read_if_changed(path: &Path, since: &FileSnapshot) -> io::Result<Option<String>> {
    let contents = std::fs::read_to_string(path)?;
    Ok((contents != since.0).then_some(contents))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uninstalled_schema_reads_as_absent() {
        assert_eq!(
            gsettings_string(
                c"org.gnome.evolution-jmap.no-such-schema-at-all",
                c"command"
            ),
            None
        );
    }

    #[test]
    fn an_installed_schema_with_an_unknown_key_reads_as_absent() {
        assert_eq!(
            gsettings_string(
                c"org.gnome.evolution.plugin.external-editor",
                c"no-such-key-at-all"
            ),
            None
        );
    }

    #[test]
    fn the_real_schema_reads_as_absent_or_a_non_empty_string() {
        if let Some(value) = gsettings_command() {
            assert!(!value.is_empty());
        }
    }

    #[test]
    fn an_untouched_schema_default_reads_as_absent() {
        // The External Editor plugin's own schema defaults `command` to
        // `gedit`, a program this host may not have. A user who never set
        // the key must read as "no editor configured", not as a silent
        // choice of a program that may not exist.
        assert_eq!(gsettings_command(), None);
    }

    #[test]
    fn the_gsettings_key_wins_over_the_environment() {
        assert_eq!(
            choose_command(Some("gedit"), Some("vim"), Some("nano")),
            EditorCommand::Command("gedit".to_string())
        );
    }

    #[test]
    fn visual_wins_over_editor_when_gsettings_is_unset() {
        assert_eq!(
            choose_command(None, Some("vim"), Some("nano")),
            EditorCommand::Command("vim".to_string())
        );
    }

    #[test]
    fn editor_is_the_last_fallback() {
        assert_eq!(
            choose_command(None, None, Some("nano")),
            EditorCommand::Command("nano".to_string())
        );
    }

    #[test]
    fn no_source_set_means_the_default_handler() {
        assert_eq!(choose_command(None, None, None), EditorCommand::Default);
    }

    #[test]
    fn a_blank_gsettings_key_falls_through_to_the_environment() {
        assert_eq!(
            choose_command(Some("   "), Some("vim"), None),
            EditorCommand::Command("vim".to_string())
        );
    }

    #[test]
    fn a_blank_value_everywhere_means_the_default_handler() {
        assert_eq!(
            choose_command(Some(""), Some(""), Some("")),
            EditorCommand::Default
        );
    }

    #[test]
    fn a_command_with_surrounding_whitespace_is_trimmed() {
        assert_eq!(
            choose_command(Some("  gedit --wait  "), None, None),
            EditorCommand::Command("gedit --wait".to_string())
        );
    }

    #[test]
    fn a_bare_command_gets_the_file_path_appended() {
        assert_eq!(
            build_argv("gedit", Path::new("/tmp/x.sieve")),
            Some(vec!["gedit".to_string(), "/tmp/x.sieve".to_string()])
        );
    }

    #[test]
    fn command_flags_split_on_whitespace() {
        assert_eq!(
            build_argv("gedit --wait", Path::new("/tmp/x.sieve")),
            Some(vec![
                "gedit".to_string(),
                "--wait".to_string(),
                "/tmp/x.sieve".to_string(),
            ])
        );
    }

    #[test]
    fn quoting_in_the_command_line_still_works() {
        assert_eq!(
            build_argv(r#"emacsclient -c -a "" --wait"#, Path::new("/tmp/x.sieve")),
            Some(vec![
                "emacsclient".to_string(),
                "-c".to_string(),
                "-a".to_string(),
                String::new(),
                "--wait".to_string(),
                "/tmp/x.sieve".to_string(),
            ])
        );
    }

    #[test]
    fn a_space_in_the_file_path_stays_one_argument() {
        assert_eq!(
            build_argv("gedit", Path::new("/tmp/my file.sieve")),
            Some(vec!["gedit".to_string(), "/tmp/my file.sieve".to_string()])
        );
    }

    #[test]
    fn an_unmatched_quote_is_refused() {
        assert_eq!(build_argv(r#"gedit ""#, Path::new("/tmp/x.sieve")), None);
    }

    #[test]
    fn an_empty_command_names_no_program() {
        assert_eq!(build_argv("", Path::new("/tmp/x.sieve")), None);
    }

    #[test]
    fn a_whitespace_only_command_names_no_program() {
        assert_eq!(build_argv("   ", Path::new("/tmp/x.sieve")), None);
    }

    #[test]
    fn the_file_is_in_the_temp_dir_outside_a_sandbox() {
        assert_eq!(script_dir_for(false).unwrap(), std::env::temp_dir());
    }

    #[test]
    fn the_file_is_in_a_private_cache_dir_in_a_sandbox() {
        use std::os::unix::fs::PermissionsExt;

        let base =
            std::env::temp_dir().join(format!("jmap-ui-editor-cache-{}", std::process::id()));
        let cache_dir = base.join("filters");
        cache::CACHE_DIR_IN_TEST.set(Some(cache_dir.clone()));

        let dir = script_dir_for(true).unwrap();

        cache::CACHE_DIR_IN_TEST.set(None);
        assert_eq!(dir, cache_dir);
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_temp_file_holds_the_script_text() {
        let dir = std::env::temp_dir();
        let path = write_temp_file(&dir, "require [\"fileinto\"];").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "require [\"fileinto\"];"
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_temp_file_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir();
        let path = write_temp_file(&dir, "").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn spawn_starts_the_program_with_its_arguments() {
        let argv = build_argv("true", Path::new("/dev/null")).unwrap();
        let mut child = spawn(&argv).unwrap();
        let status = child.wait().unwrap();
        assert!(status.success());
    }

    #[test]
    fn spawn_reports_a_program_that_cannot_start() {
        let argv = vec!["evolution-jmap-no-such-editor-binary".to_string()];
        assert!(spawn(&argv).is_err());
    }

    #[test]
    fn spawn_refuses_an_empty_argv() {
        assert_eq!(spawn(&[]).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    /// A child still running when its last watcher stops polling it must
    /// not sit as a zombie forever: [`reap_in_background`] is the one place
    /// left to call `wait` on it. Linux-specific (`/proc`), the same as the
    /// rest of this provider's host assumptions.
    #[test]
    fn a_still_running_child_does_not_become_a_zombie_once_reaped_in_the_background() {
        let child = std::process::Command::new("sh")
            .arg("-c")
            .arg("sleep 0.2")
            .spawn()
            .unwrap();
        let pid = child.id();

        reap_in_background(child);

        // A child is a zombie for the short moment between its own exit and
        // the `wait` call of the reaper thread, so a single Z reading proves
        // nothing. What the reaper must do is release the process-table slot:
        // poll until /proc loses the entry.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            assert!(
                std::time::Instant::now() < deadline,
                "the child was never reaped: {stat}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn an_unchanged_file_reads_as_no_change() {
        let dir = std::env::temp_dir();
        let path = write_temp_file(&dir, "require [\"fileinto\"];").unwrap();
        let since = snapshot_file(&path).unwrap();
        assert_eq!(read_if_changed(&path, &since).unwrap(), None);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn an_edited_file_reads_back_its_new_text() {
        let dir = std::env::temp_dir();
        let path = write_temp_file(&dir, "require [\"fileinto\"];").unwrap();
        let since = snapshot_file(&path).unwrap();
        std::fs::write(&path, "require [\"vacation\"];").unwrap();
        assert_eq!(
            read_if_changed(&path, &since).unwrap(),
            Some("require [\"vacation\"];".to_string())
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_rewrite_with_the_same_text_is_not_a_change() {
        let dir = std::env::temp_dir();
        let path = write_temp_file(&dir, "require [\"fileinto\"];").unwrap();
        let since = snapshot_file(&path).unwrap();
        std::fs::write(&path, "require [\"fileinto\"];").unwrap();
        assert_eq!(read_if_changed(&path, &since).unwrap(), None);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn two_calls_do_not_collide() {
        let dir = std::env::temp_dir();
        let a = write_temp_file(&dir, "a").unwrap();
        let b = write_temp_file(&dir, "b").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "b");
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
    }

    /// Runs `test` again in a child process of this test binary with `envs`
    /// set, for a check that needs its own GSettings environment. GLib reads
    /// that environment once per process.
    fn run_in_child(test: &str, envs: &[(&str, &Path)]) {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(CHILD_MARKER, "1")
            .envs(envs.iter().copied())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child run of {test} failed: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    const CHILD_MARKER: &str = "JMAP_UI_EXTERNAL_EDITOR_CHILD";

    #[test]
    fn the_users_gsettings_command_is_read() {
        let test = "filters::external_editor::tests::the_users_gsettings_command_is_read";
        if std::env::var_os(CHILD_MARKER).is_some() {
            assert_eq!(gsettings_command().as_deref(), Some("vim -f"));
            return;
        }
        let dir =
            std::env::temp_dir().join(format!("jmap-ui-external-editor-{}", std::process::id()));
        let schemas = dir.join("schemas");
        let settings = dir.join("config/glib-2.0/settings");
        std::fs::create_dir_all(&schemas).unwrap();
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(
            schemas.join("org.gnome.evolution.plugin.external-editor.gschema.xml"),
            r#"<schemalist>
  <schema id="org.gnome.evolution.plugin.external-editor" path="/org/gnome/evolution/plugin/external-editor/">
    <key name="command" type="s"><default>'gedit'</default></key>
  </schema>
</schemalist>
"#,
        )
        .unwrap();
        let status = std::process::Command::new("glib-compile-schemas")
            .arg(&schemas)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::write(
            settings.join("keyfile"),
            "[org/gnome/evolution/plugin/external-editor]\ncommand='vim -f'\n",
        )
        .unwrap();

        run_in_child(
            test,
            &[
                ("GSETTINGS_SCHEMA_DIR", &schemas),
                ("GSETTINGS_BACKEND", Path::new("keyfile")),
                ("XDG_CONFIG_HOME", &dir.join("config")),
            ],
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_temp_file_in_a_missing_dir_fails_with_the_real_error() {
        let dir =
            std::env::temp_dir().join(format!("jmap-ui-no-such-dir-{}/inner", std::process::id()));

        let error = write_temp_file(&dir, "keep;\n").unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}
