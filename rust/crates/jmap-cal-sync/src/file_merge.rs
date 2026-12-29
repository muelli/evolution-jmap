// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The three-way merge of the file attachments of an event.
//!
//! The base is the copy that the user saw. The rule has three steps:
//!
//! 1. Find what the server now has for each base file. The link key comes
//!    first. But another client can also write the links again with other keys,
//!    so a key whose link is now a different base file proves nothing.
//! 2. Find the base file of each edited file. The rest are new files. An edited
//!    file with the key of a base file and other content replaces that file. It
//!    is new, also when its content is equal to a different base file.
//! 3. Remove a server file only if the user removed its base file and no other
//!    client changed it. If another client changed it, it is a conflict.
//!
//! Each file has at most one partner on each side. If two files are equal, the
//! file that the user kept gets its partner first. If it has none, the link of
//! the other file stays: a duplicate does less harm than a lost file.

use jmap_ical::{InlineAttachment, ResolvedAttachment};

/// What a save does with the files of the server.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The link keys that the user removed.
    pub remove: Vec<String>,
    /// The link keys that the user removed and another client changed.
    pub conflicts: Vec<String>,
    /// The positions of the edited files that the server does not have.
    pub add: Vec<usize>,
    /// True if the user removed a file and no link goes for it, because `server`
    /// does not have that file. A failed download can be the cause.
    pub not_found: bool,
}

/// What the server now has for a base file. The number is a position in the server files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Now {
    Same(usize),
    Changed(usize),
    Gone,
}

/// The sanitized title of a link on the server.
fn title_of(stored: &ResolvedAttachment) -> &str {
    stored.title.as_deref().unwrap_or(&stored.filename)
}

fn stores(stored: &ResolvedAttachment, file: &InlineAttachment) -> bool {
    stored.data == file.data && title_of(stored) == file.effective_filename()
}

pub(crate) fn same_file(a: &InlineAttachment, b: &InlineAttachment) -> bool {
    a.data == b.data && a.effective_filename() == b.effective_filename()
}

/// The merge for `edited`.
///
/// `has_link` tells if the server has a link with this key, also when its
/// download failed. With no base, a server file that `edited` does not hold
/// goes only when `received` is true.
pub(crate) fn plan(
    base: Option<&[InlineAttachment]>,
    edited: &[InlineAttachment],
    server: &[ResolvedAttachment],
    has_link: impl Fn(&str) -> bool,
    received: bool,
) -> Plan {
    let shown = base.unwrap_or_default();
    let (mut kept, rest, replaced) = keep_by_key(shown, edited);
    let (now, mut free) = pair_server(shown, &kept, server, has_link);
    let mut new = keep_by_content(shown, &now, edited, rest, &mut kept);
    new.extend(replaced);
    new.sort_unstable();

    // A new file can be on the server already: another client made the same change.
    let mut in_conflict = vec![false; server.len()];
    for (now, kept) in now.iter().zip(&kept) {
        if let Now::Changed(at) = now {
            free[*at] = true;
            in_conflict[*at] = !kept;
        }
    }
    let mut add = Vec::new();
    for at in new {
        let file = &edited[at];
        let stored = (0..server.len())
            .filter(|&s| free[s] && stores(&server[s], file))
            .max_by_key(|&s| (file.key.as_ref() == Some(&server[s].key), in_conflict[s]));
        match stored {
            Some(s) => free[s] = false,
            None => add.push(at),
        }
    }

    let mut plan = Plan {
        add,
        ..Plan::default()
    };
    if base.is_none() && received {
        let rest = server.iter().zip(&free).filter(|(_, free)| **free);
        plan.remove = rest.map(|(stored, _)| stored.key.clone()).collect();
    }
    // The kept files with no link. Each keeps the link of an equal file.
    let mut lost: Vec<usize> = (0..shown.len())
        .filter(|&b| kept[b] && now[b] == Now::Gone)
        .collect();
    for b in (0..shown.len()).filter(|&b| !kept[b]) {
        match now[b] {
            Now::Same(at) => match lost.iter().position(|&l| same_file(&shown[l], &shown[b])) {
                Some(found) => {
                    lost.swap_remove(found);
                    plan.not_found = true;
                }
                None => plan.remove.push(server[at].key.clone()),
            },
            Now::Changed(at) if free[at] => plan.conflicts.push(server[at].key.clone()),
            Now::Changed(_) => {}
            Now::Gone => plan.not_found = true,
        }
    }
    plan
}

