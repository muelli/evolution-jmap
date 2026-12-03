# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: GPL-3.0-or-later
"""Scenario: an upgrade from a released package to this build, and back.

Users install a new version over a profile that an older version made. The
new version must read the data on disk that the old version wrote: the
folder state files, the folder summaries, the folder options, the sources
and their colours, and the offline copies.

ci/gui-scenario/run.sh gets the released package from the APT repository
(GUI_SCENARIO_OLD_VERSION, default 0.8.0) and gives its path in
GUI_SCENARIO_OLD_DEB. The container runs as root, so this scenario can
install packages. The scenario does these steps:

1. Old version. Install the released package. Open a message in three
   folders, and give the folder Receipts the offline option. Open the
   address book and the calendar. After each quit, stop the services of
   evolution-data-server, so that no process keeps the old modules.
2. Give the calendar "Personal" a local colour in its source file. Evolution
   writes the same key when the user picks a colour.
3. New version. Install the components of this build. Start offline: the
   three messages open from the cache of the old version. Go online. Check
   that no folder lists its messages again, that the address books and
   calendars and their colours did not change, that the folder option stays
   if the old version kept it, and that no log has a warning or an error of
   evolution-jmap. Flag a message while offline, and quit while offline.
4. Old version again. Install the released package. Start: Evolution starts
   and shows the messages. Go online: the flag of step 3 reaches the server.
   A cache rebuild is fine; a lost local change is not.

The account has no password, so this does not check the password store.
"""

import configparser
import glob
import hashlib
import json
import os
import re
import subprocess
import time

from scenario import (
    ARTIFACTS,
    SOURCES,
    Jmap,
    ScenarioFailure,
    descendants,
    do_action,
    evolution,
    evolution_log,
    evolution_pids,
    find,
    folder_cell,
    main,
    menu_item,
    message_is_flagged,
    pyatspi,
    right_click,
    say,
    screenshot,
    select_folder,
    select_message,
    text_of,
    wait_find,
    wait_for,
    window,
    write_collection_mail_account,
)

ACCOUNT = "JMAP scenario mail"
OLD_DEB = os.environ.get("GUI_SCENARIO_OLD_DEB", "")
STAGE = "/stage"
PACKAGE = "evolution-jmap"
# One module of each install. Its hash tells which build is on disk.
PROBE = "/usr/lib/evolution-data-server/camel-providers/libcameljmap.so"
# The processes of evolution-data-server that load our modules. D-Bus starts
# them again with the modules on disk at the next call.
SERVICES = {
    "evolution-source-registry",
    "evolution-addressbook-factory",
    "evolution-addressbook-factory-subprocess",
    "evolution-calendar-factory",
    "evolution-calendar-factory-subprocess",
    "evolution-alarm-notify",
}
FOLDERS = {
    "Inbox": ("M1", "Welcome back", "The Inbox body."),
    "Projects": ("M4", "Project plan", "The plan body."),
    "Receipts": ("M5", "Receipt 1", "The first receipt body."),
}
FLAG_SUBJECT = "Project plan"
FOLDER_OPTION = "Copy folder content locally for offline operation"
FOLDER_PROPERTIES = "Folder Properties"
CONTACT = "Ursula Upgrade"
EVENT = "Upgrade review"
TEAM_COLOUR = "#2e8b57"
LOCAL_COLOUR = "#aa3377"
SEED_PATH = os.path.join(ARTIFACTS, "upgrade-downgrade-seed.json")
LISTING = re.compile(r'listing messages in mailbox mailbox_id="(\w+)"')
EMAIL_GET = re.compile(r'sending JMAP method call.*method="Email/get"')
HUNG_QUITS = []
OLD_KEEPS_OPTION = []
PHASE = ["old"]
OUR_WARNINGS = re.compile(r"^.* (WARN|ERROR) jmap_.*$", re.MULTILINE)


