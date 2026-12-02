//! Extract and attach pure in-memory AsyncAPI message envelopes, channel
//! message enums, and channel address/parameter helpers onto [`Ir`].
//!
//! Envelopes are opt-in (`config.asyncapi.envelopes = true`). They sit on top
//! of the lowered schema types so `headers` and `payload` keep their full wire
//! codecs while envelopes themselves carry no guessed JSON serialization.

use crate::diagnostic::{Diagnostic, DiagnosticKind, SchemaId, Severity, push_token};
use crate::front::{Constraints, unescape};
use crate::ir::{
    AddressSegment, ChannelMessageDef, ChannelParamField, ChannelParamsDef, ChannelVariantDef, Ir,
    MessageEnvelopeDef, TypeDef, TypeKind, TypeRef,
};
use roas_asyncapi::common::reference::RefOr;
use roas_asyncapi::v3_1::{Channel, CorrelationId, Document, Message, Parameter};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

use super::front::resolve_message_trait;

/// Planned AsyncAPI envelopes collected alongside schema translation.
#[derive(Debug, Default)]
pub(crate) struct EnvelopePlan {
    pub messages: Vec<MessagePlan>,
    pub channels: Vec<ChannelPlan>,
    /// Local `$ref` aliases in `components.messages` or channel `messages`,
    /// mapping source JSON Pointer → target JSON Pointer (leading `#` stripped).
    pub message_aliases: BTreeMap<String, String>,
}

/// One message envelope to emit from `components.messages` or an inline channel message.
#[derive(Debug)]
pub(crate) struct MessagePlan {
    pub pointer: String,
    pub base_name: String,
    pub payload_component: Option<String>,
    pub headers_component: Option<String>,
    pub message_name: String,
    pub content_type: Option<String>,
    pub correlation_id_location: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub deprecated: bool,
}

/// One channel's planned address, parameter, and message-enum artifacts.
#[derive(Debug)]
pub(crate) struct ChannelPlan {
    pub pointer: String,
    pub key: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub address: ChannelAddressPlan,
    pub variants: Vec<ChannelVariantPlan>,
}

/// How a channel's `address` and `parameters` should be emitted.
#[derive(Debug)]
pub(crate) enum ChannelAddressPlan {
    /// Absent or explicit `null` (dynamic at runtime).
    Unknown,
    /// Fixed address with no `{placeholder}` tokens.
    Static(String),
    /// Address template containing one or more `{placeholder}` tokens.
    Parameterized {
        template: String,
        segments: Vec<AddressSegment>,
        params: Vec<ParamPlan>,
    },
}

/// One placeholder parameter of a parameterized channel address.
#[derive(Debug)]
pub(crate) struct ParamPlan {
    pub raw_name: String,
    pub description: Option<String>,
    /// Pointer of the parameter definition (component pointer if `$ref`ed so
    /// multiple channels share one `ParamEnum`, otherwise inline pointer).
    pub source_pointer: String,
    /// Suggested base name if an enum is emitted (component key or channel+param).
    pub enum_suggested_name: Vec<String>,
    pub enum_values: Vec<String>,
    pub default: Option<String>,
}

/// One message entry on a channel before resolving against `Ir`.
#[derive(Debug)]
pub(crate) struct ChannelVariantPlan {
    pub key: String,
    /// Pointer of the target `MessagePlan`, or an unresolvable `$ref` string.
    pub target: VariantTarget,
}

#[derive(Debug)]
pub(crate) enum VariantTarget {
    LocalPointer(String),
    ExternalRef(String),
    UnresolvedRef(String),
}

