#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Mail and invite matrix between the two lab servers. A case is a send
# (here over JMAP the way the Evolution JMAP provider sends; a GUI driver can
# take its place) and checks that read both accounts with JMAP.

import base64
import email
import email.policy
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import time
import urllib.error
import urllib.request
from email.message import EmailMessage
from email.utils import formataddr, make_msgid

import lab
from rawcompare import compare, name, split

MAIL_USING = [lab.CORE, lab.MAIL, lab.SUBMISSION]
CAL_USING = [lab.CORE, "urn:ietf:params:jmap:calendars"]
AGENT = os.environ.get("LAB_CAL_AGENT", "cal-agent")
RESULTS = []


def result(ok, case, detail):
    RESULTS.append((ok, case))
    print(f"{'PASS' if ok else 'FAIL'}: {case}: {detail}", flush=True)


def note(case, detail):
    print(f"NOTE: {case}: {detail}", flush=True)


def poll(fn, seconds=60):
    end = time.time() + seconds
    while True:
        value = fn()
        if value or time.time() > end:
            return value
        time.sleep(1)


class Account:
    def __init__(self, address):
        self.email = address
        self.server = address.split("@")[1][0]
        self.pw, self.acc = lab.user_session(self.server, address)
        self.origin = f"http://{lab.HOST}:{lab.PORTS[self.server]}"

    def call(self, calls, using=MAIL_USING):
        return lab.call(self.server, self.email, self.pw, using, calls)

    def _http(self, path, data=None, ctype=None):
        req = urllib.request.Request(self.origin + path, data=data)
        auth = base64.b64encode(f"{self.email}:{self.pw}".encode()).decode()
        req.add_header("Authorization", "Basic " + auth)
        if ctype:
            req.add_header("Content-Type", ctype)
        for attempt in range(10):
            try:
                with urllib.request.urlopen(req, timeout=300) as r:
                    return r.read()
            except urllib.error.HTTPError as e:
                if e.code != 429 or attempt == 9:
                    raise
                wait = int(e.headers.get("Retry-After") or 10)
                note("http", f"{path.split('/')[2]} answered 429, Retry-After {wait} s")
                time.sleep(min(wait, 60))

    def upload(self, data, ctype="message/rfc822"):
        return json.loads(self._http(f"/jmap/upload/{self.acc}/", data, ctype))["blobId"]

    def download(self, blob):
        return self._http(f"/jmap/download/{self.acc}/{blob}/x?accept=application/octet-stream")

    def mailboxes(self):
        r = self.call([["Mailbox/get", {"accountId": self.acc, "properties": ["role", "name"]}, "m"]])
        return {m["role"] or m["name"]: m["id"] for m in r[0][1]["list"]}

    def identity(self):
        r = self.call([["Identity/get", {"accountId": self.acc}, "i"]])
        found = [i["id"] for i in r[0][1]["list"] if i["email"] == self.email]
        if found:
            return found[0]
        res = lab.check_set(self.call([["Identity/set", {"accountId": self.acc, "create": {
            "i": {"email": self.email, "name": self.email}}}, "0"]])[0][1], "identity")
        return res["created"]["i"]["id"]

    def emails(self, flt, props=("subject", "blobId", "threadId", "mailboxIds", "messageId",
                                 "from", "to", "receivedAt", "size", "bodyStructure")):
        r = self.call([
            ["Email/query", {"accountId": self.acc, "filter": flt}, "q"],
            ["Email/get", {"accountId": self.acc, "properties": list(props),
                           "#ids": {"resultOf": "q", "name": "Email/query", "path": "/ids"}}, "g"]])
        return r[1][1]["list"]

    def wait_mail(self, flt, seconds=90, count=1):
        found = poll(lambda: (lambda l: l if len(l) >= count else None)(self.emails(flt)), seconds)
        return found or []


class JmapSender:
    """Sends like the JMAP mail provider: upload, Email/import as a draft,
    EmailSubmission/set with the envelope and the move to Sent."""

    def send(self, acct, raw, rcpts, mail_params=None):
        boxes = acct.mailboxes()
        blob = acct.upload(raw)
        r = acct.call([
            ["Email/import", {"accountId": acct.acc, "emails": {"e": {
                "blobId": blob, "mailboxIds": {boxes["drafts"]: True},
                "keywords": {"$draft": True, "$seen": True}}}}, "i"],
            ["EmailSubmission/set", {"accountId": acct.acc, "create": {"s": {
                "identityId": acct.identity(), "emailId": "#e",
                "envelope": {"mailFrom": {"email": acct.email, "parameters": mail_params},
                             "rcptTo": [{"email": a} for a in rcpts]}}},
                "onSuccessUpdateEmail": {"#s": {
                    f"mailboxIds/{boxes['drafts']}": None, f"mailboxIds/{boxes['sent']}": True,
                    "keywords/$draft": None}}}, "s"]])
        imported = r[0][1]
        if imported.get("notCreated"):
            return None, {"error": imported["notCreated"]}
        sub = r[1][1]
        if sub.get("notCreated"):
            return imported["created"]["e"]["id"], {"error": sub["notCreated"]}
        return imported["created"]["e"]["id"], sub["created"]["s"]


