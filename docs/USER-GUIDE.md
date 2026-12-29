<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# User guide: adding and using a JMAP account in Evolution

This guide tells end users how to use JMAP with Evolution.

## Install the package

Install one package format. Then restart Evolution so that it loads the modules again.

Debian or Ubuntu (`.deb` release asset):

```bash
sha256sum --check --ignore-missing SHA256SUMS
gh attestation verify evolution-jmap_*_$(dpkg --print-architecture).deb --repo muelli/evolution-jmap
sudo apt install ./evolution-jmap_*_$(dpkg --print-architecture).deb
evolution --force-shutdown
```

`gh attestation verify` needs GitHub CLI authentication (`gh auth login` or
`GH_TOKEN`). If you have no authentication, use the cosign steps in
`docs/verifying-artifacts.md`.

Fedora: releases do not include an `.rpm`. Build one with `ci/rpm.sh` (see
`docs/PACKAGING.md`). Then do this:

```bash
sudo dnf install ./build-rpm/*.rpm
evolution --force-shutdown
```

## Add a Fastmail account (OAuth)

Use this procedure for Fastmail and for other servers that support OAuth 2.0.
You do not need a pre-registered client. The module registers itself with the
server through OAuth dynamic client registration (RFC 7591), which Fastmail
offers. You can set up OAuth 2.0 only through the lookup in this procedure.
The manual server settings page does not support it.

1. Open Evolution and add a new mail account.
2. On the identity page, enter your Fastmail address.
3. Click `Look Up Account Details`.
4. Pick the `JMAP` result.
5. On `Receiving Email`, make sure that the settings are as follows:
   - `Server`: `api.fastmail.com`
   - `Port`: `443` (or blank, which means the default HTTPS port)
   - `Username`: your Fastmail address
   - `Authentication`: `OAuth 2.0`
   - `Use a secure connection (TLS)`: enabled
6. Sign in and give consent in the browser.
7. Return to Evolution and finish the setup.

If the lookup does not offer OAuth for the server, use `Password` or
`API Token` authentication.

## Add a Stalwart account (password)

Use this procedure for Stalwart and for other servers that use password or
API token sign-in.

1. Open Evolution.
2. Start to add a new mail account.
3. Select the account type `JMAP`.
4. Enter these settings:
   - `Server`: the address of your Stalwart server (for example `<stalwart-ip>`)
   - `Port`: `443` for HTTPS, or your custom port
   - `Username`: your Stalwart login
   - `Authentication`: `Password` (or `API Token`)
   - `Use a secure connection (TLS)`: enabled. The module accepts plain HTTP
     only for a loopback address (`127.0.0.1`, for local tests).
5. Continue and save the account.

The account setup module writes these settings into the account source:

- `[Authentication] Host` from `Server`
- `[Authentication] User` from `Username`

The collection backend reads these settings. It uses them to create the mail,
calendar and address book sources.

## What you see after setup

A working JMAP account appears as one account with three service areas:

- mail folders and send/receive
- contacts (address books)
- calendars

## Token rejected: what to expect

If the server revokes or rejects an OAuth token, Evolution asks you to sign in again.

Mail uses separate receive and send services. A rejected token can therefore
cause one consent prompt for each service. This is the normal behavior of the
EDS authentication flow. It is not a duplicate-account bug.

If the prompts repeat and sign-in never succeeds, treat this as an error. Capture the debug logs.

## Certificates of a private CA

A company or home server can have a certificate from its own certificate authority (CA). The module trusts the CAs that are installed on the computer, as the IMAP and CalDAV accounts of Evolution do.

To install a CA:

1. Get the CA certificate in PEM format from the server administrator.
2. On Debian or Ubuntu, copy it to `/usr/local/share/ca-certificates/` with a name that ends in `.crt`. Then run `sudo update-ca-certificates`.
3. On Fedora, copy it to `/etc/pki/ca-trust/source/anchors/`. Then run `sudo update-ca-trust`.
4. Log out and log in again. Evolution reads the CAs one time, when it starts, and its background services continue to run when you close the window.

The module does not offer to trust a single certificate that it cannot verify. Install the CA instead.

## Trailing-dot server names

