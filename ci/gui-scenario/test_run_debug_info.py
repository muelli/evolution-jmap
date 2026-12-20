# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests that run.sh stages only modules with symbols and line tables.

A crash backtrace in a GUI scenario names the frames of our modules only when
the staged modules keep .symtab and .debug_line. debuginfo.py fetches debug
info only for Evolution's own libraries, not for ours.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import shutil
import subprocess
import tempfile
import unittest

from test_run_env import PODMAN, write_tool

HERE = os.path.dirname(os.path.abspath(__file__))
RUN_SH = os.path.join(HERE, "run.sh")

# The stub cmake installs $MODULE as one staged module of each component.
CMAKE = """#!/bin/sh
mkdir -p "$DESTDIR/usr/lib/evolution-data-server/camel-providers"
cp "$MODULE" "$DESTDIR/usr/lib/evolution-data-server/camel-providers/libcamelmodule.so"
"""


@unittest.skipUnless(shutil.which("cc") and shutil.which("strip"), "needs cc and strip")
class StagedDebugInfoTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        tmp = self.dir.name
        bin_dir = os.path.join(tmp, "bin")
        os.mkdir(bin_dir)
        write_tool(bin_dir, "podman", PODMAN)
        write_tool(bin_dir, "pkg-config", "#!/bin/sh\necho 3.56.2\n")
        write_tool(bin_dir, "cmake", CMAKE)
        source = os.path.join(tmp, "module.c")
        with open(source, "w", encoding="utf-8") as f:
            f.write("int jmap_module_frame(int x) { return x + 1; }\n")
        self.module = os.path.join(tmp, "module.so")
        subprocess.run(["cc", "-g", "-shared", "-fPIC", "-o", self.module, source], check=True)
        self.args_file = os.path.join(tmp, "podman-args")
        self.env = dict(
            os.environ,
            PATH=bin_dir + os.pathsep + os.environ["PATH"],
            PODMAN_ARGS=self.args_file,
            MODULE=self.module,
            GUI_SCENARIO_BUILD=os.path.join(tmp, "build"),
            GUI_SCENARIO_ARTIFACTS=os.path.join(tmp, "artifacts"),
            GUI_SCENARIO_MOCKD="/bin/true",
        )

    def run_sh(self):
        return subprocess.run(
            ["bash", RUN_SH, "event-colour"],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_a_module_with_debug_info_reaches_the_container(self):
        result = self.run_sh()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(os.path.exists(self.args_file))

    def test_a_stripped_module_stops_the_run(self):
        subprocess.run(["strip", self.module], check=True)
        result = self.run_sh()
        self.assertEqual(result.returncode, 2)
        self.assertIn("libcamelmodule.so", result.stderr)
        self.assertIn("no symbols or line tables", result.stderr)
        self.assertFalse(os.path.exists(self.args_file))

    def test_a_module_without_line_tables_stops_the_run(self):
        subprocess.run(["strip", "--strip-debug", self.module], check=True)
        result = self.run_sh()
        self.assertEqual(result.returncode, 2)
        self.assertIn("libcamelmodule.so", result.stderr)


if __name__ == "__main__":
    unittest.main()