def build(frm, to, subject, text, cc=(), bcc=(), html=None, inline=(), attachments=(),
          reply_to=None, forward=None):
    m = EmailMessage(policy=email.policy.SMTP)
    m["From"] = formataddr(frm)
    m["To"] = ", ".join(formataddr(a) for a in to)
    if cc:
        m["Cc"] = ", ".join(formataddr(a) for a in cc)
    if bcc:
        m["Bcc"] = ", ".join(formataddr(a) for a in bcc)
    m["Subject"] = subject
    m["Date"] = email.utils.formatdate(localtime=True)
    m["Message-ID"] = make_msgid(domain=frm[1].split("@")[1])
    if reply_to:
        m["In-Reply-To"] = reply_to[-1]
        m["References"] = " ".join(reply_to)
    m.set_content(text)
    if html:
        m.add_alternative(html, subtype="html")
        related = m.get_payload()[1]
        for cid, data in inline:
            related.add_related(data, "image", "png", cid=f"<{cid}>", filename=f"{cid}.png")
    for name, data in attachments:
        m.add_attachment(data, maintype="application", subtype="octet-stream", filename=name)
    if forward:
        m.add_attachment(email.message_from_bytes(forward, policy=email.policy.SMTP))
    return m.as_bytes(), m["Message-ID"]


def received_copy(acct, subject, seconds=90, role="inbox"):
    # Subject search is fuzzy (RFC 8621 4.4.1 leaves it open): compare exactly.
    box = acct.mailboxes()[role]

    def look():
        return [e for e in acct.emails({"subject": subject, "inMailbox": box})
                if e["subject"] == subject] or None
    if not poll(look, seconds):
        return []
    time.sleep(2)
    return look() or []


def sent_and_received(case, sender, rcpt, raw, subject, rcpts=None, params=None, allow_missing=()):
    eid, sub = JmapSender().send(sender, raw, rcpts or [rcpt.email], params)
    if "error" in sub:
        result(False, case, f"submission refused: {json.dumps(sub['error'])[:300]}")
        return None
    got = received_copy(rcpt, subject)
    if len(got) != 1:
        result(False, case, f"{rcpt.email} has {len(got)} copies in the inbox after 90 s")
        return None
    ok, detail = compare(raw, rcpt.download(got[0]["blobId"]), allow_missing)
    result(ok, case, f"{len(raw)} bytes; {detail}")
    return got[0]


def tag():
    return secrets.token_hex(3)


# Mail cases. Each takes the accounts dict.

def mail_plain(u):
    for a, b in (("alice", "bob"), ("bob", "alice")):
        s = f"plain {a} to {b} {tag()}"
        raw, _ = build((a.title(), u[a].email), [(b.title(), u[b].email)], s, "Hello.\n")
        sent_and_received(f"plain {a}->{b}", u[a], u[b], raw, s)


def mail_html_inline(u):
    s = f"html inline {tag()}"
    png = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")
    html = '<html><body><p>Logo: <img src="cid:logo1"></p></body></html>\n'
    raw, _ = build(("Alice", u["alice"].email), [("Bob", u["bob"].email)], s, "Logo.\n",
                   html=html, inline=[("logo1", png)])
    got = sent_and_received("html+inline image", u["alice"], u["bob"], raw, s)
    if got:
        parts = []

        def walk(p):
            parts.append(p)
            for c in p.get("subParts") or []:
                walk(c)
        walk(got["bodyStructure"])
        img = [p for p in parts if p.get("cid") == "logo1"]
        ok = bool(img) and bool(img[0].get("blobId")) and \
            u["bob"].download(img[0]["blobId"]) == png
        result(ok, "html+inline image: cid part", "bob's bodyStructure has cid logo1 with the same bytes"
               if ok else f"cid parts: {[p.get('cid') for p in parts]}")


