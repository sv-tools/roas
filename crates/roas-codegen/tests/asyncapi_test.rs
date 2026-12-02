use roas_codegen::asyncapi::{
    AsyncApiDocument, AsyncApiSourceError, AsyncApiVersion, generate, generation_options, render,
    template_context, validate,
};
use roas_codegen::{ConfigFile, DiagnosticKind, Fidelity, Input, Severity, Target};
use serde_json::json;
use url::Url;

fn uri() -> Url {
    Url::parse("file:///asyncapi.json").unwrap()
}

fn parse_and_validate(
    value: serde_json::Value,
) -> roas_codegen::asyncapi::ValidatedAsyncApiDocument {
    let bytes = serde_json::to_vec(&value).unwrap();
    let doc = AsyncApiDocument::parse(Input::Json(bytes), uri()).expect("parse asyncapi");
    validate(doc, generation_options()).expect("validate asyncapi")
}

fn rust_config(validation: bool) -> roas_codegen::Config {
    let mut cfg = ConfigFile::default();
    cfg.target = Some(Target::Rust);
    cfg.validation = Some(validation);
    cfg.build().unwrap()
}

fn go_config(validation: bool) -> roas_codegen::Config {
    let mut cfg = ConfigFile::default();
    cfg.target = Some(Target::Go);
    cfg.validation = Some(validation);
    cfg.build().unwrap()
}

#[test]
fn parses_and_generates_rust_and_go_from_asyncapi_3_1() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Streetlights", "version": "1.0.0" },
        "channels": {
            "lightMeasured": {
                "address": "smartylighting/streetlights/{streetlightId}/lighting/measured",
                "parameters": { "streetlightId": {} },
                "messages": {
                    "lightMeasured": {
                        "$ref": "#/components/messages/LightMeasured"
                    },
                    "inlineAlert": {
                        "payload": {
                            "type": "object",
                            "required": ["level", "reading"],
                            "properties": {
                                "level": { "type": "string", "enum": ["warn", "critical"] },
                                "reading": { "$ref": "#/components/schemas/Measurement" }
                            }
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "Measurement": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "required": ["lumens"],
                    "properties": {
                        "lumens": { "type": "integer", "format": "int32", "minimum": 0 },
                        "sentAt": { "type": ["string", "null"], "format": "date-time" }
                    }
                }
            },
            "messages": {
                "LightMeasured": {
                    "payload": { "$ref": "#/components/schemas/Measurement" },
                    "headers": {
                        "type": "object",
                        "required": ["correlationId"],
                        "properties": {
                            "correlationId": { "type": "string", "minLength": 1 }
                        }
                    }
                }
            }
        }
    }));
    assert_eq!(doc.version(), AsyncApiVersion::V3_1);

    let rust = generate(&doc, &rust_config(true)).unwrap();
    assert!(!rust.has_errors(), "diagnostics: {:?}", rust.diagnostics);
    assert_eq!(rust.files.len(), 1);
    let code = &rust.files[0].contents;
    assert!(code.contains("pub struct Measurement"), "{code}");
    assert!(code.contains("pub struct LightMeasuredHeaders"), "{code}");
    assert!(code.contains("pub struct InlineAlert"), "{code}");
    // Bare `$ref` to `#/components/schemas/Measurement` must not create a duplicate `LightMeasured` struct.
    assert!(!code.contains("pub struct LightMeasured {"), "{code}");
    assert!(code.contains("impl Validate for Measurement"), "{code}");

    let go = generate(&doc, &go_config(true)).unwrap();
    assert!(!go.has_errors(), "diagnostics: {:?}", go.diagnostics);
    assert_eq!(go.files.len(), 1);
    let gocode = &go.files[0].contents;
    assert!(gocode.contains("type Measurement struct"), "{gocode}");
    assert!(
        gocode.contains("type LightMeasuredHeaders struct"),
        "{gocode}"
    );
    assert!(gocode.contains("type InlineAlert struct"), "{gocode}");
}

