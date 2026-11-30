//! Path Items

use crate::common::helpers::validate_unknown_fields;
use crate::common::reference::{RefOr, decode_pointer_key, is_internal_pointer};
use crate::v3_1::operation::Operation;
use crate::v3_1::parameter::Parameter;
use crate::v3_1::server::Server;
use crate::v3_1::spec::Spec;
use crate::validation::Options;
use crate::validation::{Context, PushError, ValidateWithContext};
use serde::de::{Error, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeMap;
use std::fmt;

/// Describes the operations available on a single path.
/// A Path Item may be empty, due to [ACL constraints](https://spec.openapis.org/oas/v3.0.3#securityFiltering).
/// The path itself is still exposed to the documentation viewer
/// but they will not know which operations and parameters are available.
///
/// Specification example:
///
/// ```yaml
/// get:
///   description: Returns pets based on ID
///   summary: Find pets by ID
///   operationId: getPetsById
///   responses:
///     '200':
///       description: pet response
///       content:
///         '*/*' :
///           schema:
///             type: array
///             items:
///               $ref: '#/components/schemas/Pet'
///     default:
///       description: error payload
///       content:
///         'text/html':
///           schema:
///             $ref: '#/components/schemas/ErrorModel'
/// parameters:
/// - name: id
///   in: path
///   description: ID of pet to use
///   required: true
///   schema:
///     type: array
///     items:
///       type: string  
///   style: simple
/// ```
#[derive(Clone, Debug, PartialEq, Default)]
pub struct PathItem {
    /// Allows for a referenced definition of this path item. Per OAS 3.1
    /// this points to another path item; in 3.1 the entry MAY also carry
    /// `summary` and `description`. Adjacent operation fields' behavior
    /// when a `$ref` is present is implementation-defined.
    pub reference: Option<String>,

    /// An optional, string summary intended to apply to all operations in
    /// this path. Added in OAS 3.1.
    pub summary: Option<String>,

    /// An optional, CommonMark description intended to apply to all
    /// operations in this path.
    pub description: Option<String>,

    /// Operations on this path, keyed by lowercase HTTP method name.
    /// OAS 3.1.2 defines exactly these eight: `get`, `put`, `post`,
    /// `delete`, `options`, `head`, `patch`, `trace`.
    pub operations: Option<BTreeMap<String, Operation>>,

    /// An alternative server array to service all operations in this path.
    pub servers: Option<Vec<Server>>,

    /// A list of parameters that are applicable for all the operations described under this path.
    /// These parameters can be overridden at the operation level, but cannot be removed there.
    /// The list MUST NOT include duplicated parameters.
    /// A unique parameter is defined by a combination of a name and location.
    /// The list can use the [Reference Object](crate::common::reference::Ref) to link to parameters
    /// defined under
    /// [`Components.parameters`](crate::v3_1::components::Components::parameters).
    pub parameters: Option<Vec<RefOr<Parameter>>>,

    /// Allows extensions to the Swagger Schema.
    /// The field name MUST begin with `x-`, for example, `x-internal-id`.
    /// The value can be null, a primitive, an array or an object.
    ///
    /// Any other key the object does not define is kept here too, so the document round-trips;
    /// validation reports it unless [`crate::validation::Options::IgnoreUnknownFields`] is set.
    pub extensions: Option<BTreeMap<String, serde_json::Value>>,
}

impl Serialize for PathItem {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(None)?;

        if let Some(r) = &self.reference {
            map.serialize_entry("$ref", r)?;
        }
        if let Some(s) = &self.summary {
            map.serialize_entry("summary", s)?;
        }
        if let Some(d) = &self.description {
            map.serialize_entry("description", d)?;
        }

        if let Some(o) = &self.operations {
            for (k, v) in o {
                map.serialize_entry(&k, &v)?;
            }
        }

        if let Some(parameters) = &self.parameters {
            map.serialize_entry("parameters", parameters)?;
        }

        if let Some(servers) = &self.servers {
            map.serialize_entry("servers", servers)?;
        }

        if let Some(ref ext) = self.extensions {
            for (k, v) in ext {
                map.serialize_entry(&k, &v)?;
            }
        }

        map.end()
    }
}

