//! Translate a normalized AsyncAPI 3.1 document into the crate's shared
//! [`Front`] representation so lowering, validation checks, Rust/Go backends,
//! templates, and manifest writing work identically to OpenAPI.

use crate::diagnostic::{Diagnostic, DiagnosticKind, SchemaId, Severity, push_token, synthetic};
use crate::front::{
    Additional, Constraints, FloatWidth, Front, FrontSchema, IntWidth, Kind, RefTarget, Slot,
    Translator, catch_all_keywords, finalize_front_schema, names_from_value, unescape,
};
use roas::v3_2::discriminator::Discriminator;
use roas_asyncapi::common::reference::{RefOr, Reference};
use roas_asyncapi::v3_1::{
    Channel, Dependency, Document, Items, Message, MessageTrait, MultiFormatSchema, Schema,
    SchemaOrMultiFormat, SchemaType, SubSchema,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

use super::envelopes::{EnvelopePlan, build_channel_plan, build_message_plan};

/// Result of translating an AsyncAPI document into [`Front`].
pub(crate) struct Translated {
    pub front: Front,
    pub diagnostics: Vec<Diagnostic>,
    /// Schema IDs whose generated type must be suppressed because a nested
    /// `$id` or restricted `$ref` lives at a source pointer that differs from
    /// the normalized v3.1 pointer (e.g. v2.6 moved channels, trait headers,
    /// or unlowered subschemas).
    pub suppressed: Vec<SchemaId>,
    /// Planned pure in-memory message envelopes, channel message enums, and
    /// channel address/parameter helpers (populated when `collect_envelopes` is true).
    pub envelopes: EnvelopePlan,
}

/// AsyncAPI-native / Draft-07 `$schema` dialect URIs that need no
/// `UnsupportedDialect` report.
const NATIVE_DIALECTS: &[&str] = &[
    "http://json-schema.org/draft-07/schema",
    "https://json-schema.org/draft-07/schema",
    "https://www.asyncapi.com/definitions/2.6.0/schema.json",
    "https://www.asyncapi.com/definitions/3.0.0/schema.json",
    "https://www.asyncapi.com/definitions/3.1.0/schema.json",
];

fn is_native_dialect(dialect: &str) -> bool {
    NATIVE_DIALECTS.contains(&dialect.trim_end_matches('#'))
}

/// Extract an RFC 9110 `version` media-type parameter, unquoting `"..."`.
fn media_type_version(format: &str) -> Option<&str> {
    format.split(';').skip(1).find_map(|param| {
        let (k, v) = param.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case("version") {
            return None;
        }
        let v = v.trim();
        Some(
            v.strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(v),
        )
    })
}

/// Whether `schemaFormat` names AsyncAPI's own schema dialect or JSON Schema
/// draft-07, which [`Schema`] parses directly.
fn is_asyncapi_or_draft07_format(format: &str) -> bool {
    let media = format
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        media.as_str(),
        "application/vnd.aai.asyncapi"
            | "application/vnd.aai.asyncapi+json"
            | "application/vnd.aai.asyncapi+yaml"
    ) {
        return matches!(
            media_type_version(format),
            None | Some(
                "2.0.0"
                    | "2.1.0"
                    | "2.2.0"
                    | "2.3.0"
                    | "2.4.0"
                    | "2.5.0"
                    | "2.6.0"
                    | "3.0.0"
                    | "3.1.0"
            )
        );
    }
    if matches!(
        media.as_str(),
        "application/schema+json" | "application/schema+yaml"
    ) {
        return matches!(media_type_version(format), None | Some("draft-07"));
    }
    false
}

/// Whether `schemaFormat` names an OpenAPI 3.0 schema, which we can upconvert
/// via `roas` and feed into the existing OpenAPI [`Translator`].
fn is_openapi_3_0_format(format: &str) -> bool {
    let media = format
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !matches!(
        media.as_str(),
        "application/vnd.oai.openapi"
            | "application/vnd.oai.openapi+json"
            | "application/vnd.oai.openapi+yaml"
    ) {
        return false;
    }
    media_type_version(format).is_some_and(|v| v == "3.0" || v.starts_with("3.0."))
}

pub(crate) struct AsyncApiTranslator<'a> {
    pub uri: &'a Url,
    pub raw: &'a Value,
    pub report_lost: bool,
    pub collect_envelopes: bool,
}

