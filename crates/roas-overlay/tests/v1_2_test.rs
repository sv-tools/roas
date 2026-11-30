//! Integration tests for Overlay v1.2: load fixtures from
//! `tests/v1_2_data/`, parse them, validate, apply, and compare
//! against checked-in `*.expected.json` fixtures.

#![cfg(feature = "v1_2")]

#[path = "support/yaml.rs"]
mod yaml;

use enumset::EnumSet;
use roas_overlay::apply::{ActionReferenceError, Apply, ApplyErrorKind, ApplyOptions, Operation};
use roas_overlay::v1_2::{ActionItem, Overlay, document_uri};
use roas_overlay::validation::Validate;
use serde_json::json;
use std::path::{Path, PathBuf};
use url::Url;

fn data_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("v1_2_data")
        .join(name)
}

fn read(name: &str) -> String {
    let path = data_path(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn load_json(name: &str) -> serde_json::Value {
    serde_json::from_str(&read(name)).unwrap_or_else(|e| panic!("parse {name}: {e}"))
}

fn load_overlay_yaml(name: &str) -> Overlay {
    let value: serde_json::Value =
        yaml::from_str(&read(name)).unwrap_or_else(|e| panic!("parse {name}: {e}"));
    serde_json::from_value(value).expect("overlay deserialize")
}

#[test]
fn reusable_actions_primitive_updates_and_removals_apply() {
    let overlay = load_overlay_yaml("reusable_actions.yaml");
    overlay.validate(EnumSet::empty()).expect("validates");
    assert_eq!(
        overlay.self_uri.as_deref(),
        Some("https://example.com/overlays/public.yaml")
    );
    assert!(matches!(overlay.actions[0], ActionItem::Reference(_)));

    let mut target = load_json("base.json");
    let report = overlay
        .apply(&mut target, EnumSet::empty())
        .expect("apply succeeds");
    let matched: Vec<usize> = report.actions.iter().map(|a| a.matched).collect();
    assert_eq!(matched, [2, 1, 1, 2]);

    assert_eq!(target, load_json("reusable_actions.expected.json"));
}

#[test]
fn unresolvable_reference_fails_validation_and_apply() {
    let overlay: Overlay = serde_json::from_value(load_json("bad_reference.json")).unwrap();

    let err = overlay.validate(EnumSet::empty()).unwrap_err();
    assert_eq!(err.errors.len(), 1);
    assert!(err.errors[0].contains("#.actions[0].$ref"));

    let mut target = load_json("base.json");
    let snapshot = target.clone();
    let err = overlay.apply(&mut target, EnumSet::empty()).unwrap_err();
    assert_eq!(
        err.kind,
        ApplyErrorKind::ActionReference(ActionReferenceError::NotFound(
            "#/components/actions/missing".into()
        )),
    );
    assert_eq!(target, snapshot);
}

#[test]
fn remove_with_error_on_mixed_kind_match_succeeds_for_mixed_nodes() {
    let overlay: Overlay = serde_json::from_value(serde_json::json!({
        "overlay": "1.2.0",
        "info": { "title": "Mixed remove", "version": "1.0.0" },
        "actions": [{ "target": "$.items[*]", "remove": true }]
    }))
    .unwrap();
    let mut target = serde_json::json!({ "items": ["a", { "b": 1 }, [2]] });
    let report = overlay
        .apply(
            &mut target,
            roas_overlay::apply::ApplyOptions::ErrorOnMixedKindMatch.into(),
        )
        .expect("remove must ignore ErrorOnMixedKindMatch");
    assert_eq!(report.actions[0].matched, 3);
    assert_eq!(target, serde_json::json!({ "items": [] }));
}

#[test]
fn copy_replaces_primitive_targets_inline_and_via_reusable_action() {
    let overlay: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "info": { "title": "Copy primitives", "version": "1.0.0" },
        "actions": [
            { "target": "$.info.title", "copy": "$.info['x-public-title']" },
            { "$ref": "#/components/actions/copy-version", "target": "$.info.version" }
        ],
        "components": {
            "actions": {
                "copy-version": {
                    "fields": { "copy": "$.info['x-public-version']" }
                }
            }
        }
    }))
    .unwrap();
    overlay.validate(EnumSet::empty()).expect("validates");

    let mut target = json!({
        "info": {
            "title": "Internal",
            "version": "0.0.1-dev",
            "x-public-title": "Petstore",
            "x-public-version": "2.0.0"
        }
    });
    let report = overlay
        .apply(&mut target, EnumSet::empty())
        .expect("apply succeeds");
    assert_eq!(report.actions.len(), 2);
    assert_eq!(report.actions[0].operation, Operation::Copy);
    assert_eq!(report.actions[0].matched, 1);
    assert_eq!(report.actions[1].operation, Operation::Copy);
    assert_eq!(report.actions[1].matched, 1);
    assert_eq!(target["info"]["title"], "Petstore");
    assert_eq!(target["info"]["version"], "2.0.0");
}

