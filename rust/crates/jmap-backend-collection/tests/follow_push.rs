// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Tests for the decisions of the push follower of a collection: which accounts
// and types it watches after a fan-out, when it restarts its subscription, and
// when a burst of pushes becomes one new fan-out.

use std::time::{Duration, Instant};

use jmap_backend_collection::follow_push::{DEBOUNCE, Fire, Follow, MAX_DELAY, Watch, watch_of};
use jmap_client::Credentials;
use jmap_collection_sync::{CollectionLayout, Fanout, Parts, ServiceAccount, SharedListing};
use jmap_proto::Id;

fn account(id: &str) -> ServiceAccount {
    ServiceAccount {
        id: Id::new(id),
        name: id.to_owned(),
        read_only: false,
    }
}

fn fanout(parts: Parts, contacts: &str, calendars: &str, shared: &[&str]) -> Fanout {
    Fanout {
        parts,
        layout: CollectionLayout {
            mail: None,
            contacts: Some(account(contacts)),
            calendars: Some(account(calendars)),
        },
        address_books: Vec::new(),
        calendars: Vec::new(),
        shared: shared
            .iter()
            .map(|id| SharedListing {
                account: account(id),
                address_books: None,
                calendars: None,
            })
            .collect(),
    }
}

fn password(secret: &str) -> Credentials {
    Credentials::Basic {
        user: "vera".to_owned(),
        password: secret.to_owned(),
    }
}

fn ids(names: &[&str]) -> Vec<Id> {
    names.iter().map(|name| Id::new(*name)).collect()
}

#[test]
fn the_watch_names_the_own_and_each_shared_account_once() {
    let watch = watch_of(
        &fanout(Parts::ALL, "a1", "a1", &["s1", "s2"]),
        &password("x"),
    )
    .expect("two parts are on");
    assert_eq!(watch.accounts, ids(&["a1", "s1", "s2"]));
    assert_eq!(watch.types, vec!["AddressBook", "Calendar"]);
}

#[test]
fn the_watch_names_a_separate_calendar_account() {
    let watch = watch_of(&fanout(Parts::ALL, "a1", "c1", &[]), &password("x")).unwrap();
    assert_eq!(watch.accounts, ids(&["a1", "c1"]));
}

#[test]
fn a_part_that_is_off_is_not_watched() {
    let parts = Parts {
        contacts: false,
        ..Parts::ALL
    };
    let watch = watch_of(&fanout(parts, "a1", "c1", &[]), &password("x")).unwrap();
    assert_eq!(watch.types, vec!["Calendar"]);
    assert_eq!(watch.accounts, ids(&["c1"]));
}

#[test]
fn nothing_is_watched_when_contacts_and_calendars_are_off() {
    let parts = Parts {
        mail: true,
        contacts: false,
        calendars: false,
    };
    assert!(watch_of(&fanout(parts, "a1", "a1", &["s1"]), &password("x")).is_none());
}

#[test]
fn the_same_login_and_accounts_give_the_same_watch() {
    // A fan-out that its own push started must not restart the subscription:
    // the first connect of the new subscription would start a fan-out again.
    let fanout = fanout(Parts::ALL, "a1", "a1", &["s1"]);
    assert_eq!(
        watch_of(&fanout, &password("x")),
        watch_of(&fanout, &password("x"))
    );
}

#[test]
fn new_credentials_give_a_new_watch() {
    // A new OAuth 2.0 token must reach the subscription on the shared socket,
    // which takes the credentials of the client that started it.
    let fanout = fanout(Parts::ALL, "a1", "a1", &[]);
    assert_ne!(
        watch_of(&fanout, &password("x")),
        watch_of(&fanout, &password("y"))
    );
    assert_ne!(
        watch_of(&fanout, &Credentials::Bearer("t1".to_owned())),
        watch_of(&fanout, &Credentials::Bearer("t2".to_owned()))
    );
}

#[test]
fn a_new_shared_account_gives_a_new_watch() {
    assert_ne!(
        watch_of(&fanout(Parts::ALL, "a1", "a1", &[]), &password("x")),
        watch_of(&fanout(Parts::ALL, "a1", "a1", &["s1"]), &password("x"))
    );
}

