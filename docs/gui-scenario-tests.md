<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# GUI scenario tests: user tasks in the real Evolution

A GUI scenario does a user task in the real Evolution, for example "delete a
message". Then it checks the result on the server and in the log. It does not
compare pixels. It saves screenshots of the key steps for a human review.

The GUI smoke test (`docs/gui-smoke-test.md`) checks only that an account
shows. The scenarios check what the user does with the account.

## Run a scenario

The scenarios run in a rootless podman container with the Evolution 3.56 of
Ubuntu 26.04. They never use your own Evolution profile.

1. Build the tree on Ubuntu 26.04:

   ```console
   $ cmake -S . -B build -G Ninja
   $ cmake --build build
   ```

2. Run one or more scenarios:

   ```console
   $ ci/gui-scenario/run.sh mail-trash
   ```

The first run gets the image `evolution-jmap-gui-scenario`. The script first
tries to pull a prebuilt image from `ghcr.io` (`ci/pull-image.sh`). If the pull
fails, it builds the image from `ci/gui-scenario/Containerfile`. This takes
about 5 minutes. The image is about 1 GB. Later runs use the image again.
The script builds the image again if its Evolution version is not the version
of the host.

The script installs the five package components of `build/` into a new
container for each run. Each installed module must keep its symbols and line
tables, so that a crash backtrace names the functions of our modules. A
stripped module stops the run. Then the script starts these items for each
scenario: `jmap-mockd`, `Xvfb`, `openbox`, a private D-Bus session, a secret
store and Evolution with `EVOLUTION_JMAP_LOG=trace`.

The secret store is a `gnome-keyring-daemon` with a new login keyring, which
the script unlocks with the empty password. Evolution and EDS keep every
account password in that store, not in the account file. Without it, D-Bus
starts the keyring daemon on the first password lookup, and the daemon then
shows an unlock window that fails on this display.

Use `run.sh --host` only in a throwaway machine or container. It needs the
components installed as root.

These variables change the defaults:

