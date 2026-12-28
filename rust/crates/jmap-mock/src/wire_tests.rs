// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Characterisation test: the wire output of the collection, notification
//! and singleton `/get` and `/set` handlers must not change.

use jmap_proto::Id;
use jmap_proto::principals::Principal;
use serde_json::{Value, json};

use crate::dispatch::handle_api;
use crate::state::ServerState;

const GOLDEN_PATH: &str = "tests/fixtures/handler-wire.json";
const OTHER: &str = "P-other";

fn call(state: &mut ServerState, caller: Option<&str>, method: &str, arguments: Value) -> Value {
    let body = json!({
        "using": ["urn:ietf:params:jmap:core"],
        "methodCalls": [[method, arguments, "c"]],
    });
    let caller = caller.map(Id::from);
    let body = serde_json::to_vec(&body).expect("serialize request");
    let (status, response) = handle_api(state, &body, caller.as_ref());
    json!({"caller": caller, "status": status, "response": response["methodResponses"][0]})
}

fn seeded_state() -> ServerState {
    let mut state = ServerState::new();
    state.tasks_enabled = true;
    let account = state.add_account("A1", "owner");
    account.seed_current_user_principal(Principal::new("owner"));
    account.seed_identity("Owner", "owner@example.com");
    account.seed_participant_identity("Owner", "mailto:owner@example.com", true);
    account.seed_participant_identity("Second", "mailto:second@example.com", false);
    let book = account.seed_address_book("Book", true);
    account.seed_calendar("Calendar", true);
    let card = json!({"@type": "Card", "uid": "u1", "addressBookIds": {book.as_str(): true}});
    account
        .contact_cards
        .seed(serde_json::from_value(card).expect("card"));
    let blob = account.add_blob("application/sieve", b"keep;".to_vec());
    let script = json!({"name": "one", "blobId": blob.as_str(), "isActive": false});
    account
        .sieve_scripts
        .seed(serde_json::from_value(script).expect("script"));
    let list = serde_json::from_value(json!({"name": "List"})).expect("task list");
    account.task_lists.seed(list);
    for recipient in [OTHER, "P-third"] {
        let notification = json!({
            "@type": "CalendarEventNotification",
            "created": "2026-01-01T00:00:00Z",
            "type": "created",
            "eventId": "E1",
        });
        let notification = serde_json::from_value(notification).expect("notification");
        account
            .calendar_event_notifications
            .seed((Id::from(recipient), notification));
    }
    state
}

fn collection_steps(state: &mut ServerState, out: &mut Vec<Value>) {
    let read = json!({"mayRead": true});
    let cal_read = json!({"mayReadItems": true, "mayReadFreeBusy": true});
    for method in ["AddressBook", "Calendar"] {
        let get = format!("{method}/get");
        let set = format!("{method}/set");
        let shared = if method == "Calendar" {
            &cal_read
        } else {
            &read
        };
        out.push(call(
            state,
            None,
            &get,
            json!({"accountId": "A1", "ids": null}),
        ));
        out.push(call(state, Some(OTHER), &get, json!({"accountId": "A1"})));
        out.push(call(
            state,
            None,
            &set,
            json!({"accountId": "A1", "create": {
                "ok": {"name": "Shared", "shareWith": {OTHER: shared}},
                "hidden": {"name": "Hidden", "shareWith": {OTHER: {"mayDelete": true}}},
                "withId": {"id": "X", "name": "x"},
                "noName": {"name": ""},
                "owner": {"name": "o", "shareWith": {"P1": shared}},
                "badRight": {"name": "b", "shareWith": {OTHER: {"mayFly": true}}},
            }}),
        ));
        out.push(call(
            state,
            None,
            &set,
            json!({"accountId": "A1", "ifInState": "stale"}),
        ));
        let ids: Vec<Id> = all_ids(state, method);
        out.push(call(state, None, &set, json!({"accountId": "A1",
            "update": {ids[0].as_str(): {"shareWith": {OTHER: shared}}, "missing": {"name": "m"}},
            "destroy": ["missing", ids[0].as_str()],
        })));
        out.push(call(
            state,
            None,
            &set,
            json!({"accountId": "A1",
                "update": {ids[0].as_str(): {"shareWith/P1": shared}},
            }),
        ));
        out.push(call(
            state,
            Some(OTHER),
            &get,
            json!({"accountId": "A1", "ids": null}),
        ));
        let mut by_id: Vec<&str> = ids.iter().map(Id::as_str).collect();
        by_id.push("missing");
        out.push(call(
            state,
            Some(OTHER),
            &get,
            json!({"accountId": "A1", "ids": by_id}),
        ));
        out.push(call(state, Some(OTHER), &set, json!({"accountId": "A1",
            "create": {"c": {"name": "mine"}},
            "update": {ids[0].as_str(): {"name": "n"}, ids[2].as_str(): {"name": "n"}, "missing": {"name": "n"}},
            "destroy": [ids[0].as_str(), ids[2].as_str(), "missing"],
        })));
        out.push(call(
            state,
            None,
            &set,
            json!({"accountId": "A1",
                "update": {ids[1].as_str(): {"shareWith": null}},
                "destroy": [ids[2].as_str()],
            }),
        ));
    }
}

