//! Overlay v1.2 `actions` entries: an [`Action`] object, or a
//! [`ReusableActionReference`] to an entry of `components.actions`.
//!
//! See [Action Object](https://spec.openapis.org/overlay/v1.2.0.html#action-object)
//! and [Reusable Action Reference Object](https://spec.openapis.org/overlay/v1.2.0.html#reusable-action-reference-object).
//! The Action Object is unchanged from v1.1, but v1.2 lets its `target`
//! select primitive nodes: `update` and `copy` replace them with a
//! primitive value, and `remove` removes them.

use crate::apply::ActionReferenceError;
use crate::v1_2::components::{Components, find_reusable_action};
use crate::validation::{Context, ValidateWithContext};
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct Action {
    /// **Required** RFC 9535 JSONPath selecting the nodes to act on.
    pub target: String,

    /// CommonMark-flavored description of the action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Value merged into the selected nodes; a primitive value replaces
    /// selected primitive nodes. Mutually exclusive with `copy` and with
    /// `remove: true`. An explicit `update: null` is kept as
    /// `Some(Value::Null)`.
    #[serde(
        default,
        deserialize_with = "crate::common::apply::present_value",
        skip_serializing_if = "Option::is_none"
    )]
    pub update: Option<Value>,

    /// RFC 9535 JSONPath selecting exactly one source node in the
    /// working document. The source's value is merged into each
    /// `target` node using the same rules as `update`. Mutually
    /// exclusive with `update` and with `remove: true`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,

    /// When `true`, removes the selected nodes from their container.
    /// Mutually exclusive with `update` and `copy`.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub remove: Option<bool>,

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

impl Action {
    /// Returns `true` if this action's `remove` field is set to `true`.
    #[must_use]
    pub fn is_remove(&self) -> bool {
        self.remove == Some(true)
    }

    /// Returns `true` if the action does something: it sets `update`,
    /// `copy` or `remove: true`.
    #[must_use]
    pub fn has_operation(&self) -> bool {
        self.is_remove() || self.update.is_some() || self.copy.is_some()
    }
}

/// Record the diagnostics `update`, `copy` and `remove` raise on their
/// own, wherever they are set: an invalid `copy` JSONPath, and the
/// combinations the spec makes mutually exclusive.
pub(crate) fn validate_operation_fields(
    update: Option<&Value>,
    copy: Option<&str>,
    remove: bool,
    ctx: &mut Context,
) {
    if let Some(copy) = copy {
        ctx.require_jsonpath("copy", copy);
    }

    // The spec says `update` "has no impact if the `remove` field of
    // this action object is `true`"; the same applies to `copy`. All
    // three combinations are rejected because they almost certainly
    // indicate an authoring mistake.
    if remove && update.is_some() {
        ctx.error("`remove: true` and `update` are mutually exclusive");
    }
    if remove && copy.is_some() {
        ctx.error("`remove: true` and `copy` are mutually exclusive");
    }
    if update.is_some() && copy.is_some() {
        ctx.error("`update` and `copy` are mutually exclusive");
    }
}

impl ValidateWithContext for Action {
    fn validate_with_context(&self, ctx: &mut Context) {
        ctx.validate_unknown_fields(&self.extensions);
        ctx.require_jsonpath("target", &self.target);
        validate_operation_fields(
            self.update.as_ref(),
            self.copy.as_deref(),
            self.is_remove(),
            ctx,
        );

        // Catch the silent-no-op authoring bug.
        if !self.has_operation() {
            ctx.error("action must specify one of `update`, `copy`, or `remove: true`");
        }
    }
}

/// An Overlay v1.2 Reusable Action Reference Object: applies the
/// reusable action `$ref` names to its own `target`.
///
/// The schema allows only `$ref`, `target`, `description` and `x-`
/// extensions here; `update`, `copy` and `remove` belong in the
/// reusable action's `fields`, and deserializing an [`ActionItem`]
/// that sets them beside `$ref` fails.
///
/// The spec's prose says a reference "MAY provide action fields that
/// override values from the referenced reusable action", but its fixed
/// fields table and the schema list only `$ref`, `target` and
/// `description`. This crate follows the table and the schema: the
/// fields a reference overrides are `target` (which `fields` may not
/// set) and `description`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Default)]
pub struct ReusableActionReference {
    /// **Required** `#/components/actions/<name>`, the name escaped per
    /// RFC 6901 (`~` as `~0`, `/` as `~1`).
    #[serde(rename = "$ref")]
    pub reference: String,

