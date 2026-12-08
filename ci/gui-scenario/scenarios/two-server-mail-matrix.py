# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: the mail matrix of the two-server lab, sent by two Evolutions.

Alice (GUI_SCENARIO_JMAP_URL) and bob (GUI_SCENARIO_JMAP_URL_2) are on two
servers that deliver to each other over SMTP (docs/two-server-lab.md).
Each case is a user action in the composer and checks of both servers:

- html: an HTML message with an inline image. Bob's copy has the image as
  a related part with the same bytes, and the HTML refers to its cid.
- attach: attachments of 1 MB and 25 MB, one message each. The decoded
  parts of bob's copy have the bytes of the files.
- non-ascii: a subject and names with non-ASCII characters. Bob's server
  and bob's message list show them decoded.
- thread: bob replies to a message of alice, and alice forwards the reply
  to bob. On each server the three messages are in one thread. Alice's
  copy of the reply is compared with bob's Sent copy.
- bcc: alice sends to bob with carol as Bcc. Bob's copy names no carol;
  alice's submission delivers to carol too.
- send-later: alice uses File > Send Later > Custom Time with a time two
  minutes ahead. Bob's server gets the message only after that time.

Each received copy is compared with alice's Sent copy byte by byte,
without the fields a server adds in transit (ci/two-server-lab/rawcompare.py).
GUI_SCENARIO_CASES=html,bcc runs only these cases. GUI_SCENARIO_BCC_ADDRESS
sets the Bcc address (default carol on the server of bob).
With GUI_SCENARIO_MAIL_IMAP_URL_2 and _MAIL_SMTP_URL_2, bob uses stock IMAP
and SMTP in Evolution (ci/gui-scenario/run.sh).
"""

import email
import email.policy
import glob
import hashlib
import os
import random
import time

from scenario import (
    INSTANCE,
    LIVE_USER,
    SIGNALS,
    ScenarioFailure,
    click_at,
    do_action,
    evolution,
    is_showing,
    expect_no_errors,
    find,
    labelled_field,
    main,
    menu_item,
    message_list,
    pyatspi,
    say,
    screenshot,
    select_folder,
    select_message,
    set_text,
    tell,
    text_of,
    wait_for,
    wait_peer,
    window,
)
from two_server import (
    ACCOUNT,
    RETURN_KEY,
    TRANSFER_SECONDS,
    answer_passwords,
    compare,
    copies,
    name,
    one_copy,
    server,
    setup as two_server_setup,
    split,
    wanted,
)

TAG = str(int(time.time()))
ALICE_NAME = "Ålice Ünïcode"
BOB_NAME = "Bøb Ñandú 山田"
# Stock Evolution keeps these in a Sent copy it appends over IMAP, not in the copy it sends.
EVOLUTION_FIELDS = ("x-evolution-identity", "x-evolution-fcc", "x-evolution-transport",
                    "x-evolution-source-folder", "x-evolution-source-message",
                    "x-evolution-source-flags", "x-evolution-source")
# Both instances read the files and alice's Sent copies here.
FILES = os.path.join(os.path.dirname(SIGNALS), "files")
# A 1x1 red PNG.
PNG = bytes.fromhex(
    "89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de"
    "0000000c4944415408d763f8cfc000000301010018dd8db00000000049454e44ae426082"
)


def setup():
    two_server_setup(ALICE_NAME if INSTANCE == "alice" else "Bob")


def set_text_direct(node, content):
    """Set the text through AT-SPI EditableText: key events with non-ASCII hang the bus."""
    node.queryComponent().grabFocus()
    node.queryEditableText().setTextContents(content)
    wait_for(lambda: text_of(node) == content, f"the field shows {content!r}")
    say(f"set {content!r}")


def press(keysym):
    pyatspi.Registry.generateKeyboardEvent(keysym, None, pyatspi.KEY_SYM)


def type_keys(text):
    pyatspi.Registry.generateKeyboardEvent(0, text, pyatspi.KEY_STRING)


def compose(to, subject, bcc=None):
    """Open a composer with To, Subject and Bcc filled and return its title."""
    menu_item("File/New/Mail Message")
    composer = wait_for(lambda: window("Compose Message"), "the composer window")
    set_text_direct(wait_for(lambda: find(composer, "text", "To:"), "the To field"), to)
    if bcc:
        do_action(wait_for(lambda: find(composer, "check menu item", "Bcc Field"), "View > Bcc Field"))
        field = wait_for(lambda: find(composer, "text", "Bcc:", showing=True), "the Bcc field showing")
        set_text_direct(field, bcc)
    set_text_direct(wait_for(lambda: labelled_field(composer, "Subject:"), "the Subject field"),
                    subject)
    wait_for(lambda: window(subject), f"the composer title shows {subject!r}")
    return subject


def click_tool(window_title, name):
    """Click the toolbar button `name` of the window with a real click.

    The window is maximized first: a narrow composer hides the HTML tools.
    A button whose handler runs a file chooser must not get an AT-SPI
    action call: the chooser then runs inside that call and key events
    deadlock.
    """
    root = window(window_title)
    button = find(root, "button", name)
    if button is None or not is_showing(button):
        do_action(wait_for(lambda: find(root, "button", "Maximize"), "the Maximize button"))
    button = wait_for(lambda: (lambda b: b if b is not None and is_showing(b) else None)(
        find(window(window_title), "button", name)), f"the button {name!r} showing")
    click_at(button)
    say(f"clicked {name!r}")


def pick_file(title, path):
    """Type `path` into the file chooser `title` and accept it."""
    chooser = wait_for(lambda: window(title), f"the {title!r} dialog")
    time.sleep(1)
    type_keys("/")
    location = wait_for(lambda: find(chooser, "text", showing=True), "the location field")
    location.queryEditableText().setTextContents(path)
    wait_for(lambda: text_of(location) == path, f"the location shows {path!r}")
    time.sleep(0.5)
    press(RETURN_KEY)
    wait_for(lambda: window(title) is None, f"the {title!r} dialog closes")
    say(f"picked {path}")


def focus_body(title):
    """Click into the body of the composer, so that typed keys go there."""
    click_at(wait_for(lambda: find(window(title), "document web"), "the body of the composer"))
    time.sleep(0.5)


def send(title):
    menu_item("File/Send", title)
    wait_for(lambda: window(title) is None, "the composer closes", timeout=TRANSFER_SECONDS)
    say(f"sent {title!r}")


def write_file(file_name, size):
    path = os.path.join(FILES, file_name)
    rng = random.Random(file_name)
    with open(path, "wb") as out:
        remaining = size
        while remaining:
            chunk = min(remaining, 1 << 20)
            out.write(rng.randbytes(chunk))
            remaining -= chunk
    return path


def sent_raw(jmap, subject):
    """Return the bytes of alice's Sent copy of `subject`."""
    return jmap.download(one_copy(jmap, subject, "sent")["blobId"])