fn all_ids(state: &ServerState, method: &str) -> Vec<Id> {
    let account = &state.accounts[&Id::from("A1")];
    match method {
        "Calendar" => account.calendars.iter().map(|(id, _)| id.clone()).collect(),
        _ => account
            .address_books
            .iter()
            .map(|(id, _)| id.clone())
            .collect(),
    }
}

fn flag_steps(out: &mut Vec<Value>) {
    for flag in 0..5 {
        let mut state = seeded_state();
        match flag {
            0 => state.terse_collection_create = true,
            1 => state.id_omitting_collection_create = true,
            2 => state.reject_collection_create = true,
            3 => state.new_collections_default_unsubscribed = true,
            _ => state.calendar_destroy_rejects_remove_contents = true,
        }
        for method in ["AddressBook/set", "Calendar/set"] {
            out.push(call(
                &mut state,
                None,
                method,
                json!({"accountId": "A1", "create": {
                    "a": {"name": "A"}, "b": {"name": "B", "isSubscribed": true},
                }}),
            ));
            let ids = all_ids(&state, method.trim_end_matches("/set"));
            out.push(call(
                &mut state,
                None,
                method,
                json!({"accountId": "A1",
                    "destroy": [ids[0].as_str()], "onDestroyRemoveContents": true,
                }),
            ));
        }
        out.push(call(
            &mut state,
            None,
            "ContactCard/get",
            json!({"accountId": "A1"}),
        ));
    }
}

fn notification_steps(state: &mut ServerState, out: &mut Vec<Value>) {
    for method in ["ShareNotification", "CalendarEventNotification"] {
        let get = format!("{method}/get");
        let set = format!("{method}/set");
        for caller in [None, Some(OTHER)] {
            out.push(call(
                state,
                caller,
                &get,
                json!({"accountId": "A1", "ids": null}),
            ));
        }
        let ids: Vec<String> = match method {
            "ShareNotification" => ids_of(&state.accounts[&Id::from("A1")].share_notifications),
            _ => ids_of(&state.accounts[&Id::from("A1")].calendar_event_notifications),
        };
        let mut by_id: Vec<&str> = ids.iter().map(String::as_str).collect();
        by_id.push("missing");
        out.push(call(
            state,
            Some(OTHER),
            &get,
            json!({"accountId": "A1", "ids": by_id}),
        ));
        out.push(call(
            state,
            Some(OTHER),
            &set,
            json!({"accountId": "A1", "ifInState": "x"}),
        ));
        let created = json!({"created": "2026-01-01T00:00:00Z", "eventId": "E1",
            "objectType": "Calendar", "objectId": "C1", "objectAccountId": "A1"});
        out.push(call(
            state,
            Some(OTHER),
            &set,
            json!({"accountId": "A1",
                "create": {"n": created}, "update": {ids[0].as_str(): {}},
                "destroy": by_id,
            }),
        ));
        out.push(call(state, Some(OTHER), &get, json!({"accountId": "A1"})));
    }
}

fn ids_of<T>(store: &crate::state::Store<T>) -> Vec<String> {
    store.iter().map(|(id, _)| id.as_str().to_owned()).collect()
}

