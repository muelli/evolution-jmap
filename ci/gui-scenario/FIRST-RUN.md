<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: GPL-3.0-or-later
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
| File > New > Collection Account, password | `account-wizard-password-choice` (partly) |
| File > New > Collection Account, OAuth 2.0 | not yet |
| Edit > Accounts > Add | not yet |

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

## Coverage of `first-run-mail-account`

Items 1, 2, 3, 4, 6 and 7. Item 5 is not yet in the scenario.

Item 7 has one known exception: the registry cancels the first sign-in of
a new collection and signs in again at once. The cancelled request logs a
warning. The scenario accepts only the lines of that cancel.
