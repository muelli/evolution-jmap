# APT repository

The project publishes a signed APT repository for Ubuntu 26.04 (amd64). It
contains the `evolution-jmap` package. The URL is
<https://muelli.github.io/evolution-jmap/>.

The repository has two suites:

- `stable`: the packages of final releases
- `testing`: the packages of all releases, with release candidates (tags
  that contain `-rc`)

## Install

1. Install the signing key:

   ```bash
   sudo install -d -m 0755 /etc/apt/keyrings
   curl -fsSL https://muelli.github.io/evolution-jmap/evolution-jmap-archive-keyring.asc \
     | sudo tee /etc/apt/keyrings/evolution-jmap.asc > /dev/null
   ```

2. Verify the key fingerprint. Make sure that this command shows
   `41FC C42D D98E DAB7 3131  7DA4 E5A7 D513 5E2D 3305`. The
   [README](../README.md#installing-the-package) in the source repository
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

## The key

The key restricts trust to this repository. `Signed-By` makes `apt` accept
this key for this source only.

The binary form of the key is
`evolution-jmap-archive-keyring.gpg`, at the same URL. Use it if your
tools need a dearmored keyring.

## How the repository is made

The release workflow runs after each release. It downloads the `.deb` file
of every GitHub release. It builds the repository with `ci/apt-repo.sh` and
signs it. Then it publishes the result on GitHub Pages. The workflow also
attests the index files (`Release`, `InRelease`, `Release.gpg` and
`Packages*`). To verify an attestation, see
[verifying-artifacts.md](verifying-artifacts.md).

Each package in the repository is the same file as the `.deb` in the
GitHub release. You can compare the checksums.