The module removes one trailing dot from a server name. For example, it treats `api.fastmail.com.` as `api.fastmail.com`.

You do not need to change existing accounts.

## JMAP-only features

### Vacation autoresponder

Open the account settings. Look for the `Vacation Responder` page of the JMAP account. On this page, you can enable automatic replies. You can also set optional start and end dates, a subject and a message.

### Server filters

Open the account settings. Look for the `Server Filters` page of the JMAP account.

This feature needs server support. If the server does not offer it, the page shows a message and stays empty.

The top list shows every filter script on the server and which one is active. Use `Add`, `Rename`, `Remove`, `Activate` and `Deactivate` to manage scripts.

Most users only need the rules list below it. It manages one script named `evolution-jmap`:

- Use `Add` to create a rule. Pick a condition, such as `Subject contains`, and an action, such as `Move to`.
- Use `Edit` to change a rule. Use `Remove` to delete it.
- Use `Move Up` and `Move Down` to change the order rules run in.
- Use `Enable` and `Disable` to turn a rule on or off without deleting it.

Turn on `Edit as text` to write the script by hand instead of using the rules list. If a script was changed outside Evolution and no longer matches the rules list, the page shows it as text until it matches again.

Use `Check` to test a script on the server. `Check` never saves the script.

Use `Edit in External Editor` to edit the script text in another program. Evolution picks the program in this order: the External Editor plugin's own command, then `$VISUAL`, then `$EDITOR`. If none of these is set, Evolution shows a message and does not open the script. It does not fall back to a desktop default handler for text, because Evolution cannot then tell when you are done editing. The program must run until you close the file. For gedit, for example, set `gedit --wait`. If the program fails, the page shows a message.

A Flatpak of Evolution cannot start the programs of your computer by default. To use one of them, for example gedit, do these steps:

1. Give the Flatpak the permission, and set the program:

   ```bash
   flatpak override --user --talk-name=org.freedesktop.Flatpak org.gnome.Evolution
   flatpak override --user --env=VISUAL='flatpak-spawn --host gedit --wait' org.gnome.Evolution
   ```

2. Quit Evolution, run `flatpak kill org.gnome.Evolution`, and start Evolution again.

With this permission, Evolution can run each program of your computer. The sandbox then gives no protection. To take the permission back, run `flatpak override --user --no-talk-name=org.freedesktop.Flatpak org.gnome.Evolution`.

`Activate`, `Deactivate`, `Rename`, `Add` and `Remove` take effect at once. You do not need to click `OK` in the account editor for these. `Activate` first checks the script and refuses a broken one. A script's text saves on its own soon after you stop typing, once it parses. `OK` still saves anything not yet sent; `Cancel` cannot undo a change already sent.

### Aliases

The addresses that your account can send from are its identities on the server. Evolution adds them to the aliases of the account, so that you can select them in the `From` line of a new message. An answer to an invitation also finds you when the invitation went to one of these addresses.

This occurs when Evolution connects to the account, and then with each refresh of the account (every hour, if you did not change that). To see the list, open the account editor and go to the `Identity` page.

- An alias that you add yourself always stays.
- An alias that you remove does not come back.
- When the server drops an address, only an alias that came from the server goes away.
- A change in the alias list does not change the server.

An identity for all addresses of a domain (`*@example.com`) does not become an alias. Add the addresses that you use yourself.

### Sending from an address without an identity

A JMAP server has a list of identities: the addresses that your account can send from. If the From address of a message is not in that list, Evolution asks before it sends the message. This applies to `Send` and to `Send Later`.

The dialog offers the identities of the account:

- `Try to Send` sends the message with the identity that you choose. The From address of the message does not change. Delivery failure reports go to the address of the identity.
- `Cancel` leaves the message unsent in the composer.

The server decides if it accepts the message. If it refuses, Evolution shows the error of the server.

Evolution does not ask when it cannot read the identities, for example when you are offline and did not connect before. It then sends the message with the first identity of the account and does not change any address.

### Scheduled send

In the composer, open `File`, then `Send Later`. The menu offers these presets, the earliest time first:

- `In One Hour`
- The next local `08:00`, `12:00`, `18:00` and `21:00`. The menu labels each one Today, Tomorrow or a weekday name.
- The next workday (Monday to Friday) at `09:00`

