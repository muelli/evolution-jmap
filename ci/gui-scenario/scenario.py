# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Shared helpers of the GUI scenarios.

ci/gui-scenario/run.sh calls each scenario two times: "setup" before
Evolution starts, "run" after. The helpers here find and operate AT-SPI
nodes with timeouts, query the server through JMAP, write the source
files, read the Evolution log and take screenshots. The one exception is
restart_evolution, which starts a new Evolution process in the same
profile.
"""

import base64
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse
import urllib.request

import xtest

# The process name of Evolution. The Flatpak has a different one.
EVOLUTION_PROCESS = os.environ.get("GUI_SCENARIO_EVOLUTION_PROCESS") or "evolution"
ARTIFACTS = os.environ.get("GUI_SCENARIO_ARTIFACTS", ".")
JMAP_URL = os.environ.get("GUI_SCENARIO_JMAP_URL", "http://127.0.0.1:8090")
MOCK_PORT = os.environ.get("GUI_SCENARIO_MOCK_PORT", "8090")
SOURCES = os.environ.get("GUI_SCENARIO_SOURCES", ".")
# ci/dovecot-oracle.sh's own container name and port, forwarded in by
# ci/gui-scenario/run.sh when it joined the oracle's podman network. Empty
# when no oracle is running; a scenario that needs it fails fast instead.
IMAP_HOST = os.environ.get("GUI_SCENARIO_IMAP_HOST", "")
IMAP_PORT = os.environ.get("GUI_SCENARIO_IMAP_PORT", "")
# A seeded account's address and password, and the --state file
# harness/stalwart/seed-manual-test.py wrote it to, forwarded in by
# ci/gui-scenario/run.sh --live. Empty outside --live; a live scenario
# fails fast instead (see live_state() and write_standalone_mail_account's
# own `user`).
LIVE_USER = os.environ.get("GUI_SCENARIO_USER", "")
LIVE_PASSWORD = os.environ.get("GUI_SCENARIO_PASSWORD", "")
LIVE_STATE_FILE = os.environ.get("GUI_SCENARIO_STATE_FILE", "")
# Stock IMAP and SMTP for this instance instead of JMAP (ci/gui-scenario/run.sh).
MAIL_IMAP_URL = os.environ.get("GUI_SCENARIO_MAIL_IMAP_URL", "")
MAIL_SMTP_URL = os.environ.get("GUI_SCENARIO_MAIL_SMTP_URL", "")
# A stock CalDAV calendar for this instance (the URL of the calendar collection).
CALDAV_URL = os.environ.get("GUI_SCENARIO_CALDAV_URL", "")
# A scenario with two Evolutions (see main's `instances`): the name of this
# one, the names of all, and the directory where their run steps meet.
INSTANCE = os.environ.get("GUI_SCENARIO_INSTANCE", "")
INSTANCES = [name for name in os.environ.get("GUI_SCENARIO_INSTANCES", "").split(",") if name]
SIGNALS = os.environ.get("GUI_SCENARIO_SIGNALS", "")
DEFAULT_TIMEOUT = 60
POLL_SECONDS = 0.5
# The X keysym of the Menu key.
MENU_KEY = 0xFF67

CORE_CAPABILITY = "urn:ietf:params:jmap:core"
MAIL_CAPABILITY = "urn:ietf:params:jmap:mail"
CONTACTS_CAPABILITY = "urn:ietf:params:jmap:contacts"
CALENDARS_CAPABILITY = "urn:ietf:params:jmap:calendars"
SUBMISSION_CAPABILITY = "urn:ietf:params:jmap:submission"
PRINCIPALS_CAPABILITY = "urn:ietf:params:jmap:principals"


class ScenarioFailure(Exception):
    """A step did not reach its expected state."""


def say(text):
    print(f"[{time.strftime('%H:%M:%S')}] {text}", flush=True)


def wait_for(probe, what, timeout=DEFAULT_TIMEOUT, seen=None):
    """Call `probe` until it returns a value that is not None or False.

    Raise ScenarioFailure with `what` if the timeout ends first. An exception
    in `probe` counts as "not yet": AT-SPI nodes disappear while GTK rebuilds
    a view. `seen` returns a text about the last probe for the failure text.
    """
    deadline = time.monotonic() + timeout
    last_error = None
    earlier_error = None
    while True:
        try:
            value = probe()
            if last_error is not None:
                earlier_error, last_error = last_error, None
            if value is not None and value is not False:
                return value
        except Exception as error:  # noqa: BLE001
            last_error = error
        if time.monotonic() >= deadline:
            raise ScenarioFailure(
                f"timed out after {timeout}s: {what}"
                + _timeout_detail(last_error, earlier_error, seen)
            )
        time.sleep(POLL_SECONDS)


def _timeout_detail(last_error, earlier_error, seen):
    """Return the text that tells what the last probe of a timed-out wait found."""
    detail = ""
    if last_error is not None:
        detail += f" (last error: {last_error!r})"
    elif earlier_error is not None:
        detail += f" (earlier error: {earlier_error!r})"
    if seen is not None:
        try:
            detail += f"; saw: {seen()}"
        except Exception as error:  # noqa: BLE001
            detail += f"; saw: nothing ({error!r})"
    try:
        answers = evolution() is not None
    except Exception:  # noqa: BLE001
        answers = False
    if not answers:
        detail += "; Evolution does not answer over AT-SPI"
    return detail


# Two Evolutions.


def tell(name, value=""):
    """Tell the other instances that this one reached the step `name`.

    `value` is a string the other side reads with wait_peer.
    """
    path = os.path.join(SIGNALS, f"{INSTANCE}.{name}")
    with open(path + ".new", "w", encoding="utf-8") as out:
        out.write(value)
    os.replace(path + ".new", path)
    say(f"told {name!r}")


def wait_peer(name, timeout=DEFAULT_TIMEOUT, peer=None):
    """Wait until instance `peer` tells `name`, and return its value.

    `peer` defaults to the one other instance. Fail at once when the peer
    ends first.
    """
    if peer is None:
        others = [other for other in INSTANCES if other != INSTANCE]
        if len(others) != 1:
            raise ScenarioFailure(f"wait_peer needs a peer name: instances are {INSTANCES}")
        peer = others[0]
    path = os.path.join(SIGNALS, f"{peer}.{name}")
    deadline = time.monotonic() + timeout
    while not os.path.exists(path):
        if os.path.exists(os.path.join(SIGNALS, f".ended-{peer}")):
            raise ScenarioFailure(f"{peer} ended before it told {name!r}")
        if time.monotonic() >= deadline:
            raise ScenarioFailure(f"timed out after {timeout}s: {peer} to tell {name!r}")
        time.sleep(POLL_SECONDS)
    with open(path, encoding="utf-8") as found:
        value = found.read()
    say(f"{peer} told {name!r}")
    return value


# Screenshots.

_shot_number = 0


def screenshot(label):
    """Save the screen as NN-label.png in the artifacts directory."""
    global _shot_number
    _shot_number += 1
    path = os.path.join(ARTIFACTS, f"{_shot_number:02d}-{label}.png")
    subprocess.run(["import", "-window", "root", path], check=False)
    say(f"screenshot {os.path.basename(path)}")
    return path


# The --live state file.


def live_state():
    """Return the parsed JSON of GUI_SCENARIO_STATE_FILE.

    Set by ci/gui-scenario/run.sh --live to the --state file
    harness/stalwart/seed-manual-test.py wrote: a live scenario reads the
    ids and names it seeded from here, instead of a fixture it wrote itself.
    """
    if not LIVE_STATE_FILE:
        raise ScenarioFailure("no GUI_SCENARIO_STATE_FILE: this scenario needs --live")
    with open(LIVE_STATE_FILE, encoding="utf-8") as state:
        return json.load(state)


# Source files.


def write_source(uid, text):
    with open(os.path.join(SOURCES, f"{uid}.source"), "w", encoding="utf-8") as out:
        out.write(text)


def write_standalone_mail_account(
    name="JMAP scenario mail",
    key="scenario",
    identity=("Alice", "alice@example.com"),
    port=None,
    user=None,
    drafts_folder=False,
):
    """Write a standalone mail account, its identity and its transport.

    The account uses the mock without credentials, unless `user` is set.
    `key` makes the source
    uids unique, so that a scenario can write more than one account.
    `identity` is the (name, address) of the sender. `port` lets a scenario
    route the account through a proxy in front of the mock instead of
    connecting to it directly; it defaults to the mock's own port. `user`
    gives the account a user name, so that Evolution asks for a password
    and sends Basic authentication; the mock then needs `--basic`. Return
    the display name.

    `drafts_folder` points the identity's Drafts folder at the account's
    own Drafts mailbox, the same as `jmap-mail`'s `initial_setup_sync`
    gives the real account wizard after a new account's first connection.
    Writing the source directly skips that wizard step, so a scenario that
    saves a draft needs this to land it in the account instead of the
    local "On This Computer" store.
    """
    credential = f"User={user}\n" if user else ""
    connection = f"""[Authentication]