| Variable | Default | Meaning |
|---|---|---|
| `GUI_SCENARIO_BUILD` | `build` | The build tree to install |
| `GUI_SCENARIO_ARTIFACTS` | `build/gui-scenario` | The output directory |
| `GUI_SCENARIO_IMAGE` | `localhost/evolution-jmap-gui-scenario` | The image |
| `GUI_SCENARIO_PORT` | `8090` | The port of the mock |
| `GUI_SCENARIO_DISPLAY` | `:96` | The display of `Xvfb` |
| `GUI_SCENARIO_MOCKD` | `build/cargo-target/release/jmap-mockd` | The `jmap-mockd` binary |
| `GUI_SCENARIO_ASAN` | (none) | An ASan runtime to preload, see [A soak run](#a-soak-run) |
| `GUI_SCENARIO_OLD_VERSION` | `0.8.0` | The released version that the upgrade scenarios install |

### Upgrade and downgrade

The scenario `upgrade-downgrade` makes a profile with a released package.
Then it installs this build, and then the released package again. The
scenario `upgrade-downgrade-password` does the same with an account that has
a password. Evolution must not ask for the password again after each install. The host
gets the package from the APT repository and checks its signature. The host
needs `curl`, `gpg` and network access. The scenario runs only in the
container, because it installs packages with `dpkg`.

### On a newer Evolution

Ubuntu 26.04 has Evolution 3.56. To run a scenario against a newer Evolution,
use this command:

```console
$ ci/gui-scenario-fedora.sh snooze
```

If `podman` is installed, the script runs in the pinned Fedora image that
`ci/rpm.sh` and `ci/gui-smoke-fedora.sh` also use (Evolution and EDS 3.60). It
builds the tree into `build-gui-scenario-fedora/`, installs the five
components and runs `ci/gui-scenario/run.sh --host`. You do not need root.
Use `ci/gui-scenario-fedora.sh --host SCENARIO...` in a job that already runs
in that image. The artifacts go to `build-gui-scenario-fedora/gui-scenario`,
or to `GUI_SCENARIO_ARTIFACTS` if you set it.

### On the Flatpak

`run.sh --flatpak` uses the Evolution of a Flatpak installation. It tests the
extension that is installed there, not your build tree. Use it only in a
throwaway container. The container needs these items:

- `flatpak`, `bubblewrap`, `gnome-keyring`, `Xvfb`, `openbox`, `ffmpeg`,
  `xdotool`, ImageMagick and `python3-pyatspi`.
- `org.gnome.Evolution` and the extension in a user installation.
  `FLATPAK_USER_DIR` names it.
- `jmap-mockd`. `JMAP_MOCKD` names it.
- The permission to make namespaces and mounts. For rootless podman:
  `--security-opt seccomp=unconfined --security-opt apparmor=unconfined
  --security-opt unmask=ALL --cap-add SYS_ADMIN --cap-add NET_ADMIN
  --device /dev/fuse`.

The EDS services run in the sandbox of Evolution, so `dbus.log` is the same
file as `evolution.log`. Evolution runs without gdb, and a crash writes no
backtrace. The scenarios that install packages (`upgrade-downgrade`) do not
work there.

The text of a message and the preview of a contact are not in the AT-SPI tree
there, because WebKit does not give them to AT-SPI in the sandbox. So the
scenarios that read or click that content fail: `a11y-audit-load-image`,
`contact-photo-fetch`, `contact-photo-fetch-switch`,
`mail-forged-native-click-targets`, `mail-vcard-logo-fetch`,
`mail-vcard-photo-fetch`, `mail-vcard-photo-fetch-remote-content`,
`offline-sync-all-folders`, `offline-sync-folder-option` and `snooze-preview`.
Look at their screenshots.

### Against a real server

`--live` runs a scenario against a real JMAP server instead of `jmap-mockd`.
`ci/gui-scenario/live_proxy.py` relays the local mock address to the real
server. The account and the scenario code use the same loopback address in
both modes.

```console
$ GUI_SCENARIO_JMAP_URL=https://jmap.example.org \
  GUI_SCENARIO_USER=agent-1@example.org \
  GUI_SCENARIO_PASSWORD=its-password \
  ci/gui-scenario/run.sh --live work-offline
```

Set three variables in your own shell. Do not put them in a file of this
repository, and do not print them to a log:

| Variable | Meaning |
|---|---|
| `GUI_SCENARIO_JMAP_URL` | The real server's own reachable address |
| `GUI_SCENARIO_USER` | The address of a seeded test account |
| `GUI_SCENARIO_PASSWORD` | The password of that account |

Some scenarios also read `GUI_SCENARIO_STATE_FILE`: the path of a seed file
that holds the ids and names of the test data a server-side seeding step
wrote. Set it only when a scenario's own notes ask for it.

A `--live` run joins no private network of its own. It needs your own route
to the server. Run only one `--live` scenario at a time.

Use a test account made for this purpose, never a real user's account. The
test account and its mail, contacts and calendars change with every run.

Thirteen scenarios run this way today: `live-smoke` (checks the path itself,
with no mock equivalent), `work-offline`, `delegates`,
`offline-queue-visible`, `offline-draft-restart`, `new-mail-no-refresh`,
and `scale-stalls`, `two-server-mail-and-invite`, `two-server-mail-matrix`,
`two-server-invite-matrix`, `two-server-sharing`,
`two-server-shared-mailbox` and `two-server-delegation` (`--live` only). Other scenarios still run only
against `jmap-mockd`.

`delegates` looks up principals on the server. Turn its directory service on
before the run and off after, even if the run fails: the server may serve
other users too.

Use the same command on an automated test runner or on a desktop machine
with a real Evolution session.

### Two Evolutions at the same time

A scenario can start two Evolution instances at the same time, for example
two users on two servers. Each instance has its own profile, display, D-Bus
session, secret store, EDS and mock or relay. The second instance uses the
display number plus 10 and the port plus 100.

With `--live`, give the account of the second instance in three more
variables:

| Variable | Meaning |
|---|---|
| `GUI_SCENARIO_JMAP_URL_2` | The address of the server of the second instance |
| `GUI_SCENARIO_USER_2` | The address of its test account |
| `GUI_SCENARIO_PASSWORD_2` | The password of that account |
| `GUI_SCENARIO_COLLEAGUE_USER` | Optional: a second account on the server of the first instance |
| `GUI_SCENARIO_COLLEAGUE_PASSWORD` | The password of that account |
| `GUI_SCENARIO_MAIL_IMAP_URL_2` | Optional: `imap://host:port`. The second instance uses stock IMAP and SMTP for mail, not JMAP |
| `GUI_SCENARIO_MAIL_SMTP_URL_2` | With the IMAP setting: `smtp://host:port`, with no authentication. With a user, `smtp://user@host:port`, SMTP signs in with `PLAIN` and the password of the instance. Write `@` in the user as `%40` |
| `GUI_SCENARIO_CALDAV_URL_2` | Optional, with the IMAP setting: the `http://` URL of a calendar collection. The second instance uses a stock CalDAV calendar, not JMAP |

The checks of a scenario still read the server of each instance over JMAP.
`GUI_SCENARIO_MAIL_IMAP_URL`, `GUI_SCENARIO_MAIL_SMTP_URL` and
`GUI_SCENARIO_CALDAV_URL` do the same for the first instance.

Each instance writes to its own directory, for example
`build/gui-scenario/<scenario>/alice/`. The run steps of the instances meet
through the files in `build/gui-scenario/<scenario>/signals/`.

`two-server-mail-and-invite` runs this way. With the two-server lab
(`docs/two-server-lab.md`), on a host that can reach the lab ports:

```console
$ GUI_SCENARIO_JMAP_URL=http://lab-host:18480 \
  GUI_SCENARIO_USER=alice@a.test GUI_SCENARIO_PASSWORD=... \
  GUI_SCENARIO_JMAP_URL_2=http://lab-host:18580 \
  GUI_SCENARIO_USER_2=bob@b.test GUI_SCENARIO_PASSWORD_2=... \
  ci/gui-scenario/run.sh --live two-server-mail-and-invite
```

### A soak run

`ci/soak.sh` runs the `soak` scenario against a real server for a long time
(default: 24 hours). A load generator, `soak-load.py`, changes the account on
the server. At the same time, the scenario opens folders and moves the cursor
in the message list. Evolution runs with the stall watchdog
(`EVOLUTION_JMAP_STALL_MS`, default 200 ms here).

```sh
GUI_SCENARIO_JMAP_URL=... GUI_SCENARIO_USER=... GUI_SCENARIO_PASSWORD=... \
SOAK_LOAD_PY=/path/to/soak-load.py \
  ci/soak.sh --duration 24h --interval 10m
```

At each interval, the scenario records the RSS and the open descriptors of
each Evolution process, and the stalls from the log. At the end, it stops the
load and opens three folders without a role, the address book and the
calendars. It compares the ids of the contacts and events in the caches with
the server. Then it quits Evolution and compares the cached folders of the
special roles and the three other folders with the server. It fails when
Evolution ends early, when a stall in jmap code is longer than 1 second, or
when a cache does not match. The results
are `soak-samples.csv` and `soak-summary.json` in the `soak` output
directory. The header of `ci/soak.sh` lists all settings.

To find memory errors in the modules during a soak run, build a second tree
with AddressSanitizer. Then give the soak run the ASan runtime of GCC:

```sh
rustup toolchain install nightly-2026-10-18 --profile minimal
cmake -S . -B build-asan -G Ninja -DCMAKE_INSTALL_PREFIX=/usr \
  -DEVOLUTION_JMAP_SANITIZER=address
cmake --build build-asan
GUI_SCENARIO_BUILD=build-asan \
GUI_SCENARIO_MOCKD=build-asan/cargo-target/x86_64-unknown-linux-gnu/release/jmap-mockd \
GUI_SCENARIO_ASAN="$(gcc -print-file-name=libasan.so.8)" \
GUI_SCENARIO_JMAP_URL=... GUI_SCENARIO_USER=... GUI_SCENARIO_PASSWORD=... \
SOAK_LOAD_PY=/path/to/soak-load.py \
  ci/soak.sh --duration 24h --interval 10m
```

Evolution and the D-Bus services preload the runtime. Each report goes to
`asan.<pid>` in the `soak` output directory, and a report fails the run. Do
not package an ASan build.

### A scale run

The `scale-stalls` scenario measures the main-loop stalls of Evolution on a
large account. Use an account with many mailboxes and a large Inbox. The
scenario shows only the subscribed mailboxes, as Evolution does.

```sh
EVOLUTION_JMAP_STALL_MS=200 GUI_SCENARIO_SCALE_SEARCH=<text> \
GUI_SCENARIO_JMAP_URL=... GUI_SCENARIO_USER=... GUI_SCENARIO_PASSWORD=... \
  ci/gui-scenario/run.sh --live scale-stalls
```

The scenario opens the folder tree and the Inbox, scrolls the message list,
opens other folders, searches the subject for `<text>` and quits. The text
must match fewer messages than the Inbox has. The result is
`scale-stalls.json`: the time and the stalls of each step. A stall in jmap
code that is longer than 1 second fails the run. The step times include the
time of the accessibility calls of the scenario. With many folders, these
calls take most of the time of a folder change.

## The output

Each scenario writes to `build/gui-scenario/<scenario>/`:

- `NN-<step>.png`: a screenshot of each key step, in sequence.
- `transcript.txt`: each step and each check, with the time.
- `evolution.log`: the output of Evolution, with the trace of the Camel
  provider.
- `mock.log`: each JMAP request to the mock.
- `dbus.log`: the output of the D-Bus services, for example the EDS
  factories.

A failed scenario also writes `failure.png`, `atspi-tree.txt` (the AT-SPI tree
of all applications) and `recording.mp4`.

## The scenarios

### `mail-trash`

The account has a mailbox with the `trash` role. The scenario does these
steps and checks:

1. Delete a message in the inbox. The server moves the message to the trash.
2. Delete the message in the trash, then do **Folder > Expunge**. The server
   destroys the message.
3. Delete a second message in the inbox, then do **File > Empty Trash**. The
   server destroys the message. The trash and the inbox are empty.

The log must show each move and each destroy. The log must show no error of
evolution-jmap.

### `mail-junk`

The account has a mailbox with the `junk` role and a folder "Projects". The
scenario does these steps and checks:

1. Press Ctrl+J on a message in "Projects". The server moves the message to
   Junk and sets `$junk`. Evolution shows it in the Junk folder.
2. Do **Message > Mark As > Not Junk** on it in the Junk folder. The server
   moves it back to "Projects" and sets `$notjunk`.
3. Do the same on a message that the server filed in Junk, with no keyword.
   The server moves it to the inbox.

The log must show one update for each move, because a server trains its spam
filter for each update. `mail-flags` has no Junk mailbox and covers the marks
that move nothing.

### `shared-calendar-delete` and `shared-book-delete`

A collection account shows a calendar (or an address book) that a different
account shares with the user. The scenario does these steps and checks:

1. Delete the shared collection. An info bar with **Undo** shows. The text
   tells that the delete is for all users who share the collection. The
   collection disappears from the source selector. The server still has it.
2. Click **Undo**. The collection shows again in the source selector.
3. Delete the collection again. A new info bar shows. The server still has
   the collection after the end of the first undo window, and also just
   before the end of the second window.
4. Wait. At the end of the second window, the server destroys the
   collection. The collections of the user's own account do not change.

Each scenario takes about 2 minutes, because the undo window is 60 seconds.
The registry log in `dbus.log` must show the destroy. No log must show an
error of evolution-jmap.

The mock has no plain shared account. These scenarios start the mock with
`--shared-account-name-copies-user`, so the shared account has the name of
the user, and the collection shows as "alice@example.com: Team calendar".

### `shared-calendar-delete-refused`

The user deletes a shared calendar, and the owner takes the right to delete
away before the undo window ends. The scenario does these steps and checks:

1. Delete the shared calendar. The info bar with **Undo** shows.
2. Take the right to delete away on the server. At the end of the window, the
   server refuses the delete.
3. The calendar shows again. A warning shows the name of the calendar and the
   reason of the server.
4. Start Evolution again. The calendar shows, and the warning does not.

### `shared-book-ended`

An owner stops sharing an address book while the cache has a change that is not
on the server. The scenario does these steps and checks:

1. Share the address book. Contacts shows the contact in it.
2. Write the mark of an unsent change for that contact into the cache.
3. Withdraw the share. The address book stays, and an info bar tells why. The
   info bar shows again after a new start of Evolution.
4. Delete the address book. It disappears from the source selector. The server
   still has it.

### `shared-book-while-running`

An owner shares an address book while Evolution runs. The server sends no
push for a shared account. The share changes the session state, and the next
response of the address book backend carries it. The scenario does these
steps and checks:

1. Contacts shows the address book of the account. The shared address book
   is not in the source selector.
2. The owner shares the address book "Shared". The server adds a contact to
   the address book of the user, and its push makes the backend read it.
3. The shared address book shows in the source selector within 60 seconds.
   `dbus.log` shows that the backend asked the registry to populate the
   account.
4. The owner withdraws the share, and the server adds another contact. The
   shared address book goes from the source selector.

The mock starts with `--share-later`: the session lists the shared account
only while it shares an address book or a calendar. No log must show an
error of evolution-jmap.

### `share-book-from-menu`

The JMAP account has the address books "Personal" and "Zeta Contacts". The
scenario does these steps and checks:

1. The user right-clicks "Zeta Contacts" in Contacts and clicks `Share…`.
2. The account editor opens on the Sharing page. `Item to share` shows
   "Address Book: Zeta Contacts", not the first item of the list.
3. The context menu of the local address book "Personal" has no `Share…`.

No log must show an error of evolution-jmap.

### `subscriptions`

The JMAP account has the address books "Team Contacts" and "Hidden
Contacts". "Hidden Contacts" has `isSubscribed: false` on the server. The
scenario does these steps and checks:

1. Contacts does not show "Hidden Contacts".
2. The user opens the Subscriptions page of the account editor and selects
   the box "Address Book: Hidden Contacts". The server has
   `isSubscribed: true`, and "Hidden Contacts" shows in the source selector.
3. The user clears the box. The server has `isSubscribed: false`, and
   "Hidden Contacts" goes from the source selector. The address book stays
   on the server.

No log must show an error of evolution-jmap.

### `share-calendar-from-menu`

The JMAP account has the calendars "Personal", "Alpha Team" and "Zeta Team".
The scenario does these steps and checks:

1. The user right-clicks "Zeta Team" in Calendar and clicks `Share…`.
2. The account editor opens on the Sharing page. `Item to share` shows
   "Calendar: Zeta Team", not the first item of the list.
3. The context menu of the local calendar "Personal" has no `Share…`.

No log must show an error of evolution-jmap.

### `share-folder-from-menu`

The JMAP account has the mail folders "Alpha Team" and "Zeta Team".
The scenario does these steps and checks:

1. The user opens the Inbox, right-clicks "Zeta Team" in the folder list
   and clicks `Share…`.
2. The account editor opens on the Sharing page. `Item to share` shows
   "Mail Folder: Zeta Team", not the open Inbox.
3. The context menu of the local Inbox (On This Computer) has no `Share…`.

No log must show an error of evolution-jmap.

### `edit-conflict-event` and `edit-conflict-contact`

The account has one event (or one contact). Evolution edits one field, and
the server changes a different field at the same time. The scenario does
these steps and checks:

1. Open the item in its editor.
2. Change a different field on the server: the description of the event, or
   the note of the contact. Evolution gets the change through push and
   refreshes its cache. The open editor still shows the old value.
3. Change the summary of the event (or the full name of the contact) in the
   editor, and save.
4. The server must have the new value of each field.

The backends put a stamp (`X-JMAP-BASE`) in each event and contact that they
give to Evolution, and keep the recent server versions in the cache. A save
uses the version that the stamp names as the base, so both scenarios pass.

Evolution 3.52 has two limits here. **File > Work Offline** does not take the
address books and calendars offline, so a scenario cannot make an offline
edit with it. The contact editor does not enable **Save** after a change of
the nickname only.

### `event-editor-open-during-upload`

The account has one event, and its connection goes through
`ci/gui-scenario/fault_proxy.py`. The scenario does these steps and checks:

1. Open the event in its editor. Then stop the proxy.
2. Change the summary and click **Save** two times. The first save finds that
   the connection is gone, and fails. The second save goes to the cache. The
   calendar shows the new summary, and the server has the old one.
3. Start the proxy again. The server must get the new summary. The editor
   stays open.
4. Set the old summary back in the same editor, and save. The server must
   get the old summary.

### `event-delete-changed-occurrence-offline`

The account has a daily series, and the occurrence of today has a title of its
own. The connection goes through `ci/gui-scenario/fault_proxy.py`. The scenario
does these steps and checks:

1. Stop the proxy. Then delete the occurrence of today with **Delete This
   Occurrence**. The calendar does not show it any more, and the server still
   has it.
2. Start the proxy again. The server must exclude the occurrence and keep the
   series. The calendar must not show the occurrence again.

### `event-file-of-one-occurrence`

The account has a daily series of three days, and the series has one file.
The scenario does these steps and checks:

1. Open the occurrence of today. The editor shows the file of the series.
2. Attach a second file with **Insert > Attachment**, and save. In the
   dialog, use **This Instance Only**.
3. The server must have the new file, with its content, in the override of
   today only. The series must keep its one file.
4. Start Evolution again and open the occurrence of today. The editor must
   show both files.
5. Open the occurrence of tomorrow. The editor must show only the file of
   the series.

### `event-second-file-same-name`

The account has one event with the file `numbers.txt`. The scenario does
these steps and checks:

1. Open the event and attach a different file with the name `numbers.txt`.
   Save.
2. The server must have both files, each with its own content.
3. Start Evolution again and open the event. The editor must show two files.
4. Change the summary and save. The server must still have both files.

### `send-later`

Two standalone mail accounts use the same mock account. The server has an
identity for the address of the first account (`alice@example.com`). It has
no identity for the address of the second account (`mallory@example.com`).
The scenario does these steps and checks:

1. In the first account, write a message and open **File > Send Later**. The
   times must be in order, the earliest first. Click **In One Hour**.
   The server must have one `EmailSubmission` for the message, with
   the identity of Alice, the undo status `pending` and a hold of one hour.
   The message must be in Sent and must not be a draft. The composer closes,
   and the Sent folder of the account shows the message.
2. In the second account, write a message and do the same. A dialog tells
   that the server lists no identity for `mallory@example.com`, and offers
   the identity of Alice. Click **Cancel**. The server must have no new
   submission and no copy of the message. The composer stays open.
3. Do the same again with the second time of the menu, and click **Try to
   Send**. The server must hold the message until that time, with the address
   of Alice as the envelope sender. The From header must stay
   `mallory@example.com`.

The log must show no error of evolution-jmap.

The scenario starts the mock with `--max-delayed-send 86400`, so the server
offers scheduled send. Use a `jmap-mockd` that has this option. If the
`jmap-mockd` of your build tree does not have it, set `GUI_SCENARIO_MOCKD` to
a `jmap-mockd` that has it.

The mock has a fixed clock. Thus the scenario compares `sendAt` with the
time of the mock, not with the local time.

### `send-other-identity`

One standalone mail account that sends as `mallory@example.com`. The server has
an identity for `alice@example.com` only. The mock runs with
`--submission-checks-mail-from`: like Stalwart, it refuses an envelope sender
that is not the address of the identity. The scenario does these steps and
checks:

1. Write a message and do **File > Send**. A dialog tells that the server lists
   no identity for the address, and offers the identity of Alice. Click
   **Cancel**. The server must have no submission and no copy of the message.
   The composer stays open.
2. Do **File > Send** again and click **Try to Send**. The envelope sender must
   be Alice, and the From header must stay `mallory@example.com`. The message
   on the server must not have the header `X-JMAP-Identity`. The composer
   closes.

The log must show no error of evolution-jmap.

### `send-refused`

The same account. The mock runs with `--reject-mail-from`, so it refuses each
submission as `forbiddenMailFrom`. Send a message with the identity of Alice.
Evolution must show the type and the description of the error of the server.
Click **Continue Editing**. The composer must be open, and no copy of the
message must stay on the server.

### `snooze`

One standalone mail account. The mock offers the snooze extension of Cyrus
and has no mailbox with the role `snoozed`. The scenario does these steps and
checks:

1. In the inbox, open the context menu of a message (the Menu key) and do
   **Snooze > For One Hour**. The server must have a new mailbox with the
   role `snoozed`. The message must be only in that mailbox, and its
   `snoozed.until` must be one hour after the click. The Snoozed folder
   appears in the folder tree, the inbox stays selected, and the message
   leaves the message list.
2. Do **Snooze > Until Next Monday Morning** on the other message. Its
   `snoozed.until` must be a Monday at 09:00 local time, in the next seven
   days.

The log must show no error of evolution-jmap.

The scenario starts the mock with `--snooze-extension`. Use a `jmap-mockd`
that has this option, as for `send-later`. The client calculates the times
from the local clock, so the scenario compares them with the local time.

A right-click does not open the context menu of a message: the AT-SPI
extents of an ETable cell point at the column header. The scenario uses the
Menu key instead (`popup_menu()`).

### `snooze-offline`

One standalone mail account. The mock offers the snooze extension of Cyrus.
The scenario does these steps and checks:

1. Open the context menu of a message. It must have a **Snooze** submenu.
2. Do **File > Work Offline**. The context menu must have no **Snooze**
   submenu.
3. Do **File > Work Online**. The submenu must come back, and
   **Snooze > For One Hour** must move the message to the snoozed mailbox.

The log must show no error of evolution-jmap.

### `contact-photos` and `contact-photo-file`

One collection account with an address book. The server has contacts with a
photo. For each contact, the scenario does these steps and checks:

1. The contact shows in the address book. The scenario reads the vCard of
   the contact from the cache of Evolution (`cache.db`) and checks its
   `PHOTO` line.
2. Select the contact. The preview shows the contact.
3. Change the full name in the contact editor and save. The server must have
   the new name, and the photo on the server must not change.

`contact-photos` has two contacts:

- A photo with an `http:` URI. The cache must have the same URI. The
  scenario serves the image on port 8091 of the local host. The preview must
  not get the image: Evolution 3.52 shows a broken image for it.
- A photo with a `data:` URI. EDS keeps the image in a file of the cache, so
  the cache must have a `file:` URI of a file with the same bytes. The
  preview shows the image.

`contact-photo-file` starts the mock with `--contact-photo-uses-file-uri`, so
the server gives the photo as a `file:` URI. The cache must have no `PHOTO`
line, so Evolution never reads the local file. After the save, the server
must still have its photo entry.

The log must show no error of evolution-jmap.

### `contact-photo-fetch`

One collection account with an address book. The server has one contact
whose photo is an `http:` URI. The scenario serves the image on port 8091 of
the local host and counts every request. It does these steps and checks:

1. Fetch the image directly, before Evolution starts to show the contact.
   The photo server must answer and must log the request. A later "no
   request" result means nothing if the photo server is unreachable.
2. Select the contact and wait 10 seconds. The photo server must log no
   request. Evolution must not download an image that a contact names.
3. The preview must show the placeholder of jmap-ui: the text
   `Externally hosted image` and the URL in full. The photo server must
   still log no request.
4. The server must still have the photo URI.

The log must show no error of evolution-jmap.

### `contact-photo-fetch-switch`

One collection account with an address book. The server has two contacts.
Each contact has a photo at a different `http:` URI on port 8091 of the
local host. The photo server holds its answer for the photo of the first
contact. The scenario does these steps and checks:

1. Select the first contact and click **Load image**. The photo server must
   get the request.
2. Select the second contact. The preview must show the placeholder with the
   URL of the second contact.
3. Let the photo server answer the first request. After 5 seconds, the
   preview must still show the URL of the second contact and its
   **Load image** button. The photo of the first contact must not replace
   it. The photo server must log no request for the second photo.

The log must show no error of evolution-jmap.

### `contact-photo-offline`

One collection account with an address book. A contact has a photo at an
`http:` URI on port 8091 of the local host. The scenario does these steps
and checks:

1. Do **File > Work Offline** and click **Load image**. The preview must
   tell the user to reconnect. The photo server must log no request.
2. Do **File > Work Online**, let the photo server answer 404, and click
   again. The preview must tell that the image did not load.
3. Let the photo server give the photo, and click again. The placeholder
   must go.

The log must show no error of evolution-jmap.

### `vacation`

One mail account in a collection, as the account assistant makes it. The
server has an autoresponder that is on, with two dates, a subject and a
message. The scenario does these steps and checks:

1. Open the account editor (the Menu key on the account in the folder tree,
   then **Properties**) and go to **Vacation Responder**. The check box
   **Send automatic replies** is on, and the page shows the subject and the
   message of the server.
2. Change the subject and click **OK**. The server must have the new
   subject. The other fields must not change, also the two dates.
3. Open the editor again and click **OK** with no change. The state of the
   `VacationResponse` on the server must not change.
4. Open the editor again, clear the check box and click **OK**. The fields
   become insensitive. The server must have `isEnabled` false, with the
   same subject and message.

Before steps 3 and 4, the scenario opens the inbox again. Evolution
disconnects the store after each save in the account editor. The store must
connect again when it opens a folder.

### `vacation-save-close`

One mail account in a collection. The server keeps one active Sieve script
and manages the script of the autoresponder (`--sieve-vacation-script`).
The user script `my-rules` is active, and the autoresponder is off. The
server holds each `VacationResponse/set` for 4 seconds
(`--delay-method VacationResponse/set:4000`). The scenario does these steps
and checks:

1. Open **Vacation Responder** in the account editor. Set the check box
   **Send automatic replies** and click **OK** at once.
2. While the save runs, **Cancel** must not be sensitive, and Escape must
   not close the editor. The editor must close when the save ends.
3. The server must have the autoresponder on, with its subject and message.
   Only the script of the server is active.
4. Open the page again, clear the check box and click **OK** at once, with
   the same checks. The server must have the autoresponder off, and
   `my-rules` is active again.

Evolution must still run, and the log must show no error of evolution-jmap.

### `sharing`

One collection account. The mock has two address books, "Alpha Contacts"
and "Beta Contacts", and a calendar, "Work Calendar". The token of
`--bearer-identity bob-token:bob@example.com` lets the scenario read the
account as bob. The server holds each `Calendar/set` for 3 seconds
(`--delay-method Calendar/set:3000`). The scenario does these steps on the
**Sharing** page of the account editor:

1. Share "Alpha Contacts" with bob, Read-only.
2. Change the share to Read and write.
3. Share "Work Calendar" with bob, Read and write, then remove the share.
4. Remove the share of "Alpha Contacts".
5. Share "Work Calendar" with bob, Read-only, and close the editor with
   **Cancel** while the save is still in flight. The editor must close
   before the save ends.

After each step, the `shareWith` of each object on the server must match
the page. Bob must see only the shared objects, with the rights of the
share. After step 5, the share must arrive at the server, Evolution must
still run, and the page must show the share when it opens again.

With `run.sh --live`, bob signs in with the password from the state file.

### `mail-folder-sharing`

One collection account with two mail folders, "Shared Projects" and
"Private Notes". The token of `--bearer-identity bob-token:bob@example.com`
lets the scenario read the account as bob. The scenario does these steps on
the **Sharing** page of the account editor:

1. Share "Shared Projects" with bob, Read-only.
2. Change the share to Read and write.
3. Remove the share.

After each step, the `shareWith` of each mailbox on the server must match
the page. Read-only gives `mayReadItems` only. Read and write also gives
`mayAddItems` and `mayRemoveItems`. "Private Notes" must stay unshared.
Bob must see only the shared mailbox, with the rights of the share.

With `run.sh --live`, bob signs in with the password from the state file.

### `calendar-colour`

One collection account with contacts and calendars. The server has the
calendar "Team" with a colour. The scenario does these steps and checks:

1. The source of "Team" has the colour of the server.
2. Open **Properties** of "Team", click the colour button, select the
   swatch **Purple** and click **Select**, then **OK**. The source and the
   server must have the colour `#9141ac`.
3. Another client sets a new colour on the server. Open the menu of the
   account in the calendar list and click **Refresh list of account
   calendars**. The source must have the new colour. After 5 seconds, the
   server must still have the new colour: Evolution must not send its old
   colour back.

The refresh reads the list of calendars at once. Push also brings the new
colour after a few seconds: `collection-list-push` checks that path.

The log must show no error of evolution-jmap.

### `collection-list-push`

One collection account with contacts and calendars. The server has the
calendar "Team" with a colour. Nobody clicks a refresh. The scenario does
these steps and checks:

1. The source of "Team" has the colour of the server.
2. Another client renames "Team" to "Team Berlin" and then sets a new
   colour, in two calls. Within 10 seconds, the source of "Team Berlin"
   must have the new colour, and the source selector must show "Team
   Berlin" and not "Team".
3. Another client creates the address book "Suppliers". Within 10 seconds,
   it must have a source.

The collection backend follows the `Calendar` and `AddressBook` changes of
the account. A burst of pushes gives one new listing after 2 seconds of
quiet, at most 8 seconds after the first push.

The log must show no error of evolution-jmap.

### `event-change-future-occurrences`

The account has a daily series that starts yesterday. The occurrence of tomorrow
has a title of its own. The scenario does these steps and checks:

1. Open the occurrence of today and change its title.
2. Save it for **This and Future Instances**.
3. The server must have two series. The old one ends yesterday, and it has no
   entry for tomorrow.
4. The calendar must show tomorrow one time, with the new title.

The log must show no error of evolution-jmap.

### `event-delete-future-occurrences`

The account has a daily series with one guest. The series starts yesterday, and
the guest declined the occurrence of tomorrow. The scenario does these steps
and checks:

1. Delete the occurrence of today with **Delete This and Future Occurrences**.
   On the server, the series must end before today.
2. Go to tomorrow. The calendar must show no occurrence, and the server must
   have no entry for it.

The log must show no error of evolution-jmap.

### `event-future-occurrences-time-zone`

The account has four daily series in time zones. One has the old zone name
`US/Eastern`, which the container does not have. The scenario does these steps
and checks:

1. Change the title of the series in Berlin for **This and Future Instances**.
   On the server, the new series must start today and keep the time zone.
2. Delete the series in New York with **Delete This and Future Occurrences**. On
   the server, it must end before today. The same for the series in `US/Eastern`.
3. Delete a series with a count from its first occurrence on. The server must
   not keep the event.
4. The calendar must show only the new series today.

The scenario does all steps, also after a wrong result. The log must show no
error of evolution-jmap.

### `event-occurrence-edit-conflict`

The account has a daily series that starts yesterday. The scenario does these
steps and checks:

1. Open the occurrence of today. The test then changes the description of the
   series on the server, and the calendar refreshes. The open editor still shows
   the old description.
2. Change the title and save with **This Instance Only**. On the server, the
   occurrence must have the new title and the new description.
3. Do both steps again, but the test changes the description of the occurrence.

The log must show no error of evolution-jmap.

### `event-occurrence-edit-offline`

The account connects through `fault_proxy.py` and has two daily series that
start yesterday. In the first one, the occurrence of today has a title of its
own. The scenario does these steps and checks:

1. Open the occurrence of today of the first series. The test then changes the
   description of that series on the server, and the calendar refreshes.
2. Stop the proxy, so that the server is not reachable. Change the description
   in the open editor and save.
3. Change the title of the occurrence of today of the second series and save
   with **This Instance Only**. The test changes the same title on the server.
4. Start the proxy again. On the server, the first occurrence must have the
   description of the user. The second one must keep the title that the test set.
   The two series must not change.

### `event-changed-occurrence-goes`

The account has two daily series that start yesterday. Today has a title of its own in
each one. The scenario does these steps and checks:

1. Another client undoes the change of the first series. The calendar must show today
   with the title of the series.
2. The user deletes the occurrence of today in the second series. The calendar must not
   show it, and tomorrow it must show both series.

The log must show no error of evolution-jmap.

### `event-save-occurrence-twice`

The account has a daily series in Tokyo that starts yesterday. The scenario does
these steps and checks:

1. Open the occurrence of today, change the title and click **Save** with **This
   Instance Only**. The editor stays open, and it must show the new title.
2. Change the title again and click **Save and Close**. On the server, only the
   occurrence of today must have a title of its own, and it must be the second one.

The log must show no error of evolution-jmap.

### `event-offline-edit-of-changed-day`

The account has a daily series in Tokyo that starts yesterday. The scenario does
these steps and checks:

1. Open the occurrence of today. Another client gives today a description of its own,
   and the calendar refreshes. The editor stays open.
2. Stop the server, change the title and save **This Instance Only**. The calendar must
   show the new title, and the server must not change.
3. Start the server. Today must have the title of the user and the description of the
   other client. The calendar must show the changed day one time.

### `event-move-back-offline`

The account has two calendars, and one event in the first one. The scenario does these
steps and checks:

1. Stop the server. Move the event to the second calendar and back, and change its title.
   The server must not change.
2. Another client gives the event a description.
3. Start the server. The event must be in the first calendar with the same id. It must
   have the title of the user and the description of the other client.

### `event-answer-from-calendar`

The calendar has six invitations: two single events and four series. Most of the series have a
day with a title of its own. The user answers each one with "Send RSVP" in the context menu of
the calendar. The scenario does these steps and checks the events on the server:

1. Accept one event and decline the other. The declined event must leave the calendar.
2. Accept a series. The changed day must get the answer too, and keep its title.
3. Give a tentative answer to one day of a series, accept a changed day, and decline a day. The
   other days must have no answer. The declined day must leave the series.
4. Accept the day that has the tentative answer. The server must have the second answer.

The server must get exactly one request to tell the organizer for each answer.

### `event-answer-from-mail`

The Inbox has four mails about meetings, and the server has the event of each one. In three of
them, the user is a guest of only one day of a series. The scenario opens each mail, clicks its
button and checks the event on the server:

1. Accept the invitation to one day. The event must have the answer and no changed day.
2. Update from the cancellation of that day. The event must go.
3. Update from the cancellation of a different day. The event must stay as it is.
4. Decline a series that has a changed day with no answer. The request to the server must also
   have the answer for that day, and must keep the title of that day.

### `event-colour`

One collection account with contacts and calendars. The server has the
event "Probe Colour Event". The scenario does these steps in the event
editor and checks the event on the server after each save:

1. Click the colour button and the swatch orangered. The event must have
   the colour `orangered`.
2. Click the colour button and the swatch teal. The event must have the
   colour `teal`.
3. Click the colour button and **None**. The event must have no colour.

The editor shows the colour button only when the calendar offers a colour
for each event. The log must show no error of evolution-jmap.

### `new-mail-no-refresh`

One mail account with the Inbox open. The account connects through its own
`live_proxy.py`, so the scenario can drop the network. The mock serves
WebSocket and closes a WebSocket that sends nothing for 45 seconds
(`--websocket-idle-limit 45`). Another client adds each new message with
`Email/set`. The scenario does these steps and checks:

1. Wait for 60 seconds with no action. The keep-alive pings must hold the
   WebSocket open. A new message must show in the message list.
2. The relay drops all traffic of Evolution for 50 seconds, with no close.
   A message arrives during the drop. After the drop, that message and a
   new message must show, and the log must show a new WebSocket connection.
3. SIGSTOP stops each Evolution process for 70 seconds, longer than the idle
   limit. This is a stand-in for a suspend and resume. A message arrives
   during the stop. After SIGCONT, that message and a new message must show,
   and the log must show a new WebSocket connection.

Each message must show within 60 seconds, with no manual refresh. Each
fallback to HTTP in the log must have a return to WebSocket after it. The log
must show no warning or error of evolution-jmap before the faults, and no
error after them.

With `--live`, set `GUI_SCENARIO_FREEZE_SECONDS` to longer than the WebSocket
idle limit of the server. `GUI_SCENARIO_IDLE_SECONDS` sets the length of step
1, and `GUI_SCENARIO_DROP_SECONDS` sets the length of the drop. Each subject
then has a tag of the run.

To send each message over SMTP, set these variables too. The scenario then
sends each message with implicit TLS, as this user, to the user of the
account. It does not check the certificate.

| Variable | Meaning |
|---|---|
| `GUI_SCENARIO_SMTP_URL` | `smtps://host:port` of the submission service |
| `GUI_SCENARIO_SMTP_USER` | The sender, also the SMTP user name |
| `GUI_SCENARIO_SMTP_PASSWORD` | The password of the sender |

With the two-server lab (`docs/two-server-lab.md`), `alice@a.test` sends
through `mail.a.test`, and that server sends to `mail.b.test` over SMTP. On
the lab host:

```console
$ GUI_SCENARIO_JMAP_URL=http://127.0.0.1:18580 \
  GUI_SCENARIO_USER=bob@b.test GUI_SCENARIO_PASSWORD=... \
  GUI_SCENARIO_SMTP_URL=smtps://127.0.0.1:18465 \
  GUI_SCENARIO_SMTP_USER=alice@a.test GUI_SCENARIO_SMTP_PASSWORD=... \
  GUI_SCENARIO_IDLE_SECONDS=660 GUI_SCENARIO_FREEZE_SECONDS=900 \
  ci/gui-scenario/run.sh --live new-mail-no-refresh
```

Stalwart closes a WebSocket after 10 minutes with no message from the
client. The lab relay closes a connection after 10 minutes with no traffic.

### `two-server-mail-and-invite`

Two instances at the same time, `--live` only: alice on the first server and
bob on the second. Each account is a collection with mail and calendars.

1. Alice writes a message to bob in the composer and sends it. Bob's message
   list must show it, and bob's server must have one copy in the Inbox.
2. Alice makes a meeting in her server calendar with bob as attendee, and
   saves it. Bob selects the invitation mail, picks his server calendar and
   clicks **Accept**. The invitation must say that the meeting went to that
   calendar as accepted. Bob's server must have one copy, with bob accepted.
3. Alice's server must show bob as accepted, and alice's meeting editor must
   show bob as **Accepted**.

The log of each instance must show no error of evolution-jmap. At the end,
each side removes its copy of the meeting from its server.

The server of bob must not file the invitation by itself (Stalwart does that
only when alice is in the address book of bob). Bob then answers from the
mail, as most users do.

### `two-server-mail-matrix`

Two instances, `--live` only, as `two-server-mail-and-invite`. Alice does
each case in the composer. Bob's server copy must have the bytes of alice's
Sent copy, except the fields that a server adds in transit
(`ci/two-server-lab/rawcompare.py`, also used by `ci/two-server-lab.sh
mail-matrix`). The cases:

1. `html`: an HTML message with an inline image (the **Image…** tool).
   Bob's copy must have the image with the same bytes, and the HTML must
   refer to its `cid`.
2. `attach`: a 1 MB and a 25 MB attachment (**Add Attachment…**), one
   message each. The decoded part must have the bytes of the file. Bob's
   preview must show the attachment bar.
3. `non-ascii`: a non-ASCII subject, sender name and recipient name. Bob's
   server and bob's message list must show them decoded.
4. `thread`: bob replies to alice (**Reply to Sender**), and alice forwards
   the reply to bob. Each server must have the three messages in one thread.
5. `bcc`: alice sends to bob with carol as Bcc. Bob's copy must have no Bcc
   field and no address of carol. The submission of alice must deliver to
   carol too.
6. `send-later`: **File > Send Later > Custom Time…** with a time two
   minutes ahead. Alice's server must hold the message, and bob's server
   must get it only at that time.

`GUI_SCENARIO_CASES=html,bcc` runs only these cases.
`GUI_SCENARIO_BCC_ADDRESS` sets the Bcc address (default: carol on the
server of bob). The scenario opens the file choosers with real clicks: a
chooser that runs inside an AT-SPI action call blocks the key events.

### `two-server-invite-matrix`

Two instances, `--live` only. Alice is the organizer in her calendar, and bob
answers in the invitation mail. The cases:

1. `answers`: alice makes three meetings. Bob answers them with
   **Accept**, **Tentative** and **Decline**. Alice's server and alice's
   meeting editor must show each answer.
2. `time-change`: alice moves the accepted meeting one hour later and sends
   the update. Bob's server must have the new start, and bob's message list
   must show the update.
3. `cancel`: alice deletes the tentative meeting and sends the
   cancellation. Bob's server must keep no live copy.
4. `cancel-declined`: alice deletes the declined meeting. The transcript
   tells if bob gets a cancellation.
5. `recurring`: alice makes a meeting that repeats daily three times, and
   bob accepts the series. Alice moves the second occurrence one hour later
   (**This Instance Only**) and deletes the third occurrence with
   **Delete and Send Notice**. Bob's server must have one copy, with the
   new start of the second occurrence and the third occurrence excluded.
6. `same-server`: alice invites bob and a colleague on her own server to
   one meeting. Bob accepts in Evolution, and the colleague accepts over
   JMAP. Alice's server and meeting editor must show both answers, and
   each side must have one copy. Set `GUI_SCENARIO_COLLEAGUE_USER` and
   `GUI_SCENARIO_COLLEAGUE_PASSWORD` to the colleague's account (for
   example `dave@a.test` of the lab).

