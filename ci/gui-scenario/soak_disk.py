# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tell host disk exhaustion from a product defect in a soak run.

A shared test runner can fill its disk with another lane's build while a
soak run is active (past sessions hit ENOSPC this way). When Evolution then
ends or stalls, that is not proof of a jmap defect: it may be the host, not
the product. low_disk_hint() adds a note to the run's problems only when
free disk space was already low at the last sample before the end, so the
report does not blame the product for a host condition.
"""

import os


def disk_free_kib(path):
    """Return the free disk space of the filesystem that holds `path`, in KiB."""
    stat = os.statvfs(path)
    return stat.f_bavail * stat.f_frsize // 1024


def low_disk_hint(samples, threshold_kib):
    """Return a hint text when the last of `samples` (free KiB, oldest first) is low, else None."""
    if not samples:
        return None
    last = samples[-1]
    if last > threshold_kib:
        return None
    return (
        f"free disk space was {last} KiB at the last sample, at or below the "
        f"{threshold_kib} KiB floor; a process ending or a stall near this point may be "
        "host disk exhaustion, not a product defect"
    )