def write_seed():
    """Write the `--seed` JSON: three folders with messages."""

    def email(mailbox, subject, body, day):
        return {
            "mailboxId": mailbox,
            "from": {"name": "Bob", "email": "bob@example.com"},
            "to": [{"name": "Alice", "email": "alice@example.com"}],
            "subject": subject,
            "textBody": body,
            "receivedAt": f"2026-08-{day:02}T10:00:00Z",
        }

    emails = [email(m, s, b, n + 1) for n, (m, s, b) in enumerate(FOLDERS.values())]
    emails.append(email("M5", "Receipt 2", "The second receipt body.", 10))
    for n in range(20):
        emails.append(email("M1", f"Inbox filler {n:02}", f"Filler {n}.", 11 + n % 18))
    seed = {
        "accounts": [
            {
                "id": "A1",
                "name": "alice@example.com",
                "mailboxes": [
                    {"id": "M1", "name": "Inbox", "role": "inbox"},
                    {"id": "M2", "name": "Sent", "role": "sent"},
                    {"id": "M3", "name": "Drafts", "role": "drafts"},
                    {"id": "M4", "name": "Projects"},
                    {"id": "M5", "name": "Receipts"},
                ],
                "emails": emails,
            }
        ]
    }
    os.makedirs(ARTIFACTS, exist_ok=True)
    with open(SEED_PATH, "w", encoding="utf-8") as out:
        json.dump(seed, out)
    return SEED_PATH


# Installs.


def sha256(path):
    with open(path, "rb") as data:
        return hashlib.sha256(data.read()).hexdigest()


def run_root(*command):
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    with open(os.path.join(ARTIFACTS, "install.log"), "a", encoding="utf-8") as log:
        log.write(f"$ {' '.join(command)}\n{result.stdout}{result.stderr}")
    if result.returncode != 0:
        raise ScenarioFailure(f"{' '.join(command)} failed: {result.stderr.strip()[-500:]}")
    return result.stdout


def install_old():
    """Install the released package over the files of this build."""
    if not OLD_DEB or not os.path.exists(OLD_DEB):
        raise ScenarioFailure("no released package: run this through ci/gui-scenario/run.sh")
    run_root("dpkg", "-i", OLD_DEB)
    version = run_root("dpkg-query", "-W", "-f", "${Version}", PACKAGE)
    if sha256(PROBE) == sha256(STAGE + PROBE):
        raise ScenarioFailure(f"{PROBE} is still the one of this build")
    say(f"install: {PACKAGE} {version} from {os.path.basename(OLD_DEB)}")


def install_new():
    """Remove the package and install the components of this build."""
    run_root("dpkg", "-r", PACKAGE)
    run_root("cp", "-a", "--no-preserve=ownership,mode", f"{STAGE}/.", "/")
    if sha256(PROBE) != sha256(STAGE + PROBE):
        raise ScenarioFailure(f"{PROBE} is not the one of this build")
    say("install: the components of this build")


# Processes.


def service_pids():
    pids = []
    for entry in os.listdir("/proc"):
        try:
            with open(f"/proc/{entry}/cmdline", "rb") as cmdline:
                program = cmdline.read().split(b"\0", 1)[0].decode()
        except (OSError, ValueError):
            continue
        if os.path.basename(program) in SERVICES:
            pids.append(int(entry))
    return pids


STARTED = []


def running_evolution():
    """Return the ids of the Evolution processes that are not zombies.

    This process starts Evolution after the first quit, so it also reaps it.
    """
    for process in STARTED:
        process.poll()
    alive = []
    for pid in evolution_pids():
        try:
            with open(f"/proc/{pid}/stat", encoding="utf-8") as stat:
                if stat.read().rsplit(")", 1)[1].split()[0] == "Z":
                    continue
        except OSError:
            continue
        alive.append(pid)
    return alive


