#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Delegation and sharing between the lab users. Each step is a user action
# (here over JMAP, calendars through cal-agent; a GUI driver can take its
# place) followed by checks that read every account involved with JMAP.

import re
import subprocess
import sys
import time

import lab
import matrix
from matrix import CAL_USING, CalAgent, MAIL_USING, events, imip_mails, note, now_iso, poll, result

CONTACTS_USING = [lab.CORE, "urn:ietf:params:jmap:contacts"]
OWNER = "urn:ietf:params:jmap:principals:owner"
# The rights of the jmap-ui Sharing page levels used here.
CAL_EDITOR = {"mayReadFreeBusy": True, "mayReadItems": True, "mayWriteOwn": True,
              "mayRSVP": True, "mayWriteAll": True, "mayUpdatePrivate": True}
BOOK_AUTHOR = {"mayRead": True, "mayWrite": True}
MAIL_EDITOR = {"mayReadItems": True, "mayAddItems": True, "maySetSeen": True,
               "maySetKeywords": True, "mayRemoveItems": True}


class SharedAgent(CalAgent):
    """cal-agent of `acct` working on a calendar of another account."""

    def __init__(self, acct, account_id, calendar_id):
        self.acct = acct
        self.proc = subprocess.Popen(
            [matrix.AGENT, acct.origin, acct.email, account_id, calendar_id],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True)
        self.proc.stdin.write(acct.pw + "\n")
        self.proc.stdin.flush()


def stop(*agents):
    for agent in agents:
        agent.proc.stdin.close()
        agent.proc.wait(10)


def principal(acct):
    s = lab.request(acct.server, acct.email, acct.pw, "/jmap/session")[1]
    return s["accounts"][acct.acc]["accountCapabilities"][OWNER]["principalId"]


def session_accounts(acct):
    return lab.request(acct.server, acct.email, acct.pw, "/jmap/session")[1]["accounts"]


def get(acct, account_id, method, using, ids=None, props=None):
    args = {"accountId": account_id, "ids": ids}
    if props:
        args["properties"] = props
    return acct.call([[method, args, "g"]], using)[0][1]


def set_(acct, account_id, method, using, **args):
    return acct.call([[method, {"accountId": account_id, **args}, "s"]], using)[0][1]


def share(owner, method, using, ids, sharee_principal, rights):
    """Sets shareWith of each id for one sharee; rights None removes the share."""
    res = set_(owner, owner.acc, method, using,
               update={i: {f"shareWith/{sharee_principal}": rights} for i in ids})
    return not res.get("notUpdated"), res.get("notUpdated")


def default_calendar(acct, account_id):
    cals = get(acct, account_id, "Calendar/get", CAL_USING)["list"]
    return next((c for c in cals if c.get("isDefault")), cals[0] if cals else None)


def events_in(acct, account_id, uid):
    r = acct.call([
        ["CalendarEvent/query", {"accountId": account_id}, "q"],
        ["CalendarEvent/get", {"accountId": account_id, "#ids": {
            "resultOf": "q", "name": "CalendarEvent/query", "path": "/ids"}}, "g"]], CAL_USING)
    if r[0][0] == "error":
        return None
    return [e for e in r[1][1]["list"] if e.get("uid") == uid]


def emails_in(acct, account_id, flt, props=("subject", "mailboxIds", "keywords", "messageId")):
    r = acct.call([
        ["Email/query", {"accountId": account_id, "filter": flt}, "q"],
        ["Email/get", {"accountId": account_id, "properties": list(props),
                       "#ids": {"resultOf": "q", "name": "Email/query", "path": "/ids"}}, "g"]])
    if r[0][0] == "error":
        return None
    return r[1][1]["list"]


def expect(case, fn, detail, seconds=60):
    """Polls fn until it returns a true value; reports PASS or FAIL with detail()."""
    ok = poll(fn, seconds)
    result(bool(ok), case, detail())
    return ok