A case that fails does not stop the next case; the scenario fails at the
end. `GUI_SCENARIO_CASES` selects cases; the cases 2 to 4 need the
meetings of `answers`.

The scenario also runs with Cyrus as bob's server
(`ci/two-server-lab-cyrus.sh`, JMAP at `http://127.0.0.1:18580/jmap/`).
Push is off for a Cyrus account before 3.14, so bob refreshes the Inbox
while he waits for a mail.

### `two-server-sharing`

Two instances, `--live` only. Alice and a colleague (`dave`) use the same
server, and bob uses the other server. Set `GUI_SCENARIO_COLLEAGUE_USER` and
`GUI_SCENARIO_COLLEAGUE_PASSWORD` to the account of the colleague. Before
Evolution starts, the colleague shares the default calendar (the **Editor**
level of the Sharing page) and the default address book (**Read and
write**) with alice, and adds bob to the address book. Then the server of
the colleague files an invitation of bob in that calendar. The cases:

1. `invite`: bob invites the colleague in his Evolution. The colleague's
   server must have one copy. Alice's Evolution must show the meeting in the
   shared calendar within 60 seconds, by push. If it does not, the case
   fails, and alice refreshes the shared calendar from its context menu.
   Alice's own calendar must have no copy. The transcript names the items
   of the context menu of the meeting. When Evolution offers **Accept**,
   alice accepts, and bob's server must show the colleague as accepted.
   Otherwise the colleague must stay "needs-action" on both servers.
