//! Overlay v1.2 `components`: reusable actions that `actions` entries
//! refer to by `$ref`.
//!
//! See [Components Object](https://spec.openapis.org/overlay/v1.2.0.html#components-object)
//! and [Reusable Action Object](https://spec.openapis.org/overlay/v1.2.0.html#reusable-action-object).

use crate::apply::ActionReferenceError;
use crate::common::apply::{present_value, unescape_pointer_segment};
use crate::v1_2::action::validate_operation_fields;
use crate::validation::{Context, ValidateWithContext};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;

/// The Components Object.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct Components {
    /// Reusable actions by name, referred to as
    /// `#/components/actions/<name>`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub actions: BTreeMap<String, ReusableAction>,

    /// `x-`-prefixed Specification Extensions.
    ///
    /// Any other key the object does not define is kept here too, so the document
    /// round-trips; validation reports it unless
    /// [`crate::validation::ValidationOptions::IgnoreUnknownFields`] is set.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, Value>>,
}

/// What a `$ref` to a reusable action starts with.
const ACTION_REFERENCE_PREFIX: &str = "#/components/actions/";

/// The reusable action `reference` (`#/components/actions/<name>`)
/// names in `components`: [`ActionReferenceError::Malformed`] when
/// `reference` is not of that form, [`ActionReferenceError::NotFound`]
/// when there are no components or no action of that name.
pub(crate) fn find_reusable_action<'a>(
    components: Option<&'a Components>,
    reference: &str,
) -> Result<&'a ReusableAction, ActionReferenceError> {
    let name = action_name(reference)
        .ok_or_else(|| ActionReferenceError::Malformed(reference.to_owned()))?;
    components
        .and_then(|components| components.actions.get(&name))
        .ok_or_else(|| ActionReferenceError::NotFound(reference.to_owned()))
}

/// The unescaped name in `#/components/actions/<name>`, per the
/// schema's pattern `^#/components/actions/(?:[^~/]|~0|~1)+$`. `$ref`
/// is a URI fragment, so it is percent-decoded before the JSON Pointer
/// is read (RFC 6901 §6): `add%20errors` names `add errors`.
fn action_name(reference: &str) -> Option<String> {
    let encoded = reference.strip_prefix(ACTION_REFERENCE_PREFIX)?;
    let escaped = percent_encoding::percent_decode_str(encoded)
        .decode_utf8()
        .ok()?;
    let valid = !escaped.is_empty() && !escaped.contains('/') && has_only_valid_escapes(&escaped);
    valid.then(|| unescape_pointer_segment(&escaped))
}

/// Whether every `~` in `segment` starts `~0` or `~1` (RFC 6901).
fn has_only_valid_escapes(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    segment
        .match_indices('~')
        .all(|(at, _)| matches!(bytes.get(at + 1), Some(b'0' | b'1')))
}

impl ValidateWithContext for Components {
    fn validate_with_context(&self, ctx: &mut Context) {
        ctx.validate_unknown_fields(&self.extensions);
        ctx.in_field("actions", |ctx| {
            for (name, action) in &self.actions {
                ctx.in_field(name, |ctx| action.validate_with_context(ctx));
            }
        });
    }
}

/// A Reusable Action Object: action fields without a `target`, applied
/// wherever a Reusable Action Reference Object names it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ReusableAction {
    /// Describes the reusable action itself; a resolved action takes
    /// its description from `fields` or the reference instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// The action's fields. Deserializing fails when they set `target`,
    /// which the spec says MUST NOT be provided here.
    #[serde(
        default,
        deserialize_with = "fields_without_target",
        skip_serializing_if = "Option::is_none"
    )]
    pub fields: Option<ReusableActionFields>,

    /// `x-`-prefixed Specification Extensions.
    ///
    /// Any other key the object does not define is kept here too, so the document
    /// round-trips; validation reports it unless
    /// [`crate::validation::ValidationOptions::IgnoreUnknownFields`] is set.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, Value>>,
}