def mail_attachments(u):
    for size in (1024, 1024 ** 2, 10 * 1024 ** 2, 25 * 1024 ** 2):
        s = f"attachment {size} {tag()}"
        data = os.urandom(size)
        raw, _ = build(("Alice", u["alice"].email), [("Bob", u["bob"].email)], s, "File.\n",
                       attachments=[(f"f{size}.bin", data)])
        got = sent_and_received(f"attachment {size} bytes", u["alice"], u["bob"], raw, s)
        if got:
            att = [p for p in got["bodyStructure"].get("subParts") or [] if p.get("name") == f"f{size}.bin"]
            dl = u["bob"].download(att[0]["blobId"]) if att else b""
            ok = hashlib.sha256(dl).digest() == hashlib.sha256(data).digest()
            result(ok, f"attachment {size} bytes: decoded", "SHA-256 of bob's part equals the file"
                   if ok else f"decoded {len(dl)} bytes, want {size}")


def mail_non_ascii(u):
    s = f"Grüße aus Zürich, 日本語の件名 ✓ {tag()}"
    frm = ("Ålice Ünïcode", u["alice"].email)
    to = ("Bøb Ñandú 山田", u["bob"].email)
    raw, _ = build(frm, [to], s, "Käse, Straße, 東京.\n")
    got = sent_and_received("non-ASCII subject and names", u["alice"], u["bob"], raw, s)
    if got:
        ok = got["from"][0]["name"] == frm[0] and got["to"][0]["name"] == to[0]
        result(ok, "non-ASCII: decoded names", f"from {got['from'][0]['name']!r}, to {got['to'][0]['name']!r}")


def thread_of(acct, message_id, search, seconds=90):
    mid = message_id.strip("<>")
    found = poll(lambda: [e for e in acct.emails({"text": search})
                          if mid in (e.get("messageId") or [])], seconds)
    return {e["threadId"] for e in found or []}, found or []


def mail_reply_forward(u):
    a, b = u["alice"], u["bob"]
    s = f"thread {tag()}"
    raw1, mid1 = build(("Alice", a.email), [("Bob", b.email)], s, "First.\n")
    if not sent_and_received("thread: original", a, b, raw1, s):
        return
    raw2, mid2 = build(("Bob", b.email), [("Alice", a.email)], "Re: " + s, "> First.\nReply.\n",
                       reply_to=[mid1])
    if not sent_and_received("thread: reply bob->alice", b, a, raw2, "Re: " + s):
        return
    raw3, mid3 = build(("Alice", a.email), [("Bob", b.email)], "Fwd: Re: " + s, "Forwarded.\n",
                       reply_to=[mid1, mid2], forward=raw2)
    if not sent_and_received("thread: forward alice->bob", a, b, raw3, "Fwd: Re: " + s):
        return
    for acct in (a, b):
        threads, found = set(), []
        for mid in (mid1, mid2, mid3):
            t, f = thread_of(acct, mid, s.split()[-1])
            threads |= t
            found += f
        ok = len(threads) == 1 and len(found) >= 3
        result(ok, f"thread: one thread on {acct.email}",
               f"{len(found)} messages in {len(threads)} thread(s): {sorted(threads)}")


def mail_bcc(u):
    a, b, c = u["alice"], u["bob"], u["carol"]
    s = f"bcc {tag()}"
    # The composer gives the transport the message with its Bcc field.
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Secret copy.\n", bcc=[("Carol", c.email)])
    eid, sub = JmapSender().send(a, raw, [b.email, c.email])
    if "error" in sub:
        result(False, "bcc", f"submission refused: {sub['error']}")
        return
    for acct in (b, c):
        got = received_copy(acct, s)
        if len(got) != 1:
            result(False, f"bcc: {acct.email} gets one copy", f"{len(got)} copies")
            continue
        data = acct.download(got[0]["blobId"])
        fields, _ = split(data)
        bcc_fields = [f.decode(errors="replace") for f in fields if name(f) == "bcc"]
        if acct is b:
            ok = not bcc_fields and c.email.encode() not in data
            result(ok, "bcc: To recipient cannot see the Bcc", "no Bcc field and no carol@b.test in bob's copy"
                   if ok else f"bob's copy has {bcc_fields or 'carol@b.test in the bytes'}")
        else:
            result(True, "bcc: Bcc recipient gets one copy",
                   f"carol's copy, Bcc field: {bcc_fields or 'none'}")


