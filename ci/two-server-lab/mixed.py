#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The mail and invite matrix with mixed protocols: bob uses IMAP, SMTP
# submission, CalDAV and CardDAV on server b, as a client without JMAP does;
# alice and dave keep JMAP on server a.

import base64
import email
import email.policy
import hashlib
import imaplib
import os
import re
import smtplib
import ssl
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import xml.etree.ElementTree as ET
from email.message import EmailMessage
from email.utils import formatdate, make_msgid

import lab
import matrix as m
from matrix import build, compare, note, poll, result, split, name, tag

# The lab certificates are self-signed.
CTX = ssl._create_unverified_context()
BASE = {"a": int(os.environ.get("LAB_A_PORT_BASE", "18400")),
        "b": int(os.environ.get("LAB_B_PORT_BASE", "18500"))}
NS = {"D": "DAV:", "C": "urn:ietf:params:xml:ns:caldav", "A": "urn:ietf:params:xml:ns:carddav"}
HOMES = ('<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" '
         'xmlns:A="urn:ietf:params:xml:ns:carddav"><D:prop><D:current-user-principal/>'
         '<C:calendar-home-set/><A:addressbook-home-set/><D:resourcetype/></D:prop></D:propfind>')
EVENTS = ('<C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav">'
          '<D:prop><D:getetag/><C:calendar-data/></D:prop><C:filter>'
          '<C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"/></C:comp-filter>'
          '</C:filter></C:calendar-query>')
CARDS = ('<A:addressbook-query xmlns:D="DAV:" xmlns:A="urn:ietf:params:xml:ns:carddav">'
         '<D:prop><D:getetag/><A:address-data/></D:prop><A:filter><A:prop-filter name="EMAIL">'
         '<A:text-match collation="i;unicode-casemap" match-type="equals">{}</A:text-match>'
         '</A:prop-filter></A:filter></A:addressbook-query>')


def tag_of(subject):
    return subject.split()[-1]


def parse_msg(raw):
    return email.message_from_bytes(raw, policy=email.policy.default)


def strip_bcc(raw):
    """Camel's SMTP transport sends the message without its Bcc field."""
    fields, body = split(raw)
    return b"\r\n".join(f for f in fields if name(f) != "bcc") + b"\r\n\r\n" + body


def multistatus(data):
    for r in ET.fromstring(data).findall("D:response", NS):
        props = {}
        for ps in r.findall("D:propstat", NS):
            if " 200 " in (ps.findtext("D:status", namespaces=NS) or "") + " ":
                for p in ps.find("D:prop", NS):
                    props[p.tag] = p
        yield r.findtext("D:href", namespaces=NS), props


def href_in(prop):
    return prop.findtext("D:href", namespaces=NS) if prop is not None else None


