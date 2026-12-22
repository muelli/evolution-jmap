// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Check that `jmap-mockd --help` describes every option that it accepts.

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Command, Output};

const MOCKD_SOURCE: &str = include_str!("../src/bin/jmap-mockd.rs");
const HOSTILE_SOURCE: &str = include_str!("../src/hostile.rs");

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jmap-mockd"))
        .args(arguments)
        .output()
        .expect("run jmap-mockd")
}

fn help() -> String {
    let output = run(&["--help"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).expect("UTF-8 help")
}

/// Returns the options of the arms of the argument `match` in `main`.
fn parser_options() -> BTreeSet<&'static str> {
    let start = MOCKD_SOURCE
        .find("match argument.as_str() {")
        .expect("the argument match");
    let length = MOCKD_SOURCE[start..]
        .find("other => usage(")
        .expect("the arm for an unknown argument");
    let parser = &MOCKD_SOURCE[start..start + length];
    let options: BTreeSet<_> = parser
        .match_indices("\"-")
        .filter_map(|(at, _)| {
            let rest = &parser[at + 1..];
            let literal = &rest[..rest.find('"')?];
            is_option(literal).then_some(literal)
        })
        .collect();
    assert!(options.contains("--port"), "{options:?}");
    options
}

fn is_option(literal: &str) -> bool {
    let name = literal.trim_start_matches('-');
    name.len() < literal.len()
        && !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Where `--help` puts each description.
const DESCRIPTION_COLUMN: usize = 30;

fn description_at_column(line: &str) -> Option<&str> {
    let before = line.get(..DESCRIPTION_COLUMN)?;
    let description = line.get(DESCRIPTION_COLUMN..)?;
    (before.ends_with("  ") && !description.is_empty() && !description.starts_with(' '))
        .then_some(description)
}

/// Returns each name that a help line indented by `indent` lists, with its
/// description at `DESCRIPTION_COLUMN` of the same line or the next.
fn help_entries(help: &str, indent: usize) -> BTreeMap<&str, &str> {
    let lines: Vec<&str> = help.lines().collect();
    let mut entries = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let text = line.trim_start();
        if line.len() - text.len() != indent || text.is_empty() {
            continue;
        }
        let (head, description) = match description_at_column(line) {
            Some(description) => (line[..DESCRIPTION_COLUMN].trim(), description),
            None => {
                let next = lines.get(index + 1).copied().unwrap_or_default();
                let blank = next
                    .get(..DESCRIPTION_COLUMN)
                    .is_some_and(|start| start.trim().is_empty());
                let description = description_at_column(next).filter(|_| blank);
                (text, description.unwrap_or_default())
            }
        };
        for name in head.split(", ") {
            let name = name.split(' ').next().expect("a name");
            entries.insert(name, description);
        }
    }
    entries
}

/// Returns the names of `HostileScenario::as_str`.
fn hostile_scenarios() -> Vec<&'static str> {
    let names: Vec<_> = HOSTILE_SOURCE
        .lines()
        .filter(|line| line.trim_start().starts_with("Self::"))
        .filter_map(|line| line.split_once("=> \"")?.1.split_once('"'))
        .map(|(name, _)| name)
        .collect();
    assert!(names.contains(&"oversized-response"), "{names:?}");
    names
}

#[test]
fn help_describes_every_option_that_the_parser_accepts() {
    let help = help();
    let entries = help_entries(&help, 2);
    for option in parser_options() {
        let description = entries
            .get(option)
            .unwrap_or_else(|| panic!("--help does not list {option}:\n{help}"));
        assert!(
            !description.is_empty(),
            "--help has no description of {option} at column {DESCRIPTION_COLUMN}:\n{help}"
        );
    }
}

#[test]
fn help_lists_no_option_that_the_parser_refuses() {
    let help = help();
    let accepted = parser_options();
    for option in help_entries(&help, 2).keys() {
        assert!(accepted.contains(option), "{option} is not accepted");
    }
}

#[test]
fn help_describes_every_hostile_scenario() {
    let help = help();
    let entries = help_entries(&help, 4);
    for scenario in hostile_scenarios() {
        let description = entries
            .get(scenario)
            .unwrap_or_else(|| panic!("--help does not list {scenario}:\n{help}"));
        assert!(
            !description.is_empty(),
            "--help has no description of {scenario} at column {DESCRIPTION_COLUMN}:\n{help}"
        );
    }
}

#[test]
fn help_lines_are_under_80_columns() {
    for line in help().lines() {
        assert!(line.chars().count() < 80, "{line:?}");
    }
}

#[test]
fn a_wrong_argument_prints_the_error_and_a_hint() {
    for (arguments, error) in [
        (
            &["--no-such-option"][..],
            "unknown argument: --no-such-option",
        ),
        (&["--port"][..], "--port needs a number"),
        (
            &["--hostile", "polite"][..],
            "unknown hostile scenario: polite",
        ),
    ] {
        let output = run(arguments);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert_eq!(
            String::from_utf8(output.stderr).expect("UTF-8 error"),
            format!("error: {error}\nRun \"jmap-mockd --help\" to list the options.\n"),
        );
    }
}
