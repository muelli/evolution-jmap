#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Build the signed APT repository and the project website (a static site).
#
#   ci/apt-repo.sh DEBS_DIR SITE_DIR
#
# DEBS_DIR/stable/*.deb is the set for the "stable" suite (final releases).
# DEBS_DIR/testing/*.deb is the set for "testing" (all releases, with RCs).
# DEBS_DIR/nightly/*.deb is the set for "nightly" (one package per master
# commit). Its Release file has NotAutomatic, so apt never selects it unless
# the user asks, and ButAutomaticUpgrades, so an installed nightly upgrades.
# SITE_DIR must not exist or must be empty. The site is rebuilt from scratch.
# APT_SIGNING_KEY holds the armored, passphrase-less OpenPGP secret key.
# APT_REPO_URL (optional) is the public URL, used on the index page only.
# NIGHTLY_DBGSYM_KEEP (default 5): the nightly suite has the debug packages of
# this many newest builds. The rolling release keeps more of them.
# APT_SITE_LIMIT (default 1000000000): the largest site in bytes. GitHub Pages
# allows 1 GB. The script fails above it.
# The website comes from website/ (see ci/website-build.py).
set -euo pipefail

debs="${1:?usage: apt-repo.sh DEBS_DIR SITE_DIR}"
site="${2:?usage: apt-repo.sh DEBS_DIR SITE_DIR}"
: "${APT_SIGNING_KEY:?APT_SIGNING_KEY is empty: set the repository secret}"
url="${APT_REPO_URL:-https://muelli.github.io/evolution-jmap/}"
suites="stable testing nightly"
dbgsym_keep="${NIGHTLY_DBGSYM_KEEP:-5}"
site_limit="${APT_SITE_LIMIT:-1000000000}"
website="$(cd "$(dirname "$0")/../website" && pwd)"

die() { echo "apt-repo: $*" >&2; exit 1; }

for tool in apt-ftparchive dpkg dpkg-deb gpg gzip python3; do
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

# The nightly debug packages that are older than the newest $dbgsym_keep
# builds. They are 3 times as large as the package and fill the site.
# Newest first, in the version order of dpkg. The list is short.
sorted=()
for ddeb in "$debs/nightly"/*.ddeb; do
    [ -e "$ddeb" ] || continue
    ver="$(dpkg-deb -f "$ddeb" Version)"
    i=0
    while [ "$i" -lt "${#sorted[@]}" ] &&
          dpkg --compare-versions "$(dpkg-deb -f "${sorted[$i]}" Version)" gt "$ver"; do
        i=$((i + 1))
    done
    sorted=("${sorted[@]:0:$i}" "$ddeb" "${sorted[@]:$i}")
done
skip=" "
for ddeb in "${sorted[@]:$dbgsym_keep}"; do
    skip="$skip$ddeb "
done
# True if FILE is a nightly debug package that the site does not keep.
skipped() { case "$skip" in *" $1 "*) return 0 ;; esac; return 1; }

# One pool for all suites. The same file name must mean the same bytes.
# The file name is made from the control fields: GitHub changes some
# characters (for example "~") in the names of release assets.
pool="$site/pool/main"
archs=""
for suite in $suites; do
    # A dbgsym package is cpack's `*.ddeb`. apt only reads `.deb` file names,
    # so the pool copy gets that extension; Package: ...-dbgsym inside it
    # already says what it is.
    for deb in "$debs/$suite"/*.deb "$debs/$suite"/*.ddeb; do
        [ -e "$deb" ] || continue
        skipped "$deb" && continue
        name="$(dpkg-deb -f "$deb" Package)"
        arch="$(dpkg-deb -f "$deb" Architecture)"
        ver="$(dpkg-deb -f "$deb" Version)"
        dir="$pool/${name:0:1}/$name"
        mkdir -p "$dir"
        base="${name}_${ver#*:}_${arch}.deb"
        dest="$dir/$base"
        if [ -e "$dest" ]; then
            cmp -s "$deb" "$dest" || die "$base differs between releases"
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
    for deb in "$debs/$suite"/*.deb "$debs/$suite"/*.ddeb; do
        [ -e "$deb" ] || continue
        skipped "$deb" && continue
        name="$(dpkg-deb -f "$deb" Package)"
        ver="$(dpkg-deb -f "$deb" Version)"
        arch="$(dpkg-deb -f "$deb" Architecture)"
        mkdir -p "$stage/pool/main/${name:0:1}/$name"
        cp "$deb" "$stage/pool/main/${name:0:1}/$name/${name}_${ver#*:}_${arch}.deb"
    done

    dist="$site/dists/$suite"
    for arch in $archs; do
        bin="$dist/main/binary-$arch"
        mkdir -p "$bin"
        (cd "$stage" && apt-ftparchive --arch "$arch" packages pool) > "$bin/Packages"
        gzip -9n < "$bin/Packages" > "$bin/Packages.gz"
    done

    # NotAutomatic: priority 1, so apt picks the suite only on request.
    extra=()
    if [ "$suite" = nightly ]; then
        extra=(-o APT::FTPArchive::Release::NotAutomatic=yes
               -o APT::FTPArchive::Release::ButAutomaticUpgrades=yes)
    fi
    apt-ftparchive \
        "${extra[@]}" \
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

python3 -I "$(dirname "$0")/website-build.py" \
    --website "$website" --site "$site" --url "$url" --fingerprint "$fpr" \
    --debs "$debs"

size="$(du -sb "$site" | cut -f1)"
if [ "$size" -gt "$site_limit" ]; then
    die "the site has $size bytes, above the limit of $site_limit bytes"
fi

echo "apt-repo: wrote $site (key $fpr, architectures: $archs)"