def quit_all():
    """Quit Evolution and stop the services that hold our modules."""
    # A quit during the first connect can hang; let the start settle first.
    time.sleep(5)
    menu_item("File/Quit")
    try:
        wait_for(lambda: not running_evolution(), "the Evolution process to exit", timeout=45)
    except ScenarioFailure:
        HUNG_QUITS.append(PHASE[0])
        say(f"NOTE: {PHASE[0]}: Evolution did not exit 45 s after File/Quit; killed")
        for pid in running_evolution():
            os.kill(pid, 9)
        wait_for(lambda: not running_evolution(), "the killed Evolution process to exit")
    for pid in service_pids():
        try:
            os.kill(pid, 15)
        except ProcessLookupError:
            pass
    wait_for(lambda: not service_pids(), "the services of evolution-data-server to exit")
    say("quit: Evolution and the services stopped")


def start(component="mail", online=True):
    flag = "--force-online" if online else "--offline"
    with open(os.path.join(ARTIFACTS, "evolution.log"), "a", encoding="utf-8") as log:
        STARTED.append(
            subprocess.Popen(["evolution", "-c", component, flag], stdout=log, stderr=log)
        )
    wait_for(lambda: evolution() is not None, f"Evolution started ({component})", timeout=90)
    say(f"evolution: started, {component}, {'online' if online else 'offline'}")


def log_mark():
    return len(evolution_log()), len(evolution_log("dbus.log"))


def logs_since(mark):
    return evolution_log()[mark[0] :], evolution_log("dbus.log")[mark[1] :]


# Mail view.


def shows_text(needle):
    for node in descendants(evolution()):
        try:
            if needle in text_of(node):
                return True
        except Exception:  # noqa: BLE001
            continue
    return False


def open_message(folder, subject, body):
    select_folder(ACCOUNT, folder)
    select_message(subject)
    wait_for(lambda: shows_text(body), f"the body of {subject!r} in the preview")
    say(f"opened {subject!r} in {folder!r}")


def option_box(folder):
    cell = wait_for(lambda: folder_cell(ACCOUNT, folder), f"folder {folder!r}")
    right_click(cell)
    entry = wait_for(
        lambda: find(evolution(), "menu item", prefix="Properties", showing=True),
        f"the Properties item of the {folder!r} menu",
    )
    do_action(entry)
    dialog = wait_for(lambda: window(FOLDER_PROPERTIES), f"the Properties of {folder!r}")
    box = wait_for(lambda: find(dialog, "check box", FOLDER_OPTION, showing=True), "the folder option")
    return dialog, box


def close_properties(dialog):
    do_action(wait_for(lambda: find(dialog, "push button", "Close", showing=True), "Close"))
    wait_for(lambda: window(FOLDER_PROPERTIES) is None, "the folder Properties close")


def is_ticked(box):
    state = box.getState()
    return state.contains(pyatspi.STATE_CHECKED) and not state.contains(pyatspi.STATE_INDETERMINATE)


# Sources.


def source_files():
    """Return the source files. The registry can keep the children of a
    collection in the cache directory, because it can make them again."""
    cache = os.environ.get("XDG_CACHE_HOME", "")
    paths = glob.glob(os.path.join(SOURCES, "*.source"))
    if cache:
        paths += glob.glob(os.path.join(cache, "evolution", "sources", "**", "*.source"), recursive=True)
    return sorted(paths)


def child_sources():
    """Return {path: (kind, name, colour)} of the address books and calendars."""
    found = {}
    for path in source_files():
        parser = configparser.ConfigParser(interpolation=None, strict=False)
        parser.optionxform = str
        try:
            parser.read(path, encoding="utf-8")
        except configparser.Error:
            continue
        for kind in ("Address Book", "Calendar"):
            if parser.has_section(kind) and parser.get(kind, "BackendName", fallback="") == "jmap":
                name = parser.get("Data Source", "DisplayName", fallback="")
                colour = parser.get(kind, "Color", fallback="")
                found[path] = (kind, name, colour)
    return found


def set_local_colour(name, colour):
    for path, (kind, shown, _) in child_sources().items():
        if kind == "Calendar" and shown == name:
            with open(path, encoding="utf-8") as source:
                text = source.read()
            if re.search(r"^Color=", text, re.MULTILINE):
                text = re.sub(r"^Color=.*$", f"Color={colour}", text, flags=re.MULTILINE)
            else:
                text = text.replace("[Calendar]\n", f"[Calendar]\nColor={colour}\n", 1)
            with open(path, "w", encoding="utf-8") as source:
                source.write(text)
            say(f"sources: calendar {name!r} has the local colour {colour}")
            return
    raise ScenarioFailure(f"no source file for the calendar {name!r} in {source_files()}")