class Desktop:
    """bob's client without JMAP: IMAP, SMTP submission, CalDAV, CardDAV."""

    def __init__(self, address):
        self.email = address
        self.server = address.split("@")[1][0]
        self.pw = lab.password(address)
        base = BASE[self.server]
        self.imaps, self.smtps = base + 93, base + 65
        self.origin = f"https://{lab.HOST}:{base + 43}"
        self.sent = self.special("\\Sent")
        self.cal, self.card = self.discover()

    # IMAP

    def imap(self):
        c = imaplib.IMAP4_SSL(lab.HOST, self.imaps, ssl_context=CTX, timeout=300)
        c.login(self.email, self.pw)
        return c

    def special(self, use):
        c = self.imap()
        try:
            for line in c.list()[1]:
                mt = re.match(rb'\(([^)]*)\) "[^"]*" "?([^"]*)"?$', line)
                if mt and use.encode() in mt.group(1).split():
                    return mt.group(2).decode()
        finally:
            c.logout()
        sys.exit(f"lab: {self.email} has no {use} folder")

    def mark(self, box="INBOX"):
        c = self.imap()
        try:
            st = c.status(f'"{box}"', "(UIDNEXT)")[1][0]
            return int(re.search(rb"UIDNEXT (\d+)", st).group(1))
        finally:
            c.logout()

    def fetch(self, box, criteria, first_uid=1):
        """Messages in box as dicts with uid and raw bytes."""
        c = self.imap()
        out = []
        try:
            c.select(f'"{box}"', readonly=True)
            for u in c.uid("SEARCH", None, *criteria)[1][0].split():
                if int(u) >= first_uid:
                    d = c.uid("FETCH", u, "(BODY.PEEK[])")[1]
                    out.append({"uid": int(u), "raw": next(x[1] for x in d if isinstance(x, tuple))})
        finally:
            c.logout()
        return out

    def by_subject(self, subject, box="INBOX"):
        # SEARCH is by the ASCII tag; the decoded subject must then be equal.
        return [x for x in self.fetch(box, ["SUBJECT", f'"{tag_of(subject)}"'])
                if str(parse_msg(x["raw"])["Subject"]) == subject]

    def since(self, first_uid, box="INBOX"):
        return self.fetch(box, ["UID", f"{first_uid}:*"], first_uid)

    def threads(self, key, box="INBOX"):
        c = self.imap()
        try:
            c.select(f'"{box}"', readonly=True)
            return c.uid("THREAD", "REFERENCES", "UTF-8", "SUBJECT", f'"{key}"')[1][0]
        finally:
            c.logout()

    # SMTP

    def send(self, raw, rcpts):
        """As Evolution with SMTP: send without Bcc, then APPEND the message to Sent.
        Returns (bytes on the wire, error or None)."""
        wire = strip_bcc(raw)
        opts = ["BODY=8BITMIME"] if any(b > 127 for b in wire) else []
        try:
            with smtplib.SMTP_SSL(lab.HOST, self.smtps, context=CTX, timeout=600) as s:
                s.login(self.email, self.pw)
                refused = s.sendmail(self.email, rcpts, wire, mail_options=opts)
        except smtplib.SMTPResponseException as e:
            return wire, f"{e.smtp_code} {e.smtp_error.decode(errors='replace')}"
        except smtplib.SMTPRecipientsRefused as e:
            return wire, repr(e.recipients)
        if refused:
            return wire, repr(refused)
        c = self.imap()
        try:
            c.append(f'"{self.sent}"', "(\\Seen)", None, raw)
        finally:
            c.logout()
        return wire, None

    # WebDAV

    def dav(self, method, path, body=None, headers=None):
        auth = base64.b64encode(f"{self.email}:{self.pw}".encode()).decode()
        hdrs = {"Authorization": "Basic " + auth}
        if isinstance(body, str):
            body = body.encode()
            hdrs["Content-Type"] = "application/xml; charset=utf-8"
        hdrs.update(headers or {})
        req = urllib.request.Request(self.origin + path, data=body, method=method, headers=hdrs)
        try:
            with urllib.request.urlopen(req, context=CTX, timeout=60) as r:
                return r.status, r.headers, r.read()
        except urllib.error.HTTPError as e:
            return e.code, e.headers, e.read()

    def propfind(self, path, depth="0"):
        for _ in range(5):
            st, h, data = self.dav("PROPFIND", path, HOMES, {"Depth": depth})
            if st in (301, 302, 307, 308):
                path = urllib.parse.urljoin(path, h["Location"])
                continue
            if st != 207:
                sys.exit(f"lab: PROPFIND {path} as {self.email}: HTTP {st}")
            return list(multistatus(data))
        sys.exit(f"lab: PROPFIND {path}: too many redirects")

    def discover(self):
        """RFC 6764 well-known URL, principal, homes, then the first collection of each kind."""
        principal = href_in(self.propfind("/.well-known/caldav")[0][1].get(
            "{DAV:}current-user-principal"))
        props = self.propfind(principal)[0][1]
        found = []
        for home, kind in (("{%s}calendar-home-set" % NS["C"], "{%s}calendar" % NS["C"]),
                           ("{%s}addressbook-home-set" % NS["A"], "{%s}addressbook" % NS["A"])):
            for href, p in self.propfind(href_in(props.get(home)), "1"):
                rt = p.get("{DAV:}resourcetype")
                if rt is not None and rt.find(kind) is not None:
                    found.append(href)
                    break
            else:
                sys.exit(f"lab: {self.email} has no {kind} collection")
        return found

    def objects(self, collection, query):
        st, _, data = self.dav("REPORT", collection, query, {"Depth": "1"})
        if st != 207:
            sys.exit(f"lab: REPORT {collection}: HTTP {st}")
        out = []
        for href, p in multistatus(data):
            body = p.get("{%s}calendar-data" % NS["C"])
            if body is None:
                body = p.get("{%s}address-data" % NS["A"])
            etag = p.get("{DAV:}getetag")
            out.append({"href": href, "etag": etag.text if etag is not None else None,
                        "data": body.text if body is not None else ""})
        return out

    def copies(self, uid):
        return [o for o in self.objects(self.cal, EVENTS)
                if re.search(rf"(?m)^UID:{re.escape(uid)}\r?$", unfold(o["data"]))]

    def put(self, href, data, etag=None, ctype="text/calendar; charset=utf-8"):
        h = {"Content-Type": ctype}
        if etag:
            h["If-Match"] = etag
        else:
            h["If-None-Match"] = "*"
        st, hd, body = self.dav("PUT", href, data.encode(), h)
        return st, hd.get("ETag"), body.decode(errors="replace")


# iCalendar text

def unfold(text):
    return re.sub(r"\r?\n[ \t]", "", text or "")


def vevents(text):
    out, cur, depth = [], None, 0
    for line in unfold(text).splitlines():
        if line == "BEGIN:VEVENT":
            cur, depth = [], 0
        elif line == "END:VEVENT" and depth == 0 and cur is not None:
            out.append(cur)
            cur = None
        elif cur is not None:
            if line.startswith("BEGIN:"):
                depth += 1
            elif line.startswith("END:"):
                depth -= 1
            elif depth == 0:
                cur.append(line)
    return out


def props(comp, prop):
    """(parameters, value) of each property `prop` in a component."""
    out = []
    for line in comp:
        head, _, value = line.partition(":")
        if head.split(";")[0].upper() == prop:
            out.append((head, value))
    return out


def first(comp, prop):
    p = props(comp, prop)
    return p[0][1] if p else None


def partstat(comp, address):
    for head, value in props(comp, "ATTENDEE"):
        if value.lower() == f"mailto:{address}":
            mt = re.search(r";PARTSTAT=([A-Za-z-]+)", head)
            return (mt.group(1) if mt else "NEEDS-ACTION").upper()
    return None


