<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# sieve-rules

Mail filter rules for a rule editor, written as Sieve scripts and read back.

Mail servers filter incoming messages with [Sieve](https://datatracker.ietf.org/doc/html/rfc5228)
scripts. Most people do not want to write a script. They want a list of rules:
"if the subject contains *invoice*, move the message to *Bills*". This crate has
the data types for such rules, and converts them to a script and back.

## What you can use it for

- Add a filter editor to a mail program or a webmail page.
- Write filter scripts from a program or a configuration file.

It makes no difference how the script gets to the server. ManageSieve (RFC 5804),
JMAP (RFC 9661), and a file all work. The evolution-jmap plugin for GNOME
Evolution uses this crate for its server filters.

## What it does

- **Conditions**: sender, recipients, subject, any header field, and size.
- **Actions**: move, copy, mark as read, flag, redirect, and discard.
- **Checks**: `Rule::validate` finds rules that Sieve cannot state, before the
  server does. Text from the user cannot add code to the script.
- **Extensions**: the script asks for the Sieve extensions that it needs.
  `Format::extensions` lists them, so that you can compare them with the server.
- **Changes by hand**: the script contains the rules as comments. `Format::read`
  gives them back only if nobody changed the script. If somebody did, show it as
  text.

## What it does not do

- It does not read scripts of other programs. For that, use a Sieve parser such as
  [sieve-rs](https://crates.io/crates/sieve-rs).
- It has no vacation replies, no `reject`, and no nested conditions.
- It does not upload the script.

## Example

```rust
use sieve_rules::{Action, Combine, Condition, Field, Folder, Format, Op, ReadError, Rule};

// The first two lines of the script. Do not change them later.
const FORMAT: Format = Format::new(
    "Written by Example Mail. Change it in the settings of Example Mail.",
    "example-mail-rules 1",
);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rules = vec![Rule {
        name: "Invoices".into(),
        enabled: true,
        combine: Combine::All,
        conditions: vec![Condition {
            field: Field::Subject,
            op: Op::Contains,
            value: "invoice".into(),
        }],
        actions: vec![
            Action::MarkRead,
            Action::MoveTo(Folder { id: None, name: "Bills".into() }),
        ],
        stop: true,
    }];

    let script = FORMAT.write(&rules)?;
    assert!(script.ends_with(
        r#"if header :contains "subject" "invoice" {
    addflag "\\Seen";
    fileinto "Bills";
    stop;
}
"#
    ));

    // Later: read the script from the server and show the rules.
    assert_eq!(FORMAT.read(&script)?, rules);

    // Somebody changed the script by hand: show it as text.
    let changed = script.replace("stop;", "");
    assert!(matches!(FORMAT.read(&changed), Err(ReadError::Changed)));
    Ok(())
}
```

## Stability

`Format::read` compares every byte. If a new version of this crate writes a
different script for the same rules, it cannot read the scripts that are already on
servers. Such a change is a breaking change, and the changelog tells about it.

## License

AGPL-3.0-or-later. The `LICENSE` file has the full text.