#[test]
fn normalizes_asyncapi_3_0_and_2_6_to_3_1() {
    let v30_yaml = r#"
asyncapi: "3.0.0"
info:
  title: Orders
  version: "1.0.0"
components:
  schemas:
    Order:
      type: object
      required: [id]
      properties:
        id:
          type: string
"#;
    let doc30 = AsyncApiDocument::parse(
        Input::Yaml(v30_yaml.as_bytes().to_vec()),
        Url::parse("file:///orders.yaml").unwrap(),
    )
    .unwrap();
    assert_eq!(doc30.version(), AsyncApiVersion::V3_0);
    assert_eq!(doc30.fidelity(), Fidelity::F64);
    let validated30 = validate(doc30, generation_options()).unwrap();
    let gen30 = generate(&validated30, &rust_config(false)).unwrap();
    assert!(!gen30.has_errors(), "{:?}", gen30.diagnostics);
    assert!(gen30.files[0].contents.contains("pub struct Order"));

    let v26 = json!({
        "asyncapi": "2.6.0",
        "info": { "title": "Legacy Events", "version": "1.0.0" },
        "channels": {
            "user/signedup": {
                "subscribe": {
                    "message": {
                        "name": "UserSignedUp",
                        "payload": {
                            "type": "object",
                            "required": ["email"],
                            "properties": {
                                "email": { "type": "string", "format": "email" },
                                "profile": { "$ref": "#/components/schemas/Profile" }
                            }
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "Profile": {
                    "type": "object",
                    "required": ["handle"],
                    "properties": {
                        "handle": { "type": "string" }
                    }
                }
            }
        }
    });
    let doc26 = parse_and_validate(v26);
    assert_eq!(doc26.version(), AsyncApiVersion::V2_6);
    let gen26 = generate(&doc26, &rust_config(false)).unwrap();
    assert!(!gen26.has_errors(), "{:?}", gen26.diagnostics);
    let code = &gen26.files[0].contents;
    assert!(code.contains("pub struct Profile"), "{code}");
    assert!(code.contains("pub struct UserSignedUp"), "{code}");
}

#[test]
fn applies_message_traits_shared_and_merged_headers() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Traits", "version": "1.0.0" },
        "components": {
            "messageTraits": {
                "CommonHeaders": {
                    "headers": {
                        "type": "object",
                        "required": ["traceId"],
                        "properties": {
                            "traceId": { "type": "string" }
                        }
                    }
                },
                "TenantHeaders": {
                    "headers": {
                        "type": "object",
                        "properties": {
                            "tenantId": { "type": "string" }
                        }
                    }
                }
            },
            "messages": {
                "First": {
                    "traits": [{ "$ref": "#/components/messageTraits/CommonHeaders" }],
                    "payload": { "type": "object", "properties": { "a": { "type": "string" } } }
                },
                "Second": {
                    "traits": [{ "$ref": "#/components/messageTraits/CommonHeaders" }],
                    "payload": { "type": "object", "properties": { "b": { "type": "string" } } }
                },
                "Customized": {
                    "traits": [
                        { "$ref": "#/components/messageTraits/CommonHeaders" },
                        { "$ref": "#/components/messageTraits/TenantHeaders" }
                    ],
                    "headers": {
                        "type": "object",
                        "properties": {
                            "requestId": { "type": "string" }
                        }
                    },
                    "payload": { "type": "object", "properties": { "c": { "type": "string" } } }
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(!output.has_errors(), "{:?}", output.diagnostics);
    let code = &output.files[0].contents;
    // Both `First` and `Second` inherit `CommonHeaders` unmodified -> emitted once.
    assert!(code.contains("pub struct CommonHeaders"), "{code}");
    assert!(!code.contains("pub struct FirstHeaders"), "{code}");
    assert!(!code.contains("pub struct SecondHeaders"), "{code}");
    // `Customized` merges both traits + its own headers via RFC 7396.
    assert!(code.contains("pub struct CustomizedHeaders"), "{code}");
    assert!(code.contains("pub trace_id: String"), "{code}");
    assert!(code.contains("pub tenant_id: Option<String>"), "{code}");
    assert!(code.contains("pub request_id: Option<String>"), "{code}");
}

#[test]
fn disambiguates_colliding_channel_message_and_schema_names() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Collisions", "version": "1.0.0" },
        "channels": {
            "orders": {
                "address": "orders",
                "messages": {
                    "created": {
                        "payload": { "type": "object", "properties": { "orderId": { "type": "string" } } }
                    }
                }
            },
            "users": {
                "address": "users",
                "messages": {
                    "created": {
                        "payload": { "type": "object", "properties": { "userId": { "type": "string" } } }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "Event": { "type": "object", "properties": { "id": { "type": "string" } } }
            },
            "messages": {
                "Event": {
                    "payload": { "type": "object", "properties": { "body": { "type": "string" } } }
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(!output.has_errors(), "{:?}", output.diagnostics);
    let code = &output.files[0].contents;
    assert!(code.contains("pub struct Event"), "{code}");
    assert!(code.contains("pub struct EventPayload"), "{code}");
    assert!(code.contains("pub struct OrdersCreated"), "{code}");
    assert!(code.contains("pub struct UsersCreated"), "{code}");
}

#[test]
fn handles_multi_format_schemas_supported_and_unsupported() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "MultiFormat", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Draft07": {
                    "schemaFormat": "application/schema+json;version=draft-07",
                    "schema": {
                        "type": "object",
                        "required": ["name"],
                        "properties": { "name": { "type": "string" } }
                    }
                },
                "Oas30": {
                    "schemaFormat": "application/vnd.oai.openapi;version=3.0.0",
                    "schema": {
                        "type": "object",
                        "required": ["note"],
                        "properties": {
                            "note": { "type": "string", "nullable": true }
                        }
                    }
                },
                "DefaultFormat": {
                    "schema": {
                        "type": "object",
                        "properties": { "ok": { "type": "boolean" } }
                    }
                },
                "AvroPayload": {
                    "schemaFormat": "application/vnd.apache.avro;version=1.9.0",
                    "schema": {
                        "type": "record",
                        "name": "User",
                        "fields": [{ "name": "id", "type": "string" }]
                    }
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(output.has_errors());
    assert!(
        output.diagnostics.iter().any(|d| {
            d.severity == Severity::Error
                && matches!(
                    &d.kind,
                    DiagnosticKind::UnsupportedDialect { dialect }
                        if dialect == "application/vnd.apache.avro;version=1.9.0"
                )
        }),
        "diagnostics: {:?}",
        output.diagnostics
    );
    let code = &output.files[0].contents;
    assert!(code.contains("pub struct Draft07"), "{code}");
    assert!(code.contains("pub struct Oas30"), "{code}");
    assert!(code.contains("pub note: Option<String>"), "{code}");
    assert!(code.contains("pub struct DefaultFormat"), "{code}");
    // Suppressed Avro schema must not be emitted.
    assert!(!code.contains("AvroPayload"), "{code}");
}

#[test]
fn supports_polymorphic_discriminator_type_unions_and_draft07_keywords() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Shapes", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Pet": {
                    "type": "object",
                    "discriminator": "kind",
                    "required": ["kind"],
                    "properties": {
                        "kind": { "type": "string" }
                    }
                },
                "Cat": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Pet" },
                        {
                            "type": "object",
                            "required": ["meows"],
                            "properties": {
                                "meows": { "type": "boolean" }
                            }
                        }
                    ]
                },
                "Dog": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Pet" },
                        {
                            "type": "object",
                            "required": ["barks"],
                            "properties": {
                                "barks": { "type": "boolean" }
                            }
                        }
                    ]
                },
                "Shelter": {
                    "type": "object",
                    "required": ["resident"],
                    "properties": {
                        "resident": { "$ref": "#/components/schemas/Pet" }
                    }
                },
                "StringOrInt": {
                    "type": ["string", "integer"]
                },
                "TupleArray": {
                    "type": "array",
                    "items": [{ "type": "string" }, { "type": "integer" }],
                    "additionalItems": false
                },
                "WithDependencies": {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "dependencies": { "a": ["b"] }
                },
                "RichConstraints": {
                    "type": "object",
                    "minProperties": 1,
                    "maxProperties": 10,
                    "propertyNames": { "minLength": 1, "pattern": "^[a-z]+$" },
                    "additionalProperties": { "type": "number", "format": "double", "exclusiveMinimum": 0, "maximum": 100, "multipleOf": 0.5 },
                    "patternProperties": {
                        "^meta_": { "type": "string", "minLength": 1, "maxLength": 32 }
                    },
                    "properties": {
                        "tags": { "type": "array", "items": { "type": "string" }, "minItems": 1, "maxItems": 5, "uniqueItems": true }
                    }
                },
                "AnyBool": true,
                "TypelessObject": {
                    "properties": { "x": { "type": "string" } }
                },
                "WithConditional": {
                    "type": "object",
                    "properties": { "a": { "type": "string" } },
                    "if": { "required": ["a"] },
                    "then": { "minProperties": 2 },
                    "else": { "minProperties": 0 }
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(true)).unwrap();
    assert!(!output.has_errors(), "{:?}", output.diagnostics);
    let code = &output.files[0].contents;
    assert!(code.contains("pub enum PetUnion"), "{code}");
    assert!(code.contains("pub struct StringOrInt"), "{code}");
    assert!(code.contains("pub fn as_string_or_int_string"), "{code}");
    assert!(code.contains("pub struct RichConstraints"), "{code}");
    assert!(
        output.diagnostics.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "dependencies"
        )),
        "{:?}",
        output.diagnostics
    );
    assert!(
        output.diagnostics.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "additionalItems"
        )),
        "{:?}",
        output.diagnostics
    );
    assert!(
        output.diagnostics.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "if"
        )),
        "{:?}",
        output.diagnostics
    );
}