/// Step 1. Also returns which server files have no base file.
fn pair_server(
    base: &[InlineAttachment],
    kept: &[bool],
    server: &[ResolvedAttachment],
    has_link: impl Fn(&str) -> bool,
) -> (Vec<Now>, Vec<bool>) {
    let mut now = vec![Now::Gone; base.len()];
    let mut free = vec![true; server.len()];
    let at_key = |file: &InlineAttachment| {
        let key = file.key.as_deref()?;
        server.iter().position(|stored| stored.key == key)
    };

    for (now, file) in now.iter_mut().zip(base) {
        if let Some(at) = at_key(file)
            && free[at]
            && stores(&server[at], file)
        {
            *now = Now::Same(at);
            free[at] = false;
        }
    }

    // Whether the file can be under a new key. With its content under its key, it is not.
    let moved = |file: &InlineAttachment| match at_key(file) {
        Some(at) => {
            let link = &server[at];
            link.data != file.data || base.iter().any(|other| stores(link, other))
        }
        None => !file.key.as_deref().is_some_and(&has_link),
    };
    let mut order: Vec<usize> = (0..base.len()).collect();
    order.sort_by_key(|&b| !kept[b]);
    for b in order {
        if now[b] == Now::Gone
            && moved(&base[b])
            && let Some(at) =
                (0..server.len()).find(|&at| free[at] && stores(&server[at], &base[b]))
        {
            now[b] = Now::Same(at);
            free[at] = false;
        }
    }

    for b in 0..base.len() {
        // The link is not a change of this file if it is a base file with no link of
        // its own, or if it has nothing in common with this file, which is still there.
        let is_other = |at: usize| {
            let (link, file) = (&server[at], &base[b]);
            let alike = link.data == file.data || title_of(link) == file.effective_filename();
            let lost = |o: usize| !matches!(now[o], Now::Same(_)) && stores(link, &base[o]);
            (0..base.len()).any(lost) || !alike && server.iter().any(|other| stores(other, file))
        };
        if now[b] == Now::Gone
            && let Some(at) = at_key(&base[b])
            && free[at]
            && !is_other(at)
        {
            now[b] = Now::Changed(at);
            free[at] = false;
        }
    }
    (now, free)
}

/// Step 2 for the files with a key. Returns which base files the user kept, the
/// positions of the edited files that replace a base file, and the rest.
fn keep_by_key(
    base: &[InlineAttachment],
    edited: &[InlineAttachment],
) -> (Vec<bool>, Vec<usize>, Vec<usize>) {
    let mut kept = vec![false; base.len()];
    let (mut rest, mut replaced) = (Vec::new(), Vec::new());
    for (at, file) in edited.iter().enumerate() {
        let with_key: Vec<usize> = (0..base.len())
            .filter(|&b| file.key.is_some() && base[b].key == file.key)
            .collect();
        match with_key
            .iter()
            .find(|&&b| !kept[b] && same_file(&base[b], file))
        {
            Some(&b) => kept[b] = true,
            None if with_key.is_empty() => rest.push(at),
            None => replaced.push(at),
        }
    }
    (kept, rest, replaced)
}