def sees_account(case, sharee, owner, caps, want=True):
    def check():
        acc = session_accounts(sharee).get(owner.acc)
        has = bool(acc) and not acc["isPersonal"] and all(c in acc["accountCapabilities"] for c in caps)
        return has == want
    acc = session_accounts(sharee).get(owner.acc)
    what = "lists" if want else "does not list"
    expect(case, check, lambda: f"session of {sharee.email} {what} {owner.email}: "
           + (f"isPersonal {acc['isPersonal']}, {sorted(c.split(':')[-1] for c in acc['accountCapabilities'])}"
              if acc else "no such account"), seconds=15)


def unfold(text):
    return text.replace("\r\n ", "").replace("\r\n\t", "")


def attendee_line(ics_text, address):
    for line in unfold(ics_text).split("\r\n"):
        if line.upper().startswith("ATTENDEE") and line.lower().endswith(f"mailto:{address}"):
            return line
    return None


def sent_by(line):
    m = re.search(r";SENT-BY=\"?([^\";]*)\"?", line or "", re.I)
    return m and m.group(1).lower()


def with_sent_by(ics_text, address, partstat, delegate):
    text = matrix.set_partstat(ics_text, address, partstat)
    return re.sub(rf"(?im)^(ATTENDEE)([^\r\n]*:mailto:{re.escape(address)})(?=\r?\n)",
                  rf'\g<1>;SENT-BY="mailto:{delegate}"\g<2>', text)


def from_of(mail):
    head = mail["raw"].partition(b"\r\n\r\n")[0].decode(errors="replace")
    m = re.search(r"(?im)^From:(.*(?:\r\n[ \t].*)*)", head)
    return " ".join(m.group(1).split()) if m else None


def reply_check(case, organizer, since, uid, attendee, delegate):
    """One REPLY from attendee at the organizer; its ATTENDEE names the delegate in SENT-BY."""
    mails = matrix.imip_check(case, organizer, since, uid, "REPLY")
    for m in mails:
        line = attendee_line(m["ics"], attendee)
        got = sent_by(line)
        # RFC 5546 3.2.3: attendees "may have another CU respond on their behalf ... using the "SENT-BY" parameter".
        result(bool(got) and got.removeprefix("mailto:") == delegate, f"{case}: REPLY names {delegate} in SENT-BY",
               f"ATTENDEE line {line!r}; mail From {from_of(m)!r}")
        if got:
            # RFC 5545 3.2.18: the value is a cal-address, a "mailto:" URI.
            result(got.startswith("mailto:"), f"{case}: SENT-BY is a mailto URI", f"SENT-BY {got!r}")
    return mails


def participant(event, address):
    for p in (event.get("participants") or {}).values():
        if (p.get("calendarAddress") or "").lower() == f"mailto:{address}":
            return p
    return {}


def answered(acct, account_id, uid, address, status):
    def check():
        ev = events_in(acct, account_id, uid)
        return ev if ev and len(ev) == 1 and matrix.status_of(ev[0], address) == status else None
    return check


def describe_in(acct, account_id, uid):
    ev = events_in(acct, account_id, uid)
    if ev is None:
        return "no access"
    return f"{len(ev)} copies" + (f", {matrix.describe(ev[0])}" if ev else "")


def no_copy(case, acct, uid):
    ev = events(acct, uid)
    result(not ev, case, f"{len(ev)} copies in the own account of {acct.email}")


def add_card(acct, account_id, name, address):
    books = get(acct, account_id, "AddressBook/get", CONTACTS_USING)["list"]
    res = set_(acct, account_id, "ContactCard/set", CONTACTS_USING, create={"c": {
        "@type": "Card", "version": "1.0", "addressBookIds": {books[0]["id"]: True},
        "name": {"full": name}, "emails": {"e": {"address": address}}}})
    created = (res.get("created") or {}).get("c")
    return created and created["id"], res.get("notCreated")


def cards_with(acct, account_id, address):
    r = acct.call([
        ["ContactCard/query", {"accountId": account_id}, "q"],
        ["ContactCard/get", {"accountId": account_id, "#ids": {
            "resultOf": "q", "name": "ContactCard/query", "path": "/ids"}}, "g"]], CONTACTS_USING)
    if r[0][0] == "error":
        return None
    return [c for c in r[1][1]["list"]
            if any(e.get("address") == address for e in (c.get("emails") or {}).values())]


