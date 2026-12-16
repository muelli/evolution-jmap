# Two-server lab

The lab has two Stalwart servers. Each server has its own domain. Users on
one server send mail to users on the other server over SMTP. No mail can
leave the lab.

| Server | Domain | Accounts |
|---|---|---|
| `mail.a.test` | `a.test` | `alice@a.test`, `dave@a.test` |
| `mail.b.test` | `b.test` | `bob@b.test`, `carol@b.test` |

## Requirements

- A Linux host with Docker, `iptables` and `python3`.
- Root access on that host.

With `LAB_ENGINE=podman`, the lab runs in rootless podman. Then you do not
need root access, Docker or `iptables`. The internal network of the lab has
no route out, and `test` makes sure of this. Do not use `sudo` in this mode:

```
LAB_ENGINE=podman ci/two-server-lab.sh up
LAB_ENGINE=podman ci/two-server-lab.sh test
```

## Commands

Run the script on the Docker host:

```
sudo ci/two-server-lab.sh up      # start the lab
sudo ci/two-server-lab.sh test    # do the checks
sudo ci/two-server-lab.sh status  # show the containers and the ports
sudo ci/two-server-lab.sh down    # stop the lab, keep the data
sudo ci/two-server-lab.sh reset   # delete all data, then start again
sudo ci/two-server-lab.sh mail-matrix     # mail cases between the servers
sudo LAB_CAL_AGENT=/path/to/cal-agent ci/two-server-lab.sh invite-matrix
sudo LAB_CAL_AGENT=/path/to/cal-agent ci/two-server-lab.sh sharing-matrix
sudo LAB_CAL_AGENT=/path/to/cal-agent ci/two-server-lab.sh mixed-matrix
```

The first `up` makes the servers and the accounts. This takes approximately
20 seconds. The next `up` uses the same data.

## What `test` checks

1. The DNS stub gives the MX, SRV and autoconfig records.
2. `alice@a.test` sends a message to `bob@b.test`. The message goes over
   SMTP from `mail.a.test` to `mail.b.test`. `Email/query` finds it in the
   inbox of `bob@b.test`.
3. The servers cannot open a TCP connection to the internet (ports 25, 465,
   587, 2525 and 443). The servers cannot resolve names outside the lab.
   The servers do not relay mail.
4. Mail to an address outside the lab does not leave. The server keeps it in
   the queue or sends a failure report to the sender.

The script prints `test: PASS` or `test: FAIL`. The exit status is 0 for a
pass.

## Mail matrix

`mail-matrix` sends these messages between the servers. You can give case
names (for example `mail_bcc`) to do only those cases.

| Case | Checks |
|---|---|
| `mail_plain` | Plain text, `alice` to `bob` and `bob` to `alice`. |
| `mail_html_inline` | HTML with an inline image (`cid:`). `bob` gets the image part with the same bytes. |
| `mail_attachments` | Attachments of 1 KB, 1 MB, 10 MB and 25 MB. The decoded part has the same SHA-256. |
| `mail_non_ascii` | Non-ASCII subject, names and body. The decoded names are the same. |
| `mail_reply_forward` | A reply and a forward. All three messages are in one thread on each server. |
| `mail_bcc` | `carol` is in Bcc. The copy of `bob` has no Bcc field and no address of `carol`. |
| `mail_send_later` | `FUTURERELEASE` with `HOLDFOR=45`. The message arrives after 45 seconds, not before. |
| `mail_bounce` | Mail to an unknown user. The sender gets a delivery status notification with status 5.1.x. |
| `mail_oversize` | A message of approximately 42 MB. Server `b` accepts 40 MiB (`LAB_B_MAX_SIZE`). The sender gets a notification with status 5.2.x or 5.3.x. |

The matrix sends as the Evolution JMAP provider sends: it uploads the
message, imports it into Drafts with `Email/import`, then sends it with
`EmailSubmission/set`. The message has the same fields as the message that
the composer gives to the transport, also the Bcc field.

Each case compares the bytes that the sender uploaded with the bytes of the
copy that the recipient got. The compare does not include these fields,
because servers add them in transit: `Received`, `Return-Path`,
`Delivered-To`, `Authentication-Results`, `Received-SPF`, `ARC-*`,
`DKIM-Signature` and `X-Spam-*`. All other fields and the body must be
the same. The output gives the names of the fields that were added.

