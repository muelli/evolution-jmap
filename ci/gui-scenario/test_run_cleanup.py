# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the cleanup that run.sh does after each scenario.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import subprocess
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
RUN_SH = os.path.join(HERE, "run.sh")

# Loads the cleanup functions of run.sh only, not the rest of the script.
LOAD = """
eval "$(sed -n '/^cleanup() {/,/^}/p; /^reap_keyring() {/,/^}/p' "$RUN_SH")"
declare -F cleanup >/dev/null || { echo "no cleanup in run.sh"; exit 2; }
PIDS=()
KEYRING_RUNTIME=""
"""

# A tracked process that ignores SIGTERM, with a child that ignores it too.
# This is gdb when it waits on an Evolution that made a thread while it
# exited: gdb never learns of that thread, waits on the leader forever, and
# its SIGTERM handler cannot end that wait.
STUCK = """
bash -c 'trap "" TERM; sleep 300; :' &
PIDS+=($!)
tracked=$!
until child=$(pgrep -P "$tracked" sleep); do sleep 0.1; done
echo "pids $tracked $child"
cleanup
echo "cleanup ended"
"""


def alive(pid):
    try:
        with open(f"/proc/{pid}/stat", encoding="ascii") as f:
            return f.read().rsplit(")", 1)[1].split()[0] != "Z"
    except FileNotFoundError:
        return False


class CleanupTest(unittest.TestCase):
    def run_cleanup(self, body, grace):
        env = dict(os.environ, RUN_SH=RUN_SH, GUI_SCENARIO_CLEANUP_GRACE=str(grace))
        start = time.monotonic()
        with tempfile.TemporaryFile() as out:
            proc = subprocess.Popen(
                ["bash", "-c", LOAD + body], env=env, stdout=out, stderr=out
            )
            try:
                proc.wait(timeout=grace + 20)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
            out.seek(0)
            text = out.read().decode()
        pids = [int(p) for line in text.splitlines() if line.startswith("pids ")
                for p in line.split()[1:]]
        for pid in pids:
            self.addCleanup(lambda pid=pid: alive(pid) and os.kill(pid, 9))
        return text, time.monotonic() - start, pids

    def test_cleanup_ends_a_process_that_ignores_sigterm(self):
        text, took, pids = self.run_cleanup(STUCK, grace=2)
        self.assertIn("cleanup ended", text, f"cleanup did not end:\n{text}")
        self.assertLess(took, 15, text)
        self.assertEqual(len(pids), 2, text)
        for pid in pids:
            self.assertFalse(alive(pid), f"{pid} still runs after cleanup")
        self.assertIn("SIGKILL", text, "cleanup did not say that it killed")

    def test_cleanup_does_not_wait_the_grace_for_a_process_that_ends(self):
        body = """
sleep 300 &
PIDS+=($!)
echo "pids $!"
cleanup
echo "cleanup ended"
"""
        text, took, pids = self.run_cleanup(body, grace=30)
        self.assertIn("cleanup ended", text, text)
        self.assertLess(took, 10, text)
        self.assertNotIn("SIGKILL", text)
        for pid in pids:
            self.assertFalse(alive(pid), f"{pid} still runs after cleanup")


if __name__ == "__main__":
    unittest.main()