impl<'de> Deserialize<'de> for PathItem {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        const FIELDS: &[&str] = &[
            "$ref",
            "summary",
            "description",
            "parameters",
            "servers",
            "get",
            "head",
            "post",
            "put",
            "patch",
            "delete",
            "options",
            "trace",
            "x-<ext name>",
        ];

        struct PathItemVisitor;

        impl<'de> Visitor<'de> for PathItemVisitor {
            type Value = PathItem;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("struct PathItem")
            }

            fn visit_map<V>(self, mut map: V) -> Result<PathItem, V::Error>
            where
                V: MapAccess<'de>,
            {
                // OAS 3.1.2 fixes the Operation field set to these eight
                // lowercase method names. Field names are case-sensitive:
                // `GET` is not a fixed field and is captured as an unknown
                // key in `extensions` for validation to report.
                const HTTP_METHODS: &[&str] = &[
                    "get", "put", "post", "delete", "options", "head", "patch", "trace",
                ];

                let mut res = PathItem::default();
                let mut operations: BTreeMap<String, Operation> = BTreeMap::new();
                let mut extensions: BTreeMap<String, serde_json::Value> = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key == "$ref" {
                        if res.reference.is_some() {
                            return Err(Error::duplicate_field("$ref"));
                        }
                        res.reference = Some(map.next_value()?);
                    } else if key == "summary" {
                        if res.summary.is_some() {
                            return Err(Error::duplicate_field("summary"));
                        }
                        res.summary = Some(map.next_value()?);
                    } else if key == "description" {
                        if res.description.is_some() {
                            return Err(Error::duplicate_field("description"));
                        }
                        res.description = Some(map.next_value()?);
                    } else if key == "parameters" {
                        if res.parameters.is_some() {
                            return Err(Error::duplicate_field("parameters"));
                        }
                        res.parameters = Some(map.next_value()?);
                    } else if key == "servers" {
                        if res.servers.is_some() {
                            return Err(Error::duplicate_field("servers"));
                        }
                        res.servers = Some(map.next_value()?);
                    } else if HTTP_METHODS.contains(&key.as_str()) {
                        if operations.contains_key(key.as_str()) {
                            return Err(Error::custom(format!("duplicate field '{key}'")));
                        }
                        operations.insert(key, map.next_value()?);
                    } else {
                        if extensions.contains_key(key.as_str()) {
                            return Err(Error::custom(format!("duplicate field '{key}'")));
                        }
                        extensions.insert(key, map.next_value()?);
                    }
                }
                if !operations.is_empty() {
                    res.operations = Some(operations);
                }
                if !extensions.is_empty() {
                    res.extensions = Some(extensions);
                }
                Ok(res)
            }
        }

        deserializer.deserialize_struct("PathItem", FIELDS, PathItemVisitor)
    }
}