Before the cases, the matrix changes three settings. It sets the size limit
of server `b`. It sets the upload quota of both servers to 1 GB: by default,
Stalwart lets an account upload 50 MB in each hour. It turns off the
throttle "Sender address to recipient": by default, a server accepts 25
messages in each hour from one domain to one address. The matrix sends more
than these limits. The matrix
restarts a server if a setting changes.

## Invite matrix

`invite-matrix` sends meeting invitations from `alice@a.test` to
`bob@b.test` (the other server, iMIP over SMTP) and `dave@a.test` (the same
server). Each user changes the calendar through `cal-agent`, the example
program of the `jmap-cal-sync` crate. It uses the same code as the
Evolution calendar backend: iCalendar to JSCalendar, then `CalendarEvent/set`
with `sendSchedulingMessages`. Build it and give its path in
`LAB_CAL_AGENT`:

```
cargo build --release -p evolution-jmap-cal-sync --example cal-agent
```

The steps are: request, accept, tentative, decline, time change, a weekly
event with one moved and one cancelled instance, a counter proposal and a
cancellation. After each step, the matrix reads the event of each user
with `CalendarEvent/get`. It checks that each user has one copy and that
the organizer sees the answer of each attendee. It also counts the iMIP
messages and checks the `method` parameter of the `text/calendar` part.

JMAP has no method that sends a counter proposal. Thus `bob` sends the
`COUNTER` as an iMIP message (RFC 6047).

## Sharing matrix

`sharing-matrix` tests delegation and sharing. You can give case names (for
example `case_shared_mailbox`) to do only those cases. Each case gives the
rights of a level of the Sharing page of Evolution (`shareWith`, RFC 9670),
and removes the shares at the end.

| Case | Steps and checks |
|---|---|
| `case_delegation` | `carol` shares her calendar and all her mailboxes with `bob` (same server). `alice` invites `carol`. `bob` sees the invitation mail in the inbox of `carol` and the event in the calendar of `carol`. `bob` accepts for `carol` through `cal-agent` with `SENT-BY` on the attendee, then changes to tentative with JMAP only (`sentBy`). `alice` sees each answer and gets one `REPLY` each time. The `REPLY` must name `bob` in `SENT-BY` (RFC 5546 3.2.3). |
| `case_shared_calendar` | `dave` shares his calendar and his address book with `alice` (same server). Each adds a card that the other sees. `bob` invites `dave`: the event is in the shared calendar, and `alice` sees it there. `alice` accepts for `dave`. `alice` adds an event to the calendar of `dave`. |
| `case_shared_mailbox` | `bob` shares his inbox and a new folder with `carol` (same server). `alice` sends mail to `bob`. `carol` sees the same message. `carol` sets a flag, `bob` moves the message, `carol` moves it back. Each user sees each change, and there is one copy only. |

The card that `alice` adds to the address book of `dave` is for `bob`.
Thus the server of `dave` puts the invitation of `bob` in the calendar
without an answer. `carol` adds `alice` to her address book for the same
reason.

## Mixed matrix

`mixed-matrix` does the cases of the mail matrix and of the invite matrix
again. `bob@b.test` uses the protocols of a client without JMAP: IMAPS,
SMTP submission (port 465), CalDAV and CardDAV (HTTPS). `alice@a.test` and
`dave@a.test` use JMAP. You can give case names (for example `mail_bcc`,
`invite_matrix`, or `mail` for all mail cases). The invite cases need
`LAB_CAL_AGENT`.

The client of `bob` does the same steps as Evolution:

- To send, it sends the message over SMTP without the Bcc field, then
  stores the full message in the Sent folder with IMAP `APPEND`.
- To read, it gets the message with IMAP `FETCH BODY.PEEK[]`.
- Stalwart gives `calendar-auto-schedule` in the `DAV` header. Thus the
  Evolution CalDAV backend lets the server send the iTIP messages. To
  answer an invitation, the client changes `PARTSTAT` and writes the event
  with `PUT`. If the event is not in the calendar, the client writes the
  event from the invitation mail.
- It sends a counter proposal as an iMIP message over SMTP.

Mail cases in both directions: plain, HTML with an inline image, non-ASCII,
attachments (1 MB and 25 MB from `bob`), reply and forward, Bcc. Only
`alice` sends later (`FUTURERELEASE`); Evolution keeps a later SMTP message
in its local Outbox. `bob` sends to an unknown user on server `a` and gets
a delivery status notification in his inbox. Server `b` refuses an
over-size message from `bob` at submission.

