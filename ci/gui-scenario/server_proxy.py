# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""A proxy before the mock server, which a scenario stops to make the server not reachable."""

import os
import signal
import socket
import subprocess
import sys

import scenario
from scenario import ARTIFACTS, MOCK_PORT, wait_for

PROXY_PORT = int(MOCK_PORT) + 1
PID_FILE = os.path.join(ARTIFACTS, "fault-proxy.pid")


def _listens():
    try:
        with socket.create_connection(("127.0.0.1", PROXY_PORT), timeout=1):
            return True
    except OSError:
        return False


def start_proxy():
    with open(os.path.join(ARTIFACTS, "fault-proxy.log"), "a", encoding="utf-8") as log:
        proc = subprocess.Popen(
            [sys.executable, "-m", "fault_proxy", str(PROXY_PORT), str(MOCK_PORT)],
            stdout=log,
            stderr=log,
        )
    with open(PID_FILE, "w", encoding="utf-8") as pid_file:
        pid_file.write(str(proc.pid))
    wait_for(_listens, "the proxy to listen")


def stop_proxy():
    with open(PID_FILE, encoding="utf-8") as pid_file:
        os.kill(int(pid_file.read()), signal.SIGKILL)
    wait_for(lambda: not _listens(), "the proxy to stop")


def write_account_through_proxy():
    """Start the proxy and write an account that uses it."""
    start_proxy()
    scenario.MOCK_PORT = str(PROXY_PORT)
    scenario.write_collection_account()
