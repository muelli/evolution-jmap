# Packaging evolution-jmap

This document is for distribution packagers. The upstream project does not
plan to file a Debian ITP or to maintain distribution packages. This document
shows what exists, what it proves and what a packager must still do.

## What the package contains

The package contains five modules. `evolution-data-server` and Evolution load
them with `dlopen`.

| Module | Install component |
| --- | --- |
| `libebookbackendjmap.so` (address book backend) | `book-backend` |
| `libecalbackendjmap.so` (calendar backend) | `cal-backend` |
| `libcameljmap.so` and `libcameljmap.urls` (Camel mail provider) | `camel-provider` |
| `module-jmap-backend.so` (collection backend, source registry) | `collection-backend` |
| `module-jmap-configuration.so` (account setup, Evolution) | `config-module` |

The install directories come from the `pkg-config` variables (`backenddir`,
`camel_providerdir`, `moduledir`) in `cmake/Backends.cmake`. The directories
are therefore correct on multiarch and `lib64` systems.

Build the modules against the exact EDS and Evolution versions that they will
run with. The ABI is not stable across releases (see `docs/eds-versions.md`).
A package split that lets the modules and Evolution use different versions is
a bug.

The modules link the private libraries of Evolution. These libraries are in
`pkg-config --variable=privlibdir evolution-shell-3.0` (`/usr/lib/evolution`
on Debian). The packaging gives this directory to the dependency scanner.
The modules that need it carry it as RUNPATH.

## Debian: the CPack `.deb`

The tested package build is CPack. `cmake/Packaging.cmake` configures it:

```bash
cmake -S . -B build -G Ninja -DCMAKE_INSTALL_PREFIX=/usr
cmake --build build
ctest --test-dir build -R '^package-deb'
cmake --build build --target package
```

These are the CTest tests:

- `package-deb`: builds the `.deb` and checks its file list and control
  fields (`cmake/tests/check-deb-package.cmake`).
- `package-deb-reproducible`: packages the tree three times with different
  `SOURCE_DATE_EPOCH` environments. The test requires identical bytes
  (`cmake/tests/check-deb-reproducible.cmake`).
- `package-deb-lintian`: runs `lintian`. The test fails unless `lintian` is
  clean (`cmake/tests/check-deb-lintian.cmake`). This test exists only if
  `lintian` is installed. The only override is
  `docs/packaging/lintian-overrides`. It accepts the `/usr/lib/evolution`
  RUNPATH on the four modules that need it.
- `package-deb-debuginfo`: checks that the main package has no debug info
  and that `evolution-jmap-dbgsym` has the debug file of each module, by
  build ID (`cmake/tests/check-deb-debuginfo.cmake`).

`ci/deb-debug-symbols.sh <main.deb> <dbgsym.ddeb>` installs the two packages
in a clean Ubuntu 26.04 podman container. It stops gdb in the entry function
of each module and requires a source file and line in the backtrace. Without
the dbgsym package, it fails. The nightly package workflow runs it before it
publishes the package.

## Debian: the `debian/` skeleton

`debian/` is a `dh` skeleton. A packager can use it as a start. It is not
ready for upload.

- `debian/control`: `Build-Depends` follows `ci/install-deps.sh`. It also
  contains `debhelper-compat (= 13)`, `cargo` and `rustc`. The binary package
  `Depends` on `evolution-data-server (>= 3.56)` and `evolution (>= 3.56)`.
- `debian/rules`: `dh` over the CMake/Ninja build. `override_dh_auto_install`
  installs the five components above. `override_dh_shlibdeps` gives the
  private library directory of Evolution to `dpkg-shlibdeps`.
  `override_dh_auto_test` does nothing, because the tests need crates.io.
- `debian/changelog` and `debian/copyright` are symlinks to
  `docs/packaging/changelog` and `docs/packaging/copyright`.
- `debian/watch` follows the GitHub `vX.Y.Z` tags. Nobody has tested it with
  `uscan`.

Build the package with `dpkg-buildpackage -us -uc -b`. This works only if
`~/.cargo/registry` already contains the crates from `rust/Cargo.lock`. A
Debian buildd has no network. See the next section.

### Rust dependencies: not solved here

Before `debian/rules` can build from a bare `.dsc`, the packager must choose
one of these options:

- **`cargo vendor`**: put the dependency graph into the source package. This
  is the usual approach for a Rust leaf package.
- **`debcargo`**: depend on one `librust-*-dev` package for each crate. Debian
  policy prefers this option. It is a large task that does not end.

### Copyright files

`tools/generate-debian-copyright.py` generates two files under
`docs/packaging/`. The `debian-copyright-in-sync` CTest test fails if the
files differ from the output of the script:

- `docs/packaging/copyright`: DEP-5 for the own source of this project. The
  script reads the REUSE metadata in `REUSE.toml`.
- `docs/packaging/third-party-notices`: a list of the crates.io crates that
  the shipped modules link. The list has one entry for each crate (name,
  version, SPDX licence, repository). It is not DEP-5, because the source
  package does not contain these sources.

```bash
ctest --test-dir build -R debian-copyright-in-sync
python3 tools/generate-debian-copyright.py                         # copyright
python3 tools/generate-debian-copyright.py --third-party-notices   # notices
```

## Fedora: the RPM

If `rpmbuild` is installed, `cmake/PackagingRpm.cmake` adds the CPack RPM
generator. It uses the same install tree and file list as the `.deb`.

The simplest way to build and lint the RPM is this command:

```bash
ci/rpm.sh
```

If `podman` is installed, `ci/rpm.sh` runs in a pinned Fedora container and
installs the build dependencies there. It builds into `build-rpm/`, runs
`cpack -G RPM` and runs `rpmlint --strict` on the result. With `--strict`, a
warning also makes the command fail, as a lintian tag does for the `.deb`. To build on the host, use
`ci/rpm.sh --host`. This command stops if `rpmbuild` or `rpmlint` is missing.

