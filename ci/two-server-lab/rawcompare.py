# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Byte compare of a sent and a received message, without the fields a
# server adds in transit. matrix.py and the two-server GUI scenarios use it.

# Header fields a server adds in transit; the byte compare leaves them out.
TRACE = {"received", "return-path", "delivered-to", "authentication-results",
         "received-spf", "arc-seal", "arc-message-signature",
         "arc-authentication-results", "dkim-signature", "x-spam-status",
         "x-spam-result", "x-spam-score", "x-spam-llm",
         # Cyrus lmtpd adds these at delivery.
         "x-cyrus-session-id", "x-sieve"}


def split(raw):
    head, _, body = raw.partition(b"\r\n\r\n")
    fields = []
    for line in head.split(b"\r\n"):
        if line[:1] in (b" ", b"\t") and fields:
            fields[-1] += b"\r\n" + line
        else:
            fields.append(line)
    return fields, body


def name(field):
    return field.split(b":", 1)[0].strip().lower().decode(errors="replace")


def compare(sent, received, allow_missing=()):
    """Byte compare without the trace fields. Returns (equal, detail)."""
    sf, sb = split(sent)
    rf, rb = split(received)
    added = [name(f) for f in rf if name(f) in TRACE]
    rest = [f for f in rf if name(f) not in TRACE]
    want = [f for f in sf if name(f) not in allow_missing]
    issues = []
    if sb != rb:
        issues.append(f"body differs ({len(sb)} bytes sent, {len(rb)} received)")
    if rest != want:
        missing = [name(f) for f in want if f not in rest]
        extra = [name(f) for f in rest if f not in want]
        changed = sorted(set(missing) & set(extra))
        issues.append(f"header fields differ: missing {missing}, extra {extra}, changed {changed}")
    return not issues, "; ".join(issues) or f"identical except the trace fields {sorted(set(added))}"