def utc(comp, prop="DTSTART"):
    """DTSTART as YYYYMMDDTHHMMSS when it is UTC (Z or TZID UTC)."""
    p = props(comp, prop)
    if not p:
        return None
    head, value = p[0]
    tz = re.search(r";TZID=([^;:]+)", head)
    if value.endswith("Z") or (tz and tz.group(1).strip('"') in ("UTC", "Etc/UTC", "GMT")):
        return value.rstrip("Z")
    return f"{value} {tz.group(1) if tz else 'floating'}"


def master(ics):
    return next((c for c in vevents(ics) if not props(c, "RECURRENCE-ID")), None)


def describe(ics):
    out = []
    for c in vevents(ics):
        rid = first(c, "RECURRENCE-ID")
        parts = {v.replace("mailto:", ""): partstat(c, v.replace("mailto:", ""))
                 for _, v in props(c, "ATTENDEE")}
        out.append(("rid " + rid + " " if rid else "") + f"start {utc(c)}, seq {first(c, 'SEQUENCE')}, "
                   f"status {first(c, 'STATUS')}, {parts}")
    return "; ".join(out)


# Mail cases

def copy_of(rcpt, subject, seconds=90):
    """The received copies: IMAP for bob, JMAP for the others."""
    if isinstance(rcpt, Desktop):
        got = poll(lambda: rcpt.by_subject(subject) or None, seconds)
        if got:
            time.sleep(2)
            got = rcpt.by_subject(subject)
        return [x["raw"] for x in got or []]
    return [rcpt.download(e["blobId"]) for e in m.received_copy(rcpt, subject, seconds)]


def send(sender, raw, rcpts, params=None):
    if isinstance(sender, Desktop):
        return sender.send(raw, rcpts)
    _, sub = m.JmapSender().send(sender, raw, rcpts, params)
    return raw, sub.get("error")


def transfer(case, sender, rcpt, raw, subject, rcpts=None):
    wire, err = send(sender, raw, rcpts or [rcpt.email])
    if err:
        result(False, case, f"refused: {str(err)[:300]}")
        return None
    got = copy_of(rcpt, subject)
    if len(got) != 1:
        result(False, case, f"{rcpt.email} has {len(got)} copies in the inbox after 90 s")
        return None
    ok, detail = compare(wire, got[0])
    result(ok, case, f"{len(wire)} bytes; {detail}")
    return got[0]


def mail_plain(u):
    for a, b in (("alice", "bob"), ("bob", "alice")):
        s = f"mixed plain {a} to {b} {tag()}"
        raw, _ = build((a.title(), u[a].email), [(b.title(), u[b].email)], s, "Hello.\n")
        transfer(f"plain {a}->{b}", u[a], u[b], raw, s)


PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")


def mail_html_inline(u):
    for a, b in (("alice", "bob"), ("bob", "alice")):
        s = f"mixed html inline {a} {tag()}"
        html = '<html><body><p>Logo: <img src="cid:logo1"></p></body></html>\n'
        raw, _ = build((a.title(), u[a].email), [(b.title(), u[b].email)], s, "Logo.\n",
                       html=html, inline=[("logo1", PNG)])
        got = transfer(f"html+inline image {a}->{b}", u[a], u[b], raw, s)
        if got:
            img = [p for p in parse_msg(got).walk() if p["Content-ID"] == "<logo1>"]
            ok = bool(img) and img[0].get_payload(decode=True) == PNG
            result(ok, f"html+inline image {a}->{b}: cid part",
                   "cid logo1 has the same bytes" if ok else f"{len(img)} parts with cid logo1")


def mail_attachments(u):
    sizes = [("alice", "bob", n) for n in (1024, 1024 ** 2, 10 * 1024 ** 2, 25 * 1024 ** 2)]
    sizes += [("bob", "alice", n) for n in (1024 ** 2, 25 * 1024 ** 2)]
    for a, b, size in sizes:
        s = f"mixed attachment {size} {a} {tag()}"
        data = os.urandom(size)
        raw, _ = build((a.title(), u[a].email), [(b.title(), u[b].email)], s, "File.\n",
                       attachments=[(f"f{size}.bin", data)])
        got = transfer(f"attachment {size} bytes {a}->{b}", u[a], u[b], raw, s)
        if got:
            part = [p for p in parse_msg(got).walk() if p.get_filename() == f"f{size}.bin"]
            dl = part[0].get_payload(decode=True) if part else b""
            ok = hashlib.sha256(dl).digest() == hashlib.sha256(data).digest()
            result(ok, f"attachment {size} bytes {a}->{b}: decoded",
                   "SHA-256 of the part equals the file" if ok else f"decoded {len(dl)} bytes")


def mail_non_ascii(u):
    for a, b in (("alice", "bob"), ("bob", "alice")):
        s = f"Grüße aus Zürich, 日本語の件名 ✓ {a} {tag()}"
        frm = ("Ålice Ünïcode" if a == "alice" else "Bøb Ñandú 山田", u[a].email)
        to = ("Bøb Ñandú 山田" if b == "bob" else "Ålice Ünïcode", u[b].email)
        raw, _ = build(frm, [to], s, "Käse, Straße, 東京.\n")
        got = transfer(f"non-ASCII {a}->{b}", u[a], u[b], raw, s)
        if got:
            msg = parse_msg(got)
            names = (msg["From"].addresses[0].display_name, msg["To"].addresses[0].display_name)
            result(names == (frm[0], to[0]), f"non-ASCII {a}->{b}: decoded names", repr(names))