def share_sent(jmap, case, subject):
    """Save the Sent copy of `subject` for the peer, then tell the peer the subject."""
    raw = sent_raw(jmap, subject)
    with open(os.path.join(FILES, f"{case}.eml"), "wb") as out:
        out.write(raw)
    tell(case, subject)
    return raw


def received(jmap, case, subject, allow_missing=()):
    """Return this side's copy of `subject` after a byte compare with the Sent copy of the peer."""
    raw = jmap.download(one_copy(jmap, subject)["blobId"])
    with open(os.path.join(FILES, f"{case}.eml"), "rb") as source:
        sent = source.read()
    equal, detail = compare(sent, raw, allow_missing)
    if not equal:
        raise ScenarioFailure(f"{case}: the copy of {INSTANCE} differs from the Sent copy: {detail}")
    say(f"server: {case}: {len(raw)} bytes; {detail}")
    return raw


def parts(raw):
    return list(email.message_from_bytes(raw, policy=email.policy.default).walk())


# Alice's side of each case. Each returns the subject that bob waits for.


def alice_html(jmap, peer):
    subject = f"HTML with an inline image {TAG}"
    title = compose(peer, subject)
    menu_item("Format/HTML", title)
    wait_for(lambda: find(window(title), "radio menu item", "HTML").getState().contains(
        pyatspi.STATE_CHECKED), "the composer in HTML mode")
    image = os.path.join(FILES, "inline.png")
    with open(image, "wb") as out:
        out.write(PNG)
    focus_body(title)
    type_keys("Look at this: ")
    click_tool(title, "Image…")
    pick_file("Insert Image", image)
    screenshot("html-composer")
    send(title)
    return subject


