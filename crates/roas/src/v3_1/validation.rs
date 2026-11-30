//! Cross-cutting v3.1 validation rules that span multiple objects.
//!
//! Each helper is invoked from `Spec::validate` to enforce rules from the
//! OpenAPI 3.1.2 spec that don't naturally fit on a single struct's
//! `ValidateWithContext` impl:
//!
//! * Parameter `(name, in)` uniqueness with operation-overrides-pathItem semantics
//! * Path template `{var}` ↔ `in: path` parameter correspondence
//! * Equivalent templated paths (e.g. `/pets/{id}` vs `/pets/{name}`) collisions
//! * Tag-name uniqueness in `Spec.tags`
//! * Security requirement validation (top-level + operation-level). Per
//!   OAS 3.1, only `oauth2` requirements need their scopes resolved
//!   against the scheme's flow scopes; for `apiKey` / `http` /
//!   `mutualTLS` / `openIdConnect` the array MAY contain free-form role
//!   names that aren't otherwise defined in the document (relaxed from
//!   3.0's "must be empty for non-oauth" rule).
//! * Operation ID uniqueness across `Spec.paths` *and* `Spec.webhooks`
//!   (3.1 added webhooks; previous code only walked paths).

use lazy_regex::regex;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::common::reference::{RefOr, ResolveReference, decode_pointer_key, is_internal_pointer};
use crate::loader::Loader;
use crate::v3_1::parameter::{InCookie, InHeader, InPath, InQuery, Parameter};
use crate::v3_1::path_item::PathItem;
use crate::v3_1::security_scheme::SecurityScheme;
use crate::v3_1::spec::Spec;
use crate::v3_1::tag::Tag;
use crate::validation::Options;
use crate::validation::{Context, PushError};

/// Result of attempting to resolve a `RefOr<Parameter>` for cross-cutting
/// validation. The internal/external distinction matters: when
/// `IgnoreExternalReferences` is set, we suppress the
/// "template var has no matching `in: path` parameter" error because the
/// missing param may legitimately live in the external document we agreed
/// not to follow.
enum ResolvedParam<'a> {
    Item(Cow<'a, Parameter>),
    UnresolvedInternal,
    UnresolvedExternal,
}

fn resolve_parameter<'a>(
    spec: &'a Spec,
    loader: Option<&mut Loader>,
    ignore_external: bool,
    p: &'a RefOr<Parameter>,
) -> ResolvedParam<'a> {
    match p {
        RefOr::Item(p) => ResolvedParam::Item(Cow::Borrowed(p)),
        RefOr::Ref(r) => {
            if is_internal_pointer(&r.reference) {
                match <Spec as ResolveReference<Parameter>>::resolve_reference(spec, &r.reference) {
                    Some(p) => ResolvedParam::Item(Cow::Borrowed(p)),
                    None => ResolvedParam::UnresolvedInternal,
                }
            } else if ignore_external {
                ResolvedParam::UnresolvedExternal
            } else if let Some(loader) = loader
                && let Ok(param) = loader.resolve_reference_as::<Parameter>(&r.reference)
            {
                ResolvedParam::Item(Cow::Owned(param))
            } else {
                ResolvedParam::UnresolvedExternal
            }
        }
    }
}

fn parameter_identity(p: &Parameter) -> (&str, &'static str) {
    match p {
        Parameter::Path(p) => (in_path_name(p), "path"),
        Parameter::Query(q) => (in_query_name(q), "query"),
        Parameter::Header(h) => (in_header_name(h), "header"),
        Parameter::Cookie(c) => (in_cookie_name(c), "cookie"),
    }
}

fn in_path_name(p: &InPath) -> &str {
    &p.name
}
fn in_query_name(q: &InQuery) -> &str {
    &q.name
}
fn in_header_name(h: &InHeader) -> &str {
    &h.name
}
fn in_cookie_name(c: &InCookie) -> &str {
    &c.name
}

fn path_template_variables(template: &str) -> BTreeSet<String> {
    let re = regex!(r"\{([^}]+)\}");
    re.captures_iter(template)
        .map(|c| c.get(1).unwrap().as_str().to_owned())
        .collect()
}

fn canonical_path(template: &str) -> String {
    regex!(r"\{[^}]+\}")
        .replace_all(template, "{}")
        .into_owned()
}

