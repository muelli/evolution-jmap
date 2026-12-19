# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/gui-scenario/run.sh runs Evolution with this gdb command file. A fatal
# signal writes a backtrace of each thread to evolution.log. Then debuginfo.py
# fetches debug info for the crashed thread, and gdb writes that thread again.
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
        # The fetch comes last: a cleanup that stops gdb now keeps the lines above.
        gdb.flush()
        gdb.write("\n===EVOLUTION-CRASH-SYMBOLS===\n")
        try:
            import debuginfo

            urls = os.environ.get("DEBUGINFOD_URLS") or debuginfo.DEFAULT_URLS
            cache = os.path.expanduser("~/.cache/evolution-gdb-debuginfo")
            # gdb finds the dwz files of the debug files here by build ID.
            directories = gdb.parameter("debug-file-directory")
            gdb.execute(f"set debug-file-directory {cache}:{directories}")
            for line in debuginfo.attach(gdb, lambda build_id: debuginfo.fetch(build_id, cache, urls)):
                gdb.write(line + "\n")
        except Exception as e:
            gdb.write(f"gdb: no debug info: {e!r}\n")
        for command in ("info sharedlibrary", "bt 8"):
            try:
                gdb.execute(command)
            except gdb.error as e:
                gdb.write(f"gdb: {command}: {e}\n")
end
quit