def open_by_a_process(path):
    """Return True if a process of this container has `path` open."""
    for fd_dir in glob.glob("/proc/[0-9]*/fd"):
        try:
            links = [os.readlink(os.path.join(fd_dir, fd)) for fd in os.listdir(fd_dir)]
        except OSError:
            continue
        if path in links:
            return True
    return False


def wait_attachment_loaded(path):
    """Wait until the composer has read the file at `path`.

    Evolution 3.56 builds the message before it waits for a loading attachment,
    so a Send during the load sends the message without it.
    """
    quiet = 0
    while quiet < 4:
        time.sleep(0.5)
        quiet = 0 if open_by_a_process(path) else quiet + 1
    say(f"no process has {os.path.basename(path)} open")


def alice_attach(jmap, peer, size_name, size):
    subject = f"Attachment {size_name} {TAG}"
    path = write_file(f"attachment-{size_name}-{TAG}.bin", size)
    title = compose(peer, subject)
    click_tool(title, "Add Attachment…")
    pick_file("Add Attachment", path)
    wait_for(lambda: find(window(title), None, prefix=os.path.basename(path)),
             "the attachment in the composer")
    wait_attachment_loaded(path)
    screenshot(f"attach-{size_name}")
    started = time.time()
    send(title)
    say(f"the composer of {size_name} closed {time.time() - started:.1f} s after Send")
    return subject


def alice_non_ascii(jmap, peer):
    subject = f"Grüße aus Zürich, 日本語の件名 ✓ {TAG}"
    title = compose(f"{BOB_NAME} <{peer}>", subject)
    screenshot("non-ascii-composer")
    send(title)
    return subject


def alice_bcc(jmap, peer, bcc):
    subject = f"Bcc to carol {TAG}"
    title = compose(peer, subject, bcc=bcc)
    screenshot("bcc-composer")
    send(title)
    return subject


def alice_send_later(jmap, peer):
    subject = f"Send later {TAG}"
    title = compose(peer, subject)
    send_later = wait_for(lambda: find(window(title), "menu", "Send Later"), "the Send Later menu")
    wait_for(lambda: send_later.getState().contains(pyatspi.STATE_SENSITIVE),
             "the Send Later menu sensitive")
    # The dialog takes minutes: send at the start of a minute at least 90 s ahead.
    target = (int(time.time()) + 90) // 60 * 60 + 60
    menu_item("File/Send Later/Custom Time…", title)
    dialog = wait_for(lambda: window("Send Later"), "the Send Later dialog")
    field = wait_for(lambda: find(dialog, "text", "Time"), "the time field")
    set_text(field, time.strftime("%H:%M", time.localtime(target)))
    screenshot("send-later-dialog")
    do_action(wait_for(lambda: find(dialog, "button", "Send Later"), "the Send Later button"))
    wait_for(lambda: window("Send Later") is None, "the Send Later dialog closes")
    wait_for(lambda: window(title) is None, "the composer closes", timeout=TRANSFER_SECONDS)
    email_id = one_copy(jmap, subject, "sent")["id"]
    submission = wait_for(
        lambda: next((s for s in jmap.submissions() if s["emailId"] == email_id), None),
        "the submission on the server of alice")
    say(f"server: sendAt {submission.get('sendAt')}, undoStatus {submission.get('undoStatus')}")
    if submission.get("undoStatus") != "pending":
        raise ScenarioFailure(f"the server does not hold the message: {submission}")
    return subject, target