If a time in the menu is out of date because the composer was open for a long time, Evolution does not schedule the message. It updates the menu and asks you to choose again.

The menu is enabled only if both conditions are true:

- The selected From account is a JMAP account.
- The server advertises delayed-send support (`maxDelayedSend > 0`).

### Snooze

In the context menu of a message list, use the `Snooze` presets. While you are offline, the menu has no `Snooze` item.

Snooze needs the Cyrus snooze capability. Stalwart and Fastmail do not offer it, so the menu has no `Snooze` item for their accounts. This is the expected behavior.

On these servers, you can use an appointment as a reminder. In the context menu of the message, use `Create` > `Create an Appointment`.

### Externally hosted contact photos

A contact can keep its photo on a web server instead of in the contact. The address book preview then shows the text `Externally hosted image` and the full address of the image. The preview does not download the image.

This keeps the owner of that web server from learning when you look at the contact.

Evolution 3.59.1 and later have a new contact editor that removes such a photo each time you save the contact, for each type of account. The photo is then also gone from the server. Evolution 3.56 does not have this problem. To keep the photos, use the old contact editor:

```bash
gsettings set org.gnome.evolution.addressbook use-old-contact-editor true
```

To go back to the new editor, run `gsettings reset org.gnome.evolution.addressbook use-old-contact-editor`.

### Shared mailboxes

A server can grant you access to another user's mailboxes. Evolution shows them as one extra branch per sharing user, under your own mail account, the same way it shows another user's folders over IMAP.

Evolution shows every mailbox the server grants, even one the owner has not marked as subscribed. A grant you have not subscribed to still appears.

Your rights in each shared mailbox can differ from your rights in your own account. Evolution hides an action a mailbox's grant does not allow, such as Create, Delete, Rename or changing a star, label or category.

A read mark (`$seen`) on a shared message is shared state on the message, not a mark kept per person. When you or the owner reads a message in a shared mailbox, every other person with access sees it as read too.

A share does not carry over to a child mailbox you create inside it. It grants only the mailbox itself. A share also does not let you send mail as the owner.

When the owner revokes your access, the shared branch can stay in the folder list until the next push notice or the refresh interval of the account, not sooner. The server already refuses every request for the revoked mailbox; see Known limits.

### Sharing mail folders, address books and calendars

Open the account settings. Look for the `Sharing` page of the JMAP account.

To share an address book of the account, you can also right-click it in Contacts and click `Share…`. For a calendar, right-click it in Calendar. For a mail folder, right-click it in the folder list of Mail. The account settings open on the `Sharing` page, with that address book, calendar or mail folder selected. If the server does not let you share an address book, a calendar or a mail folder, its menu has no `Share…`.

Use this page to share one mail folder, one address book or one calendar with another person:

1. Select a mail folder, an address book or a calendar from the `Item to share` list.
2. Click `Add…`.
3. Enter the person's email address or principal ID, or click `Find…` to search the directory.
4. Select `Read-only` or `Read and write`, then click `Add`.

For a mail folder, `Read-only` lets the person read the messages. `Read and write` also lets the person add and remove messages and set flags. The share grants only the selected folder, not its subfolders. The list shows mail folders only when the server can share them.

To change a person's access, select the person and click `Change…`. To stop sharing with a person, select the person and click `Remove`.

Each change takes effect at once. You do not need to click `OK` in the account editor.

If the server disables directory search, `Find…` shows a message and you must enter the person's principal ID directly. The list then shows raw principal IDs when the server does not return names.

### Show or hide address books and calendars

Evolution does not show an address book or a calendar of the account that has the "subscribed" setting off on the server. For example, an address book that an administrator makes for you can start hidden.

To show or hide one:

1. Open the account settings. Look for the `Subscriptions` page of the JMAP account.
2. Select the check box of an address book or a calendar to show it. Clear the check box to hide it.

Each change takes effect at once. Evolution then refreshes the account, and the address book or calendar appears in Contacts or Calendar, or goes away. A hidden address book or calendar with offline changes that are not on the server yet stays until they are sent. Hiding deletes nothing on the server.