def show_contact_and_event():
    """Open the address book and the calendar, so their backends load."""
    quit_all()
    start("contacts")

    def account_book():
        cells = [
            cell
            for cell in descendants(evolution(), "table cell")
            if cell.name == "Personal" and cell.getState().contains(pyatspi.STATE_SHOWING)
        ]
        return cells[-1] if len(cells) > 1 else None

    wait_for(account_book, "the address book of the account").queryComponent().grabFocus()
    wait_find("label", CONTACT, showing=True, timeout=90)
    say(f"contacts: {CONTACT!r} shows")
    quit_all()
    start("calendar")
    wait_find("Calendar Event", prefix=f"Calendar Event: Summary is {EVENT}", showing=True, timeout=90)
    say(f"calendar: {EVENT!r} shows")


# Steps.


def setup():
    install_old()
    write_collection_mail_account(ACCOUNT)
    path = os.path.join(SOURCES, "collection-mail.source")
    with open(path, encoding="utf-8") as source:
        text = source.read()
    text = text.replace("ContactsEnabled=false", "ContactsEnabled=true")
    text = text.replace("CalendarEnabled=false", "CalendarEnabled=true")
    with open(path, "w", encoding="utf-8") as source:
        source.write(text)
    server = Jmap()
    book = server.create("AddressBook", {"name": "Personal", "isDefault": True})
    personal = server.create("Calendar", {"name": "Personal", "isDefault": True})
    server.create("Calendar", {"name": "Team", "color": TEAM_COLOUR})
    server.create(
        "ContactCard",
        {
            "@type": "Card",
            "version": "1.0",
            "uid": "upgrade-contact",
            "addressBookIds": {book: True},
            "name": {"full": CONTACT},
        },
    )
    server.create(
        "CalendarEvent",
        {
            "@type": "Event",
            "version": "2.0",
            "uid": "upgrade-event",
            "calendarIds": {personal: True},
            "title": EVENT,
            "start": time.strftime("%Y-%m-%dT12:00:00", time.gmtime()),
            "timeZone": "Etc/UTC",
            "duration": "PT1H",
        },
    )
    say("setup: collection account with mail, contacts and calendars")


def old_version_makes_the_profile():
    for folder, (_, subject, body) in FOLDERS.items():
        open_message(folder, subject, body)
    dialog, box = option_box("Receipts")
    for _ in range(3):
        if is_ticked(box):
            break
        do_action(box)
    wait_for(lambda: is_ticked(box), "the folder option is ticked")
    close_properties(dialog)
    select_folder(ACCOUNT, "Inbox")
    dialog, box = option_box("Receipts")
    OLD_KEEPS_OPTION.append(is_ticked(box))
    close_properties(dialog)
    say(f"old: the folder option of Receipts stays after a close: {OLD_KEEPS_OPTION[0]}")
    menu_item("File/Work Offline")
    # 0.8.0 does not ask this question for a folder that is not open.
    question = None
    try:
        question = wait_for(
            lambda: find(evolution(), "push button", "Synchronize", showing=True),
            "the question 'Synchronize folders locally for offline usage?'",
            timeout=10,
        )
    except ScenarioFailure:
        say("old: no question to synchronize")
    if question is not None:
        do_action(question)
        say("old: answered Synchronize")
        time.sleep(10)
    menu_item("File/Work Online")
    screenshot("01-old-mail")
    show_contact_and_event()
    screenshot("02-old-calendar")
    quit_all()


