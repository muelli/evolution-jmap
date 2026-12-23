// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Runs written scripts in a Sieve engine.

use proptest::prelude::*;
use sieve::{Compiler, Event, Input, Recipient, Runtime, Sieve};
use sieve_rules::{Action, Combine, Condition, Field, Folder, Format, Op, Rule};

const FORMAT: Format = Format::new("Written by Example Mail.", "example-mail-rules 1");

const MESSAGE: &str = "From: Ada Lovelace <ada@example.org>\r\n\
    To: Team <team@example.com>\r\n\
    Cc: bob@example.net\r\n\
    Subject: Invoice \"42\" \\ May\r\n\
    List-Id: <rust.example.org>\r\n\
    \r\n\
    Hello\r\n";

/// Compiles a script.
///
/// sieve-rs 0.7.3 asks for `mailbox` when a script uses `:mailboxid`. RFC 9042
/// asks only for `mailboxid`, so the engine gets both.
fn compile(script: &str) -> Sieve {
    let source = script
        .lines()
        .map(|line| match line.strip_prefix("require [") {
            Some(list) => format!("require [\"mailbox\", {list}\n"),
            None => format!("{line}\n"),
        })
        .collect::<String>();
    Compiler::new()
        .compile(source.as_bytes())
        .unwrap_or_else(|error| panic!("{error}\n{script}"))
}

/// Runs the rules on [`MESSAGE`], and gives what happens to it.
fn run(rules: &[Rule]) -> Vec<String> {
    let script = FORMAT.mailboxid(true).write(rules).unwrap();
    let compiled = compile(&script);
    let runtime = Runtime::new();
    let mut filter = runtime.filter(MESSAGE.as_bytes());
    let mut input = Input::script("rules", compiled);
    let mut done = Vec::new();
    while let Some(event) = filter.run(input) {
        match event.unwrap_or_else(|error| panic!("{error:?}\n{script}")) {
            Event::Keep { flags, .. } => done.push(format!("keep {}", flags.join(" "))),
            Event::Discard => done.push("discard".to_owned()),
            Event::FileInto {
                folder,
                flags,
                mailbox_id,
                ..
            } => done.push(format!("file {folder} {mailbox_id:?} {}", flags.join(" "))),
            Event::SendMessage {
                recipient: Recipient::Address(address),
                ..
            } => done.push(format!("send {address}")),
            other => panic!("{other:?}\n{script}"),
        }
        input = true.into();
    }
    done
}

fn rule(conditions: Vec<(Field, Op, &str)>, actions: Vec<Action>) -> Rule {
    Rule {
        name: "R".to_owned(),
        enabled: true,
        combine: Combine::All,
        conditions: conditions
            .into_iter()
            .map(|(field, op, value)| Condition {
                field,
                op,
                value: value.to_owned(),
            })
            .collect(),
        actions,
        stop: false,
    }
}

fn applies(field: Field, op: Op, value: &str) -> bool {
    match run(&[rule(vec![(field, op, value)], vec![Action::Discard])]).as_slice() {
        [only] if only == "discard" => true,
        [only] if only == "keep " => false,
        other => panic!("{other:?}"),
    }
}

fn folder(name: &str) -> Folder {
    Folder {
        id: Some(format!("id-{name}")),
        name: name.to_owned(),
    }
}

#[test]
fn conditions_find_the_message() {
    let list = || Field::Header("List-Id".to_owned());
    for (field, op, value, expected) in [
        (Field::From, Op::Is, "ADA@example.org", true),
        (Field::From, Op::Contains, "Lovelace", false),
        (Field::To, Op::Contains, "team", true),
        (Field::To, Op::Contains, "bob", false),
        (Field::Cc, Op::Matches, "*@example.net", true),
        (Field::ToOrCc, Op::Contains, "bob", true),
        (Field::ToOrCc, Op::NotContains, "bob", false),
        (Field::ToOrCc, Op::NotContains, "eve", true),
        (Field::Subject, Op::Contains, "\"42\"", true),
        (Field::Subject, Op::Contains, "\\ may", true),
        (Field::Subject, Op::Matches, "invoice ???? * may", true),
        (Field::Subject, Op::Is, "invoice", false),
        (list(), Op::Contains, "rust", true),
        (list(), Op::NotContains, "rust", false),
        (Field::Size, Op::Over, "1", false),
        (Field::Size, Op::Under, "1", true),
        (Field::Size, Op::Under, "2097151", true),
    ] {
        let case = format!("{field:?} {op:?} {value}");
        assert_eq!(applies(field, op, value), expected, "{case}");
    }
}

#[test]
fn all_and_any_differ() {
    let mut either = rule(
        vec![
            (Field::Subject, Op::Contains, "invoice"),
            (Field::Subject, Op::Contains, "receipt"),
        ],
        vec![Action::Discard],
    );
    assert_eq!(run(std::slice::from_ref(&either)), ["keep "]);
    either.combine = Combine::Any;
    assert_eq!(run(&[either]), ["discard"]);
}