When another person stops sharing an address book or a calendar with you, it goes away. If it has changes that are not on the server, it stays, and Evolution shows a message with the reason. To remove it from this computer, right-click it and select `Delete`. This deletes nothing on the server, and your changes in it are lost.

## Stars, labels and categories

Use the star to flag a message. Use a label to put a message in a category, such as Work or Personal. Evolution offers five built-in labels: Important, Work, Personal, To Do, and Later. You can also add a label with your own name.

Events and contacts have categories instead of labels. Add, rename or clear a category in the event editor or the contact editor.

The server stores a star, a label and a category as a keyword on the message, event or contact. A keyword name is not case sensitive: `Work` and `work` are the same keyword.

### What other mail clients show

Other JMAP and IMAP clients write some keywords under their own names. Evolution keeps every keyword it does not recognize, so nothing is lost when you change one flag or label on a message:

- Thunderbird writes a label as `$label1` to `$label5`. Evolution shows them as its own five labels: Important, Work, Personal, To Do, and Later. Evolution writes the same names.
- Apple Mail writes a colored flag as `$flagged` plus one of `$mailflagbit0` to `$mailflagbit2`. Evolution shows the star and keeps the color bits as labels.
- Fastmail writes a pinned message as `$pinned`. Evolution keeps it as a label.
- Fastmail can also show a label as a folder. A message with such a label then appears in more than one folder. Evolution does not change this when you flag or label the message differently.
- Roundcube writes junk status as `junk` and `nonjunk` tags next to `$junk` and `$notjunk`. Evolution keeps all four.

## Junk mail

### Mark a message as junk

Select one or more messages. Open `Message`, then `Mark As`, then `Junk`, or press Ctrl+J. Evolution asks you to confirm. Then it marks each message as junk and as read, and moves it to the Junk folder of the account. A server that learns from its users, such as Stalwart, learns one time from each mark.

In a shared mailbox, the message goes to the Junk folder of the account that owns it.

The message stays in its folder if the account has no Junk folder, or if your rights do not let you move it. It then has only the junk mark, and you still see it in the folder.

### Take a message out of junk

Select the message in the Junk folder. Open `Message`, then `Mark As`, then `Not Junk`, or press Shift+Ctrl+J. Evolution takes the junk mark away and moves the message back to the folder it came from.

The message goes to the Inbox in these cases:

- The server or another mail program put the message in the Junk folder.
- The folder it came from is not there anymore, or you cannot add messages to it.

You can also drag a message into or out of the Junk folder. If you drag it out, the junk mark goes away, but not if you drag it into the Trash.

### Choose the folders

1. Open `Edit`, then `Accounts`.
2. Select the JMAP mail account, then click `Edit`.
3. Open the `Defaults` page.
4. Change these settings:
   - `Use a Real Folder for Junk`: the folder for messages that you mark as junk. By default, this setting is on, and the folder is the Junk folder of the server. If you turn the setting off, Evolution only sets the mark, and no message moves.
   - `Restore Not-Junk to Folder`: the folder for messages that you take out of junk. By default, this setting is off, and each message goes back to the folder it came from. If you turn it on, each message goes to the folder that you choose. It has an effect only when the first setting is on.
5. Click `OK`.

## Working offline

A JMAP account works offline much like any other Evolution account.

To work offline on purpose, open `File`, then `Work Offline`. Evolution also starts offline on its own when it finds no network.

### What you can read offline

- The folder list and the message list from your last sync.
- A message you already opened.
- A folder you downloaded with `Download messages for offline use` or `Copy folder content locally`.
- Contacts and calendar events you already loaded.

### Keep all mail on your computer

To read all mail offline, also messages that you never opened, do these steps:

1. Open `Edit`, then `Accounts`.
2. Select the JMAP mail account, then click `Edit`.
3. Open the `Receiving Options` page.
4. Select `Synchronize remote mail locally in all folders`.
5. Click `OK`.

Evolution then copies the mail of all folders before it goes offline. The first copy can take a long time on a large account. To copy only some folders, use `Copy folder content locally` in the properties of each folder instead.

### What you can still do, and Evolution sends it later

These actions work offline. Evolution queues each one and sends it to the server once you go back online. You do not need to repeat the action yourself.