If `rpmbuild` and `rpmlint` are both installed at configure time, CTest has
two more tests:

```bash
cmake -S . -B build-rpm -G Ninja
ctest --test-dir build-rpm --output-on-failure -R '^package-rpm$|^package-rpm-lint$'
```

`package-rpm` builds the tree and runs `cpack -G RPM`. `package-rpm-lint` runs
after it. It fails if there is no RPM or if `rpmlint --strict` reports a
problem.

The `rpm` job in `.github/workflows/ci.yml` runs `ci/rpm.sh` on every push.

`ci/rpm-debug-symbols.sh <main.rpm> <debuginfo.rpm>` installs the two
packages in a clean container of the same Fedora image. It stops gdb in the
entry function of each module and requires a source file and line in the
backtrace. Without the debuginfo package, it fails. The `rpm` job runs it
after `ci/rpm.sh`.

## Flatpak: an extension for `org.gnome.Evolution`

The `org.gnome.Evolution` application on Flathub has the extension point
`org.gnome.Evolution.Extension`. The extension point is mounted at
`evolution/extensions`. Build the extension against the Flatpak runtime.
Modules that you build on the host link different EDS sonames. They do not
load in the sandbox.

`packaging/flatpak/org.gnome.Evolution.Extension.evolution-jmap.from-source.yml`
builds the extension `org.gnome.Evolution.Extension.evolution-jmap` (branch
`stable`) from this source tree. It uses the `rust-stable` and `llvm23` SDK
extensions. It builds with cargo offline.

1. Install the application, the SDK and the SDK extensions:

   ```bash
   flatpak install --user flathub org.gnome.Evolution org.gnome.Sdk//51 \
     org.freedesktop.Sdk.Extension.rust-stable org.freedesktop.Sdk.Extension.llvm23
   ```

2. Vendor the Rust crates. The manifest requires `packaging/flatpak/vendor`.
   It points cargo at this directory through
   `packaging/flatpak/cargo-vendor-config.toml`:

   ```bash
   cd rust && cargo vendor --locked --versioned-dirs ../packaging/flatpak/vendor && cd ..
   ```

3. Build and install the extension:

   ```bash
   flatpak-builder --user --install --force-clean \
     --state-dir packaging/flatpak/.flatpak-builder \
     packaging/flatpak/.build \
     packaging/flatpak/org.gnome.Evolution.Extension.evolution-jmap.from-source.yml
   ```

4. Check that Evolution shows the extension:

   ```bash
   flatpak info --show-extensions org.gnome.Evolution
   ```

5. If Evolution was open during the installation, quit it. Then stop its
   services and start Evolution again:

   ```bash
   flatpak kill org.gnome.Evolution
   ```

In the sandbox, the modules read the certificate authorities of the host with
the GnuTLS library of the runtime (`libgnutls.so.30`). They load it at run time,
so no package depends on it. Without it, they use the list of the runtime.

`ci/flatpak.sh` does steps 1 to 3 with one command. It uses a private Flatpak
installation in `build-flatpak/installation`, so it does not change your own
installation. It then checks in the sandbox of `org.gnome.Evolution` that
each JMAP module is in the extension and that `ldd` finds every library that
the modules link. A module that was built against a different EDS fails this
check. `ci/flatpak.sh --check` does only the check, on the last build. The
first run downloads several GB.

The extension ships its modules without debug info, but with their symbol
tables, so a backtrace shows function names.
`packaging/flatpak/split-debug.sh` moves the debug info into a second
extension, `org.gnome.Evolution.Extension.evolution_jmap.Debug`. A Flatpak
ref allows no dash before `.Debug`, so this name has an underscore. To get
source files and lines in a backtrace, install the debug extension and run
gdb in the sandbox:

```bash
flatpak install --user org.gnome.Evolution.Extension.evolution_jmap.Debug
flatpak run --devel --command=gdb org.gnome.Evolution
```

gdb finds the debug files with no settings. `ci/flatpak.sh` checks that gdb
names a source line in each module.

`.github/workflows/flatpak-build.yml` runs `ci/flatpak.sh` each Monday and on
`workflow_dispatch`.

The extension branch must be the same as the branch of the Evolution
application.

The extension contains the translations, the licence of this project and the
list of the third-party crates, as the `.deb` does. The test `flatpak-content`
runs the install commands of the manifest on the current build. It fails if a
file of the `.deb` is missing in the extension.

## Reproducible builds

`ci/checks.sh`, `ci/build.sh` and `ci/reproducible.sh` define the build.
GitHub Actions and GitLab CI only call them. `ci/reproducible.sh` builds
`jmap-mockd` twice in different directories with `--remap-path-prefix` and
`SOURCE_DATE_EPOCH`. It fails if the binaries differ. `rust/rust-toolchain.toml`
pins the toolchain. `rust/Cargo.lock` pins the dependencies. To check a
release, see `docs/verifying-artifacts.md`.

## Summary

| Area | State |
| --- | --- |
| CPack `.deb`, lintian-clean, tested by CTest | Done |
| Reproducible `.deb` | Done |
| `debian/` dh skeleton | Builds locally with a warm cargo cache; not tested on a buildd |
| `debian/copyright` and third-party notices | Generated and checked by CTest |
| `debian/watch` | Not tested |
| Crate vendoring for Debian | Not started |
| CPack RPM, `rpmlint --strict` | Done (`ci/rpm.sh` on every push, `package-rpm` tests) |
| Flatpak extension | Builds from source (`ci/flatpak.sh`, weekly in CI); not submitted to Flathub |