#[test]
fn a_filed_message_has_the_flags_that_the_rule_names_after_the_folder() {
    let actions = vec![Action::MoveTo(folder("Bills")), Action::MarkRead];
    assert_eq!(
        run(&[rule(Vec::new(), actions)]),
        ["file Bills Some(\"id-Bills\") \\Seen"]
    );
}

#[test]
fn a_copy_leaves_the_message_in_the_inbox() {
    let actions = vec![Action::CopyTo(folder("Bills")), Action::Flag];
    let done = run(&[rule(Vec::new(), actions)]);
    assert!(done.contains(&"keep \\Flagged".to_owned()), "{done:?}");
    assert!(
        done.contains(&"file Bills Some(\"id-Bills\") \\Flagged".to_owned()),
        "{done:?}"
    );
}

#[test]
fn a_redirect_keeps_the_message_only_if_asked() {
    for (keep, expected) in [(true, 1), (false, 0)] {
        let redirect = Action::Redirect {
            address: "eve@example.com".to_owned(),
            keep,
        };
        let done = run(&[rule(Vec::new(), vec![redirect])]);
        assert!(
            done.contains(&"send eve@example.com".to_owned()),
            "{done:?}"
        );
        let kept = done.iter().filter(|event| event.starts_with("keep"));
        assert_eq!(kept.count(), expected, "{done:?}");
    }
}

#[test]
fn stop_skips_the_next_rules_and_a_disabled_rule_does_nothing() {
    let mut first = rule(Vec::new(), vec![Action::MoveTo(folder("A"))]);
    let second = rule(Vec::new(), vec![Action::MoveTo(folder("B"))]);
    assert_eq!(run(&[first.clone(), second.clone()]).len(), 2);
    first.stop = true;
    let only_first = run(&[first.clone(), second.clone()]);
    assert_eq!(only_first, ["file A Some(\"id-A\") "]);
    first.enabled = false;
    assert_eq!(run(&[first, second]), ["file B Some(\"id-B\") "]);
}

/// Text that a user can type, with the characters that Sieve and JSON treat
/// specially more often than others.
///
/// sieve-rs 0.7.3 and 1.0.2 read `"\\\\"` as a string without an end, so there is no
/// backslash here. `tests/format.rs` compares the text for it.
fn text() -> impl Strategy<Value = String> {
    prop_oneof!["[\"#{};:/*?$ a\u{e9}]{0,12}", "[^\\\\\r\n\0]{0,12}"]
}

fn condition() -> impl Strategy<Value = Condition> {
    let field = prop_oneof![
        Just(Field::From),
        Just(Field::To),
        Just(Field::Cc),
        Just(Field::ToOrCc),
        Just(Field::Subject),
        // The engine accepts only these characters.
        "[A-Za-z0-9_-]{1,8}".prop_map(Field::Header),
    ];
    let op = prop_oneof![
        Just(Op::Contains),
        Just(Op::NotContains),
        Just(Op::Is),
        Just(Op::Matches),
    ];
    let size = (
        prop_oneof![Just(Op::Over), Just(Op::Under)],
        1..=2_097_151_u32,
    );
    prop_oneof![
        4 => (field, op, text()).prop_map(|(field, op, value)| Condition { field, op, value }),
        1 => size.prop_map(|(op, size)| Condition {
            field: Field::Size,
            op,
            value: size.to_string(),
        }),
    ]
}

fn action() -> impl Strategy<Value = Action> {
    let folder =
        || (proptest::option::of(text()), text()).prop_map(|(id, name)| Folder { id, name });
    prop_oneof![
        folder().prop_map(Action::MoveTo),
        folder().prop_map(Action::CopyTo),
        Just(Action::MarkRead),
        Just(Action::Flag),
        Just(Action::Discard),
        ("[a-z\".+]{1,8}", "[a-z.]{1,8}", any::<bool>()).prop_map(|(name, domain, keep)| {
            Action::Redirect {
                address: format!("{name}@{domain}"),
                keep,
            }
        }),
    ]
}

fn rules() -> impl Strategy<Value = Vec<Rule>> {
    let rule = (
        text(),
        any::<(bool, bool, bool)>(),
        proptest::collection::vec(condition(), 0..4),
        proptest::collection::vec(action(), 1..4),
    )
        .prop_map(|(name, (enabled, all, stop), conditions, actions)| Rule {
            name,
            enabled,
            combine: if all { Combine::All } else { Combine::Any },
            conditions,
            actions,
            stop,
        })
        .prop_filter("valid", |rule| rule.validate().is_ok());
    proptest::collection::vec(rule, 0..4)
}

proptest! {
    #[test]
    fn every_valid_rule_compiles_and_reads_back(rules in rules(), mailboxid: bool) {
        let format = FORMAT.mailboxid(mailboxid);
        let script = format.write(&rules).unwrap();
        compile(&script);
        prop_assert_eq!(format.read(&script).unwrap(), rules);
    }

    #[test]
    fn reading_any_text_does_not_panic(rest in "\\PC*", rule in "\\PC*") {
        let _ = FORMAT.read(&rest);
        let start = FORMAT.write(&[]).unwrap();
        let _ = FORMAT.read(&format!("{start}\n# rule {rule}\n{rest}"));
    }
}