/// Resolve effective metadata on `message` after applying `message.traits`
/// in declaration order and falling back to `doc.default_content_type` / `msg_key`.
pub(crate) fn build_message_plan(
    doc: &Document,
    message: &Message,
    base_name: &str,
    msg_key: &str,
    pointer: String,
    payload_component: Option<String>,
    headers_component: Option<String>,
) -> MessagePlan {
    let mut name: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut correlation_id: Option<&RefOr<CorrelationId>> = None;
    let mut title: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut description: Option<String> = None;
    let mut deprecated: Option<bool> = None;

    for trait_entry in &message.traits {
        let Some((_, mt)) = resolve_message_trait(doc, trait_entry) else {
            continue;
        };
        if mt.name.is_some() {
            name.clone_from(&mt.name);
        }
        if mt.content_type.is_some() {
            content_type.clone_from(&mt.content_type);
        }
        if mt.correlation_id.is_some() {
            correlation_id = mt.correlation_id.as_ref();
        }
        if mt.title.is_some() {
            title.clone_from(&mt.title);
        }
        if mt.summary.is_some() {
            summary.clone_from(&mt.summary);
        }
        if mt.description.is_some() {
            description.clone_from(&mt.description);
        }
        if mt.deprecated.is_some() {
            deprecated = mt.deprecated;
        }
    }

    if message.name.is_some() {
        name.clone_from(&message.name);
    }
    if message.content_type.is_some() {
        content_type.clone_from(&message.content_type);
    }
    if message.correlation_id.is_some() {
        correlation_id = message.correlation_id.as_ref();
    }
    if message.title.is_some() {
        title.clone_from(&message.title);
    }
    if message.summary.is_some() {
        summary.clone_from(&message.summary);
    }
    if message.description.is_some() {
        description.clone_from(&message.description);
    }
    if message.deprecated.is_some() {
        deprecated = message.deprecated;
    }

    let message_name = name.unwrap_or_else(|| msg_key.to_owned());
    let content_type = content_type.or_else(|| doc.default_content_type.clone());
    let correlation_id_location =
        correlation_id.and_then(|c| resolve_correlation_id(doc, c).map(|id| id.location.clone()));
    let description = combine_summary_description(summary, description);

    MessagePlan {
        pointer,
        base_name: base_name.to_owned(),
        payload_component,
        headers_component,
        message_name,
        content_type,
        correlation_id_location,
        title,
        description,
        deprecated: deprecated.unwrap_or(false),
    }
}

/// Extract a [`ChannelPlan`] from a concrete AsyncAPI 3.1 [`Channel`].
pub(crate) fn build_channel_plan(
    doc: &Document,
    ch_key: &str,
    channel: &Channel,
    ch_pointer: String,
) -> ChannelPlan {
    let address = match channel.address() {
        None => ChannelAddressPlan::Unknown,
        Some(addr) => build_address_plan(doc, ch_key, channel, &ch_pointer, addr),
    };

    let mut variants = Vec::with_capacity(channel.messages.len());
    for (msg_key, entry) in &channel.messages {
        let target = match entry {
            RefOr::Item(_) => {
                let mut ptr = ch_pointer.clone();
                push_token(&mut ptr, "messages");
                push_token(&mut ptr, msg_key);
                VariantTarget::LocalPointer(ptr)
            }
            RefOr::Reference(r) => match r.reference.strip_prefix('#') {
                Some(ptr) if ptr.starts_with('/') => VariantTarget::LocalPointer(ptr.to_owned()),
                Some(_) => VariantTarget::UnresolvedRef(r.reference.clone()),
                None => VariantTarget::ExternalRef(r.reference.clone()),
            },
        };
        variants.push(ChannelVariantPlan {
            key: msg_key.clone(),
            target,
        });
    }

    let description =
        combine_summary_description(channel.summary.clone(), channel.description.clone());

    ChannelPlan {
        pointer: ch_pointer,
        key: ch_key.to_owned(),
        title: channel.title.clone(),
        description,
        address,
        variants,
    }
}