#[test]
fn reports_reference_restrictions_without_false_positives_in_examples_and_bindings() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Refs", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Good": {
                    "type": "object",
                    "default": { "$ref": "ignored.json#/Default", "$id": "https://example.com/default" },
                    "examples": [{ "$ref": "ignored.json#/Example" }],
                    "properties": {
                        "name": { "type": "string" }
                    }
                },
                "External": {
                    "$ref": "https://example.com/schemas.json#/Other"
                },
                "Rebased": {
                    "$id": "https://example.com/rebased",
                    "type": "object",
                    "properties": { "x": { "type": "string" } }
                }
            },
            "messages": {
                "WithExampleAndBinding": {
                    "bindings": {
                        "kafka": { "$ref": "not-a-schema.json#/binding" }
                    },
                    "examples": [
                        {
                            "name": "sample",
                            "headers": { "$ref": "ignored.json#/Header" },
                            "payload": { "$ref": "ignored.json#/Payload", "$id": "https://example.com/ex" }
                        }
                    ],
                    "payload": { "$ref": "#/components/schemas/Good" }
                }
            }
        }
    }));

    let diags = doc.diagnostics();
    assert_eq!(diags.len(), 2, "got: {diags:?}");
    assert!(diags.iter().any(|d| matches!(
        &d.kind,
        DiagnosticKind::ExternalReference { reference }
            if reference == "https://example.com/schemas.json#/Other"
    )));
    assert!(diags.iter().any(|d| matches!(
        &d.kind,
        DiagnosticKind::IdRebasing { id } if id == "https://example.com/rebased"
    )));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(output.has_errors());
    let code = &output.files[0].contents;
    assert!(code.contains("pub struct Good"), "{code}");
    assert!(!code.contains("External"), "{code}");
    assert!(!code.contains("Rebased"), "{code}");
}

#[test]
fn template_context_and_render_work_for_asyncapi() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Ctx", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Ping": {
                    "type": "object",
                    "required": ["id"],
                    "properties": { "id": { "type": "string" } }
                }
            }
        }
    }));

    let cfg = rust_config(false);
    let ctx = template_context(&doc, &cfg).unwrap();
    assert!(ctx.diagnostics.is_empty());
    assert!(ctx.context.to_string().contains("Ping"));

    let rendered = render(&doc, &cfg).unwrap();
    assert_eq!(rendered.len(), 1);
    assert!(rendered[0].contents.contains("pub struct Ping"));
}

#[test]
fn source_and_validation_errors_are_structured() {
    assert!(matches!(
        AsyncApiDocument::parse(Input::Json(b"{bad".to_vec()), uri()),
        Err(AsyncApiSourceError::Json(_))
    ));
    assert!(matches!(
        AsyncApiDocument::parse(Input::Value(json!(42)), uri()),
        Err(AsyncApiSourceError::NotAnObject)
    ));
    assert!(matches!(
        AsyncApiDocument::parse(Input::Value(json!({})), uri()),
        Err(AsyncApiSourceError::NoVersion)
    ));
    assert!(matches!(
        AsyncApiDocument::parse(Input::Value(json!({ "asyncapi": "2.0.0" })), uri()),
        Err(AsyncApiSourceError::UnknownVersion { .. })
    ));

    // Validation failure returns the parsed document intact.
    let invalid = AsyncApiDocument::parse(
        Input::Value(json!({
            "asyncapi": "3.1.0",
            "info": { "title": "Bad", "version": "1.0.0" },
            "operations": {
                "broken": {
                    "action": "send",
                    "channel": { "$ref": "#/channels/missing" }
                }
            }
        })),
        uri(),
    )
    .unwrap();
    let err = validate(invalid, generation_options()).expect_err("dangling channel ref");
    assert!(!err.errors.is_empty());
    assert_eq!(err.document.version(), AsyncApiVersion::V3_1);
    assert!(err.to_string().contains("is not a valid AsyncAPI 3.1"));
}

#[test]
fn unknown_schema_dialect_is_reported_as_error() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Dialects", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Weird": {
                    "$schema": "https://example.com/custom-dialect",
                    "type": "string"
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(output.has_errors());
    assert!(output.diagnostics.iter().any(|d| matches!(
        &d.kind,
        DiagnosticKind::UnsupportedDialect { dialect }
            if dialect == "https://example.com/custom-dialect"
    )));
}

#[test]
fn handles_compositions_ungeneratable_schemas_extensions_and_exact_numbers() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "EdgeCases", "version": "1.0.0" },
        "components": {
            "schemas": {
                "Tagged": {
                    "type": "object",
                    "x-rust-attrs": ["#[allow(dead_code)]"],
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" }
                    }
                },
                "Either": {
                    "anyOf": [
                        { "type": "string" },
                        { "type": "integer", "minimum": 0, "maximum": 100 }
                    ]
                },
                "Never": false,
                "Negated": {
                    "not": { "type": "string" }
                },
                "TypelessLen": {
                    "minLength": 2
                }
            }
        }
    }));

    let mut cfg = ConfigFile::default();
    cfg.target = Some(Target::Rust);
    cfg.allow_codegen_extensions = Some(true);
    let cfg = cfg.build().unwrap();
    let output = generate(&doc, &cfg).unwrap();
    assert!(output.has_errors());
    assert!(output.diagnostics.iter().any(
        |d| matches!(&d.kind, DiagnosticKind::Ungeneratable { keyword } if keyword == "false")
    ));
    assert!(
        output.diagnostics.iter().any(
            |d| matches!(&d.kind, DiagnosticKind::Ungeneratable { keyword } if keyword == "not")
        )
    );
    let code = &output.files[0].contents;
    assert!(code.contains("#[allow(dead_code)]"), "{code}");
    assert!(code.contains("pub struct Tagged"), "{code}");
    assert!(!code.contains("Never"), "{code}");
    assert!(!code.contains("Negated"), "{code}");

    // `exact_numbers` succeeds on JSON under `--features exact-numbers` and
    // refuses YAML with `GenerateError::Fidelity`.
    #[cfg(feature = "exact-numbers")]
    {
        let mut exact_cfg = ConfigFile::default();
        exact_cfg.target = Some(Target::Rust);
        exact_cfg.exact_numbers = Some(true);
        let exact_cfg = exact_cfg.build().unwrap();
        let json_doc = parse_and_validate(json!({
            "asyncapi": "3.1.0",
            "info": { "title": "Exact", "version": "1.0.0" },
            "components": {
                "schemas": {
                    "Count": { "type": "integer", "minimum": 0, "maximum": 9007199254740993i64 }
                }
            }
        }));
        let exact_out = generate(&json_doc, &exact_cfg).unwrap();
        assert!(!exact_out.has_errors(), "{:?}", exact_out.diagnostics);

        let yaml_doc = AsyncApiDocument::parse(
            Input::Yaml(
                b"asyncapi: \"3.1.0\"\ninfo:\n  title: Exact\n  version: \"1.0.0\"\ncomponents:\n  schemas:\n    Count:\n      type: integer\n"
                    .to_vec(),
            ),
            Url::parse("file:///exact.yaml").unwrap(),
        )
        .unwrap();
        let yaml_doc = validate(yaml_doc, generation_options()).unwrap();
        assert!(matches!(
            generate(&yaml_doc, &exact_cfg),
            Err(roas_codegen::GenerateError::Fidelity(_))
        ));
    }
}