#[test]
fn self_and_extends_uri_resolution_matches_target_document_uri() {
    let retrieval = Url::parse("file:///repo/overlays/public/overlay.yaml").unwrap();

    let with_abs_self: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "$self": "https://api.example.com/overlays/v2/public.yaml",
        "info": { "title": "Public", "version": "1.0.0" },
        "extends": "../../openapi/petstore.yaml",
        "actions": [{ "target": "$.info", "update": { "x-public": true } }]
    }))
    .unwrap();
    with_abs_self.validate(EnumSet::empty()).expect("validates");
    assert_eq!(
        with_abs_self.base_uri(&retrieval).unwrap(),
        Url::parse("https://api.example.com/overlays/v2/public.yaml").unwrap(),
    );
    let extends = with_abs_self.extends_uri(&retrieval).unwrap().unwrap();
    let target_id = document_uri(
        Some("https://api.example.com/openapi/petstore.yaml"),
        &Url::parse("file:///local/copy/petstore.yaml").unwrap(),
    )
    .unwrap();
    assert_eq!(extends, target_id);

    let with_rel_self: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "$self": "nested/overlay.yaml",
        "info": { "title": "Relative", "version": "1.0.0" },
        "extends": "../target.yaml",
        "actions": [{ "target": "$.info", "update": { "x-rel": true } }]
    }))
    .unwrap();
    assert_eq!(
        with_rel_self.base_uri(&retrieval).unwrap(),
        Url::parse("file:///repo/overlays/public/nested/overlay.yaml").unwrap(),
    );
    assert_eq!(
        with_rel_self.extends_uri(&retrieval).unwrap().unwrap(),
        Url::parse("file:///repo/overlays/public/target.yaml").unwrap(),
    );
}

#[test]
fn update_null_replaces_targets_and_round_trips() {
    let wire = json!({
        "overlay": "1.2.0",
        "info": { "title": "Null updates", "version": "1.0.0" },
        "actions": [
            { "target": "$.info.summary", "update": null },
            { "$ref": "#/components/actions/clear", "target": "$.info.description" }
        ],
        "components": {
            "actions": {
                "clear": { "fields": { "update": null } }
            }
        }
    });
    let overlay: Overlay = serde_json::from_value(wire.clone()).unwrap();
    overlay.validate(EnumSet::empty()).expect("validates");
    assert_eq!(serde_json::to_value(&overlay).unwrap(), wire);

    let mut target = json!({ "info": { "summary": "S", "description": "D" } });
    let report = overlay
        .apply(&mut target, EnumSet::empty())
        .expect("apply succeeds");
    assert_eq!(report.actions[0].matched, 1);
    assert_eq!(report.actions[1].matched, 1);
    assert_eq!(
        target,
        json!({ "info": { "summary": null, "description": null } })
    );
}

#[test]
fn non_primitive_value_for_primitive_target_errors_and_rolls_back() {
    // Via inline `update` with an object.
    let update_overlay: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "info": { "title": "Bad update", "version": "1.0.0" },
        "actions": [
            { "target": "$.info.version", "update": "2.0.0" },
            { "target": "$.info.title", "update": { "nested": true } }
        ]
    }))
    .unwrap();
    let mut target = json!({ "info": { "title": "API", "version": "1.0.0" } });
    let snapshot = target.clone();
    let err = update_overlay
        .apply(&mut target, EnumSet::empty())
        .unwrap_err();
    assert_eq!(err.action_index, 1);
    assert_eq!(
        err.kind,
        ApplyErrorKind::NonPrimitiveValueForPrimitiveTarget
    );
    assert_eq!(target, snapshot);

    // Via `copy` whose source is an array and target is a primitive.
    let copy_overlay: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "info": { "title": "Bad copy", "version": "1.0.0" },
        "actions": [
            { "target": "$.info.title", "copy": "$.tags" }
        ]
    }))
    .unwrap();
    let mut target = json!({ "info": { "title": "API" }, "tags": ["a", "b"] });
    let snapshot = target.clone();
    let err = copy_overlay
        .apply(&mut target, EnumSet::empty())
        .unwrap_err();
    assert_eq!(
        err.kind,
        ApplyErrorKind::NonPrimitiveValueForPrimitiveTarget
    );
    assert_eq!(target, snapshot);
}

#[test]
fn error_on_zero_match_fails_and_rolls_back() {
    let overlay: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "info": { "title": "Zero match", "version": "1.0.0" },
        "actions": [
            { "target": "$.info.title", "update": "Mutated" },
            { "target": "$.doesNotExist", "update": "x" }
        ]
    }))
    .unwrap();

    // Default options allow zero-match as a no-op.
    let mut permissive = json!({ "info": { "title": "API" } });
    let report = overlay
        .apply(&mut permissive, EnumSet::empty())
        .expect("default allows zero match");
    assert_eq!(report.actions[1].matched, 0);
    assert_eq!(permissive["info"]["title"], "Mutated");

    // With ErrorOnZeroMatch, the second action fails and rolls back the first.
    let mut strict = json!({ "info": { "title": "API" } });
    let snapshot = strict.clone();
    let err = overlay
        .apply(&mut strict, ApplyOptions::ErrorOnZeroMatch.into())
        .unwrap_err();
    assert_eq!(err.action_index, 1);
    assert_eq!(err.kind, ApplyErrorKind::ZeroMatch);
    assert_eq!(strict, snapshot);
}

