#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Copy website/ into the site and fill in the placeholders of index.html."""

import argparse
import functools
import glob
import html
import json
import os
import shutil
import subprocess
import sys

TYPES = {".webm": "video/webm", ".mp4": "video/mp4", ".ogv": "video/ogg"}


def die(message):
    sys.exit("website-build: " + message)


def spaced(fingerprint):
    """Groups of four characters, each in a span so a line breaks between groups."""
    groups = [fingerprint[i:i + 4] for i in range(0, len(fingerprint), 4)]
    return " ".join('<span class="g">%s</span>' % html.escape(g) for g in groups)


def newest(debs_dir, suite):
    """The highest package version of a suite, or None."""
    versions = [
        subprocess.check_output(["dpkg-deb", "-f", deb, "Version"], text=True).strip()
        for deb in glob.glob(os.path.join(debs_dir, suite, "*.deb"))
    ]

    def compare(a, b):
        if subprocess.call(["dpkg", "--compare-versions", a, "lt", b]) == 0:
            return -1
        return 0 if a == b else 1

    return max(versions, key=functools.cmp_to_key(compare)) if versions else None


def gallery(media_dir):
    """The gallery section, or an empty string without a manifest entry."""
    path = os.path.join(media_dir, "manifest.json")
    if not os.path.exists(path):
        return ""
    with open(path, encoding="utf-8") as handle:
        items = json.load(handle)
    if not isinstance(items, list) or not items:
        return ""
    figures = []
    for item in items:
        name = item["file"]
        if not os.path.exists(os.path.join(media_dir, name)):
            die("media/manifest.json names a missing file: " + name)
        src = "media/" + html.escape(name, quote=True)
        title = html.escape(item.get("title", ""))
        caption = html.escape(item.get("caption", ""))
        if item.get("kind") == "video":
            poster = item.get("poster")
            attr = ' poster="media/%s"' % html.escape(poster, quote=True) if poster else ""
            ctype = TYPES.get(os.path.splitext(name)[1].lower(), "video/mp4")
            media = (
                '<video controls preload="none"%s aria-label="%s">'
                '<source src="%s" type="%s"></video>' % (attr, title, src, ctype)
            )
        else:
            alt = html.escape(item.get("alt", item.get("title", "")), quote=True)
            media = '<a href="%s"><img src="%s" alt="%s" loading="lazy"></a>' % (src, src, alt)
        figures.append(
            "<figure>%s<figcaption><strong>%s</strong> %s</figcaption></figure>"
            % (media, title, caption)
        )
    return (
        '<section id="gallery"><h2>Gallery</h2>\n<div class="gallery">\n%s\n</div></section>'
        % "\n".join(figures)
    )


def main():
    parser = argparse.ArgumentParser()
    for name in ("website", "site", "url", "fingerprint", "debs"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()

    media_src = os.path.join(args.website, "media")
    for entry in os.listdir(args.website):
        source = os.path.join(args.website, entry)
        if entry == "index.html":
            continue
        if os.path.isdir(source):
            shutil.copytree(source, os.path.join(args.site, entry))
        else:
            shutil.copy(source, args.site)

    section = gallery(media_src)
    subst = {
        "@URL@": args.url,
        "@FINGERPRINT@": spaced(args.fingerprint),
        "<!--@GALLERY@-->": section,
        "<!--@GALLERY_NAV@-->": '<a href="#gallery">Gallery</a>' if section else "",
    }
    for suite in ("stable", "testing", "nightly"):
        subst["@%s_VERSION@" % suite.upper()] = newest(args.debs, suite) or "none yet"

    with open(os.path.join(args.website, "index.html"), encoding="utf-8") as handle:
        page = handle.read()
    for key, value in subst.items():
        page = page.replace(key, html.escape(value, quote=False) if key.startswith("@") and key != "@FINGERPRINT@" else value)
    with open(os.path.join(args.site, "index.html"), "w", encoding="utf-8") as handle:
        handle.write(page)


main()