#[test]
fn enum_const_and_typeless_edge_cases_never_drop_constraints_silently() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "EnumEdges", "version": "1.0.0" },
        "components": {
            "schemas": {
                "BoolEnum": { "type": "boolean", "enum": [true] },
                "ObjEnum": { "type": "object", "enum": [{ "a": 1 }] },
                "ArrEnum": { "type": "array", "items": { "type": "string" }, "enum": [["a"]] },
                "NullOnlyFromEnum": { "type": ["string", "null"], "enum": [null] },
                "ImpossibleString": { "type": "string", "enum": [1, 2] },
                "ImpossibleNull": { "type": ["null"], "enum": ["x"] },
                "FloatIntEnum": { "type": "integer", "enum": [1.0, 2.0] },
                "BigIntEnum": { "type": "integer", "enum": [18446744073709551615u64] },
                "NumEnum": { "type": "number", "format": "float", "enum": [1.5, 2.5] },
                "ConstUnion": { "type": ["string", "integer"], "const": "hello" },
                "TypelessObjWithLen": { "properties": { "a": { "type": "string" } }, "minLength": 5 },
                "PureNull": { "type": "null" },
                "ClosedObj": { "type": "object", "additionalProperties": false, "properties": { "k": { "type": "string" } } },
                "ArrayNoItems": { "type": "array", "additionalItems": false },
                "ArrayTrueItems": { "type": "array", "items": true },
                "ArrayFalseItems": { "type": "array", "items": false }
            }
        }
    }));

    let output = generate(&doc, &rust_config(true)).unwrap();
    assert!(output.has_errors());
    let code = &output.files[0].contents;

    // `BoolEnum`, `ObjEnum`, `ArrEnum`, `BigIntEnum` must report `enum` unsupported.
    for ptr in [
        "/components/schemas/BoolEnum",
        "/components/schemas/ObjEnum",
        "/components/schemas/ArrEnum",
        "/components/schemas/BigIntEnum",
    ] {
        assert!(
            output.diagnostics.iter().any(|d| d.pointer == ptr
                && matches!(&d.kind, DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "enum")),
            "expected unsupported enum at {ptr}, got: {:?}",
            output.diagnostics
        );
    }

    // `ImpossibleString` and `ImpossibleNull` become ungeneratable `Kind::Never`.
    assert!(!code.contains("ImpossibleString"), "{code}");
    assert!(!code.contains("ImpossibleNull"), "{code}");

    // `NullOnlyFromEnum` must NOT generate `Option<String>` (it only admits null).
    assert!(
        !code.contains("pub type NullOnlyFromEnum = Option<String>"),
        "{code}"
    );

    // `FloatIntEnum` keeps numeric enum validation (`1` and `2`).
    assert!(code.contains("pub struct FloatIntEnum"), "{code}");

    // `ConstUnion` must not emit a spurious `Unvalidated { keyword: "const" }` on the outer TypeUnion.
    assert!(
        !output.diagnostics.iter().any(|d| d.pointer == "/components/schemas/ConstUnion"
            && matches!(&d.kind, DiagnosticKind::Unvalidated { keyword } if keyword == "const")),
        "{:?}",
        output.diagnostics
    );

    // `TypelessObjWithLen` reports `minLength` unsupported.
    assert!(
        output.diagnostics.iter().any(|d| d.pointer == "/components/schemas/TypelessObjWithLen"
            && matches!(&d.kind, DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "minLength")),
        "{:?}",
        output.diagnostics
    );

    // `ArrayNoItems` (`additionalItems` on non-tuple array) is a draft-07 no-op -> no warning.
    assert!(
        !output.diagnostics.iter().any(|d| d.pointer == "/components/schemas/ArrayNoItems"
            && matches!(&d.kind, DiagnosticKind::UnsupportedKeyword { keyword } if keyword == "additionalItems")),
        "{:?}",
        output.diagnostics
    );

    assert!(code.contains("pub struct ClosedObj"), "{code}");
    assert!(code.contains("ArrayNoItems"), "{code}");
    assert!(code.contains("ArrayTrueItems"), "{code}");
    assert!(!code.contains("ArrayFalseItems"), "{code}");
}

#[test]
fn trait_ref_header_merges_with_inline_override_and_suppresses_nested_id() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "TraitMerge", "version": "1.0.0" },
        "components": {
            "schemas": {
                "BaseHeaders": {
                    "type": "object",
                    "required": ["traceId"],
                    "properties": {
                        "traceId": { "type": "string" },
                        "obsolete": { "type": "string" }
                    }
                }
            },
            "messageTraits": {
                "BaseTrait": {
                    "headers": { "$ref": "#/components/schemas/BaseHeaders" }
                },
                "ChainedTrait": {
                    "$ref": "#/components/messageTraits/BaseTrait"
                },
                "Plain": {
                    "headers": {
                        "type": "object",
                        "properties": { "origin": { "type": "string" } }
                    }
                },
                "RebasedTrait": {
                    "headers": {
                        "$id": "https://example.com/trait-id",
                        "type": "object",
                        "properties": { "x": { "type": "string" } }
                    }
                }
            },
            "messages": {
                "MergedFromRef": {
                    "traits": [{ "$ref": "#/components/messageTraits/ChainedTrait" }],
                    "headers": {
                        "type": "object",
                        "properties": {
                            "obsolete": { "type": "integer", "format": "int32", "minimum": 0 },
                            "requestId": { "type": "string" }
                        }
                    },
                    "payload": { "type": "object", "properties": { "ok": { "type": "boolean" } } }
                },
                "UsesPlain": {
                    "traits": [{ "$ref": "#/components/messageTraits/Plain" }],
                    "payload": { "$ref": "#/components/schemas/BaseHeaders" }
                },
                "UsesDirectRefHeaders": {
                    "headers": { "$ref": "#/components/schemas/BaseHeaders" },
                    "payload": { "type": "object", "properties": { "n": { "type": "integer", "minimum": 0, "maximum": 10 } } }
                },
                "MergedRebased": {
                    "traits": [{ "$ref": "#/components/messageTraits/RebasedTrait" }],
                    "headers": {
                        "type": "object",
                        "properties": { "y": { "type": "string" } }
                    },
                    "payload": { "type": "object", "properties": { "z": { "type": "string" } } }
                },
                "InlineTraitRebased": {
                    "traits": [{
                        "headers": {
                            "$id": "https://example.com/inline-trait-id",
                            "type": "object",
                            "properties": { "a": { "type": "string" } }
                        }
                    }],
                    "payload": { "type": "object", "properties": { "b": { "type": "string" } } }
                }
            }
        }
    }));

    let output = generate(&doc, &rust_config(false)).unwrap();
    assert!(output.has_errors());
    let code = &output.files[0].contents;

    // `MergedFromRefHeaders` must contain `trace_id` (from `$ref` trait), `request_id` (from inline override),
    // and `obsolete` overridden to `Option<Int32>`!
    assert!(code.contains("pub struct MergedFromRefHeaders"), "{code}");
    assert!(code.contains("pub trace_id: String"), "{code}");
    assert!(code.contains("pub request_id: Option<String>"), "{code}");
    assert!(code.contains("pub obsolete: Option<Int32>"), "{code}");
    // `Plain` trait without `Headers` suffix becomes `PlainHeaders`.
    assert!(code.contains("pub struct PlainHeaders"), "{code}");
    // Bare `$ref` headers on `UsesDirectRefHeaders` must not synthesize a duplicate wrapper.
    assert!(!code.contains("UsesDirectRefHeadersHeaders"), "{code}");
    // Both `MergedRebasedHeaders` and `InlineTraitRebasedHeaders` must be suppressed because of `$id`.
    assert!(!code.contains("MergedRebasedHeaders"), "{code}");
    assert!(!code.contains("InlineTraitRebasedHeaders"), "{code}");
}

