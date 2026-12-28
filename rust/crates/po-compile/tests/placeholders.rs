// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verifies that every active translated entry in every `.po` catalogue listed
//! in `po/LINGUAS` keeps the same placeholders as its English `msgid`.
//!
//! `jmap_backend_core::i18n::translate_with` substitutes positional `%N$s`
//! placeholders at run time. A missing, mistyped, or out-of-range placeholder
//! in a translation does not crash the module, so the defect ships silently as
//! broken user text. Checking the `.po` files here stops that before build or
//! install.
//!
//! Untranslated (`msgstr ""`) and `#, fuzzy` entries are skipped on purpose:
//! adding a new English message must not wait for a translator, and
//! `po-compile` drops both kinds when emitting a `.mo`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Walks upward from `start` to find the checkout root (marked by `.git`).
fn find_repo_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The root of the checkout, from this crate's manifest directory.
fn repo_root() -> Option<PathBuf> {
    find_repo_root(Path::new(env!("CARGO_MANIFEST_DIR")))
}

/// The language codes listed in `po/LINGUAS`, ignoring comments and blank lines.
fn linguas(root: &Path) -> Vec<String> {
    let path = root.join("po/LINGUAS");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// One parsed entry of a `.po` file.
#[derive(Debug, PartialEq, Eq)]
struct Entry {
    /// 1-based line where `msgid` starts.
    line: usize,
    fuzzy: bool,
    msgid: String,
    msgstr: String,
}

/// One placeholder mismatch found in a translated entry.
#[derive(Debug, PartialEq, Eq)]
struct Mismatch {
    line: usize,
    msgid: String,
    msgstr: String,
    expected: BTreeSet<String>,
    actual: BTreeSet<String>,
}

/// Parses active (non-obsolete) entries from `.po` text.
fn parse_entries(po: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    let mut line_start = 0usize;
    let mut pending_fuzzy = false;
    let mut entry_fuzzy = false;
    let mut msgid: Option<String> = None;
    let mut msgstr: Option<String> = None;
    let mut reading_msgstr = false;

    let flush = |entries: &mut Vec<Entry>,
                 line_start: usize,
                 entry_fuzzy: bool,
                 msgid: &mut Option<String>,
                 msgstr: &mut Option<String>|
     -> Result<(), String> {
        let Some(id) = msgid.take() else {
            return Ok(());
        };
        let Some(translated) = msgstr.take() else {
            return Err(format!("line {line_start}: {id:?} has no msgstr"));
        };
        entries.push(Entry {
            line: line_start,
            fuzzy: entry_fuzzy,
            msgid: id,
            msgstr: translated,
        });
        Ok(())
    };

    for (index, raw) in po.lines().enumerate() {
        let line = index + 1;
        let text = raw.trim();

        if text.is_empty() || text.starts_with("#~") {
            flush(
                &mut entries,
                line_start,
                entry_fuzzy,
                &mut msgid,
                &mut msgstr,
            )?;
            reading_msgstr = false;
            if text.is_empty() {
                pending_fuzzy = false;
            }
            continue;
        }

        if let Some(flags) = text.strip_prefix("#,") {
            if flags.split(',').any(|flag| flag.trim() == "fuzzy") {
                pending_fuzzy = true;
            }
            continue;
        }
        if text.starts_with('#') {
            continue;
        }

        if let Some(rest) = text.strip_prefix("msgid") {
            if rest.starts_with("_plural") {
                return Err(format!("line {line}: msgid_plural is not supported"));
            }
            flush(
                &mut entries,
                line_start,
                entry_fuzzy,
                &mut msgid,
                &mut msgstr,
            )?;
            line_start = line;
            entry_fuzzy = pending_fuzzy;
            pending_fuzzy = false;
            msgid = Some(unquote(rest, line)?);
            msgstr = None;
            reading_msgstr = false;
            continue;
        }

        if let Some(rest) = text.strip_prefix("msgstr") {
            if rest.starts_with('[') {
                return Err(format!("line {line}: msgstr[...] is not supported"));
            }
            if msgid.is_none() {
                return Err(format!("line {line}: msgstr without msgid"));
            }
            msgstr = Some(unquote(rest, line)?);
            reading_msgstr = true;
            continue;
        }

        if text.starts_with('"') {
            let piece = unquote(text, line)?;
            if reading_msgstr {
                msgstr
                    .as_mut()
                    .ok_or_else(|| format!("line {line}: continuation without msgstr"))?
                    .push_str(&piece);
            } else {
                msgid
                    .as_mut()
                    .ok_or_else(|| format!("line {line}: continuation without msgid"))?
                    .push_str(&piece);
            }
            continue;
        }

        return Err(format!("line {line}: unrecognised .po line {text:?}"));
    }

    flush(
        &mut entries,
        line_start,
        entry_fuzzy,
        &mut msgid,
        &mut msgstr,
    )?;
    Ok(entries)
}

/// Decodes one quoted `.po` string piece.
fn unquote(text: &str, line: usize) -> Result<String, String> {
    let trimmed = text.trim();
    if trimmed.len() < 2 || !trimmed.starts_with('"') || !trimmed.ends_with('"') {
        return Err(format!(
            "line {line}: expected quoted string, got {trimmed:?}"
        ));
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut chars = trimmed[1..trimmed.len() - 1].chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let escaped = chars
            .next()
            .ok_or_else(|| format!("line {line}: trailing backslash"))?;
        out.push(match escaped {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'a' => '\x07',
            'b' => '\x08',
            'f' => '\x0c',
            'v' => '\x0b',
            '"' => '"',
            '\\' => '\\',
            other => return Err(format!("line {line}: unknown escape \\{other}")),
        });
    }
    Ok(out)
}

/// Extracts all format-style placeholders from `text`.
///
/// Recognises positional placeholders such as `%1$s` or `%2$d`, bare
/// specifiers such as `%s` or `%d`, and unindexed width/precision forms such
/// as `%1s`. Plain percentages like `50%` (followed by space, punctuation, or
/// end of text) are ignored.
fn extract_placeholders(text: &str) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut found = BTreeSet::new();
    let mut at = 0;

    while at < bytes.len() {
        if bytes[at] != b'%' {
            at += 1;
            continue;
        }
        if bytes.get(at + 1) == Some(&b'%') {
            at += 2;
            continue;
        }

        let mut end = at + 1;
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if bytes.get(end) == Some(&b'$') {
            end += 1;
        }
        if bytes.get(end).is_some_and(u8::is_ascii_alphabetic) {
            found.insert(text[at..=end].to_owned());
            at = end + 1;
        } else {
            at += 1;
        }
    }

    found
}

