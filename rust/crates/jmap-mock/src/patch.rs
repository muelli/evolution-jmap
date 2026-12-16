// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Apply RFC 8620 §5.3 `PatchObject` updates.
//! Treat keys as relative paths.
//! Remove a value when the patch value is `null`.
//! Replace a value for any other patch value.

use serde_json::{Map, Value};

/// Apply `patch` to `target`.
/// Create missing intermediate objects.
/// Return an error if a path crosses a non-object value.
pub(crate) fn apply_patch(target: &mut Value, patch: &Map<String, Value>) -> Result<(), String> {
    let Value::Object(_) = target else {
        return Err("patch target is not an object".to_owned());
    };

    for (path, new_value) in patch {
        let segments: Vec<String> = path
            .split('/')
            .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
            .collect();
        let Some((leaf, parents)) = segments.split_last() else {
            return Err("empty patch path".to_owned());
        };

        let mut current = &mut *target;
        for parent in parents {
            let map = current
                .as_object_mut()
                .ok_or_else(|| format!("{path}: {parent} is not an object"))?;
            current = map
                .entry(parent.clone())
                .or_insert_with(|| Value::Object(Map::new()));
        }
        let map = current
            .as_object_mut()
            .ok_or_else(|| format!("{path}: parent is not an object"))?;
        if new_value.is_null() {
            map.remove(leaf);
        } else {
            map.insert(leaf.clone(), new_value.clone());
        }
    }
    Ok(())
}

/// The first path of `patch` with a parent that `target` does not hold.
/// RFC 8620 section 5.3 requires each part before the last to exist.
pub(crate) fn missing_parent<'a>(target: &Value, patch: &'a Map<String, Value>) -> Option<&'a str> {
    patch.keys().map(String::as_str).find(|path| {
        let mut segments: Vec<String> = path
            .split('/')
            .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
            .collect();
        segments.pop();
        let mut current = target;
        segments.iter().any(|parent| match current.get(parent) {
            Some(next) if next.is_object() => {
                current = next;
                false
            }
            _ => true,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{apply_patch, missing_parent};
    use serde_json::json;

    #[test]
    fn top_level_pointer_and_removal() {
        let mut target = json!({"keywords": {"$draft": true}, "subject": "x"});
        let patch = json!({
            "keywords/$seen": true,
            "mailboxIds": {"M2": true},
            "subject": null,
        });
        apply_patch(&mut target, patch.as_object().unwrap()).unwrap();
        assert_eq!(
            target,
            json!({
                "keywords": {"$draft": true, "$seen": true},
                "mailboxIds": {"M2": true},
            })
        );
    }

    #[test]
    fn a_parent_must_exist() {
        let target = json!({"keywords": {}, "overrides": null});
        let patch = json!({"keywords/$seen": true, "title": "x"});
        assert_eq!(missing_parent(&target, patch.as_object().unwrap()), None);
        let patch = json!({"overrides/a/b": true});
        assert_eq!(
            missing_parent(&target, patch.as_object().unwrap()),
            Some("overrides/a/b")
        );
        let patch = json!({"absent/a": 1});
        assert_eq!(
            missing_parent(&target, patch.as_object().unwrap()),
            Some("absent/a")
        );
    }
}