- Mark a message read or unread. Flag it. Mark it junk or not junk, which also moves it. Add or remove a label.
- Move or copy a message to another folder.
- Delete a message.
- Empty the trash: right-click the trash folder, then select `Empty Trash`. `File` > `Empty Trash` needs a connection. If another program changes a message in the trash before Evolution sends this, the message stays and shows again.
- Save a draft.
- Create, edit or delete a contact or a calendar event.
- Change the color of a calendar. If the color also changed on the server, the calendar takes the color of the server.
- Delete an address book or a calendar. If you then change the server or the user name of the account, Evolution shows it again and deletes nothing.

A move, a copy and a delete show in the message list right away. You do not need to wait for the next sync to see them.

### If a queued change is refused

Most servers accept a queued change once you go back online. A few refusals are final: for example, you lost the right to change that folder, or the folder no longer exists.

For a final refusal, Evolution undoes the change in the message list and reports the server's reason as a mail error, the same way it reports any other folder error. A move or a copy then shows the message back where it was before you moved or copied it. A flag or a label goes back to what the server has. A deleted message shows again.

A refusal that is not final, such as a full quota or a server that is briefly unreachable, keeps the change queued. Evolution tries again at the next sync.

A message that you saved while offline can be too large for the server. Evolution then shows a warning with the size limit, and the message stays in the folder on this computer only. Copy it to a folder under `On This Computer`, or delete it.

### What needs a connection right away

A few actions need the server at once. Evolution shows an "offline" message or an error instead of queuing these:

- Accepting or declining a meeting invitation.
- Saving the `Server Filters`, `Vacation Responder`, `Delegates` or `Sharing` page. Each page shows "You are offline" when you open it offline, instead of failing only when you save. The page loads its data when Evolution is online again. A page that is already open when Evolution goes offline keeps your changes, and does not save them. Save again when Evolution is online. `Server Filters` saves the text of a script itself then.
- Scheduling a message with `Send Later`. The menu shows "You are offline" and stays disabled until Evolution is online again.

## Known limits

