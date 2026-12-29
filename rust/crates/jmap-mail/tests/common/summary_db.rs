// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Access to the `folders.db` of Camel from outside of Camel.

use std::path::Path;
use std::process::Command;

/// Runs `statement` on `db` through a second connection, as another process would.
///
/// `{inbox}` stands for the table with the rows of the folder `Inbox`, and
/// `{work}` for the one of the folder `Work`. The name of the first one is
/// `Inbox` up to EDS 3.56, and `messages_<folder_id>` in newer versions.
pub fn sql(db: &Path, statement: &str) {
    let status = Command::new("python3")
        .args([
            "-c",
            "import sqlite3,sys\n\
             c=sqlite3.connect(sys.argv[1],isolation_level=None)\n\
             new=any(r[1]=='folder_id' for r in c.execute('PRAGMA table_info(folders)'))\n\
             q='SELECT folder_id FROM folders WHERE folder_name=?'\n\
             table=lambda n:'messages_%d'%(c.execute(q,(n,)).fetchone() or 0) if new else n\n\
             s=sys.argv[2]\n\
             for n in ('Inbox','Work'):\n\
             \x20key='{%s}'%n.lower()\n\
             \x20s=s.replace(key,table(n)) if key in s else s\n\
             c.execute(s)",
        ])
        .arg(db)
        .arg(statement)
        .status()
        .expect("python3 starts");
    assert!(status.success(), "{statement} failed");
}