/// Step 2 for the files in `rest`. Returns the positions of the new files.
///
/// Of two equal files with no key, nobody can tell which one the user removed.
/// The one that another client changed is kept, so that its change is not lost.
fn keep_by_content(
    base: &[InlineAttachment],
    now: &[Now],
    edited: &[InlineAttachment],
    mut rest: Vec<usize>,
    kept: &mut [bool],
) -> Vec<usize> {
    let rank = |b: &usize| match now[*b] {
        Now::Changed(_) => 0,
        Now::Same(_) => 1,
        Now::Gone => 2,
    };
    rest.retain(|&at| {
        let same = (0..base.len())
            .filter(|&b| !kept[b] && same_file(&base[b], &edited[at]))
            .min_by_key(rank);
        if let Some(b) = same {
            kept[b] = true;
        }
        same.is_none()
    });
    rest
}

#[cfg(test)]
mod tests {
    use super::*;

    type File = (&'static str, &'static str, &'static str);

    /// `(key, title, content)`. An empty key is a file with no key.
    fn shown(files: &[File]) -> Vec<InlineAttachment> {
        let file = |(key, title, data): &File| {
            let mut file = InlineAttachment::new(data.as_bytes().to_vec());
            file.key = Some((*key).to_owned()).filter(|key| !key.is_empty());
            file.filename = Some((*title).to_owned());
            file
        };
        files.iter().map(file).collect()
    }

    fn stored(files: &[File]) -> Vec<ResolvedAttachment> {
        let file = |(key, title, data): &File| {
            ResolvedAttachment::new(*key, *title, data.as_bytes().to_vec())
        };
        files.iter().map(file).collect()
    }

    /// Checks the removed keys, the conflicts and the number of added files.
    #[track_caller]
    fn check(
        base: &[File],
        edited: &[File],
        server: &[File],
        remove: &[&str],
        conflicts: &[&str],
        add: usize,
    ) {
        let plan = plan(
            Some(&shown(base)),
            &shown(edited),
            &stored(server),
            |_| false,
            false,
        );
        assert_eq!(plan.remove, remove, "{plan:?}");
        assert_eq!(plan.conflicts, conflicts, "{plan:?}");
        assert_eq!(plan.add.len(), add, "{plan:?}");
    }

    const X1: File = ("a1", "scan", "X");
    const X2: File = ("a2", "scan", "X");
    const Z2: File = ("a2", "plan", "Z");

    #[test]
    fn a_kept_file_that_another_client_replaced_stays_beside_its_removed_duplicate() {
        let new = ("a1", "scan", "new");
        check(&[X1, X2], &[X1], &[new, X2], &["a2"], &[], 0);
        check(&[X1, X2], &[X2], &[new, X2], &[], &["a1"], 0);
    }

    #[test]
    fn of_two_equal_files_with_no_key_the_change_of_another_client_stays() {
        let edited = ("", "scan", "X");
        let (new1, new2) = (("a1", "scan", "new"), ("a2", "scan", "new"));
        check(&[X1, X2], &[edited], &[new1, X2], &["a2"], &[], 0);
        check(&[X1, X2], &[edited], &[X1, new2], &["a1"], &[], 0);
        check(&[X1, X2], &[edited], &[X2], &[], &[], 0);
        check(&[X1, X2], &[edited], &[X1], &[], &[], 0);
    }

    #[test]
    fn a_copy_does_not_hide_that_another_client_renamed_the_file() {
        let (copy, renamed) = (("a0", "scan", "X"), ("a1", "revised", "X"));
        check(&[X1], &[], &[copy, renamed], &[], &["a1"], 0);
        check(&[X1], &[X1], &[copy, renamed], &[], &[], 0);
        check(&[X1, Z2], &[Z2], &[renamed, X2], &[], &["a1"], 0);
    }

    #[test]
    fn a_file_is_found_under_the_new_key_that_another_client_gave_it() {
        let (x2, z1) = (("a2", "scan", "X"), ("a1", "plan", "Z"));
        check(&[X1, Z2], &[Z2], &[z1, x2], &["a2"], &[], 0);
        check(&[X1, Z2], &[X1], &[z1], &["a1"], &[], 0);
        check(&[X1], &[], &[("b7", "scan", "X")], &["b7"], &[], 0);
    }

    #[test]
    fn a_link_that_did_not_download_is_not_taken_for_a_removed_one() {
        let plan = plan(
            Some(&shown(&[X1])),
            &[],
            &stored(&[("a0", "scan", "X")]),
            |key| key == "a1",
            false,
        );
        let not_found = Plan {
            not_found: true,
            ..Plan::default()
        };
        assert_eq!(plan, not_found);
    }

    #[test]
    fn the_same_change_on_both_sides_is_no_conflict() {
        let new = ("a1", "scan", "new");
        check(&[X1], &[("", "scan", "new")], &[new], &[], &[], 0);
        check(&[X1], &[("", "scan", "own")], &[new], &[], &["a1"], 1);
        check(&[X1], &[X1, ("", "plan", "Z")], &[X1, Z2], &[], &[], 0);
        check(&[X1], &[X1, X2], &[X1], &[], &[], 1);
    }

    #[test]
    fn an_edited_file_with_the_key_of_a_base_file_replaces_that_file() {
        let (y2, replaced) = (("a2", "scan", "Y"), ("a1", "scan", "Y"));
        check(&[X1, y2], &[replaced], &[X1], &["a1"], &[], 1);
        let (own, new) = (("a1", "scan", "own"), ("a1", "scan", "new"));
        check(&[X1], &[own], &[new], &[], &["a1"], 1);
        check(&[X1], &[replaced], &[replaced], &[], &[], 0);
    }

    #[test]
    fn a_kept_file_stays_when_another_client_wrote_the_links_with_other_keys() {
        let (new, x2, z1) = (("a1", "new", "N"), ("a2", "scan", "X"), ("a1", "plan", "Z"));
        check(&[X1, Z2], &[X1], &[new, x2], &[], &[], 0);
        check(&[X1, Z2], &[Z2], &[z1, ("a2", "plan", "Z9")], &[], &[], 0);
        check(&[X1], &[], &[new, x2], &["a2"], &[], 0);
        check(&[X1, X2], &[X2], &[("b7", "scan", "X")], &[], &[], 0);
        check(&[X1, X2], &[X1], &[("b7", "scan", "X")], &[], &[], 0);
    }

    #[test]
    fn a_link_stays_if_it_can_be_the_last_copy_of_a_kept_file() {
        let (new, other) = (("a1", "scan", "new"), ("a1", "plan", "Z"));
        let copy = ("b1", "scan", "X");
        check(&[X1, X2], &[X1], &[X2], &[], &[], 0);
        check(&[X1, X2], &[X2], &[X1], &[], &[], 0);
        check(&[X1, X2], &[X1], &[new, copy], &[], &[], 0);
        check(&[X1, X2], &[X2], &[other, copy], &[], &[], 0);
        check(&[X1], &[], &[new, X2], &["a2"], &[], 0);
    }

    #[test]
    fn a_new_file_that_another_client_added_too_is_not_uploaded() {
        let (new0, new1) = (("a0", "scan", "new"), ("a1", "scan", "new"));
        let own = ("", "scan", "new");
        check(&[X1], &[X1, own], &[new1], &[], &[], 0);
        check(&[X1], &[own], &[new0, new1], &[], &[], 0);
        check(&[X1], &[own], &[new1, new0], &[], &[], 0);
    }

    #[test]
    fn with_no_base_only_a_received_copy_removes_a_file() {
        let server = stored(&[X1, X2, ("a3", "plan", "Z")]);
        let removed = |received| plan(None, &shown(&[X1]), &server, |_| false, received).remove;
        assert_eq!(removed(true), ["a2", "a3"]);
        assert!(removed(false).is_empty());
    }

    /// Each combination of two base files, the edit, and four links on the server.
    #[test]
    fn no_combination_loses_a_file_that_the_user_kept() {
        const FILES: [(&str, &str); 6] = [
            ("scan", "X"),
            ("plan", "Z"),
            ("scan", "X9"),
            ("revised", "X"),
            ("other", "M"),
            ("new", "N"),
        ];
        const KEYS: [&str; 4] = ["a1", "a2", "b1", "b2"];
        // 0 is no link and 7 is a link that did not download.
        for case in 0..8usize.pow(4) * 4 * 4 * 2 {
            let digits = [case % 8, case / 8 % 8, case / 64 % 8, case / 512 % 8];
            let rest = case / 4096;
            let content = [FILES[rest % 2], FILES[rest / 2 % 2]];
            let base = [0, 1].map(|b| (KEYS[b], content[b].0, content[b].1));
            let kept = [rest / 4 % 2 == 1, rest / 8 % 2 == 1];
            let mut edited: Vec<File> = (0..2).filter(|&b| kept[b]).map(|b| base[b]).collect();
            let adds = rest / 16 == 1;
            if adds {
                edited.push(("", "new", "N"));
            }
            let server: Vec<File> = (0..4)
                .filter(|&at| (1..7).contains(&digits[at]))
                .map(|at| (KEYS[at], FILES[digits[at] - 1].0, FILES[digits[at] - 1].1))
                .collect();
            let plan = plan(
                Some(&shown(&base)),
                &shown(&edited),
                &stored(&server),
                |key| (0..4).any(|at| KEYS[at] == key && digits[at] == 7),
                false,
            );
            let trace = format!("{base:?}\n{edited:?}\n{server:?}\n{plan:?}");

            let goes = |key: &str| {
                let mut keys = plan.remove.iter().chain(&plan.conflicts);
                keys.any(|own| own == key)
            };
            let stays = |file: (&str, &str)| {
                let mut links = server.iter();
                links.any(|link| (link.1, link.2) == file && !goes(link.0))
            };
            let removed = |b: usize| !kept[b];
            for link in &server {
                let file = (link.1, link.2);
                let own = (0..2).find(|&b| KEYS[b] == link.0);
                let own_removed = own.is_some_and(removed);
                if plan.remove.iter().any(|key| key == link.0) {
                    assert!((0..2).any(|b| removed(b) && content[b] == file), "{trace}");
                }
                if plan.conflicts.iter().any(|key| key == link.0) {
                    assert!(own_removed && content[own.unwrap()] != file, "{trace}");
                }
                // Another client changed the file that the user kept. A new content
                // counts only if the link of the removed file is under its own key.
                let itself = own_removed && content[own.unwrap()] == file;
                let is_changed = |own: &File| {
                    let version = |l: &File| l.2 == own.2 || itself && l.1 == own.1;
                    let mut links = server.iter();
                    links.any(|l| l.0 == own.0 && version(l) && !goes(l.0))
                };
                let mut same = edited.iter().filter(|own| (own.1, own.2) == file);
                if same.any(|own| !is_changed(own)) {
                    assert!(stays(file), "{file:?} lost {trace}");
                }
            }
            let new_is_there = server.iter().any(|link| link.1 == "new");
            assert_eq!(
                plan.add.len(),
                usize::from(adds && !new_is_there),
                "{trace}"
            );
        }
    }

    /// SplitMix64, so that a failure repeats.
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) % limit as u64) as usize
        }
    }

    #[test]
    fn random_changes_of_two_clients_lose_nothing_that_the_user_did_not_remove() {
        const KEYS: [&str; 4] = ["a1", "a2", "a3", "a4"];
        const COPIES: [&str; 4] = ["a0", "b2", "b3", "b4"];
        for seed in 0..20_000 {
            let mut random = Random(seed);
            let (mut base, mut edited, mut server) = (Vec::new(), Vec::new(), Vec::new());
            let (mut remove, mut changed, mut own) = (Vec::new(), Vec::new(), Vec::new());
            for at in 0..=random.below(4) {
                let file = (
                    KEYS[at],
                    ["scan", "plan"][random.below(2)],
                    ["X", "Z"][random.below(2)],
                );
                base.push(file);
                if random.below(3) == 0 {
                    server.push((COPIES[at], file.1, file.2));
                }
                let theirs = match random.below(5) {
                    0 => Some((file.0, "revised", file.2)),
                    1 => Some((file.0, file.1, "both")),
                    2 => None,
                    _ => Some(file),
                };
                server.extend(theirs);
                match random.below(5) {
                    0 | 1 => {
                        match theirs {
                            Some(theirs) if theirs == file => remove.push(file.0),
                            Some(theirs) => changed.push(theirs),
                            None => {}
                        }
                        // The user replaced the content.
                        match random.below(3) {
                            0 => own.push((file.1, "both")),
                            1 => own.push((file.1, "own")),
                            _ => {}
                        }
                    }
                    _ => edited.push(file),
                }
            }
            if random.below(2) == 0 {
                server.reverse();
            }
            edited.extend(own.iter().map(|(title, data)| ("", *title, *data)));
            // A base file whose link is gone or has new content can be found again as its copy.
            let own_content = |file: &File| {
                let mut links = server.iter();
                links.any(|link| link.0 == file.0 && link.2 == file.2)
            };
            let is_copy = |link: &File, file: &File| {
                !own_content(file) && link.0 != file.0 && (link.1, link.2) == (file.1, file.2)
            };
            let copy_of_removed = |key: &str| {
                let copy = server.iter().find(|link| link.0 == key).unwrap();
                let mut removed = base.iter().filter(|file| !edited.contains(file));
                removed.any(|file| is_copy(copy, file))
            };
            // The link of a removed file stays for an equal file that lost its own link.
            let is_spared = |key: &str| {
                let file = base.iter().find(|file| file.0 == key).unwrap();
                let mut kept = edited
                    .iter()
                    .filter(|own| (own.1, own.2) == (file.1, file.2));
                kept.any(|own| !server.iter().any(|link| link.0 == own.0))
            };
            let plan = plan(
                Some(&shown(&base)),
                &shown(&edited),
                &stored(&server),
                |_| false,
                false,
            );
            let trace = format!("{seed}: {base:?}\n{edited:?}\n{server:?}\n{plan:?}");
            for key in &remove {
                let goes = plan.remove.iter().any(|own| own == key);
                assert!(goes || is_spared(key), "{key} stays {trace}");
            }
            for key in &plan.remove {
                let fine = remove.contains(&key.as_str()) || copy_of_removed(key);
                assert!(fine, "{key} removed {trace}");
            }
            for key in &plan.conflicts {
                assert!(changed.iter().any(|file| file.0 == key), "{key} {trace}");
            }
            for file in &changed {
                let same_change = own.contains(&(file.1, file.2));
                let conflict = plan.conflicts.iter().any(|key| key == file.0);
                // The copy went, and the change stays.
                let original = base.iter().find(|own| own.0 == file.0).unwrap();
                let copied = server.iter().any(|link| is_copy(link, original));
                assert!(
                    conflict || same_change || copied,
                    "{file:?} not reported {trace}"
                );
                assert!(
                    !plan.remove.iter().any(|key| key == file.0),
                    "{file:?} {trace}"
                );
            }
            for (at, (title, data)) in own.iter().enumerate() {
                let at = at + edited.len() - own.len();
                let there = server.iter().any(|file| {
                    (file.1, file.2) == (*title, *data)
                        && !plan.conflicts.iter().any(|key| key == file.0)
                });
                assert!(plan.add.contains(&at) || there, "{title} lost {trace}");
            }
            let first_own = edited.len() - own.len();
            assert!(plan.add.iter().all(|&at| at >= first_own), "{trace}");
        }
    }
}
