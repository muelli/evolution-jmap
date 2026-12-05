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
