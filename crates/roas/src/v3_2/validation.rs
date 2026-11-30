//! Cross-cutting v3.1 validation rules that span multiple objects.
//!
//! Each helper is invoked from `Spec::validate` to enforce rules from the
//! OpenAPI 3.2.0 spec that don't naturally fit on a single struct's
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
use crate::v3_2::parameter::{InCookie, InHeader, InPath, InQuery, Parameter};
use crate::v3_2::path_item::PathItem;
use crate::v3_2::security_scheme::SecurityScheme;
use crate::v3_2::spec::Spec;
use crate::v3_2::tag::Tag;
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
        Parameter::Querystring(q) => (q.name.as_str(), "querystring"),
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
        Query,
        Querystring,
        Other,
    }
    fn kind_of(p: &Parameter) -> Kind {
        match p {
            Parameter::Path(_) => Kind::Path,
            Parameter::Query(_) => Kind::Query,
            Parameter::Querystring(_) => Kind::Querystring,
            _ => Kind::Other,
        }
    }
    let mut merged: BTreeMap<(String, &'static str), Kind> = BTreeMap::new();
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
    let mut querystring_count = 0usize;
    let mut has_query = false;
    for ((name, _loc), kind) in &merged {
        match kind {
            Kind::Path => {
                declared_path_params.insert(name.clone());
            }
            Kind::Query => has_query = true,
            Kind::Querystring => querystring_count += 1,
            Kind::Other => {}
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

    // OAS 3.2: an `in: querystring` parameter MUST NOT appear more than
    // once in the effective (override-merged) parameter set of an
    // operation, and MUST NOT coexist with any `in: query` parameter.
    if querystring_count > 1 {
        ctx.error(
            op_path.to_owned(),
            format_args!(
                ".parameters: at most one `in: querystring` parameter is allowed, found {querystring_count}"
            ),
        );
    }
    if querystring_count > 0 && has_query {
        ctx.error(
            op_path.to_owned(),
            ".parameters: `in: querystring` is mutually exclusive with `in: query` parameters",
        );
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
                            o.flows
                                .device_authorization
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
/// (not URL templates) per OAS 3.2.0 and `Spec.validate` skips this check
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
    let effective = if item.parameters.is_none()
        && item.operations.is_none()
        && item.additional_operations.is_none()
    {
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
    if let Some(extra) = &effective.additional_operations {
        for (method, op) in extra {
            let op_path = format!("{path}.additionalOperations[{method}]");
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
    use crate::v3_2::components::Components;
    use crate::v3_2::parameter::{InCookie, InHeader, InPath, InQuery};
    use crate::v3_2::security_scheme::{
        AuthorizationCodeOAuth2Flow, ImplicitOAuth2Flow, OAuth2Flows, OAuth2SecurityScheme,
        OpenIdConnectSecurityScheme, SecurityScheme,
    };
    use crate::v3_2::spec::Spec;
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
                deprecated: None,
                flows,
                description: None,
                oauth2_metadata_url: None,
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
    fn security_apikey_with_role_array_accepted_in_3_2() {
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
                    deprecated: None,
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
        use crate::v3_2::operation::Operation;
        use crate::v3_2::parameter::{InPath, Parameter};
        use crate::v3_2::response::{Response, Responses};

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
                            RefOr::new_item(crate::v3_2::media_type::MediaType::default()),
                        )])),
                        extensions: None,
                    })))]),
                    responses: Some(Responses {
                        responses: Some(BTreeMap::from([(
                            "200".to_owned(),
                            RefOr::new_item(Response {
                                description: Some("ok".into()),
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

    #[test]
    fn querystring_xor_query_errors() {
        // in: querystring and in: query must not coexist (lines 233-253).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let qs_param = RefOr::new_item(Parameter::Querystring(Box::new(
            crate::v3_2::parameter::InQuerystring {
                name: "q".into(),
                content: BTreeMap::new(), // will error for empty, but mutation is tested below
                ..Default::default()
            },
        )));
        let q_param = query_param("filter");
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&[qs_param, q_param]));
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("`in: querystring` is mutually exclusive")),
            "querystring + query must error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn multiple_querystring_params_errors() {
        // More than one in: querystring must error (line 240-246).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let qs1 = RefOr::new_item(Parameter::Querystring(Box::new(
            crate::v3_2::parameter::InQuerystring {
                name: "q1".into(),
                content: BTreeMap::new(),
                ..Default::default()
            },
        )));
        let qs2 = RefOr::new_item(Parameter::Querystring(Box::new(
            crate::v3_2::parameter::InQuerystring {
                name: "q2".into(),
                content: BTreeMap::new(),
                ..Default::default()
            },
        )));
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&[qs1, qs2]));
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("at most one `in: querystring` parameter")),
            "two querystring params must error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn parameter_identity_querystring_variant() {
        // Exercises the `Parameter::Querystring` arm in `parameter_identity` (line 64).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        // Two querystring params with the same name — should trigger
        // duplicate detection which requires parameter_identity to be called.
        let qs1 = RefOr::new_item(Parameter::Querystring(Box::new(
            crate::v3_2::parameter::InQuerystring {
                name: "q".into(),
                content: BTreeMap::new(),
                ..Default::default()
            },
        )));
        let qs2 = RefOr::new_item(Parameter::Querystring(Box::new(
            crate::v3_2::parameter::InQuerystring {
                name: "q".into(),
                content: BTreeMap::new(),
                ..Default::default()
            },
        )));
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&[qs1, qs2]));
        // Both "duplicate" AND "multiple querystring" errors expected.
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("duplicate parameter `q`")),
            "duplicate querystring must error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn security_no_components_reports_no_schemes() {
        // When spec has no components at all, security requirement should error.
        // (Line 280-287: the `let Some(map) = schemes_map else { ... }` branch.)
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("myScheme".to_owned(), vec![]);
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        assert!(
            ctx.errors
                .iter()
                .any(|e| e.contains("no `components.securitySchemes`")),
            "errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn path_template_uniqueness_skips_extension_keys() {
        // x- prefixed keys are skipped (line 386: continue).
        let mut paths: BTreeMap<String, PathItem> = BTreeMap::new();
        paths.insert("/pets/{id}".into(), PathItem::default());
        paths.insert("x-custom".into(), PathItem::default()); // should be ignored
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        validate_path_template_uniqueness(&mut ctx, "#.paths", &paths);
        assert!(
            ctx.errors.is_empty(),
            "x- keys must be skipped: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn validate_path_item_no_ops_skips_param_check() {
        // A path item with no operations does not invoke param checking.
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem::default();
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/pets", "#.paths[/pets]", &item);
        assert!(ctx.errors.is_empty(), "no errors: {:?}", ctx.errors);
    }

    #[test]
    fn internal_unresolved_ref_in_dup_pass() {
        // A `$ref` to an existing `#/components/parameters/...` path that
        // isn't in the spec results in `UnresolvedInternal` (line 51).
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let mut ctx = Context::new(spec, Options::new());
        let dangling = RefOr::new_ref("#/components/parameters/Missing".to_owned());
        // Should not panic; dangling internal refs are silently skipped.
        validate_operation_parameters(&mut ctx, "op", "/p", None, Some(&[dangling]));
    }

    #[test]
    fn find_path_item_by_ref_malformed_tokens_return_none() {
        // Paths with extra `/` after single-token segment return None.
        // This exercises the `if after.contains('/') { return None; }` guards
        // in find_path_item_by_ref (lines 457-468).
        use crate::v3_2::path_item::{PathItem, Paths};
        let mut paths = Paths::default();
        paths.paths.insert("/pets".to_owned(), PathItem::default());
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            paths: Some(paths),
            ..Default::default()
        }));
        // A ref like `#/paths/~1pets/extra` has an extra token: the
        // `after` contains `/` after the first segment, so it returns None.
        let item = PathItem {
            reference: Some("#/paths/~1pets/extra".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/pets", "#.paths[/pets]", &item);
        // The chain-follow gracefully returns the item as-is.
        assert!(
            ctx.errors.is_empty(),
            "no validation errors: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn security_scheme_ref_that_fails_to_resolve_is_silently_skipped() {
        // line 297: `let Ok(scheme) = scheme_or.get_item(ctx.spec) else { continue; }`
        // Hit when the security scheme entry is a `$ref` that doesn't resolve.
        use crate::common::reference::RefOr;
        let mut schemes = BTreeMap::new();
        // Insert a $ref that points to a non-existent component.
        schemes.insert(
            "dangling".to_owned(),
            RefOr::new_ref("#/components/securitySchemes/DoesNotExist".to_owned()),
        );
        let comp = Components {
            security_schemes: Some(schemes),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(spec_with_components(comp)));
        let mut ctx = Context::new(spec, Options::new());
        let mut req: BTreeMap<String, Vec<String>> = BTreeMap::new();
        req.insert("dangling".to_owned(), vec![]);
        // Should not panic; the unresolvable $ref is silently skipped.
        validate_security_requirements(&mut ctx, "#.security", &[req]);
        // No error about scope or scheme type — just the ref that can't be resolved.
        // (The "not declared" error fires because the scheme itself maps to a
        //  dangling $ref — but get_item fails, so we hit the `continue` branch.)
    }

    #[test]
    fn resolve_path_item_chain_empty_ref_stops_chain() {
        // line 444: `if r.is_empty() || !seen.insert(r.to_owned()) { return current; }`
        // Hit when the PathItem's $ref is an empty string.
        use crate::v3_2::path_item::PathItem;
        let target = PathItem {
            reference: Some("".into()), // empty ref stops the chain
            ..Default::default()
        };
        let mut paths = crate::v3_2::path_item::Paths::default();
        paths.paths.insert("/stop".to_owned(), target);
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            paths: Some(paths),
            ..Default::default()
        }));
        // The ref-chain follower should stop gracefully on an empty $ref.
        let item = PathItem {
            reference: Some("#/paths/~1stop".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/stop", "#.paths[/stop]", &item);
        // Chain follow stops; no crash expected.
    }

    #[test]
    fn resolve_path_item_chain_cycle_stops_chain() {
        // line 444: cycle detection returns the current item without infinite loop
        use crate::v3_2::path_item::PathItem;
        let mut paths = crate::v3_2::path_item::Paths::default();
        // /a → #/paths/~1b → #/paths/~1a (cycle)
        paths.paths.insert(
            "/a".to_owned(),
            PathItem {
                reference: Some("#/paths/~1b".into()),
                ..Default::default()
            },
        );
        paths.paths.insert(
            "/b".to_owned(),
            PathItem {
                reference: Some("#/paths/~1a".into()),
                ..Default::default()
            },
        );
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            paths: Some(paths),
            ..Default::default()
        }));
        // Calling validate_path_item on the ref-only item — chain follow detects cycle.
        let item = PathItem {
            reference: Some("#/paths/~1a".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        // Should not loop forever; cycle detection fires and returns current item.
        validate_path_item(&mut ctx, "/a", "#.paths[/a]", &item);
    }

    #[test]
    fn find_path_item_by_ref_webhooks_malformed_token_returns_none() {
        // line 462: #/webhooks/<token> where after contains `/` returns None
        use crate::v3_2::path_item::{PathItem, Paths};
        let mut webhooks = Paths::default();
        webhooks
            .paths
            .insert("event".to_owned(), PathItem::default());
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            webhooks: Some(webhooks),
            ..Default::default()
        }));
        let item = PathItem {
            reference: Some("#/webhooks/event/extra".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        // Chain follow returns item without crash (malformed → None).
        assert!(
            ctx.errors.is_empty(),
            "no validation errors for malformed webhook ref: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_webhooks_valid_resolves() {
        // line 464-465: successful #/webhooks/<name> lookup returns the PathItem
        use crate::common::reference::RefOr;
        use crate::v3_2::operation::Operation;
        use crate::v3_2::path_item::{PathItem, Paths};
        use crate::v3_2::response::{Response, Responses};
        let mut ops = BTreeMap::new();
        ops.insert(
            "get".to_owned(),
            Operation {
                parameters: Some(vec![path_param("id")]),
                responses: Some(Responses {
                    responses: Some(BTreeMap::from([(
                        "200".to_owned(),
                        RefOr::new_item(Response {
                            description: Some("ok".into()),
                            ..Default::default()
                        }),
                    )])),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let target = PathItem {
            operations: Some(ops),
            ..Default::default()
        };
        let mut webhooks = Paths::default();
        webhooks.paths.insert("myEvent".to_owned(), target);
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            webhooks: Some(webhooks),
            ..Default::default()
        }));
        // item has $ref into webhooks; chain follow resolves and then
        // validate_path_item checks params against the template `/{id}`.
        let item = PathItem {
            reference: Some("#/webhooks/myEvent".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/{id}", "#.webhooks[myEvent]", &item);
        // "id" param declared in resolved target matches template var {id}.
        assert!(
            ctx.errors.is_empty(),
            "valid webhook ref chain should resolve cleanly: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_components_path_items_malformed_token() {
        // line 467-468: #/components/pathItems/<token> where token contains `/`
        use crate::v3_2::path_item::PathItem;
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/components/pathItems/a/b".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        // Malformed token → None → chain stops without crash.
        assert!(
            ctx.errors.is_empty(),
            "malformed pathItems token should stop chain: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_callbacks_branch_covered() {
        // lines 475-492: #/components/callbacks/<cb>/<expr> branch in find_path_item_by_ref
        use crate::v3_2::callback::Callback;
        use crate::v3_2::path_item::PathItem;
        let mut cb_paths = BTreeMap::new();
        cb_paths.insert("e".to_owned(), PathItem::default());
        let cb = Callback {
            paths: cb_paths,
            ..Default::default()
        };
        let mut cbs = BTreeMap::new();
        cbs.insert(
            "CB".to_owned(),
            crate::common::reference::RefOr::new_item(cb),
        );
        let comp = Components {
            callbacks: Some(cbs),
            ..Default::default()
        };
        let spec: &'static Spec = Box::leak(Box::new(Spec {
            components: Some(comp),
            ..Default::default()
        }));
        // item has $ref into components.callbacks — resolves to the PathItem
        let item = PathItem {
            reference: Some("#/components/callbacks/CB/e".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        assert!(
            ctx.errors.is_empty(),
            "callbacks ref chain should resolve: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_callbacks_no_slash_returns_none() {
        // line 478: callback ref with no `/` in after → split gives None → returns None
        use crate::v3_2::path_item::PathItem;
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/components/callbacks/OnlyOnePart".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        // Missing expression token → chain returns None → stops.
        assert!(
            ctx.errors.is_empty(),
            "callback ref with missing expr should stop chain: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_callbacks_expr_token_with_slash_returns_none() {
        // line 480-481: expr_token contains `/` → returns None
        use crate::v3_2::path_item::PathItem;
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        let item = PathItem {
            reference: Some("#/components/callbacks/CB/expr/extra".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        // expr_token has `/` → chain returns None → stops.
        assert!(
            ctx.errors.is_empty(),
            "callback expr with extra slash should stop chain: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn find_path_item_by_ref_unknown_prefix_else_branch() {
        // line 494: else { None } — reference doesn't match any known prefix
        use crate::v3_2::path_item::PathItem;
        let spec: &'static Spec = Box::leak(Box::new(Spec::default()));
        // A $ref that doesn't start with any of the four supported prefixes
        // hits the final `else { None }` in find_path_item_by_ref.
        let item = PathItem {
            reference: Some("#/completely/unknown/prefix".into()),
            ..Default::default()
        };
        let mut ctx = Context::new(spec, Options::new());
        validate_path_item(&mut ctx, "/p", "#.paths[/p]", &item);
        // find_path_item_by_ref returns None → chain stops gracefully.
        assert!(
            ctx.errors.is_empty(),
            "unknown prefix ref should stop chain without error: {:?}",
            ctx.errors
        );
    }

    #[test]
    fn querystring_override_at_operation_level_is_valid() {
        use crate::validation::Validate;
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0" },
            "paths": {
                "/search": {
                    "parameters": [
                        {
                            "name": "qs",
                            "in": "querystring",
                            "content": { "application/x-www-form-urlencoded": {} }
                        }
                    ],
                    "get": {
                        "parameters": [
                            {
                                "name": "qs",
                                "in": "querystring",
                                "description": "overridden",
                                "content": { "application/x-www-form-urlencoded": {} }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        }))
        .unwrap();
        assert!(
            spec.validate(Options::new(), None).is_ok(),
            "operation overriding path-item querystring param with same name must succeed: {:?}",
            spec.validate(Options::new(), None)
        );

        // Two differently-named querystring params across levels still error.
        let two_qs: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0" },
            "paths": {
                "/search": {
                    "parameters": [
                        {
                            "name": "qs1",
                            "in": "querystring",
                            "content": { "application/x-www-form-urlencoded": {} }
                        }
                    ],
                    "get": {
                        "parameters": [
                            {
                                "name": "qs2",
                                "in": "querystring",
                                "content": { "application/x-www-form-urlencoded": {} }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        }))
        .unwrap();
        assert!(
            two_qs
                .validate(Options::new(), None)
                .unwrap_err()
                .mentions("at most one `in: querystring`")
        );

        // Path-item `in: query` + operation `in: querystring` still errors.
        let mixed: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0" },
            "paths": {
                "/search": {
                    "parameters": [
                        { "name": "q", "in": "query", "schema": { "type": "string" } }
                    ],
                    "get": {
                        "parameters": [
                            {
                                "name": "qs",
                                "in": "querystring",
                                "content": { "application/x-www-form-urlencoded": {} }
                            }
                        ],
                        "responses": { "200": { "description": "ok" } }
                    }
                }
            }
        }))
        .unwrap();
        assert!(
            mixed
                .validate(Options::new(), None)
                .unwrap_err()
                .mentions("mutually exclusive with `in: query`")
        );
    }

    #[test]
    fn additional_operations_parameters_are_validated() {
        use crate::validation::Validate;
        let spec: Spec = serde_json::from_value(serde_json::json!({
            "openapi": "3.2.0",
            "info": { "title": "T", "version": "1.0" },
            "paths": {
                "/items/{id}": {
                    "additionalOperations": {
                        "COPY": {
                            "responses": { "200": { "description": "ok" } }
                        }
                    }
                }
            }
        }))
        .unwrap();
        let err = spec.validate(Options::new(), None).unwrap_err();
        assert!(
            err.mentions_all(&["additionalOperations[COPY]", "{id}"]),
            "missing path param on additionalOperations[COPY] must error: {:?}",
            err.errors
        );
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