def invite(agent, organizer, attendees, title, t0):
    uid = f"sharing-{matrix.tag()}@{organizer.email.split('@')[1]}"
    att = [(a, "NEEDS-ACTION") for a in attendees]
    r = agent.cmd(op="save", ics=matrix.ics(uid, matrix.stamp(t0), title, organizer.email, att))
    return uid, r


def start_time():
    t0 = time.time() + 40 * 86400
    return t0 - t0 % 3600


# Case 1: carol (b) delegates her calendar and mail to bob (b); alice (a)
# invites carol and bob answers for her.

def case_delegation(u):
    alice, bob, carol = u["alice"], u["bob"], u["carol"]
    c = "delegation"
    bob_p = principal(bob)
    cal = default_calendar(carol, carol.acc)
    boxes = get(carol, carol.acc, "Mailbox/get", MAIL_USING, props=["role", "name"])["list"]
    inbox = next(b["id"] for b in boxes if b["role"] == "inbox")

    ok, err = share(carol, "Calendar/set", CAL_USING, [cal["id"]], bob_p, CAL_EDITOR)
    result(ok, f"{c}: carol shares her calendar with bob (Editor)", err or "updated")
    ok, err = share(carol, "Mailbox/set", MAIL_USING, [b["id"] for b in boxes], bob_p, MAIL_EDITOR)
    result(ok, f"{c}: carol shares her {len(boxes)} mailboxes with bob (Editor)", err or "updated")
    sees_account(f"{c}: bob sees carol's account", bob, carol, [matrix.CAL_USING[1], lab.MAIL])
    mine = get(bob, carol.acc, "Calendar/get", CAL_USING, ids=[cal["id"]])["list"]
    rights = mine[0].get("myRights") if mine else None
    result(bool(rights) and all(rights.get(k) for k in CAL_EDITOR), f"{c}: bob's rights on carol's calendar",
           f"myRights {rights}")
    shared_box = get(bob, carol.acc, "Mailbox/get", MAIL_USING, ids=[inbox])["list"]
    rights = shared_box[0].get("myRights") if shared_box else None
    result(bool(rights) and all(rights.get(k) for k in MAIL_EDITOR), f"{c}: bob's rights on carol's inbox",
           f"myRights {rights}")

    # Carol's server files a cross-server invitation only from a known sender (audit row T1).
    card, err = add_card(carol, carol.acc, "Alice", alice.email)
    result(bool(card), f"{c}: carol adds alice to her address book", err or "created")

    ag_alice = CalAgent(alice)
    ag_bob = SharedAgent(bob, carol.acc, cal["id"])
    since = now_iso()
    uid, r = invite(ag_alice, alice, [carol.email], "Sharing: delegated", start_time())
    if not r["ok"]:
        result(False, f"{c}: alice invites carol", r["error"][:300])
        stop(ag_alice, ag_bob)
        return
    alice_id = r["id"]
    matrix.imip_check(f"{c}: request", carol, since, uid, "REQUEST")
    req = [m for m in carol.emails({"after": since}) if "Sharing: delegated" in (m["subject"] or "")]
    expect(f"{c}: request: bob sees the same mail in carol's inbox",
           lambda: (lambda l: l is not None and sorted(e["id"] for e in l) == sorted(e["id"] for e in req)
                    and len(l) == 1)(emails_in(bob, carol.acc, {"after": since, "inMailbox": inbox,
                                                                "subject": "Sharing: delegated"})),
           lambda: f"carol {len(req)} mail(s), bob in carol's account "
                   f"{len(emails_in(bob, carol.acc, {'after': since, 'subject': 'Sharing: delegated'}) or [])}")
    expect(f"{c}: request: carol has one copy", lambda: len(events(carol, uid)) == 1,
           lambda: describe_in(carol, carol.acc, uid))
    expect(f"{c}: request: bob sees it in carol's calendar",
           lambda: (lambda ev: ev and len(ev) == 1 and ev[0]["id"] == events(carol, uid)[0]["id"])(
               events_in(bob, carol.acc, uid)),
           lambda: describe_in(bob, carol.acc, uid))
    no_copy(f"{c}: request: no copy in bob's own calendar", bob, uid)

    # Bob accepts in carol's calendar; his client names him in SENT-BY.
    since = now_iso()
    copies = ag_bob.copies(uid)
    if len(copies) != 1:
        result(False, f"{c}: accept by bob", f"cal-agent of bob sees {len(copies)} copies in carol's calendar")
    else:
        text = with_sent_by(copies[0]["ics"], carol.email, "ACCEPTED", bob.email)
        r = ag_bob.cmd(op="save", ics=text, id=copies[0]["id"], itip="received")
        result(r["ok"], f"{c}: accept by bob: bob saves in carol's calendar", r.get("error", "")[:300] or "saved")
        stored = events(carol, uid)
        note(f"{c}: accept by bob", "carol's participant after the save: "
             f"{ {k: v for k, v in participant(stored[0], carol.email).items() if k != 'sendTo'} if stored else None}")
        expect(f"{c}: accept by bob: alice sees carol accepted",
               answered(alice, alice.acc, uid, carol.email, "accepted"),
               lambda: describe_in(alice, alice.acc, uid))
        reply_check(f"{c}: accept by bob", alice, since, uid, carol.email, bob.email)
        ev = events(alice, uid)
        note(f"{c}: accept by bob", f"alice's participant carol: sentBy {participant(ev[0], carol.email).get('sentBy') if ev else None!r}")
        expect(f"{c}: accept by bob: carol's copy says accepted",
               answered(carol, carol.acc, uid, carol.email, "accepted"),
               lambda: describe_in(carol, carol.acc, uid))
        no_copy(f"{c}: accept by bob: no copy in bob's own calendar", bob, uid)

    # The same answer without our code: bob sets participationStatus and sentBy over JMAP.
    since = now_iso()
    ev = events_in(bob, carol.acc, uid) or []
    key = next((k for k, p in (ev[0].get("participants") or {}).items()
                if (p.get("calendarAddress") or "").lower() == f"mailto:{carol.email}"), None) if ev else None
    if key:
        res = set_(bob, carol.acc, "CalendarEvent/set", CAL_USING, sendSchedulingMessages=True, update={
            ev[0]["id"]: {f"participants/{key}/participationStatus": "tentative",
                          f"participants/{key}/sentBy": bob.email}})
        result(not res.get("notUpdated"), f"{c}: tentative by bob over JMAP (sentBy set)",
               str(res.get("notUpdated") or "updated"))
        expect(f"{c}: tentative by bob: alice sees carol tentative",
               answered(alice, alice.acc, uid, carol.email, "tentative"),
               lambda: describe_in(alice, alice.acc, uid))
        reply_check(f"{c}: tentative by bob (JMAP)", alice, since, uid, carol.email, bob.email)
    else:
        result(False, f"{c}: tentative by bob over JMAP", "bob cannot read carol's copy")

    # Clean up: cancel, remove the copies, the card and the shares.
    since = now_iso()
    r = ag_alice.cmd(op="remove", id=alice_id)
    result(r["ok"], f"{c}: cancel: alice deletes", r.get("error", "")[:300] or "deleted")
    expect(f"{c}: cancel: carol's copy is cancelled or gone",
           lambda: (lambda ev: not ev or ev[0].get("status") == "cancelled")(events(carol, uid)),
           lambda: describe_in(carol, carol.acc, uid))
    for copy in ag_bob.copies(uid):
        ag_bob.cmd(op="remove", id=copy["id"], itip="suppress")
    stop(ag_alice, ag_bob)
    if card:
        set_(carol, carol.acc, "ContactCard/set", CONTACTS_USING, destroy=[card])
    share(carol, "Calendar/set", CAL_USING, [cal["id"]], bob_p, None)
    share(carol, "Mailbox/set", MAIL_USING, [b["id"] for b in boxes], bob_p, None)
    sees_account(f"{c}: after the shares are removed", bob, carol, [], want=False)


