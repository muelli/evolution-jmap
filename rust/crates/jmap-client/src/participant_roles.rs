// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The `isOwner` and `role` of a participant, next to the RFC 8984 `roles` that they replace
//! (draft-ietf-calext-jscalendarbis-25 §3.4.6).
//!
//! Stalwart 1.4 uses only the new members, and Cyrus 3.13 refuses them. Nothing in the session
//! tells which form a server knows.

use jmap_proto::calendars::CalendarEvent;
use jmap_proto::methods::SetRequest;
use jmap_proto::text::escape_pointer_segment;
use serde_json::{Map, Value};

const IS_OWNER: &str = "isOwner";
const ROLE: &str = "role";
const PARTICIPANTS: &str = "participants";
const OVERRIDES: &str = "recurrenceOverrides";

/// `set` with the new members for each `roles` in it, or `None` if it has no `roles`.
pub(crate) fn with_role_members(
    set: &SetRequest<CalendarEvent>,
) -> Option<SetRequest<CalendarEvent>> {
    let mut set = set.clone();
    let mut added = false;
    for event in set.create.iter_mut().flat_map(|map| map.values_mut()) {
        for participant in event
            .participants
            .iter_mut()
            .flat_map(|map| map.values_mut())
        {
            added |= add_to_participant(participant);
        }
        let overrides = event.recurrence_overrides.iter_mut();
        for instance in overrides.flat_map(|map| map.values_mut()) {
            added |= add_to_patch(instance);
        }
    }
    for patch in set.update.iter_mut().flat_map(|map| map.values_mut()) {
        added |= add_to_patch(patch);
    }
    added.then_some(set)
}