The invite cases are the cases of the invite matrix. Each check of `bob`
reads his calendar with a CalDAV `REPORT` and his iMIP mails with IMAP.
One more case adds `alice` to the address book of `bob` with CardDAV.
Then the server of `bob` puts the next invitation of `alice` in his
calendar, and `bob` answers with a `PUT` on that event. At the end, `bob`
removes the card.

## A different client

Each case has a send step and checks. The checks read both accounts with
JMAP. To test a different client (for example two Evolution instances), do
the send step in that client and keep the checks.

The GUI scenario `two-server-mail-and-invite` runs two Evolution instances,
alice and bob, against the lab: a message, then a meeting that bob accepts.
`two-server-mail-matrix` and `two-server-invite-matrix` do the mail and the
invite cases in the two Evolutions and keep the byte compare and the server
checks.
See "Two Evolutions at the same time" in `docs/gui-scenario-tests.md`.

To run the mail matrix with `alice` on JMAP and `bob` on stock IMAP and SMTP
of server `b`, add these settings. SMTP signs in as `bob` on port 587:

```console
$ GUI_SCENARIO_MAIL_IMAP_URL_2=imap://127.0.0.1:18514 \
  GUI_SCENARIO_MAIL_SMTP_URL_2=smtp://bob%40b.test@127.0.0.1:18587 \
  ci/gui-scenario/run.sh --live two-server-mail-matrix
```

The scenario gives the Sent and Drafts folders of the server to the IMAP
account. Stalwart names its Sent folder "Sent Items".

## Network

The servers and the DNS stub are on an internal Docker network
(`172.30.53.0/24`). This network has no route out. An `iptables` rule also
drops all traffic from this network to other addresses. An nginx container
gives the client ports on the host:

| Port on the host | `mail.a.test` | `mail.b.test` |
|---|---|---|
| JMAP, CalDAV, CardDAV (HTTP) | 18480 | 18580 |
| HTTPS | 18443 | 18543 |
| Submission (587) | 18487 | 18587 |
| Submissions (465) | 18465 | 18565 |
| IMAP (143) | 18414 | 18514 |
| IMAPS (993) | 18493 | 18593 |
| Autoconfig (HTTP, port 80) | 18408 | 18508 |

The DNS stub is on port 18453 (TCP and UDP).

IMAP on port 143 and submission on port 587 have no TLS. There, a client
signs in with a plain text password, as Evolution does with "No
encryption". Submission asks for `PLAIN` or `LOGIN` authentication. The
`up` command sets this on each server.

The servers give `https://mail.a.test/...` and `https://mail.b.test/...` in
the JMAP session. A client outside the lab must use the host ports above.

## Passwords

The script makes a random password for each account. It writes them to
`/var/lib/two-server-lab/passwords` (root only), or to
`~/.local/state/two-server-lab/passwords` with `LAB_ENGINE=podman`. Each line is
`name=password`. The admin accounts are `admin-a` and `admin-b`. Their user
name is `admin`.

## Settings

Environment variables change the defaults:

| Variable | Default |
|---|---|
| `LAB_ENGINE` | `docker` (`podman` for a lab with no root) |
| `LAB_STATE` | `/var/lib/two-server-lab` (`$XDG_STATE_HOME/two-server-lab` with podman) |
| `LAB_STALWART_IMAGE` | `docker.io/stalwartlabs/stalwart:v1.2.3` |
| `LAB_SUBNET` | `172.30.53` |
| `LAB_A_PORT_BASE`, `LAB_B_PORT_BASE` | `18400`, `18500` |
| `LAB_DNS_PORT` | `18453` |
| `LAB_BIND` | all host addresses |
| `LAB_PREFIX` | `twolab` (names of containers and networks) |
| `LAB_B_MAX_SIZE` | `41943040` (SMTP size limit of server `b`, set by the matrix) |
| `LAB_CAL_AGENT` | `cal-agent` (path of the program for `invite-matrix`, `sharing-matrix` and `mixed-matrix`) |

## Server B on Cyrus

`ci/two-server-lab-cyrus.sh` makes the same lab with Cyrus IMAP as server
`b`. It uses rootless podman, so it needs no root access and no Docker.
Server `a` is Stalwart. Server `b` is the Cyrus image of
`ci/cyrus-oracle.sh` (Cyrus 3.13.8), with Postfix as its MX.

```
ci/two-server-lab-cyrus.sh up            # start the lab
ci/two-server-lab-cyrus.sh test          # alice@a.test to bob@b.test
ci/two-server-lab-cyrus.sh mail-matrix   # the mail cases above
ci/two-server-lab-cyrus.sh down          # stop the lab
ci/two-server-lab-cyrus.sh reset         # delete all data, then start again
```