def mail_send_later(u):
    a, b = u["alice"], u["bob"]
    s = f"send later {tag()}"
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Later.\n")
    start = time.time()
    eid, sub = JmapSender().send(a, raw, [b.email], {"HOLDFOR": "45"})
    if "error" in sub:
        result(False, "send-later (FUTURERELEASE HOLDFOR=45)", f"refused: {sub['error']}")
        return
    r = a.call([["EmailSubmission/get", {"accountId": a.acc, "ids": [sub["id"]]}, "g"]])[0][1]["list"][0]
    note("send-later", f"sendAt {r.get('sendAt')}, undoStatus {r.get('undoStatus')}")
    early = received_copy(b, s, seconds=20)
    got = received_copy(b, s, seconds=120)
    took = time.time() - start
    ok = not early and len(got) == 1 and took >= 44 and r.get("undoStatus") == "pending"
    result(ok, "send-later (FUTURERELEASE HOLDFOR=45)",
           f"not at bob after 20 s: {not early}; at bob after {took:.0f} s; copies {len(got)}")
    if got:
        ok, detail = compare(raw, b.download(got[0]["blobId"]))
        result(ok, "send-later: bytes", detail)


def dsn_for(acct, rcpt, since, seconds=120):
    def look():
        for e in acct.emails({"after": since}):
            bs = e["bodyStructure"]
            if bs.get("type") == "multipart/report":
                data = acct.download(e["blobId"])
                if rcpt.encode() in data:
                    return e, data
        return None
    return poll(look, seconds)


def delivery_status(acct, sub_id, rcpt, seconds=120):
    def look():
        r = acct.call([["EmailSubmission/get", {"accountId": acct.acc, "ids": [sub_id]}, "g"]])
        ds = (r[0][1]["list"] or [{}])[0].get("deliveryStatus") or {}
        st = ds.get(rcpt) or {}
        return st if st.get("delivered") in ("no", "yes") else None
    return poll(look, seconds)


def check_bounce(case, sender, rcpt, raw, status_re):
    since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    eid, sub = JmapSender().send(sender, raw, [rcpt])
    if "error" in sub:
        result(True, case, f"refused at submission: {json.dumps(sub['error'])[:300]}")
        return
    found = dsn_for(sender, rcpt, since)
    if not found:
        result(False, case, f"no delivery status notification for {rcpt} in 120 s")
        return
    e, data = found
    msg = email.message_from_bytes(data, policy=email.policy.default)
    report = msg.get_param("report-type")
    statuses = re.findall(rb"(?im)^Status:\s*([0-9.]+)", data)
    actions = re.findall(rb"(?im)^Action:\s*(\w+)", data)
    final = re.findall(rb"(?im)^Final-Recipient:\s*(.+)$", data)
    ok = report == "delivery-status" and any(re.match(status_re, s.decode()) for s in statuses) \
        and b"failed" in [x.lower() for x in actions]
    result(ok, case, f"DSN '{e['subject']}': report-type={report}, Action {actions}, "
                     f"Status {statuses}, Final-Recipient {[f.strip() for f in final]}")
    st = delivery_status(sender, sub["id"], rcpt, 30)
    result(bool(st) and st.get("delivered") == "no", case + ": EmailSubmission deliveryStatus",
           json.dumps(st)[:300])
    # RFC 8621 7: smtpReply is the SMTP reply string, such as "550 5.1.1 ...".
    reply = (st or {}).get("smtpReply") or ""
    result(bool(re.match(r"[245][0-9][0-9]( |$)", reply)), case + ": smtpReply is an SMTP reply",
           repr(reply))


def mail_bounce(u):
    a = u["alice"]
    s = f"unknown user {tag()}"
    raw, _ = build(("Alice", a.email), [("Nobody", "nosuchuser@b.test")], s, "Bounce me.\n")
    check_bounce("bounce from an unknown user", a, "nosuchuser@b.test", raw, r"5\.1\.[0-9]")


def mail_oversize(u):
    a, b = u["alice"], u["bob"]
    s = f"oversize {tag()}"
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Too big.\n",
                   attachments=[("big.bin", os.urandom(31 * 1024 ** 2))])
    note("oversize", f"{len(raw)} bytes; server b accepts at most {os.environ.get('LAB_B_MAX_SIZE')} over SMTP")
    check_bounce("message over the size limit of server b", a, b.email, raw, r"5\.(2|3)\.[0-9]")
    result(not received_copy(b, s, seconds=5), "oversize: not delivered", "bob has no copy")


MAIL_CASES = [mail_plain, mail_html_inline, mail_attachments, mail_non_ascii, mail_reply_forward,
              mail_bcc, mail_send_later, mail_bounce, mail_oversize]


# Invite cases.

