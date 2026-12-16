#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# JMAP side of ci/two-server-lab.sh: set up the two Stalwart servers and
# test mail between them. Secrets come from the state directory and are
# never printed.

import base64
import imaplib
import json
import os
import secrets
import sys
import time
import urllib.error
import urllib.request

STATE = os.environ["LAB_STATE"]
HOST = os.environ.get("LAB_CLIENT_HOST", "127.0.0.1")
PORTS = {"a": int(os.environ["LAB_A_HTTP"]), "b": int(os.environ["LAB_B_HTTP"])}
PWFILE = os.path.join(STATE, "passwords")
CORE = "urn:ietf:params:jmap:core"
MAIL = "urn:ietf:params:jmap:mail"
SUBMISSION = "urn:ietf:params:jmap:submission"
ADMIN = "urn:stalwart:jmap"
# Server B is Stalwart, or Cyrus with ci/two-server-lab-cyrus.sh; Cyrus has its session at /jmap/.
B_KIND = os.environ.get("LAB_B_KIND", "stalwart")
SESSION = {"a": "/jmap/session", "b": "/jmap/" if B_KIND == "cyrus" else "/jmap/session"}


def passwords():
    out = {}
    if os.path.exists(PWFILE):
        with open(PWFILE) as f:
            for line in f:
                key, _, value = line.rstrip("\n").partition("=")
                if key:
                    out[key] = value
    return out


def password(key):
    pw = passwords().get(key)
    if pw is None:
        pw = secrets.token_urlsafe(18)
        fd = os.open(PWFILE, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o600)
        with os.fdopen(fd, "a") as f:
            f.write(f"{key}={pw}\n")
    return pw


def request(server, user, pw, path, body=None):
    url = f"http://{HOST}:{PORTS[server]}{path}"
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, method="POST" if data else "GET")
    req.add_header("Authorization", "Basic " + base64.b64encode(f"{user}:{pw}".encode()).decode())
    if data:
        req.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        return e.code, None


def call(server, user, pw, using, calls):
    st, out = request(server, user, pw, "/jmap/", {"using": using, "methodCalls": calls})
    if st != 200:
        sys.exit(f"lab: JMAP call on server {server} as {user} failed: HTTP {st}")
    return out["methodResponses"]


def admin(server, method, args):
    return call(server, "admin", password(f"admin-{server}"), [CORE, ADMIN],
                [[method, {"accountId": admin_account(server), **args}, "0"]])[0][1]


def admin_account(server):
    st, s = request(server, "admin", password(f"admin-{server}"), "/jmap/session")
    if st != 200:
        sys.exit(f"lab: no admin session on server {server}: HTTP {st}")
    return s["primaryAccounts"][ADMIN]


def wait(server, seconds=60):
    for _ in range(seconds):
        try:
            if request(server, "admin", password(f"admin-{server}"), "/jmap/session")[0] == 200:
                return
        except (OSError, urllib.error.URLError):
            pass
        time.sleep(1)
    sys.exit(f"lab: server {server} did not answer in {seconds} s")


def check_set(res, what):
    bad = res.get("notCreated") or res.get("notUpdated") or res.get("notDestroyed")
    if bad:
        sys.exit(f"lab: {what} failed: {json.dumps(bad)}")
    return res


def cmd_bootstrap(server, domain):
    res = admin(server, "x:Bootstrap/set", {"update": {"singleton": {
        "defaultHostname": f"mail.{domain}",
        "defaultDomain": domain,
        "requestTlsCertificate": False,
        "generateDkimKeys": False,
        "tracer": {"@type": "Stdout", "ansi": False, "level": "info", "enable": True},
    }}})
    # The answer holds a new admin secret; the recovery admin stays valid, so drop it.
    check_set(res, f"bootstrap of server {server}")


def cmd_provision(server, domain, *users):
    check_set(admin(server, "x:NetworkListener/set", {"create": {"l": {
        "name": "http-autoconfig", "bind": {"[::]:80": True},
        "protocol": "http", "useTls": False}}}), "port 80 listener")
    # The lab servers have self-signed certificates.
    tls = admin(server, "x:MtaTlsStrategy/get", {"ids": None})["list"]
    tid = next(t["id"] for t in tls if t["name"] == "default")
    check_set(admin(server, "x:MtaTlsStrategy/set", {"update": {tid: {"allowInvalidCerts": True}}}),
              "TLS strategy")
    domains = admin(server, "x:Domain/get", {"ids": None})["list"]
    did = next(d["id"] for d in domains if d["name"] == domain)
    create = {u: {"@type": "User", "name": u, "domainId": did,
                  "credentials": {"0": {"@type": "Password", "secret": password(f"{u}@{domain}")}}}
              for u in users}
    check_set(admin(server, "x:Account/set", {"create": create}), "account creation")
    for u in users:
        print(f"lab: account {u}@{domain} on server {server}")


