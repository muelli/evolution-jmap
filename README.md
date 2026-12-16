# evolution-jmap

Use your JMAP account in [GNOME Evolution](https://gitlab.gnome.org/GNOME/evolution).
JMAP is a modern protocol for mail, contacts and calendars. Servers such as
[Fastmail](https://www.fastmail.com/) and [Stalwart](https://stalw.art/) offer it.
With this add-on, one JMAP account in Evolution gives you your mail, your
address books and your calendars.

Screenshots and videos are on the [project website](https://muelli.github.io/evolution-jmap/).

## What you get

- **Mail, contacts and calendars** from one account, set up in one step.
- **New mail at once.** The server tells Evolution about changes, so you do
  not wait for the next check.
- **Easy sign-in.** For Fastmail, Evolution finds the server and signs you in
  through your browser. You do not need an app password.
- **Work offline.** Read your mail without a network. Evolution sends your
  changes when you are online again.
- **Out of office.** Set up automatic replies in the account settings.
- **Server filters.** Edit the Sieve filter scripts of your account, with
  syntax highlighting and completion.
- **Send later.** Write a message now and let the server send it at the time
  you choose.
- **Shared mailboxes and delegates.** See the mailboxes that other people
  share with you. Let a colleague work with your mail, calendar and contacts.
- **Stars, labels and categories** that stay in step with other mail clients.

Some features need support from your server. The
[user guide](docs/USER-GUIDE.md) tells you which ones.

## Status

The add-on works with Fastmail and Stalwart in daily use. [NEWS.md](NEWS.md)
lists the releases and their changes. Read the
[known limits](docs/USER-GUIDE.md#known-limits) before you start.

## Install

You need Ubuntu 26.04 or newer, or another system with Evolution 3.56 or newer.

On Ubuntu, install the package from our signed APT repository. The
[install steps](docs/apt-repository.md) take about a minute. The fingerprint of
the repository signing key is:

```
41FC C42D D98E DAB7 3131  7DA4 E5A7 D513 5E2D 3305
```

You can choose final releases only, release candidates too, or a new package
for each change. The [project website](https://muelli.github.io/evolution-jmap/)
shows how.

On other systems, build the add-on from its source. See
[docs/DEVELOPING.md](docs/DEVELOPING.md).

After the install, restart Evolution.

## Add your account

1. In Evolution, add a new mail account.
2. Enter your email address and click `Look Up Account Details`.
3. Pick the `JMAP` result and follow the steps.

If the lookup does not find your server, enter it yourself. The
[user guide](docs/USER-GUIDE.md) has the steps for Fastmail, Stalwart and
other servers.

## Get help

- Read the [troubleshooting section](docs/USER-GUIDE.md#troubleshooting) of
  the user guide.
- To report a problem, open an
  [issue](https://github.com/muelli/evolution-jmap/issues). Tell us your
  server and your Evolution version. The user guide tells you how to
  [collect logs](docs/USER-GUIDE.md#logs-and-debug-output). Read a log before
  you attach it, because it can contain your mail.

## Contribute

- [docs/DEVELOPING.md](docs/DEVELOPING.md): build, test and the structure of
  the code.
- [docs/ROADMAP.md](docs/ROADMAP.md): what comes next.
- [docs/PACKAGING.md](docs/PACKAGING.md): for distribution packagers.
- [docs/verifying-artifacts.md](docs/verifying-artifacts.md): check that a
  release is genuine.
- [docs/SECURITY-AUDITS.md](docs/SECURITY-AUDITS.md): the security audits and
  their fixes.

## License

AGPL-3.0-or-later. See [REUSE.toml](REUSE.toml) and [LICENSES/](LICENSES/).