class CalAgent:
    """One user's calendar through the CalSync path of the Evolution backend."""

    def __init__(self, acct):
        self.acct = acct
        self.proc = subprocess.Popen([AGENT, acct.origin, acct.email], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.proc.stdin.write(acct.pw + "\n")
        self.proc.stdin.flush()

    def cmd(self, **kw):
        self.proc.stdin.write(json.dumps(kw) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            sys.exit(f"lab: cal-agent for {self.acct.email} stopped")
        return json.loads(line)

    def copies(self, uid):
        r = self.cmd(op="list")
        return [e for e in r.get("events", []) if f"X-JMAP-UID:{uid}\r\n" in e["ics"]]


def events(acct, uid):
    r = acct.call([
        ["CalendarEvent/query", {"accountId": acct.acc}, "q"],
        ["CalendarEvent/get", {"accountId": acct.acc, "#ids": {
            "resultOf": "q", "name": "CalendarEvent/query", "path": "/ids"}}, "g"]], CAL_USING)
    return [e for e in r[1][1]["list"] if e.get("uid") == uid]


def status_of(event, address):
    for p in (event.get("participants") or {}).values():
        if (p.get("calendarAddress") or "").lower() == f"mailto:{address}":
            return p.get("participationStatus") or "needs-action"
    return None


def imip_mails(acct, since, uid):
    out = []
    for e in acct.emails({"after": since}):
        parts, stack = [], [e["bodyStructure"]]
        while stack:
            p = stack.pop()
            parts.append(p)
            stack += p.get("subParts") or []
        for p in parts:
            if p.get("type") == "text/calendar":
                body = acct.download(p["blobId"]).decode(errors="replace")
                if uid in body.replace("\r\n ", ""):
                    m = re.search(r"(?m)^METHOD:(\S+)", body)
                    out.append({"subject": e["subject"], "method": m and m.group(1), "ics": body,
                                "ctype": p.get("type"), "raw": acct.download(e["blobId"])})
    return out


def ics(uid, start, summary, organizer, attendees, seq=0, extra="", rrule=None, overrides=()):
    def vevent(dtstart, rid=None, status=None):
        lines = ["BEGIN:VEVENT", f"UID:{uid}", "DTSTAMP:" + time.strftime("%Y%m%dT%H%M%SZ", time.gmtime()),
                 f"DTSTART:{dtstart}", "DURATION:PT1H", f"SUMMARY:{summary}", f"SEQUENCE:{seq}",
                 f"ORGANIZER;CN=Organizer:mailto:{organizer}"]
        if rid:
            lines.append(f"RECURRENCE-ID:{rid}")
        elif rrule:
            lines.append(f"RRULE:{rrule}")
        lines += [f"ATTENDEE;CN={a};ROLE=REQ-PARTICIPANT;PARTSTAT={st};RSVP=TRUE:mailto:{a}"
                  for a, st in attendees]
        if extra and not rid:
            lines.append(extra)
        return lines + ["END:VEVENT"]
    body = ["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//two-server-lab//matrix//EN"]
    body += vevent(start)
    for rid, new_start in overrides:
        body += vevent(new_start, rid=rid)
    return "\r\n".join(body + ["END:VCALENDAR", ""])


def stamp(t):
    return time.strftime("%Y%m%dT%H%M%SZ", time.gmtime(t))


def set_partstat(text, address, partstat):
    text = text.replace("\r\n ", "").replace("\r\n\t", "")
    return re.sub(rf"(ATTENDEE[^\r\n]*?PARTSTAT=)[A-Z-]+([^\r\n]*:mailto:{re.escape(address)})",
                  rf"\g<1>{partstat}\g<2>", text, flags=re.I)


def expect_copies(case, accts, uid, want=1, check=None, seconds=60):
    """Waits until each account holds `want` copies of uid and `check` holds."""
    for acct in accts:
        def ok():
            ev = events(acct, uid)
            return ev if len(ev) == want and (check is None or check(acct, ev)) else None
        ev = poll(ok, seconds)
        got = events(acct, uid)
        result(bool(ev), f"{case}: {acct.email}",
               f"{len(got)} copies" + (f", {describe(got[0])}" if got else ""))


def describe(e):
    parts = {(p.get("calendarAddress") or "?").replace("mailto:", ""): p.get("participationStatus")
             for p in (e.get("participants") or {}).values()}
    over = {k: ("excluded" if v.get("excluded") else v.get("start")) for k, v in
            (e.get("recurrenceOverrides") or {}).items()}
    return (f"start {e.get('start')} {e.get('timeZone') or ''}, seq {e.get('sequence')}, "
            f"status {e.get('status')}, participants {parts}" + (f", overrides {over}" if over else ""))


def pending_copies(acct, uid):
    n = len(events(acct, uid))
    note("request", f"{acct.email} holds {n} copies before answering (Stalwart files a cross-server "
                    "invitation only from a known sender, or with autoAddInvitations on)")


def imip_check(case, acct, since, uid, method, want=1, sender=None):
    def look():
        return [x for x in imip_mails(acct, since, uid) if x["method"] == method and
                (sender is None or sender.encode() in x["raw"].partition(b"\r\n\r\n")[0])]
    poll(lambda: (lambda m: m if len(m) >= want else None)(look()), 60)
    time.sleep(3)
    mails = look()
    detail = f"{len(mails)} iMIP {method} mail(s)"
    ok = len(mails) == want
    for m in mails:
        msg = email.message_from_bytes(m["raw"], policy=email.policy.default)
        for part in msg.walk():
            if part.get_content_type() == "text/calendar":
                param = part.get_param("method")
                if (param or "").upper() != method:
                    ok = False
                    detail += f"; Content-Type method={param} (RFC 6047 2.4)"
    result(ok, f"{case}: iMIP to {acct.email}", detail)
    return mails


def now_iso():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 2))