#[test]
fn v2_6_moved_id_is_not_duplicated_and_components_bindings_are_skipped() {
    let v26 = parse_and_validate(json!({
        "asyncapi": "2.6.0",
        "info": { "title": "V26Id", "version": "1.0.0" },
        "channels": {
            "user/signedup": {
                "subscribe": {
                    "message": {
                        "name": "UserSignedUp",
                        "payload": {
                            "$id": "https://example.com/v26-payload",
                            "type": "object",
                            "properties": { "email": { "type": "string" } }
                        }
                    }
                }
            }
        },
        "components": {
            "schemas": {
                "Ok": { "type": "object", "properties": { "id": { "type": "string" } } }
            },
            "messageBindings": {
                "kafka": {
                    "kafka": { "$ref": "https://example.com/ignored-binding.json" }
                }
            },
            "channelBindings": {
                "amqp": {
                    "amqp": { "$id": "https://example.com/ignored-binding-id" }
                }
            }
        }
    }));

    let output = generate(&v26, &rust_config(false)).unwrap();
    assert!(output.has_errors());
    let id_errors: Vec<_> = output
        .diagnostics
        .iter()
        .filter(|d| matches!(&d.kind, DiagnosticKind::IdRebasing { .. }))
        .collect();
    // Exactly one `IdRebasing` (no duplicate synthetic pointer!) and ZERO errors from `components.*Bindings`.
    assert_eq!(id_errors.len(), 1, "diagnostics: {:?}", output.diagnostics);
    assert!(
        !output
            .diagnostics
            .iter()
            .any(|d| d.pointer.contains("Bindings")),
        "bindings must not produce errors: {:?}",
        output.diagnostics
    );
    let code = &output.files[0].contents;
    assert!(code.contains("pub struct Ok"), "{code}");
    assert!(!code.contains("UserSignedUp"), "{code}");
}

#[test]
fn multi_format_exact_numbers_quoted_versions_and_typeless_const_one_of() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "MoreCases", "version": "1.0.0" },
        "components": {
            "channels": {
                "reusable": {
                    "address": "reusable",
                    "messages": {
                        "item": {
                            "payload": { "type": "object", "properties": { "v": { "type": "string" } } }
                        }
                    }
                }
            },
            "schemas": {
                "QuotedAsyncApi": {
                    "schemaFormat": "application/vnd.aai.asyncapi+json;version=\"3.1.0\"",
                    "schema": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 9007199254740993i64
                    }
                },
                "QuotedOas30": {
                    "schemaFormat": "application/vnd.oai.openapi+json;version=\"3.0.0\"",
                    "schema": {
                        "type": "object",
                        "properties": {
                            "nested": {
                                "type": "array",
                                "items": { "type": "string" }
                            }
                        }
                    }
                },
                "MultiBoolTrue": {
                    "schemaFormat": "application/schema+json;version=\"draft-07\"",
                    "schema": true
                },
                "MultiRef": {
                    "schemaFormat": "application/schema+json",
                    "schema": { "$ref": "#/components/schemas/QuotedOas30" }
                },
                "MultiInvalid": {
                    "schemaFormat": "application/schema+json",
                    "schema": { "type": 123 }
                },
                "Cat": {
                    "type": "object",
                    "required": ["kind", "meows"],
                    "properties": {
                        "kind": { "const": "cat" },
                        "meows": { "type": "boolean" }
                    }
                },
                "Dog": {
                    "type": "object",
                    "required": ["kind", "barks"],
                    "properties": {
                        "kind": { "const": "dog" },
                        "barks": { "type": "boolean" }
                    }
                },
                "PetChoice": {
                    "oneOf": [
                        { "$ref": "#/components/schemas/Cat" },
                        { "$ref": "#/components/schemas/Dog" }
                    ]
                }
            }
        }
    }));

    // Verify `ValidatedAsyncApiDocument` accessors and `ErrorOnExternalReference` stripping.
    let doc_copy = doc.clone();
    assert_eq!(doc_copy.document().version(), AsyncApiVersion::V3_1);
    let inner = doc_copy.into_document();
    assert_eq!(inner.version().to_string(), "AsyncAPI 3.1");
    assert_eq!(AsyncApiVersion::V2_6.to_string(), "AsyncAPI 2.6");
    assert_eq!(AsyncApiVersion::V3_0.to_string(), "AsyncAPI 3.0");
    let _revalidated = validate(
        inner,
        generation_options()
            | roas_asyncapi::validation::ValidationOptions::ErrorOnExternalReference,
    )
    .expect("ErrorOnExternalReference must be cleared");

    let mut cfg = ConfigFile::default();
    cfg.target = Some(Target::Rust);
    cfg.validation = Some(true);
    #[cfg(feature = "exact-numbers")]
    {
        cfg.exact_numbers = Some(true);
    }
    let cfg = cfg.build().unwrap();

    let output = generate(&doc, &cfg).unwrap();
    assert!(output.has_errors()); // `MultiInvalid` fails to parse as Schema
    let code = &output.files[0].contents;
    assert!(code.contains("pub struct Item"), "{code}");
    assert!(code.contains("pub struct QuotedAsyncApi"), "{code}");
    // Exact integer bound `9007199254740993` preserved inside `MultiFormatSchema`!
    assert!(code.contains("9007199254740993"), "{code}");
    assert!(code.contains("pub struct QuotedOas30"), "{code}");
    assert!(code.contains("MultiBoolTrue"), "{code}");
    assert!(code.contains("MultiRef"), "{code}");
    assert!(!code.contains("MultiInvalid"), "{code}");

    // Also cover `Yaml` and `Parse` `AsyncApiSourceError` variants.
    assert!(matches!(
        AsyncApiDocument::parse(Input::Yaml(b":\n  - [unclosed".to_vec()), uri()),
        Err(AsyncApiSourceError::Yaml(_))
    ));
    assert!(matches!(
        AsyncApiDocument::parse(
            Input::Value(json!({ "asyncapi": "3.1.0", "info": "not-an-object" })),
            uri(),
        ),
        Err(AsyncApiSourceError::Parse {
            version: AsyncApiVersion::V3_1,
            ..
        })
    ));
}

