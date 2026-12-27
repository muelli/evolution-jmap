// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A local, offline syntax check of a Sieve script (item 171 step (b)).
//!
//! `SieveScript/validate` (RFC 9661 Section 2.6) asks the server, which
//! uploads the whole script as a blob and counts against the server's own
//! upload rate limit: typing one character per server round trip answers
//! HTTP 429 in practice (seen live on `stalwart-runner`, 2026-10-31). This
//! module runs the same parser locally instead, so the text-mode editor can
//! show a syntax error while the user is still typing. The Check button
//! stays the authoritative check: it also catches a capability or limit the
//! account's server enforces that a bare parse cannot know about.

use sieve::Compiler;
use sieve::compiler::grammar::Capability;
use sieve::compiler::{CompileError, ErrorType};

/// One syntax problem the local parser found.
#[derive(Debug, PartialEq, Eq)]
pub struct SieveProblem {
    /// One-based line number, matching [`sieve::compiler::CompileError`].
    pub line: usize,
    /// One-based column on that line.
    pub column: usize,
    /// A human-readable description, for the error's tooltip.
    pub message: String,
}

/// Checks `source` and returns its first syntax problem, if any. `None`
/// means the local parser accepts the script; it does not mean the
/// server will, since this check knows nothing of the account's declared
/// capabilities or server-side limits.
pub fn find_problem(source: &str) -> Option<SieveProblem> {
    match Compiler::new().compile(&without_false_errors(source)) {
        Ok(_) => {
            tracing::trace!("sieve local parse: no problem, any shown tooltip clears");
            None
        }
        Err(error) => {
            let mut message = error.to_string();
            if names_the_wrong_extension(source, &error) {
                message = message.replace("'mailbox'", "'mailboxid'");
            }
            let problem = SieveProblem {
                line: error.line_num(),
                column: error.line_pos(),
                message,
            };
            tracing::trace!(
                line = problem.line,
                column = problem.column,
                error = %problem.message,
                "sieve local parse: problem found"
            );
            Some(problem)
        }
    }
}

/// Changes the text that `sieve-rs` wrongly refuses, and keeps the line and
/// the column of every other byte. Needed for all releases up to 1.0.2.
///
/// - `fileinto :mailboxid` asks for the `mailbox` extension, not `mailboxid`
///   (RFC 9042 Section 4). With `mailboxid` declared, this blanks the tag and
///   its value.
/// - A quoted string that ends in an escaped backslash does not end there
///   (RFC 5228 Section 2.4.2). This replaces those two characters.
fn without_false_errors(source: &str) -> Vec<u8> {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut command: &[u8] = b"";
    let mut declared = false;
    let mut blank_value = false;
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let rest = &bytes[at..];
        let after = |start: &[u8], end: &[u8]| {
            let from = at + start.len();
            let found = bytes[from..]
                .windows(end.len())
                .position(|text| text == end);
            found.map_or(bytes.len(), |found| from + found + end.len())
        };
        let next;
        match byte {
            b'#' => next = after(b"#", b"\n"),
            b'/' if rest.starts_with(b"/*") => next = after(b"/*", b"*/"),
            b'"' => {
                let end = string_end(bytes, at);
                next = (end + 1).min(bytes.len());
                if blank_value {
                    blank(&mut out[at..next]);
                } else if command.eq_ignore_ascii_case(b"require")
                    || command.eq_ignore_ascii_case(b"ihave")
                {
                    declared |= &bytes[at + 1..end] == b"mailboxid";
                }
                if !blank_value && end < bytes.len() && bytes[at + 1..end].ends_with(b"\\") {
                    out[end - 2..end].fill(b'_');
                }
                blank_value = false;
            }
            b':' if declared
                && command.eq_ignore_ascii_case(b"fileinto")
                && starts_with_folder_id_tag(rest) =>
            {
                next = at + FOLDER_ID_TAG.len();
                blank(&mut out[at..next]);
                blank_value = true;
            }
            _ if is_word(byte) => {
                let word = rest.split(|&byte| !is_word(byte)).next().unwrap_or(rest);
                let end = at + word.len();
                if word.eq_ignore_ascii_case(b"text") && bytes.get(end) == Some(&b':') {
                    next = multi_line_end(bytes, end);
                } else {
                    if at == 0 || bytes[at - 1] != b':' {
                        command = word;
                    }
                    next = end;
                }
                blank_value = false;
            }
            _ => {
                if matches!(byte, b';' | b'{' | b'}') {
                    command = b"";
                }
                blank_value &= byte.is_ascii_whitespace();
                next = at + 1;
            }
        }
        at = next;
    }
    out
}

