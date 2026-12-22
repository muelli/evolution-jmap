// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Check the help, the argument errors, and the shell completion of `jmap-mockd`.

mod common;

use std::collections::BTreeSet;
use std::process::{Command, Output};

use common::Mockd;
use serde_json::{Value, json};

const HOSTILE_SOURCE: &str = include_str!("../src/hostile.rs");

fn run(arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jmap-mockd"))
        .args(arguments)
        .output()
        .expect("run jmap-mockd")
}

fn stdout_of(arguments: &[&str]) -> String {
    let output = run(arguments);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

/// Returns the names of `HostileScenario::as_str`.
fn hostile_scenarios() -> BTreeSet<&'static str> {
    let names: BTreeSet<_> = HOSTILE_SOURCE
        .lines()
        .filter(|line| line.trim_start().starts_with("Self::"))
        .filter_map(|line| line.split_once("=> \"")?.1.split_once('"'))
        .map(|(name, _)| name)
        .collect();
    assert!(names.contains("oversized-response"), "{names:?}");
    names
}

/// Returns the words that the bash completion offers after `words`.
fn bash_completions(words: &[&str]) -> BTreeSet<String> {
    let script = stdout_of(&["--completions", "bash"]);
    let function = script
        .lines()
        .find_map(|line| line.trim().strip_prefix("complete -F "))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("a complete -F line");
    let current = words.len() - 1;
    let quoted: Vec<String> = words.iter().map(|word| format!("'{word}'")).collect();
    let program = format!(
        "{script}\nCOMP_WORDS=({}); COMP_CWORD={current}; {function} jmap-mockd '{}' '{}'; \
         printf '%s\\n' \"${{COMPREPLY[@]}}\"",
        quoted.join(" "),
        words[current],
        words[current - 1],
    );
    let output = Command::new("bash")
        .arg("-c")
        .arg(program)
        .output()
        .expect("run bash");
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .expect("UTF-8 completions")
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

#[test]
fn help_lists_every_option_that_bash_completes() {
    let help = stdout_of(&["--help"]);
    let listed: BTreeSet<&str> = help
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .flat_map(|line| line.split(", "))
        .filter_map(|option| option.split(' ').next())
        .collect();
    let completed = bash_completions(&["jmap-mockd", "-"]);
    assert!(completed.contains("--hostile"), "{completed:?}");
    for option in &completed {
        assert!(listed.contains(option.as_str()), "--help lacks {option}");
    }
}

#[test]
fn every_option_has_a_description() {
    let fish = stdout_of(&["--completions", "fish"]);
    let options: Vec<&str> = fish.lines().filter(|line| line.contains(" -l ")).collect();
    assert!(options.len() > 60, "{fish}");
    for line in options {
        assert!(line.contains(" -d '") && !line.contains(" -d ''"), "{line}");
    }
}

#[test]
fn help_describes_every_hostile_scenario() {
    let help = stdout_of(&["--help"]);
    for scenario in hostile_scenarios() {
        let prefix = format!("- {scenario}:");
        let described = help.lines().any(|line| {
            line.trim_start()
                .strip_prefix(&prefix)
                .is_some_and(|description| !description.trim().is_empty())
        });
        assert!(described, "--help does not describe {scenario}:\n{help}");
    }
}

#[test]
fn help_lines_are_under_80_columns() {
    for flag in ["-h", "--help"] {
        for line in stdout_of(&[flag]).lines() {
            assert!(line.chars().count() < 80, "{flag}: {line:?}");
        }
    }
}

#[test]
fn bash_completes_options_and_hostile_scenarios() {
    let options = bash_completions(&["jmap-mockd", "--hos"]);
    assert_eq!(options, BTreeSet::from(["--hostile".to_owned()]));

    let scenarios = bash_completions(&["jmap-mockd", "--hostile", ""]);
    let expected: BTreeSet<String> = hostile_scenarios().into_iter().map(str::to_owned).collect();
    assert_eq!(scenarios, expected);
}

#[test]
fn every_shell_gets_a_completion_script() {
    for shell in ["bash", "elvish", "fish", "powershell", "zsh"] {
        let script = stdout_of(&["--completions", shell]);
        assert!(script.contains("hostile"), "{shell}:\n{script}");
    }
}

#[test]
fn a_wrong_argument_prints_the_error_and_a_hint() {
    for (arguments, error) in [
        (
            &["--no-such-option"][..],
            "unexpected argument '--no-such-option'",
        ),
        (&["--port"][..], "a value is required for '--port <N>'"),
        (&["--hostile", "polite"][..], "invalid value 'polite'"),
        (
            &["--calls-in-request", "5", "--no-calls-in-request"][..],
            "cannot be used with",
        ),
    ] {
        let output = run(arguments);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).expect("UTF-8 error");
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(stderr.contains(error), "{stderr}");
        assert!(
            stderr.ends_with("For more information, try '--help'.\n"),
            "{stderr}"
        );
    }
}

#[test]
fn hostile_takes_the_other_names_of_a_scenario() {
    let mockd = Mockd::spawn(&["--hostile", "OVERSIZED"]);
    let request = json!({
        "using": ["urn:ietf:params:jmap:core"],
        "methodCalls": [["Core/echo", {}, "c1"]],
    });
    let payload = serde_json::to_vec(&request).expect("serialize the request");
    let (status, _, body) = mockd.request("POST", "/jmap", &payload);
    assert!(status.contains("200"), "{status}");
    assert!(body.len() > 10_000_000, "{}", body.len());
}

#[test]
fn a_scale_option_alone_seeds_scale_data() {
    let mockd = Mockd::spawn(&["--scale-mails", "3"]);
    let request = json!({
        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
        "methodCalls": [["Email/query", {"accountId": "A1", "calculateTotal": true}, "q"]],
    });
    let payload = serde_json::to_vec(&request).expect("serialize the request");
    let (status, _, body) = mockd.request("POST", "/jmap", &payload);
    assert!(status.contains("200"), "{status}");
    let response: Value = serde_json::from_str(&body).expect("a JSON response");
    assert_eq!(response["methodResponses"][0][1]["total"], 3, "{response}");
}