2. `appointment`: alice makes an appointment in the shared calendar. The
   colleague's server must have one copy, and alice's own calendar none.
3. `book`: alice switches to the Contacts view and makes a contact in the
   shared address book. The colleague's server must have one copy, and
   alice's own address book none.

At the end, the colleague removes the shares, the card, the contact and the events.

### `two-server-shared-mailbox`

Two instances, `--live` only: `alice` and `dave`, both on the first server
of the two-server lab. Give dave as the second instance
(`GUI_SCENARIO_JMAP_URL_2` is the first server) and also as
`GUI_SCENARIO_COLLEAGUE_USER`. Bob on the other server sends a mail over
the SMTP port of his server: set `GUI_SCENARIO_SMTP_URL` (`smtp://`, with no
authentication) and `GUI_SCENARIO_SMTP_USER` (the address of bob). Before
Evolution starts, dave makes a folder `Team <number>` and shares it and his
Inbox with alice (the **Editor** level of the Sharing page). Then:

1. Alice's folder tree shows both folders under **Shared** and dave.
2. Bob mails dave while both Evolutions show the Inbox of dave. Dave's
   server must have one copy in the Inbox, and alice's account none. Both
   Evolutions must show the message.
3. Alice marks the message **Important**. Dave's server must have `$seen`
   and `$flagged`, and dave's Evolution must show the star.