Host=127.0.0.1
Port={port if port is not None else MOCK_PORT}
{credential}
[Security]
Method=none
"""
    write_source(
        f"{key}-mail",
        f"""[Data Source]
DisplayName={name}
Enabled=true

[Mail Account]
BackendName=jmap
IdentityUid={key}-identity

{connection}""",
    )
    sender, address = identity
    composition = f"\n[Mail Composition]\nDraftsFolder=folder://{key}-mail/Drafts\n" if drafts_folder else ""
    write_source(
        f"{key}-identity",
        f"""[Data Source]
DisplayName={sender}
Enabled=true

[Mail Identity]
Name={sender}
Address={address}

[Mail Submission]
TransportUid={key}-transport
{composition}""",
    )
    write_source(
        f"{key}-transport",
        f"""[Data Source]
DisplayName={name} transport
Enabled=true

[Mail Transport]
BackendName=jmap

{connection}""",
    )
    return name


def write_standalone_imap_account(
    name="IMAP scenario mail",
    key="imap-scenario",
    user="tester",
    identity=("Alice", "alice@example.com"),
):
    """Write a standalone IMAP account and its identity, against
    ci/dovecot-oracle.sh's own container.

    `IMAP_HOST`/`IMAP_PORT` (ci/gui-scenario/run.sh's forwarded
    `GUI_SCENARIO_IMAP_HOST`/`_PORT`) must already name the oracle: start it
    first with `ci/dovecot-oracle.sh start`, on the same podman network this
    script's own container joins. No `[Authentication] Method`: the empty
    default (`camel_imapx_password_authtype`'s own `authproto`, `""`) is a
    plain IMAP `LOGIN`, matching the oracle's `static`/`nopassword=y` passdb,
    which accepts any password, including the empty one
    `dismiss_first_run_dialogs` submits. Return the display name.
    """
    if not IMAP_HOST or not IMAP_PORT:
        raise ScenarioFailure(
            "no IMAP oracle: start one first with 'ci/dovecot-oracle.sh start', "
            "then rerun ci/gui-scenario/run.sh so it joins the oracle's network"
        )
    write_source(
        f"{key}-mail",
        f"""[Data Source]
DisplayName={name}
Enabled=true

[Mail Account]
BackendName=imapx
IdentityUid={key}-identity

[Authentication]
Host={IMAP_HOST}
Port={IMAP_PORT}
User={user}

[Security]
Method=none
""",
    )
    sender, address = identity
    write_source(
        f"{key}-identity",
        f"""[Data Source]
DisplayName={sender}
Enabled=true

[Mail Identity]
Name={sender}
Address={address}
""",
    )
    return name


def write_imap_smtp_account(name, identity, user, imap_url, smtp_url, key="imap-smtp",
                            sent="Sent", drafts="Drafts"):
    """Write a stock IMAP account with an SMTP transport, as the account assistant makes it.

    `imap_url` and `smtp_url` give the servers (imap://host:port, smtp://host:port).
    IMAP logs in as `user`. SMTP has no authentication, or signs in with PLAIN
    as the user of the URL (smtp://bob%40b.test@host:port). `sent` and `drafts`
    name the Sent and Drafts folders of the account on the server. Return the
    display name.
    """
    imap = urllib.parse.urlsplit(imap_url)
    smtp = urllib.parse.urlsplit(smtp_url)
    if imap.scheme != "imap" or smtp.scheme != "smtp":
        raise ScenarioFailure(f"need imap:// and smtp://, not {imap_url!r} and {smtp_url!r}")
    write_source(
        f"{key}-mail",
        f"""[Data Source]
DisplayName={name}
Enabled=true

[Mail Account]
BackendName=imapx
IdentityUid={key}-identity

[Authentication]
Host={imap.hostname}
Port={imap.port}
User={user}

[Security]
Method=none
""",
    )
    sender, address = identity
    write_source(
        f"{key}-identity",
        f"""[Data Source]
DisplayName={sender}
Enabled=true

[Mail Identity]
Name={sender}
Address={address}

[Mail Submission]
TransportUid={key}-transport
SentFolder=folder://{key}-mail/{urllib.parse.quote(sent)}
UseSentFolder=true

[Mail Composition]
DraftsFolder=folder://{key}-mail/{urllib.parse.quote(drafts)}
""",
    )
    write_source(
        f"{key}-transport",
        f"""[Data Source]
DisplayName={name} transport
Enabled=true

[Mail Transport]
BackendName=smtp

[Authentication]
Host={smtp.hostname}
Port={smtp.port}
User={urllib.parse.unquote(smtp.username or '')}
Method={'PLAIN' if smtp.username else 'none'}

[Security]
Method=none
""",
    )
    return name


def write_caldav_calendar(name, user, url, address, key="caldav"):
    """Write a stock CalDAV calendar, as the "New Calendar" dialog makes it.

    `url` is the http:// URL of the calendar collection; `user` logs in with a
    password. `address` is the email address of the user as an attendee.
    The server schedules (RFC 6638), so Evolution sends no iTIP mail itself.
    Return the display name.
    """
    parts = urllib.parse.urlsplit(url)
    if parts.scheme not in ("http", "https"):
        raise ScenarioFailure(f"need an http:// or https:// CalDAV URL, not {url!r}")
    secure = "tls" if parts.scheme == "https" else "none"
    write_source(
        f"{key}-calendar",
        f"""[Data Source]
DisplayName={name}
Enabled=true
Parent=caldav-stub

[Calendar]
BackendName=caldav
Color=#3465a4
Selected=true

[Authentication]
Host={parts.hostname}
Method=plain/password
Port={parts.port or (443 if parts.scheme == "https" else 80)}
User={user}

[Security]
Method={secure}

[WebDAV Backend]
ResourcePath={parts.path}
CalendarAutoSchedule=true
EmailAddress={address}
""",
    )
    return name


def write_collection_mail_account(
    name="JMAP scenario mail", identity=("Alice", "alice@example.com"), user=None, calendar=False,
    aliases=(), book=False
):
    """Write a mail account in a collection, as the account assistant makes it.

    The collection holds the server and the address. The mail account, the
    identity and the transport are its children, without a server of their
    own. The identity
    has the account name: the account editor names the account after it.
    `user` gives the account a user name, so that Evolution asks for a
    password and sends Basic authentication, the same as
    `write_standalone_mail_account`'s own `user`. `calendar` also turns on
    the calendars of the collection, and `book` the address books. `aliases`
    are more addresses of the identity. Return the display name.
    """
    credential = f"User={user}\n" if user else ""
    write_source(
        "collection-mail",
        f"""[Data Source]
DisplayName={name}
Enabled=true

[Collection]
BackendName=jmap
Identity={identity[1]}
ContactsEnabled={"true" if book else "false"}
CalendarEnabled={"true" if calendar else "false"}
MailEnabled=true

[Authentication]
Host=127.0.0.1
Port={MOCK_PORT}
{credential}
[Security]
Method=none
""",
    )
    sender, address = identity
    write_source(
        "collection-mail-account",
        f"""[Data Source]
DisplayName={name}
Enabled=true
Parent=collection-mail

[Mail Account]
BackendName=jmap
IdentityUid=collection-mail-identity
""",
    )
    write_source(
        "collection-mail-identity",
        f"""[Data Source]
DisplayName={name}
Enabled=true
Parent=collection-mail

[Mail Identity]
Name={sender}
Address={address}
Aliases={", ".join(aliases)}

[Mail Submission]
TransportUid=collection-mail-transport
""",
    )
    write_source(
        "collection-mail-transport",
        f"""[Data Source]
DisplayName={name}
Enabled=true
Parent=collection-mail

[Mail Transport]
BackendName=jmap
""",
    )
    return name


def write_collection_account(name="JMAP scenario collection", user=None):
    """Write a collection account with contacts and calendars, without mail.

    The account uses the mock without credentials, unless `user` is set.
    `user` gives the account a user name, so that Evolution asks for a
    password (see `authenticate`). Return the display name.
    """
    credential = f"User={user}\n" if user else ""
    write_source(
        "scenario-collection",
        f"""[Data Source]
DisplayName={name}
Enabled=true

[Collection]
BackendName=jmap
ContactsEnabled=true
CalendarEnabled=true
MailEnabled=false

[Authentication]
Host=127.0.0.1
Port={MOCK_PORT}
{credential}
[Security]
Method=none
""",
    )
    return name


# JMAP.


class Jmap:
    """A minimal JMAP client for server-state checks.

    The calls go to `account_id`, by default the primary mail account. With
    no `user`, it sends no credentials, as every mock scenario needs.
    `bearer` sends that token instead, for a token of `jmap-mockd
    --bearer-identity`.

    `rebase`, for a --live scenario: keep only the path of each endpoint the
    server names (`apiUrl` and so on) and substitute this object's own
    origin, the loopback address of live_proxy.py's relay. Without it, a
    server that advertises an address this process cannot reach (its own
    configured public hostname, unrelated to the address `url` names) would
    have every call after the first try to dial that address directly.
    """

    def __init__(
        self, url=JMAP_URL, account_id=None, user=None, password=None, rebase=False, bearer=None
    ):
        self.url = url
        self.user = user
        self.password = password
        self.bearer = bearer
        self.rebase = rebase
        session = wait_for(self._session, f"JMAP session at {url}", timeout=30)
        self.api_url = self._rebased(session["apiUrl"])
        self.download_url = self._rebased(session.get("downloadUrl") or "")
        self.account_id = account_id or session["primaryAccounts"][MAIL_CAPABILITY]

    def _auth_header(self):
        if self.bearer:
            return {"Authorization": f"Bearer {self.bearer}"}
        if not self.user:
            return {}
        token = base64.b64encode(f"{self.user}:{self.password}".encode()).decode()
        return {"Authorization": f"Basic {token}"}

    def _rebased(self, url):
        if not self.rebase:
            return url
        origin = urllib.parse.urlsplit(self.url)
        return urllib.parse.urlunsplit(
            urllib.parse.urlsplit(url)._replace(scheme=origin.scheme, netloc=origin.netloc)
        )

    def _session(self):
        request = urllib.request.Request(f"{self.url}/.well-known/jmap", headers=self._auth_header())
        with urllib.request.urlopen(request, timeout=5) as response:
            return json.load(response)

    def call(self, method, arguments, extra_using=()):
        """Send one method call and return its response arguments.

        `extra_using` adds capabilities to the standard ones of the request.
        """
        arguments = {"accountId": self.account_id, **arguments}
        body = json.dumps(
            {
                "using": [
                    CORE_CAPABILITY,
                    MAIL_CAPABILITY,
                    CONTACTS_CAPABILITY,
                    CALENDARS_CAPABILITY,
                    SUBMISSION_CAPABILITY,
                    *extra_using,
                ],
                "methodCalls": [[method, arguments, "0"]],
            }
        ).encode()
        request = urllib.request.Request(
            self.api_url,
            data=body,
            headers={"Content-Type": "application/json", **self._auth_header()},
        )
        with urllib.request.urlopen(request, timeout=10) as response:
            name, result, _ = json.load(response)["methodResponses"][0]
        if name == "error":
            raise ScenarioFailure(f"{method} failed: {result}")
        return result

    def download(self, blob_id):
        """Return the bytes of the blob `blob_id` of the account."""
        url = (
            self.download_url.replace("{accountId}", self.account_id)
            .replace("{blobId}", blob_id)
            .replace("{type}", "application/octet-stream")
            .replace("{name}", "blob")
        )
        request = urllib.request.Request(url, headers=self._auth_header())
        with urllib.request.urlopen(request, timeout=120) as response:
            return response.read()

    def create(self, type_name, properties):
        """Create one object of `type_name` ("Calendar", ...) and return its id."""
        created = self.call(f"{type_name}/set", {"create": {"c": properties}})
        if "c" not in (created.get("created") or {}):
            raise ScenarioFailure(f"{type_name}/set did not create {properties}: {created}")
        return created["created"]["c"]["id"]

    def update(self, type_name, object_id, patch):
        """Patch one object of `type_name` with `patch` (RFC 8620 §5.3)."""
        updated = self.call(f"{type_name}/set", {"update": {object_id: patch}})
        if object_id not in (updated.get("updated") or {}):
            raise ScenarioFailure(f"{type_name}/set did not update {object_id}: {updated}")

    def get(self, type_name, object_id, properties=None):
        """Return one object of `type_name`, or None if the server has no such object.

        `properties`, given, asks for those properties by name (RFC 8620
        S5.1 "If null, all properties are returned"). Name a property a
        server is known to omit from its own "all properties" default
        (Stalwart's `Mailbox/get` omits `shareWith` unless asked by
        name, while its `Calendar/get` and `AddressBook/get` do not).
        """
        arguments = {"ids": [object_id]}
        if properties is not None:
            arguments["properties"] = properties
        found = self.call(f"{type_name}/get", arguments)["list"]
        return found[0] if found else None

    def names(self, type_name):
        """Return {id: name} of all objects of `type_name` ("Calendar", ...)."""
        found = self.call(f"{type_name}/get", {"ids": None})["list"]
        return {item["id"]: item.get("name") for item in found}

    def mailboxes(self):
        """Return {name: mailbox} of all mailboxes."""
        mailboxes = self.call("Mailbox/get", {"ids": None})["list"]
        return {mailbox["name"]: mailbox for mailbox in mailboxes}

    def mailbox_id_or_none(self, role):
        """Return the id of the mailbox with `role`, or None."""
        for mailbox in self.mailboxes().values():
            if mailbox.get("role") == role:
                return mailbox["id"]
        return None

    def mailbox_id(self, role):
        mailbox_id = self.mailbox_id_or_none(role)
        if mailbox_id is None:
            raise ScenarioFailure(f"the server has no mailbox with the role {role!r}")
        return mailbox_id

    def create_mailbox(self, name, role=None):
        created = self.call("Mailbox/set", {"create": {"m": {"name": name, "role": role}}})
        if "m" not in (created.get("created") or {}):
            raise ScenarioFailure(f"Mailbox/set did not create {name!r}: {created}")
        return created["created"]["m"]["id"]

    def emails(self):
        """Return {subject: email} of all messages, with their mailboxIds and keywords."""
        ids = self.call("Email/query", {})["ids"]
        if not ids:
            return {}
        found = self.call(
            "Email/get", {"ids": ids, "properties": ["subject", "mailboxIds", "keywords"]}
        )
        return {email["subject"]: email for email in found["list"]}

    def submissions(self):
        """Return all EmailSubmission objects of the account."""
        return self.call("EmailSubmission/get", {"ids": None})["list"]

    def identities(self):
        """Return {email: identity} of all identities of the account."""
        found = self.call("Identity/get", {"ids": None})["list"]
        return {identity["email"]: identity for identity in found}

    def mailbox_of(self, subject):
        """Return the set of mailbox ids of a message, or None if it is gone."""
        email = self.emails().get(subject)
        return None if email is None else set(email["mailboxIds"])

    def keywords_of(self, subject):
        """Return the set of keyword names set on a message, or None if it is gone."""
        email = self.emails().get(subject)
        if email is None:
            return None
        return {name for name, value in (email.get("keywords") or {}).items() if value}

    def resolve_principal_id(self, email):
        """Return the one principal id whose address matches `email`.

        Mirrors `jmap_ui::delegates::io::resolve_principal`'s own
        `Principal/query` lookup, so a scenario can check a grant's
        `shareWith` key, which the product writes with this id, not the
        typed address.
        """
        found = self.call(
            "Principal/query", {"filter": {"email": email}}, extra_using=(PRINCIPALS_CAPABILITY,)
        )["ids"]
        if len(found) != 1:
            raise ScenarioFailure(f"Principal/query found {len(found)} matches for {email!r}")
        return found[0]

    def principal_display(self, principal_id):
        """Return the Delegates list's row text for `principal_id`.

        Mirrors `jmap_ui::delegation::principal_label`: "name <email>",
        whichever of the two the server has, or the raw id with neither.
        """
        found = self.call(
            "Principal/get", {"ids": [principal_id]}, extra_using=(PRINCIPALS_CAPABILITY,)
        )["list"]
        if not found:
            return principal_id
        name = (found[0].get("name") or "").strip()
        email = (found[0].get("email") or "").strip() or None
        if name and email:
            return f"{name} <{email}>"
        return name or email or principal_id


# AT-SPI.

try:
    import pyatspi
except ImportError:  # The setup step runs without AT-SPI.
    pyatspi = None


def _name(node):
    try:
        return node.name or ""
    except Exception:  # noqa: BLE001
        return ""


# at-spi2 of Ubuntu 26.04 names a GtkButton "button", older versions name it
# "push button". Give both spellings one name, so a scenario matches on either.
ROLE_ALIASES = {"push button": "button"}


def canonical_role(role):
    """Return the one name this harness uses for `role`."""
    return ROLE_ALIASES.get(role, role)


def _role(node):
    try:
        return canonical_role(node.getRoleName())
    except Exception:  # noqa: BLE001
        return ""


def descendants(node, role=None, max_depth=30):
    """Yield the descendants of `node` (itself first), depth first."""
    if node is None or max_depth < 0:
        return
    if role is None or _role(node) == canonical_role(role):
        yield node
    try:
        count = node.childCount
    except Exception:  # noqa: BLE001
        return
    for i in range(count):
        try:
            child = node.getChildAtIndex(i)
        except Exception:  # noqa: BLE001
            continue
        yield from descendants(child, role, max_depth - 1)


def find(node, role=None, name=None, prefix=None, showing=False):
    """Return the first descendant that matches, or None."""
    for candidate in descendants(node, role):
        text = _name(candidate)
        if name is not None and text != name:
            continue
        if prefix is not None and not text.startswith(prefix):
            continue
        if showing and not is_showing(candidate):
            continue
        return candidate
    return None


def is_showing(node):
    try:
        return node.getState().contains(pyatspi.STATE_SHOWING)
    except Exception:  # noqa: BLE001
        return False


# Focusable-widget accessibility audit (item 174(d)).

# Roles a screen reader can land keyboard focus on. Labels, static text and
# plain containers are excluded: they are not focusable themselves. A
# GtkTreeView reports as "table" over AT-SPI (confirmed in a dump of the
# Server Filters page), not "tree table". "menu item" is a leaf of an open
# menu; the menu itself (role "menu") is not in this set, since arrow-key
# navigation lands on its items, not on the menu container.
FOCUSABLE_ROLES = {"button", "check box", "text", "combo box", "table", "menu item"}


def labelled_by_name(node):
    """Return the name of the first labelled-by relation target, or "".

    GTK sets this relation automatically for a field whose caption used
    `gtk_label_set_mnemonic_widget`: a screen reader resolves the field's
    name through it even though the field's own accessible name stays
    empty, so this counts as named too.
    """
    try:
        relations = node.getRelationSet()
    except Exception:  # noqa: BLE001
        return ""
    for relation in relations:
        if relation.getRelationType() != pyatspi.RELATION_LABELLED_BY:
            continue
        for i in range(relation.getNTargets()):
            text = _name(relation.getTarget(i))
            if text:
                return text
    return ""


def unnamed_widgets(root):
    """Yield the role of every focusable descendant of `root` with no
    accessible name and no labelled-by relation to a named widget.

    Skips a node that is not `STATE_SHOWING`: an `EDateEdit` with
    `show_time` off keeps its hidden time combo (and that combo's own
    editable entry) in the AT-SPI tree, state VISIBLE but not SHOWING, the
    same way a notebook page that is not the selected one keeps its
    widgets in the tree with SHOWING unset. Tab can never reach a hidden
    widget, so it is not a reachable "focusable widget with no name" in
    the sense this scenario checks.
    """
    for node in descendants(root):
        if _role(node) not in FOCUSABLE_ROLES:
            continue
        if not node.getState().contains(pyatspi.STATE_SHOWING):
            continue
        if _name(node) or labelled_by_name(node):
            continue
        yield _role(node)


def audit_dialog(dialog, label):
    """Raise if a focusable descendant of `dialog` has no accessible name."""
    offenders = list(unnamed_widgets(dialog))
    if offenders:
        raise ScenarioFailure(f"unnamed focusable widgets in the {label!r} dialog: {offenders}")
    say(f"a11y-audit: no unnamed focusable widget in the {label!r} dialog")


def mnemonic_of(node):
    """Return the lowercase Alt+letter mnemonic AT-SPI reports for `node`, or "".

    GTK exposes a widget's effective mnemonic, its own underlined letter, or
    the one of a label that targets it through `gtk_label_set_mnemonic_
    widget`, as an Action key binding such as "<Alt>e". A widget with no
    mnemonic has no such binding; a plain `GtkLabel` exposes no Action
    interface at all (confirmed empirically: one never turns up in this
    walk), so it never needs excluding by role.
    """
    try:
        action = node.queryAction()
    except Exception:  # noqa: BLE001
        return ""
    prefix = "<Alt>"
    for i in range(action.nActions):
        binding = action.getKeyBinding(i) or ""
        if binding.startswith(prefix):
            return binding[len(prefix) :].lower()
    return ""


def duplicate_mnemonics(root):
    """Yield (letter, [names]) for each Alt+letter mnemonic two or more
    showing descendants of `root` share.

    Scope: one real window or dialog, where Alt+letter is a direct keyboard
    accelerator, and a clash leaves one of the two widgets unreachable by
    it. A popup menu is not walked with this: GTK lets several menu items
    share one underlined letter and cycles through them while the menu is
    open, a different mechanism with no unreachable widget, so it is not
    the failure mode this check is for.
    """
    by_letter = {}
    for node in descendants(root):
        if not node.getState().contains(pyatspi.STATE_SHOWING):
            continue
        letter = mnemonic_of(node)
        if not letter:
            continue
        by_letter.setdefault(letter, []).append(_name(node) or f"<{_role(node)}>")
    for letter, names in by_letter.items():
        if len(names) > 1:
            yield letter, names


def audit_mnemonics(root, label):
    """Raise if two or more showing widgets under `root` share one Alt+letter mnemonic."""
    clashes = list(duplicate_mnemonics(root))
    if clashes:
        detail = "; ".join(f"Alt+{letter.upper()} on {names}" for letter, names in clashes)
        raise ScenarioFailure(f"duplicate mnemonics in the {label!r} window: {detail}")
    say(f"a11y-audit: no duplicate mnemonic in the {label!r} window")


# The X keysym of the Tab key.
TAB_KEY = 0xFF09

# Roles whose AT-SPI accessible reliably reports STATE_FOCUSED while it
# holds keyboard focus. "combo box" is excluded: confirmed empirically
# (gui-scenario container, the rule dialog's condition/action comboboxes)
# that tabbing onto a plain GtkComboBox produces no STATE_FOCUSED node
# anywhere under the window for the whole dwell time, even though Tab
# still reaches the widget after it on schedule, so the focus ring itself
# is intact and ATK simply never surfaces it. "menu item" is excluded for
# the same reason FOCUSABLE_ROLES documents it stays out of the mnemonic
# walk: it is a popup leaf, not a window-level Tab stop.
TAB_OBSERVABLE_ROLES = {"button", "check box", "text", "table"}


def focused_node(root):
    """Return the descendant of `root` with STATE_FOCUSED, or None."""
    for node in descendants(root):
        try:
            if node.getState().contains(pyatspi.STATE_FOCUSED):
                return node
        except Exception:  # noqa: BLE001
            continue
    return None


def _tab_key(node):
    return (_name(node) or labelled_by_name(node), _role(node))


def _wait_focus_change(root, timeout_polls=6):
    """Poll for a STATE_FOCUSED node under `root`, or return None."""
    node = None
    for _poll in range(timeout_polls):
        node = focused_node(root)
        if node is not None:
            break
        time.sleep(POLL_SECONDS)
    return node


def tab_reachable(root, max_presses=120):
    """Press Tab repeatedly from the widget that already has focus and
    return the (name, role) pairs AT-SPI reports STATE_FOCUSED for along
    the way, stopping once the chain returns to the start.

    The caller must already have given keyboard focus to some widget
    inside `root` (opening a page or a dialog always leaves one focused).
    A step that lands on a widget outside TAB_OBSERVABLE_ROLES (a combo
    box) produces no observable STATE_FOCUSED node for a few polls; that
    is expected and skipped, not a failure, as long as the chain still
    closes within `max_presses`.

    Not suitable for a window that holds a STATE_MULTI_LINE text view with
    GTK's own `accepts-tab` default (TRUE): a plain Tab there inserts a tab
    character instead of moving focus, and this container has no working
    way to synthesize the Ctrl+Tab that would normally escape it (AT-SPI's
    keyboard event generator takes a modifier only as a keysym *string* on
    a KEY_PRESS/KEY_RELEASE pair, which left Control unobserved as held by
    the following Tab in every form tried). The Vacation Responder page's
    message body set `accepts-tab` FALSE (item 174(b)) and no longer needs
    this exclusion; callers with such a surface skip this check; see
    a11y-audit.py's docstring.
    """
    start = wait_for(lambda: focused_node(root), "a focused widget to start the Tab walk")
    start_key = _tab_key(start)
    reached = {start_key}
    for _ in range(max_presses):
        pyatspi.Registry.generateKeyboardEvent(TAB_KEY, None, pyatspi.KEY_SYM)
        node = _wait_focus_change(root)
        if node is None:
            continue
        key = _tab_key(node)
        if key == start_key:
            return reached
        reached.add(key)
    raise ScenarioFailure(f"Tab did not return to the start within {max_presses} presses")


def audit_tab_reachability(root, label, max_presses=120):
    """Raise if a showing, sensitive widget under `root`, of a role whose
    focus AT-SPI can observe (TAB_OBSERVABLE_ROLES), is never visited while
    repeatedly pressing Tab from whatever already has focus.

    Expects STATE_SHOWING and STATE_SENSITIVE, not STATE_FOCUSABLE:
    confirmed empirically (gui-scenario container, the Server Filters
    page's selection-dependent buttons) that a disabled `GtkButton` keeps
    reporting STATE_FOCUSABLE regardless, the opposite of what
    STATE_FOCUSABLE means for a check box, combo box or text entry, where
    it does track sensitivity. GTK's own Tab order skips an insensitive
    widget of any role, so STATE_SENSITIVE is the one check that holds
    for all of them.

    Retries the walk once on failure: a synthetic Tab key event is
    occasionally dropped under Xvfb (confirmed empirically: an identical
    walk that failed this way passed cleanly on an immediate rerun), so
    one retry absorbs a single dropped event before this counts as a
    real finding instead of a flake.
    """
    try:
        reached = tab_reachable(root, max_presses)
    except ScenarioFailure:
        reached = tab_reachable(root, max_presses)
    missing = []
    for node in descendants(root):
        if _role(node) not in TAB_OBSERVABLE_ROLES:
            continue
        state = node.getState()
        if not state.contains(pyatspi.STATE_SHOWING) or not state.contains(pyatspi.STATE_SENSITIVE):
            continue
        key = _tab_key(node)
        if key not in reached:
            missing.append(key)
    if missing:
        raise ScenarioFailure(f"Tab never reaches {missing} in the {label!r} window")
    say(f"a11y-audit: Tab reaches every observable focusable widget in the {label!r} window")


def evolution():
    """Return the Evolution application node, or None."""
    desktop = pyatspi.Registry.getDesktop(0)
    for i in range(desktop.childCount):
        app = desktop.getChildAtIndex(i)
        if app is not None and _name(app) in ("evolution", "org.gnome.Evolution"):
            return app
    return None


def wait_find(role=None, name=None, prefix=None, root=None, showing=False, timeout=DEFAULT_TIMEOUT):
    """Wait for a node under `root` (default: Evolution) and return it."""
    what = f"{role or 'node'} {name or prefix or ''!r}"
    return wait_for(
        lambda: find(root or evolution(), role, name, prefix, showing),
        what,
        timeout,
    )


def do_action(node, action_name=None):
    """Run the named action of `node`, or its first action."""
    action = node.queryAction()
    index = 0
    if action_name is not None:
        names = [action.getName(i) for i in range(action.nActions)]
        if action_name not in names:
            raise ScenarioFailure(f"{_name(node)!r} has no action {action_name!r}: {names}")
        index = names.index(action_name)
    action.doAction(index)


def window(prefix):
    """Return the showing top-level window of Evolution whose name starts with `prefix`, or None."""
    app = evolution()
    for i in range(app.childCount):
        candidate = app.getChildAtIndex(i)
        if _name(candidate).startswith(prefix) and is_showing(candidate):
            return candidate
    return None


def click_at(node):
    """Click `node` with a synthetic mouse event, not an AT-SPI action call.

    A button whose handler opens a modal dialog (`gtk_dialog_run`) leaves
    the application unreachable over AT-SPI for the rest of an in-flight
    `doAction` call: the action dispatch and the nested main loop it starts
    share the same call stack. A real click does not have this problem, so
    a button that opens a dialog uses this instead of `do_action`.
    """
    extents = node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    x = extents.x + extents.width // 2
    y = extents.y + extents.height // 2
    xtest.click(x, y)


def _toplevel(node):
    """Return the window that holds `node`: the ancestor below the application."""
    while node.parent is not None and _role(node.parent) != canonical_role("application"):
        node = node.parent
    return node


def _settled_extents(node, timeout=DEFAULT_TIMEOUT):
    """Wait until the window of `node` is active and `node` keeps its place for 1 s.

    Return the extents. Evolution drops a synthetic click that comes just after
    a window maps or unmaps, or while a view draws a new item: the window is
    not active yet, and the click has no effect.
    If the view replaces `node`, use the showing node with the same role and
    name in the same window.
    """
    window_node = _toplevel(node)
    role, name = _role(node), _name(node)
    current = [node]
    last = []

    def probe():
        if not window_node.getState().contains(pyatspi.STATE_ACTIVE):
            last.clear()
            return None
        try:
            box = current[0].queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
        except Exception:
            # A view that rebuilds its items drops the node: find its replacement.
            last.clear()
            current[0] = find(window_node, role, name, showing=True)
            raise
        place = (box.x, box.y, box.width, box.height)
        last.append(place)
        del last[:-3]
        if len(last) == 3 and len(set(last)) == 1 and box.width > 0 and box.height > 0:
            return box
        return None

    return wait_for(probe, f"{_name(node)!r} active and in one place", timeout)


def double_click(node):
    """Double-click the centre of `node` with the synthetic mouse.

    Use xtest.py, not at-spi2-registryd: under load the X server can lose the
    second click of a registryd double-click.
    """
    extents = _settled_extents(node)
    x = extents.x + extents.width // 2
    y = extents.y + extents.height // 2
    xtest.click(x, y, count=2)


def right_click(node):
    """Right-click the centre of `node` with the synthetic mouse, to open its context menu."""
    extents = node.queryComponent().getExtents(pyatspi.DESKTOP_COORDS)
    x = extents.x + extents.width // 2
    y = extents.y + extents.height // 2
    xtest.click(x, y, button=3)


def text_of(node):
    """Return the full text of a text node."""
    text = node.queryText()
    return text.getText(0, text.characterCount)


def text_field(root, content):
    """Return the text node under `root` that holds exactly `content`, or None.

    The fields of the editors have no accessible name, so find them by content.
    """
    for candidate in descendants(root, "text"):
        try:
            if text_of(candidate) == content:
                return candidate
        except Exception:  # noqa: BLE001
            continue
    return None


def labelled_field(root, label):
    """Return the widget that comes just before the label `label` under `root`, or None.

    The composer header table has no label relations for some fields, but each
    field is the sibling just before its label.
    """
    for node in descendants(root, "label"):
        if _name(node) != label:
            continue
        parent = node.parent
        index = node.getIndexInParent()
        if parent is not None and index > 0:
            return parent.getChildAtIndex(index - 1)
    return None


def keys_reach_the_application():
    """Return True when AT-SPI key events reach the application.

    AT-SPI makes key events through XTest. Under Wayland they do not reach the
    application, but EditableText works. GUI_SCENARIO_TEXT_INPUT ("keys" or
    "atspi") overrides the session type.
    """
    mode = os.environ.get("GUI_SCENARIO_TEXT_INPUT", "")
    if mode:
        if mode not in ("keys", "atspi"):
            raise ScenarioFailure(f"GUI_SCENARIO_TEXT_INPUT is {mode!r}, not 'keys' or 'atspi'")
        return mode == "keys"
    if os.environ.get("XDG_SESSION_TYPE") == "wayland":
        return False
    return not (os.environ.get("WAYLAND_DISPLAY") and not os.environ.get("DISPLAY"))


def set_text(node, content):
    """Replace the text of an editable text node.

    The contact editor ignores a text that AT-SPI sets: its Save stays
    disabled. Key events count as an edit in each editor, so use them where
    they reach the application. Under Wayland, set the text through AT-SPI.
    """
    node.queryComponent().grabFocus()
    if not keys_reach_the_application():
        node.queryEditableText().setTextContents(content)
        wait_for(lambda: text_of(node) == content, f"the field shows {content!r}")
        say(f"set {content!r}")
        return
    node.queryEditableText().deleteText(0, len(text_of(node)))
    pyatspi.Registry.generateKeyboardEvent(0, content, pyatspi.KEY_STRING)
    wait_for(lambda: text_of(node) == content, f"the field shows {content!r}")
    say(f"typed {content!r}")


def type_password(field, password):
    """Give `password` to the empty password field `field`.

    A password field reports no text over AT-SPI, so this does not read it
    back. GTK can lose a key of a long burst of key events, so the keys go
    in chunks of 4 with a pause. Under Wayland, set the text through AT-SPI.
    """
    field.queryComponent().grabFocus()
    if not keys_reach_the_application():
        field.queryEditableText().setTextContents(password)
        return
    for start in range(0, len(password), 4):
        pyatspi.Registry.generateKeyboardEvent(0, password[start : start + 4], pyatspi.KEY_STRING)
        time.sleep(0.05)


MENU_ITEM_ROLES = ("menu item", "check menu item", "radio menu item")


def _menu_entry(root, path):
    """Return the menu item at `path` ("File/Send Later/In One Hour") under `root`, or None.

    A menu bar can have two menus with the same name (the composer has an
    empty "File" menu first), so each match is tried. The terminal item can
    be a plain, check or radio menu item: Evolution's label menu, for
    example, has one check menu item per label. Evolution 3.56 appends an
    ellipsis to some labels ("Delete Calendar…"), so that form also matches.
    """
    first, _, rest = path.partition("/")
    if not rest:
        for name in (first, first + "…"):
            for role in MENU_ITEM_ROLES:
                entry = find(root, role, name)
                if entry is not None:
                    return entry
        return None
    for menu in descendants(root, "menu"):
        if _name(menu) == first:
            entry = _menu_entry(menu, rest)
            if entry is not None:
                return entry
    return None


def menu_item(path, window_prefix=None):
    """Activate a menu item. `path` is like "Folder/Expunge" or "File/New/Mail Message".

    The menu bar is the one of the main window, or of the window whose name
    starts with `window_prefix`. The item is found by name inside its menus,
    so the menus need not open. Return after the action starts, not after its
    effect.
    """

    def root():
        return window(window_prefix) if window_prefix else evolution()

    entry = wait_for(lambda: _menu_entry(root(), path), f"menu item {path!r}")
    wait_for(lambda: entry.getState().contains(pyatspi.STATE_SENSITIVE), f"{path!r} sensitive")
    # Some actions run a modal dialog inside the doAction call, and the call
    # then returns only when the dialog closes. A child process makes the call,
    # so that this process can operate the dialog.
    subprocess.Popen([sys.executable, __file__, "menu-item", path, window_prefix or ""])
    say(f"menu {path}")


def _activate_menu_item(path, window_prefix):
    """The child process of menu_item.

    A busy Evolution can miss one AT-SPI call, so find the item again until it
    shows. Run the action once only: a repeated action can open a second window.
    """

    def entry():
        root = window(window_prefix) if window_prefix else evolution()
        return _menu_entry(root, path)

    do_action(wait_for(entry, f"menu item {path!r} in the menu-item process"))


def evolution_pids():
    """Return the ids of the running Evolution processes of this instance."""
    marker = f"XDG_RUNTIME_DIR={os.environ.get('XDG_RUNTIME_DIR', '')}".encode()
    pids = []
    for entry in os.listdir("/proc"):
        try:
            with open(f"/proc/{entry}/comm", encoding="utf-8") as comm:
                if comm.read().strip() != EVOLUTION_PROCESS:
                    continue
            if INSTANCES:
                with open(f"/proc/{entry}/environ", "rb") as environ:
                    if marker not in environ.read().split(b"\0"):
                        continue
            pids.append(int(entry))
        except (OSError, ValueError):
            continue
    return pids


def restart_evolution(component="mail", timeout=DEFAULT_TIMEOUT, online=True):
    """Quit Evolution through File/Quit and start it again.

    The only helper here that starts a process. The new process gets this
    one's own inherited environment, so it lands in the same profile, D-Bus
    session and display as the one that just quit, with its account and
    cached data intact. Appends to the existing "evolution.log" so
    expect_log/expect_no_errors keep seeing the whole run. Waits for the
    application to leave, then to reappear in the AT-SPI tree.

    `online=False` starts the new process with `--offline` instead of
    `--force-online`: it begins already offline, with no reconnect attempt,
    instead of ignoring network availability and coming up online.
    """
    menu_item("File/Quit")
    wait_for(lambda: evolution() is None, "Evolution quit", timeout)
    # The process can stay after it leaves the AT-SPI tree. A new process then
    # finds the old one on D-Bus and fails with no display connection.
    wait_for(lambda: not evolution_pids(), "the Evolution process to exit", timeout)
    flag = "--force-online" if online else "--offline"
    with open(os.path.join(ARTIFACTS, "evolution.log"), "a", encoding="utf-8") as log:
        subprocess.Popen(["evolution", "-c", component, flag], stdout=log, stderr=log)
    wait_for(lambda: evolution() is not None, "Evolution restarted", timeout)
    say("evolution: restarted")


def click_button(root, name, timeout=DEFAULT_TIMEOUT):
    """Click the button `name` under `root`.

    Match by name only: the role is "push button" in some AT-SPI versions and
    "button" in others.
    """
    button = wait_find(None, name, root=root, timeout=timeout)
    do_action(button)
    say(f"clicked {name!r}")


def confirm(button, label=None):
    """Wait for a dialog with the button `button`, then click that button.

    Evolution's confirmation dialogs have no useful name, so find them by the
    button. With `label`, save a screenshot of the dialog first.
    """

    def dialog_with_button():
        app = evolution()
        for i in range(app.childCount):
            window = app.getChildAtIndex(i)
            if _role(window) in ("dialog", "alert") and find(window, None, button):
                return window
        return None

    dialog = wait_for(dialog_with_button, f"a dialog with the button {button!r}")
    if label is not None:
        screenshot(label)
    click_button(dialog, button)


def open_attachments_page(editor):
    """Show the attachments page of the event editor `editor`."""
    tab = wait_find("page tab", "Attachments", root=editor)
    tab.parent.querySelection().selectChild(tab.getIndexInParent())


def attach_file(editor, path):
    """Attach the file `path` in the attachments page of the event editor `editor`.

    A real click opens the dialog: key events deadlock with a file dialog that
    runs inside an AT-SPI action call.
    """
    click_at(wait_find("button", "Add", root=editor, showing=True))
    dialog = wait_for(lambda: window("Add Attachment"), "the file dialog")
    time.sleep(1)
    # A "/" opens the location field of the dialog.
    pyatspi.Registry.generateKeyboardEvent(0, "/", pyatspi.KEY_STRING)
    location = wait_find("text", root=dialog, showing=True)
    location.queryEditableText().setTextContents(path)
    wait_for(lambda: text_of(location) == path, "the path in the file dialog")
    screenshot("file-dialog")
    click_button(dialog, "Attach")
    wait_for(lambda: window("Add Attachment") is None, "the file dialog closed")


def authentication_request(title="Mail authentication request"):
    """Return Evolution's showing password dialog `title`, or None."""
    app = evolution()
    if app is None:
        return None
    return find(app, "dialog", title)


def authenticate(password, remember=True, label=None, title="Mail authentication request"):
    """Answer the password dialog `title` with `password`.

    A collection account with no mail asks with the title "Authentication request".

    Evolution asks for a password when the account has a user name and no
    password is known yet. With `remember`, the dialog stores the password
    in the session secret store, so a later process of the same profile
    connects without a question. ci/gui-scenario/run.sh starts that store.
    A password field reports no text over AT-SPI, so this types the keys
    and does not read the field back: a longer, random one (a seeded
    --live account's own password, unlike every mock scenario's short
    literal one) can otherwise lose a character to synthetic key events
    arriving faster than GTK processes them, so this sends it in small
    chunks with a short pause between them, giving the main loop time.
    """
    dialog = wait_for(lambda: authentication_request(title), f"the {title!r} dialog")
    if label is not None:
        screenshot(label)
    field = find(dialog, "password text")
    if field is None:
        raise ScenarioFailure("the authentication dialog has no password field")
    type_password(field, password)
    checkbox = find(dialog, "check box")
    if checkbox is not None:
        checked = checkbox.getState().contains(pyatspi.STATE_CHECKED)
        if checked != remember:
            do_action(checkbox)
    say(f"typed the password, remember={remember}")
    click_button(dialog, "OK")
    wait_for(lambda: authentication_request(title) is None, "the authentication dialog to close")


def dismiss_first_run_dialogs():
    """Click away the dialogs of a new profile, when they show.

    The mail authentication request: clear "remember password" and click OK
    with empty fields. An account with no user name needs no password, so
    this answer connects it. Use `authenticate` for an account that does
    need one. See docs/gui-smoke-test.md.
    """
    app = evolution()
    if app is None:
        return
    dialog = find(app, "dialog", "Mail authentication request")
    if dialog is not None:
        checkbox = find(dialog, "check box")
        if checkbox is not None and checkbox.getState().contains(pyatspi.STATE_CHECKED):
            do_action(checkbox)
        ok = find(dialog, None, "OK")
        if ok is not None:
            do_action(ok)
            say("dismissed the mail authentication request")
    later = find(app, None, "Do not change settings")
    if later is not None:
        do_action(later)


# The mail view.


def folder_tree():
    return wait_find("tree table", "Mail Folder Tree")


def folder_cells(account):
    """Return the folder tree cells of `account`, in tree order.

    AT-SPI gives no parent link between the cells of a tree table. This
    function returns the cells between the cell of the account and the cell
    of the next account.
    """
    cells = [cell for cell in descendants(folder_tree(), "table cell") if _name(cell)]
    names = [_name(cell) for cell in cells]
    if account not in names:
        return []
    start = names.index(account) + 1
    # Stop at the next account. Its folders must not match while this account
    # still loads.
    others = _account_names() - {account}
    end = next((i for i in range(start, len(names)) if names[i] in others), len(names))
    return cells[start:end]


def _account_names():
    """Return the names of the mail accounts in the folder tree."""
    names = {"On This Computer", "Search Folders", "News and Blogs"}
    for entry in os.listdir(SOURCES):
        with open(os.path.join(SOURCES, entry), encoding="utf-8") as source:
            text = source.read()
        match = re.search(r"^DisplayName=(.*)$", text, re.MULTILINE)
        if match and "[Mail Account]" in text:
            names.add(match.group(1))
    return names


def folder_cell(account, folder):
    """Return the tree cell of `folder` in `account`, or None.

    The cell name is the folder name, or "Name (N)" with N unread messages.
    """
    for cell in folder_cells(account):
        text = _name(cell)
        if text == folder or text.startswith(f"{folder} ("):
            return cell
    return None


def select_folder(account, folder):
    """Select a folder in the folder tree and wait until the window shows it."""
    cell = wait_for(
        lambda: (dismiss_first_run_dialogs(), folder_cell(account, folder))[1],
        f"folder {folder!r} of {account!r} in the folder tree",
    )
    # "activate" opens the folder but leaves the tree without a selection, and
    # Evolution then disables the folder actions. Focus moves the tree cursor,
    # and the cursor selects the row.
    cell.queryComponent().grabFocus()
    # A store that connects again asks for the password again.
    wait_for(
        lambda: (dismiss_first_run_dialogs(), _title_shows(folder))[1],
        f"the main window shows {folder!r}",
    )
    say(f"selected folder {folder!r}")


def folder_is_open(folder):
    """Return True if the main window shows `folder`."""
    return _title_shows(folder)


def _title_shows(folder):
    """The window title is the folder name, then the unread count if any."""
    for frame in descendants(evolution(), "frame", max_depth=1):
        title = _name(frame)
        if title == folder or title.startswith(f"{folder} ("):
            return True
    return False


def message_list():
    return wait_find("tree table", "Messages", showing=True)


def popup_menu(subject):
    """Open the context menu of the message with `subject` with the Menu key.

    A right-click does not work: the AT-SPI extents of an ETable cell point
    at the column header.
    """
    select_message(subject)
    pyatspi.Registry.generateKeyboardEvent(MENU_KEY, None, pyatspi.KEY_SYM)
    say(f"opened the context menu of {subject!r}")


def select_message(subject):
    """Select the message with `subject` in the message list."""
    cell = wait_for(
        lambda: find(message_list(), "table cell", subject),
        f"message {subject!r} in the message list",
    )
    cell.queryComponent().grabFocus()
    do_action(cell)
    say(f"selected message {subject!r}")


def select_messages(subjects):
    """Select every message in `subjects` at once, a multi-row selection.

    Uses the table's own `addRowSelection`, not a held Ctrl key: a synthetic
    modifier held across a separate mouse or key event is not reliable in
    this AT-SPI/Xvfb setup (the same reason `tab_reachable` cannot
    synthesize Ctrl+Tab). `addRowSelection` reaches the identical
    `GtkTreeSelection` a Ctrl+click would, so a menu action that follows
    still sees and acts on the real multi-row selection.
    """
    select_message(subjects[0])
    table = message_list()
    rows = table.queryTable()
    for subject in subjects:
        cell = wait_for(
            lambda subject=subject: find(table, "table cell", subject),
            f"message {subject!r} in the message list",
        )
        row = rows.getRowAtIndex(cell.getIndexInParent())
        if not rows.addRowSelection(row):
            raise ScenarioFailure(f"could not add message {subject!r} (row {row}) to the selection")
    say(f"selected messages {list(subjects)!r}")


# The message list's default column order (message-list.etspec's
# <ETableState>): Status, Attachment, Flagged, From, Subject, Date.
STATUS_COLUMN = 0
FLAGGED_COLUMN = 2


def message_row_cell(subject, column):
    """Return the table cell at `column` in the row of the message `subject`.

    `STATUS_COLUMN` and `FLAGGED_COLUMN` are the two columns with a visible
    AT-SPI signal: both are `ECellToggle`s, so AT-SPI reports a value-derived
    name or state, not a pixbuf. A label's row colour has neither: it is a
    `GdkRGBA` painted straight onto the row's GnomeCanvas item
    (`message-list.c`'s `ml_get_cell_color`), so no AT-SPI property carries
    it.
    """
    table = message_list()
    rows = table.queryTable()
    cell = wait_for(
        lambda: find(table, "table cell", subject),
        f"message {subject!r} in the message list",
    )
    row = rows.getRowAtIndex(cell.getIndexInParent())
    return rows.getAccessibleAt(row, column)


def message_is_flagged(subject):
    """Whether the message `subject` shows the star icon (Flagged column).

    `gal-a11y-e-cell-toggle.c`'s `update_cell` sets `ATK_STATE_CHECKED` on a
    toggle cell whose `ECellToggle` value is non-zero and has no configured
    icon description; the Flagged column's cell never gets one
    (`message-list.c` never calls `e_cell_toggle_set_icon_descriptions` for
    its `render_flagged` cell), so checked state is the only AT-SPI signal.
    """
    return message_row_cell(subject, FLAGGED_COLUMN).getState().contains(pyatspi.STATE_CHECKED)


def message_status_name(subject):
    """Return the Status column cell's name: "Unseen" or "Seen".

    The Status column's `render_message_status` cell does get
    `e_cell_toggle_set_icon_descriptions` (`status_map`), so
    `gal_a11y_e_cell_toggle`'s `update_cell` sets this string as the cell's
    AT-SPI name instead of a checked state.
    """
    return message_row_cell(subject, STATUS_COLUMN).name


# The calendar and contacts views.


def in_selected_page(node):
    """Return True if a "page tab" ancestor of `node` is selected.

    The window keeps a hidden notebook page for each other view, each with
    its own tree, for example an unshown "Mail Folder Tree". A hidden page's
    tree can still report `STATE_SHOWING`: Evolution's ETable and ETree
    accessible objects (the mail message list, and so on) do not clear it
    when their page stops being the active one. The page tab itself has no
    such bug, so its own selected state is the reliable check.
    """
    node = node.parent
    while node is not None:
        try:
            if node.getRoleName() == "page tab":
                return node.getState().contains(pyatspi.STATE_SELECTED)
        except Exception:  # noqa: BLE001
            return False
        node = node.parent
    return False


def source_selector_cells(name=None, root=None):
    """Return the showing, named cells of the active page's source selector tree.

    The source selector sits in the left pane, the content pane in the
    right. This function never reads the content pane. The content pane
    can hold an ETable, and a read of its cells can hit a stock Evolution
    crash while the server connection replaces a cell view
    (gal-a11y-e-cell-text.c, GNOME/evolution#3170). Pass `name` to keep only
    the cells with that name; `root` restricts the search for the tree
    itself (default: the whole application).
    """
    tree = next(
        (t for t in descendants(root or evolution(), "tree table") if in_selected_page(t)), None
    )
    if tree is None:
        return []
    return [
        cell
        for cell in descendants(tree, "table cell")
        if is_showing(cell) and cell.name and (name is None or cell.name == name)
    ]


def source_cell(name):
    """Return the showing cell of the source `name` in a source selector, or None.

    A source selector lists only enabled sources, so a disabled calendar or
    address book has no cell.
    """
    cells = source_selector_cells(name)
    return cells[0] if cells else None


def select_source(name):
    """Select the calendar or address book `name` in the source selector."""
    cell = wait_for(lambda: source_cell(name), f"{name!r} in the source selector")
    # As in the folder tree: focus moves the cursor, and the cursor selects the
    # row. The delete actions act on the selected source.
    cell.queryComponent().grabFocus()
    say(f"selected source {name!r}")


def info_bar(prefix):
    """Return the showing info bar whose text starts with `prefix`, or None."""
    for bar in descendants(evolution(), "info bar"):
        if is_showing(bar) and find(bar, None, prefix=prefix):
            return bar
    return None


def info_bar_texts(bar):
    """Return the texts of the labels of an info bar, in tree order."""
    return [_name(label) for label in descendants(bar, "label") if _name(label)]


def message_table(database, folder):
    """Return the quoted name of the table that holds the messages of `folder`.

    `database` is an open `folders.db` of Camel. Camel 3.57 and later name the
    table after the number of the folder, older versions after the folder.
    """
    table = folder
    if "folder_id" in {column[1] for column in database.execute("PRAGMA table_info(folders)")}:
        (number,) = database.execute(
            "SELECT folder_id FROM folders WHERE folder_name = ?", (folder,)
        ).fetchone()
        table = f"messages_{number}"
    return '"' + table.replace('"', '""') + '"'


def evolution_log(log="evolution.log"):
    """Return a log of the scenario (EVOLUTION_JMAP_LOG=trace) without colour codes."""
    path = os.path.join(ARTIFACTS, log)
    try:
        with open(path, encoding="utf-8", errors="replace") as log:
            return re.sub(r"\x1b\[[0-9;]*m", "", log.read())
    except FileNotFoundError:
        return ""


def expect_log(pattern, what, log="evolution.log"):
    """Wait until a line of `log` matches the regular expression.

    The registry and the address book and calendar factories write to
    "dbus.log", because D-Bus starts them.
    """
    regex = re.compile(pattern, re.MULTILINE)
    wait_for(lambda: regex.search(evolution_log(log)), f"the log shows {what}", timeout=10)
    say(f"log: {what}")


def log_count(pattern, log="evolution.log"):
    """Return the number of lines of `log` that match the regular expression."""
    return len(re.findall(pattern, evolution_log(log), re.MULTILINE))


def expect_no_errors(log="evolution.log"):
    """Fail if a crate of evolution-jmap logged an error in `log`."""
    errors = re.findall(r"^.* ERROR jmap_.*$", evolution_log(log), re.MULTILINE)
    if errors:
        raise ScenarioFailure("the log shows errors:\n" + "\n".join(errors[:5]))
    say(f"log: no errors in {log}")


def main(setup, run, component="mail", mock_args=(), instances=()):
    """Dispatch a step from the command line to the scenario.

    The steps are "setup" and "run". The step "config" prints the Evolution
    component to start on the first line, then one argument of jmap-mockd per
    line. ci/gui-scenario/run.sh reads it.

    `instances` names two or more Evolutions that run at the same time; the
    steps read INSTANCE to know which one they are. `component` can then be
    a dict from instance name to component. Without INSTANCE, "config"
    prints "instances=a,b" first.
    """
    step = sys.argv[1] if len(sys.argv) > 1 else "run"
    if step == "config":
        if instances and not INSTANCE:
            print("instances=" + ",".join(instances))
            return
        if isinstance(component, dict):
            component = component[INSTANCE]
        print("\n".join([component, *mock_args]))
        return
    try:
        if step == "setup":
            setup()
        else:
            run()
    except ScenarioFailure as failure:
        say(f"FAIL: {failure}")
        sys.exit(1)
    say(f"{step}: PASS")


if __name__ == "__main__" and sys.argv[1:2] == ["menu-item"]:
    _activate_menu_item(sys.argv[2], sys.argv[3])
