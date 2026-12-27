// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which rules are valid.

use sieve_rules::{Action, Combine, Condition, Error, Field, Folder, Format, Op, Rule};

fn rule(conditions: Vec<Condition>, actions: Vec<Action>) -> Rule {
    Rule {
        name: "R".to_owned(),
        enabled: true,
        combine: Combine::Any,
        conditions,
        actions,
        stop: false,
    }
}

/// Checks that `write` refuses the same rules as `validate`.
fn check(rule: Rule, expected: Result<(), Error>) {
    assert_eq!(rule.validate(), expected, "{rule:?}");
    let written = Format::new("n", "m").write(std::slice::from_ref(&rule));
    assert_eq!(written.map(|_| ()), expected, "{rule:?}");
}

fn check_condition(field: Field, op: Op, value: &str, expected: Result<(), Error>) {
    let condition = Condition {
        field,
        op,
        value: value.to_owned(),
    };
    check(rule(vec![condition], vec![Action::MarkRead]), expected);
}

fn check_actions(actions: Vec<Action>, expected: Result<(), Error>) {
    check(rule(Vec::new(), actions), expected);
}

fn folder(id: &str, name: &str) -> Folder {
    Folder {
        id: Some(id.to_owned()),
        name: name.to_owned(),
    }
}

#[test]
fn a_rule_needs_an_action() {
    check_actions(Vec::new(), Err(Error::NoAction));
}

#[test]
fn no_text_has_a_line_break_or_nul() {
    for bad in ["a\nb", "a\rb", "a\0b", "\r\n"] {
        let mut named = rule(Vec::new(), vec![Action::MarkRead]);
        named.name = bad.to_owned();
        check(named, Err(Error::InvalidText));
        check_condition(Field::Subject, Op::Is, bad, Err(Error::InvalidText));
        for action in [
            Action::MoveTo(folder(bad, "a")),
            Action::CopyTo(folder("a", bad)),
            Action::Redirect {
                address: format!("{bad}@example.com"),
                keep: true,
            },
        ] {
            check_actions(vec![action], Err(Error::InvalidText));
        }
    }
}

#[test]
fn header_names() {
    for good in ["List-Id", "X_1", "!", "~", "a\"b"] {
        check_condition(Field::Header(good.to_owned()), Op::Is, "", Ok(()));
    }
    for bad in ["", "a:b", "a b", "a\tb", "a\nb", "\u{7f}", "Ä"] {
        let field = Field::Header(bad.to_owned());
        check_condition(field, Op::Is, "", Err(Error::InvalidHeaderName));
    }
}

#[test]
fn sizes() {
    for good in ["1", "007", "2097151"] {
        check_condition(Field::Size, Op::Over, good, Ok(()));
    }
    for bad in [
        "",
        "0",
        "+5",
        "-5",
        " 5",
        "5K",
        "1.5",
        "2097152",
        "99999999999",
        "٣",
    ] {
        check_condition(Field::Size, Op::Under, bad, Err(Error::InvalidSize));
    }
}

#[test]
fn only_a_size_can_be_over_or_under() {
    for op in [Op::Contains, Op::NotContains, Op::Is, Op::Matches] {
        check_condition(Field::Size, op, "1", Err(Error::SizeOperator));
    }
    for op in [Op::Over, Op::Under] {
        check_condition(Field::Subject, op, "1", Err(Error::SizeOperator));
    }
}

#[test]
fn addresses() {
    let redirect = |address: &str| {
        vec![Action::Redirect {
            address: address.to_owned(),
            keep: false,
        }]
    };
    for good in ["a@example.com", "a+b@localhost", "ä@example.com"] {
        check_actions(redirect(good), Ok(()));
    }
    for bad in [
        "",
        "@",
        "a@",
        "@b",
        "a",
        "a@b@c",
        "a @b",
        "a@b ",
        "A <a@b>",
        "a@b\u{7f}",
    ] {
        check_actions(redirect(bad), Err(Error::InvalidAddress));
    }
}

#[test]
fn a_discarded_message_cannot_be_delivered() {
    let redirect = Action::Redirect {
        address: "a@b".to_owned(),
        keep: false,
    };
    for other in [
        Action::MoveTo(folder("a", "a")),
        Action::CopyTo(folder("a", "a")),
        redirect,
    ] {
        check_actions(
            vec![Action::Discard, other.clone()],
            Err(Error::DiscardAndDeliver),
        );
        check_actions(vec![other], Ok(()));
    }
    check_actions(vec![Action::MarkRead, Action::Discard], Ok(()));
}

#[test]
fn errors_have_different_messages() {
    use std::collections::BTreeSet;
    let messages: BTreeSet<String> = [
        Error::NoAction,
        Error::InvalidText,
        Error::InvalidHeaderName,
        Error::InvalidSize,
        Error::SizeOperator,
        Error::InvalidAddress,
        Error::DiscardAndDeliver,
        Error::InvalidFormat,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    assert_eq!(messages.len(), 8);
}