fn build_address_plan(
    doc: &Document,
    ch_key: &str,
    channel: &Channel,
    ch_pointer: &str,
    addr: &str,
) -> ChannelAddressPlan {
    let raw_segments = parse_address_template(addr);
    let has_params = raw_segments
        .iter()
        .any(|seg| matches!(seg, RawSegment::Param(_)));
    if !has_params {
        return ChannelAddressPlan::Static(addr.to_owned());
    }

    let mut param_indices: BTreeMap<String, usize> = BTreeMap::new();
    let mut params: Vec<ParamPlan> = Vec::new();
    let mut segments: Vec<AddressSegment> = Vec::with_capacity(raw_segments.len());

    for seg in raw_segments {
        match seg {
            RawSegment::Literal(lit) => {
                if !lit.is_empty() {
                    segments.push(AddressSegment::Literal(lit));
                }
            }
            RawSegment::Param(name) => {
                let idx = if let Some(&existing) = param_indices.get(&name) {
                    existing
                } else {
                    let idx = params.len();
                    param_indices.insert(name.clone(), idx);
                    params.push(resolve_param_plan(doc, ch_key, channel, ch_pointer, &name));
                    idx
                };
                segments.push(AddressSegment::Param(idx));
            }
        }
    }

    ChannelAddressPlan::Parameterized {
        template: addr.to_owned(),
        segments,
        params,
    }
}

fn resolve_param_plan(
    doc: &Document,
    ch_key: &str,
    channel: &Channel,
    ch_pointer: &str,
    param_name: &str,
) -> ParamPlan {
    let mut inline_pointer = ch_pointer.to_owned();
    push_token(&mut inline_pointer, "parameters");
    push_token(&mut inline_pointer, param_name);

    let Some(entry) = channel.parameters.get(param_name) else {
        return ParamPlan {
            raw_name: param_name.to_owned(),
            description: None,
            source_pointer: inline_pointer,
            enum_suggested_name: vec![ch_key.to_owned(), param_name.to_owned()],
            enum_values: Vec::new(),
            default: None,
        };
    };

    if let Some((comp_key, param)) = resolve_parameter(doc, entry) {
        let (source_pointer, enum_suggested_name) = match comp_key {
            Some(key) => {
                let mut ptr = String::from("/components/parameters");
                push_token(&mut ptr, &key);
                (ptr, vec![key])
            }
            None => (
                inline_pointer,
                vec![ch_key.to_owned(), param_name.to_owned()],
            ),
        };
        ParamPlan {
            raw_name: param_name.to_owned(),
            description: param.description.clone(),
            source_pointer,
            enum_suggested_name,
            enum_values: param.enum_values.clone(),
            default: param.default.clone(),
        }
    } else {
        ParamPlan {
            raw_name: param_name.to_owned(),
            description: None,
            source_pointer: inline_pointer,
            enum_suggested_name: vec![ch_key.to_owned(), param_name.to_owned()],
            enum_values: Vec::new(),
            default: None,
        }
    }
}

fn resolve_parameter<'a>(
    doc: &'a Document,
    entry: &'a RefOr<Parameter>,
) -> Option<(Option<String>, &'a Parameter)> {
    match entry {
        RefOr::Item(p) => Some((None, p)),
        RefOr::Reference(r) => {
            let mut current = r.reference.as_str();
            let mut seen = BTreeSet::new();
            let comp = doc.components.as_ref()?;
            while seen.insert(current) {
                let key = current.strip_prefix("#/components/parameters/")?;
                if key.is_empty() || key.contains('/') {
                    return None;
                }
                let decoded = unescape(key);
                match comp.parameters.get(&decoded)? {
                    RefOr::Item(p) => return Some((Some(decoded), p)),
                    RefOr::Reference(next) => current = next.reference.as_str(),
                }
            }
            None
        }
    }
}

fn resolve_correlation_id<'a>(
    doc: &'a Document,
    entry: &'a RefOr<CorrelationId>,
) -> Option<&'a CorrelationId> {
    match entry {
        RefOr::Item(c) => Some(c),
        RefOr::Reference(r) => {
            let mut current = r.reference.as_str();
            let mut seen = BTreeSet::new();
            let comp = doc.components.as_ref()?;
            while seen.insert(current) {
                let key = current.strip_prefix("#/components/correlationIds/")?;
                if key.is_empty() || key.contains('/') {
                    return None;
                }
                let decoded = unescape(key);
                match comp.correlation_ids.get(&decoded)? {
                    RefOr::Item(c) => return Some(c),
                    RefOr::Reference(next) => current = next.reference.as_str(),
                }
            }
            None
        }
    }
}