def mail_reply_forward(u):
    a, b = u["alice"], u["bob"]
    s = f"mixed thread {tag()}"
    raw1, mid1 = build(("Alice", a.email), [("Bob", b.email)], s, "First.\n")
    if not transfer("thread: original alice->bob", a, b, raw1, s):
        return
    raw2, mid2 = build(("Bob", b.email), [("Alice", a.email)], "Re: " + s, "> First.\nReply.\n",
                       reply_to=[mid1])
    if not transfer("thread: reply bob->alice (SMTP)", b, a, raw2, "Re: " + s):
        return
    raw3, mid3 = build(("Alice", a.email), [("Bob", b.email)], "Fwd: Re: " + s, "Forwarded.\n",
                       reply_to=[mid1, mid2], forward=raw2)
    if not transfer("thread: forward alice->bob", a, b, raw3, "Fwd: Re: " + s):
        return
    threads, found = set(), []
    for mid in (mid1, mid2, mid3):
        t, f = m.thread_of(a, mid, tag_of(s))
        threads |= t
        found += f
    result(len(threads) == 1 and len(found) >= 3, f"thread: one thread on {a.email} (JMAP)",
           f"{len(found)} messages in {len(threads)} thread(s)")
    # IMAP has no thread id here (OBJECTID+ only, no RFC 8474); THREAD=REFERENCES
    # groups the INBOX messages, and the reply is in Sent.
    sent = b.fetch(b.sent, ["SUBJECT", f'"{tag_of(s)}"'])
    tree = b.threads(tag_of(s))
    result(tree.count(b"(") == 1 and len(re.findall(rb"\d+", tree)) == 2 and len(sent) == 1,
           f"thread: {b.email} (IMAP THREAD REFERENCES over INBOX, reply in {b.sent})",
           f"THREAD {tree.decode()}, {len(sent)} in {b.sent}")


def mail_bcc(u):
    a, b, c, d = u["alice"], u["bob"], u["carol"], u["dave"]
    s = f"mixed bcc alice {tag()}"
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Secret copy.\n", bcc=[("Carol", c.email)])
    _, err = send(a, raw, [b.email, c.email])
    if err:
        result(False, "bcc alice (JMAP)", f"refused: {err}")
    else:
        got = copy_of(b, s)
        ok = len(got) == 1 and b"\r\nbcc:" not in got[0].lower() and c.email.encode() not in got[0]
        result(ok, "bcc alice (JMAP): bob (IMAP) cannot see the Bcc",
               f"{len(got)} copies, no Bcc field and no carol@b.test" if ok else f"{len(got)} copies")
        result(len(copy_of(c, s)) == 1, "bcc alice (JMAP): carol gets one copy", "")
    s = f"mixed bcc bob {tag()}"
    raw, _ = build(("Bob", b.email), [("Alice", a.email)], s, "Secret copy.\n", bcc=[("Dave", d.email)])
    wire, err = send(b, raw, [a.email, d.email])
    if err:
        result(False, "bcc bob (SMTP)", f"refused: {err}")
        return
    got = copy_of(a, s)
    ok = len(got) == 1 and compare(wire, got[0])[0] and d.email.encode() not in got[0]
    result(ok, "bcc bob (SMTP): alice cannot see the Bcc",
           f"{len(got)} copies; " + (compare(wire, got[0])[1] if got else ""))
    result(len(copy_of(d, s)) == 1, "bcc bob (SMTP): dave gets one copy", "")
    kept = b.by_subject(s, b.sent)
    bcc = [f for f in split(kept[0]["raw"])[0] if name(f) == "bcc"] if kept else []
    result(len(kept) == 1 and bool(bcc), f"bcc bob (SMTP): the copy in {b.sent} keeps the Bcc field",
           f"{len(kept)} copies, {[f.decode(errors='replace') for f in bcc]}")


def mail_send_later(u):
    # Evolution with SMTP holds a later message in its local Outbox; only
    # alice's JMAP FUTURERELEASE runs on a server.
    a, b = u["alice"], u["bob"]
    s = f"mixed send later {tag()}"
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Later.\n")
    start = time.time()
    _, err = send(a, raw, [b.email], {"HOLDFOR": "45"})
    if err:
        result(False, "send-later alice (HOLDFOR=45) -> bob (IMAP)", f"refused: {err}")
        return
    early = copy_of(b, s, seconds=20)
    got = copy_of(b, s, seconds=120)
    took = time.time() - start
    ok = not early and len(got) == 1 and took >= 44
    result(ok, "send-later alice (HOLDFOR=45) -> bob (IMAP)",
           f"not at bob after 20 s: {not early}; at bob after {took:.0f} s; copies {len(got)}")
    if got:
        ok, detail = compare(raw, got[0])
        result(ok, "send-later: bytes", detail)