/// Validate operation-level parameter rules:
/// * `(name, in)` duplicates within the same level are flagged.
/// * Operation-level entries override path-item entries with the same key.
/// * Each path template `{var}` has a matching `in: path` parameter.
/// * Each `in: path` parameter is referenced by the path template.
pub fn validate_operation_parameters(
    ctx: &mut Context<Spec>,
    op_path: &str,
    template: &str,
    path_item_params: Option<&[RefOr<Parameter>]>,
    op_params: Option<&[RefOr<Parameter>]>,
) {
    let template_vars = path_template_variables(template);

    let ignore_external = ctx.is_option(Options::IgnoreExternalReferences);
    let mut has_unresolved_external = false;

    fn dup_pass(
        ctx: &mut Context<Spec>,
        op_path: &str,
        params: &[RefOr<Parameter>],
        origin: &str,
        ignore_external: bool,
        has_unresolved_external: &mut bool,
    ) {
        let mut seen: HashMap<(String, &'static str), usize> = HashMap::new();
        for (i, raw) in params.iter().enumerate() {
            let r = resolve_parameter(ctx.spec, ctx.loader.as_deref_mut(), ignore_external, raw);
            match r {
                ResolvedParam::Item(p) => {
                    let (name, loc) = parameter_identity(&p);
                    let name = name.to_owned();
                    let key = (name.clone(), loc);
                    *seen.entry(key.clone()).or_insert(0) += 1;
                    if seen[&key] == 2 {
                        ctx.error(
                            op_path.to_owned(),
                            format_args!(
                                ".parameters: duplicate parameter `{name}` in `{loc}` ({origin}[{i}])"
                            ),
                        );
                    }
                }
                ResolvedParam::UnresolvedExternal if ignore_external => {
                    *has_unresolved_external = true;
                }
                _ => {}
            }
        }
    }
    if let Some(p) = path_item_params {
        dup_pass(
            ctx,
            op_path,
            p,
            "path-item",
            ignore_external,
            &mut has_unresolved_external,
        );
    }
    if let Some(p) = op_params {
        dup_pass(
            ctx,
            op_path,
            p,
            "operation",
            ignore_external,
            &mut has_unresolved_external,
        );
    }

    #[derive(Clone, Copy)]
    enum Kind {
        Path,
        Other,
    }
    fn kind_of(p: &Parameter) -> Kind {
        match p {
            Parameter::Path(_) => Kind::Path,
            _ => Kind::Other,
        }
    }
    let mut merged: HashMap<(String, &'static str), Kind> = HashMap::new();
    for params in [path_item_params, op_params].into_iter().flatten() {
        for raw in params {
            if let ResolvedParam::Item(p) =
                resolve_parameter(ctx.spec, ctx.loader.as_deref_mut(), ignore_external, raw)
            {
                let (name, loc) = parameter_identity(&p);
                merged.insert((name.to_owned(), loc), kind_of(&p));
            }
        }
    }

    let mut declared_path_params: BTreeSet<String> = BTreeSet::new();
    for ((name, _loc), kind) in &merged {
        if matches!(kind, Kind::Path) {
            declared_path_params.insert(name.clone());
        }
    }

    // Suppress only the "template var has no matching parameter" direction
    // when we encountered an external `$ref` we agreed not to follow. The
    // opposite direction (a declared path parameter that isn't in the
    // template) still fires regardless — those parameters are visible
    // locally, so the inconsistency is real.
    let skip_template_var_missing = has_unresolved_external;

    if !skip_template_var_missing {
        for var in &template_vars {
            if !declared_path_params.contains(var) {
                ctx.error(
                    op_path.to_owned(),
                    format_args!(
                        ".parameters: path template variable `{{{var}}}` has no matching `in: path` parameter"
                    ),
                );
            }
        }
    }
    for declared in &declared_path_params {
        if !template_vars.contains(declared) {
            ctx.error(
                op_path.to_owned(),
                format_args!(
                    ".parameters: path parameter `{declared}` does not match any `{{name}}` in the path template"
                ),
            );
        }
    }
}

/// Validate a list of security requirements. Marks each named scheme as
/// visited (for unused-scheme detection) and enforces:
/// * the named scheme exists in `components.securitySchemes`,
/// * `oauth2` scopes (if any) are listed in some flow,
/// * `apiKey` / `http` / `mutualTLS` / `openIdConnect` accept any scope
///   list — per OAS 3.1, the array MAY contain free-form role names that
///   are not otherwise defined in the document. (3.0 required these
///   arrays to be empty; 3.1 relaxed that.)
pub fn validate_security_requirements(
    ctx: &mut Context<Spec>,
    path: &str,
    requirements: &[BTreeMap<String, Vec<String>>],
) {
    let schemes_map = ctx
        .spec
        .components
        .as_ref()
        .and_then(|c| c.security_schemes.as_ref());

    for (i, req) in requirements.iter().enumerate() {
        for (name, scopes) in req {
            let scheme_ref = format!("#/components/securitySchemes/{name}");
            ctx.visit(scheme_ref.clone());

            let Some(map) = schemes_map else {
                ctx.error(
                    path.to_owned(),
                    format_args!(
                        "[{i}].`{name}`: no `components.securitySchemes` on the spec to resolve against"
                    ),
                );
                continue;
            };
            let Some(scheme_or) = map.get(name) else {
                ctx.error(
                    path.to_owned(),
                    format_args!("[{i}].`{name}`: not declared in `components.securitySchemes`"),
                );
                continue;
            };
            let Ok(scheme) = scheme_or.get_item(ctx.spec) else {
                continue;
            };

            match scheme {
                SecurityScheme::OAuth2(o) => {
                    for scope in scopes {
                        let scope_ref = format!("{scheme_ref}/{scope}");
                        ctx.visit(scope_ref);
                        let in_any = [
                            o.flows
                                .implicit
                                .as_ref()
                                .map(|f| f.scopes.contains_key(scope)),
                            o.flows
                                .password
                                .as_ref()
                                .map(|f| f.scopes.contains_key(scope)),
                            o.flows
                                .client_credentials
                                .as_ref()
                                .map(|f| f.scopes.contains_key(scope)),
                            o.flows
                                .authorization_code
                                .as_ref()
                                .map(|f| f.scopes.contains_key(scope)),
                        ]
                        .into_iter()
                        .flatten()
                        .any(|x| x);
                        if !in_any {
                            ctx.error(
                                path.to_owned(),
                                format_args!(
                                    "[{i}].`{name}`: scope `{scope}` not declared in any flow's scopes"
                                ),
                            );
                        }
                    }
                }
                SecurityScheme::OpenIdConnect(_) => {
                    // Scopes resolved at runtime via the OIDC discovery doc.
                }
                SecurityScheme::ApiKey(_)
                | SecurityScheme::HTTP(_)
                | SecurityScheme::MutualTLS(_) => {
                    // OAS 3.1: "For other security scheme types, the array
                    // MAY contain a list of role names which are required
                    // for the execution, but are not otherwise defined or
                    // exchanged in-band." So we do NOT require empty arrays
                    // here (that was 3.0's rule).
                }
            }
        }
    }
}

/// Validate Spec.tags: every tag name MUST be unique.
pub fn validate_tag_uniqueness(ctx: &mut Context<Spec>, tags: &[Tag]) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for t in tags {
        *counts.entry(t.name.as_str()).or_insert(0) += 1;
    }
    for (name, n) in counts {
        if n > 1 {
            ctx.error(
                "#.tags".to_owned(),
                format_args!("duplicate tag name `{name}` (found {n} times)"),
            );
        }
    }
}

/// Validate that no two paths in a path map collapse to the same canonical
/// (template-stripped) form. Extension keys (`x-...`) are skipped.
/// Applied to `Spec.paths` only; webhook keys are arbitrary identifiers
/// (not URL templates) per OAS 3.1.2 and `Spec.validate` skips this check
/// for them.
pub fn validate_path_template_uniqueness<V>(
    ctx: &mut Context<Spec>,
    section: &str,
    paths: &BTreeMap<String, V>,
) {
    let mut canonicals: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for key in paths.keys() {
        if key.starts_with("x-") {
            continue;
        }
        canonicals
            .entry(canonical_path(key))
            .or_default()
            .push(key.as_str());
    }
    for (canonical, keys) in canonicals {
        if keys.len() > 1 {
            ctx.error(
                section.to_owned(),
                format_args!(
                    "templated paths {keys:?} collapse to the same shape `{canonical}`; OAS forbids equivalent templates"
                ),
            );
        }
    }
}

/// Per-path entry point: emit cross-cutting checks that only make sense for
/// operations actually mounted on a path with a template (i.e. `Spec.paths`).
/// Operation-level `security` is intentionally validated by
/// `Operation::validate_with_context`, not here, so it also fires for
/// operations nested inside Callback / Webhook path items.
pub fn validate_path_item(ctx: &mut Context<Spec>, template: &str, path: &str, item: &PathItem) {
    // If the path entry is a `$ref` wrapper (no inline operations / params),
    // follow the chain to the effective PathItem so the path-template ↔
    // parameter correspondence check sees the operations actually mounted
    // at this template. Inline content (when present) takes precedence.
    let effective = if item.parameters.is_none() && item.operations.is_none() {
        resolve_path_item_chain(ctx.spec, item)
    } else {
        item
    };
    let pi_params = effective.parameters.as_deref();
    if let Some(ops) = &effective.operations {
        for (method, op) in ops {
            let op_path = format!("{path}.{method}");
            validate_operation_parameters(
                ctx,
                &op_path,
                template,
                pi_params,
                op.parameters.as_deref(),
            );
        }
    }
}

/// Walk `PathItem.reference` hops with cycle detection. Stops at the first
/// item without a `$ref`, on a dangling target, an empty/external ref, or
/// a cycle (returning the current item in those cases — error reporting
/// is `PathItem::validate_with_context`'s responsibility).
fn resolve_path_item_chain<'a>(spec: &'a Spec, item: &'a PathItem) -> &'a PathItem {
    let mut current = item;
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    while let Some(r) = current.reference.as_deref() {
        if r.is_empty() || !seen.insert(r.to_owned()) {
            return current;
        }
        let Some(next) = find_path_item_by_ref(spec, r) else {
            return current;
        };
        current = next;
    }
    current
}

fn find_path_item_by_ref<'a>(spec: &'a Spec, reference: &str) -> Option<&'a PathItem> {
    if let Some(key) = decode_pointer_key(reference, "#/paths/") {
        spec.paths.as_ref()?.paths.get(&key)
    } else if let Some(key) = decode_pointer_key(reference, "#/webhooks/") {
        spec.webhooks.as_ref()?.paths.get(&key)
    } else if let Some(key) = decode_pointer_key(reference, "#/components/pathItems/") {
        spec.components.as_ref()?.path_items.as_ref()?.get(&key)
    } else if let Some(after) = reference.strip_prefix("#/components/callbacks/") {
        let decoded = crate::loader::decode_fragment(&format!("/{after}")).ok()?;
        let mut split = decoded[1..].splitn(2, '/');
        let (cb_token, expr_token) = (split.next()?, split.next()?);
        if expr_token.contains('/') {
            return None;
        }
        let cb_name = cb_token.replace("~1", "/").replace("~0", "~");
        let expr = expr_token.replace("~1", "/").replace("~0", "~");
        let cb_ref = spec
            .components
            .as_ref()?
            .callbacks
            .as_ref()?
            .get(&cb_name)?;
        let cb = cb_ref.get_item(spec).ok()?;
        cb.paths.get(&expr)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::v3_1::components::Components;
    use crate::v3_1::parameter::{InCookie, InHeader, InPath, InQuery};
    use crate::v3_1::path_item::Paths;
    use crate::v3_1::security_scheme::{
        AuthorizationCodeOAuth2Flow, ImplicitOAuth2Flow, OAuth2Flows, OAuth2SecurityScheme,
        OpenIdConnectSecurityScheme, SecurityScheme,
    };
    use crate::v3_1::spec::Spec;
    use crate::validation::Context;
    use crate::validation::ValidationErrorsExt;

    fn path_param(name: &str) -> RefOr<Parameter> {
        RefOr::new_item(Parameter::Path(Box::new(InPath {
            name: name.into(),
            description: None,
            required: true,
            deprecated: None,
            style: None,
            explode: None,
            schema: None,
            example: None,
            examples: None,
            content: None,
            extensions: None,
        })))
    }

    fn query_param(name: &str) -> RefOr<Parameter> {
        RefOr::new_item(Parameter::Query(Box::new(InQuery {
            name: name.into(),
            description: None,
            required: None,
            deprecated: None,
            allow_empty_value: None,
            style: None,
            explode: None,
            allow_reserved: None,
            schema: None,
            example: None,
            examples: None,
            content: None,
            extensions: None,
        })))
    }

    fn header_param(name: &str) -> RefOr<Parameter> {
        RefOr::new_item(Parameter::Header(Box::new(InHeader {
            name: name.into(),
            description: None,
            required: None,
            deprecated: None,
            style: None,
            explode: None,
            schema: None,
            example: None,
            examples: None,
            content: None,
            extensions: None,
        })))
    }

    fn cookie_param(name: &str) -> RefOr<Parameter> {
        RefOr::new_item(Parameter::Cookie(Box::new(InCookie {
            name: name.into(),
            description: None,
            required: None,
            deprecated: None,
            style: None,
            explode: None,
            schema: None,
            example: None,
            examples: None,
            content: None,
            extensions: None,
        })))
    }

    fn spec_with_components(c: Components) -> Spec {
        Spec {
            components: Some(c),
            ..Default::default()
        }
    }

    #[test]
    fn duplicate_param_within_level_flagged() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let params = vec![query_param("q"), query_param("q")];
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&params));
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("duplicate parameter `q`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn cookie_and_header_locations_distinct() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let params = vec![header_param("session"), cookie_param("session")];
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&params));
        assert!(
            ctx.errors.is_empty(),
            "different locations should not duplicate: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn template_var_missing_path_param() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        validate_operation_parameters(&mut ctx, "op", "/users/{id}", None, None);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn path_param_without_template_var() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let params = vec![path_param("id")];
        validate_operation_parameters(&mut ctx, "op", "/no-vars", None, Some(&params));
        assert!(
            ctx.errors
                .mentions("path parameter `id` does not match any `{name}` in the path template"),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn equivalent_templates_flagged() {
        let mut paths: BTreeMap<String, PathItem> = BTreeMap::new();
        paths.insert("/pets/{id}".into(), PathItem::default());
        paths.insert("/pets/{name}".into(), PathItem::default());
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        validate_path_template_uniqueness(&mut ctx, "#.paths", &paths);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("collapse to the same shape")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn duplicate_tag_names_flagged() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let tags = vec![
            Tag {
                name: "pets".into(),
                ..Default::default()
            },
            Tag {
                name: "pets".into(),
                ..Default::default()
            },
        ];
        validate_tag_uniqueness(&mut ctx, &tags);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("duplicate tag name `pets`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn security_oauth2_undefined_scope() {
        let flows = OAuth2Flows {
            implicit: Some(ImplicitOAuth2Flow {
                authorization_url: "https://x.example/auth".into(),
                refresh_url: None,
                scopes: BTreeMap::from([("read".to_owned(), "Read".to_owned())]),
                extensions: None,
            }),
            ..Default::default()
        };
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "o".to_owned(),
            RefOr::new_item(SecurityScheme::OAuth2(Box::new(OAuth2SecurityScheme {
                flows,
                description: None,
                extensions: None,
            }))),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("o".to_owned(), vec!["write".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("scope `write` not declared")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn security_apikey_with_role_array_accepted_in_3_1() {
        // Per OAS 3.1, non-oauth2 schemes MAY carry role-name arrays.
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "ak".to_owned(),
            RefOr::new_item(SecurityScheme::ApiKey(Box::default())),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("ak".to_owned(), vec!["admin".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(
            ctx.errors.is_empty(),
            "non-empty role names should be allowed in 3.1: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn security_mutual_tls_with_role_array_accepted() {
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "mtls".to_owned(),
            RefOr::new_item(SecurityScheme::MutualTLS(Box::default())),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("mtls".to_owned(), vec!["operator".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(ctx.errors.is_empty(), "errors: {:?}", ctx.errors);
    }

    #[test]
    fn security_openidconnect_accepts_any_scopes() {
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "oid".to_owned(),
            RefOr::new_item(SecurityScheme::OpenIdConnect(Box::new(
                OpenIdConnectSecurityScheme {
                    open_id_connect_url: "https://x.example/.well-known".into(),
                    description: None,
                    extensions: None,
                },
            ))),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("oid".to_owned(), vec!["openid".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(ctx.errors.is_empty(), "errors: {:?}", ctx.errors);
    }

    #[test]
    fn security_missing_scheme_reported() {
        let comp = Components {
            security_schemes: Some(BTreeMap::new()),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("missing".to_owned(), vec![]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(
            ctx.errors.mentions("not declared"),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn external_ref_suppresses_template_correspondence_under_ignore_external() {
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let params: Vec<RefOr<Parameter>> = vec![RefOr::new_ref(
            "https://other.example/spec.yaml#/components/parameters/PetId".to_owned(),
        )];

        let mut ctx = Context::new(spec, Options::new());
        validate_operation_parameters(&mut ctx, "op", "/users/{id}", None, Some(&params));
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`")),
            "errors: {:?}",
            ctx.errors
        );

        let mut ctx = Context::new(spec, Options::IgnoreExternalReferences.only());
        validate_operation_parameters(&mut ctx, "op", "/users/{id}", None, Some(&params));
        assert!(
            !ctx.errors.mentions("template variable"),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn validate_path_item_follows_internal_ref_chain() {
        // A `paths` entry with only `$ref` set must still drive the
        // path-template ↔ parameter check via the resolved target.
        use crate::v3_1::operation::Operation;
        use crate::v3_1::parameter::{InPath, Parameter};
        use crate::v3_1::response::{Response, Responses};

        let target = PathItem {
            operations: Some(BTreeMap::from([(
                "get".to_owned(),
                Operation {
                    parameters: Some(vec![RefOr::new_item(Parameter::Path(Box::new(InPath {
                        name: "wrong".into(),
                        description: None,
                        required: true,
                        deprecated: None,
                        style: None,
                        explode: None,
                        schema: None,
                        example: None,
                        examples: None,
                        content: Some(BTreeMap::from([(
                            "application/json".to_owned(),
                            crate::v3_1::media_type::MediaType::default(),
                        )])),
                        extensions: None,
                    })))]),
                    responses: Some(Responses {
                        responses: Some(BTreeMap::from([(
                            "200".to_owned(),
                            RefOr::new_item(Response {
                                description: "ok".into(),
                                ..Default::default()
                            }),
                        )])),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let mut cp = BTreeMap::new();
        cp.insert("Reusable".to_owned(), target);
        let comp = Components {
            path_items: Some(cp),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            components: Some(comp),
            ..Default::default()
        }));

        // Caller mounts the reusable item under template `/users/{id}`,
        // so the `wrong` parameter should be flagged.
        let item = PathItem {
            reference: Some("#/components/pathItems/Reusable".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/users/{id}", "#.paths[/users/{id}]", &item);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`") || e.contains("parameter `wrong`")),
            "expected param-mismatch report after chain follow: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn authorization_code_flow_is_smoke_compiled() {
        // Construction sanity for one of the four oauth2 flows so we know
        // the import surface is right.
        let _ = AuthorizationCodeOAuth2Flow {
            authorization_url: "x".into(),
            token_url: "y".into(),
            refresh_url: None,
            scopes: BTreeMap::new(),
            extensions: None,
        };
    }

    // ── security: no components at all errors ─────────────────────────────────

    #[test]
    fn security_no_components_at_all_errors() {
        // When the spec has no components at all, trying to resolve a named
        // scheme should report the "no components.securitySchemes" error.
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("api_key".to_owned(), vec![]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("no `components.securitySchemes`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    // ── unresolved internal param ref ─────────────────────────────────────────

    #[test]
    fn unresolved_internal_param_ref_is_treated_as_unknown() {
        // A `$ref: "#/components/parameters/Nonexistent"` that doesn't resolve
        // in the spec maps to `ResolvedParam::UnresolvedInternal` and is treated
        // as having no contribution to path-param coverage — so the template
        // variable `{id}` should still be flagged missing.
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let params: Vec<RefOr<Parameter>> = vec![RefOr::new_ref(
            "#/components/parameters/Nonexistent".to_owned(),
        )];
        validate_operation_parameters(&mut ctx, "op", "/users/{id}", None, Some(&params));
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    // ── x- extension keys skipped in path-template uniqueness ─────────────────

    #[test]
    fn x_extension_keys_skipped_in_path_template_uniqueness() {
        let mut paths: BTreeMap<String, PathItem> = BTreeMap::new();
        paths.insert("/pets/{id}".into(), PathItem::default());
        paths.insert("x-internal-meta".into(), PathItem::default());
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        validate_path_template_uniqueness(&mut ctx, "#.paths", &paths);
        // The x- key must be skipped; only /pets/{id} is present so no
        // duplicate-template error is expected.
        assert!(
            ctx.errors.is_empty(),
            "x- keys must not trigger template uniqueness errors: {:?}",
            ctx.errors
        );
    }

    // ── validate_path_item follows $ref to webhooks ───────────────────────────

    #[test]
    fn validate_path_item_follows_ref_to_webhooks() {
        // A `paths` entry whose `$ref` points at `#/webhooks/<name>` must
        // be followed by `resolve_path_item_chain` so the path-template ↔
        // parameter check sees the resolved operations.
        use crate::v3_1::operation::Operation;
        use crate::v3_1::response::{Response, Responses};

        let target = PathItem {
            operations: Some(BTreeMap::from([(
                "get".to_owned(),
                Operation {
                    parameters: Some(vec![path_param("id")]),
                    responses: Some(Responses {
                        responses: Some(BTreeMap::from([(
                            "200".to_owned(),
                            RefOr::new_item(Response {
                                description: "ok".into(),
                                ..Default::default()
                            }),
                        )])),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let mut webhooks = crate::v3_1::path_item::Paths::default();
        webhooks.paths.insert("petCreated".to_owned(), target);
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            webhooks: Some(webhooks),
            ..Default::default()
        }));

        // Path item with only a $ref to webhooks and no inline ops/params.
        let item = PathItem {
            reference: Some("#/webhooks/petCreated".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/pets/{id}", "#.paths[/pets/{id}]", &item);
        // `id` is declared in the resolved target; no template-variable error.
        assert!(
            !ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`")),
            "resolved path param should satisfy template: {:?}",
            ctx.errors
        );
    }

    // ── find_path_item_by_ref: various container paths ────────────────────────

    #[test]
    fn validate_path_item_follows_ref_through_components_callbacks() {
        // A `$ref` pointing at `#/components/callbacks/<n>/<expr>` should be
        // resolved by the chain follower and the operations it exposes
        // should satisfy path-template checks.
        use crate::v3_1::operation::Operation;
        use crate::v3_1::response::{Response, Responses};

        let cb_item = PathItem {
            operations: Some(BTreeMap::from([(
                "post".to_owned(),
                Operation {
                    parameters: Some(vec![path_param("id")]),
                    responses: Some(Responses {
                        responses: Some(BTreeMap::from([(
                            "200".to_owned(),
                            RefOr::new_item(Response {
                                description: "ok".into(),
                                ..Default::default()
                            }),
                        )])),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        };
        let mut cb_paths = BTreeMap::new();
        cb_paths.insert("expr".to_owned(), cb_item);
        let cb = crate::v3_1::callback::Callback {
            paths: cb_paths,
            ..Default::default()
        };
        let comp = Components {
            callbacks: Some(BTreeMap::from([("CB".to_owned(), RefOr::new_item(cb))])),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            components: Some(comp),
            ..Default::default()
        }));

        let item = PathItem {
            reference: Some("#/components/callbacks/CB/expr".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/items/{id}", "#.paths[/items/{id}]", &item);
        assert!(
            !ctx.errors
                .iter()
                .any(|e| e.contains("template variable `{id}`")),
            "callback-resident path param should satisfy template: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn validate_path_item_ref_cycle_returns_current() {
        // An empty `$ref` on the path item triggers early return in
        // `resolve_path_item_chain` (cycle / empty guard).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        // An empty ref item has no operations so the path-item chain returns
        // the item itself without errors about template variables being
        // fulfilled — but this exercises the chain-follow code path.
        validate_path_item(&mut ctx, "/pets", "#.paths[/pets]", &item);
        // No assertion on specific errors; just exercises the chain-follow path.
    }

    // ── security: HTTP and OAuth2 with password/client_creds flows ────────────

    #[test]
    fn security_http_scheme_with_roles_accepted_in_3_1() {
        use crate::v3_1::security_scheme::HttpSecurityScheme;
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "basic".to_owned(),
            RefOr::new_item(SecurityScheme::HTTP(Box::new(HttpSecurityScheme {
                scheme: "basic".into(),
                ..Default::default()
            }))),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("basic".to_owned(), vec!["admin".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(ctx.errors.is_empty(), "errors: {:?}", ctx.errors);
    }

    #[test]
    fn security_oauth2_with_all_flows_validates_scopes() {
        use crate::v3_1::security_scheme::{
            AuthorizationCodeOAuth2Flow, ClientCredentialsOAuth2Flow, PasswordOAuth2Flow,
        };
        let flows = OAuth2Flows {
            implicit: Some(ImplicitOAuth2Flow {
                authorization_url: "https://x.example/auth".into(),
                refresh_url: None,
                scopes: BTreeMap::from([("read".to_owned(), "Read".to_owned())]),
                extensions: None,
            }),
            password: Some(PasswordOAuth2Flow {
                token_url: "https://x.example/token".into(),
                refresh_url: None,
                scopes: BTreeMap::from([("write".to_owned(), "Write".to_owned())]),
                extensions: None,
            }),
            client_credentials: Some(ClientCredentialsOAuth2Flow {
                token_url: "https://x.example/token".into(),
                refresh_url: None,
                scopes: BTreeMap::from([("admin".to_owned(), "Admin".to_owned())]),
                extensions: None,
            }),
            authorization_code: Some(AuthorizationCodeOAuth2Flow {
                authorization_url: "https://x.example/auth".into(),
                token_url: "https://x.example/token".into(),
                refresh_url: None,
                scopes: BTreeMap::from([("profile".to_owned(), "Profile".to_owned())]),
                extensions: None,
            }),
            extensions: None,
        };
        let mut schemes = BTreeMap::new();
        schemes.insert(
            "o".to_owned(),
            RefOr::new_item(SecurityScheme::OAuth2(Box::new(OAuth2SecurityScheme {
                flows,
                description: None,
                extensions: None,
            }))),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("o".to_owned(), vec!["read".to_owned(), "write".to_owned()]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(ctx.errors.is_empty(), "errors: {:?}", ctx.errors);
    }

    // ── security: scheme_or.get_item fails (line 265) ────────────────────────

    #[test]
    fn security_scheme_ref_not_found_is_silently_skipped() {
        // A securitySchemes entry that is itself a `$ref` to a non-existent
        // key causes `scheme_or.get_item(ctx.spec)` to return Err(NotFound).
        // The code silently `continue`s (line 265) — no crash, no error.
        let mut schemes = BTreeMap::new();
        // CB points at a $ref that doesn't exist anywhere in the spec.
        schemes.insert(
            "phantom".to_owned(),
            RefOr::new_ref("#/components/securitySchemes/NonExistent".to_owned()),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("phantom".to_owned(), vec!["read".to_owned()]);
        // This must not panic; the unresolvable ref is silently skipped.
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        // No scope-not-found error expected since the scheme itself wasn't resolved.
        assert!(
            !ctx.errors
                .iter()
                .any(|e| e.contains("scope `read` not declared")),
            "unexpected scope error for unresolvable scheme: {:?}",
            ctx.errors
        );
    }

    // ── find_path_item_by_ref — paths no-slash token (lines 423-424) ─────────

    #[test]
    fn validate_path_item_ref_to_paths_no_slash_in_token() {
        // A PathItem.reference of `#/paths/~1foo` (encoded, after = "~1foo",
        // no raw '/' in after) reaches lines 423-424 in find_path_item_by_ref.
        // The entry is missing from paths.paths → returns None → chain stops.
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/paths/~1foo".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No panic; chain returns the original item (no paths map in spec).
    }

    #[test]
    fn validate_path_item_ref_to_existing_paths_entry() {
        // A PathItem.reference of `#/paths/~1foo` where `/foo` IS in paths.
        // This covers the Some(...) return path of line 424.
        let mut paths = Paths::default();
        // The target is a plain path item with no ref
        let target = PathItem {
            operations: Some(BTreeMap::from([(
                "get".to_owned(),
                crate::v3_1::operation::Operation::default(),
            )])),
            ..Default::default()
        };
        paths.paths.insert("/foo".to_owned(), target);
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            paths: Some(paths),
            ..Default::default()
        }));
        // item has reference to #/paths/~1foo; no inline operations so
        // resolve_path_item_chain will be called and will follow the ref.
        let item = PathItem {
            reference: Some("#/paths/~1foo".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No crash.
    }

    // ── find_path_item_by_ref — paths with slash in token (line 422) ─────────

    #[test]
    fn validate_path_item_ref_to_paths_slash_in_token_returns_original() {
        // A PathItem.reference of `#/paths/a/b` (a/b contains '/') means
        // find_path_item_by_ref returns None (line 422).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item_no_ops = PathItem {
            reference: Some("#/paths/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/pets", "#.paths[/pets]", &item_no_ops);
        // Just verifying no panic; the chain stops gracefully.
    }

    // ── find_path_item_by_ref — webhooks slash in token (line 427) ───────────

    #[test]
    fn validate_path_item_ref_to_webhooks_slash_in_token() {
        // A PathItem.reference of `#/webhooks/a/b` hits the slash-in-token
        // guard for webhooks (line 427).
        let mut webhooks = Paths::default();
        webhooks
            .paths
            .insert("event".to_owned(), PathItem::default());
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            webhooks: Some(webhooks),
            ..Default::default()
        }));
        let item = PathItem {
            reference: Some("#/webhooks/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/w", "#.paths[/w]", &item);
        // No panic; chain returns the original item.
    }

    // ── find_path_item_by_ref — components/pathItems slash in token (line 432)

    #[test]
    fn validate_path_item_ref_to_components_path_items_slash_in_token() {
        // A PathItem.reference of `#/components/pathItems/a/b` hits line 432.
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/components/pathItems/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No panic.
    }

    // ── find_path_item_by_ref — callbacks no expr segment (line 442) ─────────

    #[test]
    fn validate_path_item_ref_to_callbacks_no_expr_segment() {
        // A PathItem.reference of `#/components/callbacks/CB` (no expr part)
        // hits the splitn/None branch (line 442).
        use crate::v3_1::callback::Callback;
        let comp = Components {
            callbacks: Some(BTreeMap::from([(
                "CB".to_owned(),
                RefOr::new_item(Callback::default()),
            )])),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            components: Some(comp),
            ..Default::default()
        }));
        let item = PathItem {
            reference: Some("#/components/callbacks/CB".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No panic; chain stops gracefully.
    }

    // ── find_path_item_by_ref — callbacks expr_token with slash (line 445) ───

    #[test]
    fn validate_path_item_ref_to_callbacks_expr_with_slash() {
        // A PathItem.reference of `#/components/callbacks/CB/a/b` where
        // expr_token `a/b` contains '/' → line 445.
        use crate::v3_1::callback::Callback;
        let comp = Components {
            callbacks: Some(BTreeMap::from([(
                "CB".to_owned(),
                RefOr::new_item(Callback::default()),
            )])),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            components: Some(comp),
            ..Default::default()
        }));
        let item = PathItem {
            reference: Some("#/components/callbacks/CB/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No panic; chain stops gracefully.
    }

    // ── find_path_item_by_ref — unknown prefix (line 458) ────────────────────

    #[test]
    fn validate_path_item_ref_unknown_prefix_returns_none() {
        // A PathItem.reference of `#/unknown/foo` doesn't match any known
        // prefix → None branch (line 458).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/unknown/foo".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/x", "#.paths[/x]", &item);
        // No panic; returns the current item.
    }

    #[test]
    fn operation_parameters_resolve_external_refs_via_loader() {
        let mut loader = Loader::new();
        loader
            .preload_resource(
                "https://example.test/params.json",
                serde_json::json!({
                    "IdParam": {
                        "name": "id",
                        "in": "path",
                        "required": true,
                        "schema": { "type": "string" }
                    }
                }),
            )
            .unwrap();

        let spec = Spec::default();
        let params = vec![RefOr::new_ref("https://example.test/params.json#/IdParam")];
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut loader);
        validate_operation_parameters(
            &mut ctx,
            "#.paths[/pets/{id}].get",
            "/pets/{id}",
            None,
            Some(&params),
        );
        assert!(
            ctx.errors.is_empty(),
            "external path param resolved via loader must satisfy {{id}}: {:?}",
            ctx.errors,
        );

        let dup_params = vec![
            RefOr::new_ref("https://example.test/params.json#/IdParam"),
            RefOr::new_ref("https://example.test/params.json#/IdParam"),
        ];
        let mut ctx = Context::new(&spec, Options::new()).with_loader(&mut loader);
        validate_operation_parameters(
            &mut ctx,
            "#.paths[/pets/{id}].get",
            "/pets/{id}",
            None,
            Some(&dup_params),
        );
        assert!(
            ctx.errors.iter().any(|e| e.contains("duplicate parameter")),
            "duplicate external param must error: {:?}",
            ctx.errors,
        );
    }
}
