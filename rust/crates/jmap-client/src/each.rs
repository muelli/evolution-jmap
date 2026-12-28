// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parses each object of a `/get` answer on its own, so that one bad object
//! does not make the whole answer fail.

use jmap_proto::Id;
use jmap_proto::methods::InvalidObject;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

/// One object of a `/get` answer: the parsed object, or why it does not parse.
pub(crate) enum Each<T> {
    Parsed(T),
    Invalid(InvalidObject),
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Each<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(match T::deserialize(&value) {
            Ok(object) => Self::Parsed(object),
            Err(error) => Self::Invalid(invalid_object::<T>(&value, &error)),
        })
    }
}

/// The record of `value`, an object that does not parse as `T`.
///
/// The reason names each property whose removal lets the object parse. Values
/// can hold personal data, so the reason never contains one.
fn invalid_object<T: DeserializeOwned>(value: &Value, error: &serde_json::Error) -> InvalidObject {
    let id = value.get("id").and_then(Value::as_str).map(Id::from);
    let Some(object) = value.as_object() else {
        return InvalidObject::new(id, "the object is not a JSON object");
    };
    let culprits: Vec<String> = object
        .keys()
        .filter(|key| parses_without::<T>(object, key))
        .map(|key| format!("\"{}\"", key.escape_debug()))
        .collect();
    let reason = if culprits.is_empty() {
        format!(
            "no single property is at fault: {}",
            without_values(&error.to_string())
        )
    } else {
        format!("property {} does not parse", culprits.join(", "))
    };
    InvalidObject::new(id, reason)
}

/// Whether `object` parses as `T` without the property `key`.
fn parses_without<T: DeserializeOwned>(object: &Map<String, Value>, key: &str) -> bool {
    let mut rest = object.clone();
    rest.remove(key);
    T::deserialize(&Value::Object(rest)).is_ok()
}

/// `message` with the text of each quoted or back-quoted part replaced by `...`.
///
/// Serde quotes a string value with `"` and a number or a variant with a back quote.
fn without_values(message: &str) -> String {
    let mut kept = String::with_capacity(message.len());
    let mut chars = message.chars();
    while let Some(c) = chars.next() {
        kept.push(c);
        if c != '"' && c != '`' {
            continue;
        }
        let mut escaped = false;
        for inner in chars.by_ref() {
            if escaped {
                escaped = false;
            } else if inner == '\\' {
                escaped = true;
            } else if inner == c {
                break;
            }
        }
        kept.push_str("...");
        kept.push(c);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Thing {
        id: Option<Id>,
        count: Option<u32>,
        flag: Option<bool>,
        name: String,
    }

    fn parse(value: Value) -> Each<Thing> {
        serde_json::from_value(value).unwrap()
    }

    fn reason(value: Value) -> (Option<Id>, String) {
        match parse(value) {
            Each::Invalid(bad) => (bad.id, bad.reason),
            Each::Parsed(thing) => panic!("parsed: {thing:?}"),
        }
    }

    #[test]
    fn a_good_object_parses() {
        assert!(matches!(
            parse(json!({"id": "a", "count": 2, "name": "x"})),
            Each::Parsed(_)
        ));
    }

    #[test]
    fn a_bad_optional_property_is_named() {
        let (id, reason) = reason(json!({"id": "a", "count": -1, "name": "x"}));
        assert_eq!(id, Some(Id::from("a")));
        assert_eq!(reason, "property \"count\" does not parse");
    }

    #[test]
    fn two_bad_properties_give_the_redacted_error() {
        let (_, reason) = reason(json!({"id": "a", "count": -1, "flag": "Alice", "name": "x"}));
        assert!(
            reason.starts_with("no single property is at fault: "),
            "{reason}"
        );
        assert!(
            !reason.contains("Alice") && !reason.contains("-1"),
            "{reason}"
        );
    }

    #[test]
    fn a_bad_required_property_gives_the_redacted_error() {
        let (_, reason) = reason(json!({"id": "a", "name": "Alice Example".len()}));
        assert!(
            reason.starts_with("no single property is at fault: "),
            "{reason}"
        );
        assert!(!reason.contains("13"), "{reason}");
    }

    #[test]
    fn an_object_without_a_string_id_has_no_id() {
        let (id, _) = reason(json!({"id": 7, "name": 1}));
        assert_eq!(id, None);
        assert_eq!(reason(json!("Alice")).1, "the object is not a JSON object");
    }

    #[test]
    fn without_values_hides_each_quoted_text() {
        assert_eq!(
            without_values(r#"invalid type: string "Al\"ice", expected u32"#),
            r#"invalid type: string "...", expected u32"#
        );
        assert_eq!(
            without_values("invalid value: integer `-1`, expected u32"),
            "invalid value: integer `...`, expected u32"
        );
    }
}