- Snooze works only on servers that offer the Cyrus snooze capability.
- The contact editor of Evolution 3.59.1 and later removes a photo that is stored on a web server; see [Externally hosted contact photos](#externally-hosted-contact-photos).
- Evolution does not show the tasks and memos of the server. The task lists and memo lists in Evolution stay on this computer.
- If the server advertises an `eventSourceUrl`, mail uses JMAP Push.
  If it does not, new mail arrives at the refresh interval of the account.
- On Cyrus, push works only with Cyrus 3.14 or newer, and only over the WebSocket. An older Cyrus blocks all other requests while push is on. Cyrus sends a change up to 60 seconds after it occurs (`jmap_pushpoll`).
- Evolution keeps no local copy of the calendars of other persons. Offline, the `Schedule` page shows `No Information` for each other person. For your own free or busy time, Evolution uses the copy of your calendar on this computer when the server gives no answer.
- To show the free or busy time of another person, the server must find that person by email address. Stalwart turns off these directory lookups by default (`allowDirectoryQueries`). Then the `Schedule` page shows `No Information` for each other person. Ask the server administrator to turn on directory lookups.
- The Delegates page shows a delegate's raw account id instead of its name and email when the server has directory lookups turned off. The server refuses a lookup of another user's principal in that mode.
- A revoked shared mailbox stays in the folder list until the next push notice or refresh of the account. Without JMAP Push, a manual check for new mail does not force this refresh.
- Some servers keep one active filter script at a time. On such a server, turning on the vacation autoresponder deactivates your other active script. Turning the autoresponder off again reactivates it, unless that script was deleted in the meantime; in that case, open `Server Filters` and use `Activate` on another script yourself.

## Logs and debug output

- To find the version that runs, look at the log. Each process logs one line at the `info` level when it loads a module. The line gives the version, the module and the process, for example `evolution-jmap 0.8.1 (0c3cdc913836): jmap-mail loaded in evolution`. The text in parentheses is the git commit. The suffix `-dirty` tells that the build had changes that were not committed. To see these lines, run `journalctl --user -g 'evolution-jmap [0-9]'`.
- A package upgrade replaces the module files, but a process that runs keeps the old modules until it exits. The background services of Evolution (`evolution-source-registry`, `evolution-addressbook-factory`, `evolution-calendar-factory`, `evolution-alarm-notify`) stay after you close Evolution. Each module looks at its file every 5 minutes. When the file is not the file that the process loaded, the process logs one warning, for example `evolution-jmap 0.8.0 (0c3cdc913836): the file /usr/lib/evolution-data-server/camel-providers/libcameljmap.so of jmap-mail was replaced after evolution loaded it. evolution runs the old file until it starts again`. Then log out and in again, or run `evolution --quit` and the `systemctl --user restart` command below and start Evolution again.
- In a Flatpak, `evolution --force-shutdown` does not stop the services of Evolution. After an update of the extension, quit Evolution, run `flatpak kill org.gnome.Evolution` in a terminal, and start Evolution again. The log warning then says `updated or removed` and names this command, because an update takes the old files away.
- Evolution also compares its own version with the version of the account service and of the address book and calendar services that it uses. When a service runs a different version, each Evolution view shows a bar with the versions. To finish the upgrade, do the steps that the bar shows: quit Evolution, run `evolution --force-shutdown` (in a Flatpak, `flatpak kill org.gnome.Evolution`) and start Evolution again. The bar then goes. An account service from a version before 0.8.1 gives no version, so the bar cannot name it.
- To find the version of the installed files, run `strings <file> | grep evolution-jmap` on a module file. For example, `strings /usr/lib/evolution-data-server/camel-providers/libcameljmap.so | grep evolution-jmap`. Give this version in each bug report. For a Flatpak, run `strings "$(flatpak info --show-location org.gnome.Evolution.Extension.evolution-jmap)/files/lib/evolution-data-server/camel-providers/libcameljmap.so" | grep evolution-jmap`.
- Runtime logs go to journald when it is available. Otherwise they go to stderr.
- Each Evolution process reads `EVOLUTION_JMAP_LOG` when it starts. If Evolution is running, close it first.
- To get detailed module logs, restart Evolution with this command:
  `EVOLUTION_JMAP_LOG=debug G_MESSAGES_DEBUG=all evolution`
- The `evolution` command starts only the mail part and the settings pages. The contacts, calendar and account backends are separate processes. The user session starts them, so they do not get a variable that you set on the `evolution` command. To get `trace` logs from all parts, do these steps:

  ```bash
  systemctl --user set-environment EVOLUTION_JMAP_LOG=trace
  evolution --quit
  systemctl --user restart evolution-source-registry evolution-addressbook-factory evolution-calendar-factory
  EVOLUTION_JMAP_LOG=trace evolution
  ```

  When you are done, run `systemctl --user unset-environment EVOLUTION_JMAP_LOG`, then do the `--quit` and `restart` steps again.
- In a Flatpak, there is no journald, and `systemctl` does not find the services. The logs go to stderr. To get `trace` logs from all parts in the file `evolution.log`, quit Evolution and do these steps:

  ```bash
  flatpak kill org.gnome.Evolution
  EVOLUTION_JMAP_LOG=trace flatpak run org.gnome.Evolution 2>evolution.log
  ```

  When you are done, quit Evolution, run `flatpak kill org.gnome.Evolution`, and start Evolution again. To find the version that runs, search the file for `evolution-jmap`.
- To get `trace` logs from only one part, give a filter, for example `EVOLUTION_JMAP_LOG=warn,jmap_blocking=trace`. The value uses the `EnvFilter` syntax of the Rust `tracing-subscriber` crate.
- To find out why a window freezes, start Evolution with `EVOLUTION_JMAP_STALL_MS=200 evolution`. Each time the main loop is blocked for more than 200 ms, the log gets a warning with the duration and the stack of the blocked thread. Use it only to find a problem.
- To watch the live user-session logs, run `journalctl --user -f`.
- A JMAP account sends every request, not only push notifications, over the RFC 8887 WebSocket channel when the server offers it. At the `debug` level, the log has a line "subscribing to JMAP push over WebSocket, on the socket of the requests" when this starts. Push and requests use one socket. If the server refuses a WebSocket connection, for example during a server restart or before one ever worked this session, the log has an `info` line "WebSocket upgrade failed; falling back to HTTP until WebSocket works again". Evolution then uses HTTP and tries the WebSocket again after a short time, waiting longer after each failed retry. When the WebSocket works again, the log has an `info` line "WebSocket works again; requests leave HTTP". A read that waits for an answer over HTTP at that time goes again over the WebSocket at once. Set `EVOLUTION_JMAP_WEBSOCKET=0` (also `false`, `no` or `off`) before you start Evolution to turn WebSocket off and use HTTP requests and EventSource push only, for example to rule it out while you troubleshoot a connection problem.
- At the `trace` level, the log contains the body of each JMAP request and response, over HTTP and over the WebSocket channel. It also contains each push event, over WebSocket or EventSource, and the session document with your accounts and server capabilities. These bodies contain your mail, contacts and calendar events: subjects, addresses, message previews, attachment names and the text of contacts and events.
- The `trace` level also contains the vCard and iCalendar text that Evolution exchanges with the address book and calendar backends. It also contains the arguments of each call into those backends, for example an account or address book id.
- The `trace` level also contains OAuth endpoint names and status, and the size and type of each blob transfer and host lookup. It never contains a secret, a password or a token. A bare level such as `EVOLUTION_JMAP_LOG=trace` raises only this project's own modules, and leaves every other library this project uses at a quiet level.
- Do not add a directive that names a network or TLS library (for example `tungstenite`, `rustls`, `hyper`, `reqwest` or `h2`) unless a developer asks you to. Such a directive can put your password or your sign-in token in the log as plain text.
- Use `trace` only to find a problem. Set the level back to `debug` or lower when you are done.
- Read a `trace` log before you attach it to a bug report. Remove the private data, or send only the lines that show the problem.
- If journald is not available (for example in some containers), start Evolution from a terminal. Read stderr in that terminal.
- The account source files are in `${XDG_CONFIG_HOME:-~/.config}/evolution/sources/`.

## Report a crash

The packages ship the modules without debug info. A backtrace then shows the
names of our functions, but no source files and no lines. Each package has a
debug package that adds the files and lines. Install the debug package of the
same version as the main package:

- Debian or Ubuntu: `sudo apt install ./evolution-jmap-dbgsym_<version>_amd64.ddeb`.
  The `.ddeb` file is a normal Debian package.
- Fedora: `sudo dnf install ./evolution-jmap-debuginfo-<version>.x86_64.rpm`.
- Flatpak: a local build of the extension also installs its debug extension.

gdb finds the debug files of our modules with no settings. To get a backtrace
of Evolution, do these steps:

1. Start Evolution in gdb: `gdb -ex run --args evolution`. For a Flatpak, see
   below.
2. Do the steps that make the crash.
3. When gdb stops, type `thread apply all bt`.
4. Attach the output to the bug report.

In a Flatpak, `evolution` is a script that starts the services and then
`evolution.bin`, so gdb must start `evolution.bin`. For step 1, do this:

1. Start Evolution as usual, then quit it. The services continue to run.
2. Start gdb in the sandbox:

   ```bash
   flatpak run --devel --command=gdb \
     --env=GIO_USE_NETWORK_MONITOR=base \
     --env=WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1 \
     org.gnome.Evolution -ex run --args evolution.bin
   ```

   The start script of the Flatpak sets the same two variables.

The address book, calendar and account services are separate processes. If
one of them crashes and `systemd-coredump` is installed, run
`coredumpctl gdb evolution-addressbook-factory` (or the name of the other
process), then type `thread apply all bt`.

## Uninstall

Debian or Ubuntu:

```bash
sudo apt remove evolution-jmap
evolution --force-shutdown
```

Fedora:

```bash
sudo dnf remove evolution-jmap
evolution --force-shutdown
```

## Troubleshooting

- Check `Server`, `Port` and `Username` first.
- If mail authentication fails, check the account credentials. Also check whether the provider uses OAuth or password authentication.
- If `Send Later` is disabled, make sure that the active From account is a JMAP account. Also make sure that the server supports delayed send.
- If the context menu has no `Snooze` item, check whether you are online and whether your server advertises the snooze capability. Many servers do not. This is not necessarily a bug.

For developer test steps and more diagnostics, see:

- `docs/manual-test-account-setup.md`
- `docs/manual-test-collection-backend.md`
- `docs/manual-test-ui-features.md`