The script publishes these ports on `127.0.0.1` only:

| Port | Use |
|---|---|
| 18480 | JMAP of server `a` (session at `/jmap/session`) |
| 18580 | JMAP of server `b` (session at `/jmap/`) |
| 18501 | web admin of the Cyrus image |
| 18514 | IMAP of server `b` |
| 18525 | SMTP of server `b`, with no authentication |

Server `b` keeps no data: each start makes it again. The passwords are in
`~/.local/state/two-server-lab-cyrus/passwords`. Cyrus accepts each
password for `bob@b.test` and `carol@b.test`.

The script sets up server `b` as follows:

- `b.test` is not the default domain of Cyrus. Cyrus 3.13 gives a user of
  the default domain an identity with an empty email address, and it does
  not support `Identity/set`. Then a client cannot send.
- The Cyrus image gives the owner rights on the top folder of a user in a
  domain only. The script gives the owner all rights on each folder over
  IMAP.
- Postfix refuses an unknown recipient at `RCPT TO`. It sends all mail that
  is not for `b.test` to server `a`.
- The SMTP size limit of Postfix is `LAB_B_MAX_SIZE`.
- Postfix sends mail from port 18525 to all recipients, so that a client
  with IMAP and SMTP (for example stock Evolution) can send as `bob`.

The byte compare also leaves out `X-Cyrus-Session-Id` and `X-Sieve`. Cyrus
adds them at delivery.

To run the mail matrix through two Evolutions, with `alice` on JMAP and
`bob` on stock IMAP and SMTP, add these settings to the command of
"Two Evolutions at the same time" in `docs/gui-scenario-tests.md`:

```console
$ GUI_SCENARIO_MAIL_IMAP_URL_2=imap://127.0.0.1:18514 \
  GUI_SCENARIO_MAIL_SMTP_URL_2=smtp://127.0.0.1:18525 \
  ci/gui-scenario/run.sh --live two-server-mail-matrix
```

To run the invite matrix with `bob` on stock IMAP, SMTP and CalDAV, also
give the calendar collection of `bob` on server `b`:

```console
$ GUI_SCENARIO_MAIL_IMAP_URL_2=imap://127.0.0.1:18514 \
  GUI_SCENARIO_MAIL_SMTP_URL_2=smtp://127.0.0.1:18525 \
  GUI_SCENARIO_CALDAV_URL_2=http://127.0.0.1:18580/dav/calendars/user/bob@b.test/Default/ \
  ci/gui-scenario/run.sh --live two-server-invite-matrix
```

Cyrus schedules for the CalDAV calendar (RFC 6638), so Evolution sends no
iTIP mail for it.

To run the shared calendar and address book cases (`two-server-sharing`),
give `dave@a.test` as the colleague of alice:

```console
$ GUI_SCENARIO_COLLEAGUE_USER=dave@a.test \
  GUI_SCENARIO_COLLEAGUE_PASSWORD=... \
  ci/gui-scenario/run.sh --live two-server-sharing
```

Stalwart sends no push to alice when the shared calendar of `dave`
changes, so the scenario waits 60 seconds and then refreshes it.

To run the shared mailbox cases (`two-server-shared-mailbox`), give
`dave@a.test` as the second instance and as the colleague, and send the
mail of bob over the SMTP port of server `b`:

```console
$ GUI_SCENARIO_JMAP_URL_2=http://127.0.0.1:18480 \
  GUI_SCENARIO_USER_2=dave@a.test GUI_SCENARIO_PASSWORD_2=... \
  GUI_SCENARIO_COLLEAGUE_USER=dave@a.test \
  GUI_SCENARIO_COLLEAGUE_PASSWORD=... \
  GUI_SCENARIO_SMTP_URL=smtp://127.0.0.1:18525 \
  GUI_SCENARIO_SMTP_USER=bob@b.test \
  ci/gui-scenario/run.sh --live two-server-shared-mailbox
```

Stalwart sends no push to alice when a shared mailbox of `dave` changes.
Then a new message and the move by dave show at alice only after a refresh.

To run the delegation cases (`two-server-delegation`), give `dave@a.test`
as the colleague of alice, as for `two-server-sharing`:

```console
$ GUI_SCENARIO_COLLEAGUE_USER=dave@a.test \
  GUI_SCENARIO_COLLEAGUE_PASSWORD=... \
  ci/gui-scenario/run.sh --live two-server-delegation
```

Evolution adds no `SENT-BY` to the answer of a delegate, so the `sentBy`
checks fail.