fn envelope_config(
    target: Target,
    validation: bool,
    layout: roas_codegen::Layout,
) -> roas_codegen::Config {
    let mut cfg = ConfigFile::default();
    cfg.target = Some(target);
    cfg.validation = Some(validation);
    cfg.layout = Some(layout);
    cfg.asyncapi.envelopes = Some(true);
    cfg.build().unwrap()
}

fn has_gofmt() -> bool {
    std::process::Command::new("gofmt")
        .arg("--help")
        .output()
        .is_ok()
}

#[test]
fn envelopes_config_parses_and_merges() {
    let base = ConfigFile::from_toml(
        "target = \"rust\"\n[asyncapi]\nenvelopes = true\n",
        std::path::Path::new("."),
    )
    .unwrap();
    assert_eq!(base.asyncapi.envelopes, Some(true));
    assert!(base.clone().build().unwrap().asyncapi.envelopes);

    let mut override_off = ConfigFile::default();
    override_off.asyncapi.envelopes = Some(false);
    assert!(!base.merge(override_off).build().unwrap().asyncapi.envelopes);

    // Default is off.
    let mut default_cfg = ConfigFile::default();
    default_cfg.target = Some(Target::Rust);
    assert!(!default_cfg.build().unwrap().asyncapi.envelopes);
}

#[test]
fn envelopes_are_opt_in_and_emit_messages_channels_and_params_for_rust_and_go() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Streetlights", "version": "1.0.0" },
        "defaultContentType": "application/json",
        "channels": {
            "lightMeasured": {
                "address": "light/{zone}/{streetlightId}/measured",
                "title": "Light Measured Channel",
                "description": "Reports lumen readings.",
                "parameters": {
                    "zone": { "$ref": "#/components/parameters/Zone" },
                    "streetlightId": {
                        "description": "Device identifier.",
                        "default": "lamp-1"
                    }
                },
                "messages": {
                    "lightMeasured": { "$ref": "#/components/messages/LightMeasured" }
                }
            },
            "userEvents": {
                "address": "user/events",
                "messages": {
                    "signedUp": { "$ref": "#/components/messages/UserSignedUp" },
                    "deleted": {
                        "name": "user.deleted",
                        "deprecated": true,
                        "payload": {
                            "type": "object",
                            "required": ["id"],
                            "properties": { "id": { "type": "string", "minLength": 1 } }
                        }
                    },
                    "heartbeat": {
                        "name": "user.heartbeat",
                        "summary": "Keepalive ping"
                    }
                }
            },
            "healthPing": {
                "address": "health/ping",
                "description": "Static address with no messages."
            },
            "dynamicReply": {
                "address": null,
                "messages": {
                    "reply": {
                        "headers": {
                            "type": "object",
                            "required": ["traceId"],
                            "properties": { "traceId": { "type": "string" } }
                        }
                    }
                }
            },
            "sharedRef": {
                "$ref": "#/components/channels/SharedAudit"
            }
        },
        "components": {
            "parameters": {
                "Zone": {
                    "description": "Geographic zone.",
                    "enum": ["north", "south"],
                    "default": "north"
                }
            },
            "correlationIds": {
                "TraceCorr": {
                    "location": "$message.header#/correlationId"
                }
            },
            "messageTraits": {
                "CommonTrait": {
                    "contentType": "application/cloudevents+json",
                    "correlationId": { "$ref": "#/components/correlationIds/TraceCorr" },
                    "headers": {
                        "type": "object",
                        "required": ["correlationId"],
                        "properties": {
                            "correlationId": { "type": "string", "minLength": 1 }
                        }
                    }
                }
            },
            "messages": {
                "LightMeasured": {
                    "name": "light.measured",
                    "traits": [{ "$ref": "#/components/messageTraits/CommonTrait" }],
                    "payload": { "$ref": "#/components/schemas/Measurement" }
                },
                "UserSignedUp": {
                    "payload": { "$ref": "#/components/schemas/User" }
                }
            },
            "channels": {
                "SharedAudit": {
                    "address": "audit/{zone}",
                    "parameters": {
                        "zone": { "$ref": "#/components/parameters/Zone" }
                    },
                    "messages": {
                        "audit": { "$ref": "#/components/messages/UserSignedUp" }
                    }
                }
            },
            "schemas": {
                "Measurement": {
                    "type": "object",
                    "required": ["lumens"],
                    "properties": {
                        "lumens": { "type": "integer", "format": "int32", "minimum": 0 }
                    }
                },
                "User": {
                    "type": "object",
                    "required": ["email"],
                    "properties": {
                        "email": { "type": "string", "minLength": 3 }
                    }
                }
            }
        }
    }));

    // Off by default: schema-only output unchanged.
    let off = generate(&doc, &rust_config(false)).unwrap();
    let off_code = &off.files[0].contents;
    assert!(off_code.contains("pub struct Measurement"), "{off_code}");
    assert!(!off_code.contains("LightMeasuredMessage"), "{off_code}");
    assert!(!off_code.contains("UserEventsChannelMessage"), "{off_code}");
    assert!(!off_code.contains("LightMeasuredParams"), "{off_code}");

    // On for Rust (with validation).
    let rs = generate(
        &doc,
        &envelope_config(Target::Rust, true, roas_codegen::Layout::OneFilePerModule),
    )
    .unwrap();
    assert!(!rs.has_errors(), "diags: {:?}", rs.diagnostics);
    let code = &rs.files[0].contents;
    // Message envelopes (both, payload-only, headers-only, empty) + metadata constants.
    assert!(code.contains("pub struct LightMeasuredMessage"), "{code}");
    assert!(code.contains("pub headers: CommonTraitHeaders"), "{code}");
    assert!(code.contains("pub payload: Measurement"), "{code}");
    assert!(
        code.contains("pub const MESSAGE_NAME: &'static str = \"light.measured\""),
        "{code}"
    );
    assert!(
        code.contains("pub const CONTENT_TYPE: &'static str = \"application/cloudevents+json\""),
        "{code}"
    );
    assert!(
        code.contains(
            "pub const CORRELATION_ID_LOCATION: &'static str = \"$message.header#/correlationId\""
        ),
        "{code}"
    );
    // Fallback to document defaultContentType and map key for UserSignedUp.
    assert!(code.contains("pub struct UserSignedUpMessage"), "{code}");
    assert!(
        code.contains("pub const MESSAGE_NAME: &'static str = \"UserSignedUp\""),
        "{code}"
    );
    assert!(
        code.contains("pub const CONTENT_TYPE: &'static str = \"application/json\""),
        "{code}"
    );
    // Empty message & headers-only message & deprecated message.
    assert!(code.contains("pub struct HeartbeatMessage"), "{code}");
    assert!(code.contains("pub struct ReplyMessage"), "{code}");
    assert!(code.contains("pub struct DeletedMessage"), "{code}");
    // Pure in-memory: envelopes must NOT derive Serialize/Deserialize.
    let env_section = code
        .split("pub struct LightMeasuredMessage")
        .next()
        .unwrap()
        .rsplit("///")
        .next()
        .unwrap();
    assert!(!env_section.contains("Serialize"), "{env_section}");
    // Channel message enums (1-variant, multi-variant, dynamic address, shared component channel).
    assert!(
        code.contains("pub enum LightMeasuredChannelMessage"),
        "{code}"
    );
    assert!(code.contains("pub enum UserEventsChannelMessage"), "{code}");
    assert!(
        code.contains("pub const ADDRESS: &'static str = \"user/events\""),
        "{code}"
    );
    assert!(
        code.contains("pub enum DynamicReplyChannelMessage"),
        "{code}"
    );
    assert!(
        code.contains("pub enum SharedAuditChannelMessage"),
        "{code}"
    );
    // Static 0-message channel address const.
    assert!(
        code.contains("pub const HEALTH_PING_ADDRESS: &'static str = \"health/ping\""),
        "{code}"
    );
    // Shared ParamEnum `Zone` emitted once and reused by both `LightMeasuredParams` & `SharedAuditParams`.
    assert_eq!(code.matches("pub enum Zone").count(), 1, "{code}");
    assert!(code.contains("pub struct LightMeasuredParams"), "{code}");
    assert!(code.contains("pub struct SharedAuditParams"), "{code}");
    assert!(
        code.contains("impl Default for LightMeasuredParams"),
        "{code}"
    );
    assert!(
        code.contains(
            "pub const TEMPLATE: &'static str = \"light/{zone}/{streetlightId}/measured\""
        ),
        "{code}"
    );
    // Validation impls on envelopes.
    assert!(
        code.contains("impl Validate for LightMeasuredMessage"),
        "{code}"
    );
    assert!(
        code.contains("impl Validate for UserEventsChannelMessage"),
        "{code}"
    );
    assert!(
        code.contains("impl Validate for LightMeasuredParams"),
        "{code}"
    );

    // On for Go (with validation, if gofmt is installed).
    if has_gofmt() {
        let go = generate(
            &doc,
            &envelope_config(Target::Go, true, roas_codegen::Layout::OneFilePerModule),
        )
        .unwrap();
        assert!(!go.has_errors(), "diags: {:?}", go.diagnostics);
        let gcode = &go.files[0].contents;
        assert!(
            gcode.contains("type LightMeasuredMessage struct"),
            "{gcode}"
        );
        assert!(
            gcode.contains("const LightMeasuredMessageName = \"light.measured\""),
            "{gcode}"
        );
        assert!(
            gcode.contains(
                "const LightMeasuredMessageContentType = \"application/cloudevents+json\""
            ),
            "{gcode}"
        );
        assert!(
            gcode.contains(
                "const LightMeasuredMessageCorrelationIdLocation = \"$message.header#/correlationId\""
            ),
            "{gcode}"
        );
        assert!(
            gcode.contains("type UserEventsChannelMessage struct"),
            "{gcode}"
        );
        assert!(
            gcode.contains("const UserEventsChannelAddress = \"user/events\""),
            "{gcode}"
        );
        assert!(
            gcode.contains("const HealthPingAddress = \"health/ping\""),
            "{gcode}"
        );
        assert!(gcode.contains("type LightMeasuredParams struct"), "{gcode}");
        assert!(gcode.contains("type Zone string"), "{gcode}");
        assert!(
            gcode.contains("func (v LightMeasuredParams) Address() string"),
            "{gcode}"
        );
        assert!(
            gcode.contains("func (v UserEventsChannelMessage) Validate()"),
            "{gcode}"
        );
        assert!(gcode.contains("func (v Zone) Validate()"), "{gcode}");
    }
}