impl AsyncApiTranslator<'_> {
    pub(crate) fn translate(&self, doc: &Document) -> Translated {
        let mut components: BTreeMap<String, Slot> = BTreeMap::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut suppressed: Vec<SchemaId> = Vec::new();
        let mut envelopes = EnvelopePlan::default();
        // Track trait header components already synthesized so multiple
        // messages sharing an unmodified trait reuse one generated type.
        let mut trait_header_names: BTreeMap<String, String> = BTreeMap::new();

        // 1. All `components.schemas` entries keep their exact component names.
        if let Some(comp) = &doc.components {
            for (name, slot) in &comp.schemas {
                let mut pointer = String::from("/components/schemas");
                push_token(&mut pointer, name);
                let translated = self.translate_ref_or_any_schema(
                    slot,
                    pointer,
                    None,
                    &mut diagnostics,
                    &mut suppressed,
                );
                components.insert(name.clone(), translated);
            }
        }

        // 2. Inline payloads & effective headers from `components.messages`.
        if let Some(comp) = &doc.components {
            for (msg_key, entry) in &comp.messages {
                let mut base_pointer = String::from("/components/messages");
                push_token(&mut base_pointer, msg_key);
                match entry {
                    RefOr::Reference(r) => {
                        if self.collect_envelopes
                            && let Some(target) = r.reference.strip_prefix('#')
                            && target.starts_with('/')
                        {
                            envelopes
                                .message_aliases
                                .insert(base_pointer, target.to_owned());
                        }
                    }
                    RefOr::Item(message) => {
                        let (payload_comp, headers_comp) = self.collect_message(
                            doc,
                            message,
                            msg_key,
                            &base_pointer,
                            &mut components,
                            &mut trait_header_names,
                            &mut diagnostics,
                            &mut suppressed,
                        );
                        if self.collect_envelopes {
                            envelopes.messages.push(build_message_plan(
                                doc,
                                message,
                                msg_key,
                                msg_key,
                                base_pointer,
                                payload_comp,
                                headers_comp,
                            ));
                        }
                    }
                }
            }
        }

        // 3. Inline messages on root `channels` and `components.channels`.
        let mut key_counts: BTreeMap<&str, usize> = BTreeMap::new();
        for ch_entry in doc.channels.values() {
            if let RefOr::Item(channel) = ch_entry {
                count_inline_messages(channel, &mut key_counts);
            }
        }
        if let Some(comp) = &doc.components {
            for ch_entry in comp.channels.values() {
                if let RefOr::Item(channel) = ch_entry {
                    count_inline_messages(channel, &mut key_counts);
                }
            }
        }

        for (ch_key, ch_entry) in &doc.channels {
            let RefOr::Item(channel) = ch_entry else {
                continue;
            };
            let mut ch_pointer = String::from("/channels");
            push_token(&mut ch_pointer, ch_key);
            self.collect_channel_messages(
                doc,
                ch_key,
                channel,
                &ch_pointer,
                &key_counts,
                &mut components,
                &mut trait_header_names,
                &mut diagnostics,
                &mut suppressed,
                &mut envelopes,
            );
            if self.collect_envelopes {
                envelopes
                    .channels
                    .push(build_channel_plan(doc, ch_key, channel, ch_pointer));
            }
        }
        if let Some(comp) = &doc.components {
            for (ch_key, ch_entry) in &comp.channels {
                let RefOr::Item(channel) = ch_entry else {
                    continue;
                };
                let mut ch_pointer = String::from("/components/channels");
                push_token(&mut ch_pointer, ch_key);
                self.collect_channel_messages(
                    doc,
                    ch_key,
                    channel,
                    &ch_pointer,
                    &key_counts,
                    &mut components,
                    &mut trait_header_names,
                    &mut diagnostics,
                    &mut suppressed,
                    &mut envelopes,
                );
                if self.collect_envelopes {
                    envelopes
                        .channels
                        .push(build_channel_plan(doc, ch_key, channel, ch_pointer));
                }
            }
        }

        Translated {
            front: Front { components },
            diagnostics,
            suppressed,
            envelopes,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_channel_messages(
        &self,
        doc: &Document,
        ch_key: &str,
        channel: &Channel,
        ch_pointer: &str,
        key_counts: &BTreeMap<&str, usize>,
        components: &mut BTreeMap<String, Slot>,
        trait_header_names: &mut BTreeMap<String, String>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
        envelopes: &mut EnvelopePlan,
    ) {
        for (msg_key, msg_entry) in &channel.messages {
            let mut msg_pointer = ch_pointer.to_owned();
            push_token(&mut msg_pointer, "messages");
            push_token(&mut msg_pointer, msg_key);
            match msg_entry {
                RefOr::Reference(r) => {
                    if self.collect_envelopes
                        && let Some(target) = r.reference.strip_prefix('#')
                        && target.starts_with('/')
                    {
                        envelopes
                            .message_aliases
                            .insert(msg_pointer, target.to_owned());
                    }
                }
                RefOr::Item(message) => {
                    let base_name = if key_counts.get(msg_key.as_str()).copied().unwrap_or(0) > 1
                        || components.contains_key(msg_key)
                    {
                        format!("{ch_key}_{msg_key}")
                    } else {
                        msg_key.clone()
                    };
                    let (payload_comp, headers_comp) = self.collect_message(
                        doc,
                        message,
                        &base_name,
                        &msg_pointer,
                        components,
                        trait_header_names,
                        diagnostics,
                        suppressed,
                    );
                    if self.collect_envelopes {
                        envelopes.messages.push(build_message_plan(
                            doc,
                            message,
                            &base_name,
                            msg_key,
                            msg_pointer,
                            payload_comp,
                            headers_comp,
                        ));
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_message(
        &self,
        doc: &Document,
        message: &Message,
        base_name: &str,
        msg_pointer: &str,
        components: &mut BTreeMap<String, Slot>,
        trait_header_names: &mut BTreeMap<String, String>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> (Option<String>, Option<String>) {
        let payload_component = if let Some(payload) = &message.payload {
            if let Some(comp_name) = local_component_schema_name(payload) {
                Some(comp_name)
            } else {
                let mut pointer = msg_pointer.to_owned();
                push_token(&mut pointer, "payload");
                let name = alloc_component_name(components, base_name, "Payload");
                let slot = self.translate_ref_or_any_schema(
                    payload,
                    pointer,
                    None,
                    diagnostics,
                    suppressed,
                );
                components.insert(name.clone(), slot);
                Some(name)
            }
        } else {
            None
        };

        let headers_component = match self.resolve_effective_headers(doc, message, msg_pointer) {
            EffectiveHeaders::None => None,
            EffectiveHeaders::SingleTrait { trait_key, headers } => {
                if let Some(comp_name) = local_component_schema_name(headers) {
                    Some(comp_name)
                } else if let Some(existing) = trait_header_names.get(&trait_key) {
                    Some(existing.clone())
                } else {
                    let mut pointer = String::from("/components/messageTraits");
                    push_token(&mut pointer, &trait_key);
                    push_token(&mut pointer, "headers");
                    let candidate = if trait_key.ends_with("Headers") {
                        trait_key.clone()
                    } else {
                        format!("{trait_key}Headers")
                    };
                    let name = alloc_component_name(components, &candidate, "Headers");
                    let slot = self.translate_ref_or_any_schema(
                        headers,
                        pointer,
                        None,
                        diagnostics,
                        suppressed,
                    );
                    components.insert(name.clone(), slot);
                    trait_header_names.insert(trait_key, name.clone());
                    Some(name)
                }
            }
            EffectiveHeaders::Direct {
                headers,
                raw_source,
            } => {
                if let Some(comp_name) = local_component_schema_name(headers) {
                    Some(comp_name)
                } else {
                    let mut pointer = msg_pointer.to_owned();
                    push_token(&mut pointer, "headers");
                    let candidate = format!("{base_name}Headers");
                    let name = alloc_component_name(components, &candidate, "Headers");
                    let slot = self.translate_ref_or_any_schema(
                        headers,
                        pointer,
                        raw_source,
                        diagnostics,
                        suppressed,
                    );
                    components.insert(name.clone(), slot);
                    Some(name)
                }
            }
            EffectiveHeaders::Merged { schema, raw_merged } => {
                if let Some(comp_name) = local_component_schema_name(&schema) {
                    Some(comp_name)
                } else {
                    let mut pointer = msg_pointer.to_owned();
                    push_token(&mut pointer, "headers");
                    let candidate = format!("{base_name}Headers");
                    let name = alloc_component_name(components, &candidate, "Headers");
                    let slot = self.translate_ref_or_any_schema(
                        &schema,
                        pointer,
                        Some(&raw_merged),
                        diagnostics,
                        suppressed,
                    );
                    components.insert(name.clone(), slot);
                    Some(name)
                }
            }
        };

        (payload_component, headers_component)
    }

    fn id(&self, pointer: &str) -> SchemaId {
        SchemaId::new(self.uri.clone(), pointer)
    }

    fn leaf(&self, pointer: String, kind: Kind) -> FrontSchema {
        FrontSchema {
            id: self.id(&pointer),
            kind,
            nullable: false,
            title: None,
            description: None,
            default: None,
            deprecated: false,
            read_only: false,
            write_only: false,
            constraints: Constraints::default(),
            unsupported: Vec::new(),
            extensions: BTreeMap::new(),
            dialect: None,
            const_value: None,
            patterns: Vec::new(),
            discriminator: None,
        }
    }

    fn translate_ref_or_any_schema(
        &self,
        slot: &RefOr<SchemaOrMultiFormat>,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        match slot {
            RefOr::Reference(reference) => self.translate_reference(reference, pointer),
            RefOr::Item(any_schema) => self.translate_any_schema(
                any_schema,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
            ),
        }
    }

    fn translate_any_schema(
        &self,
        any_schema: &SchemaOrMultiFormat,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        match any_schema {
            SchemaOrMultiFormat::Bool(true) => {
                Slot::Inline(Box::new(self.leaf(pointer, Kind::Any)))
            }
            SchemaOrMultiFormat::Bool(false) => {
                Slot::Inline(Box::new(self.leaf(pointer, Kind::Never)))
            }
            SchemaOrMultiFormat::Schema(schema) => Slot::Inline(Box::new(self.translate_schema(
                schema,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
            ))),
            SchemaOrMultiFormat::MultiFormat(mf) => {
                self.translate_multi_format(mf, pointer, diagnostics, suppressed)
            }
        }
    }

    fn translate_multi_format(
        &self,
        mf: &MultiFormatSchema,
        pointer: String,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        match mf.schema_format.as_deref() {
            None => {
                self.translate_raw_asyncapi_schema(&mf.schema, pointer, diagnostics, suppressed)
            }
            Some(format) if is_asyncapi_or_draft07_format(format) => {
                self.translate_raw_asyncapi_schema(&mf.schema, pointer, diagnostics, suppressed)
            }
            Some(format) if is_openapi_3_0_format(format) => self.translate_openapi_3_0_schema(
                &mf.schema,
                format,
                pointer,
                diagnostics,
                suppressed,
            ),
            Some(format) => {
                let mut format_ptr = pointer.clone();
                push_token(&mut format_ptr, "schemaFormat");
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    kind: DiagnosticKind::UnsupportedDialect {
                        dialect: format.to_owned(),
                    },
                    schema_id: self.id(&pointer),
                    pointer: format_ptr,
                    message: format!(
                        "`schemaFormat: {format}` is not supported by code generation; only AsyncAPI Schema, JSON Schema draft-07, and OpenAPI 3.0 schemas can be generated"
                    ),
                });
                Slot::Inline(Box::new(self.leaf(pointer, Kind::Any)))
            }
        }
    }

    fn translate_raw_asyncapi_schema(
        &self,
        raw_schema: &Value,
        pointer: String,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        if let Value::Bool(b) = raw_schema {
            return Slot::Inline(Box::new(
                self.leaf(pointer, if *b { Kind::Any } else { Kind::Never }),
            ));
        }
        if let Some(reference) = raw_schema.get("$ref").and_then(Value::as_str) {
            return self.translate_reference(
                &Reference {
                    reference: reference.to_owned(),
                },
                pointer,
            );
        }
        match serde_json::from_value::<Schema>(raw_schema.clone()) {
            Ok(schema) => Slot::Inline(Box::new(self.translate_schema(
                &schema,
                pointer,
                Some(raw_schema),
                diagnostics,
                suppressed,
            ))),
            Err(error) => {
                let mut schema_ptr = pointer.clone();
                push_token(&mut schema_ptr, "schema");
                diagnostics.push(Diagnostic {
                    severity: Severity::Error,
                    kind: DiagnosticKind::UnsupportedDialect {
                        dialect: "invalid AsyncAPI/JSON Schema payload".into(),
                    },
                    schema_id: self.id(&pointer),
                    pointer: schema_ptr,
                    message: format!(
                        "could not parse Multi Format Schema payload as an AsyncAPI Schema Object: {error}"
                    ),
                });
                Slot::Inline(Box::new(self.leaf(pointer, Kind::Any)))
            }
        }
    }

    fn translate_openapi_3_0_schema(
        &self,
        raw_schema: &Value,
        format: &str,
        pointer: String,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        if raw_value_has_restriction(raw_schema) {
            suppressed.push(self.id(&pointer));
        }
        // Populate sibling schemas in the wrapper so `Translator::type_implied`
        // can follow local `#/components/schemas/<Other>` references accurately.
        let mut schemas_map = serde_json::Map::new();
        if let Some(existing) = self
            .raw
            .pointer("/components/schemas")
            .and_then(Value::as_object)
        {
            for (k, v) in existing {
                // Only include plain objects/bools that don't have a MultiFormat
                // wrapper so v3.0 deserialization of the wrapper doesn't fail on
                // unrelated Avro/RAML entries.
                if v.is_object() && v.get("schema").is_none() {
                    schemas_map.insert(k.clone(), v.clone());
                }
            }
        }
        let mut embedded_key = String::from("__roas_embedded");
        while schemas_map.contains_key(&embedded_key) {
            embedded_key.push('_');
        }
        schemas_map.insert(embedded_key.clone(), raw_schema.clone());
        let wrapper = serde_json::json!({
            "openapi": "3.0.3",
            "info": { "title": "embedded", "version": "0" },
            "paths": {},
            "components": {
                "schemas": Value::Object(schemas_map)
            }
        });
        let converted = serde_json::from_value::<roas::v3_0::spec::Spec>(wrapper.clone())
            .map_err(|e| e.to_string())
            .and_then(|v30| roas::v3_1::spec::Spec::try_from(v30).map_err(|e| e.to_string()))
            .and_then(|v31| roas::v3_2::spec::Spec::try_from(v31).map_err(|e| e.to_string()));
        let v32_spec = match converted {
            Ok(spec) => spec,
            Err(error) => {
                // Retry with ONLY the target schema in case a sibling component
                // used draft-07 syntax incompatible with OpenAPI 3.0.
                let minimal = serde_json::json!({
                    "openapi": "3.0.3",
                    "info": { "title": "embedded", "version": "0" },
                    "paths": {},
                    "components": { "schemas": { &embedded_key: raw_schema } }
                });
                match serde_json::from_value::<roas::v3_0::spec::Spec>(minimal)
                    .map_err(|e| e.to_string())
                    .and_then(|v30| {
                        roas::v3_1::spec::Spec::try_from(v30).map_err(|e| e.to_string())
                    })
                    .and_then(|v31| {
                        roas::v3_2::spec::Spec::try_from(v31).map_err(|e| e.to_string())
                    }) {
                    Ok(spec) => spec,
                    Err(_) => {
                        let mut schema_ptr = pointer.clone();
                        push_token(&mut schema_ptr, "schema");
                        diagnostics.push(Diagnostic {
                            severity: Severity::Error,
                            kind: DiagnosticKind::UnsupportedDialect {
                                dialect: format.to_owned(),
                            },
                            schema_id: self.id(&pointer),
                            pointer: schema_ptr,
                            message: format!(
                                "could not parse or normalize `{format}` schema as OpenAPI 3.0: {error}"
                            ),
                        });
                        return Slot::Inline(Box::new(self.leaf(pointer, Kind::Any)));
                    }
                }
            }
        };
        let Some(slot) = v32_spec
            .components
            .as_ref()
            .and_then(|c| c.schemas.as_ref())
            .and_then(|s| s.get(&embedded_key))
        else {
            return Slot::Inline(Box::new(self.leaf(pointer, Kind::Any)));
        };
        match slot {
            roas::common::reference::RefOr::Ref(r) => self.translate_reference(
                &Reference {
                    reference: r.reference.clone(),
                },
                pointer,
            ),
            roas::common::reference::RefOr::Item(schema) => {
                let mut old_prefix = String::from("/components/schemas");
                push_token(&mut old_prefix, &embedded_key);
                let translator = Translator {
                    uri: self.uri,
                    raw: &wrapper,
                    source_pointer: |p| p.to_owned(),
                    legacy_nullable: true,
                    report_lost: self.report_lost,
                    v3_0_source: true,
                };
                let mut front = translator.translate_schema(schema, old_prefix.clone());
                reroot_schema_ids(&mut front, &old_prefix, &pointer);
                Slot::Inline(Box::new(front))
            }
        }
    }

    fn translate_subschema(
        &self,
        sub: &SubSchema,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> Slot {
        match sub {
            SubSchema::Bool(true) => Slot::Inline(Box::new(self.leaf(pointer, Kind::Any))),
            SubSchema::Bool(false) => Slot::Inline(Box::new(self.leaf(pointer, Kind::Never))),
            SubSchema::Schema(entry) => match entry.as_ref() {
                RefOr::Reference(r) => self.translate_reference(r, pointer),
                RefOr::Item(schema) => Slot::Inline(Box::new(self.translate_schema(
                    schema,
                    pointer,
                    raw_override,
                    diagnostics,
                    suppressed,
                ))),
            },
        }
    }

    fn translate_reference(&self, reference: &Reference, pointer: String) -> Slot {
        let target = match reference.reference.strip_prefix("#/components/schemas/") {
            Some(name) if !name.is_empty() && !name.contains('/') => {
                RefTarget::Component(unescape(name))
            }
            _ => RefTarget::Unsupported(reference.reference.clone()),
        };
        Slot::Ref {
            id: self.id(&pointer),
            target,
            siblings: None,
            description: None,
        }
    }

    fn translate_schema(
        &self,
        s: &Schema,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> FrontSchema {
        // Ensure nested `$id` or restricted `$ref` anywhere inside this schema
        // (including moved v2.6 messages, merged/inline trait headers, and
        // unlowered subschemas) suppresses the enclosing type without emitting
        // duplicate diagnostics beyond what `report.rs` already reported.
        if schema_has_restriction(s) {
            suppressed.push(self.id(&pointer));
        }

        let mut front =
            self.translate_schema_kind(s, pointer, raw_override, diagnostics, suppressed);
        finalize_front_schema(&mut front);
        front
    }

    fn translate_schema_kind(
        &self,
        s: &Schema,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> FrontSchema {
        if s.not.is_some() {
            let mut front = self.leaf(pointer, Kind::Not);
            self.apply_common_meta(s, &mut front);
            return front;
        }
        if let Some(branches) = &s.all_of {
            return self.translate_composition(
                s,
                "allOf",
                branches,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
                |b| Kind::AllOf { branches: b },
            );
        }
        if let Some(branches) = &s.any_of {
            return self.translate_composition(
                s,
                "anyOf",
                branches,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
                |b| Kind::AnyOf { branches: b },
            );
        }
        if let Some(branches) = &s.one_of {
            let discriminator = s.discriminator.as_ref().map(|prop| Discriminator {
                property_name: prop.clone(),
                mapping: None,
                default_mapping: None,
                extensions: None,
            });
            return self.translate_composition(
                s,
                "oneOf",
                branches,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
                |b| Kind::OneOf {
                    branches: b,
                    discriminator,
                },
            );
        }

        match &s.schema_type {
            Some(SchemaType::Multiple(types)) => {
                self.translate_multi_type(s, types, pointer, raw_override, diagnostics, suppressed)
            }
            Some(SchemaType::Single(t)) => self.translate_single_type(
                s,
                t.as_str(),
                false,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
            ),
            None => self.translate_typeless(s, pointer, raw_override, diagnostics, suppressed),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_composition(
        &self,
        s: &Schema,
        keyword: &str,
        raw_branches: &[SubSchema],
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
        make_kind: impl FnOnce(Vec<Slot>) -> Kind,
    ) -> FrontSchema {
        let raw_arr = raw_override
            .and_then(Value::as_object)
            .and_then(|o| o.get(keyword))
            .and_then(Value::as_array);
        let branches = raw_branches
            .iter()
            .enumerate()
            .map(|(i, sub)| {
                let mut child = pointer.clone();
                push_token(&mut child, keyword);
                push_token(&mut child, &i.to_string());
                self.translate_subschema(
                    sub,
                    child,
                    raw_arr.and_then(|a| a.get(i)),
                    diagnostics,
                    suppressed,
                )
            })
            .collect();
        let mut front = self.leaf(pointer, make_kind(branches));
        self.apply_common_meta(s, &mut front);
        collect_composition_sibling_keywords(s, keyword, &mut front.unsupported);
        front
    }

    fn translate_multi_type(
        &self,
        s: &Schema,
        types: &[String],
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> FrontSchema {
        let has_null = types.iter().any(|t| t == "null");
        let non_null: Vec<&str> = types
            .iter()
            .map(String::as_str)
            .filter(|t| *t != "null")
            .collect();
        let admits_null = has_null && schema_admits_null(s);

        if non_null.is_empty() {
            let mut front = self.leaf(pointer, if admits_null { Kind::Null } else { Kind::Never });
            self.apply_common_meta(s, &mut front);
            if s.enum_values.is_some() && admits_null {
                front.unsupported.push("enum".to_owned());
            }
            collect_draft07_unsupported(s, &mut front.unsupported);
            return front;
        }
        if non_null.len() == 1 {
            if !member_possible(s, non_null[0]) {
                let mut front =
                    self.leaf(pointer, if admits_null { Kind::Null } else { Kind::Never });
                self.apply_common_meta(s, &mut front);
                front.const_value = None;
                collect_draft07_unsupported(s, &mut front.unsupported);
                return front;
            }
            let mut front = self.translate_single_type(
                s,
                non_null[0],
                false,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
            );
            front.nullable = admits_null;
            return front;
        }

        let mut branches = Vec::new();
        for member in &non_null {
            if !member_possible(s, member) {
                continue;
            }
            let branch_ptr = synthetic(&pointer, member);
            let mut branch = self.translate_single_type(
                s,
                member,
                false,
                branch_ptr,
                raw_override,
                diagnostics,
                suppressed,
            );
            finalize_front_schema(&mut branch);
            branches.push(Slot::Inline(Box::new(branch)));
        }

        let kind = if branches.is_empty() {
            if admits_null { Kind::Null } else { Kind::Never }
        } else {
            Kind::TypeUnion { branches }
        };
        let mut front = self.leaf(pointer, kind);
        front.nullable = admits_null;
        self.apply_common_meta(s, &mut front);
        // Member branches already own any `const` constraint; keeping it on
        // the outer `TypeUnion` would emit a spurious `unenforced("const")`.
        if matches!(front.kind, Kind::TypeUnion { .. }) {
            front.const_value = None;
        }
        front
    }

    fn translate_typeless(
        &self,
        s: &Schema,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> FrontSchema {
        let has_object_keywords = !s.properties.is_empty()
            || !s.required.is_empty()
            || s.additional_properties.is_some()
            || !s.pattern_properties.is_empty()
            || s.property_names.is_some()
            || s.min_properties.is_some()
            || s.max_properties.is_some()
            || s.discriminator.is_some();
        if has_object_keywords {
            let mut front = self.translate_single_type(
                s,
                "object",
                true,
                pointer,
                raw_override,
                diagnostics,
                suppressed,
            );
            collect_typeless_constraint_keywords(s, &mut front.unsupported);
            return front;
        }

        let mut front = self.leaf(pointer, Kind::Any);
        self.apply_common_meta(s, &mut front);
        collect_typeless_constraint_keywords(s, &mut front.unsupported);
        front
    }

    #[allow(clippy::too_many_arguments)]
    fn translate_single_type(
        &self,
        s: &Schema,
        ty: &str,
        typeless: bool,
        pointer: String,
        raw_override: Option<&Value>,
        diagnostics: &mut Vec<Diagnostic>,
        suppressed: &mut Vec<SchemaId>,
    ) -> FrontSchema {
        if !typeless && !member_possible(s, ty) {
            let mut front = self.leaf(pointer, Kind::Never);
            self.apply_common_meta(s, &mut front);
            front.const_value = None;
            collect_draft07_unsupported(s, &mut front.unsupported);
            return front;
        }

        match ty {
            "string" => {
                let enum_values = s.enum_values.as_ref().map(|vals| {
                    vals.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                });
                let mut front = self.leaf(
                    pointer,
                    Kind::String {
                        format: s.format.clone(),
                        enum_values,
                    },
                );
                self.apply_common_meta(s, &mut front);
                front.constraints.min_length = s.min_length;
                front.constraints.max_length = s.max_length;
                front.constraints.pattern = s.pattern.clone();
                if let Some(Value::String(only)) = &front.const_value
                    && let Kind::String { enum_values, .. } = &mut front.kind
                    && enum_values.as_ref().is_none_or(|v| v.contains(only))
                {
                    *enum_values = Some(vec![only.clone()]);
                    front.const_value = None;
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "integer" => {
                let width = s.format.as_deref().and_then(|f| match f {
                    "int32" => Some(IntWidth::Int32),
                    "int64" => Some(IntWidth::Int64),
                    _ => None,
                });
                let mut enum_out_of_range = false;
                let enum_values = s.enum_values.as_ref().and_then(|vals| {
                    let mut ints = Vec::new();
                    for v in vals {
                        if !value_fits_member("integer", v) {
                            continue;
                        }
                        match value_as_i64_exact(v) {
                            Some(n) => ints.push(n),
                            None => enum_out_of_range = true,
                        }
                    }
                    (!enum_out_of_range && !ints.is_empty()).then_some(ints)
                });
                let ptr_for_raw = pointer.clone();
                let mut front = self.leaf(pointer, Kind::Integer { width, enum_values });
                self.apply_common_meta(s, &mut front);
                self.apply_numeric_bounds(s, &ptr_for_raw, raw_override, &mut front.constraints);
                if enum_out_of_range {
                    front.unsupported.push("enum".to_owned());
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "number" => {
                let width = s.format.as_deref().and_then(|f| match f {
                    "float" => Some(FloatWidth::Float),
                    "double" => Some(FloatWidth::Double),
                    _ => None,
                });
                let enum_values = s.enum_values.as_ref().map(|vals| {
                    vals.iter()
                        .filter_map(|v| v.as_number().cloned())
                        .collect::<Vec<_>>()
                });
                let ptr_for_raw = pointer.clone();
                let mut front = self.leaf(pointer, Kind::Number { width, enum_values });
                self.apply_common_meta(s, &mut front);
                self.apply_numeric_bounds(s, &ptr_for_raw, raw_override, &mut front.constraints);
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "boolean" => {
                let mut front = self.leaf(pointer, Kind::Boolean);
                self.apply_common_meta(s, &mut front);
                if s.enum_values.is_some() {
                    front.unsupported.push("enum".to_owned());
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "null" => {
                let mut front = self.leaf(pointer, Kind::Null);
                self.apply_common_meta(s, &mut front);
                if s.enum_values.is_some() {
                    front.unsupported.push("enum".to_owned());
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "array" => {
                let mut tuple_items = false;
                let raw_items = raw_override
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("items"));
                let items = match &s.items {
                    None => None,
                    Some(Items::Single(sub)) => match sub.as_ref() {
                        SubSchema::Bool(true) => None,
                        SubSchema::Bool(false) => {
                            let mut child = pointer.clone();
                            push_token(&mut child, "items");
                            Some(Slot::Inline(Box::new(self.leaf(child, Kind::Never))))
                        }
                        SubSchema::Schema(_) => {
                            let mut child = pointer.clone();
                            push_token(&mut child, "items");
                            Some(self.translate_subschema(
                                sub,
                                child,
                                raw_items,
                                diagnostics,
                                suppressed,
                            ))
                        }
                    },
                    Some(Items::Tuple(_)) => {
                        tuple_items = true;
                        None
                    }
                };
                let mut front = self.leaf(pointer, Kind::Array { items });
                self.apply_common_meta(s, &mut front);
                front.constraints.min_items = s.min_items;
                front.constraints.max_items = s.max_items;
                front.constraints.unique_items = s.unique_items.unwrap_or(false);
                if tuple_items {
                    front.unsupported.push("items".to_owned());
                    if s.additional_items.is_some() {
                        front.unsupported.push("additionalItems".to_owned());
                    }
                }
                if s.enum_values.is_some() {
                    front.unsupported.push("enum".to_owned());
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            "object" => {
                let pointer_text = pointer.clone();
                let raw_props = raw_override
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("properties"))
                    .and_then(Value::as_object);
                let mut properties = BTreeMap::new();
                for (name, sub) in &s.properties {
                    let mut child = pointer.clone();
                    push_token(&mut child, "properties");
                    push_token(&mut child, name);
                    properties.insert(
                        name.clone(),
                        self.translate_subschema(
                            sub,
                            child,
                            raw_props.and_then(|p| p.get(name)),
                            diagnostics,
                            suppressed,
                        ),
                    );
                }
                let raw_additional = raw_override
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("additionalProperties"));
                let additional = match &s.additional_properties {
                    None | Some(SubSchema::Bool(true)) => Additional::Any,
                    Some(SubSchema::Bool(false)) => Additional::Denied,
                    Some(sub @ SubSchema::Schema(_)) => {
                        let mut child = pointer.clone();
                        push_token(&mut child, "additionalProperties");
                        Additional::Schema(self.translate_subschema(
                            sub,
                            child,
                            raw_additional,
                            diagnostics,
                            suppressed,
                        ))
                    }
                };
                let mut front = self.leaf(
                    pointer,
                    Kind::Object {
                        properties,
                        required: s.required.clone(),
                        additional,
                        typeless,
                    },
                );
                self.apply_common_meta(s, &mut front);
                front.constraints.min_properties = s.min_properties;
                front.constraints.max_properties = s.max_properties;
                front.constraints.property_names = s.property_names.is_some();
                if let Some(prop_names) = &s.property_names {
                    let value = serde_json::to_value(prop_names).unwrap_or(Value::Null);
                    front.constraints.names = names_from_value(&value);
                }
                front.constraints.pattern_properties =
                    s.pattern_properties.keys().cloned().collect();
                let raw_patterns = raw_override
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("patternProperties"))
                    .and_then(Value::as_object);
                for (source, sub) in &s.pattern_properties {
                    let mut child = pointer_text.clone();
                    push_token(&mut child, "patternProperties");
                    push_token(&mut child, source);
                    front.patterns.push((
                        source.clone(),
                        self.translate_subschema(
                            sub,
                            child,
                            raw_patterns.and_then(|p| p.get(source)),
                            diagnostics,
                            suppressed,
                        ),
                    ));
                }
                front.discriminator = s.discriminator.as_ref().map(|prop| Discriminator {
                    property_name: prop.clone(),
                    mapping: None,
                    default_mapping: None,
                    extensions: None,
                });
                if s.enum_values.is_some() && !typeless {
                    front.unsupported.push("enum".to_owned());
                }
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
            _ => {
                let mut front = self.leaf(pointer, Kind::Any);
                self.apply_common_meta(s, &mut front);
                collect_draft07_unsupported(s, &mut front.unsupported);
                front
            }
        }
    }

    fn apply_common_meta(&self, s: &Schema, front: &mut FrontSchema) {
        front.title = s.title.clone();
        front.description = s.description.clone();
        front.default = s.default.clone();
        front.deprecated = s.deprecated.unwrap_or(false);
        front.read_only = s.read_only.unwrap_or(false);
        front.write_only = s.write_only.unwrap_or(false);
        front.const_value = s.const_value.clone();
        if let Some(dialect) = &s.dialect
            && !is_native_dialect(dialect)
        {
            front.dialect = Some(dialect.clone());
        }
        let extra = catch_all_keywords(&s.extensions, &mut front.extensions);
        for key in extra {
            if !front.unsupported.contains(&key) {
                front.unsupported.push(key);
            }
        }
    }

    fn apply_numeric_bounds(
        &self,
        s: &Schema,
        pointer: &str,
        raw_override: Option<&Value>,
        constraints: &mut Constraints,
    ) {
        constraints.minimum = self.exact_or_f64(pointer, raw_override, "minimum", s.minimum);
        constraints.maximum = self.exact_or_f64(pointer, raw_override, "maximum", s.maximum);
        constraints.exclusive_minimum = self.exact_or_f64(
            pointer,
            raw_override,
            "exclusiveMinimum",
            s.exclusive_minimum,
        );
        constraints.exclusive_maximum = self.exact_or_f64(
            pointer,
            raw_override,
            "exclusiveMaximum",
            s.exclusive_maximum,
        );
        constraints.multiple_of =
            self.exact_or_f64(pointer, raw_override, "multipleOf", s.multiple_of);
    }

    /// Prefer the exact `serde_json::Number` from `raw_override` or `self.raw`
    /// (preserving arbitrary-precision JSON literals under `exact-numbers`)
    /// and fall back to converting `f64` when the schema moved during v2.6
    /// upconversion.
    fn exact_or_f64(
        &self,
        pointer: &str,
        raw_override: Option<&Value>,
        keyword: &str,
        fallback: Option<f64>,
    ) -> Option<serde_json::Number> {
        let value = fallback?;
        if let Some(number) = raw_override
            .and_then(Value::as_object)
            .and_then(|obj| obj.get(keyword))
            .and_then(Value::as_number)
        {
            return Some(number.clone());
        }
        let source = crate::diagnostic::source_of(pointer);
        if let Some(number) = self
            .raw
            .pointer(&source)
            .and_then(Value::as_object)
            .and_then(|obj| obj.get(keyword))
            .and_then(Value::as_number)
        {
            return Some(number.clone());
        }
        serde_json::Number::from_f64(value)
    }

    /// Resolve a message's effective `headers` after applying `message.traits`
    /// in declaration order (RFC 7396 JSON Merge Patch, message overriding
    /// traits).
    fn resolve_effective_headers<'a>(
        &'a self,
        doc: &'a Document,
        message: &'a Message,
        msg_pointer: &str,
    ) -> EffectiveHeaders<'a> {
        let mut trait_headers: Vec<(
            Option<String>,
            Option<&'a Value>,
            &'a RefOr<SchemaOrMultiFormat>,
        )> = Vec::new();
        for (idx, trait_entry) in message.traits.iter().enumerate() {
            if let Some((trait_key, resolved)) = resolve_message_trait(doc, trait_entry)
                && let Some(headers) = &resolved.headers
            {
                let raw_hdr = match &trait_key {
                    Some(key) => {
                        let mut ptr = String::from("/components/messageTraits");
                        push_token(&mut ptr, key);
                        push_token(&mut ptr, "headers");
                        self.raw.pointer(&ptr)
                    }
                    None => {
                        let mut ptr = msg_pointer.to_owned();
                        push_token(&mut ptr, "traits");
                        push_token(&mut ptr, &idx.to_string());
                        push_token(&mut ptr, "headers");
                        self.raw.pointer(&ptr)
                    }
                };
                trait_headers.push((trait_key, raw_hdr, headers));
            }
        }

        match (trait_headers.len(), &message.headers) {
            (0, None) => EffectiveHeaders::None,
            (0, Some(direct)) => EffectiveHeaders::Direct {
                headers: direct,
                raw_source: None,
            },
            (1, None) => {
                let (trait_key, raw_hdr, headers) = &trait_headers[0];
                if let Some(key) = trait_key {
                    EffectiveHeaders::SingleTrait {
                        trait_key: key.clone(),
                        headers,
                    }
                } else {
                    EffectiveHeaders::Direct {
                        headers,
                        raw_source: *raw_hdr,
                    }
                }
            }
            _ => {
                // If the overriding `message.headers` is a bare `$ref`, it
                // replaces trait headers wholesale.
                if let Some(direct @ RefOr::Reference(_)) = &message.headers {
                    return EffectiveHeaders::Direct {
                        headers: direct,
                        raw_source: None,
                    };
                }
                let mut merged: Option<Value> = None;
                for (_, raw_hdr, headers) in &trait_headers {
                    let val = self.resolve_header_value_for_merge(doc, headers, *raw_hdr);
                    if let Some(val) = val {
                        merged = Some(match merged {
                            None => val,
                            Some(mut base) => {
                                if val.get("$ref").is_some() {
                                    // A `$ref` layer replaces an inline base rather
                                    // than merging into a hybrid `$ref` + siblings object.
                                    val
                                } else {
                                    rfc7396_merge_patch(&mut base, val);
                                    base
                                }
                            }
                        });
                    }
                }
                if let Some(direct) = &message.headers {
                    let mut ptr = msg_pointer.to_owned();
                    push_token(&mut ptr, "headers");
                    let raw_msg = self.raw.pointer(&ptr);
                    if let Some(val) = self.resolve_header_value_for_merge(doc, direct, raw_msg) {
                        merged = Some(match merged {
                            None => val,
                            Some(mut base) => {
                                if base.get("$ref").is_some() {
                                    // Unresolved/external `$ref` base cannot merge inline
                                    // properties; keep the overriding inline message headers.
                                    val
                                } else {
                                    rfc7396_merge_patch(&mut base, val);
                                    base
                                }
                            }
                        });
                    }
                }
                match merged.and_then(|v| {
                    serde_json::from_value::<RefOr<SchemaOrMultiFormat>>(v.clone())
                        .ok()
                        .map(|schema| (schema, v))
                }) {
                    Some((schema, raw_merged)) => EffectiveHeaders::Merged { schema, raw_merged },
                    None => message
                        .headers
                        .as_ref()
                        .map_or(EffectiveHeaders::None, |headers| EffectiveHeaders::Direct {
                            headers,
                            raw_source: None,
                        }),
                }
            }
        }
    }

    /// Convert a trait or message `headers` slot to `serde_json::Value` for
    /// RFC 7396 merging, expanding a local `#/components/schemas/<name>` `$ref`
    /// into its underlying schema JSON so inline overrides merge cleanly
    /// instead of being shadowed by `"$ref"`.
    fn resolve_header_value_for_merge(
        &self,
        doc: &Document,
        headers: &RefOr<SchemaOrMultiFormat>,
        raw_hint: Option<&Value>,
    ) -> Option<Value> {
        if let RefOr::Reference(r) = headers {
            let mut current = r.reference.as_str();
            let mut seen = BTreeSet::new();
            while seen.insert(current) {
                let Some(key) = current
                    .strip_prefix("#/components/schemas/")
                    .filter(|k| !k.is_empty() && !k.contains('/'))
                else {
                    return serde_json::to_value(headers).ok();
                };
                let decoded = unescape(key);
                let Some(target) = doc
                    .components
                    .as_ref()
                    .and_then(|c| c.schemas.get(&decoded))
                else {
                    return serde_json::to_value(headers).ok();
                };
                match target {
                    RefOr::Reference(next) => current = next.reference.as_str(),
                    RefOr::Item(_) => {
                        let mut ptr = String::from("/components/schemas");
                        push_token(&mut ptr, &decoded);
                        if let Some(raw_target) = self.raw.pointer(&ptr) {
                            return Some(raw_target.clone());
                        }
                        return serde_json::to_value(target).ok();
                    }
                }
            }
            return serde_json::to_value(headers).ok();
        }
        if let Some(raw) = raw_hint {
            return Some(raw.clone());
        }
        serde_json::to_value(headers).ok()
    }
}

/// Detect whether `s` (or any nested subschema, including unlowered ones like
/// `propertyNames`, `dependencies`, `if`/`then`/`else`, `contains`, tuple
/// `items`, `additionalItems`, `not`) contains a `$id` or an external/anchor
/// `$ref`.
fn schema_has_restriction(s: &Schema) -> bool {
    if s.id.is_some() {
        return true;
    }
    let sub_has = |sub: &SubSchema| match sub {
        SubSchema::Bool(_) => false,
        SubSchema::Schema(entry) => match entry.as_ref() {
            RefOr::Reference(r) => !(r.reference.starts_with("#/") || r.reference == "#"),
            RefOr::Item(inner) => schema_has_restriction(inner),
        },
    };
    if s.properties.values().any(sub_has)
        || s.pattern_properties.values().any(sub_has)
        || s.definitions.values().any(sub_has)
        || s.additional_properties.as_ref().is_some_and(sub_has)
        || s.property_names.as_deref().is_some_and(sub_has)
        || s.additional_items.as_deref().is_some_and(sub_has)
        || s.contains.as_deref().is_some_and(sub_has)
        || s.not.as_deref().is_some_and(sub_has)
        || s.if_schema.as_deref().is_some_and(sub_has)
        || s.then_schema.as_deref().is_some_and(sub_has)
        || s.else_schema.as_deref().is_some_and(sub_has)
        || s.all_of.as_ref().is_some_and(|v| v.iter().any(sub_has))
        || s.any_of.as_ref().is_some_and(|v| v.iter().any(sub_has))
        || s.one_of.as_ref().is_some_and(|v| v.iter().any(sub_has))
    {
        return true;
    }
    if let Some(items) = &s.items {
        match items {
            Items::Single(sub) => {
                if sub_has(sub) {
                    return true;
                }
            }
            Items::Tuple(subs) => {
                if subs.iter().any(sub_has) {
                    return true;
                }
            }
        }
    }
    s.dependencies.values().any(|dep| match dep {
        Dependency::Required(_) => false,
        Dependency::Schema(sub) => sub_has(sub),
    })
}

fn raw_value_has_restriction(value: &Value) -> bool {
    match value {
        Value::Object(obj) => {
            if obj.get("$id").and_then(Value::as_str).is_some() {
                return true;
            }
            if let Some(r) = obj.get("$ref").and_then(Value::as_str)
                && !(r.starts_with("#/") || r == "#")
            {
                return true;
            }
            obj.iter().any(|(k, v)| {
                !k.starts_with("x-")
                    && !matches!(
                        k.as_str(),
                        "example" | "examples" | "default" | "const" | "enum"
                    )
                    && raw_value_has_restriction(v)
            })
        }
        Value::Array(items) => items.iter().any(raw_value_has_restriction),
        _ => false,
    }
}

fn value_as_i64_exact(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    let f = v.as_f64()?;
    if f.is_finite() && f.fract() == 0.0 && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0
    {
        let i = f as i64;
        if (i as f64) == f {
            return Some(i);
        }
    }
    None
}

fn collect_draft07_unsupported(s: &Schema, out: &mut Vec<String>) {
    let candidates = [
        (!s.dependencies.is_empty(), "dependencies"),
        (s.contains.is_some(), "contains"),
        (s.if_schema.is_some(), "if"),
        (s.then_schema.is_some(), "then"),
        (s.else_schema.is_some(), "else"),
    ];
    for (present, key) in candidates {
        if present && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    }
}

fn collect_composition_sibling_keywords(s: &Schema, own: &str, out: &mut Vec<String>) {
    let candidates = [
        (own != "allOf" && s.all_of.is_some(), "allOf"),
        (own != "anyOf" && s.any_of.is_some(), "anyOf"),
        (own != "oneOf" && s.one_of.is_some(), "oneOf"),
        (s.not.is_some(), "not"),
        (s.schema_type.is_some(), "type"),
        (!s.properties.is_empty(), "properties"),
        (!s.required.is_empty(), "required"),
        (s.additional_properties.is_some(), "additionalProperties"),
        (!s.pattern_properties.is_empty(), "patternProperties"),
        (s.property_names.is_some(), "propertyNames"),
        (s.min_properties.is_some(), "minProperties"),
        (s.max_properties.is_some(), "maxProperties"),
        (s.items.is_some(), "items"),
        (
            matches!(s.items, Some(Items::Tuple(_))) && s.additional_items.is_some(),
            "additionalItems",
        ),
        (s.min_items.is_some(), "minItems"),
        (s.max_items.is_some(), "maxItems"),
        (s.unique_items.is_some(), "uniqueItems"),
        (s.min_length.is_some(), "minLength"),
        (s.max_length.is_some(), "maxLength"),
        (s.pattern.is_some(), "pattern"),
        (s.minimum.is_some(), "minimum"),
        (s.maximum.is_some(), "maximum"),
        (s.exclusive_minimum.is_some(), "exclusiveMinimum"),
        (s.exclusive_maximum.is_some(), "exclusiveMaximum"),
        (s.multiple_of.is_some(), "multipleOf"),
        (s.enum_values.is_some(), "enum"),
        (own != "oneOf" && s.discriminator.is_some(), "discriminator"),
    ];
    for (present, key) in candidates {
        if present && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    }
    collect_draft07_unsupported(s, out);
}

fn collect_typeless_constraint_keywords(s: &Schema, out: &mut Vec<String>) {
    let candidates = [
        (s.enum_values.is_some(), "enum"),
        (s.items.is_some(), "items"),
        (
            matches!(s.items, Some(Items::Tuple(_))) && s.additional_items.is_some(),
            "additionalItems",
        ),
        (s.min_items.is_some(), "minItems"),
        (s.max_items.is_some(), "maxItems"),
        (s.unique_items.is_some(), "uniqueItems"),
        (s.min_length.is_some(), "minLength"),
        (s.max_length.is_some(), "maxLength"),
        (s.pattern.is_some(), "pattern"),
        (s.minimum.is_some(), "minimum"),
        (s.maximum.is_some(), "maximum"),
        (s.exclusive_minimum.is_some(), "exclusiveMinimum"),
        (s.exclusive_maximum.is_some(), "exclusiveMaximum"),
        (s.multiple_of.is_some(), "multipleOf"),
    ];
    for (present, key) in candidates {
        if present && !out.iter().any(|k| k == key) {
            out.push(key.to_owned());
        }
    }
    collect_draft07_unsupported(s, out);
}

fn schema_admits_null(s: &Schema) -> bool {
    let enum_ok = s
        .enum_values
        .as_ref()
        .is_none_or(|vals| vals.iter().any(Value::is_null));
    let const_ok = s.const_value.as_ref().is_none_or(Value::is_null);
    enum_ok && const_ok
}

fn value_fits_member(member: &str, value: &Value) -> bool {
    match member {
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        "object" => value.is_object(),
        "array" => value.is_array(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn member_possible(s: &Schema, member: &str) -> bool {
    let enum_ok = s
        .enum_values
        .as_ref()
        .is_none_or(|vals| vals.iter().any(|v| value_fits_member(member, v)));
    let const_ok = s
        .const_value
        .as_ref()
        .is_none_or(|v| value_fits_member(member, v));
    enum_ok && const_ok
}

fn count_inline_messages<'a>(channel: &'a Channel, counts: &mut BTreeMap<&'a str, usize>) {
    for (msg_key, msg_entry) in &channel.messages {
        if matches!(msg_entry, RefOr::Item(_)) {
            *counts.entry(msg_key.as_str()).or_insert(0) += 1;
        }
    }
}

fn local_component_schema_name(slot: &RefOr<SchemaOrMultiFormat>) -> Option<String> {
    let RefOr::Reference(r) = slot else {
        return None;
    };
    let name = r.reference.strip_prefix("#/components/schemas/")?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(unescape(name))
}

fn alloc_component_name(
    components: &BTreeMap<String, Slot>,
    preferred: &str,
    suffix: &str,
) -> String {
    if !components.contains_key(preferred) {
        return preferred.to_owned();
    }
    let base = if preferred.ends_with(suffix) {
        preferred.to_owned()
    } else {
        let suffixed = format!("{preferred}{suffix}");
        if !components.contains_key(&suffixed) {
            return suffixed;
        }
        suffixed
    };
    let mut i = 2usize;
    loop {
        let candidate = format!("{base}_{i}");
        if !components.contains_key(&candidate) {
            return candidate;
        }
        i += 1;
    }
}

enum EffectiveHeaders<'a> {
    None,
    /// Unmodified `headers` inherited from a single named component
    /// `MessageTrait` — synthesized once and shared across messages.
    SingleTrait {
        trait_key: String,
        headers: &'a RefOr<SchemaOrMultiFormat>,
    },
    /// Message declares its own `headers` (or inherits from one inline trait)
    /// with no merge required.
    Direct {
        headers: &'a RefOr<SchemaOrMultiFormat>,
        raw_source: Option<&'a Value>,
    },
    /// Trait `headers` merged via RFC 7396 JSON Merge Patch with later traits
    /// and/or the message's own `headers`.
    Merged {
        schema: RefOr<SchemaOrMultiFormat>,
        raw_merged: Value,
    },
}

pub(super) fn resolve_message_trait<'a>(
    doc: &'a Document,
    entry: &'a RefOr<MessageTrait>,
) -> Option<(Option<String>, &'a MessageTrait)> {
    match entry {
        RefOr::Item(mt) => Some((None, mt)),
        RefOr::Reference(r) => {
            let mut current = r.reference.as_str();
            let mut seen = BTreeSet::new();
            let comp = doc.components.as_ref()?;
            while seen.insert(current) {
                let key = current.strip_prefix("#/components/messageTraits/")?;
                if key.is_empty() || key.contains('/') {
                    return None;
                }
                let decoded = unescape(key);
                match comp.message_traits.get(&decoded)? {
                    RefOr::Item(mt) => return Some((Some(decoded), mt)),
                    RefOr::Reference(next) => current = next.reference.as_str(),
                }
            }
            None
        }
    }
}

/// RFC 7396 JSON Merge Patch (`target` mutated in place by `patch`).
fn rfc7396_merge_patch(target: &mut Value, patch: Value) {
    match patch {
        Value::Object(patch_map) => {
            if !target.is_object() {
                *target = Value::Object(serde_json::Map::new());
            }
            let target_map = target.as_object_mut().expect("object above");
            for (k, v) in patch_map {
                if v.is_null() {
                    target_map.remove(&k);
                } else if let Some(existing) = target_map.get_mut(&k) {
                    rfc7396_merge_patch(existing, v);
                } else {
                    let mut fresh = Value::Null;
                    rfc7396_merge_patch(&mut fresh, v);
                    target_map.insert(k, fresh);
                }
            }
        }
        other => *target = other,
    }
}

/// Rewrite all `SchemaId.pointer` prefixes inside a `FrontSchema` translated
/// from an embedded OpenAPI 3.0 wrapper back to its real AsyncAPI pointer.
fn reroot_schema_ids(schema: &mut FrontSchema, old_prefix: &str, new_prefix: &str) {
    if let Some(rest) = schema.id.pointer.strip_prefix(old_prefix) {
        schema.id.pointer = format!("{new_prefix}{rest}");
    }
    match &mut schema.kind {
        Kind::Array { items: Some(slot) } => reroot_slot_ids(slot, old_prefix, new_prefix),
        Kind::Object {
            properties,
            additional,
            ..
        } => {
            for slot in properties.values_mut() {
                reroot_slot_ids(slot, old_prefix, new_prefix);
            }
            if let Additional::Schema(slot) = additional {
                reroot_slot_ids(slot, old_prefix, new_prefix);
            }
        }
        Kind::AllOf { branches }
        | Kind::AnyOf { branches }
        | Kind::OneOf { branches, .. }
        | Kind::TypeUnion { branches } => {
            for slot in branches {
                reroot_slot_ids(slot, old_prefix, new_prefix);
            }
        }
        _ => {}
    }
    for (_, slot) in &mut schema.patterns {
        reroot_slot_ids(slot, old_prefix, new_prefix);
    }
}

fn reroot_slot_ids(slot: &mut Slot, old_prefix: &str, new_prefix: &str) {
    match slot {
        Slot::Inline(schema) => reroot_schema_ids(schema, old_prefix, new_prefix),
        Slot::Ref { id, siblings, .. } => {
            if let Some(rest) = id.pointer.strip_prefix(old_prefix) {
                id.pointer = format!("{new_prefix}{rest}");
            }
            if let Some(sib) = siblings {
                reroot_schema_ids(sib, old_prefix, new_prefix);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn alloc_component_name_avoids_double_suffix_on_repeated_collisions() {
        let dummy = || {
            Slot::Inline(Box::new(FrontSchema {
                id: SchemaId::new(Url::parse("file:///a.json").unwrap(), "/x"),
                kind: Kind::Any,
                nullable: false,
                title: None,
                description: None,
                default: None,
                deprecated: false,
                read_only: false,
                write_only: false,
                constraints: Constraints::default(),
                unsupported: Vec::new(),
                extensions: BTreeMap::new(),
                dialect: None,
                const_value: None,
                patterns: Vec::new(),
                discriminator: None,
            }))
        };
        let mut map = BTreeMap::new();
        map.insert("CommonHeaders".into(), dummy());
        let second = alloc_component_name(&map, "CommonHeaders", "Headers");
        assert_eq!(second, "CommonHeaders_2");
        map.insert(second, dummy());
        let third = alloc_component_name(&map, "CommonHeaders", "Headers");
        assert_eq!(third, "CommonHeaders_3");
    }

    #[test]
    fn rfc7396_merge_patch_handles_null_deletion_and_non_object_targets() {
        let mut target = json!({ "a": 1, "b": { "c": 2, "d": 3 } });
        rfc7396_merge_patch(
            &mut target,
            json!({ "a": null, "b": { "d": null, "e": 4 } }),
        );
        assert_eq!(target, json!({ "b": { "c": 2, "e": 4 } }));

        let mut scalar = json!("old");
        rfc7396_merge_patch(&mut scalar, json!({ "x": 1 }));
        assert_eq!(scalar, json!({ "x": 1 }));

        rfc7396_merge_patch(&mut scalar, json!(42));
        assert_eq!(scalar, json!(42));
    }
}