4. Dave moves the message to `Team`. Alice's Evolution must show the move.
5. Alice marks the message **Unimportant** and moves it back to dave's
   Inbox. Dave's Evolution must show it there with no star.

A change that does not show within 60 seconds fails its case. The scenario
then refreshes the folder and checks again. At the end, dave removes the
shares, the folder and the message.

### `two-server-delegation`

Two instances, `--live` only, as `two-server-sharing`: `alice` on the first
server of the two-server lab, `bob` on the other server, and the colleague
`dave` on the server of alice. Before Evolution starts, dave makes alice his
delegate: he shares his default calendar and his Inbox with her (the
**Editor** levels of the Sharing page). The identity of alice has the
address of dave as an alias. Evolution finds the attendee that a delegate
answers for by the addresses of the identities. Then:

1. Bob invites dave to a meeting in his Evolution.
2. Alice refreshes the calendar of dave, opens his Inbox under **Shared**,
   selects the invitation and clicks **Accept**. The invitation must find
   the copy in the calendar of dave.
3. Dave's server must show dave as accepted, with alice as `sentBy`, and no
   participant for alice. Dave's calendar has one copy, alice's own calendar
   none.
4. Bob's server must get one answer for dave, with `SENT-BY` on the
   `ATTENDEE` line, and must show dave as accepted.