fn combine_summary_description(
    summary: Option<String>,
    description: Option<String>,
) -> Option<String> {
    match (summary, description) {
        (Some(s), Some(d)) if !s.is_empty() && !d.is_empty() => Some(format!("{s}\n\n{d}")),
        (Some(s), _) if !s.is_empty() => Some(s),
        (_, Some(d)) if !d.is_empty() => Some(d),
        _ => None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RawSegment {
    Literal(String),
    Param(String),
}

/// Split an AsyncAPI channel address into literal chunks and `{placeholder}`
/// names, matching `roas_asyncapi::v3_0::server::placeholders`.
fn parse_address_template(input: &str) -> Vec<RawSegment> {
    let mut out = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find('{') {
        let before = &rest[..start];
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            break;
        };
        let name = &after[..end];
        if !name.is_empty() {
            if !before.is_empty() {
                push_literal(&mut out, before);
            }
            out.push(RawSegment::Param(name.to_owned()));
        } else {
            push_literal(&mut out, &rest[..start + 1 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    if !rest.is_empty() {
        push_literal(&mut out, rest);
    }
    out
}

fn push_literal(out: &mut Vec<RawSegment>, text: &str) {
    if let Some(RawSegment::Literal(prev)) = out.last_mut() {
        prev.push_str(text);
    } else {
        out.push(RawSegment::Literal(text.to_owned()));
    }
}

/// Attach planned AsyncAPI envelopes onto the already-lowered and suppressed
/// schema [`Ir`].
pub(crate) fn attach_envelopes(
    ir: &mut Ir,
    plan: &EnvelopePlan,
    uri: &Url,
    diagnostics: &mut Vec<Diagnostic>,
) {
    // 1. Emit ParamEnum types (deduplicated by source_pointer so shared
    //    `components.parameters` emit once).
    let mut param_enum_ids: BTreeMap<String, SchemaId> = BTreeMap::new();
    for channel in &plan.channels {
        let ChannelAddressPlan::Parameterized { params, .. } = &channel.address else {
            continue;
        };
        for param in params {
            if param.enum_values.is_empty() || param_enum_ids.contains_key(&param.source_pointer) {
                continue;
            }
            let id = SchemaId::new(uri.clone(), param.source_pointer.clone());
            let def = TypeDef {
                id: id.clone(),
                suggested_name: param.enum_suggested_name.clone(),
                component: None,
                title: None,
                description: param.description.clone(),
                deprecated: false,
                nullable: false,
                constraints: Constraints::default(),
                extensions: BTreeMap::new(),
                kind: TypeKind::ParamEnum(param.enum_values.clone()),
                has_error: false,
            };
            ir.types.insert(id.clone(), def);
            ir.order.push(id.clone());
            param_enum_ids.insert(param.source_pointer.clone(), id);
        }
    }

    // 2. Emit MessageEnvelope types. Any message whose headers or payload schema
    //    was suppressed is also suppressed so generated code always compiles.
    let mut message_ids: BTreeMap<String, (SchemaId, String)> = BTreeMap::new();
    for msg in &plan.messages {
        let env_id = SchemaId::new(uri.clone(), msg.pointer.clone());
        let headers = match resolve_schema_ref(ir, msg.headers_component.as_deref()) {
            Ok(ty) => ty,
            Err(()) => {
                ir.suppressed.insert(env_id);
                continue;
            }
        };
        let payload = match resolve_schema_ref(ir, msg.payload_component.as_deref()) {
            Ok(ty) => ty,
            Err(()) => {
                ir.suppressed.insert(env_id);
                continue;
            }
        };
        let def = TypeDef {
            id: env_id.clone(),
            suggested_name: dedup_suffix(&msg.base_name, "Message"),
            component: None,
            title: msg.title.clone(),
            description: msg.description.clone(),
            deprecated: msg.deprecated,
            nullable: false,
            constraints: Constraints::default(),
            extensions: BTreeMap::new(),
            kind: TypeKind::MessageEnvelope(MessageEnvelopeDef {
                headers,
                payload,
                message_name: msg.message_name.clone(),
                content_type: msg.content_type.clone(),
                correlation_id_location: msg.correlation_id_location.clone(),
            }),
            has_error: false,
        };
        ir.types.insert(env_id.clone(), def);
        ir.order.push(env_id.clone());
        message_ids.insert(msg.pointer.clone(), (env_id, msg.message_name.clone()));
    }

    // 3. Emit ChannelParams, ChannelMessage, and (for 0-message static channels)
    //    ChannelAddress definitions.
    for channel in &plan.channels {
        if let ChannelAddressPlan::Parameterized {
            template,
            segments,
            params,
        } = &channel.address
        {
            let mut ptr = channel.pointer.clone();
            push_token(&mut ptr, "parameters");
            let params_id = SchemaId::new(uri.clone(), ptr);
            let fields = params
                .iter()
                .map(|p| ChannelParamField {
                    raw_name: p.raw_name.clone(),
                    description: p.description.clone(),
                    enum_ty: param_enum_ids.get(&p.source_pointer).cloned(),
                    default: p.default.clone(),
                })
                .collect();
            let def = TypeDef {
                id: params_id.clone(),
                suggested_name: dedup_suffix(&channel.key, "Params"),
                component: None,
                title: channel.title.clone(),
                description: channel.description.clone(),
                deprecated: false,
                nullable: false,
                constraints: Constraints::default(),
                extensions: BTreeMap::new(),
                kind: TypeKind::ChannelParams(ChannelParamsDef {
                    template: template.clone(),
                    segments: segments.clone(),
                    fields,
                }),
                has_error: false,
            };
            ir.types.insert(params_id.clone(), def);
            ir.order.push(params_id);
        }

        let static_address = match &channel.address {
            ChannelAddressPlan::Static(addr) => Some(addr.clone()),
            ChannelAddressPlan::Unknown | ChannelAddressPlan::Parameterized { .. } => None,
        };

        if !channel.variants.is_empty() {
            let mut variants = Vec::new();
            for variant in &channel.variants {
                let mut variant_ptr = channel.pointer.clone();
                push_token(&mut variant_ptr, "messages");
                push_token(&mut variant_ptr, &variant.key);
                match &variant.target {
                    VariantTarget::ExternalRef(reference) => {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Warning,
                            kind: DiagnosticKind::ExternalReference {
                                reference: reference.clone(),
                            },
                            schema_id: SchemaId::new(uri.clone(), variant_ptr.clone()),
                            pointer: variant_ptr,
                            message: format!(
                                "channel `{}` message `{}` references external `{reference}` and is omitted from the channel enum",
                                channel.key, variant.key
                            ),
                        });
                    }
                    VariantTarget::UnresolvedRef(reference) => {
                        diagnostics.push(Diagnostic {
                            severity: Severity::Warning,
                            kind: DiagnosticKind::UnsupportedReferenceTarget {
                                reference: reference.clone(),
                            },
                            schema_id: SchemaId::new(uri.clone(), variant_ptr.clone()),
                            pointer: variant_ptr,
                            message: format!(
                                "channel `{}` message `{}` references `{reference}`, which could not be resolved locally, and is omitted from the channel enum",
                                channel.key, variant.key
                            ),
                        });
                    }
                    VariantTarget::LocalPointer(ptr) => {
                        let resolved = resolve_message_alias(&plan.message_aliases, ptr);
                        if let Some((env_id, message_name)) = message_ids.get(resolved) {
                            variants.push(ChannelVariantDef {
                                key: variant.key.clone(),
                                message_name: message_name.clone(),
                                suggested_name: vec![variant.key.clone()],
                                ty: env_id.clone(),
                            });
                        } else {
                            diagnostics.push(Diagnostic {
                                severity: Severity::Warning,
                                kind: DiagnosticKind::UnsupportedKeyword {
                                    keyword: "messages".into(),
                                },
                                schema_id: SchemaId::new(uri.clone(), variant_ptr.clone()),
                                pointer: variant_ptr,
                                message: format!(
                                    "channel `{}` message `{}` was not generated and is omitted from the channel enum",
                                    channel.key, variant.key
                                ),
                            });
                        }
                    }
                }
            }

            let channel_id = SchemaId::new(uri.clone(), channel.pointer.clone());
            if variants.is_empty() {
                ir.suppressed.insert(channel_id);
                if let Some(addr) = static_address {
                    let mut addr_ptr = channel.pointer.clone();
                    push_token(&mut addr_ptr, "address");
                    emit_channel_address(ir, uri, channel, addr_ptr, addr);
                }
            } else {
                let def = TypeDef {
                    id: channel_id.clone(),
                    suggested_name: channel_message_name(&channel.key),
                    component: None,
                    title: channel.title.clone(),
                    description: channel.description.clone(),
                    deprecated: false,
                    nullable: false,
                    constraints: Constraints::default(),
                    extensions: BTreeMap::new(),
                    kind: TypeKind::ChannelMessage(ChannelMessageDef {
                        address: static_address,
                        variants,
                    }),
                    has_error: false,
                };
                ir.types.insert(channel_id.clone(), def);
                ir.order.push(channel_id);
            }
        } else if let Some(addr) = static_address {
            emit_channel_address(ir, uri, channel, channel.pointer.clone(), addr);
        }
    }
}

fn emit_channel_address(
    ir: &mut Ir,
    uri: &Url,
    channel: &ChannelPlan,
    pointer: String,
    address: String,
) {
    let id = SchemaId::new(uri.clone(), pointer);
    let def = TypeDef {
        id: id.clone(),
        suggested_name: dedup_suffix(&channel.key, "Address"),
        component: None,
        title: channel.title.clone(),
        description: channel.description.clone(),
        deprecated: false,
        nullable: false,
        constraints: Constraints::default(),
        extensions: BTreeMap::new(),
        kind: TypeKind::ChannelAddress(address),
        has_error: false,
    };
    ir.types.insert(id.clone(), def);
    ir.order.push(id);
}

fn resolve_schema_ref(ir: &Ir, component: Option<&str>) -> Result<Option<TypeRef>, ()> {
    let Some(name) = component else {
        return Ok(None);
    };
    let Some(schema_id) = ir.components.get(name) else {
        return Err(());
    };
    if ir.suppressed.contains(schema_id) {
        return Err(());
    }
    let nullable = ir.types.get(schema_id).is_some_and(|d| d.nullable);
    // Match struct-field polymorphism: if this component is a discriminator
    // parent with a generated union, hold the union instead of the bare parent.
    let target_id = ir
        .types
        .values()
        .find_map(|def| match &def.kind {
            TypeKind::UnionTagged(u)
                if u.parent.as_ref() == Some(schema_id) && !ir.suppressed.contains(&def.id) =>
            {
                Some(def.id.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| schema_id.clone());
    let ty = TypeRef::Named(target_id);
    Ok(Some(if nullable {
        TypeRef::Nullable(Box::new(ty))
    } else {
        ty
    }))
}

fn resolve_message_alias<'a>(aliases: &'a BTreeMap<String, String>, mut ptr: &'a str) -> &'a str {
    let mut seen = BTreeSet::new();
    while seen.insert(ptr) {
        let Some(next) = aliases.get(ptr) else {
            break;
        };
        ptr = next.as_str();
    }
    ptr
}

fn dedup_suffix(base: &str, suffix: &str) -> Vec<String> {
    if base
        .to_ascii_lowercase()
        .ends_with(&suffix.to_ascii_lowercase())
    {
        vec![base.to_owned()]
    } else {
        vec![base.to_owned(), suffix.to_owned()]
    }
}

fn channel_message_name(ch_key: &str) -> Vec<String> {
    let lower = ch_key.to_ascii_lowercase();
    if lower.ends_with("channelmessage")
        || lower.ends_with("channel_message")
        || lower.ends_with("channel-message")
    {
        vec![ch_key.to_owned()]
    } else if lower.ends_with("channel") {
        vec![ch_key.to_owned(), "Message".to_owned()]
    } else {
        vec![
            ch_key.to_owned(),
            "Channel".to_owned(),
            "Message".to_owned(),
        ]
    }
}