#[test]
fn the_watch_does_not_show_the_secret() {
    let watch: Watch =
        watch_of(&fanout(Parts::ALL, "a1", "a1", &[]), &password("hunter2")).unwrap();
    assert!(!format!("{watch:?}").contains("hunter2"));
}

#[test]
fn only_the_first_push_of_a_burst_starts_a_timer() {
    let follow = Follow::default();
    let now = Instant::now();
    assert!(follow.pushed(now));
    assert!(!follow.pushed(now + Duration::from_millis(100)));
    assert!(!follow.pushed(now + Duration::from_millis(200)));
}

#[test]
fn a_burst_gives_one_fan_out_after_a_quiet_time() {
    let follow = Follow::default();
    let start = Instant::now();
    follow.pushed(start);
    let last = start + Duration::from_millis(1500);
    follow.pushed(last);
    // The timer of the first push fires during the burst: wait for quiet.
    assert_eq!(
        follow.fire(start + DEBOUNCE),
        Fire::Wait(DEBOUNCE - Duration::from_millis(500))
    );
    assert_eq!(follow.fire(last + DEBOUNCE), Fire::Repopulate);
    // The burst is over. A new push starts a new timer.
    assert!(follow.pushed(last + DEBOUNCE + Duration::from_millis(1)));
}

#[test]
fn an_endless_burst_still_gives_a_fan_out_after_the_longest_delay() {
    let follow = Follow::default();
    let start = Instant::now();
    follow.pushed(start);
    let mut now = start;
    while now < start + MAX_DELAY {
        now += Duration::from_millis(500);
        follow.pushed(now);
    }
    assert_eq!(follow.fire(now), Fire::Repopulate);
}

#[test]
fn no_fan_out_while_a_local_change_of_a_collection_runs() {
    let follow = Follow::default();
    let start = Instant::now();
    let change = follow.local_change();
    follow.pushed(start);
    // Also after the longest delay: a fan-out during a create can remove the
    // new child before the create exports it.
    assert_eq!(follow.fire(start + MAX_DELAY), Fire::Wait(DEBOUNCE));
    drop(change);
    assert_eq!(follow.fire(start + MAX_DELAY), Fire::Repopulate);
}

#[test]
fn two_local_changes_both_hold_the_fan_out() {
    let follow = Follow::default();
    let start = Instant::now();
    let first = follow.local_change();
    let second = follow.local_change();
    follow.pushed(start);
    drop(first);
    assert_eq!(follow.fire(start + DEBOUNCE), Fire::Wait(DEBOUNCE));
    drop(second);
    assert_eq!(follow.fire(start + DEBOUNCE), Fire::Repopulate);
}

#[test]
fn a_timer_with_no_push_does_nothing() {
    // A timer that outlived a reset must not run a fan-out of its own.
    assert_eq!(Follow::default().fire(Instant::now()), Fire::Idle);
}

#[test]
fn a_local_change_that_runs_or_started_after_the_mark_is_seen() {
    let follow = Follow::default();
    let mark = follow.local_change_mark();
    assert!(!follow.local_change_since(mark), "nothing changed");
    {
        let _change = follow.local_change();
        assert!(follow.local_change_since(mark), "a change that runs");
    }
    assert!(
        follow.local_change_since(mark),
        "a change that started and ended after the mark"
    );
    let running = follow.local_change();
    let during = follow.local_change_mark();
    assert!(
        follow.local_change_since(during),
        "a change that started before the mark and still runs"
    );
    drop(running);
    assert!(!follow.local_change_since(follow.local_change_mark()));
}

#[test]
fn a_local_change_that_ran_at_the_mark_and_ended_before_the_check_is_seen() {
    // A create can change the server after the listing of a fan-out that
    // took its mark during the create. The fan-out must not remove its child.
    let follow = Follow::default();
    let running = follow.local_change();
    let mark = follow.local_change_mark();
    drop(running);
    assert!(
        follow.local_change_since(mark),
        "a change that ran at the mark and ended before the check"
    );
    assert!(!follow.local_change_since(follow.local_change_mark()));
}
