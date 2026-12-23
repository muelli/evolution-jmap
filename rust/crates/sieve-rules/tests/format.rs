// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The exact text of the scripts. Scripts on servers have this text, and
//! `Format::read` compares every byte: a change here breaks existing scripts.

use sieve_rules::{Action, Combine, Condition, Error, Field, Folder, Format, Op, ReadError, Rule};

const FORMAT: Format = Format::new("Written by Example Mail.", "example-mail-rules 1");
const START: &str = "# Written by Example Mail.\n# example-mail-rules 1\n";

fn rule(conditions: Vec<Condition>, actions: Vec<Action>) -> Rule {
    Rule {
        name: "R".to_owned(),
        enabled: true,
        combine: Combine::All,
        conditions,
        actions,
        stop: false,
    }
}

fn condition(field: Field, op: Op, value: &str) -> Condition {
    Condition {
        field,
        op,
        value: value.to_owned(),
    }
}

fn folder(id: Option<&str>, name: &str) -> Folder {
    Folder {
        id: id.map(str::to_owned),
        name: name.to_owned(),
    }
}

/// The script without the start lines and the rule comments.
fn code(format: Format, rule: Rule) -> String {
    let script = format.write(&[rule]).unwrap();
    script
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn test_of(condition: Condition) -> String {
    let code = code(FORMAT, rule(vec![condition], vec![Action::Discard]));
    let test = code.lines().next().unwrap().strip_prefix("if ").unwrap();
    test.strip_suffix(" {").unwrap().to_owned()
}

fn code_of(format: Format, actions: Vec<Action>) -> String {
    code(format, rule(Vec::new(), actions))
}

#[test]
fn no_rules_give_the_two_start_lines() {
    assert_eq!(FORMAT.write(&[]).unwrap(), START);
    assert_eq!(FORMAT.read(START), Ok(Vec::new()));
}

#[test]
fn a_whole_script() {
    let mut invoices = rule(
        vec![condition(Field::Subject, Op::Contains, "invoice")],
        vec![Action::MoveTo(folder(Some("M1"), "Invoices"))],
    );
    invoices.stop = true;
    let mut off = rule(Vec::new(), vec![Action::MarkRead]);
    off.enabled = false;
    let rules = [invoices, off];
    let expected = "# Written by Example Mail.\n\
        # example-mail-rules 1\n\
        require [\"fileinto\"];\n\
        \n\
        # rule {\"name\":\"R\",\"enabled\":true,\"combine\":\"All\",\"conditions\":\
        [{\"field\":\"Subject\",\"op\":\"Contains\",\"value\":\"invoice\"}],\"actions\":\
        [{\"MoveTo\":{\"id\":\"M1\",\"name\":\"Invoices\"}}],\"stop\":true}\n\
        if header :contains \"subject\" \"invoice\" {\n\
        \x20   fileinto \"Invoices\";\n\
        \x20   stop;\n\
        }\n\
        \n\
        # rule {\"name\":\"R\",\"enabled\":false,\"combine\":\"All\",\"conditions\":[],\
        \"actions\":[\"MarkRead\"],\"stop\":false}\n";
    assert_eq!(FORMAT.write(&rules).unwrap(), expected);
    assert_eq!(FORMAT.read(expected).unwrap(), rules);
}

#[test]
fn a_folder_without_an_id_has_no_id_in_the_comment() {
    let script = FORMAT
        .mailboxid(true)
        .write(&[rule(
            Vec::new(),
            vec![Action::MoveTo(folder(None, "Lists"))],
        )])
        .unwrap();
    assert!(
        script.contains("{\"MoveTo\":{\"name\":\"Lists\"}}"),
        "{script}"
    );
    assert!(script.contains("require [\"fileinto\"];"), "{script}");
    assert!(script.contains("    fileinto \"Lists\";"), "{script}");
}

#[test]
fn actions() {
    let archive = || folder(Some("M2"), "Archive");
    let redirect = |keep| Action::Redirect {
        address: "a@example.com".to_owned(),
        keep,
    };
    for (mailboxid, actions, expected) in [
        (
            false,
            vec![Action::MoveTo(archive())],
            "require [\"fileinto\"];\nif true {\n    fileinto \"Archive\";\n}\n",
        ),
        (
            true,
            vec![Action::MoveTo(archive())],
            "require [\"fileinto\", \"mailboxid\"];\nif true {\n    fileinto :mailboxid \"M2\" \"Archive\";\n}\n",
        ),
        (
            false,
            vec![Action::CopyTo(archive())],
            "require [\"copy\", \"fileinto\"];\nif true {\n    fileinto :copy \"Archive\";\n}\n",
        ),
        (
            true,
            vec![Action::CopyTo(archive())],
            "require [\"copy\", \"fileinto\", \"mailboxid\"];\nif true {\n    fileinto :copy :mailboxid \"M2\" \"Archive\";\n}\n",
        ),
        (
            true,
            vec![redirect(false)],
            "if true {\n    redirect \"a@example.com\";\n}\n",
        ),
        (
            true,
            vec![redirect(true)],
            "require [\"copy\"];\nif true {\n    redirect :copy \"a@example.com\";\n}\n",
        ),
        (true, vec![Action::Discard], "if true {\n    discard;\n}\n"),
        (
            true,
            vec![Action::MarkRead, Action::Flag],
            "require [\"imap4flags\"];\nif true {\n    addflag \"\\\\Seen\";\n    addflag \"\\\\Flagged\";\n}\n",
        ),
    ] {
        assert_eq!(code_of(FORMAT.mailboxid(mailboxid), actions), expected);
    }
}

#[test]
fn flags_come_first_in_the_code_but_keep_their_place_in_the_rule() {
    let rules = [rule(
        Vec::new(),
        vec![Action::MoveTo(folder(None, "Lists")), Action::MarkRead],
    )];
    let script = FORMAT.write(&rules).unwrap();
    assert!(
        script.contains("    addflag \"\\\\Seen\";\n    fileinto \"Lists\";\n"),
        "{script}"
    );
    assert_eq!(FORMAT.read(&script).unwrap(), rules);
}

#[test]
fn conditions() {
    for (field, op, value, expected) in [
        (
            Field::From,
            Op::Contains,
            "x",
            "address :all :contains \"from\" \"x\"",
        ),
        (Field::To, Op::Is, "x", "address :all :is \"to\" \"x\""),
        (
            Field::Cc,
            Op::Matches,
            "*@x.com",
            "address :all :matches \"cc\" \"*@x.com\"",
        ),
        (
            Field::ToOrCc,
            Op::NotContains,
            "x",
            "not address :all :contains [\"to\",\"cc\"] \"x\"",
        ),
        (
            Field::Subject,
            Op::NotContains,
            "spam",
            "not header :contains \"subject\" \"spam\"",
        ),
        (
            Field::Header("X-Spam".to_owned()),
            Op::Is,
            "9",
            "header :is \"X-Spam\" \"9\"",
        ),
        (
            Field::Header("A\"\\".to_owned()),
            Op::Is,
            "",
            "header :is \"A\\\"\\\\\" \"\"",
        ),
        (
            Field::Subject,
            Op::Contains,
            "a \"b\" \\c",
            "header :contains \"subject\" \"a \\\"b\\\" \\\\c\"",
        ),
        (Field::Size, Op::Over, "100", "size :over 100K"),
        (Field::Size, Op::Under, "5", "size :under 5K"),
    ] {
        assert_eq!(test_of(condition(field, op, value)), expected);
    }
}

#[test]
fn several_conditions_combine() {
    let mut both = rule(
        vec![
            condition(Field::Subject, Op::Contains, "a"),
            condition(Field::Size, Op::Over, "1"),
        ],
        vec![Action::Discard],
    );
    let all = "if allof(header :contains \"subject\" \"a\", size :over 1K) {\n";
    assert!(code(FORMAT, both.clone()).starts_with(all));
    both.combine = Combine::Any;
    assert!(code(FORMAT, both).starts_with(&all.replace("allof", "anyof")));
}

#[test]
fn a_disabled_rule_needs_no_extension() {
    let mut off = rule(Vec::new(), vec![Action::MarkRead]);
    assert_eq!(
        Vec::from_iter(FORMAT.extensions(std::slice::from_ref(&off))),
        ["imap4flags"]
    );
    off.enabled = false;
    assert!(FORMAT.extensions(&[off]).is_empty());
}

#[test]
fn a_script_reads_after_the_server_gains_or_loses_mailboxid() {
    let rules = [rule(
        Vec::new(),
        vec![Action::MoveTo(folder(Some("M1"), "Lists"))],
    )];
    for (then, now) in [(false, true), (true, false)] {
        let script = FORMAT.mailboxid(then).write(&rules).unwrap();
        assert_eq!(FORMAT.mailboxid(now).read(&script).unwrap(), rules);
    }
}

#[test]
fn scripts_of_others_are_not_managed() {
    let other = Format::new("Written by Example Mail.", "other 1");
    for script in [
        "",
        "keep;\n",
        "# Written by Example Mail.\n",
        "Written by Example Mail.\nexample-mail-rules 1\n",
        &other.write(&[]).unwrap(),
    ] {
        assert_eq!(FORMAT.read(script), Err(ReadError::NotManaged), "{script}");
    }
}

#[test]
fn a_change_by_hand_is_found() {
    let script = FORMAT
        .write(&[rule(Vec::new(), vec![Action::MarkRead])])
        .unwrap();
    for changed in [
        format!("{script}# a note\n"),
        script.replace("if true", "if false"),
        script.replace("\"stop\":false", "\"stop\":true"),
        script.replace("\"stop\":false", "\"stop\":false,\"new\":1"),
        script.replace('\n', "\r\n"),
        script.trim_end().to_owned(),
    ] {
        assert_ne!(changed, script);
        assert_eq!(FORMAT.read(&changed), Err(ReadError::Changed), "{changed}");
    }
}

#[test]
fn a_damaged_rule_is_reported_with_its_index() {
    let good = rule(Vec::new(), vec![Action::MarkRead]);
    let script = FORMAT.write(&[good.clone(), good]).unwrap();
    let last = script.rfind("\"MarkRead\"").unwrap();
    let (head, tail) = script.split_at(last);
    assert_eq!(
        FORMAT.read(&format!("{head}{}", tail.replacen("MarkRead", "Sing", 1))),
        Err(ReadError::UnknownRule(1))
    );
    assert_eq!(
        FORMAT.read(&format!("{head}{}", tail.replacen("\"MarkRead\"", "", 1))),
        Err(ReadError::InvalidRule(1, Error::NoAction))
    );
}

#[test]
fn a_note_or_marker_cannot_add_code() {
    for format in [
        Format::new("a\ndiscard;", "m"),
        Format::new("a", "m\rdiscard;"),
        Format::new("a", "m\0"),
        Format::new("", "m"),
        Format::new("a", ""),
    ] {
        assert_eq!(format.write(&[]), Err(Error::InvalidFormat), "{format:?}");
    }
}

#[test]
fn read_errors_name_the_rule_and_the_problem() {
    for (error, expected) in [
        (ReadError::NotManaged, "the script is not in this format"),
        (ReadError::UnknownRule(1), "rule 1 cannot be read"),
        (
            ReadError::InvalidRule(2, Error::NoAction),
            "rule 2 is not valid: the rule has no action",
        ),
        (ReadError::Changed, "the script was changed by hand"),
    ] {
        assert_eq!(error.to_string(), expected);
    }
}