#[test]
fn channel_enum_prunes_suppressed_variants_and_handles_duplicate_refs() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "EdgeCases", "version": "1.0.0" },
        "channels": {
            "mixedChannel": {
                "address": "mixed/events",
                "messages": {
                    "good": { "$ref": "#/components/messages/Good" },
                    "goodAgain": { "$ref": "#/components/messages/Good" },
                    "broken": {
                        "payload": {
                            "schemaFormat": "application/vnd.apache.avro+json;version=1.9.0",
                            "schema": { "type": "record", "name": "AvroRec", "fields": [] }
                        }
                    }
                }
            },
            "allBroken": {
                "address": "broken/only",
                "messages": {
                    "nope": {
                        "payload": false
                    }
                }
            }
        },
        "components": {
            "messages": {
                "Good": {
                    "payload": {
                        "type": "object",
                        "required": ["ok"],
                        "properties": { "ok": { "type": "boolean" } }
                    }
                }
            }
        }
    }));

    let rs = generate(
        &doc,
        &envelope_config(Target::Rust, true, roas_codegen::Layout::OneFilePerModule),
    )
    .unwrap();
    assert!(rs.has_errors());
    assert!(
        rs.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning
                && d.message.contains("omitted from the channel enum")),
        "expected pruning warning, got: {:?}",
        rs.diagnostics
    );
    let code = &rs.files[0].contents;
    // Mixed channel keeps both `Good` and `GoodAgain` variants, drops `Broken`,
    // and omits conflicting `From<GoodMessage>` impls because both variants share `GoodMessage`.
    assert!(code.contains("pub enum MixedChannelMessage"), "{code}");
    assert!(code.contains("Good(GoodMessage)"), "{code}");
    assert!(code.contains("GoodAgain(GoodMessage)"), "{code}");
    assert!(!code.contains("Broken("), "{code}");
    assert!(
        !code.contains("impl From<GoodMessage> for MixedChannelMessage"),
        "{code}"
    );
    // All-broken channel suppresses its enum but preserves its static address constant.
    assert!(!code.contains("AllBrokenChannelMessage"), "{code}");
    assert!(
        code.contains("pub const ALL_BROKEN_ADDRESS: &'static str = \"broken/only\""),
        "{code}"
    );
}

