// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeSet;

use crate::rule::one_line;
use crate::{Action, Combine, Condition, Error, Field, Folder, Op, ReadError, Rule};

const RULE_PREFIX: &str = "# rule ";

/// The script format of one application.
///
/// A script starts with two comment lines: a note for people, and a marker that
/// identifies the format. Each rule is one comment line with the rule as JSON,
/// and then the Sieve code for it:
///
/// ```sieve
/// # Written by Example Mail. Change it in the settings of Example Mail.
/// # example-mail-rules 1
/// require ["fileinto"];
///
/// # rule {"name":"Invoices","enabled":true, ... }
/// if header :contains "subject" "invoice" {
///     fileinto "Invoices";
/// }
/// ```
///
/// Do not change the note or the marker later. [`Format::read`] accepts only
/// scripts with the same two lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Format<'a> {
    note: &'a str,
    marker: &'a str,
    mailboxid: bool,
}

impl<'a> Format<'a> {
    /// Makes a format from its note and its marker, without the `# `.
    ///
    /// Each is one line of text. The marker must be different from the markers of
    /// other applications.
    pub const fn new(note: &'a str, marker: &'a str) -> Self {
        Self {
            note,
            marker,
            mailboxid: false,
        }
    }

    /// Sets whether the server has the `mailboxid` extension (RFC 9042). If it
    /// has, the script finds a folder by its ID first, then by its name. Off by
    /// default.
    #[must_use]
    pub const fn mailboxid(self, supported: bool) -> Self {
        Self {
            mailboxid: supported,
            ..self
        }
    }

    /// Writes the rules as one Sieve script. The server runs them in this order.
    ///
    /// Gives the first problem if a rule is not valid. See [`Rule::validate`].
    pub fn write(&self, rules: &[Rule]) -> Result<String, Error> {
        for line in [self.note, self.marker] {
            if line.is_empty() || one_line(line).is_err() {
                return Err(Error::InvalidFormat);
            }
        }
        rules.iter().try_for_each(Rule::validate)?;

        let mut script = format!("# {}\n# {}\n", self.note, self.marker);
        let extensions = self.extensions(rules);
        if !extensions.is_empty() {
            let list: Vec<String> = extensions.into_iter().map(quoted).collect();
            script.push_str(&format!("require [{}];\n", list.join(", ")));
        }
        for rule in rules {
            let json = serde_json::to_string(rule).expect("a rule has only text and flags");
            script.push_str(&format!("\n{RULE_PREFIX}{json}\n"));
            if rule.enabled {
                script.push_str(&self.block(rule));
            }
        }
        Ok(script)
    }

    /// Reads the rules back from a script of [`Format::write`].
    ///
    /// Gives the rules only if the script is byte for byte the script that
    /// [`Format::write`] gives for them, with [`Format::mailboxid`] on or off.
    /// Each other change by hand gives [`ReadError::Changed`].
    ///
    /// A script from which a user removed each `:mailboxid` argument and its
    /// `require` thus reads as not changed. The next write can add them again.
    pub fn read(&self, script: &str) -> Result<Vec<Rule>, ReadError> {
        let mut lines = script.lines();
        for expected in [self.note, self.marker] {
            let line = lines.next().and_then(|line| line.strip_prefix("# "));
            if line != Some(expected) {
                return Err(ReadError::NotManaged);
            }
        }
        let mut rules = Vec::new();
        for json in lines.filter_map(|line| line.strip_prefix(RULE_PREFIX)) {
            let index = rules.len();
            let rule: Rule =
                serde_json::from_str(json).map_err(|_| ReadError::UnknownRule(index))?;
            rule.validate()
                .map_err(|error| ReadError::InvalidRule(index, error))?;
            rules.push(rule);
        }
        let unchanged = [self.mailboxid, !self.mailboxid]
            .into_iter()
            .any(|supported| self.mailboxid(supported).write(&rules).as_deref() == Ok(script));
        if unchanged {
            Ok(rules)
        } else {
            Err(ReadError::Changed)
        }
    }