def invite_matrix(u):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    ag = {k: CalAgent(u[k]) for k in ("alice", "bob", "dave")}
    uid = f"matrix-{tag()}@a.test"
    t0 = time.time() + 30 * 86400
    t0 -= t0 % 3600
    att = [(bob.email, "NEEDS-ACTION"), (dave.email, "NEEDS-ACTION")]

    since = start = now_iso()
    r = ag["alice"].cmd(op="save", ics=ics(uid, stamp(t0), "Matrix meeting", alice.email, att))
    if not r["ok"]:
        result(False, "request", f"alice cannot save: {r['error'][:300]}")
        return
    alice_id = r["id"]
    expect_copies("request", [alice, dave], uid)
    imip_check("request", bob, since, uid, "REQUEST")
    pending_copies(bob, uid)
    note("request", f"dave (same server) iMIP mails: {[m['method'] for m in imip_mails(dave, since, uid)]}")

    def answer(who, partstat, case, uid=uid):
        since = now_iso()
        copies = ag[who].copies(uid)
        if len(copies) > 1:
            result(False, case, f"{who} has {len(copies)} copies through the backend")
            return
        if copies:
            source = copies[0]["ics"]
        else:
            # Not filed yet: Evolution answers from the invitation mail.
            mails = [m for m in imip_mails(u[who], start, uid) if m["method"] == "REQUEST"]
            if not mails:
                result(False, case, f"{who} has no copy and no invitation mail")
                return
            source = mails[-1]["ics"]
        text = set_partstat(source, u[who].email, partstat)
        # A received change, as when Evolution accepts from the invitation mail.
        r = ag[who].cmd(op="save", ics=text, itip="received")
        if not r["ok"]:
            result(False, case, f"{who} cannot save: {r['error'][:300]}")
            return
        want = partstat.lower()
        expect_copies(case, [alice], uid,
                      check=lambda a, ev: status_of(ev[0], u[who].email) == want)
        expect_copies(case + " (attendee side)", [u[who]], uid)
        if u[who].server != alice.server:
            imip_check(case, alice, since, uid, "REPLY", sender=u[who].email)
        else:
            note(case, f"alice iMIP mails: {[m['method'] for m in imip_mails(alice, since, uid)]}")

    answer("bob", "ACCEPTED", "accept (bob, other server)")
    answer("dave", "TENTATIVE", "tentative (dave, same server)")

    since = now_iso()
    cur = ag["alice"].copies(uid)[0]
    moved = re.sub(r"(?m)^DTSTART:\S+", f"DTSTART:{stamp(t0 + 3600)}", cur["ics"])
    r = ag["alice"].cmd(op="save", ics=moved, id=alice_id)
    result(r["ok"], "time change: alice saves", r.get("error", "")[:300] or "saved")
    want_start = time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t0 + 3600))
    expect_copies("time change", [alice, bob, dave], uid,
                  check=lambda a, ev: _utc_start(ev[0])[:16] == want_start[:16])
    imip_check("time change", bob, since, uid, "REQUEST")

    answer("bob", "DECLINED", "decline (bob, other server)")

    # Recurring: weekly, 4 times; the second moves one hour, the third is cancelled.
    ruid = f"matrix-rec-{tag()}@a.test"
    since = now_iso()
    r = ag["alice"].cmd(op="save", ics=ics(ruid, stamp(t0), "Matrix weekly", alice.email, att,
                                           rrule="FREQ=WEEKLY;COUNT=4"))
    if not r["ok"]:
        result(False, "recurring: request", r["error"][:300])
    else:
        rid = r["id"]
        expect_copies("recurring: request", [alice, dave], ruid)
        imip_check("recurring: request", bob, since, ruid, "REQUEST")
        answer("bob", "ACCEPTED", "recurring: accept (bob)", uid=ruid)
        since = now_iso()
        cur = ag["alice"].copies(ruid)[0]["ics"]
        second, third = stamp(t0 + 7 * 86400), stamp(t0 + 14 * 86400)
        text = cur.replace("END:VEVENT", f"EXDATE:{third}\r\nEND:VEVENT", 1)
        override = "\r\n".join([
            "BEGIN:VEVENT", f"UID:{rid}", f"X-JMAP-UID:{ruid}", f"RECURRENCE-ID:{second}",
            f"DTSTART:{stamp(t0 + 7 * 86400 + 3600)}", "DURATION:PT1H", "SUMMARY:Matrix weekly (moved)",
            f"ORGANIZER;CN=Organizer:mailto:{alice.email}"] +
            [f"ATTENDEE;CN={a};PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{a}" for a, _ in att] +
            ["END:VEVENT", "END:VCALENDAR", ""])
        text = text.replace("END:VCALENDAR\r\n", override)
        r = ag["alice"].cmd(op="save", ics=text, id=rid)
        result(r["ok"], "recurring: one moved, one cancelled: alice saves", r.get("error", "")[:300] or "saved")

        def gone(v):
            return v.get("excluded") or v.get("status") == "cancelled"

        def rec_ok(a, ev):
            over = (ev[0].get("recurrenceOverrides") or {}).values()
            return len([v for v in over if gone(v)]) == 1 and \
                len([v for v in over if not gone(v) and v.get("start")]) == 1
        expect_copies("recurring: one moved, one cancelled", [alice, bob, dave], ruid, check=rec_ok)
        for acct in (bob, dave):
            over = [v for e in events(acct, ruid) for v in (e.get("recurrenceOverrides") or {}).values()]
            # RFC 8984 4.4.6: roles is mandatory; 5.1.2: no duration means PT0S.
            bad = sorted({k for v in over for k, x in v.items() if x is None and
                          (k == "duration" or k.endswith("/roles"))})
            result(not bad, f"recurring: overrides on {acct.email} keep duration and roles",
                   f"patched to null: {bad}" if bad else "none patched to null")
        mails = imip_mails(bob, since, ruid)
        note("recurring: iMIP to bob", f"{[m['method'] for m in mails]}")
        decline_one_occurrence(u, ag, ruid, stamp(t0 + 21 * 86400))

    # Counter: no JMAP method sends one, so bob's client mails it (RFC 6047).
    since = now_iso()
    cur = events(alice, uid)
    counter = "\r\n".join([
        "BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//two-server-lab//matrix//EN", "METHOD:COUNTER",
        "BEGIN:VEVENT", f"UID:{uid}", "DTSTAMP:" + stamp(time.time()),
        f"DTSTART:{stamp(t0 + 7200)}", "DURATION:PT1H", "SUMMARY:Matrix meeting",
        f"ORGANIZER:mailto:{alice.email}", f"ATTENDEE;PARTSTAT=TENTATIVE:mailto:{bob.email}",
        "COMMENT:Two hours later?", "END:VEVENT", "END:VCALENDAR", ""])
    m = EmailMessage(policy=email.policy.SMTP)
    m["From"], m["To"], m["Subject"] = bob.email, alice.email, "Counter proposal: Matrix meeting"
    m["Date"], m["Message-ID"] = email.utils.formatdate(), make_msgid(domain="b.test")
    m.set_content(counter, subtype="calendar", params={"method": "COUNTER"})
    eid, sub = JmapSender().send(bob, m.as_bytes(), [alice.email])
    result("error" not in sub, "counter: bob sends", json.dumps(sub.get("error", "sent"))[:200])
    mails = imip_check("counter", alice, since, uid, "COUNTER")
    after = events(alice, uid)
    same = bool(cur and after) and after[0].get("start") == cur[0].get("start") and len(after) == 1
    result(same, "counter: organizer copy not changed by the proposal",
           f"{len(after)} copies, start {after[0].get('start') if after else None}")
    note("counter", f"the proposal stays a mail for the organizer's client ({len(mails)} in the inbox)")

    since = now_iso()
    r = ag["alice"].cmd(op="remove", id=alice_id)
    result(r["ok"], "cancel: alice deletes", r.get("error", "")[:300] or "deleted")

    def gone_or_cancelled(a, ev):
        return not ev or ev[0].get("status") == "cancelled"
    for acct in (bob, dave):
        got = poll(lambda: (lambda ev: True if gone_or_cancelled(acct, ev) else None)(events(acct, uid)), 60)
        ev = events(acct, uid)
        result(bool(got) and len(ev) <= 1, f"cancel: {acct.email}",
               f"{len(ev)} copies" + (f", {describe(ev[0])}" if ev else ""))
    imip_check("cancel", bob, since, uid, "CANCEL")
    if r["ok"]:
        for a in (bob, dave):
            for c in ag[a.email.split('@')[0]].copies(uid):
                ag[a.email.split('@')[0]].cmd(op="remove", id=c["id"], itip="suppress")
    for c in ag["alice"].copies(ruid):
        ag["alice"].cmd(op="remove", id=c["id"])
    for agent in ag.values():
        agent.proc.stdin.close()
        agent.proc.wait(10)


