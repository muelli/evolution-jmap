# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Installs, starts and quits for the upgrade scenarios.

ci/gui-scenario/run.sh gets the released package from the APT repository
(GUI_SCENARIO_OLD_VERSION, default 0.8.0) and gives its path in
GUI_SCENARIO_OLD_DEB. The container runs as root, so a scenario can install
packages.
"""

import hashlib
import os
import re
import subprocess
import time

from scenario import (
    ARTIFACTS,
    ScenarioFailure,
    descendants,
    evolution,
    evolution_log,
    evolution_pids,
    menu_item,
    say,
    text_of,
    wait_for,
)

OLD_DEB = os.environ.get("GUI_SCENARIO_OLD_DEB", "")
STAGE = "/stage"
PACKAGE = "evolution-jmap"
# One module of each install. Its hash tells which build is on disk.
PROBE = "/usr/lib/evolution-data-server/camel-providers/libcameljmap.so"
# The processes of evolution-data-server that load our modules. D-Bus starts
# them again with the modules on disk at the next call.
SERVICES = {
    "evolution-source-registry",
    "evolution-addressbook-factory",
    "evolution-addressbook-factory-subprocess",
    "evolution-calendar-factory",
    "evolution-calendar-factory-subprocess",
    "evolution-alarm-notify",
}
OUR_WARNINGS = re.compile(r"^.* (WARN|ERROR) jmap_.*$", re.MULTILINE)
HUNG_QUITS = []
PHASE = ["old"]
STARTED = []


def sha256(path):
    with open(path, "rb") as data:
        return hashlib.sha256(data.read()).hexdigest()


def run_root(*command):
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    with open(os.path.join(ARTIFACTS, "install.log"), "a", encoding="utf-8") as log:
        log.write(f"$ {' '.join(command)}\n{result.stdout}{result.stderr}")
    if result.returncode != 0:
        raise ScenarioFailure(f"{' '.join(command)} failed: {result.stderr.strip()[-500:]}")
    return result.stdout


def install_old():
    """Install the released package over the files of this build."""
    if not OLD_DEB or not os.path.exists(OLD_DEB):
        raise ScenarioFailure("no released package: run this through ci/gui-scenario/run.sh")
    run_root("dpkg", "-i", OLD_DEB)
    version = run_root("dpkg-query", "-W", "-f", "${Version}", PACKAGE)
    if sha256(PROBE) == sha256(STAGE + PROBE):
        raise ScenarioFailure(f"{PROBE} is still the one of this build")
    say(f"install: {PACKAGE} {version} from {os.path.basename(OLD_DEB)}")


def install_new():
    """Remove the package and install the components of this build."""
    run_root("dpkg", "-r", PACKAGE)
    run_root("cp", "-a", "--no-preserve=ownership,mode", f"{STAGE}/.", "/")
    if sha256(PROBE) != sha256(STAGE + PROBE):
        raise ScenarioFailure(f"{PROBE} is not the one of this build")
    say("install: the components of this build")


def service_pids():
    pids = []
    for entry in os.listdir("/proc"):
        try:
            with open(f"/proc/{entry}/cmdline", "rb") as cmdline:
                program = cmdline.read().split(b"\0", 1)[0].decode()
        except (OSError, ValueError):
            continue
        if os.path.basename(program) in SERVICES:
            pids.append(int(entry))
    return pids


def running_evolution():
    """Return the ids of the Evolution processes that are not zombies.

    This process starts Evolution after the first quit, so it also reaps it.
    """
    for process in STARTED:
        process.poll()
    alive = []
    for pid in evolution_pids():
        try:
            with open(f"/proc/{pid}/stat", encoding="utf-8") as stat:
                if stat.read().rsplit(")", 1)[1].split()[0] == "Z":
                    continue
        except OSError:
            continue
        alive.append(pid)
    return alive


def quit_all():
    """Quit Evolution and stop the services that hold our modules."""
    # A quit during the first connect can hang; let the start settle first.
    time.sleep(5)
    menu_item("File/Quit")
    try:
        wait_for(lambda: not running_evolution(), "the Evolution process to exit", timeout=45)
    except ScenarioFailure:
        HUNG_QUITS.append(PHASE[0])
        say(f"NOTE: {PHASE[0]}: Evolution did not exit 45 s after File/Quit; killed")
        for pid in running_evolution():
            os.kill(pid, 9)
        wait_for(lambda: not running_evolution(), "the killed Evolution process to exit")
    for pid in service_pids():
        try:
            os.kill(pid, 15)
        except ProcessLookupError:
            pass
    wait_for(lambda: not service_pids(), "the services of evolution-data-server to exit")
    say("quit: Evolution and the services stopped")


def start(component="mail", online=True):
    flag = "--force-online" if online else "--offline"
    with open(os.path.join(ARTIFACTS, "evolution.log"), "a", encoding="utf-8") as log:
        STARTED.append(
            subprocess.Popen(["evolution", "-c", component, flag], stdout=log, stderr=log)
        )
    wait_for(lambda: evolution() is not None, f"Evolution started ({component})", timeout=90)
    say(f"evolution: started, {component}, {'online' if online else 'offline'}")


def log_mark():
    return len(evolution_log()), len(evolution_log("dbus.log"))


def logs_since(mark):
    return evolution_log()[mark[0] :], evolution_log("dbus.log")[mark[1] :]


def our_warnings(mark):
    """Return the WARN and ERROR lines of evolution-jmap since `mark`."""
    mail_log, service_log = logs_since(mark)
    return [m.group(0) for m in OUR_WARNINGS.finditer(mail_log + service_log)]


def shows_text(needle):
    for node in descendants(evolution()):
        try:
            if needle in text_of(node):
                return True
        except Exception:  # noqa: BLE001
            continue
    return False