impl ValidateWithContext<Spec> for PathItem {
    fn validate_with_context(&self, ctx: &mut Context<Spec>, path: String) {
        validate_unknown_fields(&self.extensions, ctx, &path);
        if let Some(r) = &self.reference {
            if r.is_empty() {
                ctx.error(path.clone(), ".$ref: must not be empty");
            } else if is_internal_pointer(r) {
                if internal_path_item_ref_target_exists(ctx.spec, r) {
                    // Mark the target as visited so unused-component
                    // detection (e.g. `components.pathItems[X]` reached
                    // only via a `$ref`) doesn't falsely flag it. Also
                    // mark the component container itself when the ref
                    // is into `components.pathItems` or
                    // `components.callbacks`, which the unused-check
                    // keys off of.
                    ctx.visit(r.clone());
                    if let Some(component) = component_container_visit(r) {
                        ctx.visit(component);
                    }
                } else {
                    ctx.error(
                        path.clone(),
                        format_args!(".$ref: target `{r}` is not declared in this document"),
                    );
                }
            } else if !ctx.is_option(Options::IgnoreExternalReferences) && ctx.visit(r.clone()) {
                let resolved = ctx
                    .loader
                    .as_deref_mut()
                    .map(|l| l.resolve_reference_as::<PathItem>(r));
                match resolved {
                    Some(Ok(d)) => d.validate_with_context(ctx, r.clone()),
                    Some(Err(source)) => ctx.error(
                        path.clone(),
                        format_args!(".$ref: failed to resolve external reference `{r}`: {source}"),
                    ),
                    None => ctx.error(
                        path.clone(),
                        format_args!(".$ref: external reference `{r}` is not supported"),
                    ),
                }
            }
        }

        if let Some(operations) = &self.operations {
            for (method, operation) in operations.iter() {
                operation.validate_with_context(ctx, format!("{path}.{method}"));
            }
        }

        if let Some(servers) = &self.servers {
            for (i, server) in servers.iter().enumerate() {
                server.validate_with_context(ctx, format!("{path}.servers[{i}]"));
            }
        }

        if let Some(parameters) = &self.parameters {
            for (i, parameter) in parameters.iter().enumerate() {
                parameter.validate_with_context(ctx, format!("{path}.parameters[{i}]"));
            }
        }
    }
}

/// Decode two RFC 6901 JSON Pointer reference tokens following
/// `#/components/callbacks/` (with URI fragment percent-decoding).
fn decode_callback_pair(reference: &str) -> Option<(String, String)> {
    let after = reference.strip_prefix("#/components/callbacks/")?;
    let decoded = crate::loader::decode_fragment(&format!("/{after}")).ok()?;
    let mut split = decoded[1..].splitn(2, '/');
    let (cb_token, expr_token) = (split.next()?, split.next()?);
    if expr_token.contains('/') {
        return None;
    }
    Some((
        cb_token.replace("~1", "/").replace("~0", "~"),
        expr_token.replace("~1", "/").replace("~0", "~"),
    ))
}

/// If `reference` resolves to a `PathItem` housed under a Components
/// container (`#/components/pathItems/<name>` or
/// `#/components/callbacks/<name>/<expr>`), return the component-level
/// reference (`#/components/pathItems/<name>` or
/// `#/components/callbacks/<name>`) that the unused-check keys off.
fn component_container_visit(reference: &str) -> Option<String> {
    if let Some(key) = decode_pointer_key(reference, "#/components/pathItems/") {
        Some(format!("#/components/pathItems/{key}"))
    } else if let Some((cb_name, _)) = decode_callback_pair(reference) {
        Some(format!("#/components/callbacks/{cb_name}"))
    } else {
        None
    }
}

/// True if `reference` (an internal `#/...` pointer) names a `PathItem`
/// declared anywhere in the document. PathItem `$ref`s may target any of
/// the four containers that hold PathItem objects: `#/paths`,
/// `#/webhooks`, `#/components/pathItems`, or
/// `#/components/callbacks/<name>/<expression>` (each Callback's `paths`
/// map values are PathItem objects too).
fn internal_path_item_ref_target_exists(spec: &Spec, reference: &str) -> bool {
    if let Some(k) = decode_pointer_key(reference, "#/paths/") {
        spec.paths
            .as_ref()
            .is_some_and(|p| p.paths.contains_key(&k))
    } else if let Some(k) = decode_pointer_key(reference, "#/webhooks/") {
        spec.webhooks
            .as_ref()
            .is_some_and(|w| w.paths.contains_key(&k))
    } else if let Some(k) = decode_pointer_key(reference, "#/components/pathItems/") {
        spec.components
            .as_ref()
            .and_then(|c| c.path_items.as_ref())
            .is_some_and(|m| m.contains_key(&k))
    } else if let Some((cb_name, expr)) = decode_callback_pair(reference) {
        spec.components
            .as_ref()
            .and_then(|c| c.callbacks.as_ref())
            .and_then(|m| m.get(&cb_name))
            .and_then(|cb_ref| cb_ref.get_item(spec).ok())
            .is_some_and(|cb| cb.paths.contains_key(&expr))
    } else {
        false
    }
}

