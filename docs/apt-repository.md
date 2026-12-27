# APT repository

The project publishes a signed APT repository for Ubuntu 26.04 (amd64). It
contains the `evolution-jmap` package. The URL is
<https://muelli.github.io/evolution-jmap/>.
The repository does not contain releases before 0.8.0. They are for Ubuntu
24.04.

The repository has three suites:

- `stable`: the packages of final releases
- `testing`: the packages of all releases, with release candidates (tags
  that contain `-rc`)
- `nightly`: one package for each commit on `master`

The [project website](https://muelli.github.io/evolution-jmap/) shows the
same install steps.

## Install

1. Install the signing key:

   ```bash
   sudo install -d -m 0755 /etc/apt/keyrings
   curl -fsSL https://muelli.github.io/evolution-jmap/evolution-jmap-archive-keyring.asc \
     | sudo tee /etc/apt/keyrings/evolution-jmap.asc > /dev/null
   ```

2. Verify the key fingerprint. Make sure that this command shows
   `41FC C42D D98E DAB7 3131  7DA4 E5A7 D513 5E2D 3305`. The
   [README](../README.md#install) in the source repository
   shows the same fingerprint.

   ```bash
   gpg --show-keys --with-fingerprint /etc/apt/keyrings/evolution-jmap.asc
   ```

3. Add the source:

   ```bash
   sudo tee /etc/apt/sources.list.d/evolution-jmap.sources > /dev/null <<'EOF2'
   Types: deb
   URIs: https://muelli.github.io/evolution-jmap/
   Suites: stable
   Components: main
   Architectures: amd64
   Signed-By: /etc/apt/keyrings/evolution-jmap.asc
   EOF2
   ```

4. Install the package:

   ```bash
   sudo apt update
   sudo apt install evolution-jmap
   ```

`apt upgrade` installs later versions.

## Use release candidates

To get release candidates, write `Suites: testing` in the `.sources` file.
Then run `sudo apt update`. The `testing` suite also has all stable
versions. `apt` installs the highest version.

To go back to final releases, write `Suites: stable`.

## Use nightly packages

A nightly package is untested software from the tip of `master`. To
opt in, add `nightly` to the `Suites` line:

```
Suites: stable nightly
```

Then run `sudo apt update` and install from the suite by name:

```bash
sudo apt install evolution-jmap/nightly
```

The `Release` file of the `nightly` suite has the fields `NotAutomatic` and
`ButAutomaticUpgrades`. `apt` gives all nightly packages priority 100.
The `stable` suite has priority 500. Therefore:

- `apt install evolution-jmap` and `apt upgrade` do not change a stable
  system to a nightly package.
- After you install a nightly package, `apt upgrade` installs the newer
  nightly packages.
- When a release is newer than your nightly package, `apt upgrade`
  installs the release.

To go back, remove `nightly` from the `Suites` line. Then run
`sudo apt update` and `sudo apt install evolution-jmap=<version>` with a
stable version. `apt-cache policy evolution-jmap` shows the versions.

The version of a nightly package is `<next>~~git<time>.<commit>` after a
final release, for example `0.8.0~~git20261129120000.9cbaabf7` after 0.7.2.
After a release candidate, it is `0.8.0~rc1+git<time>.<commit>`. The time is
the commit time in UTC. The version sorts above the last release and below
the next one. A release candidate must use the version `0.8.0~rc1` in
`CMakeLists.txt`. `cmake/tests/check-nightly-version.sh` checks the order.

The `nightly` release keeps the last 30 files: the package and the debug
package of the last 15 builds. The repository has all 15 packages, but the
debug packages of the last 5 builds only. GitHub Pages allows 1 GB for the
site, and a debug package is 3 times as large as the package. Each package
has a Sigstore attestation, like a release.

## Debug symbols

Each release and nightly package from 0.8.2 on also has an
`evolution-jmap-dbgsym` package. It carries the debug info a crash
backtrace needs, and depends on the exact
`evolution-jmap` build it was made from. The main package stays stripped,
so installing it does not need the debug package. Install it with:

```bash
sudo apt install evolution-jmap-dbgsym
```

## The key

The key restricts trust to this repository. `Signed-By` makes `apt` accept
this key for this source only.

The binary form of the key is
`evolution-jmap-archive-keyring.gpg`, at the same URL. Use it if your
tools need a dearmored keyring.

## How the repository is made

The release workflow runs after each release. The nightly workflow
(`.github/workflows/nightly-deb.yml`) runs after each push to `master`. It
builds a package and uploads it to one rolling pre-release, tagged
`nightly`. The nightly workflow then calls `apt-repo.yml`. The release
workflow starts `apt-repo.yml` on `master`, because a GitHub Pages deploy
from a tag does not go live. Then it waits until the `Packages` file of the
suite lists the new version, and fails if that does not happen in 40
minutes. `apt-repo.yml` downloads
the `.deb` and, where a release has one, the `.ddeb` file of every GitHub
release. `ci/apt-repo.sh` puts a `.ddeb` in the pool under a `.deb` name,
since `apt` does not look for `.ddeb`; its `Package:` field still says
`evolution-jmap-dbgsym`. The `nightly` pre-release goes into
the `nightly` suite only. It builds the repository and the website (`website/`) with
`ci/apt-repo.sh` and signs the repository. Then it publishes the result on GitHub Pages. The workflow also
attests the index files (`Release`, `InRelease`, `Release.gpg` and
`Packages*`). To verify an attestation, see
[verifying-artifacts.md](verifying-artifacts.md).

Each package in the repository is the same file as the `.deb` in the
GitHub release. You can compare the checksums.