def dsn_check(case, bob, mark, rcpt, status_re, seconds=120):
    def look():
        for x in bob.since(mark):
            msg = parse_msg(x["raw"])
            if msg.get_content_type() == "multipart/report" and rcpt.encode() in x["raw"]:
                return x["raw"], msg
        return None
    found = poll(look, seconds)
    if not found:
        result(False, case, f"no delivery status notification for {rcpt} in {bob.email}'s INBOX")
        return
    data, msg = found
    statuses = re.findall(rb"(?im)^Status:\s*([0-9.]+)", data)
    actions = [x.lower() for x in re.findall(rb"(?im)^Action:\s*(\w+)", data)]
    ok = msg.get_param("report-type") == "delivery-status" and b"failed" in actions and \
        any(re.match(status_re, x.decode()) for x in statuses)
    result(ok, case, f"DSN '{msg['Subject']}': Action {actions}, Status {statuses}")


def mail_bounce(u):
    a, b = u["alice"], u["bob"]
    s = f"mixed unknown user alice {tag()}"
    raw, _ = build(("Alice", a.email), [("Nobody", "nosuchuser@b.test")], s, "Bounce me.\n")
    m.check_bounce("bounce alice (JMAP) -> unknown user on b", a, "nosuchuser@b.test", raw, r"5\.1\.[0-9]")
    s = f"mixed unknown user bob {tag()}"
    raw, _ = build(("Bob", b.email), [("Nobody", "nosuchuser@a.test")], s, "Bounce me.\n")
    mark = b.mark()
    _, err = send(b, raw, ["nosuchuser@a.test"])
    if err:
        result(True, "bounce bob (SMTP) -> unknown user on a", f"refused at submission: {err}")
        return
    dsn_check("bounce bob (SMTP) -> unknown user on a", b, mark, "nosuchuser@a.test", r"5\.1\.[0-9]")


def mail_oversize(u):
    a, b = u["alice"], u["bob"]
    big = os.urandom(31 * 1024 ** 2)
    s = f"mixed oversize alice {tag()}"
    raw, _ = build(("Alice", a.email), [("Bob", b.email)], s, "Too big.\n", attachments=[("big.bin", big)])
    m.check_bounce("oversize alice (JMAP) -> bob", a, b.email, raw, r"5\.(2|3)\.[0-9]")
    result(not copy_of(b, s, seconds=5), "oversize alice -> bob: not in bob's INBOX (IMAP)", "")
    # Server b's limit also applies to its own submission port.
    s = f"mixed oversize bob {tag()}"
    raw, _ = build(("Bob", b.email), [("Alice", a.email)], s, "Too big.\n", attachments=[("big.bin", big)])
    mark = b.mark()
    _, err = send(b, raw, [a.email])
    ok = bool(err) and bool(re.match(r"55[0-9] .*5\.(2|3)\.[0-9]", err or ""))
    if not err:
        dsn_check("oversize bob (SMTP) -> alice", b, mark, a.email, r"5\.(2|3)\.[0-9]")
    else:
        result(ok, "oversize bob (SMTP): refused by server b", f"{len(raw)} bytes: {err[:200]}")
    result(not copy_of(a, s, seconds=5), "oversize bob -> alice: alice has no copy", "")


MAIL_CASES = [mail_plain, mail_html_inline, mail_attachments, mail_non_ascii, mail_reply_forward,
              mail_bcc, mail_send_later, mail_bounce, mail_oversize]


# Invite cases. Stalwart announces calendar-auto-schedule, so Evolution's
# CalDAV backend leaves iTIP to the server: an answer is a PUT, no mail.

def imip_bob(bob, mark, uid):
    out = []
    for x in bob.since(mark):
        msg = parse_msg(x["raw"])
        for part in msg.walk():
            if part.get_content_type() == "text/calendar":
                body = part.get_payload(decode=True).decode(errors="replace")
                if uid in unfold(body):
                    mt = re.search(r"(?m)^METHOD:(\S+)", body)
                    out.append({"method": mt and mt.group(1), "param": part.get_param("method"),
                                "ics": body, "subject": msg["Subject"]})
    return out


def imip_check_bob(case, bob, mark, uid, method, want=1):
    def look():
        return [x for x in imip_bob(bob, mark, uid) if x["method"] == method]
    poll(lambda: (lambda l: l if len(l) >= want else None)(look()), 60)
    time.sleep(3)
    mails = look()
    bad = [x["param"] for x in mails if (x["param"] or "").upper() != method]
    result(len(mails) == want and not bad, f"{case}: iMIP to {bob.email} (IMAP)",
           f"{len(mails)} iMIP {method} mail(s)" + (f"; Content-Type method={bad} (RFC 6047 2.4)" if bad else ""))
    return mails


def expect_bob(case, bob, uid, check=None, want=1, seconds=60):
    def ok():
        c = bob.copies(uid)
        return c if len(c) == want and (check is None or check(c)) else None
    good = poll(ok, seconds)
    got = bob.copies(uid)
    result(bool(good), f"{case}: {bob.email} (CalDAV)",
           f"{len(got)} copies" + (f", {describe(got[0]['data'])}" if got else ""))
    return got


