# roas

**Rust libraries and a command-line tool for the API description formats that
sit around an API**: [OpenAPI](https://spec.openapis.org/oas/latest.html) for
the requests, [AsyncAPI](https://www.asyncapi.com/docs/reference/specification/v3.1.0)
for the messages, [Overlay](https://spec.openapis.org/overlay/latest.html) for
the edits you keep re-applying to them, and
[Arazzo](https://spec.openapis.org/arazzo/latest.html) for the workflows that
string their operations together — parsed into typed Rust, validated against
the specification, converted between versions, and, in Arazzo's case, actually
run.

Everything is available two ways: as a crate you build on, or as the `roas`
binary you use from a shell or a CI job.

## What it covers

| Specification       | Versions                           | What you can do                                                                                                                                                                                              | Crate                                                 |
|---------------------|------------------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------|
| **OpenAPI**         | 2.0 (Swagger), 3.0.x, 3.1.x, 3.2.x | parse · validate the description · validate every Schema Object · upconvert 2.0 → 3.0 → 3.1 → 3.2 · merge · collapse inline components · render docs                                                         | [`roas`](crates/roas)                                 |
| **AsyncAPI**        | 2.6, 3.0, 3.1                      | parse · validate, following every `$ref` to what it names and judging it against the kind of object that position holds · upconvert 3.0 → 3.1 · convert 2.6 → 3.0 with a report of what could not be carried | [`roas-asyncapi`](crates/roas-asyncapi)               |
| **Overlay**         | 1.0, 1.1, 1.2                      | parse · validate · apply to a target document, with a report of what each action matched · upconvert 1.0 → 1.1 → 1.2                                                                                            | [`roas-overlay`](crates/roas-overlay)                 |
| **Arazzo**          | 1.0, 1.1                           | parse · validate · upconvert 1.0 → 1.1                                                                                                                                                                       | [`roas-arazzo`](crates/roas-arazzo)                   |
| **Arazzo, running** | 1.0, 1.1                           | perform every step's request, judge its criteria, follow its `retry` / `goto` / `end` actions and the workflows it calls, and report what happened                                                           | [`roas-arazzo-executor`](crates/roas-arazzo-executor) |
| **OpenAPI, serving**| 2.0, 3.0.x, 3.1.x, 3.2.x           | judge a live HTTP request against the description — route it, rebuild every parameter from its `style`, and check it and the body against their schemas                                                      | [`roas-http-validator`](crates/roas-http-validator)   |
| **Codegen**         | OpenAPI 2.0–3.2 · AsyncAPI 2.6–3.1 | lower schemas to a language-neutral IR and generate Rust or Go types (with optional runtime validation and MiniJinja template overrides)                                                                     | [`roas-codegen`](crates/roas-codegen)                 |

Where a specification and its published JSON Schema disagree, these crates
follow the **prose**; the schemas do not track the specifications one for one.
Such cases are called out in the crate that makes the choice.

## From the shell

[`roas-cli`](crates/roas-cli) ships a single `roas` binary:

```shell
cargo install roas-cli                                     # any platform with a Rust toolchain
brew install sv-tools/apps/roas                            # macOS arm64, Linux arm64 / x86_64
docker run --rm -v "$PWD:/specs" -w /specs ghcr.io/sv-tools/roas:latest openapi validate openapi.yaml
```

| Command                                                | What it does                                                                                                      |
|--------------------------------------------------------|-------------------------------------------------------------------------------------------------------------------|
| `roas openapi validate\|convert\|generate\|preview`    | parse and validate an OpenAPI spec, upconvert it (merging, applying overlays and collapsing on the way), generate Rust or Go types, or render it in a browser |
| `roas overlay validate\|convert\|apply`                | work with Overlay documents; `apply` edits a spec of any version                                                  |
| `roas arazzo validate\|convert\|list\|check\|run`      | work with Arazzo descriptions — `list` says what workflows one offers, `check` emits editor diagnostics, `run` performs them |
| `roas asyncapi validate\|convert\|generate`            | work with AsyncAPI documents; `convert --to v3_0` reports what 2.6 → 3.x could not carry; `generate` emits Rust or Go types |
| `roas completions <SHELL>` · `roas manpages --out DIR` | shell completions and troff manpages                                                                              |

Every command that reads a document takes JSON or YAML, from a file or stdin,
and writes in the format it read (`--output-format` overrides). Diagnostics go
to stderr and the document to stdout, so the commands pipe into one another —
and into `jq`:

```shell
roas openapi convert --to v3_2 spec.json | roas openapi validate --print | roas openapi preview
roas arazzo run buy.arazzo.yaml --load file --input petId=7 --output-format json | jq .orderId
```

The [`roas-cli` README](crates/roas-cli/README.md) has the full reference.

## From Rust

### [`roas`](crates/roas) — OpenAPI

One typed tree per version behind a feature flag (`v2`, `v3_0`, `v3_1`,
`v3_2`), round-tripping JSON and YAML without losing what it did not model.

- **Description validation** collects every diagnostic in one pass rather than
  stopping at the first: required and non-empty fields, `$ref` resolution, tag
  and `operationId` uniqueness, unused components, URL shapes. Each check is
  a flag in `validation::Options`.
- **Schema validation** covers the JSON Schema dialect each OAS version
  carries — `$ref` resolution, discriminator and mapping correctness, the
  per-keyword rules — and is usable on its own or as part of the description
  validator.
- **Conversion** is a chain of `TryFrom<v_X::Spec> for v_Y::Spec` migrations in
  pure Rust rather than a script; a document a migration cannot carry fails with
  a `ConversionError` instead of panicking.
- **Merging and collapsing** combine several specs into one, and lift inline
  components into `components` / `definitions` with strict dedup.

### [`roas-asyncapi`](crates/roas-asyncapi) — AsyncAPI

The event-driven counterpart: channels, operations, messages and bindings for
2.6, 3.0 and 3.1. Reference resolution is model-driven — each type says what
kind of object it is, and a `$ref` is judged by where it sits, so a message
reference that names a schema is reported rather than followed. `v3_0::from_v2_6`
converts a 2.6 document to 3.0; v3 reshaped the document rather than extending
it, so the conversion names what it had to invent and what had nowhere to go.

### [`roas-overlay`](crates/roas-overlay) — Overlay

Parse and validate Overlay documents, and apply them to any JSON or YAML
target — the target is untyped, so an overlay written for one OpenAPI version
applies to another. `ApplyReport` says what each action matched, and an apply
that fails leaves the target untouched.

### [`roas-arazzo`](crates/roas-arazzo) — Arazzo

Workflow descriptions: sequences of API calls, their inputs and outputs, the
criteria that decide whether a step worked, and the actions that decide what
follows. v1.1 adds `$self`, AsyncAPI steps, selectors and expression types;
with both features on, a v1.0 description upconverts to v1.1.

### [`roas-arazzo-executor`](crates/roas-arazzo-executor) — Arazzo, running

Takes a description and performs it. The engine does no IO of its own: it
hands out a request and is handed a response, so `execute`, `execute_async`
and a scripted fake share one interpreter — and a retry's delay can be
asserted rather than spent. Runtime expressions, `simple` / `regex` /
`jsonpath` criteria, request bodies with replacements, sub-workflows and
`dependsOn` ordering are all covered; AsyncAPI steps, XPath, input-schema
validation and parallelism are reported where they are met rather than passed
over.

### [`roas-http-validator`](crates/roas-http-validator) — OpenAPI, serving

The description turned on incoming traffic: given a request, it finds the Path
Item the path belongs to, rebuilds every parameter from the `style` that
flattened it, and judges each one — and the body — against its Schema Object.
Rust has no single request type to take (`http::Request` is version-split
between actix-web's 0.2 and hyper 1's 1.x, and Rocket shares nothing with
either), so the crate takes a small `RequestView` and ships one adapter per
framework: `http` — and with it axum, warp, tonic and hyper — plus actix-web,
poem, salvo and rocket. Routing failures are a different answer from validation
failures, because a 404 is a different response from a 400.

### [`roas-codegen`](crates/roas-codegen) — OpenAPI & AsyncAPI, codegen

Generates Rust and Go types from OpenAPI 2.0–3.2 and AsyncAPI 2.6–3.1
descriptions on top of `roas` and `roas-asyncapi`. A description is
version-detected, normalized (to OpenAPI 3.2 or AsyncAPI 3.1), validated, and
lowered to a language-neutral IR before a MiniJinja backend renders files in
memory (with optional generated validation, type substitutions, and user
template overrides). Nothing generated depends on `roas`.

### [`roas-file-fetcher`](crates/roas-file-fetcher) · [`roas-http-fetcher`](crates/roas-http-fetcher) — loading

`roas` resolves external `$ref`s through `ResourceFetcher` /
`AsyncResourceFetcher`, and fetches nothing unless a fetcher is registered for
the scheme. These two cover the filesystem and HTTP(S), in blocking and async
forms, with optional YAML parsing — or implement the trait yourself for a
registry, a cache, or an embedded bundle.

## Crates

| Crate                                                 | Docs                                                                                               | crates.io                                                                                                               |
|-------------------------------------------------------|----------------------------------------------------------------------------------------------------|-------------------------------------------------------------------------------------------------------------------------|
| [`roas`](crates/roas)                                 | [![docs.rs](https://docs.rs/roas/badge.svg)](https://docs.rs/roas)                                 | [![crates.io](https://img.shields.io/crates/v/roas.svg)](https://crates.io/crates/roas)                                 |
| [`roas-asyncapi`](crates/roas-asyncapi)               | [![docs.rs](https://docs.rs/roas-asyncapi/badge.svg)](https://docs.rs/roas-asyncapi)               | [![crates.io](https://img.shields.io/crates/v/roas-asyncapi.svg)](https://crates.io/crates/roas-asyncapi)               |
| [`roas-overlay`](crates/roas-overlay)                 | [![docs.rs](https://docs.rs/roas-overlay/badge.svg)](https://docs.rs/roas-overlay)                 | [![crates.io](https://img.shields.io/crates/v/roas-overlay.svg)](https://crates.io/crates/roas-overlay)                 |
| [`roas-arazzo`](crates/roas-arazzo)                   | [![docs.rs](https://docs.rs/roas-arazzo/badge.svg)](https://docs.rs/roas-arazzo)                   | [![crates.io](https://img.shields.io/crates/v/roas-arazzo.svg)](https://crates.io/crates/roas-arazzo)                   |
| [`roas-arazzo-executor`](crates/roas-arazzo-executor) | [![docs.rs](https://docs.rs/roas-arazzo-executor/badge.svg)](https://docs.rs/roas-arazzo-executor) | [![crates.io](https://img.shields.io/crates/v/roas-arazzo-executor.svg)](https://crates.io/crates/roas-arazzo-executor) |
| [`roas-http-validator`](crates/roas-http-validator)   | [![docs.rs](https://docs.rs/roas-http-validator/badge.svg)](https://docs.rs/roas-http-validator) | [![crates.io](https://img.shields.io/crates/v/roas-http-validator.svg)](https://crates.io/crates/roas-http-validator) |
| [`roas-codegen`](crates/roas-codegen)                 | [![docs.rs](https://docs.rs/roas-codegen/badge.svg)](https://docs.rs/roas-codegen)               | [![crates.io](https://img.shields.io/crates/v/roas-codegen.svg)](https://crates.io/crates/roas-codegen)               |
| [`roas-file-fetcher`](crates/roas-file-fetcher)       | [![docs.rs](https://docs.rs/roas-file-fetcher/badge.svg)](https://docs.rs/roas-file-fetcher)       | [![crates.io](https://img.shields.io/crates/v/roas-file-fetcher.svg)](https://crates.io/crates/roas-file-fetcher)       |
| [`roas-http-fetcher`](crates/roas-http-fetcher)       | [![docs.rs](https://docs.rs/roas-http-fetcher/badge.svg)](https://docs.rs/roas-http-fetcher)       | [![crates.io](https://img.shields.io/crates/v/roas-http-fetcher.svg)](https://crates.io/crates/roas-http-fetcher)       |
| [`roas-cli`](crates/roas-cli)                         | —                                                                                                  | [![crates.io](https://img.shields.io/crates/v/roas-cli.svg)](https://crates.io/crates/roas-cli)                         |

Each crate keeps its versions behind feature flags and pulls in only what it
needs: enable `v3_1` alone and no other OpenAPI version is compiled. Shared
dependency versions live in the root `Cargo.toml`.

## Contributing

See each crate's `README.md` for usage examples, and [`AGENTS.md`](AGENTS.md)
for the repository's conventions: crate layout, the build and test commands CI
runs, coding style, and how commits and pull requests are expected to look.

> [!CAUTION]
> The project is in early development; treat any `0.x.x` version as unstable
> and subject to breaking changes.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
