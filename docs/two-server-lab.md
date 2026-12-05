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

## A different client

Each case has a send step and checks. The checks read both accounts with
JMAP. To test a different client (for example two Evolution instances), do
the send step in that client and keep the checks.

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

The servers give `https://mail.a.test/...` and `https://mail.b.test/...` in
the JMAP session. A client outside the lab must use the host ports above.

## Passwords

The script makes a random password for each account. It writes them to
`/var/lib/two-server-lab/passwords` (root only). Each line is
`name=password`. The admin accounts are `admin-a` and `admin-b`. Their user
name is `admin`.

## Settings

Environment variables change the defaults:

| Variable | Default |
|---|---|
| `LAB_STATE` | `/var/lib/two-server-lab` |
| `LAB_STALWART_IMAGE` | `stalwartlabs/stalwart:v1.2.3` |
| `LAB_SUBNET` | `172.30.53` |
| `LAB_A_PORT_BASE`, `LAB_B_PORT_BASE` | `18400`, `18500` |
| `LAB_DNS_PORT` | `18453` |
| `LAB_BIND` | all host addresses |
| `LAB_PREFIX` | `twolab` (names of containers and networks) |
| `LAB_B_MAX_SIZE` | `41943040` (SMTP size limit of server `b`, set by the matrix) |
| `LAB_CAL_AGENT` | `cal-agent` (path of the program for `invite-matrix`) |