/// The Paths Object (and Webhooks shape, structurally identical):
/// holds the relative paths to the individual endpoints (or webhook
/// expressions) and supports `^x-` Specification Extensions per OAS 3.1.2.
///
/// Per OAS 3.1, the patterned values are `Path Item Object`s — and a Path
/// Item Object's `$ref` is one of its own fixed fields. We therefore use
/// **bare `PathItem`** (not `RefOr<PathItem>`) here; the reference case is
/// modelled as a `PathItem` whose `reference` field is set, which preserves
/// the spec-allowed adjacent fields (`summary`, `description`) instead of
/// dropping them via Reference Object semantics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paths {
    /// Map from path / webhook key to its `PathItem`.
    pub paths: BTreeMap<String, PathItem>,

    /// `^x-` Specification Extensions on the Paths / Webhooks Object itself.
    pub extensions: Option<BTreeMap<String, serde_json::Value>>,
}

impl Paths {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn iter(&self) -> std::collections::btree_map::Iter<'_, String, PathItem> {
        self.paths.iter()
    }
}

impl<S, K> From<S> for Paths
where
    S: IntoIterator<Item = (K, PathItem)>,
    K: Into<String>,
{
    fn from(iter: S) -> Self {
        Paths {
            paths: iter.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            extensions: None,
        }
    }
}