With `GUI_SCENARIO_CASES=no-alias`, the identity of alice has no alias.
At the end, dave removes the shares, the card and the events.

### `mail-password-auth`

One mail account with a user name, against a mock that needs a password
(`--basic`). The scenario does these steps and checks:

1. Answer the dialog **Mail authentication request** with the password, with
   **Remember password** on. The folder tree and the message list then show
   the Inbox message of the mock.
2. Quit Evolution and start it again in the same profile. The new process
   must call the server without a new question. The password comes from the
   secret store.

Each other scenario uses an account with no user name, which needs no
password.

### `account-wizard-password-choice`

No account at the start. The mock publishes OAuth 2.0 metadata
(`--oauth2`) and needs a password (`--basic`). The scenario uses
**File > New > Collection Account** and does these steps and checks:

1. Enter the address and the server `http://127.0.0.1:8090`, and look up
   only JMAP. The wizard must find two results.
2. The list must show **JMAP account (OAuth 2.0)** on and
   **JMAP account (password)** off.
3. Clear the OAuth 2.0 result, set the password result, and finish.
4. The collection source must have the authentication method `none` and
   no `[JMAP OAuth2]` group. Answer the password question of the account.
5. The address book and the calendar of the collection must have the
   method `none`. The calendar must connect with the password, and no
   second password question must show.