#[test]
fn envelopes_support_file_per_type_and_scaffold_roundtrip() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "Fpt", "version": "1.0.0" },
        "channels": {
            "orders": {
                "address": "orders/{region}",
                "parameters": {
                    "region": { "enum": ["us", "eu"] }
                },
                "messages": {
                    "created": {
                        "payload": {
                            "type": "object",
                            "required": ["id"],
                            "properties": { "id": { "type": "string" } }
                        }
                    }
                }
            },
            "status": {
                "address": "system/status"
            }
        }
    }));

    // Scaffold without envelopes must exclude envelope templates.
    let no_env_scaffold = roas_codegen::scaffold(&rust_config(false)).unwrap();
    assert!(
        !no_env_scaffold
            .iter()
            .any(|f| f.path.to_string_lossy().contains("message_envelope")),
        "unexpected envelope template in default scaffold"
    );

    // Scaffold with envelopes includes envelope templates and renders identically.
    let cfg = envelope_config(Target::Rust, true, roas_codegen::Layout::FilePerType);
    let env_scaffold = roas_codegen::scaffold(&cfg).unwrap();
    for expected in [
        "rust/message_envelope.rs.jinja",
        "rust/channel_message.rs.jinja",
        "rust/channel_params.rs.jinja",
        "rust/param_enum.rs.jinja",
        "rust/channel_address.rs.jinja",
    ] {
        assert!(
            env_scaffold
                .iter()
                .any(|f| f.path == std::path::Path::new(expected)),
            "missing {expected} in scaffold"
        );
    }

    let dir =
        std::env::temp_dir().join(format!("roas-asyncapi-env-scaffold-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for file in &env_scaffold {
        let full = dir.join(&file.path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, &file.contents).unwrap();
    }

    let baseline = generate(&doc, &cfg).unwrap();
    assert!(
        baseline.files.len() > 4,
        "expected multiple files under file_per_type"
    );
    let mut with_tpl = cfg.clone();
    with_tpl.template_dir = Some(dir.clone());
    let overridden = generate(&doc, &with_tpl).unwrap();
    assert_eq!(baseline.files, overridden.files);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn envelope_only_spec_emits_no_unused_serde_import_in_rust() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "ParamsOnly", "version": "1.0.0" },
        "channels": {
            "ping": {
                "address": "ping/{node}",
                "parameters": { "node": { "default": "a" } }
            },
            "health": {
                "address": "health"
            }
        }
    }));

    let rs = generate(
        &doc,
        &envelope_config(Target::Rust, false, roas_codegen::Layout::OneFilePerModule),
    )
    .unwrap();
    assert!(!rs.has_errors());
    assert!(
        rs.dependencies.rust.is_empty(),
        "{:?}",
        rs.dependencies.rust
    );
    let code = &rs.files[0].contents;
    assert!(!code.contains("use serde::"), "{code}");
    assert!(code.contains("pub struct PingParams"), "{code}");
    assert!(
        code.contains("pub const HEALTH_ADDRESS: &'static str = \"health\""),
        "{code}"
    );
}

#[test]
fn envelopes_handle_nullable_polymorphic_aliases_external_refs_and_go_file_per_type() {
    let doc = parse_and_validate(json!({
        "asyncapi": "3.1.0",
        "info": { "title": "ComplexEnvelopes", "version": "1.0.0" },
        "channels": {
            "pets": {
                "address": "pets/{tenant}/{tenant}/events",
                "parameters": {
                    "tenant": { "description": "Tenant ID" }
                },
                "messages": {
                    "petAlias": { "$ref": "#/components/messages/PetAlias" },
                    "nullable": {
                        "name": "pet.nullable",
                        "traits": [{
                            "title": "Trait Title",
                            "summary": "Trait Summary",
                            "description": "Trait Desc",
                            "deprecated": true,
                            "name": "trait.name",
                            "contentType": "application/json"
                        }],
                        "payload": { "$ref": "#/components/schemas/NullablePet" }
                    },
                    "ext": { "$ref": "https://example.com/other.yaml#/components/messages/Ext" }
                }
            }
        },
        "components": {
            "messages": {
                "PetAlias": { "$ref": "#/components/messages/PetEvent" },
                "PetEvent": {
                    "payload": { "$ref": "#/components/schemas/Pet" }
                }
            },
            "schemas": {
                "NullablePet": {
                    "type": ["object", "null"],
                    "required": ["name"],
                    "properties": { "name": { "type": "string", "minLength": 1 } }
                },
                "Pet": {
                    "type": "object",
                    "discriminator": "kind",
                    "required": ["kind"],
                    "properties": { "kind": { "type": "string" } }
                },
                "Cat": {
                    "allOf": [
                        { "$ref": "#/components/schemas/Pet" },
                        {
                            "type": "object",
                            "properties": { "lives": { "type": "integer", "format": "int32" } }
                        }
                    ]
                }
            }
        }
    }));

    let rs = generate(
        &doc,
        &envelope_config(Target::Rust, true, roas_codegen::Layout::OneFilePerModule),
    )
    .unwrap();
    // External channel message `$ref` warns and is omitted without failing generation.
    assert!(
        rs.diagnostics.iter().any(|d| matches!(
            &d.kind,
            DiagnosticKind::ExternalReference { reference }
                if reference == "https://example.com/other.yaml#/components/messages/Ext"
        )),
        "expected external channel message ref warning: {:?}",
        rs.diagnostics
    );
    let code = &rs.files[0].contents;
    // Discriminator parent `Pet` becomes `PetUnion` on `PetEventMessage.payload`.
    assert!(code.contains("pub payload: PetUnion"), "{code}");
    // Nullable payload becomes `Option<NullablePet>` with `if let Some(v)` validation.
    assert!(code.contains("pub payload: Option<NullablePet>"), "{code}");
    assert!(code.contains("if let Some(v) = &self.payload"), "{code}");
    // Message alias resolved cleanly to `PetEventMessage` in channel enum.
    assert!(code.contains("PetAlias(PetEventMessage)"), "{code}");
    // Repeated placeholder `{tenant}/{tenant}` uses one field twice.
    assert!(
        code.contains("format!(\"pets/{}/{}/events\", self.tenant, self.tenant)"),
        "{code}"
    );
    // Trait metadata propagated (`#[deprecated]`, `Trait Title`, `Trait Summary`).
    assert!(code.contains("#[deprecated]"), "{code}");

    // Go FilePerType + validation also formats cleanly with gofmt.
    if has_gofmt() {
        let go = generate(
            &doc,
            &envelope_config(Target::Go, true, roas_codegen::Layout::FilePerType),
        )
        .unwrap();
        assert!(
            go.files.len() > 4,
            "expected multiple Go files under file_per_type"
        );
        let joined: String = go
            .files
            .iter()
            .map(|f| f.contents.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("Payload *NullablePet"), "{joined}");
        assert!(joined.contains("if v.Payload != nil"), "{joined}");
        assert!(joined.contains("Payload PetUnion"), "{joined}");
        assert!(
            joined.contains("PetsChannelMessageFromPetAlias"),
            "{joined}"
        );
    }
}