impl Serialize for Paths {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let ext_x_count = self
            .extensions
            .as_ref()
            .map(|e| e.keys().filter(|k| k.starts_with("x-")).count())
            .unwrap_or(0);
        let total = self.paths.len() + ext_x_count;
        let mut map = serializer.serialize_map(Some(total))?;
        for (k, v) in &self.paths {
            map.serialize_entry(k, v)?;
        }
        if let Some(ext) = &self.extensions {
            for (k, v) in ext {
                if k.starts_with("x-") {
                    map.serialize_entry(k, v)?;
                }
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Paths {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PathsVisitor;
        impl<'de> Visitor<'de> for PathsVisitor {
            type Value = Paths;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a Paths or Webhooks object")
            }

            fn visit_map<M>(self, mut map: M) -> Result<Paths, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut paths: BTreeMap<String, PathItem> = BTreeMap::new();
                let mut ext: BTreeMap<String, serde_json::Value> = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if key.starts_with("x-") {
                        if ext.contains_key(&key) {
                            return Err(Error::custom(format_args!("duplicate field `{key}`")));
                        }
                        ext.insert(key, map.next_value()?);
                    } else {
                        if paths.contains_key(&key) {
                            return Err(Error::custom(format_args!("duplicate field `{key}`")));
                        }
                        paths.insert(key, map.next_value()?);
                    }
                }
                Ok(Paths {
                    paths,
                    extensions: if ext.is_empty() { None } else { Some(ext) },
                })
            }
        }
        deserializer.deserialize_map(PathsVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::ValidationErrorsExt;
    use serde_json::json;

    #[test]
    fn path_item_round_trip_with_3_1_fixed_fields() {
        let v = json!({
            "$ref": "#/components/pathItems/Common",
            "summary": "Pets path",
            "description": "All pet operations",
            "get": {"responses": {"200": {"description": "ok"}}},
            "parameters": [
                {"name": "id", "in": "path", "required": true, "schema": {"type": "string"}}
            ],
            "servers": [{"url": "https://api.example.com"}],
            "x-internal": "yes"
        });
        let pi: PathItem = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(
            pi.reference.as_deref(),
            Some("#/components/pathItems/Common")
        );
        assert_eq!(pi.summary.as_deref(), Some("Pets path"));
        assert_eq!(pi.description.as_deref(), Some("All pet operations"));
        let back = serde_json::to_value(&pi).unwrap();
        let re: PathItem = serde_json::from_value(back).unwrap();
        assert_eq!(re, pi);
    }

    #[test]
    fn empty_ref_reported() {
        let pi = PathItem {
            reference: Some("".into()),
            ..Default::default()
        };
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains(".$ref: must not be empty")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn dangling_internal_ref_reported() {
        let pi = PathItem {
            reference: Some("#/components/pathItems/Missing".into()),
            ..Default::default()
        };
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("not declared in this document")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn external_ref_reported_unless_ignored() {
        let pi = PathItem {
            reference: Some("https://example.com/spec#/paths/~1pets".into()),
            ..Default::default()
        };
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors.mentions("external reference"),
            "errors: {:?}",
            ctx.errors
        );
        let mut ctx = Context::new(&spec, Options::IgnoreExternalReferences.only());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            !ctx.errors.mentions("external reference"),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn ref_to_components_callbacks_marks_callback_container_visited() {
        // Codex: a `$ref` to `#/components/callbacks/CB/e` reaches a
        // PathItem inside the callback. The unused-callbacks check keys
        // off `#/components/callbacks/CB`, so that container — not just
        // the deep path — must be marked visited.
        use crate::v3_1::callback::Callback;
        let mut cb_paths = BTreeMap::new();
        cb_paths.insert("e".to_owned(), PathItem::default());
        let cb = Callback {
            paths: cb_paths,
            ..Default::default()
        };
        let comp = crate::v3_1::components::Components {
            callbacks: Some(BTreeMap::from([("CB".to_owned(), RefOr::new_item(cb))])),
            ..Default::default()
        };
        let spec = Spec {
            components: Some(comp),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/components/callbacks/CB/e".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::empty());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.is_visited("#/components/callbacks/CB"),
            "callback container must be marked visited"
        );
    }

    #[test]
    fn ref_target_marked_visited_for_unused_detection() {
        // A `paths` entry that is purely a `$ref` to
        // `components.pathItems[Foo]` must mark the target as used so the
        // unused-detection pass doesn't flag it.
        let mut cp = BTreeMap::new();
        cp.insert("Foo".to_owned(), PathItem::default());
        let comp = crate::v3_1::components::Components {
            path_items: Some(cp),
            ..Default::default()
        };
        let spec = Spec {
            components: Some(comp),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/components/pathItems/Foo".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::empty());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.is_visited("#/components/pathItems/Foo"),
            "$ref target must be marked visited"
        );
    }

    #[test]
    fn internal_ref_resolved_against_components_callbacks() {
        // Callback values are PathItem objects, so a `$ref` to
        // `#/components/callbacks/<n>/<expr>` is a valid PathItem ref.
        use crate::v3_1::callback::Callback;
        let mut cb_paths = BTreeMap::new();
        cb_paths.insert("e".to_owned(), PathItem::default());
        let cb = Callback {
            paths: cb_paths,
            ..Default::default()
        };
        let comp = crate::v3_1::components::Components {
            callbacks: Some(BTreeMap::from([("CB".to_owned(), RefOr::new_item(cb))])),
            ..Default::default()
        };
        let spec = Spec {
            components: Some(comp),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/components/callbacks/CB/e".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            !ctx.errors.mentions("not declared"),
            "callback path-item target should resolve: {:?}",
            ctx.errors
        );

        // Dangling target reports.
        let pi = PathItem {
            reference: Some("#/components/callbacks/CB/missing".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("not declared in this document")),
            "dangling callback path-item should error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn internal_ref_resolved_against_each_container() {
        let mut paths = Paths::default();
        paths.paths.insert("/pets".to_owned(), PathItem::default());
        let mut webhooks = Paths::default();
        webhooks
            .paths
            .insert("petCreated".to_owned(), PathItem::default());
        let mut cp = BTreeMap::new();
        cp.insert("Reusable".to_owned(), PathItem::default());
        let comp = crate::v3_1::components::Components {
            path_items: Some(cp),
            ..Default::default()
        };
        let spec = Spec {
            paths: Some(paths),
            webhooks: Some(webhooks),
            components: Some(comp),
            ..Default::default()
        };
        for r in [
            "#/paths/~1pets",
            "#/webhooks/petCreated",
            "#/components/pathItems/Reusable",
        ] {
            let pi = PathItem {
                reference: Some(r.into()),
                ..Default::default()
            };
            let mut ctx = Context::new(&spec, crate::validation::Options::new());
            pi.validate_with_context(&mut ctx, "p".into());
            assert!(
                !ctx.errors.mentions("not declared"),
                "{r} should resolve: {:?}",
                ctx.errors
            );
        }
    }

    #[test]
    fn paths_struct_round_trip_extensions() {
        let v = json!({
            "/pets": {"get": {"responses": {"200": {"description": "ok"}}}},
            "x-key": "value"
        });
        let p: Paths = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(p.len(), 1);
        assert!(p.extensions.is_some());
        let back = serde_json::to_value(&p).unwrap();
        let re: Paths = serde_json::from_value(back).unwrap();
        assert_eq!(re, p);
    }

    #[test]
    fn paths_dup_path_errors() {
        let raw = r#"{"/a": {}, "/a": {}}"#;
        let res: Result<Paths, _> = serde_json::from_str(raw);
        assert!(res.is_err());
    }

    #[test]
    fn paths_iter_and_from() {
        let p: Paths = [("/a", PathItem::default())].into();
        assert_eq!(p.len(), 1);
        assert_eq!(p.iter().count(), 1);
    }

    #[test]
    fn unknown_method_key_rejected() {
        let raw = r#"{"gett": {"responses": {"200": {"description": "ok"}}}}"#;
        let pi: PathItem = serde_json::from_str(raw).unwrap();
        assert!(pi.operations.is_none());
        assert!(
            pi.extensions
                .as_ref()
                .is_some_and(|e| e.contains_key("gett"))
        );
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .mentions_all(&["p.gett", "not a field of this object"]),
            "unexpected errors: {:?}",
            ctx.errors
        );
        let mut ignored = Context::new(&spec, Options::IgnoreUnknownFields.into());
        pi.validate_with_context(&mut ignored, "p".into());
        assert!(ignored.errors.is_empty(), "errors: {:?}", ignored.errors);
    }

    #[test]
    fn paths_is_empty_when_no_paths() {
        let p = Paths::default();
        assert!(p.is_empty());
        let p: Paths = [("/a", PathItem::default())].into();
        assert!(!p.is_empty());
    }

    #[test]
    fn duplicate_ref_field_rejected() {
        let raw = r##"{"$ref": "#/a", "$ref": "#/b"}"##;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate $ref should fail");
    }

    #[test]
    fn duplicate_summary_field_rejected() {
        let raw = r#"{"summary": "A", "summary": "B"}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate summary should fail");
    }

    #[test]
    fn duplicate_description_field_rejected() {
        let raw = r#"{"description": "A", "description": "B"}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate description should fail");
    }

    #[test]
    fn duplicate_parameters_field_rejected() {
        let raw = r#"{"parameters": [], "parameters": []}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate parameters should fail");
    }

    #[test]
    fn duplicate_servers_field_rejected() {
        let raw = r#"{"servers": [], "servers": []}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate servers should fail");
    }

    #[test]
    fn duplicate_extension_field_rejected() {
        let raw = r#"{"x-foo": 1, "x-foo": 2}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate extension should fail");
    }

    #[test]
    fn duplicate_operation_method_rejected() {
        let raw = r#"{"get": {}, "get": {}}"#;
        let res = serde_json::from_str::<PathItem>(raw);
        assert!(res.is_err(), "duplicate method should fail");
    }

    #[test]
    fn internal_ref_to_paths_resolves() {
        // Verify that $ref to #/paths/<name> is accepted as a valid path item ref
        let mut paths = Paths::default();
        paths
            .paths
            .insert("/target".to_owned(), PathItem::default());
        let spec = Spec {
            paths: Some(paths),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/paths/~1target".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            !ctx.errors.mentions("not declared"),
            "paths ref should resolve: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn internal_ref_with_slash_in_token_rejected() {
        // #/components/callbacks/CB/e/x — extra token with '/' inside not valid
        let spec = Spec::default();
        let pi = PathItem {
            reference: Some("#/paths/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors.mentions("not declared"),
            "multi-token paths ref should fail: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn paths_duplicate_extension_key_rejected() {
        let raw = r#"{"x-foo": 1, "x-foo": 2}"#;
        let res = serde_json::from_str::<Paths>(raw);
        assert!(res.is_err(), "duplicate extension key in Paths should fail");
    }

    #[test]
    fn paths_duplicate_path_key_rejected() {
        let raw = r#"{"/a": {}, "/a": {}}"#;
        let res = serde_json::from_str::<Paths>(raw);
        assert!(res.is_err(), "duplicate path key in Paths should fail");
    }

    #[test]
    fn paths_serialize_with_extensions() {
        let mut ext = std::collections::BTreeMap::new();
        ext.insert(
            "x-foo".to_owned(),
            serde_json::Value::String("bar".to_owned()),
        );
        let mut p = Paths::default();
        p.paths.insert("/pets".to_owned(), PathItem::default());
        p.extensions = Some(ext);
        let v = serde_json::to_value(&p).unwrap();
        assert_eq!(v["x-foo"], "bar");
        assert!(v.get("/pets").is_some());
    }

    #[test]
    fn uppercase_method_rejected() {
        let raw = r#"{"GET": {"responses": {"200": {"description": "ok"}}}}"#;
        let pi: PathItem = serde_json::from_str(raw).unwrap();
        assert!(pi.operations.is_none());
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .mentions_all(&["p.GET", "not a field of this object"]),
            "unexpected errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn path_item_with_servers_validates_them() {
        // PathItem with a servers list exercises the `if let Some(servers)` branch
        // at lines 273-276 of the validate_with_context impl.
        use crate::v3_1::server::Server;
        let pi = PathItem {
            servers: Some(vec![Server {
                url: "".into(), // empty URL triggers validation error
                ..Default::default()
            }]),
            ..Default::default()
        };
        let spec = Spec::default();
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors.iter().any(|e| e.contains("servers")),
            "expected server validation error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn path_item_serialize_extension_non_x_key_round_trips() {
        let mut ext = BTreeMap::new();
        ext.insert("not-an-ext".to_owned(), serde_json::Value::Bool(true));
        ext.insert("x-real".to_owned(), serde_json::Value::Bool(false));
        let pi = PathItem {
            extensions: Some(ext),
            ..Default::default()
        };
        let v = serde_json::to_value(&pi).unwrap();
        assert_eq!(v["x-real"], false);
        assert_eq!(v["not-an-ext"], true);
    }

    #[test]
    fn internal_ref_to_callbacks_with_only_one_token_is_dangling() {
        // `#/components/callbacks/CB` (no expression token) — the `splitn(2,'/')`
        // produces only one element, hitting the `return false` at line 345.
        let spec = Spec::default();
        let pi = PathItem {
            reference: Some("#/components/callbacks/CB".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("not declared in this document")),
            "single-token callbacks ref should be dangling: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn internal_ref_to_callbacks_with_slash_in_expr_token_is_dangling() {
        // `#/components/callbacks/CB/a/b` — `expr_token` contains `/`,
        // hitting `return false` at line 348.
        let cb = crate::v3_1::callback::Callback {
            paths: BTreeMap::from([("e".to_owned(), PathItem::default())]),
            ..Default::default()
        };
        let comp = crate::v3_1::components::Components {
            callbacks: Some(BTreeMap::from([("CB".to_owned(), RefOr::new_item(cb))])),
            ..Default::default()
        };
        let spec = Spec {
            components: Some(comp),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/components/callbacks/CB/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("not declared in this document")),
            "multi-slash callbacks ref should be dangling: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn internal_ref_to_unknown_prefix_is_dangling() {
        // A `$ref` that doesn't match any of the four known container prefixes
        // falls through to `else { false }` at line 359.
        let spec = Spec::default();
        let pi = PathItem {
            reference: Some("#/definitions/Foo".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, crate::validation::Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("not declared in this document")),
            "unknown prefix ref should be dangling: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn internal_ref_supports_percent_encoded_and_escaped_keys() {
        let comp = crate::v3_1::components::Components {
            path_items: Some(BTreeMap::from([(
                "my/path~item 1".to_owned(),
                PathItem::default(),
            )])),
            ..Default::default()
        };
        let spec = Spec {
            components: Some(comp),
            ..Default::default()
        };
        let pi = PathItem {
            reference: Some("#/components/pathItems/my~1path~0item%201".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, Options::new());
        pi.validate_with_context(&mut ctx, "p".into());
        assert!(ctx.errors.is_empty(), "unexpected errors: {:?}", ctx.errors);
        assert!(ctx.is_visited("#/components/pathItems/my/path~item 1"));
    }

    #[test]
    fn external_ref_resolves_via_loader_and_handles_failure_and_cycle() {
        use crate::loader::Loader;

        let spec = Spec::default();
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "https://example.test/paths.json",
                json!({
                    "Valid": {
                        "get": {
                            "responses": { "200": { "description": "ok" } }
                        }
                    },
                    "Invalid": {
                        "get": {
                            "responses": { "200": { "description": "" } }
                        }
                    }
                }),
            )
            .unwrap();

        // Success case.
        let ok_pi = PathItem {
            reference: Some("https://example.test/paths.json#/Valid".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut loader);
        ok_pi.validate_with_context(&mut ctx, "#.paths[/ok]".into());
        assert!(ctx.errors.is_empty(), "unexpected errors: {:?}", ctx.errors);

        // Validation recurses into the resolved PathItem.
        let bad_body = PathItem {
            reference: Some("https://example.test/paths.json#/Invalid".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut loader);
        bad_body.validate_with_context(&mut ctx, "#.paths[/bad]".into());
        assert!(
            ctx.errors.iter().any(|e| e.contains("must not be empty")),
            "expected inner validation error: {:?}",
            ctx.errors,
        );

        // Missing pointer surfaces resolve failure.
        let missing = PathItem {
            reference: Some("https://example.test/paths.json#/Missing".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut loader);
        missing.validate_with_context(&mut ctx, "#.paths[/missing]".into());
        assert!(
            ctx.errors.iter().any(|e| e.contains("failed to resolve")),
            "expected failed to resolve error: {:?}",
            ctx.errors,
        );

        // Cyclic external PathItem `$ref` terminates cleanly.
        let mut cycle_loader = Loader::new();
        cycle_loader
            .preload_resource(
                "https://example.test/a.json",
                json!({ "A": { "$ref": "b.json#/B" } }),
            )
            .unwrap();
        cycle_loader
            .preload_resource(
                "https://example.test/b.json",
                json!({ "B": { "$ref": "a.json#/A" } }),
            )
            .unwrap();
        let cyclic = PathItem {
            reference: Some("https://example.test/a.json#/A".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut cycle_loader);
        cyclic.validate_with_context(&mut ctx, "#.paths[/loop]".into());
        assert!(
            ctx.errors.is_empty(),
            "cycle must terminate cleanly without errors: {:?}",
            ctx.errors,
        );
    }
}