6. The wizard must also make a JMAP mail account and transport, and an
   identity with the address. The Inbox of the account must show in the
   folder tree.

The wizard makes mail sources only when a result asks for them. The JMAP
result asks for the mail account and the transport, as the Exchange result
of evolution-ews does. The mail account or the collection can ask for the
password first.

### `first-run-mail-account`

No account at the start. The mock needs a password (`--basic`). The
scenario uses **File > New > Mail Account** as `docs/USER-GUIDE.md` tells
a Stalwart user, and accepts each other default:

1. Type the address on the Identity page. Keep the lookup of the mail
   server on.
2. On Receiving Email, select `JMAP`. The user name must be the address.
   Enter the server `127.0.0.1` and the port of the mock, and clear TLS.
3. Click Next on each page, then Apply.
4. Answer the password question, with "remember" on.
5. Check the items of `ci/gui-scenario/FIRST-RUN.md`: the sources, the
   Inbox and a message, the address book and the calendar, a new contact
   and a new event on the server, a restart with no question, and the logs.

With `--live`, the same steps run against a real server.

### `first-run-accounts-add`

The same assistant steps and checks as `first-run-mail-account`. The
assistant opens from the other path:

1. Select **Edit > Accounts**. The window "Evolution Accounts" opens.
2. Click **Add**, then select **Mail Account**. The menu of Add is not in
   the AT-SPI tree, so the scenario types its mnemonic `M`.
