// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Compiles into the crate the directory that contains the installed
//! translation catalogues.
//!
//! `EVOLUTION_JMAP_LOCALEDIR` comes from CMake, which knows the install
//! prefix. A plain `cargo build` has no prefix and gets gettext's own
//! compiled-in default. Thus an uninstalled build behaves exactly as if
//! nothing bound the domain.
//!
//! The value is re-exported under a second name, so `i18n.rs` can use
//! `env!` and not `option_env!`. `env!` expands to a literal, so the
//! directory can be a `&CStr` constant and not an allocation at each call.

//! It also makes the version string of the modules, see `version` below.
//!
//! It also re-emits the one `eds-sys` feature cfg that this crate's sources
//! need. The detection itself is in `eds-sys/build.rs` and this file does not
//! repeat it. `jmap-mail/build.rs`'s module comment tells why each dependent
//! duplicates only the re-emission.

/// The `eds-sys` feature that `oauth2.rs` uses in `#[cfg]`: whether the
/// installed EDS has upstream's own dynamically-registered-client OAuth 2.0
/// service (`EOAuth2ServiceDynamic`, method "OAuth2Dynamic"). Where it
/// exists, it replaces this project's own `EOAuth2Service`.
const EDS_FEATURES: &[&str] = &["eds_oauth2_dynamic"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    version();
    println!("cargo::rerun-if-env-changed=EVOLUTION_JMAP_LOCALEDIR");

    let dir = std::env::var("EVOLUTION_JMAP_LOCALEDIR")
        .unwrap_or_else(|_| "/usr/share/locale".to_owned());
    println!("cargo::rustc-env=EVOLUTION_JMAP_LOCALE_DIR={dir}");

    for feature in EDS_FEATURES {
        // Declare it even if this EDS does not set it, so `-D warnings` does
        // not fail on the `#[cfg]`s that it does not satisfy.
        println!("cargo::rustc-check-cfg=cfg({feature})");
        let key = format!("DEP_EVOLUTION_DATA_SERVER_{}", feature.to_uppercase());
        println!("cargo:rerun-if-env-changed={key}");
        if std::env::var_os(&key).is_some() {
            println!("cargo::rustc-cfg={feature}");
        }
    }
}

/// Sets `EVOLUTION_JMAP_VERSION_STRING`, which `src/version.rs` holds.
///
/// The form is "evolution-jmap <version> (<commit>)", with "-dirty" after the
/// commit for a changed tree. CMake gives the package version in
/// `EVOLUTION_JMAP_VERSION`, so the string and the `.deb` agree. A plain
/// `cargo build` uses the crate version. `EVOLUTION_JMAP_COMMIT` replaces the
/// commit for a build from a tree with no git.
fn version() {
    println!("cargo::rerun-if-env-changed=EVOLUTION_JMAP_VERSION");
    println!("cargo::rerun-if-env-changed=EVOLUTION_JMAP_COMMIT");

    let version = std::env::var("EVOLUTION_JMAP_VERSION")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION")
        });
    let commit = std::env::var("EVOLUTION_JMAP_COMMIT")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=EVOLUTION_JMAP_VERSION_STRING=evolution-jmap {version} ({commit})");
}

/// The short commit of the source tree, with "-dirty" if a tracked file differs.
///
/// It also tells cargo to run this script again when HEAD, the branch or the
/// index changes. An edit that is not in the index changes nothing that cargo
/// examines, so "-dirty" can come late for such an edit.
fn git_commit() -> Option<String> {
    let commit = git(&["rev-parse", "--short=12", "HEAD"])?;
    for path in ["HEAD", "index", "packed-refs"] {
        rerun_if_git_path_changed(path);
    }
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        rerun_if_git_path_changed(&branch);
    }
    // `--no-optional-locks`: do not write the index. A write makes cargo run
    // this script again at each build.
    let status = git(&[
        "--no-optional-locks",
        "status",
        "--porcelain",
        "--untracked-files=no",
    ]);
    let dirty = status.is_none_or(|status| !status.is_empty());
    Some(if dirty {
        format!("{commit}-dirty")
    } else {
        commit
    })
}

/// Cargo runs the script at each build for a path that does not exist, so
/// only an existing path is given.
fn rerun_if_git_path_changed(path: &str) {
    if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", path])
        && std::path::Path::new(&path).exists()
    {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// The trimmed standard output of a git command in this crate's directory, or
/// `None` if git is absent or fails.
fn git(args: &[&str]) -> Option<String> {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR")?;
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
