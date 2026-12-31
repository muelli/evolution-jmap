// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The texts that the user saved offline, for the editors that stay open during the upload.
//!
//! An editor shows the text of the last save. Its stamp names the server version before that
//! save. After the upload, a field that the user sets back to that version looks like no edit,
//! and the save would drop it.
//!
//! Thus each offline save gives its text a new name, its edition. After the upload, the
//! text with that name is the base of the next save from the editor.
//!
//! The texts are only in memory. After a restart of the process, the stamp counts again.

use std::collections::{BTreeSet, VecDeque};

/// The number of texts that a backend keeps.
const KEPT: usize = 64;

/// The size of all texts that a backend keeps. An attachment or a photo can be in the text.
const KEPT_BYTES: usize = 8 * 1024 * 1024;

/// One text of an offline save.
#[derive(Clone)]
pub struct Saved {
    name: String,
    /// The `UID` of the row.
    row: String,
    /// The text in the row, one event, one occurrence or one contact.
    pub text: String,
    /// The id of the object on the server, after the upload.
    id: Option<String>,
}

impl Saved {
    /// The name of the text.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The `UID` that the row had before the upload.
    pub fn row(&self) -> &str {
        &self.row
    }
}

/// The texts of one calendar or address book, the oldest first.
#[derive(Default)]
pub struct Editions(VecDeque<Saved>);

impl Editions {
    /// Keeps `text`, the edition `name` of the row `row`.
    pub fn add(&mut self, name: String, row: String, text: String) {
        self.0.push_back(Saved {
            name,
            row,
            text,
            id: None,
        });
        let mut size: usize = self.0.iter().map(|saved| saved.text.len()).sum();
        while self.0.len() > KEPT || size > KEPT_BYTES {
            let Some(oldest) = self.0.pop_front() else {
                return;
            };
            size -= oldest.text.len();
        }
    }

    /// Keeps `text`, which the row `row` had before its first offline change.
    ///
    /// Such a text has no edition, so its `name` is the stamp of its server version.
    pub fn add_shown(&mut self, name: &str, row: &str, text: &str) {
        if !self.shown(name, row).any(|shown| shown == text) {
            self.add(name.to_owned(), row.to_owned(), text.to_owned());
        }
    }

    /// The texts with the name `name` that the row `row` had. Occurrences can share a stamp.
    pub fn shown<'a>(&'a self, name: &'a str, row: &'a str) -> impl Iterator<Item = &'a str> {
        let is_wanted = move |saved: &&Saved| saved.name == name && saved.row == row;
        self.0.iter().filter(is_wanted).map(|saved| &*saved.text)
    }

    /// All texts that the row `row` had, first those near the edition `name`.
    ///
    /// The text of an occurrence does not have its series. The series that an editor showed is
    /// the last one before that edition, or else the first one after it.
    pub fn texts_near<'a>(
        &'a self,
        name: Option<&str>,
        row: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        let place = self.0.iter().rposition(|saved| Some(&*saved.name) == name);
        let after = place.map_or(self.0.len(), |place| place + 1);
        let texts = self.0.range(..after).rev().chain(self.0.range(after..));
        let of_row = texts.filter(move |saved| saved.row == row);
        of_row.map(|saved| &*saved.text)
    }

    /// Notes that the server has the row `row` as the object `id`.
    ///
    /// `names` are the editions in the text that the upload sent. The user can save again
    /// during the upload, and that edition still waits.
    pub fn uploaded(&mut self, row: &str, names: &BTreeSet<String>, id: &str) {
        let Some(last) = self.0.iter().rposition(|saved| names.contains(&saved.name)) else {
            return;
        };
        for saved in self.0.iter_mut().take(last + 1) {
            if saved.row == row {
                saved.id = Some(id.to_owned());
            }
        }
    }

    /// The edition `name`, and the id of its object, if the server has it.
    pub fn on_server(&self, name: &str) -> Option<(Saved, String)> {
        let saved = self.0.iter().find(|saved| saved.name == name)?;
        Some((saved.clone(), saved.id.clone()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn add(editions: &mut Editions, name: &str, row: &str) {
        editions.add(name.to_owned(), row.to_owned(), format!("text {name}"));
    }

    #[test]
    fn an_upload_brings_the_editions_of_its_row_up_to_the_one_it_sent() {
        let mut editions = Editions::default();
        for (name, row) in [("a", "1"), ("b", "2"), ("c", "1"), ("d", "1")] {
            add(&mut editions, name, row);
        }
        editions.uploaded("1", &names(&["c"]), "CE1");
        let id = |name: &str| editions.on_server(name).map(|(_, id)| id);
        assert_eq!(id("a").as_deref(), Some("CE1"));
        assert_eq!(id("b"), None);
        assert_eq!(id("c").as_deref(), Some("CE1"));
        assert_eq!(id("d"), None, "it was saved during the upload");
        assert_eq!(editions.on_server("c").unwrap().0.text, "text c");
    }

    #[test]
    fn an_upload_with_no_known_edition_changes_nothing() {
        let mut editions = Editions::default();
        add(&mut editions, "a", "1");
        editions.uploaded("1", &names(&["other"]), "CE1");
        assert!(editions.on_server("a").is_none());
    }

    #[test]
    fn a_shown_text_stays_one_time_for_each_row() {
        let mut editions = Editions::default();
        for (row, text) in [("1", "a"), ("1", "b"), ("1", "a"), ("2", "c")] {
            editions.add_shown("stamp", row, text);
        }
        assert!(editions.shown("stamp", "1").eq(["a", "b"]));
        assert!(editions.shown("stamp", "2").eq(["c"]));
        assert_eq!(editions.shown("other", "1").count(), 0);
    }

    #[test]
    fn the_texts_near_an_edition_come_first() {
        let mut editions = Editions::default();
        for (name, row) in [("a", "1"), ("b", "1"), ("c", "2"), ("d", "1"), ("e", "1")] {
            add(&mut editions, name, row);
        }
        let near = |name| editions.texts_near(name, "1").collect::<Vec<_>>();
        assert_eq!(near(Some("b")), ["text b", "text a", "text d", "text e"]);
        assert_eq!(near(None), ["text e", "text d", "text b", "text a"]);
        assert_eq!(near(Some("other")), near(None));
    }

    #[test]
    fn only_the_newest_editions_stay() {
        let mut editions = Editions::default();
        for number in 0..=KEPT {
            add(&mut editions, &number.to_string(), "1");
        }
        editions.uploaded("1", &names(&[&KEPT.to_string()]), "CE1");
        assert!(editions.on_server("0").is_none());
        assert!(editions.on_server("1").is_some());

        editions.add("large".to_owned(), "1".to_owned(), "x".repeat(KEPT_BYTES));
        editions.uploaded("1", &names(&["large"]), "CE1");
        assert!(editions.on_server("1").is_none());
        assert!(editions.on_server("large").is_some());
    }
}