/// Whether the server refused only changes in `response`, and one of them for a new member.
pub(crate) fn refuses_role_members(response: &Value) -> bool {
    let entries = |name: &str| response.get(name).and_then(Value::as_object);
    let done = ["created", "updated"]
        .iter()
        .any(|name| entries(name).is_some_and(|map| !map.is_empty()))
        || response
            .get("destroyed")
            .and_then(Value::as_array)
            .is_some_and(|ids| !ids.is_empty());
    let refused = ["notCreated", "notUpdated"]
        .iter()
        .filter_map(|name| entries(name))
        .flat_map(Map::values)
        .filter(|error| error["type"] == jmap_proto::error::set::INVALID_PROPERTIES)
        .filter_map(|error| error["properties"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .any(|property| {
            let member = property.rsplit(['/', '.']).next();
            // A path in an override has an escaped slash.
            let member = member.and_then(|member| member.rsplit("~1").next());
            matches!(member, Some(IS_OWNER | ROLE))
        });
    refused && !done
}

/// The value of `isOwner` and `role` for a set of `roles`.
fn members_of(roles: &Map<String, Value>) -> (bool, Option<&'static str>) {
    let has = |role: &str| roles.get(role) == Some(&Value::Bool(true));
    let owns = has("owner");
    let role = ["chair", "informational", "optional"]
        .into_iter()
        .find(|role| has(role))
        // Without a role, an owner can look like an organizer that does not attend.
        .or_else(|| (owns && (has("attendee") || has("required"))).then_some("required"));
    (owns, role)
}

fn add_to_participant(participant: &mut Value) -> bool {
    let Some(participant) = participant.as_object_mut() else {
        return false;
    };
    // The server's own values are right, also if its `roles` is old.
    if participant.contains_key(IS_OWNER) || participant.contains_key(ROLE) {
        return false;
    }
    let Some(Value::Object(roles)) = participant.get("roles") else {
        return false;
    };
    let (owns, role) = members_of(roles);
    if owns {
        participant.insert(IS_OWNER.to_owned(), Value::Bool(true));
    }
    if let Some(role) = role {
        participant.insert(ROLE.to_owned(), role.into());
    }
    owns || role.is_some()
}

/// Adds the members to a patch of an event, or to an override, which has the same form.
fn add_to_patch(patch: &mut Value) -> bool {
    let Some(patch) = patch.as_object_mut() else {
        return false;
    };
    let mut added = false;
    let mut members = Vec::new();
    for (path, value) in patch.iter_mut() {
        match path.split('/').collect::<Vec<_>>()[..] {
            [PARTICIPANTS] => {
                for participant in value.as_object_mut().into_iter().flat_map(Map::values_mut) {
                    added |= add_to_participant(participant);
                }
            }
            [PARTICIPANTS, _] => added |= add_to_participant(value),
            [PARTICIPANTS, key, "roles"] => {
                let Some(roles) = value.as_object() else {
                    continue;
                };
                let (owns, role) = members_of(roles);
                let owns = if owns { Value::Bool(true) } else { Value::Null };
                members.push((format!("{PARTICIPANTS}/{key}/{IS_OWNER}"), owns));
                members.push((format!("{PARTICIPANTS}/{key}/{ROLE}"), role.into()));
            }
            [OVERRIDES] => {
                for instance in value.as_object_mut().into_iter().flat_map(Map::values_mut) {
                    added |= add_to_patch(instance);
                }
            }
            [OVERRIDES, _] => added |= add_to_patch(value),
            [OVERRIDES, id, field] => {
                let field = field.replace("~1", "/").replace("~0", "~");
                let mut nested = Value::Object(Map::from_iter([(field.clone(), value.take())]));
                added |= add_to_patch(&mut nested);
                let Value::Object(nested) = nested else {
                    continue;
                };
                for (name, member) in nested {
                    if name == field {
                        *value = member;
                    } else {
                        let name = escape_pointer_segment(&name);
                        members.push((format!("{OVERRIDES}/{id}/{name}"), member));
                    }
                }
            }
            _ => {}
        }
    }
    added |= !members.is_empty();
    patch.extend(members);
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn added(mut patch: Value) -> Value {
        add_to_patch(&mut patch);
        patch
    }

    #[test]
    fn a_new_guest_gets_the_members_of_its_roles() {
        for (roles, members) in [
            (json!({"owner": true}), json!({"isOwner": true})),
            (
                json!({"owner": true, "attendee": true}),
                json!({"isOwner": true, "role": "required"}),
            ),
            (
                json!({"attendee": true, "optional": true}),
                json!({"role": "optional"}),
            ),
            (
                json!({"informational": true}),
                json!({"role": "informational"}),
            ),
            (json!({"chair": true}), json!({"role": "chair"})),
            (json!({"attendee": true}), json!({})),
        ] {
            let mut expected = members;
            expected["roles"] = roles.clone();
            assert_eq!(
                added(json!({"participants/p1": {"roles": roles}})),
                json!({"participants/p1": expected})
            );
        }
    }

    #[test]
    fn a_change_of_roles_replaces_both_members() {
        assert_eq!(
            added(json!({"participants/p1/roles": {"attendee": true}})),
            json!({
                "participants/p1/roles": {"attendee": true},
                "participants/p1/isOwner": null,
                "participants/p1/role": null,
            })
        );
    }

    #[test]
    fn the_overrides_get_the_members_too() {
        let roles = json!({"attendee": true, "optional": true});
        let id = "2027-05-03T09:00:00";
        assert_eq!(
            added(json!({
                format!("recurrenceOverrides/{id}"): {
                    "participants": {"p1": {"roles": roles}},
                },
                format!("recurrenceOverrides/{id}x/participants~1p1~1roles"): roles,
                format!("recurrenceOverrides/{id}x/title"): "Talk",
            })),
            json!({
                format!("recurrenceOverrides/{id}"): {
                    "participants": {"p1": {"roles": roles, "role": "optional"}},
                },
                format!("recurrenceOverrides/{id}x/participants~1p1~1roles"): roles,
                format!("recurrenceOverrides/{id}x/participants~1p1~1isOwner"): null,
                format!("recurrenceOverrides/{id}x/participants~1p1~1role"): "optional",
                format!("recurrenceOverrides/{id}x/title"): "Talk",
            })
        );
    }

    #[test]
    fn the_members_of_the_server_stay() {
        let guest = json!({"participants": {"p1": {"roles": {"attendee": true}, "role": "chair"}}});
        assert_eq!(added(guest.clone()), guest);
    }

    #[test]
    fn only_a_refusal_of_a_new_member_counts() {
        let refusal = |kind: &str, property: &str| json!({"notUpdated": {"e": {"type": kind, "properties": [property]}}});
        for property in [
            "participants/o/isOwner",
            "recurrenceOverrides/2027-05-03T09:00:00/participants~1b~1role",
        ] {
            assert!(refuses_role_members(&refusal(
                "invalidProperties",
                property
            )));
            assert!(!refuses_role_members(&refusal("forbidden", property)));
        }
        assert!(!refuses_role_members(&refusal(
            "invalidProperties",
            "participants/b/roles"
        )));
        let mut partly = refusal("invalidProperties", "participants/o/isOwner");
        partly["updated"] = json!({"f": null});
        assert!(!refuses_role_members(&partly));
    }
}