def alice():
    jmap = server()
    peer = wait_peer("address")
    bcc = os.environ.get("GUI_SCENARIO_BCC_ADDRESS") or "carol@" + peer.split("@")[1]
    select_folder(ACCOUNT, "Inbox")

    if wanted("html"):
        share_sent(jmap, "html", alice_html(jmap, peer))
        wait_peer("html-checked", timeout=TRANSFER_SECONDS)

    if wanted("attach"):
        for size_name, size in (("1MB", 1 << 20), ("25MB", 25 << 20)):
            share_sent(jmap, f"attach-{size_name}", alice_attach(jmap, peer, size_name, size))
            wait_peer(f"attach-{size_name}-checked", timeout=TRANSFER_SECONDS * 2)
            os.remove(os.path.join(FILES, f"attachment-{size_name}-{TAG}.bin"))

    if wanted("non-ascii"):
        share_sent(jmap, "non-ascii", alice_non_ascii(jmap, peer))
        wait_peer("non-ascii-checked", timeout=TRANSFER_SECONDS)

    if wanted("thread"):
        subject = f"Thread start {TAG}"
        send(compose(peer, subject))
        share_sent(jmap, "thread", subject)
        reply = wait_peer("thread-replied", timeout=TRANSFER_SECONDS)
        select_folder(ACCOUNT, "Inbox")
        wait_for(lambda: find(message_list(), "table cell", reply), f"{reply!r} in the Inbox",
                 timeout=TRANSFER_SECONDS)
        received(jmap, "thread-replied", reply, allow_missing=EVOLUTION_FIELDS)
        select_message(reply)
        menu_item("Message/Forward")
        forward_title = wait_for(lambda: window(f"Fwd: {reply}") and f"Fwd: {reply}",
                                 "the forward composer")
        set_text_direct(wait_for(lambda: find(window(forward_title), "text", "To:"), "the To field"),
                        peer)
        send(forward_title)
        share_sent(jmap, "thread-forwarded", forward_title)
        wait_peer("thread-checked", timeout=TRANSFER_SECONDS)
        expect_one_thread(jmap, [(subject, "sent"), (reply, "inbox"), (forward_title, "sent")])

    if wanted("bcc"):
        subject = alice_bcc(jmap, peer, bcc)
        sent = share_sent(jmap, "bcc", subject)
        email_id = one_copy(jmap, subject, "sent")["id"]
        submission = wait_for(
            lambda: next((s for s in jmap.submissions() if s["emailId"] == email_id
                          and (s.get("deliveryStatus") or {}).get(bcc, {}).get("delivered")
                          in ("yes", "unknown")), None),
            f"the submission delivered to {bcc}", timeout=TRANSFER_SECONDS)
        rcpts = [r["email"] for r in submission["envelope"]["rcptTo"]]
        status = submission["deliveryStatus"][bcc]
        say(f"server: envelope to {rcpts}; {bcc}: {status.get('delivered')}, "
            f"{status.get('smtpReply')!r}")
        if sorted(rcpts) != sorted([peer, bcc]):
            raise ScenarioFailure(f"the envelope is {rcpts}, not {peer} and {bcc}")
        sent_fields = [f for f in split(sent)[0] if name(f) == "bcc"]
        say(f"alice's Sent copy keeps {len(sent_fields)} Bcc field(s)")
        wait_peer("bcc-checked", timeout=TRANSFER_SECONDS)

    if wanted("send-later"):
        subject, target = alice_send_later(jmap, peer)
        share_sent(jmap, "send-later", subject)
        tell("send-later-at", str(target))
        wait_peer("send-later-checked", timeout=TRANSFER_SECONDS * 2)

    expect_no_errors()
    expect_no_errors("dbus.log")


def expect_one_thread(jmap, messages):
    threads = {one_copy(jmap, subject, role)["threadId"] for subject, role in messages}
    if len(threads) != 1:
        raise ScenarioFailure(f"{INSTANCE}: the thread is split into {len(threads)} threads: "
                              f"{[subject for subject, _ in messages]}")
    say(f"server: the {len(messages)} messages are in one thread on the server of {INSTANCE}")


def bob_sees(subject):
    """Wait until bob's message list shows `subject`, and select it."""
    wait_for(lambda: find(message_list(), "table cell", subject), f"{subject!r} in the Inbox",
             timeout=TRANSFER_SECONDS)
    select_message(subject)
    say(f"bob's message list shows {subject!r}")