fn singleton_steps(state: &mut ServerState, out: &mut Vec<Value>) {
    for method in [
        "Identity/get",
        "ParticipantIdentity/get",
        "VacationResponse/get",
        "SieveScript/get",
        "Quota/get",
        "TaskList/get",
        "Task/get",
    ] {
        out.push(call(state, None, method, json!({"accountId": "A1"})));
        out.push(call(
            state,
            None,
            method,
            json!({"accountId": "A1", "ids": ["missing"]}),
        ));
        out.push(call(state, None, method, json!({"accountId": "nope"})));
    }
    let identities = ids_of(&state.accounts[&Id::from("A1")].participant_identities);
    out.push(call(
        state,
        None,
        "ParticipantIdentity/set",
        json!({"accountId": "A1",
            "ifInState": "stale",
        }),
    ));
    out.push(call(state, None, "ParticipantIdentity/set", json!({"accountId": "A1",
        "create": {
            "n": {"name": "New", "calendarAddress": "mailto:new@example.com"},
            "id": {"id": "x", "name": "x"},
            "dup": {"name": "d", "calendarAddress": "mailto:owner@example.com"},
        },
        "update": {identities[1].as_str(): {"name": "Renamed"}, identities[0].as_str(): {"id": "y"},
            "missing": {"name": "m"}},
        "destroy": [identities[0].as_str(), identities[1].as_str(), "missing"],
    })));
    out.push(call(
        state,
        None,
        "VacationResponse/set",
        json!({"accountId": "A1",
            "ifInState": "stale",
        }),
    ));
    out.push(call(
        state,
        None,
        "VacationResponse/set",
        json!({"accountId": "A1",
            "create": {"v": {}},
            "update": {"singleton": {"isEnabled": true, "subject": "Away"}, "missing": {}},
            "destroy": ["singleton"],
        }),
    ));
    out.push(call(
        state,
        None,
        "VacationResponse/set",
        json!({"accountId": "A1",
            "update": {"singleton": {"isEnabled": "yes"}},
        }),
    ));
    out.push(call(
        state,
        None,
        "VacationResponse/set",
        json!({"accountId": "A1",
            "update": {"singleton": {"id": "other"}},
        }),
    ));
    let scripts = ids_of(&state.accounts[&Id::from("A1")].sieve_scripts);
    let blob = state
        .accounts
        .get_mut(&Id::from("A1"))
        .expect("account")
        .add_blob("application/sieve", b"discard;".to_vec());
    out.push(call(
        state,
        None,
        "SieveScript/set",
        json!({"accountId": "A1",
            "ifInState": "stale",
        }),
    ));
    out.push(call(state, None, "SieveScript/set", json!({"accountId": "A1",
        "create": {"s": {"name": "two", "blobId": blob.as_str()}, "dup": {"name": "one", "blobId": blob.as_str()}},
        "update": {scripts[0].as_str(): {"name": "uno"}, "missing": {"name": "m"}},
        "onSuccessActivateScript": "#s",
    })));
    // The refused parts above stop the activation, so ask for it alone.
    let created = ids_of(&state.accounts[&Id::from("A1")].sieve_scripts)
        .pop()
        .expect("the created script");
    out.push(call(
        state,
        None,
        "SieveScript/set",
        json!({"accountId": "A1",
            "onSuccessActivateScript": created.as_str(),
        }),
    ));
    let active = state.accounts[&Id::from("A1")]
        .sieve_scripts
        .iter()
        .find(|(_, script)| script.is_active)
        .map(|(id, _)| id.as_str().to_owned())
        .unwrap_or_default();
    out.push(call(
        state,
        None,
        "SieveScript/set",
        json!({"accountId": "A1",
            "destroy": [scripts[0].as_str(), active, "missing"],
        }),
    ));
    out.push(call(
        state,
        None,
        "SieveScript/get",
        json!({"accountId": "A1"}),
    ));
}

#[test]
fn handler_wire_output_is_unchanged() {
    let mut out = Vec::new();
    let mut state = seeded_state();
    collection_steps(&mut state, &mut out);
    notification_steps(&mut state, &mut out);
    singleton_steps(&mut state, &mut out);
    flag_steps(&mut out);
    let actual = serde_json::to_string_pretty(&out).expect("serialize") + "\n";
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN_PATH);
    if std::env::var_os("JMAP_MOCK_BLESS").is_some() {
        std::fs::write(&path, &actual).expect("write golden file");
    }
    let expected = std::fs::read_to_string(&path).expect("read golden file");
    assert!(actual == expected, "wire output differs from {GOLDEN_PATH}");
}