def decline_one_occurrence(u, ag, ruid, rid):
    """bob declines the occurrence at rid; the series keeps his acceptance."""
    alice, bob = u["alice"], u["bob"]
    case = "recurring: decline one occurrence (bob)"
    since = now_iso()
    copies = ag["bob"].copies(ruid)
    if len(copies) != 1:
        result(False, case, f"bob has {len(copies)} copies through the backend")
        return
    # The occurrence only, as Evolution saves an answer for one occurrence.
    text = "\r\n".join([
        "BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//two-server-lab//matrix//EN",
        "BEGIN:VEVENT", f"UID:{ruid}", "DTSTAMP:" + stamp(time.time()), f"RECURRENCE-ID:{rid}",
        f"DTSTART:{rid}", "DURATION:PT1H", "SUMMARY:Matrix weekly",
        f"ORGANIZER;CN=Organizer:mailto:{alice.email}",
        f"ATTENDEE;CN={bob.email};PARTSTAT=DECLINED:mailto:{bob.email}",
        "END:VEVENT", "END:VCALENDAR", ""])
    r = ag["bob"].cmd(op="save", ics=text, itip="received")
    result(r["ok"], f"{case}: bob saves", r.get("error", "")[:300] or "saved")
    key = time.strftime("%Y-%m-%dT%H:%M:%S", time.strptime(rid, "%Y%m%dT%H%M%SZ"))

    def statuses(ev):
        e = ev[0]
        over = next((v for k, v in (e.get("recurrenceOverrides") or {}).items() if k.startswith(key)), {})
        mine = [v for k, v in over.items() if k.endswith("/participationStatus")]
        for p in (over.get("participants") or {}).values():
            if (p.get("calendarAddress") or "").lower() == f"mailto:{bob.email}":
                mine.append(p.get("participationStatus"))
        return status_of(e, bob.email), mine

    def declined_once(a, ev):
        series, occ = statuses(ev)
        return series == "accepted" and "declined" in occ
    expect_copies(case, [alice, bob], ruid, check=declined_once)
    for acct in (alice, bob):
        ev = events(acct, ruid)
        if ev:
            note(case, f"{acct.email}: series and occurrence status of bob {statuses(ev)}")
    mails = imip_check(case, alice, since, ruid, "REPLY", sender=bob.email)
    for m in mails:
        body = m["ics"].replace("\r\n ", "")
        scoped = re.search(r"(?m)^RECURRENCE-ID[^:\r\n]*:(\S+)", body)
        ok = bool(scoped) and scoped.group(1).rstrip("Z") == rid.rstrip("Z") and "PARTSTAT=DECLINED" in body
        result(ok, f"{case}: the REPLY names that occurrence only",
               f"RECURRENCE-ID {scoped and scoped.group(1)}, DECLINED {'PARTSTAT=DECLINED' in body}")


