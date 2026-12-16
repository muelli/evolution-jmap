#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Report-only: the per-crate count of unsafe *operations* (FFI calls, unsafe
# method calls, raw pointer reads and writes), not unsafe blocks. The gate in
# `ci/checks.sh` counts blocks, so a refactor that only merges blocks lowers
# that count without making anything safer. This script never fails the
# build; it only measures.
#
# Needs the full workspace, including the crates that need Evolution/EDS
# headers (jmap-ui, jmap-mail, the backends), so it needs those headers.
#
# Usage: ci/unsafe-ops-report.sh <output-file>

set -euo pipefail
cd "$(dirname "$0")/.."
repo_root="$(pwd)"

out="${1:?usage: $0 <output-file>}"
[ "${out#/}" = "$out" ] && out="$repo_root/$out"

if ! pkg-config --exists evolution-shell-3.0 evolution-mail-3.0 libecal-2.0 2>/dev/null; then
    echo "-- Evolution/EDS dev headers are not available; skipping the unsafe-ops report --" | tee "$out"
    exit 0
fi

scratch="$(mktemp -d)"
json="$(mktemp)"
trap 'rm -rf "$scratch" "$json"' EXIT
rsync -a --exclude target rust/ "$scratch/rust/"

# Enabling the two lints does not, on its own, show the operations of a
# block with only its one documented operation, the project's own style:
# the lint lists them only when a block holds more than one. Plant one
# harmless, known operation into every block first, on the scratch copy
# only, then subtract it in the count. The method of item 238(d).
python3 ci/plant_dummy_unsafe_ops.py "$scratch/rust"

# `-A warnings` would also silence the two lints below it, even named
# explicitly, so this leaves the gate's own warnings enabled too; the
# count script picks out only the two codes it wants. The build already
# passed `ci/checks.sh`, so a failure here would be a bug in this script
# or the planter, not the code.
(
    cd "$scratch/rust"
    CARGO_TARGET_DIR="$repo_root/rust/target" cargo clippy \
        --workspace --all-targets --locked --message-format=json \
        -- -W clippy::multiple_unsafe_ops_per_block \
        -W clippy::undocumented_unsafe_blocks \
        > "$json"
)

python3 "$repo_root/ci/unsafe_ops_count.py" "$json" --planted | tee "$out"
