# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Helpers of the showcase scenarios: demo data, recording and clean screenshots.

ci/showcase/run.sh copies this file next to scenario.py, so a scenario does
"import showcase". The demo data is fictional: a company, people with plant
names, example.com and example.org addresses, and avatars made here.
"""

import base64
import datetime
import email.policy
import json
import os
import re
import signal
import subprocess
import time
import urllib.request
from email.message import EmailMessage

import pyatspi

import scenario
from scenario import (
    ARTIFACTS,
    find,
    Jmap,
    ScenarioFailure,
    say,
    select_folder,
    wait_for,
    write_collection_mail_account,
    write_source,
)

ACCOUNT = "Example Garden Co."
ME = ("Alice Alder", "alice@example.com")
SIEVE_CAPABILITY = "urn:ietf:params:jmap:sieve"
VACATION_CAPABILITY = "urn:ietf:params:jmap:vacationresponse"
# The mock options every showcase scenario uses.
MOCK_ARGS = ("--share", "--max-delayed-send", "86400")
GEOMETRY = os.environ.get("GUI_SCENARIO_GEOMETRY", "1280x800")
DISPLAY = os.environ.get("DISPLAY", ":96")

# name, initials, colour of the avatar, e-mail address, title, phone
PEOPLE = [
    ("Bob Birch", "BB", "#3584e4", "bob@example.com", "Head Gardener", "+1 555 0101"),
    ("Carol Cedar", "CC", "#e5701f", "carol@example.com", "Catalogue Editor", "+1 555 0102"),
    ("Dahlia Dunn", "DD", "#c64600", "dahlia@example.org", "Sales Lead", "+1 555 0103"),
    ("Hugo Heath", "HH", "#26a269", "hugo@example.com", "Greenhouse Technician", "+1 555 0104"),
    ("Iris Ivy", "II", "#9141ac", "iris@example.com", "Bookkeeper", "+1 555 0105"),
    ("Juniper Jones", "JJ", "#1a5fb4", "juniper@example.org", "Supplier Contact", "+1 555 0106"),
    ("Laurel Lane", "LL", "#a51d2d", "laurel@example.com", "Event Planner", "+1 555 0107"),
    ("Maple Moss", "MM", "#865e3c", "maple@example.org", "Delivery Driver", "+1 555 0108"),
    ("Nettle Nash", "NN", "#613583", "nettle@example.com", "Shop Assistant", "+1 555 0109"),
    ("Olive Oak", "OO", "#2190a4", "olive@example.org", "Landscape Designer", "+1 555 0110"),
    ("Poppy Pine", "PP", "#c01c28", "poppy@example.com", "Customer Care", "+1 555 0111"),
    ("Rowan Reed", "RR", "#33a49a", "rowan@example.org", "Apprentice", "+1 555 0112"),
]


def sender(name):
    """Return (name, address) of a person of PEOPLE, found by first name."""
    for person in PEOPLE:
        if person[0].startswith(name):
            return person[0], person[3]
    raise KeyError(name)


# Screenshots and recordings.


def shot(name):
    """Save the screen as NAME.png in the artifacts directory."""
    path = os.path.join(ARTIFACTS, f"{name}.png")
    subprocess.run(["import", "-window", "root", path], check=True)
    say(f"showcase shot {name}.png")
    return path


class Recorder:
    """Record the display to NAME.mp4 in the artifacts directory.

    The pointer shows in the recording. The host step of ci/showcase/run.sh
    converts the file to WebM.
    """

    def __init__(self, name, fps=15):
        self.path = os.path.join(ARTIFACTS, f"{name}.mp4")
        self.fps = fps
        self.process = None
        self.started = 0.0

    def __enter__(self):
        command = [
            "ffmpeg", "-y", "-loglevel", "error", "-f", "x11grab", "-draw_mouse", "1",
            "-framerate", str(self.fps), "-video_size", GEOMETRY, "-i", DISPLAY,
            "-c:v", "libx264", "-preset", "ultrafast", "-qp", "12", "-pix_fmt", "yuv420p",
            self.path,
        ]  # fmt: skip
        self.process = subprocess.Popen(command)
        self.started = time.monotonic()
        time.sleep(0.5)
        return self

    def seconds(self):
        return time.monotonic() - self.started

    def __exit__(self, *_):
        # SIGINT lets ffmpeg write the index, so the file stays playable.
        self.process.send_signal(signal.SIGINT)
        self.process.wait(timeout=30)
        say(f"showcase video {os.path.basename(self.path)}: {self.seconds():.1f}s")


def pause(seconds):
    time.sleep(seconds)


def move_pointer(x, y, steps=18, delay=0.02):
    """Move the pointer to (x, y) in small steps, so a recording shows the path."""
    start_x, start_y = pointer_position()
    for step in range(1, steps + 1):
        fraction = step / steps
        fraction = fraction * fraction * (3 - 2 * fraction)
        pyatspi.Registry.generateMouseEvent(
            int(start_x + (x - start_x) * fraction),
            int(start_y + (y - start_y) * fraction),
            "abs",
        )
        time.sleep(delay)
    set_pointer(x, y)


_pointer = [640, 400]


def pointer_position():
    return tuple(_pointer)


def set_pointer(x, y):
    _pointer[:] = [x, y]


def center(node):
    box = node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    return box.x + box.width // 2, box.y + box.height // 2


def point_and_click(node, button="b1c"):
    """Move the pointer to the centre of `node` and click it."""
    x, y = center(node)
    move_pointer(x, y)
    time.sleep(0.25)
    pyatspi.Registry.generateMouseEvent(x, y, button)


def press(keysym):
    pyatspi.Registry.generateKeyboardEvent(keysym, None, pyatspi.KEY_SYM)


def press_with_control(keysym):
    control = 0xFFE3
    pyatspi.Registry.generateKeyboardEvent(control, None, pyatspi.KEY_PRESS)
    pyatspi.Registry.generateKeyboardEvent(keysym, None, pyatspi.KEY_SYM)
    pyatspi.Registry.generateKeyboardEvent(control, None, pyatspi.KEY_RELEASE)


def type_slowly(text, delay=0.075):
    """Type `text` one key at a time. A newline is the Return key."""
    for character in text:
        press(0xFF0D if character == "\n" else ord(character))
        time.sleep(delay)


# The openbox window manager: no title bars, so the screenshots show Evolution
# alone. A dialog keeps its frame.


def write_openbox_config():
    config = os.path.join(
        os.environ.get("XDG_CONFIG_HOME") or os.path.join(os.environ["HOME"], ".config"), "openbox"
    )
    os.makedirs(config, exist_ok=True)
    with open(os.path.join(config, "rc.xml"), "w", encoding="utf-8") as out:
        out.write(
            """<?xml version="1.0"?>