def user_session(server, email):
    pw = password(email)
    st, s = request(server, email, pw, SESSION[server])
    if st != 200:
        sys.exit(f"lab: {email} cannot sign in on server {server}: HTTP {st}")
    return pw, s["primaryAccounts"][MAIL]


def send(server, sender, to, subject):
    pw, acc = user_session(server, sender)
    using = [CORE, MAIL, SUBMISSION]
    r = call(server, sender, pw, using, [
        ["Mailbox/get", {"accountId": acc, "properties": ["role"]}, "m"],
        ["Identity/get", {"accountId": acc}, "i"],
    ])
    drafts = next(m["id"] for m in r[0][1]["list"] if m["role"] == "drafts")
    idents = [i for i in r[1][1]["list"] if i["email"] == sender]
    if idents:
        ident = idents[0]["id"]
    else:
        res = check_set(call(server, sender, pw, using, [["Identity/set", {
            "accountId": acc, "create": {"i": {"email": sender, "name": sender}}}, "0"]])[0][1],
            "identity creation")
        ident = res["created"]["i"]["id"]
    res = call(server, sender, pw, using, [
        ["Email/set", {"accountId": acc, "create": {"e": {
            "mailboxIds": {drafts: True}, "keywords": {"$draft": True},
            "from": [{"email": sender}], "to": [{"email": to}], "subject": subject,
            "bodyValues": {"t": {"value": f"{subject}\r\n"}},
            "textBody": [{"partId": "t", "type": "text/plain"}]}}}, "e"],
        ["EmailSubmission/set", {"accountId": acc, "create": {"s": {
            "identityId": ident, "emailId": "#e",
            "envelope": {"mailFrom": {"email": sender}, "rcptTo": [{"email": to}]}}}}, "s"],
    ])
    check_set(res[0][1], "draft creation")
    check_set(res[1][1], "submission")
    print(f"lab: {sender} sent '{subject}' to {to} through server {server}")


def find(server, email, subject, seconds):
    pw, acc = user_session(server, email)
    for _ in range(seconds):
        r = call(server, email, pw, [CORE, MAIL], [
            ["Mailbox/get", {"accountId": acc, "properties": ["role"]}, "m"],
            ["Email/query", {"accountId": acc, "filter": {"subject": subject}}, "q"],
            ["Email/get", {"accountId": acc, "#ids": {"resultOf": "q", "name": "Email/query", "path": "/ids"},
                           "properties": ["subject", "from", "mailboxIds", "header:Received:all"]}, "g"],
        ])
        roles = {m["id"]: m["role"] for m in r[0][1]["list"]}
        found = [e for e in r[2][1]["list"] if e["subject"] == subject]
        for e in found:
            e["roles"] = sorted(str(roles.get(m)) for m in e["mailboxIds"])
        if found:
            return found
        time.sleep(1)
    return []


def cmd_smoke():
    subject = f"lab smoke {secrets.token_hex(4)}"
    send("a", "alice@a.test", "bob@b.test", subject)
    found = find("b", "bob@b.test", subject, 60)
    if not found:
        sys.exit("lab: FAIL: bob@b.test did not get the message in 60 s")
    received = [" ".join(h.split()) for h in found[0]["header:Received:all"] or []]
    if not any("from mail.a.test" in h for h in received):
        sys.exit(f"lab: FAIL: no Received header from mail.a.test: {received}")
    if found[0]["roles"] != ["inbox"]:
        sys.exit(f"lab: FAIL: the message is in {found[0]['roles']}, not in the inbox")
    print(f"lab: PASS: Email/query on server b finds '{subject}' in the inbox of bob@b.test")
    print(f"lab: Received: {received[0]}")


def queue_status(server, rcpt):
    ids = admin(server, "x:QueuedMessage/query", {})["ids"]
    for msg in admin(server, "x:QueuedMessage/get", {"ids": ids})["list"]:
        for r, st in msg.get("recipients", {}).items():
            if r == rcpt:
                return st.get("status", {})
    return None


