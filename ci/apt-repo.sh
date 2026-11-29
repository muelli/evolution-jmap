#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build the signed APT repository (a static site) from release .deb files.
#
#   ci/apt-repo.sh DEBS_DIR SITE_DIR
#
# DEBS_DIR/stable/*.deb is the set for the "stable" suite (final releases).
# DEBS_DIR/testing/*.deb is the set for "testing" (all releases, with RCs).
# SITE_DIR must not exist or must be empty. The site is rebuilt from scratch.
# APT_SIGNING_KEY holds the armored, passphrase-less OpenPGP secret key.
# APT_REPO_URL (optional) is the public URL, used on the index page only.
set -euo pipefail

debs="${1:?usage: apt-repo.sh DEBS_DIR SITE_DIR}"
site="${2:?usage: apt-repo.sh DEBS_DIR SITE_DIR}"
: "${APT_SIGNING_KEY:?APT_SIGNING_KEY is empty: set the repository secret}"
url="${APT_REPO_URL:-https://muelli.github.io/evolution-jmap/}"
suites="stable testing"

die() { echo "apt-repo: $*" >&2; exit 1; }

for tool in apt-ftparchive dpkg-deb gpg gzip; do
    command -v "$tool" >/dev/null || die "$tool is not installed"
done
for suite in $suites; do
    [ -d "$debs/$suite" ] || die "$debs/$suite does not exist"
done
if [ -d "$site" ] && [ -n "$(ls -A "$site")" ]; then
    die "$site is not empty"
fi
mkdir -p "$site"

work="$(mktemp -d)"
export GNUPGHOME="$work/gnupg"
mkdir -m 700 "$GNUPGHOME"
trap 'gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf "$work"' EXIT

# printf is a builtin, so the key never appears in a process argument list.
printf '%s\n' "$APT_SIGNING_KEY" | gpg --batch --quiet --import 2>/dev/null \
    || die "APT_SIGNING_KEY is not a valid OpenPGP secret key"
fpr="$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ {print $10; exit}')"
[ -n "$fpr" ] || die "APT_SIGNING_KEY holds no secret key"

# One pool for both suites. The same file name must mean the same bytes.
pool="$site/pool/main"
archs=""
for suite in $suites; do
    for deb in "$debs/$suite"/*.deb; do
        [ -e "$deb" ] || continue
        name="$(dpkg-deb -f "$deb" Package)"
        arch="$(dpkg-deb -f "$deb" Architecture)"
        dir="$pool/${name:0:1}/$name"
        mkdir -p "$dir"
        dest="$dir/$(basename "$deb")"
        if [ -e "$dest" ]; then
            cmp -s "$deb" "$dest" || die "$(basename "$deb") differs between releases"
        else
            cp "$deb" "$dest"
        fi
        case " $archs " in *" $arch "*) ;; *) archs="$archs $arch" ;; esac
    done
done
archs="${archs# }"
: "${archs:=amd64}"

for suite in $suites; do
    # apt-ftparchive writes "Filename:" relative to its working directory, so
    # give each suite a pool that holds only its own packages.
    stage="$work/stage/$suite"
    mkdir -p "$stage/pool/main"
    for deb in "$debs/$suite"/*.deb; do
        [ -e "$deb" ] || continue
        name="$(dpkg-deb -f "$deb" Package)"
        mkdir -p "$stage/pool/main/${name:0:1}/$name"
        cp "$deb" "$stage/pool/main/${name:0:1}/$name/"
    done

    dist="$site/dists/$suite"
    for arch in $archs; do
        bin="$dist/main/binary-$arch"
        mkdir -p "$bin"
        (cd "$stage" && apt-ftparchive --arch "$arch" packages pool) > "$bin/Packages"
        gzip -9n < "$bin/Packages" > "$bin/Packages.gz"
    done

    apt-ftparchive \
        -o APT::FTPArchive::Release::Origin=evolution-jmap \
        -o APT::FTPArchive::Release::Label=evolution-jmap \
        -o APT::FTPArchive::Release::Suite="$suite" \
        -o APT::FTPArchive::Release::Codename="$suite" \
        -o APT::FTPArchive::Release::Architectures="$archs" \
        -o APT::FTPArchive::Release::Components=main \
        -o APT::FTPArchive::Release::Description="evolution-jmap packages ($suite)" \
        -o APT::FTPArchive::MD5=false \
        -o APT::FTPArchive::SHA1=false \
        release "$dist" > "$work/Release"
    mv "$work/Release" "$dist/Release"

    gpg --batch --yes --local-user "$fpr" --digest-algo SHA512 \
        --clearsign --output "$dist/InRelease" "$dist/Release"
    gpg --batch --yes --local-user "$fpr" --digest-algo SHA512 \
        --armor --detach-sign --output "$dist/Release.gpg" "$dist/Release"
done

gpg --batch --armor --export "$fpr" > "$site/evolution-jmap-archive-keyring.asc"
gpg --batch --export "$fpr" > "$site/evolution-jmap-archive-keyring.gpg"

cat > "$site/index.html" <<EOF
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>evolution-jmap APT repository</title>
</head>
<body>
<h1>evolution-jmap APT repository</h1>
<p>Packages for Ubuntu 26.04 (amd64). Signing key fingerprint:</p>
<pre>$fpr</pre>
<p>Install the key:</p>
<pre>sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL ${url}evolution-jmap-archive-keyring.asc \\
  | sudo tee /etc/apt/keyrings/evolution-jmap.asc &gt;/dev/null</pre>
<p>Add the source (use <code>testing</code> for release candidates):</p>
<pre>sudo tee /etc/apt/sources.list.d/evolution-jmap.sources &gt;/dev/null &lt;&lt;'SRC'
Types: deb
URIs: ${url}
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/evolution-jmap.asc
SRC
sudo apt update
sudo apt install evolution-jmap</pre>
<p>Details: <a href="https://github.com/muelli/evolution-jmap/blob/master/docs/apt-repository.md">docs/apt-repository.md</a></p>
</body>
</html>
EOF

echo "apt-repo: wrote $site (key $fpr, architectures: $archs)"
