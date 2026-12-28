// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rows of the Subscriptions page, with no GTK or network calls.

use jmap_collection_sync::resources::{shown_plain_name, tell_names_apart};
use jmap_proto::Id;
use jmap_proto::calendars::Calendar;
use jmap_proto::contacts::AddressBook;

use crate::unicode::composed;

/// The kind of collection in one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CollectionKind {
    AddressBook,
    Calendar,
}

/// One own address book or calendar, and whether Evolution shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub kind: CollectionKind,
    pub id: Id,
    /// The name to show. The id when the server gives no name, and with the id
    /// when another row looks the same.
    pub name: String,
    /// `isSubscribed`. An absent value is `true`, as the fan-out reads it.
    pub shown: bool,
}

/// The rows for `address_books` and `calendars`: address books first, then
/// calendars, each by `sortOrder`, then by name, then by id. A collection
/// with no id gets no row, because a write needs the id.
pub fn build_subscriptions(
    address_books: &[AddressBook],
    calendars: &[Calendar],
) -> Vec<Subscription> {
    let books = address_books.iter().filter_map(|book| {
        row(
            CollectionKind::AddressBook,
            book.id.as_ref(),
            &book.name,
            book.sort_order,
            book.is_subscribed,
        )
    });
    let cals = calendars.iter().filter_map(|calendar| {
        row(
            CollectionKind::Calendar,
            calendar.id.as_ref(),
            &calendar.name,
            calendar.sort_order,
            calendar.is_subscribed,
        )
    });
    let mut rows: Vec<(u32, Subscription)> = books.chain(cals).collect();
    rows.sort_by(|(left_order, left), (right_order, right)| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| left_order.cmp(right_order))
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
    let mut rows: Vec<Subscription> = rows.into_iter().map(|(_, row)| row).collect();
    tell_names_apart(&mut rows, composed, |row| {
        (row.kind, &row.id, &mut row.name)
    });
    rows
}

fn row(
    kind: CollectionKind,
    id: Option<&Id>,
    name: &str,
    sort_order: Option<u32>,
    is_subscribed: Option<bool>,
) -> Option<(u32, Subscription)> {
    let id = id?.clone();
    let name = shown_plain_name(name, &id);
    Some((
        sort_order.unwrap_or(0),
        Subscription {
            kind,
            id,
            name,
            shown: is_subscribed != Some(false),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book(id: &str, name: &str, order: Option<u32>, subscribed: Option<bool>) -> AddressBook {
        let mut book = AddressBook::new(name).with_id(Id::new(id));
        book.sort_order = order;
        book.is_subscribed = subscribed;
        book
    }

    fn calendar(id: &str, name: &str, subscribed: Option<bool>) -> Calendar {
        let mut calendar = Calendar::new(name).with_id(Id::new(id));
        calendar.is_subscribed = subscribed;
        calendar
    }

    #[test]
    fn an_absent_is_subscribed_shows_the_collection_and_false_hides_it() {
        let rows = build_subscriptions(
            &[
                book("B1", "Absent", None, None),
                book("B2", "Hidden", None, Some(false)),
                book("B3", "Shown", None, Some(true)),
            ],
            &[],
        );
        let shown: Vec<(&str, bool)> = rows.iter().map(|r| (r.name.as_str(), r.shown)).collect();
        assert_eq!(
            shown,
            vec![("Absent", true), ("Hidden", false), ("Shown", true)]
        );
    }

    #[test]
    fn books_come_before_calendars_and_each_kind_follows_sort_order_then_name() {
        let rows = build_subscriptions(
            &[
                book("B1", "Zeta", Some(1), None),
                book("B2", "Beta", Some(2), None),
                book("B3", "Alpha", Some(2), None),
            ],
            &[calendar("C1", "Work", None), calendar("C2", "", None)],
        );
        let order: Vec<(CollectionKind, &str)> =
            rows.iter().map(|r| (r.kind, r.name.as_str())).collect();
        assert_eq!(
            order,
            vec![
                (CollectionKind::AddressBook, "Zeta"),
                (CollectionKind::AddressBook, "Alpha"),
                (CollectionKind::AddressBook, "Beta"),
                (CollectionKind::Calendar, "C2"),
                (CollectionKind::Calendar, "Work"),
            ],
            "an empty name shows the id"
        );
    }

    #[test]
    fn a_name_with_nothing_visible_shows_the_id() {
        for name in ["\u{200b}", "\u{202e}", "\u{2800}", "\u{e0061}"] {
            let rows = build_subscriptions(&[book("B1", name, None, None)], &[]);
            assert_eq!(rows[0].name, "B1", "{name:?}");
        }
    }

    #[test]
    fn a_bidi_control_in_a_name_does_not_reach_the_row() {
        let rows = build_subscriptions(
            &[book("B1", "Bo\u{202e}ok", None, None)],
            &[calendar("C1", "\u{2067}Team\u{2069}\n", None)],
        );
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Book", "Team"]);
    }

    #[test]
    fn rows_of_one_kind_that_look_alike_show_their_ids() {
        let rows = build_subscriptions(
            &[
                book("A", "Team", None, None),
                book("B", "Te\u{202e}am", None, None),
                book("C", "Team\u{200d}", None, None),
                book("D", "Team (A)", None, None),
                book("E", "Other", None, None),
            ],
            &[calendar("F", "Team", None)],
        );
        let name = |id: &str| {
            rows.iter()
                .find(|row| row.id.as_str() == id)
                .map(|row| row.name.as_str())
        };
        assert_eq!(name("A"), Some("Team (A)"));
        assert_eq!(name("B"), Some("Team (B)"));
        assert_eq!(name("C"), Some("Team\u{200d} (C)"));
        assert_eq!(name("D"), Some("Team (A) (D)"));
        assert_eq!(name("E"), Some("Other"));
        assert_eq!(name("F"), Some("Team"), "the label names the kind");
    }

    #[test]
    fn rows_with_an_accent_in_one_or_two_characters_show_their_ids() {
        let rows = build_subscriptions(
            &[],
            &[
                calendar("A", "Caf\u{e9}", None),
                calendar("B", "Cafe\u{301}", None),
            ],
        );
        let mut names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["Cafe\u{301} (B)", "Caf\u{e9} (A)"]);
    }

    #[test]
    fn a_collection_without_an_id_gets_no_row() {
        let rows = build_subscriptions(&[AddressBook::new("No id")], &[]);
        assert!(rows.is_empty());
    }
}
