# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of the environment that run.sh gives to its container.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import os
import stat
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
RUN_SH = os.path.join(HERE, "run.sh")

# The stub podman records the arguments of the container run and answers the
# image and network checks of run.sh.
PODMAN = """#!/bin/sh
case "$1 $2" in
"image exists" | "network exists") exit 0 ;;
esac
case "$*" in
*dpkg-query*) echo 3.56.2; exit 0 ;;
esac
printf '%s\\n' "$@" >"$PODMAN_ARGS"
"""


def write_tool(directory, name, text):
    path = os.path.join(directory, name)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    os.chmod(path, stat.S_IRWXU)


class ContainerEnvTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        tmp = self.dir.name
        bin_dir = os.path.join(tmp, "bin")
        os.mkdir(bin_dir)
        write_tool(bin_dir, "podman", PODMAN)
        write_tool(bin_dir, "pkg-config", "#!/bin/sh\necho 3.56.2\n")
        write_tool(bin_dir, "cmake", "#!/bin/sh\nexit 0\n")
        self.args_file = os.path.join(tmp, "podman-args")
        self.env = dict(
            os.environ,
            PATH=bin_dir + os.pathsep + os.environ["PATH"],
            PODMAN_ARGS=self.args_file,
            GUI_SCENARIO_BUILD=os.path.join(tmp, "build"),
            GUI_SCENARIO_ARTIFACTS=os.path.join(tmp, "artifacts"),
            GUI_SCENARIO_MOCKD="/bin/true",
            GITHUB_ACTIONS="true",
        )

    def container_args(self):
        subprocess.run(
            ["bash", RUN_SH, "event-colour"],
            env=self.env,
            check=True,
            capture_output=True,
            timeout=60,
        )
        with open(self.args_file, encoding="utf-8") as f:
            return f.read().splitlines()

    def test_the_container_gets_github_actions(self):
        # The scenario loop runs in the container. It names a failed scenario
        # in a run annotation only when GITHUB_ACTIONS is set there.
        args = self.container_args()
        passed = [b for a, b in zip(args, args[1:]) if a == "-e"]
        self.assertIn("GITHUB_ACTIONS", passed)


if __name__ == "__main__":
    unittest.main()