def cmd_routes():
    for server in ("a", "b"):
        routes = admin(server, "x:MtaRoute/get", {"ids": None})["list"]
        kinds = sorted(r["@type"] for r in routes)
        relays = [d["name"] for d in admin(server, "x:Domain/get", {"ids": None})["list"] if d["allowRelaying"]]
        if "Relay" in kinds or relays:
            sys.exit(f"lab: FAIL: server {server} has a relay: routes {kinds}, relaying domains {relays}")
        print(f"lab: PASS: server {server} has no relay host and no relaying domain (routes: {', '.join(kinds)})")


def cmd_outbound():
    """Mail to the outside must bounce or wait in the queue, never leave."""
    tag = secrets.token_hex(4)
    since = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 5))
    # example.com does not resolve in the lab; the MX of internet.test is 1.1.1.1.
    send("a", "alice@a.test", "outside@example.com", f"lab outbound {tag} example.com")
    send("a", "alice@a.test", "outside@internet.test", f"lab outbound {tag} internet.test")
    status = None
    for _ in range(60):
        status = queue_status("a", "outside@internet.test")
        if status and status.get("@type") != "Scheduled":
            break
        time.sleep(1)
    kind = (status or {}).get("@type", "not in the queue")
    print(f"lab: queue of server a, outside@internet.test: {kind}: {json.dumps(status)[:300]}")
    if kind != "TemporaryFailure":
        sys.exit("lab: FAIL: the message to outside@internet.test is not held in the queue")
    pw, acc = user_session("a", "alice@a.test")
    dsn = []
    for _ in range(60):
        r = call("a", "alice@a.test", pw, [CORE, MAIL], [
            ["Email/query", {"accountId": acc, "filter": {"after": since}}, "q"],
            ["Email/get", {"accountId": acc, "#ids": {"resultOf": "q", "name": "Email/query", "path": "/ids"},
                           "properties": ["subject", "from", "preview"]}, "g"],
        ])
        dsn = [e for e in r[1][1]["list"] if "outside@example.com" in e.get("preview", "")]
        if dsn:
            break
        time.sleep(1)
    if not dsn:
        sys.exit("lab: FAIL: no delivery failure report for outside@example.com")
    print(f"lab: alice@a.test got '{dsn[0]['subject']}': {' '.join(dsn[0]['preview'].split())[:200]}")
    if queue_status("a", "outside@example.com") is not None:
        sys.exit("lab: FAIL: outside@example.com is still in the queue")
    held = admin("a", "x:QueuedMessage/query", {})["ids"]
    check_set(admin("a", "x:QueuedMessage/set", {"destroy": held}), "queue cleanup")
    print("lab: PASS: no message to the outside was delivered")


def cmd_matrix_config(server, max_size):
    """Sets the SMTP size limit, raises the hourly upload quota (50 MB by
    default) and turns off the per-recipient throttle: the matrix exceeds
    both. Prints "changed" when a restart must apply it."""
    changed = False
    data = admin(server, "x:MtaStageData/get", {"ids": ["singleton"]})["list"][0]["maxMessageSize"]
    if data.get("else") != max_size or data.get("match"):
        check_set(admin(server, "x:MtaStageData/set", {"update": {"singleton": {
            "maxMessageSize": {"match": {}, "else": max_size}}}}), "size limit")
        changed = True
    if admin(server, "x:Jmap/get", {"ids": ["singleton"]})["list"][0]["uploadQuota"] != 1000000000:
        check_set(admin(server, "x:Jmap/set", {"update": {"singleton": {"uploadQuota": 1000000000}}}),
                  "upload quota")
        changed = True
    for t in admin(server, "x:MtaInboundThrottle/get", {"ids": None})["list"]:
        if t["enable"] and t["key"].get("rcpt"):
            # 25 messages an hour from one domain to one address; the matrix sends more.
            check_set(admin(server, "x:MtaInboundThrottle/set", {"update": {t["id"]: {"enable": False}}}),
                      "recipient throttle")
            changed = True
    print("changed" if changed else "unchanged")