3. After the password question, the window must list the new account.
   Click **Close**.

### `first-run-collection-oauth2`

No account at the start. The mock publishes OAuth 2.0 metadata, approves
each sign-in at once (`--oauth2`), and also accepts a password (`--basic`).
The scenario uses **File > New > Collection Account** and accepts each
default:

1. Type the address and, in "Advanced Options", the server. Keep each
   lookup on, and click "Look Up".
2. The OAuth 2.0 result must be on, and the password result must be off.
   Click Next and Finish.
3. No password question must show. The collection must have a
   `[JMAP OAuth2]` group, and the calendar must connect with OAuth 2.0.
4. Check the items of `ci/gui-scenario/FIRST-RUN.md`, as
   `first-run-mail-account` does.

The scenario runs on the mock only. A real server asks the user to sign
in on its own web page.

## Write a scenario

A scenario is a Python file in `ci/gui-scenario/scenarios/`. It calls
`main(setup, run)` from `ci/gui-scenario/scenario.py`. Three optional arguments
of `main()` change the start: `component` is the Evolution view to open
(default `mail`), `mock_args` are more arguments for `jmap-mockd`, and
`instances` names two or more Evolution instances that run at the same time.

- `setup()` runs before Evolution starts. Write the source files and the
  server state here (for example `write_standalone_mail_account()` and
  `Jmap().create_mailbox()`).
- `run()` runs after Evolution starts. Do the user steps and the checks here.

With `instances`, each instance runs `setup()` and `run()` in its own
session. `INSTANCE` is the name of the instance, and `component` can be a
dict from that name to the view. To wait for the other instance, call
`tell(name, value)` on one side and `wait_peer(name)` on the other side.
`wait_peer()` returns the value, and fails at once when the other instance
has ended.

Obey these rules:

- Check the server state with the `Jmap` class. Do not check pixels.
- Use `wait_for()` for each check. Evolution writes to the server some
  seconds after the user action.
- Use `menu_item()` for menu commands. It does the action from a child
  process, because some actions run a modal dialog before they return.
  A path can name submenus, for example `"File/New/Mail Message"`. Give the
  title of a window as the second argument to use the menu bar of that
  window, for example of a composer.
- To write more than one mail account, give each account its own `key` in
  `write_standalone_mail_account()`.
- To open the account editor, use `write_collection_mail_account()`. On
  **OK**, the editor writes the server of a standalone account again from
  the address of the account. This is a known problem.
- In the composer, find the **To** field by its name `"To:"`. Find the
  **Subject** field with `labelled_field()`.
- Use `confirm()` for a confirmation dialog.
- Use `select_folder()` to select a folder. The AT-SPI action "activate"
  opens the folder but does not select the row. Evolution then disables the
  folder commands, for example **Expunge**.
- Give `user` to `write_standalone_mail_account()` for an account that needs
  a password, and start the mock with `--basic`. Answer the password dialog
  with `authenticate()`. An account with no user name needs neither.
- Use `select_source()` to select a calendar or an address book. It moves
  the cursor of the source selector, as `select_folder()` does.
- The registry and the factories log to `dbus.log`. Give `log="dbus.log"` to
  `expect_log()` and `expect_no_errors()` to check that log.
- Call `screenshot()` at each step that a human must see.
- Use `double_click()` to open an item in its editor, and `window()` to find
  the editor. The fields of the editors have no name: find a field by its
  text with `text_field()`, and type with `set_text()`. `set_text()` uses
  key events, because the contact editor ignores a text that AT-SPI sets.
- Use `type_password()` to type into a password field.
- Under Wayland, AT-SPI key events do not reach the application. There,
  `set_text()` and `type_password()` set the text through AT-SPI, and the
  contact editor keeps Save disabled. Steps that send other keys do not work.
  Set `GUI_SCENARIO_TEXT_INPUT` to `keys` or `atspi` to choose the method;
  the default is `atspi` in a Wayland session and `keys` otherwise.