# Case 2: dave (a) shares a calendar and an address book with alice (a);
# bob (b) invites dave and the event lands in the shared calendar.

def case_shared_calendar(u):
    alice, bob, dave = u["alice"], u["bob"], u["dave"]
    c = "shared calendar"
    alice_p = principal(alice)
    cal = default_calendar(dave, dave.acc)
    books = get(dave, dave.acc, "AddressBook/get", CONTACTS_USING)["list"]

    ok, err = share(dave, "Calendar/set", CAL_USING, [cal["id"]], alice_p, CAL_EDITOR)
    result(ok, f"{c}: dave shares his calendar with alice (Editor)", err or "updated")
    ok, err = share(dave, "AddressBook/set", CONTACTS_USING, [b["id"] for b in books], alice_p, BOOK_AUTHOR)
    result(ok, f"{c}: dave shares his address book with alice (Author)", err or "updated")
    sees_account(f"{c}: alice sees dave's account", alice, dave, [CAL_USING[1], CONTACTS_USING[1]])
    shared = get(alice, dave.acc, "AddressBook/get", CONTACTS_USING)["list"]
    result(len(shared) == len(books) and all(b.get("myRights", {}).get("mayWrite") for b in shared),
           f"{c}: alice's rights on dave's address book", f"{[b.get('myRights') for b in shared]}")

    # Address book both ways; bob's card also makes dave's server file bob's invitation.
    bob_card, err = add_card(alice, dave.acc, "Bob", bob.email)
    result(bool(bob_card), f"{c}: alice adds bob to dave's address book", err or "created")
    expect(f"{c}: dave sees the card alice added", lambda: len(cards_with(dave, dave.acc, bob.email) or []) == 1,
           lambda: f"{len(cards_with(dave, dave.acc, bob.email) or [])} cards with {bob.email}")
    own_card, err = add_card(dave, dave.acc, "Carol", u["carol"].email)
    result(bool(own_card), f"{c}: dave adds carol to his address book", err or "created")
    expect(f"{c}: alice sees the card dave added",
           lambda: len(cards_with(alice, dave.acc, u["carol"].email) or []) == 1,
           lambda: f"{len(cards_with(alice, dave.acc, u['carol'].email) or [])} cards in dave's account; "
                   f"{len(cards_with(alice, alice.acc, u['carol'].email) or [])} in alice's own")

    ag_bob = CalAgent(bob)
    ag_alice = SharedAgent(alice, dave.acc, cal["id"])
    since = now_iso()
    uid, r = invite(ag_bob, bob, [dave.email], "Sharing: shared calendar", start_time() + 7200)
    if not r["ok"]:
        result(False, f"{c}: bob invites dave", r["error"][:300])
        stop(ag_bob, ag_alice)
        return
    bob_id = r["id"]
    matrix.imip_check(f"{c}: request", dave, since, uid, "REQUEST")
    expect(f"{c}: request: dave has one copy", lambda: len(events(dave, uid)) == 1,
           lambda: describe_in(dave, dave.acc, uid))
    expect(f"{c}: request: alice sees it in dave's shared calendar",
           lambda: (lambda ev: ev and len(ev) == 1 and cal["id"] in ev[0].get("calendarIds", {}))(
               events_in(alice, dave.acc, uid)),
           lambda: describe_in(alice, dave.acc, uid))
    no_copy(f"{c}: request: no copy in alice's own calendar", alice, uid)

    # Alice accepts for dave in the shared calendar, through CalSync.
    since = now_iso()
    copies = ag_alice.copies(uid)
    if len(copies) != 1:
        result(False, f"{c}: accept by alice", f"cal-agent of alice sees {len(copies)} copies")
    else:
        text = with_sent_by(copies[0]["ics"], dave.email, "ACCEPTED", alice.email)
        r = ag_alice.cmd(op="save", ics=text, id=copies[0]["id"], itip="received")
        result(r["ok"], f"{c}: accept by alice: alice saves in dave's calendar",
               r.get("error", "")[:300] or "saved")
        expect(f"{c}: accept by alice: bob sees dave accepted",
               answered(bob, bob.acc, uid, dave.email, "accepted"), lambda: describe_in(bob, bob.acc, uid))
        reply_check(f"{c}: accept by alice", bob, since, uid, dave.email, alice.email)
        expect(f"{c}: accept by alice: dave's copy says accepted",
               answered(dave, dave.acc, uid, dave.email, "accepted"), lambda: describe_in(dave, dave.acc, uid))

    # Alice adds an event of her own to dave's calendar.
    own_uid = f"sharing-own-{matrix.tag()}@a.test"
    body = "\r\n".join(["BEGIN:VCALENDAR", "VERSION:2.0", "PRODID:-//two-server-lab//sharing//EN",
                        "BEGIN:VEVENT", f"UID:{own_uid}", "DTSTAMP:" + matrix.stamp(time.time()),
                        "DTSTART:" + matrix.stamp(start_time() + 86400), "DURATION:PT30M",
                        "SUMMARY:Sharing: added by alice", "END:VEVENT", "END:VCALENDAR", ""])
    r = ag_alice.cmd(op="save", ics=body)
    result(r["ok"], f"{c}: alice adds an event to dave's calendar", r.get("error", "")[:300] or "saved")
    expect(f"{c}: dave sees alice's event", lambda: len(events(dave, own_uid)) == 1,
           lambda: describe_in(dave, dave.acc, own_uid))
    no_copy(f"{c}: no copy of alice's event in her own calendar", alice, own_uid)

    # Clean up.
    r = ag_bob.cmd(op="remove", id=bob_id)
    result(r["ok"], f"{c}: cancel: bob deletes", r.get("error", "")[:300] or "deleted")
    expect(f"{c}: cancel: dave's copy is cancelled or gone",
           lambda: (lambda ev: not ev or ev[0].get("status") == "cancelled")(events(dave, uid)),
           lambda: describe_in(dave, dave.acc, uid))
    for copy in ag_alice.copies(uid) + ag_alice.copies(own_uid):
        ag_alice.cmd(op="remove", id=copy["id"], itip="suppress")
    stop(ag_bob, ag_alice)
    set_(dave, dave.acc, "ContactCard/set", CONTACTS_USING, destroy=[x for x in (bob_card, own_card) if x])
    share(dave, "Calendar/set", CAL_USING, [cal["id"]], alice_p, None)
    share(dave, "AddressBook/set", CONTACTS_USING, [b["id"] for b in books], alice_p, None)
    sees_account(f"{c}: after the shares are removed", alice, dave, [], want=False)