def cmd_plain_clients(server):
    """Lets a mail client with no TLS sign in, as Evolution with "No encryption":
    IMAP on port 143 and SMTP submission with AUTH on port 587. The lab has
    self-signed certificates and no route out. Prints "changed" when a restart
    must apply it."""
    changed = False
    have = {port for listener in admin(server, "x:NetworkListener/get", {"ids": None})["list"]
            for port in listener["bind"]}
    for name, port, protocol in (("imap", 143, "imap"), ("submission", 587, "smtp")):
        if f"[::]:{port}" not in have:
            check_set(admin(server, "x:NetworkListener/set", {"create": {"l": {
                "name": name, "bind": {f"[::]:{port}": True},
                "protocol": protocol, "useTls": False}}}), f"port {port} listener")
            changed = True
    if not admin(server, "x:Imap/get", {"ids": ["singleton"]})["list"][0]["allowPlainTextAuth"]:
        check_set(admin(server, "x:Imap/set", {"update": {"singleton": {"allowPlainTextAuth": True}}}),
                  "IMAP plain text login")
        changed = True
    mechs = admin(server, "x:MtaStageAuth/get", {"ids": ["singleton"]})["list"][0]["saslMechanisms"]
    rule = {"if": "local_port == 587", "then": "[plain, login]"}
    if rule not in mechs["match"].values():
        match = dict(mechs["match"])
        match[str(len(match))] = rule
        check_set(admin(server, "x:MtaStageAuth/set", {"update": {"singleton": {
            "saslMechanisms": {"match": match, "else": mechs["else"]}}}}), "SMTP AUTH on port 587")
        changed = True
    print("changed" if changed else "unchanged")


def cmd_cyrus_acl(port, *addresses):
    """The Cyrus test image sets the owner ACL on the top folder of a user in
    a virtual domain only, so the owner cannot write to Drafts or Sent. Its
    IMAP admin is admin/admin."""
    imap = imaplib.IMAP4(HOST, int(port))
    imap.login("admin", "admin")
    for address in addresses:
        local, domain = address.split("@")
        typ, folders = imap.list('""', f"user/{local}/*@{domain}")
        names = [f"user/{local}@{domain}"]
        names += [line.decode().rsplit(' "/" ', 1)[1] for line in folders or [] if line]
        for folder in names:
            typ, res = imap.setacl(folder, address, "lrswipkxtecdan")
            if typ != "OK":
                sys.exit(f"lab: SETACL {folder} failed: {res}")
        print(f"lab: {address} has all rights on {len(names)} folders")
    imap.logout()


def cmd_cyrus_imip_sieve(*addresses):
    """Cyrus files an incoming iMIP message in the calendar only through the Sieve
    action processcalendar (RFC 9671). Each address gets an active script with it."""
    script = b'require ["processcalendar"];\r\nprocesscalendar;\r\n'
    for address in addresses:
        pw, acc = user_session("b", address)
        req = urllib.request.Request(f"http://{HOST}:{PORTS['b']}/jmap/upload/{acc}/", data=script)
        req.add_header("Authorization", "Basic " + base64.b64encode(f"{address}:{pw}".encode()).decode())
        req.add_header("Content-Type", "application/sieve")
        with urllib.request.urlopen(req, timeout=30) as r:
            blob = json.loads(r.read())["blobId"]
        res = call("b", address, pw, [CORE, "urn:ietf:params:jmap:sieve"], [["SieveScript/set", {
            "accountId": acc, "create": {"s": {"name": "imip", "blobId": blob}},
            "onSuccessActivateScript": "#s"}, "0"]])
        if not (res[0][1].get("created") or {}).get("s"):
            sys.exit(f"lab: {address}: SieveScript/set failed: {json.dumps(res)[:300]}")
        print(f"lab: {address} files iMIP messages in the calendar")


def main():
    cmd, *args = sys.argv[1:]
    if cmd == "wait":
        wait(*args)
    elif cmd == "bootstrap":
        cmd_bootstrap(*args)
    elif cmd == "provision":
        cmd_provision(*args)
    elif cmd == "smoke":
        cmd_smoke()
    elif cmd == "routes":
        cmd_routes()
    elif cmd == "outbound":
        cmd_outbound()
    elif cmd == "matrix-config":
        cmd_matrix_config(*args)
    elif cmd == "plain-clients":
        cmd_plain_clients(*args)
    elif cmd == "cyrus-acl":
        cmd_cyrus_acl(*args)
    elif cmd == "cyrus-imip-sieve":
        cmd_cyrus_imip_sieve(*args)
    elif cmd == "password":
        password(args[0])
    else:
        sys.exit(f"lab: unknown command {cmd}")


if __name__ == "__main__":
    main()
