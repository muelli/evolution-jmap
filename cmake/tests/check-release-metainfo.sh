#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Checks ci/check-release-metainfo.sh against a small fixture metainfo file:
# a tag with a matching <release> passes, one with no match fails.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
script="$here/../../ci/check-release-metainfo.sh"

fixture="$(mktemp)"
trap 'rm -f "$fixture"' EXIT
cat >"$fixture" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<component type="addon">
  <releases>
    <release version="0.6.6" date="2026-11-05" />
    <release version="0.8.2~rc1" date="2026-12-13" />
    <release version="0.8.2-rc2" date="2026-12-16" />
  </releases>
</component>
EOF

fail=0

"$script" v0.6.6 "$fixture" || { echo "FAIL: v0.6.6 should match" >&2; fail=1; }
"$script" 0.6.6 "$fixture" || { echo "FAIL: 0.6.6 (no v prefix) should match" >&2; fail=1; }
"$script" v0.8.2-rc1 "$fixture" || { echo "FAIL: v0.8.2-rc1 should match" >&2; fail=1; }

if "$script" v0.8.2-rc2 "$fixture" 2>/dev/null; then
    echo "FAIL: an entry 0.8.2-rc2 sorts above 0.8.2 and must not pass" >&2
    fail=1
fi

if "$script" v0.7.0 "$fixture" 2>/dev/null; then
    echo "FAIL: v0.7.0 has no release entry and must not pass" >&2
    fail=1
fi

exit "$fail"