def set_partstat(text, address, value):
    """PARTSTAT on the attendee lines of address; Stalwart leaves out NEEDS-ACTION."""
    def fix(mt):
        head = re.sub(r";PARTSTAT=[A-Za-z-]+", "", mt.group(1), flags=re.I)
        return f"{head};PARTSTAT={value}{mt.group(2)}"
    return re.sub(rf"(?im)^(ATTENDEE[^:\r\n]*(?:\"[^\"]*\"[^:\r\n]*)*)(:mailto:{re.escape(address)})\r?$",
                  lambda mt: fix(mt) + "\r", unfold(text))


def calendar_object(ics):
    """iTIP text to a calendar object resource: no METHOD (RFC 4791 4.1)."""
    return re.sub(r"(?m)^METHOD:[^\r\n]*\r?\n", "", unfold(ics).replace("\r\n", "\n")).replace("\n", "\r\n")


def bob_answer(case, u, uid, mark, partstat):
    """bob answers in Evolution: change PARTSTAT on his copy, or, without a copy,
    save the invitation from the mail with his answer."""
    alice, bob = u["alice"], u["bob"]
    since = m.now_iso()
    copies = bob.copies(uid)
    if len(copies) > 1:
        result(False, case, f"bob has {len(copies)} copies")
        return
    if copies:
        text = set_partstat(copies[0]["data"], bob.email, partstat)
        st, etag, body = bob.put(copies[0]["href"], text, copies[0]["etag"])
        how = "PUT on his copy"
    else:
        mails = [x for x in imip_bob(bob, mark, uid) if x["method"] == "REQUEST"]
        if not mails:
            result(False, case, "bob has no copy and no invitation mail")
            return
        text = set_partstat(calendar_object(mails[-1]["ics"]), bob.email, partstat)
        st, etag, body = bob.put(bob.cal + f"{uuid.uuid4()}.ics", text)
        how = "PUT of the invitation from the mail"
    result(st in (200, 201, 204), f"{case}: bob saves ({how})", f"HTTP {st} {body[:200]}")
    want = partstat.lower()
    m.expect_copies(case, [alice], uid, check=lambda a, ev: m.status_of(ev[0], bob.email) == want)
    expect_bob(case + " (attendee side)", bob, uid,
               check=lambda c: partstat_of_master(c[0]["data"], bob.email) == partstat)
    m.imip_check(case, alice, since, uid, "REPLY", sender=bob.email)


def partstat_of_master(ics, address):
    mc = master(ics)
    return partstat(mc, address) if mc else None


def jmap_answer(case, u, ag, uid, who_, partstat):
    copies = ag[who_].copies(uid)
    if len(copies) != 1:
        result(False, case, f"{who_} has {len(copies)} copies through the backend")
        return
    r = ag[who_].cmd(op="save", ics=m.set_partstat(copies[0]["ics"], u[who_].email, partstat), itip="received")
    if not r["ok"]:
        result(False, case, f"{who_} cannot save: {r['error'][:300]}")
        return
    m.expect_copies(case, [u["alice"]], uid,
                    check=lambda a, ev: m.status_of(ev[0], u[who_].email) == partstat.lower())


def invite_matrix(u):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    ag = {k: m.CalAgent(u[k]) for k in ("alice", "dave")}
    uid = f"mixed-{tag()}@a.test"
    t0 = time.time() + 30 * 86400
    t0 -= t0 % 3600
    att = [(bob.email, "NEEDS-ACTION"), (dave.email, "NEEDS-ACTION")]
    try:
        _invite_steps(u, ag, uid, t0, att)
        _invite_recurring(u, ag, t0, att)
        _invite_counter_cancel(u, ag, uid, t0)
        _address_book(u, ag, t0)
    finally:
        for c in bob.copies(uid):
            bob.dav("DELETE", c["href"], headers={"Schedule-Reply": "F"})
        for agent in ag.values():
            agent.proc.stdin.close()
            agent.proc.wait(10)


def _invite_steps(u, ag, uid, t0, att):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    since, mark = m.now_iso(), bob.mark()
    r = ag["alice"].cmd(op="save", ics=m.ics(uid, m.stamp(t0), "Mixed meeting", alice.email, att))
    if not r["ok"]:
        sys.exit(f"lab: alice cannot save: {r['error'][:300]}")
    u["_alice_id"] = r["id"]
    u["_mark"] = mark
    m.expect_copies("request", [alice, dave], uid)
    imip_check_bob("request", bob, mark, uid, "REQUEST")
    note("request", f"bob holds {len(bob.copies(uid))} CalDAV copies before answering (row T1)")

    bob_answer("accept (bob, CalDAV)", u, uid, mark, "ACCEPTED")
    jmap_answer("tentative (dave, JMAP, same server)", u, ag, uid, "dave", "TENTATIVE")

    mark = bob.mark()
    cur = ag["alice"].copies(uid)[0]
    moved = re.sub(r"(?m)^DTSTART:\S+", f"DTSTART:{m.stamp(t0 + 3600)}", cur["ics"])
    r = ag["alice"].cmd(op="save", ics=moved, id=u["_alice_id"])
    result(r["ok"], "time change: alice saves", r.get("error", "")[:300] or "saved")
    want = m.stamp(t0 + 3600).rstrip("Z")
    m.expect_copies("time change", [alice, dave], uid,
                    check=lambda a, ev: m._utc_start(ev[0])[:16] ==
                    time.strftime("%Y-%m-%dT%H:%M", time.gmtime(t0 + 3600)))
    expect_bob("time change", bob, uid, check=lambda c: utc(master(c[0]["data"])) == want)
    imip_check_bob("time change", bob, mark, uid, "REQUEST")

    bob_answer("decline (bob, CalDAV)", u, uid, u["_mark"], "DECLINED")


