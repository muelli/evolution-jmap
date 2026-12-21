#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The Flatpak manifest runs packaging/flatpak/split-debug.sh on the
# extension prefix. This test runs it on a small shared library with debug
# info and checks the result: the library keeps its symbols and build ID but
# loses its debug info, and the debug info is in lib/debug/.build-id. A
# .debug link beside the library points into the mount of the .Debug
# extension, so gdb finds the debug file there with no settings.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../packaging/flatpak/split-debug.sh"

for tool in cc readelf objcopy; do
	command -v "$tool" >/dev/null || { echo "SKIP: no $tool"; exit 0; }
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
prefix="$work/prefix"
lib="$prefix/lib/evolution-data-server/addressbook-backends/libsample.so"
mkdir -p "$(dirname "$lib")"
printf 'int sample_answer(int x) { return x * 42; }\n' >"$work/sample.c"
cc -g -shared -fPIC -Wl,--build-id=sha1 -o "$lib" "$work/sample.c"
ln -s libsample.so "$(dirname "$lib")/libsample-link.so"

fail() { echo "FAIL: $*" >&2; exit 1; }
build_id() { readelf -n "$1" | sed -n 's/^ *Build ID: *//p'; }
has_section() { readelf -S -W "$1" | grep -q " $2 "; }

id="$(build_id "$lib")"
[[ -n "$id" ]] || fail "the sample has no build ID"

mount=/app/evolution/extensions/sample.Debug
"$script" "$prefix" "$mount"

debug="$prefix/lib/debug/.build-id/${id:0:2}/${id:2}.debug"
[[ -f "$debug" ]] || fail "no debug file at ${debug#"$prefix"/}"
[[ "$(build_id "$lib")" == "$id" ]] || fail "the build ID of the library changed"
has_section "$lib" .debug_info && fail "the library still has .debug_info"
has_section "$lib" .symtab || fail "the library lost its symbol table"
has_section "$debug" .debug_info || fail "the debug file has no .debug_info"
has_section "$debug" .debug_line || fail "the debug file has no .debug_line"
[[ "$(build_id "$debug")" == "$id" ]] || fail "the debug file has another build ID"
[[ -L "$(dirname "$lib")/libsample-link.so" ]] || fail "the symbolic link is gone"
has_section "$lib" .gnu_debuglink || fail "the library has no .gnu_debuglink"
link_name="$(readelf -p .gnu_debuglink "$lib" | sed -n 's/^ *\[ *0\] *//p')"
[[ "$link_name" == "${id:2}.debug" ]] || fail "the debug link names '$link_name'"
link="$(dirname "$lib")/.debug/$link_name"
[[ "$(readlink "$link")" == "$mount/.build-id/${id:0:2}/${id:2}.debug" ]] ||
	fail "the .debug link points to '$(readlink "$link" || true)'"

# A second run must not touch the debug files or fail on a stripped library.
"$script" "$prefix" "$mount"
has_section "$debug" .debug_info || fail "a second run stripped the debug file"
[[ "$(find "$prefix/lib/debug" -type f | wc -l)" -eq 1 ]] ||
	fail "a second run added debug files"

echo "check-flatpak-split-debug.sh: passed"