def new_version_reads_the_profile(sources_before):
    install_new()
    PHASE[0] = "new"
    mark = log_mark()
    start("mail", online=False)
    for folder, (_, subject, body) in FOLDERS.items():
        open_message(folder, subject, body)
    say("new: the messages that the old version showed open offline")
    menu_item("File/Work Online")
    for folder, (_, subject, body) in FOLDERS.items():
        open_message(folder, subject, body)
    dialog, box = option_box("Receipts")
    ticked = is_ticked(box)
    close_properties(dialog)
    if ticked:
        say("new: the folder option of Receipts stays")
    elif OLD_KEEPS_OPTION[0]:
        raise ScenarioFailure("the folder option of Receipts is lost")
    else:
        say("new: no folder option, because the old version did not keep it")
    screenshot("03-new-mail")

    show_contact_and_event()
    screenshot("04-new-calendar")
    sources_after = child_sources()
    say(f"sources after the upgrade: {sources_after}")
    if sources_after != sources_before:
        raise ScenarioFailure(
            f"the sources changed in the upgrade:\nbefore {sources_before}\nafter  {sources_after}"
        )
    say("new: the same address books and calendars, with the same colours")

    mail_log, service_log = logs_since(mark)
    listed = sorted(set(LISTING.findall(mail_log)))
    gets = len(EMAIL_GET.findall(mail_log))
    say(f"new: Email/get calls {gets}, full listings of {listed}")
    opened = {mailbox for mailbox, _, _ in FOLDERS.values()}
    if opened & set(listed):
        raise ScenarioFailure(f"the new version listed again the folders {sorted(opened & set(listed))}")
    lines = [m.group(0) for m in OUR_WARNINGS.finditer(mail_log + service_log)]
    if lines:
        raise ScenarioFailure("the new version logs warnings or errors:\n" + "\n".join(lines[:8]))
    say("new: no warning or error of evolution-jmap")

    # A local change that only the offline queue holds.
    quit_all()
    start("mail", online=False)
    select_folder(ACCOUNT, "Projects")
    select_message(FLAG_SUBJECT)
    menu_item("Message/Mark As/Important")
    wait_for(lambda: message_is_flagged(FLAG_SUBJECT), f"{FLAG_SUBJECT!r} flagged in the list")
    time.sleep(3)
    if "$flagged" in Jmap().keywords_of(FLAG_SUBJECT):
        raise ScenarioFailure("the flag reached the server while offline")
    say(f"new: {FLAG_SUBJECT!r} flagged offline, not yet on the server")
    quit_all()


def old_version_again():
    install_old()
    PHASE[0] = "old again"
    mark = log_mark()
    start("mail", online=False)
    select_folder(ACCOUNT, "Inbox")
    select_message(FOLDERS["Inbox"][1])
    say("old again: Evolution starts on the profile of the new version")
    menu_item("File/Work Online")
    open_message("Inbox", FOLDERS["Inbox"][1], FOLDERS["Inbox"][2])
    wait_for(
        lambda: "$flagged" in Jmap().keywords_of(FLAG_SUBJECT),
        f"the offline flag of {FLAG_SUBJECT!r} on the server",
    )
    say("old again: the local change of the new version reached the server")
    screenshot("05-old-again")
    mail_log, service_log = logs_since(mark)
    lines = [m.group(0) for m in OUR_WARNINGS.finditer(mail_log + service_log)]
    say(f"old again: {len(lines)} warning or error lines (a cache rebuild may log some)")
    for line in lines[:8]:
        say(f"  {line}")


def run():
    old_version_makes_the_profile()
    set_local_colour("Personal", LOCAL_COLOUR)
    sources_before = child_sources()
    say(f"sources before the upgrade: {sources_before}")
    if not any(kind == "Calendar" and colour == TEAM_COLOUR for kind, _, colour in sources_before.values()):
        raise ScenarioFailure(f"the old version did not show the server colour {TEAM_COLOUR}")
    new_version_reads_the_profile(sources_before)
    old_version_again()
    if "new" in HUNG_QUITS:
        raise ScenarioFailure("the new version did not exit after File/Quit")
    for path in glob.glob("/var/crash/*") + glob.glob(os.path.join(ARTIFACTS, "core*")):
        raise ScenarioFailure(f"a crash file: {path}")


main(setup, run, mock_args=("--seed", write_seed()))