<openbox_config xmlns="http://openbox.org/3.4/rc">
  <theme>
    <name>Breeze-ob</name>
    <titleLayout>LC</titleLayout>
  </theme>
  <applications>
    <application class="Evolution" role="evolution-shell-*">
      <decor>no</decor>
      <maximized>yes</maximized>
    </application>
    <application type="dialog">
      <size><width>980</width><height>720</height></size>
      <position force="yes"><x>center</x><y>center</y></position>
    </application>
    <application title="Compose Message*">
      <size><width>960</width><height>680</height></size>
      <position force="yes"><x>center</x><y>center</y></position>
    </application>
  </applications>
</openbox_config>
"""
        )


# Demo data.


def now():
    return datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0)


def stamp(moment):
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def upload(server, data, content_type):
    """Upload `data` as a blob (RFC 8620 section 6.1) and return its id."""
    with urllib.request.urlopen(f"{server.url}/.well-known/jmap", timeout=5) as response:
        url = json.load(response)["uploadUrl"].replace("{accountId}", server.account_id)
    request = urllib.request.Request(
        url, data=data, headers={"Content-Type": content_type}, method="POST"
    )
    with urllib.request.urlopen(request, timeout=10) as response:
        return json.load(response)["blobId"]


def build_message(sender_pair, to_pairs, subject, text, html=None, when=None, attachment=None):
    message = EmailMessage(policy=email.policy.SMTP)
    message["From"] = f"{sender_pair[0]} <{sender_pair[1]}>"
    message["To"] = ", ".join(f"{name} <{address}>" for name, address in to_pairs)
    message["Subject"] = subject
    message["Date"] = email.utils.format_datetime(when or now())
    message["Message-ID"] = email.utils.make_msgid(domain="example.com")
    message.set_content(text)
    # The mock builds the preview from the raw body. A preamble keeps the MIME boundary out of it.
    message.preamble = " ".join(text.split())[:200]
    if html:
        message.add_alternative(html, subtype="html")
    if attachment:
        name, data, kind = attachment
        main, _, sub = kind.partition("/")
        message.add_attachment(data, maintype=main, subtype=sub, filename=name)
    return message.as_bytes()


def import_messages(server, mailbox_id, messages):
    """Import `messages`, a list of (raw bytes, received at, keywords), into a mailbox."""
    emails = {}
    for index, (raw, received, keywords) in enumerate(messages):
        emails[f"m{index}"] = {
            "blobId": upload(server, raw, "message/rfc822"),
            "mailboxIds": {mailbox_id: True},
            "keywords": {name: True for name in keywords},
            "receivedAt": stamp(received),
        }
    result = server.call("Email/import", {"emails": emails})
    if result.get("notCreated"):
        raise ScenarioFailure(f"Email/import refused: {result['notCreated']}")


def clear_account(server):
    """Remove the seeded messages and the unshared mailboxes of the mock."""
    ids = server.call("Email/query", {})["ids"]
    if ids:
        server.call("Email/set", {"destroy": ids})


HTML_PLAN = """<html><body style="font-family: sans-serif">
<p>Hi Alice,</p>
<p>here is the plan for the spring season. Please check the dates and tell me
what is missing.</p>
<ul>
<li><b>Week 10:</b> sow tomatoes, peppers and basil in Greenhouse 2</li>
<li><b>Week 12:</b> catalogue goes to print</li>
<li><b>Week 14:</b> open day with the rose pruning workshop</li>
</ul>
<p>The heating schedule for Greenhouse 2 is in the shared folder
<i>Greenhouse Rota</i>.</p>
<p>Thanks,<br>Bob</p>
</body></html>"""

PLAN_TEXT = (
    "Hi Alice,\n\nhere is the plan for the spring season.\n\n"
    "Week 10: sow tomatoes, peppers and basil in Greenhouse 2\n"
    "Week 12: catalogue goes to print\n"
    "Week 14: open day with the rose pruning workshop\n\nThanks,\nBob\n"
)


def seed_mail(server, shared=True):
    clear_account(server)
    inbox = server.mailbox_id("inbox")
    for name in ("Archive", "Invoices", "Projects"):
        server.create_mailbox(name)
    projects = server.mailboxes()["Projects"]["id"]
    for child in ("Spring Catalogue", "Greenhouse Upgrade"):
        server.call("Mailbox/set", {"create": {"c": {"name": child, "parentId": projects}}})

    me = [ME]
    start = now()

    def ago(hours):
        return start - datetime.timedelta(hours=hours)

    def seen(*keywords):
        return ("$seen", *keywords)

    pdf = b"%PDF-1.4\n% Example Garden Co. spring catalogue proof\n"
    rows = [
        (
            build_message(sender("Carol"), me, "Spring catalogue: final proofs attached",
                          "Hi Alice,\n\nthe final proofs are attached. Please send me your "
                          "changes by Thursday.\n\nCarol\n", when=ago(1),
                          attachment=("catalogue-proofs.pdf", pdf, "application/pdf")),
            ago(1), (),
        ),
        (
            build_message(sender("Bob"), me, "Plan for the spring season", PLAN_TEXT,
                          html=HTML_PLAN, when=ago(3)),
            ago(3), (),
        ),
        (
            build_message(sender("Juniper"), me, "Invoice 2026-1142 from Elm Street Nursery",
                          "Dear Alice,\n\nplease find the invoice for the March seed order. "
                          "The payment term is 30 days.\n\nJuniper Jones\n", when=ago(5)),
            ago(5), (),
        ),
        (
            build_message(sender("Dahlia"), me, "Team lunch on Friday?",
                          "Shall we go to the market hall for lunch on Friday?\n\nDahlia\n",
                          when=ago(8)),
            ago(8), seen(),
        ),
        (
            build_message(sender("Maple"), me, "Delivery window: Tuesday 8 to 10",
                          "The pallets arrive on Tuesday between 8 and 10 o'clock.\n\nMaple\n",
                          when=ago(20)),
            ago(20), seen(),
        ),
        (
            build_message(sender("Iris"), me, "Quarterly numbers are ready",
                          "The numbers for the last quarter are in the shared sheet.\n\nIris\n",
                          when=ago(27)),
            ago(27), seen("$flagged"),
        ),
        (
            build_message(sender("Laurel"), me, "Rose pruning workshop: sign-up list",
                          "Twelve people have signed up so far. We have room for eight more.\n\n"
                          "Laurel\n", when=ago(30)),
            ago(30), seen(),
        ),
        (
            build_message(sender("Hugo"), me, "Greenhouse 2: new heating controller",
                          "The new controller is installed and works. I set the night "
                          "temperature to 12 degrees.\n\nHugo\n", when=ago(50)),
            ago(50), seen(),
        ),
        (
            build_message(sender("Olive"), me, "Garden design for the north bed",
                          "I made two sketches for the north bed. Which one do you like?\n\n"
                          "Olive\n", when=ago(72)),
            ago(72), seen(),
        ),
        (
            build_message(sender("Poppy"), me, "Customer question about winter pansies",
                          "A customer asks if the winter pansies are in stock again.\n\nPoppy\n",
                          when=ago(96)),
            ago(96), seen(),
        ),
    ]
    import_messages(server, inbox, rows)
    sent = server.mailbox_id("sent")
    import_messages(
        server,
        sent,
        [
            (
                build_message(ME, [sender("Bob")], "Re: Plan for the spring season",
                              "Thanks Bob, the dates look good to me.\n\nAlice\n", when=ago(2)),
                ago(2), seen(),
            )
        ],
    )
    if shared:
        seed_shared(server)


def seed_shared(server):
    """Give the shared account of --share the names of a real team."""
    shared = Jmap(account_id="A2")
    ids = shared.call("Email/query", {})["ids"]
    if ids:
        shared.call("Email/set", {"destroy": ids})
    boxes = shared.mailboxes()
    renames = {"Shared Read Only": "Supplier Invoices", "Shared Read Write": "Greenhouse Rota"}
    for old, new in renames.items():
        shared.call("Mailbox/set", {"update": {boxes[old]["id"]: {"name": new}}})
    shared.call("Mailbox/set", {"destroy": [boxes["Private"]["id"]]})
    for kind, new_name in (("AddressBook", "Garden Team Contacts"), ("Calendar", "Garden Team")):
        by_name = {name: ident for ident, name in shared.names(kind).items()}
        shared.call(f"{kind}/set", {"destroy": [by_name["Private"]]})
        shared.call(f"{kind}/set", {"update": {by_name["Shared"]: {"name": new_name}}})
    events = shared.call("CalendarEvent/query", {})["ids"]
    if events:
        shared.call("CalendarEvent/set", {"destroy": events})
    boxes = shared.mailboxes()
    owner = ("Dahlia Dunn", "dahlia@example.org")
    start = now()
    import_messages(
        shared,
        boxes["Greenhouse Rota"]["id"],
        [
            (
                build_message(owner, [ME], "Greenhouse 2: watering rota for March",
                              "Bob: Monday and Tuesday\nHugo: Wednesday and Thursday\n"
                              "Rowan: Friday\n", when=start - datetime.timedelta(hours=6)),
                start - datetime.timedelta(hours=6), ("$seen",),
            ),
            (
                build_message(owner, [ME], "Greenhouse 1: heating test on Monday",
                              "We test the new controller on Monday morning.\n",
                              when=start - datetime.timedelta(hours=30)),
                start - datetime.timedelta(hours=30), (),
            ),
        ],
    )
    import_messages(
        shared,
        boxes["Supplier Invoices"]["id"],
        [
            (
                build_message(owner, [ME], "Invoice 2026-1098 from Green Thumb Tools",
                              "The invoice for the new shears is in the folder.\n",
                              when=start - datetime.timedelta(hours=40)),
                start - datetime.timedelta(hours=40), ("$seen",),
            )
        ],
    )


def avatar(initials, colour, path):
    """Make a round avatar of `initials` with ImageMagick."""
    subprocess.run(
        [
            "convert", "-size", "160x160", "xc:none", "-fill", colour,
            "-draw", "circle 80,80 80,2", "-gravity", "center",
            "-font", "DejaVu-Sans-Bold", "-pointsize", "64", "-fill", "white",
            "-annotate", "0", initials, path,
        ],
        check=True,
    )  # fmt: skip


def seed_contacts(server, workdir):
    books = server.names("AddressBook")
    book = next(iter(books))
    for name, initials, colour, address, title, phone in PEOPLE:
        path = os.path.join(workdir, f"{initials}.png")
        avatar(initials, colour, path)
        with open(path, "rb") as image:
            uri = "data:image/png;base64," + base64.b64encode(image.read()).decode()
        given, _, family = name.partition(" ")
        server.create(
            "ContactCard",
            {
                "@type": "Card",
                "version": "1.0",
                "uid": f"showcase-{initials.lower()}",
                "addressBookIds": {book: True},
                "name": {"full": name, "components": [
                    {"kind": "given", "value": given},
                    {"kind": "surname", "value": family},
                ]},
                "emails": {"e1": {"@type": "EmailAddress", "address": address}},
                "phones": {"p1": {"@type": "Phone", "number": phone}},
                "organizations": {"o1": {"@type": "Organization", "name": "Example Garden Co."}},
                "titles": {"t1": {"@type": "Title", "name": title}},
                "media": {
                    "p1": {"@type": "Media", "kind": "photo", "uri": uri, "mediaType": "image/png"}
                },
            },
        )  # fmt: skip


def week_start():
    today = datetime.date.today()
    return today - datetime.timedelta(days=today.weekday())


def seed_calendar(server):
    calendar = next(iter(server.names("Calendar")))
    monday = week_start()
    weekdays = [{"@type": "NDay", "day": day} for day in ("mo", "tu", "we", "th", "fr")]

    def event(uid, title, day, time_of_day, duration, rule=None, location=None):
        date = monday + datetime.timedelta(days=day)
        item = {
            "@type": "Event",
            "version": "2.0",
            "uid": f"showcase-{uid}",
            "calendarIds": {calendar: True},
            "title": title,
            "start": f"{date.isoformat()}T{time_of_day}",
            "timeZone": "Etc/UTC",
            "duration": duration,
        }
        if rule:
            item["recurrenceRule"] = {"@type": "RecurrenceRule", **rule}
        if location:
            item["locations"] = {"l1": {"@type": "Location", "name": location}}
        return item

    events = [
        event("standup", "Team stand-up", 0, "09:15:00", "PT30M",
              {"frequency": "weekly", "byDay": weekdays}, "Potting shed"),
        event("planning", "Planning meeting", 0, "13:00:00", "PT90M", None, "Office"),
        event("seed-order", "Seed order cut-off", 1, "14:00:00", "PT1H"),
        event("supplier", "Call with Elm Street Nursery", 2, "11:00:00", "PT45M"),
        event("catalogue", "Spring catalogue review", 2, "15:00:00", "PT90M", None, "Office"),
        event("inspection", "Greenhouse inspection", 3, "10:30:00", "PT2H",
              {"frequency": "weekly"}, "Greenhouse 2"),
        event("delivery", "Plant delivery", 3, "14:00:00", "PT1H", None, "Loading bay"),
        event("lunch", "Team lunch", 4, "12:30:00", "PT1H", None, "Market hall"),
        event("workshop", "Rose pruning workshop", 5, "10:00:00", "PT3H",
              {"frequency": "monthly"}, "Rose garden"),
    ]
    for item in events:
        server.create("CalendarEvent", item)


def seed_vacation(server):
    start = now()
    patch = {
        "isEnabled": True,
        "fromDate": stamp(start - datetime.timedelta(days=1)),
        "toDate": stamp(start + datetime.timedelta(days=6)),
        "subject": "Out of office until next week",
        "textBody": (
            "Thank you for your message. I am away from the garden and read my "
            "mail again next week. For urgent questions, please write to "
            "bob@example.com."
        ),
    }
    server.call("VacationResponse/set", {"update": {"singleton": patch}},
                extra_using=(VACATION_CAPABILITY,))  # fmt: skip


SIEVE_TEXT = """require ["fileinto", "imap4flags", "vacation"];