    /// The Sieve extensions that the script for these rules needs, sorted.
    ///
    /// Compare them with the extensions of the server before you upload the
    /// script. In JMAP, these are the `sieveExtensions` of the account (RFC 9661).
    pub fn extensions(&self, rules: &[Rule]) -> BTreeSet<&'static str> {
        let enabled = rules.iter().filter(|rule| rule.enabled);
        let mut extensions = BTreeSet::new();
        for action in enabled.flat_map(|rule| &rule.actions) {
            match action {
                Action::MoveTo(folder) | Action::CopyTo(folder) => {
                    extensions.insert("fileinto");
                    if matches!(action, Action::CopyTo(_)) {
                        extensions.insert("copy");
                    }
                    if self.id_of(folder).is_some() {
                        extensions.insert("mailboxid");
                    }
                }
                Action::MarkRead | Action::Flag => {
                    extensions.insert("imap4flags");
                }
                Action::Redirect { keep: true, .. } => {
                    extensions.insert("copy");
                }
                Action::Redirect { keep: false, .. } | Action::Discard => {}
            }
        }
        extensions
    }

    fn id_of<'f>(&self, folder: &'f Folder) -> Option<&'f str> {
        folder.id.as_deref().filter(|_| self.mailboxid)
    }

    /// The `if` block of an enabled rule.
    fn block(&self, rule: &Rule) -> String {
        let mut block = format!("if {} {{\n", test(rule));
        // `fileinto` uses the flags that are set when it runs.
        let (flags, others): (Vec<&Action>, Vec<&Action>) = rule
            .actions
            .iter()
            .partition(|action| matches!(action, Action::MarkRead | Action::Flag));
        for action in flags.into_iter().chain(others) {
            block.push_str(&format!("    {};\n", self.statement(action)));
        }
        if rule.stop {
            block.push_str("    stop;\n");
        }
        block.push_str("}\n");
        block
    }

    fn statement(&self, action: &Action) -> String {
        match action {
            Action::MoveTo(folder) => self.fileinto("", folder),
            Action::CopyTo(folder) => self.fileinto(":copy ", folder),
            Action::MarkRead => format!("addflag {}", quoted("\\Seen")),
            Action::Flag => format!("addflag {}", quoted("\\Flagged")),
            Action::Redirect { address, keep } => {
                let copy = if *keep { ":copy " } else { "" };
                format!("redirect {copy}{}", quoted(address))
            }
            Action::Discard => "discard".to_owned(),
        }
    }

    fn fileinto(&self, copy: &str, folder: &Folder) -> String {
        let id = match self.id_of(folder) {
            Some(id) => format!(":mailboxid {} ", quoted(id)),
            None => String::new(),
        };
        format!("fileinto {copy}{id}{}", quoted(&folder.name))
    }
}

/// The Sieve test for all conditions of a rule.
fn test(rule: &Rule) -> String {
    let tests: Vec<String> = rule.conditions.iter().map(condition_test).collect();
    match (tests.as_slice(), rule.combine) {
        ([], _) => "true".to_owned(),
        ([only], _) => only.clone(),
        (many, Combine::All) => format!("allof({})", many.join(", ")),
        (many, Combine::Any) => format!("anyof({})", many.join(", ")),
    }
}

/// The Sieve test for one valid condition.
fn condition_test(condition: &Condition) -> String {
    let value = quoted(&condition.value);
    let (not, comparison) = match condition.op {
        Op::Contains => ("", ":contains"),
        Op::NotContains => ("not ", ":contains"),
        Op::Is => ("", ":is"),
        Op::Matches => ("", ":matches"),
        Op::Over => return format!("size :over {}K", condition.value),
        Op::Under => return format!("size :under {}K", condition.value),
    };
    let address = |fields: &str| format!("{not}address :all {comparison} {fields} {value}");
    let header = |field: &str| format!("{not}header {comparison} {} {value}", quoted(field));
    match &condition.field {
        Field::From => address("\"from\""),
        Field::To => address("\"to\""),
        Field::Cc => address("\"cc\""),
        Field::ToOrCc => address("[\"to\",\"cc\"]"),
        Field::Subject => header("subject"),
        Field::Header(name) => header(name),
        // `validate` permits only the two operators above for a size.
        Field::Size => "false".to_owned(),
    }
}

/// A Sieve quoted string (RFC 5228 Section 2.4.2).
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}