def _utc_start(e):
    """The start of a JMAP event as UTC (only UTC and floating time are used here)."""
    start = e.get("start") or ""
    tz = e.get("timeZone")
    if tz in (None, "Etc/UTC", "UTC"):
        return start
    return start + " " + tz


def accounts():
    return {n: Account(f"{n}@{d}") for n, d in
            (("alice", "a.test"), ("dave", "a.test"), ("bob", "b.test"), ("carol", "b.test"))}


def summary(kind):
    bad = [c for ok, c in RESULTS if not ok]
    print(f"{kind}: {len(RESULTS) - len(bad)} of {len(RESULTS)} checks PASS")
    for c in bad:
        print(f"{kind}: FAIL: {c}")
    return 1 if bad else 0


def main():
    kind = sys.argv[1]
    u = accounts()
    if kind == "mail-matrix":
        only = sys.argv[2:]
        for case in MAIL_CASES:
            if not only or case.__name__ in only:
                print(f"== {case.__name__}", flush=True)
                try:
                    case(u)
                except (OSError, KeyError, IndexError, ValueError) as e:
                    result(False, case.__name__, f"stopped: {type(e).__name__}: {e}")
    elif kind == "invite-matrix":
        invite_matrix(u)
    else:
        sys.exit(f"lab: unknown matrix {kind}")
    sys.exit(summary(kind))


if __name__ == "__main__":
    main()