def _invite_recurring(u, ag, t0, att):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    ruid = f"mixed-rec-{tag()}@a.test"
    since, mark = m.now_iso(), bob.mark()
    r = ag["alice"].cmd(op="save", ics=m.ics(ruid, m.stamp(t0), "Mixed weekly", alice.email, att,
                                             rrule="FREQ=WEEKLY;COUNT=4"))
    if not r["ok"]:
        result(False, "recurring: request", r["error"][:300])
        return
    rid = r["id"]
    try:
        m.expect_copies("recurring: request", [alice, dave], ruid)
        imip_check_bob("recurring: request", bob, mark, ruid, "REQUEST")
        bob_answer("recurring: accept (bob, CalDAV)", u, ruid, mark, "ACCEPTED")
        mark = bob.mark()
        cur = ag["alice"].copies(ruid)[0]["ics"]
        second, third = m.stamp(t0 + 7 * 86400), m.stamp(t0 + 14 * 86400)
        text = cur.replace("END:VEVENT", f"EXDATE:{third}\r\nEND:VEVENT", 1)
        override = "\r\n".join([
            "BEGIN:VEVENT", f"UID:{rid}", f"X-JMAP-UID:{ruid}", f"RECURRENCE-ID:{second}",
            f"DTSTART:{m.stamp(t0 + 7 * 86400 + 3600)}", "DURATION:PT1H", "SUMMARY:Mixed weekly (moved)",
            f"ORGANIZER;CN=Organizer:mailto:{alice.email}"] +
            [f"ATTENDEE;CN={a};PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{a}" for a, _ in att] +
            ["END:VEVENT", "END:VCALENDAR", ""])
        r = ag["alice"].cmd(op="save", ics=text.replace("END:VCALENDAR\r\n", override), id=rid)
        result(r["ok"], "recurring: one moved, one cancelled: alice saves", r.get("error", "")[:300] or "saved")

        def rec_ok(c):
            comps = vevents(c[0]["data"])
            mc = master(c[0]["data"]) or []
            exdates = ",".join(v for _, v in props(mc, "EXDATE"))
            cancelled = [x for x in comps if first(x, "RECURRENCE-ID") and first(x, "STATUS") == "CANCELLED"]
            moved = [x for x in comps if first(x, "RECURRENCE-ID") and first(x, "STATUS") != "CANCELLED"
                     and utc(x) == m.stamp(t0 + 7 * 86400 + 3600).rstrip("Z")]
            return len(moved) == 1 and (len(cancelled) == 1 or third.rstrip("Z") in exdates)
        got = expect_bob("recurring: one moved, one cancelled", bob, ruid, check=rec_ok)
        # A cancelled instance keeps its length (RFC 5545 3.6.1: no DTEND or
        # DURATION with a DATE-TIME DTSTART means it ends when it starts).
        short = [first(x, "RECURRENCE-ID") for c in got for x in vevents(c["data"])
                 if first(x, "RECURRENCE-ID") and not props(x, "DTEND") and not props(x, "DURATION")]
        result(not short, f"recurring: overrides on {bob.email} keep DTEND or DURATION (CalDAV)",
               f"no DTEND and no DURATION: {short}" if short else "all have one")
        note("recurring: iMIP to bob", str([x["method"] for x in imip_bob(bob, mark, ruid)]))
    finally:
        for c in bob.copies(ruid):
            bob.dav("DELETE", c["href"], headers={"Schedule-Reply": "F"})
        for c in ag["alice"].copies(ruid):
            ag["alice"].cmd(op="remove", id=c["id"])


def _invite_counter_cancel(u, ag, uid, t0):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    since = m.now_iso()
    cur = m.events(alice, uid)
    counter = "\r\n".join([
        "BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//two-server-lab//mixed//EN", "METHOD:COUNTER",
        "BEGIN:VEVENT", f"UID:{uid}", "DTSTAMP:" + m.stamp(time.time()),
        f"DTSTART:{m.stamp(t0 + 7200)}", "DURATION:PT1H", "SUMMARY:Mixed meeting",
        f"ORGANIZER:mailto:{alice.email}", f"ATTENDEE;PARTSTAT=TENTATIVE:mailto:{bob.email}",
        "COMMENT:Two hours later?", "END:VEVENT", "END:VCALENDAR", ""])
    msg = EmailMessage(policy=email.policy.SMTP)
    msg["From"], msg["To"], msg["Subject"] = bob.email, alice.email, f"Counter proposal: Mixed meeting {tag()}"
    msg["Date"], msg["Message-ID"] = formatdate(), make_msgid(domain="b.test")
    msg.set_content(counter, subtype="calendar", params={"method": "COUNTER"})
    _, err = bob.send(msg.as_bytes(), [alice.email])
    result(not err, "counter: bob sends over SMTP", err or "sent")
    m.imip_check("counter", alice, since, uid, "COUNTER")
    after = m.events(alice, uid)
    same = bool(cur and after) and after[0].get("start") == cur[0].get("start") and len(after) == 1
    result(same, "counter: organizer copy not changed by the proposal", f"{len(after)} copies")

    mark = bob.mark()
    r = ag["alice"].cmd(op="remove", id=u["_alice_id"])
    result(r["ok"], "cancel: alice deletes", r.get("error", "")[:300] or "deleted")

    def gone_or_cancelled(c):
        return not c or first(master(c[0]["data"]) or [], "STATUS") == "CANCELLED"
    got = poll(lambda: True if gone_or_cancelled(bob.copies(uid)) else None, 60)
    left = bob.copies(uid)
    result(bool(got) and len(left) <= 1, f"cancel: {bob.email} (CalDAV, declined before)",
           f"{len(left)} copies" + (f", {describe(left[0]['data'])}" if left else ""))
    m.expect_copies("cancel", [dave], uid, check=lambda a, ev: ev[0].get("status") == "cancelled")
    imip_check_bob("cancel", bob, mark, uid, "CANCEL")
    for c in ag["dave"].copies(uid):
        ag["dave"].cmd(op="remove", id=c["id"], itip="suppress")


