# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/gui-scenario/run.sh runs Evolution with this gdb command file. A fatal
# signal writes a backtrace of each thread to evolution.log.
#
# Scenarios send signals to Evolution on purpose. gdb passes these signals on
# and does not stop for them.
handle SIGTERM SIGHUP SIGPIPE SIGCONT SIGUSR1 SIGUSR2 nostop noprint pass
# The stall watchdog (EVOLUTION_JMAP_STALL_MS) samples the stack with SIGRTMIN + 5.
# glibc puts SIGRTMIN at 34, so gdb calls this signal SIG39.
handle SIG39 nostop noprint pass
run
python
import os
import signal

inferior = gdb.selected_inferior()
# A pid of 0 means that Evolution ended, by an exit or by SIGKILL.
if inferior.pid != 0:
    pid = inferior.pid
    if int(gdb.parse_and_eval("$_siginfo.si_signo")) == signal.SIGSTOP:
        # A traced process ignores SIGCONT. The detach passes SIGSTOP on, so
        # SIGCONT works again. gdb waits so that run.sh can still find
        # Evolution as its child.
        gdb.write("gdb: Evolution got SIGSTOP; gdb detaches from it\n")
        gdb.execute("detach")
        os.waitpid(pid, 0)
    else:
        # failure_note.py names the top frames of the thread that got the signal.
        gdb.write("\n===EVOLUTION-CRASH-THREAD===\n")
        gdb.execute("bt 8")
        gdb.write("\n===EVOLUTION-CRASH-BACKTRACE===\n")
        gdb.execute("thread apply all bt full")
end
quit
