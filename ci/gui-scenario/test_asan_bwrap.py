# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of asan-bwrap.c, the bwrap wrapper of an ASan run.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SOURCE = os.path.join(HERE, "asan-bwrap.c")


@unittest.skipUnless(shutil.which("gcc"), "needs gcc")
class AsanBwrapTest(unittest.TestCase):
    def test_the_sandbox_gets_no_preload_and_all_arguments(self):
        # glycin starts bwrap with a memory limit, and an ASan runtime cannot
        # reserve its shadow memory under that limit.
        with tempfile.TemporaryDirectory() as tmp:
            wrapper = os.path.join(tmp, "bwrap")
            subprocess.run(
                ["gcc", "-static", "-O2", '-DREAL_BWRAP="/usr/bin/env"', "-o", wrapper, SOURCE],
                check=True,
            )
            env = dict(os.environ, LD_PRELOAD="", GUI_SCENARIO_TEST="kept")
            result = subprocess.run(
                [wrapper, "-u", "PATH"],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            lines = result.stdout.splitlines()
            self.assertIn("GUI_SCENARIO_TEST=kept", lines)
            self.assertFalse([line for line in lines if line.startswith(("LD_PRELOAD=", "PATH="))])


if __name__ == "__main__":
    unittest.main()