def vcard(uid, fn, address):
    return "\r\n".join(["BEGIN:VCARD", "VERSION:3.0", f"UID:{uid}", f"FN:{fn}", f"N:{fn};;;;",
                        f"EMAIL;TYPE=INTERNET:{address}", "END:VCARD", ""])


def _address_book(u, ag, t0):
    """bob adds alice with CardDAV; then his server files her invitation (row T1)."""
    alice, bob = u["alice"], u["bob"]
    cuid = f"mixed-card-{tag()}"
    href = bob.card + f"{cuid}.vcf"
    card = vcard(cuid, "Alice Mixed", alice.email)
    st, etag, body = bob.put(href, card, ctype="text/vcard; charset=utf-8")
    result(st in (201, 204), "address book: bob adds alice (CardDAV PUT)", f"HTTP {st} {body[:200]}")
    try:
        gst, gh, got = bob.dav("GET", href)
        same = got.decode(errors="replace") == card
        note("address book", f"GET HTTP {gst}; bytes {'equal' if same else 'differ'}; ETag on PUT {etag!r}, "
                             f"on GET {gh.get('ETag')!r}")
        if not same:
            note("address book", f"stored as {got.decode(errors='replace')!r}")
        found = bob.objects(bob.card, CARDS.format(alice.email))
        result(any(cuid in x["data"] for x in found), "address book: addressbook-query by EMAIL finds the card",
               f"{len(found)} card(s)")

        uid = f"mixed-known-{tag()}@a.test"
        since, mark = m.now_iso(), bob.mark()
        r = ag["alice"].cmd(op="save", ics=m.ics(uid, m.stamp(t0 + 86400), "Mixed known sender",
                                                 alice.email, [(bob.email, "NEEDS-ACTION")]))
        if not r["ok"]:
            result(False, "known sender: request", r["error"][:300])
            return
        aid = r["id"]
        imip_check_bob("known sender: request", bob, mark, uid, "REQUEST")
        expect_bob("known sender: the server files the invitation", bob, uid,
                   check=lambda c: partstat_of_master(c[0]["data"], bob.email) == "NEEDS-ACTION")
        bob_answer("known sender: accept (bob, PUT on the filed copy)", u, uid, mark, "ACCEPTED")
        mark = bob.mark()
        r = ag["alice"].cmd(op="remove", id=aid)
        result(r["ok"], "known sender: alice deletes", r.get("error", "")[:300] or "deleted")
        expect_bob("known sender: cancel", bob, uid,
                   check=lambda c: first(master(c[0]["data"]) or [], "STATUS") == "CANCELLED")
        imip_check_bob("known sender: cancel", bob, mark, uid, "CANCEL")
        for c in bob.copies(uid):
            bob.dav("DELETE", c["href"], headers={"Schedule-Reply": "F"})
    finally:
        st, _, _ = bob.dav("DELETE", href)
        gone = bob.dav("GET", href)[0]
        result(st in (200, 204) and gone == 404, "address book: bob removes the card (CardDAV DELETE)",
               f"DELETE HTTP {st}, then GET HTTP {gone}")


def main():
    only = sys.argv[2:]
    u = {n: m.Account(f"{n}@{d}") for n, d in (("alice", "a.test"), ("dave", "a.test"), ("carol", "b.test"))}
    u["bob"] = Desktop("bob@b.test")
    print(f"mixed-matrix: bob uses IMAPS {u['bob'].imaps}, SMTPS {u['bob'].smtps}, "
          f"CalDAV {u['bob'].cal}, CardDAV {u['bob'].card} on {u['bob'].origin}", flush=True)
    for case in MAIL_CASES + [invite_matrix]:
        if only and case.__name__ not in only and not ("mail" in only and case in MAIL_CASES):
            continue
        print(f"== {case.__name__}", flush=True)
        try:
            case(u)
        except (OSError, KeyError, IndexError, ValueError, imaplib.IMAP4.error, smtplib.SMTPException) as e:
            result(False, case.__name__, f"stopped: {type(e).__name__}: {e}")
    sys.exit(m.summary("mixed-matrix"))


if __name__ == "__main__":
    main()
