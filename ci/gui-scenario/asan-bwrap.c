// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// The bwrap of an ASan scenario run (GUI_SCENARIO_ASAN in run.sh).
// glycin starts its image loaders through bwrap with a limit on the address
// space. A preloaded ASan runtime cannot reserve its shadow memory under that
// limit, so the process stops before main. Link this program statically: the
// dynamic loader then ignores LD_PRELOAD for it. It removes LD_PRELOAD and
// runs the real bwrap with the same arguments.

#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#ifndef REAL_BWRAP
#define REAL_BWRAP "/usr/bin/bwrap"
#endif

int main(int argc, char **argv)
{
	(void) argc;
	unsetenv("LD_PRELOAD");
	argv[0] = (char *) REAL_BWRAP;
	execv(REAL_BWRAP, argv);
	perror("asan-bwrap: " REAL_BWRAP);
	return 127;
}