/// `fields` as [`ReusableActionFields`], rejecting `target` during
/// deserialization rather than keeping it in `extensions` for validation:
/// the reference supplies the target. Streams keys through `MapAccess` so
/// duplicate keys are rejected rather than silently overwritten.
fn fields_without_target<'de, D: Deserializer<'de>>(
    de: D,
) -> Result<Option<ReusableActionFields>, D::Error> {
    struct FieldsVisitor;

    impl<'de> Visitor<'de> for FieldsVisitor {
        type Value = ReusableActionFields;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a Reusable Action Object's `fields` map")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut description: Option<Option<String>> = None;
            let mut update: Option<Value> = None;
            let mut copy: Option<Option<String>> = None;
            let mut remove: Option<Option<bool>> = None;
            let mut extensions: BTreeMap<String, Value> = BTreeMap::new();

            while let Some(key) = map.next_key::<String>()? {
                match key.as_str() {
                    "target" => {
                        return Err(A::Error::custom(
                            "a Reusable Action Object's `fields` cannot set `target`; \
                             the Reusable Action Reference Object supplies it",
                        ));
                    }
                    "description" => {
                        if description.is_some() {
                            return Err(A::Error::duplicate_field("description"));
                        }
                        description = Some(map.next_value()?);
                    }
                    "update" => {
                        if update.is_some() {
                            return Err(A::Error::duplicate_field("update"));
                        }
                        update = Some(map.next_value()?);
                    }
                    "copy" => {
                        if copy.is_some() {
                            return Err(A::Error::duplicate_field("copy"));
                        }
                        copy = Some(map.next_value()?);
                    }
                    "remove" => {
                        if remove.is_some() {
                            return Err(A::Error::duplicate_field("remove"));
                        }
                        remove = Some(map.next_value()?);
                    }
                    _ => {
                        if extensions.contains_key(key.as_str()) {
                            return Err(A::Error::custom(format_args!("duplicate field `{key}`")));
                        }
                        let value: Value = map.next_value()?;
                        extensions.insert(key, value);
                    }
                }
            }

            Ok(ReusableActionFields {
                description: description.flatten(),
                update,
                copy: copy.flatten(),
                remove: remove.flatten(),
                extensions: if extensions.is_empty() {
                    None
                } else {
                    Some(extensions)
                },
            })
        }
    }

    struct OptFieldsVisitor;

    impl<'de> Visitor<'de> for OptFieldsVisitor {
        type Value = Option<ReusableActionFields>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an optional Reusable Action Object's `fields` map")
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, de: D2) -> Result<Self::Value, D2::Error> {
            de.deserialize_map(FieldsVisitor).map(Some)
        }
    }

    de.deserialize_option(OptFieldsVisitor)
}

impl ValidateWithContext for ReusableAction {
    fn validate_with_context(&self, ctx: &mut Context) {
        ctx.validate_unknown_fields(&self.extensions);
        if let Some(fields) = &self.fields {
            ctx.in_field("fields", |ctx| fields.validate_with_context(ctx));
        }
    }
}

/// The `fields` of a Reusable Action Object: an Action Object without
/// `target`, every field optional.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ReusableActionFields {
    /// Description of the resolved action, unless the reference sets
    /// its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// As the Action Object's `update`, an explicit `null` included.
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub update: Option<Value>,

    /// As the Action Object's `copy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,

    /// As the Action Object's `remove`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub remove: Option<bool>,

    /// `x-`-prefixed Specification Extensions, carried into the
    /// resolved action.
    ///
    /// Any other key the object does not define (other than `target`, which is
    /// rejected during deserialization) is kept here too, so the document
    /// round-trips; validation reports it unless
    /// [`crate::validation::ValidationOptions::IgnoreUnknownFields`] is set.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, Value>>,
}