#[test]
fn malformed_reference_fails_validation_and_apply() {
    let overlay: Overlay = serde_json::from_value(json!({
        "overlay": "1.2.0",
        "info": { "title": "Malformed ref", "version": "1.0.0" },
        "actions": [
            { "$ref": "#/components/actions/bad/path", "target": "$.info" }
        ]
    }))
    .unwrap();

    let val_err = overlay.validate(EnumSet::empty()).unwrap_err();
    assert_eq!(val_err.errors.len(), 1);
    assert!(val_err.errors[0].contains("#.actions[0].$ref"));

    let mut target = json!({ "info": { "title": "API" } });
    let snapshot = target.clone();
    let apply_err = overlay.apply(&mut target, EnumSet::empty()).unwrap_err();
    assert_eq!(
        apply_err.kind,
        ApplyErrorKind::ActionReference(ActionReferenceError::Malformed(
            "#/components/actions/bad/path".into()
        )),
    );
    assert_eq!(target, snapshot);
}

#[test]
fn duplicate_keys_in_v1_2_actions_and_components_fail_deserialization() {
    let dup_inline_action = r#"{
        "overlay": "1.2.0",
        "info": { "title": "Dup", "version": "1.0.0" },
        "actions": [{ "target": "$.a", "target": "$.b", "remove": true }]
    }"#;
    let err = serde_json::from_str::<Overlay>(dup_inline_action).unwrap_err();
    assert!(
        err.to_string().contains("duplicate field `target`"),
        "got: {err}"
    );

    let dup_ref_action = r##"{
        "overlay": "1.2.0",
        "info": { "title": "Dup ref", "version": "1.0.0" },
        "actions": [{ "$ref": "#/components/actions/a", "$ref": "#/components/actions/b", "target": "$.a" }]
    }"##;
    let err = serde_json::from_str::<Overlay>(dup_ref_action).unwrap_err();
    assert!(
        err.to_string().contains("duplicate field `$ref`"),
        "got: {err}"
    );

    let dup_component_fields = r##"{
        "overlay": "1.2.0",
        "info": { "title": "Dup fields", "version": "1.0.0" },
        "actions": [{ "$ref": "#/components/actions/a", "target": "$.a" }],
        "components": {
            "actions": {
                "a": { "fields": { "update": {}, "update": { "k": 1 } } }
            }
        }
    }"##;
    let err = serde_json::from_str::<Overlay>(dup_component_fields).unwrap_err();
    assert!(
        err.to_string().contains("duplicate field `update`"),
        "got: {err}"
    );
}

#[cfg(feature = "v1_1")]
#[test]
fn v1_1_overlay_upconverts_to_v1_2_and_applies() {
    use roas_overlay::v1_1;

    let v11: v1_1::Overlay = serde_json::from_value(json!({
        "overlay": "1.1.0",
        "info": {
            "title": "Upgrade",
            "version": "1.0.0",
            "description": "From v1.1",
            "x-info": true,
            "stray-info": 1
        },
        "extends": "./api.yaml",
        "actions": [
            { "target": "$.info", "update": { "x-patched": true }, "x-act": 1, "stray-act": 2 },
            { "target": "$.info.title", "copy": "$.info['x-public-title']" }
        ],
        "x-root": "kept",
        "stray-root": "dropped"
    }))
    .unwrap();

    let v12: Overlay = v11.into();
    assert_eq!(v12.overlay, roas_overlay::v1_2::Version::V1_2_0());
    assert_eq!(v12.extends.as_deref(), Some("./api.yaml"));
    assert!(v12.self_uri.is_none());
    assert!(v12.components.is_none());
    // Unknown non-`x-` keys were stripped during upconversion, so v1.2 validates cleanly.
    v12.validate(EnumSet::empty())
        .expect("upconverted validates");
    assert_eq!(
        v12.extensions.as_ref().unwrap().keys().collect::<Vec<_>>(),
        ["x-root"]
    );
    assert_eq!(
        v12.info
            .extensions
            .as_ref()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["x-info"]
    );

    let mut target = json!({
        "info": { "title": "Old", "x-public-title": "New" }
    });
    let report = v12
        .apply(&mut target, EnumSet::empty())
        .expect("upconverted applies");
    assert_eq!(report.actions.len(), 2);
    assert_eq!(target["info"]["x-patched"], true);
    assert_eq!(target["info"]["title"], "New");
}
