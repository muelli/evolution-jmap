#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Turn the raw output of the showcase scenarios into website/media/.

Usage: finish.py RAW_DIR OUT_DIR

RAW_DIR has one directory for each scenario. media.json next to this file
says which raw file becomes which output file. The script optimizes the PNG
files, converts the videos to WebM (VP9), cuts a poster frame from each video,
checks the limits and writes OUT_DIR/manifest.json.
"""

import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
MAX_VIDEO_BYTES = 2 * 1024 * 1024
MAX_TOTAL_BYTES = 15 * 1024 * 1024
VIDEO_SECONDS = (8.0, 20.0)


def run(*command):
    subprocess.run(command, check=True)


def optimize_png(path):
    run("optipng", "-quiet", "-o4", "-strip", "all", path)


def duration(path):
    result = subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path],
        check=True,
        capture_output=True,
        text=True,
    )
    return float(result.stdout.strip())


def encode(source, target):
    """Encode `source` as WebM, with a higher CRF until it fits the size limit."""
    for crf in (33, 36, 39, 42, 46):
        run(
            "ffmpeg", "-y", "-loglevel", "error", "-i", source, "-an",
            "-c:v", "libvpx-vp9", "-b:v", "0", "-crf", str(crf), "-pix_fmt", "yuv420p",
            "-row-mt", "1", "-deadline", "good", "-cpu-used", "2", target,
        )  # fmt: skip
        if os.path.getsize(target) <= MAX_VIDEO_BYTES:
            return
    raise SystemExit(f"finish: {target} stays over {MAX_VIDEO_BYTES} bytes")


def main():
    raw, out = sys.argv[1], sys.argv[2]
    with open(os.path.join(HERE, "media.json"), encoding="utf-8") as spec_file:
        spec = json.load(spec_file)
    os.makedirs(out, exist_ok=True)
    for name in os.listdir(out):
        if name.endswith((".png", ".webm", ".json")):
            os.remove(os.path.join(out, name))

    manifest = []
    for item in spec:
        scenario, _, stem = item["source"].partition("/")
        source = os.path.join(raw, scenario, stem + (".png" if item["kind"] == "image" else ".mp4"))
        if not os.path.exists(source):
            raise SystemExit(f"finish: missing {source}")
        target = os.path.join(out, item["file"])
        entry = {k: item[k] for k in ("file", "kind", "title", "caption")}
        if item["kind"] == "image":
            shutil.copyfile(source, target)
            optimize_png(target)
        else:
            encode(source, target)
            seconds = duration(target)
            if not VIDEO_SECONDS[0] <= seconds <= VIDEO_SECONDS[1]:
                raise SystemExit(f"finish: {item['file']} lasts {seconds:.1f} s")
            poster = os.path.join(out, item["poster"])
            run(
                "ffmpeg", "-y", "-loglevel", "error", "-ss", str(item["poster_at"]),
                "-i", target, "-frames:v", "1", poster,
            )  # fmt: skip
            optimize_png(poster)
            entry["poster"] = item["poster"]
        manifest.append(entry)

    with open(os.path.join(out, "manifest.json"), "w", encoding="utf-8") as out_file:
        json.dump(manifest, out_file, indent=2)
        out_file.write("\n")
    total = sum(os.path.getsize(os.path.join(out, name)) for name in os.listdir(out))
    if total > MAX_TOTAL_BYTES:
        raise SystemExit(f"finish: the media take {total} bytes, over {MAX_TOTAL_BYTES}")
    for name in sorted(os.listdir(out)):
        print(f"{os.path.getsize(os.path.join(out, name)):>9}  {name}")
    print(f"{total:>9}  total")


main()
