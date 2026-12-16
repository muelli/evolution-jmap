# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The reader of the soak run: user actions in Evolution, and a count of the failed ones.

A failed action is a reader error, and the run continues. Thus one AT-SPI
timeout while Evolution is busy does not end a run of 24 h. When a number of
actions in a row fail, Evolution most likely does not respond any more, and
the run ends with the last error.
"""

# At most about 25 s of AT-SPI timeout for each AT-SPI call of an action.
ERRORS_IN_A_ROW = 10


class Reader:
    """Do `act` once for each step, and count the actions and the errors.

    `recoverable` holds the exception types of a failed action. `report` gets
    the error count and the text of each error. `failure` is the exception
    type that ends the run after `limit` errors in a row.
    """

    def __init__(self, act, recoverable, report, failure, limit=ERRORS_IN_A_ROW):
        self.act = act
        self.recoverable = recoverable
        self.report = report
        self.failure = failure
        self.limit = limit
        self.actions = 0
        self.errors = []
        self.in_a_row = 0

    def step(self):
        try:
            self.act()
        except self.recoverable as error:
            self.errors.append(str(error))
            self.in_a_row += 1
            if self.in_a_row >= self.limit:
                raise self.failure(f"{self.in_a_row} reader actions in a row failed; the last error: {error}") from error
            self.report(len(self.errors), str(error))
            return
        self.in_a_row = 0
        self.actions += 1
