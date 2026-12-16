<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# What a first run must do

A first-run scenario starts from an empty profile. It adds a JMAP account as
a new user does and accepts each default. It changes only the values that
`docs/USER-GUIDE.md` tells the user to enter. After the setup, each item
below must be true.

The other scenarios start from account files that they write themselves.
They do not test the setup of an account.

## The paths

| Path | Scenario |
|---|---|
| File > New > Mail Account, password | `first-run-mail-account` |
| File > New > Collection Account, password only | `first-run-collection-account` |
| File > New > Collection Account, password next to OAuth 2.0 | `account-wizard-password-choice` (partly) |
| File > New > Collection Account, OAuth 2.0 | `first-run-collection-oauth2` |
| Edit > Accounts > Add > Mail Account, password | `first-run-accounts-add` |
| File > New > Collection Account, IMAP and SMTP SRV records too | `account-wizard-imap-smtp-lookup-too` (partly) |

`account-wizard-imap-smtp-lookup-too` serves its own DNS stub. With
`run.sh --live`, the stub gives the SRV records in the domain of the live
account, as for a real host.

## The checklist

1. **No unexpected question.** A password account asks for the password
   one time. An OAuth 2.0 account asks for no password. No keyring window
   shows.
2. **The sources are JMAP.** The collection has the backend `jmap`. The
   mail account and the mail transport have the backend `jmap` and the
   authentication method of the collection. The address book and the
   calendar have the backend `jmap`.
3. **Mail loads.** The Inbox shows in the folder tree, and a message opens.
4. **Contacts and calendars load.** The address book and the calendar
   connect to the server.
5. **Changes reach the server.** A new event and a new contact save, and
   the server has them.
6. **A restart needs no new sign-in.** After a restart, Evolution asks no
   question and the Inbox loads.
7. **The log is clean.** No log has a refused sign-in. No module of
   evolution-jmap logs a warning or an error.

## Coverage of the `first-run-*` scenarios

All seven items, in `first_run.py`. For item 5, the scenario selects the
first address book and the first calendar of the account, makes a contact
and an event, and asks the server for them. `first-run-mail-account` and `first-run-accounts-add` do the
steps of the mail assistant in `mail_assistant.py`.

Item 7 has one known exception: the registry cancels the first sign-in of
a new collection and signs in again at once. The cancelled request logs a
warning. The scenario accepts only the lines of that cancel.

Evolution causes the second sign-in, not evolution-jmap:

1. The collection asks for credentials, because it has no token yet.
2. The mail account cannot sign in for the same reason. Evolution then
   asks the credentials prompter for the mail account too
   (`mail_ui_session_authenticate_sync` in `e-mail-ui-session.c`).
3. One prompt gives the token for both requests. The prompter sends it to
   the collection.
4. The mail account signs in with it. Then Evolution sends the same
   credentials to the collection again
   (`mail_ui_session_try_credentials_sync`).
5. EDS cancels the running sign-in of step 3 and starts a new one
   (`e_backend_schedule_authenticate`).

This is the code of Evolution 3.56 and EDS 3.56. A D-Bus monitor on a run of
`account-wizard-imap-smtp-lookup-too` shows both `InvokeAuthenticate` calls
from the Evolution process.