def bob():
    jmap = server()
    wait_peer("address")
    select_folder(ACCOUNT, "Inbox")

    if wanted("html"):
        subject = wait_peer("html", timeout=TRANSFER_SECONDS)
        bob_sees(subject)
        screenshot("html-received")
        raw = received(jmap, "html", subject)
        images = [p for p in parts(raw) if p.get_content_type() == "image/png"]
        htmls = [p for p in parts(raw) if p.get_content_type() == "text/html"]
        if len(images) != 1 or images[0].get_content() != PNG:
            raise ScenarioFailure(f"bob's copy has {len(images)} PNG parts, not the one image")
        cid = (images[0]["Content-ID"] or "").strip("<>")
        if not htmls or f"cid:{cid}" not in htmls[0].get_content():
            raise ScenarioFailure(f"the HTML of bob's copy does not refer to cid:{cid}")
        say(f"server: bob's copy has the image as cid:{cid} with the same bytes")
        tell("html-checked")

    if wanted("attach"):
        for size_name in ("1MB", "25MB"):
            subject = wait_peer(f"attach-{size_name}", timeout=TRANSFER_SECONDS * 2)
            bob_sees(subject)
            raw = received(jmap, f"attach-{size_name}", subject)
            found = [p for p in parts(raw) if p.get_filename()]
            if len(found) != 1:
                raise ScenarioFailure(f"bob's copy has {len(found)} attachments")
            data = found[0].get_content()
            path = os.path.join(FILES, found[0].get_filename())
            with open(path, "rb") as source:
                expected = source.read()
            if data != expected:
                raise ScenarioFailure(f"the attachment differs: {len(data)} bytes, "
                                      f"{len(expected)} sent")
            say(f"server: {found[0].get_filename()} has {len(data)} bytes, "
                f"SHA-256 {hashlib.sha256(data).hexdigest()[:16]}, same as the file")
            # The bar's "1 Attachment" text has no accessible name; "Save As" shows for one.
            wait_for(lambda: find(evolution(), "button", "Save As", showing=True),
                     "the attachment bar of the preview with one attachment")
            say("the preview shows the attachment bar with one attachment")
            screenshot(f"attach-{size_name}-received")
            tell(f"attach-{size_name}-checked")

    if wanted("non-ascii"):
        subject = wait_peer("non-ascii", timeout=TRANSFER_SECONDS)
        bob_sees(subject)
        received(jmap, "non-ascii", subject)
        copy = one_copy(jmap, subject)
        names = (copy["from"][0].get("name"), copy["to"][0].get("name"))
        say(f"server: from {names[0]!r}, to {names[1]!r}")
        if names != (ALICE_NAME, BOB_NAME):
            raise ScenarioFailure(f"the names are {names}, not {(ALICE_NAME, BOB_NAME)}")
        wait_for(lambda: find(message_list(), "table cell", prefix=ALICE_NAME),
                 f"{ALICE_NAME!r} in bob's message list")
        say(f"bob's message list shows the sender {ALICE_NAME!r}")
        screenshot("non-ascii-received")
        tell("non-ascii-checked")

    if wanted("thread"):
        subject = wait_peer("thread", timeout=TRANSFER_SECONDS)
        bob_sees(subject)
        received(jmap, "thread", subject)
        menu_item("Message/Reply to Sender")
        reply = f"Re: {subject}"
        wait_for(lambda: window(reply), "the reply composer")
        send(reply)
        share_sent(jmap, "thread-replied", reply)
        forward = wait_peer("thread-forwarded", timeout=TRANSFER_SECONDS)
        bob_sees(forward)
        received(jmap, "thread-forwarded", forward)
        screenshot("thread-received")
        expect_one_thread(jmap, [(subject, "inbox"), (reply, "sent"), (forward, "inbox")])
        tell("thread-checked")

    if wanted("bcc"):
        subject = wait_peer("bcc", timeout=TRANSFER_SECONDS)
        bob_sees(subject)
        raw = received(jmap, "bcc", subject, allow_missing=("bcc",))
        bcc = os.environ.get("GUI_SCENARIO_BCC_ADDRESS") or "carol@" + LIVE_USER.split("@")[1]
        fields = [f for f in split(raw)[0] if name(f) == "bcc"]
        if fields or bcc.encode() in raw:
            raise ScenarioFailure(f"bob's copy shows the Bcc: {fields or bcc}")
        say(f"server: bob's copy has no Bcc field and no {bcc}")
        tell("bcc-checked")

    if wanted("send-later"):
        subject = wait_peer("send-later", timeout=TRANSFER_SECONDS)
        target = int(wait_peer("send-later-at"))
        early = time.time() < target - 5
        while time.time() < target - 5:
            if copies(jmap, subject):
                raise ScenarioFailure(f"bob has {subject!r} {target - time.time():.0f} s early")
            time.sleep(2)
        if early:
            say("server: bob has no copy before the send time")
        one_copy(jmap, subject, timeout=TRANSFER_SECONDS)
        received(jmap, "send-later", subject)
        say(f"server: bob has the copy {time.time() - target:.1f} s after the send time")
        bob_sees(subject)
        tell("send-later-checked")

    expect_no_errors()
    expect_no_errors("dbus.log")


def run():
    os.makedirs(FILES, exist_ok=True)
    answer_passwords()
    tell("address", LIVE_USER)
    if INSTANCE == "alice":
        alice()
    else:
        bob()


main(setup, run, component="mail", instances=("alice", "bob"))