    /// **Required** RFC 9535 JSONPath selecting the nodes to act on.
    pub target: String,

    /// Overrides the `description` of the referenced action's `fields`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// `x-`-prefixed Specification Extensions. On resolution they are
    /// merged over the referenced `fields`' extensions, winning on
    /// shared keys.
    ///
    /// Any other key the object does not define (other than `update`, `copy`,
    /// and `remove`, which are rejected during [`ActionItem`] deserialization)
    /// is kept here too, so the document round-trips; validation reports it
    /// unless [`crate::validation::ValidationOptions::IgnoreUnknownFields`] is
    /// set.
    #[serde(flatten)]
    #[serde(with = "crate::common::extensions")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extensions: Option<BTreeMap<String, Value>>,
}

impl ReusableActionReference {
    /// The plain action this reference stands for: the referenced
    /// reusable action's `fields`, with this reference's `target`, its
    /// `description` when it has one, and its `x-` extensions merged over
    /// those of `fields` (any unknown non-`x-` keys are excluded from the
    /// resolved action).
    ///
    /// # Errors
    ///
    /// [`ActionReferenceError::Malformed`] when `$ref` is not
    /// `#/components/actions/<name>`; [`ActionReferenceError::NotFound`]
    /// when `components.actions` has no such entry.
    pub fn resolve(&self, components: Option<&Components>) -> Result<Action, ActionReferenceError> {
        let reusable = find_reusable_action(components, &self.reference)?;
        let fields = reusable.fields.clone().unwrap_or_default();
        let description = self.description.clone().or(fields.description);
        let extensions = merge_extensions(fields.extensions, self.extensions.as_ref());
        Ok(Action {
            target: self.target.clone(),
            description,
            update: fields.update,
            copy: fields.copy,
            remove: fields.remove,
            extensions,
        })
    }
}

/// `x-` extensions from `base` with every `x-` extension of `overrides`
/// inserted over them; `None` when none remain. Non-`x-` unknown keys are
/// excluded from both inputs.
fn merge_extensions(
    base: Option<BTreeMap<String, Value>>,
    overrides: Option<&BTreeMap<String, Value>>,
) -> Option<BTreeMap<String, Value>> {
    use crate::common::extensions::is_extension;

    let mut merged = base.unwrap_or_default();
    merged.retain(|k, _| is_extension(k));
    if let Some(overrides) = overrides {
        merged.extend(
            overrides
                .iter()
                .filter(|(k, _)| is_extension(k))
                .map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

/// One entry of an Overlay v1.2 `actions` list.
#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(untagged)]
pub enum ActionItem {
    /// An inline Action Object.
    Action(Action),
    /// A reference to an entry of `components.actions`.
    Reference(ReusableActionReference),
}

impl ActionItem {
    /// The entry's `target` JSONPath.
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            ActionItem::Action(action) => &action.target,
            ActionItem::Reference(reference) => &reference.target,
        }
    }

    /// The entry as a plain action: an inline action as it is, a
    /// reference resolved through
    /// [`ReusableActionReference::resolve`].
    ///
    /// # Errors
    ///
    /// The reference's [`ActionReferenceError`], when it cannot be
    /// resolved.
    pub fn resolve(
        &self,
        components: Option<&Components>,
    ) -> Result<Cow<'_, Action>, ActionReferenceError> {
        match self {
            ActionItem::Action(action) => Ok(Cow::Borrowed(action)),
            ActionItem::Reference(reference) => reference.resolve(components).map(Cow::Owned),
        }
    }
}

impl From<Action> for ActionItem {
    fn from(action: Action) -> Self {
        ActionItem::Action(action)
    }
}