/// Returns every active translated entry in `po` whose placeholder set differs
/// from its English `msgid`.
fn check_placeholders(po: &str) -> Result<Vec<Mismatch>, String> {
    let mut mismatches = Vec::new();
    for entry in parse_entries(po)? {
        if entry.msgid.is_empty() || entry.msgstr.is_empty() || entry.fuzzy {
            continue;
        }
        let expected = extract_placeholders(&entry.msgid);
        let actual = extract_placeholders(&entry.msgstr);
        if expected != actual {
            mismatches.push(Mismatch {
                line: entry.line,
                msgid: entry.msgid,
                msgstr: entry.msgstr,
                expected,
                actual,
            });
        }
    }
    Ok(mismatches)
}

#[test]
fn all_linguas_catalogues_match_source_placeholders() {
    let Some(root) = repo_root() else {
        eprintln!(
            "skipping all_linguas_catalogues_match_source_placeholders: no `.git` ancestor found"
        );
        return;
    };

    let languages = linguas(&root);
    let mut failures = Vec::new();

    for lang in languages {
        let path = root.join("po").join(format!("{lang}.po"));
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        let mismatches = check_placeholders(&text)
            .unwrap_or_else(|error| panic!("cannot parse {}: {error}", path.display()));
        for mismatch in mismatches {
            failures.push(format!(
                "{}:{}: placeholder mismatch\n  msgid:    {:?}\n  msgstr:   {:?}\n  expected: {:?}\n  actual:   {:?}",
                path.display(),
                mismatch.line,
                mismatch.msgid,
                mismatch.msgstr,
                mismatch.expected,
                mismatch.actual,
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "placeholder mismatch(es) in translated catalogues:\n{}",
        failures.join("\n")
    );
}

#[test]
fn reordered_and_repeated_placeholders_pass() {
    let po = r#"
msgid ""
msgstr "Content-Type: text/plain; charset=UTF-8\n"

msgid "%1$s in %2$s"
msgstr "In %2$s: %1$s (%1$s)"
"#;
    assert_eq!(check_placeholders(po).unwrap(), Vec::new());
}

#[test]
fn wrong_missing_or_extra_placeholders_fail() {
    let po = r#"
msgid ""
msgstr "Content-Type: text/plain; charset=UTF-8\n"

msgid "Error in %1$s"
msgstr "Fehler in %2$s"

msgid "Size %1$s of %2$s"
msgstr "Groesse %1$s"

msgid "Plain text"
msgstr "Text mit %1$s"

msgid "Folder %1$s"
msgstr "Ordner %s"
"#;
    let mismatches = check_placeholders(po).unwrap();
    assert_eq!(mismatches.len(), 4);
    assert_eq!(mismatches[0].expected, BTreeSet::from(["%1$s".to_owned()]));
    assert_eq!(mismatches[0].actual, BTreeSet::from(["%2$s".to_owned()]));
    assert_eq!(
        mismatches[1].expected,
        BTreeSet::from(["%1$s".to_owned(), "%2$s".to_owned()])
    );
    assert_eq!(mismatches[1].actual, BTreeSet::from(["%1$s".to_owned()]));
    assert_eq!(mismatches[2].expected, BTreeSet::new());
    assert_eq!(mismatches[2].actual, BTreeSet::from(["%1$s".to_owned()]));
    assert_eq!(mismatches[3].expected, BTreeSet::from(["%1$s".to_owned()]));
    assert_eq!(mismatches[3].actual, BTreeSet::from(["%s".to_owned()]));
}

#[test]
fn untranslated_fuzzy_and_obsolete_entries_are_not_required() {
    let po = r#"
msgid ""
msgstr "Content-Type: text/plain; charset=UTF-8\n"

msgid "New message %1$s"
msgstr ""

#, fuzzy
msgid "Changed message %1$s"
msgstr "Alte Meldung %2$s"

#~ msgid "Removed %1$s"
#~ msgstr "Entfernt %9$s"
"#;
    assert_eq!(check_placeholders(po).unwrap(), Vec::new());
}

#[test]
fn plain_percent_signs_are_ignored() {
    let po = r#"
msgid ""
msgstr "Content-Type: text/plain; charset=UTF-8\n"

msgid "50% of %1$s"
msgstr "50% von %1$s"
"#;
    assert_eq!(check_placeholders(po).unwrap(), Vec::new());
}