# Supplier invoices go to their own folder
if header :contains "subject" "invoice" {
    fileinto "Invoices";
    addflag "\\\\Seen";
}

# Keep the newsletters out of the inbox
if header :contains "list-id" "newsletter.example.org" {
    fileinto "Archive";
    stop;
}
"""


def seed_sieve(server):
    blob = upload(server, SIEVE_TEXT.encode(), "application/sieve")
    created = server.call(
        "SieveScript/set",
        {"create": {"s": {"name": "garden-rules", "blobId": blob}}},
        extra_using=(SIEVE_CAPABILITY,),
    )
    script = created["created"]["s"]["id"]
    server.call(
        "SieveScript/set",
        {"onSuccessActivateScript": script},
        extra_using=(SIEVE_CAPABILITY,),
    )


def write_account():
    """Write the account: mail, contacts and calendars in one collection."""
    write_collection_mail_account(ACCOUNT, identity=ME)
    path = os.path.join(scenario.SOURCES, "collection-mail.source")
    with open(path, encoding="utf-8") as source:
        text = source.read()
    text = text.replace("ContactsEnabled=false", "ContactsEnabled=true")
    text = text.replace("CalendarEnabled=false", "CalendarEnabled=true")
    with open(path, "w", encoding="utf-8") as out:
        out.write(text)


def setup_demo(workdir=None, shared=True):
    """The setup step of every showcase scenario: sources and server state."""
    write_openbox_config()
    write_account()
    server = Jmap()
    seed_mail(server, shared)
    seed_contacts(server, workdir or os.environ.get("TMPDIR", "/tmp"))
    seed_calendar(server)
    seed_vacation(server)
    seed_sieve(server)
    say("setup: the demo account is seeded")


def quiet_ui(vertical=False):
    """Set the window layout of a clean screenshot: no To Do bar, a wide folder tree."""
    settings = [
        ("org.gnome.evolution.mail", "show-startup-wizard", "false"),
        ("org.gnome.evolution.mail", "show-to-do-bar", "false"),
        ("org.gnome.evolution.mail", "show-sender-photo", "true"),
        ("org.gnome.evolution.mail", "layout", "1" if vertical else "0"),
        ("org.gnome.evolution.shell", "folder-bar-width", "270"),
    ]
    if not vertical:
        settings.append(("org.gnome.evolution.mail", "paned-size", "280"))
    for schema, key, value in settings:
        subprocess.run(["gsettings", "set", schema, key, value], check=False)


def collapse(account):
    """Collapse the tree of `account` ("On This Computer") in the folder tree."""
    cell = wait_for(
        lambda: find(scenario.folder_tree(), "table cell", account), f"{account!r} in the tree"
    )
    if cell.getState().contains(pyatspi.STATE_EXPANDED):
        scenario.do_action(cell, "expand or contract")


INBOX = [
    "Customer question about winter pansies",
    "Garden design for the north bed",
    "Greenhouse 2: new heating controller",
    "Rose pruning workshop: sign-up list",
    "Quarterly numbers are ready",
    "Delivery window: Tuesday 8 to 10",
    "Team lunch on Friday?",
    "Invoice 2026-1142 from Elm Street Nursery",
    "Plan for the spring season",
    "Spring catalogue: final proofs attached",
]


def click_message(row):
    """Click row `row`, counted from the top, of the wide message list.

    The wide view keeps its rows out of the accessibility tree by name, so
    this clicks the position. A row is 48 pixels high.
    """
    move_pointer(520, 179 + 48 * row)
    time.sleep(0.2)
    pyatspi.Registry.generateMouseEvent(520, 179 + 48 * row, "b1c")
    time.sleep(0.5)


def unread_count(folder="Inbox"):
    """Return the unread count in the folder tree cell of `folder`."""
    cell = scenario.folder_cell(ACCOUNT, folder)
    if cell is None:
        return None
    match = re.search(r"\((\d+)\)", cell.name)
    return int(match.group(1)) if match else 0


def open_inbox(vertical=False):
    quiet_ui(vertical)
    select_folder(ACCOUNT, "Inbox")
    collapse("On This Computer")
    if vertical:
        scenario.menu_item("View/Current View/For Wide View")
    wait_for(lambda: scenario.message_list(), "the message list")


# The account editor.

EDITOR = "Account Editor"
MENU_KEY = 0xFF67


def open_account_page(page):
    """Open the account editor of the demo account on `page` and return the editor."""
    select_folder(ACCOUNT, "Inbox")
    cell = wait_for(
        lambda: find(scenario.folder_tree(), "table cell", ACCOUNT), f"{ACCOUNT!r} in the tree"
    )
    cell.queryComponent().grabFocus()
    press(MENU_KEY)
    entry = wait_for(
        lambda: find(scenario.evolution(), "menu item", "Properties", showing=True),
        "the Properties item of the account menu",
    )
    scenario.do_action(entry)
    editor = wait_for(lambda: scenario.window(EDITOR), "the account editor")
    radio = wait_for(lambda: find(editor, "radio button", page), f"the {page!r} sidebar entry")
    scenario.do_action(radio)
    return editor


def close_editor(editor, button="Cancel"):
    target = wait_for(
        lambda: find(editor, "push button", button, showing=True), f"the {button!r} button"
    )
    scenario.do_action(target)
    wait_for(lambda: scenario.window(EDITOR) is None, "the account editor closes")


def settle_first_run(seconds=10):
    """Dismiss the first-run dialogs of a view that starts with no mail folder."""
    for _ in range(seconds):
        scenario.dismiss_first_run_dialogs()
        time.sleep(1)