impl ValidateWithContext for ReusableActionFields {
    /// The checks that hold for `fields` on their own. Whether the
    /// resolved action does anything is checked where it is referenced.
    fn validate_with_context(&self, ctx: &mut Context) {
        ctx.validate_unknown_fields(&self.extensions);
        validate_operation_fields(
            self.update.as_ref(),
            self.copy.as_deref(),
            self.remove == Some(true),
            ctx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use enumset::EnumSet;
    use serde_json::json;

    #[test]
    fn deserialize_round_trips() {
        let wire = json!({
            "actions": {
                "errors": {
                    "description": "Adds error responses",
                    "fields": { "update": { "responses": {} }, "x-a": 1 },
                    "x-b": 2
                }
            },
            "x-c": 3
        });
        let components: Components = serde_json::from_value(wire.clone()).unwrap();
        let errors = &components.actions["errors"];
        assert_eq!(errors.description.as_deref(), Some("Adds error responses"));
        let fields = errors.fields.as_ref().unwrap();
        assert_eq!(fields.update, Some(json!({ "responses": {} })));
        assert_eq!(serde_json::to_value(&components).unwrap(), wire);
    }

    #[test]
    fn action_name_follows_the_schema_pattern() {
        assert_eq!(action_name("#/components/actions/a").as_deref(), Some("a"));
        assert_eq!(
            action_name("#/components/actions/~1paths~0x").as_deref(),
            Some("/paths~x"),
        );
        assert_eq!(
            action_name("#/components/actions/add%20errors").as_deref(),
            Some("add errors"),
        );
        assert_eq!(
            action_name("#/components/actions/a%7E1b").as_deref(),
            Some("a/b"),
        );
        for bad in [
            "#/components/actions/a%2Fb",
            "#/components/actions/%FF",
            "#/components/actions/",
            "#/components/actions/a/b",
            "#/components/actions/~",
            "#/components/actions/~2",
            "#/components/action/a",
        ] {
            assert_eq!(action_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn deserialize_keeps_explicit_null_update_in_fields() {
        let wire = json!({ "actions": { "clear": { "fields": { "update": null } } } });
        let components: Components = serde_json::from_value(wire.clone()).unwrap();
        let fields = components.actions["clear"].fields.as_ref().unwrap();
        assert_eq!(fields.update, Some(Value::Null));
        assert_eq!(serde_json::to_value(&components).unwrap(), wire);
    }

    #[test]
    fn deserialize_rejects_target_in_fields() {
        let err = serde_json::from_value::<Components>(json!({
            "actions": { "a": { "fields": { "target": "$.b", "update": { "k": 1 } } } }
        }))
        .unwrap_err();
        assert!(
            err.to_string().contains("cannot set `target`"),
            "got: {err}"
        );
    }

    #[test]
    fn deserialize_rejects_duplicate_keys_in_fields() {
        let cases = [
            (
                r#"{"actions":{"a":{"fields":{"description":"x","description":"y"}}}}"#,
                "duplicate field `description`",
            ),
            (
                r#"{"actions":{"a":{"fields":{"update":null,"update":{"k":1}}}}}"#,
                "duplicate field `update`",
            ),
            (
                r#"{"actions":{"a":{"fields":{"copy":"$.a","copy":"$.b"}}}}"#,
                "duplicate field `copy`",
            ),
            (
                r#"{"actions":{"a":{"fields":{"remove":true,"remove":false}}}}"#,
                "duplicate field `remove`",
            ),
            (
                r#"{"actions":{"a":{"fields":{"x-a":1,"x-a":2}}}}"#,
                "duplicate field `x-a`",
            ),
            (
                r#"{"actions":{"a":{"fields":{"extra":1,"extra":2}}}}"#,
                "duplicate field `extra`",
            ),
        ];
        for (raw, expected) in cases {
            let err = serde_json::from_str::<Components>(raw).unwrap_err();
            assert!(
                err.to_string().contains(expected),
                "input {raw}: expected {expected:?}, got: {err}",
            );
        }
    }

    #[test]
    fn deserialize_fields_handles_null_copy_remove_unknown_and_non_map() {
        let null_fields: Components =
            serde_json::from_str(r#"{"actions":{"a":{"fields":null}}}"#).unwrap();
        assert!(null_fields.actions["a"].fields.is_none());

        let populated: Components = serde_json::from_str(
            r#"{"actions":{"a":{"fields":{"description":"d","copy":"$.src","remove":false,"x-a":1,"stray":2}}}}"#,
        )
        .unwrap();
        let fields = populated.actions["a"].fields.as_ref().unwrap();
        assert_eq!(fields.description.as_deref(), Some("d"));
        assert_eq!(fields.copy.as_deref(), Some("$.src"));
        assert_eq!(fields.remove, Some(false));
        assert_eq!(
            fields.extensions,
            Some(BTreeMap::from([
                ("stray".to_owned(), json!(2)),
                ("x-a".to_owned(), json!(1)),
            ])),
        );

        let err =
            serde_json::from_str::<Components>(r#"{"actions":{"a":{"fields":42}}}"#).unwrap_err();
        assert!(err.to_string().contains("`fields` map"), "got: {err}");
    }

    #[test]
    fn validate_reports_conflicting_fields_under_their_name() {
        let components: Components = serde_json::from_value(json!({
            "actions": {
                "bad": { "fields": { "update": {}, "copy": "$.x" } },
                "partial": { "fields": { "description": "No operation yet" } }
            }
        }))
        .unwrap();
        let mut ctx = Context::with_path(EnumSet::empty(), "#.components");
        components.validate_with_context(&mut ctx);
        let errs: Vec<String> = ctx.errors.iter().map(ToString::to_string).collect();
        assert_eq!(
            errs,
            ["#.components.actions.bad.fields: `update` and `copy` are mutually exclusive"],
        );
    }
}