impl From<ReusableActionReference> for ActionItem {
    fn from(reference: ReusableActionReference) -> Self {
        ActionItem::Reference(reference)
    }
}

/// The fields a Reusable Action Reference Object may not set.
const OPERATION_FIELDS: [&str; 3] = ["update", "copy", "remove"];

impl<'de> Deserialize<'de> for ActionItem {
    /// An entry with `$ref` is a reference, any other an inline action.
    /// A reference that also sets `update`, `copy` or `remove` is
    /// rejected during deserialization rather than kept in `extensions`
    /// for validation. Streams keys through `MapAccess` so duplicate keys
    /// are rejected rather than silently overwritten.
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct ActionItemVisitor;

        impl<'de> Visitor<'de> for ActionItemVisitor {
            type Value = ActionItem;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an Action Object or Reusable Action Reference Object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut reference: Option<String> = None;
                let mut target: Option<String> = None;
                let mut description: Option<Option<String>> = None;
                let mut update: Option<Value> = None;
                let mut copy: Option<Value> = None;
                let mut remove: Option<Value> = None;
                let mut extensions: BTreeMap<String, Value> = BTreeMap::new();

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "$ref" => {
                            if reference.is_some() {
                                return Err(A::Error::duplicate_field("$ref"));
                            }
                            reference = Some(map.next_value()?);
                        }
                        "target" => {
                            if target.is_some() {
                                return Err(A::Error::duplicate_field("target"));
                            }
                            target = Some(map.next_value()?);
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
                                return Err(A::Error::custom(format_args!(
                                    "duplicate field `{key}`"
                                )));
                            }
                            let value: Value = map.next_value()?;
                            extensions.insert(key, value);
                        }
                    }
                }

                let extensions = if extensions.is_empty() {
                    None
                } else {
                    Some(extensions)
                };

                if let Some(reference) = reference {
                    let forbidden = [
                        (OPERATION_FIELDS[0], update.is_some()),
                        (OPERATION_FIELDS[1], copy.is_some()),
                        (OPERATION_FIELDS[2], remove.is_some()),
                    ]
                    .into_iter()
                    .find_map(|(field, present)| present.then_some(field));
                    if let Some(field) = forbidden {
                        return Err(A::Error::custom(format!(
                            "a Reusable Action Reference Object (`$ref`) cannot set `{field}`; \
                             set it in the reusable action's `fields`",
                        )));
                    }
                    let target = target.ok_or_else(|| A::Error::missing_field("target"))?;
                    return Ok(ActionItem::Reference(ReusableActionReference {
                        reference,
                        target,
                        description: description.flatten(),
                        extensions,
                    }));
                }

                let target = target.ok_or_else(|| A::Error::missing_field("target"))?;
                let copy = copy
                    .map(Option::<String>::deserialize)
                    .transpose()
                    .map_err(A::Error::custom)?
                    .flatten();
                let remove = remove
                    .map(Option::<bool>::deserialize)
                    .transpose()
                    .map_err(A::Error::custom)?
                    .flatten();

                Ok(ActionItem::Action(Action {
                    target,
                    description: description.flatten(),
                    update,
                    copy,
                    remove,
                    extensions,
                }))
            }
        }

        de.deserialize_map(ActionItemVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v1_2::components::{ReusableAction, ReusableActionFields};
    use enumset::EnumSet;
    use serde_json::json;

    fn validate(action: &Action) -> Vec<String> {
        let mut ctx = Context::with_path(EnumSet::empty(), "#.actions[0]");
        action.validate_with_context(&mut ctx);
        ctx.errors.iter().map(|e| e.to_string()).collect()
    }

    fn components(name: &str, fields: ReusableActionFields) -> Components {
        Components {
            actions: BTreeMap::from([(
                name.to_owned(),
                ReusableAction {
                    fields: Some(fields),
                    ..Default::default()
                },
            )]),
            extensions: None,
        }
    }

    #[test]
    fn deserialize_inline_action() {
        let item: ActionItem =
            serde_json::from_value(json!({ "target": "$.info", "update": { "x": 1 } })).unwrap();
        let ActionItem::Action(action) = &item else {
            panic!("expected an inline action, got {item:?}");
        };
        assert_eq!(action.update, Some(json!({ "x": 1 })));
        assert_eq!(item.target(), "$.info");
    }

    #[test]
    fn deserialize_keeps_explicit_null_update() {
        let wire = json!({ "target": "$.info.summary", "update": null });
        let action: Action = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(action.update, Some(Value::Null));
        assert!(action.has_operation());
        assert_eq!(serde_json::to_value(&action).unwrap(), wire);

        let action: Action = serde_json::from_value(json!({ "target": "$" })).unwrap();
        assert_eq!(action.update, None);
    }

    #[test]
    fn deserialize_reference_round_trips() {
        let wire = json!({
            "$ref": "#/components/actions/errors",
            "target": "$.paths.*.get",
            "description": "Here",
            "x-note": 1,
        });
        let item: ActionItem = serde_json::from_value(wire.clone()).unwrap();
        let ActionItem::Reference(reference) = &item else {
            panic!("expected a reference, got {item:?}");
        };
        assert_eq!(reference.reference, "#/components/actions/errors");
        assert_eq!(item.target(), "$.paths.*.get");
        assert_eq!(serde_json::to_value(&item).unwrap(), wire);
    }

    #[test]
    fn deserialize_rejects_reference_with_operation_fields() {
        for field in OPERATION_FIELDS {
            let mut wire = json!({ "$ref": "#/components/actions/a", "target": "$" });
            wire[field] = json!(true);
            let err = serde_json::from_value::<ActionItem>(wire).unwrap_err();
            assert!(
                err.to_string().contains(&format!("cannot set `{field}`")),
                "got: {err}",
            );
        }
    }

    #[test]
    fn deserialize_reference_without_target_fails() {
        let err = serde_json::from_value::<ActionItem>(json!({ "$ref": "#/components/actions/a" }))
            .unwrap_err();
        assert!(err.to_string().contains("target"), "got: {err}");
    }

    #[test]
    fn deserialize_action_item_rejects_duplicate_keys() {
        let cases = [
            (
                r#"{"target":"$.a","target":"$.b","remove":true}"#,
                "duplicate field `target`",
            ),
            (
                r#"{"target":"$.a","description":null,"description":"x","remove":true}"#,
                "duplicate field `description`",
            ),
            (
                r#"{"target":"$.a","update":null,"update":{"k":1}}"#,
                "duplicate field `update`",
            ),
            (
                r#"{"target":"$.a","copy":"$.x","copy":"$.y"}"#,
                "duplicate field `copy`",
            ),
            (
                r#"{"target":"$.a","remove":true,"remove":false}"#,
                "duplicate field `remove`",
            ),
            (
                r#"{"target":"$.a","remove":true,"x-a":1,"x-a":2}"#,
                "duplicate field `x-a`",
            ),
            (
                r#"{"target":"$.a","remove":true,"extra":1,"extra":2}"#,
                "duplicate field `extra`",
            ),
            (
                r##"{"$ref":"#/components/actions/a","$ref":"#/components/actions/b","target":"$"}"##,
                "duplicate field `$ref`",
            ),
            (
                r##"{"$ref":"#/components/actions/a","target":"$.a","target":"$.b"}"##,
                "duplicate field `target`",
            ),
            (
                r##"{"$ref":"#/components/actions/a","target":"$","x-k":1,"x-k":2}"##,
                "duplicate field `x-k`",
            ),
        ];
        for (raw, expected) in cases {
            let err = serde_json::from_str::<ActionItem>(raw).unwrap_err();
            assert!(
                err.to_string().contains(expected),
                "input {raw}: expected {expected:?}, got: {err}",
            );
        }
    }

    #[test]
    fn deserialize_action_item_preserves_update_null_copy_unknown_and_ref_order() {
        let item: ActionItem = serde_json::from_str(
            r#"{"target":"$.info.summary","update":null,"x-ext":1,"stray":2}"#,
        )
        .unwrap();
        let ActionItem::Action(action) = item else {
            panic!("expected inline action");
        };
        assert_eq!(action.update, Some(Value::Null));
        assert_eq!(
            action.extensions,
            Some(BTreeMap::from([
                ("stray".to_owned(), json!(2)),
                ("x-ext".to_owned(), json!(1)),
            ])),
        );

        let item: ActionItem =
            serde_json::from_str(r#"{"target":"$.dst","copy":"$.src","description":"d"}"#).unwrap();
        let ActionItem::Action(action) = item else {
            panic!("expected inline action");
        };
        assert_eq!(action.copy.as_deref(), Some("$.src"));
        assert_eq!(action.description.as_deref(), Some("d"));

        // Operation field before `$ref` is still rejected as a forbidden sibling.
        let err = serde_json::from_str::<ActionItem>(
            r##"{"copy":true,"$ref":"#/components/actions/a","target":"$"}"##,
        )
        .unwrap_err();
        assert!(err.to_string().contains("cannot set `copy`"), "got: {err}");

        // Non-object input invokes `expecting`.
        let err = serde_json::from_str::<ActionItem>("42").unwrap_err();
        assert!(err.to_string().contains("Action Object"), "got: {err}");
    }

    #[test]
    fn resolve_takes_fields_then_reference_target_description_and_extensions() {
        let components = components(
            "errors",
            ReusableActionFields {
                description: Some("From fields".into()),
                update: Some(json!({ "responses": {} })),
                extensions: Some(BTreeMap::from([
                    ("x-a".to_owned(), json!("fields")),
                    ("x-b".to_owned(), json!("fields")),
                ])),
                ..Default::default()
            },
        );
        let reference = ReusableActionReference {
            reference: "#/components/actions/errors".into(),
            target: "$.paths.*.get".into(),
            description: Some("From reference".into()),
            extensions: Some(BTreeMap::from([("x-b".to_owned(), json!("reference"))])),
        };
        let action = reference.resolve(Some(&components)).unwrap();
        assert_eq!(action.target, "$.paths.*.get");
        assert_eq!(action.description.as_deref(), Some("From reference"));
        assert_eq!(action.update, Some(json!({ "responses": {} })));
        assert_eq!(
            action.extensions,
            Some(BTreeMap::from([
                ("x-a".to_owned(), json!("fields")),
                ("x-b".to_owned(), json!("reference")),
            ])),
        );
    }

    #[test]
    fn resolve_drops_unknown_non_extension_keys_while_merging_extensions() {
        let comps = components(
            "errors",
            ReusableActionFields {
                update: Some(json!({ "responses": {} })),
                extensions: Some(BTreeMap::from([
                    ("x-shared".to_owned(), json!("from-fields")),
                    ("x-only-fields".to_owned(), json!(1)),
                    ("bogus_fields".to_owned(), json!("drop-me")),
                    ("target".to_owned(), json!("$.wrong")),
                ])),
                ..Default::default()
            },
        );
        let reference = ReusableActionReference {
            reference: "#/components/actions/errors".into(),
            target: "$.paths.*.get".into(),
            description: None,
            extensions: Some(BTreeMap::from([
                ("x-shared".to_owned(), json!("from-ref")),
                ("x-only-ref".to_owned(), json!(2)),
                ("bogus_ref".to_owned(), json!("drop-me-too")),
                ("$ref".to_owned(), json!("evil")),
            ])),
        };
        let action = reference.resolve(Some(&comps)).unwrap();
        assert_eq!(
            action.extensions,
            Some(BTreeMap::from([
                ("x-only-fields".to_owned(), json!(1)),
                ("x-only-ref".to_owned(), json!(2)),
                ("x-shared".to_owned(), json!("from-ref")),
            ])),
        );

        // When both inputs contain only unknown non-`x-` keys, resolved
        // `extensions` becomes `None`.
        let only_unknown = components(
            "only_unknown",
            ReusableActionFields {
                remove: Some(true),
                extensions: Some(BTreeMap::from([("bogus_fields".to_owned(), json!(1))])),
                ..Default::default()
            },
        );
        let ref_only_unknown = ReusableActionReference {
            reference: "#/components/actions/only_unknown".into(),
            target: "$.x".into(),
            description: None,
            extensions: Some(BTreeMap::from([("bogus_ref".to_owned(), json!(2))])),
        };
        let resolved = ref_only_unknown.resolve(Some(&only_unknown)).unwrap();
        assert_eq!(resolved.extensions, None);
    }

    #[test]
    fn resolve_keeps_fields_description_when_reference_has_none() {
        let components = components(
            "a",
            ReusableActionFields {
                description: Some("From fields".into()),
                remove: Some(true),
                ..Default::default()
            },
        );
        let reference = ReusableActionReference {
            reference: "#/components/actions/a".into(),
            target: "$.x".into(),
            ..Default::default()
        };
        let action = reference.resolve(Some(&components)).unwrap();
        assert_eq!(action.description.as_deref(), Some("From fields"));
        assert!(action.is_remove());
        assert!(action.extensions.is_none());
    }

    #[test]
    fn resolve_unescapes_the_name() {
        let components = components(
            "a/b~c",
            ReusableActionFields {
                remove: Some(true),
                ..Default::default()
            },
        );
        let reference = ReusableActionReference {
            reference: "#/components/actions/a~1b~0c".into(),
            target: "$.x".into(),
            ..Default::default()
        };
        assert!(reference.resolve(Some(&components)).unwrap().is_remove());
    }

    #[test]
    fn resolve_reports_unknown_and_malformed_references() {
        let components = components("a", ReusableActionFields::default());
        let reference = |r: &str| ReusableActionReference {
            reference: r.into(),
            target: "$".into(),
            ..Default::default()
        };

        let missing = reference("#/components/actions/b");
        assert_eq!(
            missing.resolve(Some(&components)),
            Err(ActionReferenceError::NotFound(
                "#/components/actions/b".into()
            )),
        );
        assert!(matches!(
            reference("#/components/actions/a").resolve(None),
            Err(ActionReferenceError::NotFound(_)),
        ));
        for malformed in [
            "#/components/actions/",
            "#/components/actions/a/b",
            "#/components/actions/a~2",
            "#/components/actions/a~",
            "#/components/schemas/a",
            "other.yaml#/components/actions/a",
        ] {
            assert_eq!(
                reference(malformed).resolve(Some(&components)),
                Err(ActionReferenceError::Malformed(malformed.into())),
                "{malformed}",
            );
        }
    }

    #[test]
    fn item_resolve_borrows_inline_actions() {
        let item = ActionItem::Action(Action {
            target: "$".into(),
            remove: Some(true),
            ..Default::default()
        });
        assert!(matches!(item.resolve(None), Ok(Cow::Borrowed(_))));
    }

    #[test]
    fn validate_reports_operation_conflicts_and_no_op() {
        let conflicting = Action {
            target: "$.foo".into(),
            update: Some(json!({})),
            copy: Some("$.src".into()),
            remove: Some(true),
            ..Default::default()
        };
        let errs = validate(&conflicting);
        assert!(
            errs.iter()
                .any(|s| s.contains("`remove: true` and `update`"))
        );
        assert!(errs.iter().any(|s| s.contains("`remove: true` and `copy`")));
        assert!(errs.iter().any(|s| s.contains("`update` and `copy`")));

        let no_op = Action {
            target: "$.foo".into(),
            ..Default::default()
        };
        assert!(
            validate(&no_op)
                .iter()
                .any(|s| s.contains("must specify one of `update`, `copy`, or `remove: true`")),
        );
    }

    #[test]
    fn validate_reports_invalid_target_and_copy() {
        let a = Action {
            target: "not a path".into(),
            copy: Some(String::new()),
            ..Default::default()
        };
        let errs = validate(&a);
        assert!(errs.iter().any(|s| s.contains(".target: invalid JSONPath")));
        assert!(
            errs.iter()
                .any(|s| s == "#.actions[0].copy: must not be empty")
        );
    }
}