const FOLDER_ID_TAG: &[u8] = b":mailboxid";

fn starts_with_folder_id_tag(text: &[u8]) -> bool {
    text.get(..FOLDER_ID_TAG.len())
        .is_some_and(|tag| tag.eq_ignore_ascii_case(FOLDER_ID_TAG))
        && !text.get(FOLDER_ID_TAG.len()).copied().is_some_and(is_word)
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn blank(text: &mut [u8]) {
    for byte in text.iter_mut().filter(|byte| **byte != b'\n') {
        *byte = b' ';
    }
}

/// The position of the quote that closes the string at `start`, or the end
/// of the text.
fn string_end(bytes: &[u8], start: usize) -> usize {
    let mut at = start + 1;
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => return at,
            b'\\' => at += 2,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// The end of the multi-line string whose `text:` ends at `start`: the line
/// after the one that is a single dot.
fn multi_line_end(bytes: &[u8], start: usize) -> usize {
    let mut lines = bytes[start..].split_inclusive(|&byte| byte == b'\n');
    let mut at = start + lines.next().map_or(0, <[u8]>::len);
    for line in lines {
        at += line.len();
        if line == b".\n" || line == b".\r\n" {
            break;
        }
    }
    at
}

/// Whether the library reports `mailbox` for a `:mailboxid` at this place.
fn names_the_wrong_extension(source: &str, error: &CompileError) -> bool {
    // The library counts columns from 0 on the first line only.
    let column = error
        .line_pos()
        .saturating_sub(usize::from(error.line_num() > 1));
    matches!(
        error.error_type(),
        ErrorType::UndeclaredCapability(Capability::Mailbox)
    ) && source
        .split('\n')
        .nth(error.line_num() - 1)
        .and_then(|line| line.as_bytes().get(column..))
        .is_some_and(starts_with_folder_id_tag)
}

#[cfg(test)]
mod tests {
    use jmap_tracing_capture::{capture, has};
    use tracing::Level;

    use super::*;

    #[test]
    fn an_empty_script_has_no_problem() {
        assert_eq!(find_problem(""), None);
    }

    #[test]
    fn keep_is_a_valid_script() {
        assert_eq!(find_problem("keep;\n"), None);
    }

    #[test]
    fn a_managed_rule_script_is_a_valid_script() {
        assert_eq!(
            find_problem(
                "require [\"fileinto\"];\n\
                 if header :contains \"subject\" \"invoice\" {\n\
                 \tfileinto \"Invoices\";\n\
                 }\n"
            ),
            None
        );
    }

    #[test]
    fn an_unterminated_block_is_a_problem_with_a_message() {
        let problem = find_problem("if true {\n  keep;\n").expect("should not parse");
        assert!(!problem.message.is_empty());
    }

    #[test]
    fn a_missing_semicolon_is_reported_on_its_own_line() {
        // The missing ";" after "keep" is only discoverable once the parser
        // reaches the next token, the "stop" on line 2.
        let problem = find_problem("keep\nstop;\n").expect("should not parse");
        assert_eq!(problem.line, 2);
    }

    #[test]
    fn a_folder_id_needs_only_the_mailboxid_extension() {
        for script in [
            "require [\"fileinto\", \"mailboxid\"];\nfileinto :mailboxid \"M1\" \"Invoices\";\n",
            "require \"fileinto\"; require \"mailboxid\";\nFileInto :MailboxID\n\"M1\" \"Invoices\";",
            "require [\"fileinto\", \"copy\", \"mailboxid\"];\n\
             if true { fileinto :copy :mailboxid /* id */ \"M1\" \"A\"; }\n\
             fileinto :mailboxid \"M2\" :copy \"B\";\n",
            "require [\"fileinto\", \"ihave\"];\n\
             if ihave \"mailboxid\" { fileinto :mailboxid \"M1\" \"A\"; }\n",
        ] {
            assert_eq!(find_problem(script), None, "{script}");
        }
    }

    #[test]
    fn a_folder_id_without_its_extension_names_that_extension() {
        let problem = find_problem("fileinto :mailboxid \"M1\" \"A\";").expect("no require");
        assert!(!problem.message.contains("'mailbox'"), "{problem:?}");
        for script in [
            "require \"fileinto\";\nfileinto :mailboxid \"M1\" \"Invoices\";\n",
            "# \"mailboxid\"\nrequire \"fileinto\"; fileinto :mailboxid \"mailboxid\" \"A\";\n",
        ] {
            let problem = find_problem(script).expect("mailboxid is not declared");
            assert_eq!(problem.line, 2);
            assert!(problem.message.contains("'mailboxid'"), "{problem:?}");
        }
    }

    #[test]
    fn the_mailbox_extension_is_still_checked() {
        let problem = find_problem(
            "require [\"fileinto\", \"mailboxid\"];\n\
             fileinto :mailboxid \"M1\" \"A\";\n\
             fileinto :create \"B\";\n",
        )
        .expect("mailbox is not declared");
        assert_eq!(problem.line, 3);
        assert!(problem.message.contains("'mailbox'"), "{problem:?}");
    }

    #[test]
    fn an_error_after_a_folder_id_keeps_its_place() {
        let with_id = find_problem(
            "require [\"fileinto\", \"mailboxid\"];\nfileinto :mailboxid \"M\\\\\" \"A\" oops;\n",
        );
        let without_id = find_problem(
            "require [\"fileinto\", \"mailboxid\"];\nfileinto                  \"A\" oops;\n",
        );
        assert!(with_id.is_some());
        assert_eq!(with_id, without_id);
    }

    #[test]
    fn a_folder_id_needs_a_value() {
        for script in [
            "require [\"fileinto\", \"mailboxid\"];\nfileinto :mailboxid \"Invoices\";\n",
            "require [\"fileinto\", \"mailboxid\"];\nfileinto :mailboxid 5 \"Invoices\";\n",
        ] {
            assert_eq!(find_problem(script).map(|p| p.line), Some(2), "{script}");
        }
    }

    #[test]
    fn a_string_can_end_in_a_backslash() {
        for script in [
            r#"if header :is "subject" "a\\" { stop; }"#,
            r#"if header :is "subject" ["\\", "b\\\\", "c\"\\"] { stop; }"#,
        ] {
            assert_eq!(find_problem(script), None, "{script}");
        }
        assert!(find_problem(r#"if header :is "subject" "a\" { stop; }"#).is_some());
    }

    #[test]
    fn text_that_only_looks_like_a_folder_id_does_not_change() {
        let script = "require [\"fileinto\", \"mailboxid\", \"vacation\"];\n\
             # fileinto :mailboxid \"M1\" \"A\\\\\";\n\
             /*/ fileinto :mailboxid \"M1\" \"A\\\\\"; */\n\
             vacation text:\n fileinto :mailboxid \"M1\" \"A\\\\\";\n..\n.\n;\n\
             fileinto \"fileinto :mailboxid\";\n";
        assert_eq!(without_false_errors(script), script.as_bytes());
        assert_eq!(find_problem(script), None);
    }

    #[test]
    fn an_unfinished_script_is_read_to_its_end() {
        let script =
            "require \"mailboxid\"; fileinto :mailboxid \"M\\\\\" /* */ # x\n text:\n.\n \"é";
        for (end, _) in script.char_indices() {
            assert_eq!(without_false_errors(&script[..end]).len(), end);
            find_problem(&script[..end]);
        }
    }

    #[test]
    fn a_found_problem_traces_its_line_column_and_error() {
        let (_, captured) = capture(|| {
            find_problem("keep\nstop;\n").expect("should not parse");
        });

        assert!(
            has(&captured, Level::TRACE, "line", "2"),
            "expected a traced line=2, got {captured:?}"
        );
        assert!(
            captured.iter().any(|(_, name, _)| name == "column"),
            "expected a traced column field, got {captured:?}"
        );
        assert!(
            captured.iter().any(|(_, name, _)| name == "error"),
            "expected a traced error field, got {captured:?}"
        );
    }

    #[test]
    fn a_clean_script_traces_no_line_or_column_or_error() {
        let (_, captured) = capture(|| {
            assert_eq!(find_problem("keep;\n"), None);
        });

        assert!(
            captured
                .iter()
                .all(|(_, name, _)| name != "line" && name != "column" && name != "error"),
            "a clean script must not trace a problem field, got {captured:?}"
        );
    }
}
