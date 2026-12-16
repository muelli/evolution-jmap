# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Scenario: Evolution shows a bar when the JMAP services run a different version.

After an upgrade, the registry and the factories keep the old module until
they exit. The scenario makes a second build: a copy of this build with a
different version string in each module (the same length, so the files stay
valid). The scenario does these steps:

1. Second build. Install it. Evolution starts, and the registry writes the
   version of the second build into the account source.
2. This build. Quit Evolution, but not the services. Install this build.
   Start Evolution. The bar shows the version of Evolution and of the
   account service, and the restart steps.
3. Restart. Quit Evolution and the services, start again. The registry
   writes the version of this build, and the bar goes.
"""

import configparser
import os
import re
import shutil
import time

from scenario import (
    ARTIFACTS,
    SOURCES,
    ScenarioFailure,
    info_bar,
    info_bar_texts,
    main,
    menu_item,
    say,
    screenshot,
    wait_for,
    write_collection_mail_account,
)
from upgrade import PROBE, STAGE, quit_all, run_root, running_evolution, sha256, start

ACCOUNT = "JMAP scenario mail"
BAR = "The JMAP services run a different version"
SECOND = "/tmp/second-build"
VERSION = re.compile(rb"evolution-jmap [0-9][^\x00\n()]* \(([0-9a-f]{12})(-dirty)?\)")


def own_version():
    """Return the version string of this build, from its mail module."""
    with open(STAGE + PROBE, "rb") as module:
        found = VERSION.search(module.read())
    if not found:
        raise ScenarioFailure(f"no version string in {STAGE + PROBE}")
    return found.group(0)


def second_version():
    """Return the version string of the second build: another commit, the same length."""
    own = own_version()
    commit = VERSION.match(own).group(1)
    other = b"0" * 12 if commit != b"0" * 12 else b"f" * 12
    return own.replace(commit, other)


def make_second_build():
    """Copy this build and give each module the version string of the second build."""
    own, other = own_version(), second_version()
    shutil.rmtree(SECOND, ignore_errors=True)
    shutil.copytree(STAGE, SECOND, symlinks=True)
    patched = 0
    for folder, _, files in os.walk(SECOND):
        for name in files:
            path = os.path.join(folder, name)
            if os.path.islink(path) or not name.endswith(".so"):
                continue
            with open(path, "rb") as module:
                data = module.read()
            if own in data:
                with open(path, "wb") as module:
                    module.write(data.replace(own, other))
                patched += 1
    if patched == 0:
        raise ScenarioFailure("no module of this build holds its version string")
    say(f"second build: {patched} modules with {other.decode()}")


def install(tree, what):
    """Install `tree` as a package manager does: each file gets a new inode, so
    a process keeps the module that it mapped."""
    run_root("cp", "-a", "--remove-destination", "--no-preserve=ownership,mode", f"{tree}/.", "/")
    same = sha256(PROBE) == sha256(STAGE + PROBE)
    if same != (tree == STAGE):
        raise ScenarioFailure(f"{PROBE} is not the one of {what}")
    say(f"install: {what}")


def account_version():
    """Return the version in the account source, or None."""
    parser = configparser.ConfigParser(interpolation=None, strict=False)
    parser.optionxform = str
    try:
        parser.read(os.path.join(SOURCES, "collection-mail.source"), encoding="utf-8")
    except configparser.Error:
        return None
    return parser.get("JMAP Registry Module", "Version", fallback=None)


def wait_account_version(version):
    wait_for(
        lambda: account_version() == version,
        f"the account source holds {version}",
        timeout=90,
    )
    say(f"source: the registry wrote {version}")


def quit_evolution_only():
    """Quit Evolution. The services keep the modules that they loaded."""
    time.sleep(5)
    menu_item("File/Quit")
    try:
        wait_for(lambda: not running_evolution(), "the Evolution process to exit", timeout=45)
    except ScenarioFailure:
        say("NOTE: Evolution did not exit 45 s after File/Quit; killed")
        for pid in running_evolution():
            os.kill(pid, 9)
        wait_for(lambda: not running_evolution(), "the killed Evolution process to exit")
    say("quit: Evolution only, the services run on")


def setup():
    make_second_build()
    install(SECOND, "the second build")
    write_collection_mail_account(ACCOUNT)
    say("setup: collection account")


def run():
    own, other = own_version().decode(), second_version().decode()

    # 1. The second build writes its version.
    wait_account_version(other)
    time.sleep(5)
    if info_bar(BAR):
        raise ScenarioFailure("a bar shows, but all processes run the second build")
    say("second build: no bar")

    # 2. This build in Evolution, the second build in the registry.
    quit_evolution_only()
    install(STAGE, "this build")
    start("mail")
    bar = wait_for(lambda: info_bar(BAR), "the bar about the version", timeout=60)
    time.sleep(3)
    texts = "\n".join(info_bar_texts(bar))
    say(f"bar: {texts!r}")
    screenshot("01-version-mix")
    for needle in (f"Evolution runs {own}.", f"The account service runs {other}."):
        if needle not in texts:
            raise ScenarioFailure(f"the bar does not say {needle!r}")
    if "evolution --force-shutdown" not in texts:
        raise ScenarioFailure("the bar does not give the restart steps")

    # 3. A restart of everything ends the mix.
    quit_all()
    start("mail")
    wait_account_version(own)
    wait_for(lambda: info_bar(BAR) is None, "the bar goes", timeout=30)
    time.sleep(5)
    if info_bar(BAR):
        raise ScenarioFailure("the bar shows again after the restart")
    screenshot("02-after-restart")
    say("restart: no bar")
    for path in [os.path.join(ARTIFACTS, name) for name in os.listdir(ARTIFACTS)]:
        if os.path.basename(path).startswith("core"):
            raise ScenarioFailure(f"a crash file: {path}")


main(setup, run)