# Case 3: bob (b) shares his inbox and a folder with carol (b); alice (a)
# mails bob; both see flags and moves.

def case_shared_mailbox(u):
    alice, bob, carol = u["alice"], u["bob"], u["carol"]
    c = "shared mailbox"
    carol_p = principal(carol)
    inbox = bob.mailboxes()["inbox"]
    # A run that stopped early leaves its folder shared.
    stale = [b["id"] for b in get(bob, bob.acc, "Mailbox/get", MAIL_USING, props=["name"])["list"]
             if b["name"].startswith("Team ")]
    if stale:
        set_(bob, bob.acc, "Mailbox/set", MAIL_USING, destroy=stale, onDestroyRemoveEmails=True)
    name = f"Team {matrix.tag()}"
    res = set_(bob, bob.acc, "Mailbox/set", MAIL_USING, create={"t": {"name": name, "parentId": None}})
    team = (res.get("created") or {}).get("t", {}).get("id")
    if not team:
        result(False, f"{c}: bob creates '{name}'", str(res.get("notCreated")))
        return
    mid = None
    try:
        ok, err = share(bob, "Mailbox/set", MAIL_USING, [inbox, team], carol_p, MAIL_EDITOR)
        result(ok, f"{c}: bob shares Inbox and '{name}' with carol (Editor)", err or "updated")
        sees_account(f"{c}: carol sees bob's account", carol, bob, [lab.MAIL])
        seen = {b["id"] for b in get(carol, bob.acc, "Mailbox/get", MAIL_USING)["list"]}
        result({inbox, team} <= seen, f"{c}: carol sees both folders", f"{len(seen)} mailboxes in bob's account")

        subject = f"shared mailbox {matrix.tag()}"
        raw, msgid = matrix.build(("Alice", alice.email), [("Bob", bob.email)], subject, "For the team.\n")
        eid, sub = matrix.JmapSender().send(alice, raw, [bob.email])
        result("error" not in sub, f"{c}: alice mails bob", str(sub.get("error", "sent"))[:200])
        flt = {"subject": subject}

        def copies(who):
            return [e for e in emails_in(who, bob.acc, flt) or []
                    if e["subject"] == subject and e["messageId"] == [msgid.strip("<>")]]

        def state(who):
            found = copies(who)
            return (f"{len(found)} copies" + (f", folders {sorted(found[0]['mailboxIds'])}, keywords "
                                              f"{sorted(found[0]['keywords'])}" if found else ""))

        def where(who, box, kws=(), absent=()):
            def check():
                found = copies(who)
                return (len(found) == 1 and list(found[0]["mailboxIds"]) == [box]
                        and all(k in found[0]["keywords"] for k in kws)
                        and not any(k in found[0]["keywords"] for k in absent))
            return check

        expect(f"{c}: bob has one copy in his inbox", where(bob, inbox), lambda: state(bob), seconds=90)
        expect(f"{c}: carol sees the same message in bob's inbox",
               lambda: where(carol, inbox)() and copies(carol)[0]["id"] == copies(bob)[0]["id"],
               lambda: state(carol))
        own = [e for e in emails_in(carol, carol.acc, flt) or [] if e["subject"] == subject]
        note(c, f"alice's message id {msgid}")
        result(not own, f"{c}: no copy in carol's own account", f"{len(own)} copies")
        found = copies(bob)
        if not found:
            return
        mid = found[0]["id"]

        res = set_(carol, bob.acc, "Email/set", MAIL_USING,
                   update={mid: {"keywords/$flagged": True, "keywords/$seen": True}})
        result(not res.get("notUpdated"), f"{c}: carol flags it and marks it read", str(res.get("notUpdated") or "updated"))
        expect(f"{c}: bob sees the flag", where(bob, inbox, ["$flagged"]), lambda: state(bob), seconds=15)
        expect(f"{c}: bob sees it read", where(bob, inbox, ["$seen"]), lambda: state(bob), seconds=15)

        res = set_(bob, bob.acc, "Email/set", MAIL_USING,
                   update={mid: {f"mailboxIds/{inbox}": None, f"mailboxIds/{team}": True}})
        result(not res.get("notUpdated"), f"{c}: bob moves it to '{name}'", str(res.get("notUpdated") or "updated"))
        expect(f"{c}: carol sees it in '{name}' only, flag kept", where(carol, team, ["$flagged"]),
               lambda: state(carol), seconds=15)

        res = set_(carol, bob.acc, "Email/set", MAIL_USING,
                   update={mid: {f"mailboxIds/{team}": None, f"mailboxIds/{inbox}": True,
                                 "keywords/$flagged": None, "keywords/$answered": True}})
        result(not res.get("notUpdated"), f"{c}: carol moves it back and clears the flag",
               str(res.get("notUpdated") or "updated"))
        expect(f"{c}: bob sees it in his inbox, no flag, answered",
               where(bob, inbox, ["$answered"], absent=["$flagged"]), lambda: state(bob), seconds=15)
    finally:
        if mid:
            set_(bob, bob.acc, "Email/set", MAIL_USING, destroy=[mid])
        share(bob, "Mailbox/set", MAIL_USING, [inbox], carol_p, None)
        set_(bob, bob.acc, "Mailbox/set", MAIL_USING, destroy=[team], onDestroyRemoveEmails=True)
    sees_account(f"{c}: after the share is removed", carol, bob, [], want=False)


CASES = [case_delegation, case_shared_calendar, case_shared_mailbox]


def main():
    only = sys.argv[2:]
    u = matrix.accounts()
    for case in CASES:
        if not only or case.__name__ in only:
            print(f"== {case.__name__}", flush=True)
            try:
                case(u)
            except (OSError, KeyError, IndexError, ValueError, TypeError) as e:
                result(False, case.__name__, f"stopped: {type(e).__name__}: {e}")
    sys.exit(matrix.summary("sharing-matrix"))


if __name__ == "__main__":
    main()
